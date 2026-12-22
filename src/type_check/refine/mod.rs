// type_check/refine/mod.rs — 制限付き依存型の検査（dependent_types_plan.md）。
//
// 型検査（`TypeChecker`）の**後に**走る別のパス。依存型の構文（値の引数 `<|N|>`・前提条件 `{..}`・`tag`）を使うプログラムのときだけ
// 動くので、使わないコードのエラー・バイトコード・検査の時間は変わらない（目標 2・3）。
//
// - `linear`: 整数の条件の判定器（一次式・Fourier–Motzkin）。
// - `terms`: 記号の表と、記号そのものの性質（長さは 0 以上 …）。
// - `ty`: 型注釈の `<| |>` の構造。`sigs`: 関数・クラスのシグネチャの表。
// - `value` / `state`: 値ごとに分かっていることと、実行のある時点で成り立つ条件。
// - `flow`: 文を順に歩く（`eval`: 式・`calls`: 呼び出し・`effects`: 書き換え・`loops`: ループ）。

mod calls;
mod effects;
mod eval;
mod flow;
pub(crate) mod linear;
mod loops;
mod sigs;
mod state;
pub(crate) mod terms;
mod ty;
mod value;

#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod tests;
