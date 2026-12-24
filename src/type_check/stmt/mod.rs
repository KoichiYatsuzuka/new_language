// stmt/mod.rs — 文の静的型検査サブシステムのモジュール束ね。
// 役割別サブモジュール(check/resolve/protocol)を宣言する。

pub(in crate::type_check) mod check;
mod modules;
mod resolve;
pub(super) mod protocol;
