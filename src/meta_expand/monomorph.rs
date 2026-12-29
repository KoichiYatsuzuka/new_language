// meta_expand/monomorph.rs — 展開時の単相化（インライン単相化・設計書 D35 / 参考P・タスク 2-8）。
//
// ## 何をするか
//
// 最上位の文を前から順に歩く展開器（§1.7）の中で、テンプレートの具体化
// （`Box[int](3)` / `ident[str]("s")` / `reflect(Box[int])`）に**出会った時点で**実体を作る:
//
//   1. テンプレートの宣言を `subst_*`（`crate::template_subst`）で置換した**普通の宣言**を作る。
//      名前は `Box[int]`（`template_subst::instance_name`）。
//   2. その宣言を、具体化が書かれた**最上位の文の直前**に置く（式の途中で出会っても文へ持ち上げる）。
//   3. `(テンプレート, 型引数)` でメモ化する。置いた宣言の中の具体化（`Box[Box[int]]` の中の
//      `Box[int]` など）も同じ経路で拾う。
//
// ⚠ 事前走査も反復もしない（参考P）。**宣言より前に書いた具体化**（関数の本体の中など）は
//   保留し、テンプレートの宣言に出会った時点で作って宣言の直後に置く（タスク 2-14）。
// ⚠ `import` したモジュールのテンプレート（`m.Box[int]` / `from m import Box`）は、その `import` 文の
//   本体の末尾に置く（タスク 2-15・[`instantiate_imported`]）。
//
// ## 実行時・型検査との分担（この段階）
//
//   * 実行時: **具体化は作らない**（D36・タスク 2-16）。ここで置いた宣言が定義された時点で
//     `(テンプレート, 型引数)` の組で登録され（`register_mono_instance`）、具体化の式
//     （`Op::CallTemplate`）はそれを呼ぶだけ（`templates.rs`）。REPL はブロックごとに展開する
//     （`meta_expand::Session`）。型引数の数違い・制約違反は展開時のエラー。
//     ⚠ デバッガは展開しないので、プログラムが作っていない具体化は使えない。
//   * 型検査: 置いた宣言を**普通のクラス・関数として検査する**（2026-09-26・設計書 2-13）。
//     具体化の型（`GenericInstance`）からは、レジストリの `instance_class` で具体クラスを引く。
//     ⇒ `Box[str]` の `self.v = 0` やテンプレートのメソッド呼び出しの型違いが静的エラーになる。
//     エディタは展開しないが、単相化だけは [`monomorphize`] で行う。
//   * 値の名前はテンプレートの名前のまま（`<Box object>`）。束縛名だけが `Box[int]`。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{Expr, Stmt};
use super::local_templates::instantiate_locals;
use super::method_templates::{self, LateMethod, MethodClass, Request};
use super::type_names::TypeNames;
use crate::template_imports::{arrow_import, instance_decl_name, module_key, template_decl_name, ModuleExports};

/// 1 つのプログラムで作ってよい具体化の数の上限（タスク 2-9）。
///
/// ⚠ 実際のプログラムで届く数ではない。届いたら暴走（下の深さの上限をすり抜ける形）なので止める。
pub(super) const INSTANCE_BUDGET: usize = 1_000;

/// 具体化の**入れ子の深さ**の上限（タスク 2-9）。
///
/// ⚠⚠ **再帰的な具体化は終わらない。** `f[T]` の本体が `f[Box[T]]` を呼ぶと、`f[int]` を作るのに
/// `f[Box[int]]` が要り、それを作るのに `f[Box[Box[int]]]` が要り……と型引数が伸び続ける。
/// 実行時の具体化は**呼ばれたときに**作るので、再帰が途中で止まれば終わっていたが、展開時の単相化は
/// **書かれた具体化をすべて先に作る**ので原理的に終わらない（設計書 参考P のリスク 2）。
/// ⚠ 以前（2-8）は上限まで黙って作り続けてから実行時に任せていた（名前が伸びるので 2 秒以上かかった・実測）。
/// ⚠ 64 段は、書いた型の入れ子（`Box[Box[int]]` など）では届かない深さ。
pub(super) const INSTANCE_DEPTH: usize = 64;

/// 展開器が今の枠で知っているテンプレートと、作った具体化（タスク 2-8）。
///
/// ⚠ **枠ごと**（モジュールごと）に持つ。別のモジュールの同名のテンプレートと混ぜない。
#[derive(Default)]
pub(super) struct Templates {
    /// テンプレート名 → 宣言（型パラメータ付きの `class` / `fn` / `gen`）。
    decls: HashMap<String, Rc<Stmt>>,
    /// 作った（あるいは作っている最中の）具体化の鍵（[`made_key`]）。「実体化中」のフラグを兼ねる
    /// （型レベルの再帰 `Node[T]` の中の `Node[T]` で無限に潜らないように）。
    made: HashSet<String>,
    /// この枠のモジュールの名前（メインは空文字列）。型引数の名前を引く文脈（[`TypeNames`]）。
    pub(super) module: String,
    /// それまでに宣言されたクラス。制約付きの具体化は、型引数のクラスの宣言より後に置く（タスク 2-16）。
    classes: HashSet<String>,
    /// **テンプレートの宣言より前**に書かれた具体化（タスク 2-14）。宣言に出会ったら作る。
    pending: Vec<(String, Vec<String>)>,
    /// `import` したモジュールのテンプレートの呼び名（タスク 2-15）。
    /// `m.Box`（`import m`）や `Box` / `B`（`from m import Box` / `Box as B`）→
    /// （[`Self::modules`] の鍵, モジュールの中での名前）。
    imports: HashMap<String, (String, String)>,
    /// `import` したモジュールごとの、テンプレートを指す名前（[`Self::imports`] の元・パーサと共通の処理）。
    exports: ModuleExports,
    /// `import` したモジュールごとの枠（タスク 2-15）。鍵は `lang:モジュールパス`（[`module_key`]）で、同じモジュールを
    /// 1 つの枠にまとめる（2-16・[`note_import`]）。
    pub(super) modules: HashMap<String, ModuleFrame>,
    /// `import` した trait（それを継ぐクラスの仕上げに使う・open_bugs.md #38）。
    pub(super) traits: crate::trait_home::ImportedTraits,
    /// テンプレートのメソッドを持つクラス（[`super::method_templates`]）。
    pub(super) method_classes: Vec<MethodClass>,
}

