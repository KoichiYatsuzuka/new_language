// type_check/meta_bodies.rs — メタ関数の本体を検査するときだけの規則（metafn_env_plan.md 2-2）。
//
// 本体は普通の関数と同じ検査にかける（検査するプログラムは `meta_expand/body_check.rs` が作る）。ここに置くのは、展開のときにしか無い
// もの: メタ情報と `Code` の属性・`^対象` の種別・`code:` の中の差し込み・実行時の名前を読んだときのエラー。
//
// ⚠ どれも [`MetaScope`] があるときと、メタ情報の型の値だけに働く。普通の関数の検査は変わらない。

use std::collections::{HashMap, HashSet};

use super::errors::{StaticTypeError, TypeErrorKind};
use super::meta_members::{MetaAccess, MetaMember, CODE_MEMBERS, META_MEMBERS, TYPE_MEMBERS};
use super::types::{FnTypeParam, InferredType, MetaKind};
use super::TypeChecker;
use crate::ast::{BinOp, CallArg, CodeLine, CodePiece, Expr, Stmt};
use crate::parser::fragment::FragmentLine;
use crate::token::{Span, Spanned, Token};

/// 展開のときの見え方。
#[derive(Default)]
pub struct MetaScope {
    /// 実行時の宣言の名前（最上位の `let` / `fn` / `class` など）。
    pub runtime_names: HashSet<String>,
    /// 最上位の宣言と、メタ関数が `^` を当てた `import` した宣言（`p.Engine`）の、`^名前` の種別。
    pub kinds: HashMap<String, MetaKind>,
    /// 型は分からないが見える名前: 型の構築子と、メタ関数を持つモジュールから来たもの（モジュールそのものと、その `const`）。
    pub untyped: Vec<String>,
    /// 先頭から何個の文が、シグネチャを使うだけのもの（前口上・REPL の前のブロック）か。
    pub unchecked: usize,
    /// メタ関数を使う所。
    pub uses: Vec<MetaUse>,
    /// 検査中の `quote` に直接渡した `code:`（行の列の場所）。行のまま置かれるので、行の終わりまで見る。
    pub placed: Vec<*const CodeLine>,
}

/// 普通のコードがメタ関数を使う所。
pub enum MetaUse {
    /// 配置メタ関数の呼び出し文。
    Call(Stmt),
    /// `!deco` を、種別 `kind` の宣言 `target` に付けている。`label` は診断に出す名前。`given`: `deco` は配置メタ関数の呼び出しで、
    /// 対象が 1 つ目の引数・書いた引数がその後に渡る（`!delegate(special=True)`）。
    Decorator { deco: Expr, label: String, span: Span, kind: MetaKind, target: String, given: bool },
}

/// メタ関数の本体の式と変数の型（[`check`] が控える・VS Code 拡張のホバーなど・metafn_env_plan.md 7-1）。
#[derive(Default)]
#[cfg_attr(not(feature = "editor"), allow(dead_code))]
pub struct BodyTypes {
    pub annotations: super::annotations::AstAnnotations,
    pub records: super::EditorRecords,
}

/// メタ関数を普通の関数に写した `view` を検査し、関数の本体のエラーを返す。`types` があれば、本体の型をそこに控える。
///
/// ⚠ `const` の初期化子のエラーは返さない（展開した後の型検査が同じ文を検査する）。警告も返さない（どれも実行の形についてのもの）。
pub(crate) fn check(view: &[Stmt], mut scope: MetaScope, types: Option<&mut BodyTypes>) -> Vec<StaticTypeError> {
    let lowered = super::refine::lower::lowered(view);
    let view = lowered.as_ref().map_or(view, |l| &l.core);
    let mut tc = TypeChecker::new(view);
    for name in &scope.untyped {
        tc.declare(name.clone(), InferredType::Unresolved, false);
    }
    let (unchecked, uses) = (scope.unchecked, std::mem::take(&mut scope.uses));
    tc.meta = Some(Box::new(scope));
    // 変数の記録は本体のものだけを取る。ほかの文（`const`・使う側）は、展開した後の型検査が記録する
    let mut kept = types.is_some().then(|| (Vec::new(), Vec::new()));
    for (i, st) in view.iter().enumerate() {
        let mark = tc.diags.mark();
        let body = i >= unchecked && matches!(st, Stmt::FnDef { .. });
        if body {
            (tc.bindings, tc.uses) = kept.take().unzip();
        }
        tc.check_stmts(std::slice::from_ref(st));
        if body {
            kept = tc.bindings.take().zip(tc.uses.take());
        } else {
            tc.diags.rollback(mark);
        }
    }
    for used in uses {
        match used {
            MetaUse::Call(st) => tc.check_stmts(std::slice::from_ref(&st)),
            MetaUse::Decorator { mut deco, label, span, kind, target, given } => {
                tc.stmt_pos = Some(span);
                match &mut deco {
                    Expr::Call { func, args, .. } if given => {
                        if check_decorator(&mut tc, func, label, kind, target, false) {
                            // 対象を渡した呼び出しとして、ほかの引数を照らす
                            if let Some(scope) = &mut tc.meta {
                                scope.kinds.insert(DECORATED.to_string(), kind);
                            }
                            let name = Expr::Ident {
                                name: DECORATED.to_string(),
                                node_id: 0,
                                konst: Default::default(),
                                res: crate::ast::Resolution::Unresolved,
                                span: Span::unknown(),
                            };
                            let info = Expr::MetaInfo(Box::new(name));
                            args.insert(0, CallArg::Positional(info));
                            let _ = tc.infer(&deco);
                        }
                    }
                    _ => {
                        check_decorator(&mut tc, &deco, label, kind, target, true);
                    }
                }
            }
        }
    }
    if let (Some(types), Some((bindings, uses))) = (types, kept) {
        *types = BodyTypes { annotations: std::mem::take(&mut tc.annotations), records: super::EditorRecords { bindings, uses } };
    }
    tc.diags.into_parts().0
}

