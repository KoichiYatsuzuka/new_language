// init_moves.rs — 手で書いた `__init__` の本体を調べて、写さずにフィールドへ入れてよい仮引数を求める（open_bugs.md の #58 / #79 / #105）。
//
// 実行時（`interpreter/classes/init_moves.rs`）と、コンパイル済みコードを出すとき（`llvm_codegen/overwritten_args.rs`）の両方が使う。

use crate::ast::{Expr, Param, Resolution, SeqEntry, Stmt};
use crate::token::Span;
use crate::{expr_walk, stmt_walk};
use expr_walk::SubPart;
use stmt_walk::StmtPart;

/// `__init__` の定義 1 つの本体を調べた結果（クラスごとに 1 回・`ClassSlots` が持つ）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InitMoves {
    /// 仮引数の数（`self` を除く）。
    pub(crate) arity: usize,
    /// bit i（i < 32）: 仮引数 i（`self` を除く）が、本体の中で 1 回だけ、最上位の文 `self.f = p`（`f` はふつうのフィールド）の右辺として現れ、本体の
    /// `self` がどれも `self.f = ..` のレシーバである（格納した後の値に、本体のほかの文から届かない）。`let` の仮引数は、ほかに [`Use::Test`] と
    /// [`Use::Field`] で現れてもよい。
    pub(crate) params: u32,
    /// 本体が読む、仮引数のフィールド（仮引数の番号・名前）。値が数・文字列でなければ（読んだものを残せるので）写す。
    pub(crate) reads: Vec<(usize, String)>,
    /// 新しいインスタンスが残るとき、本体が利用者のほかのコードを走らせていないか（[`quiet_stmt`]）。
    pub(crate) quiet: bool,
    /// 本体が `self` を `self.f = ..` のレシーバのほかに使わないか。フィールドに入れた値へは本体のほかの所から届かないので、作り終えたインスタンスの
    /// フィールドの値は、写さずに入れた引数（`params`）のほかは誰とも共有していない。実行時のクラスでは、既定値の共有なども見て決める。
    pub(crate) closed: bool,
}

/// `__init__` の定義 1 つ（仮引数と本体）。
pub(crate) type Init<'a> = (&'a [Param], &'a [Stmt]);

impl InitMoves {
    /// クラスの `__init__` を定義ごとに調べる。`plain_field` は、名前がふつうのフィールドか。多重定義（フィールドの数と違う `__init__` を書いた
    /// クラスは、合成したものも候補に残る）は、引数の数だけで 1 つに決まるときだけ（決まらなければ空）。
    pub(crate) fn of_inits(inits: &[Init], plain_field: &impl Fn(&str) -> bool) -> Vec<InitMoves> {
        let by_count = |(i, (params, _)): (usize, &Init)| {
            params.iter().all(|p| p.default.is_none() && !p.variadic) && inits[..i].iter().all(|(g, _)| g.len() != params.len())
        };
        if inits.len() > 1 && !inits.iter().enumerate().all(by_count) {
            return Vec::new();
        }
        inits.iter().map(|(params, body)| Self::of_init(params, body, plain_field)).collect()
    }

    /// クラスの本体 `class_body` に書いた `__init__` について [`Self::of_inits`]。
    pub(crate) fn of_class_body(class_body: &[Stmt], plain_field: &impl Fn(&str) -> bool) -> Vec<InitMoves> {
        let init = |st| match st {
            &Stmt::FnDef { ref name, ref params, ref body, .. } if name == "__init__" => Some((&params[..], &body[..])),
            _ => None,
        };
        Self::of_inits(&class_body.iter().filter_map(init).collect::<Vec<Init>>(), plain_field)
    }

    /// `n_args` 個の引数で呼ぶ定義。定義が 1 つなら、省いた引数があってもそれを呼ぶ。
    pub(crate) fn pick(inits: &[InitMoves], n_args: usize) -> Option<&InitMoves> {
        inits.iter().find(|m| inits.len() == 1 || m.arity == n_args)
    }

