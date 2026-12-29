// meta_expand/code.rs — `Code`（トークン行）の値の操作: スプライスの埋め込み・連結・字下げと、文の列への読み戻し。

use super::Value;
use crate::ast::{CodeLine, CodePiece, Expr, Stmt};
use crate::token::{Span, Spanned, Token};

/// 雛形に残っているスプライス（`<! !>`）の数。
///
/// ⚠ `Op::MakeCode` はこの数だけスタックから値を取る。**コンパイラが積む順と
/// ここが数える順は同じ**（行→要素の出現順）でなければならない。
pub fn splice_count(lines: &[CodeLine]) -> usize {
    lines
        .iter()
        .flat_map(|l| l.pieces.iter())
        .filter(|p| matches!(p, CodePiece::Splice(_)))
        .count()
}

/// 雛形のスプライス穴へ、評価済みの値を**出現順に**差し込む（設計書 §1.4）。
///
/// | 値 | 差し込まれるもの |
/// |---|---|
/// | `str` | 識別子 1 つ（変数名・関数名・型名） |
/// | `int` / `float` / `bool` | そのリテラル |
/// | 型の値（`int` / `m.type` / `list[t]`） | その型（字句の並び・型として読めることを確かめる） |
/// | 1 行までの `Code`（`c.code`・`literal(s)`） | その字句（空なら何も差し込まない） |
///
/// ⚠ **列はまだ扱えない**（設計書 §1.4 の「列」・引数シグネチャの列は 4-1）。⇒ 明示エラーにして、
/// 「黙って変なトークンが埋まる」ことを避ける。
pub fn fill_splices(lines: &[CodeLine], values: &[Value]) -> Result<Vec<CodeLine>, String> {
    let mut it = values.iter();
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let mut pieces = Vec::with_capacity(line.pieces.len());
        for piece in &line.pieces {
            match piece {
                CodePiece::Token(t) => pieces.push(CodePiece::Token(t.clone())),
                CodePiece::Splice(_) => {
                    let v = it.next().ok_or_else(|| {
                        "internal — fewer spliced values than holes".to_string()
                    })?;
                    // ⚠ 差し込むトークンには元の位置が無い。⇒ **行の位置**を使う（タスク 2-3）。
                    // ⚠ 型の値は字句が複数になる（`list [ int ]`・タスク 4-2）。
                    for t in splice_tokens(v, &line.span)? {
                        pieces.push(CodePiece::Token(t));
                    }
                }
            }
        }
        out.push(CodeLine { pieces, indent: line.indent, span: line.span.clone() });
    }
    Ok(out)
}

