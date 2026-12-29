// meta_expand/body_check.rs — メタ関数の本体の型検査（metafn_env_plan.md 2-2）。展開の**前**に走らせるので、呼ばれないメタ関数も見る。
//
// メタ関数は、展開用インタプリタで「普通の関数」として走る（`Expander::define_metafn`）。型検査も同じ見方をする: メタ関数を `Stmt::FnDef` に
// 写し、展開のときに見えるものだけを並べたプログラムを作って、普通の関数と同じ検査にかける。規則を 2 本持たない。
//
// 展開のときに見えるもの: 前口上（`compile_error` / `gensym` / `literal`）・組み込みの名前・ほかのメタ関数・最上位の `const`・メタ関数を持つモジュールの
// 名前。ほかの最上位の名前は実行時の宣言で、読めば `RuntimeNameInMetafunction` になる。
//
// 使う側（最上位とクラス・trait の本体の、配置メタ関数の呼び出しと `!装飾子`）の実引数と対象の種別も、同じシグネチャと照らす（2-4）。
//
// ⚠ 見るのは書いてあるものだけ。`quote` で置いたメタ関数の本体・呼び出し・装飾子は、展開のときに確かめる（`Expander::call_for_code`）。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use super::{decorator_label, ordinary, split};
use crate::ast::{Expr, Stmt};
use crate::token::Span;
use crate::type_check::meta_bodies::{self, MetaScope, MetaUse};
use crate::type_check::{MetaKind, StaticTypeError};

/// 前口上（`super::PRELUDE`）の、利用者が呼べる関数のシグネチャ。本体は見ない。
///
/// ⚠ 本体には docstring（拡張のホバーと補完に出る）だけを書く。ここは別に構文解析するので、番号を持つ式を書くと、プログラムの式の
///   番号と重なる（`BodyTypes` の型が別の式に付く）。
const PRELUDE_SIGNATURES: &str = "\
fn compile_error(message: str) -> None:
    \"展開を止めて、`message` を `MetaError` として出す\"

fn gensym(prefix: str) -> str:
    \"プログラムの中でほかと重ならない名前を作る（`<! 名前 !>` で差し込む）\"

fn literal(text: str) -> Code:
    \"文字列リテラルの `Code`（`<! literal(s) !>` は `\\\"..\\\"`・`<! s !>` は識別子になる）\"
";

/// メタ関数の中だけで使える関数の宣言と、`!` の後に書ける組み込みの装飾子（名前と説明）。拡張の補完・ホバー・引数の表示が使う
/// （metafn_env_plan.md 7-2・7-3）。
#[cfg_attr(not(feature = "editor"), allow(dead_code))]
pub fn builtins_for_editor() -> (&'static str, [(&'static str, &'static str); 1]) {
    (PRELUDE_SIGNATURES, [(super::apply::CHECKED, "条件 `{ }` を実行時に確かめる版 `<名前>_checked` を足す")])
}

/// プログラム `stmts` と、import 先のモジュールのメタ関数の本体を検査する。
#[allow(dead_code)] // CLI と拡張の解析器が使う（ほかのクレートは、検査し終えたプログラムを読む）
pub fn check_bodies(stmts: &[Stmt]) -> Vec<StaticTypeError> {
    check_after(stmts, &[], None)
}

/// [`check_bodies`] と同じ検査をして、入口のファイルのメタ関数の本体の型も返す（VS Code 拡張・metafn_env_plan.md 7-1）。
#[cfg_attr(not(feature = "editor"), allow(dead_code))]
pub fn check_bodies_for_editor(stmts: &[Stmt]) -> (Vec<StaticTypeError>, meta_bodies::BodyTypes) {
    let mut types = meta_bodies::BodyTypes::default();
    (check_after(stmts, &[], Some(&mut types)), types)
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
    check_after(stmts, &earlier, None)
}

fn check_after(stmts: &[Stmt], earlier: &[Stmt], types: Option<&mut meta_bodies::BodyTypes>) -> Vec<StaticTypeError> {
    if !ordinary::mentions_meta(stmts) {
        return Vec::new();
    }
    let mut errors = Vec::new();
    check_modules(stmts, &mut HashSet::new(), &mut errors);
    errors.extend(check_file(stmts, earlier, types));
    errors
}

/// import 先のモジュールを、1 度ずつ検査する。
fn check_modules(stmts: &[Stmt], seen: &mut HashSet<Vec<String>>, errors: &mut Vec<StaticTypeError>) {
    for st in stmts {
        if let Stmt::Import { module, body, .. } | Stmt::FromImport { module, body, .. } = st {
            if ordinary::mentions_meta(body) && seen.insert(module.clone()) {
                check_modules(body, seen, errors);
                errors.extend(check_file(body, &[], None));
            }
        }
    }
}

