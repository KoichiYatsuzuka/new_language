// ast_rewrite.rs — 構文木を書き直すパスの、共通の歩き方（full_compile_plan.md 5-6）。
//
// 文と式を全部歩き、中の部分を歩き終えた後で [`Rewriter`] のメソッドを呼ぶ。使うのは `for_mut.rs`（`for mut`）・`forms.rs`（生成コードに無い式の形）・
// `distinct_names.rs`（同じ名前の別の変数）・`tasks.rs`（`async` の本体）。
// どれも `llvm_codegen/` にあり、書き直すのは生成コードへ渡す写しだけで、VM が走らせる構文木は変えない。
// ⚠ この 4 つは入れ子の定義の順を変えないこと: 入れ子の関数の番号は、書き直した木と元の木で同じ順に数える（`nested_defs`）。
//
// `default_fns.rs`（仮引数の既定値を関数に出す・6-4）と `nested_decorators.rs`（関数の中のデコレータつきの `fn`）は、型検査の直後に、走らせる構文木そのものを書き直す。

use crate::ast::{CallArg, CodePiece, DepExpr, DictEntry, Expr, MatchArm, MatchPattern, Param, SeqEntry, Stmt};

/// 書き直しのパス 1 つ。どのメソッドも、既定では何もしない。
pub(crate) trait Rewriter {
    /// 中を歩き終えた文
    fn stmt(&mut self, _stmt: &mut Stmt) {}
    /// 中を歩き終えた式。`Name[T](..)` の呼び先（`Name[T]`）では呼ばない（呼び出しの式の側で見る）
    fn expr(&mut self, _expr: &mut Expr) {}
    /// この文の中を歩かない（[`Self::stmt`] も呼ばない）
    fn skips(&mut self, _stmt: &Stmt) -> bool {
        false
    }
    /// 関数・ジェネレータの定義の本体に入る・出る
    fn enter_fn(&mut self, _params: &mut [Param], _body: &[Stmt]) {}
    fn leave_fn(&mut self) {}
    /// `async` のタスクの本体（外の関数とは別の関数になる・`tasks.rs`）に入る・出る
    fn enter_task(&mut self, _body: &[Stmt]) {}
    fn leave_task(&mut self) {}
    /// 仮引数の既定値の式に入る（`true`）・出る（`false`）
    fn defaults(&mut self, _inside: bool) {}
    /// ブロック（名前の見える範囲）に入る・出る
    fn block_in(&mut self) {}
    fn block_out(&mut self) {}
    /// ブロックの頭で束縛する名前（`for` の変数・`except` の別名）
    fn bind(&mut self, _name: &mut String) {}
    /// ブロックの文 `rest[0]` を歩く前（`rest` はブロックの残り）
    fn before_stmt(&mut self, _rest: &[Stmt]) {}
    /// ブロックの文を 1 つ歩いた後で、その文の前に置く文（置いた文は歩かない）。クラス・trait・protocol の本体では聞かない
    fn before(&mut self) -> Vec<Stmt> {
        Vec::new()
    }
    /// ブロックかクラス・trait・protocol の本体の文を全部歩いた後（[`Self::block_out`] の前）
    fn block_end(&mut self, _stmts: &mut Vec<Stmt>) {}
    /// クラス・trait・protocol の定義（文 `def`）の本体に入る・出る
    fn enter_type(&mut self, _def: &Stmt) {}
    fn leave_type(&mut self) {}
}

/// `stmts` の中を全部歩いて書き直す。
pub(crate) fn in_stmts(r: &mut impl Rewriter, stmts: &mut Vec<Stmt>) {
    r.block_in();
    let mut i = 0;
    while i < stmts.len() {
        r.before_stmt(&stmts[i..]);
        in_stmt(r, &mut stmts[i]);
        let put = r.before();
        let n = put.len();
        stmts.splice(i..i, put);
        i += n + 1;
    }
    r.block_end(stmts);
    r.block_out();
}

/// クラス・trait・protocol の本体。
fn in_members(r: &mut impl Rewriter, body: &mut Vec<Stmt>) {
    r.block_in();
    for i in 0..body.len() {
        r.before_stmt(&body[i..]);
        in_stmt(r, &mut body[i]);
    }
    r.block_end(body);
    r.block_out();
}

/// 頭で `names` を束縛するブロック。
fn in_bound<'n>(r: &mut impl Rewriter, names: impl IntoIterator<Item = &'n mut String>, body: &mut Vec<Stmt>) {
    r.block_in();
    for n in names {
        r.bind(n);
    }
    in_stmts(r, body);
    r.block_out();
}

