// type_check/refine/checked.rs — 関数の条件を実行時に確かめる式と、`!checked` が置く関数（dependent_types_plan.md の D-14）。
//
// メタ関数の展開（`crate::meta_expand`）から呼ばれる。展開は型検査の前に走るので、ここが見るのは展開済みの前の文と、その関数の宣言
// だけ。何を確かめるかの求め方は、Python から呼ぶメソッドの入口（`lower` の `checked_entry`）と同じ（`Tables::runtime_checks`）。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::build::{mentions, solve_for, At};
use super::lower::replace_names;
use super::sigs::{FnInfo, Same, Tables};
use super::ty::{strip_values, TagRef, Ty};
use crate::ast::{BinOp, CallArg, DepExpr, DepSig, Expr, Param, Stmt, ValueParam};
use crate::dep_syntax::shown;
use crate::token::Span;

/// 呼ぶ側が示すこと 1 つ。
pub(crate) struct Condition {
    /// 実行時に確かめる式。値テンプレート `N` は、引数から求める式（`len(xs)`）に直してある
    pub(crate) code: Expr,
    /// 書いたままの形（`N > 0`・`len(b) == N`）
    pub(crate) text: String,
    /// 合わないときの文面
    pub(crate) message: String,
}

/// 宣言が書かれている所。
#[derive(Clone, Copy)]
pub(crate) struct Scene<'a> {
    /// 同じファイルの、前に書かれた（展開済みの）最上位の文
    pub(crate) before: &'a [Stmt],
    /// メソッドなら、そのクラスか trait（本体はまだ途中でもよい）
    pub(crate) owner: Option<&'a Stmt>,
    /// このファイルのどこかで宣言しているタグ
    pub(crate) tags: &'a HashSet<String>,
}

/// 関数の定義 `def` を呼ぶ側が示すこと。実行時に確かめられないものがあれば、その理由。
pub(crate) fn conditions(scene: Scene, def: &Stmt) -> Result<Vec<Condition>, String> {
    Reader::new(scene, def)?.conditions()
}

/// `{ }` に書いた前提条件の式（書いた順）。クラスの値テンプレート `N` は `self.N`、関数の値テンプレートは書いたまま。
pub(crate) fn preconditions(scene: Scene, def: &Stmt) -> Result<Vec<Expr>, String> {
    let reader = Reader::new(scene, def)?;
    Ok(reader.f.conds.iter().map(|c| reader.on_self(c)).collect())
}

/// `f` の条件を実行時に確かめてから `f` を呼ぶ関数 `f_checked`。確かめるものが無い・呼び直せない形なら、その理由。
///
/// ⚠ 足した式の番号は仮のもの。呼ぶ側がファイルの番号に振り直す（`template_subst::subst_stmt_renumbered`）。
pub(crate) fn checked_fn(scene: Scene, def: &Stmt) -> Result<Stmt, String> {
    Reader::new(scene, def)?.checked_fn(def)
}

struct Reader {
    tables: Tables,
    f: FnInfo,
    /// クラスの値テンプレート。メソッドの中では `self.N` と読む
    class_values: Vec<String>,
    at: At,
    /// 引数から求められる値テンプレートと、その式。前のものは後のものの中に現れない
    defs: Vec<(String, Expr)>,
    /// 値テンプレートの式が最初の要素を読むリスト（空だと計算できない）
    needs: Vec<(String, Vec<Expr>)>,
}

impl Reader {
    fn new(scene: Scene, def: &Stmt) -> Result<Self, String> {
        let Stmt::FnDef { src, params, .. } = def else {
            return Err("only a function (`fn`) can have conditions".to_string());
        };
        let mut tables = Tables::collect(scene.before);
        let class = scene.owner.and_then(|c| tables.add_owner(c));
        let f = tables.fn_info(def, &Rc::from(""), class.as_ref().map(|c| (&*c.name, &*c.written)));
        let words = |t: &str| -> Vec<String> { strip_values(t).split(|c: char| !(c.is_alphanumeric() || c == '_')).map(str::to_string).collect() };
        let later = |w: &String| scene.tags.contains(w) && tables.tag_in("", w).is_none();
        if let Some(t) = params.iter().filter_map(|p| p.type_ann.as_deref()).flat_map(words).find(later) {
            return Err(format!("the tag `{t}` must be declared before `{}`", f.shown));
        }
        for t in f.params.iter().filter_map(|p| p.ty.as_deref()) {
            if let Some(c) = undeclared(&tables, t) {
                return Err(format!("the class `{c}` must be declared before `{}`", f.shown));
            }
        }
        let at = At(src.as_ref().and_then(|r| r.tokens.get(r.start)).map_or_else(Span::unknown, |t| t.span.clone()));
        let mut defs: Vec<(String, Expr)> = Vec::new();
        let mut needs: Vec<(String, Vec<Expr>)> = Vec::new();
        for d in tables.definitions(&f, &f.values, &at) {
            let mut lists = d.needs;
            // 前のものを使うなら、それが要るものも要る
            needs.iter().filter(|(n, _)| mentions(&d.expr, n)).for_each(|(_, xs)| lists.extend(xs.iter().map(|x| at.copy(x))));
            let e = replaced(&at, &d.expr, &defs);
            needs.push((d.name.clone(), lists));
            defs.push((d.name, e));
        }
        let class_values = match f.is_static {
            true => Vec::new(),
            false => class.map(|c| c.values.to_vec()).unwrap_or_default(),
        };
        Ok(Reader { tables, f, class_values, at, defs, needs })
    }

