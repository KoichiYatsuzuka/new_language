// stmt/check/field_init.rs — `__init__` が、どの経路で終わってもクラスの全部のフィールドに代入しているか（open_bugs.md の #21・2026-12-23）。
//
// フィールドは宣言した型の値を必ず持つ（`mut m: int` を読めば `int`）。以前は `if` の中でだけ代入する `__init__` も通り、読んだときに
// `AttributeError: 'A' object has no attribute 'm'` になっていた。後から入れる値は `Option[T]` で宣言し、`None` を代入する。
//
// - 見るフィールド: クラスの `let` / `mut` と、基底の trait の `let` / `mut`（`const` / `static mut` は宣言が値を持つ）
// - 代入と数えるもの: `self.f = ..` と `self::Trait.f = ..`。⚠ 呼んだメソッドや関数の中の代入は数えない（`__init__` だけを読めば分かる
//   決まりにする）。入れ子の関数・非同期のタスクの中も数えない
// - 終わり: 本体の終わりと `return`。`raise` で終わる経路はオブジェクトを作らないので見ない
// - ループの本体は 1 回も回らないことがあるので数えない（`while True:` は、抜ける `break` までの代入を数える）。`try` の本体の代入は、
//   `except` へ移った経路では数えない。網羅していない `match` は、どのアームにも入らない経路も見る
//
// 途中の読み出し（open_bugs.md の #67・利用者の決定 2026-12-26）: 全部の経路で代入が済んでいない所で `self.f` を読むのも静的なエラーにする
// （`FieldReadBeforeAssigned`）。見るのは `__init__` に書いた `self.f` / `self::Trait.f` だけで、途中の `self` を渡した先の関数・呼んだメソッド・
// 入れ子の関数の中の読み出しは見ない（実行時の `AttributeError` のまま）。
//
// 経路に沿って代入したフィールドの集合は増えるだけなので、合流する所では共通部分を取る。

use std::collections::BTreeSet;

use super::*;
use crate::ast::ExceptHandler;
use crate::expr_walk::{each_subpart, SubPart};

/// 値を持たなければならないフィールド。
struct InitField {
    /// 宣言した trait（クラス自身のフィールドなら `None`）。
    of_trait: Option<String>,
    name: String,
}

impl InitField {
    /// エラーに出す名前（trait のものは `Trait.f`）。
    fn shown(&self) -> String {
        match &self.of_trait {
            Some(t) => format!("{t}.{}", self.name),
            None => self.name.clone(),
        }
    }
}

/// 代入したフィールドの集合（[`InitWalk::fields`] の番号）。
type Assigned = BTreeSet<usize>;

/// 文を終えた後の状態。次の文へ進まない（`return` / `raise` / `break` など）なら `None`。
type After = Option<Assigned>;

/// 2 つの経路が合流した後の状態。
fn join(a: After, b: After) -> After {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.intersection(&b).copied().collect()),
        (a, b) => a.or(b),
    }
}

/// `break`（`is_loop`）か `block_return` の行き先になる構文。
struct Frame {
    is_loop: bool,
    /// ここへ跳んだ経路の状態の合流。
    out: After,
    /// この構文に入ったときの [`InitWalk::finally`] の長さ。
    finally_depth: usize,
}

/// `__init__` 1 つの本体を、上から順にたどる。
struct InitWalk<'a> {
    checker: &'a TypeChecker,
    fields: &'a [InitField],
    frames: Vec<Frame>,
    /// 囲みの `finally` が必ず代入するフィールド（抜ける前に走る）。
    finally: Vec<Assigned>,
    /// `return` の行と、そのときの状態。
    returns: Vec<(usize, Assigned)>,
    /// 代入が済んでいない所で読んだフィールド（番号）と、その位置。
    early_reads: Vec<(usize, Option<Span>)>,
}

