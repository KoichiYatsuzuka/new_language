// interpreter/protocols.rs — 実行時の protocol の表と、値が protocol のメンバーを持つかの判定（`x is P`）。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use super::value::{ClassPtr, ClassValue};
use super::{Interpreter, Value};
use crate::ast::Stmt;
use crate::builtin_names::is_builtin_protocol;
use crate::module_path::{split_placed, TypeHome};
use crate::type_check::annotations::Conforming;

/// protocol 1 つの定義。
#[derive(Debug, PartialEq)]
pub(crate) struct ProtocolDef {
    /// 修飾名（`m.P`・メインと組み込みは素の名前）
    name: String,
    /// 必須メンバー（フィールドとメソッド）の名前
    members: Vec<String>,
}

/// protocol の型テストが引く表。タスクへも送る。
#[derive(Debug, Clone, Default)]
pub(crate) struct Protocols {
    /// 定義した protocol。鍵は型記述子のポインタ（名前で引くと、別のモジュールの同じ名前の protocol を取り違え、`m.P` や
    /// `from m import P as Q` の書き方で引けない）
    defs: HashMap<usize, Arc<ProtocolDef>>,
    /// 前提条件・結果の約束が関わる組を、静的に照らした結果
    conforming: Arc<Conforming>,
}

impl Protocols {
    /// 定義の数（[`super::ops::type_test`] が、答えを覚えたときから増えたかを見る）。
    pub(crate) fn len(&self) -> usize {
        self.defs.len()
    }
}

impl ProtocolDef {
    fn new(name: String, body: &[Stmt]) -> ProtocolDef {
        let members = body.iter().filter_map(|s| match s {
            Stmt::Field { name, .. } | Stmt::FnDef { name, .. } => Some(name.clone()),
            _ => None,
        });
        ProtocolDef { name, members: members.collect() }
    }

    /// クラス `class` のインスタンスが、必須メンバーを全部持つか。
    pub(crate) fn has_members(&self, class: &ClassValue) -> bool {
        self.members.iter().all(|m| class.field_index.contains_key(m.as_str()) || class.methods.contains_key(m))
    }
}

/// 組み込みの protocol（`builtins.ars` の `Iterable` / `Sized` …・pandas_import_plan.md の 6-7）の表。型検査と同じ宣言を読む。
pub(super) fn builtin_protocols() -> Arc<Protocols> {
    static TABLE: OnceLock<Arc<Protocols>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let decls = crate::type_check::builtins::type_decls();
        let defs = decls.iter().filter_map(|s| match s {
            Stmt::ProtocolDef { name, body, .. } => {
                Some((ClassPtr::builtin_trait(name, true).addr(), Arc::new(ProtocolDef::new(name.clone(), body))))
            }
            _ => None,
        });
        Arc::new(Protocols { defs: defs.collect(), conforming: Arc::default() })
    });
    Arc::clone(table)
}

impl Interpreter {
    /// protocol の定義 `desc` を表に足す。
    pub(crate) fn define_protocol(&mut self, desc: ClassPtr, body: &[Stmt]) {
        let name = match self.global_module_names.get(self.cur_globals as usize).and_then(|m| m.as_deref()) {
            Some(m) => format!("{m}.{}", desc.name()),
            None => desc.name().to_string(),
        };
        Arc::make_mut(&mut self.protocols).defs.insert(desc.addr(), Arc::new(ProtocolDef::new(name, body)));
    }

    /// 型検査が条件まで照らした表を据える。
    pub(super) fn set_conforming(&mut self, table: Arc<Conforming>) {
        Arc::make_mut(&mut self.protocols).conforming = table;
    }

    /// 型の名前 `name`（`m.P` も）が、ここで protocol に束縛されていれば、その定義。
    /// ⚠ 今の大域だけを引く（protocol とその `import` は最上位にしか書けない・`names_another_class` と同じ理由）。
    pub(crate) fn protocol_named(&self, name: &str) -> Option<&Arc<ProtocolDef>> {
        let desc = if let Some((TypeHome::Builtin, bare)) = split_placed(name) {
            // 型引数に付けた、組み込みの protocol（`__builtins__.Sized`・`meta_expand/type_homes.rs`）
            ClassPtr::builtin_trait(is_builtin_protocol(bare).then_some(bare)?, true)
        } else if name.contains('.') {
            match self.dotted_value(name)? {
                Value::Protocol(desc) => desc,
                _ => return None,
            }
        } else {
            self.global_var(name)?.with_value(|v| match v {
                Value::Protocol(desc) => Some(desc.clone()),
                _ => None,
            })?
        };
        self.protocols.defs.get(&desc.addr())
    }

    /// 値 `val` が protocol `desc` を満たすか（`isinstance(x, P)`・値として受け取った protocol なので名前では引かない）。
    pub(crate) fn is_of_protocol(&self, val: &Value, desc: &ClassPtr) -> bool {
        self.protocols.defs.get(&desc.addr()).is_some_and(|p| self.has_protocol_members(val, p))
    }

    /// 値 `val` が protocol `p` を満たすか: 必須メンバーを全部持ち、条件が関わるなら、静的に照らして満たすと分かったもの。
    pub(crate) fn has_protocol_members(&self, val: &Value, p: &ProtocolDef) -> bool {
        let table = &self.protocols.conforming;
        let promises = table.promising.contains(&p.name);
        match val {
            Value::Instance(inst) => {
                let inst = inst.borrow();
                let class = inst.class();
                // 呼ぶ側が示す条件を持つメンバーは、実行時にも見える（条件を確かめる入口がある）
                let asks = || p.members.iter().any(|m| class.checked_entry(m).is_some() || class.checked_setter(m).is_some());
                p.has_members(class) && (!(promises || asks()) || table.kept.get(&class.qualified_name()).is_some_and(|ps| ps.contains(&p.name)))
            }
            // 組み込みの値と CPython のオブジェクトのメソッドは、結果の約束をしない
            _ if promises => false,
            // CPython のオブジェクトは CPython 3.12 の `isinstance(x, Protocol)` と同じく、属性を静的に引く（6-6）
            Value::PyObject(h) => p.members.iter().all(|m| super::py_interop::py_has_static_attr(h, m)),
            // 組み込みの値は組み込みの表で見る（`[1, 2] is HasLen` は真・6-6）
            _ => Self::builtin_kind_of_value(val)
                .is_some_and(|kind| p.members.iter().all(|m| crate::type_check::builtin_members::has_member(kind, m))),
        }
    }
}
