// ⚠ 評価コアビルド（`native` 無効）では FFI 経路が全部落ちるので、raw レイアウトの読み書き補助が
//   未使用になる。型（`NativeFnRef` / `RawLayout` など）は `Value` が参照するため
//   残す必要があり、**関数だけ** dead になる。⇒ そのビルドに限り警告を抑える。
#![cfg_attr(not(feature = "native"), allow(dead_code))]
// value/instance.rs — インスタンスデータと C ABI raw レイアウト: InstanceData(オフセット参照アクセサ)、RawWidth/RawFieldDesc/RawLayout、シャドウ変換ヘルパー、InstanceData フラグ定数。

use std::rc::Rc;
use super::*;

// ---------------------------------------------------------------------------
// InstanceData flags (u32 in InstanceData.flags)
// ---------------------------------------------------------------------------

/// `let` バインドされたインスタンス: 全フィールドが不変、`mut self` メソッド呼び出し禁止。
pub const INST_IMMUTABLE: u32 = 0x80000000;

/// `raw_fields: Vec<u8>` による int/float フラット バッファが有効。
pub const INST_HAS_RAW_LAYOUT: u32 = 0x40000000;

/// 例外クラスのインスタンス（高速例外型チェック用）。
pub const INST_IS_EXCEPTION: u32 = 0x20000000;

/// `new_type` ラッパーのインスタンス（高速 new_type 判定用）。
pub const INST_IS_NEW_TYPE: u32 = 0x10000000;

// ---------------------------------------------------------------------------
// 先頭の塊の並び（copy_alloc_speed_plan.md 8-2・D-9・D-13）
// ---------------------------------------------------------------------------

/// インスタンスの先頭の塊（[`InstanceData::raw`]）の並びの**唯一の定義**。
///
/// [`InstanceData`] の読み書きと、コンパイル済みコードが番地から直接読み書きする道（フェーズ 8・
/// `partial_compiler/llvm_codegen`）の両方がこの定数を使う。⚠ 並びを変えるときはここだけを変えること
/// （単体テスト `direct_access_matches_field_value` が、生成コードと同じ手順の読み書きと `field_value` /
/// `store_field` の一致を見ている）。
///
/// ```text
/// 語 0:  管理用の語（object_memory_plan.md D-1・参照の数・借用）
/// 語 1:  クラスの型の記述への番地（`ClassPtr::addr`・D-4・2-1）
/// 語 2:  bit 0〜15 = flags ・ bit 16〜63 = フィールド 0〜47 の初期化の印（D-4・2-6 の ⅱ）
///        flags: bit 15 不変 ・ bit 14 raw レイアウト ・ bit 13 例外 ・ bit 12 new_type（`INST_*` の u32 の bit 28〜31 を 16 下げた位置）
/// 語 3〜: raw レイアウトのクラスのフィールド（C の並び・宣言順）か、ほかのクラスの欄（`Value` の並び）
/// ```
/// 48 番目から先のフィールドの初期化の印と、欄を持つクラスのフィールドごとの可変の印は、接頭部の前の bit の並びに置く
/// （インタープリタだけが使う・D-14・[`InstanceData`]）。
/// ⚠ 2-1 より前は語 0 に `class_id`（下位 32 bit）と flags（上位 32 bit）を詰め、フィールドは語 1 からだった。2-6 の ⅱ より前は
///   語 2 の bit 32〜63 が flags の u32 で、その下位 24 bit が初期化の印だった。並びを変えたら `.arc` の並びの版
///   （`arc_format::OBJECT_LAYOUT`）を上げること（古い生成コードは古い位置を読む）。
pub mod block {
    /// 先頭の語の数（フィールドの前）。
    pub const HEAD_WORDS: usize = 3;
    /// クラスの型の記述への番地を置く語。
    pub const CLASS_WORD: usize = 1;
    /// flags の語。
    pub const FLAGS_WORD: usize = 2;
    /// クラスの番地の位置（塊の先頭からのバイト数）。
    pub const CLASS_OFFSET: usize = CLASS_WORD * 8;
    /// flags の語の位置（塊の先頭からのバイト数）。
    pub const FLAGS_OFFSET: usize = FLAGS_WORD * 8;
    /// `InstanceData::flags` の u32 の値を語 2 の下位 16 bit へ置くとき下げる bit 数（`INST_*` は u32 の bit 28〜31）。
    pub const FLAGS_DOWN: u32 = 16;
    /// 語 2 の flags の bit（下位 16 bit）。
    pub const FLAGS_MASK: u64 = 0xFFFF;
    /// 語 2 の初期化の印が始まる bit。
    pub const INIT_SHIFT: usize = 16;
    /// 語 2 に初期化の印を持てるフィールドの数（0〜47）。
    pub const INIT_IN_WORD: usize = 48;
    /// フィールドの領域が始まる位置（塊の先頭からのバイト数）。
    pub const FIELDS_OFFSET: usize = HEAD_WORDS * 8;
    /// flags の語の「不変のインスタンス」の bit（`INST_IMMUTABLE`）。
    pub const IMMUTABLE: u64 = (super::INST_IMMUTABLE >> FLAGS_DOWN) as u64;

    /// flags の語の、フィールド `idx`（48 未満）の初期化の印。
    #[inline]
    pub const fn init_bit(idx: usize) -> u64 {
        assert!(idx < INIT_IN_WORD, "the flags word holds the init marks of fields 0..48");
        1u64 << (INIT_SHIFT + idx)
    }

    /// フィールドの位置（塊の先頭からのバイト数）。`byte_offset` は [`super::RawFieldDesc::byte_offset`]。
    #[inline]
    pub const fn field_offset(byte_offset: usize) -> usize {
        FIELDS_OFFSET + byte_offset
    }
}


// ---------------------------------------------------------------------------
// Raw field layout (C ABI 準拠のフラット格納 — .claude/skills/c-abi-interop/SKILL.md P1)
// ---------------------------------------------------------------------------

/// raw ブロック内の1フィールドの格納形式。
/// Arrow の `int`/`float` は 8 バイト、C ABI 型（int32 等）は宣言幅で格納される。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RawWidth {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
}


impl RawWidth {
    /// 幅の番号（[`direct_field_info`] に入れる。生成コードの表と番地を返すコールバックの照合に使う・8-2）。
    pub fn code(self) -> u64 {
        match self {
            RawWidth::I8 => 1,
            RawWidth::I16 => 2,
            RawWidth::I32 => 3,
            RawWidth::I64 => 4,
            RawWidth::U8 => 5,
            RawWidth::U16 => 6,
            RawWidth::U32 => 7,
            RawWidth::U64 => 8,
            RawWidth::F32 => 9,
            RawWidth::F64 => 10,
        }
    }

    pub fn byte_width(self) -> usize {
        match self {
            RawWidth::I8 | RawWidth::U8 => 1,
            RawWidth::I16 | RawWidth::U16 => 2,
            RawWidth::I32 | RawWidth::U32 | RawWidth::F32 => 4,
            RawWidth::I64 | RawWidth::U64 | RawWidth::F64 => 8,
        }
    }
    /// 型注釈文字列から格納形式を導出する。プリミティブでない場合は `None`。
    pub fn from_ann(ann: &str) -> Option<RawWidth> {
        match ann {
            "int" => Some(RawWidth::I64),
            "float" => Some(RawWidth::F64),
            "int8" => Some(RawWidth::I8),
            "int16" => Some(RawWidth::I16),
            "int32" => Some(RawWidth::I32),
            "int64" => Some(RawWidth::I64),
            "uint8" => Some(RawWidth::U8),
            "uint16" => Some(RawWidth::U16),
            "uint32" => Some(RawWidth::U32),
            "uint64" => Some(RawWidth::U64),
            "float32" => Some(RawWidth::F32),
            "float64" => Some(RawWidth::F64),
            _ => None,
        }
    }
}


