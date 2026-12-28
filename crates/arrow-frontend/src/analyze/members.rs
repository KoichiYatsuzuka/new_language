// analyze/members.rs — `.` 補完のメンバの表（クラス・列挙などの本体と、import した名前空間）。

use serde_json::{json, Map, Value};

use crate::ast::{Expr, Param, Stmt};
use crate::parser::editor_index::DefLoc;

/// 値テンプレートの宣言（`<|N: int|>`）と前提条件（` {i < N}`）。hover の 1 行目に入れる。
fn dep_json(dep: Option<&crate::ast::DepSig>) -> Value {
    match dep {
        Some(d) => json!([crate::dep_syntax::params_text(d), crate::dep_syntax::cond_text(d)]),
        None => Value::Null,
    }
}

/// `fn f(a: int, b: str) -> bool` からパラメータ表示を作る（signature help 用）。
fn params_json(params: &[Param]) -> Value {
    Value::Array(
        params
            .iter()
            .map(|p| {
                let label = if p.name == "self" {
                    "self".to_string()
                } else {
                    let q = if p.mutable { "mut" } else { "let" };
                    let n = if p.variadic { "..." } else { p.name.as_str() };
                    match &p.type_ann {
                        Some(t) => format!("{q} {n}: {t}"),
                        None => format!("{q} {n}"),
                    }
                };
                json!({
                    "name": p.name,
                    "label": label,
                    "type": p.type_ann,
                    "optional": p.default.is_some(),
                    "variadic": p.variadic,
                })
            })
            .collect(),
    )
}

/// クラス・trait のメンバ表に、値テンプレートを足す（インスタンスが持つ `let` の値・`p.N`）。
fn with_values(mut members: Value, dep: Option<&crate::ast::DepSig>) -> Value {
    if let (Some(items), Some(d)) = (members["members"].as_array_mut(), dep) {
        items.extend(d.values.iter().map(|v| {
            json!({
                "name": v.name, "kind": "field", "type": v.ty, "mutability": "let", "access": "public",
                "def": def_json(DefLoc::of_span(&v.span).as_ref()),
            })
        }));
    }
    members
}

/// メタ情報（`meta_class` など）と `Code` のメンバ表。型検査が読む表（`type_check::meta_members`）をそのまま写す（metafn_env_plan.md 7-2）。
/// 利用者が同じ名前の型を宣言していれば、そちらを残す。
pub(super) fn add_meta_members(out: &mut Map<String, Value>) {
    use crate::type_check::meta_members::{MetaAccess, MetaMember, CODE_MEMBERS, META_MEMBERS, TYPE_MEMBERS};
    use crate::type_check::MetaKind;
    let item = |m: &MetaMember| {
        let ty = m.ty.to_inferred().to_string();
        let mut v = json!({ "name": m.name, "kind": "field", "type": ty, "access": "public", "doc": m.doc });
        if let MetaAccess::Method(params) = m.access {
            v["kind"] = json!("method");
            v["params"] = params
                .iter()
                .map(|(name, ty)| {
                    let ty = ty.to_inferred().to_string();
                    json!({ "name": name, "label": format!("{name}: {ty}"), "type": ty, "optional": false, "variadic": false })
                })
                .collect();
        }
        v
    };
    let mut add = |name: &str, members: Vec<Value>| {
        out.entry(name).or_insert_with(|| json!({ "bases": [], "members": members }));
    };
    for kind in MetaKind::ALL {
        add(kind.name(), META_MEMBERS.iter().filter(|m| m.of.contains(kind)).map(item).collect());
    }
    add("Code", CODE_MEMBERS.iter().map(item).collect());
    // 型の値の名前は、メタ関数の中だけにある。利用者が書けない鍵にして、拡張がメタ関数の中（`metaFns`）でだけ引く
    add("<type>", TYPE_MEMBERS.iter().map(item).collect());
}