/// 1 つのファイルのメタ関数を検査する。
fn check_file(stmts: &[Stmt], earlier: &[Stmt], types: Option<&mut meta_bodies::BodyTypes>) -> Vec<StaticTypeError> {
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
    note_imported_kinds(stmts, earlier, &mut scope.kinds);
    let known = Known::of(&view, earlier.iter().chain(stmts));
    stmts.iter().for_each(|st| known.uses(st, &mut scope.uses));
    meta_bodies::check(&view, scope, types)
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
        // メタ関数と `const` だけを型の付いた名前として持つモジュールに写す（本体は `check_modules` が検査する）
        Stmt::Import { body, .. } | Stmt::FromImport { body, .. } if ordinary::mentions_meta(body) => {
            let mut shown = st.clone();
            if let Stmt::Import { body, .. } | Stmt::FromImport { body, .. } = &mut shown {
                *body = module_view(body);
            }
            view.push(shown);
        }
        _ => crate::decl_names::each_declared_name(st, &mut |n, _, _| {
            scope.runtime_names.insert(n.to_string());
        }),
    }
}

/// import したモジュールの本体 `body` を、使う側から見える形に写す: メタ関数はシグネチャだけの関数、`const` はそのまま。
///
/// ⚠ ほかの名前は型の分からない名前にする。展開のときに見えないもの（実行時の宣言）を読めば、展開が止める。
fn module_view(body: &[Stmt]) -> Vec<Stmt> {
    let mut view = Vec::new();
    for st in body {
        match st {
            Stmt::MetaFnDef { name, .. } => view.extend(as_fn(st, name, Vec::new())),
            Stmt::Const(..) => view.push(st.clone()),
            _ => crate::decl_names::each_declared_name(st, &mut |n, _, _| {
                // 宣言でないものへの `^` の型は分からない（`meta_bodies::info_type`）
                let unknown = Expr::MetaInfo(Box::new(Expr::None));
                view.push(Stmt::Let(n.to_string(), None, unknown, Span::unknown()));
            }),
        }
    }
    view
}

/// ファイル `stmts` で書けるメタ関数の名前（モジュールのものは `m.f`）と、その種類。
pub(super) fn metafns_in(stmts: &mut dyn Iterator<Item = &Stmt>) -> HashMap<String, Metafn> {
    let mut found: HashMap<String, Metafn> = HashMap::new();
    for st in stmts {
        match st {
            Stmt::MetaFnDef { name, is_placing, .. } => {
                found.insert(name.clone(), Metafn { placing: *is_placing, alias: false });
            }
            Stmt::Const(name, _, init, _) => {
                if let Some(of) = found.get(&decorator_label(init)).copied() {
                    found.insert(name.clone(), Metafn { alias: true, ..of });
                }
            }
            // ⚠ `import a.b` が束縛するのは `a`。そのメンバーは引かない（展開器も同じ・`bind_import`）
            Stmt::Import { bind: Some(b), module, body, .. } if b.module == *module => {
                found.extend(metafns_in(&mut body.iter()).into_iter().map(|(f, of)| (format!("{}.{f}", b.name), of)));
            }
            Stmt::FromImport { names, body, .. } => {
                let of_module = metafns_in(&mut body.iter());
                let bound = names.iter().filter_map(|(n, alias)| Some((alias.as_ref().unwrap_or(n).clone(), *of_module.get(n)?)));
                found.extend(bound);
            }
            _ => {}
        }
    }
    found
}

#[derive(Clone, Copy)]
pub(super) struct Metafn {
    /// 配置メタ関数か
    placing: bool,
    /// メタ関数に束縛した `const` か。装飾子にはなるが、文として呼んでも展開されない
    alias: bool,
}

/// 使う側から名前で引けるもの。
struct Known {
    metafns: HashMap<String, Metafn>,
    /// 式の先頭に書ける名前（メタ関数・`const`・メタ関数を持つモジュール）。
    roots: HashSet<String>,
}

