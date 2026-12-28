// type_check/refine/build.rs — 依存型を消した構文木に足す式・文の組み立て（dependent_types_plan.md の D-5・D-7）。

use std::sync::atomic::{AtomicU32, Ordering};

use crate::ast::{BinOp, CallArg, DictEntry, Expr, Param, Resolution, SeqEntry, Stmt, UnaryOp};
use crate::token::Span;

/// 足したノードの番号。パーサが振った番号（1 から・モジュールをまたいで続く）とは重ならない所から始める。
/// ⚠ 0（未採番）のままにすると型検査の注釈が付かず、VM・ネイティブコンパイルが型を知らない式として扱う。
static NEXT: AtomicU32 = AtomicU32::new(crate::dep_syntax::FIRST_NODE);

fn id() -> u32 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// 足す式・文の位置（元の宣言・呼び出しの位置）。
#[derive(Clone)]
pub(super) struct At(pub(super) Span);

impl At {
    pub(super) fn ident(&self, name: &str) -> Expr {
        Expr::Ident {
            name: name.to_string(),
            node_id: id(),
            konst: Default::default(),
            res: Resolution::Unresolved,
            span: self.0.clone(),
        }
    }

    /// `m.Sorted`（名前だけの道）
    pub(super) fn path(&self, dotted: &str) -> Expr {
        let mut parts = dotted.split('.');
        let first = self.ident(parts.next().unwrap_or_default());
        parts.fold(first, |e, p| self.attr(e, p))
    }

    pub(super) fn attr(&self, object: Expr, attr: &str) -> Expr {
        Expr::Attr {
            object: Box::new(object),
            attr: attr.to_string(),
            span: self.0.clone(),
            attr_span: self.0.clone(),
            cache: Default::default(),
            node_id: id(),
        }
    }

    pub(super) fn call(&self, func: Expr, args: Vec<CallArg>) -> Expr {
        Expr::Call { func: Box::new(func), args, span: self.0.clone(), cache: Default::default(), node_id: id() }
    }

    pub(super) fn len(&self, x: Expr) -> Expr {
        self.call(self.ident("len"), vec![CallArg::Positional(x)])
    }

    /// `len(x) > 0`
    pub(super) fn filled(&self, x: Expr) -> Expr {
        self.bin(BinOp::Gt, self.len(x), Expr::Int(0))
    }

    pub(super) fn index(&self, object: Expr, k: usize) -> Expr {
        Expr::Subscript { object: Box::new(object), index: Box::new(Expr::Int(k as i64)), node_id: id() }
    }

    pub(super) fn bin(&self, op: BinOp, left: Expr, right: Expr) -> Expr {
        Expr::BinOp { op, left: Box::new(left), right: Box::new(right), span: self.0.clone(), node_id: id() }
    }

    /// `x mustbe t`
    pub(super) fn must_be(&self, x: Expr, t: &str) -> Expr {
        Expr::MustBe { expr: Box::new(x), guard_type: t.to_string(), span: self.0.clone(), node_id: id() }
    }

    /// `x is t`
    pub(super) fn is_type(&self, x: Expr, t: &str) -> Expr {
        Expr::IsType { expr: Box::new(x), negated: false, type_name: t.to_string(), span: self.0.clone(), node_id: id() }
    }

    /// `if test ->ty: a else: b`
    pub(super) fn either(&self, test: Expr, ty: &str, a: Expr, b: Expr) -> Expr {
        let give = |e: Expr| vec![Stmt::BlockReturn(e, self.0.clone())];
        Expr::IfExpr { branches: vec![(test, give(a))], else_body: Some(give(b)), return_type: Some(ty.to_string()) }
    }

    /// `over` の要素 `item` の全部で `test` が成り立つ: `not (False in [test for item in over])`
    pub(super) fn every(&self, item: &str, over: Expr, test: Expr) -> Expr {
        let clause = crate::ast::ComprehensionClause { targets: vec![item.to_string()], mut_targets: false, iter: over, ifs: Vec::new() };
        let answers = crate::ast::build_list_comprehension(test, vec![clause]).unwrap_or(Expr::None);
        self.not(self.bin(BinOp::In, Expr::Bool(false), answers))
    }

