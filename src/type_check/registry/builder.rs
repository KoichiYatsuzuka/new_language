// type_check/registry/builder.rs — 収集パス。AST を先行スキャンして `TypeRegistry` を組み立てる。
//
// Phase 5A-3b で `TypeChecker` の関数シグネチャ収集（旧 `collect_fn_sigs`）をここへ移設したもの。
// **レジストリへ書き込めるのはこのファイルだけ**であり、`build()` を通した後は
// 読み取り専用の `TypeRegistry` になる（registry/mod.rs の不変条件）。
//
// ここでは診断（エラー・警告）を一切報告しない。収集パスは「宣言を索引化する」
// だけの責務で、`Diagnostics` に依存しない（依存グラフを一方向に保つため）。

use std::collections::{HashMap, HashSet};

use crate::ast::{Expr, Param, Stmt, TemplateParam};
use crate::module_path::{strip_absolute, type_module_name};
use crate::parser::py_stub_extract;
use crate::template_imports::instance_decl_name;

use super::super::types::{FnSig, InferredType};
use super::builtin_entries::builtin_registry;
use super::declarations::{class_members, class_methods, protocol_info, trait_members};
use super::signature::sig_from;
use super::value_types::{register_enum, register_new_type};
use super::scopes::NameScope;
use super::TypeRegistry;

/// `TypeRegistry` の構築器。`collect` で AST を走査し、`build` で凍結する。
pub(in crate::type_check) struct TypeRegistryBuilder {
    pub(super) reg: TypeRegistry,
    /// 収集済み import モジュールの `(lang, モジュールパス)`（#16 段階 F）。
    ///
    /// `fn_sigs` は `push` で積むため、同じモジュールを二度収集すると**偽のオーバーロード**が
    /// できてしまう（単一シグネチャ前提の高速パスが崩れる）。同じモジュールが複数箇所から
    /// import される・入れ子 import で再訪する、のどちらも起こるのでここで弾く。
    pub(super) seen_modules: HashSet<(String, Vec<String>)>,
    /// 収集済みのテンプレートの具体化（`(lang, モジュールパス, 名前)`・タスク 2-16）。
    ///
    /// ⚠ 展開器は具体化を「その枠で最初の `import` 文」の本体に置くので、同じモジュールの
    ///   **2 回目以降の `import` の本体にだけ**ある具体化がある（モジュールが別のモジュールの中で
    ///   先に読み込まれている形）。`seen_modules` で本体ごと読み飛ばすと、それが登録されない。
    pub(super) seen_instances: HashSet<(String, Vec<String>, String)>,
    /// 外部言語 import の本体を収集中の深さ（#27-a）。
    ///
    /// 0 のときに見た `ClassDef` だけを `arrow_class_names` に載せる。外部言語スタブは
    /// パース時に `Stmt::ClassDef` へ変換されるため、これが無いと C# クラスも
    /// 「Arrow のクラス」に見えてしまう（実際 `event_cs_handler.ar` で
    /// `Value::CsObject` を `Value::Instance` 前提の op に流して落ちた）。
    pub(super) foreign_depth: u32,
    /// 関数（`fn` / `gen` / メソッド）の本体を集めている深さ（name_scope_plan.md の 1-7）。
    ///
    /// 1 以上のときに見た `fn` / `gen` は**入れ子の関数**で、`fn_sigs`（名前をキーにしたプログラム全体の表）に
    /// 載せない。載せると別々の関数の中の同じ名前の入れ子の関数が多重定義としてまとまり（`helper(x: int)` と
    /// `helper(s: str)`）、`helper(2)` のエラーが静的に止まらなかった。入れ子の関数のシグネチャは、検査器がその定義を
    /// 検査するときに作って、そのスコープへ宣言する（`CheckState::declare_local_fn`）。
    /// ⚠ テンプレートの入れ子の関数は今までどおり載せる（実体化が名前で引く）。
    fn_depth: u32,
    /// `if` / `for` / `match` / `block:` などの本体を集めている深さ（関数の本体は `fn_depth`）。
    block_depth: u32,
    /// 関数・ブロックの中の `enum`（名前・メンバー）。表は名前がキーなので、最上位の宣言を全部集めてから、まだ無い名前だけを登録する
    /// （[`Self::build`]）。メンバーは検査器がスコープから引く（`CheckState::declare_local_enum`・open_bugs.md #136）。以前は後に
    /// 集めた宣言が前のものを置き換え、同じ名前の最上位の `enum` のメンバーまで「無い」になっていた。
    nested_enums: Vec<(String, Vec<(String, Option<Expr>)>)>,
    /// 今集めている外部言語のスタブの言語タグ（エラーの文で `C# method` / `Rust method` と呼び分ける・2-5）。
    pub(super) foreign_lang: Option<String>,
    /// 型をモジュールの名前で修飾して登録する、外部言語のスタブのモジュール（`entry_types` の `passed_stubs` と
    /// `clashing_stubs`・open_bugs.md の #107 / #108）。
    pub(super) qualified_stubs: HashSet<String>,
    /// 今集めている文が属する文脈（`ModuleScopes::tables` の添字・0 がメイン・フェーズ10 10-8）。
    /// `import` の別名・`from import` した名前をこの文脈の表に控える。
    pub(super) cur_scope: usize,
    /// 今集めているモジュールの修飾名（メインは `None`・10-8）。
    module_prefix: Option<String>,
    /// `builtins.ars` の組み込みの型を集めているか（組み込みの protocol を控え、引数を位置だけにする・6-7）。
    collecting_builtins: bool,
}