impl TypeChecker {
    /// クラス `class` の本体 `body` の `__init__` が、全部のフィールドに代入するか。⚠ `body` を検査した後で呼ぶ（網羅した `match` を
    /// 検査が控える）。
    pub(super) fn check_fields_initialized(&mut self, class: &str, body: &[Stmt]) {
        // 外部言語のクラスの `__init__` は本体が向こう側にある
        if !self.registry.arrow_class_names().contains(class) {
            return;
        }
        let fields = self.fields_to_initialize(class, body);
        if fields.is_empty() {
            return;
        }
        for stmt in body {
            let Stmt::FnDef { name, body: init, is_abstract: false, .. } = stmt else { continue };
            if name != "__init__" {
                continue;
            }
            let mut walk = InitWalk { checker: self, fields: &fields, frames: Vec::new(), finally: Vec::new(), returns: Vec::new(), early_reads: Vec::new() };
            let end = walk.stmts(init, Assigned::new());
            let early_reads = std::mem::take(&mut walk.early_reads);
            // 本体の終わりを先に見る（抜けが `return` のときだけ、その行を言う）
            let exits = end.into_iter().map(|a| (None, a)).chain(walk.returns.into_iter().map(|(line, a)| (Some(line), a)));
            let mut missing = Assigned::new();
            let mut return_line = None;
            for (line, assigned) in exits {
                let left: Assigned = (0..fields.len()).filter(|i| !assigned.contains(i)).collect();
                if missing.is_empty() && !left.is_empty() {
                    return_line = line;
                }
                missing.extend(left);
            }
            for (i, span) in early_reads {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Definition(DefinitionError::FieldReadBeforeAssigned {
                        class_name: class.to_string(),
                        field: fields[i].shown(),
                    }),
                    span,
                });
            }
            if missing.is_empty() {
                continue;
            }
            let names = missing.iter().map(|&i| fields[i].shown());
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Definition(DefinitionError::FieldsNotInitialized {
                    class_name: class.to_string(),
                    fields: names.collect(),
                    return_line,
                }),
                span: stmt.position().cloned(),
            });
        }
    }

    /// クラス `class`（本体 `body`）の `__init__` が代入しなければならないフィールド。trait のフィールドが先（自動の `__init__` と同じ）。
    fn fields_to_initialize(&self, class: &str, body: &[Stmt]) -> Vec<InitField> {
        let needs_value = |kind: &FieldKind| matches!(kind, FieldKind::Let | FieldKind::Mut);
        let mut out = Vec::new();
        for base in self.registry.class_bases(class).unwrap_or_default() {
            let mut names: Vec<&str> = match self.registry.trait_field_details(base) {
                Some(fields) => fields.iter().filter(|(_, (kind, _))| needs_value(kind)).map(|(name, _)| name.as_str()).collect(),
                // 組み込みの `Error` のフィールドは表に無い。既定の値の無いものは `message` だけ（`Parser::new` の `known_traits`）
                None if base == "Error" => vec!["message"],
                None => Vec::new(),
            };
            names.sort_unstable();
            out.extend(names.into_iter().map(|name| InitField { of_trait: Some(base.clone()), name: name.to_string() }));
        }
        for stmt in body {
            if let Stmt::Field { name, kind, default: None, .. } = stmt {
                if needs_value(kind) {
                    out.push(InitField { of_trait: None, name: name.clone() });
                }
            }
        }
        out
    }
}