/// raw ブロック内の1フィールドの位置と形式（スロットインデックス順）。
#[derive(Debug, Clone, Copy)]
pub struct RawFieldDesc {
    /// フィールド領域先頭（ブロック先頭 + 8）からのバイトオフセット。C アラインメント規則で計算。
    pub byte_offset: usize,
    pub width: RawWidth,
}


/// クラスの raw ブロックレイアウト記述子。
/// 全 own フィールドがプリミティブ（int/float/C ABI 型）かつ trait 継承なし、
/// フィールド数 ≤ 24（`INST_FIELD_INIT_MASK` の制約）のクラスにのみ付与される。
#[derive(Debug, Clone)]
pub struct RawLayout {
    /// スロットインデックス → 記述子（宣言順 = field_index 順）。
    pub fields: Vec<RawFieldDesc>,
    /// フィールド領域の総バイト数（末尾パディング込み、8 の倍数に切り上げ）。
    pub total_bytes: usize,
}


impl RawLayout {
    /// (名前, 型注釈) の宣言順リストからレイアウトを構築する。
    /// 非プリミティブフィールドを含む場合や 24 フィールド超は `None`。
    pub fn from_fields(fields: &[(String, String)]) -> Option<RawLayout> {
        if fields.is_empty() || fields.len() > 24 {
            return None;
        }
        let mut descs = Vec::with_capacity(fields.len());
        let mut offset = 0usize;
        for (_, ann) in fields {
            let width = RawWidth::from_ann(ann)?;
            let w = width.byte_width();
            // C のアラインメント規則: オフセットを型幅に切り上げ
            offset = offset.div_ceil(w) * w;
            descs.push(RawFieldDesc { byte_offset: offset, width });
            offset += w;
        }
        let total_bytes = offset.div_ceil(8) * 8;
        Some(RawLayout { fields: descs, total_bytes })
    }

    /// クラスの raw レイアウト（**持つかどうかの唯一の判定**・8-2）: trait を実装せず（`no_bases`）、インスタンスの
    /// フィールドが全部このクラスのもので（`field_count` が `own_fields` の数と同じ）、全部が数値（[`RawWidth::from_ann`]）、
    /// 24 個以下。実行時のクラスの定義（`exec/definitions.rs`）と、コンパイル済みコードの静的な並び
    /// （[`static_class_layout`]）が同じこの関数を通る。
    pub fn for_class(no_bases: bool, own_fields: &[(String, String)], field_count: usize) -> Option<RawLayout> {
        if !no_bases || own_fields.len() != field_count {
            return None;
        }
        RawLayout::from_fields(own_fields)
    }

    /// C の sizeof（最後のフィールドの終わりを、いちばん大きいフィールドの幅に切り上げたもの・4-6）。配列の要素の間隔。
    /// ⚠ `total_bytes` は 8 の倍数に切り上げてあるので C の sizeof とは限らない（`unsigned char` 4 つは C では 4 バイト）。
    pub fn c_size(&self) -> usize {
        let align = self.fields.iter().map(|f| f.width.byte_width()).max().unwrap_or(1);
        let end = self.fields.iter().map(|f| f.byte_offset + f.width.byte_width()).max().unwrap_or(0);
        end.div_ceil(align) * align
    }
}


/// クラスインスタンスの実行時データのうち、インタープリタだけが使う部分（接頭部・object_memory_plan.md D-14・2-2）。
/// [`InstRef`] が持つ 1 回の確保の先頭にあり、直後に塊（並びは [`block`]）が続く。値として作ることはない（作るのは
/// [`Self::new_empty`] / [`Self::from_c_bytes`] / [`Self::copy_of`] で、作りたてのインスタンス [`NewInstance`] を返す）。
///
/// メンバー:
/// - `class`（`Rc<ClassValue>`）: このインスタンスが属するクラスの定義（メソッド解決などに使用。スレッドごとの写し）
/// - `block`（`NonNull<u64>`・private）: 塊の語 0 の番地（同じ確保の中・この構造体の直後）
/// - `words`（`usize`・private）: 塊の語の数（[`block::HEAD_WORDS`] 以上）
/// - `slots`（`usize`・private）: 塊の中の欄（[`FieldSlot`]）の数。raw レイアウトのクラスは 0
///
/// 関数（フィールドの置き場）: [`Self::boxed_fields`] / [`Self::boxed_fields_mut`]（raw レイアウトを持たないクラスの欄・
/// 初期化の印は語 2 と bit の並び・可変の印は bit の並び）、[`Self::raw_bytes`] / [`Self::raw_bytes_mut`]（raw レイアウトの数）。
/// 確保の並び: [bit の並び（`ext_words` 語）][この構造体][塊]（2-6 の ⅱ）。
///
/// 塊: 語 0 は管理用の語（参照の数・借用・`InstRef` だけが触る）、語 1 はクラスの記述の番地、語 2 は flags、その後ろに
/// raw レイアウトのクラスならプリミティブフィールドが C ABI レイアウト（宣言順）で、ほかのクラスなら欄の並び（2-3）が続く。
/// 外部言語へは raw レイアウトのフィールドの領域（[`Self::raw_bytes`]）を構造体先頭として渡せる（Case C レイアウト）。
/// ⚠ 塊は `block` の番地から読み書きする（この構造体への参照の範囲の外）。語 0 を覆う参照は作らない（借用の印の書き換えと重なる）。
/// ⚠ 8 バイト境界（`align(8)`）: 直後の塊が 8 バイト境界になるように、大きさを 8 の倍数にする（32 ビットの wasm のフロントエンドも
///   同じコードをビルドする）。
#[repr(C, align(8))]
pub struct InstanceData {
    pub class: Rc<ClassValue>,
    block: std::ptr::NonNull<u64>,
    words: usize,
    /// 塊の中の欄（`Value`）の数（下位 32 bit）と、接頭部の前の bit の並びの語の数（上位 32 bit）
    counts: usize,
}

/// raw レイアウトを持たないクラスのフィールドの欄（塊の中・数はクラスで決まり、作った後で増減しない）。初期化したかは語 2
/// （48 番目から先は接頭部の前の bit の並び）、可変かは接頭部の前の bit の並びが持つ（2-6 の ⅱ）。未初期化の欄は `Value::None`。
/// ⚠ 2-3〜2-6 の ⅰ は `Option<(Value, bool)>`（40 バイト）だった。番地（8 バイト）・札つきの 16 バイトに縮めるのは 2-6 の ⅲ。
type FieldSlot = Value;

/// 欄 1 つの語の数（塊の中で 8 バイト境界に並べる）。
const SLOT_WORDS: usize = std::mem::size_of::<FieldSlot>() / 8;
const _: () = assert!(std::mem::size_of::<FieldSlot>() % 8 == 0 && std::mem::align_of::<FieldSlot>() <= 8);

// 接頭部は 32 バイト（⚠ 64 ビットの対象だけ・wasm32 のフロントエンドも同じコードをビルドする）。フィールドの無い塊（3 語）と
// 合わせて 56 バイト（2-2 より前は `Rc` の箱 64 バイトと塊の 2 回、2-3 より前は欄の並びも別の確保）
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<InstanceData>() == 32);

/// 欄を持つクラスの、接頭部の前の bit の並びの語の数: 可変の印（フィールドごとに 1 bit）と、48 番目から先の初期化の印。
#[inline]
fn ext_words_for(slots: usize) -> usize {
    slots.div_ceil(64) + slots.saturating_sub(block::INIT_IN_WORD).div_ceil(64)
}