    /// `e` の写し。番号は振り直す（同じ番号の式が 2 つあると、後から検査したほうの型で両方が読まれる）。
    pub(super) fn copy(&self, e: &Expr) -> Expr {
        match e {
            Expr::Ident { name, .. } => self.ident(name),
            Expr::Attr { object, attr, .. } => self.attr(self.copy(object), attr),
            Expr::BinOp { op, left, right, .. } => self.bin(op.clone(), self.copy(left), self.copy(right)),
            Expr::UnaryOp { op, operand } => Expr::UnaryOp { op: op.clone(), operand: Box::new(self.copy(operand)) },
            Expr::Call { func, args, .. } => {
                let arg = |a: &CallArg| match a {
                    CallArg::Positional(e) => CallArg::Positional(self.copy(e)),
                    CallArg::Keyword { name, value } => CallArg::Keyword { name: name.clone(), value: self.copy(value) },
                    CallArg::Spread(e) => CallArg::Spread(self.copy(e)),
                    CallArg::KwSpread(e) => CallArg::KwSpread(self.copy(e)),
                    CallArg::VariadicSpread(e) => CallArg::VariadicSpread(self.copy(e)),
                    CallArg::Variadic(es) => CallArg::Variadic(es.iter().map(|e| self.copy(e)).collect()),
                };
                self.call(self.copy(func), args.iter().map(arg).collect())
            }
            Expr::Subscript { object, index, .. } => {
                Expr::Subscript { object: Box::new(self.copy(object)), index: Box::new(self.copy(index)), node_id: id() }
            }
            Expr::Tuple(xs) => Expr::Tuple(self.items(xs)),
            Expr::List(xs, _) => Expr::List(self.items(xs), Default::default()),
            Expr::Set(xs) => Expr::Set(self.items(xs)),
            Expr::Dict(xs, _) => {
                let entry = |d: &DictEntry| match d {
                    DictEntry::Pair(k, v) => DictEntry::Pair(self.copy(k), self.copy(v)),
                    DictEntry::Spread(e) => DictEntry::Spread(self.copy(e)),
                };
                Expr::Dict(xs.iter().map(entry).collect(), Default::default())
            }
            Expr::MustBe { expr, guard_type, .. } => self.must_be(self.copy(expr), guard_type),
            Expr::IsType { expr, negated, type_name, .. } => match self.is_type(self.copy(expr), type_name) {
                Expr::IsType { expr, type_name, span, node_id, .. } => Expr::IsType { expr, negated: *negated, type_name, span, node_id },
                e => e,
            },
            Expr::TemplateInstantiate { base, type_args } => {
                Expr::TemplateInstantiate { base: Box::new(self.copy(base)), type_args: type_args.clone() }
            }
            // 値テンプレート・前提条件の式は上の形と、番号の無いリテラルだけ（`decl.rs`）
            e => e.clone(),
        }
    }

    fn items(&self, xs: &[SeqEntry]) -> Vec<SeqEntry> {
        let item = |x: &SeqEntry| match x {
            SeqEntry::Item(e) => SeqEntry::Item(self.copy(e)),
            SeqEntry::Spread(e) => SeqEntry::Spread(self.copy(e)),
        };
        xs.iter().map(item).collect()
    }

    pub(super) fn neg(&self, e: Expr) -> Expr {
        Expr::UnaryOp { op: UnaryOp::Neg, operand: Box::new(e) }
    }

    pub(super) fn not(&self, e: Expr) -> Expr {
        Expr::UnaryOp { op: UnaryOp::Not, operand: Box::new(e) }
    }

    /// 値テンプレートを決める文 `let name: ty = e`
    pub(super) fn let_value(&self, name: &str, ty: &str, e: Expr) -> Stmt {
        Stmt::Let(name.to_string(), Some(ty.to_string()), e, self.0.clone())
    }

    /// `self.name = e`
    pub(super) fn store(&self, name: &str, e: Expr) -> Stmt {
        Stmt::AttrAssign { target: self.attr(self.ident("self"), name), value: e, span: self.0.clone() }
    }

