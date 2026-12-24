// type_check/refine/ty.rs — 型注釈の `<| |>` とタグの構造（dependent_types_plan.md の D-5・D-11）。
//
// 型注釈は文字列（`list[float]<|N + 1|>`）で運ばれる。型検査は `<| |>` を消した写しを見る（`super::lower`）ので、`<| |>` の中身を
// 読むのはここだけ。[`Ty`] は書いたままの形（値テンプレートは式）、[`Shape`] は値を入れて計算した形（多項式）。

use std::collections::HashMap;
use std::rc::Rc;

use super::linear::{Atom, Poly};
use crate::ast::Expr;

/// 型注釈の構造。`<| |>` もタグも関係しない部分は [`Ty::Plain`]。
#[derive(Debug, Clone)]
pub(crate) enum Ty {
    /// 名前と型引数と値テンプレート（`list[float]<|N|>`・`Quantity<|L, T|>`）
    Named { name: String, args: Vec<Ty>, values: Option<Vec<Expr>> },
    /// `Union[..]` / `Option[T]`（`Union[T, None]`）
    Union(Vec<Ty>),
    Intersection(Vec<Ty>),
    /// タグの付いた型（`Intersection[list[int], Sorted]`）。タグかどうかは名前を引かないと分からないので、[`Ty::with_tags`] が作る。
    /// タグを書けない所（`Sorted` だけ・関数型の中）のものは、基が [`Ty::Plain`] になる（`decl` がエラーにする）
    Tagged(Box<Ty>, Vec<TagRef>),
    /// 関数型など、中を見ない型
    Plain(String),
}

/// 型に書いたタグ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TagRef {
    /// 修飾名
    pub(crate) name: String,
    /// 書いた名前（`m.Sorted`）
    pub(crate) written: String,
}

impl Ty {
    /// 値テンプレートがどこかにあるか。
    pub(crate) fn has_values(&self) -> bool {
        match self {
            Ty::Named { args, values, .. } => values.is_some() || args.iter().any(Ty::has_values),
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().any(Ty::has_values),
            Ty::Tagged(t, _) => t.has_values(),
            Ty::Plain(_) => false,
        }
    }

    /// 照らすもの（値テンプレートかタグ）がどこかにあるか。
    pub(crate) fn refined(&self) -> bool {
        self.has_values() || self.first_tag().is_some()
    }

    /// どこかに書いてあるタグ（最初の 1 つ）。
    pub(crate) fn first_tag(&self) -> Option<&TagRef> {
        match self {
            Ty::Named { args: ts, .. } | Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().find_map(Ty::first_tag),
            Ty::Tagged(_, tags) => tags.first(),
            Ty::Plain(_) => None,
        }
    }

    /// 中身を書き換えると崩れる条件（リストの長さ・要素の値テンプレートとタグ）を持つか。クラスの値テンプレートは、変わらない `let` なので崩れない。
    pub(crate) fn breakable(&self) -> bool {
        match self {
            Ty::Named { name, args, .. } if name == "tuple" => args.iter().any(Ty::breakable),
            Ty::Named { name, args, values } => (name == "list" && values.is_some()) || args.iter().any(Ty::refined),
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().any(Ty::breakable),
            Ty::Tagged(t, _) => t.breakable(),
            Ty::Plain(_) => false,
        }
    }

