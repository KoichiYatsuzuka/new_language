// stmt/resolve.rs — モジュール型収集と型注釈の解決: collect_module_types / type_ann_to_inferred / resolve_declared_type。

use {
    crate::ast::{Expr, Stmt, TupleTarget},
    crate::type_check::errors::{StaticTypeError, TypeErrorKind},
    crate::type_check::types::{FnTypeParam, InferredType},
    crate::type_check::TypeChecker,
};

/// 展開器が置いたテンプレートの具体化（`Box[int]` のような名前の宣言）なら、その名前（タスク 2-16）。
fn instance_decl_name(st: &Stmt) -> Option<&str> {
    match st {
        Stmt::ClassDef { name, template_params, .. }
        | Stmt::FnDef { name, template_params, .. }
        | Stmt::GenDef { name, template_params, .. }
            if template_params.is_empty() && name.ends_with(']') =>
        {
            Some(name)
        }
        _ => None,
    }
}

/// テンプレートの宣言か。
fn is_template_decl(st: &Stmt) -> bool {
    matches!(st,
        Stmt::ClassDef { template_params, .. }
        | Stmt::FnDef { template_params, .. }
        | Stmt::GenDef { template_params, .. } if !template_params.is_empty())
}

impl TypeChecker {
    /// import 先モジュールの本体を検査して、注釈を付け、エラーを報告する（#16 段階 F・known_bugs.md の #21）。
    ///
    /// 型検査は従来メインプログラムの文だけを走査しており、`Stmt::Import` の `body` は
    /// `collect_module_types`（署名を読むだけ）しか通らなかった。そのため
    /// **import 先の関数本体には注釈が付かず**、同じコードでもメイン側より最適化が効かなかった
    /// （実測: メインの `v.x*v.x+v.y*v.y` は `FBIN_SS` になるのに、import 先の同じ式は `BIN` のまま）。
    ///
    /// **エラーは取り込む側のエラーとして報告する**（位置はモジュールのファイル・#21 ①）。同じモジュールは
    /// 1 回だけ検査する（`annotated_modules`）ので、何か所から import してもエラーは 1 回だけ出る。
    ///
    /// 本体は**組み込みの名前だけが見える大域**で検査する（#21 ②・[`CheckState::swap_scopes`]）。
    ///
    /// [`CheckState::swap_scopes`]: crate::type_check::state::CheckState::swap_scopes
    pub(crate) fn annotate_module_body(
        &mut self,
        lang: &str,
        module: &[String],
        body: &[Stmt],
    ) {
        let first = self
            .annotated_modules
            .insert((lang.to_string(), module.to_vec()));
        // ⚠ 展開器は具体化を「その枠で最初の `import` 文」の本体に置くので、同じモジュールの
        //   2 回目以降の `import` の本体にだけある具体化がある（タスク 2-16・レジストリの
        //   `seen_instances` と同じ事情）。それだけは検査する。
        let fresh: Vec<Stmt> = body
            .iter()
            .filter(|st| {
                instance_decl_name(st).is_some_and(|n| {
                    self.annotated_instances
                        .insert((lang.to_string(), module.to_vec(), n.to_string()))
                })
            })
            .cloned()
            .collect();
        let owned: Vec<Stmt>;
        let target: &[Stmt] = if first {
            body
        } else if fresh.is_empty() {
            return; // 収集済み（複数箇所からの import・入れ子 import）
        } else {
            // テンプレートの宣言も一緒に検査する（下の重複の除去が、テンプレート自身のエラーを
            // 具体化のエラーから見分けるのに使う）。
            owned = body
                .iter()
                .filter(|st| is_template_decl(st))
                .cloned()
                .chain(fresh)
                .collect();
            &owned
        };
        let saved = std::mem::take(&mut self.diags);
        // ⚠ モジュールの本体の名前は**そのモジュールの文脈で**引く（`tags.Tag`・フェーズ10 10-8）。
        //   知らないモジュール（外部言語）では文脈は変わらない。
        let prev_scope = self.registry.enter_module_scope(&module.join("."));
        // ⚠⚠ 大域は**組み込みの名前だけ**にする（known_bugs.md の #21 ②）。以前は取り込む側の大域の上に
        //    スコープを積んで検査していたので、取り込む側の `let MAIN_G = 1` がモジュールから見えた
        //    （実行時はモジュールの大域が別なので `NameError`）。モジュールの最上位はそのモジュールを入口に
        //    したときと同じ深さ（大域）になる。
        let saved_scopes = self.state.swap_scopes(self.builtin_globals.clone());
        // モジュールの最上位の束縛は**本体全体**から取る（2 回目以降の `import` で検査するのが具体化だけでも同じ）。
        self.module_toplevel.push(crate::type_check::names::collect_toplevel_bindings(body));
        self.check_stmts(target);
        self.module_toplevel.pop();
        // ⚠⚠ **グローバル変数の型と属性を控える**（import した側が名前空間で使う）。スコープは
        //    この直後に捨てるので、ここでしか取れない（注釈の無い変数の推論した型も含む）。
        if first {
            let vars = self.module_global_vars(target);
            self.module_globals.insert(module.join("."), vars);
        }
        self.state.restore_scopes(saved_scopes);
        self.registry.leave_module_scope(prev_scope);
        let module_diags = std::mem::replace(&mut self.diags, saved);
        // ⚠⚠ **モジュールのエラーも取り込む側のエラーとして報告する**（known_bugs.md の #21 ①・2026-11-23 の利用者の
        //    決定）。位置はモジュールのファイルのまま。import の所で止めず、入口から import をたどって全部を挙げる
        //    （入れ子の import のエラーは、その本体の検査がここへ持ち上げてある）。
        //    以前は「モジュールを入口にしたときに報告すべきで、ここで出すと二重に出る」として捨てていたが、
        //    実行時は注釈を確かめないので、`let s: str = 1` のモジュールを import すると `s` に `1` が入ったまま
        //    動いていた。
        //   ⚠ 同じモジュールの 2 回目以降の `import` で検査するのはテンプレートと新しい具体化だけで、テンプレート
        //     のエラーは 1 回目に報告してある。出すのは**呼び出し側の型引数が原因のエラー**（具体化の本体のエラー・
        //     タスク 2-15）だけ。
        //   ⚠ 具体化のエラーのうち、テンプレートの本体（型変数のまま）でも出るエラーと同じ文面のものは落とす
        //     （モジュール自身のエラーとしてテンプレートの側で報告する・`dedup_instance_errors`）。
        //   ⚠ 外部言語（py / cpp / cs / js / rs）の本体は、そのソースから作ったスタブの宣言で、利用者が書いた
        //     Arrow のコードではない。位置を持たないのでエラーは import の行を指し、スタブの作り方の都合のエラー
        //     （Python の関数の引数が `mut` でない・`timezone: int = None`・スタブが知らない型の名前…・
        //     2026-11-23 に例題で数百件）が出る。外部のコード自身の正しさはその言語が確かめるので、
        //     具体化のエラー以外は今までどおり出さない（「掬いきれなかった選択肢はエラーにする」の例外）。
        let report_all = first && crate::module_path::is_arrow_source_lang(lang);
        let (errors, _) = module_diags.into_parts_tagged();
        let instance_names = self.registry.instance_names().clone();
        for (e, from_instance) in Self::dedup_instance_errors(errors, &instance_names) {
            if report_all || from_instance {
                // 文の位置は持ち越さない（モジュールの文の位置で、この文の重複除去には使わない・2-3）。
                self.diags.report_error(e, from_instance, None);
            }
        }
    }

