// value/meta_projection.rs — `reflect(..)` の射影の一覧と実装（設計書 §1.5 / 参考B / D12・タスク 4-1）。
//
// ## なぜ一覧を型にするのか（D12）
//
// 射影は**後から変更・追加・削除が入る前提**の集合。文字列の `match` で散らばらせると
// 「足したのに片方だけ古い」が起きる。⇒ 一覧を [`Projection`] として 1 箇所に定義し、
// 値を作る側は**網羅 match** で受ける。増減すればそこがコンパイルエラーになる。
// 一覧と、種別ごとの名前・型の表は `type_check::meta_members`（型検査・補完も同じ表を読む・metafn_env_plan.md D-2）。
//
// ⚠⚠ **`_ =>` を書き足してこの仕掛けを無効化しないこと。**
//
// ## 種別が合わないときは黙らない
//
// `reflect(関数).fields` のように種別と射影が噛み合っていないときは**エラーにする**。
// 空のリストを返すと「フィールドが 0 個」と読めてしまい、間違いが通る。

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{Accessibility, CodeLine, CodePiece, Expr, FieldKind, Param, Stmt, TemplateParam};
pub use crate::type_check::meta_members::Projection;
use crate::type_check::{refine::checked, MetaKind};

use super::core::Value;
use super::meta::MetaValue;
use super::objects::NamespaceData;

/// 射影を引く（参考B・D12）。
///
/// ⚠⚠ **`match` は網羅**。射影を足すとここが止まる。`_ =>` を書かないこと。
/// `interp` は前の文を読むため（`.conditions` のタグとクラス）と、書いた値を評価するため（`.variant_values`）。
/// ⚠ 種別と噛み合わない射影は **`Err`**。空リストを返すと「0 個」と読めて間違いが通る。
pub fn project(m: &crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>, p: Projection, interp: &mut crate::interpreter::Interpreter) -> Result<Value, String> {
    match p {
        Projection::Name => Ok(Value::str(m.name.as_str())),
        Projection::Ref => Ok(text_code(m, &reference(m)?)),
        Projection::Kind => Ok(Value::str(m.kind.name())),

        Projection::Params => Ok(list(params_of(m)?.iter().enumerate().map(|(i, p)| param_record(m, i, p)).collect::<Result<_, _>>()?)),
        Projection::Args => Ok(tokens_code(m, relayed_args(m, false)?)),
        Projection::Kwargs => Ok(tokens_code(m, relayed_args(m, true)?)),
        Projection::ReturnType => Ok(match fn_of(m)? {
            (_, Some(rt), ..) => type_value(m, rt)?,
            _ => Value::None,
        }),
        Projection::IsStatic => Ok(Value::Bool(fn_of(m)?.2)),
        Projection::IsClassMethod => Ok(Value::Bool(fn_of(m)?.3)),
        Projection::IsAbstract => Ok(Value::Bool(fn_of(m)?.4)),
        Projection::Access => Ok(Value::str(access_name(fn_or_field_access(m)?))),
        Projection::Conditions => match &*m.decl {
            // `gen` に条件は書けない
            Stmt::GenDef { .. } => Ok(list(Vec::new())),
            Stmt::FnDef { .. } => {
                let found = interp.meta_scene(m.owner.as_deref(), m.home.as_deref(), |scene| checked::conditions(scene, &m.decl));
                let records = found.map_err(|why| format!("MetaError: {why}"))?.into_iter().map(|c| condition_record(m, c));
                Ok(list(records.collect::<Result<_, _>>()?))
            }
            _ => Err(wrong_kind(m, "a function or generator")),
        },
        Projection::Preconditions => match &*m.decl {
            // `gen` に条件は書けない
            Stmt::GenDef { .. } => Ok(list(Vec::new())),
            Stmt::FnDef { .. } => {
                let found = interp.meta_scene(m.owner.as_deref(), m.home.as_deref(), |scene| checked::preconditions(scene, &m.decl));
                let codes = found.map_err(|why| format!("MetaError: {why}"))?.into_iter().map(|e| {
                    expr_code(m, &e)?.ok_or_else(|| format!("MetaError: the condition `{}` of '{}' cannot be written as code", crate::dep_syntax::shown(&e), m.name))
                });
                Ok(list(codes.collect::<Result<_, _>>()?))
            }
            _ => Err(wrong_kind(m, "a function or generator")),
        },
        Projection::Decorators => Ok(list(
            fn_of(m)?.5.iter().map(|d| Value::str(decorator_name(d))).collect(),
        )),

        Projection::Fields => Ok(list(members_of(m, MemberKind::Field)?)),
        Projection::Methods => Ok(list(members_of(m, MemberKind::Method)?)),
        Projection::GenMethods => Ok(list(members_of(m, MemberKind::GenMethod)?)),
        Projection::StaticFields => Ok(list(members_of(m, MemberKind::StaticField)?)),
        Projection::TemplateParams => {
            Ok(list(template_params_of(m)?.iter().map(|tp| template_param_record(m, tp)).collect()))
        }
        Projection::ValueParams => {
            let dep = match &*m.decl {
                Stmt::ClassDef { dep, .. } | Stmt::TraitDef { dep, .. } | Stmt::FnDef { dep, .. } => dep.as_ref(),
                // `gen` と enum は値テンプレートを持てない
                Stmt::GenDef { .. } | Stmt::EnumDef { .. } => None,
                _ => return Err(wrong_kind(m, "a class, trait, enum, function or generator")),
            };
            let one = |p: &crate::ast::ValueParam| Ok(record(MetaKind::ValueParam, vec![("name", Value::str(p.name.as_str())), ("type", type_value(m, &p.ty)?)]));
            Ok(list(dep.iter().flat_map(|d| &d.values).map(one).collect::<Result<_, String>>()?))
        }
        Projection::Bases => Ok(list(
            bases_of(m)?.iter().map(|b| Value::str(&*crate::module_path::shown_type(b))).collect(),
        )),
        Projection::Variants => Ok(list(
            variants_of(m)?.iter().map(|(n, _)| Value::str(n.as_str())).collect(),
        )),
        Projection::VariantValues => Ok(list(interp.enum_values(variants_of(m)?)?.into_iter().map(|(_, v)| Value::Int(v)).collect())),

        Projection::BaseType => match &*m.decl {
            Stmt::NewTypeDef { original, .. } => type_value(m, original),
            _ => Err(wrong_kind(m, "a new_type")),
        },
        Projection::Type => binding_or_field_type(m),
        Projection::Mutable => Ok(Value::Bool(matches!(field_of(m)?.0, FieldKind::Mut))),
        Projection::HasDefault => Ok(Value::Bool(field_of(m)?.2)),

        Projection::Owner => {
            field_of(m)?;
            let owner = m.owner.as_ref().and_then(|decl| interp.make_meta_value(&MetaValue::name_of(decl)?, Rc::clone(decl), false, None, m.home.clone()));
            owner.ok_or_else(|| format!("MetaError: the class that declares '{}' is not known here", m.name))
        }

        Projection::DeclaredAt => {
            let r = src_of(m)?;
            let first = &r.tokens[r.start].span;
            Ok(record(
                MetaKind::Location,
                vec![
                    ("file", Value::str(first.file.to_string())),
                    ("line", Value::Int(first.line as i64)),
                    ("col", Value::Int(first.col as i64)),
                ],
            ))
        }
    }
}

