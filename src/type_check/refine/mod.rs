// type_check/refine/mod.rs — 制限付き依存型の検査（dependent_types_plan.md）。
//
// 型検査（`TypeChecker`）の**後に**走る別のパス。依存型の構文（値の引数 `<|N|>`・前提条件 `{..}`・`tag`）を使うプログラムのときだけ
// 動くので、使わないコードのエラー・バイトコード・検査の時間は変わらない（目標 2・3）。
//
// - `linear`: 整数の条件の判定器（一次式・Fourier–Motzkin）。
// - `terms`: 記号の表と、記号そのものの性質（長さは 0 以上 …）。

pub(crate) mod linear;
pub(crate) mod terms;

#[cfg(test)]
mod tests;
