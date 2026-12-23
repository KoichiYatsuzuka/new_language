// llvm_codegen/module_init.rs — モジュールの初期化関数 `ar_module_body`（full_compile_plan.md 5-3・D-10）。
//
// 初期化関数は最上位の文を順に進め、文ごとにコールバック `module_stmt` を呼ぶ（`CB_MODULE_STMT`）。定義文（`fn` / `class` / `enum`）が
// 定義するときに評価する式（`crate::definition_exprs`: フィールドの既定値・`const`・`static mut`・enum の値・装飾子）は、式ごとに引数の無い
// 内部の関数 `$def{番号}` にして、その入口の並びを文と一緒に渡す。クラスや関数の値の組み立て・import・定義文でない文は、コールバックの先の
// インタープリターが行う（文は 5-4 で機械語にする）。
//
// 例: `class C:` / `n: int = limit() + 1` →
//   @_ar_defs = private constant [1 x ptr] [ptr @$def0_tl]
//   define dllexport i32 @ar_module_body(ptr %run) { .. call i32 %f(ptr %run, i32 0, ptr @_s1, i32 7, ptr @_ar_defs, i32 1) .. }
//
// ⚠ 機械語にならない式は、入口を空（`null`）にして VM に任せ、理由を `report` に出す（`FnOutcome::DefInterpreted`）。

use super::*;
use crate::definition_exprs::{definition_exprs, is_definition, leading_span, stmt_label};

/// 初期化関数の記号。
pub(super) const BODY: &str = "ar_module_body";
/// 定義の中の式の関数の記号の頭（利用者の名前には使えない文字で始める）。
const DEF_PREFIX: &str = "$def";
/// 定義の中の式で起きたエラーの、トレースバックの枠の名前（VM の最上位の文と同じ）。
const FRAME: &str = "<module>";

/// `sym` が定義の中の式の関数か（公開の入口を持たない）。
pub(super) fn is_definition_expr(sym: &str) -> bool {
    sym.starts_with(DEF_PREFIX)
}

/// 定義の中の式 1 つ。
struct DefExpr {
    /// `return <式>` だけの本体
    body: Vec<Stmt>,
    /// 機械語にならなければ、その理由
    outcome: Elig,
}

/// 最上位の文 1 つ。
struct InitStmt {
    label: String,
    /// 定義の中の式（`definition_exprs` の順）
    exprs: Vec<DefExpr>,
}

/// 初期化関数が進める最上位の文の並び。
pub(super) struct ModuleInit {
    stmts: Vec<InitStmt>,
    /// 定義文か import があるか。無ければ、関数の無いモジュールの DLL は作らない（文だけの本体は、今は全部インタープリターが走らせる・5-4）
    pub(super) has_definitions: bool,
}

impl ModuleInit {
    /// `check` は `return <式>` だけの本体を機械語にできるかの判定。
    pub(super) fn new(stmts: &[Stmt], check: impl Fn(&[Stmt]) -> Elig) -> ModuleInit {
        let init = stmts
            .iter()
            .map(|s| InitStmt {
                label: stmt_label(s),
                exprs: definition_exprs(s)
                    .into_iter()
                    .map(|e| {
                        let span = leading_span(e).unwrap_or_else(crate::token::Span::unknown);
                        let body = vec![Stmt::Return(Some(e.clone()), span)];
                        let outcome = check(&body);
                        DefExpr { body, outcome }
                    })
                    .collect(),
            })
            .collect();
        ModuleInit { stmts: init, has_definitions: stmts.iter().any(is_definition) }
    }

    /// 機械語にする式の関数。記号の番号は、機械語にならない式も数えた通し番号。
    pub(super) fn eligible_fns(&self) -> Vec<EligibleFn<'_>> {
        self.exprs()
            .enumerate()
            .filter(|(_, (_, e))| e.outcome.is_ok())
            .map(|(k, (_, e))| EligibleFn {
                symbol: format!("{DEF_PREFIX}{k}"),
                orig_name: FRAME,
                class_name: None,
                params: &[],
                return_type: None,
                body: &e.body,
                is_gen: false,
                internal: true,
            })
            .collect()
    }

    /// 式ごとの結果（`--compile` が出し、`scripts/native_coverage.ps1` が関数と別に数える）。
    pub(super) fn report(&self, report: &mut Vec<FnStatus>) {
        report.extend(self.exprs().map(|(s, e)| FnStatus {
            name: s.label.clone(),
            outcome: match &e.outcome {
                Ok(()) => FnOutcome::DefNative,
                Err(why) => FnOutcome::DefInterpreted(why.clone()),
            },
        }));
    }

    fn exprs(&self) -> impl Iterator<Item = (&InitStmt, &DefExpr)> {
        self.stmts.iter().flat_map(|s| s.exprs.iter().map(move |e| (s, e)))
    }

    /// 初期化関数と、式の入口の並び `@_ar_defs` の IR。`label_ptr` は文の名前を DLL の定数にする（`ptr @_sN`）。
    pub(super) fn body_ir(&self, mut label_ptr: impl FnMut(&str) -> String, windows: bool) -> String {
        let entries: Vec<String> = self
            .exprs()
            .enumerate()
            .map(|(k, (_, e))| if e.outcome.is_ok() { format!("ptr @{DEF_PREFIX}{k}_tl") } else { "ptr null".to_string() })
            .collect();
        let mut out = String::new();
        if !entries.is_empty() {
            out.push_str(&format!("\n@_ar_defs = private constant [{} x ptr] [{}], align 8\n", entries.len(), entries.join(", ")));
        }
        let (ret, args) = cb_sig(CB_MODULE_STMT);
        out.push_str(&format!(
            "\ndefine {}i32 @{BODY}(ptr %run) {{\nentry:\n  %cb = load ptr, ptr @CB\n  %fp = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 {CB_MODULE_STMT}\n  %f = load ptr, ptr %fp\n",
            if windows { "dllexport " } else { "" },
        ));
        let mut first = 0usize;
        for (i, s) in self.stmts.iter().enumerate() {
            let label = label_ptr(&s.label);
            let n = s.exprs.len();
            let defs = match (n, first) {
                (0, _) => "ptr null".to_string(),
                (_, 0) => "ptr @_ar_defs".to_string(),
                _ => format!("ptr getelementptr inbounds (ptr, ptr @_ar_defs, i64 {first})"),
            };
            out.push_str(&format!(
                "  %s{i} = call {ret} ({args}) %f(ptr %run, i32 {i}, {label}, i32 {}, {defs}, i32 {n})\n  %e{i} = icmp ne i32 %s{i}, 0\n  br i1 %e{i}, label %stop, label %next{i}\nnext{i}:\n",
                s.label.len(),
            ));
            first += n;
        }
        out.push_str("  ret i32 0\n");
        if !self.stmts.is_empty() {
            out.push_str("stop:\n  ret i32 1\n");
        }
        out.push_str("}\n");
        out
    }
}
