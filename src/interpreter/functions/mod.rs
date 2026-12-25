// functions/mod.rs — 関数・ジェネレータ・オーバーロード実行サブシステムの束ね。
// 役割別サブモジュール(execution/args/overload/deepcopy/let_args)を宣言する。

mod execution;
mod args;
mod overload;
mod deepcopy;
mod let_args;

pub(crate) use execution::{has_cast_methods, note_cast_method};
pub(crate) use let_args::takes_only_let;
