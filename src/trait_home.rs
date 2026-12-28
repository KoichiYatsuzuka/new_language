// trait_home.rs — 別のモジュールの trait を継ぐクラスのための、trait の宣言の書き直し（open_bugs.md #38・2026-12-26 の利用者の決定）。
//
// trait の本体を持つメソッド（既定の実装）は、継ぐクラスの本体へ写す（`parser::classes::finalize`）。写しはクラスのモジュールの中で動くので、
// そのままでは trait のモジュールの名前（`helper`・`Tag`）を引けないか、同じ名前の別のものを引く。そこで、写す前の宣言を、trait のモジュールを
// 指す隠れた別名（[`home_alias`]）を通して書き直し、クラスの前にその別名の `import` 文を置く（[`TraitHome::import_stmt`]）:
//
//   # m/tm.ar                                 # main.ar: class D(tm.Named) に入る写し
//   trait Named:                              fn show(let self) -> str:
//       fn show(let self) -> str:                 return __home__0__m__dot__tm.helper(self.name)
//           return helper(self.name)
//
// 基底の名前は、どのモジュールから書いても同じ trait を指す綴り（`__mod__.m.tm.Named`・`module_path::absolute_type`）にする。実行時のキー
// `Trait::name` は、どのモジュールから見ても trait の素の名前で作る（[`bare_name`]）。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{Expr, ImportBind, ImportOrigin, Param, Stmt};
use crate::decl_names::{each_declared_name, fn_group_len, DeclOrigin};
use crate::module_path::{absolute_type, home_alias, is_arrow_source_lang, type_module_name, ABSOLUTE_PREFIX};
use crate::trait_info::TraitInfo;

/// trait の名前（`Named`・`__mod__.m.tm.Named`・型レジストリの `m.tm.Named`）の、`Trait::name` のキーに使う素の名前。
pub(crate) fn bare_name(trait_name: &str) -> &str {
    trait_name.rsplit('.').next().unwrap_or(trait_name)
}

/// クラスが継ぐ trait のメンバーのキー（`Named::label`）。
pub(crate) fn member_key(trait_name: &str, member: &str) -> String {
    format!("{}::{member}", bare_name(trait_name))
}

/// モジュールが宣言した trait 1 つと、そのモジュール。
pub(crate) struct TraitHome {
    pub(crate) lang: String,
    pub(crate) module: Vec<String>,
    /// 宣言の名前
    pub(crate) name: String,
    /// モジュールの本体（同じモジュールの trait で共有する）
    pub(crate) body: Rc<Vec<Stmt>>,
}

/// 書き直した trait の宣言。
pub(crate) struct HomeTrait {
    pub(crate) info: TraitInfo,
    /// 写しが、組み込みの名前として使う名前（クラスのモジュールが同じ名前を宣言していたら、別のものを指してしまう）
    pub(crate) outer_names: Vec<String>,
    /// 写しが、trait のモジュールの名前を使うか（使うなら [`TraitHome::import_stmt`] を置く）
    pub(crate) uses_home: bool,
}

impl TraitHome {
    pub(crate) fn new(lang: &str, module: &[String], name: &str, body: &Rc<Vec<Stmt>>) -> Self {
        Self { lang: lang.to_string(), module: module.to_vec(), name: name.to_string(), body: Rc::clone(body) }
    }

    /// どのモジュールから書いても、この trait を指す綴り。
    pub(crate) fn absolute(&self) -> String {
        absolute_type(&type_module_name(&self.module), &self.name)
    }

    /// モジュール `from` に置く、隠れた別名。
    fn alias(&self, from: &str) -> String {
        home_alias(from, &type_module_name(&self.module))
    }

    /// モジュール `from` に置く、隠れた別名でモジュールを取り込む文。モジュールは trait を取り込んだときに読み込んであるので、本体は走り直さない。
    pub(crate) fn import_stmt(&self, from: &str) -> Stmt {
        let name = self.alias(from);
        Stmt::Import {
            lang: self.lang.clone(),
            module: self.module.clone(),
            source_module: None,
            alias: Some(name.clone()),
            body: self.body.to_vec(),
            origin: ImportOrigin::default(),
            bind: Some(ImportBind { name, module: self.module.clone() }),
        }
    }

