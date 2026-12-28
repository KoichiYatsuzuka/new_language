// meta_expand/merge.rs — 同時適用 `![a, b]` の結果を合わせる（docs/grammar/14_metafunctions.md 7.4・metafn_env_plan.md 5-3）。
//
// どの装飾子にも元の宣言を渡し、置いたコードを元のコード（`m.code()`）と、字句の並びで比べる。比べる単位は、最上位では文、クラスと
// enum の宣言では頭の行とメンバー。
//
//   足したもの          全部残す。違う装飾子が同じ名前を足せばエラー
//   変えた・消したもの  変えた装飾子が 1 つだけならその形にする。違う形に変えたものが 2 つあればエラー
//
// ⚠ 構文木では比べない: 同じソースでも、読むたびにノードの番号が変わる。

use crate::{
    ast::{CodeLine, CodePiece},
    token::{Spanned, Token},
};

/// 装飾子 1 つが置いたコード。
pub(super) struct Placed {
    /// エラーに出す装飾子の呼び名（`` `!repeat(...)` ``）
    pub(super) label: String,
    pub(super) code: Vec<CodeLine>,
    /// `code` の文（[`split`] の段 0）ごとの、宣言する名前
    pub(super) names: Vec<Vec<String>>,
}

/// 元の宣言のコード `base`（記録の無い変数の束縛なら空）と、名前 `name`。装飾子が置いたコードを 1 つに合わせる。
pub(super) fn merge(base: &[CodeLine], name: &str, all: &[Placed]) -> Result<Vec<CodeLine>, String> {
    let (mut before, mut after) = (Vec::new(), Vec::new());
    let mut added = Added::default();
    let mut versions = Vec::new();
    for p in all {
        let chunks = split(&p.code, 0);
        let same = chunks.iter().position(|c| same_tokens(c, base));
        let at = same.or_else(|| p.names.iter().position(|d| d.iter().any(|n| n == name)));
        for (i, chunk) in chunks.iter().enumerate() {
            if Some(i) == at {
                continue;
            }
            for n in &p.names[i] {
                added.note(n, &p.label, "")?;
            }
            // 元の宣言を消した装飾子の文は、宣言の後に置く
            if at.is_some_and(|at| i < at) { &mut before } else { &mut after }.extend_from_slice(chunk);
        }
        versions.push(Version { label: &p.label, code: at.map(|i| chunks[i]) });
    }
    let kept = match is_type(base) && versions.iter().all(|v| v.code.is_none_or(is_type)) {
        true => merge_type(base, name, &versions)?,
        false => pick(Some(base), &versions, &format!("'{name}'"))?.unwrap_or_default().to_vec(),
    };
    Ok([before, kept, after].concat())
}

/// 同じ部分の、装飾子ごとの形。消していれば `None`。
struct Version<'a> {
    label: &'a str,
    code: Option<&'a [CodeLine]>,
}

/// 元の形 `base` から変えた形を選ぶ。違う形に変えたものが 2 つあればエラー。`what`: エラーに出す呼び名。
fn pick<'a>(base: Option<&'a [CodeLine]>, versions: &[Version<'a>], what: &str) -> Result<Option<&'a [CodeLine]>, String> {
    let equal = |a: Option<&[CodeLine]>, b: Option<&[CodeLine]>| match (a, b) {
        (Some(a), Some(b)) => same_tokens(a, b),
        (a, b) => a.is_none() && b.is_none(),
    };
    let mut changed = versions.iter().filter(|v| !equal(v.code, base));
    let Some(first) = changed.next() else { return Ok(base) };
    match changed.find(|v| !equal(v.code, first.code)) {
        None => Ok(first.code),
        Some(other) => Err(format!("{} and {} change {what} in different ways", first.label, other.label)),
    }
}

/// 足した名前と、足した装飾子。
#[derive(Default)]
struct Added<'a>(Vec<(String, &'a str)>);

impl<'a> Added<'a> {
    /// `whose`: エラーに出す足した先（` to 'P'`）。
    fn note(&mut self, name: &str, label: &'a str, whose: &str) -> Result<(), String> {
        // 1 つの装飾子が同じ名前を 2 つ足すのは、多重定義
        if let Some((_, other)) = self.0.iter().find(|(n, by)| n == name && !std::ptr::eq(*by, label)) {
            return Err(format!("{other} and {label} both add '{name}'{whose}"));
        }
        self.0.push((name.to_string(), label));
        Ok(())
    }
}