/// `import[cs-proc] cs_probe as cp` の文 `st` が取り込むスタブのクラスの、素の名前と修飾名（`Person` → `cs_probe.Person`）。素の名前でも
/// 書けるので、修飾して登録するスタブ（`stubs`・[`TypeRegistryBuilder::qualified_stubs`]）では、取り込んだ側の表に控える。
pub(super) fn stub_names(st: &Stmt, stubs: &HashSet<String>) -> Vec<(String, String)> {
    let Stmt::Import { lang, module, body, .. } = st else { return Vec::new() };
    let path = type_module_name(module);
    if names_types_by_module(lang) || !stubs.contains(&path) {
        return Vec::new();
    }
    let class = |st: &Stmt| if let Stmt::ClassDef { name, .. } = st { Some((name.clone(), format!("{path}.{name}"))) } else { None };
    body.iter().filter_map(class).collect()
}

/// ファイルの本体 `body` が取り込む複数のスタブにあって、素の名前では書けないクラス（別名の `cp.Person` で書く・open_bugs.md の #108）。
pub(super) fn ambiguous_stub_names(body: &[Stmt], stubs: &HashSet<String>) -> HashSet<String> {
    let mut first: HashMap<String, String> = HashMap::new();
    let mut ambiguous = HashSet::new();
    for (name, q) in body.iter().flat_map(|st| stub_names(st, stubs)) {
        if *first.entry(name.clone()).or_insert_with(|| q.clone()) != q {
            ambiguous.insert(name);
        }
    }
    ambiguous
}

/// モジュールの本体を、**宣言を `tags.X` の名前にした写し**にする（フェーズ10 10-8）。
///
/// ⚠⚠ 収集パスが読むためだけのコピー（実行時と型検査の本体の検査は元の AST を使う）。
///   ⇒ レジストリの登録箇所を 1 つずつ書き換えずに、モジュールの宣言が修飾名で・シグネチャや
///   フィールドの型も修飾名で入る。
/// - 最上位の宣言の名前（`class` / `trait` / `protocol` / `enum` / `new_type` / `fn` / `gen`・
///   具体化の `Box[int]`）を `prefix.名前` にする。
/// - 本体のすべての型注釈の中の名前を、同じ表で置き換える（テンプレートの置換と同じ走査
///   `template_subst::subst_stmts`）。クラスの基底・`new_type` の元の型も。
/// - そのモジュールの中で `from m import x` した名前は `m.x`、`import m as a` した別名は表に控える。
/// ⚠ 入れ子の `import` の本体は書き換えない（別のモジュール・それぞれの文脈で集める）。
/// ⚠ 名前の置き換えは識別子ごと。別名つきの綴り（`t2.Other`）の `Other` は置き換えず、別名のほうをモジュールの名前にする
///   （`other.Other`・`arrow` のとき）。以前は別名のまま登録していたので、クラスのフィールドとメソッドの型の `t2.Other` が
///   **読む側の**別名で引かれ、正しいコードがエラーになっていた（open_bugs.md の #87）。Python のスタブ（`arrow` が偽）は、書いた
///   別名のモジュールを Arrow が読み込んでいるとは限らないので置き換えない。
pub(super) fn qualify_module_body(prefix: &str, body: &[Stmt], arrow: bool, stubs: &HashSet<String>) -> (Vec<Stmt>, NameScope) {
    let mut scope = NameScope::default();
    let ambiguous = ambiguous_stub_names(body, stubs);
    scope.names.extend(body.iter().flat_map(|st| stub_names(st, stubs)).filter(|(name, _)| !ambiguous.contains(name)));
    for st in body {
        match st {
            Stmt::ClassDef { name, .. }
            | Stmt::TraitDef { name, .. }
            | Stmt::ProtocolDef { name, .. }
            | Stmt::FnDef { name, .. }
            | Stmt::GenDef { name, .. }
            | Stmt::NewTypeDef { name, .. }
                if !name.contains('[') =>
            {
                scope.names.insert(name.clone(), format!("{prefix}.{name}"));
            }
            Stmt::EnumDef { name, .. } => {
                scope.names.insert(name.clone(), format!("{prefix}.{name}"));
            }
            Stmt::FromImport { lang, module, names, .. } if names_types_by_module(lang) || stubs.contains(&type_module_name(module)) => {
                let m = type_module_name(module);
                for (orig, alias) in names {
                    scope
                        .names
                        .insert(alias.clone().unwrap_or_else(|| orig.clone()), format!("{m}.{orig}"));
                }
            }
            // ⚠ 束縛名と、そこへ入るモジュールは AST の `bind`（`import a.b` は `a` → パッケージ `a`）。
            Stmt::Import { lang, module, bind: Some(b), .. } if names_types_by_module(lang) || stubs.contains(&type_module_name(module)) => {
                scope.modules.insert(b.name.clone(), type_module_name(&b.module));
            }
            _ => {}
        }
    }
    let instance_map = scope.instance_map();
    let q = |s: &str| {
        let map = if s.contains('[') { &instance_map } else { &scope.names };
        strip_absolute(&crate::template_subst::subst_type(s, map)).into_owned()
    };
    let types = annotation_names(&scope, body, arrow);
    let out = body
        .iter()
        .map(|st| {
            if matches!(st, Stmt::Import { .. } | Stmt::FromImport { .. }) {
                return st.clone();
            }
            let mut st = crate::template_subst::subst_stmts(std::slice::from_ref(st), &types)
                .pop()
                .unwrap_or_else(|| st.clone());
            match &mut st {
                Stmt::ClassDef { name, bases, .. } => {
                    *name = q(name);
                    // ⚠ 修飾済みの基底（`pkg.zoo.Dog`・Python のほかのモジュールのクラス）はそのまま。`q` は `.` で区切った各語を
                    //   引くので、このモジュールにも同じ名前のクラス（`Dog`）があると `pkg.zoo.<このモジュール>.Dog` に化けた
                    for b in bases.iter_mut() {
                        if !b.contains('.') {
                            *b = q(b);
                        }
                    }
                }
                Stmt::TraitDef { name, .. }
                | Stmt::ProtocolDef { name, .. }
                | Stmt::FnDef { name, .. }
                | Stmt::GenDef { name, .. }
                | Stmt::EnumDef { name, .. } => *name = q(name),
                // ⚠ 元の型（`original`）は上の `subst_stmts` が置き換え済み。もう一度 `q` に掛けると `m.m.Vec2` に化けて、
                //   モジュールのクラスの `new_type` が元のクラスのメソッドを引き継がず、親の型へも入らなかった（2-9 で見つけた）
                Stmt::NewTypeDef { name, .. } => *name = q(name),
                _ => {}
            }
            st
        })
        .collect();
    (out, scope)
}