    /// タグの名前を見分けた写し。`tag` は、書いた名前がタグならその修飾名を返す。
    pub(crate) fn with_tags(&self, tag: &dyn Fn(&str) -> Option<String>) -> Ty {
        let all = |ts: &[Ty]| -> Vec<Ty> { ts.iter().map(|t| t.with_tags(tag)).collect() };
        let bare = |t: &Ty| match t {
            Ty::Named { name, args, values: None } if args.is_empty() => tag(name).map(|q| TagRef { name: q, written: name.clone() }),
            _ => None,
        };
        match self {
            Ty::Intersection(ts) => {
                let mut tags = Vec::new();
                let mut rest = Vec::new();
                for t in ts {
                    match (bare(t), t.with_tags(tag)) {
                        (Some(g), _) => tags.push(g),
                        // `Intersection[Intersection[T, A], B]`
                        (None, Ty::Tagged(t, more)) => {
                            tags.extend(more);
                            rest.push(*t);
                        }
                        (None, t) => rest.push(t),
                    }
                }
                let base = match rest.len() {
                    0 => Ty::Plain(String::new()),
                    1 => rest.remove(0),
                    _ => Ty::Intersection(rest),
                };
                if tags.is_empty() { base_of(self, base) } else { Ty::Tagged(Box::new(base), tags) }
            }
            t @ Ty::Named { name, args, values } => match bare(t) {
                Some(g) => Ty::Tagged(Box::new(Ty::Plain(String::new())), vec![g]),
                None => Ty::Named { name: name.clone(), args: all(args), values: values.clone() },
            },
            Ty::Union(ts) => Ty::Union(all(ts)),
            Ty::Tagged(t, tags) => Ty::Tagged(Box::new(t.with_tags(tag)), tags.clone()),
            // 関数型の中のタグは、値を通した呼び出しで照らせない
            Ty::Plain(s) => {
                let words = s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'));
                let tags: Vec<TagRef> = words.filter_map(|w| Some(TagRef { name: tag(w)?, written: w.to_string() })).collect();
                if tags.is_empty() { self.clone() } else { Ty::Tagged(Box::new(self.clone()), tags) }
            }
        }
    }

    /// 値テンプレートとタグを除いた綴り（`Mat[float]<|2, 3|>` → `Mat[float]`・`Intersection[list[int], Sorted]` → `list[int]`）。
    pub(crate) fn head(&self) -> String {
        let list = |ts: &[Ty]| ts.iter().map(Ty::head).collect::<Vec<_>>().join(", ");
        match self {
            Ty::Named { name, args, .. } if args.is_empty() => name.clone(),
            Ty::Named { name, args, .. } => format!("{name}[{}]", list(args)),
            Ty::Union(ts) => format!("Union[{}]", list(ts)),
            Ty::Intersection(ts) => format!("Intersection[{}]", list(ts)),
            // 書けない所のタグ（静的エラーになる）: 型検査が別のエラーを重ねない型にする
            Ty::Tagged(t, _) if matches!(**t, Ty::Plain(_)) => "object".to_string(),
            Ty::Tagged(t, _) => t.head(),
            Ty::Plain(s) => s.clone(),
        }
    }

    /// タグだけを除いた綴り（`Intersection[list[int]<|N|>, Sorted]` → `list[int]<|N|>`）。
    pub(crate) fn without_tags(&self) -> String {
        let list = |ts: &[Ty]| ts.iter().map(Ty::without_tags).collect::<Vec<_>>().join(", ");
        match self {
            Ty::Named { name, args, values } => {
                let args = if args.is_empty() { String::new() } else { format!("[{}]", list(args)) };
                let values = values.as_ref().and_then(|vs| crate::dep_syntax::values_text(vs, false)).map_or_else(String::new, |v| format!("<|{v}|>"));
                format!("{name}{args}{values}")
            }
            Ty::Union(ts) => format!("Union[{}]", list(ts)),
            Ty::Intersection(ts) => format!("Intersection[{}]", list(ts)),
            Ty::Tagged(t, _) => t.without_tags(),
            Ty::Plain(s) => s.clone(),
        }
    }

    /// 型テスト `x is ..` で確かめられる書き方。要素の型は実行時に分からないので、`Any` にするか省く
    /// （`list[list[float]<|2|>]` → `list[list<|2|>]`）。
    pub(crate) fn testable(&self) -> Ty {
        match self {
            Ty::Named { name, args, values } if is_container(name) => {
                let args = match args.iter().any(Ty::refined) {
                    true => args.iter().map(|t| if t.refined() { t.testable() } else { Ty::Plain("Any".to_string()) }).collect(),
                    false => Vec::new(),
                };
                Ty::Named { name: name.clone(), args, values: values.clone() }
            }
            t => t.clone(),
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
            Ty::Tagged(t, tags) => Ty::Tagged(Box::new(t.with_self(class)), tags.clone()),
            Ty::Plain(s) => Ty::Plain(s.clone()),
        }
    }