fn in_params(r: &mut impl Rewriter, params: &mut [Param]) {
    r.defaults(true);
    for d in params.iter_mut().filter_map(|p| p.default.as_mut()) {
        in_expr(r, d);
    }
    r.defaults(false);
}

fn in_arms(r: &mut impl Rewriter, arms: &mut [MatchArm]) {
    for a in arms {
        if let MatchPattern::Case(e) = &mut a.pattern {
            in_expr(r, e);
        }
        in_stmts(r, &mut a.body);
    }
}

fn in_branches(r: &mut impl Rewriter, branches: &mut [(Expr, Vec<Stmt>)], else_body: &mut Option<Vec<Stmt>>) {
    for (c, b) in branches {
        in_expr(r, c);
        in_stmts(r, b);
    }
    if let Some(b) = else_body {
        in_stmts(r, b);
    }
}

/// 関数の本体（既定値の式は外の関数の側で評価するので、本体に入る前に歩く）。
fn in_fn(r: &mut impl Rewriter, params: &mut [Param], body: &mut Vec<Stmt>) {
    in_params(r, params);
    r.enter_fn(params, body);
    in_stmts(r, body);
    r.leave_fn();
}

/// 文 1 つの中を全部歩いて書き直す。
pub(crate) fn in_stmt(r: &mut impl Rewriter, stmt: &mut Stmt) {
    if r.skips(stmt) {
        return;
    }
    if matches!(stmt, Stmt::ClassDef { .. } | Stmt::TraitDef { .. } | Stmt::ProtocolDef { .. }) {
        r.enter_type(stmt);
    }
    match stmt {
        Stmt::Expr(e, ..)
        | Stmt::Let(_, _, e, _)
        | Stmt::Const(_, _, e, _)
        | Stmt::Mut(_, _, e, _)
        | Stmt::Static(_, _, e, ..)
        | Stmt::BlockReturn(e, _)
        | Stmt::LoopYield(e, _)
        | Stmt::Yield(e, _)
        | Stmt::DebugLet(_, e)
        | Stmt::Quote(e, _) => in_expr(r, e),
        Stmt::LetTuple { value, .. } | Stmt::Assign { value, .. } | Stmt::CompoundAssign { value, .. } => in_expr(r, value),
        Stmt::Return(e, _) | Stmt::Raise { exc: e, .. } | Stmt::Field { default: e, .. } => {
            if let Some(e) = e {
                in_expr(r, e);
            }
        }
        Stmt::AttrAssign { target, value, .. } | Stmt::AttrCompoundAssign { target, value, .. } => {
            in_expr(r, target);
            in_expr(r, value);
        }
        Stmt::EventSubscribe { source, handler, .. } | Stmt::EventUnsubscribe { source, handler, .. } => {
            in_expr(r, source);
            in_expr(r, handler);
        }
        Stmt::If { branches, else_body, .. } => in_branches(r, branches, else_body),
        Stmt::While { cond, body, .. } => {
            in_expr(r, cond);
            in_stmts(r, body);
        }
        Stmt::For { targets, iter, body, .. } => {
            in_expr(r, iter);
            in_bound(r, targets, body);
        }
        Stmt::Match { subject, arms, .. } => {
            in_expr(r, subject);
            in_arms(r, arms);
        }
        Stmt::Block(body) => in_stmts(r, body),
        Stmt::Try { body, handlers, finally_body, .. } => {
            in_stmts(r, body);
            for h in handlers {
                in_bound(r, &mut h.name, &mut h.body);
            }
            if let Some(b) = finally_body {
                in_stmts(r, b);
            }
        }
        Stmt::FnDef { params, body, decorators, .. } => {
            for d in decorators {
                in_expr(r, d);
            }
            in_fn(r, params, body);
        }
        Stmt::GenDef { params, body, .. } | Stmt::MetaFnDef { params, body, .. } => in_fn(r, params, body),
        Stmt::ClassDef { body, decorators, .. } => {
            for d in decorators {
                in_expr(r, d);
            }
            in_members(r, body);
        }
        Stmt::TraitDef { body, .. } | Stmt::ProtocolDef { body, .. } => in_members(r, body),
        Stmt::MetaDecorated { target, .. } => in_stmt(r, target),
        Stmt::AsyncAssign { stmts, .. } => {
            r.enter_task(stmts);
            in_stmts(r, stmts);
            r.leave_task();
        }
        Stmt::EnumDef { variants, .. } => {
            for e in variants.iter_mut().filter_map(|(_, e)| e.as_mut()) {
                in_expr(r, e);
            }
        }
        // 別のモジュールの本体（そのモジュールの `.arc` で書き直す）と、式も本体も持たない文
        Stmt::Import { .. }
        | Stmt::FromImport { .. }
        | Stmt::NewTypeDef { .. }
        | Stmt::Freeze(..)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Pass
        | Stmt::BreakPoint { .. }
        // 述語は名前だけ（展開のあとの型検査の入口がクラスにする）
        | Stmt::TagDef { .. } => {}
    }
    if matches!(stmt, Stmt::ClassDef { .. } | Stmt::TraitDef { .. } | Stmt::ProtocolDef { .. }) {
        r.leave_type();
    }
    r.stmt(stmt);
}