/// `import` したモジュールの枠（タスク 2-15）。具体化は**その `import` 文の本体の末尾**に置く（モジュールの名前は
/// モジュールの中で引く必要がある）。
pub(super) struct ModuleFrame {
    /// そのモジュールのテンプレートと、作った具体化。
    pub(super) templates: Templates,
    /// `import` 文の場所。
    place: ImportPlace,
}

/// モジュールを読み込んだ `import` 文の場所。
enum ImportPlace {
    /// 今の枠が置いている文の並び（`out`）の中の位置。
    At(usize),
    /// REPL の前のブロックの文（束縛しない写し・[`Templates::continue_from`]）。今のブロックで具体化を作るときに `out` へ
    /// 置き直す（読み込み済みのモジュールの `import` は、足りない具体化だけを定義する・`define_missing_instances`）。
    Previous(Box<Stmt>),
}

/// 単相化の状態（タスク 2-8）。展開器が持つほか、エディタは [`monomorphize`] で単独に使う。
pub(super) struct Mono {
    /// 今の枠のテンプレートと作った具体化。**枠ごと**（モジュールの展開で入れ替える）。
    pub(super) templates: Templates,
    /// このプログラムで作った具体化の数（[`INSTANCE_BUDGET`] の判定用・全体で 1 つ）。
    count: usize,
    /// モジュールごとの型の名前（型引数を、テンプレートのモジュールから見える綴りにする・open_bugs.md の #45）。
    pub(super) names: TypeNames,
    /// プログラム全体の node-id カウンタ。コピーの node-id を振り直すのに使う（タスク 2-13）。
    counter: std::rc::Rc<std::cell::Cell<u32>>,
    /// このプログラム（か、読み込んだモジュール）がテンプレートを宣言しているか、宣言しうるか（メタ関数の構文があれば、
    /// 展開で置いたコードが宣言しうる・open_bugs.md #18）。
    ///
    /// ⚠ 偽なら具体化の場所を探さない（全文の走査を省く）。テンプレートの宣言より前の具体化も
    /// 保留しておく必要がある（タスク 2-14）ので、「まだテンプレートに出会っていない」では判定できない。
    pub(super) enabled: bool,
    /// 関数・ブロックの中のテンプレートが（あるか、展開で現れ）うる（[`super::local_templates`]）。真なら [`Self::enabled`] も真。
    pub(super) has_locals: bool,
    /// テンプレートのメソッドの名前（どのクラスのものでも）。空でなければ [`Self::enabled`] も真。
    pub(super) method_names: HashSet<String>,
    /// 求められた、テンプレートのメソッドの具体化（全体で 1 つ・[`super::method_templates`]）。
    pub(super) requests: Vec<Request>,
    /// [`Self::requests`] のうち、REPL の前のブロックで求められたものの数（先頭から）。
    pub(super) old_requests: usize,
    /// REPL の前のブロックのクラスに足す具体化。
    pub(super) late_methods: Vec<LateMethod>,
}

/// 最上位にテンプレートの宣言があるか（[`Mono::enabled`] の判定・読むだけ）。
///
/// ⚠ `import` した Arrow のモジュール（その先の `import` も）が宣言しているものも数える（タスク 2-15・open_bugs.md の #81）。
pub(super) fn declares_template(stmts: &[Stmt]) -> bool {
    stmts
        .iter()
        .any(|s| template_decl_name(s).is_some() || arrow_import(s).is_some_and(|(_, _, body)| declares_template(body)))
}

/// 型引数を持つ宣言か（中の型は型変数のままなので、具体化を拾わない）。`@装飾子` に包まれた宣言は中身を見る。
///
/// ⚠ 具体化を作る対象の判定（[`template_decl_name`]）と違い、trait・protocol も数える。以前は注釈を集める側が
///   `class` / `fn` / `gen` だけを除いたので、`trait H[T]:` の `-> Box[T]` や、装飾子を付けた `class Box[T]:` の中の `Box[T]` から
///   型変数のままの `Box[T]` を作り、「annotated 'T', which is not a known type」の誤ったエラーになった（open_bugs.md #18）。
pub(super) fn has_type_params(s: &Stmt) -> bool {
    match s {
        Stmt::MetaDecorated { target, .. } => has_type_params(target),
        Stmt::ClassDef { template_params, .. }
        | Stmt::FnDef { template_params, .. }
        | Stmt::GenDef { template_params, .. }
        | Stmt::TraitDef { template_params, .. }
        | Stmt::ProtocolDef { template_params, .. } => !template_params.is_empty(),
        _ => false,
    }
}

