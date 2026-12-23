// dep_syntax.rs — 制限付き依存型の構文木（値の引数 `<|N|>`・前提条件 `{..}`・タグ・dependent_types_plan.md の D-4・D-5・D-11）。
//
// 型注釈の `<| |>` は型の文字列（`list[float]<|N + 1|>`）の中に、式の書き方（[`text`]）のまま入る。型検査・VM・ネイティブコンパイルが
// 見るのは、これらを消した構文木（`type_check::refine::lower`）で、依存型の検査（`type_check::refine`）だけが元の構文木を見る。

use std::sync::atomic::{AtomicBool, Ordering};

use crate::ast::{BinOp, CallArg, Expr, UnaryOp};
use crate::token::Span;

/// 関数・クラスの宣言に書いた依存型の部分。
#[derive(Debug, Clone, Default)]
pub struct DepSig {
    /// 値の引数の宣言 `<|N: int, M: int|>`（型は `int` だけ）
    pub values: Vec<ValueParam>,
    /// 前提条件 `{0 <= i and i < N}`（関数だけ）
    pub cond: Option<Expr>,
}

/// 値の引数の宣言 1 つ。
#[derive(Debug, Clone)]
pub struct ValueParam {
    pub name: String,
    pub span: Span,
}

/// 依存型の式。
#[derive(Debug, Clone)]
pub enum DepExpr {
    /// 呼び先に付けた値の引数 `dot<|3|>` / `Mat<|2, 3|>`（必ず [`Expr::Call`] の `func` に入る）
    ValueArgs { base: Expr, values: Vec<Expr> },
    /// `x assume Sorted`
    Assume { value: Expr, tag: String, span: Span },
}

/// 依存型の構文を 1 度でも読んだか。読んでいなければ、消す処理も検査も丸ごと飛ばせる（使わないプログラムの時間を変えない・目標 3）。
/// 一度立てたら下ろさない: 取り込んだモジュールは解析をまたいで保持されるので、下ろすと見落とす。
static SEEN: AtomicBool = AtomicBool::new(false);

/// 呼ぶ側が示す条件を持つメソッド `m` の、条件を実行時に確かめる入口（名前は [`CHECKED`] を前に付けたもの・`type_check::refine::lower` が足す・3-4）。
/// 静的に照らせない呼び出し（Python から・`getattr`）はこちらを呼ぶ。
pub(crate) const CHECKED: &str = "__checked__";
/// 型に `<| |>` を持つ `mut` フィールド `x` へ、長さを確かめてから書く入口（名前は [`CHECKED_SET`] を前に付けたもの・Python から・`setattr`）。
pub(crate) const CHECKED_SET: &str = "__checked_set__";

/// タグを消した後のクラスの、述語を呼ぶ静的メソッド `holds(value) -> bool`。
pub(crate) const TAG_HOLDS: &str = "__checked__holds";
/// `assume` を確かめるモードで `x assume Sorted` が呼ぶ静的メソッド。述語が偽なら `AssertionError`、真なら値をそのまま返す。
pub(crate) const TAG_ASSUMED: &str = "__checked__assumed";

/// `assume` の場所で述語を走らせて確かめるか（`AR_CHECK_ASSUME=1`・`--check-assume`・dependent_types_plan.md の D-12）。
static CHECK_ASSUMES: AtomicBool = AtomicBool::new(false);

/// 以後に型検査するプログラムの `assume` を確かめる（exe の入口だけが呼ぶ）。
#[cfg_attr(feature = "editor", allow(dead_code))]
pub(crate) fn check_assumes() {
    CHECK_ASSUMES.store(true, Ordering::Relaxed);
}

pub(crate) fn checks_assumes() -> bool {
    CHECK_ASSUMES.load(Ordering::Relaxed)
}

/// 消した後の構文木に足したノードの番号は、ここから始まる（パーサが振った番号とは重ならない）。
pub(crate) const FIRST_NODE: u32 = 1 << 30;