impl Drop for InstanceData {
    /// 塊の中の欄の値を捨てる（接頭部の `class` は自動で捨てる）。`InstRef` が最後の参照を捨てるときだけ呼ばれる。
    fn drop(&mut self) {
        // SAFETY: 欄は `alloc` の `init` が全部書いた（未初期化の欄は `Value::None`）。これより後に読む者はいない
        unsafe { std::ptr::drop_in_place(self.boxed_fields_mut() as *mut [FieldSlot]) }
    }
}

impl std::fmt::Debug for InstanceData {
    /// 2-2 より前の `#[derive(Debug)]`（`raw` / `class` / `boxed_fields`）と同じ形。語 0（管理用の語）は 0 と出す。欄は以前の
    /// `Option<(値, 可変か)>` の形で出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // ⚠ 欄の並びは `raw` に入れない（2-3 より前と同じく、`raw` は先頭の語と raw レイアウトのフィールドだけ）
        let raw_words = self.words - self.slots() * SLOT_WORDS;
        let mut raw = Vec::with_capacity(raw_words);
        raw.push(0u64);
        raw.extend((1..raw_words).map(|i| self.word(i)));
        let boxed: Vec<Option<(&Value, bool)>> = (0..self.slots())
            .map(|i| self.slot_initialized(i).then(|| (&self.boxed_fields()[i], self.mut_bit(i))))
            .collect();
        f.debug_struct("InstanceData").field("raw", &raw).field("class", &self.class).field("boxed_fields", &boxed).finish()
    }
}

impl InstanceData {
    /// 接頭部の中身（[`InstRef`] の確保が使う）。
    pub(super) fn from_parts(class: Rc<ClassValue>, block: std::ptr::NonNull<u64>, words: usize, slots: usize, ext: usize) -> Self {
        InstanceData { class, block, words, counts: slots | (ext << 32) }
    }

    /// 塊の中の欄の数。
    #[inline(always)]
    fn slots(&self) -> usize {
        self.counts & 0xFFFF_FFFF
    }

    /// 接頭部の前の bit の並びの語の数。
    #[inline(always)]
    pub(super) fn ext_words(&self) -> usize {
        self.counts >> 32
    }

    /// raw レイアウトを持たないクラスの欄の並び（raw レイアウトのクラスは空）。⚠ 未初期化の欄も `Value::None` として並ぶ
    /// （初期化したかは [`Self::slot_initialized`]）。
    #[inline(always)]
    fn boxed_fields(&self) -> &[FieldSlot] {
        // SAFETY: 欄は塊の先頭の語の直後に `slots` 個（`alloc` の `init` が全部書いた）。語 0 を含まない
        unsafe { std::slice::from_raw_parts(self.block.as_ptr().add(block::HEAD_WORDS) as *const FieldSlot, self.slots()) }
    }

    /// [`Self::boxed_fields`] を書くために。
    #[inline(always)]
    fn boxed_fields_mut(&mut self) -> &mut [FieldSlot] {
        // SAFETY: 同上（書くために借りているか作りたて）
        unsafe { std::slice::from_raw_parts_mut(self.block.as_ptr().add(block::HEAD_WORDS) as *mut FieldSlot, self.slots()) }
    }

    /// 接頭部の前の bit の並びの語 `w` の番地（語 0〜: 可変の印、その後ろ: 48 番目から先の初期化の印）。
    #[inline(always)]
    fn ext_word_ptr(&self, w: usize) -> *mut u64 {
        debug_assert!(w < self.ext_words());
        // SAFETY: bit の並びは接頭部（この構造体）の直前に `ext_words` 語（`InstRef::alloc`）
        unsafe { (self as *const InstanceData as *mut u64).sub(self.ext_words() - w) }
    }

    /// 欄 `idx` の可変の印。
    #[inline(always)]
    fn mut_bit(&self, idx: usize) -> bool {
        // SAFETY: 欄を持つクラスの bit の並びは生きている確保の中
        unsafe { *self.ext_word_ptr(idx / 64) & (1u64 << (idx % 64)) != 0 }
    }

    /// 欄 `idx` の可変の印を書く。
    #[inline(always)]
    fn set_mut_bit(&mut self, idx: usize, mutable: bool) {
        let p = self.ext_word_ptr(idx / 64);
        let bit = 1u64 << (idx % 64);
        // SAFETY: 同上（書くために借りているか作りたて）
        unsafe { *p = if mutable { *p | bit } else { *p & !bit } }
    }

    /// 欄 `idx` の初期化の印の番地と bit（48 番目から先は bit の並び）。
    #[inline(always)]
    fn init_cell(&self, idx: usize) -> (*mut u64, u64) {
        if idx < block::INIT_IN_WORD {
            // SAFETY: 語 2 は塊の中
            (unsafe { self.block.as_ptr().add(block::FLAGS_WORD) }, block::init_bit(idx))
        } else {
            let k = idx - block::INIT_IN_WORD;
            (self.ext_word_ptr(self.slots().div_ceil(64) + k / 64), 1u64 << (k % 64))
        }
    }

    /// 欄 `idx` を初期化済みにする。
    #[inline(always)]
    fn mark_initialized(&mut self, idx: usize) {
        let (p, bit) = self.init_cell(idx);
        // SAFETY: `init_cell` の番地は生きている確保の中（書くために借りているか作りたて）
        unsafe { *p |= bit }
    }

    /// 塊の語の数。
    #[inline]
    pub(super) fn words(&self) -> usize {
        self.words
    }

    /// 塊の語 `i`（1 以上）。
    #[inline(always)]
    fn word(&self, i: usize) -> u64 {
        debug_assert!(i >= 1 && i < self.words);
        // SAFETY: 塊は同じ確保の中で `words` 語。語 0 は読まない
        unsafe { self.block.as_ptr().add(i).read() }
    }

    /// 塊の語 `i`（1 以上）を書く。
    #[inline(always)]
    fn set_word(&mut self, i: usize, v: u64) {
        debug_assert!(i >= 1 && i < self.words);
        // SAFETY: 同上（書くために借りているか作りたて）
        unsafe { self.block.as_ptr().add(i).write(v) }
    }

    /// 塊の語 0 の番地（テスト: 生成コードと同じ手順で読み書きする）。⚠ 語 0 は書かないこと。
    #[cfg(test)]
    pub fn block_ptr(&self) -> *mut u64 {
        self.block.as_ptr()
    }

    /// クラス定義に従って空インスタンス（全スロット未初期化）を生成する。
    /// `extra_flags` に `INST_IMMUTABLE` 等を渡せる。クラス由来のフラグ
    /// （is_exception / new_type / raw_layout）は自動で立つ。
    ///
    /// 例: `let r = InstRef::new(InstanceData::new_empty(class, 0));`
    pub fn new_empty(class: Rc<ClassValue>, extra_flags: u32) -> NewInstance {
        const _: () = assert!(block::HEAD_WORDS == 3 && block::CLASS_WORD == 1 && block::FLAGS_WORD == 2);
        let flags = extra_flags
            | if class.is_exception { INST_IS_EXCEPTION } else { 0 }
            | if class.new_type_base.is_some() { INST_IS_NEW_TYPE } else { 0 }
            | if class.raw_layout.is_some() { INST_HAS_RAW_LAYOUT } else { 0 };
        let (extra_words, slots) = match &class.raw_layout {
            Some(l) => (l.total_bytes.div_ceil(8), 0),
            None => (class.field_count * SLOT_WORDS, class.field_count),
        };
        let cls = class.desc.addr() as u64;
        let fl = (flags >> block::FLAGS_DOWN) as u64;
        // 語 1 から先（語 0 は `alloc` が書く）。bit の並びは 0（未初期化・不変）
        InstRef::alloc(class, block::HEAD_WORDS + extra_words, slots, ext_words_for(slots), |b| {
            // SAFETY: 塊は `HEAD_WORDS + extra_words` 語。欄は先頭の語の直後に `slots` 個
            unsafe {
                b.add(block::CLASS_WORD).write(cls);
                b.add(block::FLAGS_WORD).write(fl);
                let s = b.add(block::HEAD_WORDS) as *mut FieldSlot;
                for i in 0..slots {
                    s.add(i).write(Value::None);
                }
            }
        })
    }