    /// 値テンプレートの式を `f` で写した写し。
    pub(crate) fn with_values(&self, f: &dyn Fn(&Expr) -> Expr) -> Ty {
        let all = |ts: &[Ty]| ts.iter().map(|t| t.with_values(f)).collect();
        match self {
            Ty::Named { name, args, values } => {
                Ty::Named { name: name.clone(), args: all(args), values: values.as_ref().map(|vs| vs.iter().map(f).collect()) }
            }
            Ty::Union(ts) => Ty::Union(all(ts)),
            Ty::Intersection(ts) => Ty::Intersection(all(ts)),
            Ty::Tagged(t, tags) => Ty::Tagged(Box::new(t.with_values(f)), tags.clone()),
            Ty::Plain(s) => Ty::Plain(s.clone()),
        }
    }

    /// 値テンプレートの式を全部 `f` に渡す。
    pub(crate) fn each_value<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        match self {
            Ty::Named { args, values, .. } => {
                values.iter().flatten().for_each(&mut *f);
                args.iter().for_each(|t| t.each_value(f));
            }
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().for_each(|t| t.each_value(f)),
            Ty::Tagged(t, _) => t.each_value(f),
            Ty::Plain(_) => {}
        }
    }
}

/// タグの無い `Intersection` は、書いたままの形に戻す（成員が 1 つでも）。
fn base_of(written: &Ty, base: Ty) -> Ty {
    match (written, base) {
        (Ty::Intersection(ts), base) if ts.len() == 1 => Ty::Intersection(vec![base]),
        (_, base) => base,
    }
}

/// 書き換えが、値のどこまで届くか: `depth` 段目（0 は値そのもの・1 は要素）の値の要素が、付け替えられうる。それより上の段は、同じ
/// ものが同じ数だけあるまま。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Touch {
    depth: u32,
    /// `depth` 段目の値の、要素の数も変わりうるか
    resized: bool,
}

impl Touch {
    /// 要素の数も、要素そのものも変わりうる
    pub(crate) const ALL: Touch = Touch { depth: 0, resized: true };
    /// 要素の数は変わらない（要素の付け替え）
    pub(crate) const SAME_LEN: Touch = Touch { depth: 0, resized: false };

    /// 値の `n` 段上の容器から見た、同じ書き換え。
    pub(crate) fn from_above(self, n: usize) -> Touch {
        Touch { depth: self.depth.saturating_add(u32::try_from(n).unwrap_or(u32::MAX)), ..self }
    }

    /// 要素から見た書き換え。`None` なら、要素ごと付け替えられうる。
    fn on_elements(self) -> Option<Touch> {
        Some(Touch { depth: self.depth.checked_sub(1)?, ..self })
    }

    /// 値そのものの要素の数が変わりうるか。
    pub(crate) fn resizes(self) -> bool {
        self.depth == 0 && self.resized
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
        /// 値テンプレート（`None` は書いていない＝不明。要素の `None` は計算できなかった値）
        values: Option<Vec<Option<Poly>>>,
        /// 付いているタグ（修飾名）
        tags: Vec<String>,
    },
    Union(Vec<Shape>),
}

impl Shape {
    /// 値テンプレートかタグをどこかに持つか（照らすものがあるか）。
    pub(crate) fn refined(&self) -> bool {
        match self {
            Shape::Any => false,
            Shape::Named { args, values, tags, .. } => values.is_some() || !tags.is_empty() || args.iter().any(Shape::refined),
            Shape::Union(ts) => ts.iter().any(Shape::refined),
        }
    }

    /// [`Ty::breakable`] の、形の版。
    pub(crate) fn breakable(&self) -> bool {
        match self {
            Shape::Any => false,
            Shape::Named { name, args, .. } if name == "tuple" => args.iter().any(Shape::breakable),
            Shape::Named { name, args, values, .. } => (name == "list" && values.is_some()) || args.iter().any(Shape::refined),
            Shape::Union(ts) => ts.iter().any(Shape::breakable),
        }
    }

    /// タグ `tags` を足した形。
    pub(crate) fn with_tags(mut self, more: &[TagRef]) -> Shape {
        if let Shape::Named { tags, .. } = &mut self {
            tags.extend(more.iter().map(|t| t.name.clone()));
            tags.sort_unstable();
            tags.dedup();
        }
        self
    }

