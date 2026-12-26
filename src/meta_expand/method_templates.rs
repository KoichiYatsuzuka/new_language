// meta_expand/method_templates.rs — テンプレートのメソッドの具体化（open_bugs.md #36・利用者の決定 2026-12-26）。
//
//   class C:                                     class C:
//       fn conv[T](self, let x: T) -> T: ..          fn conv[T](self, let x: T) -> T: ..
//                                          →         fn conv[int](self, let x: int) -> int: ..
//   c.conv[int](1)                               c.conv[int](1)          # `conv[int]` という名前のメソッドの呼び出し
//
// 展開は型検査より前なので、`c` のクラスはまだ分からない。具体化は、メソッドの名前と型引数だけで求め（[`Request`]）、その名前のテンプレートの
// メソッドを持つクラス・trait・protocol の全部に置く（後で宣言するクラスにも置く）。実際に呼ぶのは、`c` のクラスのもの。
//
// - 型引数の個数や制約が合わないクラスと、型引数の型を書けないモジュール（同じ名前の別の型がある）のクラスには置かない。どのクラスにも置けなければ `TemplateError`（[`check_requests`]）。
// - 具体化した本体の型エラーは、そのクラスで使っていなければ型検査が出さない（`type_check::method_instances`）。
// - 名前の型引数は、書き方によらない綴り（[`super::type_names::TypeNames::identity`]）。別のモジュールのクラスのメソッドも同じ名前で引ける。
// - trait の既定のメソッドのクラスの中の写し（`conv` と `Named::conv`）も、それぞれ具体化する。
// - `import` したモジュールの本体は、`import` 文ごとに写しがある。最後に全部の写しをそろえる（[`share`]）。
// - テンプレートの宣言は残し、走らせる前に [`crate::nested_templates`] が消す。

use std::collections::{HashMap, HashSet};

use super::local_templates::instantiate_locals;
use super::monomorph::{endless_instantiation, has_type_params, in_module, instantiate_sites_in, Mono, Templates, INSTANCE_DEPTH};
use crate::ast::{Expr, Stmt};
use crate::ast_rewrite::{in_stmt, Rewriter};
use crate::nested_templates::{bare_method, class_like, method_instance_name, template_fn_name};
use crate::template_imports::arrow_import;

/// 求められた具体化。
pub(super) struct Request {
    /// メソッドの名前（`conv`）
    method: String,
    /// 具体化の名前（`conv[int]`）
    name: String,
    /// 型引数（モジュール [`Self::module`] での綴り）
    args: Vec<String>,
    module: String,
    /// この具体化を求めた具体化の連鎖（外側から）
    chain: Vec<String>,
    /// どれかのクラスに置いた
    placed: bool,
    /// 置けなかったクラスでのエラー
    unmet: Option<String>,
}

/// テンプレートのメソッドを持つクラス・trait・protocol。
pub(super) struct MethodClass {
    place: ClassPlace,
    /// [`Mono::requests`] のここまで見た
    seen: usize,
    /// 見たが、個数や制約が合わずに置けなかったもの（後で宣言したクラスで制約が合うことがあるので、見直す）
    refused: Vec<usize>,
}

/// クラスの宣言の場所。
enum ClassPlace {
    /// 今の枠が置いている文の並びの中の位置
    At(usize),
    /// REPL の前のブロックで宣言した、もう定義してあるクラス（写し）。具体化は [`Mono::late_methods`] に出す
    Previous(Box<Stmt>),
}

/// REPL の前のブロックのクラスに足すメソッドの具体化。
pub struct LateMethod {
    pub class: String,
    pub method: Stmt,
}

/// `stmts`（REPL の履歴）のクラスの宣言に、`late` を足す。
pub fn add_late(stmts: &mut [Stmt], late: &[LateMethod]) {
    for st in stmts {
        let Some((name, _)) = class_like(st) else { continue };
        let own: Vec<Stmt> = late.iter().filter(|l| l.class == name).map(|l| l.method.clone()).collect();
        if !own.is_empty() {
            add_methods(st, own.into_iter());
        }
    }
}