/// モジュール（本体 `body`・名前の表 `scope`）の型注釈の中の名前を、修飾名へ置き換える表（[`qualify_module_body`]）。
///
/// ⚠⚠ 関数の名前は入れない（open_bugs.md の #55・2026-12-23）。Python の `typing.Union` / `typing.Self` は
///   関数（`@_SpecialForm def Union(..)`）なので、`from typing import Union` したモジュールではその宣言が写され、メソッドの
///   仮引数の `Union[str, None]` が `m.Union[str, None]` という別の型になって、正しい呼び出しがすべてエラーだった。
///   `def set(..)` のように組み込みの型と同じ名前の関数を持つモジュールも同じ。
pub(super) fn annotation_names(scope: &NameScope, body: &[Stmt], arrow: bool) -> HashMap<String, String> {
    let functions: HashSet<&str> = body
        .iter()
        .filter_map(|st| match st {
            Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let mut types: HashMap<String, String> = scope
        .names
        .iter()
        .filter(|(k, _)| !functions.contains(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if arrow {
        for (alias, module) in &scope.modules {
            types.entry(alias.clone()).or_insert_with(|| module.clone());
        }
        // 具体化の型引数の `__mod__.a.Tag` は修飾名（`a.Tag`）で登録する（open_bugs.md の #45）
        types.insert(crate::module_path::ABSOLUTE_PREFIX.to_string(), String::new());
    }
    types
}

/// `import[lang]` のうち、**モジュール本体が Arrow ソース**であるものか（#27-a）。
///
/// これが true の import で宣言されたクラスは、実行時も Arrow の `Value::Instance` になる。
/// false（`py`/`cs-*`/`js-*`/`cpp-*`/`rs`）のクラスは `Value::PyObject`/`CsObject` 等になるので、
/// `Value::Instance` を前提とする最適化に載せてはいけない。
///
/// ⚠ **未知のタグは false（保守的）**。新しい言語を足したときに黙って
/// 「Arrow のクラス扱い」になって壊れるより、最適化が効かない方が安全。
/// 現行のタグは `parser/imports/dispatch.rs` の `match lang` が唯一の一覧。
pub(super) fn is_arrow_source_lang(lang: &str) -> bool {
    crate::module_path::is_arrow_source_lang(lang)
}

/// `import[lang]` のモジュールで宣言した型を**モジュールの名前で修飾する**か（`zoo.Dog`・10-8）。
///
/// Arrow のソースに加えて `py`（CPython で実行する Python のモジュール・本体は型スタブ）も修飾する。
/// ⚠⚠ 以前は Arrow のソースだけだったので、`import[py] zoo as z` の `z.Dog` / `zoo.Dog` が
///   型の名前として通らなかった（`d is z.Dog` が `unknown type`・`let x: z.Dog` が `not a known type`）。
///   ついでに、別々のモジュールの同名クラス（素の名前で登録すると混ざる）も分かれる（pandas_import_plan.md 3-1）。
/// ⚠ [`is_arrow_source_lang`]（`Value::Instance` 前提の最適化に載せてよいか）とは**別の問い**。
///   `py` のクラスは修飾するが、外部言語のまま扱う（`foreign_depth`・`arrow_class_names` に載せない・
///   デコレータつきのクラスのメンバー検査を黙らせる）ので、VM の最適化とデコレータの扱いは変わらない。
/// ⚠ 実行時の `is` は修飾名を書いた綴り（`z.Dog`）で受け、名前空間からクラスを引いて CPython の `isinstance` で判定する
///   （`ops/typecheck.rs`）。
pub(super) fn names_types_by_module(lang: &str) -> bool {
    is_arrow_source_lang(lang) || lang == "py"
}

/// 最上位の文 `stmt` の中（関数・メソッド・ブロック・式の本体）で宣言した `enum`。別のモジュールの本体には降りない（そのモジュールを
/// 集めるときに見る）。⚠ 以前は `if` などの本体と関数の本体だけを見ていたので、`try:` や `block ->T:` の中の `enum` は、注釈に
/// 書くと「未知の型」だった（open_bugs.md #136）。
fn nested_enums(stmt: &Stmt, out: &mut Vec<(String, Vec<(String, Option<Expr>)>)>) {
    fn in_body(body: &[Stmt], out: &mut Vec<(String, Vec<(String, Option<Expr>)>)>) {
        for st in body {
            if let Stmt::EnumDef { name, variants, .. } = st {
                out.push((name.clone(), variants.clone()));
            }
            nested_enums(st, out);
        }
    }
    fn in_expr(e: &Expr, out: &mut Vec<(String, Vec<(String, Option<Expr>)>)>) {
        use crate::expr_walk::SubPart as P;
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            P::Plain(x) | P::Control(x) | P::MatchPattern(x) => in_expr(x, out),
            P::Body(b) => in_body(b, out),
            P::ForTarget(_) => {}
        });
    }
    use crate::stmt_walk::StmtPart as P;
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        P::Expr(e) | P::MatchPattern(e) => in_expr(e, out),
        P::Control(b) | P::GenBody(b) | P::TypeBody(b) | P::AsyncBody(b) | P::FnBody { body: b, .. } => in_body(b, out),
        P::ForTarget(_) | P::ExceptAlias(_) | P::TargetName(_) | P::ProtocolBody(_) | P::ModuleBody(_) => {}
    });
}