/// `import` したモジュールの本体の中の具体化を、その本体の中で単相化する（タスク 2-15）。
///
/// ⚠⚠ 具体化はモジュールの中に普通の宣言として置く（モジュールの他の宣言と同じくモジュールの大域で
///   名前を引く）。実行時の具体化は廃止した（D36・タスク 2-16）ので、モジュール自身の中の具体化も
///   ここで作らないとどこにも無い。
/// ⚠ メタ関数を持つモジュールは読み込むときに展開され、そこで単相化も済んでいる（2-12）。
///   既に置かれた具体化は「作った」ことにする（二重に置かない）。
fn monomorphize_module_body(m: &mut Mono, module: &str, body: &mut Vec<Stmt>) -> Result<(), String> {
    if !m.has_locals && m.method_names.is_empty() && !declares_template(body) {
        return Ok(());
    }
    let mut frame = Templates::of_module(module);
    frame.made.extend(body.iter().filter_map(instance_decl_name).map(|n| made_key_of(&m.names, n, module)));
    std::mem::swap(&mut m.templates, &mut frame);
    let was_enabled = std::mem::replace(&mut m.enabled, true);
    let stmts = std::mem::take(body);
    let mut out: Vec<Stmt> = Vec::with_capacity(stmts.len());
    let mut result = Ok(());
    for mut st in stmts {
        if let Err(e) = prepare(m, &mut st, &mut out) {
            result = Err(e);
            break;
        }
        let at = out.len();
        out.push(st);
        if let Err(e) = note_decls(m, &mut out, at) {
            result = Err(e);
            break;
        }
    }
    m.enabled = was_enabled;
    std::mem::swap(&mut m.templates, &mut frame);
    if result.is_ok() {
        *body = out;
    }
    result
}

/// `import` 文 `st`（`out` の `at` 番目）が読み込んだモジュールの枠を作り、`st` が束縛したテンプレートの名前を控える。
/// 戻り値は控えた名前（`m.Box`・`Box`・`pkg.sub.Box`）。
///
/// ⚠ 束縛の規則は [`ModuleExports::note`]（パーサと共通）。再エクスポートした名前（wrapper が core から取り込んだ `Box`）も入る。
///   以前はモジュールの本体に直に書いたテンプレートだけを見ていて、`from wrapper import Box` の `Box[int](3)` は実行時に
///   `TemplateError: .. is not instantiated` になっていた（open_bugs.md の #81）。
/// ⚠⚠ **同じモジュールは 1 つの枠にまとめる**（タスク 2-16）。実行時にモジュールの本体が走るのは
///   最初の `import` だけ（2 回目からは読み込み済みの名前空間を返す）なので、具体化は最初の `import` 文の本体に置く。
fn note_import(t: &mut Templates, names: &TypeNames, st: &Stmt, at: usize) -> Vec<String> {
    let Some((lang, module, body)) = arrow_import(st) else { return Vec::new() };
    let key = module_key(lang, module);
    if !t.modules.contains_key(&key) && (declares_template(body) || method_templates::declared_in(body)) {
        t.modules.insert(key, ModuleFrame { templates: module_templates(names, &module.join("."), body), place: ImportPlace::At(at) });
    }
    let mut noted = Vec::new();
    for b in t.exports.note(st) {
        if let Some(home) = b.home {
            t.traits.note(b.spelled, home);
            continue;
        }
        t.imports.insert(b.spelled.clone(), (b.module, b.name));
        noted.push(b.spelled);
    }
    noted
}

/// `import` したモジュールの本体から、テンプレートの枠を作る（タスク 2-15）。
///
/// ⚠ 本体に既に置かれている具体化（モジュール自身の中の具体化）は「作った」ことにする（二重に置かない）。
fn module_templates(names: &TypeNames, module: &str, body: &[Stmt]) -> Templates {
    let mut t = Templates::of_module(module);
    for (at, st) in body.iter().enumerate() {
        method_templates::note_class(&mut t, st, at);
        if let Some(name) = instance_decl_name(st) {
            t.made.insert(made_key_of(names, name, module));
        } else if let Some(name) = template_decl_name(st) {
            // REPL で宣言し直したテンプレートより前にある具体化は、前の宣言から作ったもの（[`note_template`]）
            let prefix = format!("{name}[");
            t.made.retain(|c| !c.starts_with(&prefix));
            note_template(&mut t, name, st);
        } else if let Stmt::ClassDef { name, .. } = st {
            t.classes.insert(name.clone());
        } else {
            note_import(&mut t, names, st, at);
        }
    }
    t
}

/// モジュール `module` で `base[args]` と書いた具体化の [`Templates::made`] の鍵。型引数は、書き方によらない綴りにする
/// （`Box[l.Tag]` と `Box[Tag]` は 1 つの具体化・[`TypeNames::identity`]）。
pub(super) fn made_key(names: &TypeNames, base: &str, args: &[String], module: &str) -> String {
    let args: Vec<String> = args.iter().map(|a| names.identity(a, module)).collect();
    crate::template_subst::instance_name(base, &args)
}

/// 置いてある具体化 `name`（`Box[l.Tag]`）の [`made_key`]。
fn made_key_of(names: &TypeNames, name: &str, module: &str) -> String {
    match crate::template_subst::split_instance_name(name) {
        Some((base, args)) => made_key(names, base, &args, module),
        None => name.to_string(),
    }
}

impl Templates {
    /// モジュール `module`（メインは空文字列）の空の枠。
    pub(super) fn of_module(module: &str) -> Self {
        Self { module: module.to_string(), traits: crate::trait_home::ImportedTraits::of_module(module), ..Self::default() }
    }

    /// 具体化 `base[args]`（この枠での綴り）を作り済みか。`import` したテンプレートは、宣言したモジュールの枠までたどる。
    fn is_made(&self, names: &TypeNames, base: &str, args: &[String]) -> bool {
        if self.decls.contains_key(base) {
            return self.made.contains(&made_key(names, base, args, &self.module));
        }
        self.imports
            .get(base)
            .and_then(|(key, name)| Some((self.modules.get(key)?, name)))
            .is_some_and(|(frame, name)| {
                let there = args.iter().map(|a| names.translate(a, &self.module, &frame.templates.module));
                there.collect::<Result<Vec<_>, _>>().is_ok_and(|args| frame.templates.is_made(names, name, &args))
            })
    }

