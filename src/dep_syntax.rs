// dep_syntax.rs — 制限付き依存型の構文（値テンプレート `<|N|>`・前提条件 `{..}`・タグ・dependent_types_plan.md の D-4・D-5・D-11）の
// 書き方と、消した後の名前。構文木の型は `ast/dependent.rs`。
//
// 型注釈の `<| |>` は型の文字列（`list[float]<|N + 1|>`）の中に、式の書き方（[`text`]）のまま入る。型検査・VM・ネイティブコンパイルが
// 見るのは、これらを消した構文木（`type_check::refine::lower`）で、依存型の検査（`type_check::refine`）だけが元の構文木を見る。

use std::sync::atomic::{AtomicBool, Ordering};

use crate::ast::{BinOp, CallArg, DepExpr, DepSig, DictEntry, Expr, SeqEntry, UnaryOp, ValueParam};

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
                    CallArg::Variadic(_) | CallArg::VariadicSpread(_) => other()?,
                })
            })
            .collect::<Option<Vec<_>>>()
            .map(|xs| xs.join(", "))
    };
    Some(match e {
        Expr::Int(k) => k.to_string(),
        // 読み直せる形で書く（`1e999` は無限大）
        Expr::Float(x) if x.is_infinite() => "1e999".to_string(),
        Expr::Float(x) => format!("{x:?}"),
        Expr::ImaginaryLit(x) => format!("{x:?}j"),
        Expr::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Expr::None => "None".to_string(),
        Expr::Str(s) if short && s.chars().count() > 20 => "\"..\"".to_string(),
        Expr::Str(s) => quoted(s),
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
        Expr::Call { .. } if bytes_literal(e).is_some() => quoted_bytes(&bytes_literal(e)?),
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
        Expr::Tuple(xs) if !xs.iter().any(|x| x.is_spread()) => match &xs[..] {
            [x] => format!("({},)", text(x.expr())?),
            xs => format!("({})", xs.iter().map(|x| text(x.expr())).collect::<Option<Vec<_>>>()?.join(", ")),
        },
        Expr::Set(xs) if !xs.is_empty() && !xs.iter().any(|x| x.is_spread()) => {
            format!("{{{}}}", xs.iter().map(|x| text(x.expr())).collect::<Option<Vec<_>>>()?.join(", "))
        }
        Expr::Dict(xs, _) => {
            let pair = |d: &DictEntry| match d {
                DictEntry::Pair(k, v) => Some(format!("{}: {}", text(k)?, text(v)?)),
                DictEntry::Spread(e) => Some(format!("**{}", text(e)?)),
            };
            format!("{{{}}}", xs.iter().map(pair).collect::<Option<Vec<_>>>()?.join(", "))
        }
        Expr::TemplateInstantiate { base, type_args } => format!("{}[{}]", operand(base)?, type_args.join(", ")),
        Expr::IsType { expr, negated, type_name, .. } => {
            format!("{} is {}{type_name}", at_least(expr, COMPARE + 1)?, if *negated { "not " } else { "" })
        }
        Expr::MustBe { expr, guard_type, .. } => format!("{} mustbe {guard_type}", at_least(expr, COMPARE + 1)?),
        Expr::Dep(d) => match &**d {
            DepExpr::ValueArgs { base, values } => format!("{}<|{}|>", operand(base)?, values_text(values, short)?),
            DepExpr::Assume { value, tag, .. } => format!("{} assume {tag}", operand(value)?),
        },
        _ => return other(),
    })
}

/// 文字列リテラルの書き方。字句解析が読むエスケープ（`\n` `\t` `\r` `\0` `\\` `\"`）だけを使う。
pub(crate) fn quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            '\\' | '"' => out.extend(['\\', c]),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `b"..."` の中身。パーサが組み込みの `bytes([..])` の呼び出し（位置の無いもの）にしている。
pub(crate) fn bytes_literal(e: &Expr) -> Option<Vec<u8>> {
    let Expr::Call { func, args, .. } = e else { return None };
    let (Expr::Ident { name, span, .. }, [CallArg::Positional(Expr::List(xs, _))]) = (&**func, &args[..]) else { return None };
    if name != "bytes" || span.line != 0 {
        return None;
    }
    let byte = |x: &SeqEntry| match x.expr() {
        Expr::Int(k) => u8::try_from(*k).ok(),
        _ => None,
    };
    xs.iter().map(byte).collect()
}

/// bytes リテラルの書き方。
pub(crate) fn quoted_bytes(bs: &[u8]) -> String {
    let one = |b: &u8| if (32..127).contains(b) && !b"\"\\".contains(b) { char::from(*b).to_string() } else { format!("\\x{b:02x}") };
    format!("b\"{}\"", bs.iter().map(one).collect::<String>())
}