impl TypeRegistryBuilder {
    /// 組み込みクラス（例外クラス・`path`/`Index`/`Size`・`slice`）を登録した状態で生成する。
    pub(in crate::type_check) fn with_builtins() -> Self {
        Self {
            reg: builtin_registry(),
            seen_modules: HashSet::new(),
            seen_instances: HashSet::new(),
            foreign_depth: 0,
            fn_depth: 0,
            block_depth: 0,
            nested_enums: Vec::new(),
            foreign_lang: None,
            qualified_stubs: HashSet::new(),
            cur_scope: 0,
            module_prefix: None,
            collecting_builtins: false,
        }
    }

    /// 収集を終えてレジストリを凍結する。
    pub(in crate::type_check) fn build(mut self) -> TypeRegistry {
        for (name, variants) in std::mem::take(&mut self.nested_enums) {
            if !self.reg.known_class_names.contains(&name) {
                self.shadow_builtin_protocol(&name);
                register_enum(&mut self.reg, &name, &variants);
                self.reg.nested_enum_names.insert(name);
            }
        }
        self.reg.link_py_class_homes();
        self.reg
    }

    /// 組み込みの型の宣言（`builtins.ars` の `enum` / `class`・`type_check::builtins::type_decls`）を集める。
    ///
    /// ⚠ `class` は **Arrow のクラスではない**（`FileObject` の実行時の値は `Value::FileObject`）ので、
    ///   外部言語のスタブと同じく `foreign_depth` を上げて集める（`arrow_class_names` に載せない）。
    ///   載せると VM が `Value::Instance` と見なして型特化した命令を出し、実行時に落ちる。
    /// ⚠ 利用者のプログラムより**先に**集める（同じ名前の利用者の宣言が後から上書きする）。
    pub(in crate::type_check) fn collect_builtin_types(&mut self, decls: &[Stmt]) {
        self.foreign_depth += 1;
        self.collecting_builtins = true;
        self.collect(decls);
        self.collecting_builtins = false;
        self.foreign_depth -= 1;
    }