    /// REPL の次のブロックの枠にする: 前のブロックまでに**実行し終えた文** `previous` から、テンプレートと作った具体化を作り直す。
    ///
    /// モジュールを読み込んだ `import` 文は今のブロックの `out` には無いので、束縛しない写しで持つ（[`ImportPlace::Previous`]）。
    /// ⚠ 以前は枠をそのまま持ち越していて、2 つの不具合があった（open_bugs.md の #81）: `import m` の次のブロックの
    ///   `m.Box[int](3)` が、前のブロックの `out` の中の位置を引いてプロセスごと落ちた。型検査や実行で止まったブロックの具体化も
    ///   「作った」ままになり、直して書き直すと `TemplateError: .. is not instantiated` になった。
    pub(super) fn continue_from(&mut self, names: &TypeNames, previous: &[Stmt], old_requests: usize) {
        // まだ宣言に出会っていない具体化は持ち越す（宣言が後のブロックに来る）
        let pending = std::mem::take(&mut self.pending);
        *self = module_templates(names, "", previous);
        self.pending = pending;
        method_templates::continue_from(self, previous, old_requests);
        for frame in self.modules.values_mut() {
            let ImportPlace::At(at) = frame.place else { continue };
            let (Stmt::Import { lang, module, body, origin, .. } | Stmt::FromImport { lang, module, body, origin, .. }) =
                &previous[at]
            else {
                unreachable!("a module frame points at the import statement that loaded it")
            };
            frame.place = ImportPlace::Previous(Box::new(Stmt::Import {
                lang: lang.clone(),
                module: module.clone(),
                source_module: None,
                alias: None,
                body: body.clone(),
                origin: origin.clone(),
                bind: None,
            }));
        }
    }

    /// この枠で見えるテンプレートの綴り（`Box`・`m.Box`）。
    pub(super) fn spellings(&self) -> Vec<String> {
        self.decls.keys().chain(self.imports.keys()).cloned().collect()
    }

    /// `path`（`m.Box`）が、`import` したモジュールのテンプレートか。
    pub(super) fn imports_template(&self, path: &str) -> bool {
        self.imports.contains_key(path)
    }

    /// `import` したモジュールの鍵（いつも同じ順）。
    pub(super) fn module_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.modules.keys().cloned().collect();
        keys.sort();
        keys
    }
}

impl ModuleFrame {
    /// このモジュール（`import` 文は `out` の中）のクラスに、まだ置いていないメソッドの具体化がありうるか。
    pub(super) fn wants_methods(&self, requests: &[Request], out: &[Stmt]) -> bool {
        let import = match &self.place {
            ImportPlace::At(at) => &out[*at],
            ImportPlace::Previous(import) => import,
        };
        let (_, _, body) = arrow_import(import).expect("a module frame points at the import statement that loaded it");
        method_templates::wanted_in(&self.templates, body, requests)
    }
}

impl Mono {
    /// ⚠ `counter` は本体をパースしたパーサと**同じ**カウンタ（設計書 §0.3）。
    pub(super) fn new(counter: std::rc::Rc<std::cell::Cell<u32>>) -> Self {
        Self { templates: Templates::default(), count: 0, names: TypeNames::default(), counter, enabled: false, has_locals: false, method_names: HashSet::new(), requests: Vec::new(), old_requests: 0, late_methods: Vec::new() }
    }

    /// `stmts` にテンプレートがあれば、単相化を有効にする。`placed`: メタ関数が、展開でテンプレートを置きうる。
    pub(super) fn look_for_templates(&mut self, stmts: &[Stmt], placed: bool) {
        self.has_locals = self.has_locals || placed || super::local_templates::declared_in(stmts);
        crate::nested_templates::note_method_names(stmts, &mut self.method_names);
        self.enabled = self.enabled || self.has_locals || !self.method_names.is_empty() || declares_template(stmts);
    }

    /// テンプレートの宣言 `decl` を型引数 `args` で具体化できるか。
    ///
    /// ⚠⚠ 型引数の数違い・制約違反は**展開時のエラー**（D36・タスク 2-16）。文面は実行時（`check_template_constraints`）と同じ。
    pub(super) fn fits(&self, decl: &Stmt, name: &str, args: &[String]) -> Result<(), String> {
        let params = template_params(decl);
        if params.len() != args.len() {
            let (want, got) = (params.len(), args.len());
            return Err(format!("TemplateError: expected {want} type argument(s), got {got} (in '{name}')"));
        }
        // ⚠⚠ 制約付き（`class Box[T: Printable]`）の判定は実行時の `type_satisfies_trait` と同じ
        //   ——「型引数がクラスで、その基底にその trait がある」（タスク 2-14）。
        let module = &self.templates.module;
        for (p, a) in params.iter().zip(args) {
            let Some(first) = p.constraints.first() else { continue };
            // 組み込みの型（`int` / `list[int]` …）は trait を実装しない。
            if self.names.implements(module, a, first).is_none() {
                return Err(constraint_violation(a, first, &p.name));
            }
            if let Some(c) = p.constraints.iter().find(|c| self.names.implements(module, a, c) != Some(true)) {
                // 同じ名前の別の trait を継ぐクラスもあるので、モジュールの名前から書く
                return Err(constraint_violation(a, &crate::module_path::shown_type(&self.names.identity(c, module)), &p.name));
            }
        }
        Ok(())
    }

    /// テンプレートの宣言 `decl` を型引数 `args` で具体化した、名前 `name` の普通の宣言を作る。
    pub(super) fn make_instance(&mut self, decl: &Stmt, name: &str, args: &[String]) -> Result<Stmt, String> {
        self.fits(decl, name, args)?;
        if self.count >= INSTANCE_BUDGET {
            return Err(format!(
                "MetaError: too many template instantiations (more than {INSTANCE_BUDGET}) — the last one \
                 was '{name}'; a template that keeps producing new type arguments cannot be \
                 monomorphised"
            ));
        }
        self.count += 1;
        let type_map: HashMap<String, String> = template_params(decl).iter().map(|p| p.name.clone()).zip(args.iter().cloned()).collect();
        let mut concrete = decl.clone();
        match &mut concrete {
            Stmt::ClassDef { name: n, template_params, .. }
            | Stmt::FnDef { name: n, template_params, .. }
            | Stmt::GenDef { name: n, template_params, .. } => {
                *n = name.to_string();
                template_params.clear();
            }
            _ => unreachable!("a template is a class, fn or gen"),
        }
        // ⚠⚠ コピーには**新しい node-id**を振る（型検査の注釈が具体化どうしで衝突しないように）。
        Ok(crate::template_subst::subst_stmt_renumbered(&concrete, &type_map, &self.counter))
    }