// ── クラスと enum の宣言 ─────────────────────────────────────────────

/// 本体のメンバー 1 つと、それが入る区切り（`private:` など。無ければ public）。
#[derive(Clone, Copy)]
struct Member<'a> {
    code: &'a [CodeLine],
    section: Option<&'a CodeLine>,
}

impl Member<'_> {
    fn same(&self, other: &Self) -> bool {
        section_token(self.section) == section_token(other.section) && same_tokens(self.code, other.code)
    }
}

/// 区切りの種類。区切りを書いていないのは `public:` と同じ。
fn section_token(line: Option<&CodeLine>) -> &Token {
    line.and_then(first_token).unwrap_or(&Token::Public)
}

/// 頭の行と、本体のメンバー。
fn parts(code: &[CodeLine]) -> (&[CodeLine], Vec<Member<'_>>) {
    let head = code.iter().position(|l| l.indent > 0).unwrap_or(code.len());
    let mut section = None;
    let mut members = Vec::new();
    for chunk in split(&code[head..], 1) {
        match first_token(&chunk[0]) {
            Some(Token::Public | Token::Private | Token::Protected) => section = Some(&chunk[0]),
            _ => members.push(Member { code: chunk, section }),
        }
    }
    (&code[..head], members)
}

fn merge_type(base: &[CodeLine], name: &str, versions: &[Version<'_>]) -> Result<Vec<CodeLine>, String> {
    // 宣言ごと消した装飾子があれば、ほかは変えていないときだけ消える
    if versions.iter().any(|v| v.code.is_none()) {
        return Ok(pick(Some(base), versions, &format!("'{name}'"))?.unwrap_or_default().to_vec());
    }
    let (head, members) = parts(base);
    let read: Vec<(&str, &[CodeLine], Vec<Member<'_>>)> = versions
        .iter()
        .map(|v| {
            let (head, members) = parts(v.code.unwrap_or_default());
            (v.label, head, members)
        })
        .collect();
    let heads: Vec<Version<'_>> = read.iter().map(|(label, head, _)| Version { label, code: Some(head) }).collect();
    let head = pick(Some(head), &heads, &format!("the first line of '{name}'"))?.unwrap_or_default();

    // 元のメンバーごとに、装飾子ごとの形。`put[i]`: 元のメンバー `i` 個の後に足したもの
    let mut forms: Vec<Vec<(&str, Option<Member<'_>>)>> = vec![Vec::new(); members.len()];
    let mut put: Vec<Vec<Member<'_>>> = vec![Vec::new(); members.len() + 1];
    let mut added = Added::default();
    for (label, _, now) in &read {
        let pairs = pair_up(&members, now);
        let mut seen = 0;
        for (member, was) in now.iter().zip(&pairs) {
            match was {
                Some(i) => seen = i + 1,
                None => {
                    if let Some(n) = member_name(member.code) {
                        added.note(n, label, &format!(" to '{name}'"))?;
                    }
                    put[seen].push(*member);
                }
            }
        }
        for (i, forms) in forms.iter_mut().enumerate() {
            forms.push((label, pairs.iter().position(|p| *p == Some(i)).map(|at| now[at])));
        }
    }
    let mut body = std::mem::take(&mut put[0]);
    for (i, was) in members.iter().enumerate() {
        body.extend(pick_member(was, &forms[i], name)?);
        body.append(&mut put[i + 1]);
    }
    Ok(written(head, &body))
}

/// `now` のメンバーが、元の `was` のどれに当たるか。同じ字句のものどうしを先に、残りは同じ名前のものどうしを前から順に組にする。
fn pair_up(was: &[Member<'_>], now: &[Member<'_>]) -> Vec<Option<usize>> {
    let mut pairs = vec![None; now.len()];
    let mut free = vec![true; was.len()];
    let mut join = |fits: &dyn Fn(&Member<'_>, &Member<'_>) -> bool| {
        for (member, pair) in now.iter().zip(&mut pairs).filter(|(_, p)| p.is_none()) {
            *pair = (0..was.len()).find(|&i| free[i] && fits(&was[i], member));
            if let Some(i) = *pair {
                free[i] = false;
            }
        }
    };
    join(&|a, b| a.same(b));
    join(&|a, b| member_name(a.code).is_some_and(|n| member_name(b.code) == Some(n)));
    pairs
}

/// 元のメンバー `was` の、変えた後の形（消したなら `None`）。
fn pick_member<'a>(was: &Member<'a>, forms: &[(&str, Option<Member<'a>>)], owner: &str) -> Result<Option<Member<'a>>, String> {
    let equal = |a: &Option<Member<'_>>, b: &Option<Member<'_>>| match (a, b) {
        (Some(a), Some(b)) => a.same(b),
        (a, b) => a.is_none() && b.is_none(),
    };
    let base = Some(*was);
    let mut changed = forms.iter().filter(|(_, form)| !equal(form, &base));
    let Some((label, form)) = changed.next() else { return Ok(base) };
    match changed.find(|(_, other)| !equal(other, form)) {
        None => Ok(*form),
        Some((other, _)) => {
            let what = member_name(was.code).unwrap_or("a member");
            Err(format!("{label} and {other} change '{what}' of '{owner}' in different ways"))
        }
    }
}

/// 頭の行とメンバーを、区切りを書き直しながら並べる。
fn written(head: &[CodeLine], body: &[Member<'_>]) -> Vec<CodeLine> {
    let mut out = head.to_vec();
    let mut section = &Token::Public;
    let line = |tokens: Vec<Token>, at: &CodeLine| {
        let pieces = tokens.into_iter().map(|token| CodePiece::Token(Spanned { token, span: at.span.clone() })).collect();
        CodeLine { pieces, indent: 1, span: at.span.clone() }
    };
    for member in body {
        let wanted = section_token(member.section);
        if wanted != section {
            out.push(line(vec![wanted.clone(), Token::Colon], member.section.unwrap_or(&member.code[0])));
            section = wanted;
        }
        out.extend_from_slice(member.code);
    }
    // 全部のメンバーを消した
    if let (true, Some(last)) = (body.is_empty(), head.last()) {
        out.push(line(vec![Token::Pass], last));
    }
    out
}

// ── 行と字句 ─────────────────────────────────────────────────────────────

/// 段 `level` の文ごとに分ける。`@` / `!` の装飾子の行は次の文に、`else:` などの続きの行は前の文に入れる。
pub(super) fn split(code: &[CodeLine], level: i32) -> Vec<&[CodeLine]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut decorated = false;
    for (i, line) in code.iter().enumerate() {
        if line.indent > level {
            continue;
        }
        let first = first_token(line);
        if i > start && !decorated && !matches!(first, Some(Token::Elif | Token::Else | Token::Except | Token::Finally)) {
            out.push(&code[start..i]);
            start = i;
        }
        decorated = is_decorator(line);
    }
    if start < code.len() {
        out.push(&code[start..]);
    }
    out
}

fn tokens(line: &CodeLine) -> impl Iterator<Item = &Token> {
    line.pieces.iter().filter_map(|p| match p {
        CodePiece::Token(t) => Some(&t.token),
        CodePiece::Splice(_) => None,
    })
}

fn first_token(line: &CodeLine) -> Option<&Token> {
    tokens(line).next()
}

fn is_decorator(line: &CodeLine) -> bool {
    matches!(first_token(line), Some(Token::At | Token::Bang))
}

fn same_tokens(a: &[CodeLine], b: &[CodeLine]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.indent == b.indent && tokens(a).eq(tokens(b)))
}

/// 装飾子の行を除いた、宣言の最初の行。
fn first_line(code: &[CodeLine]) -> Option<&CodeLine> {
    code.iter().find(|l| !is_decorator(l))
}

fn is_type(code: &[CodeLine]) -> bool {
    matches!(first_line(code).and_then(first_token), Some(Token::Class | Token::Enum))
}

/// メンバーの名前（`fn get(..)`・`mut x: int`・enum の `Fast = 1`）。名前の無い文（配置メタ関数の呼び出し・docstring・`pass`）なら `None`。
fn member_name(code: &[CodeLine]) -> Option<&str> {
    let mut before: Option<&Token> = None;
    let mut line = tokens(first_line(code)?).peekable();
    while let Some(t) = line.next() {
        if let Token::Ident(name) = t {
            let named = matches!(before, Some(Token::Fn | Token::Gen)) || matches!(line.peek(), None | Some(Token::Colon | Token::Eq));
            return named.then_some(name);
        }
        before = Some(t);
    }
    None
}