// ── 種別ごとの取り出し（噛み合わなければ Err）──────────────────────────────

/// 射影が種別と噛み合っていないときの文面。
///
/// ⚠ **何を書いたら合うのかまで言う。** 「使えません」だけだと、種別を取り違えたのか
/// 射影名を間違えたのかが分からない。
fn wrong_kind(m: &MetaValue, wanted: &str) -> String {
    format!(
        "{WRONG_KIND_HEAD}{wanted}, but '{}' is a {}",
        m.name,
        m.kind.name()
    )
}

/// 種別違いの文面の頭。呼び出し側が**射影の名前**に差し替える（[`name_the_projection`]）。
const WRONG_KIND_HEAD: &str = "this projection needs ";

/// 種別違いの文面に**どの射影か**を書き込む（タスク 3-9）。
///
/// ⚠ 射影を引く関数（`fn_of` / `body_of` …）は複数の射影から共有されていて、
/// 自分がどの名前で呼ばれたかを知らない。⇒ 名前を知っている入口（属性アクセスと
/// メソッド呼び出し）で書き込む。
/// ⚠ 以前は「this projection needs a class or trait」とだけ出て、メタ関数の中に射影が
/// 幾つもあると**どれが間違いか分からなかった**。
pub fn name_the_projection(e: String, shown: &str) -> String {
    match e.strip_prefix(WRONG_KIND_HEAD) {
        Some(rest) => format!("`{shown}` needs {rest}"),
        None => e,
    }
}

type FnParts<'a> = (
    &'a Vec<Param>,
    &'a Option<String>,
    bool,
    bool,
    bool,
    &'a [Expr],
);

fn fn_of<'a>(m: &'a crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<FnParts<'a>, String> {
    match &*m.decl {
        Stmt::FnDef {
            params,
            return_type,
            is_static,
            is_class_method,
            is_abstract,
            decorators,
            ..
        } => Ok((params, return_type, *is_static, *is_class_method, *is_abstract, decorators)),
        // ⚠ `gen` は戻り値が「産出する型」。同じ射影で読めるようにしておく。
        //   ⚠ `gen` は `@` 装飾子を持てないので空の列を返す（`decorators` は常に空）。
        Stmt::GenDef { params, yield_type, .. } => {
            Ok((params, yield_type, false, false, false, &[]))
        }
        _ => Err(wrong_kind(m, "a function or generator")),
    }
}

