// classes/init_moves.rs — 文が書き換える所の今の値を、手で書いた `__init__` でも写さずにフィールドへ入れる（open_bugs.md の #58・2026-12-23）。
//
// `head = Node(i, head)` / `self.head = Node(v, self.head)` の引数の値は、文を終えると元の変数・フィールドの参照が無くなり、新しいインスタンスだけが
// 持つ（`ArgOrigins::overwritten`）。合成した `__init__` は格納だけなので `store_auto_init` が写さずに入れる。手で書いた `__init__` は呼ぶので、仮引数への
// 束縛と `self.next = next` の格納がそれぞれ連なり全体を写し、構築が節の数の 2 乗の時間になっていた。⇒ 本体を調べて（[`InitMoves`]）、その仮引数が
// フィールドへの代入で 1 回使われるだけなら、束縛でも格納でも写さない。
//
// 例（`next` を写さない）:
//   fn __init__(mut self, let v: int, let next: Option[Node]) -> None:
//       self.v = v
//       self.next = next
//
// ⚠ `__init__` は今までどおり呼ぶ（利用者の決定 U-4・トレースバックとデバッガに出る）。

use std::cell::Cell;

use super::ArgOrigins;
use crate::ast::{Expr, Param, SeqEntry, Stmt};
use crate::interpreter::{ClassValue, Interpreter, Value};
use crate::{expr_walk, stmt_walk};
use expr_walk::SubPart;
use stmt_walk::StmtPart;

/// 手で書いた `__init__` の本体を調べた結果（クラスごとに 1 回・`ClassSlots` が持つ）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct InitMoves {
    /// bit i（i < 32）: 仮引数 i（`self` を除く）が、本体の中で 1 回だけ、最上位の文 `self.f = p`（`f` はふつうのフィールド）の右辺として現れ、本体の
    /// `self` がどれも `self.f = ..` のレシーバである（格納した後の値に、本体のほかの文から届かない）。
    params: u32,
    /// 新しいインスタンスが残るとき、本体が利用者のほかのコードを走らせていないか（[`quiet_stmt`]）。
    quiet: bool,
}

impl InitMoves {
    /// `class` の `__init__` を調べる。多重定義・`import[rs]` の構造体（格納が setter を通る）は対象外。
    pub(crate) fn of(class: &ClassValue) -> InitMoves {
        let Some([init]) = class.methods.get("__init__").map(Vec::as_slice) else { return InitMoves::default() };
        let [this, params @ ..] = init.params.as_slice() else { return InitMoves::default() };
        if this.name != "self" || class.field_index.contains_key("__rs_handle__") || params.iter().any(|p| p.variadic) {
            return InitMoves::default();
        }
        let plain_field = |attr: &str| {
            class.field_index.contains_key(attr) && !class.static_vars.contains_key(attr) && !class.class_vars.contains_key(attr)
        };
        let mut uses = vec![0usize; params.len()];
        let mut reads_self = false;
        each_name(&init.body, &plain_field, &mut |n| {
            reads_self |= n == "self";
            if let Some(i) = params.iter().position(|p| p.name == n) {
                uses[i] += 1;
            }
        });
        if reads_self {
            return InitMoves::default();
        }
        let mut moves = InitMoves { params: 0, quiet: true };
        for st in init.body.iter() {
            if let Some(Expr::Ident { name, .. }) = field_store(st, &plain_field) {
                if let Some(i) = params.iter().position(|p| &p.name == name).filter(|&i| i < 32 && uses[i] == 1) {
                    moves.params |= 1 << i;
                }
            }
            moves.quiet &= quiet_stmt(st, params, &plain_field);
        }
        moves
    }
}

/// `st` が `self.f = 値`（`f` はふつうのフィールド）なら、その値の式。
fn field_store<'a>(st: &'a Stmt, plain_field: &impl Fn(&str) -> bool) -> Option<&'a Expr> {
    match st {
        Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. } => {
            (matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self") && plain_field(attr)).then_some(value)
        }
        _ => None,
    }
}

/// 文が利用者のほかのコードを走らせないか: ふつうのフィールドへ [`is_quiet`] の値を入れる・数や文字列の条件の `if`・`raise`。
/// `raise` の式は何を呼んでもよい: `try` の外なので `__init__` が失敗し、作りかけのインスタンスは捨てられて、値の共有は見えない。
fn quiet_stmt(st: &Stmt, params: &[Param], plain_field: &impl Fn(&str) -> bool) -> bool {
    let quiet_body = |b: &[Stmt]| b.iter().all(|s| quiet_stmt(s, params, plain_field));
    match st {
        Stmt::Pass | Stmt::Raise { .. } => true,
        Stmt::If { branches, else_body, .. } => {
            branches.iter().all(|(c, b)| is_plain(c, params) && quiet_body(b)) && else_body.as_deref().is_none_or(quiet_body)
        }
        _ => field_store(st, plain_field).is_some_and(|value| is_quiet(value, params)),
    }
}