    /// モジュール `from` の、継ぐクラスの仕上げが使う、書き直した宣言。
    fn rewritten(&self, from: &str) -> Result<HomeTrait, String> {
        let (params, body, dep) = self
            .body
            .iter()
            .find_map(|st| match st {
                Stmt::TraitDef { name, template_params, body, dep, .. } if *name == self.name => Some((template_params, body, dep)),
                _ => None,
            })
            .expect("the home module declares the trait");
        let names = HomeNames::of(self.alias(from), &type_module_name(&self.module), &self.body);
        let mut info = crate::trait_info::trait_info_from_body(params, body, crate::trait_info::body_has_expansions(body));
        let mut uses_home = false;
        let mut outer = HashSet::new();
        let values = dep.iter().flat_map(|d| d.values.iter()).map(|v| v.name.as_str());
        let own: HashSet<&str> = params.iter().map(|p| p.name.as_str()).chain(values).collect();
        for (_, _, ty, _) in &mut info.fields {
            let map = names.type_map(&own, &HashSet::new());
            let new = crate::template_subst::subst_type(ty, &map);
            uses_home |= new != *ty;
            *ty = new;
        }
        for m in &mut info.default_methods {
            let (new, used) = names.rewrite_method(m, &own, &mut outer).map_err(|e| {
                format!("StaticTypeError: cannot inherit the methods of trait `{}` outside its module: {e}", crate::module_path::shown_type(&self.absolute()))
            })?;
            uses_home |= used;
            *m = new;
        }
        let mut outer_names: Vec<String> = outer.into_iter().collect();
        outer_names.sort();
        Ok(HomeTrait { info, outer_names, uses_home })
    }
}

/// trait（か、メタ情報を読む宣言・`meta_home.rs`）のモジュールの最上位の名前と、書き直した綴り。
pub(crate) struct HomeNames {
    alias: String,
    module: String,
    /// 型の綴りに書ける名前（クラス・trait・`import` した名前など）→ 別名を通した綴り
    types: HashMap<String, String>,
    /// 変数・関数（型の綴りの中では、値テンプレートの式 `<|N|>` にだけ書ける）
    values: HashSet<String>,
    traits: HashSet<String>,
}

/// 宣言の中の名前の読み方（[`HomeNames::marks`]）。
pub(crate) struct Marks {
    /// 式の中の名前の位置（行・桁）→ モジュールの名前か（偽なら、局所の変数・型パラメータ・組み込み）
    pub(crate) read: HashMap<(usize, usize), bool>,
    /// 宣言のどこかで束縛する名前
    pub(crate) bound: HashSet<String>,
    /// 組み込みとして使う名前
    pub(crate) outer: HashSet<String>,
}

impl HomeNames {
    pub(crate) fn of(alias: String, module: &str, body: &[Stmt]) -> Self {
        let mut types = HashMap::new();
        let mut values = HashSet::new();
        let mut traits = HashSet::new();
        for st in body {
            each_declared_name(st, &mut |n, origin, _| {
                use DeclOrigin::*;
                match origin {
                    Trait => {
                        traits.insert(n.to_string());
                        types.insert(n.to_string(), format!("{alias}.{n}"));
                    }
                    Class | Protocol | Enum | NewType | Import | FromImport => {
                        types.insert(n.to_string(), format!("{alias}.{n}"));
                    }
                    Let | Mut | Static | TupleLet | TupleMut | Fn | Gen => {
                        values.insert(n.to_string());
                    }
                }
            });
        }
        // 外部言語のスタブの型は、素の名前でも書ける（`cp.Person` を `Person` と書く）
        for st in body {
            let Stmt::Import { lang, bind: Some(b), body: stub, .. } = st else { continue };
            if is_arrow_source_lang(lang) || lang == "py" {
                continue;
            }
            for d in stub {
                each_declared_name(d, &mut |n, origin, _| {
                    if matches!(origin, DeclOrigin::Class | DeclOrigin::Enum) && !values.contains(n) {
                        types.entry(n.to_string()).or_insert_with(|| format!("{alias}.{}.{n}", b.name));
                    }
                });
            }
        }
        Self { alias, module: module.to_string(), types, values, traits }
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.types.contains_key(name) || self.values.contains(name)
    }