/// 確認用の入口の名前か（利用者には見せない）。
pub(crate) fn is_checked_entry(name: &str) -> bool {
    name.starts_with(CHECKED) || name.starts_with(CHECKED_SET)
}

/// パーサが依存型の構文を読んだ。
pub(crate) fn note() {
    SEEN.store(true, Ordering::Relaxed);
}

pub(crate) fn seen() -> bool {
    SEEN.load(Ordering::Relaxed)
}

/// 消し忘れた依存型の構文が後の段へ届いたときのエラー（型検査の入口を通らずに走らせたときだけ）。
pub(crate) fn not_lowered() -> String {
    "InternalError: dependent-type syntax reached this stage without being lowered (the program was not type-checked)".to_string()
}

/// 式を Arrow のソースの形で書く（型の文字列の `<| |>`・`.ars`）。書けない形は `None`。
pub(crate) fn text(e: &Expr) -> Option<String> {
    render(e, false)
}

/// [`text`] と同じ。ほかの式の中へそのまま置けるように、要るときは括弧で包む（`not` の後の `a or b`）。
pub(crate) fn enclosed(e: &Expr) -> Option<String> {
    text(e).map(|t| if strength(e) < ATOM { format!("({t})") } else { t })
}

/// 式の短い書き方（エラーの文面）。長いもの・書けない形は `..` にする。
pub(crate) fn shown(e: &Expr) -> String {
    render(e, true).unwrap_or_else(|| "..".to_string())
}

/// `short`: 書けない部分を `..` にして続ける（`None` を返さない）。
fn render(e: &Expr, short: bool) -> Option<String> {
    let other = || short.then(|| "..".to_string());
    let text = |e: &Expr| render(e, short);
    // 結び付きが `min` より弱い式は括弧で包む
    let at_least = |e: &Expr, min: u8| match strength(e) < min {
        true => text(e).map(|t| format!("({t})")),
        false => text(e),
    };
    // `.`・`(..)`・`[..]` の左に置く式
    let operand = |e: &Expr| at_least(e, ATOM);
    let args = |xs: &[CallArg]| {
        xs.iter()
            .map(|a| {
                Some(match a {
                    CallArg::Positional(e) => text(e)?,
                    CallArg::Keyword { name, value } => format!("{name} = {}", text(value)?),
                    CallArg::Spread(e) => format!("*{}", text(e)?),
                    CallArg::KwSpread(e) => format!("**{}", text(e)?),
                    CallArg::Variadic(_) => other()?,
                })
            })
            .collect::<Option<Vec<_>>>()
            .map(|xs| xs.join(", "))
    };
    Some(match e {
        Expr::Int(k) => k.to_string(),
        Expr::Float(x) => format!("{x:?}"),
        Expr::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Expr::None => "None".to_string(),
        Expr::Str(s) if short && s.chars().count() > 20 => "\"..\"".to_string(),
        Expr::Str(s) if !s.contains(['"', '\\', '\n', '\r', '\t', '\0']) => format!("\"{s}\""),
        Expr::Ident { name, .. } => name.clone(),
        Expr::LocalVar(n) => format!("local::{n}"),
        Expr::Attr { object, attr, .. } => format!("{}.{attr}", operand(object)?),
        Expr::Subscript { object, index, .. } => format!("{}[{}]", operand(object)?, text(index)?),
        Expr::Slice { begin, end, step } => {
            let part = |e: &Option<Box<Expr>>| match e {
                Some(e) => text(e),
                None => Some(String::new()),
            };
            let tail = match step {
                Some(s) => format!(":{}", text(s)?),
                None => String::new(),
            };
            format!("{}:{}{tail}", part(begin)?, part(end)?)
        }
        Expr::Call { func, args: xs, .. } => format!("{}({})", operand(func)?, args(xs)?),
        Expr::BinOp { op, left, right, .. } => {
            // `a - (b - c)` の括弧を落とさない: 左から結び付く演算子は右の辺、`**` は左の辺、比較は両方の辺をもう 1 段強くする
            let s = strength(e);
            let (l, r) = match op {
                BinOp::Pow => (s + 1, s),
                _ if s == COMPARE => (s + 1, s + 1),
                _ => (s, s + 1),
            };
            format!("{} {} {}", at_least(left, l)?, op.as_str(), at_least(right, r)?)
        }
        Expr::UnaryOp { op, operand: x } => {
            let x = at_least(x, strength(e))?;
            match op {
                UnaryOp::Neg => format!("-{x}"),
                UnaryOp::Not => format!("not {x}"),
                UnaryOp::BitNot => format!("~{x}"),
            }
        }
        Expr::List(xs, _) if short && xs.len() > 4 => "[..]".to_string(),
        Expr::List(xs, _) if !xs.iter().any(|x| x.is_spread()) => {
            format!("[{}]", xs.iter().map(|x| text(x.expr())).collect::<Option<Vec<_>>>()?.join(", "))
        }
        Expr::Dep(d) => match &**d {
            DepExpr::ValueArgs { base, values } => format!("{}<|{}|>", operand(base)?, values_text(values, short)?),
            DepExpr::Assume { value, tag, .. } => format!("{} assume {tag}", operand(value)?),
        },
        _ => return other(),
    })
}