/// 検査し終えた `checked` のクラスに残っていない（使わない）具体化を、同じ文の、検査する前の写し `stmts` からも除く。
pub fn drop_unused(stmts: &mut [Stmt], checked: &[Stmt]) {
    let names = |body: &[Stmt]| body.iter().filter_map(method_instance_name).map(str::to_string).collect::<HashSet<_>>();
    for (st, done) in stmts.iter_mut().zip(checked) {
        if let (Some(_), Some((_, _, done))) = (arrow_import(st), arrow_import(done)) {
            let (Stmt::Import { body, .. } | Stmt::FromImport { body, .. }) = st else { unreachable!("checked above") };
            drop_unused(body, done);
        } else if let (Some(_), Some((_, done))) = (class_like(st), class_like(done)) {
            let kept = names(done);
            body_mut(st).retain(|m| method_instance_name(m).is_none_or(|n| kept.contains(n)));
        }
    }
}

/// `stmts` に、テンプレートのメソッドを持つクラスがあるか（取り込んだモジュールも見る）。
pub(super) fn declared_in(stmts: &[Stmt]) -> bool {
    let mut names = HashSet::new();
    crate::nested_templates::note_method_names(stmts, &mut names);
    !names.is_empty()
}

/// 枠 `t` の `at` 番目の文が、テンプレートのメソッドを持つクラスなら覚える。
pub(super) fn note_class(t: &mut Templates, st: &Stmt, at: usize) {
    let known = |c: &MethodClass| matches!(c.place, ClassPlace::At(i) if i == at);
    if class_like(st).is_some_and(|(_, body)| body.iter().any(|m| template_fn_name(m).is_some())) && !t.method_classes.iter().any(known) {
        t.method_classes.push(MethodClass { place: ClassPlace::At(at), seen: 0, refused: Vec::new() });
    }
}

/// REPL の次のブロックの枠にする: `previous`（前のブロックまでの文）の中の位置を、宣言の写しに替える。
///
/// 前のブロックで求められた具体化（先頭の `old` 個）は、前のブロックのクラスにはもう置いてある（無いのは、型検査が使わないとして消したもの）。
/// 後で宣言するクラスにはまた置く（前のブロックの関数が、protocol を通して呼びうる）。
pub(super) fn continue_from(t: &mut Templates, previous: &[Stmt], old: usize) {
    fn seen(t: &mut Templates, old: usize) {
        t.method_classes.iter_mut().for_each(|c| c.seen = old);
        t.modules.values_mut().for_each(|f| seen(&mut f.templates, old));
    }
    seen(t, old);
    for c in &mut t.method_classes {
        if let ClassPlace::At(at) = c.place {
            c.place = ClassPlace::Previous(Box::new(previous[at].clone()));
        }
    }
}

/// `st` の中の `x.conv[int]` を、メソッド `conv[int]` を引く形に直し、具体化を求める。`chain` は、`st` を作った具体化の連鎖。
pub(super) fn request_sites(m: &mut Mono, st: &mut Stmt, chain: &[String]) -> Result<(), String> {
    if m.method_names.is_empty() {
        return Ok(());
    }
    let mut pass = Sites { m, chain, failed: None };
    in_stmt(&mut pass, st);
    pass.failed.map_or(Ok(()), Err)
}

struct Sites<'a> {
    m: &'a mut Mono,
    chain: &'a [String],
    failed: Option<String>,
}

impl Sites<'_> {
    fn rewrite(&mut self, e: &mut Expr) {
        let Expr::TemplateInstantiate { base, type_args } = e else { return };
        // `m.Box[int]`（取り込んだモジュールのテンプレート）
        if base.dotted_path().is_some_and(|p| self.m.templates.imports_template(&p)) {
            return;
        }
        let (Expr::Attr { attr, .. } | Expr::TraitAccess { attr, .. }) = &mut **base else { return };
        if !self.m.method_names.contains(attr.as_str()) {
            return;
        }
        let module = self.m.templates.module.clone();
        let identity: Vec<String> = type_args.iter().map(|a| crate::module_path::program_absolute(self.m.names.identity(a, &module))).collect();
        let name = crate::template_subst::instance_name(attr, &identity);
        if !self.m.requests[self.m.old_requests..].iter().any(|r| r.name == name) {
            if self.chain.len() >= INSTANCE_DEPTH {
                self.failed.get_or_insert_with(|| endless_instantiation(self.chain, &name));
                return;
            }
            self.m.requests.push(Request {
                method: attr.clone(),
                name: name.clone(),
                args: type_args.clone(),
                module,
                chain: self.chain.to_vec(),
                placed: false,
                unmet: None,
            });
        }
        *attr = name;
        *e = std::mem::replace(&mut **base, Expr::None);
    }
}