fn params_of<'a>(m: &'a crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<&'a Vec<Param>, String> {
    Ok(fn_of(m)?.0)
}

fn fn_or_field_access(m: &crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<Accessibility, String> {
    match &*m.decl {
        Stmt::FnDef { access, .. } | Stmt::GenDef { access, .. } | Stmt::Field { access, .. } => {
            Ok(access.clone())
        }
        _ => Err(wrong_kind(m, "a function, generator or field")),
    }
}

/// フィールドの `(種別, 型注釈, 既定値の有無)`。
fn field_of(m: &crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<(FieldKind, &String, bool), String> {
    match &*m.decl {
        Stmt::Field { kind, type_ann, default, .. } => {
            Ok((kind.clone(), type_ann, default.is_some()))
        }
        _ => Err(wrong_kind(m, "a field")),
    }
}

/// フィールドまたは変数束縛の型（タスク 4-1 / 4-4）。
///
/// ⚠ 注釈があれば注釈、無ければ**展開時型推論**の結果（`MetaValue::binding_type`）。
/// ⚠⚠ 推論できなかったら**エラー**。`unknown` のような文字列を型名として返すと、
/// スプライスされたときに壊れた型注釈が黙って通る。
fn binding_or_field_type(m: &crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<Value, String> {
    match &*m.decl {
        Stmt::Field { type_ann, .. } => type_value(m, type_ann),
        Stmt::Let(_, Some(t), ..) | Stmt::Mut(_, Some(t), ..) | Stmt::Const(_, Some(t), ..) | Stmt::Static(_, Some(t), ..) => {
            type_value(m, t)
        }
        Stmt::Let(..) | Stmt::Mut(..) | Stmt::Const(..) | Stmt::Static(..) => {
            match &m.binding_type {
                Some(t) => type_value(m, t),
                None => Err(format!(
                    "the type of '{}' could not be inferred at expansion time \
                     (annotate it, e.g. `let {}: int = ...`)",
                    m.name, m.name
                )),
            }
        }
        _ => Err(wrong_kind(m, "a field or a variable binding")),
    }
}

fn body_of<'a>(m: &'a crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<&'a Vec<Stmt>, String> {
    match &*m.decl {
        Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } => Ok(body),
        _ => Err(wrong_kind(m, "a class or trait")),
    }
}

fn bases_of<'a>(m: &'a crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<&'a Vec<String>, String> {
    match &*m.decl {
        Stmt::ClassDef { bases, .. } => Ok(bases),
        _ => Err(wrong_kind(m, "a class")),
    }
}

fn variants_of<'a>(m: &'a crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<&'a Vec<(String, Option<Expr>)>, String> {
    match &*m.decl {
        Stmt::EnumDef { variants, .. } => Ok(variants),
        _ => Err(wrong_kind(m, "an enum")),
    }
}

fn template_params_of<'a>(m: &'a crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<&'a Vec<TemplateParam>, String> {
    match &*m.decl {
        Stmt::ClassDef { template_params, .. }
        | Stmt::TraitDef { template_params, .. }
        | Stmt::FnDef { template_params, .. }
        | Stmt::GenDef { template_params, .. } => Ok(template_params),
        _ => Err(wrong_kind(m, "a class, trait, function or generator")),
    }
}

/// クラス本体から取り出すメンバーの種類。
#[derive(Clone, Copy, PartialEq, Eq)]
enum MemberKind {
    Field,
    Method,
    GenMethod,
    StaticField,
}