    /// プログラム（REPL ではブロック）の型の名前を、展開の前に控える（宣言より前に書いた具体化の型引数も引けるように）。
    /// メタ関数が置いた宣言は、置いたときに足す（[`note_decls`]）。
    pub(super) fn scan_type_names(&mut self, stmts: &[Stmt]) {
        if self.enabled {
            self.names.scan("", stmts);
        }
    }

    /// コピーの node-id を振るカウンタを差し替える（REPL はブロックごとにパーサが違う・タスク 2-16）。
    pub(super) fn set_counter(&mut self, counter: std::rc::Rc<std::cell::Cell<u32>>) {
        self.counter = counter;
    }
}

/// **展開器を通さずに単相化だけを行う**（エディタ用・タスク 2-8 段階 2）。
///
/// ⚠⚠ 単相化は評価器の要らない**純粋な AST 操作**。エディタはメタ関数を展開しない（5-0）が、
/// 単相化だけはここで行う —— しないと具体化した本体のエラー（`Box[str]` の `self.v = 0`・
/// テンプレートのメソッド呼び出しの型違い）が**エディタにだけ出ない**。
/// ⚠ 具体化が終わらない（2-9）ときは単相化せずに元の文と**そのエラー**を返す。CLI は展開時エラー
///   （`MetaError`）で止めるので、エディタも同じエラーを出す（3-3。以前はエラーを捨てていて、
///   `template_recursion_error.ar` のエラーがエディタにだけ出なかった）。
/// ⚠ メタ関数が置いたコードの中の具体化はエディタでは見えない（展開しないので）。
#[allow(dead_code)] // CLI は展開器の中で単相化する（エディタ専用の入口）
pub fn monomorphize(
    stmts: Vec<Stmt>,
    counter: std::rc::Rc<std::cell::Cell<u32>>,
) -> (Vec<Stmt>, Option<String>) {
    let mut m = Mono::new(counter);
    m.look_for_templates(&stmts, false);
    if !m.enabled {
        return (stmts, None);
    }
    m.scan_type_names(&stmts);
    let mut out: Vec<Stmt> = Vec::with_capacity(stmts.len());
    for st in &stmts {
        let mut st = st.clone();
        if let Err(e) = prepare(&mut m, &mut st, &mut out) {
            return (stmts, Some(e));
        }
        let at = out.len();
        out.push(st);
        if let Err(e) = note_decls(&mut m, &mut out, at) {
            return (stmts, Some(e));
        }
    }
    if let Err(e) = finish(&mut m, &mut out) {
        return (stmts, Some(e));
    }
    (out, None)
}

/// 最上位の文 `st` を `out` に出す前に、`st` の中の具体化を全部作る（最上位のテンプレートの具体化は `out` に積む）。
pub(super) fn prepare(m: &mut Mono, st: &mut Stmt, out: &mut Vec<Stmt>) -> Result<(), String> {
    instantiate_locals(m, st)?;
    method_templates::request_sites(m, st, &[])?;
    instantiate_sites(m, st, out)?;
    method_templates::place(m, out)
}

/// 最上位の文を全部出した後の仕上げ。
pub(super) fn finish(m: &mut Mono, out: &mut [Stmt]) -> Result<(), String> {
    method_templates::check_requests(m)?;
    if !m.method_names.is_empty() {
        method_templates::share(out);
    }
    Ok(())
}

/// `out[from..]` に置かれた宣言を覚える（最上位に置かれた文を出すときに呼ぶ）。
///
/// - テンプレートの宣言は覚え、**それより前に書かれていた具体化**（関数の本体の中など）を
///   ここで作って `out` の末尾（テンプレートの宣言の後ろ）に積む（タスク 2-14）。
///   関数の本体が実際に呼ばれるのはもっと後なので、実行時の意味は変わらない。
/// - クラスの宣言は基底を覚える（制約付きテンプレートの判定に使う）。
/// - テンプレートのメソッドを持つクラスに、求められている具体化を置く（[`super::method_templates`]）。
pub(super) fn note_decls(m: &mut Mono, out: &mut Vec<Stmt>, from: usize) -> Result<(), String> {
    crate::nested_templates::note_method_names(&out[from..], &mut m.method_names);
    if m.has_locals || !m.method_names.is_empty() {
        // 展開で置いたクラスの本体（trait の既定のメソッドの写しなど）の中の、入れ子のテンプレートとテンプレートのメソッド
        for i in from..out.len() {
            let mut st = std::mem::replace(&mut out[i], Stmt::Pass);
            instantiate_locals(m, &mut st)?;
            method_templates::request_sites(m, &mut st, &[])?;
            instantiate_sites(m, &st, out)?;
            method_templates::note_class(&mut m.templates, &st, i);
            out[i] = st;
        }
    }
    note_placed(m, out, from)?;
    method_templates::place(m, out)
}

