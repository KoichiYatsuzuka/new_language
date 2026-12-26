// llvm_codegen/module_init.rs — モジュールの初期化関数 `ar_module_body`（full_compile_plan.md 5-3・5-4・D-10・D-11）。
//
// 初期化関数は最上位の文を順に進め、文ごとにコールバック `module_stmt` を呼ぶ（`CB_MODULE_STMT`）。文の機械語にする部分
// （`crate::toplevel_code`）は、部分ごとに引数の無い内部の関数 `$top{番号}` にして、その入口の並びを文と一緒に渡す:
// - 定義文（`fn` / `class` / `enum`）: 定義するときに評価する式（`const` / `static mut` の値・enum の値・装飾子）ごとに 1 つ
// - 変数の宣言（`let` / `mut` / `const`）: 右辺を計算して返す関数 1 つ。束縛はコールバックの先のインタープリターが行う
// - ほかの文: 文の全体を走らせる関数 1 つ
// クラスや関数の値の組み立てと import は、コールバックの先のインタープリターが行う。
//
// 例: `class C:` / `const N: int = limit() + 1` →
//   @_ar_tops = private constant [1 x ptr] [ptr @$top0_tl]
//   define dllexport i32 @ar_module_body(ptr %run) { .. call i32 %f(ptr %run, i32 0, ptr @_s1, i32 7, ptr @_ar_tops, i32 1) .. }
//
// ⚠ 機械語にならない部分は、入口を空（`null`）にして VM に任せ、理由を `report` に出す（`FnOutcome::DefInterpreted` / `TopInterpreted`）。

use super::*;
use crate::toplevel_code::{is_package_import, leading_span, stmt_label, toplevel_code, ToplevelCode};
use std::borrow::Cow;

/// 初期化関数の記号。
pub(super) const BODY: &str = "ar_module_body";
/// 最上位の文の部分の関数の記号の頭（利用者の名前には使えない文字で始める）。
const TOP_PREFIX: &str = "$top";
/// 最上位の文で起きたエラーの、トレースバックの枠の名前（VM の最上位の文と同じ）。
pub(super) const FRAME: &str = "<module>";

/// `k` 番目の部分の関数の記号。
pub(super) fn part_symbol(k: usize) -> String {
    format!("{TOP_PREFIX}{k}")
}

/// `sym` が最上位の文の部分の関数か（公開の入口を持たない）。
pub(super) fn is_toplevel_part(sym: &str) -> bool {
    sym.starts_with(TOP_PREFIX)
}

/// 関数 1 つにする、最上位の文の部分。
struct Part<'s> {
    /// 式の部分は `return <式>` だけの本体、文の全体はその文
    body: Cow<'s, [Stmt]>,
    /// 式の部分なら、写す前の式
    original: Option<&'s Expr>,
}

/// 最上位の文 1 つ。
struct InitStmt<'s> {
    label: String,
    /// 定義文か（表示の種類を分ける）
    definition: bool,
    /// 機械語にする部分（`toplevel_code` の順）
    parts: Vec<Part<'s>>,
}

/// 初期化関数が進める最上位の文の並び。
pub(super) struct ModuleInit<'s> {
    stmts: Vec<InitStmt<'s>>,
}

impl<'s> ModuleInit<'s> {
    pub(super) fn new(stmts: &'s [Stmt]) -> ModuleInit<'s> {
        // 値を返す関数。エラーの位置は、宣言なら文、定義の中の式なら式の始まり（VM と同じ）
        let value = |e: &'s Expr, span: Option<crate::token::Span>| Part {
            body: Cow::Owned(vec![Stmt::Return(Some(e.clone()), span.unwrap_or_else(crate::token::Span::unknown))]),
            original: Some(e),
        };
        let whole = crate::module_path::in_program_module();
        let stmts = stmts
            .iter()
            .filter(|s| !is_package_import(s) && (whole || !crate::nested_templates::is_instance_helper(s)))
            .map(|s| {
                let code = toplevel_code(s);
                InitStmt {
                    label: stmt_label(s),
                    definition: matches!(code, ToplevelCode::Definition(_)),
                    parts: match code {
                        ToplevelCode::Definition(exprs) => exprs.into_iter().map(|e| value(e, leading_span(e))).collect(),
                        ToplevelCode::Declaration(e) => vec![value(e, s.position().cloned())],
                        ToplevelCode::Statement => vec![Part { body: Cow::Borrowed(std::slice::from_ref(s)), original: None }],
                    },
                }
            })
            .collect();
        ModuleInit { stmts }
    }