impl Known {
    fn of<'a>(view: &[Stmt], mut stmts: impl Iterator<Item = &'a Stmt>) -> Self {
        let metafns = metafns_in(&mut stmts);
        let mut roots = HashSet::new();
        for st in view {
            crate::decl_names::each_declared_name(st, &mut |n, _, _| {
                roots.insert(n.to_string());
            });
        }
        Known { metafns, roots }
    }

    /// 文 `st` と、クラス・trait の本体の中の使う側を集める。
    fn uses(&self, st: &Stmt, out: &mut Vec<MetaUse>) {
        if let Stmt::Expr(Expr::Call { func, .. }, _) = st {
            if self.metafns.get(&decorator_label(func)).is_some_and(|f| f.placing && !f.alias) {
                out.push(MetaUse::Call(st.clone()));
            }
            return;
        }
        let (mut decorators, mut decl): (Vec<(&Expr, Span)>, _) = (Vec::new(), st);
        while let Stmt::MetaDecorated { decorators: own, spans, target, section: _ } = decl {
            decorators.extend(own.iter().zip(spans.iter().cloned()));
            decl = target;
        }
        // `fn` と `class` では、実行時の装飾子と混ざっている（`split.rs`）。`pre` は装飾子にならないので、そのことを展開器が言う
        if let Stmt::FnDef { decorators: all, src, .. } | Stmt::ClassDef { decorators: all, src, .. } = decl {
            let is_metafn = |d: &Expr| self.metafns.get(&decorator_label(split::callee_of(d))).is_some_and(|f| f.placing);
            decorators.extend(all.iter().zip(split::spans_of(src.as_ref(), all.len())).filter(|(d, _)| is_metafn(d)));
        }
        self.decorator_uses(decorators, decl, out);
        if let Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } = decl {
            body.iter().for_each(|m| self.uses(m, out));
        }
    }

    /// 宣言 `decl` に付けた、メタ関数の装飾子 `decorators`（上から順）。
    fn decorator_uses(&self, decorators: Vec<(&Expr, Span)>, decl: &Stmt, out: &mut Vec<MetaUse>) {
        let Some((name, kind)) = declared_kind(decl) else { return };
        // ⚠ 関数の装飾子は関数を置く（`signature::cannot_stand_for`）。ほかの宣言では、内側の装飾子が種別を変えうるので、
        //   外側は展開のときに照らす
        let sure = if kind == MetaKind::Function { decorators.len() } else { 1 };
        for (deco, span) in decorators.into_iter().rev().take(sure) {
            // `@[a, b]` は、どれも同じ宣言を受け取る
            let each: Vec<&Expr> = match deco {
                Expr::List(items, _) => items.iter().map(crate::ast::SeqEntry::expr).collect(),
                one => vec![one],
            };
            for deco in each.into_iter().filter(|d| self.roots.contains(root_name(d))) {
                // `@deco(x=1)`: 配置メタ関数に、対象の後の引数を渡している
                let given = matches!(deco, Expr::Call { func, .. } if self.metafns.get(&decorator_label(func)).is_some_and(|f| f.placing));
                out.push(MetaUse::Decorator { deco: deco.clone(), label: decorator_label(deco), span: span.clone(), kind, target: name.to_string(), given });
            }
        }
    }
}

/// 装飾子の式の先頭の名前（`gm.repeat(3)` なら `gm`）。名前で始まらなければ空。
fn root_name(e: &Expr) -> &str {
    match e {
        Expr::Ident { name, .. } => name,
        Expr::Call { func: e, .. } | Expr::Attr { object: e, .. } => root_name(e),
        _ => "",
    }
}

/// メタ関数の定義 `def` を、名前 `name`・本体 `body` の普通の関数に写す（展開器もこの形で走らせる）。メタ関数でなければ `None`。
///
/// 配置メタ関数の戻り値は、注釈を省いても `None`（値の `return` は静的なエラー・metafn_syntax_plan.md D-3）。
///
/// ⚠ 元のソース範囲は持たない。
pub(super) fn as_fn(def: &Stmt, name: &str, body: Vec<Stmt>) -> Option<Stmt> {
    let Stmt::MetaFnDef { params, return_type, is_placing, .. } = def else { return None };
    Some(Stmt::FnDef {
        dep: None,
        src: None,
        name: name.to_string(),
        template_params: Vec::new(),
        params: params.clone(),
        body,
        decorators: Vec::new(),
        return_type: return_type.clone().or_else(|| is_placing.then(|| "None".to_string())),
        is_static: false,
        is_class_method: false,
        is_abstract: false,
        access: crate::ast::Accessibility::Public,
    })
}

/// `stmts` の中で `^` を当てた、`import` した宣言の種別。
fn note_imported_kinds(stmts: &[Stmt], earlier: &[Stmt], kinds: &mut HashMap<String, MetaKind>) {
    let mut targets = Vec::new();
    ordinary::each_meta_target(stmts, &mut |target| {
        let base = if let Expr::TemplateInstantiate { base, .. } = target { base } else { target };
        targets.extend(base.dotted_path());
    });
    let all: Cow<[Stmt]> = if earlier.is_empty() { stmts.into() } else { earlier.iter().chain(stmts).cloned().collect() };
    for name in targets {
        if let Some((_, kind)) = crate::meta_home::imported_decl(&all, &name).and_then(declared_kind) {
            kinds.insert(name, kind);
        }
    }
}

/// `st` が宣言する名前の、`^名前` の種別。
fn note_kinds(st: &Stmt, kinds: &mut HashMap<String, MetaKind>) {
    if let Some((name, kind)) = declared_kind(st) {
        kinds.insert(name.to_string(), kind);
    }
}

/// 宣言 `st` の名前と種別。ほかの宣言（protocol・import など）の種別は、展開のときに決まる。
fn declared_kind(st: &Stmt) -> Option<(&str, MetaKind)> {
    Some(match st {
        // `!装飾子` は種別を変えないので、中を見る
        Stmt::MetaDecorated { target, .. } => return declared_kind(target),
        Stmt::ClassDef { name, .. } | Stmt::TraitDef { name, .. } | Stmt::EnumDef { name, .. } => (name, MetaKind::Class),
        Stmt::NewTypeDef { name, .. } => (name, MetaKind::NewType),
        Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => (name, MetaKind::Function),
        Stmt::Let(name, ..) | Stmt::Mut(name, ..) | Stmt::Const(name, ..) => (name, MetaKind::Instance),
        Stmt::Field { name, .. } => (name, MetaKind::Member),
        _ => return None,
    })
}