    /// `py_list` / `py_set` / `py_dict` を回す `for` / 内包なら、取り出す要素の宣言の型を注釈に載せる（読むたびに照合する・
    /// pandas_import_plan.md の 2-12）。
    pub(crate) fn note_python_iteration(&mut self, iter: &Expr, iter_ty: &InferredType, elem_ty: &InferredType) {
        if !matches!(iter_ty, InferredType::PyList(_) | InferredType::PySet(_) | InferredType::PyDict(..)) {
            return;
        }
        if let (Some(node_id), Some(check)) = (iter.node_id(), elem_ty.python_read_check()) {
            self.annotations.set_py_iter(node_id, check);
        }
    }

    /// `for target in iter:` のターゲットに与える**要素型**を、イテラブルの型から求める。
    ///
    /// 反復の意味論は `Interpreter::make_for_iterator`
    /// （[control_flow.rs](../../interpreter/exec/control_flow.rs)）に合わせる:
    /// list / fixed_list / set は要素を、`str` は 1 文字ずつ（＝`str`）、タプルは各要素を返す。
    /// **`dict` は Arrow では反復不可**（実行時 `TypeError: object is not iterable`）なので扱わない。
    /// ジェネレータ・`__iter__` を持つインスタンス・Python オブジェクトは静的に要素型を決められない。
    ///
    /// 決められない場合は従来どおり `Unresolved`（＝下流の検査を抑制する）を返す。
    pub(crate) fn for_element_type(iter_ty: &InferredType) -> InferredType {
        match iter_ty {
            InferredType::ListOf(elem)
            | InferredType::FixedListOf(elem)
            | InferredType::ListLikeOf(elem)
            | InferredType::IteratorOf(elem)
            | InferredType::SetOf(elem)
            | InferredType::FrozenSetOf(elem)
            | InferredType::PyList(elem)
            | InferredType::PySet(elem) => (**elem).clone(),
            // `py_dict` の反復も CPython と同じくキー（D-12・2-7）
            InferredType::PyDict(k, _) => (**k).clone(),
            // bytes の反復は 1 バイトずつの int（タスク 3-1）。
            InferredType::Bytes => InferredType::Int,
            // ★ 辞書の反復は**キー**を返す（Python と同じ既定）。
            InferredType::DictOf(k, _) => (**k).clone(),
            // タプルの反復は各要素を順に返すので、全要素が同型のときだけ確定できる。
            // 異種タプルは反復ごとに型が変わるため `Unresolved`。
            InferredType::Tuple(types) if !types.is_empty() && types.iter().all(|t| *t == types[0]) => {
                types[0].clone()
            }
            // 文字列の反復は 1 文字ずつの `str` を返す。
            InferredType::Str => InferredType::Str,
            _ => InferredType::Unresolved,
        }
    }

    /// `for` の要素の型（[`Self::for_element_type`] に、protocol の型の値を足したもの・pandas_import_plan.md の 6-7）。
    /// protocol は `__iter__` が返す反復子の要素（ジェネレータなら要素・`Iterator[T]` なら `__next__` の戻り値）。
    pub(crate) fn iter_element_type(&self, iter_ty: &InferredType) -> InferredType {
        let elem = Self::for_element_type(iter_ty);
        if elem != InferredType::Unresolved {
            return elem;
        }
        let InferredType::Protocol(p, args) = self.resolve_protocols(iter_ty) else {
            return InferredType::Unresolved;
        };
        let ret = self
            .protocol_members(&p, &args)
            .and_then(|(_, m)| m.get("__iter__")?.first()?.return_type.clone());
        match ret.map(|r| self.resolve_protocols(&r)) {
            Some(InferredType::IteratorOf(e)) => *e,
            Some(InferredType::Protocol(ip, iargs)) => self
                .protocol_members(&ip, &iargs)
                .and_then(|(_, m)| m.get("__next__")?.first()?.return_type.clone())
                .unwrap_or(InferredType::Unresolved),
            _ => InferredType::Unresolved,
        }
    }

