// stmt/check/imports.rs — `import` / `from .. import` の検査: 束縛する名前と、その型。

use super::*;
use crate::ast::{ImportBind, ImportOrigin};

/// Arrow のモジュールなら、**メンバーが確定している**ことのフラグ（[`ClosedModule`]）を作る（2026-10-02）。
///
/// ⚠ メンバーは最上位で束縛される名前すべて（宣言・import の束縛＝再エクスポート・CPython 準拠）と、
///   どこかで import されるサブモジュール（`TypeChecker::namespace_type`）。
/// ⚠ 外部言語のスタブ（cpp / cs / js / rs）は実物の部分集合でありうるので作らない。
/// ⚠ 拡張（`editor`）も CLI と同じに作る（3-3）。以前は拡張だけ import 先を読まず、ホストが渡すスタブが
///   実モジュールの部分集合だったので作らなかった。読めなかった import（`ImportOrigin::unresolved`）の
///   モジュールは呼び出し側が作らない。
pub(crate) fn closed_module(lang: &str, module: &[String]) -> Option<Box<ClosedModule>> {
    if !crate::module_path::is_arrow_source_lang(lang) || module.is_empty() {
        return None;
    }
    Some(Box::new(ClosedModule { name: module.join(".") }))
}

/// C/C++ のモジュールの本体（型スタブ）から、今の Arrow から正しく呼べない関数の `(名前, 理由)` を集める
/// （ffi_value_exchange_plan.md 1-2）。パーサが理由を書いた文字列のデコレータ（`FFI_UNSUPPORTED_MARK` で始まる）
/// を付けている（`parser/imports/cpp.rs`）。
fn ffi_unsupported_fns(body: &[Stmt]) -> Vec<(String, String)> {
    body.iter()
        .filter_map(|st| match st {
            Stmt::FnDef { name, .. } => {
                crate::type_check::ffi_unsupported_reason(st).map(|reason| (name.clone(), reason))
            }
            _ => None,
        })
        .collect()
}

impl TypeChecker {
    /// `import` 文を検査し、モジュール（かパッケージ）の名前を束縛する。
    pub(super) fn check_import(&mut self, lang: &str, module: &[String], body: &[Stmt], bind: Option<&ImportBind>, origin: &ImportOrigin) {
        self.annotate_module_body(lang, module, body);
        let member_types = self.module_member_types(lang, module, body);
        // ⚠ 読めなかった import（拡張だけ・`ImportOrigin::unresolved`）のモジュールは控えない。
        //   控えると「メンバーが 0 個のモジュール」として閉じ、使うたびにエラーを重ねる。
        if !origin.unresolved {
            self.module_member_cache.insert(module.join("."), member_types);
        }
        if let Some(b) = bind {
            let ns_ty = if origin.unresolved {
                // 読めなかった import（拡張だけ）。エラーは拡張が診断として出している。
                // `PyNamespace([])` を束縛すると未知メンバが `Any` になり、`d.Box.bump()` のような
                // 連鎖アクセスが OperationOnAny エラーを重ねる（以前の拡張の
                // examples/interop/py_decorators.ar で実際に発生した）。`Unresolved` は attribute
                // access の match で `_ => {}` に落ちるため「型は分からないがエラーでもない」を表せる。
                InferredType::Unresolved
            } else {
                self.namespace_type(lang, &b.module)
            };
            // 今の Arrow から呼べない C/C++ の関数（1-2）。cpp 系はパッケージではなく、束縛名が
            // 別名かヘッダの名前なので、綴りは `束縛名.関数名`。
            self.ffi_unsupported.retain(|k, _| !k.starts_with(&format!("{}.", b.name)));
            // C/C++（1-2）と Rust（2-5）のスタブはモジュールの関数にフラグを付ける
            if matches!(lang, "cpp-dll" | "cpp-lib" | "rs") {
                let depth = self.state.scope_depth();
                let what = crate::type_check::ffi_kind(lang, false);
                for (f, reason) in ffi_unsupported_fns(body) {
                    let spelled = format!("{}.{f}", b.name);
                    self.ffi_unsupported.insert(spelled.clone(), (depth, spelled, reason, what));
                }
            }
            // `pd.read_csv(..)` で `@overload` の形を選ぶために、別名とモジュールを控える（1-3）
            if lang == "py" {
                self.py_aliases.insert(b.name.clone(), b.module.join("."));
            }
            self.declare(b.name.clone(), ns_ty, false);
        }
    }

    /// `from .. import ..` を検査し、取り込んだ名前を束縛する。
    pub(super) fn check_from_import(
        &mut self,
        lang: &str,
        module: &[String],
        names: &[(String, Option<String>)],
        body: &[Stmt],
        origin: &ImportOrigin,
    ) {
        self.annotate_module_body(lang, module, body);
        let member_types = self.module_member_types(lang, module, body);
        // 読めなかった import（拡張だけ）のモジュールは控えない（`check_import` と同じ理由）。
        if !origin.unresolved {
            self.module_member_cache.insert(module.join("."), member_types.clone());
        }
        let marks_fns = matches!(lang, "cpp-dll" | "cpp-lib" | "rs");
        let unsupported = if marks_fns { ffi_unsupported_fns(body) } else { Vec::new() };
        let what = crate::type_check::ffi_kind(lang, false);
        // CPython: 名前がモジュールに無ければサブモジュール（パーサが先に読み込んでいる）。
        let children = self.module_children.get(&module.join(".")).cloned().unwrap_or_default();
        // ⚠ Arrow のモジュールの名前にもサブモジュールにも無い名前は静的エラー（2026-10-02）。
        //   実行時は `ImportError: cannot import name ..`。
        let closed = if origin.unresolved { None } else { closed_module(lang, module) };
        for (orig_name, alias) in names {
            let is_child = children.contains(orig_name);
            if let Some(c) = &closed {
                if !member_types.contains_key(orig_name.as_str()) && !is_child {
                    self.report_error(StaticTypeError {
                        kind: TypeErrorKind::CannotImportName {
                            module: c.name.clone(),
                            name: orig_name.clone(),
                        },
                        span: None,
                    });
                }
            }
            let bind_name = alias.clone().unwrap_or_else(|| orig_name.clone());
            // 今の Arrow から呼べない C/C++ の関数（1-2）。
            if let Some((_, reason)) = unsupported.iter().find(|(n, _)| n == orig_name) {
                self.ffi_unsupported.insert(
                    bind_name.clone(),
                    (self.state.scope_depth(), orig_name.clone(), reason.clone(), what),
                );
            } else {
                self.ffi_unsupported.remove(&bind_name);
            }
            let child_path: Vec<String> =
                module.iter().cloned().chain([orig_name.clone()]).collect();
            let ty = member_types
                .get(orig_name.as_str())
                .cloned()
                .or_else(|| is_child.then(|| self.namespace_type(lang, &child_path)))
                .unwrap_or(
                    // 読めなかった import では `Any` に落とさない（`check_import` と同じ理由）。
                    if lang == "py" && !origin.unresolved {
                        InferredType::Any
                    } else {
                        InferredType::Unresolved
                    },
                );
            // ⚠ 取り込んだ名前は付け替えられない。**中身は元の宣言の属性に従う**
            //   （`mut` のリストなら `X.append(..)` できる・`let` / `const` ならできない）。
            let contents_mutable = self
                .module_attr_cache
                .get(&module.join("."))
                .and_then(|a| a.get(orig_name.as_str()))
                .is_some_and(|a| a.contents_mutable());
            self.declare_imported(bind_name, ty, contents_mutable);
        }
    }
}
