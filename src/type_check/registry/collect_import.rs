// type_check/registry/collect_import.rs — 収集パスの `import`: モジュールの名前の控えと、本体の収集。

use super::builder::{annotation_names, is_arrow_source_lang, names_types_by_module, qualify_module_body, TypeRegistryBuilder};
use super::scopes::NameScope;
use crate::ast::Stmt;
use crate::module_path::type_module_name;
use crate::template_imports::{arrow_import, imports_holding_instances, instance_decl_name};

/// `import` 文 `stmt` が束縛する名前を、文脈の表 `scope` に控える（`ModuleScopes::tables` の doc・10-8）。
///
/// `qualified` は型をモジュールの名前で修飾するか（Arrow のソースと `py`・`names_types_by_module`、`qualified_stubs`）。
fn note_imported_names(scope: &mut NameScope, stmt: &Stmt, modpath: &str, body: &[Stmt], qualified: bool) {
    // 外部言語のモジュールの別名と、そのスタブのクラスを控える（`NameScope::foreign`・7-6）。
    // ⚠ `py` は修飾名（`zoo.Dog`）で登録するので控えない（控えると `z.Dog` が素の `Dog` を指す）。
    if !qualified {
        if let Stmt::Import { bind: Some(b), .. } = stmt {
            let classes = body.iter().filter_map(|st| match st {
                Stmt::ClassDef { name, .. } => Some(name.clone()),
                _ => None,
            });
            scope
                .foreign
                .entry(b.name.clone())
                .or_default()
                .extend(classes);
        }
    }
    // 今の文脈に別名・取り込んだ名前を控える（`ModuleScopes::tables` の doc・10-8）。
    if qualified {
        match stmt {
            // ⚠ 束縛名と、そこへ入るモジュールは AST の `bind`（CPython 準拠）。
            //   `import a.b` は `a` → パッケージ `a`（`a.b.Tag` は `a` を引き直して `a.b.Tag`）。
            Stmt::Import { bind, .. } => {
                if let Some(b) = bind {
                    scope.modules.insert(b.name.clone(), type_module_name(&b.module));
                }
            }
            Stmt::FromImport { names, .. } => {
                for (orig, alias) in names {
                    scope.names.insert(
                        alias.clone().unwrap_or_else(|| orig.clone()),
                        format!("{modpath}.{orig}"),
                    );
                }
            }
            _ => {}
        }
    }
}

impl TypeRegistryBuilder {
    /// import 先モジュールの定義も収集する（#16 段階 F）。
    ///
    /// これが無いと import したクラスが `known_class_names` に載らず、
    /// **メインプログラム側でも** `v.x`（`v: Vec2` が import 由来）の型が引けない。
    /// 実測では import クラスを使う算術が 1 件も型特化されていなかった。
    /// 同一モジュールの二重収集は `fn_sigs` の偽オーバーロードを生むので弾く。
    pub(super) fn collect_import(&mut self, stmt: &Stmt, lang: &str, module: &[String], body: &[Stmt]) {
        let modpath = type_module_name(module);
        let arrow = is_arrow_source_lang(lang);
        let qualified = names_types_by_module(lang) || self.qualified_stubs.contains(&modpath);
        note_imported_names(self.reg.scopes.table_mut(self.cur_scope), stmt, &modpath, body, qualified);
        // 具体化（展開器が置いた `Box[int]`）は、集めたものを控える（`seen_instances` の doc）。
        let instances: Vec<Stmt> = body
            .iter()
            .filter(|st| {
                instance_decl_name(st).is_some_and(|n| {
                    self.seen_instances.insert((lang.to_string(), module.to_vec(), n.to_string()))
                })
            })
            .cloned()
            .collect();
        if self.seen_modules.insert((lang.to_string(), module.to_vec())) {
            if qualified {
                // モジュールの宣言は `tags.X` の名前で登録する（`qualify_module_body`・10-8）。
                let (qbody, scope) = qualify_module_body(&modpath, body, arrow, &self.qualified_stubs);
                let idx = self.reg.scopes.add_module(modpath.clone(), scope);
                // `py` は修飾するが外部言語のまま集める（`names_types_by_module` の doc・#27-a）。
                if !arrow {
                    self.foreign_depth += 1;
                }
                let prev_lang = if arrow { self.foreign_lang.take() } else { self.foreign_lang.replace(lang.to_string()) };
                self.collect_in_module(&modpath, idx, &qbody);
                self.foreign_lang = prev_lang;
                if !arrow {
                    self.foreign_depth -= 1;
                }
            } else {
                // 外部言語のスタブ本体に入る間は `arrow_class_names` へ載せない（#27-a）。
                self.foreign_depth += 1;
                let prev_lang = self.foreign_lang.replace(lang.to_string());
                self.collect(body);
                self.foreign_lang = prev_lang;
                self.foreign_depth -= 1;
            }
            return;
        }
        // ⚠ 2 回目以降の `import`: この本体と、このモジュールが取り込んだモジュールの本体にだけある具体化を集める（2-16・open_bugs.md の #81）
        if arrow {
            if let Some(idx) = self.reg.scopes.index_of(&modpath) {
                let prev = std::mem::replace(&mut self.cur_scope, idx);
                for nested in imports_holding_instances(body) {
                    let (lang, module, body) = arrow_import(nested).expect("an Arrow import");
                    self.collect_import(nested, lang, module, body);
                }
                self.cur_scope = prev;
            }
        }
        if !instances.is_empty() {
            match self.reg.scopes.index_of(&modpath) {
                Some(idx) if qualified => {
                    let scope = self.reg.scopes.table_mut(idx).clone();
                    let map = scope.instance_map();
                    let q = |s: &str| crate::module_path::strip_absolute(&crate::template_subst::subst_type(s, &map)).into_owned();
                    let types = annotation_names(&scope, body, arrow);
                    let qinst: Vec<Stmt> = crate::template_subst::subst_stmts(&instances, &types)
                        .into_iter()
                        .map(|mut st| {
                            if let Stmt::ClassDef { name, .. }
                            | Stmt::FnDef { name, .. }
                            | Stmt::GenDef { name, .. } = &mut st
                            {
                                *name = q(name);
                            }
                            st
                        })
                        .collect();
                    self.collect_in_module(&modpath, idx, &qinst);
                }
                _ => self.collect(&instances),
            }
        }
    }
}
