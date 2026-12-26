// classes/init_moves.rs — 文が書き換える所の今の値を、手で書いた `__init__` でも写さずにフィールドへ入れる（open_bugs.md の #58・2026-12-23）。
//
// `head = Node(i, head)` / `self.head = Node(v, self.head)` の引数の値は、文を終えると元の変数・フィールドの参照が無くなり、新しいインスタンスだけが
// 持つ（`ArgOrigins::overwritten`）。合成した `__init__` は格納だけなので `store_auto_init` が写さずに入れる。手で書いた `__init__` は呼ぶので、仮引数への
// 束縛と `self.next = next` の格納がそれぞれ連なり全体を写し、構築が節の数の 2 乗の時間になっていた。⇒ 本体を調べて（[`InitMoves`]・`src/init_moves.rs`）、その仮引数が
// フィールドへの代入で 1 回使われるだけなら、束縛でも格納でも写さない。
//
// 例（`next` を写さない）:
//   fn __init__(mut self, let v: int, let next: Option[Node]) -> None:
//       self.v = v
//       self.next = next
//
// `let` の仮引数は、値を残さない読み方（`next is None`・数や文字列のフィールド `next.size`）なら、格納のほかに何回使ってもよい（open_bugs.md の #79）。
//
// ⚠ `__init__` は今までどおり呼ぶ（利用者の決定 U-4・トレースバックとデバッガに出る）。

use std::cell::Cell;

use super::instantiate::{is_ordinary_class, ArgOrigins};
use crate::init_moves::{Init, InitMoves};
use crate::interpreter::{ClassValue, Interpreter, Value};

thread_local! {
    /// いま呼んでいる `__init__` の仮引数のうち、格納で写さない値のポインタ（0 = 無し・[`Interpreter::take_moved_arg`]）。
    static MOVED: Cell<usize> = const { Cell::new(0) };
}

/// [`Interpreter::move_into_init`] が置いたポインタを、`__init__` を抜けるときに元へ戻す。
/// 値も持つ: 引数の配列は値を呼ばれた側へ移すので、`__init__` の途中で値が消えると、控えたポインタが別の値に使い回されうる。
pub(crate) struct MovedArg(usize, #[allow(dead_code)] Value);

impl Drop for MovedArg {
    fn drop(&mut self) {
        MOVED.set(self.0);
    }
}

/// `class` の `__init__` を定義ごとに調べる（クラスごとに 1 回・`ClassSlots` が持つ）。`import[rs]` の構造体（格納が setter を通る）は対象外。
pub(crate) fn init_moves_of(class: &ClassValue) -> Vec<InitMoves> {
    if class.field_index.contains_key("__rs_handle__") {
        return Vec::new();
    }
    let inits = class.methods.get("__init__").map(Vec::as_slice).unwrap_or_default();
    let inits: Vec<Init> = inits.iter().map(|f| (&f.params[..], &f.body[..])).collect();
    let mut moves = InitMoves::of_inits(&inits, &|attr| {
        class.field_index.contains_key(attr) && !class.static_vars.contains_key(attr) && !class.class_vars.contains_key(attr)
    });
    // 既定値の `list` などは、クラスの既定値と共有して入る（`AutoInitPlan::fresh_unshared` と同じ条件）
    let shares = !is_ordinary_class(class) || !class.field_defaults.iter().all(|(_, v, _)| Interpreter::is_plain_scalar(v));
    moves.iter_mut().for_each(|m| m.closed &= !shares);
    moves
}

/// 作り終えた `class` のインスタンスが、入れ子の値まで誰とも共有していないと言えるか: どの `__init__` も `self` を残さない
/// （[`InitMoves::closed`]）。格納は、共有している値を写す（open_bugs.md の #105）。
pub(super) fn is_closed(class: &ClassValue) -> bool {
    let moves = &class.slots().init_moves;
    !moves.is_empty() && moves.iter().all(|m| m.closed)
}

impl ArgOrigins {
    /// 囲む生成のクラス `class` が、代入先の今の値を（中に）持つ引数 `arg`（全部で `n_args` 個）を、代入が終わるまでそのまま持つだけか: 合成した
    /// `__init__` か、手で書いた `__init__` がその仮引数をフィールドへ入れるだけのもの（[`InitMoves::keeps`]）。値の束縛でも利用者のコードは走らない。
    pub(crate) fn kept_by(class: &ClassValue, arg: usize, n_args: usize, reachable: bool) -> bool {
        Interpreter::construction_only_stores(class)
            || is_closed(class)
                && !class.has_copy_method()
                && !class.has_cast_method()
                && InitMoves::pick(&class.slots().init_moves, n_args).is_some_and(|m| m.keeps(arg, reachable))
    }
}

impl Interpreter {
    /// 手で書いた `__init__` を呼ぶ前に、文が書き換える所の今の値を渡す引数（`origins`）を、写さずに格納できるなら控える: 束縛は写さず
    /// （引数を `let` の値として渡す）、`__init__` の中の `self.f = p` の格納も写さない（[`Self::take_moved_arg`]）。戻り値は呼び出しの間持っておく。
    /// ⚠ 利用者のコードから届く所（`origins.reachable`）の値は、格納してから文が書き換えるまでの間に見えると共有が分かるので、`__init__` も束縛も
    ///   利用者のほかのコードを走らせないときだけ。
    pub(super) fn move_into_init(
        class: &ClassValue,
        evaled: &mut [(Option<String>, Value, bool)],
        origins: ArgOrigins,
    ) -> Option<MovedArg> {
        if origins.overwritten | origins.proven | origins.built == 0 || evaled.iter().any(|(k, _, _)| k.is_some()) {
            return None;
        }
        let moves = InitMoves::pick(&class.slots().init_moves, evaled.len())?;
        if origins.reachable && !moves.quiet {
            return None;
        }
        // その値そのものか、その値を中に持つ引数（`b = Wrap([b])`・open_bugs.md の #105）
        let known = |i: usize, v: &Value| origins.is_overwritten_alone(i, v) || origins.is_built_unshared(i, v);
        let i = (0..evaled.len().min(32)).find(|&i| moves.params & (1 << i) != 0 && known(i, &evaled[i].1))?;
        if Self::binding_runs_code(&evaled[i].1) {
            return None;
        }
        let plain_read = |(p, f): &(usize, String)| evaled.get(*p).and_then(|e| Self::plain_field_value(&e.1, f)).is_some_and(|v| Self::is_plain_scalar(&v));
        if !moves.reads.iter().all(plain_read) {
            return None;
        }
        evaled[i].2 = false;
        Some(MovedArg(MOVED.replace(Self::heap_addr(&evaled[i].1)?), evaled[i].1.clone()))
    }

    /// 値を仮引数へ束縛するときに利用者のコードが走りうるか（`__copy__` / `__cast__[T]` を持つクラスのインスタンス）。
    pub(crate) fn binding_runs_code(v: &Value) -> bool {
        matches!(v, Value::Instance(rc) if {
            let inst = rc.borrow();
            inst.class().has_copy_method() || inst.class().has_cast_method()
        })
    }

    /// 格納する値 `v` が、[`Self::move_into_init`] が控えた引数の値か。控えは 1 回で消える。
    pub(crate) fn take_moved_arg(v: &Value) -> bool {
        let moved = MOVED.get();
        let hit = moved != 0 && Self::heap_addr(v) == Some(moved);
        if hit {
            MOVED.set(0);
        }
        hit
    }
}

#[cfg(test)]
#[path = "init_moves/tests.rs"]
mod tests;