/// スプライスされた 1 つの値をトークンへ写す。
///
/// ⚠ 位置は**差し込まれる行の位置**（タスク 2-3）。値の側には位置が無いので、
/// これが「どこに差し込まれたか」を指せる唯一の手がかり。
fn splice_tokens(v: &Value, span: &Span) -> Result<Vec<Spanned>, String> {
    // ⚠⚠ **型の値は型として差し込む**（D23・タスク 4-2 / 4-3 の後半・2026-09-27）。
    //   `^` の `.type` は型の値を返すので、`let x: <! m.type !> = ...` がそのまま書ける。
    //   型として読めることを確かめてから、本物の字句解析器で字句に分ける（型の文字列を
    //   組み立てて差し込む経路は 4-3 で塞いである・壊れた型が黙って通らない）。
    if let Value::Type(t) = v {
        let t = canonical_type(t)?;
        return Ok(crate::lexer::Lexer::new(&t, "<splice>")
            .tokenize()
            .into_iter()
            .filter(|tok| !matches!(tok.token, Token::Newline | Token::Eof))
            .map(|tok| Spanned { token: tok.token, span: span.clone() })
            .collect());
    }
    // 1 行の `Code` は、式や仮引数の並びの一部としてそのまま差し込む（依存型の条件の式・`<! acc !>, <! name !>`）。
    // ⚠ 位置は差し込む側の字句のもの（どちらの `code:` に書いた字句かが分かる）。
    if let Value::Code(lines) = v {
        if lines.len() > 1 {
            return Err(format!(
                "`<! !>` cannot splice a `Code` of {} lines into a line; join blocks of lines with `+`",
                lines.len()
            ));
        }
        let pieces = lines.iter().flat_map(|l| &l.pieces);
        return pieces
            .map(|p| match p {
                // 前口上の `literal` が作った字句には書いた位置が無い
                CodePiece::Token(t) if t.span.line == 0 => Ok(Spanned { token: t.token.clone(), span: span.clone() }),
                CodePiece::Token(t) => Ok(t.clone()),
                CodePiece::Splice(_) => Err("internal — a `Code` value still has an unevaluated splice".to_string()),
            })
            .collect();
    }
    // `literal(s)`: 前口上が印を付けた文字列は、文字列リテラルの字句になる（metafn_env_plan.md 3-1）。値をそのまま字句にするので、引用符や
    // 改行を含んでいても同じ文字列になる。
    if let Value::Instance(i) = v {
        let i = i.borrow();
        if let (super::LITERAL_CLASS, Some(Value::Str(s))) = (i.class().name.as_str(), i.field_value(0)) {
            return Ok(vec![Spanned { token: Token::Str(s.to_string()), span: Span::unknown() }]);
        }
    }
    // `p.Named`（`import` したテンプレートの `.constraints` など）は、`.` でつないだ名前になる
    if let Value::Str(s) = v {
        if s.contains('.') {
            let mut out = Vec::new();
            for word in s.split('.') {
                out.extend((!out.is_empty()).then_some(Token::Dot));
                out.push(Token::Ident(checked_identifier(word).map_err(|_| not_a_name(s))?));
            }
            return Ok(out.into_iter().map(|token| Spanned { token, span: span.clone() }).collect());
        }
    }
    let token = match v {
        // ⚠ `str` は**識別子**になる（文字列リテラルではない）。設計書 §1.4 の一段目。
        //   名前を組み立てて差し込むのがスプライスの主用途なので、ここが既定。
        // ⚠⚠ **識別子として正しいかを確かめる**（タスク 4-3）。確かめないと
        //   `"a b"` から空白入りの変数が**黙って作られ**、`"list[int]"` を型の位置へ
        //   差し込めてしまう（どちらも実測で完走した）。後者は D23 が
        //   「壊れた型文字列が黙って通る経路」と名指しした穴そのもの。
        Value::Str(s) => Token::Ident(checked_identifier(s)?),
        Value::Int(n) => Token::Int(*n),
        Value::Float(f) => Token::Float(*f),
        Value::Bool(b) => {
            if *b {
                Token::True
            } else {
                Token::False
            }
        }
        other => {
            return Err(format!(
                "`<! !>` cannot splice a '{}' \
                 (str / int / float / bool, types and one-line `Code` are supported)",
                crate::interpreter::ops::typecheck::runtime_type_name(other)
            ))
        }
    };
    Ok(vec![Spanned { token, span: span.clone() }])
}

/// 型の値の文字列が**型として読める**ことを確かめ、正規の綴りを返す（D23・タスク 4-3 の後半）。
///
/// 型の合成（`list[t]`）・差し込み（`<! t !>`）・`^` の射影がここを通る。読めなければ展開時の
/// エラー（壊れた型を黙って置かない）。⚠ 読み方は型注釈と同じパーサ、判定は型検査と同じ `from_ann`
/// （自前の規則を書かない）。綴りを揃えるので、同じ型の値どうしは `==` で等しい。
pub(crate) fn canonical_type(t: &str) -> Result<String, String> {
    let not_a_type = |why: String| format!("TypeError: '{}' is not a type ({why})", crate::dep_syntax::without_bound(t));
    let canon = crate::parser::canonical_type_text(t).map_err(not_a_type)?;
    // 型検査が読むのは値テンプレートを消した型（その中の式は、置いた後の検査が見る）
    match crate::type_check::InferredType::from_ann(&crate::dep_syntax::strip_values(&canon)) {
        Some(ty) if !matches!(ty, crate::type_check::InferredType::Unresolved) => Ok(canon),
        _ => Err(not_a_type("the type checker cannot read it".to_string())),
    }
}