/// クラス／トレイト本体のメンバーをメタ情報の列にする。
///
/// ⚠ `const` フィールドは「クラス変数」に当たるので `static_fields` 側へ分ける
/// （参考B #2 の「`FieldKind` は Mut/Let/Const/StaticMut の 4 種」）。
/// ⚠ `@装飾子` の付いたメンバーは**包みの中の宣言**を出す（クラスの装飾子は、メンバーの装飾子の展開より前に走る）。以前は
/// 包みを飛ばし、クラスの装飾子がそのメンバーを黙って見落とした（open_bugs.md #4・2026-12-28）。
fn members_of(m: &crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>, want: MemberKind) -> Result<Vec<Value>, String> {
    let body = body_of(m)?;
    let mut out = Vec::new();
    for mut st in body {
        while let Stmt::MetaDecorated { target, .. } = st {
            st = target;
        }
        let matched = match (want, st) {
            (MemberKind::Field, Stmt::Field { kind, .. }) => {
                matches!(kind, FieldKind::Mut | FieldKind::Let)
            }
            (MemberKind::StaticField, Stmt::Field { kind, .. }) => {
                matches!(kind, FieldKind::Const | FieldKind::StaticMut)
            }
            (MemberKind::Method, Stmt::FnDef { .. }) => true,
            (MemberKind::GenMethod, Stmt::GenDef { .. }) => true,
            _ => false,
        };
        if !matched {
            continue;
        }
        let Some(kind) = MetaValue::kind_of(st) else { continue };
        let Some(name) = MetaValue::name_of(st) else { continue };
        // `x::Named.f()` のために置いた、trait の実装の写し（`Named::f`）。書いたメンバーではない（open_bugs.md #13・2026-12-29）
        if name.contains("::") {
            continue;
        }
        out.push(Value::Meta(crate::interpreter::value::ShRc::new(MetaValue {
            kind,
            name,
            decl: Rc::new(st.clone()),
            // ⚠ クラス本体のメンバーはフィールドとメソッドだけ。フィールドは型注釈が必須なので
            //   推論は要らない。
            binding_type: None,
            owner: Some(Rc::clone(&m.decl)),
            home: m.home.clone(),
        })));
    }
    Ok(out)
}

/// 宣言の元のソースの範囲（タスク 4-7）。
///
/// ⚠ 無いときは**理由を言い分ける**。「合成された宣言」と「そもそも範囲を持たない種類」は
/// 利用者にとって別の間違い（前者は置き場所の問題、後者は対象の取り違え）。
fn src_of(m: &crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>) -> Result<&crate::ast::SrcRange, String> {
    let src = match &*m.decl {
        Stmt::FnDef { src, .. }
        | Stmt::GenDef { src, .. }
        | Stmt::ClassDef { src, .. }
        | Stmt::TraitDef { src, .. }
        | Stmt::EnumDef { src, .. }
        | Stmt::NewTypeDef { src, .. }
        | Stmt::Field { src, .. } => src,
        _ => {
            return Err(format!(
                "'{}' is a variable binding; its source is not recorded \
                 (only classes, traits, enums, new_types, functions and fields keep it)",
                m.name
            ))
        }
    };
    src.as_ref().ok_or_else(|| {
        format!(
            "'{}' was generated rather than written in source \
             (for example an automatic `__init__` or a foreign-language stub), \
             so it has no original code",
            m.name
        )
    })
}

/// 元のトークン列を `Code` の行へ組み直す（タスク 4-7）。
///
/// ⚠ 行の段数は**宣言の先頭からの相対**にする（§1.2 の B-1）。`quote` で置き直したとき、
/// 置き先の段数に揃えられるように。
/// ⚠ `Newline` / `Indent` / `Dedent` は行と段数に写して捨てる（`code:` の行と同じ形）。
fn code_lines_of(tokens: &[crate::token::Spanned]) -> Vec<CodeLine> {
    use crate::token::Token;
    let mut lines: Vec<CodeLine> = Vec::new();
    let mut depth: i32 = 0;
    let mut pieces: Vec<CodePiece> = Vec::new();
    let mut span: Option<crate::token::Span> = None;
    for t in tokens {
        match &t.token {
            // ⚠ 末尾に改行の無いファイル（と対話 REPL のブロック）では、最後の行の後に `Newline` が来ずに `Dedent` が来る
            end @ (Token::Newline | Token::Eof | Token::Indent | Token::Dedent) => {
                if !pieces.is_empty() {
                    lines.push(CodeLine {
                        pieces: std::mem::take(&mut pieces),
                        indent: depth,
                        span: span.take().unwrap_or_else(crate::token::Span::unknown),
                    });
                }
                depth += i32::from(*end == Token::Indent) - i32::from(*end == Token::Dedent);
            }
            _ => {
                span.get_or_insert_with(|| t.span.clone());
                pieces.push(CodePiece::Token(t.clone()));
            }
        }
    }
    if !pieces.is_empty() {
        lines.push(CodeLine {
            pieces,
            indent: depth,
            span: span.unwrap_or_else(crate::token::Span::unknown),
        });
    }
    lines
}

// ── メソッド形の射影（参考B #4 #5）────────────────────────────────────────