    /// モジュールの名前 `name` の、別名を通した綴り。
    pub(crate) fn through(&self, name: &str) -> Option<String> {
        self.types.get(name).cloned().or_else(|| self.values.contains(name).then(|| format!("{}.{name}", self.alias)))
    }

    pub(crate) fn is_type(&self, name: &str) -> bool {
        self.types.contains_key(name)
    }

    pub(crate) fn is_trait(&self, name: &str) -> bool {
        self.traits.contains(name)
    }

    /// 型の綴りの置き換えの表。`own` は型パラメータ（型の名前を隠す）、`bound` はメソッドが束縛する名前（値の名前を隠す）。
    fn type_map(&self, own: &HashSet<&str>, bound: &HashSet<String>) -> HashMap<String, String> {
        let mut map = self.types.clone();
        map.extend(self.values.iter().filter(|n| !bound.contains(*n)).map(|n| (n.clone(), format!("{}.{n}", self.alias))));
        map.retain(|n, _| !own.contains(n.as_str()));
        map
    }

    /// 本体を持つメソッド `m` を書き直す。戻り値は、書き直した宣言と、モジュールの名前を使ったか。
    fn rewrite_method(&self, m: &Stmt, own: &HashSet<&str>, outer: &mut HashSet<String>) -> Result<(Stmt, bool), String> {
        let mut copy = m.clone();
        let mut own = own.clone();
        if let Stmt::FnDef { template_params, .. } | Stmt::GenDef { template_params, .. } = m {
            own.extend(template_params.iter().map(|p| p.name.as_str()));
        }
        let mut walk = Walk::new(self, &own, outer);
        crate::ast_rewrite::in_stmt(&mut walk, &mut copy);
        let Walk { bound, used, error, .. } = walk;
        if let Some(e) = error {
            return Err(e);
        }
        let copy = crate::template_subst::subst_stmt(&copy, &self.type_map(&own, &bound));
        let used = used || crate::template_subst::annotations_of(&copy).iter().any(|a| a.contains(self.alias.as_str()));
        Ok((copy, used))
    }

    /// 式 `e` を書き直す。`own`: 局所の名前（型パラメータ・値テンプレート・仮引数）。戻り値の 2 つ目は、組み込みとして使う名前。
    pub(crate) fn rewrite_expr(&self, e: &Expr, own: &HashSet<&str>) -> Result<(Expr, HashSet<String>), String> {
        let mut outer = HashSet::new();
        let mut copy = e.clone();
        let mut walk = Walk::new(self, own, &mut outer);
        crate::ast_rewrite::in_expr(&mut walk, &mut copy);
        let bound = walk.bound;
        if let Some(e) = walk.error {
            return Err(e);
        }
        Ok((crate::template_subst::subst_expr(&copy, &self.type_map(own, &bound)), outer))
    }

    /// ソースのファイル `file` に書いた宣言 `decl` の中の名前が、それぞれ何を指すか（ソースの字句のまま書き直すとき・`meta_home.rs`）。
    pub(crate) fn marks(&self, decl: &Stmt, own: &HashSet<&str>, file: &str) -> Result<Marks, String> {
        let mut outer = HashSet::new();
        let mut walk = Walk::new(self, own, &mut outer);
        let mut copy = decl.clone();
        match &mut copy {
            // メンバーは、互いの本体から素の名前では見えない
            Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } => body.iter_mut().for_each(|m| crate::ast_rewrite::in_stmt(&mut walk, m)),
            _ => crate::ast_rewrite::in_stmt(&mut walk, &mut copy),
        }
        let Walk { read, bound, error, .. } = walk;
        // クラスの本体には、別のファイルの trait から写したメソッドもある
        let read = read.into_iter().filter(|((at, ..), _)| **at == *file).map(|((_, line, col), through)| ((line, col), through)).collect();
        error.map_or(Ok(Marks { read, bound, outer }), Err)
    }
}

/// メソッドの中の、変数・関数・クラスの名前（型の綴りのほか）を書き直す。
struct Walk<'a> {
    names: &'a HomeNames,
    /// 型パラメータと値テンプレートの名前
    own: &'a HashSet<&'a str>,
    /// 見えている局所の名前（ブロックごと）
    scopes: Vec<HashSet<String>>,
    /// メソッドのどこかで束縛する名前
    bound: HashSet<String>,
    used: bool,
    /// 読んだ名前の位置（[`Marks::read`]）
    read: HashMap<(std::sync::Arc<str>, usize, usize), bool>,
    outer: &'a mut HashSet<String>,
    error: Option<String>,
}

