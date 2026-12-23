// llvm_codegen/vm_only.rs — 文と式は生成できても、生成コードでは VM と同じ意味にならない関数を見つけて、VM に残す。
//
// `eligible_fn`（`stmt_eligible` / `expr_eligible`）は構文だけを見る。ここは型検査の結果とモジュールの宣言を見る。1 つでも当てはまれば
// 関数ごと VM で走らせ、理由を返す（`--compile` が標準エラーに出す・黙って外さない・`FnStatus`）。
// ⚠ 全部のコードを機械語にする段（full_compile_plan.md のフェーズ 5）では、ここの理由を 1 つずつ無くす。

use super::*;
use crate::type_check::InferredType;

/// 関数を VM に残す理由。
enum VmReason {
    /// 名前によるメソッド・関数の値の呼び出しと、Python のオブジェクトの属性・要素の宣言型を、実行時に `InferredType::from_ann` で読み戻せない（11-3）。
    /// FFI の検査の宣言型を生成コードに埋め込めないので、黙って検査を省く代わりに VM で動かす
    FfiType(String),
    /// `new_type` の値を親の型の値として入れる式（型検査の `as_base` のフラグ・2-9）: 生成コードは値の部分を取り出さない
    NewTypeAsBase,
    /// `if r.is_OK():` で絞り込んだ `Result` の読み（open_bugs.md #31）: 生成コードは中の値を取り出さない
    ResultInner,
    /// `uint` を `int` にしてから使う式（open_bugs.md #1）: 生成コードは変換しない
    UintToInt,
    /// メソッドの本体の `Self`（値・型の検査）: 生成コードは大域の名前として引く（full_compile_plan.md 2-2）
    SelfClass,
    /// `let` の仮引数へ渡すときに `__cast__[T]` を呼ぶ引数（クラスの名前）: 直接呼び出しは変換しない（同）
    ImplicitCast(String),
    /// モジュールの中で 2 度以上 import し直す名前: 型の検査・クラスの箇所のセルが、束縛し直す前の答えを覚えている（同）
    ReboundImport(String),
    /// このモジュールの宣言に無いテンプレートの具体化（import したテンプレートの `Holder[int]`）: 具体化の名前が大域に無い（同）
    ImportedTemplate(String),
}

impl std::fmt::Display for VmReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VmReason::FfiType(t) => write!(
                f,
                "the declared type '{t}' of a call or a value from Python cannot be passed to compiled code (FFI boundary check)"
            ),
            VmReason::NewTypeAsBase => write!(f, "it stores a new_type value into a list of its base type"),
            VmReason::ResultInner => write!(f, "it reads the value inside a Result narrowed by is_OK() / is_ERR()"),
            VmReason::UintToInt => write!(f, "it uses a uint value as an int"),
            VmReason::SelfClass => write!(f, "it uses `Self`"),
            VmReason::ImplicitCast(c) => write!(f, "it passes a '{c}' that may be converted by `__cast__`"),
            VmReason::ReboundImport(n) => write!(f, "it uses '{n}', which the module imports more than once"),
            VmReason::ImportedTemplate(n) => write!(f, "it uses '{n}', an instance of an imported template"),
        }
    }
}

/// モジュールの宣言から先に求めておくもの。
pub(super) struct VmOnly<'a> {
    annotations: &'a AstAnnotations,
    plain_fns: &'a HashMap<String, &'a [Param]>,
    /// モジュールの最上位の文が束縛する名前（具体化したテンプレートの名前を含む）
    declared: HashSet<String>,
    /// 2 度以上 import で束縛する名前（`import a.b` の `a` のように、同じパッケージを束縛するものは除く）
    rebound: HashSet<String>,
}