    /// import したモジュールの名前空間のメンバーの型（`t.Tag` / `t.make`）。モジュールの文脈で読み、
    /// クラスの名前を修飾名（`tags.Tag`）にして返す（フェーズ10 10-8）。
    /// ⚠ 以前は素の名前（`Tag`）のまま外へ出ていたので、メインの同名クラスと混ざった。
    pub(crate) fn module_member_types(
        &mut self,
        lang: &str,
        module: &[String],
        body: &[Stmt],
    ) -> std::collections::HashMap<String, InferredType> {
        let prev = self.registry.enter_module_scope(&module.join("."));
        let mut raw = self.collect_module_types(lang, body);
        if lang == "py" {
            self.collect_py_overloads(lang, module, body);
        }
        // Arrow のモジュールは、関数の型をレジストリのシグネチャ（修飾名の型で集めてある）から取る。
        // ⚠ `collect_module_types` は戻り値の型をプリミティブしか読まない（外部言語のスタブ向け）ので、
        //   `fn make() -> Tag` の結果の型が「分からない」になっていた。`enum` もクラスと同じく出す。
        // ⚠ 外部言語（py …）は従来どおり（スタブの型の綴りが Arrow の型と限らない）。
        if crate::module_path::is_arrow_source_lang(lang) {
            // ⚠ 型の分からない名前（`trait` / `protocol` / `gen` …）も「在る」ことは確かなので
            //   `Unresolved` で載せる（`InferredType::Namespace` の 2 つ目が、載っていない名前を
            //   静的エラーにするため・2026-10-02）。import で束縛した名前は下の
            //   `add_reexported_members` が足す。
            for name in crate::decl_names::module_exports(body).defined {
                raw.entry(name).or_insert(InferredType::Unresolved);
            }
            for st in body {
                match st {
                    Stmt::FnDef { name, template_params, .. } if template_params.is_empty() => {
                        if let Some(t) = self.fn_value_type(name) {
                            raw.insert(name.clone(), t);
                        }
                    }
                    Stmt::EnumDef { name, .. } => {
                        raw.insert(
                            name.clone(),
                            InferredType::TypeValOf(Box::new(InferredType::NamedInstance(name.clone()))),
                        );
                    }
                    _ => {}
                }
            }
        }
        // ⚠ import で束縛した名前もメンバー（再エクスポート・CPython 準拠・2026-10-02）。
        //   型は、束縛したモジュールの名前空間（`import x` の `x`）・取り込んだ名前の型
        //   （`from x import f` の `f`）。分からなければ `Unresolved`（在ることだけは確か）。
        self.add_reexported_members(&mut raw, body);
        // グローバル変数の型は本体を検査したときのスコープから取る（浅い走査は `mut` と注釈の無い
        // 変数の型を持たない）。属性は名前空間の 3 つ目へ（`namespace_type`）。
        let key = module.join(".");
        let mut attrs = std::collections::HashMap::new();
        if let Some(globals) = self.module_globals.get(&key) {
            for (name, (ty, attr)) in globals {
                if !matches!(ty, InferredType::Unresolved) {
                    raw.insert(name.clone(), ty.clone());
                }
                attrs.insert(name.clone(), *attr);
            }
        }
        self.add_reexported_attrs(&mut attrs, body);
        self.module_attr_cache.insert(key, attrs);
        let out = raw.into_iter().map(|(k, t)| (k, self.canon_type(&t))).collect();
        self.registry.leave_module_scope(prev);
        out
    }

