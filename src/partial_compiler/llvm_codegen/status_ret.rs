// llvm_codegen/status_ret.rs — モジュールの中の関数が `{状態, 中身}` を返す（object_memory_plan.md D-7・4-1 の ⅰ）。
//
// 内部の変種（`_impl` / `_pre` / `_own` / `_str` / `_tup` / `_fast` / `_blk`）は、今までの戻り値の型 `T` を `{ i64, T }` にして返す:
// - 状態 0 = 成功（中身は今までの値）・1 = 例外（中身は今までのフラグの値: `float` は `0.0`・ほかは `TL_EXCEPTION`・`_own` は (null, -2)）。
//   中身を今までと同じにしておくので、状態を見ない呼ぶ側（`_tl` などの公開の入口・インタープリターはスレッドの状態を見る）の動作は変わらない
// - 本体は今までどおり `ret T v` を出し、例外で抜ける戻りだけ行末に [`EXC_RET_MARK`]（LLVM のコメント）を付ける（`GenCtx::ret_exc`）。
//   定義を出すときに [`wrap_status_rets`] が `ret` の行を組の形に書き換える（包まない本体〔`gen` の `_impl`〕ではコメントのまま残る）
// - 呼ぶ側（[`GenCtx::call_status`]）は組から状態と中身を取り出し、呼ばれた側が例外を出しうるなら状態で分岐する（`check_exc_after_call`）。
//   ⚠ 以前は、呼んだ後にスレッドの「エラーが積まれている」フラグをポインタから読み、あふれでだけエラーになる関数は戻り値が -2 / 0.0 かを比べていた
//
// コールバックが積んだエラー（known_bugs.md #38: 生成コードは続きを走り、普通に戻る）は状態に出ない。`try` の中でそれを確かめるのは今までどおりフラグを
// 読む（4-3 でコールバックも状態を返すまで）。

use super::*;

/// 例外で抜ける `ret` の行末の印（[`GenCtx::ret_exc`] が付け、[`wrap_status_rets`] が状態 1 にする）。
pub(super) const EXC_RET_MARK: &str = " ; exc-ret";

/// 内部の変種の戻り値の型: 今までの戻り値の型 `t` に状態を足した組。
///
/// 例: `st_ty("double")` は `"{ i64, double }"`
pub(super) fn st_ty(t: &str) -> String {
    format!("{{ i64, {t} }}")
}

/// 本体 `body` の `ret {t} ..` の行を `{ i64, t }` の組を返す形に書き換える。行末に [`EXC_RET_MARK`] があれば状態 1、無ければ 0。
///
/// 例: `wrap_status_rets("  ret i64 %_r3\n", "i64")` は
/// `"  %_stw0 = insertvalue { i64, i64 } { i64 0, i64 undef }, i64 %_r3, 1\n  ret { i64, i64 } %_stw0\n"`
pub(super) fn wrap_status_rets(body: &str, t: &str) -> String {
    let prefix = format!("  ret {t} ");
    let st = st_ty(t);
    let mut out = String::with_capacity(body.len() + 256);
    let mut k = 0usize;
    for line in body.split_inclusive('\n') {
        let Some(rest) = line.strip_prefix(&prefix) else {
            out.push_str(line);
            continue;
        };
        let rest = rest.trim_end();
        let (v, status) = match rest.strip_suffix(EXC_RET_MARK) {
            Some(v) => (v.trim_end(), 1),
            None => (rest, 0),
        };
        out.push_str(&format!(
            "  %_stw{k} = insertvalue {st} {{ i64 {status}, {t} undef }}, {t} {v}, 1\n  ret {st} %_stw{k}\n"
        ));
        k += 1;
    }
    out
}