impl<'a> Walk<'a> {
    fn new(names: &'a HomeNames, own: &'a HashSet<&'a str>, outer: &'a mut HashSet<String>) -> Self {
        Walk { names, own, scopes: Vec::new(), bound: HashSet::new(), used: false, read: HashMap::new(), outer, error: None }
    }

    fn declare(&mut self, name: &str) {
        self.bound.insert(name.to_string());
        if let Some(s) = self.scopes.last_mut() {
            s.insert(name.to_string());
        }
    }

    /// `name` がモジュールの名前なら、別名を通して読む式。
    fn through_home(&mut self, name: &str, span: &crate::token::Span, node_id: u32) -> Option<Expr> {
        self.read.insert((std::sync::Arc::clone(&span.file), span.line, span.col), false);
        if self.own.contains(name) || self.scopes.iter().any(|s| s.contains(name)) {
            return None;
        }
        if !self.names.has(name) {
            self.outer.insert(name.to_string());
            return None;
        }
        self.used = true;
        self.read.insert((std::sync::Arc::clone(&span.file), span.line, span.col), true);
        let alias = Expr::Ident {
            name: self.names.alias.clone(),
            node_id: 0,
            konst: Default::default(),
            res: Default::default(),
            span: span.clone(),
        };
        Some(Expr::Attr {
            object: Box::new(alias),
            attr: name.to_string(),
            span: span.clone(),
            attr_span: span.clone(),
            cache: Default::default(),
            node_id,
        })
    }

    /// モジュールの変数を、別名を通しては書けない文。
    fn reject(&mut self, name: &str, what: &str) {
        if self.through_home(name, &crate::token::Span::unknown(), 0).is_some() {
            self.error.get_or_insert_with(|| format!("{what} the variable `{name}` of the trait's module; move it into a function of that module"));
        }
    }
}

impl crate::ast_rewrite::Rewriter for Walk<'_> {
    fn block_in(&mut self) {
        self.scopes.push(HashSet::new());
    }

    fn block_out(&mut self) {
        self.scopes.pop();
    }

    fn bind(&mut self, name: &mut String) {
        self.declare(name);
    }

    fn before_stmt(&mut self, rest: &[Stmt]) {
        // 続けて定義した組のメンバーは、互いの本体から見える
        for s in &rest[..fn_group_len(rest).max(1)] {
            if let Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } = s {
                self.declare(name);
            }
        }
    }

    fn enter_fn(&mut self, params: &mut [Param], _body: &[Stmt]) {
        self.block_in();
        for p in params {
            self.declare(&p.name);
        }
    }

    fn leave_fn(&mut self) {
        self.block_out();
    }

    fn stmt(&mut self, s: &mut Stmt) {
        if let Stmt::FnDef { params, dep: Some(dep), .. } = s {
            if let Some(cond) = &mut dep.cond {
                self.block_in();
                params.iter().for_each(|p| self.declare(&p.name));
                dep.values.iter().for_each(|v| self.declare(&v.name));
                crate::ast_rewrite::in_expr(self, cond);
                self.block_out();
            }
        }
        if let Stmt::FnDef { template_params, .. } | Stmt::GenDef { template_params, .. } = s {
            for c in template_params.iter_mut().flat_map(|p| &mut p.constraints) {
                let first = c.split('.').next().unwrap_or(c);
                if let Some(home) = self.names.types.get(first) {
                    *c = format!("{home}{}", &c[first.len()..]);
                    self.used = true;
                }
            }
        }
        let new = match s {
            Stmt::Assign { name, value, span, .. } => self
                .through_home(name, span, 0)
                .map(|target| Stmt::AttrAssign { target, value: value.clone(), span: span.clone() }),
            Stmt::CompoundAssign { name, op, value, span, .. } => self
                .through_home(name, span, 0)
                .map(|target| Stmt::AttrCompoundAssign { target, op: op.clone(), value: value.clone(), span: span.clone() }),
            Stmt::Freeze(name, _) => {
                self.reject(name, "`freeze` cannot freeze");
                None
            }
            Stmt::AsyncAssign { target, .. } => {
                self.reject(target, "a task cannot be submitted to");
                None
            }
            _ => None,
        };
        if let Some(new) = new {
            *s = new;
            return;
        }
        let mut found = Vec::new();
        each_declared_name(s, &mut |n, _, _| found.push(n.to_string()));
        found.iter().for_each(|n| self.declare(n));
    }

    fn expr(&mut self, e: &mut Expr) {
        match e {
            Expr::Ident { name, span, node_id, .. } => {
                if let Some(new) = self.through_home(name, span, *node_id) {
                    *e = new;
                }
            }
            Expr::TraitAccess { trait_name, .. } if self.names.traits.contains(trait_name) => {
                *trait_name = absolute_type(&self.names.module, trait_name);
            }
            _ => {}
        }
    }
}