    /// モジュールの最上位で宣言した**グローバル変数の型と属性**（`annotate_module_body` が呼ぶ）。
    ///
    /// 属性は宣言のキーワード（`const` / `let` / `mut`）、型は今のスコープ（モジュールの本体を検査した
    /// スコープ）から引く。⚠ 呼べるのはモジュールのスコープを捨てる前だけ。
    fn module_global_vars(
        &self,
        body: &[Stmt],
    ) -> std::collections::HashMap<String, (InferredType, crate::type_check::types::VarAttr)> {
        use crate::type_check::types::VarAttr;
        let mut out = std::collections::HashMap::new();
        let mut put = |this: &Self, name: &str, attr: VarAttr| {
            let ty = this.lookup(name).map(|i| i.ty.clone()).unwrap_or(InferredType::Unresolved);
            out.insert(name.to_string(), (ty, attr));
        };
        for st in body {
            match st {
                Stmt::Const(name, ..) => put(self, name, VarAttr::Const),
                Stmt::Let(name, ..) => put(self, name, VarAttr::Let),
                Stmt::Mut(name, ..) | Stmt::Static(name, ..) => put(self, name, VarAttr::Mut),
                Stmt::LetTuple { targets, .. } => {
                    for t in targets {
                        match t {
                            TupleTarget::Let(n) => put(self, n, VarAttr::Let),
                            TupleTarget::Mut(n) => put(self, n, VarAttr::Mut),
                            TupleTarget::Bare(_) | TupleTarget::Wildcard => {}
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// モジュールの本体で import が束縛した名前の**属性**（再エクスポート）。
    ///
    /// `from x import K` の `K` は取り込んだ名前（付け替えはできない・中身は `x` での属性に従う）。
    /// `import x` の `x` はモジュールの束縛で、付け替えも中身の書き換えもできない。
    fn add_reexported_attrs(
        &self,
        attrs: &mut std::collections::HashMap<String, crate::type_check::types::VarAttr>,
        body: &[Stmt],
    ) {
        use crate::type_check::types::VarAttr;
        for st in body {
            match st {
                Stmt::Import { bind: Some(b), .. } => {
                    attrs.entry(b.name.clone()).or_insert(VarAttr::Imported { contents_mutable: false });
                }
                Stmt::FromImport { module: from, names, .. } => {
                    let src = self.module_attr_cache.get(&from.join("."));
                    for (orig, alias) in names {
                        let contents_mutable =
                            src.and_then(|a| a.get(orig)).is_some_and(|a| a.contents_mutable());
                        attrs
                            .entry(alias.clone().unwrap_or_else(|| orig.clone()))
                            .or_insert(VarAttr::Imported { contents_mutable });
                    }
                }
                _ => {}
            }
        }
    }

    /// モジュールの本体で import が束縛した名前を、メンバーの表に足す（再エクスポート・CPython 準拠）。
    fn add_reexported_members(
        &self,
        raw: &mut std::collections::HashMap<String, InferredType>,
        body: &[Stmt],
    ) {
        for st in body {
            match st {
                Stmt::Import { lang, bind: Some(b), .. } => {
                    let ty = if Self::lang_has_packages(lang) {
                        self.namespace_type(lang, &b.module)
                    } else {
                        InferredType::Unresolved
                    };
                    raw.entry(b.name.clone()).or_insert(ty);
                }
                Stmt::FromImport { lang, module, names, .. } => {
                    let key = module.join(".");
                    for (orig, alias) in names {
                        let child: Vec<String> = module.iter().cloned().chain([orig.clone()]).collect();
                        let ty = self
                            .module_member_cache
                            .get(&key)
                            .and_then(|m| m.get(orig))
                            .cloned()
                            .or_else(|| {
                                self.module_children
                                    .get(&key)
                                    .is_some_and(|c| c.contains(orig))
                                    .then(|| self.namespace_type(lang, &child))
                            })
                            .unwrap_or(InferredType::Unresolved);
                        raw.entry(alias.clone().unwrap_or_else(|| orig.clone())).or_insert(ty);
                    }
                }
                _ => {}
            }
        }
    }

    /// 言語がパッケージの階層を持つか（[`crate::module_path::has_packages`]）。
    fn lang_has_packages(lang: &str) -> bool {
        crate::module_path::has_packages(lang)
    }

    /// モジュール `path` の**名前空間の型**（CPython 準拠・2026-10-02）。
    ///
    /// メンバーは、そのモジュールの最上位の名前（`module_member_cache`・再エクスポートを含む）と、
    /// プログラムのどこかで import される**サブモジュール**（`module_children`。型はその名前空間）。
    /// `import a.b` が束縛する `a` の型はこれで、`a.b.f` を型でたどれる。
    ///
    /// ⚠ まだ検査していない（メンバーの分からない）モジュールは開いた名前空間（無いメンバーをエラーにしない）。
    pub(crate) fn namespace_type(&self, lang: &str, path: &[String]) -> InferredType {
        let key = path.join(".");
        let known = self.module_member_cache.get(&key);
        let mut members = known.cloned().unwrap_or_default();
        if let Some(children) = self.module_children.get(&key) {
            for c in children {
                if !members.contains_key(c) {
                    let child: Vec<String> = path.iter().cloned().chain([c.clone()]).collect();
                    members.insert(c.clone(), self.namespace_type(lang, &child));
                }
            }
        }
        if lang == "py" {
            InferredType::PyNamespace(members)
        } else {
            let closed = if known.is_some() { super::check::closed_module(lang, path) } else { None };
            let vars = crate::type_check::types::ModuleVars {
                name: key.clone(),
                attrs: self.module_attr_cache.get(&key).cloned().unwrap_or_default(),
            };
            InferredType::Namespace(members, closed, Box::new(vars))
        }
    }

    /// モジュールの tl AST を浅くスキャンして「名前 → 型」マップを返す。
    /// Python のモジュールの関数の `@overload` の形を `py_overloads` に集める（1-3）。形は本体の宣言の本体の中に、フラグ
    /// （`py_stub_extract::PY_OVERLOAD_MARK`）の付いた入れ子の宣言として入っている（`extract_py_type_stubs_raw`）。
    fn collect_py_overloads(&mut self, lang: &str, module: &[String], body: &[Stmt]) {
        let module_name = module.join(".");
        for st in body {
            match st {
                Stmt::FnDef { name, body: variants, .. } => {
                    self.add_py_overloads(lang, format!("{module_name}.{name}"), variants, false);
                }
                // クラスのメソッドの形（6-4）。`self` は呼び出しで渡さないので形の引数から外す
                Stmt::ClassDef { name: class, body: members, .. } => {
                    for m in members {
                        if let Stmt::FnDef { name, body: variants, is_static, .. } = m {
                            self.add_py_overloads(lang, format!("{module_name}.{class}.{name}"), variants, !is_static);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// `variants`（関数・メソッドの本体の中の `@overload` の各形）を `key` の形の表に載せる。
    fn add_py_overloads(&mut self, lang: &str, key: String, variants: &[Stmt], drop_self: bool) {
        use crate::parser::py_stub_extract::{PY_LITERAL_MARK, PY_OVERLOAD_MARK};
        let mut list = Vec::new();
        for v in variants {
            let Stmt::FnDef { params, decorators, .. } = v else { continue };
            let marks: Vec<String> = decorators
                .iter()
                .filter_map(|d| if let Expr::Str(s) = d { Some(s.to_string()) } else { None })
                .collect();
            if !marks.iter().any(|m| m == PY_OVERLOAD_MARK) {
                continue;
            }
            let literals = marks
                .iter()
                .filter_map(|m| m.strip_prefix(PY_LITERAL_MARK))
                .filter_map(|m| m.split_once('=').map(|(n, v)| (n.to_string(), v.to_string())))
                .collect();
            // 戻り値と引数の型は、本体の宣言と同じ規則で作る（`collect_module_types`）
            let one = self.collect_module_types(lang, std::slice::from_ref(v));
            let (mut fn_params, ret) = match one.into_values().next() {
                Some(InferredType::Function { params, return_type, .. }) => (params, *return_type),
                _ => (None, InferredType::Any),
            };
            // クラスの名前はモジュールで修飾した型にする（本体の宣言と同じ・`module_member_types` の `canon_type`・3-1）。
            // ⚠ しないと `pk.read("a.csv")` の戻り値が素の `Frame` で、`let f: pk.Frame` と食い違った
            let ret = self.canon_type(&ret);
            for p in fn_params.iter_mut().flatten() {
                p.ty = self.canon_type(&p.ty);
            }
            let params = if drop_self { params.get(1..).unwrap_or(&[]) } else { &params[..] };
            if drop_self {
                if let Some(ps) = fn_params.as_mut().filter(|ps| !ps.is_empty()) {
                    ps.remove(0);
                }
            }
            let plain = |p: &&crate::ast::Param| !p.variadic && p.name != crate::ast::PY_KWARGS_PARAM;
            list.push(crate::type_check::PyOverload {
                params: params.iter().filter(plain).map(|p| (p.name.clone(), p.default.is_some())).collect(),
                kwargs: params.iter().any(|p| p.name == crate::ast::PY_KWARGS_PARAM),
                varargs: params.iter().any(|p| p.variadic),
                literals,
                none_params: params
                    .iter()
                    .filter(|p| p.type_ann.as_deref() == Some("None"))
                    .map(|p| p.name.clone())
                    .collect(),
                fn_params,
                ret,
            });
        }
        if !list.is_empty() {
            self.py_overloads.insert(key, list);
        }
    }

    pub(crate) fn collect_module_types(
        &self,
        lang: &str,
        body: &[Stmt],
    ) -> std::collections::HashMap<String, InferredType> {
        let mut map = std::collections::HashMap::new();
        for stmt in body {
            match stmt {
                Stmt::ClassDef { name, .. } => {
                    map.insert(
                        name.clone(),
                        InferredType::TypeValOf(Box::new(InferredType::NamedInstance(
                            name.clone(),
                        ))),
                    );
                }
                Stmt::FnDef { name, params, return_type, .. } => {
                    // ⚠ js-proc の型は利用者が Arrow の構文で書いた `.ars` なので、戻り値の型をそのまま読む
                    //   （`list[int]` / `Option[str]`・ffi_value_exchange_plan.md 2-3）。以前はプリミティブしか読まず、
                    //   コンテナを返す関数の型が「分からない」になって、静的な検査も境界の照合も効かなかった。
                    //   cpp のスタブも Arrow が Arrow の綴りで作る（`ctype_to_tl_str`）ので同じ（4-7）。⚠ 4-3 で戻り値が
                    //   `Option[bytes]` / `Option[Ptr[T]]` になってから型が「分からない」になり、`mut` を求める
                    //   `ArPtrProtocol*` の引数へ `let` の `Ptr` を渡すと偽の静的エラーになっていた。
                    //   Python のスタブも Arrow の綴りで作る（`py_stub_extract::py_type_to_arrow`）ので
                    //   同じく読む。読めない型は `Any`（7-30・型が分かるものだけに型を付ける）。⚠ 7-30 で関数のスタブを
                    //   `Stmt::FnDef` にしたとき、ここが基本型しか読まない `type_ann_to_inferred` のままで、`-> list[int]` が
                    //   「分からない」になり境界の要素の照合（FfiTypeError / OverflowError）が効かなくなった（ゲートが止めた）
                    let ret = return_type
                        .as_deref()
                        .map(|t| {
                            if matches!(lang, "js-proc" | "cpp-dll" | "cpp-lib") {
                                InferredType::from_ann(t).unwrap_or(InferredType::Unresolved)
                            } else if lang == "py" {
                                InferredType::from_ann(t).unwrap_or(InferredType::Any)
                            } else {
                                Self::type_ann_to_inferred(t)
                            }
                        })
                        .unwrap_or(InferredType::Unresolved);
                    // ★ Python の `*args` / `**kwargs` を持つ関数は**引数リストを公開しない**。
                    //
                    // `FnTypeParam` は「個数が固定の引数列」しか表せないので、
                    // `f(1, 2, 3)`（`*args` へ流れる）や `f(x=1)`（`**kwargs` へ流れる）を
                    // **正しく検査できない**。無理に検査すると
                    // `takes 1 argument(s) but 2 were given` / `has no parameter named 'x'` と
                    // **嘘のエラー**になる。⇒ `params: None` にして呼び出し検査を行わない。
                    // （`InferredType::Function { params: None, .. }` は戻り値型だけ返す既存の形。）
                    let has_open_arity = params.iter().any(|p| {
                        p.variadic || p.name == crate::ast::PY_KWARGS_PARAM
                    });
                    if has_open_arity {
                        map.insert(
                            name.clone(),
                            InferredType::Function {
                                params: None,
                                return_type: Box::new(ret),
                                mutates_immutable: None,
                            },
                        );
                        continue;
                    }
                    let fn_params: Vec<FnTypeParam> = params
                        .iter()
                        .map(|p| FnTypeParam {
                            name: p.name.clone(),
                            mutable: p.mutable,
                            ty: p.type_ann
                                .as_deref()
                                .and_then(InferredType::from_ann)
                                .unwrap_or(InferredType::Any),
                            // デフォルトを持つ仮引数は呼び出しで省略できる。これを落とすと
                            // `mod.f()` が `takes N argument(s)` で弾かれる（インタープリタは
                            // `evaluated_defaults` で正しく埋めるので、静的検査だけが嘘をつく形）。
                            has_default: p.default.is_some(),
                        })
                        .collect();
                    map.insert(
                        name.clone(),
                        InferredType::Function {
                            params: Some(fn_params),
                            return_type: Box::new(ret),
                            mutates_immutable: None,
                        },
                    );
                }
                // Let/Const with a type annotation carry the type (used by Python stubs:
                // `let dumps: function->str` → Function { params: None, return_type: Str }).
                Stmt::Let(name, type_ann, _, _) | Stmt::Const(name, type_ann, _, _) => {
                    let ty = type_ann
                        .as_deref()
                        .and_then(InferredType::from_ann)
                        .unwrap_or(InferredType::Unresolved);
                    map.insert(name.clone(), ty);
                }
                Stmt::Mut(name, _, _, _) | Stmt::Static(name, _, _) => {
                    map.insert(name.clone(), InferredType::Unresolved);
                }
                Stmt::LetTuple { targets, .. } => {
                    for t in targets {
                        match t {
                            TupleTarget::Let(n) | TupleTarget::Mut(n) | TupleTarget::Bare(n) => {
                                map.insert(n.clone(), InferredType::Unresolved);
                            }
                            TupleTarget::Wildcard => {}
                        }
                    }
                }
                _ => {}
            }
        }
        map
    }

    /// プリミティブ型アノテーション文字列を対応する [`InferredType`] に変換する。未知の場合は `Unresolved`。
    pub(crate) fn type_ann_to_inferred(s: &str) -> InferredType {
        // C ABI 型（int32 等）は基底型（int/float）の別名として扱う
        let s = crate::ast::c_abi_base_type(s).unwrap_or(s);
        match s {
            "int" => InferredType::Int,
            "float" => InferredType::Float,
            "str" => InferredType::Str,
            "bytes" => InferredType::Bytes,
            "bool" => InferredType::Bool,
            "None" => InferredType::None,
            // `object` は静的には `Any`（`InferredType::from_ann` と同じ・タスク 6-10）。
            "Any" | "object" => InferredType::Any,
            _ => InferredType::Unresolved,
        }
    }

    // ---------------------------------------------------------------------------
    // Protocol helpers
    // ---------------------------------------------------------------------------

    /// 型アノテーション付き変数宣言の型を解決する。
    /// アノテーションがプロトコル名の場合、RHS 型の適合チェックを行い Protocol 型を返す。
    /// 型の中の `Never`（⊥）を `Any` へ開く（D-11 / U-6・タスク 4.1）。
    ///
    /// 空コレクションリテラルの要素型は `Never` だが、**注釈が無い束縛**ではそのまま
    /// 残すと「要素を足せない空リスト」になる。既定値として上端 `Any` へ開く。
    /// ⚠ 注釈がある場合は注釈が勝つので開く必要はない（`Never` は何へでもアップキャスト可）。
    fn open_never_to_any(ty: InferredType) -> InferredType {
        use InferredType as T;
        let rec = |t: &T| Box::new(Self::open_never_to_any(t.clone()));
        match &ty {
            T::Never => T::Any,
            T::ListOf(t) => T::ListOf(rec(t)),
            T::FixedListOf(t) => T::FixedListOf(rec(t)),
            T::ListLikeOf(t) => T::ListLikeOf(rec(t)),
            T::SetOf(t) => T::SetOf(rec(t)),
            T::FrozenSetOf(t) => T::FrozenSetOf(rec(t)),
            T::DictOf(k, v) => T::DictOf(rec(k), rec(v)),
            T::Tuple(ts) => T::Tuple(
                ts.iter().map(|t| Self::open_never_to_any(t.clone())).collect(),
            ),
            // `Ok(x)` / `Err(x)` の片側（open_bugs.md の #44）は `Unresolved` へ開く（`Any` にすると、注釈の無い
            // `mut r = Ok(1)` のエラーの側の値を使う式が全部 `OperationOnAny` になる。以前は `Ok(..)` 全体が `Unresolved`）
            T::Result(a, b) => {
                let open = |t: &T| Box::new(if *t == T::Never { T::Unresolved } else { Self::open_never_to_any(t.clone()) });
                T::Result(open(a), open(b))
            }
            _ => ty,
        }
    }

    /// コレクションリテラルの**判っている要素だけ**を宣言型と照合する
    /// （タスク 7.7・検体 `L17`）。
    ///
    /// ## 何を埋めるのか
    ///
    /// ```arrow
    /// mut zs: list = [1]
    /// let xs: list[str] = [1, zs[0]]   # 旧: 通る
    /// ```
    ///
    /// `zs[0]` が `Unresolved` なので `join_elem_types` が**リテラル全体**を
    /// `list[⊥不明]` にしてしまい、**判っている要素 `1` の照合まで消えて**いた。
    ///
    /// ## ⚠⚠ なぜ join を変えないのか
    ///
    /// 「判らない側が混ざったら全体が判らない」（タスク 5.5 で 3 箇所に揃えた規則）を
    /// 崩すと**下流で偽陽性**が出る:
    ///
    /// ```arrow
    /// let xs = [1, zs[0]]
    /// let s: str = xs[1]    # zs[0] が str かもしれないので弾いてはいけない
    /// ```
    ///
    /// ⇒ **推論する型は変えず**、期待型が判っている束縛地点でだけ要素を個別に見る。
    ///
    /// ## ⚠ 見るのは「リテラルの要素」だけ
    ///
    /// 要素式を再推論すると**診断が二重に出る**（`infer(value)` で既に推論済み）。
    /// ⇒ 型が式だけで決まり**診断を出しようがない**リテラル（`1` / `"s"` / `True` …）に
    /// 限って照合する。`zs[0]` のような式には触らない。
    ///
    /// ⚠ `join` が汚染されていない（＝要素型が判っている）ときは通常の
    /// `types_compatible` が既に見ているので、ここは動かさない。
    fn check_literal_elements(&mut self, ann: &str, rhs_ty: &InferredType, stmt: &Stmt) {
        use InferredType as T;
        // join が汚染されたときだけ働く。
        let poisoned_elem = match rhs_ty {
            T::ListOf(e) | T::SetOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) => {
                matches!(**e, T::Unresolved)
            }
            _ => false,
        };
        if !poisoned_elem {
            return;
        }
        let Some(declared) = InferredType::from_ann(ann) else {
            return;
        };
        let expected = match &declared {
            T::ListOf(e) | T::SetOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) => (**e).clone(),
            _ => return,
        };
        if matches!(expected, T::Unresolved | T::Any | T::Never) {
            return;
        }
        let value = match stmt {
            Stmt::Let(_, _, v, _) | Stmt::Const(_, _, v, _) | Stmt::Mut(_, _, v, _) => v,
            _ => return,
        };
        let elems = match value {
            Expr::List(es, _) | Expr::Set(es) => es,
            _ => return,
        };
        for entry in elems {
            // ⚠ `*other` の中身はリテラルではないので、この検査（リテラル要素の型）では見ない。
            //   展開元の要素型は `seq_entry_elem_types` が合成に持ち込む。
            let crate::ast::SeqEntry::Item(e) = entry else {
                continue;
            };
            let Some(lit_ty) = Self::literal_type(e) else {
                continue;
            };
            // ⚠ 記憶域なので `Site::Other`（`__cast__` は挿入されない）。
            if self.types_compatible(&lit_ty, &expected, crate::type_check::type_utils::Site::Other)
            {
                continue;
            }
            // ⚠ 要素の不一致は添字代入（5.2b）と同じ種別に寄せる。文言が揃う。
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::SubscriptTypeMismatch {
                    context: format!("element of `{ann}`"),
                    expected: expected.clone(),
                    got: lit_ty,
                },
                span: None,
            });
        }
    }

    /// **式だけで型が決まり、推論しても診断を出さない**リテラルの型。
    ///
    /// ⚠ ここに「推論で診断が出うる式」を足してはいけない（二重報告になる）。
    fn literal_type(e: &Expr) -> Option<InferredType> {
        Some(match e {
            Expr::Int(_) => InferredType::Int,
            Expr::Float(_) => InferredType::Float,
            Expr::ImaginaryLit(_) => InferredType::Complex,
            Expr::Str(_) => InferredType::Str,
            Expr::Bool(_) => InferredType::Bool,
            Expr::None => InferredType::None,
            _ => return None,
        })
    }

    /// **注釈位置に素の容器型が書かれていたら弾く**（タスク 8.1・案 A）。
    ///
    /// ⚠⚠ **注釈位置だけで呼ぶこと。** 型テスト位置（`x is list` /
    /// `x mustbe list` / `case list:`）で呼んではいけない。そこでの素の容器名は
    /// 「list かどうか」を問う正しい用法で、`runtime_type_predicates.ar` が実演している。
    ///
    /// ⚠ 判定は [`InferredType::is_bare_container`] に集約してある。綴りで比較しないのは、
    /// C ABI 別名や alias 展開を経た綴りもここへ来るため。
    pub(crate) fn check_ann_not_bare(&mut self, ann: &str, what: &str) {
        let Some(ty) = InferredType::from_ann(ann) else { return };
        // ⚠⚠ **順序に意味がある。** `str[int]` は
        //    「`str` は型引数を取らない」と言うべきで、
        //    「`str` は存在しない型」ではない（`str` は実在する）。
        //    `collect_type_names` は `GenericInstance` の頭の名前も集めるので、
        //    先に名前の実在検査を回すと**誤解を招く方の診断が出る**（実測）。
        //    ⇒ 型引数の可否を先に見て、鳴ったらそこで打ち切る。
        if self.check_ann_takes_no_type_args(&ty, ann, what) {
            return;
        }
        self.check_ann_names_exist(&ty, ann, what);
        self.check_ann_protocol_args(&ty, ann, what);
        // `Ptr[int]` など、C の幅を持たない要素（3-3）
        let mut bad = Vec::new();
        ty.collect_bad_ptr_elems(&mut bad);
        for elem in bad {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::PtrElemNotCType { elem, what: what.to_string() },
                span: None,
            });
        }
        // `py_list[list[int]]`（D-12・2-7）
        if let Some(elem) = ty.arrow_collection_in_python() {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::ArrowCollectionInPython { elem, what: what.to_string() },
                span: None,
            });
        }
        if !ty.is_bare_container() {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::BareContainerAnnotation {
                ann: ty.to_string(),
                what: what.to_string(),
            },
            span: None,
        });
    }

    /// **注釈に現れる型名が実在するか**を検査する（タスク 8.5）。
    ///
    /// ⚠⚠ **呼ぶ位置が効く。** `is_type_param` は**スコープ状態**なので、
    /// テンプレート型変数を積んだ**後**で呼ばないと `fn f[T](x: T)` の `T` を
    /// 「存在しない型名」と誤判定する（計測で `T` が 17 件出た）。
    /// ⇒ `check_fn_def` / `check_gen_def` は `push_type_params` の後に呼んでいる。
    ///
    /// ⚠⚠ **外部言語のスタブは巻き込まれない。** py / C# の型名（`Figure` `Axes`
    /// `NoReturn` …）は import 先のモジュール本体の注釈に現れるが、
    /// [`Self::annotate_module_body`] が**そこで出た診断を捨てる**ので利用者には出ない。
    /// 実測: 例題 393 件で未知名は 43 箇所あり、**42 箇所が py スタブ由来**だった。
    /// ⇒ ここを「外部由来なら飛ばす」と書かないこと。モジュール境界の判断は
    ///   `annotate_module_body` が 1 箇所で持っている。
    /// **型引数を取らない型に `[...]` が付いていないか**（タスク 9.7 の退行修正）。
    ///
    /// ⚠⚠ **この判定はパーサではできない。** `parse_type_expr` は自分のファイルしか
    /// 見ないので、import 先で定義されたテンプレートを「テンプレートでない」と
    /// 誤判定する。9.7 はそこで弾いてしまい、
    /// `from tmod import[ar] Box` + `let b: Box[int]` を**パースエラー**にしていた。
    /// ⇒ レジストリ（import 本体も収集済み）を持つこちらで判定する。
    ///
    /// ⚠ `registry_incomplete` のときは見送る。理由は
    /// [`Self::check_ann_names_exist`] と同じで、import 先を読めていない環境
    /// （VS Code 拡張の wasm）では「テンプレートでない」と断定できないため。
    ///
    /// 戻り値: **報告したか**。呼び出し側は `true` なら後続の検査を打ち切る
    /// （同じ注釈に 2 つの診断を出さないため）。
    fn check_ann_takes_no_type_args(&mut self, ty: &InferredType, ann: &str, what: &str) -> bool {
        if self.registry_incomplete {
            return false;
        }
        let InferredType::GenericInstance { name, .. } = ty else {
            return false;
        };
        // テンプレートなら型引数を取れる。個数の不一致は別検査の担当。
        if self
            .registry
            .template_params(name)
            .is_some_and(|p| !p.is_empty())
        {
            return false;
        }
        // ⚠ 型変数そのもの（`fn f[T](x: T[int])` の `T`）は判定しない。
        //   いま見えている型変数は具体型が決まっていないので、取れるかどうか言えない。
        if self.state.is_type_param(name) {
            return false;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::TypeTakesNoTypeArgs {
                name: name.clone(),
                ann: ann.to_string(),
                what: what.to_string(),
            },
            span: None,
        });
        true
    }

    /// 総称の protocol の型引数の個数が宣言と合うか（6-5）。素の名前（`fn f(x: Holder)`）もエラー: 容器の要素型と同じく、
    /// 何でもよいなら `Holder[Any]` と書く（タスク 8.1 の規則）。
    /// ⚠ 型引数を取らない protocol に `[..]` を付けた形は [`Self::check_ann_takes_no_type_args`] が報告する。
    fn check_ann_protocol_args(&mut self, ty: &InferredType, ann: &str, what: &str) {
        if self.registry_incomplete {
            return;
        }
        let mut found = Vec::new();
        ty.for_each_type(&mut |t| match t {
            InferredType::NamedInstance(n) => found.push((n.clone(), 0)),
            InferredType::GenericInstance { name, args } => found.push((name.clone(), args.len())),
            _ => {}
        });
        for (name, got) in found {
            let resolved = self.registry.resolve(&name).into_owned();
            if !self.registry.is_protocol(&resolved) {
                continue;
            }
            let expected = self.registry.template_params(&resolved).map_or(0, |p| p.len());
            if expected == 0 || got == expected {
                continue;
            }
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::ProtocolTypeArgCount {
                    name,
                    expected,
                    got,
                    ann: ann.to_string(),
                    what: what.to_string(),
                },
                span: None,
            });
        }
    }