/// `,` で並べた式の文字列（型の中の値テンプレート `3, N + 1`）を読む。
pub(crate) fn exprs_of(text: &str) -> Result<Vec<Expr>, String> {
    let read = super::parse_internal(&format!("[{text}]\n"), "<type>", None).map_err(|e| format!("MetaError: '{text}' cannot be read as values ({e})"))?;
    match read.into_iter().next() {
        Some(Stmt::Expr(Expr::List(items, _), _)) => Ok(items.iter().map(|item| item.expr().clone()).collect()),
        _ => Err(format!("MetaError: '{text}' cannot be read as values")),
    }
}

// ── `Code` の演算（設計書 §1.2 / タスク 2-10）─────────────────────────────

/// `a + b` — 行を**そのまま**つなぐ（設計書 §1.2）。
///
/// ⚠ 段数は各断片の先頭からの相対なので、**同じ段から始まる断片どうし**なら何も直さずに
/// つなげる。段をずらしたいときは `.indent()` を先にかける（メソッド形なので `+` より強く
/// 結合する —— `a + b.indent()` は `a + (b.indent())`）。
pub fn code_concat(a: &[CodeLine], b: &[CodeLine]) -> Vec<CodeLine> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    out.extend_from_slice(a);
    out.extend_from_slice(b);
    out
}

/// `Code` のメソッドを呼ぶ。
pub fn code_method(lines: &[CodeLine], method: &str, args: &[Value]) -> Result<Vec<CodeLine>, String> {
    match (method, args) {
        ("indent", []) => code_shift(lines, 1),
        ("dedent", []) => code_shift(lines, -1),
        ("indent" | "dedent", _) => Err(format!("TypeError: {method}() takes no arguments")),
        ("replace_name", [Value::Str(name), Value::Code(by)]) => code_replace_name(lines, name, by),
        ("replace_name", _) => Err("TypeError: replace_name() takes a name (`str`) and a `Code`".to_string()),
        _ => Err(format!(
            "AttributeError: 'Code' has no method '{method}' \
             (Code supports `+`, `.indent()`, `.dedent()`, `.replace_name()` and iteration)"
        )),
    }
}

/// `.indent()` / `.dedent()` — 全行の段数を `delta` だけずらす（設計書 §1.2）。
///
/// ⚠⚠ **0 未満になる行が生じる操作はエラー**（§1.2）。黙って 0 で止めると、
/// 入れ子の関係が崩れた断片が「それらしく」置かれてしまう。
fn code_shift(lines: &[CodeLine], delta: i32) -> Result<Vec<CodeLine>, String> {
    let mut out = Vec::with_capacity(lines.len());
    for l in lines {
        let indent = l.indent + delta;
        if indent < 0 {
            return Err(format!(
                "`.dedent()` would move a line of this `Code` left of its start \
                 (line indent {} - 1 < 0); dedent only what was indented",
                l.indent
            ));
        }
        out.push(CodeLine { pieces: l.pieces.clone(), indent, span: l.span.clone() });
    }
    Ok(out)
}

/// `.replace_name(name, by)` — 名前 `name` を 1 行の `by` に置き換える（metafn_env_plan.md 6-4）。
///
/// 例: `self.n < k` の `self` を `self.engine` にすると `self.engine.n < k`。属性の名前（`x.name`）と名前つき引数の名前
/// （`f(name=1)`）は、同じ綴りでも別のものなので変えない。
fn code_replace_name(lines: &[CodeLine], name: &str, by: &[CodeLine]) -> Result<Vec<CodeLine>, String> {
    let [by] = by else {
        return Err(format!("`.replace_name()` needs a one-line `Code` to put in place of `{name}` (got {} lines)", by.len()));
    };
    let one_line = |l: &CodeLine| {
        let token = |i: Option<usize>| match i.and_then(|i| l.pieces.get(i)) {
            Some(CodePiece::Token(t)) => Some(&t.token),
            _ => None,
        };
        let is_name = |i: usize| {
            let before = token(i.checked_sub(1));
            matches!(token(Some(i)), Some(Token::Ident(n)) if n == name)
                && before != Some(&Token::Dot)
                && !(matches!(before, Some(Token::LParen | Token::Comma)) && token(Some(i + 1)) == Some(&Token::Eq))
        };
        let mut pieces = Vec::with_capacity(l.pieces.len());
        for (i, p) in l.pieces.iter().enumerate() {
            match is_name(i) {
                true => pieces.extend(by.pieces.iter().cloned()),
                false => pieces.push(p.clone()),
            }
        }
        CodeLine { pieces, indent: l.indent, span: l.span.clone() }
    };
    Ok(lines.iter().map(one_line).collect())
}