/// 式 1 つの中を全部歩いて書き直す。
pub(crate) fn in_expr(r: &mut impl Rewriter, expr: &mut Expr) {
    match expr {
        Expr::ForExpr { targets, iter, body, .. } => {
            in_expr(r, iter);
            in_bound(r, targets, body);
        }
        Expr::WhileExpr { cond, body, .. } => {
            in_expr(r, cond);
            in_stmts(r, body);
        }
        Expr::Block { stmts, .. } => in_stmts(r, stmts),
        Expr::IfExpr { branches, else_body, .. } => in_branches(r, branches, else_body),
        Expr::MatchExpr { subject, arms, .. } => {
            in_expr(r, subject);
            in_arms(r, arms);
        }
        Expr::BinOp { left, right, .. } => {
            in_expr(r, left);
            in_expr(r, right);
        }
        Expr::Subscript { object, index, .. } => {
            in_expr(r, object);
            in_expr(r, index);
        }
        Expr::Call { func, args, .. } => {
            match &mut **func {
                Expr::TemplateInstantiate { base, .. } => in_expr(r, base),
                f => in_expr(r, f),
            }
            for a in args {
                match a {
                    CallArg::Positional(x) | CallArg::Keyword { value: x, .. } | CallArg::Spread(x) | CallArg::KwSpread(x) | CallArg::VariadicSpread(x) => in_expr(r, x),
                    CallArg::Variadic(xs) => {
                        for x in xs {
                            in_expr(r, x);
                        }
                    }
                }
            }
        }
        Expr::UnaryOp { operand: x, .. }
        | Expr::Attr { object: x, .. }
        | Expr::TraitAccess { object: x, .. }
        | Expr::TemplateInstantiate { base: x, .. }
        | Expr::IsType { expr: x, .. }
        | Expr::MustBe { expr: x, .. }
        | Expr::Cast { object: x, .. }
        | Expr::MetaInfo(x) => in_expr(r, x),
        Expr::Slice { begin, end, step } => {
            for x in [begin, end, step].into_iter().flatten() {
                in_expr(r, x);
            }
        }
        Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => {
            for x in items {
                let (SeqEntry::Item(e) | SeqEntry::Spread(e)) = x;
                in_expr(r, e);
            }
        }
        Expr::Dict(entries, _) => {
            for e in entries {
                match e {
                    DictEntry::Pair(k, v) => {
                        in_expr(r, k);
                        in_expr(r, v);
                    }
                    DictEntry::Spread(x) => in_expr(r, x),
                }
            }
        }
        Expr::CodeBlock(lines) => {
            for p in lines.iter_mut().flat_map(|l| l.pieces.iter_mut()) {
                match p {
                    CodePiece::Token(_) => {}
                    CodePiece::Splice(e) => in_expr(r, e),
                }
            }
        }
        // 式も本体も持たない式
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::ImaginaryLit(_)
        | Expr::Str(_)
        | Expr::Bool(_)
        | Expr::None
        | Expr::Undefined
        | Expr::Ident { .. }
        | Expr::DebugVar(_)
        | Expr::LocalVar(_) => {}
        // 依存型の式。型検査の入口が消すが、テンプレートの具体化（`mark_statics`）はその前に走る
        Expr::Dep(d) => match &mut **d {
            DepExpr::ValueArgs { base, values } => {
                in_expr(r, base);
                values.iter_mut().for_each(|v| in_expr(r, v));
            }
            DepExpr::Assume { value, .. } => in_expr(r, value),
        },
    }
    r.expr(expr);
}