    /// 値テンプレートの名前を、引数から求める式に直した写し。
    fn resolved(&self, e: &Expr) -> Expr {
        self.on_self(&replaced(&self.at, e, &self.defs))
    }

    /// クラスの値テンプレートの名前 `N` を `self.N` に直した写し。
    fn on_self(&self, e: &Expr) -> Expr {
        let mut e = self.at.copy(e);
        replace_names(&mut e, &|n| self.class_values.iter().any(|v| v == n).then(|| self.at.attr(self.at.ident("self"), n)));
        e
    }

    /// `have == want` が、値テンプレートを決めているだけか（いつも成り立つ）。
    fn defines(&self, have: &Expr, want: &Expr) -> bool {
        self.f.values.iter().any(|n| {
            let solved = solve_for(&self.at, n, want, self.at.copy(have)).map(|e| shown(&self.resolved(&e)));
            solved.is_some() && solved == self.defs.iter().find(|(m, _)| m == n).map(|(_, e)| shown(e))
        })
    }

    fn conditions(&self) -> Result<Vec<Condition>, String> {
        let (f, at) = (&self.f, &self.at);
        let checks = self.tables.runtime_checks(f, at);
        if !checks.all {
            return Err(format!("the parameters of `{}` have value templates or tags that cannot be checked at run time", f.shown));
        }
        let requires = |code: Expr, text: String| Condition { code, message: format!("`{}` requires `{text}`", f.shown), text };
        let mut out = Vec::new();
        // 条件の式が最初の要素を読むリストが空なら、何も比べられない
        let mut lists: Vec<String> = Vec::new();
        let hidden = self.tables.hidden_values(f);
        for (n, xs) in &self.needs {
            let read = |e: &Expr| mentions(e, n);
            let compared = checks.values.iter().any(|s| !self.defines(&s.have, &s.want) && read(&s.want)) || f.conds.iter().any(read);
            for x in xs.iter().filter(|_| compared || hidden.iter().any(|h| h.name == *n)) {
                let code = at.filled(at.copy(x));
                if !lists.contains(&shown(x)) {
                    lists.push(shown(x));
                    out.push(requires(at.copy(&code), shown(&code)));
                }
            }
        }
        for s in checks.values.iter().filter(|s| !self.defines(&s.have, &s.want)) {
            out.push(requires(s.test(at, self.resolved(&s.want)), format!("{} == {}", shown(&s.have), shown(&s.want))));
        }
        for e in &checks.each {
            // 比べる長さを、ほかのリストの最初の要素から読むなら、そのリストが空でないか、比べる要素が無いこと
            let first = self.needs.iter().filter(|(n, _)| e.mentions(n)).flat_map(|(_, xs)| xs);
            for x in first.filter(|x| shown(x) != shown(&e.path) && !lists.contains(&shown(x)) && !self.same_length(x, &e.path)) {
                let code = at.bin(BinOp::Or, at.filled(at.copy(x)), at.bin(BinOp::Eq, at.len(at.copy(&e.path)), Expr::Int(0)));
                out.push(requires(at.copy(&code), shown(&code)));
            }
            for n in e.free_lengths(&|e| self.resolved(e)) {
                let least = |n: Expr| at.bin(BinOp::GtEq, n, Expr::Int(0));
                out.push(requires(least(self.resolved(&n)), shown(&least(n))));
            }
            let code = at.is_type(at.copy(&e.path), &e.ty.with_values(&|e| self.resolved(e)).without_tags());
            out.push(Condition { text: shown(&code), code, message: format!("`{}` requires `{}` to be `{}`", f.shown, shown(&e.path), e.ty.without_tags()) });
        }
        for (path, tag) in &checks.tags {
            let code = at.call(at.path(&self.test_of(tag)?), vec![CallArg::Positional(at.copy(path))]);
            let message = format!("`{}` requires `{}` to be `{}`", f.shown, shown(path), tag.written);
            out.push(Condition { text: shown(&code), code, message });
        }
        for c in &f.conds {
            let code = self.resolved(c);
            // `{n == N}` が値テンプレートを決めているとき
            if !matches!(&code, Expr::BinOp { op: BinOp::Eq, left, right, .. } if shown(left) == shown(right)) {
                out.push(requires(code, shown(c)));
            }
        }
        Ok(out)
    }