/// 1 行ずつの反復（設計書 §1.2）。各要素は**1 行だけの `Code`**。
///
/// ⚠ 段数はそのまま運ぶ（相対のまま）。行ごとに `.indent()` してつなぎ直す、のような
/// 使い方で、元の入れ子を保てるように。
pub fn code_lines_as_values(lines: &[CodeLine]) -> Vec<Value> {
    lines
        .iter()
        .map(|l| Value::Code(crate::interpreter::value::ShRc::new(vec![l.clone()])))
        .collect()
}

/// スプライスした `str` が**そのまま 1 つの識別子として字句解析される**ことを確かめる（タスク 4-3）。
///
/// ⚠⚠ **字句規則を自前で書き直さない。** 本物の字句解析器にかけて「`Ident` がちょうど
/// 1 つだけ出る」ことを見る。こうすれば空白・記号・予約語（`if` は `Ident` ではなく
/// `Token::If` になる）・Unicode の扱いが**言語と食い違わない**。
///
/// ⚠ 型を差し込みたいとき（`list[int]` など）はここで弾かれる。それは正しい ——
/// 文字列を型の位置へ差し込む経路は D23 が塞ぐと決めた経路で、正式な手段は
/// 型の値（`m.type` / `list[t]`・タスク 4-2）を差し込むこと。
fn checked_identifier(s: &str) -> Result<String, String> {
    let toks = crate::lexer::Lexer::new(s, "<splice>").tokenize();
    let mut meaningful = toks
        .iter()
        .filter(|t| !matches!(t.token, Token::Newline | Token::Eof));
    let ok = matches!(
        (meaningful.next(), meaningful.next()),
        (Some(Spanned { token: Token::Ident(name), .. }), None) if name == s
    );
    if ok {
        return Ok(s.to_string());
    }
    Err(not_a_name(s))
}

fn not_a_name(s: &str) -> String {
    format!(
        "`<! !>` spliced the str {s:?}, which is not a single identifier. \
         A spliced str becomes a name (a variable, function or type name); \
         composite types such as `list[int]` cannot be built from a str"
    )
}

/// 置いた所で見えている名前のうち、パーサが読み方を決めるのに使うもの。
pub(super) struct Visible<'a> {
    /// trait の宣言と `import`
    pub(super) traits: &'a std::collections::HashMap<String, crate::parser::TraitInfo>,
    pub(super) imported: &'a crate::trait_home::ImportedTraits,
    /// テンプレートの名前と、テンプレートのメソッドの名前（`Box[int]` / `c.conv[int]` を添字でなく具体化と読む）
    pub(super) templates: Vec<String>,
    pub(super) methods: &'a std::collections::HashSet<String>,
    /// `^p.Engine` の `p` になる、モジュールの名前
    pub(super) modules: crate::module_names::ModuleNames,
    /// 置く先のファイルが、自分で `reflect` を宣言しているか
    pub(super) own_reflect: bool,
    /// クラスの本体に置くとき、そのクラスの宣言（本体は空）
    pub(super) owner: Option<&'a Stmt>,
}

