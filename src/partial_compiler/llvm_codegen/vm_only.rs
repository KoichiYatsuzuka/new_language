// llvm_codegen/vm_only.rs — 文と式は生成できても、生成コードでは VM と同じ意味にならない関数を見つけて、VM に残す。
//
// `eligible_fn`（`stmt_eligible` / `expr_eligible`）は構文だけを見る。ここは型検査の結果とモジュールの宣言を見る。1 つでも当てはまれば
// 関数ごと VM で走らせ、理由を返す（`--compile` が標準エラーに出す・黙って外さない・`FnStatus`）。
// ⚠ 全部のコードを機械語にする段（full_compile_plan.md のフェーズ 5）では、ここの理由を 1 つずつ無くす。

use super::*;
use crate::type_check::InferredType;

/// 関数を VM に残す理由。
pub(super) enum VmReason {
    /// 名前によるメソッド・関数の値の呼び出しと、Python のオブジェクトの属性・要素の宣言型を、実行時に `InferredType::from_ann` で読み戻せない（11-3）。
    /// FFI の検査の宣言型を生成コードに埋め込めないので、黙って検査を省く代わりに VM で動かす
    FfiType(String),
    /// メソッドの本体の `Self`（値・型の検査）: 生成コードは大域の名前として引く（full_compile_plan.md 2-2）
    SelfClass,
    /// 書き直した形（`forms.rs`）が持つ理由
    Form(String),
}

impl std::fmt::Display for VmReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VmReason::FfiType(t) => write!(
                f,
                "the declared type '{t}' of a call or a value from Python cannot be passed to compiled code (FFI boundary check)"
            ),
            VmReason::Form(why) => f.write_str(why),
            VmReason::SelfClass => write!(f, "it uses `Self`"),
        }
    }
}

/// モジュールの宣言から先に求めておくもの。
pub(super) struct VmOnly<'a> {
    annotations: &'a AstAnnotations,
    plain_fns: &'a HashMap<String, &'a [Param]>,
    /// モジュールの最上位の文が束縛する名前（具体化したテンプレートの名前を含む）
    declared: HashSet<String>,
    /// 書き直した形（`forms.rs`）
    forms: &'a [forms::FormSite],
}

/// `stmts`（モジュールの最上位の文）が 2 度以上 import で束縛する名前（`import a.b` の `a` のように、同じパッケージを束縛するものは除く）。
/// 文によって別のクラスを指しうるので、型の検査が引いたクラスを箇所ごとに覚えない（`GenCtx::emit_is_type`）。
pub(super) fn rebound_imports(stmts: &[Stmt]) -> HashSet<String> {
    let mut imports: HashMap<String, usize> = HashMap::new();
    for s in stmts {
        // `import a.b` と `import a.c` は同じ `a` を束縛する
        let package = matches!(s, Stmt::Import { alias: None, .. });
        crate::decl_names::each_declared_name(s, &mut |n, origin, _| {
            use crate::decl_names::DeclOrigin as O;
            if matches!(origin, O::Import | O::FromImport) {
                let k = imports.entry(n.to_string()).or_default();
                *k = if package { (*k).max(1) } else { *k + 1 };
            }
        });
    }
    imports.into_iter().filter(|(_, k)| *k > 1).map(|(n, _)| n).collect()
}

impl<'a> VmOnly<'a> {
    pub(super) fn new(
        stmts: &[Stmt],
        annotations: &'a AstAnnotations,
        plain_fns: &'a HashMap<String, &'a [Param]>,
        forms: &'a [forms::FormSite],
    ) -> Self {
        let mut declared = HashSet::new();
        for s in stmts {
            crate::decl_names::each_declared_name(s, &mut |n, _, _| {
                declared.insert(n.to_string());
            });
        }
        VmOnly { annotations, plain_fns, declared, forms }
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
        // CPython のオブジェクトを回す式の、要素の照合（5-4）
        if let Some(why) = e.node_id().and_then(|id| self.annotations.py_iter(id)).and_then(unreadable_type) {
            return Some(why);
        }
        let mut found = match e {
            Expr::Ident { name, .. } => self.in_name(name),
            Expr::IsType { type_name, .. } => self.in_type_name(type_name),
            Expr::MatchExpr { arms, .. } => self.in_arms(arms),
            // CPython のオブジェクトから読む属性（open_bugs.md の #21）・要素（5-4）の照合も宣言型を埋め込む
            Expr::Attr { node_id, .. } | Expr::Subscript { node_id, .. } => self.annotations.py_read(*node_id).and_then(unreadable_type),
            Expr::Call { func, args, node_id, .. } => {
                if let Some(site) = forms::site_index(func) {
                    // 書き直した形: 戻り値の型の照合の理由は書き直したときに求めてある
                    return self.forms[site].vm.clone().map(VmReason::Form).or_else(|| args.iter().find_map(|a| self.in_expr(a.expr())));
                }
                match func.as_ref() {
                    // メソッドの呼び出しと、名前で呼ぶ関数の値（5-4）
                    Expr::Attr { .. } | Expr::Ident { .. } if *node_id != 0 && self.may_be_foreign(func) => {
                        self.annotations.resolved_type(*node_id).filter(|d| ffi_type_needs_check(d)).and_then(unreadable_type)
                    }
                    _ => None,
                }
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
        (name == "Self").then_some(VmReason::SelfClass)
    }
}

/// `t` を実行時に `InferredType::from_ann` で読み戻せなければ、その理由。
pub(super) fn unreadable_type(t: &InferredType) -> Option<VmReason> {
    let shown = t.to_string();
    (InferredType::from_ann(&shown).as_ref() != Some(t)).then_some(VmReason::FfiType(shown))
}