    /// `src` と同じ塊（クラスの記述・flags・初期化の印・raw フィールド）と bit の並び（可変の印）を写した新しいインスタンス。
    /// 接頭部のクラスは `class`、初期化済みの欄の値は `map` で写す（未初期化の欄は `Value::None`）。深いコピー・スレッドへ送る写しが
    /// 使う（raw ブロックは POD なので写すだけ）。
    fn copy_of(src: &InstanceData, class: Rc<ClassValue>, mut map: impl FnMut(&Value) -> Value) -> NewInstance {
        let (words, n, ext) = (src.words, src.slots(), src.ext_words());
        let head_and_raw = words - n * SLOT_WORDS;
        let inst = InstRef::alloc(class, words, n, ext, |b| {
            // SAFETY: `src` の塊の語 1 から先頭の語と raw フィールド（語 0 と欄は写さない）。欄は `n` 個を全部書く
            // （`map` がパニックしたら、書きかけの塊は捨てずに漏らす: 欄の値を全部書く前に捨てると、中身の無い値を捨てる）
            unsafe {
                std::ptr::copy_nonoverlapping(src.block.as_ptr().add(1), b.add(1), head_and_raw - 1);
                let s = b.add(block::HEAD_WORDS) as *mut FieldSlot;
                for i in 0..n {
                    let v = if src.slot_initialized(i) { map(&src.boxed_fields()[i]) } else { Value::None };
                    s.add(i).write(v);
                }
            }
        });
        for w in 0..ext {
            // SAFETY: 同じ数の bit の並び
            unsafe { *inst.ext_word_ptr(w) = *src.ext_word_ptr(w) };
        }
        inst
    }

    /// C の構造体のバイト列から、コンストラクタを呼ばずにインスタンスを作る（値返し・構造体の配列の展開・4-6）。
    /// クラスは C と同じ raw レイアウトを持つこと。全フィールドを初期化済み・書き換え可能にする（C の構造体のクラスは
    /// フィールドがすべて `mut`）。
    pub fn from_c_bytes(class: Rc<ClassValue>, bytes: &[u8]) -> Result<NewInstance, String> {
        let Some(layout) = class.raw_layout.clone() else {
            return Err(format!("TypeError: class '{}' does not have the C layout of a struct", class.name));
        };
        let size = layout.c_size();
        if bytes.len() < size {
            return Err(format!(
                "RuntimeError: struct '{}' needs {size} bytes, but {} were given",
                class.name,
                bytes.len()
            ));
        }
        // 符号なし 64 ビットの 2^63 以上は Arrow の `int` に入らないので、境界で OverflowError（1-6 と同じ。写したまま
        // にすると、フィールドを読んだときに黙って負になる）
        for f in &layout.fields {
            if matches!(f.width, RawWidth::U64) {
                let mut b8 = [0u8; 8];
                b8.copy_from_slice(&bytes[f.byte_offset..f.byte_offset + 8]);
                if u64::from_le_bytes(b8) > i64::MAX as u64 {
                    return Err(format!("OverflowError: {}", super::U64_OVERFLOW_MSG));
                }
            }
        }
        let mut inst = InstanceData::new_empty(class, 0);
        inst.raw_bytes_mut()[..size].copy_from_slice(&bytes[..size]);
        // 初期化済みの印（raw レイアウトは 24 フィールドまで）
        for i in 0..layout.fields.len() {
            inst.mark_initialized(i);
        }
        Ok(inst)
    }

    /// 塊の語 1 から先（クラスの記述・flags・raw フィールド）が `other` と同じか（テスト用の比較・欄を持たないクラス）。
    #[cfg(test)]
    pub(crate) fn same_block(&self, other: &InstanceData) -> bool {
        self.slots() == 0 && other.slots() == 0 && self.words == other.words && (1..self.words).all(|i| self.word(i) == other.word(i))
    }

    /// flags（`INST_*` の u32）。⚠ 初期化の印は含まない（[`Self::slot_initialized`]）。
    #[inline]
    pub fn flags(&self) -> u32 {
        ((self.word(block::FLAGS_WORD) & block::FLAGS_MASK) as u32) << block::FLAGS_DOWN
    }

    /// flags（`INST_*` の u32）を書く（初期化の印は変えない）。
    #[inline]
    pub fn set_flags(&mut self, f: u32) {
        let init = self.word(block::FLAGS_WORD) & !block::FLAGS_MASK;
        self.set_word(block::FLAGS_WORD, init | ((f >> block::FLAGS_DOWN) as u64 & block::FLAGS_MASK));
    }

    #[inline]
    pub fn flags_or(&mut self, bits: u32) {
        let f = self.flags() | bits;
        self.set_flags(f);
    }

    #[inline]
    pub fn has_raw_layout(&self) -> bool {
        self.flags() & INST_HAS_RAW_LAYOUT != 0
    }

    /// raw レイアウトのフィールドのバイト数（欄を持つクラスは 0: 塊の後ろは欄の並びで、バイトとして見せない）。
    #[inline(always)]
    fn raw_len(&self) -> usize {
        if self.slots() == 0 { (self.words - block::HEAD_WORDS) * 8 } else { 0 }
    }

    /// raw フィールド領域（ヘッダ直後）へのバイトスライス。raw レイアウトを持たないクラスは空。
    #[inline]
    pub(crate) fn raw_bytes(&self) -> &[u8] {
        let ptr = self.block.as_ptr() as *const u8;
        // SAFETY: フィールドの領域は塊の中（語 0 を含まない）
        unsafe { std::slice::from_raw_parts(ptr.add(block::FIELDS_OFFSET), self.raw_len()) }
    }

    #[inline]
    pub(crate) fn raw_bytes_mut(&mut self) -> &mut [u8] {
        let ptr = self.block.as_ptr() as *mut u8;
        // SAFETY: 同上
        unsafe { std::slice::from_raw_parts_mut(ptr.add(block::FIELDS_OFFSET), self.raw_len()) }
    }

