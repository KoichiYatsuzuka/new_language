//! 32 ビットの整数を渡すときの符号拡張の印 `signext`（full_compile_plan.md 7-6）。
//!
//! RISC-V 64 の C の呼び出し規約では、`int`（`i32`）は渡す側が 64 ビットに符号拡張し、受け取る側はそれを当てにする。LLVM IR ではこの約束を
//! 引数と戻り値の `signext` で書く（書かなければ上の 32 ビットは何でもよい）。Rust の `extern "C"` は両側とも付けて訳されるので、生成 IR の
//! `i32` も、Rust と行き来する所に付ける:
//!
//! - コールバックの呼び出し（関数のポインタを通す `call`）の `i32` の引数。
//! - 生成した関数が返す `i32`。
//!
//! x86-64 と AArch64 の規約にこの約束は無いので、付けない（IR は今までどおり）。

use crate::build_target::Target;

/// `ir` に `signext` を付ける（相手 `target` の規約に要らなければそのまま）。
pub(in crate::partial_compiler) fn for_cpu(ir: String, target: Target) -> String {
    if target.cpu == "riscv64" { with_signext(&ir) } else { ir }
}

fn with_signext(ir: &str) -> String {
    let mut out = String::with_capacity(ir.len() + ir.len() / 32);
    for line in ir.split_inclusive('\n') {
        if line.starts_with("define ") {
            // 引数の並びの前にある `i32 @` は戻り値だけ
            out.push_str(&line.replacen(" i32 @", " signext i32 @", 1));
        } else if let Some(args) = indirect_call_args(line) {
            out.push_str(&line[..args]);
            push_args(&mut out, &line[args..]);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// `call T %f(..)` の `(` の直後の位置。名前で呼ぶ関数（`@f`）なら `None`。
fn indirect_call_args(line: &str) -> Option<usize> {
    let after = line.find("call ")? + "call ".len();
    let open = after + line[after..].find('(')?;
    let callee = line[after..open].rsplit(' ').next()?;
    callee.starts_with('%').then_some(open + 1)
}

/// 引数の並び（`(` の後から行の終わりまで）を、いちばん外の `i32` の引数に印を付けて写す。
fn push_args(out: &mut String, args: &str) {
    let (mut depth, mut start) = (0, 0);
    for (i, c) in args.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            ',' | ')' if depth == 0 => {
                let (lead, arg) = args[start..i].split_at(if start == 0 { 0 } else { ", ".len() });
                out.push_str(lead);
                match arg.strip_prefix("i32 ") {
                    Some(value) => out.extend(["i32 signext ", value]),
                    None => out.push_str(arg),
                }
                start = i;
                if c == ')' {
                    break;
                }
            }
            _ => {}
        }
    }
    out.push_str(&args[start..]);
}

#[cfg(test)]
mod tests {
    use super::with_signext;

    #[test]
    fn callbacks_and_results_are_marked() {
        let ir = "define i32 @f_tl(ptr %args, i32 %_n, ptr %out) {\n\
                  \x20 %f1 = load ptr, ptr %p1\n\
                  \x20 %r = call i64 %f1(ptr @s, i32 3, ptr getelementptr inbounds (i8, ptr @t, i32 4), i32 %n)\n\
                  \x20 %q = tail call i32 @g_impl(i32 %n)\n\
                  \x20 call void %f2(i32 1)\n\
                  \x20 ret i32 0\n}\n\
                  define internal i64 @h(i32 %a) {\n";
        let want = "define signext i32 @f_tl(ptr %args, i32 %_n, ptr %out) {\n\
                  \x20 %f1 = load ptr, ptr %p1\n\
                  \x20 %r = call i64 %f1(ptr @s, i32 signext 3, ptr getelementptr inbounds (i8, ptr @t, i32 4), i32 signext %n)\n\
                  \x20 %q = tail call i32 @g_impl(i32 %n)\n\
                  \x20 call void %f2(i32 signext 1)\n\
                  \x20 ret i32 0\n}\n\
                  define internal i64 @h(i32 %a) {\n";
        assert_eq!(with_signext(ir), want);
    }
}
