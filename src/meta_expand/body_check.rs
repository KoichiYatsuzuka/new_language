// meta_expand/body_check.rs — メタ関数の本体の型検査（metafn_env_plan.md 2-2）。展開の**前**に走らせるので、呼ばれないメタ関数も見る。
//
// メタ関数は、展開用インタプリタで「普通の関数」として走る（`Expander::define_metafn`）。型検査も同じ見方をする: メタ関数を `Stmt::FnDef` に
// 写し、展開のときに見えるものだけを並べたプログラムを作って、普通の関数と同じ検査にかける。規則を 2 本持たない。
//
// 展開のときに見えるもの: 前口上（`compile_error` / `gensym`）・組み込みの名前・ほかのメタ関数・最上位の `const`・メタ関数を持つモジュールの
// 名前。ほかの最上位の名前は実行時の宣言で、読めば `RuntimeNameInMetafunction` になる。
//
// ⚠ 見るのは書いてある本体だけ。`quote` で置いたメタ関数の本体は、今までどおり展開のときに確かめる。

use std::collections::{HashMap, HashSet};

use super::ordinary;
use crate::ast::Stmt;
use crate::type_check::{meta_bodies, meta_bodies::MetaScope, MetaKind, StaticTypeError};

/// 前口上（`super::PRELUDE`）の、利用者が呼べる関数のシグネチャ。本体は見ない。
const PRELUDE_SIGNATURES: &str = "\
fn compile_error(message: str) -> None:
    pass

fn gensym(prefix: str) -> str:
    return prefix
";

/// プログラム `stmts` と、import 先のモジュールのメタ関数の本体を検査する。
#[allow(dead_code)] // CLI と拡張の解析器が使う（ほかのクレートは、検査し終えたプログラムを読む）
pub fn check_bodies(stmts: &[Stmt]) -> Vec<StaticTypeError> {
    check_after(stmts, &[])
}

/// REPL の 1 ブロックを検査する。`previous` は前のブロックで実行した文、`metafns` は前のブロックのメタ関数。
/// ブロックが定義し直した名前は、前の定義を外す（REPL では定義し直してよい）。
pub(super) fn check_block(stmts: &[Stmt], previous: &[Stmt], metafns: &[Stmt]) -> Vec<StaticTypeError> {
    if !ordinary::mentions_meta(stmts) {
        return Vec::new();
    }
    let names = |st: &Stmt| {
        let mut names = Vec::new();
        crate::decl_names::each_declared_name(st, &mut |n, _, _| names.push(n.to_string()));
        names
    };
    let again: HashSet<String> = stmts.iter().flat_map(names).collect();
    let earlier: Vec<Stmt> = previous.iter().chain(metafns).filter(|st| !names(st).iter().any(|n| again.contains(n))).cloned().collect();
    check_after(stmts, &earlier)
}

fn check_after(stmts: &[Stmt], earlier: &[Stmt]) -> Vec<StaticTypeError> {
    if !ordinary::mentions_meta(stmts) {
        return Vec::new();
    }
    let mut errors = Vec::new();
    check_modules(stmts, &mut HashSet::new(), &mut errors);
    errors.extend(check_file(stmts, earlier));
    errors
}

/// import 先のモジュールを、1 度ずつ検査する。
fn check_modules(stmts: &[Stmt], seen: &mut HashSet<Vec<String>>, errors: &mut Vec<StaticTypeError>) {
    for st in stmts {
        if let Stmt::Import { module, body, .. } | Stmt::FromImport { module, body, .. } = st {
            if ordinary::mentions_meta(body) && seen.insert(module.clone()) {
                check_modules(body, seen, errors);
                errors.extend(check_file(body, &[]));
            }
        }
    }
}