/// 比較の結び付き（[`strength`]）。
const COMPARE: u8 = 4;
/// 括弧の要らない式（名前・リテラル・呼び出し・添字）の結び付き（[`strength`]）。
const ATOM: u8 = 13;

/// 式の結び付きの強さ（docs/grammar/03_expressions.md の優先順位の表の順）。
fn strength(e: &Expr) -> u8 {
    match e {
        Expr::BinOp { op, .. } => match op {
            BinOp::Or => 1,
            BinOp::And => 2,
            BinOp::BitOr => 5,
            BinOp::BitXor => 6,
            BinOp::BitAnd => 7,
            BinOp::LShift | BinOp::RShift => 8,
            BinOp::Add | BinOp::Sub => 9,
            BinOp::Mul | BinOp::Div | BinOp::FloorDiv | BinOp::Mod => 10,
            BinOp::Pow => 12,
            _ => COMPARE,
        },
        Expr::UnaryOp { op: UnaryOp::Not, .. } => 3,
        Expr::UnaryOp { .. } => 11,
        Expr::Int(k) if *k < 0 => 11,
        Expr::Cast { .. } | Expr::MustBe { .. } | Expr::IsType { .. } => 0,
        Expr::Dep(d) if matches!(**d, DepExpr::Assume { .. }) => 0,
        _ => ATOM,
    }
}

/// 関数・クラスの宣言の値の引数 `<|N: int, M: int|>`。無ければ空。
pub(crate) fn params_text(sig: &DepSig) -> String {
    values_decl(&sig.values)
}

/// 前提条件 ` {条件}`（前に空白を 1 つ置く）。無ければ空。
#[cfg(feature = "editor")]
pub(crate) fn cond_text(sig: &DepSig) -> String {
    sig.cond.as_ref().map(|c| format!(" {{{}}}", shown(c))).unwrap_or_default()
}

/// 値の引数の宣言 `<|N: int, M: int|>`。無ければ空。
pub(crate) fn values_decl(values: &[ValueParam]) -> String {
    match values.is_empty() {
        true => String::new(),
        false => format!("<|{}|>", values.iter().map(|v| format!("{}: int", v.name)).collect::<Vec<_>>().join(", ")),
    }
}

/// `<| |>` の中身（`N, M + 1`）。
pub(crate) fn values_text(values: &[Expr], short: bool) -> Option<String> {
    Some(values.iter().map(|v| render(v, short)).collect::<Option<Vec<_>>>()?.join(", "))
}