    /// スロット `idx` が初期化済みかどうか（語 2 の初期化の印・48 番目から先は bit の並び）。範囲の外は偽。
    /// ⚠ 0〜47 番は語 2 だけを見る（フィールドの数より先の印は立たないので、範囲を確かめない・クラスを引かない）。
    #[inline(always)]
    pub fn slot_initialized(&self, idx: usize) -> bool {
        if idx < block::INIT_IN_WORD {
            return self.word(block::FLAGS_WORD) & block::init_bit(idx) != 0;
        }
        if idx >= self.slots() {
            return false;
        }
        let (p, bit) = self.init_cell(idx);
        // SAFETY: `init_cell` の番地は生きている確保の中
        unsafe { *p & bit != 0 }
    }
    /// 属性読み出しの IC の命中判定（**唯一の実装**・native_object_access_plan.md 2-1）。
    ///
    /// `packed` は `AttrCache` の中身（VM・ツリーウォークは `Cell`、ネイティブは DLL 内の `AtomicU64`）。
    /// クラスの鍵（`ClassPtr::ic_key`）が当たれば `(slot, アクセスレベル)`、ほかは `None`（呼ぶ側が `get_attr_val` のミス経路へ回す）。
    /// ⚠ アクセスレベルにかかわらず当てる（`private` / `protected` は型検査が確かめたので実行時は見ない・call_speed_plan.md 5-5。
    /// 以前は VM・ネイティブが public 以外を当てず、検査のあるミス経路へ回していた）。値は呼ぶ側が [`Self::field_value`] で読む
    /// （未初期化の slot は `None` でミス経路へ）。
    /// `name` はデバッグビルドの照合にだけ使う（release では呼ばれないので名前の表を引かない）。
    /// ⚠ 以前は VM の `GetAttr` / `GetAttrLocal` とツリーウォークの `eval_attr` が同じ判定を各自で書いていた。
    /// ⚠⚠ **値の読み出しまでここに入れない**。`#[inline(always)]` で `field_value`（raw レイアウトの幅ごとの
    ///   変換を含む）まで `exec_op` に展開され、`bench_field_access` が 6% 遅くなった（実測・2-1）。
    #[inline(always)]
    pub(crate) fn ic_slot<'n>(
        &self,
        packed: u64,
        name: impl FnOnce() -> &'n str,
    ) -> Option<(usize, u8)> {
        let (idx, access) = crate::ast::AttrCache::probe(packed, self.class.desc.ic_key())?;
        debug_assert_eq!(
            self.class.field_index.get(name()).copied(),
            Some(idx),
            "attr IC slot mismatch on class {:?}",
            self.class.desc
        );
        Some((idx, access))
    }

    /// スロット `idx` の値を読み出す（未初期化なら `None`）。raw クラスは幅変換込み。
    pub fn field_value(&self, idx: usize) -> Option<Value> {
        if self.has_raw_layout() {
            if !self.slot_initialized(idx) {
                return None;
            }
            let layout = self.class.raw_layout.as_ref()?;
            let desc = layout.fields.get(idx)?;
            let bytes = self.raw_bytes();
            let o = desc.byte_offset;
            Some(match desc.width {
                RawWidth::I8 => Value::Int(bytes[o] as i8 as i64),
                RawWidth::U8 => Value::Int(bytes[o] as i64),
                RawWidth::I16 => Value::Int(i16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
                RawWidth::U16 => Value::Int(u16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
                RawWidth::I32 => Value::Int(i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
                RawWidth::U32 => Value::Int(u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
                RawWidth::I64 | RawWidth::U64 => {
                    Value::Int(i64::from_le_bytes(bytes[o..o + 8].try_into().unwrap()))
                }
                RawWidth::F32 => Value::Float(f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as f64),
                RawWidth::F64 => Value::Float(f64::from_le_bytes(bytes[o..o + 8].try_into().unwrap())),
            })
        } else {
            self.slot_initialized(idx).then(|| self.boxed_fields()[idx].clone())
        }
    }

    /// スロット `idx` の値を、写さずに `f` に渡す（raw レイアウトは数なので、読んだ値を渡す）。
    #[inline]
    pub(crate) fn with_field<R>(&self, idx: usize, f: impl FnOnce(&Value) -> R) -> Option<R> {
        match self.has_raw_layout() {
            true => self.field_value(idx).map(|v| f(&v)),
            false => self.slot_initialized(idx).then(|| f(&self.boxed_fields()[idx])),
        }
    }

    /// スロット `idx` の可変フラグを返す（未初期化スロットは None）。
    pub fn field_mutable(&self, idx: usize) -> Option<bool> {
        if self.has_raw_layout() {
            if !self.slot_initialized(idx) {
                return None;
            }
            if self.flags() & INST_IMMUTABLE != 0 {
                return Some(false);
            }
            Some(self.class.field_mutability_vec.get(idx).copied().unwrap_or(true))
        } else {
            self.slot_initialized(idx).then(|| self.mut_bit(idx))
        }
    }

    /// スロット `idx` へ書き込む（可変性検査なしの生ストア）。
    /// raw クラスで値の型がスロット形式に合わない場合は `false` を返す。
    pub fn store_field(&mut self, idx: usize, val: Value, mutable: bool) -> bool {
        if self.has_raw_layout() {
            // 記述子（`Copy`）だけを写す（並びの `Rc` を写さない・copy_alloc_speed_plan.md 7-10）
            let Some(desc) = self.class.raw_layout.as_ref().and_then(|l| l.fields.get(idx).copied()) else { return false };
            let o = desc.byte_offset;
            {
                let bytes = self.raw_bytes_mut();
                match (desc.width, &val) {
                    (RawWidth::I8 | RawWidth::U8, Value::Int(n)) => bytes[o] = *n as u8,
                    (RawWidth::I16 | RawWidth::U16, Value::Int(n)) => {
                        bytes[o..o + 2].copy_from_slice(&(*n as u16).to_le_bytes())
                    }
                    (RawWidth::I32 | RawWidth::U32, Value::Int(n)) => {
                        bytes[o..o + 4].copy_from_slice(&(*n as u32).to_le_bytes())
                    }
                    (RawWidth::I64 | RawWidth::U64, Value::Int(n)) => {
                        bytes[o..o + 8].copy_from_slice(&n.to_le_bytes())
                    }
                    (RawWidth::F32, Value::Float(f)) => {
                        bytes[o..o + 4].copy_from_slice(&(*f as f32).to_le_bytes())
                    }
                    (RawWidth::F64, Value::Float(f)) => {
                        bytes[o..o + 8].copy_from_slice(&f.to_le_bytes())
                    }
                    // int → float フィールドの自動昇格
                    (RawWidth::F32, Value::Int(n)) => {
                        bytes[o..o + 4].copy_from_slice(&(*n as f32).to_le_bytes())
                    }
                    (RawWidth::F64, Value::Int(n)) => {
                        bytes[o..o + 8].copy_from_slice(&(*n as f64).to_le_bytes())
                    }
                    _ => return false,
                }
            }
            { let w = self.word(block::FLAGS_WORD); self.set_word(block::FLAGS_WORD, w | block::init_bit(idx)); } // 初期化の印
            true
        } else {
            if idx >= self.slots() {
                return false;
            }
            // ── boxed レイアウトの型検査（A-3）──────────────────────────────
            //
            // ⚠⚠ **以前はここが無検査だった。** raw レイアウト経路（上）は「値がスロット形式に
            //    合うか」を見るのに、boxed 経路は受け取った値をそのまま入れていた。
            //    raw レイアウトが付くのは「trait 継承なし・全フィールドが int/float 系」の
            //    ときだけなので、`str` が 1 つ混ざる／trait を 1 つ実装する／
            //    **テンプレートクラスである**だけで検査が消え、静的検査が届かない経路
            //    （FFI・ネイティブコールバック・`Any` 経由）から**黙って不整合な型**が
            //    入っていた。
            //
            // ⚠ 判定できる種別だけを見る。`TypeTag::Other`（`list[T]`・クラス名・`Union` 等）と
            //    `Any` は通す — 誤検知で正しいコードを落とすより取りこぼす方へ倒す
            //    （`ffi_boundary` の「保守的側」と同じ方針）。
            let tag = self
                .class
                .field_tags
                .get(idx)
                .copied()
                .unwrap_or(crate::vm::op::TypeTag::Other);
            // `int` → `float` の昇格（案 B）。raw 経路が `(RawWidth::F64, Value::Int)` で
            // 行っているのと同じ規則をここでも適用する。
            let val = match (tag, &val) {
                (crate::vm::op::TypeTag::Float, Value::Int(n)) => Value::Float(*n as f64),
                _ => val,
            };
            // ⚠ `int` と `uint` は**相互に許容する**。`TypeTag::matches` は
            //    `uint` に `Value::UInt` を要求するが、Arrow で `Value::UInt` が生まれるのは
            //    ハンドル値と uint 同士の除算だけで、`let x: uint = 5` も
            //    `f(v: uint)` も**値としては `Value::Int` を束縛する**
            //    （変数・引数・返り値のどの束縛点も `uint` 注釈に対して `Value::Int` を通す）。
            //    ここだけ厳格にすると実バグを 1 つも塞がずに正常なコードを落とすので、
            //    整数族は通し、`str`/`bool` の混入だけを弾く。
            //    ⚠ `TypeTag::matches` 自体は VM の `MustBe`/`IsType` と共有なので変えない。
            //    （`uint` 注釈と `Value::UInt` のずれ自体は別タスク: 計画 §7）
            let tag_ok = match (tag, &val) {
                (crate::vm::op::TypeTag::Any | crate::vm::op::TypeTag::Other, _) => true,
                (crate::vm::op::TypeTag::Int | crate::vm::op::TypeTag::UInt, v) => {
                    matches!(v, Value::Int(_) | Value::UInt(_))
                }
                (t, v) => t.matches(v),
            };
            if !tag_ok {
                return false;
            }
            // ── `Other` タグの追加判定（A-4）──────────────────────────────
            //
            // `TypeTag` は `int`/`float`/`str`/`bool` しか区別しないので、**クラス型・
            // trait 型・protocol 型のフィールドは `Other` に落ちて素通り**していた。
            // そのため A-3 の後もまだ次が黙って通っていた:
            //
            //     mut xs: list = [Cat(2), 3]   # 要素型なし ⇒ xs[0] は Unresolved
            //     h.pet = xs[0]                # pet: Dog なのに Cat が入る
            //
            // ⚠ **判定するのは値が `Value::Instance` のときだけ。** `CsObject`・
            //    ネイティブハンドル・`None` などは判定材料が無いので通す（取りこぼす方へ倒す）。
            if let Value::Instance(v_rc) = &val {
                let ok = match self.class.field_checks.get(idx) {
                    // ⚠ Arrow はクラス継承を許さない（trait だけが base）ので基本は完全一致。
                    //   ⚠ ただし `Exception` の欄はすべての例外を受ける（`ClassValue::is_a`・10-19）。
                    Some(FieldCheck::Class(expected)) => {
                        let vb = v_rc.borrow();
                        vb.class.is_a(expected)
                            // new_type ラッパは基底名でも受ける（`new_type M: Dog` を Dog へ）。
                            || vb.class.new_type_base.as_deref() == Some(&**expected)
                    }
                    // trait 型は実装クラスを受ける（自身が同名のこともある）。
                    Some(FieldCheck::Trait(expected)) => {
                        let vb = v_rc.borrow();
                        vb.class.name.as_str() == &**expected
                            || vb.class.bases.iter().any(|b| b.as_str() == &**expected)
                    }
                    // protocol は**構造的**に見る（必須メンバーが全て在るか）。
                    Some(FieldCheck::Protocol(req)) => {
                        let vb = v_rc.borrow();
                        req.iter().all(|m| {
                            vb.class.field_index.contains_key(m.as_str())
                                || vb.class.methods.contains_key(m)
                        })
                    }
                    _ => true,
                };
                if !ok {
                    return false;
                }
            }
            self.boxed_fields_mut()[idx] = val;
            self.mark_initialized(idx);
            self.set_mut_bit(idx, mutable);
            true
        }
    }

    /// 確かめなしの格納（speed_plan.md 2-28）: 値が欄の型そのものと分かっているときだけ（`ClassSlots::defaults_trusted` /
    /// `exc_trusted`）。boxed レイアウトでなければ [`Self::store_field`] と同じ。
    #[inline]
    pub fn store_field_trusted(&mut self, idx: usize, val: Value, mutable: bool) {
        if self.has_raw_layout() {
            self.store_field(idx, val, mutable);
        } else if idx < self.slots() {
            self.boxed_fields_mut()[idx] = val;
            self.mark_initialized(idx);
            self.set_mut_bit(idx, mutable);
        }
    }

    /// フィールドスロット総数。
    #[inline]
    pub fn field_count(&self) -> usize {
        self.class.field_count
    }

    // ── フィールドを読み書きする入口（object_memory_plan.md 2-6 の ⅰ）──────────────────────────────────────────────
    //
    // ⚠ 欄の並び（`FieldSlot` の並び・raw レイアウトのバイト）はこの型の外へ出さない。2-6 で欄を型ごとに縮める（番地・札つきの
    //   16 バイト）とき、呼ぶ側を変えずに済むように、読み書きはここのメソッドだけで行う（2-4 の `ListData` と同じ考え）。

    /// フィールド `idx` の値（未初期化・範囲の外は `None`）。`&Value` として読む（[`ElemRef`]・raw レイアウトの数は作った値）。
    ///
    /// 例: `if let Some(v) = inst.field_ref(0) { print(&*v) }`
    #[inline(always)]
    pub fn field_ref(&self, idx: usize) -> Option<ElemRef<'_>> {
        if self.has_raw_layout() {
            return self.field_value(idx).map(ElemRef::num);
        }
        if !self.slot_initialized(idx) {
            return None;
        }
        self.boxed_fields().get(idx).map(ElemRef::Ref)
    }

    /// 初期化済みのフィールドのうち、値として持つもの（raw レイアウトの数のフィールドは含まない: 中に何も持たないので、写すか・
    /// 凍らせるか・共有しているかを見る走査は飛ばしてよい）。
    ///
    /// 例: `inst.held_values().all(|v| Interpreter::is_plain_scalar(&v))`
    #[inline]
    pub fn held_values(&self) -> impl Iterator<Item = ElemRef<'_>> + '_ {
        self.boxed_fields().iter().enumerate().filter(|(i, _)| self.slot_initialized(*i)).map(|(_, v)| ElemRef::Ref(v))
    }

    /// インスタンスを凍らせる（不変の印を立て、全部のフィールドの可変の印を下ろす・`freeze` / `let` の束縛）。
    pub fn freeze_fields(&mut self) {
        self.flags_or(INST_IMMUTABLE);
        // raw レイアウトのクラスは不変の印だけで足りる（可変の印を持たない）
        for w in 0..self.slots().div_ceil(64) {
            // SAFETY: 可変の印の語（書くために借りているか作りたて）
            unsafe { *self.ext_word_ptr(w) = 0 };
        }
    }

    /// 凍らせたインスタンスを解く（不変の印を下ろし、初期化済みのフィールドの可変の印をクラスの宣言から戻す・凍らせた値の
    /// `copy()`）。
    pub fn unfreeze_fields(&mut self) {
        let unfrozen = self.flags() & !INST_IMMUTABLE;
        self.set_flags(unfrozen);
        let class = self.class.clone();
        for idx in 0..self.slots() {
            if self.slot_initialized(idx) {
                self.set_mut_bit(idx, class.field_mutability_vec.get(idx).copied().unwrap_or(true));
            }
        }
    }

    /// `src` と同じ塊（クラスの記述・flags・raw フィールド）で、フィールドの値を `map` で写した新しいインスタンス（可変の印は
    /// `src` と同じ）。接頭部のクラスは `class`。深いコピー・スレッドへ送る写しが使う。
    ///
    /// 例: `InstanceData::copy_mapped(&inst, inst.class.clone(), Interpreter::deep_copy_elem)`
    pub fn copy_mapped(src: &InstanceData, class: Rc<ClassValue>, map: impl FnMut(&Value) -> Value) -> NewInstance {
        Self::copy_of(src, class, map)
    }

    /// raw レイアウトでないクラスの、初期化済みのフィールド `idx` が種類どおりの数（`float` なら `float`・偽なら `int`）なら、その数の
    /// 番地。`write` なら可変の印が立っているときだけ。⚠ 番地は、次にインスタンスを書き換えるまで。
    #[inline]
    pub(crate) fn num_field_ptr(&mut self, idx: usize, float: bool, write: bool) -> Option<*mut u64> {
        if !self.slot_initialized(idx) || (write && !self.mut_bit(idx)) {
            return None;
        }
        match (float, self.boxed_fields_mut().get_mut(idx)?) {
            (false, Value::Int(n)) => Some((n as *mut i64).cast()),
            (true, Value::Float(f)) => Some((f as *mut f64).cast()),
            _ => None,
        }
    }

    /// raw レイアウトでないクラスの、初期化済みで可変の印が立ったフィールド `idx` の今の値と、`src` の値が同じ種類の何も持たない値
    /// （数・真偽値・`None`）なら、`src` を写して真（VM の `local.f = v` の速い道・3-13）。ほかは何もせず偽。
    ///
    /// # Safety
    /// `src` は何も持たない値の欄（`vm::run::scalar_ops::is_plain`）を指すこと。
    #[inline(always)]
    pub(crate) unsafe fn write_plain_field(&mut self, idx: usize, src: *const Value) -> bool {
        if idx >= self.slots() || !self.slot_initialized(idx) || !self.mut_bit(idx) {
            return false;
        }
        let old = &mut self.boxed_fields_mut()[idx];
        // SAFETY: 呼ぶ側の約束（`src` は読める値の欄）
        if std::mem::discriminant(old) != std::mem::discriminant(unsafe { &*src }) {
            return false;
        }
        // SAFETY: 古い値は同じ種類の何も持たない値なので、捨てずに上書きしてよい（`scalar_ops::copy_plain` と同じ）
        unsafe { std::ptr::copy_nonoverlapping(src.cast::<u8>(), (old as *mut Value).cast::<u8>(), 16) };
        true
    }

    /// raw レイアウトでないクラスの、まだ空のフィールド `idx` に `val` を入れる（確かめなし・自動の `__init__` が、型の確かめを
    /// 通った値だけを渡す）。空でない・raw レイアウトのクラスなら入れずに `val` を返す。
    pub(crate) fn fill_empty_field(&mut self, idx: usize, val: Value, mutable: bool) -> Result<(), Value> {
        if idx >= self.slots() || self.slot_initialized(idx) {
            return Err(val);
        }
        self.boxed_fields_mut()[idx] = val;
        self.mark_initialized(idx);
        self.set_mut_bit(idx, mutable);
        Ok(())
    }
}


// ---------------------------------------------------------------------------
// コンパイル済みコードが番地から直接読み書きするクラス（copy_alloc_speed_plan.md 8-2・D-13）
// ---------------------------------------------------------------------------

/// クラスの宣言から静的に求めた raw レイアウト（コンパイル済みコードが位置と幅を決めるのに使う・D-13 ②）。
#[derive(Debug, Clone)]
pub struct StaticRawClass {
    pub layout: RawLayout,
    /// インスタンスのフィールド（宣言順 = slot 順）: (名前, `mut` か)。
    pub fields: Vec<(String, bool)>,
    /// インスタンスのフィールドが全部 public か。そうでないクラスは番地を返すコールバックが必ず空を返すので
    /// （[`ClassValue::matches_direct_desc`]）、生成コードは直接の道を出さない（無駄なコールバックを呼ばない・8-7）。
    pub all_public: bool,
    /// `__init__` がパーサの合成したもの（[`synthesized_init_fields`]）なら、仮引数の順に格納するフィールドの slot。
    /// 生成コードが数値の引数を番地へ直接書いて作るのに使う（copy_alloc_speed_plan.md 7-11）。⚠ ヒントであり、実行時の
    /// 計画と同じ順かは生成のコールバック（`ar_new_instance`）が確かめる。
    pub auto_init: Option<Vec<usize>>,
}

/// `__init__`（仮引数 `params`・本体 `body`）がパーサの合成したもの（`parser::classes::generate_auto_init_if_needed`）なら、
/// 仮引数（`self` を除く）の順に、格納するフィールドの名前（`self.f = f` の `f`）。合成したものでなければ `None`。
/// 実行時の直接格納の計画（`Interpreter::build_auto_init_plan`）と、コンパイル済みコードの直接の生成（copy_alloc_speed_plan.md
/// 7-11・[`static_class_layout`]）が同じ判定を使う。
/// ⚠ 合成したものに限る（native_object_access_plan.md U-4 案 1）: 利用者が書いた同じ形の `__init__` は今までどおり呼ぶ
///   （トレースバック・デバッガに出る）。目印は文の位置: 合成した文はすべて `Span::unknown()`（行 0）で、パーサが読んだ文は
///   必ず位置を持つ。トレイトのフィールドへの格納（`self::T.f = f`）を含むものは `None`。
pub fn synthesized_init_fields<'p>(params: &'p [crate::ast::Param], body: &[crate::ast::Stmt]) -> Option<Vec<&'p str>> {
    use crate::ast::{Expr, Stmt};
    if !params.first().is_some_and(|p| p.name == "self") {
        return None;
    }
    let params = &params[1..];
    if params.iter().any(|p| p.variadic || p.default.is_some()) || body.len() != params.len() {
        return None;
    }
    body.iter()
        .zip(params)
        .map(|(st, p)| {
            let Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value: Expr::Ident { name, .. }, span } = st else {
                return None;
            };
            let self_obj = matches!(object.as_ref(), Expr::Ident { name: s, .. } if s == "self");
            (self_obj && span.line == 0 && attr == &p.name && name == &p.name).then_some(p.name.as_str())
        })
        .collect()
}