/// 評価が利用者のコードを走らせない式か（名前・リテラルと、それを並べたリテラル、数・文字列の仮引数の演算）。
fn is_quiet(e: &Expr, params: &[Param]) -> bool {
    match e {
        Expr::Ident { .. } => true,
        Expr::List(items, _) => quiet_items(items, params),
        Expr::Tuple(items) => quiet_items(items, params),
        // ⚠ 辞書・集合のリテラルは鍵のハッシュが利用者の `__hash__` を走らせうる。ほかの式も「走らせうる」とする（今までどおり写すだけ）
        e => is_plain(e, params),
    }
}

fn quiet_items(items: &[SeqEntry], params: &[Param]) -> bool {
    items.iter().all(|i| matches!(i, SeqEntry::Item(e) if is_quiet(e, params)))
}

/// 数・真偽値・文字列・`None` と分かる式か（演算が利用者の演算子を呼ばない）。
fn is_plain(e: &Expr, params: &[Param]) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None => true,
        Expr::Ident { name, .. } => {
            params.iter().any(|p| &p.name == name && matches!(p.type_ann.as_deref(), Some("int" | "float" | "str" | "bool")))
        }
        Expr::UnaryOp { operand, .. } => is_plain(operand, params),
        Expr::BinOp { left, right, .. } => is_plain(left, params) && is_plain(right, params),
        _ => false,
    }
}

/// 本体に現れる名前を、入れ子の関数・ブロックの中も含めて全部渡す。`self.f = ..` のレシーバの `self` は渡さない。
fn each_name(body: &[Stmt], plain_field: &impl Fn(&str) -> bool, f: &mut dyn FnMut(&str)) {
    for st in body {
        if let Some(value) = field_store(st, plain_field) {
            expr_names(value, plain_field, f);
            continue;
        }
        crate::decl_names::each_declared_name(st, &mut |n, _, _| f(n));
        stmt_walk::each_subpart(st, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => expr_names(e, plain_field, f),
            StmtPart::Control(b) | StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => {
                each_name(b, plain_field, f)
            }
            StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) | StmtPart::TargetName(n) => f(n),
            StmtPart::FnBody { params, body } => {
                for p in params {
                    f(&p.name);
                    if let Some(d) = &p.default {
                        expr_names(d, plain_field, f);
                    }
                }
                each_name(body, plain_field, f);
            }
            // 別のモジュールの本体（この本体の名前とは無関係。`import` は関数の中に書けない）
            StmtPart::ModuleBody(_) => {}
        });
    }
}

fn expr_names(e: &Expr, plain_field: &impl Fn(&str) -> bool, f: &mut dyn FnMut(&str)) {
    if let Expr::Ident { name, .. } = e {
        f(name);
    }
    expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => expr_names(e, plain_field, f),
        SubPart::Body(b) => each_name(b, plain_field, f),
        SubPart::ForTarget(n) => f(n),
    });
}

thread_local! {
    /// いま呼んでいる `__init__` の仮引数のうち、格納で写さない値のポインタ（0 = 無し・[`Interpreter::take_moved_arg`]）。
    static MOVED: Cell<usize> = const { Cell::new(0) };
}

/// [`Interpreter::move_into_init`] が置いたポインタを、`__init__` を抜けるときに元へ戻す。
pub(crate) struct MovedArg(usize);

impl Drop for MovedArg {
    fn drop(&mut self) {
        MOVED.set(self.0);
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
        if origins.overwritten == 0 || evaled.iter().any(|(k, _, _)| k.is_some()) {
            return None;
        }
        let moves = class.slots().init_moves;
        if origins.reachable && !moves.quiet {
            return None;
        }
        let i = (0..evaled.len().min(32)).find(|&i| moves.params & (1 << i) != 0 && origins.is_overwritten_alone(i, &evaled[i].1))?;
        if Self::binding_runs_code(&evaled[i].1) {
            return None;
        }
        evaled[i].2 = false;
        Some(MovedArg(MOVED.replace(Self::heap_addr(&evaled[i].1)?)))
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