impl Rewriter for Sites<'_> {
    fn skips(&mut self, st: &Stmt) -> bool {
        self.failed.is_some() || matches!(st, Stmt::MetaDecorated { .. } | Stmt::MetaFnDef { .. }) || has_type_params(st)
    }

    fn expr(&mut self, e: &mut Expr) {
        match e {
            Expr::Call { func, .. } => self.rewrite(func),
            e => self.rewrite(e),
        }
    }
}

/// 求められた具体化を、今の枠の `out` にあるクラス（取り込んだモジュールのものも）の全部に置く。
pub(super) fn place(m: &mut Mono, out: &mut Vec<Stmt>) -> Result<(), String> {
    // 置いた具体化の本体が、別の具体化を求めうる
    while !m.requests.is_empty() && place_once(m, out)? {}
    Ok(())
}

/// 1 つでも置いたら真。
fn place_once(m: &mut Mono, out: &mut Vec<Stmt>) -> Result<bool, String> {
    let mut any = false;
    let mut c = 0;
    while c < m.templates.method_classes.len() {
        let class = &mut m.templates.method_classes[c];
        let mut todo = std::mem::take(&mut class.refused);
        todo.extend(class.seen..m.requests.len());
        class.seen = m.requests.len();
        for r in todo {
            any |= place_in_class(m, out, c, r)?;
        }
        c += 1;
    }
    for key in m.templates.module_keys() {
        // ⚠ 前のブロックで読み込んだモジュールは、置くものがあるときだけ `import` 文を置き直す（[`in_module`]）
        if m.templates.modules[&key].wants_methods(&m.requests, out) {
            any |= in_module(m, &key, out, |m, body, _| place_once(m, body))?;
        }
    }
    Ok(any)
}

/// 枠 `t`（文の並びは `stmts`）のクラスに、まだ置いていない具体化がありうるか。
pub(super) fn wanted_in(t: &Templates, stmts: &[Stmt], requests: &[Request]) -> bool {
    let unseen = |c: &MethodClass| {
        let st = match &c.place {
            ClassPlace::At(at) => &stmts[*at],
            ClassPlace::Previous(st) => st,
        };
        let new = c.refused.iter().copied().chain(c.seen..requests.len());
        new.into_iter().any(|r| !missing(st, &requests[r]).is_empty())
    };
    t.method_classes.iter().any(unseen) || t.modules.values().any(|f| f.wants_methods(requests, stmts))
}

/// クラス `st` の、`r` の具体化がまだ無いテンプレートのメソッド: 本体の中の位置・宣言・具体化の名前。
fn missing(st: &Stmt, r: &Request) -> Vec<(usize, Stmt, String)> {
    let (_, body) = class_like(st).expect("only classes, traits and protocols are noted");
    let placed: HashSet<&str> = body.iter().filter_map(method_instance_name).collect();
    let mut found = Vec::new();
    for (i, member) in body.iter().enumerate() {
        let Some(n) = template_fn_name(member).filter(|n| bare_method(n) == r.method) else { continue };
        let name = format!("{n}{}", &r.name[r.method.len()..]);
        if !placed.contains(name.as_str()) {
            found.push((i, member.clone(), name));
        }
    }
    found
}