/// クラスの宣言（`Stmt::ClassDef` の `bases` と `body`）から raw レイアウトを求める。持たないクラスは `None`。
///
/// 実行時（`exec_class_def`）と同じ規則: インスタンスのフィールドは `const` / `static mut` 以外の `Stmt::Field` で、
/// 判定は [`RawLayout::for_class`]。⚠ 静的な答えは**ヒント**で、実行時のクラスと合っているかは番地を返すコールバックが
/// 確かめる（[`ClassValue::matches_direct_desc`]。合わなければ直接の道を使わない）。
pub fn static_class_layout(bases: &[String], body: &[crate::ast::Stmt]) -> Option<StaticRawClass> {
    use crate::ast::{FieldKind, Stmt};
    let mut own: Vec<(String, String)> = Vec::new();
    let mut fields: Vec<(String, bool)> = Vec::new();
    let mut all_public = true;
    for st in body {
        if let Stmt::Field { name, kind, type_ann, access, .. } = st {
            if matches!(kind, FieldKind::Const | FieldKind::StaticMut) {
                continue;
            }
            all_public &= *access == crate::ast::Accessibility::Public;
            own.push((name.clone(), type_ann.clone()));
            fields.push((name.clone(), *kind == FieldKind::Mut));
        }
    }
    let layout = RawLayout::for_class(bases.is_empty(), &own, own.len())?;
    // 合成した `__init__` の格納の順（7-11）。`__init__` が 1 つだけで、格納先がどれもインスタンスのフィールドのとき
    // （`const` / `static mut` への格納は格納ではない・実行時の計画と同じ）
    let mut inits = body.iter().filter_map(|st| match st {
        Stmt::FnDef { name, params, body, .. } if name == "__init__" => Some((params, body)),
        _ => None,
    });
    let auto_init = match (inits.next(), inits.next()) {
        (Some((params, fbody)), None) => synthesized_init_fields(params, fbody).and_then(|names| {
            names.iter().map(|n| fields.iter().position(|(f, _)| f == n)).collect::<Option<Vec<usize>>>()
        }),
        _ => None,
    };
    Some(StaticRawClass { layout, fields, all_public, auto_init })
}