impl<'a> VmOnly<'a> {
    pub(super) fn new(stmts: &[Stmt], annotations: &'a AstAnnotations, plain_fns: &'a HashMap<String, &'a [Param]>) -> Self {
        let mut declared = HashSet::new();
        let mut imports: HashMap<String, usize> = HashMap::new();
        for s in stmts {
            // `import a.b` と `import a.c` は同じ `a` を束縛する
            let package = matches!(s, Stmt::Import { alias: None, .. });
            crate::decl_names::each_declared_name(s, &mut |n, origin, _| {
                use crate::decl_names::DeclOrigin as O;
                declared.insert(n.to_string());
                if matches!(origin, O::Import | O::FromImport) {
                    let k = imports.entry(n.to_string()).or_default();
                    *k = if package { (*k).max(1) } else { *k + 1 };
                }
            });
        }
        let rebound = imports.into_iter().filter(|(_, k)| *k > 1).map(|(n, _)| n).collect();
        VmOnly { annotations, plain_fns, declared, rebound }
    }

    /// 関数 `e` を生成してよいか。VM に残すなら理由（呼ぶ側が [`FnStatus`] に入れ、`--compile` が出す・full_compile_plan.md 5-1）。
    pub(super) fn check(&self, e: &EligibleFn<'_>) -> Elig {
        self.check_body(e.body)
    }

    /// [`Self::check`] の、本体だけの版（最上位の文の部分・`module_init.rs`）。
    pub(super) fn check_body(&self, body: &[Stmt]) -> Elig {
        match self.in_body(body) {
            None => Ok(()),
            Some(why) => Err(why.to_string()),
        }
    }

