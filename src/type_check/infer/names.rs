// type_check/infer/names.rs — 名前の検査: 未定義の名前・裸のクラスメンバー・呼べない外部関数。

use super::*;
use crate::ast::ConstCell;

impl TypeChecker {
    /// 今の Arrow から正しく呼べない C/C++ の関数を使っていたらエラーにする（ffi_value_exchange_plan.md 1-2）。
    ///
    /// `spelled` は束縛の綴り（fp.f / f）、`binding` はその先頭の名前（fp / f。束縛の深さを見て、同じ綴りの別の束縛を
    /// 取り違えない）。呼び出しに限らず、値として持ち出すのもエラー
    /// （どの使い方でも、戻り値が壊れる・落ちる・書き込みが失われる関数なので）。
    pub(super) fn check_ffi_unsupported_use(&mut self, spelled: &str, binding: &str, span: Option<Span>) {
        let Some((depth, shown, reason, what)) = self.ffi_unsupported.get(spelled) else { return };
        if self.state.lookup_depth(binding) != Some(*depth) {
            return;
        }
        let (function, reason, what) = (shown.clone(), reason.clone(), what.to_string());
        self.report_error(StaticTypeError {
            // フラグの付いたモジュールの関数は C/C++ と Rust のスタブ（クラスのメソッドは `TypeRegistry::ffi_unsupported_method` が引く）
            kind: TypeErrorKind::Call(CallError::FfiUnsupported { what, function, reason }),
            span,
        });
    }