/// `reflect(T).has_field(n)` / `reflect(T).has_method(n)` / `reflect(T).implements(Trait)`（参考B #4 #5）。
///
/// ⚠ **引数を取るので属性ではなくメソッド。** 「`__eq__` が既にあるなら生成しない」
/// のような分岐に使う（§1.8 で展開時の条件分岐を許した意味がここで出る）。
///
/// 未知のメソッド名は `None`。呼び出し側が「そんなメソッドは無い」と言う。
pub fn meta_method(
    m: &crate::interpreter::value::ShRc<crate::interpreter::value::MetaValue>,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    // `.code()`（設計書 §1.5・タスク 4-7）: 元のコード内容を `Code` として返す。
    if method == "code" {
        if !args.is_empty() {
            return Some(Err("TypeError: code() takes no arguments".to_string()));
        }
        return Some(src_of(m).and_then(|r| {
            let written = &r.tokens[r.start..r.end];
            let Some(home) = &m.home else { return Ok(code_value(code_lines_of(written))) };
            // 宣言の中の自分の名前は、置いた写しを指す
            let mut own = own_names(m);
            own.insert(m.name.split(['[', '<']).next().unwrap_or_default());
            Ok(code_value(code_lines_of(&home.tokens_here(&m.decl, written, &own)?)))
        }));
    }
    // `reflect(V<|3|>)`
    if method == crate::dep_syntax::GIVEN_VALUES {
        return Some(super::meta_instance::with_values(m, args));
    }
    let shown = format!(".{method}()");
    let want: MemberKind = match method {
        "has_field" => MemberKind::Field,
        "has_method" => MemberKind::Method,
        "implements" => {
            return Some(
                one_str_arg(method, args)
                    // 別のモジュールの trait は、モジュールの名前から書いたもの（`m.tm.Named`・`.bases` と同じ）でも、素の名前でも引ける
                    .and_then(|t| Ok(Value::Bool(bases_of(m)?.iter().any(|b| *crate::module_path::shown_type(b) == t || crate::trait_home::bare_name(b) == t))))
                    .map_err(|e| name_the_projection(e, &shown)),
            )
        }
        _ => return None,
    };
    Some(
        one_str_arg(method, args)
            .and_then(|n| {
                let members = members_of(m, want)?;
                Ok(Value::Bool(members.iter().any(|v| match v {
                    Value::Meta(mm) => mm.name == n,
                    _ => false,
                })))
            })
            .map_err(|e| name_the_projection(e, &shown)),
    )
}

/// 引数がちょうど 1 つの `str` であることを確かめる。
fn one_str_arg(method: &str, args: &[Value]) -> Result<String, String> {
    match args {
        [Value::Str(s)] => Ok(s.to_string()),
        _ => Err(format!(
            "TypeError: {method}() takes exactly one str argument"
        )),
    }
}

// ── 値の組み立て ─────────────────────────────────────────────────────────

fn list(items: Vec<Value>) -> Value {
    Value::List(crate::interpreter::ListRef::new(items))
}

/// 型注釈を**型の値**にする（D23・タスク 4-2・2026-09-27）。
///
/// ⚠⚠ 以前は型を**文字列**で返していた（`m.type` が `"int"`）。型は型の値で扱う ——
///   比較（`m.type == int`）・合成（`list[m.type]`）・差し込み（`<! m.type !>`）がそのまま書け、
///   文字列の連結で壊れた型が作られることも無い。名前が要るときは `.name`（`"int"`）。
///
/// ⚠ 値テンプレート（`list[int]<|N|>`）も残す（metafn_env_plan.md 4-2）。中の名前のうち、`m` とそのクラスの値テンプレート・仮引数を指すものには
///   印を付け、置いた先でその名前が見えるかを `Code` を文に戻すとき（`meta_expand/code.rs`）に確かめる。
/// ⚠ `import` した宣言の型は、使う側から同じ型を指す綴りにする（metafn_env_plan.md D-14）。
fn type_value(m: &MetaValue, t: &str) -> Result<Value, String> {
    let names = own_names(m);
    let t = without_self(m, t);
    let t = match &m.home {
        Some(home) => home.type_here(&t, &names)?,
        None => t,
    };
    // ⚠ 綴りを揃える（`canonical_type`）。展開時型推論の結果（型検査の表示）は `dict[str, int]` の
    //   ように型注釈と綴りが違うことがある。読めない綴りはそのまま（差し込むときに弾かれる）。
    let t = crate::meta_expand::canonical_type(&t).unwrap_or(t);
    if !t.contains("<|") {
        return Ok(Value::Type(t));
    }
    let names: Vec<&str> = names.into_iter().collect();
    Ok(Value::Type(crate::dep_syntax::mark_bound(&t, &names)))
}