/// 型の文字列を、文字列リテラル（値テンプレートの `<|"m/s"|>`）の中かどうかとともに、1 文字ずつ渡す。
pub(crate) fn each_char(ty: &str, f: &mut dyn FnMut(usize, char, bool)) {
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in ty.char_indices() {
        let closes = quoted && c == '"' && !escaped;
        f(i, c, quoted || c == '"');
        escaped = quoted && c == '\\' && !escaped;
        quoted = if quoted { !closes } else { c == '"' };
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
    // 区切り `<|` / `|>` の 2 文字目の位置
    let mut skip = None;
    each_char(ann, &mut |i, c, quoted| {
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
pub(crate) fn delimiter(ann: &str, i: usize, quoted: bool) -> Option<bool> {
    match ann.as_bytes().get(i..i + 2) {
        Some(b"<|") if !quoted => Some(true),
        Some(b"|>") if !quoted => Some(false),
        _ => None,
    }
}

/// 値テンプレートの中の名前が、書いた宣言の値テンプレートか仮引数を指すことの印（名前の後ろに付ける・metafn_env_plan.md 4-2）。
///
/// `reflect(..)` の `.type` が付け、別の場所へ置くときに照らして外す。型の値の中とそれを差し込んだ `Code` の中にだけ現れる。名前の一部として字句に
/// なる文字なので、型の値を組み立て直しても失われない。
pub(crate) const BOUND: char = '\u{A78F}';

/// 型の文字列から [`BOUND`] を除いたもの（利用者に見せる形）。
pub(crate) fn without_bound(ty: &str) -> std::borrow::Cow<'_, str> {
    if ty.contains(BOUND) { ty.replace(BOUND, "").into() } else { ty.into() }
}

/// 型の文字列の `<| |>` の中にある名前のうち、`names` にあるものに [`BOUND`] を付ける。
///
/// 例: `names` が `N` なら、`dict[N,list[int]<|N + K|>]` の `<| |>` の中の `N` だけに付く。
pub(crate) fn mark_bound(ty: &str, names: &[&str]) -> String {
    map_names(ty, &mut |name, of_self| (!of_self && names.contains(&name)).then(|| format!("{name}{BOUND}")))
}

/// `reflect(V<|3|>)` を、`reflect(V)` の、この名前のメソッドの呼び出しとして読む（利用者には書けない名前・metafn_env_plan.md 4-3）。
pub(crate) const GIVEN_VALUES: &str = "<|..|>";

/// 型の文字列の `<| |>` の中にある名前を置き換える（`with` が `None` を返した名前はそのまま）。`self.N` は `self.` ごと 1 つの名前とし、`with` の
/// 2 つ目の引数を `true` にする。ほかの属性の名前（`c.N`）と文字列の中は見ない。
pub(crate) fn map_names(ty: &str, with: &mut dyn FnMut(&str, bool) -> Option<String>) -> String {
    let mut out = String::with_capacity(ty.len());
    // 読んでいる途中の名前の始まり（`out` の中の位置）
    let mut word: Option<usize> = None;
    let mut depth = 0usize;
    let mut finish = |out: &mut String, word: &mut Option<usize>| {
        let Some(at) = word.take() else { return };
        let from = match out[..at].strip_suffix('.') {
            None => at,
            Some(object) => match object.strip_suffix("self") {
                Some(before) if !before.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') => before.len(),
                _ => return,
            },
        };
        if let Some(new) = with(&out[at..], from < at) {
            out.truncate(from);
            out.push_str(&new);
        }
    };
    each_char(ty, &mut |at, c, in_text| {
        let part_of_name = !in_text && depth > 0 && (c.is_alphanumeric() || c == '_');
        if !part_of_name {
            finish(&mut out, &mut word);
        } else if word.is_none() {
            word = Some(out.len());
        }
        match delimiter(ty, at, in_text) {
            Some(true) => depth += 1,
            Some(false) => depth = depth.saturating_sub(1),
            None => {}
        }
        out.push(c);
    });
    out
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
        Expr::MustBe { .. } | Expr::IsType { .. } => COMPARE,
        Expr::Cast { .. } => 0,
        Expr::Dep(d) if matches!(**d, DepExpr::Assume { .. }) => 0,
        _ => ATOM,
    }
}

/// 関数・クラスの宣言の値テンプレート `<|N: int, unit: str|>`。無ければ空。
pub(crate) fn params_text(sig: &DepSig) -> String {
    values_decl(&sig.values)
}

/// 前提条件 ` {条件}`（前に空白を 1 つ置く）。無ければ空。
#[cfg(feature = "editor")]
pub(crate) fn cond_text(sig: &DepSig) -> String {
    sig.cond.as_ref().map(|c| format!(" {{{}}}", shown(c))).unwrap_or_default()
}

/// 値テンプレートの宣言 `<|N: int, unit: str|>`。無ければ空。
pub(crate) fn values_decl(values: &[ValueParam]) -> String {
    match values.is_empty() {
        true => String::new(),
        false => format!("<|{}|>", values.iter().map(|v| format!("{}: {}", v.name, v.ty)).collect::<Vec<_>>().join(", ")),
    }
}

/// `<| |>` の中身（`N, M + 1`）。
pub(crate) fn values_text(values: &[Expr], short: bool) -> Option<String> {
    Some(values.iter().map(|v| render(v, short)).collect::<Option<Vec<_>>>()?.join(", "))
}
