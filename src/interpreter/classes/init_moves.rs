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
// `let` の仮引数は、値を残さない読み方（`next is None`・数や文字列のフィールド `next.size`）なら、格納のほかに何回使ってもよい（open_bugs.md の #79）。
//
// ⚠ `__init__` は今までどおり呼ぶ（利用者の決定 U-4・トレースバックとデバッガに出る）。

use std::cell::Cell;

use super::ArgOrigins;
use crate::ast::{Expr, Param, SeqEntry, Stmt};
use crate::interpreter::{ClassValue, Interpreter, Value};
use crate::{expr_walk, stmt_walk};
use expr_walk::SubPart;
use stmt_walk::StmtPart;

/// `__init__` の定義 1 つの本体を調べた結果（クラスごとに 1 回・`ClassSlots` が持つ）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InitMoves {
    /// 仮引数の数（`self` を除く）。
    arity: usize,
    /// bit i（i < 32）: 仮引数 i（`self` を除く）が、本体の中で 1 回だけ、最上位の文 `self.f = p`（`f` はふつうのフィールド）の右辺として現れ、本体の
    /// `self` がどれも `self.f = ..` のレシーバである（格納した後の値に、本体のほかの文から届かない）。`let` の仮引数は、ほかに [`Use::Test`] と
    /// [`Use::Field`] で現れてもよい。
    params: u32,
    /// 本体が読む、仮引数のフィールド（仮引数の番号・名前）。値が数・文字列でなければ（読んだものを残せるので）写す。
    reads: Vec<(usize, String)>,
    /// 新しいインスタンスが残るとき、本体が利用者のほかのコードを走らせていないか（[`quiet_stmt`]）。
    quiet: bool,
}

impl InitMoves {
    /// `class` の `__init__` を定義ごとに調べる。`import[rs]` の構造体（格納が setter を通る）は対象外。多重定義（フィールドの数と違う `__init__` を
    /// 書いたクラスは、合成したものも候補に残る）は、引数の数だけで 1 つに決まるときだけ。
    pub(crate) fn of(class: &ClassValue) -> Vec<InitMoves> {
        let inits = class.methods.get("__init__").map(Vec::as_slice).unwrap_or_default();
        let by_count = |(i, f): (usize, &std::rc::Rc<crate::interpreter::FnValue>)| {
            f.params.iter().all(|p| p.default.is_none() && !p.variadic) && inits[..i].iter().all(|g| g.params.len() != f.params.len())
        };
        if class.field_index.contains_key("__rs_handle__") || inits.len() > 1 && !inits.iter().enumerate().all(by_count) {
            return Vec::new();
        }
        inits.iter().map(|f| Self::of_init(class, &f.params, &f.body)).collect()
    }