/// 装飾する宣言を指す、利用者には書けない名前（`!deco(x=1)` を、対象を渡した呼び出しとして照らすときに使う）。
const DECORATED: &str = "<decorated>";

/// `!deco` が、種別 `kind` の宣言 `target` を 1 つ目の引数に取れるか。取れなければ報告して `false`。`alone`: ほかの引数を渡さない。
fn check_decorator(tc: &mut TypeChecker, deco: &Expr, decorator: String, kind: MetaKind, target: String, alone: bool) -> bool {
    // ⚠ 呼べない値・型の分からない関数の値（注釈の無いファクトリの結果など）は、展開のときに確かめる
    let InferredType::Function { params: Some(params), .. } = tc.infer(deco) else { return !alone };
    let got = InferredType::Meta(kind);
    let kind = match params.split_first() {
        Some((first, rest)) if !alone || rest.iter().all(|p| p.has_default) => {
            if tc.check_expected(&got, &first.ty, false, "decorated declaration") {
                return true;
            }
            TypeErrorKind::MetaDecoratorTarget { decorator, expected: first.ty.clone(), target, got }
        }
        _ => TypeErrorKind::MetaDecoratorArity { decorator, takes: params.len() },
    };
    tc.report_error(StaticTypeError { kind, span: None });
    false
}

/// 見えない名前 `name` のエラーの種類。メタ関数の本体で実行時の宣言を読んだなら、そう言う。
pub(super) fn undefined_name(tc: &TypeChecker, name: &str) -> TypeErrorKind {
    let name = name.to_string();
    match &tc.meta {
        Some(m) if m.runtime_names.contains(&name) => TypeErrorKind::RuntimeNameInMetafunction { name },
        _ => TypeErrorKind::UndefinedName { name },
    }
}