/// クラスの仕上げで入れた写しが、組み込みの名前として使う名前。
pub(crate) struct OuterNames {
    pub(crate) class: String,
    /// 継いだ trait（`__mod__.m.tm.Named`）
    pub(crate) base: String,
    pub(crate) names: Vec<String>,
}

/// クラスのモジュール `stmts` の最上位が、写しの使う組み込みの名前を宣言し直していればエラー（写しが、trait のモジュールで指していたものと
/// 別のものを指す）。
pub(crate) fn check_outer_names(uses: &[OuterNames], stmts: &[Stmt]) -> Result<(), String> {
    if uses.is_empty() {
        return Ok(());
    }
    let mut declared = HashSet::new();
    for st in stmts {
        each_declared_name(st, &mut |n, _, _| {
            declared.insert(n.to_string());
        });
    }
    for u in uses {
        if let Some(n) = u.names.iter().find(|n| declared.contains(*n)) {
            return Err(format!(
                "StaticTypeError: class `{}` inherits methods of trait `{}` that use the built-in `{n}`, which this file declares \
                 with another meaning; rename the declaration",
                u.class,
                crate::module_path::shown_type(&u.base)
            ));
        }
    }
    Ok(())
}

/// 基底の綴りが、別のモジュールの trait（[`TraitHome::absolute`]）か。
pub(crate) fn is_foreign(base: &str) -> bool {
    base.starts_with(ABSOLUTE_PREFIX)
}

/// クラスの本体 `body` のうち、別のモジュールの trait から写したメソッドの元の宣言。`Trait::m` の写しは必ずある（クラスが `m` を上書きしても）ので、
/// それで見分ける。
pub(crate) fn copies(bases: &[String], body: &[Stmt]) -> Vec<crate::ast::SrcRange> {
    let homes: HashSet<&str> = bases.iter().filter(|b| is_foreign(b)).map(|b| bare_name(b)).collect();
    if homes.is_empty() {
        return Vec::new();
    }
    let copied = body.iter().filter_map(|m| match m {
        Stmt::FnDef { name, src, .. } | Stmt::GenDef { name, src, .. } => src.clone().filter(|_| name.split_once("::").is_some_and(|(t, _)| homes.contains(t))),
        _ => None,
    });
    copied.collect()
}

/// パーサと展開器が覚える、`import` した trait。
#[derive(Default)]
pub(crate) struct ImportedTraits {
    /// 自分のモジュールの名前（入口のファイルは空文字列）
    module: String,
    /// このファイルでの綴り（`Named`・`tm.Named`・別名）→ 宣言したモジュール
    by_spelling: HashMap<String, Rc<TraitHome>>,
    /// 継いだ trait（[`TraitHome::absolute`]）→ （モジュール・写しが使う組み込みの名前・モジュールの名前を使うか）
    used: HashMap<String, (Rc<TraitHome>, Vec<String>, bool)>,
    /// `import` 文を置いた別名
    placed: HashSet<String>,
    /// クラスを書いた位置（トークンの番号）と、写しが使う組み込みの名前
    outer: Vec<(usize, OuterNames)>,
    /// 継ぐクラスの仕上げを展開の後へ回す trait（[`TraitHome::absolute`]・`TraitInfo::deferred`）。展開器の全部の枠で共有する
    deferred: Rc<RefCell<HashSet<String>>>,
}

impl ImportedTraits {
    /// モジュール `module` のもの。
    pub(crate) fn of_module(module: &str) -> Self {
        Self { module: module.to_string(), ..Self::default() }
    }

