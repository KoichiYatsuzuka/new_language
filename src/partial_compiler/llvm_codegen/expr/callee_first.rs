// llvm_codegen/expr/callee_first.rs — 呼び先を引数より先に評価する（VM・CPython と同じ順）。
//
// 呼び出しの経路（`calls.rs`・`methods.rs`・`dispatch.rs` など）はどれも引数 → レシーバの順に式を評価する。呼び先に呼び出しがあり、引数にも
// 呼び出しがあると、その順が副作用で見える。例:
//
//     pick("callee")(say("arg"))      # callee, arg の順に出るはずが arg, callee と出ていた
//     mk().f(say("arg"))
//
// 引数の呼び出しが、レシーバの変数・フィールドに別の値を入れうるとき（`self.xs.append(self.next())`・`rebinds.rs`）も同じ。
//
// そのときだけ、呼び先（メソッドの呼び出しならレシーバ）を先に評価して `callee_vals` に置く。経路が後で同じ式を `gen_expr` に渡したら、
// 評価し直さずに置いた値を返す。どの経路にも、式を渡す順のほかは手を入れない。

use super::*;
use crate::expr_walk::SubPart;

/// 先に評価した呼び先: 式のポインタ・値・`gen_expr` が使ったか。
pub(in crate::partial_compiler::llvm_codegen) struct CalleeVal {
    key: usize,
    val: (String, Ty),
    used: bool,
}

/// `e` の評価が関数を呼ぶ（と書いてある）か。式の中の文の本体は、呼ぶとみなす。
fn calls(e: &Expr) -> bool {
    if matches!(e, Expr::Call { .. }) {
        return true;
    }
    let mut found = false;
    crate::expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => found |= calls(x),
        SubPart::Body(_) => found = true,
        SubPart::ForTarget(_) => {}
    });
    found
}

/// `super()`: 値ではなく、呼び出しの経路が形で見分ける。
fn is_super(e: &Expr) -> bool {
    matches!(e, Expr::Call { func, .. } if ident_name(func) == Some("super"))
}

impl GenCtx<'_> {
    /// `func(args)` の順が見えうるなら、呼び先を評価して置き、`true` を返す（呼び出しを出し終えたら [`Self::end_callee_first`]）。
    pub(in crate::partial_compiler::llvm_codegen) fn begin_callee_first(&mut self, func: &Expr, args: &[CallArg]) -> bool {
        let e = match func {
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => &**object,
            _ => func,
        };
        if self.terminated || is_super(e) || !args.iter().any(|a| calls(a.expr())) || !(calls(e) || self.args_may_rebind(e, args)) {
            return false;
        }
        // ポインタで呼ぶ変種の本体は、レシーバをポインタのまま渡すので、先に読んだ値を使えない。変種を捨てる（ハンドルの経路が残る）
        if self.blk_mode {
            self.blk_failed = true;
            return false;
        }
        let mut val = [self.gen_expr(e)];
        self.settle_owned_args(&mut val);
        let [val] = val;
        self.callee_vals.push(CalleeVal { key: e as *const Expr as usize, val, used: false });
        true
    }

    /// `e` が先に評価した呼び先なら、その値。
    pub(in crate::partial_compiler::llvm_codegen) fn take_callee_val(&mut self, e: &Expr) -> Option<(String, Ty)> {
        let c = self.callee_vals.iter_mut().rev().find(|c| c.key == e as *const Expr as usize)?;
        c.used = true;
        Some(c.val.clone())
    }

    /// `e` を先に評価してあるか（`gen_expr` を通さずにレシーバを読む経路は使えない）。
    pub(in crate::partial_compiler::llvm_codegen) fn callee_is_evaluated(&self, e: &Expr) -> bool {
        self.callee_vals.iter().any(|c| c.key == e as *const Expr as usize)
    }

    /// 呼び出しを出し終えた。⚠ 置いた値を誰も使っていなければ、経路が `gen_expr` を通さずに呼び先をもう 1 度評価している（副作用が 2 回起きる
    /// コードになる）ので、そのままにせず止める。
    pub(in crate::partial_compiler::llvm_codegen) fn end_callee_first(&mut self, func: &Expr) {
        let c = self.callee_vals.pop().expect("begin_callee_first pushed a value");
        assert!(
            c.used || self.terminated || self.typed_mode,
            "a call path evaluated its callee without gen_expr, so the callee would run twice (expr/callee_first.rs): {func:?}"
        );
    }
}