    /// 代入先の今の値を中に持つ引数 `arg` を渡しても、代入が終わるまでその値に触れないか（囲む生成 `C(.., [x], ..)`・open_bugs.md の #105）。
    /// `reachable` は、代入先に利用者のほかのコードから届くか。
    pub(crate) fn keeps(&self, arg: usize, reachable: bool) -> bool {
        arg < 32 && self.params & (1 << arg) != 0 && (self.quiet || !reachable)
    }

    /// `__init__` の定義 1 つ（仮引数 `params`・本体 `body`）を調べる。
    fn of_init(params: &[Param], body: &[Stmt], plain_field: &impl Fn(&str) -> bool) -> InitMoves {
        let [this, params @ ..] = params else { return InitMoves::default() };
        let none = InitMoves { arity: params.len(), ..InitMoves::default() };
        if this.name != "self" || params.iter().any(|p| p.variadic) {
            return none;
        }
        let mut uses = vec![0usize; params.len()];
        let mut reads_self = false;
        let mut reads = Vec::new();
        each_name(body, plain_field, &mut |u| {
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
        let mut moves = InitMoves { params: 0, reads, quiet: true, closed: true, ..none };
        for st in body.iter() {
            if let Some(Expr::Ident { name, .. }) = field_store(st, plain_field) {
                if let Some(i) = params.iter().position(|p| &p.name == name).filter(|&i| i < 32 && uses[i] == 1) {
                    moves.params |= 1 << i;
                }
            }
            moves.quiet &= quiet_stmt(st, params, plain_field);
        }
        moves
    }
}

/// `__init__` の本体 `body` を、調べた結果（[`InitMoves`]）が同じになる短い形にする。単独で動くプログラムの写し（`program_image::runtime_tree`）は
/// 本体を残さないので、代わりにこれを置く（走らせない・open_bugs.md の #165）。どの名前がふつうのフィールドかは実行時のクラスで決まるので、どう決まっても
/// 同じ結果になる形にする。
///
/// 例: `self.v = v * 2` / `self.next = next` / `print(v)` は `self.v = None` / `self.next = next` / `None` / `pass`
pub(crate) fn outline(params: &[Param], body: &[Stmt]) -> Vec<Stmt> {
    let at = Span::unknown;
    let ident = |name: &str| Expr::Ident {
        name: name.to_string(),
        node_id: 0,
        konst: Default::default(),
        res: Resolution::Unresolved,
        span: at(),
    };
    let attr = |object: &str, attr: &str| Expr::Attr {
        object: Box::new(ident(object)),
        attr: attr.to_string(),
        span: at(),
        attr_span: at(),
        cache: Default::default(),
        node_id: 0,
    };
    // 本体が代入する `self` のフィールド
    let fields = std::cell::RefCell::new(Vec::<String>::new());
    let moves = InitMoves::of_init(params, body, &|f| {
        let mut fields = fields.borrow_mut();
        if !fields.iter().any(|x| x == f) {
            fields.push(f.to_string());
        }
        true
    });
    if !moves.closed {
        return vec![Stmt::Expr(ident("self"), at())];
    }
    let params = &params[1..];
    let mut out: Vec<Stmt> = Vec::new();
    let mut moved: Vec<&str> = Vec::new();
    for st in body {
        let Some(Expr::Ident { name, .. }) = field_store(st, &|_| true) else { continue };
        let Stmt::AttrAssign { target: Expr::Attr { attr: field, .. }, .. } = st else { continue };
        if params.iter().take(32).position(|p| &p.name == name).is_some_and(|i| moves.params & (1 << i) != 0) {
            out.push(Stmt::AttrAssign { target: attr("self", field), value: ident(name), span: at() });
            moved.push(field);
        }
    }
    for field in fields.into_inner().iter().filter(|f| !moved.contains(&f.as_str())) {
        out.push(Stmt::AttrAssign { target: attr("self", field), value: Expr::None, span: at() });
    }
    if !moves.reads.is_empty() {
        let branches = moves.reads.iter().map(|(i, f)| (attr(&params[*i].name, f), Vec::new())).collect();
        out.push(Stmt::If { branches, else_body: None, span: at() });
    }
    if !moves.quiet {
        out.push(Stmt::Expr(Expr::None, at()));
    }
    // 格納だけの本体にすると、パーサが合成したものに見える（`ast::synthesized_init`）
    out.push(Stmt::Pass);
    out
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