/// `lines[at]` に置いた型の値テンプレートが読む名前 `name`（[`BOUND`](crate::dep_syntax::BOUND) の付いていたもの）が、置いた所で見えるか。
///
/// 見えるのは、その行の宣言・それを囲む宣言・置き先のクラスの値テンプレートと仮引数、同じブロックで先に束縛した変数。最上位の名前は
/// 数えない: 元の宣言の `N` とは別のもの（`const N = 5`）を黙って読むことになる（metafn_env_plan.md 4-2）。
fn is_bound_at(lines: &[CodeLine], at: usize, name: &str, owner: Option<&Stmt>) -> bool {
    let by_owner = match owner {
        Some(Stmt::ClassDef { dep, .. } | Stmt::TraitDef { dep, .. }) => dep.iter().flat_map(|d| &d.values).any(|v| v.name == name),
        _ => false,
    };
    // `N: int`・`for N in ..`（宣言とループの行）、`let N ..`（束縛の行）
    let binds = |line: &CodeLine, header: bool| {
        let tokens = |i: usize| match line.pieces.get(i) {
            Some(CodePiece::Token(t)) => Some(&t.token),
            _ => None,
        };
        let has = |wanted: fn(&Token) -> bool| (0..line.pieces.len()).filter_map(tokens).any(wanted);
        let declares = has(|t| matches!(t, Token::Fn | Token::Gen | Token::Class | Token::Trait | Token::For));
        (0..line.pieces.len()).any(|i| {
            matches!(tokens(i), Some(Token::Ident(n)) if n == name)
                && match header {
                    true => declares && matches!(tokens(i + 1), Some(Token::Colon | Token::In | Token::Comma)),
                    false => i > 0 && matches!(tokens(i - 1), Some(Token::Let | Token::Mut | Token::Const)),
                }
        })
    };
    let mut depth = lines[at].indent;
    let around = lines[..at].iter().rev().any(|line| {
        let outside = line.indent < depth;
        depth = depth.min(line.indent);
        match outside {
            true => binds(line, true),
            false => line.indent == depth && depth > 0 && binds(line, false),
        }
    });
    by_owner || around || binds(&lines[at], true)
}

/// 置き先の文脈。**読み方が変わる**ので区別が要る（タスク 2-0）。
///
/// ⚠⚠ `mut x: int` は最上位では「初期値の無い変数宣言」でエラー、クラス本体では
/// フィールド宣言。⇒ 同じ `Code` でも置き先によってパースし分けなければならない。
/// ⚠ クラス本体に置ける種別の適合検査（`field`/`fn`/`gen` のみ等）は 2-5。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// 最上位・関数本体など、普通の文が書ける場所。
    TopLevel,
    /// クラス／トレイト本体。
    TypeBody,
}