    /// 今のスコープに無い名前を読み書きしたとき、それが**ここから見えない**ならエラーにする（10-12・name_scope_plan.md の 1-4）。
    ///
    /// 規則は `type_check::names` の doc。次のどれかなら通す: 実行時の組み込みの名前・クラス / trait / protocol /
    ///   テンプレートの名前・今見えている型変数・`Self`・`_`、それと**後で実行される本体の中から読む、このモジュールの
    ///   最上位の束縛**（前方参照）。import 先を読めていない環境（エディタ）では見ない。
    /// ⚠ 関数の名前を特別扱いしない。最上位の関数は宣言した時点からスコープにあり（`check_fn_def`）、
    ///   その前に読めるのは後で実行される本体の中だけ（実行時も関数を巻き上げない）。
    /// 戻り値は**見えるか**（通したら `true`・エラーにしたら `false`。判定しない環境では `true`）。
    pub(in crate::type_check) fn check_name_defined(&mut self, name: &str) -> bool {
        if self.registry_incomplete {
            return true;
        }
        if self.already_reported_undefined(name) {
            return false;
        }
        if let Some((class_name, spelled)) = self.bare_class_member(name) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::BareClassMember { name: name.to_string(), class_name, spelled },
                span: None,
            });
            return false;
        }
        let forward_ref = self.state.in_deferred_body()
            && self.module_toplevel.last().is_some_and(|t| t.contains(name));
        if forward_ref
            || self.cli_args_type(name).is_some()
            || crate::type_check::names::is_runtime_builtin_name(name)
            || name == "Self"
            // `case _:` の `_`（どれにも当たるアーム）。束縛ではないので宣言の集合には入らない。
            || name == "_"
            || self.state.is_type_param(name)
            // 関数・ブロックの中だけの `enum` は、見えるならスコープにある（ここへ来たら、もう見えない）
            || self.registry.is_global_type(name)
            || self.registry.template_params(name).is_some()
        {
            return true;
        }
        self.report_error(StaticTypeError {
            kind: super::super::meta_bodies::undefined_name(self, name),
            span: None,
        });
        false
    }

    /// CLI の引数の大域変数 `args`（`arrow f.ar --key value`）なら、その型 `dict[str, str]`（open_bugs.md の #30）。
    ///
    /// 実行時は**エントリのファイルの最上位**に `let args` を置く（`Interpreter::set_cli_args`・引数が無ければ空の dict）ので、
    /// エントリのファイルの文脈（import したモジュールの本体の中でない）で、どのスコープにも無い `args` だけがこれになる。
    /// 利用者が同じ名前を束縛すれば（`let args = ..`・仮引数の `args`）そちらが勝つ（スコープを先に引く）。
    /// ⚠ 以前は型検査が知らず、`args["key"]` が `name 'args' is not defined` の静的なエラーで実行できなかった。
    /// ⚠ スコープに宣言しないのは、宣言すると利用者の `let args = ..` が「もう宣言してある」のエラーになるため。
    pub(in crate::type_check) fn cli_args_type(&self, name: &str) -> Option<InferredType> {
        (name == "args" && self.module_toplevel.len() == 1)
            .then(|| InferredType::DictOf(Box::new(InferredType::Str), Box::new(InferredType::Str)))
    }

    /// 同じ文で、同じ名前の「見えない名前」のエラーをもう出したか（name_scope_plan.md の 1-4・R-2）。
    ///
    /// 以前はエラーの位置が文の位置だったので、`n = n + 1` の左辺と右辺、`mh.enable(1)` をレシーバと呼び出しの
    /// 2 経路で推論する形が、同じエラーを 2 回出していた。
    /// ⚠ エラーは名前の位置を指す（diagnostic_position_plan.md の 2-2）ので、エラーの位置ではなく
    ///   **報告したときの文の位置**（`Diagnostics::errors_with_stmt`）で比べる（2-3）。同じ文を 2 回検査しても
    ///   1 件のまま。⚠ 横に別の表を持たないのは、型だけが欲しい推論がエラーを捨てる（`Diagnostics::rollback`）と
    ///   表だけが残り、本物のエラーを「もう出した」と取り違えるため。
    pub(in crate::type_check) fn already_reported_undefined(&self, name: &str) -> bool {
        let Some(pos) = self.stmt_pos.as_ref() else { return false };
        self.diags.errors_with_stmt().any(|(e, at)| {
            let same_name = match &e.kind {
                TypeErrorKind::UndefinedName { name: n } | TypeErrorKind::BareClassMember { name: n, .. } | TypeErrorKind::RuntimeNameInMetafunction { name: n } => n == name,
                _ => false,
            };
            same_name && at.is_some_and(|s| s.file == pos.file && s.line == pos.line && s.col == pos.col)
        })
    }

    /// 見えない名前 `name` が、検査中のクラスの**メンバー**なら（クラス名, 書くべき形）（name_scope_plan.md の 1-3）。
    ///
    /// メンバーはクラスのスコープに宣言しない（`CheckState::in_class_body`）ので、メソッドの中の裸のフィールド名は
    /// ここに来る。⚠ 1-3 の当時は、プログラムのどこかで束縛される名前を全部通していた（`__init__` の同名の
    /// 引数などで通ってしまう）ので、それより先に見ていた。今も「何が違うか」を添えるために先に見る。
    /// ⚠ モジュールの最上位の束縛と同じ名前なら対象外（メソッドから同じ名前の最上位の変数を読む・前方参照は正しい）。
    /// ⚠ メンバーの顔ぶれが未確定のクラス（未展開の装飾子）も対象外。
    fn bare_class_member(&self, name: &str) -> Option<(String, String)> {
        let class = self.state.current_class()?;
        if self.module_toplevel.last().is_some_and(|t| t.contains(name)) || self.registry.members_unresolved(class) {
            return None;
        }
        let spelled = if let Some((kind, _)) =
            self.registry.class_field_details(class).and_then(|f| f.get(name))
        {
            match kind {
                FieldKind::Const | FieldKind::StaticMut => format!("{class}.{name}"),
                FieldKind::Mut | FieldKind::Let => format!("self.{name}"),
            }
        } else if self.registry.class_methods(class).is_some_and(|m| m.contains_key(name)) {
            format!("self.{name}")
        } else {
            return None;
        };
        Some((class.to_string(), spelled))
    }

    /// 名前の読みの型。
    ///
    /// 記憶域の解決（`res`）はリゾルバが型検査の後に書くので、ここでは常に未解決。
    /// 型検査は名前でスコープを引くだけで `res` を見ない。
    pub(super) fn infer_ident(&mut self, name: &str, node_id: u32, konst: &ConstCell) -> InferredType {
        // テンプレートの関数は、型引数を書いて初めて関数の値になる（open_bugs.md #36・#192）
        let template_base = self.take_template_base();
        if self.state.is_local_template(name) || !template_base && self.is_template_fn(name) && !self.local_value_hides(name) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Call(CallError::TemplateMissingTypeArgs { name: name.to_string() }),
                span: None,
            });
            return InferredType::Unresolved;
        }
        // 最上位の `const` の値を読みのノードへ写す（speed_plan.md 2-14）
        if let Some(lit) = self.lookup(name).and_then(|v| v.konst) {
            konst.set(lit);
        }
        // `if r.is_OK():` で絞り込んだ `Result` の読みに、中の値を取り出すフラグを付ける（open_bugs.md #31）
        // ⚠ `r.is_OK()` のレシーバ（`keep_result_read`）は元の `Result` の値として読む（open_bugs.md #33）
        let keep_result = self.keep_result_read && self.lookup(name).is_some_and(|v| v.result_inner.is_some());
        if let Some(ok) = self.lookup(name).and_then(|v| v.result_inner) {
            if !keep_result {
                konst.set_result_inner(ok);
                self.annotations.note_result_read(node_id, ok);
            }
        }
        // 組み込みの型に絞り込んだ変数（`if x is float:`）の値が `new_type`（`Meter`）かもしれなければ、値の部分を読む（open_bugs.md の #91）
        self.note_new_type_read(name, node_id);
        let in_scope = self.lookup(name).map(|v| match (&v.narrowed_from, keep_result) {
            (Some(from), true) => from.clone(),
            _ => v.ty.clone(),
        });
        let binding = self.lookup(name).and_then(|v| v.binding);
        // どのスコープにも無い名前（フェーズ10 10-12）。以前は `Unresolved` に倒して素通しにしていた。
        // ⚠ 関数表（`fn_sigs`）で型が引けても見る（name_scope_plan.md の 1-4）。関数表はプログラム全体の
        //   表で、別の関数の中の入れ子の関数・後で定義する関数も載っている（§0 の A7・B3）。
        let visible = in_scope.is_some() || self.check_name_defined(name);
        // 使っている位置の結び付き（エディタだけ・2-2）。束縛の記録がある変数と、見えない名前だけを記録する。
        if !self.in_instance_decl() {
            if let Some(uses) = self.uses.as_mut() {
                if !visible {
                    uses.push(crate::type_check::NameUse { node_id: node_id, binding: None });
                } else if let Some(b) = binding {
                    uses.push(crate::type_check::NameUse { node_id: node_id, binding: Some(b) });
                }
            }
        }
        let found = in_scope
            // ⚠⚠ **変数スコープに無ければ関数を探す**（タスク 2.2）。
            //    以前はここで `Unresolved` に倒していたため、`fn` を名前で参照した
            //    **関数値に型が付いていなかった**。`Unresolved` は
            //    `type_matches_exact` の万能受容体なので
            //      let x: int = wrong                       # int 変数に関数が入る
            //      let f: function[int]->int = takes_str    # シグネチャ違いが通る
            //    が黙って通っていた。引数・戻り値は `fn_sigs` に揃っている。
            .or_else(|| self.fn_value_type(name))
            // CLI の引数の `args`（エントリのファイルだけ・open_bugs.md の #30）
            .or_else(|| self.cli_args_type(name));

        // `from h import[cpp-dll] f` した、今の Arrow から呼べない C の関数（1-2）。
        self.check_ffi_unsupported_use(name, name, None);
        let result = found.or_else(|| self.self_class_type(name)).unwrap_or(InferredType::Unresolved);
        // ── AST 型解決層（#15b）── 参照サイトごとの型を焼く。
        // 変数単位ではなく**参照位置単位**なのが要点で、型ガード絞り込みは
        // 分岐スコープでの再 `declare` として実装されているため、同じ変数でも
        // 参照位置によって `lookup` の答えが変わる。
        self.annotations.set_resolved(node_id, result.clone());
        result
    }

    /// 組み込みの型に絞り込んだ変数 `name` の値が `new_type` かもしれないなら、読み `node_id` に、値の部分にするフラグ（`maybe_base`）を付ける。
    ///
    /// 例: `x: Any` の `if x is float:` の中の `x` は、値が `Meter(1.5)` なら `1.5` として読む。
    pub(in crate::type_check) fn note_new_type_read(&mut self, name: &str, node_id: u32) {
        let of_class = |t: &InferredType| match t {
            InferredType::NamedInstance(n) => !crate::builtin_names::is_lowercase_type_name(n),
            t => matches!(t, InferredType::GenericInstance { .. }),
        };
        let Some(ty) = self.lookup(name).filter(|v| v.may_be_new_type && !of_class(&v.ty)).map(|v| v.ty.clone()) else { return };
        let names = self.new_types_under(&ty);
        let steps: Vec<(&str, Option<u8>)> = names.iter().map(|n| (n.as_str(), Some(0))).collect();
        self.annotations.set_maybe_base(node_id, crate::type_check::annotations::base_steps_text(&steps));
        self.new_type_reads.push(node_id);
    }

    /// メソッドの本体の値 `Self`（いまのクラス）の型 `type[C]`。trait の既定の本体では、どのクラスで動くかが決まらないので `None`。
    ///
    /// ⚠ 以前は型が分からないままだったので、`let s: str = Self(1)` も `Self.nope()` も通った（open_bugs.md の #80・2026-12-23）
    fn self_class_type(&self, name: &str) -> Option<InferredType> {
        let class = self.state.current_class().filter(|_| name == "Self")?;
        Some(InferredType::TypeValOf(Box::new(Self::instance_type_of(class))))
    }

    /// `local::名前` の読みの型。
    ///
    /// `local::` の名前空間に束縛されるのは可変長パラメータの `local::args` だけ（`declare_param_in`）。
    /// ⚠ 見つからない名前は静的なエラー（known_bugs.md #22）。以前は `Unresolved` に倒して素通しにしていたので、
    ///   `local::calls`（`static mut calls` のつもり）が型検査を通り、VM のコンパイラが枠に載せられず
    ///   `VmForceError` で落ちていた。
    pub(super) fn infer_local_var(&mut self, name: &str) -> InferredType {
        let key = format!("local::{}", name);
        match self.lookup(&key).map(|v| v.ty.clone()) {
            Some(ty) => ty,
            None => {
                if !self.registry_incomplete && !self.already_reported_undefined(&key) {
                    self.report_error(StaticTypeError {
                        kind: TypeErrorKind::UndefinedName { name: key },
                        span: None,
                    });
                }
                InferredType::Unresolved
            }
        }
    }
}
