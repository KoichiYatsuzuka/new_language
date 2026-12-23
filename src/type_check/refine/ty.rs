// type_check/refine/ty.rs — 型注釈の `<| |>` とタグの構造（dependent_types_plan.md の D-5・D-11）。
//
// 型注釈は文字列（`list[float]<|N + 1|>`）で運ばれる。型検査は `<| |>` を消した写しを見る（`super::lower`）ので、`<| |>` の中身を
// 読むのはここだけ。[`Ty`] は書いたままの形（値の引数は式）、[`Shape`] は値を入れて計算した形（多項式）。

use std::collections::HashMap;
use std::rc::Rc;

use super::linear::Poly;
use crate::ast::Expr;

/// 型注釈の構造。`<| |>` もタグも関係しない部分は [`Ty::Plain`]。
#[derive(Debug, Clone)]
pub(crate) enum Ty {
    /// 名前と型引数と値の引数（`list[float]<|N|>`・`Quantity<|L, T|>`・`Sorted`）
    Named { name: String, args: Vec<Ty>, values: Option<Vec<Expr>> },
    /// `Union[..]` / `Option[T]`（`Union[T, None]`）
    Union(Vec<Ty>),
    Intersection(Vec<Ty>),
    /// 関数型など、中を見ない型
    Plain(String),
}

impl Ty {
    /// 値の引数がどこかにあるか。
    pub(crate) fn has_values(&self) -> bool {
        match self {
            Ty::Named { args, values, .. } => values.is_some() || args.iter().any(Ty::has_values),
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().any(Ty::has_values),
            Ty::Plain(_) => false,
        }
    }

    /// 値の引数を除いた綴り（`Mat[float]<|2, 3|>` → `Mat[float]`）。
    pub(crate) fn head(&self) -> String {
        let list = |ts: &[Ty]| ts.iter().map(Ty::head).collect::<Vec<_>>().join(", ");
        match self {
            Ty::Named { name, args, .. } if args.is_empty() => name.clone(),
            Ty::Named { name, args, .. } => format!("{name}[{}]", list(args)),
            Ty::Union(ts) => format!("Union[{}]", list(ts)),
            Ty::Intersection(ts) => format!("Intersection[{}]", list(ts)),
            Ty::Plain(s) => s.clone(),
        }
    }

    /// `Self` をクラスの名前に置き換えた写し（クラスの宣言の中の型）。
    pub(crate) fn with_self(&self, class: &str) -> Ty {
        let all = |ts: &[Ty]| ts.iter().map(|t| t.with_self(class)).collect();
        match self {
            Ty::Named { name, args, values } => {
                let name = if name == "Self" { class.to_string() } else { name.clone() };
                Ty::Named { name, args: all(args), values: values.clone() }
            }
            Ty::Union(ts) => Ty::Union(all(ts)),
            Ty::Intersection(ts) => Ty::Intersection(all(ts)),
            Ty::Plain(s) => Ty::Plain(s.clone()),
        }
    }

    /// 値の引数の式を全部 `f` に渡す。
    pub(crate) fn each_value<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        match self {
            Ty::Named { args, values, .. } => {
                values.iter().flatten().for_each(&mut *f);
                args.iter().for_each(|t| t.each_value(f));
            }
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().for_each(|t| t.each_value(f)),
            Ty::Plain(_) => {}
        }
    }
}

/// 値を入れて計算した型の形。`<| |>` とタグに関わるところだけを持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Shape {
    /// 何も分からない・何も求めない
    Any,
    Named {
        name: String,
        args: Vec<Shape>,
        /// 値の引数（`None` は書いていない＝不明。要素の `None` は計算できなかった値）
        values: Option<Vec<Option<Poly>>>,
        /// 付いているタグ
        tags: Vec<String>,
    },
    Union(Vec<Shape>),
}

impl Shape {
    /// 値の引数かタグをどこかに持つか（照らすものがあるか）。
    pub(crate) fn refined(&self) -> bool {
        match self {
            Shape::Any => false,
            Shape::Named { args, values, tags, .. } => values.is_some() || !tags.is_empty() || args.iter().any(Shape::refined),
            Shape::Union(ts) => ts.iter().any(Shape::refined),
        }
    }