    /// 中身を書き換えられる値の形か（そのタグは、書き換えると成り立たなくなる）。中の型が分からないタプルも含む。
    pub(crate) fn fragile(&self) -> bool {
        const FIXED: &[&str] = &["int", "uint", "float", "complex", "bool", "str", "bytes", "None", "frozenset"];
        match self {
            Shape::Any => true,
            Shape::Named { name, args, .. } if name == "tuple" => args.is_empty() || args.iter().any(Shape::fragile),
            Shape::Named { name, .. } => !FIXED.contains(&name.as_str()),
            Shape::Union(ts) => ts.iter().any(Shape::fragile),
        }
    }

    /// 書き換え `how` の後にも言える形: 崩れるタグ・リストの長さと、付け替えられうる要素の形を落とす。宣言した型の分は、書き換えの
    /// たびに照らしているので、書いた側（`effects.rs`）が付け直す。
    pub(crate) fn after(&self, how: Touch) -> Shape {
        // タプルの要素は付け替えられない。その中身が変わりうる
        let inside = |name: &str| how.on_elements().or_else(|| (name == "tuple").then_some(Touch::ALL));
        match self {
            Shape::Any => Shape::Any,
            Shape::Named { name, args, values, tags } => Shape::Named {
                name: name.clone(),
                args: inside(name).map_or_else(Vec::new, |how| args.iter().map(|a| a.after(how)).collect()),
                values: values.clone().filter(|_| name != "list" || !how.resizes()),
                tags: if self.fragile() { Vec::new() } else { tags.clone() },
            },
            Shape::Union(ts) => Shape::Union(ts.iter().map(|t| t.after(how)).collect()),
        }
    }

    /// どちらの形の値にも言える形（枝の合流）。
    pub(crate) fn join(&self, other: &Shape) -> Shape {
        match (self, other) {
            (a, b) if a == b => a.clone(),
            (Shape::Named { name: a, args: xs, values: vs, tags: s }, Shape::Named { name: b, args: ys, values: ws, tags: t }) if a == b => Shape::Named {
                name: a.clone(),
                args: match xs.len() == ys.len() {
                    true => xs.iter().zip(ys).map(|(x, y)| x.join(y)).collect(),
                    false => Vec::new(),
                },
                values: vs.as_ref().zip(ws.as_ref()).and_then(|(vs, ws)| {
                    let both: Vec<Option<Poly>> = vs.iter().zip(ws).map(|(v, w)| v.clone().filter(|_| v == w)).collect();
                    both.iter().any(Option::is_some).then_some(both)
                }),
                tags: s.iter().filter(|g| t.contains(g)).cloned().collect(),
            },
            (Shape::Union(ts), Shape::Union(us)) => us.iter().fold(Shape::Union(ts.clone()), |s, u| s.or_else(u)),
            (Shape::Union(ts), t @ Shape::Named { .. }) | (t @ Shape::Named { .. }, Shape::Union(ts)) if ts.iter().any(|u| u.same_head(t)) => {
                Shape::Union(ts.clone()).or_else(t)
            }
            _ => Shape::Any,
        }
    }

    /// `Union` の形 `self` の値か、形 `other` の値かのどちらか。
    fn or_else(self, other: &Shape) -> Shape {
        let Shape::Union(mut ts) = self else { return self.join(other) };
        if !ts.iter().any(|t| t.same_head(other) || t == other) {
            ts.push(other.clone());
        }
        // 同じ頭のものは、どれにも合う値だけが入っている（`Flow::check_fits`）
        ts.iter_mut().filter(|t| t.same_head(other)).for_each(|t| *t = t.join(other));
        Shape::Union(ts)
    }

    pub(crate) fn same_head(&self, other: &Shape) -> bool {
        matches!((self, other), (Shape::Named { name: x, .. }, Shape::Named { name: y, .. }) if x == y)
    }