    /// 利用者の宣言が組み込みの protocol（`Sized` …・6-7）と同じ名前なら、組み込みのほうを外す（利用者の宣言が勝つ。
    /// 組み込みの enum / 関数と同じ）。⚠ 外さないと `trait Sized[T]` / `enum Sized` が protocol として読まれる。
    fn shadow_builtin_protocol(&mut self, name: &str) {
        if self.collecting_builtins || !self.reg.builtin_protocols.remove(name) {
            return;
        }
        self.reg.known_protocols.remove(name);
        self.reg.template_params.remove(name);
    }

    /// 文のスライスを先行スキャンして関数・クラス・trait のシグネチャ情報を収集する。
    pub(in crate::type_check) fn collect(&mut self, stmts: &[Stmt]) {
        for stmt in stmts {
            if self.fn_depth + self.block_depth == 0 {
                nested_enums(stmt, &mut self.nested_enums);
            }
            // テンプレートの具体化は、ほかの宣言と `import` を全部集めてから登録する（下のループ）
            if instance_decl_name(stmt).is_some() {
                continue;
            }
            match stmt {
                Stmt::FnDef { name, .. } => self.collect_callable(stmt, name),
                // ⚠⚠ **`gen` も関数と同じく登録する**（フェーズ10 10-7）。以前は登録が無く、
                //    `gen` の名前は `Unresolved` だったので、呼び出しの結果の型が分からず
                //    `for s in each(xs):` の `s` に型が付かなかった。`let z: str = s` のような
                //    エラーが静的にも実行時にも止まらなかった（実測）。引数も検査されていなかった。
                //    ⚠ 結果の型は**産出型ではなくジェネレータ**（`generator[T]` = `IteratorOf(T)`）。
                Stmt::GenDef { name, .. } => self.collect_callable(stmt, name),
                Stmt::ClassDef { name, bases, base_args, body, template_params, decorators, .. } => {
                    self.collect_class(name, bases, base_args, body, template_params, decorators);
                }
                // 関数・ブロックの中のものは `nested_enums` に集めてある
                Stmt::EnumDef { .. } if self.fn_depth + self.block_depth > 0 => {}
                Stmt::EnumDef { name, variants, .. } => {
                    self.shadow_builtin_protocol(name);
                    register_enum(&mut self.reg, name, variants);
                }
                Stmt::TraitDef { name, body, template_params, .. } => {
                    self.shadow_builtin_protocol(name);
                    // trait 自身の型変数も登録する。適合検査で `-> T` のような
                    // 「実体化前の要求」を具体型と突き合わせないために要る。
                    self.note_template_params(name, template_params);
                    self.collect_trait(name, body);
                }
                Stmt::ProtocolDef { name, template_params, body } => {
                    self.shadow_builtin_protocol(name);
                    if self.collecting_builtins {
                        self.reg.builtin_protocols.insert(name.clone());
                    }
                    // 総称の protocol の型変数（6-5）。適合の照合で要求の `T` を型引数へ置き換える。
                    self.note_template_params(name, template_params);
                    self.collect_protocol(name, body);
                }
                Stmt::Match { arms, .. } => {
                    for arm in arms {
                        self.collect_block(&arm.body);
                    }
                }
                Stmt::If {
                    branches,
                    else_body,
                    span: _,
                } => {
                    for (_, body) in branches {
                        self.collect_block(body);
                    }
                    if let Some(body) = else_body {
                        self.collect_block(body);
                    }
                }
                Stmt::While { body, .. } | Stmt::For { body, .. } | Stmt::Block(body) => {
                    self.collect_block(body);
                }
                Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. } => {
                    self.collect_import(stmt, lang, module, body);
                }
                _ => {}
            }
        }
        for stmt in stmts {
            if let Some(name) = instance_decl_name(stmt) {
                self.collect_instance(stmt, name);
            }
        }
        for stmt in stmts {
            if let Stmt::NewTypeDef { name, original, .. } = stmt {
                self.shadow_builtin_protocol(name);
                // 元の型の名前（`m.C`・`from m import C` した `C`）を、この文脈の表で宣言の名前（`m.C`）へ引き直す
                let prev = self.reg.scopes.enter_table(self.cur_scope);
                let original = self.reg.resolve(original).into_owned();
                self.reg.scopes.leave(prev);
                register_new_type(&mut self.reg, name, &original);
            }
        }
    }

    /// テンプレートの具体化（展開器が置いた `Box[Label]` / `first[Label]`）を、**中の名前を引き直した名前**
    /// （`Box[labels.Label]`）で登録する。
    ///
    /// ⚠⚠ 単相化で作ったクラスは**普通のクラスとして**登録し、テンプレートの具体化の型（`GenericInstance`）からそれを引けるように
    ///   する（タスク 2-8 段階 2）。型は読み直した表示形をキーにする（書き方の揺れを吸収）。
    /// ⚠⚠ 引くほうは名前を必ず引き直す（[`TypeRegistry::resolve`]）ので、書いたままの名前で登録すると引けない。以前はメインの
    ///   プログラムの具体化がそうで、取り込んだ型を渡した `Box[Label]` のメンバー・引数・結果の型が検査されずに通っていた
    ///   （open_bugs.md の #103）。モジュールの中の `import .. as l` の `Box[l.Label]` も同じ。
    /// ⚠ 引き直すには `import` の名前の表が要るので、ほかの文を全部集めてから呼ぶ（[`Self::collect`]）。
    fn collect_instance(&mut self, stmt: &Stmt, written: &str) {
        let prev = self.reg.scopes.enter_table(self.cur_scope);
        let name = self.reg.resolve(written).into_owned();
        let display = InferredType::from_ann(written).map(|t| self.reg.resolve(&t.to_string()).into_owned());
        self.reg.scopes.leave(prev);
        // 同じ型を 2 通りの名前で書いた具体化（`Box[l.Label]` と `Box[Label]`）は、本体が同じなので 1 つだけ登録する
        // （関数は 2 回登録すると、にせの多重定義になる）。同じ綴りのものは、本当の多重定義。
        let first = self.reg.instance_spelling.entry(name.clone()).or_insert_with(|| written.to_string());
        let duplicate = first != written;
        self.reg.instance_names.insert(written.to_string());
        self.reg.instance_names.insert(name.clone());
        if duplicate {
            return;
        }
        if let Stmt::ClassDef { bases, base_args, body, template_params, decorators, .. } = stmt {
            if let Some(display) = display {
                self.reg.instance_classes.insert(display, name.clone());
            }
            self.collect_class(&name, bases, base_args, body, template_params, decorators);
            // 本体を検査して付けた注釈は、書いたままの名前の型を持つ（[`Self::collect_class`] のモジュールのクラスと同じ）
            if self.foreign_depth == 0 {
                self.reg.arrow_class_names.insert(written.to_string());
            }
        } else {
            self.collect_callable(stmt, &name);
        }
    }

    /// `fn` / `gen` の宣言 `stmt` を `name` で登録する。
    fn collect_callable(&mut self, stmt: &Stmt, name: &str) {
        let (params, result, body, template_params, decorated) = match stmt {
            Stmt::FnDef { params, return_type, body, template_params, decorators, .. } => {
                (params, return_type, body, template_params, !decorators.is_empty())
            }
            Stmt::GenDef { params, yield_type, body, template_params, .. } => (params, yield_type, body, template_params, false),
            _ => unreachable!("collect_callable takes a `fn` or a `gen`"),
        };
        let mut ret = result.as_deref().and_then(InferredType::from_ann).map(|t| self.reg.resolve_protocol_ann(t));
        if matches!(stmt, Stmt::GenDef { .. }) {
            ret = ret.map(|t| InferredType::IteratorOf(Box::new(t)));
        }
        let sig = FnSig { decorated, ..self.sig_of(params, ret) };
        self.register_fn(name, sig, template_params, body);
    }

    /// `if` などのブロックの本体を集める（[`Self::block_depth`]）。
    fn collect_block(&mut self, body: &[Stmt]) {
        self.block_depth += 1;
        self.collect(body);
        self.block_depth -= 1;
    }

    /// 関数（`fn` / `gen` / メソッド）の本体を集める（中の `fn` / `gen` は入れ子の関数・[`Self::fn_depth`]）。
    /// ⚠ Python の関数の本体の中に入れ子で持つ `@overload` の各形は関数ではない。集めると numpy の関数の形が素の名前の
    /// 多重定義として表に入る（pandas_import_plan.md の 6-1）。
    fn collect_fn_body(&mut self, body: &[Stmt]) {
        if body.first().is_some_and(py_stub_extract::is_py_overload_variant) {
            return;
        }
        self.fn_depth += 1;
        self.collect(body);
        self.fn_depth -= 1;
    }

    /// モジュールの本体（修飾名に書き換えたコピー）を、そのモジュールの文脈で集める（10-8）。
    pub(super) fn collect_in_module(&mut self, modpath: &str, idx: usize, body: &[Stmt]) {
        let prev_scope = std::mem::replace(&mut self.cur_scope, idx);
        let prev_prefix = self.module_prefix.replace(modpath.to_string());
        self.collect(body);
        self.cur_scope = prev_scope;
        self.module_prefix = prev_prefix;
    }

    /// メインのプログラムの最上位の `fn` / `gen` なら名前を控える（`TypeRegistry::main_fn_names`・open_bugs.md #10）。
    /// ⚠ モジュール（修飾名で載る）・外部言語のスタブは控えない。
    fn note_main_fn(&mut self, name: &str) {
        if self.cur_scope == 0
            && self.module_prefix.is_none()
            && self.foreign_depth == 0
            && self.fn_depth == 0
            && !self.collecting_builtins
        {
            self.reg.main_fn_names.insert(name.to_string());
        }
    }

    /// 最上位（と入れ子）の `fn` / `gen` の仮引数からシグネチャを作る。`ret` は**呼び出しの結果の型**
    /// （`gen` なら `generator[T]`）。
    fn sig_of(&self, params: &[Param], ret: Option<InferredType>) -> FnSig {
        sig_from(params, ret, &|t| self.reg.resolve_protocol_ann(t), self.arrow_source())
    }

    /// 今集めている宣言が Arrow のソースか（外部言語のスタブでも `builtins.ars` でもない）。Arrow の関数・メソッドの可変長は
    /// `... = a, b` でしか受けない（[`FnSig::variadic_keyword_only`]）。
    fn arrow_source(&self) -> bool {
        self.foreign_lang.is_none() && !self.collecting_builtins
    }

    /// 総称の宣言なら、型変数の名前を並びのまま控える。
    fn note_template_params(&mut self, name: &str, template_params: &[TemplateParam]) {
        if !template_params.is_empty() {
            let names = template_params.iter().map(|p| p.name.clone()).collect();
            self.reg.template_params.insert(name.to_string(), names);
        }
    }

    /// 最上位の `fn` / `gen` をシグネチャの表に登録し、本体の中の宣言を集める。
    fn register_fn(&mut self, name: &str, sig: FnSig, template_params: &[TemplateParam], body: &[Stmt]) {
        // 関数・ブロックの中のテンプレートは、検査するときにそのスコープへ宣言する（`CheckState::declare_local_template`・open_bugs.md #36）
        let local_template = !template_params.is_empty() && self.fn_depth + self.block_depth > 0;
        if self.fn_depth == 0 && !local_template {
            self.note_main_fn(name);
            self.reg.fn_sigs.entry(name.to_string()).or_default().push(sig);
            // 実体化呼び出しの引数検査に要る（型変数名と並び）。
            self.note_template_params(name, template_params);
        }
        self.collect_fn_body(body);
    }

    /// クラスの宣言を登録し、メソッドの本体の中の宣言を集める。
    fn collect_class(
        &mut self,
        name: &str,
        bases: &[String],
        base_args: &[Vec<String>],
        body: &[Stmt],
        template_params: &[TemplateParam],
        decorators: &[Expr],
    ) {
        self.shadow_builtin_protocol(name);
        // ⚠ 未展開の `@装飾子` が残っていたら、このクラスのメンバーは未確定。
        //   ⇒ メンバー存在検査を黙らせる（タスク 2-4）。
        // ⚠ 外部言語（Python）のクラスにデコレータが付いていても同じ（フェーズ10 10-16）。
        //   デコレータは実行時にクラスを差し替えられる（`class Wrapped(cls)` を返してメンバーを足す）。
        // ⚠ 型スタブのフラグ（家・6-12）はデコレータとして数えない
        let decorated = decorators.iter().any(|d| !py_stub_extract::is_py_marker_decorator(d));
        // 本体の配置メタ関数の呼び出し（`Stmt::Expr`・open_bugs.md #29）が残っていても同じ
        if body.iter().any(|s| matches!(s, Stmt::MetaDecorated { .. } | Stmt::Expr(_, ..)))
            || (self.foreign_depth > 0 && decorated)
        {
            self.reg
                .classes_with_unexpanded_decorators
                .insert(name.to_string());
        }
        self.reg.known_class_names.insert(name.to_string());
        // CPython で実行するモジュールのクラス（インスタンスは `Value::PyObject`・D-3）
        if self.foreign_lang.as_deref() == Some("py") {
            self.reg.cpython_class_names.insert(name.to_string());
            // 家（よそから写したクラスはフラグの家・そのモジュールのクラスは自分の名前・6-12）
            let home = py_stub_extract::py_home_of(decorators).unwrap_or(name);
            self.reg.py_class_home.insert(name.to_string(), home.to_string());
        }
        // 外部言語スタブ由来でなければ「Arrow のクラス」（#27-a）。
        if self.foreign_depth == 0 {
            self.reg.arrow_class_names.insert(name.to_string());
            // ⚠ モジュールのクラスは素の名前も載せる（10-8）。モジュールの本体を検査して付けた
            //   注釈は素の名前（`Tag`）の型を持つことがあり、VM はこの集合で「Arrow のインスタンスか」を
            //   見る。以前（素の名前で登録していた頃）と同じ判断になる。
            if let Some(bare) = self
                .module_prefix
                .as_deref()
                .and_then(|p| name.strip_prefix(p))
                .and_then(|r| r.strip_prefix('.'))
            {
                self.reg.arrow_class_names.insert(bare.to_string());
            }
        }
        // 別のモジュールの trait（`__mod__.m.tm.Named`・open_bugs.md #38）は修飾名で持つ
        let bases: Vec<String> = bases.iter().map(|b| strip_absolute(b).into_owned()).collect();
        self.reg.class_bases.insert(name.to_string(), bases.clone());
        // ⚠ `bases` と `base_args` は**同じ順序**（`ast.rs` の不変条件）。
        //   zip なので長さがずれても壊れず、足りない分が落ちるだけ。
        self.reg.class_base_args.insert(
            name.to_string(),
            bases
                .iter()
                .cloned()
                .zip(base_args.iter().cloned())
                .collect(),
        );
        self.note_template_params(name, template_params);
        self.collect_class_methods(name, body);
        self.collect_class_members(name, body);
        // Only recurse into method bodies for nested closures;
        // class methods themselves must NOT be added to fn_sigs.
        for s in body.iter() {
            match s {
                Stmt::FnDef { body: method_body, .. } => self.collect_fn_body(method_body),
                // `gen` メソッドの中の入れ子の関数・`gen` も同じ（10-7）。
                Stmt::GenDef { body: method_body, .. } => self.collect_fn_body(method_body),
                _ => {}
            }
        }
    }

    /// クラスの本体のメソッドのシグネチャを `class_method_sigs` に登録する。
    fn collect_class_methods(&mut self, name: &str, body: &[Stmt]) {
        let cls_methods = class_methods(body, self.arrow_source());
        self.reg.class_method_sigs.insert(name.to_string(), cls_methods);
        self.note_template_methods(name, body);
        // 今の Arrow から呼べない外部言語のメソッド（C# / Rust のスタブのフラグ・2-1・2-5）
        let what = crate::type_check::ffi_kind(self.foreign_lang.as_deref().unwrap_or(""), true);
        let unsupported: HashMap<String, (&'static str, String)> = body
            .iter()
            .filter_map(|s| match s {
                Stmt::FnDef { name: mname, .. } => {
                    crate::type_check::ffi_unsupported_reason(s).map(|r| (mname.clone(), (what, r)))
                }
                _ => None,
            })
            .collect();
        if !unsupported.is_empty() {
            self.reg.class_method_ffi_unsupported.insert(name.to_string(), unsupported);
        }
    }

    /// クラス・trait・protocol `name` の本体のテンプレートのメソッドを控える（open_bugs.md #36）。
    fn note_template_methods(&mut self, name: &str, body: &[Stmt]) {
        if self.foreign_depth > 0 {
            return;
        }
        let mut found = HashMap::new();
        for s in body {
            match s {
                Stmt::FnDef { name: m, template_params, .. } | Stmt::GenDef { name: m, template_params, .. } => {
                    if crate::nested_templates::template_fn_name(s).is_some() {
                        found.insert(m.clone(), template_params.clone());
                    } else if m.ends_with(']') {
                        // 具体化のエラーを、宣言のエラーとまとめる（`TypeChecker::dedup_instance_errors`）
                        self.reg.instance_names.insert(m.clone());
                    }
                }
                _ => {}
            }
        }
        if !found.is_empty() {
            self.reg.template_methods.insert(name.to_string(), found);
        }
    }

    /// クラスの本体のフィールド・アクセス指定・`static` のメソッドを登録する。
    fn collect_class_members(&mut self, name: &str, body: &[Stmt]) {
        let members = class_members(body);
        self.reg.class_fields.insert(name.to_string(), members.fields);
        self.reg.class_field_details.insert(name.to_string(), members.field_details);
        self.reg.class_member_access.insert(name.to_string(), members.access);
        if !members.class_method_names.is_empty() {
            self.reg.class_class_methods.insert(name.to_string(), members.class_method_names);
        }
        if !members.static_methods.is_empty() {
            self.reg
                .class_static_methods
                .insert(name.to_string(), members.static_methods);
        }
    }

    /// trait の本体のメソッドのシグネチャ・フィールドを登録し、メソッドの本体の中の宣言を集める。
    fn collect_trait(&mut self, name: &str, body: &[Stmt]) {
        let members = trait_members(body, self.arrow_source());
        for s in body {
            if let Stmt::FnDef { body: method_body, .. } = s {
                self.collect_fn_body(method_body);
            }
        }
        self.reg.trait_method_sigs.insert(name.to_string(), members.methods);
        self.note_template_methods(name, body);
        self.reg.trait_field_details.insert(name.to_string(), members.fields);
        let written = class_members(body);
        self.reg.trait_field_access.insert(name.to_string(), written.access);
        self.reg.class_class_methods.insert(name.to_string(), written.class_method_names);
        self.reg.class_static_methods.insert(name.to_string(), written.static_methods);
        let without_body = body.iter().filter_map(|s| match s {
            Stmt::FnDef { name, is_abstract: true, .. } => Some(name.clone()),
            _ => None,
        });
        self.reg.trait_abstract_methods.insert(name.to_string(), without_body.collect());
    }

    /// protocol の本体の要求を `known_protocols` に登録する。
    fn collect_protocol(&mut self, name: &str, body: &[Stmt]) {
        self.reg.known_protocols.insert(name.to_string(), protocol_info(body, self.collecting_builtins));
        self.note_template_methods(name, body);
    }
}