/// `m.kind == "meta_class"` / `!=` なら `(変数名, 種別の型の名前, 否定か, 位置)`（種別の型テストとして絞り込む）。
pub(super) fn kind_test(cond: &Expr) -> Option<(String, String, bool, Span)> {
    let Expr::BinOp { op: op @ (BinOp::Eq | BinOp::NotEq), left, right, span, .. } = cond else { return None };
    match (left.as_ref(), right.as_ref()) {
        (Expr::Attr { object, attr, .. }, Expr::Str(kind)) if attr == "kind" && MetaKind::from_name(kind).is_some() => match object.as_ref() {
            Expr::Ident { name, .. } => Some((name.clone(), kind.to_string(), *op == BinOp::NotEq, span.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// `^target` の型。宣言が見つからない・メタ情報を持たない対象は、展開のときに止まるので、ここでは分からないとする。
pub(super) fn info_type(tc: &TypeChecker, target: &Expr) -> InferredType {
    let kind = |name: String| tc.meta.as_ref().and_then(|m| m.kinds.get(&name)).map(|k| InferredType::Meta(*k));
    match target {
        Expr::TemplateInstantiate { base, .. } => base.dotted_path().and_then(kind).unwrap_or(InferredType::Meta(MetaKind::Class)),
        _ => target.dotted_path().and_then(kind).unwrap_or(InferredType::Unresolved),
    }
}

/// `code:` の中の差し込みの式と、行の構文を検査する。
pub(super) fn check_code_block(tc: &mut TypeChecker, lines: &[CodeLine]) {
    // メタ関数の外の `code:` は構文のエラー。型検査がここへ来るのは、本体を検査するときと、展開できなかったプログラムの型を拡張が読むとき
    if tc.meta.is_none() {
        return;
    }
    let whole = tc.meta.as_ref().is_some_and(|m| m.placed.contains(&lines.as_ptr()));
    let outer = tc.stmt_pos.clone();
    for line in lines {
        let mut read = FragmentLine { tokens: Vec::new(), cut: false, whole };
        // リテラルなど、位置を持たない式の誤りは、`code:` の中の行を指す
        tc.stmt_pos = Some(line.span.clone());
        for piece in &line.pieces {
            let e = match piece {
                CodePiece::Token(t) => {
                    if !read.cut {
                        read.tokens.push(t.clone());
                    }
                    continue;
                }
                CodePiece::Splice(e) => e,
            };
            let got = tc.infer(e);
            match stand_in(&got) {
                Some(token) if !read.cut => read.tokens.push(Spanned { token, span: line.span.clone() }),
                _ => read.cut = true,
            }
            if !spliceable(&got) {
                tc.report_error_at(e, StaticTypeError { kind: TypeErrorKind::NotSpliceable { got }, span: None });
            }
        }
        if let Some((span, message)) = read.error() {
            tc.report_error(StaticTypeError { kind: TypeErrorKind::InvalidCodeLine { message }, span: Some(span) });
        }
    }
    tc.stmt_pos = outer;
}

/// 行の構文を見るときに、型 `ty` の値の差し込みの代わりに置く字句。1 行の `Code` のように、何が入るか分からなければ `None`。
fn stand_in(ty: &InferredType) -> Option<Token> {
    Some(match ty {
        InferredType::Str => Token::Ident("spliced_name".to_string()),
        InferredType::Int => Token::Int(1),
        InferredType::Float => Token::Float(1.0),
        InferredType::Bool => Token::True,
        InferredType::TypeVal | InferredType::TypeValOf(_) => Token::Ident("int".to_string()),
        _ => return None,
    })
}

/// `quote` した式のうち、行のまま置かれる `code:`（`+` でつないだものと `.indent()` / `.dedent()` でずらしたものを含む）。
fn placed_blocks(value: &Expr, out: &mut Vec<*const CodeLine>) {
    match value {
        Expr::CodeBlock(lines) => out.push(lines.as_ptr()),
        Expr::BinOp { op: BinOp::Add, left, right, .. } => {
            placed_blocks(left, out);
            placed_blocks(right, out);
        }
        Expr::Call { func, .. } => {
            if let Expr::Attr { object, .. } = func.as_ref() {
                placed_blocks(object, out);
            }
        }
        _ => {}
    }
}

/// `<! !>` が字句に変えられる値の型か（値の側の規則は `meta_expand::code` の `splice_tokens`）。
///
/// ⚠ `Union` は、差し込める型が 1 つでもあれば通す。`.type` / `.return_type` は `Option[type]` で、`None` になるのは `self` と
///   注釈の無い宣言だけなので、`self` を除いた列でも毎回 `if` を書かせることになる。`None` が来たら展開のときのエラーになる。
fn spliceable(ty: &InferredType) -> bool {
    match ty {
        InferredType::Unresolved | InferredType::Any => true,
        InferredType::Str | InferredType::Int | InferredType::Float | InferredType::Bool | InferredType::Code => true,
        InferredType::TypeVal | InferredType::TypeValOf(_) => true,
        InferredType::Union(members) => members.iter().any(spliceable),
        _ => false,
    }
}

/// `quote` の値と、書いてある関数の戻り値の型を検査する。
pub(super) fn check_quote(tc: &mut TypeChecker, value: &Expr) {
    if let Some(scope) = &mut tc.meta {
        scope.placed.clear();
        placed_blocks(value, &mut scope.placed);
    }
    let got = tc.infer(value);
    // メタ関数の外では構文のエラー（`check_code_block` と同じ理由）
    if tc.meta.is_none() {
        return;
    }
    if !tc.check_expected(&got, &InferredType::Code, false, "value of `quote`") {
        tc.report_error_at(value, StaticTypeError { kind: TypeErrorKind::QuoteNotCode { got }, span: None });
    }
    // 囲む関数は `Code` を返して抜ける。`-> None` は「値を返さない」（置くだけ）の書き方なので照らさない
    if tc.state.current_fn_return() != Some(&InferredType::None) {
        tc.check_return_type(&InferredType::Code);
    }
}

/// メタ情報・`Code`・型の値の属性 `attr` の型。ほかの型の値なら `None`。無い名前は報告して、分からない型を返す。
pub(super) fn attr_type(tc: &mut TypeChecker, ty: &InferredType, attr: &str, is_callee: bool, span: &Span) -> Option<InferredType> {
    let type_of = |m: &MetaMember| match m.access {
        MetaAccess::Projection(_) | MetaAccess::Element => Some(m.ty.to_inferred()),
        // 呼ぶ形だけ（値として読むと、展開のときに `AttributeError`）
        MetaAccess::Method(params) => is_callee.then(|| InferredType::Function {
            params: Some(params.iter().map(|(_, ty)| FnTypeParam { name: String::new(), mutable: false, ty: ty.to_inferred(), has_default: false }).collect()),
            return_type: Box::new(m.ty.to_inferred()),
            mutates_immutable: None,
        }),
    };
    let of_kind = |kind: MetaKind| META_MEMBERS.iter().find(|m| m.name == attr && m.of.contains(&kind)).and_then(type_of);
    let found = match ty {
        // `^V<|3|>`: 値の数と型は展開のときに見る（宣言は展開で決まる）
        InferredType::Meta(_) if attr == crate::dep_syntax::GIVEN_VALUES => {
            Some(InferredType::Function { params: None, return_type: Box::new(ty.clone()), mutates_immutable: None })
        }
        InferredType::Meta(kind) => of_kind(*kind),
        // 複数の種別を受ける装飾子の対象（`Union[meta_class, meta_function]`）は、全部の種別が持つ名前だけ読める
        InferredType::Union(members) => {
            let kinds = members.iter().map(|m| if let InferredType::Meta(k) = m { Some(*k) } else { None });
            let kinds: Vec<MetaKind> = kinds.collect::<Option<_>>()?;
            if let Some(missing) = kinds.iter().find(|k| of_kind(**k).is_none()) {
                let (missing, member) = (InferredType::Meta(*missing), attr.to_string());
                let kind = TypeErrorKind::MetaMemberNotInAll { union: ty.clone(), member, missing };
                tc.report_error(StaticTypeError { kind, span: Some(span.clone()) });
                return Some(InferredType::Unresolved);
            }
            let mut types: Vec<InferredType> = kinds.iter().filter_map(|k| of_kind(*k)).collect();
            types.dedup();
            Some(if types.len() == 1 { types.remove(0) } else { InferredType::Union(types) })
        }
        InferredType::Code => CODE_MEMBERS.iter().find(|m| m.name == attr).and_then(type_of),
        InferredType::TypeVal if tc.meta.is_some() => match TYPE_MEMBERS.iter().find(|m| m.name == attr).and_then(type_of) {
            None => return None,
            found => found,
        },
        _ => return None,
    };
    if found.is_none() {
        tc.report_error(StaticTypeError {
            kind: TypeErrorKind::NoSuchMember { class_name: ty.to_string(), member: attr.to_string() },
            span: Some(span.clone()),
        });
    }
    Some(found.unwrap_or(InferredType::Unresolved))
}

/// メタ関数の名前を宣言する。
///
/// ⚠ メタ関数の**本体には触れない**（本体は展開時に走るので通常の型検査の対象外）。
/// ⚠⚠ ただし**純粋メタ関数は戻り値の型付きで宣言する**（タスク 1-6）。
///   `code:` がメタ関数の外で書けなくなった（1-6）ので、`Code` が通常コードへ
///   漏れる経路は「純粋メタ関数の返り値を束縛する」（`let f = frag()`）だけになった。
///   `Unresolved` で宣言していると 1-5 の束縛点検査がそれを見逃す（実測）。
///   ⚠ 展開しないエディタではこれが唯一の網。CLI では展開でメタ関数が消えるので、
///     実行時の `NameError` に説明を添える側（3-8）が受け持つ。
///   ⚠ 配置メタ関数は値を返さない（§1.1）ので従来どおり `Unresolved`。
pub(super) fn declare_meta_fn(tc: &mut TypeChecker, name: &str, return_type: Option<&str>, is_placing: bool) {
    let ty = if is_placing {
        InferredType::Unresolved
    } else {
        InferredType::Function {
            params: None,
            return_type: Box::new(
                return_type
                    .and_then(InferredType::from_ann)
                    .unwrap_or(InferredType::Unresolved),
            ),
            mutates_immutable: None,
        }
    };
    tc.declare(name.to_string(), ty, false);
}
