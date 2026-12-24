// type_check/refine/lower/runtime.rs — 消した構文木に足す、実行時の確かめ: 型テスト（`x is list[int]<|3|>`）と、Python・`getattr` /
// `setattr` から条件つきのメソッド・フィールドに入る所（dependent_types_plan.md の D-8）。

use super::*;

impl Lower<'_> {
    /// タグを実行時に確かめる文。
    pub(super) fn require_tag(&self, path: &Expr, tag: &super::super::ty::TagRef, message: String, at: &At) -> Stmt {
        let holds = at.call(at.attr(at.path(&tag.written), TAG_HOLDS), vec![CallArg::Positional(at.copy(path))]);
        at.require(holds, message)
    }

    /// メソッド `m`（`s` は消した後の定義）の条件を実行時に確かめてから `self.m(..)` を呼ぶ入口。確かめられなければ、いつも例外。
    pub(super) fn checked_entry(&mut self, s: &Stmt, c: &ClassInfo, f: &FnInfo) -> Stmt {
        let at = self.here();
        let mut entry = s.clone();
        let Stmt::FnDef { name, params, return_type, body, decorators, is_static, template_params, dep, .. } = &mut entry else { return entry };
        *name = format!("{CHECKED}{}", f.name);
        decorators.clear();
        // 入口の中では、条件はまだ確かめていない
        *dep = None;
        let checks = self.tables.runtime_checks(f, &at);
        let defs = self.tables.definitions(f, &f.values, &at);
        let variadic = params.iter().any(|p| p.variadic);
        if !checks.all || variadic || *is_static || !template_params.is_empty() || defs.len() < f.values.len() {
            let why = format!("'{}.{}' has value arguments, tags or a precondition that cannot be checked at run time; call it from Arrow code", c.name, f.name);
            *body = vec![at.raise("TypeError", why)];
            return entry;
        }
        let hidden = self.tables.hidden_values(f);
        *body = Vec::new();
        for d in &defs {
            self.entry_value(f, d, &hidden, &at, body);
        }
        for s in &checks.values {
            let message = format!("`{}` requires `{} == {}`", f.shown, shown(&s.have), shown(&s.want));
            body.push(at.require(s.test(&at, self.class_values(&s.want, &at)), message));
        }
        for e in &checks.each {
            let value = |e: &Expr| match e {
                Expr::Ident { name, .. } => defs.iter().find(|d| d.name == *name).map_or_else(|| e.clone(), |d| d.expr.clone()),
                e => e.clone(),
            };
            for n in e.free_lengths(&value) {
                let least = at.bin(BinOp::GtEq, self.class_values(&n, &at), Expr::Int(0));
                body.push(at.require(least, format!("`{}` requires `{} >= 0`", f.shown, shown(&n))));
            }
            let message = format!("`{}` requires `{}` to be `{}`", f.shown, shown(&e.path), e.ty.without_tags());
            body.push(at.require(self.each_test(e, &at), message));
        }
        body.extend(checks.tags.iter().map(|(path, t)| self.require_tag(path, t, format!("`{}` requires `{}` to be `{}`", f.shown, shown(path), t.written), &at)));
        for e in &f.conds {
            let cond = self.runtime_condition(e, &at);
            body.push(at.require(cond, format!("`{}` requires `{}`", f.shown, shown(e))));
        }
        let args = params.iter().skip(1).map(|p| CallArg::Positional(at.ident(&p.name))).collect();
        // `class_method` の受け手は `self` という名前とは限らない
        let this = params.first().map_or("self", |p| &*p.name);
        let call = at.call(at.attr(at.ident(this), &f.name), args);
        body.push(match return_type.as_deref() {
            None | Some("None") => Stmt::Expr(call, at.0.clone()),
            Some(_) => Stmt::Return(Some(call), at.0.clone()),
        });
        entry
    }

    /// 確認用の入口で、値テンプレート `d` を引数から決める文。
    ///
    /// 要素から計算するものは、リストが空なら決まらない。本体が読むなら例外、読まないなら（確かめる要素も無いので）どの値でもよい。
    fn entry_value(&self, f: &FnInfo, d: &Def, hidden: &[Hidden], at: &At, body: &mut Vec<Stmt>) {
        let ty = f.value_type(&d.name);
        let mut e = self.class_values(&d.expr, at);
        if hidden.iter().any(|h| h.name == d.name) || !f.values.is_int(&d.name) {
            for x in &d.needs {
                let message = format!("`{}` finds `{}` in the first element of `{}`, which is empty", f.shown, d.name, shown(x));
                body.push(at.require(at.filled(self.class_values(x, at)), message));
            }
        } else if let Some(filled) = d.needs.iter().map(|x| at.filled(self.class_values(x, at))).reduce(|a, b| at.bin(BinOp::And, a, b)) {
            e = at.either(filled, ty, e, Expr::Int(0));
        }
        body.push(at.let_value(&d.name, ty, e));
    }

    /// 容器の要素の全部で `e.checks` が成り立つ、という式。
    fn each_test(&self, e: &Each, at: &At) -> Expr {
        at.every(&e.item, at.copy(&e.over), self.all_tests(&e.checks, at).unwrap_or(Expr::Bool(true)))
    }

    /// 値テンプレートについて確かめることの全部を `and` でつないだ式。無ければ `None`。
    fn all_tests(&self, c: &Checks, at: &At) -> Option<Expr> {
        let values = c.values.iter().map(|s| s.test(at, self.class_values(&s.want, at)));
        values.chain(c.each.iter().map(|e| self.each_test(e, at))).reduce(|a, b| at.bin(BinOp::And, a, b))
    }

    /// 型に `<| |>` かタグを持つ `mut` フィールドへ、確かめてから書く入口。
    pub(super) fn checked_setter(&self, name: &str, field: &FieldInfo, c: &ClassInfo) -> Stmt {
        let at = self.here();
        let value = "value";
        let checks = self.tables.value_checks(&field.ty, at.ident(value), &c.module, &at);
        // 実行時のクラスの名前と同じく、モジュールの名前は付けない
        let shown_field = format!("{}.{name}", c.name.rsplit('.').next().unwrap_or(&c.name));
        let mut body = Vec::new();
        if checks.all {
            // 文面では、値の代わりにフィールドの名前を出す
            let named = |e: &Expr| {
                let mut e = e.clone();
                replace_names(&mut e, &|n| (n == value).then(|| at.ident(&shown_field)));
                shown(&e)
            };
            for s in &checks.values {
                let message = format!("`{} == {}` is required", named(&s.have), shown(&s.want));
                body.push(at.require(s.test(&at, self.class_values(&s.want, &at)), message));
            }
            for e in &checks.each {
                let message = format!("`{}` must be `{}`", named(&e.path), e.ty.without_tags());
                body.push(at.require(self.each_test(e, &at), message));
            }
            body.extend(checks.tags.iter().map(|(path, t)| self.require_tag(path, t, format!("`{}` must be `{}`", named(path), t.written), &at)));
            body.push(at.store(name, at.ident(value)));
        } else {
            let why = format!("the value arguments and tags of the type of '{shown_field}' cannot be checked at run time; set it from Arrow code");
            body.push(at.raise("TypeError", why));
        }
        let ann = self.tables.core_ann(&c.module, &field.ann).into_owned();
        let param = |name: &str, mutable: bool, type_ann: Option<String>| Param { name: name.to_string(), mutable, type_ann, default: None, variadic: false };
        method_def(format!("{CHECKED_SET}{name}"), vec![param("self", true, None), param(value, false, Some(ann))], body)
    }

    /// `x is C<|3|>` → `x is C and x.N == 3`、`x is list<|3|>` → `x is list and len(x) == 3`、`is not` はその否定。絞り込みは、足した `and` の左側から型検査が読む（`TypeChecker::detect_type_guard`）。
    ///
    /// 要素の型（`list[float]` の `float`）は実行時に確かめられないので、もう分かっている型だけを書ける（`Flow::check_testable`）。
    pub(super) fn sized_test(&mut self, e: &mut Expr) {
        let Expr::IsType { expr, negated, type_name, span, .. } = e else { return };
        let at = At(span.clone());
        let written = parse(type_name);
        self.expr(expr);
        // 値の部分が 2 度読むので、読むだけの式に限る
        fn plain(e: &Expr) -> bool {
            match e {
                Expr::Ident { .. } => true,
                Expr::Attr { object, .. } => plain(object),
                Expr::Subscript { object, index, .. } => plain(object) && matches!(**index, Expr::Int(_)),
                _ => false,
            }
        }
        let tests = self.type_test(&written, expr, 0, &at).filter(|_| plain(expr));
        let Some((head, tests)) = tests else {
            let why = match plain(expr) {
                true => "a type test can check only the value arguments of `list` and of a class, also inside `list`, `tuple` and the values of `dict`",
                false => "the tested value is read more than once; put it in a variable first",
            };
            let ty = type_name.clone();
            self.report(Some(at.0.clone()), ProblemKind::BadPlace { ty, why: why.to_string() });
            self.ty(type_name);
            return;
        };
        *type_name = head;
        self.changed = true;
        let negated = std::mem::take(negated);
        let guard = std::mem::replace(e, Expr::None);
        let all = tests.into_iter().fold(guard, |a, b| at.bin(BinOp::And, a, b));
        *e = if negated { at.not(all) } else { all };
    }

    /// `x is t` を確かめる、型の名前（`list` / `C[int]`）と、それに続く条件。`depth`: 容器の中に入った数。
    fn type_test(&self, t: &Ty, x: &Expr, depth: usize, at: &At) -> Option<(String, Vec<Expr>)> {
        let Ty::Named { name, args, values } = t else { return None };
        let bare = is_container(name);
        let head = if bare { name.clone() } else { t.head() };
        // 変数は、`and` の右側では絞り込んだ型で読める（`TypeChecker::added_guard`）
        let read = || match x {
            Expr::Ident { .. } => at.copy(x),
            _ => at.must_be(at.copy(x), &head),
        };
        let own = Ty::Named { name: name.clone(), args: if bare { Vec::new() } else { args.clone() }, values: values.clone() };
        let own = self.tables.value_checks(&own, read(), &self.module, at);
        let mut tests: Vec<Expr> = own.values.iter().map(|s| s.test(at, self.class_values(&s.want, at))).collect();
        let inside = |t: &Ty, x: Expr| -> Option<Expr> {
            let (head, tests) = self.type_test(t, &x, depth + 1, at)?;
            Some(tests.into_iter().fold(at.is_type(x, &head), |a, b| at.bin(BinOp::And, a, b)))
        };
        let item = format!("__item{}", "_".repeat(depth));
        match (name.as_str(), &args[..]) {
            _ if !own.all => return None,
            (_, args) if !args.iter().any(Ty::refined) => {}
            ("list", [t]) => tests.push(at.every(&item, read(), inside(t, at.ident(&item))?)),
            ("dict", [k, t]) if !k.refined() => {
                let over = at.call(at.attr(read(), "values"), Vec::new());
                tests.push(at.every(&item, over, inside(t, at.ident(&item))?));
            }
            ("tuple", ts) => {
                tests.push(at.bin(BinOp::Eq, at.len(read()), Expr::Int(ts.len() as i64)));
                for (i, t) in ts.iter().enumerate().filter(|(_, t)| t.refined()) {
                    tests.push(inside(t, at.index(read(), i))?);
                }
            }
            _ => return None,
        }
        Some((head, tests))
    }
}