fn note_placed(m: &mut Mono, out: &mut Vec<Stmt>, from: usize) -> Result<(), String> {
    // ⚠ `import` したモジュールは、先に**モジュール自身の中の具体化**を単相化する（タスク 2-15）。
    for st in out[from..].iter_mut() {
        if let Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. } = st {
            if crate::module_path::is_arrow_source_lang(lang) {
                monomorphize_module_body(m, &module.join("."), body)?;
            }
        }
    }
    let mut noted: Vec<String> = Vec::new();
    let mut noted_classes: Vec<String> = Vec::new();
    for (i, st) in out[from..].iter().enumerate() {
        if m.enabled {
            m.names.note(&m.templates.module, st);
        }
        match st {
            // ⚠ `import` したモジュールのテンプレートも具体化できるようにする（タスク 2-15）。
            Stmt::Import { .. } | Stmt::FromImport { .. } => {
                noted.extend(note_import(&mut m.templates, &m.names, st, from + i));
            }
            Stmt::ClassDef { name, template_params, .. } => {
                if template_params.is_empty() {
                    m.templates.classes.insert(name.clone());
                    // ⚠ このクラスを型引数にして保留していた制約付きの具体化を作れる（2-16）。
                    noted_classes.push(name.clone());
                } else {
                    note_template(&mut m.templates, name, st);
                    noted.push(name.clone());
                }
            }
            Stmt::FnDef { name, template_params, .. } | Stmt::GenDef { name, template_params, .. }
                if !template_params.is_empty() =>
            {
                note_template(&mut m.templates, name, st);
                noted.push(name.clone());
            }
            _ => {}
        }
    }
    if (noted.is_empty() && noted_classes.is_empty()) || m.templates.pending.is_empty() {
        return Ok(());
    }
    let (ready, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut m.templates.pending)
        .into_iter()
        .partition(|(base, args)| {
            noted.contains(base)
                || args.iter().any(|a| noted_classes.iter().any(|c| mentions_name(a, c)))
        });
    m.templates.pending = rest;
    for (base, args) in ready {
        instantiate(m, &base, &args, out, &mut Vec::new())?;
    }
    Ok(())
}

/// テンプレートの宣言を覚える。
///
/// ⚠ 同じ名前で宣言し直したとき（REPL で書き直したブロックなど・タスク 2-16）は、前の宣言から
///   作った具体化を「作っていない」ことに戻す。実行時は新しいテンプレートの値に結び付けるので、
///   作り直さないと新しいテンプレートの具体化がどこにも無くなる。
fn note_template(t: &mut Templates, name: &str, st: &Stmt) {
    if t.decls.insert(name.to_string(), Rc::new(st.clone())).is_some() {
        let prefix = format!("{name}[");
        t.made.retain(|c| !c.starts_with(&prefix));
    }
}

/// `stmt` の中の具体化を探し、まだ作っていなければ実体を作って `out` に積む（タスク 2-8）。
///
/// ⚠ **テンプレートの宣言そのものの中は見ない**（型変数のままの `Box[T]` は、そのテンプレートを
/// 具体化したときに置換されて現れる）。メタ関数の本体も見ない（展開時に走るコード）。
/// ⚠ 具体化が終わらないとき（再帰的な具体化・タスク 2-9）は `Err`。
/// ⚠ 置いた宣言は `out` の末尾に積むだけ。展開器は積まれた分を `reflect(..)` の宣言表へ登録する。
pub(super) fn instantiate_sites(
    m: &mut Mono,
    stmt: &Stmt,
    out: &mut Vec<Stmt>,
) -> Result<(), String> {
    instantiate_sites_in(m, stmt, out, &mut Vec::new())
}

/// `chain` は今作っている具体化の連鎖（外側から）。深さの上限と診断に使う（タスク 2-9）。
pub(super) fn instantiate_sites_in(
    m: &mut Mono,
    stmt: &Stmt,
    out: &mut Vec<Stmt>,
    chain: &mut Vec<String>,
) -> Result<(), String> {
    if !m.enabled {
        return Ok(());
    }
    let mut sites: Vec<(String, Vec<String>)> = Vec::new();
    collect_sites_stmt(stmt, &mut sites);
    for (base, args) in sites {
        instantiate(m, &base, &args, out, chain)?;
    }
    Ok(())
}

/// 1 つの具体化を作る（作れないときは何もしない ＝ 実行時に任せる）。
fn instantiate(
    m: &mut Mono,
    base: &str,
    args: &[String],
    out: &mut Vec<Stmt>,
    chain: &mut Vec<String>,
) -> Result<(), String> {
    // ⚠ `import` したモジュールのテンプレート（タスク 2-15）はモジュールの枠で作る。
    //   ⚠ この枠が同じ名前のテンプレートを宣言していればそちらが勝つ（後から隠した形）。
    if !m.templates.decls.contains_key(base) {
        if let Some((key, name)) = m.templates.imports.get(base).cloned() {
            if m.templates.is_made(&m.names, base, args) {
                return Ok(());
            }
            return instantiate_imported(m, &key, &name, args, out, chain);
        }
    }
    let concrete = crate::template_subst::instance_name(base, args);
    let key = made_key(&m.names, base, args, &m.templates.module);
    if m.templates.made.contains(&key) {
        return Ok(());
    }
    let Some(decl) = m.templates.decls.get(base).cloned() else {
        // ⚠ テンプレートの宣言より前に書かれた具体化（タスク 2-14）。宣言に出会ったら作る
        //   （[`note_decls`]）。組み込みの `dict[K, V](..)` などもここへ来るが、宣言が来ないので作られない。
        if !m.templates.pending.iter().any(|(b, a)| b == base && a == args) {
            m.templates.pending.push((base.to_string(), args.to_vec()));
        }
        return Ok(());
    };
    // ⚠ 制約の付いた型引数が、まだ宣言されていないクラス（関数の本体の中の具体化など）。そのクラスの宣言に出会ったら作る
    //   （[`note_decls`]）。最後まで宣言されなければ作られず、実行時に `NameError: type ... is not defined` になる（実行時の判定と同じ）。
    let waits = |(p, a): (&crate::ast::TemplateParam, &String)| {
        let Some(first) = p.constraints.first() else { return false };
        let later = m.names.declares(&m.templates.module, a) && !m.templates.classes.contains(a);
        (later || m.names.implements(&m.templates.module, a, first).is_none()) && may_be_a_class(a)
    };
    if template_params(&decl).iter().zip(args).any(waits) {
        if !m.templates.pending.iter().any(|(b, x)| b == base && x == args) {
            m.templates.pending.push((base.to_string(), args.to_vec()));
        }
        return Ok(());
    }
    // ⚠⚠ 終わらない具体化は止めて、**どう連鎖したか**を見せる（タスク 2-9）。
    if chain.len() >= INSTANCE_DEPTH {
        return Err(endless_instantiation(chain, &concrete));
    }
    // ⚠ 「実体化中」のフラグを**置換の前に**付ける。中に自分自身が現れても潜り直さない。
    m.templates.made.insert(key);
    let mut inst = m.make_instance(&decl, &concrete, args)?;
    crate::template_subst::mark_statics(&mut inst, args);
    instantiate_locals(m, &mut inst)?;
    chain.push(concrete);
    method_templates::request_sites(m, &mut inst, chain)?;
    // 置いた宣言の中の具体化（`Box[Box[int]]` のフィールド型の `Box[int]` など）も作る。
    // ⚠ 使う側より**前**に置く（定義の順序が実行時の順序になる）。
    let nested = instantiate_sites_in(m, &inst, out, chain);
    chain.pop();
    nested?;
    method_templates::note_class(&mut m.templates, &inst, out.len());
    out.push(inst);
    Ok(())
}