impl GenCtx<'_> {
    /// 例外で抜ける戻り: 今までのフラグの値（`float` は `0.0`・ほかは `TL_EXCEPTION`・`_own` は (null, -2)）を返し、`ret` の行に
    /// [`EXC_RET_MARK`] を付ける。
    pub(super) fn ret_exc(&mut self) {
        if self.terminated {
            return;
        }
        if self.current_fn_ret == Ty::Float && self.own_ret.is_none() {
            self.ec("ret double 0.0");
            self.terminated = true;
        } else {
            self.ret_handle("-2");
        }
        // いま出した `ret` の行（最後の行）に印を付ける
        if self.code_buf.ends_with('\n') {
            self.code_buf.pop();
            self.code_buf.push_str(EXC_RET_MARK);
            self.code_buf.push('\n');
        }
    }

    /// 内部の変種 `callee(args)`（今までの戻り値の型 `t`）を呼び、(状態, 中身) のレジスタを返す。
    ///
    /// 例: `call_status("i64", "@f_impl(i64 %_r1)")` は `%_r2 = call { i64, i64 } @f_impl(i64 %_r1)` と、状態（`%_r3`）・中身（`%_r4`）の
    /// `extractvalue` を出す
    pub(super) fn call_status(&mut self, t: &str, call: &str) -> (String, String) {
        let st = st_ty(t);
        let (pair, s, v) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{pair} = call {st} {call}"));
        self.ec(&format!("{s} = extractvalue {st} {pair}, 0"));
        self.ec(&format!("{v} = extractvalue {st} {pair}, 1"));
        (s, v)
    }
}

/// 包み（`_impl` が `_pre` を呼ぶ・公開の入口）の中で、内部の変種を呼んで状態と中身を取り出す行（レジスタは `%{tag}_s` / `%{tag}`）。
///
/// 例: `status_call_lines("%_raw", "i64", "@f_impl(i64 %_v0)")` は
/// `"  %_raw_p = call { i64, i64 } @f_impl(i64 %_v0)\n  %_raw_s = extractvalue { i64, i64 } %_raw_p, 0\n  %_raw = extractvalue { i64, i64 } %_raw_p, 1\n"`
pub(super) fn status_call_lines(tag: &str, t: &str, call: &str) -> String {
    let st = st_ty(t);
    format!("  {tag}_p = call {st} {call}\n  {tag}_s = extractvalue {st} {tag}_p, 0\n  {tag} = extractvalue {st} {tag}_p, 1\n")
}

/// 包みの戻り: 状態 `s` と中身 `v`（型 `t`）の組を返す行。
///
/// 例: `status_ret_lines("%_o_s", "i64", "%_r")` は `"  %_sr = insertvalue { i64, i64 } undef, i64 %_o_s, 0\n  %_sr1 = insertvalue .. 1\n  ret { i64, i64 } %_sr1\n"`
pub(super) fn status_ret_lines(s: &str, t: &str, v: &str) -> String {
    let st = st_ty(t);
    format!("  %_sr = insertvalue {st} undef, i64 {s}, 0\n  %_sr1 = insertvalue {st} %_sr, {t} {v}, 1\n  ret {st} %_sr1\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_plain_and_exception_returns() {
        let body = "  %_r1 = add i64 1, 2\n  ret i64 %_r1\n_bb0:\n  ret i64 -2 ; exc-ret\n  ret double 0.0\n";
        let w = wrap_status_rets(body, "i64");
        assert!(w.contains("  %_stw0 = insertvalue { i64, i64 } { i64 0, i64 undef }, i64 %_r1, 1\n  ret { i64, i64 } %_stw0\n"), "{w}");
        assert!(w.contains("  %_stw1 = insertvalue { i64, i64 } { i64 1, i64 undef }, i64 -2, 1\n  ret { i64, i64 } %_stw1\n"), "{w}");
        // 型の違う `ret` は触らない
        assert!(w.contains("  ret double 0.0\n"), "{w}");
    }

    #[test]
    fn wraps_pair_returns() {
        let w = wrap_status_rets("  ret { ptr, i64 } %_r9 ; exc-ret\n", "{ ptr, i64 }");
        assert_eq!(
            w,
            "  %_stw0 = insertvalue { i64, { ptr, i64 } } { i64 1, { ptr, i64 } undef }, { ptr, i64 } %_r9, 1\n  ret { i64, { ptr, i64 } } %_stw0\n"
        );
    }
}