    /// リスト `a` と `b` の長さが同じだと、宣言した型から分かるか（`list[..]<|N|>` が 2 つ）。
    fn same_length(&self, a: &Expr, b: &Expr) -> bool {
        let checks = self.tables.runtime_checks(&self.f, &self.at);
        let of = |x: &Expr| checks.values.iter().find(|s| shown(&s.have) == format!("len({})", shown(x))).map(|s| shown(&s.want));
        of(a).is_some() && of(a) == of(b)
    }

    /// タグを確かめる関数の、このファイルでの書き方。
    fn test_of(&self, tag: &TagRef) -> Result<String, String> {
        let Some((_, info)) = self.tables.tag_in("", &tag.written) else {
            return Err(format!("the tag `{}` is not declared", tag.written));
        };
        self.tables.tag_test(info).map_err(|why| format!("the tag `{}` cannot be checked: {why}", tag.written))?;
        let by = self.tables.resolve_in(&info.module, &info.by);
        let near = match tag.written.rsplit_once('.') {
            Some((m, _)) => format!("{m}.{}", info.by),
            None => info.by.clone(),
        };
        if self.tables.resolve_in("", &near) == by {
            return Ok(near);
        }
        self.tables.name_for("", &by).ok_or_else(|| {
            format!("`{}` is checked by `{by}`, which this file does not import; import it as well", tag.written)
        })
    }

    fn checked_fn(&self, def: &Stmt) -> Result<Stmt, String> {
        let (f, at) = (&self.f, &self.at);
        let Stmt::FnDef { name, template_params, params, return_type, is_static, is_class_method, access, dep, .. } = def else {
            return Err("only a function (`fn`) can have conditions".to_string());
        };
        if name == "__init__" {
            return Err("a constructor cannot be called again by another method; check its arguments in a function that builds the object".to_string());
        }
        let of_trait = f.class.as_ref().is_some_and(|c| self.tables.ifaces.contains_key(&**c));
        if of_trait && (*is_static || *is_class_method) {
            return Err(format!("`{}` does not take `self`, so the checked version could not call the method of the class that implements the trait", f.shown));
        }
        if params.iter().any(|p| p.variadic) {
            return Err(format!("the `...` parameter of `{}` cannot be passed on", f.shown));
        }
        let conditions = self.conditions()?;
        if conditions.is_empty() {
            return Err(format!("`{}` has no condition to check", f.shown));
        }

        let kept = self.kept();
        // 宣言に残す値テンプレート: 型を残した仮引数が決めるものと、呼ぶ側が書くもの（`zeros<|3|>()`）
        let declared = |n: &str| self.deciding(n).is_none_or(|p| kept.contains(p));
        let values: Vec<ValueParam> =
            dep.iter().flat_map(|d| &d.values).filter(|v| declared(&v.name)).map(|v| ValueParam { span: at.0.clone(), ..v.clone() }).collect();
        let plain = |t: &String| self.tables.core_ann("", t).into_owned();
        let params: Vec<Param> = params
            .iter()
            .map(|p| Param { type_ann: p.type_ann.as_ref().map(|t| if kept.contains(&p.name) { self.tables.ty("", t).without_tags() } else { plain(t) }), ..p.clone() })
            .collect();
        // 結果の型は、残した値テンプレートで書けるときだけそのまま。タグはいつも残せる
        let return_type = return_type.as_ref().map(|t| {
            let mut lost = false;
            self.tables.ty("", t).each_value(&mut |e| lost |= f.values.iter().any(|n| !declared(n) && mentions(e, n)));
            if lost { strip_values(t).into_owned() } else { t.clone() }
        });

        let member = !*is_static && f.class.is_some();
        let receiver = match (&f.class, params.first()) {
            (Some(_), Some(p)) if member => Some(p.name.clone()),
            (Some(c), _) => Some(c.rsplit('.').next().unwrap_or(c).to_string()),
            (None, _) => None,
        };
        let mut callee = match receiver {
            Some(r) => at.attr(at.ident(&r), name),
            None => at.ident(name),
        };
        if !template_params.is_empty() {
            callee = Expr::TemplateInstantiate { base: Box::new(callee), type_args: template_params.iter().map(|t| t.name.clone()).collect() };
        }
        if f.values.iter().any(|n| self.deciding(n).is_none()) {
            let values = f.values.iter().map(|n| if declared(n) { at.ident(n) } else { self.resolved(&at.ident(n)) }).collect();
            callee = Expr::Dep(Box::new(DepExpr::ValueArgs { base: callee, values }));
        }
        let args = params.iter().skip(usize::from(member)).map(|p| CallArg::Positional(at.ident(&p.name))).collect();
        let call = at.call(callee, args);

        let mut body: Vec<Stmt> = conditions.into_iter().map(|c| at.require(c.code, c.message)).collect();
        body.push(match return_type.as_deref() {
            None | Some("None") => Stmt::Expr(call, at.0.clone()),
            Some(_) => Stmt::Return(Some(call), at.0.clone()),
        });
        Ok(Stmt::FnDef {
            name: format!("{name}_checked"),
            template_params: template_params.clone(),
            params,
            return_type,
            body,
            is_abstract: false,
            is_static: *is_static,
            is_class_method: *is_class_method,
            decorators: Vec::new(),
            access: access.clone(),
            src: None,
            dep: DepSig { values, ..DepSig::default() }.boxed(),
        })
    }

