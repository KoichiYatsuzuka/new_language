// ops/key_hash.rs — 辞書のキーのハッシュ関数（speed_plan.md 2-15）。
//
// 以前は標準ライブラリの SipHash-1-3（`RandomState`）で、短いキー 1 つに 15〜25 ns かかり、辞書の読みの 2〜3 割を占めていた。
// ここは 64 ビットの積を畳む軽いハッシュ（folded multiply）で、整数も短い文字列も積 2 回。
//
// ## 衝突への備え（外から与えられる文字列のキー）
//
// 種（32 バイト・256 ビット）はプロセスごとに乱数（`RandomState` の SipHash から作る）で、ハッシュの値は外に見えない（辞書は挿入順で
// 回り、`hash(x)` は別の固定の種の関数）。種を知らずに、同じ桶へ落ちるキーの配列を作るのは難しい。
// ⚠ SipHash のような暗号の強さは無い。種を固定にしてはいけない（既知の種なら衝突するキーを作れる）。
//
// ## 値の同一性との対応
//
// `hash_int` / `hash_str` は、キー 1 つをそのまま渡す高速パスと、[`Interpreter::hash_into`]（入れ子の値）の両方が使う入口。
// **同じ値はどちらの経路でも同じハッシュ**になるよう、`default_hash` / `hash_value` / `sub_hash` は先にここを見る
// （`Interpreter::simple_hash`）。

use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;

/// プロセスごとに 1 度だけ作る種。
///
/// ⚠ **固定にしてはいけない**（上の doc）。⚠ `Interpreter` に持たせず**プロセス全体で 1 つ**にしてあるのは、インタプリタを持たない
/// 経路（`Value::deep_clone` / native ABI コールバック）と非同期のスレッドからも同じ種で引けるようにするため（送った辞書の
/// ハッシュがそのまま使える）。
/// ⚠ 観測できる出力は変わらない（辞書は挿入順を保つので、種が変わっても表示・反復の順は同じ）。
#[inline]
fn seeds() -> &'static [u64; 4] {
    static SEEDS: OnceLock<[u64; 4]> = OnceLock::new();
    SEEDS.get_or_init(|| {
        let random = std::collections::hash_map::RandomState::new();
        // 掛ける側の数（64 bit）は奇数にする（0 や 2 のべきで情報が落ちない）
        std::array::from_fn(|i| random.hash_one(i as u64) | 1)
    })
}

/// 種のポインタ（32 バイト・プロセスの終わりまで変わらない）。生成コードが整数のキーのハッシュを自分で計算するのに使う（`key_seeds`・
/// object_memory_plan.md 3-3 の ⅳ）。⚠ 種を外へ出すのは同じプロセスの生成コードだけ（ハッシュの値は今までどおり外に見えない）。
#[allow(dead_code)] // VS Code 拡張の解析器はネイティブ codegen を持たない
pub(crate) fn seeds_ptr() -> *const u64 {
    seeds().as_ptr()
}

/// 2^64 / 黄金比（続いた整数に掛けると均等に散る）。⚠ 生成コードの `@_ar_dict_find` も同じ数を使う（[`KEY_HASH_GOLDEN`]）。
const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;
#[allow(dead_code)]
pub(crate) const KEY_HASH_GOLDEN: u64 = GOLDEN;

/// 128 ビットの積の上下を畳む。
#[inline(always)]
fn fold(a: u64, b: u64) -> u64 {
    let m = (a as u128) * (b as u128);
    (m as u64) ^ ((m >> 64) as u64)
}

/// 整数のキーのハッシュ。
#[inline]
pub(crate) fn hash_int(n: i64) -> u64 {
    let s = seeds();
    // 1 段目は決まった数（黄金比）を掛ける: 乱数の種だけだと、種によっては続いた整数が偏る
    fold(fold(n as u64 ^ s[0], GOLDEN), s[1])
}

/// 文字列のキーのハッシュ。
#[inline]
pub(crate) fn hash_str(t: &str) -> u64 {
    let s = seeds();
    fold(mix_bytes(s, s[2], t.as_bytes()), s[3])
}

/// バイトのレイアウトを `acc` に混ぜる。長さも混ぜるので、末尾の 0 の数だけ違う並びも分かれる。
#[inline]
fn mix_bytes(s: &[u64; 4], acc: u64, b: &[u8]) -> u64 {
    let n = b.len();
    let acc = acc ^ (n as u64).wrapping_mul(GOLDEN);
    let at8 = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"));
    let at4 = |i: usize| u64::from(u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes")));
    let (lo, hi) = match n {
        0 => (0, 0),
        1..=3 => (u64::from(b[0]), u64::from(b[n / 2]) << 8 | u64::from(b[n - 1])),
        4..=7 => (at4(0), at4(n - 4)),
        8..=16 => (at8(0), at8(n - 8)),
        _ => return mix_long(s, acc, b),
    };
    fold(lo ^ s[0], hi ^ acc)
}

/// 17 バイト以上（16 バイトずつ・最後の 16 バイトは重なってよい）。
fn mix_long(s: &[u64; 4], mut acc: u64, b: &[u8]) -> u64 {
    let at8 = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"));
    let mut i = 0;
    while i + 16 < b.len() {
        acc = fold(at8(i) ^ s[0], at8(i + 8) ^ acc).rotate_left(23) ^ s[1];
        i += 16;
    }
    let last = b.len() - 16;
    fold(at8(last) ^ s[0], at8(last + 8) ^ acc)
}

/// 入れ子の値（組・クラスのインスタンスなど）を順に混ぜるハッシュ。
pub(crate) struct KeyHasher {
    acc: u64,
}

impl KeyHasher {
    #[inline]
    pub(crate) fn new() -> Self {
        KeyHasher { acc: seeds()[2] }
    }
}

impl Hasher for KeyHasher {
    #[inline]
    fn write_u64(&mut self, v: u64) {
        let s = seeds();
        // 足してから畳む（`acc ^ v` だけだと、0 を何回混ぜたかが消えうる）
        self.acc = fold(self.acc ^ v, s[1]).wrapping_add(s[0]);
    }
    #[inline]
    fn write_i64(&mut self, v: i64) {
        self.write_u64(v as u64);
    }
    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.write_u64(u64::from(v));
    }
    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let s = seeds();
        self.acc = mix_bytes(s, self.acc, bytes).wrapping_add(s[0]);
    }
    #[inline]
    fn finish(&self) -> u64 {
        fold(self.acc, seeds()[3])
    }
}