/// クラスのメンバー `m` の型 `t` の中の `Self` を、そのクラスの名前にする（`Self` のまま別のクラスに置くと、そちらのクラスを指す）。
/// ⚠ trait の `Self` は継ぐクラスのことで、書ける名前が無いので、そのまま（差し込むときのエラーになる）。
fn without_self(m: &MetaValue, t: &str) -> String {
    let Some(Stmt::ClassDef { name, template_params, dep, .. }) = m.owner.as_deref() else { return t.to_string() };
    if !crate::self_reads::names_self(t) || m.home.as_ref().is_some_and(|h| h.gives_self()) {
        return t.to_string();
    }
    let mut class = name.clone();
    if !template_params.is_empty() {
        class = crate::template_subst::instance_name(&class, &template_params.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
    }
    let values: Vec<&str> = dep.iter().flat_map(|d| &d.values).map(|v| v.name.as_str()).collect();
    if !values.is_empty() {
        class = format!("{class}<|{}|>", values.join(", "));
    }
    crate::template_subst::subst_type(t, &HashMap::from([("Self".to_string(), class)]))
}

/// `m` とそのクラスが、型の綴りと条件の中で宣言している名前（型パラメータ・値テンプレート・仮引数）。
fn own_names(m: &MetaValue) -> std::collections::HashSet<&str> {
    let mut names = std::collections::HashSet::new();
    for decl in [Some(&m.decl), m.owner.as_ref()].into_iter().flatten() {
        if let Stmt::ClassDef { dep, .. } | Stmt::TraitDef { dep, .. } | Stmt::FnDef { dep, .. } = &**decl {
            names.extend(dep.iter().flat_map(|d| &d.values).map(|v| v.name.as_str()));
        }
        if let Stmt::FnDef { params, .. } | Stmt::GenDef { params, .. } = &**decl {
            names.extend(params.iter().map(|p| p.name.as_str()));
        }
        if let Stmt::ClassDef { template_params, .. } | Stmt::TraitDef { template_params, .. } | Stmt::FnDef { template_params, .. } | Stmt::GenDef { template_params, .. } = &**decl {
            names.extend(template_params.iter().map(|p| p.name.as_str()));
        }
    }
    names
}

fn code_value(lines: Vec<CodeLine>) -> Value {
    Value::Code(crate::interpreter::value::ShRc::new(lines))
}

/// 射影の値としてだけ現れるメタ情報（種別 `kind`）を、名前つきの値の組で作る。
///
/// ⚠ 名前は `<meta_param>` のように、モジュールの名前になりえない形にする（[`NamespaceData::record_kind`] が見分ける）。
fn record(kind: MetaKind, fields: Vec<(&str, Value)>) -> Value {
    let mut members = HashMap::new();
    for (k, v) in fields {
        members.insert(k.to_string(), v);
    }
    Value::Namespace(crate::interpreter::value::ShRc::new(NamespaceData { id: Default::default(), name: format!("<{kind}>"), members, live: None }))
}

impl NamespaceData {
    /// [`record`] が作った値なら、その種別（モジュールなどは `None`）。
    pub fn record_kind(&self) -> Option<MetaKind> {
        MetaKind::from_name(self.name.strip_prefix('<')?.strip_suffix('>')?)
    }
}

/// 仮引数 1 つの記録（参考B #1）。
///
/// 既定値は、書いたままの式の `Code`（metafn_env_plan.md 6-3）。中の名前は、置いた先で読む（`.code()` と同じ）。
fn param_record(m: &crate::interpreter::value::ShRc<MetaValue>, at: usize, p: &Param) -> Result<Value, String> {
    let default = match p.default {
        // 外部言語のスタブは、既定値があることだけを持つ。読むだけなら通し、置いたら構文のエラーにする
        Some(_) if m.home.as_ref().is_some_and(|h| h.is_foreign()) => tokens_code(
            m,
            vec![crate::token::Token::InvalidStr(format!(
                "the default value of '{}' of '{}' is not known here, because it is written in another language",
                p.name, m.name
            ))],
        ),
        Some(_) => default_code(src_of(m)?, m, p)?,
        None => Value::None,
    };
    Ok(record(
        MetaKind::Param,
        vec![
            ("name", Value::str(p.name.as_str())),
            (
                "type",
                match &p.type_ann {
                    Some(t) if p.name != "self" || !is_receiver(m, at, p) => type_value(m, t)?,
                    _ => Value::None,
                },
            ),
            ("mutable", Value::Bool(p.mutable || p.type_ann.as_ref().is_some_and(|t| m.home.as_ref().is_some_and(|h| h.needs_mut(t))))),
            ("has_default", Value::Bool(p.default.is_some())),
            ("default", default),
            ("variadic", Value::Bool(p.variadic)),
        ],
    ))
}

/// 関数の宣言 `m`（元のソースは `r`）の仮引数 `p` の、`=` の後の式。
///
/// 例: `fn f(let a: int, let b: int = g(1, 2)) -> int:` の `b` は `g(1, 2)`
fn default_code(r: &crate::ast::SrcRange, m: &MetaValue, p: &Param) -> Result<Value, String> {
    use crate::token::Token;
    let all = &r.tokens[r.start..r.end];
    let named = |t: &Token, name: &str| matches!(t, Token::Ident(n) if n == name);
    // `fn 名前`（前に `@` の装飾子が並びうる）。具体化（`reflect(zeros<|3|>)`）の名前は、書いた名前の後に値が付く
    let written = m.name.split(['<', '[']).next().unwrap_or_default();
    let head = all.windows(2).position(|w| matches!(w[0].token, Token::Fn | Token::Gen) && named(&w[1].token, written));
    let mut depth = 0usize;
    let mut in_params = false;
    let mut found: Option<Vec<crate::token::Spanned>> = None;
    // いま読んでいる仮引数の名前（`let` / `mut` の後の最初の字句）が `p` か
    let (mut at_name, mut ours) = (false, false);
    for t in all.iter().skip(head.map_or(all.len(), |i| i + 2)) {
        let closes = matches!(t.token, Token::RParen | Token::RBracket | Token::RBrace | Token::ValueClose);
        if in_params && depth == 1 && (closes || t.token == Token::Comma) {
            if found.is_some() || closes {
                break;
            }
            (at_name, ours) = (true, false);
            continue;
        }
        if let Some(pieces) = &mut found {
            if t.token != Token::Newline {
                pieces.push(t.clone());
            }
        } else if in_params && depth == 1 {
            if ours && t.token == Token::Eq {
                found = Some(Vec::new());
            } else if at_name && !matches!(t.token, Token::Let | Token::Mut | Token::Newline) {
                (at_name, ours) = (false, named(&t.token, &p.name));
            }
        }
        match t.token {
            Token::LParen if depth == 0 => {
                (in_params, at_name, depth) = (true, true, 1);
            }
            Token::LParen | Token::LBracket | Token::LBrace | Token::ValueOpen => depth += 1,
            _ if closes => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    match found {
        Some(pieces) if !pieces.is_empty() => {
            let pieces = match &m.home {
                Some(home) => home.tokens_here(&m.decl, &pieces, &own_names(m))?,
                None => pieces,
            };
            let pieces = pieces.into_iter().map(CodePiece::Token).collect();
            Ok(code_value(vec![CodeLine { pieces, indent: 0, span: all[0].span.clone() }]))
        }
        _ => Err(format!("MetaError: the source of the default value of '{}' of '{}' is not recorded", p.name, m.name)),
    }
}

/// `m` の `i` 番目の仮引数 `p` が、呼び出しの受け手（`self`・`class_method fn` の `cls`）か。`self: Self` と書いたものも含む。
fn is_receiver(m: &MetaValue, i: usize, p: &Param) -> bool {
    let class_method = matches!(&*m.decl, Stmt::FnDef { is_class_method: true, .. });
    i == 0 && if class_method { p.name == "cls" } else { p.name == "self" && (p.type_ann.is_none() || m.owner.is_some()) }
}

/// 関数 `m` の仮引数で受けたものを、そのまま同じ仮引数の関数へ渡す引数の並び（metafn_env_plan.md D-12）。`named`: `名前 = 名前` の形で渡す。
///
/// 例: `fn f(self, let a: int, let ...: int)` → `a, ... = *local::args`（`named` なら `a = a, ... = *local::args`）
fn relayed_args(m: &crate::interpreter::value::ShRc<MetaValue>, named: bool) -> Result<Vec<crate::token::Token>, String> {
    use crate::token::Token;
    let mut out = Vec::new();
    for (_, p) in params_of(m)?.iter().enumerate().filter(|(i, p)| !is_receiver(m, *i, p)) {
        if !out.is_empty() {
            out.push(Token::Comma);
        }
        let name = Token::Ident(p.name.clone());
        match (p.variadic, named) {
            (true, _) => out.extend([Token::Ellipsis, Token::Eq, Token::Star, Token::Ident("local".into()), Token::ColonColon, Token::Ident("args".into())]),
            (false, true) => out.extend([name.clone(), Token::Eq, name]),
            (false, false) => out.push(name),
        }
    }
    Ok(out)
}

/// 宣言 `m` の位置に置いた、字句 1 行の `Code`。
fn tokens_code(m: &MetaValue, tokens: Vec<crate::token::Token>) -> Value {
    use crate::token::{Span, Spanned};
    let span = match &*m.decl {
        Stmt::FnDef { src: Some(r), .. } => r.tokens[r.start].span.clone(),
        _ => Span::unknown(),
    };
    let pieces = tokens.into_iter().map(|token| CodePiece::Token(Spanned { token, span: span.clone() })).collect();
    code_value(vec![CodeLine { pieces, indent: 0, span }])
}

/// 式 `e` を書いた 1 行の `Code`（要るときは括弧で包む）。書けない形は `None`。
fn expr_code(m: &MetaValue, e: &Expr) -> Result<Option<Value>, String> {
    let e = match &m.home {
        Some(home) => std::borrow::Cow::Owned(home.expr_here(e, &own_names(m))?),
        None => std::borrow::Cow::Borrowed(e),
    };
    Ok(crate::dep_syntax::enclosed(&e).map(|text| text_code(m, &text)))
}

/// 1 行のソース `text` の `Code`。
fn text_code(m: &MetaValue, text: &str) -> Value {
    use crate::token::Token;
    let tokens = crate::lexer::Lexer::new(text, "<code>").tokenize().into_iter().map(|t| t.token);
    tokens_code(m, tokens.filter(|t| !matches!(t, Token::Newline | Token::Eof)).collect())
}

/// 宣言 `m` そのものを指す、使う側のファイルでの綴り（`Engine`・`p.Engine`・`Box[int]`・メソッドなら `Engine.rev`・metafn_env_plan.md D-15）。
///
/// ⚠ `m.name` は書いた名前の文字列で、置いた先で引き直される（使う側に同じ名前の別のクラスがあれば、そちらを指す）。
fn reference(m: &MetaValue) -> Result<String, String> {
    match m.owner.as_deref() {
        // フィールドは、インスタンスが無ければ指せない
        _ if m.kind == MetaKind::Member => Err(wrong_kind(m, "a class, function, new_type or variable")),
        // 具体化したクラス（`reflect(p.Box[int])`）の型引数は、`Self` の綴りが持つ
        Some(owner @ (Stmt::ClassDef { .. } | Stmt::TraitDef { .. })) => {
            let class = m.home.as_ref().and_then(|h| h.self_here()).map(str::to_string);
            let class = class.map_or_else(|| MetaValue::name_of(owner).map(|name| spelled_here(m, &name, false)), Some);
            Ok(format!("{}.{}", class.unwrap_or_default(), m.name))
        }
        _ => {
            // 型引数と値（`Box[int]`・`V<|3|>`）は、使う側で書いたもの
            let (name, given) = m.name.split_at(m.name.find(['[', '<']).unwrap_or(m.name.len()));
            // `from p import count` の `count` は、取り込んだときの値。書き換えられる変数は、モジュールを通して読む
            let changes = matches!(&*m.decl, Stmt::Mut(..)) || (m.kind == MetaKind::Instance && m.home.as_ref().is_some_and(|h| h.is_foreign()));
            Ok(spelled_here(m, name, changes) + given)
        }
    }
}

/// `m` を書いたファイルの宣言 `name` を指す綴り。`through`: 使う側が名前を取り込んでいても、モジュールを通す。
fn spelled_here(m: &MetaValue, name: &str, through: bool) -> String {
    match &m.home {
        Some(home) if through => home.through(name),
        Some(home) => home.spelled(name),
        None => name.to_string(),
    }
}

/// 呼ぶ側が示す条件 1 つの記録。
///
/// `code` は確かめる式（`if not <! c.code !>:` と差し込む）、`text` は書いたままの形、`message` は文面の文字列リテラル
/// （`raise ValueError(<! c.message !>)`）。
fn condition_record(m: &MetaValue, c: checked::Condition) -> Result<Value, String> {
    let Some(code) = expr_code(m, &c.code)? else {
        return Err(format!("MetaError: the condition `{}` of '{}' is not one that can be checked", c.text, m.name));
    };
    Ok(record(
        MetaKind::Condition,
        vec![
            ("code", code),
            ("text", Value::str(c.text.as_str())),
            ("message", tokens_code(m, vec![crate::token::Token::Str(c.message)])),
        ],
    ))
}

/// テンプレート型パラメータ 1 つの記録（参考B #3）。
fn template_param_record(m: &MetaValue, tp: &TemplateParam) -> Value {
    let constraint = |c: &String| Value::str(&*m.home.as_ref().map_or_else(|| c.clone(), |home| home.spelled(c)));
    record(
        MetaKind::TemplateParam,
        vec![
            ("name", Value::str(tp.name.as_str())),
            (
                "constraints",
                list(tp.constraints.iter().map(constraint).collect()),
            ),
        ],
    )
}

/// `@` 装飾子の名前。
///
/// ⚠ `@deco`・`@deco(...)`・`@m.deco` を名前として読む。それ以外の式は名前を持たないので
/// そのまま出す（**黙って落とさない** —— 装飾子が消えたように見えるのを避ける）。
fn decorator_name(d: &Expr) -> String {
    match d {
        Expr::Call { func, .. } => decorator_name(func),
        other => other.dotted_path().unwrap_or_else(|| format!("<{}>", crate::vm::compiler::expr_kind(other))),
    }
}

/// アクセス可能性の表示名。⚠ **網羅 match**。
fn access_name(a: Accessibility) -> &'static str {
    match a {
        Accessibility::Public => "public",
        Accessibility::Private => "private",
        Accessibility::Protected => "protected",
    }
}