/// 1 つのファイルのメタ関数を検査する。
fn check_file(stmts: &[Stmt], earlier: &[Stmt]) -> Vec<StaticTypeError> {
    // 展開のときだけ値として見える型の構築子（`Option[t]`）。`list` などは組み込みの名前として見える
    let mut scope = MetaScope { untyped: super::TYPE_CONSTRUCTORS.iter().map(|t| t.to_string()).collect(), ..Default::default() };
    let mut view = super::parse_internal(PRELUDE_SIGNATURES, "<meta-prelude>", None).expect("the signatures of the prelude parse");
    for st in earlier {
        add(st, false, &mut view, &mut scope);
    }
    scope.unchecked = view.len();
    for st in stmts {
        add(st, true, &mut view, &mut scope);
    }
    meta_bodies::check(&view, scope)
}

/// 最上位の文 `st` を、展開のときの見え方で `view` に足す。`checked`: 本体を検査するか（しないなら、シグネチャだけを足す）。
fn add(st: &Stmt, checked: bool, view: &mut Vec<Stmt>, scope: &mut MetaScope) {
    note_kinds(st, &mut scope.kinds);
    match st {
        Stmt::MetaFnDef { name, body, src, .. } => {
            let mut shown = as_fn(st, name, if checked { body.clone() } else { Vec::new() });
            // 宣言そのものについてのエラー（値を返さずに終わる など）の位置
            if let Some(Stmt::FnDef { src: at, .. }) = &mut shown {
                at.clone_from(src);
            }
            view.extend(shown);
        }
        // 展開のときに値が決まる。初期化子のエラーは、展開した後の型検査が出す
        Stmt::Const(..) => view.push(st.clone()),
        Stmt::Import { bind, body, .. } if ordinary::mentions_meta(body) => {
            scope.untyped.extend(bind.as_ref().map(|b| b.name.clone()));
        }
        Stmt::FromImport { names, body, .. } if ordinary::mentions_meta(body) => {
            for (name, alias) in names {
                let local = alias.as_ref().unwrap_or(name);
                let found = body.iter().find(|s| matches!(s, Stmt::MetaFnDef { name: n, .. } if n == name));
                match found {
                    Some(def) => view.extend(as_fn(def, local, Vec::new())),
                    // モジュールの `const` など。型は読まない（展開のときに見えないものなら、展開が止める）
                    None => scope.untyped.extend([local.clone()]),
                }
            }
        }
        _ => crate::decl_names::each_declared_name(st, &mut |n, _, _| {
            scope.runtime_names.insert(n.to_string());
        }),
    }
}

/// メタ関数の定義 `def` を、名前 `name`・本体 `body` の普通の関数に写す（展開器もこの形で走らせる）。メタ関数でなければ `None`。
///
/// ⚠ 元のソース範囲は持たない。
pub(super) fn as_fn(def: &Stmt, name: &str, body: Vec<Stmt>) -> Option<Stmt> {
    let Stmt::MetaFnDef { params, return_type, .. } = def else { return None };
    Some(Stmt::FnDef {
        dep: None,
        src: None,
        name: name.to_string(),
        template_params: Vec::new(),
        params: params.clone(),
        body,
        decorators: Vec::new(),
        return_type: return_type.clone(),
        is_static: false,
        is_class_method: false,
        is_abstract: false,
        access: crate::ast::Accessibility::Public,
    })
}

/// `st` が宣言する名前の、`^名前` の種別。`!装飾子` は種別を変えないので、中を見る。
fn note_kinds(st: &Stmt, kinds: &mut HashMap<String, MetaKind>) {
    let (name, kind) = match st {
        Stmt::MetaDecorated { target, .. } => return note_kinds(target, kinds),
        Stmt::ClassDef { name, .. } | Stmt::TraitDef { name, .. } | Stmt::EnumDef { name, .. } => (name, MetaKind::Class),
        Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => (name, MetaKind::Function),
        Stmt::Let(name, ..) | Stmt::Mut(name, ..) | Stmt::Const(name, ..) => (name, MetaKind::Instance),
        // ほかの宣言（protocol・import など）の種別は、展開のときに決まる
        _ => return,
    };
    kinds.insert(name.clone(), kind);
}