/// 生成コードが DLL の中に持つ「このクラスだと思って読み書きする」表の先頭（8-2・D-13 ②）。
/// 直後に `n_fields` 個の [`DirectFieldDesc`] が続く（生成コードは 1 つの定数として出す）。
#[repr(C)]
pub struct DirectClassDesc {
    pub name: *const u8,
    pub name_len: i64,
    pub n_fields: i64,
}

/// [`DirectClassDesc`] に続くフィールド 1 つ分。
#[repr(C)]
pub struct DirectFieldDesc {
    pub name: *const u8,
    pub name_len: i64,
    /// [`direct_field_info`] の形。
    pub info: u64,
}

/// [`DirectFieldDesc::info`] の詰め方（**唯一の定義**）: bit 0〜15 = 塊の先頭からの位置・bit 16〜19 = 幅の番号
/// （[`RawWidth::code`]）・bit 20 = `mut` のフィールド。
pub fn direct_field_info(desc: RawFieldDesc, mutable: bool) -> u64 {
    block::field_offset(desc.byte_offset) as u64 | (desc.width.code() << 16) | (u64::from(mutable) << 20)
}

impl ClassValue {
    /// このクラスが、生成コードの表（`name` と `fields` = (名前, [`direct_field_info`])）のとおりか（8-2・D-13 ②）。
    ///
    /// 番地を返すコールバックが、箇所ごとのセルに覚える前に 1 回だけ確かめる。確かめること: クラスの名前・raw レイアウトを
    /// 持つこと・フィールドの数・フィールドごとの名前と slot・位置・幅・`mut` か・public であること。1 つでも違えば `false`
    /// （生成コードは今までのコールバックの道を使う）。
    /// ⚠ 名前だけで照合しない: 別のモジュールの同じ名前のクラスが来ても、並びが 1 つでも違えば直接の道には入らない。
    pub fn matches_direct_desc(&self, name: &str, fields: &[(&str, u64)]) -> bool {
        let Some(layout) = self.raw_layout.as_ref() else { return false };
        if self.name.as_str() != name || layout.fields.len() != fields.len() || self.field_count != fields.len() {
            return false;
        }
        fields.iter().enumerate().all(|(idx, (fname, info))| {
            self.field_index.get(*fname) == Some(&idx)
                && !self.field_access.contains_key(*fname)
                && self
                    .field_mutability_vec
                    .get(idx)
                    .is_some_and(|m| direct_field_info(layout.fields[idx], *m) == *info)
        })
    }
}


