// type_check/stmt/modules.rs — import したモジュールの本体の検査と、名前空間の型（メンバー・再エクスポート・`collect_module_types`）。

use {
    crate::ast::{Expr, Stmt, TupleTarget},
    crate::template_imports::{arrow_import, instance_decl_name, template_decl_name},
    crate::type_check::types::{FnTypeParam, InferredType},
    crate::type_check::TypeChecker,
};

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
        // このモジュールが取り込んだモジュールの本体にだけある具体化（再エクスポートしたテンプレート・open_bugs.md の #81）
        if !first {
            for nested in crate::nested_templates::imports_holding_instances(body) {
                let (lang, module, body) = arrow_import(nested).expect("an Arrow import");
                self.annotate_module_body(lang, module, body);
            }
        }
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
                .filter(|st| template_decl_name(st).is_some())
                .cloned()
                .chain(fresh)
                .collect();
            &owned
        };
        let saved = std::mem::take(&mut self.diags);
        // ⚠ モジュールの本体の名前は**そのモジュールの文脈で**引く（`tags.Tag`・フェーズ10 10-8）。
        //   知らないモジュール（外部言語）では文脈は変わらない。
        let prev_scope = self.registry.scopes.enter(&crate::module_path::type_module_name(module));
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
        self.registry.scopes.leave(prev_scope);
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
        let mut module_diags = module_diags;
        if crate::module_path::is_arrow_source_lang(lang) {
            module_diags.take_temp_writes().into_iter().for_each(|w| self.diags.note_temp_write(w));
        }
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
    fn for_element_type(iter_ty: &InferredType) -> InferredType {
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
            // 文字列の反復は 1 文字ずつの `str` を返す。
            InferredType::Str => InferredType::Str,
            // 1 行ずつの `Code`（`for line in m.code():`）
            InferredType::Code => InferredType::Code,
            _ => InferredType::Unresolved,
        }
    }

    /// `for` の要素の型（[`Self::for_element_type`] に、protocol の型の値を足したもの・pandas_import_plan.md の 6-7）。
    /// protocol は `__iter__` が返す反復子の要素（ジェネレータなら要素・`Iterator[T]` なら `__next__` の戻り値）。
    pub(crate) fn iter_element_type(&self, iter_ty: &InferredType) -> InferredType {
        // タプルの反復は各要素を順に返すので、要素の型の合成（リストのリテラルと同じ）。⚠ 以前は、違う型が並ぶと `Unresolved` で、
        // `for v in (1, "a"):` の `let s: str = v` に `int` がそのまま入った（open_bugs.md の #98）
        if let InferredType::Tuple(types) = iter_ty {
            return self.join_elem_types(types.clone());
        }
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
        let prev = self.registry.scopes.enter(&crate::module_path::type_module_name(module));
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
                        match self.fn_value_type(name) {
                            Some(t) => {
                                raw.insert(name.clone(), t);
                            }
                            // オーバーロードは関数値の型が 1 つに決まらない（同じファイルの関数と同じ）。⚠ 以前は `collect_module_types` が
                            // 載せた最後の定義の型が残り、`m.twice(3)` をその型だけで検査した（open_bugs.md の #62・2026-12-23）
                            None if self.visible_fn_sigs(name).is_some_and(|s| s.len() > 1) => {
                                raw.insert(name.clone(), InferredType::Unresolved);
                            }
                            None => {}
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
        self.registry.scopes.leave(prev);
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
                Stmt::Mut(name, _, _, _) | Stmt::Static(name, ..) => {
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
}