    fn in_body(&self, body: &[Stmt]) -> Option<VmReason> {
        use crate::stmt_walk::StmtPart;
        for s in body {
            // `uint` の変数への複合代入（`u += 1`・文のフラグ）
            if matches!(s, Stmt::CompoundAssign { node_id, .. } if self.annotations.is_uint_to_int(*node_id)) {
                return Some(VmReason::UintToInt);
            }
            let mut found = match s {
                Stmt::Match { arms, .. } => self.in_arms(arms),
                _ => None,
            };
            crate::stmt_walk::each_subpart(s, &mut |part| {
                if found.is_some() {
                    return;
                }
                found = match part {
                    StmtPart::Expr(x) | StmtPart::MatchPattern(x) => self.in_expr(x),
                    StmtPart::Control(b) => self.in_body(b),
                    // 入れ子の関数の本体は、その関数だけを VM で走らせられる（`lift.rs` が別に判定する）。ただし `Self` は、直接の呼び出しで
                    // 走る外のメソッドの間はクラスの文脈を作らないので、VM の本体でも引けない
                    StmtPart::FnBody { body: b, .. } | StmtPart::GenBody(b) => lift::body_mentions(b, "Self").then_some(VmReason::SelfClass),
                    StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => None,
                    // 別の関数・クラス・モジュール・async の本体はこの関数の生成コードではない（コンパイルの対象外）
                    StmtPart::TypeBody(_)
                    | StmtPart::ProtocolBody(_)
                    | StmtPart::ModuleBody(_)
                    | StmtPart::AsyncBody(_) => None,
                };
            });
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// 呼ぶ相手 `func` が外部言語の関数の値でありうるか。このモジュールの関数と、組み込み（どこにも束縛が無い名前・`Err(..)` など）は違う。
    fn may_be_foreign(&self, func: &Expr) -> bool {
        match func {
            Expr::Ident { name, res, .. } => {
                let builtin = matches!(res, Resolution::Unresolved) && !self.declared.contains(name);
                !builtin && !self.plain_fns.contains_key(name)
            }
            _ => true,
        }
    }

    fn in_expr(&self, e: &Expr) -> Option<VmReason> {
        use crate::expr_walk::SubPart;
        if e.node_id().is_some_and(|id| self.annotations.is_as_base(id)) {
            return Some(VmReason::NewTypeAsBase);
        }
        // CPython のオブジェクトを回す式の、要素の照合（5-4）
        if let Some(why) = e.node_id().and_then(|id| self.annotations.py_iter(id)).and_then(unreadable_type) {
            return Some(why);
        }
        if e.result_inner().is_some() {
            return Some(VmReason::ResultInner);
        }
        if e.node_id().is_some_and(|id| self.annotations.is_uint_to_int(id)) {
            return Some(VmReason::UintToInt);
        }
        let mut found = match e {
            Expr::Ident { name, .. } => self.in_name(name),
            Expr::IsType { type_name, .. } => self.in_type_name(type_name),
            Expr::MatchExpr { arms, .. } => self.in_arms(arms),
            Expr::TemplateInstantiate { .. } => match template_instance_ident(e) {
                Some(Expr::Ident { name, .. }) if !self.declared.contains(&name) => Some(VmReason::ImportedTemplate(name)),
                _ => None,
            },
            // CPython のオブジェクトから読む属性（open_bugs.md の #21）・要素（5-4）の照合も宣言型を埋め込む
            Expr::Attr { node_id, .. } | Expr::Subscript { node_id, .. } => self.annotations.py_read(*node_id).and_then(unreadable_type),
            Expr::Call { func, args, node_id, .. } => {
                let ffi = match func.as_ref() {
                    // メソッドの呼び出しと、名前で呼ぶ関数の値（5-4）
                    Expr::Attr { .. } | Expr::Ident { .. } if *node_id != 0 && self.may_be_foreign(func) => {
                        self.annotations.resolved_type(*node_id).filter(|d| ffi_type_needs_check(d)).and_then(unreadable_type)
                    }
                    _ => None,
                };
                ffi.or_else(|| self.in_args(func, args))
            }
            _ => None,
        };
        crate::expr_walk::each_subpart(e, &mut |part| {
            if found.is_some() {
                return;
            }
            found = match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => self.in_expr(x),
                SubPart::Body(b) => self.in_body(b),
                SubPart::ForTarget(_) => None,
            };
        });
        found
    }

    fn in_arms(&self, arms: &[crate::ast::MatchArm]) -> Option<VmReason> {
        arms.iter().find_map(|a| match &a.pattern {
            MatchPattern::IsType(t) => self.in_type_name(t),
            MatchPattern::Case(_) => None,
        })
    }

    /// 型の検査の名前（`Same`・`t.Same`・`Box[int]`）が指す、いちばん左の名前。
    fn in_type_name(&self, t: &str) -> Option<VmReason> {
        self.in_name(t.split(['.', '[']).next().unwrap_or(t).trim())
    }

    fn in_name(&self, name: &str) -> Option<VmReason> {
        match name {
            "Self" => Some(VmReason::SelfClass),
            n if self.rebound.contains(n) => Some(VmReason::ReboundImport(n.to_string())),
            _ => None,
        }
    }

    /// `func(args)` の引数に、束縛のときに `__cast__[T]` を呼びうるもの（`__cast__` を持つクラスのインスタンス）があるか。
    /// 組み込みは変換しない。このモジュールの関数の、同じクラスで宣言した仮引数も変換しない（ほかは宣言を見ずに、ありうるとする）。
    fn in_args(&self, func: &Expr, args: &[CallArg]) -> Option<VmReason> {
        let callee = ident_name(func);
        if callee.is_some_and(|n| crate::vm::compiler::VM_BUILTIN_NAMES.contains(&n) && !self.declared.contains(n)) {
            return None;
        }
        let params = callee.and_then(|n| self.plain_fns.get(n));
        args.iter().enumerate().find_map(|(i, a)| {
            let class = match annotatable_node_id(a.expr()).and_then(|id| self.annotations.resolved_type(id))? {
                InferredType::NamedInstance(c) if self.annotations.has_cast_methods(c) => c,
                _ => return None,
            };
            let same = |p: &Param| p.mutable || p.type_ann.as_deref() == Some(class.as_str());
            match (a, params) {
                (CallArg::Positional(_), Some(ps)) if ps.get(i).is_some_and(same) => None,
                _ => Some(VmReason::ImplicitCast(class.clone())),
            }
        })
    }
}

/// `t` を実行時に `InferredType::from_ann` で読み戻せなければ、その理由。
fn unreadable_type(t: &InferredType) -> Option<VmReason> {
    let shown = t.to_string();
    (InferredType::from_ann(&shown).as_ref() != Some(t)).then_some(VmReason::FfiType(shown))
}