// ---------------------------------------------------------------------------
// C ABI 構造体ポインタ引数のシャドウ変換（.claude/skills/c-abi-interop/SKILL.md P3）
// ---------------------------------------------------------------------------

/// 2つの raw レイアウトが構造的に完全一致するか（フィールド数・各オフセット・幅・総バイト数）。
/// 一致すればインスタンスの raw ブロックをそのまま C 構造体ポインタとしてゼロコピーで渡せる。
pub fn raw_layouts_compatible(a: &RawLayout, b: &RawLayout) -> bool {
    a.total_bytes == b.total_bytes
        && a.fields.len() == b.fields.len()
        && a.fields
            .iter()
            .zip(b.fields.iter())
            .all(|(x, y)| x.byte_offset == y.byte_offset && x.width == y.width)
}


/// バイト列の `desc` 位置へ `Value` を書き込む（`InstanceData::store_field` と同じ幅変換規則、
/// int→float 昇格あり）。スロット形式に値の型が合わなければ `false`。
fn write_raw_field_bytes(bytes: &mut [u8], desc: RawFieldDesc, val: &Value) -> bool {
    let o = desc.byte_offset;
    match (desc.width, val) {
        (RawWidth::I8 | RawWidth::U8, Value::Int(n)) => bytes[o] = *n as u8,
        (RawWidth::I16 | RawWidth::U16, Value::Int(n)) => {
            bytes[o..o + 2].copy_from_slice(&(*n as u16).to_le_bytes())
        }
        (RawWidth::I32 | RawWidth::U32, Value::Int(n)) => {
            bytes[o..o + 4].copy_from_slice(&(*n as u32).to_le_bytes())
        }
        (RawWidth::I64 | RawWidth::U64, Value::Int(n)) => {
            bytes[o..o + 8].copy_from_slice(&n.to_le_bytes())
        }
        (RawWidth::F32, Value::Float(f)) => {
            bytes[o..o + 4].copy_from_slice(&(*f as f32).to_le_bytes())
        }
        (RawWidth::F64, Value::Float(f)) => bytes[o..o + 8].copy_from_slice(&f.to_le_bytes()),
        (RawWidth::F32, Value::Int(n)) => {
            bytes[o..o + 4].copy_from_slice(&(*n as f32).to_le_bytes())
        }
        (RawWidth::F64, Value::Int(n)) => {
            bytes[o..o + 8].copy_from_slice(&(*n as f64).to_le_bytes())
        }
        _ => return false,
    }
    true
}


/// バイト列の `desc` 位置から `Value` を読み出す（`InstanceData::field_value` と同じ幅変換規則）。
fn read_raw_field_bytes(bytes: &[u8], desc: RawFieldDesc) -> Value {
    let o = desc.byte_offset;
    match desc.width {
        RawWidth::I8 => Value::Int(bytes[o] as i8 as i64),
        RawWidth::U8 => Value::Int(bytes[o] as i64),
        RawWidth::I16 => Value::Int(i16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
        RawWidth::U16 => Value::Int(u16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
        RawWidth::I32 => Value::Int(i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
        RawWidth::U32 => Value::Int(u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
        RawWidth::I64 | RawWidth::U64 => {
            Value::Int(i64::from_le_bytes(bytes[o..o + 8].try_into().unwrap()))
        }
        RawWidth::F32 => Value::Float(f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as f64),
        RawWidth::F64 => Value::Float(f64::from_le_bytes(bytes[o..o + 8].try_into().unwrap())),
    }
}


/// インスタンスの各フィールドを**宣言順の位置**で `layout` のフィールド位置へ写した
/// 一時バイト列を構築する。未初期化・型不一致のフィールドがあれば `None`。
pub fn build_shadow_raw(inst: &InstanceData, layout: &RawLayout) -> Option<Vec<u8>> {
    let mut bytes = vec![0u8; layout.total_bytes];
    for (i, desc) in layout.fields.iter().enumerate() {
        let val = inst.field_value(i)?;
        if !write_raw_field_bytes(&mut bytes, *desc, &val) {
            return None;
        }
    }
    Some(bytes)
}


/// C 呼び出し後のバイト列を、インスタンスの各フィールドへ**宣言順**で読み戻す。
/// 型不一致で書き込めないフィールドがあれば `false`。
pub fn apply_shadow_raw(inst: &mut InstanceData, layout: &RawLayout, bytes: &[u8]) -> bool {
    for (i, desc) in layout.fields.iter().enumerate() {
        let val = read_raw_field_bytes(bytes, *desc);
        if !inst.store_field(i, val, true) {
            return false;
        }
    }
    true
}


#[cfg(test)]
mod c_size_tests;


#[cfg(test)]
mod direct_access_tests;