/// クラス・トレイト・プロトコル・列挙のメンバ表を AST から集める（`.` 補完用）。
///
/// 型検査器の registry ではなく AST から取るのは、registry が `pub` 面を持たないため。
/// ここで行うのは転記だけで、可視性やメンバ名の判断は AST がすでに持っている。
pub(super) fn collect_members(stmts: &[Stmt], out: &mut Map<String, Value>) {
    for stmt in stmts {
        match stmt {
            Stmt::ClassDef { name, body, bases, dep, .. } => {
                out.insert(name.clone(), with_values(members_of_body(body, bases), dep.as_deref()));
                collect_members(body, out);
            }
            Stmt::TraitDef { name, body, dep, .. } => {
                out.insert(name.clone(), with_values(members_of_body(body, &[]), dep.as_deref()));
                collect_members(body, out);
            }
            Stmt::ProtocolDef { name, body, .. } => {
                out.insert(name.clone(), members_of_body(body, &[]));
            }
            Stmt::EnumDef { name, variants, .. } => {
                let items: Vec<Value> = variants
                    .iter()
                    .map(|(v, _)| {
                        json!({ "name": v, "kind": "enum_member", "type": name, "access": "public" })
                    })
                    .collect();
                out.insert(name.clone(), json!({ "members": items, "bases": [] }));
            }
            // 入れ子の定義も拾う（関数の中でクラスを定義できる）。
            Stmt::FnDef { body, .. } | Stmt::GenDef { body, .. } | Stmt::Block(body) => {
                collect_members(body, out)
            }
            Stmt::If { branches, else_body, span: _ } => {
                for (_, b) in branches {
                    collect_members(b, out);
                }
                if let Some(e) = else_body {
                    collect_members(e, out);
                }
            }
            Stmt::Try { body, finally_body, .. } => {
                collect_members(body, out);
                if let Some(f) = finally_body {
                    collect_members(f, out);
                }
            }
            Stmt::While { body, .. } | Stmt::For { body, .. } => collect_members(body, out),
            _ => {}
        }
    }
}

/// 定義の場所（[`DefLoc`]）の JSON。行は 0 始まり、列は **0 始まりの文字単位**（`charCol`）。
///
/// ⚠ 列を UTF-16 に直すにはそのファイルの本文が要るが、ここにはこのドキュメントの本文しか無い。
///   別のファイルの行は拡張がそのファイルを読んで直す（`wasm_providers.ts` の `defLocation`）。
///   パスは wasm の形（`/D:/a/b.ar`）で、拡張が `toHostPath` で直す。
pub(super) fn def_json(def: Option<&DefLoc>) -> Value {
    match def {
        Some(l) => json!({ "file": l.file, "line": l.line - 1, "charCol": l.col - 1 }),
        None => Value::Null,
    }
}

/// 宣言文 `s` の定義の場所の JSON（[`def_json`]）。
fn decl_def_json(s: &Stmt, name: &str) -> Value {
    def_json(DefLoc::of_decl(s, name).as_ref())
}

fn members_of_body(body: &[Stmt], bases: &[String]) -> Value {
    let mut items: Vec<Value> = Vec::new();
    for s in body {
        match s {
            Stmt::Field { name, type_ann, kind, access, .. } => items.push(json!({
                "name": name,
                "kind": "field",
                "type": type_ann,
                "mutability": format!("{kind:?}").to_lowercase(),
                "access": format!("{access:?}").to_lowercase(),
                "def": decl_def_json(s, name),
            })),
            // trait の既定の実装を `Trait::name` の名前でも入れたもの（open_bugs.md #40）は `obj.name` で引けないので出さない
            Stmt::FnDef { name, .. } if name.contains("::") => {}
            Stmt::FnDef { name, params, dep, return_type, access, is_static, body, .. } => {
                items.push(json!({
                    "dep": dep_json(dep.as_deref()),
                    "name": name,
                    "kind": if *is_static { "static_method" } else { "method" },
                    "type": return_type,
                    "params": params_json(params),
                    "access": format!("{access:?}").to_lowercase(),
                    "doc": docstring(body),
                    "def": decl_def_json(s, name),
                }))
            }
            Stmt::GenDef { name, params, yield_type, access, body, .. } => {
                items.push(json!({
                    "name": name,
                    "kind": "generator",
                    "type": yield_type,
                    "params": params_json(params),
                    "access": format!("{access:?}").to_lowercase(),
                    "doc": docstring(body),
                    "def": decl_def_json(s, name),
                }))
            }
            _ => {}
        }
    }
    json!({ "members": items, "bases": bases })
}

/// docstring 取得のための薄いラッパ（`Expr::Str` 判定は 1 箇所に置く）。表示の形に整えて返す（`clean_docstring`・open_bugs.md #88）。
pub(crate) fn docstring(body: &[Stmt]) -> Option<String> {
    match body.first() {
        Some(Stmt::Expr(Expr::Str(s), ..)) => Some(crate::parser::editor_index::clean_docstring(s)),
        _ => None,
    }
}