/// `Code`（未パースのトークン行）を文の列へ戻す（設計書 §1.2 / タスク 4-5 の①）。
///
/// ⚠⚠ **パースはここ 1 回だけ**。`code:` の中身を書いた時点ではパースしていないので、
/// 未完の断片（本体の無い `if` など）を組み立てられる。組み上がったものを最後に一度
/// パースする、というのが §1.2 の設計。
///
/// ⚠ 行に持っているのは**断片先頭からの相対インデント**なので、`Indent` / `Dedent` を
/// ここで作り直す。字句解析はやり直さない（トークンはもう持っている）。
///
/// 置き先の文脈と **node-id カウンタ**を指定する（タスク 2-1）。
///
/// ⚠⚠ **カウンタを渡さないと採番が 0 から始まり、本体の node-id と衝突する。**
/// node-id はプログラム全体で一意という前提で注釈が引かれる（設計書 §0.3）ので、
/// 衝突すると**別のノードの注釈を読む**。⇒ 展開器は必ず渡す。
/// ⚠ 同じ `Code` を 2 回置いても、そのたびにパースし直すので採番は自然に分かれる
/// （AST を複製して配り回さないので「クローン時の再採番」が要らない設計になっている）。
pub(super) fn code_to_stmts(
    lines: &[CodeLine],
    ctx: Context,
    counter: Option<std::rc::Rc<std::cell::Cell<u32>>>,
    visible: Option<Visible<'_>>,
) -> Result<Vec<Stmt>, String> {
    let mut tokens: Vec<Spanned> = Vec::new();
    let mut depth: i32 = 0;
    // 末尾の `Dedent` / `Eof` に使う位置。⚠ 位置不明のまま出すと、置いたコードの
    // 構文エラーが「どこで間違えたのか分からない」診断になる（タスク 2-3）。
    let mut last_span = Span::unknown();
    for (at, line) in lines.iter().enumerate() {
        last_span = line.span.clone();
        while depth < line.indent {
            tokens.push(Spanned { token: Token::Indent, span: line.span.clone() });
            depth += 1;
        }
        while depth > line.indent {
            tokens.push(Spanned { token: Token::Dedent, span: line.span.clone() });
            depth -= 1;
        }
        for piece in &line.pieces {
            match piece {
                CodePiece::Token(Spanned { token: Token::Ident(marked), span }) if marked.ends_with(crate::dep_syntax::BOUND) => {
                    let name = marked.trim_end_matches(crate::dep_syntax::BOUND);
                    if !is_bound_at(lines, at, name, visible.as_ref().and_then(|v| v.owner)) {
                        return Err(format!(
                            "MetaError: a type spliced here reads '{name}', which the declaration it was taken from declares, but no \
                             declaration around it in the placed `Code` declares '{name}' (at {span}); declare it there, e.g. \
                             `fn f<|{name}: int|>(..)` (`.value_params` lists the value templates of a declaration)"
                        ));
                    }
                    tokens.push(Spanned { token: Token::Ident(name.to_string()), span: span.clone() });
                }
                CodePiece::Token(t) => tokens.push(t.clone()),
                // `Op::MakeCode` を通っていれば穴は残らない。残っているのは
                // 「スプライス付きの `Code` を評価せずに配置しようとした」ときだけ。
                CodePiece::Splice(_) => {
                    return Err(
                        "MetaError: this `Code` still has an unevaluated `<! !>` splice".to_string()
                    )
                }
            }
        }
        tokens.push(Spanned { token: Token::Newline, span: line.span.clone() });
    }
    while depth > 0 {
        tokens.push(Spanned { token: Token::Dedent, span: last_span.clone() });
        depth -= 1;
    }
    tokens.push(Spanned { token: Token::Eof, span: last_span });

    let mut parser = crate::parser::Parser::new(tokens, None);
    if let Some(c) = counter {
        parser.set_node_counter(c);
    }
    if let Some(v) = visible {
        parser.set_known_traits(v.traits.clone(), v.imported.for_placed_code());
        parser.set_known_templates(v.templates, v.methods);
        parser.set_meta_modules(v.modules);
        if v.own_reflect {
            parser.set_own_reflect();
        }
    }
    let parsed = match ctx {
        Context::TopLevel => parser.parse_program(),
        Context::TypeBody => parser.parse_class_body_fragment(),
    };
    // ⚠⚠ 止まった位置を添える（タスク 5-1 で発見）。置いたトークンは `code:` に**書かれた位置**を
    //   持っている（2-3）のに、この文面では使っておらず、呼び出し位置しか出ていなかった ——
    //   `code:` が幾つもあると、どの断片が壊れているのか分からない。
    let stmts = match parsed {
        Ok(stmts) => stmts,
        Err(e) => {
            let at = parser.current_span();
            return Err(if at.line == 0 {
                format!("MetaError: the placed `Code` does not parse: {e}")
            } else {
                format!(
                    "MetaError: the placed `Code` does not parse: {e} \
                     (at {at}, inside the `code:` block)"
                )
            });
        }
    };
    if ctx == Context::TypeBody {
        check_type_body_members(&stmts)?;
    }
    Ok(stmts)
}

/// クラス／トレイト本体へ置いた `Code` が**メンバー宣言だけ**でできているか（タスク 2-5）。
///
/// 置けるのは**フィールド宣言・メソッド定義（`fn` / `gen`、`static` / `class_method` 込み）**だけ。
///
/// ⚠⚠ **`pass` を弾くのがここの主目的。** `parse_class_stmt` は手書きの空クラスのために
/// `pass` を受け付けるので、素通しすると「装飾子が `pass` を置いてメンバーが**黙って消える**」
/// という形になる（実測）。メンバーを消したいなら**空の `Code`** を `quote` する
/// （設計書 §1.2 の B-2）。そちらは「意図して何も置かない」と読める。
///
/// ⚠ `!装飾子` は通す。置いた直後に同じ前向き走査が展開する。
fn check_type_body_members(stmts: &[Stmt]) -> Result<(), String> {
    for st in stmts {
        match st {
            Stmt::Field { .. }
            | Stmt::FnDef { .. }
            | Stmt::GenDef { .. }
            | Stmt::MetaDecorated { .. } => {}
            other => {
                return Err(format!(
                    "MetaError: `{}` cannot be placed in a class or trait body \
                     (only field declarations and `fn` / `gen` methods can); \
                     to remove the member instead, `quote` an empty `code:` block",
                    crate::stmt_walk::stmt_kind_of(other)
                ))
            }
        }
    }
    Ok(())
}
