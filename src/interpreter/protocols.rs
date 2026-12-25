// interpreter/protocols.rs — 実行時の protocol の表と、値が protocol のメンバーを持つかの判定（`x is P`）。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use super::value::{ClassPtr, ClassValue};
use super::{Interpreter, Value};
use crate::ast::Stmt;
use crate::type_check::annotations::Conforming;
use crate::type_check::builtin_members::BuiltinKind;

/// protocol 1 つの定義。
#[derive(Debug, PartialEq)]
pub(crate) struct ProtocolDef {
    /// 修飾名（`m.P`・メインと組み込みは素の名前）
    name: String,
    /// 必須メンバー（フィールドとメソッド）の名前
    members: Vec<String>,
    /// 宣言したメソッドの名前と、仮引数（`self` を含む）が `mut` か。同じ名前の宣言が複数ならその数だけ
    methods: Vec<(String, Vec<bool>)>,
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

impl ProtocolDef {
    fn new(name: String, body: &[Stmt]) -> ProtocolDef {
        let members = body.iter().filter_map(|s| match s {
            Stmt::Field { name, .. } | Stmt::FnDef { name, .. } => Some(name.clone()),
            _ => None,
        });
        let methods = body.iter().filter_map(|s| match s {
            Stmt::FnDef { name, params, .. } => Some((name.clone(), params.iter().map(|p| p.mutable).collect())),
            _ => None,
        });
        ProtocolDef { name, members: members.collect(), methods: methods.collect() }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// クラス `class` のインスタンスが、必須メンバーを全部持つか。
    pub(crate) fn has_members(&self, class: &ClassValue) -> bool {
        self.members.iter().all(|m| class.has_member(m)) && !self.breaks_let(class)
    }

    /// 宣言が `let` とする引数・`self` を、クラスのメソッドが `mut` で受けるか。型検査と同じく、そのクラスは protocol を満たさない
    /// （`if r is Reader:` の後の `r.read(xs)` が `let` の値を書き換える・open_bugs.md の #48）。
    fn breaks_let(&self, class: &ClassValue) -> bool {
        let takes_more = |own: &[crate::ast::Param], declared: &[bool]| own.iter().zip(declared).any(|(p, d)| p.mutable && !d);
        self.methods.iter().any(|(name, _)| match class.methods.get(name) {
            Some(own) => own.iter().any(|f| self.methods.iter().filter(|(n, _)| n == name).all(|(_, muts)| takes_more(&f.params, muts))),
            None => false,
        })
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

    /// protocol `desc` の定義。
    pub(crate) fn protocol_def(&self, desc: &ClassPtr) -> Option<&Arc<ProtocolDef>> {
        self.protocols.defs.get(&desc.addr())
    }

    /// 値 `val` が protocol `desc` を満たすか（`x is P`・`isinstance(x, P)`）。
    pub(crate) fn is_of_protocol(&self, val: &Value, desc: &ClassPtr) -> bool {
        self.protocol_def(desc).is_some_and(|p| self.has_protocol_members(val, p))
    }

    /// クラス `class` のインスタンスが protocol `p` を満たすか（[`Self::has_protocol_members`] と同じ規則）。
    fn class_satisfies(&self, class: &ClassValue, p: &ProtocolDef) -> bool {
        let table = &self.protocols.conforming;
        // 呼ぶ側が示す条件を持つメンバーは、実行時にも見える（条件を確かめる入口がある）
        let asks = || p.members.iter().any(|m| class.checked_entry(m).is_some() || class.checked_setter(m).is_some());
        p.has_members(class)
            && (!(table.promising.contains(&p.name) || asks())
                || table.kept.get(&class.qualified_name()).is_some_and(|ps| ps.contains(&p.name)))
    }

    /// `issubclass(c, P)`: クラス（組み込みの型・CPython のクラスも）`c` の値の `isinstance(x, P)` と同じ答え。
    ///
    /// ⚠ フィールドを宣言した protocol も答える。CPython は、フィールドがインスタンスにしか無いので `TypeError` にするが、Arrow の
    ///   フィールドはクラスの本体で宣言するので、クラスだけで決まる。CPython のクラスは本体に書いた名前だけを見る。
    pub(crate) fn class_is_of_protocol(&self, c: &Value, desc: &ClassPtr) -> Result<bool, String> {
        let Some(p) = self.protocol_def(desc) else { return Ok(false) };
        let promises = self.protocols.conforming.promising.contains(&p.name);
        Ok(match c {
            Value::Class(class) => self.class_satisfies(class, p),
            Value::PyObject(h) => super::py_interop::py_class_defines(h, &p.members)? && !promises,
            Value::Type(name) => {
                !promises
                    && BuiltinKind::of_type_name(name)
                        .is_some_and(|kind| p.members.iter().all(|m| crate::type_check::builtin_members::has_member(kind, m)))
            }
            _ => false,
        })
    }

    /// 値 `val` が protocol `p` を満たすか: 必須メンバーを全部持ち、条件が関わるなら、静的に照らして満たすと分かったもの。
    pub(crate) fn has_protocol_members(&self, val: &Value, p: &ProtocolDef) -> bool {
        let promises = self.protocols.conforming.promising.contains(&p.name);
        match val {
            Value::Instance(inst) => self.class_satisfies(inst.borrow().class(), p),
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
