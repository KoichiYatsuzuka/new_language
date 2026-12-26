// build/fnv.rs — ビルドの識別子の計算（FNV-1a・64 bit）。`build.rs` と `src/build_id.rs` の両方が取り込む（full_compile_plan.md 8-3）。

/// 計算の始めの値。`build.rs` だけが使う（`src/build_id.rs` は、`build.rs` が途中まで計算した値から続ける）。
#[allow(dead_code)]
pub const START: u64 = 0xcbf2_9ce4_8422_2325;

/// `hash` に `bytes` と区切り（0）を足した値。
pub fn feed(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().chain([&0u8]).fold(hash, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}