/// **import した名前空間**のメンバ表を集める（`.` 補完用）。
///
/// # なぜ [`collect_members`] と別なのか
///
/// あちらの鍵は**型名**（クラス／トレイト／列挙）で、`.` のレシーバが型のときに引く。
/// 名前空間のレシーバは**束縛名**（`import[...] X as sakura` の `sakura`）で、
/// 種類が違う。`Stmt::Import` を `collect_members` の match に足すと、
/// 「型名の表」に別の意味の鍵が混ざる。
///
/// ⚠⚠ **衝突したら型が勝つ**。`class Foo` と `import ... as Foo` が同居しうるので、
/// ここは**空いている鍵にだけ**入れる（`collect_members` を先に走らせる）。
/// 型名のほうが強い主張で、`members` はもともとそのために作られた表だから。
///
/// ⚠ import 先の body に入れ子で定義された**型**も登録する。`wpf.HostWindow.` の
/// レシーバは `HostWindow`（import 先のクラス）なので、これが無いと 2 段目が引けない。
///
/// # 鍵（VSIX_update_plan.md 4-3）
///
/// - **束縛名**（`Stmt::Import::bind`・CLI と同じ規則）。`import pkg.util` が束縛するのは `pkg` なので鍵も `pkg`。
///   ⚠ 以前は「別名か、モジュール名の末尾」で、`import pkg.util` の鍵が `util`（束縛されていない名前）になり、
///   `pkg.` では補完が出なかった。
/// - **モジュールの名前**（`pkg.util` のようにドットでつないだもの）。パッケージのメンバーに載せるサブモジュールの
///   `type` がこれを指すので、`pkg.util.` の 2 段目もこの表で引ける。
///
/// パッケージ `pkg` のメンバーは `pkg/__init__` の名前に、読み込まれたサブモジュール（`pkg.util`）を足したもの
/// （CPython と同じく、読み込まれたサブモジュールは親の属性になる）。
pub(super) fn collect_module_members(stmts: &[Stmt], out: &mut Map<String, Value>) {
    // 読み込んだモジュール（パッケージの連鎖を読み込む束縛の無い文も含む）。同じモジュールは先の 1 つ。
    let mut modules: Vec<(&[String], &[Stmt])> = Vec::new();
    for stmt in stmts {
        match stmt {
            Stmt::Import { module, body, .. } => {
                // import 先で定義された型（`wpf.HostWindow` の `HostWindow` 等）を型名の表へ。
                merge_vacant(body, out);
                merge_qualified(module, body, out);
                if !modules.iter().any(|(m, _)| *m == module.as_slice()) {
                    modules.push((module, body));
                }
            }
            // `from X import a, b` は名前を直接束縛するので、名前空間のレシーバにはならない。
            // ただし body に載っている型定義は `collect_members` で拾わせたい。
            Stmt::FromImport { module, body, .. } => {
                merge_vacant(body, out);
                merge_qualified(module, body, out);
            }
            _ => {}
        }
    }

    let table_of = |name: &[String]| -> Option<Value> {
        let (_, body) = modules.iter().find(|(m, _)| *m == name)?;
        let mut items = namespace_members(body);
        for (sub, sub_body) in &modules {
            if sub.len() == name.len() + 1 && sub.starts_with(name) {
                let last = &sub[sub.len() - 1];
                // ⚠ 本体で同じ名前を束縛していればそちらが勝つ（CPython の属性と同じ）。
                if items.iter().any(|v| v["name"] == json!(last)) {
                    continue;
                }
                items.push(json!({
                    "name": last, "kind": "module", "type": sub.join("."), "access": "public",
                    "def": def_json(DefLoc::of_module(sub_body).as_ref()),
                }));
            }
        }
        Some(json!({ "members": items, "bases": [] }))
    };

    // ⚠ 型名が既に取っている鍵は奪わない（上の doc）。
    for (module, _) in &modules {
        let key = module.join(".");
        if !key.is_empty() && !out.contains_key(&key) {
            if let Some(t) = table_of(module) {
                out.insert(key, t);
            }
        }
    }
    for stmt in stmts {
        let Stmt::Import { bind: Some(b), .. } = stmt else { continue };
        if b.name.is_empty() || out.contains_key(&b.name) {
            continue;
        }
        if let Some(t) = table_of(&b.module) {
            out.insert(b.name.clone(), t);
        }
    }
}