/// `import` したモジュールのテンプレートを具体化する（タスク 2-15）。
///
/// ⚠⚠ 具体化は**その `import` 文の本体の末尾**に置く（メインには置かない）。クラスの本体が
///   引く名前（モジュールの定数・補助関数・同じモジュールの別のテンプレート）は、モジュールの中で
///   引かなければならない。メインに置くとメインの名前を引いてしまう。
/// ⚠ `name` がそのモジュールの再エクスポートなら、そのモジュールの枠の中でもう 1 段たどる（宣言したモジュールの本体に
///   置く。その `import` 文は、このモジュールの本体の中にある）。
fn instantiate_imported(
    m: &mut Mono,
    key: &str,
    name: &str,
    args: &[String],
    out: &mut Vec<Stmt>,
    chain: &mut Vec<String>,
) -> Result<(), String> {
    in_module(m, key, out, |m, body, from| {
        // 型引数を、テンプレートのモジュールから見える綴りにする（open_bugs.md の #45）
        let there = args.iter().map(|a| m.names.translate(a, from, &m.templates.module));
        let args = there.collect::<Result<Vec<_>, _>>()?;
        instantiate(m, name, &args, body, chain)
    })
}

/// `import` したモジュール `key` の枠に入り、その `import` 文の本体で `f` を呼ぶ。`f` の最後の引数は、今の枠のモジュールの名前。
pub(super) fn in_module<R>(
    m: &mut Mono,
    key: &str,
    out: &mut Vec<Stmt>,
    f: impl FnOnce(&mut Mono, &mut Vec<Stmt>, &str) -> Result<R, String>,
) -> Result<R, String> {
    let mut module = m.templates.modules.remove(key).expect("called with the key of a noted module");
    let at = match module.place {
        ImportPlace::At(at) => at,
        ImportPlace::Previous(import) => {
            out.push(*import);
            out.len() - 1
        }
    };
    let mut frame = std::mem::take(&mut module.templates);
    std::mem::swap(&mut m.templates, &mut frame);
    let r = match &mut out[at] {
        Stmt::Import { body, .. } | Stmt::FromImport { body, .. } => f(m, body, &frame.module),
        _ => unreachable!("a module frame points at the import statement that loaded it"),
    };
    std::mem::swap(&mut m.templates, &mut frame);
    m.templates.modules.insert(key.to_string(), ModuleFrame { templates: frame, place: ImportPlace::At(at) });
    r
}

/// テンプレートの宣言 `decl` の型パラメータ。
fn template_params(decl: &Stmt) -> &[crate::ast::TemplateParam] {
    match decl {
        Stmt::ClassDef { template_params, .. } | Stmt::FnDef { template_params, .. } | Stmt::GenDef { template_params, .. } => template_params,
        _ => unreachable!("a template is a class, fn or gen"),
    }
}

/// 制約違反の文面（実行時の `check_template_constraints` と同じ・タスク 2-16）。
fn constraint_violation(type_name: &str, constraint: &str, param: &str) -> String {
    let type_name = crate::module_path::shown_type(type_name);
    format!(
        "TemplateError: type `{type_name}` does not satisfy trait `{constraint}` \
         (required for template parameter `{param}`)"
    )
}

/// 型引数が（まだ宣言されていない）クラスでありうるか。組み込みの型なら偽。
fn may_be_a_class(type_name: &str) -> bool {
    matches!(
        crate::type_check::InferredType::from_ann(type_name),
        Some(crate::type_check::InferredType::NamedInstance(_))
    )
}

/// 型引数の文字列が名前 `name` を（識別子として）含むか（`list[Cat]` は `Cat` を含む）。
fn mentions_name(type_arg: &str, name: &str) -> bool {
    type_arg
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|tok| tok == name)
}

/// 終わらない具体化の文面（タスク 2-9）。連鎖の頭と、伸びていく様子が分かるところまでを見せる。
pub(super) fn endless_instantiation(chain: &[String], next: &str) -> String {
    let shown: Vec<&str> = chain.iter().take(3).map(String::as_str).collect();
    // ⚠ 伸び続けた名前は数百文字になる（`f[Box[Box[…]]]`）。頭と尻尾だけ見せる。
    let next: String = if next.chars().count() > 60 {
        let head: String = next.chars().take(40).collect();
        let tail: String = next.chars().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect();
        format!("{head}…{tail}")
    } else {
        next.to_string()
    };
    format!(
        "MetaError: template instantiation does not end — {} → … needs '{next}' (more than \
         {INSTANCE_DEPTH} levels deep). A template that uses itself with a growing type argument \
         (such as `f[T]` calling `f[Box[T]]`) has infinitely many instantiations, because every \
         instantiation written in the program is made before it runs; keep the type argument \
         fixed and pass the growing value instead",
        shown.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(" → ")
    )
}