    /// 最上位の文が 1 つも無いか（DLL を作る理由が無い）。
    pub(super) fn is_empty(&self) -> bool {
        self.stmts.is_empty()
    }

    /// 部分の本体（通し番号の順）。
    pub(super) fn bodies(&self) -> impl Iterator<Item = &[Stmt]> {
        self.parts().map(|(_, p)| &*p.body)
    }

    /// 式を写した部分の、(写す前の式, 本体)。
    pub(super) fn copies(&self) -> impl Iterator<Item = (&'s Expr, &[Stmt])> {
        self.parts().filter_map(|(_, p)| Some((p.original?, &*p.body)))
    }

    /// 機械語にする部分の関数と、その番号。番号は機械語にならない部分も数えた通し番号で、`ok` は番号ごとの判定。
    pub(super) fn eligible_fns(&self, ok: &[Elig]) -> Vec<(usize, EligibleFn<'_>)> {
        self.bodies()
            .enumerate()
            .filter(|(k, _)| ok[*k].is_ok())
            .map(|(k, body)| {
                let e = EligibleFn {
                    symbol: part_symbol(k),
                    orig_name: FRAME,
                    class_name: None,
                    params: &[],
                    return_type: None,
                    body,
                    is_gen: false,
                    internal: true,
                };
                (k, e)
            })
            .collect()
    }

    /// 部分ごとの結果（`--compile` が出し、`scripts/native_coverage.ps1` が関数と別に数える）。
    pub(super) fn report(&self, ok: &[Elig], frames: &[Result<Option<lift::Frame>, String>], report: &mut Vec<FnStatus>) {
        for (k, (s, _)) in self.parts().enumerate() {
            let outcome = match (&ok[k], s.definition) {
                (Ok(()), true) => FnOutcome::DefNative,
                (Err(why), true) => FnOutcome::DefInterpreted(why.clone()),
                (Ok(()), false) => FnOutcome::TopNative,
                (Err(why), false) => FnOutcome::TopInterpreted(why.clone()),
            };
            report.push(FnStatus { name: s.label.clone(), outcome });
            if ok[k].is_ok() {
                report_nested(&s.label, frames[k].as_ref().ok().and_then(Option::as_ref), report);
            }
        }
    }

    fn parts(&self) -> impl Iterator<Item = (&InitStmt<'s>, &Part<'s>)> {
        self.stmts.iter().flat_map(|s| s.parts.iter().map(move |e| (s, e)))
    }

    /// 初期化関数と、部分の入口の並び `@_ar_tops` の IR。`label_ptr` は文の名前を DLL の定数にする（`ptr @_sN`）。
    pub(super) fn body_ir(&self, ok: &[Elig], mut label_ptr: impl FnMut(&str) -> String, windows: bool) -> String {
        let entries: Vec<String> =
            ok.iter().enumerate().map(|(k, o)| if o.is_ok() { format!("ptr @{}_tl", part_symbol(k)) } else { "ptr null".to_string() }).collect();
        let mut out = String::new();
        if !entries.is_empty() {
            out.push_str(&format!("\n@_ar_tops = private constant [{} x ptr] [{}], align 8\n", entries.len(), entries.join(", ")));
        }
        let (ret, args) = cb_sig(CB_MODULE_STMT);
        out.push_str(&format!(
            "\ndefine {}i32 @{BODY}(ptr %run) {{\nentry:\n  %cb = load ptr, ptr @CB\n  %fp = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 {CB_MODULE_STMT}\n  %f = load ptr, ptr %fp\n",
            if windows { "dllexport " } else { "" },
        ));
        let mut first = 0usize;
        for (i, s) in self.stmts.iter().enumerate() {
            let label = label_ptr(&s.label);
            let n = s.parts.len();
            let tops = match (n, first) {
                (0, _) => "ptr null".to_string(),
                (_, 0) => "ptr @_ar_tops".to_string(),
                _ => format!("ptr getelementptr inbounds (ptr, ptr @_ar_tops, i64 {first})"),
            };
            out.push_str(&format!(
                "  %s{i} = call {ret} ({args}) %f(ptr %run, i32 {i}, {label}, i32 {}, {tops}, i32 {n})\n  %e{i} = icmp ne i32 %s{i}, 0\n  br i1 %e{i}, label %stop, label %next{i}\nnext{i}:\n",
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