    /// 型引数の `i` 番目。
    pub(crate) fn arg(&self, i: usize) -> Option<&Shape> {
        match self {
            Shape::Named { args, .. } => args.get(i),
            _ => None,
        }
    }
}

/// 型の文字列から `<| |>` を除いたもの。無ければそのまま。
///
/// 例: `dict[str,list[int]<|N|>]` → `dict[str,list[int]]`
pub(crate) fn strip_values(ann: &str) -> std::borrow::Cow<'_, str> {
    if !ann.contains("<|") {
        return std::borrow::Cow::Borrowed(ann);
    }
    let mut out = String::with_capacity(ann.len());
    let mut depth = 0usize;
    let mut chars = ann.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('<', Some('|')) => {
                chars.next();
                depth += 1;
            }
            ('|', Some('>')) if depth > 0 => {
                chars.next();
                depth -= 1;
            }
            _ if depth > 0 => {}
            _ => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// 型の文字列を [`Ty`] にした結果の表（同じ注釈を何度も読まない）。
#[derive(Default)]
pub(crate) struct TyCache(HashMap<String, Rc<Ty>>);

impl TyCache {
    pub(crate) fn get(&mut self, ann: &str) -> Rc<Ty> {
        if let Some(t) = self.0.get(ann) {
            return Rc::clone(t);
        }
        let t = Rc::new(parse(ann));
        self.0.insert(ann.to_string(), Rc::clone(&t));
        t
    }
}

/// 型の文字列を読む。パーサが作った文字列だけが来るので、読めない形は「中を見ない型」にする。
pub(crate) fn parse(ann: &str) -> Ty {
    let mut p = TyParser { src: ann, pos: 0 };
    match p.ty() {
        Some(t) if p.rest().trim().is_empty() => t,
        _ => Ty::Plain(ann.to_string()),
    }
}

struct TyParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> TyParser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_spaces(&mut self) {
        self.pos += self.rest().len() - self.rest().trim_start().len();
    }

    fn eat(&mut self, s: &str) -> bool {
        self.skip_spaces();
        let hit = self.rest().starts_with(s);
        if hit {
            self.pos += s.len();
        }
        hit
    }

    fn ty(&mut self) -> Option<Ty> {
        self.skip_spaces();
        let rest = self.rest();
        let len = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).unwrap_or(rest.len());
        let name = &rest[..len];
        if name.is_empty() || name == "function" {
            return None;
        }
        self.pos += len;
        let mut args = Vec::new();
        if self.eat("[") {
            loop {
                args.push(self.ty()?);
                if !self.eat(",") {
                    break;
                }
            }
            if !self.eat("]") {
                return None;
            }
        }
        let values = if self.eat("<|") { Some(self.values()?) } else { None };
        Some(match name {
            "Union" => Ty::Union(args),
            "Option" => {
                args.push(Ty::Named { name: "None".to_string(), args: Vec::new(), values: None });
                Ty::Union(args)
            }
            "Intersection" => Ty::Intersection(args),
            _ => Ty::Named { name: name.to_string(), args, values },
        })
    }

    /// `<|` の後から `|>` まで: カンマ区切りの式。
    fn values(&mut self) -> Option<Vec<Expr>> {
        let rest = self.rest();
        let end = rest.find("|>")?;
        self.pos += end + 2;
        // 括弧の中のカンマ（`min(a, b)`）は引数の区切り。タプルとして読めば、式の構文はパーサに任せられる。
        let text = format!("({},)", &rest[..end]);
        let tokens = crate::lexer::Lexer::new(&text, "<value arguments>").tokenize();
        let e = crate::parser::Parser::new(tokens, None).parse_expr().ok()?;
        match e {
            Expr::Tuple(items) => Some(items.into_iter().map(|i| i.expr().clone()).collect()),
            _ => None,
        }
    }
}