    /// 同じ値について分かった 2 つの形をまとめる（`self` のほうを先に見る）。
    pub(crate) fn meet(&self, other: &Shape) -> Shape {
        match (self, other) {
            (Shape::Named { name: a, args: xs, values: vs, tags: s }, Shape::Named { name: b, args: ys, values: ws, tags: t }) if a == b => {
                let args = match xs.len() == ys.len() {
                    true => xs.iter().zip(ys).map(|(x, y)| x.meet(y)).collect(),
                    // 書き換えた後の形は、要素について何も言わない
                    false if xs.is_empty() => ys.clone(),
                    false => xs.clone(),
                };
                let mut tags = [&s[..], &t[..]].concat();
                tags.sort_unstable();
                tags.dedup();
                let values = match (vs, ws) {
                    (Some(vs), Some(ws)) => Some(vs.iter().zip(ws).map(|(v, w)| v.clone().or_else(|| w.clone())).collect()),
                    (vs, ws) => vs.clone().or_else(|| ws.clone()),
                };
                Shape::Named { name: a.clone(), args, values, tags }
            }
            (Shape::Union(ts), Shape::Named { .. }) => match ts.iter().find(|t| t.same_head(other)) {
                Some(t) => t.meet(other),
                None => self.clone(),
            },
            (Shape::Union(ts), Shape::Union(us)) => {
                let one = |t: &Shape| us.iter().find(|u| t.same_head(u)).map_or_else(|| t.clone(), |u| t.meet(u));
                Shape::Union(ts.iter().map(one).collect())
            }
            (Shape::Any, y) => y.clone(),
            (x, _) => x.clone(),
        }
    }

    /// 値テンプレートの中の記号。
    pub(crate) fn atoms(&self, out: &mut Vec<Atom>) {
        match self {
            Shape::Any => {}
            Shape::Named { args, values, .. } => {
                out.extend(values.iter().flatten().flatten().flat_map(Poly::atoms));
                args.iter().for_each(|t| t.atoms(out));
            }
            Shape::Union(ts) => ts.iter().for_each(|t| t.atoms(out)),
        }
    }

    /// 値そのものの長さのほかの、リストの長さ（要素・`Option` の中のリスト）。そのリストが 1 つも無ければ、0 より小さい数も書けてしまう。
    pub(crate) fn inner_lengths(&self, out: &mut Vec<Poly>) {
        fn go(t: &Shape, inner: bool, out: &mut Vec<Poly>) {
            match t {
                Shape::Any => {}
                Shape::Named { name, args, values, .. } => {
                    if inner && name == "list" {
                        out.extend(values.iter().flatten().flatten().cloned());
                    }
                    args.iter().for_each(|t| go(t, true, out));
                }
                Shape::Union(ts) => ts.iter().for_each(|t| go(t, true, out)),
            }
        }
        go(self, false, out);
        out.dedup();
    }

    /// 要素の型（`dict` は値の型・タプルは無い）。
    pub(crate) fn elem(&self) -> Option<&Shape> {
        match self {
            Shape::Named { name, args, .. } => match name.as_str() {
                "list" | "set" | "frozenset" | "fixed_list" => args.first(),
                "dict" => args.get(1),
                _ => None,
            },
            _ => None,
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

/// 型テストが要素に入って確かめる容器か。
pub(crate) fn is_container(name: &str) -> bool {
    matches!(name, "list" | "dict" | "tuple")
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
    // 区切り `<|` / `|>` の 2 文字目の位置
    let mut skip = None;
    crate::dep_syntax::each_char(ann, &mut |i, c, quoted| {
        if skip == Some(i) {
            return;
        }
        match delimiter(ann, i, quoted) {
            Some(open) => {
                depth = if open { depth + 1 } else { depth.saturating_sub(1) };
                skip = Some(i + 1);
            }
            None if depth == 0 => out.push(c),
            None => {}
        }
    });
    std::borrow::Cow::Owned(out)
}

/// `ann` の位置 `i` から値テンプレートの区切りが始まるか（`<|` なら `true`・`|>` なら `false`）。文字列の中（`quoted`）は見ない。
fn delimiter(ann: &str, i: usize, quoted: bool) -> Option<bool> {
    match ann.as_bytes().get(i..i + 2) {
        Some(b"<|") if !quoted => Some(true),
        Some(b"|>") if !quoted => Some(false),
        _ => None,
    }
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

    pub(crate) fn known(&self, key: &str) -> Option<Rc<Ty>> {
        self.0.get(key).cloned()
    }

    pub(crate) fn put(&mut self, key: String, t: Ty) -> Rc<Ty> {
        let t = Rc::new(t);
        self.0.insert(key, Rc::clone(&t));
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
        let (mut depth, mut end) = (0usize, None);
        crate::dep_syntax::each_char(rest, &mut |i, _, quoted| match delimiter(rest, i, quoted) {
            Some(true) => depth += 1,
            Some(false) if depth == 0 => end = end.or(Some(i)),
            Some(false) => depth -= 1,
            None => {}
        });
        let end = end?;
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