// ── 具体化の場所を集める（読むだけ） ────────────────────────────────────────

fn collect_sites_stmt(stmt: &Stmt, sites: &mut Vec<(String, Vec<String>)>) {
    // ⚠⚠ **型注釈の中の具体化も作る**（タスク 10-4）。`fn take(let b: Box[int])` のように
    //   型注釈にしか現れない具体化は、以前は作られず、型検査がテンプレートの宣言を型引数で置き換えて
    //   読む特例（`class_and_subst` の置換表）で扱っていた。作っておけば、具体的な型引数の具体化は
    //   いつも普通のクラスとして引ける。⚠ テンプレートの宣言の中（型変数のまま）は下で見送る。
    if !has_type_params(stmt)
        && !matches!(stmt, Stmt::MetaFnDef { .. })
        // ⚠ `import` の本体（モジュールの中身）へは降りない。置換の走査は降りるので、そのままだと
        //   モジュールのテンプレートの宣言の中の `Box[V]`（型変数のまま）を拾って具体化してしまった
        //   （実測）。モジュールの中の具体化はモジュールの枠で作る（`monomorphize_module_body`）。
        && !matches!(stmt, Stmt::Import { .. } | Stmt::FromImport { .. })
    {
        // 入れ子のテンプレートの宣言の中も、型変数のまま
        for ann in crate::template_subst::annotations_of(&crate::nested_templates::without_declarations(stmt)) {
            collect_ann_sites(&ann, sites);
        }
    }
    collect_expr_sites_stmt(stmt, sites);
}

/// 型注釈の文字列の中の具体化（`Name[args]`・入れ子も）を集める（タスク 10-4）。
///
/// ⚠ 組み込みの型（`list[..]` / `dict[..]` / `Option[..]` …）は具体化ではないので見送る。
///   テンプレートでない名前（trait のテンプレート・未知の名前）は、作れないので保留に残るだけ。
/// ⚠ 名前は `.` を含む（`c.Box[str]`・`import core as c`）。以前は `.` で切って素の `Box` を集めていたので、注釈にしか現れない
///   `c.Box[str]` が具体化されなかった（open_bugs.md の #81）。
fn collect_ann_sites(ann: &str, sites: &mut Vec<(String, Vec<String>)>) {
    const BUILTIN: [&str; 13] = [
        "list", "dict", "set", "tuple", "fixed_list", "list_like", "Option", "Result", "Union",
        "Intersection", "function", "type", "Signal",
    ];
    let chars: Vec<char> = ann.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !(chars[i].is_alphabetic() || chars[i] == '_') {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '.')) {
            i += 1;
        }
        if i >= chars.len() || chars[i] != '[' {
            continue;
        }
        let name: String = chars[start..i].iter().collect();
        // 対応する `]` と、入れ子の外の `,` で型引数を分ける。
        let open = i;
        let mut depth = 0i32;
        let mut close = None;
        for (j, c) in chars.iter().enumerate().skip(open) {
            match c {
                '[' | '{' | '(' => depth += 1,
                ']' | '}' | ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(j);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else { return };
        let inner: String = chars[open + 1..close].iter().collect();
        let args = split_top_level(&inner);
        if !BUILTIN.contains(&name.as_str()) && !args.is_empty() {
            sites.push((name, args.clone()));
        }
        for a in &args {
            collect_ann_sites(a, sites);
        }
        i = close + 1;
    }
}

/// 入れ子の外の `,` で分ける（前後の空白は落とす）。
fn split_top_level(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn collect_expr_sites_stmt(stmt: &Stmt, sites: &mut Vec<(String, Vec<String>)>) {
    // テンプレートの宣言の中は型変数のまま。メタ関数の本体は展開時に走るコード。
    if has_type_params(stmt) || matches!(stmt, Stmt::MetaFnDef { .. }) {
        return;
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| {
        use crate::stmt_walk::StmtPart as P;
        match part {
            P::Expr(e) | P::MatchPattern(e) => collect_sites_expr(e, sites),
            P::Control(b) | P::GenBody(b) | P::TypeBody(b) | P::AsyncBody(b) => {
                for s in b {
                    collect_expr_sites_stmt(s, sites);
                }
            }
            P::FnBody { body, .. } => {
                for s in body {
                    collect_expr_sites_stmt(s, sites);
                }
            }
            // シグネチャだけ・別モジュール（それぞれの枠で扱う）・束縛名。
            P::ProtocolBody(_)
            | P::ModuleBody(_)
            | P::ForTarget(_)
            | P::ExceptAlias(_)
            | P::TargetName(_) => {}
        }
    });
}

fn collect_sites_expr(e: &Expr, sites: &mut Vec<(String, Vec<String>)>) {
    if let Expr::TemplateInstantiate { base, type_args } = e {
        // `Box[int]`・`m.Box[int]`・`pkg.sub.Box[int]`（`import` したモジュールのテンプレート・タスク 2-15）
        if let Some(path) = base.dotted_path() {
            sites.push((path, type_args.clone()));
        }
    }
    crate::expr_walk::each_subpart(e, &mut |part| {
        use crate::expr_walk::SubPart as P;
        match part {
            P::Plain(x) | P::Control(x) | P::MatchPattern(x) => collect_sites_expr(x, sites),
            P::Body(b) => {
                for s in b {
                    collect_expr_sites_stmt(s, sites);
                }
            }
            P::ForTarget(_) => {}
        }
    });
}