/// 今の枠の `c` 番目のクラスに、`r` 番目の具体化を置く。
fn place_in_class(m: &mut Mono, out: &mut Vec<Stmt>, c: usize, r: usize) -> Result<bool, String> {
    let st = match &m.templates.method_classes[c].place {
        ClassPlace::At(at) => &out[*at],
        ClassPlace::Previous(st) => st,
    };
    // 型引数を取るクラスは、具体化したクラスのほうに置く
    if matches!(st, Stmt::ClassDef { template_params, .. } if !template_params.is_empty()) {
        return Ok(false);
    }
    // 型引数を取る trait・protocol の本体は、型変数のまま（写しを持つクラスの中で決まる）
    let generic = has_type_params(st);
    let wanted = missing(st, &m.requests[r]);
    if wanted.is_empty() {
        return Ok(false);
    }
    let request = &m.requests[r];
    let there = request.args.iter().map(|a| m.names.translate(a, &request.module, &m.templates.module));
    // ⚠ ここでは `Err` を返さない: `x.conv[Mode]` の `x` が、このモジュールのクラスとは限らない
    let args = match there.collect::<Result<Vec<_>, _>>() {
        Ok(args) => args,
        Err(e) => {
            m.requests[r].unmet = Some(e);
            return Ok(false);
        }
    };
    let mut chain = request.chain.clone();
    chain.push(request.name.clone());
    let mut placed = false;
    for (i, decl, name) in wanted.into_iter().rev() {
        if let Err(e) = m.fits(&decl, &name, &args) {
            m.requests[r].unmet = Some(e);
            if m.templates.method_classes[c].refused.last() != Some(&r) {
                m.templates.method_classes[c].refused.push(r);
            }
            continue;
        }
        let mut inst = m.make_instance(&decl, &name, &args)?;
        crate::template_subst::mark_nested_statics(&mut inst, &args);
        if !generic {
            instantiate_locals(m, &mut inst)?;
            request_sites(m, &mut inst, &chain)?;
            instantiate_sites_in(m, &inst, out, &mut chain.clone())?;
        }
        match &mut m.templates.method_classes[c].place {
            ClassPlace::At(at) => body_mut(&mut out[*at]).insert(i + 1, inst),
            ClassPlace::Previous(st) => {
                let class = class_like(st).expect("checked above").0.to_string();
                m.late_methods.push(LateMethod { class, method: inst.clone() });
                body_mut(st).insert(i + 1, inst);
            }
        }
        placed = true;
    }
    m.requests[r].placed |= placed;
    Ok(placed)
}

fn body_mut(st: &mut Stmt) -> &mut Vec<Stmt> {
    match st {
        Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } | Stmt::ProtocolDef { body, .. } => body,
        _ => unreachable!("only classes, traits and protocols are noted"),
    }
}

/// 個数や制約が合わず、どのクラスにも置けなかった具体化があれば、そのエラー。
pub(super) fn check_requests(m: &mut Mono) -> Result<(), String> {
    match m.requests[m.old_requests..].iter().position(|r| !r.placed && r.unmet.is_some()) {
        Some(i) => Err(m.requests[m.old_requests + i].unmet.take().expect("checked above")),
        None => Ok(()),
    }
}

/// `import` 文ごとの、同じモジュールの本体の写しのクラスに、同じ具体化を持たせる（走る本体は、最初の `import` のものだけ）。
pub fn share(stmts: &mut [Stmt]) {
    let mut found = Found::new();
    collect(stmts, &mut found);
    if !found.is_empty() {
        spread(stmts, &found);
    }
}

/// モジュールの名前とクラスの名前 → 具体化。
type Found = HashMap<(String, String), Vec<Stmt>>;

fn collect(stmts: &[Stmt], found: &mut Found) {
    for (_, module, body) in stmts.iter().filter_map(arrow_import) {
        collect(body, found);
        for (class, members) in body.iter().filter_map(class_like) {
            for inst in members.iter().filter(|s| method_instance_name(s).is_some()) {
                let all = found.entry((module.join("."), class.to_string())).or_default();
                if !all.iter().any(|s| method_instance_name(s) == method_instance_name(inst)) {
                    all.push(inst.clone());
                }
            }
        }
    }
}

fn spread(stmts: &mut [Stmt], found: &Found) {
    for st in stmts {
        if arrow_import(st).is_none() {
            continue;
        }
        let (Stmt::Import { module, body, .. } | Stmt::FromImport { module, body, .. }) = st else { unreachable!("checked above") };
        spread(body, found);
        let module = module.join(".");
        for class in body {
            let Some(all) = class_like(class).and_then(|(c, _)| found.get(&(module.clone(), c.to_string()))) else { continue };
            add_methods(class, all.iter().cloned());
        }
    }
}

/// クラスなどの宣言 `st` の本体に、まだ無い具体化を足す。
fn add_methods(st: &mut Stmt, instances: impl Iterator<Item = Stmt>) {
    let body = body_mut(st);
    let had: HashSet<String> = body.iter().filter_map(method_instance_name).map(str::to_string).collect();
    body.extend(instances.filter(|inst| method_instance_name(inst).is_some_and(|n| !had.contains(n))));
}