    fn check_ann_names_exist(&mut self, ty: &InferredType, ann: &str, what: &str) {
        // ⚠ import 先を読み込めていないなら、レジストリに無い＝存在しない とは言えない。
        if self.registry_incomplete {
            return;
        }
        let mut names = Vec::new();
        ty.collect_type_names(&mut names);
        for name in names {
            // ⚠ import していないモジュールの型は、表に在っても書けない（2026-10-02）。
            if self.report_unimported_module_type(&name) {
                continue;
            }
            if self.type_name_exists(&name) {
                continue;
            }
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::UnknownTypeName {
                    name,
                    ann: ann.to_string(),
                    what: what.to_string(),
                },
                span: None,
            });
        }
    }

    /// `name` が import していないモジュールの型なら報告して `true`
    /// （[`TypeErrorKind::UnimportedModuleType`]・2026-10-02）。
    ///
    /// ⚠ 注釈・型テストの**書いた綴り**に対して呼ぶこと。推論で流れてきた修飾名
    ///   （`module_member_types` が引き直した `util.Tag`）に呼ぶと、届く型まで弾く。
    /// ⚠ import 先を読めていない環境（エディタ）では見送る（`check_ann_names_exist` と同じ判断）。
    pub(crate) fn report_unimported_module_type(&mut self, name: &str) -> bool {
        if self.registry_incomplete {
            return false;
        }
        let Some((module, alias)) = self.registry.unreachable_module_type(name) else {
            return false;
        };
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::UnimportedModuleType { name: name.to_string(), module, alias },
            span: None,
        });
        true
    }

    /// その名前が型として実在するか（タスク 8.5）。
    ///
    /// ⚠ `is_known_class` はクラス・enum・`new_type` を含む。trait / protocol と
    /// **いま見えているテンプレート型変数**を足したものが「実在する型名」の全体。
    pub(crate) fn type_name_exists(&self, name: &str) -> bool {
        // ⚠ `generator` は実行時の型名で、クラスとしては登録されない（タスク 8.0）。
        if name == "generator" {
            return true;
        }
        self.registry.is_known_class(name)
            || self.registry.is_known_trait(name)
            || self.registry.is_protocol(name)
            || self.state.is_type_param(name)
    }

    pub(crate) fn resolve_declared_type(
        &mut self,
        type_ann: Option<&str>,
        rhs_ty: InferredType,
        var_name: &str,
        stmt: &Stmt,
        rhs: &Expr,
    ) -> InferredType {
        let ann = match type_ann {
            // ⚠⚠ **注釈が無いときは `Never` を `Any` へ開く**（D-11 / U-6・タスク 4.1）。
            //    空リテラルの要素型は `Never`（⊥）だが、`Never` のまま束縛すると
            //    「**要素を足せない空リスト**」になってしまう（`Never` は値を持たない型）。
            //      let xs = []        # → list[Any]（何でも入れられる）
            //      mut xs: list[int] = []   # → list[int]（注釈が勝つ。`Never` はそこへ
            //                               #    アップキャストできるので通る）
            None => return Self::open_never_to_any(rhs_ty),
            Some(a) => a,
        };
        // ⚠ 素の容器型注釈は弾く（タスク 8.1・案 A）。
        self.check_ann_not_bare(ann, &format!("variable `{var_name}`"));
        // ⚠ リテラルの**判っている要素だけ**を期待型と照合する（タスク 7.7・検体 `L17`）。
        //    `join` が `Unresolved` に汚染されたときの取りこぼしを埋める。
        self.check_literal_elements(ann, &rhs_ty, stmt);
        // ⚠ protocol 名の注釈はここで打ち切って構わない。`check_protocol_conformance` が
        //    **右辺との照合も行う**（構造的適合検査）ため、下の整合性検査と二重にならない。
        // 総称の protocol（`Holder[int]`・6-5）も同じ（満たさない理由を出す）。適合しない理由は右辺を指す
        // （diagnostic_position_plan.md の 3-3）。
        if let Some(InferredType::Protocol(proto_name, args)) =
            InferredType::from_ann(ann).map(|t| self.resolve_protocols(&t))
        {
            self.with_anchor_at(rhs, |c| c.check_protocol_conformance(&rhs_ty, &proto_name, &args, None, var_name));
            return InferredType::Protocol(proto_name, args);
        }
        // ── 通常の注釈（0-1）─────────────────────────────────────────────────
        //
        // ⚠⚠ ここは長らく **`rhs_ty` を返すだけ**で、注釈を照合も採用もしていなかった。
        //    `let a: int = "s"` が通るだけでなく、変数が **`str` として束縛**されていた
        //    （注釈は完全に捨てられていた）。Protocol / Intersection / Result の 3 つだけが
        //    上で特別扱いされており、それ以外の注釈は存在しないのと同じだった。
        let Some(declared) = InferredType::from_ann(ann) else {
            // 解釈できない注釈文字列。⚠ `from_ann` は失敗を `None` で返すので、
            //    ここで `rhs_ty` に倒さないと「型が無い」ではなく「型が違う」になる。
            return rhs_ty;
        };
        if matches!(declared, InferredType::Unresolved) {
            return rhs_ty;
        }
        // ── 妥当性検査（注釈自身が成り立つか）──────────────────────────────
        //
        // ⚠⚠ **ここで `return` しないこと。** 「妥当性検査（注釈が成り立つか）」と
        //    「整合性検査（右辺と適合するか）」は**別系統**で、両方を通す必要がある
        //    （再設計文書 D-14）。
        //    以前は `Intersection` / `Result` がこの位置で妥当性だけ見て **return** しており、
        //    **右辺と一切照合していなかった**:
        //      let v: Intersection[Alpha, Beta] = OnlyAlpha(1, 2)   # 片方だけ実装でも通った
        //      let r: Result[int, str] = 1.5                        # float でも通った
        //    仮引数・戻り値の位置では捕まっていたので、原因がこの関数だと特定できた。
        //    2 つのカテゴリを同じ分岐で扱うと「片方やれば済んだ気になる」ので分けてある。
        match &declared {
            InferredType::Intersection(types) => {
                let types_cloned = types.clone();
                self.check_intersection_members(&types_cloned, None);
            }
            InferredType::Result(ok_ty, err_ty) => {
                let (ok_ty, err_ty) = ((**ok_ty).clone(), (**err_ty).clone());
                self.validate_result_type(&ok_ty, &err_ty, None);
            }
            _ => {}
        }
        // ⚠ テンプレート型変数を含む注釈（`let x: T = …`）は照合も採用もしない。
        //    `from_ann` は大文字始まりの未知の識別子をクラス名にするので、型変数と
        //    実在のクラスが型の上では区別できない（`mentions_type_param` の doc）。
        if self.mentions_type_param(&declared) {
            return rhs_ty;
        }
        // ⚠⚠ **整合性検査は `types_compatible` を通す**（タスク 3.3）。
        //    この経路は以前 `type_matches` を直接呼んでいたため `resolve_protocols` が
        //    掛からず、`list[HasN]` の `HasN` が `NamedInstance` のまま**名前**で比較され、
        //    構造的に満たしているクラスを**誤って弾いていた**（タスク 1.3 で実測）。
        //    1.3 では手で `resolve_protocols` を 2 行足して直したが、3.3 で述語の中へ
        //    閉じ込めたので**新しい検査地点で同じ忘れ方ができない**。
        // 不一致は右辺を指す（3-3）。⚠ 上の注釈のエラー（`check_ann_not_bare` など）は注釈が位置を持たないので文の位置。
        // `new_type` の値（`Meter`）は値の部分を入れる（D-17・2-9）
        if !self.negative_into_uint(rhs, &declared)
            && !self.types_compatible(&rhs_ty, &declared, crate::type_check::type_utils::Site::Other)
            && !self.accept_as_base(rhs, &rhs_ty, &declared)
        {
            self.report_error_at(rhs, StaticTypeError {
                kind: TypeErrorKind::VarTypeMismatch {
                    name: var_name.to_string(),
                    expected: declared.clone(),
                    got: rhs_ty,
                },
                span: None,
            });
        }
        // 右辺がリストのリテラル・内包なら、作る配列の種類を宣言の型で決める（`mut xs: list[float] = []`・2-4 の ②）
        crate::type_check::infer::note_list_kind(rhs, &declared);
        // ⚠ **注釈の型で束縛する**（照合を足すだけでは足りない）。
        //    これが右辺の推論型より情報量が多いケースが実在する:
        //      `mut xs: list[int] = []`      … 右辺は要素型なしの `List`
        //      `mut o: int|None = None`      … 右辺は `None` 型
        //      `let d: Drawable = circle`    … 右辺は具体型 `Circle`
        //    採用しないと下流の推論・オーバーロード解決・VM の型特化が右辺依存になる。
        declared
    }

}