    /// `__init__` の定義 1 つ（仮引数 `params`・本体 `body`）を調べる。
    fn of_init(class: &ClassValue, params: &[Param], body: &[Stmt]) -> InitMoves {
        let [this, params @ ..] = params else { return InitMoves::default() };
        let none = InitMoves { arity: params.len(), ..InitMoves::default() };
        if this.name != "self" || params.iter().any(|p| p.variadic) {
            return none;
        }
        let plain_field = |attr: &str| {
            class.field_index.contains_key(attr) && !class.static_vars.contains_key(attr) && !class.class_vars.contains_key(attr)
        };
        let mut uses = vec![0usize; params.len()];
        let mut reads_self = false;
        let mut reads = Vec::new();
        each_name(body, &plain_field, &mut |u| {
            let (Use::Name(n) | Use::Test(n) | Use::Field(n, _)) = u;
            reads_self |= n == "self";
            let Some(i) = params.iter().position(|p| p.name == n) else { return };
            match u {
                Use::Name(_) => uses[i] += 1,
                // `mut` の仮引数は、フィールドへの代入（`p.f = 1`）かもしれない
                Use::Test(_) | Use::Field(..) if params[i].mutable => uses[i] += 1,
                Use::Test(_) => {}
                Use::Field(_, f) => reads.push((i, f.to_string())),
            }
        });
        if reads_self {
            return none;
        }
        let mut moves = InitMoves { params: 0, reads, quiet: true, ..none };
        for st in body.iter() {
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

/// 数・真偽値・文字列・`None` と分かる式か（演算が利用者の演算子を呼ばない）。`let` の仮引数のフィールドは、数・文字列のときだけ写さない
/// （[`InitMoves::reads`]）ので、そう分かるものとして扱う。
fn is_plain(e: &Expr, params: &[Param]) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None => true,
        Expr::Ident { name, .. } => {
            params.iter().any(|p| &p.name == name && matches!(p.type_ann.as_deref(), Some("int" | "float" | "str" | "bool")))
        }
        Expr::IsType { expr, .. } => matches!(expr.as_ref(), Expr::Ident { .. }),
        Expr::Attr { object, .. } => {
            matches!(object.as_ref(), Expr::Ident { name, .. } if params.iter().any(|p| &p.name == name && !p.mutable))
        }
        Expr::UnaryOp { operand, .. } => is_plain(operand, params),
        Expr::BinOp { left, right, .. } => is_plain(left, params) && is_plain(right, params),
        _ => false,
    }
}

/// 本体での名前の使い方。
#[derive(Clone, Copy)]
enum Use<'e> {
    /// 名前そのもの（値が残りうる）
    Name(&'e str),
    /// 型を調べるだけ（`p is None`）
    Test(&'e str),
    /// フィールド（かメソッド）の読み（`p.f`）
    Field(&'e str, &'e str),
}

/// 本体に現れる名前を、入れ子の関数・ブロックの中も含めて全部渡す。`self.f = ..` のレシーバの `self` は渡さない。
fn each_name(body: &[Stmt], plain_field: &impl Fn(&str) -> bool, f: &mut dyn FnMut(Use)) {
    for st in body {
        if let Some(value) = field_store(st, plain_field) {
            expr_names(value, plain_field, f);
            continue;
        }
        crate::decl_names::each_declared_name(st, &mut |n, _, _| f(Use::Name(n)));
        stmt_walk::each_subpart(st, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => expr_names(e, plain_field, f),
            StmtPart::Control(b) => each_name(b, plain_field, f),
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => captured_names(b, plain_field, f),
            StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) | StmtPart::TargetName(n) => f(Use::Name(n)),
            StmtPart::FnBody { params, body } => {
                for p in params {
                    f(Use::Name(&p.name));
                    if let Some(d) = &p.default {
                        expr_names(d, plain_field, f);
                    }
                }
                captured_names(body, plain_field, f);
            }
            // 別のモジュールの本体（この本体の名前とは無関係。`import` は関数の中に書けない）
            StmtPart::ModuleBody(_) => {}
        });
    }
}

/// 入れ子の関数などの本体に現れる名前。どの使い方でも、名前の値を取り込んで残す。
fn captured_names(body: &[Stmt], plain_field: &impl Fn(&str) -> bool, f: &mut dyn FnMut(Use)) {
    each_name(body, plain_field, &mut |u| {
        let (Use::Name(n) | Use::Test(n) | Use::Field(n, _)) = u;
        f(Use::Name(n))
    });
}

fn expr_names(e: &Expr, plain_field: &impl Fn(&str) -> bool, f: &mut dyn FnMut(Use)) {
    let ident = |e: &Expr| matches!(e, Expr::Ident { .. });
    match e {
        Expr::Ident { name, .. } => f(Use::Name(name)),
        Expr::IsType { expr, .. } if ident(expr) => {
            let Expr::Ident { name, .. } = expr.as_ref() else { return };
            return f(Use::Test(name));
        }
        Expr::Attr { object, attr, .. } if ident(object) => {
            let Expr::Ident { name, .. } = object.as_ref() else { return };
            return f(Use::Field(name, attr));
        }
        _ => {}
    }
    expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => expr_names(e, plain_field, f),
        SubPart::Body(b) => each_name(b, plain_field, f),
        SubPart::ForTarget(n) => f(Use::Name(n)),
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
        // 定義が 1 つなら、省いた引数があってもそれを呼ぶ
        let inits = &class.slots().init_moves;
        let moves = inits.iter().find(|m| inits.len() == 1 || m.arity == evaled.len())?;
        if origins.reachable && !moves.quiet {
            return None;
        }
        let i = (0..evaled.len().min(32)).find(|&i| moves.params & (1 << i) != 0 && origins.is_overwritten_alone(i, &evaled[i].1))?;
        if Self::binding_runs_code(&evaled[i].1) {
            return None;
        }
        let plain_read = |(p, f): &(usize, String)| evaled.get(*p).and_then(|e| Self::plain_field_value(&e.1, f)).is_some_and(|v| Self::is_plain_scalar(&v));
        if !moves.reads.iter().all(plain_read) {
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
