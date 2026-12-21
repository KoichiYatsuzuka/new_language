// functions/mod.rs — 関数・ジェネレータ・オーバーロード実行サブシステムの束ね。
// 役割別サブモジュール(execution/args/overload/deepcopy)を宣言する。

mod execution;
mod args;
mod overload;
mod deepcopy;

pub(crate) use execution::{has_cast_methods, note_cast_method};