    /// `raise exc(message)`
    pub(super) fn raise(&self, exc: &str, message: String) -> Stmt {
        let exc = self.call(self.ident(exc), vec![CallArg::Positional(Expr::Str(message.into()))]);
        Stmt::Raise { exc: Some(exc), span: self.0.clone() }
    }

    /// `if not cond: raise ValueError(message)`。型テストは `if x is not T:` と裏返して書く（後ろの文で `x` の型が絞り込まれる）。
    pub(super) fn require(&self, cond: Expr, message: String) -> Stmt {
        let broken = match cond {
            Expr::IsType { expr, negated, type_name, span, node_id } => Expr::IsType { expr, negated: !negated, type_name, span, node_id },
            cond => self.not(cond),
        };
        Stmt::If {
            branches: vec![(broken, vec![self.raise("ValueError", message)])],
            else_body: None,
            span: self.0.clone(),
        }
    }
}

/// 値テンプレートを受け取る隠れた引数 `name: ty`。省いた呼び出しは依存型の検査が静的エラーにするので、既定値は使われない。どの型の
/// 仮引数にも書ける `[][0]`（空のリストの要素は、どの型の値でもない）を置く。`int` は 0。
pub(super) fn hidden_param(name: &str, ty: &str) -> Param {
    let default = match ty {
        "int" => Expr::Int(0),
        _ => {
            let empty = Expr::List(Vec::new(), Default::default());
            Expr::Subscript { object: Box::new(empty), index: Box::new(Expr::Int(0)), node_id: id() }
        }
    };
    Param { name: name.to_string(), mutable: false, type_ann: Some(ty.to_string()), default: Some(default), variadic: false }
}

/// 要素から計算する値テンプレート `name` を、呼ぶ側が書いたときに受け取る 2 つの引数（値と、書いたか）の名前。
pub(super) fn given_names(name: &str) -> (String, String) {
    (format!("__given__{name}"), format!("__is_given__{name}"))
}

/// [`given_names`] の仮引数。書かない呼び出しは、どちらも省く。
pub(super) fn given_params(name: &str, ty: &str) -> [Param; 2] {
    let (value, flag) = given_names(name);
    let flag = Param { name: flag, mutable: false, type_ann: Some("bool".to_string()), default: Some(Expr::Bool(false)), variadic: false };
    [hidden_param(&value, ty), flag]
}

/// `target == e` を、名前 `name` について解いた式。`e` の中に `name` が 1 度だけ、`+` / `-` だけの道で出てくるときだけ解ける。
///
/// 例: `len(a) == N + 1` → `len(a) - 1`
pub(super) fn solve_for(at: &At, name: &str, e: &Expr, target: Expr) -> Option<Expr> {
    match e {
        Expr::Ident { name: n, .. } if n == name => Some(target),
        Expr::UnaryOp { op: UnaryOp::Neg, operand } => solve_for(at, name, operand, at.neg(target)),
        Expr::BinOp { op: op @ (BinOp::Add | BinOp::Sub), left, right, .. } => {
            let plus = matches!(op, BinOp::Add);
            match (mentions(left, name), mentions(right, name)) {
                // l + r == t → l == t - r、l - r == t → l == t + r
                (true, false) => {
                    let op = if plus { BinOp::Sub } else { BinOp::Add };
                    solve_for(at, name, left, at.bin(op, target, at.copy(right)))
                }
                // l + r == t → r == t - l、l - r == t → r == l - t
                (false, true) if plus => solve_for(at, name, right, at.bin(BinOp::Sub, target, at.copy(left))),
                (false, true) => solve_for(at, name, right, at.bin(BinOp::Sub, at.copy(left), target)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `e` の中に名前 `name` が出てくるか（値テンプレート・前提条件の式だけ）。
pub(super) fn mentions(e: &Expr, name: &str) -> bool {
    let mut hit = matches!(e, Expr::Ident { name: n, .. } if n == name);
    crate::expr_walk::each_subpart(e, &mut |p| {
        if let crate::expr_walk::SubPart::Plain(e) | crate::expr_walk::SubPart::Control(e) = p {
            hit |= mentions(e, name);
        }
    });
    hit
}