impl InitWalk<'_> {
    /// 状態 `at` から文の配列を上から実行した後の状態。
    fn stmts(&mut self, stmts: &[Stmt], mut at: Assigned) -> After {
        for s in stmts {
            at = self.stmt(s, at)?;
        }
        Some(at)
    }

    fn stmt(&mut self, s: &Stmt, at: Assigned) -> After {
        match s {
            Stmt::AttrAssign { target, value, .. } => {
                let mut after = self.expr(value, at)?;
                // 代入先の中の読み出し（`self.a.b = ..`・`self.xs[self.i] = ..`）。代入先そのもの（`self.f = ..`）は読まない
                each_subpart(target, &mut |part| {
                    if let SubPart::Plain(sub) = part {
                        self.expr(sub, after.clone());
                    }
                });
                after.extend(self.assigned_by(target));
                Some(after)
            }
            Stmt::Expr(e, _)
            | Stmt::Let(_, _, e, _)
            | Stmt::Const(_, _, e, _)
            | Stmt::Mut(_, _, e, _)
            | Stmt::LetTuple { value: e, .. }
            | Stmt::Static(_, _, e, ..)
            | Stmt::Assign { value: e, .. }
            | Stmt::CompoundAssign { value: e, .. }
            | Stmt::LoopYield(e, _)
            | Stmt::Yield(e, _)
            | Stmt::Quote(e, _)
            | Stmt::DebugLet(_, e) => self.expr(e, at),
            Stmt::AttrCompoundAssign { target, value, .. } => {
                let at = self.expr(target, at)?;
                self.expr(value, at)
            }
            Stmt::EventSubscribe { source, handler, .. } | Stmt::EventUnsubscribe { source, handler, .. } => {
                let at = self.expr(source, at)?;
                self.expr(handler, at)
            }
            Stmt::Return(e, span) => {
                let mut at = match e {
                    Some(e) => self.expr(e, at)?,
                    None => at,
                };
                at.extend(self.finally.iter().flatten().copied());
                self.returns.push((span.line, at));
                None
            }
            Stmt::Raise { exc, .. } => {
                if let Some(e) = exc {
                    self.expr(e, at);
                }
                None
            }
            Stmt::Break(_) => self.jump(true, at),
            Stmt::Continue(_) => None,
            Stmt::BlockReturn(e, _) => {
                let at = self.expr(e, at)?;
                self.jump(false, at)
            }
            Stmt::Block(body) => self.framed(false, |w| w.stmts(body, at)),
            Stmt::If { branches, else_body, .. } => self.branches(branches, else_body.as_deref(), at),
            Stmt::Match { subject, arms, .. } => self.arms(subject, arms, at),
            Stmt::While { cond, body, .. } => self.while_loop(cond, body, at),
            Stmt::For { iter, body, .. } => self.for_loop(iter, body, at),
            Stmt::Try { body, handlers, finally_body, .. } => self.try_stmt(body, handlers, finally_body.as_deref(), at),
            // 本体は別に走る（関数・クラスの定義、非同期のタスク）か、フィールドに代入しない文
            Stmt::FnDef { .. }
            | Stmt::GenDef { .. }
            | Stmt::ClassDef { .. }
            | Stmt::TraitDef { .. }
            | Stmt::ProtocolDef { .. }
            | Stmt::EnumDef { .. }
            | Stmt::NewTypeDef { .. }
            | Stmt::MetaFnDef { .. }
            | Stmt::TagDef { .. }
            | Stmt::MetaDecorated { .. }
            | Stmt::Field { .. }
            | Stmt::Import { .. }
            | Stmt::FromImport { .. }
            | Stmt::AsyncAssign { .. }
            | Stmt::Freeze(..)
            | Stmt::Pass
            | Stmt::BreakPoint { .. } => Some(at),
        }
    }

    /// 式 `e` を評価した後の状態。制御構文の式の中の代入は、文の値にそのまま書いたときだけ数える（`let k = if c->int: self.x = 1 ..`。
    /// ほかの式の一部なら、`and` / `or` の右辺のように評価しないことがある）。
    fn expr(&mut self, e: &Expr, at: Assigned) -> After {
        match e {
            Expr::Block { stmts, .. } => self.framed(false, |w| w.stmts(stmts, at)),
            Expr::IfExpr { branches, else_body, .. } => self.framed(false, |w| w.branches(branches, else_body.as_deref(), at)),
            Expr::MatchExpr { subject, arms, .. } => self.framed(false, |w| w.arms(subject, arms, at)),
            Expr::WhileExpr { cond, body, .. } => self.while_loop(cond, body, at),
            Expr::ForExpr { iter, body, .. } => self.for_loop(iter, body, at),
            _ => {
                if matches!(e, Expr::Attr { .. } | Expr::TraitAccess { .. }) {
                    if let Some(i) = self.assigned_by(e).into_iter().find(|i| !at.contains(i)) {
                        self.early_reads.push((i, e.anchor_span().cloned()));
                    }
                }
                each_subpart(e, &mut |part| match part {
                    // 中の `break` の経路だけを控える
                    SubPart::Plain(sub) => {
                        self.expr(sub, at.clone());
                    }
                    // 制御構文の式（上で扱う）だけが持つ
                    SubPart::Control(_) | SubPart::Body(_) | SubPart::ForTarget(_) | SubPart::MatchPattern(_) => {}
                });
                Some(at)
            }
        }
    }

    /// `target` が `self` のフィールドなら、その番号。
    fn assigned_by(&self, target: &Expr) -> Vec<usize> {
        let is_self = |e: &Expr| matches!(e, Expr::Ident { name, .. } if name == "self");
        let resolve = |t: &str| self.checker.registry.resolve(t).into_owned();
        let hit = |f: &InitField| match target {
            Expr::Attr { object, attr, .. } => is_self(object) && f.name == *attr,
            Expr::TraitAccess { object, trait_name, attr } => {
                is_self(object) && f.name == *attr && f.of_trait.as_deref().is_some_and(|t| resolve(t) == resolve(trait_name))
            }
            _ => false,
        };
        (0..self.fields.len()).filter(|&i| hit(&self.fields[i])).collect()
    }

    /// `break`（`is_loop`）か `block_return` で、いちばん内側の行き先へ跳ぶ。
    fn jump(&mut self, is_loop: bool, mut at: Assigned) -> After {
        // 行き先が無いもの（`MisplacedJump` のエラー）は、ただ終わる
        if let Some(i) = self.frames.iter().rposition(|f| f.is_loop == is_loop) {
            at.extend(self.finally[self.frames[i].finally_depth..].iter().flatten().copied());
            let out = self.frames[i].out.take();
            self.frames[i].out = join(out, Some(at));
        }
        None
    }

    /// `run` を、`break`（`is_loop`）か `block_return` の行き先の中で走らせる。戻り値は、`run` を終えた経路と跳んできた経路の合流。
    fn framed(&mut self, is_loop: bool, run: impl FnOnce(&mut Self) -> After) -> After {
        self.frames.push(Frame { is_loop, out: None, finally_depth: self.finally.len() });
        let end = run(self);
        let out = self.frames.pop().and_then(|f| f.out);
        join(end, out)
    }

    fn branches(&mut self, branches: &[(Expr, Vec<Stmt>)], else_body: Option<&[Stmt]>, mut at: Assigned) -> After {
        let mut out = None;
        for (cond, body) in branches {
            at = match self.expr(cond, at) {
                Some(at) => at,
                None => return out,
            };
            let end = self.stmts(body, at.clone());
            out = join(out, end);
        }
        let end = match else_body {
            Some(body) => self.stmts(body, at),
            None => Some(at),
        };
        join(out, end)
    }

    fn arms(&mut self, subject: &Expr, arms: &[MatchArm], at: Assigned) -> After {
        let at = self.expr(subject, at)?;
        let mut out = None;
        for arm in arms {
            if let MatchPattern::Case(value) = &arm.pattern {
                self.expr(value, at.clone());
            }
            let end = self.stmts(&arm.body, at.clone());
            out = join(out, end);
        }
        if self.checker.match_is_known_exhaustive(subject) {
            out
        } else {
            join(out, Some(at))
        }
    }

    fn while_loop(&mut self, cond: &Expr, body: &[Stmt], at: Assigned) -> After {
        let forever = matches!(cond, Expr::Bool(true));
        self.framed(true, |w| {
            let at = w.expr(cond, at)?;
            w.stmts(body, at.clone());
            (!forever).then_some(at)
        })
    }

    fn for_loop(&mut self, iter: &Expr, body: &[Stmt], at: Assigned) -> After {
        let at = self.expr(iter, at)?;
        self.framed(true, |w| {
            w.stmts(body, at.clone());
            Some(at)
        })
    }

    fn try_stmt(&mut self, body: &[Stmt], handlers: &[ExceptHandler], finally_body: Option<&[Stmt]>, at: Assigned) -> After {
        // `finally` は本体のどこから来ても走るので、`try` に入ったときの状態から始める
        let (finally_ends, gained) = match finally_body {
            Some(f) => match self.stmts(f, at.clone()) {
                Some(end) => (true, end.difference(&at).copied().collect()),
                None => (false, Assigned::new()),
            },
            None => (true, Assigned::new()),
        };
        self.finally.push(gained.clone());
        let mut out = self.stmts(body, at.clone());
        for h in handlers {
            let end = self.stmts(&h.body, at.clone());
            out = join(out, end);
        }
        self.finally.pop();
        let mut out = out.filter(|_| finally_ends)?;
        out.extend(gained);
        Some(out)
    }
}
