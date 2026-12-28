// value/mod.rs — インタープリタが扱う実行時値の型定義サブシステムの束ね。
// 役割別サブモジュールを宣言し、全公開型を再エクスポートする（`interpreter` からは
// `pub use value::*` で従来どおり参照可能）。

mod core;
mod exceptions;
mod callables;
mod init_calc;
mod instance;
mod inst_ref;
mod coll_ref;
mod sh_rc;
mod share_mark;
mod copy_flat;
mod thread_classes;
mod thread_values;
mod thread_owned;
mod class_ptr;
mod list_data;
mod dict_table;
mod tagged_slot;
mod collections;
mod objects;
mod native;
mod ptr;
mod flat;
mod meta;
mod meta_projection;
mod meta_instance;
// 生成コードが持つポインタの種類と、ポインタと参照の行き来（object_memory_plan.md 3-9）
pub mod owned_addr;
pub use core::*;
pub use meta::*;
pub use meta_projection::*;
pub(crate) use meta_instance::class_info;
pub use exceptions::*;
pub use callables::*;
pub use init_calc::*;
pub use instance::*;
pub use inst_ref::*;
pub use coll_ref::*;
pub use sh_rc::*;
pub(crate) use copy_flat::{copy_flat, CopyRules};
pub use thread_values::{PtRef, ThreadCopy};
pub use thread_owned::{AsyncMgrRef, EventLoopRef, FileRef, FlatListRef, GenRef, SignalRef};
pub(crate) use thread_owned::{check_owner, owned_elsewhere};
pub(crate) use thread_classes::register_task_classes;
pub(crate) use thread_classes::hold as hold_thread_class;
pub(crate) use thread_classes::{clear_own_statics, own_class, own_classes, own_new_types, register_classes, renew_spare};
pub use class_ptr::*;
pub use list_data::*;
pub(crate) use tagged_slot::TaggedRun;
pub(crate) use tagged_slot::{
    drop_parts as drop_tagged_parts, tag as tagged_tag, view as view_tagged, write as write_tagged, write_light as write_light_tagged,
};
pub use collections::*;
pub use objects::*;
pub use native::*;
pub use ptr::*;
pub use flat::*;