    /// 値テンプレート `n` を決める仮引数。`None`: 引数からは決まらない。空文字列: 前提条件（`{n == N}`）が決める。
    fn deciding(&self, n: &str) -> Option<&str> {
        let (_, e) = self.defs.iter().find(|(m, _)| m == n)?;
        let by_type = |name: &str, t: &Ty| {
            let c = self.tables.value_checks(t, self.at.ident(name), &self.f.module, &self.at);
            c.values.iter().any(|Same { have, want, .. }| {
                solve_for(&self.at, n, want, self.at.copy(have)).is_some_and(|d| shown(&self.resolved(&d)) == shown(e))
            })
        };
        let p = self.f.params.iter().find(|p| p.ty.as_deref().is_some_and(|t| by_type(&p.name, t)));
        Some(p.map_or("", |p| &*p.name))
    }

    /// 型を書いたまま残せる仮引数: 型の中の `<| |>` が、残す値テンプレートを決めるだけのもの（呼ぶ側に示すことが無い）。
    /// タグは外す。
    fn kept(&self) -> HashSet<String> {
        let checks = |p: &super::sigs::ParamInfo| {
            let t = p.ty.as_deref().filter(|t| t.refined())?;
            Some(self.tables.value_checks(t, self.at.ident(&p.name), &self.f.module, &self.at))
        };
        let mut wants: HashMap<String, Vec<Expr>> = HashMap::new();
        for p in &self.f.params {
            if let Some(c) = checks(p).filter(|c| c.each.is_empty() && c.values.iter().all(|s| self.defines(&s.have, &s.want))) {
                wants.insert(p.name.to_string(), c.values.into_iter().map(|s| s.want).collect());
            }
        }
        // 残さない仮引数が決める値テンプレートを読む型は、残せない
        loop {
            let lost = |n: &String| self.deciding(n).is_some_and(|p| !wants.contains_key(p));
            let gone: Vec<&String> = self.f.values.iter().filter(|n| lost(n)).collect();
            let bad = wants.iter().find(|(_, es)| es.iter().any(|e| gone.iter().any(|n| mentions(e, n)))).map(|(p, _)| p.clone());
            match bad {
                Some(p) => wants.remove(&p),
                None => return wants.into_keys().collect(),
            };
        }
    }
}

/// 名前を `defs` の式に置き換えた写し。
fn replaced(at: &At, e: &Expr, defs: &[(String, Expr)]) -> Expr {
    let mut e = at.copy(e);
    replace_names(&mut e, &|n| defs.iter().find(|(m, _)| m == n).map(|(_, d)| at.copy(d)));
    e
}

/// 値テンプレートを付けて書いてあるのに、まだ宣言されていないクラス。
fn undeclared(tables: &Tables, t: &Ty) -> Option<String> {
    let any = |ts: &[Ty]| ts.iter().find_map(|t| undeclared(tables, t));
    match t {
        Ty::Named { name, args, values } => {
            let head = t.head();
            let missing = values.is_some() && name != "list" && tables.class_in("", &head).is_none() && tables.iface_in("", &head).is_none();
            if missing { Some(head) } else { any(args) }
        }
        Ty::Union(ts) | Ty::Intersection(ts) => any(ts),
        Ty::Tagged(t, _) => undeclared(tables, t),
        Ty::Plain(_) => None,
    }
}