/// モジュール本体の**最上位宣言**をメンバとして並べる。
///
/// ⚠ `members_of_body`（クラス本体用）と違い、`class` / `enum` / `trait` も並べる。
/// 名前空間のメンバにはそれらが含まれるため（`wpf.WpfApp` はクラス）。
/// ⚠ `Stmt::Let` も拾う。py スタブは `let name: function->T` の形で来るので
/// （`parser::py_stub_extract`）、落とすと py モジュールの補完が空になる。
fn namespace_members(body: &[Stmt]) -> Vec<Value> {
    let mut items = Vec::new();
    for s in body {
        let mut v = match s {
            Stmt::FnDef { name, params, dep, return_type, body, .. } => json!({
                "dep": dep_json(dep.as_deref()),
                "name": name, "kind": "function", "type": return_type,
                "params": params_json(params), "access": "public", "doc": docstring(body),
            }),
            Stmt::GenDef { name, params, yield_type, body, .. } => json!({
                "name": name, "kind": "generator", "type": yield_type,
                "params": params_json(params), "access": "public", "doc": docstring(body),
            }),
            Stmt::ClassDef { name, body, .. } => json!({
                "name": name, "kind": "class", "type": name,
                "access": "public", "doc": docstring(body),
            }),
            // ⚠ trait・protocol・enum も docstring を持つ（open_bugs.md #87 / #89）。enum は本体の文を持たないので `doc` のフィールドから
            Stmt::TraitDef { name, body, .. } => json!({
                "name": name, "kind": "trait", "type": name, "access": "public", "doc": docstring(body),
            }),
            Stmt::ProtocolDef { name, body, .. } => json!({
                "name": name, "kind": "protocol", "type": name, "access": "public", "doc": docstring(body),
            }),
            Stmt::EnumDef { name, doc, .. } => json!({
                "name": name, "kind": "enum", "type": name, "access": "public",
                "doc": doc.as_deref().map(crate::parser::editor_index::clean_docstring),
            }),
            Stmt::TagDef { name, .. } => json!({ "name": name, "kind": "tag", "access": "public" }),
            Stmt::NewTypeDef { name, original, .. } => json!({
                "name": name, "kind": "new_type", "type": original, "access": "public",
            }),
            // py スタブ（`let loads: function->str`）と、モジュールの定数。
            Stmt::Let(name, type_ann, _, _) | Stmt::Const(name, type_ann, _, _) => json!({
                "name": name, "kind": "variable", "type": type_ann, "access": "public",
            }),
            _ => continue,
        };
        // 定義へのジャンプ（`mod.f` の `f`・VSIX_update_plan.md 4-4）。
        let name = v["name"].as_str().unwrap_or_default().to_string();
        v["def"] = decl_def_json(s, &name);
        items.push(v);
    }
    items
}

/// import 先の型定義を、**モジュールで修飾した名前**（`pkg.util.Other`）でも引けるようにする。
///
/// 型検査器は import 先で宣言された型を、そのモジュールの名前で修飾して呼ぶ（フェーズ 10 10-8・
/// `tags.ar` の `Tag` は `tags.Tag`）。式の推論型（`exprTypes`）もこの名前で来るので、`.` のレシーバの型を
/// 推論型から引くとき（`f().` / `x[0].`・VSIX_update_plan.md 5-5）にこの鍵が要る。
fn merge_qualified(module: &[String], body: &[Stmt], out: &mut Map<String, Value>) {
    if module.is_empty() {
        return;
    }
    let prefix = module.join(".");
    let mut sub = Map::new();
    collect_members(body, &mut sub);
    for (k, v) in sub {
        out.entry(format!("{prefix}.{k}")).or_insert(v);
    }
}

/// import 先の型定義を、**空いている鍵にだけ**入れる。
///
/// ⚠⚠ `collect_members` は `insert` なので、そのまま import 先に対して呼ぶと
/// **同名の利用者のクラスを上書きする**（`class Config` を自分で書いていて、
/// import 先にも `Config` がある、はふつうに起こる）。上書きすると `.` 補完が
/// 別の型のメンバを出すので、静かに間違う。⇒ 自分のファイルの型が常に勝つ。
fn merge_vacant(body: &[Stmt], out: &mut Map<String, Value>) {
    let mut sub = Map::new();
    collect_members(body, &mut sub);
    for (k, v) in sub {
        out.entry(k).or_insert(v);
    }
}