/// 名前（クラスのメンバー・関数・変数）で引く表のハッシュ（speed_plan.md 2-16）。キーはプログラムに書いた名前で外からの入力では
/// ないので、種は決まった数でよい。
/// ⚠ **`String` / `str` のキー専用**: 標準の `Hash` が文字列の後に書く終わりのフラグ（`0xff`）を捨てる。1 つの文字列だけをハッシュする
///   ので、フラグは要らない。
#[derive(Clone, Copy, Default)]
pub struct NameHasher(u64);

const NAME_SEEDS: [u64; 4] = [0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9, 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47];

impl Hasher for NameHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0 = mix_bytes(&NAME_SEEDS, NAME_SEEDS[2] ^ self.0, bytes);
    }
    #[inline]
    fn write_u8(&mut self, _end_of_str: u8) {}
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// [`NameHasher`] の `BuildHasher`。
#[derive(Clone, Copy, Default, Debug)]
pub struct NameBuildHasher;

impl BuildHasher for NameBuildHasher {
    type Hasher = NameHasher;
    #[inline]
    fn build_hasher(&self) -> NameHasher {
        NameHasher::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 桶の番号に使う下位の桁と、表の手がかりに使う上位 7 桁の両方が散ること（どちらかが偏ると、表の探索が長くなる）。
    /// 乱数の種によらず成り立つべき広い幅で見る。
    fn spread(hashes: &[u64]) {
        let n = hashes.len();
        for shift in [0, 57] {
            let mut count = [0usize; 128];
            for h in hashes {
                count[(h >> shift) as usize & 127] += 1;
            }
            let (max, empty) = (count.iter().max().unwrap(), count.iter().filter(|c| **c == 0).count());
            assert!(*max < n / 128 * 3 + 8, "shift {shift}: {max} of {n} in one bucket");
            assert!(n < 4096 || empty < 4, "shift {shift}: {empty} empty buckets");
        }
        let mut sorted = hashes.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), n, "64-bit collisions");
    }

    #[test]
    fn keys_are_spread() {
        spread(&(0..4096).map(hash_int).collect::<Vec<_>>());
        spread(&(0..4096).map(|i| hash_int(i << 32)).collect::<Vec<_>>());
        spread(&(0..4096).map(|i| hash_int(-i * 4096)).collect::<Vec<_>>());
        for prefix in ["", "k", "key_", "a_long_prefix_of_a_key_", "exactly16bytes__", "seventeen bytes__"] {
            spread(&(0..4096).map(|i| hash_str(&format!("{prefix}{i}"))).collect::<Vec<_>>());
            spread(&(0..4096).map(|i| hash_str(&format!("{i:04}{prefix}"))).collect::<Vec<_>>());
        }
        // 長さだけ違う配列・入れ子の値
        spread(&(0..256).map(|i| hash_str(&"\0".repeat(i))).collect::<Vec<_>>());
        let pairs = (0..64).flat_map(|a| (0..64).map(move |b| (a, b)));
        let of = |a: i64, b: i64| {
            let mut h = KeyHasher::new();
            h.write_i64(a);
            h.write_i64(b);
            h.finish()
        };
        spread(&pairs.map(|(a, b)| of(a, b)).collect::<Vec<_>>());
    }

    /// 名前の表のハッシュ: よくある名前が散り、所有する文字列と借りた文字列が同じハッシュになる。
    #[test]
    fn names_are_spread() {
        let of = |t: &str| NameBuildHasher.hash_one(t);
        assert_eq!(of("area"), NameBuildHasher.hash_one(String::from("area")));
        for prefix in ["", "f", "__x_", "field_name_", "a_really_long_method_name_"] {
            spread(&(0..4096).map(|i| of(&format!("{prefix}{i}"))).collect::<Vec<_>>());
        }
        spread(&('a'..='z').flat_map(|a| ('a'..='z').map(move |b| of(&format!("{a}{b}")))).collect::<Vec<_>>());
    }

    #[test]
    fn every_length_reads_all_bytes() {
        for n in 0..80usize {
            let base: Vec<u8> = (0..n).map(|i| b'a' + (i % 26) as u8).collect();
            let of = |b: &[u8]| hash_str(std::str::from_utf8(b).unwrap());
            let h = of(&base);
            assert_eq!(h, of(&base.clone()), "deterministic");
            for i in 0..n {
                let mut other = base.clone();
                other[i] ^= 1;
                assert_ne!(h, of(&other), "byte {i} of {n} is ignored");
            }
        }
    }
}