    /// 展開器の、別のモジュール `module` の枠のもの。
    pub(crate) fn other_frame(&self, module: &str) -> Self {
        Self { deferred: Rc::clone(&self.deferred), ..Self::of_module(module) }
    }

    /// 展開器が置いたコードのパーサへ渡すもの。
    pub(crate) fn for_placed_code(&self) -> Self {
        Self { by_spelling: self.by_spelling.clone(), ..self.other_frame(&self.module) }
    }

    /// 展開で増えるメンバーを持つ trait を、展開器が控える。
    pub(crate) fn note_deferred(&self, absolute: String) {
        self.deferred.borrow_mut().insert(absolute);
    }

    /// 展開器が仕上げるクラスの基底 `bases` のうち、別のモジュールの trait の宣言を、展開した後のものにして `known` に入れる。
    pub(crate) fn refresh(&mut self, bases: &[String], known: &mut HashMap<String, TraitInfo>) -> Result<(), String> {
        for base in bases.iter().filter(|b| is_foreign(b)) {
            if let Some(spelled) = self.by_spelling.iter().find(|(_, h)| h.absolute() == *base).map(|(s, _)| s.clone()) {
                self.inherit(&spelled, known)?;
            }
        }
        Ok(())
    }

    pub(crate) fn note(&mut self, spelled: String, home: Rc<TraitHome>) {
        self.by_spelling.insert(spelled, home);
    }

    /// このファイルが `name` を宣言した（`import` した同じ名前の trait を隠す）。
    pub(crate) fn hide(&mut self, name: &str) {
        self.by_spelling.remove(name);
    }

    /// 綴り `spelled` が `import` した trait なら、どのモジュールから書いても同じ綴り。
    pub(crate) fn absolute(&self, spelled: &str) -> Option<String> {
        self.by_spelling.get(spelled).map(|h| h.absolute())
    }

    /// 綴り `spelled` の trait を継げるように、宣言を `known` に入れる。`import` した trait でなければ `None`。
    pub(crate) fn inherit(&mut self, spelled: &str, known: &mut HashMap<String, TraitInfo>) -> Result<Option<String>, String> {
        let Some(home) = self.by_spelling.get(spelled) else { return Ok(None) };
        let absolute = home.absolute();
        if !self.used.contains_key(&absolute) {
            let HomeTrait { mut info, outer_names, uses_home } = home.rewritten(&self.module)?;
            info.deferred |= self.deferred.borrow().contains(&absolute) || known.get(&absolute).is_some_and(|t| t.deferred);
            known.insert(absolute.clone(), info);
            self.used.insert(absolute.clone(), (Rc::clone(home), outer_names, uses_home));
        }
        Ok(Some(absolute))
    }

    /// 仕上げたクラス `class`（`at` 番目のトークンから）の基底 `bases` のうち、写しがモジュールの名前を使うものの `import` 文。
    pub(crate) fn finished(&mut self, class: &str, at: usize, bases: &[String]) -> Vec<Stmt> {
        let mut out = Vec::new();
        for base in bases {
            let Some((home, names, uses_home)) = self.used.get(base) else { continue };
            self.outer.push((at, OuterNames { class: class.to_string(), base: base.clone(), names: names.clone() }));
            if *uses_home && self.placed.insert(home.alias(&self.module)) {
                out.push(home.import_stmt(&self.module));
            }
        }
        out
    }

    /// [`check_outer_names`]。エラーには、クラスを書いた位置を付ける。
    pub(crate) fn check(&self, stmts: &[Stmt]) -> Result<(), (usize, String)> {
        self.outer.iter().try_for_each(|(at, u)| check_outer_names(std::slice::from_ref(u), stmts).map_err(|e| (*at, e)))
    }
}

/// 継ぐ trait の素の名前が 2 つの基底で同じなら、その名前（`Named::x` のキーが重なる）。
pub(crate) fn repeated_base(bases: &[String]) -> Option<(&str, &str)> {
    bases.iter().enumerate().find_map(|(i, b)| {
        let other = bases[..i].iter().find(|a| bare_name(a) == bare_name(b) && (is_foreign(a) || is_foreign(b)))?;
        Some((other.as_str(), b.as_str()))
    })
}
