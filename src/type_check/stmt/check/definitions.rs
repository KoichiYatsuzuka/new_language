// stmt/check/definitions.rs — 型の定義の検査: `class` / `trait` / `enum` とフィールドの宣言。

use super::*;
use crate::ast::TemplateParam;

/// クラス `class_name` の本体に書いた、仮想メソッド（`...` の本体）のエラー。
fn virtual_methods<'a>(class_name: &'a str, body: &'a [Stmt]) -> impl Iterator<Item = StaticTypeError> + 'a {
    body.iter().filter_map(move |st| {
        let Stmt::FnDef { name, is_abstract: true, .. } = st else { return None };
        let kind = DefinitionError::VirtualMethodInClass { class_name: class_name.to_string(), method_name: name.to_string() };
        Some(StaticTypeError { kind: TypeErrorKind::Definition(kind), span: None })
    })
}

/// クラス・trait の本体に書いた、`copy` という名前のメソッドのエラー（open_bugs.md #15）。`x.copy()` はどのインスタンスでも組み込みの複製なので、
/// 書いても呼ばれない。
/// ⚠ 外部言語のスタブのクラスは対象にしない（値が Arrow のインスタンスではなく、`d.copy(..)` は向こう側のメソッドを呼ぶ）。
/// protocol も同じ理由で書ける（満たすのは外部言語のクラスだけ）。
fn copy_methods<'a>(kind: &'static str, type_name: &'a str, body: &'a [Stmt]) -> impl Iterator<Item = StaticTypeError> + 'a {
    let at = |st: &'a Stmt| st.position().map(|p| (p.line, p.col, &p.file));
    let named = |st: &Stmt, test: fn(&str) -> bool| matches!(st, Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } if test(name));
    // trait から継いだ写しは、trait の宣言で知らせてある（`T::copy` の写しが同じ位置を持つ・`with_trait_body_dedup`）
    let inherited: Vec<_> = body.iter().filter(|st| named(st, |n| n.ends_with("::copy"))).filter_map(at).collect();
    body.iter().filter(move |st| named(st, |n| n == "copy") && !at(st).is_some_and(|p| inherited.contains(&p))).map(move |st| StaticTypeError {
        kind: TypeErrorKind::Definition(DefinitionError::CopyMethodDeclared { kind, type_name: type_name.to_string() }),
        span: st.position().cloned(),
    })
}

impl TypeChecker {
    /// 型の名前を、その型の値（`C(..)` と呼べる名前）として宣言する。
    pub(super) fn declare_type_name(&mut self, name: &str) {
        self.declare(
            name.to_string(),
            InferredType::TypeValOf(Box::new(InferredType::NamedInstance(name.to_string()))),
            false,
        );
    }

    /// クラスの定義を検査する。
    pub(super) fn check_class_def(&mut self, name: &str, body: &[Stmt], decorators: &[Expr], template_params: &[TemplateParam]) {
        self.check_decorators(decorators, DecoratorTarget::class(name));
        // ⚠ クラスの型変数はメソッド本体からも見える（`mut v: T` を `self.v` で書く）。
        let saved_tp =
            self.state.push_type_params(template_params.iter().map(|p| p.name.to_string()));
        self.declare_type_name(name);
        self.push_scope();
        self.state.enter_class_body();
        let prev_class = self.state.enter_class(name.to_string());
        // ⚠ 仮想メソッド（`...` 本体）は **trait 専用**。クラスに置くと実装を強制する
        //    相手が居ないので、以前は黙って `None` を返す no-op になっていた（0-10）。
        // ⚠⚠ 外部言語のスタブクラスは `...` 本体を正当に使う（本体が向こう側にある）
        //    ので、**Arrow ソースのクラスだけ**を対象にする（#27-a）。
        if self.registry.arrow_class_names().contains(name) {
            virtual_methods(name, body).chain(copy_methods("class", name, body)).for_each(|e| self.report_error(e));
        }
        // ⚠ 値としての**直接の自己参照フィールド**を禁止する（D37 / タスク 0-6）。
        //   `let next: Node` は無限階層構造になる（C の `struct S { S s; }` と同じ）。
        //   ⚠ **`Option[Node]` / `list[Node]` は許可**。インスタンスは実行時ポインタ
        //     （`Value::Instance(InstRef)`）なので無限にならず、
        //     連結リストや木が書ける。⇒ 型注釈が**クラス名そのもの**のときだけ弾く。
        //   ⚠ 相互再帰（`A.b: B` と `B.a: A`）は同じ理由で不正だが、クラスを跨ぐ
        //     循環検査が要るので**ここでは見ていない**（D37 は直接の自己参照のみ）。
        // ⚠⚠ メンバーに残った `@装飾子` はここで止める。型検査はフィールドを
        //   `Stmt::Field` として拾うので、包まれたままだと**そのメンバーだけ
        //   存在しないことになる**（`'C' has no member 'x'` という無関係な診断が出る）。
        // ⚠ エディタも展開してから型検査する（D5・タスク 5-0）ので、ここで未展開の装飾子に
        //   出会うのは本当に展開漏れのときだけ（以前はエディタだけ黙っていた）。展開に失敗した
        //   ときのエディタは型エラーを出さない（`MetaError` だけを出す）。
        for st in body {
            if let Stmt::MetaDecorated { decorators, .. } = st {
                let deco = match decorators.first() {
                    Some(crate::ast::Expr::Ident { name: d, .. }) => format!("@{d}"),
                    _ => "!...".to_string(),
                };
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Definition(DefinitionError::UnexpandedMemberDecorator {
                        type_name: name.to_string(),
                        decorator: deco,
                    }),
                    span: None,
                });
            }
        }
        for st in body {
            if let Stmt::Field { name: fname, type_ann, .. } = st {
                if type_ann == name || type_ann == "Self" {
                    self.report_error(StaticTypeError {
                        kind: TypeErrorKind::Definition(DefinitionError::SelfReferentialField {
                            class_name: name.to_string(),
                            field_name: fname.to_string(),
                        }),
                        span: None,
                    });
                }
            }
        }
        self.check_stmts(body);
        self.check_fields_initialized(name, body);
        // 基底 trait の要求（フィールド型・メソッドシグネチャ）を満たすか（0-8）。
        // ⚠ 本体を検査した後に呼ぶ。クラスの型変数がまだ積まれている状態で
        //    見たいので `pop_type_params` より前に置く。
        self.check_trait_conformance(name);
        self.state.pop_type_params(saved_tp);
        self.state.exit_class(prev_class);
        self.state.exit_class_body();
        self.pop_scope();
    }

    /// trait の定義を検査する。
    pub(super) fn check_trait_def(&mut self, name: &str, template_params: &[TemplateParam], body: &[Stmt]) {
        self.declare_type_name(name);
        // ⚠⚠ **trait の型変数もスコープへ積む**（タスク 8.5 の計測で判明）。
        //    `ClassDef` は積んでいたのに `TraitDef` は積んでいなかったので、
        //    `trait Holder[T]: let item: T` の `T` が**スコープから見えない**まま
        //    本体を検査していた。`mentions_type_param` が偽を返すため、
        //    「存在しない型名」扱いになる経路がここだけ空いていた。
        let saved_tp =
            self.state.push_type_params(template_params.iter().map(|p| p.name.to_string()));
        self.push_scope();
        self.state.enter_class_body();
        // 既定のメソッドの `self` は trait 自身の型（以前は型が無く、`self` を通るエラーは実装するクラスの写しでだけ見つかった。
        // 実装するクラスが無ければ 1 回も出なかった・open_bugs.md #33）
        let prev_class = self.state.enter_class(name.to_string());
        self.state.in_trait_body = true;
        copy_methods("trait", name, body).for_each(|e| self.report_error(e));
        self.check_stmts(body);
        self.state.in_trait_body = false;
        self.state.exit_class(prev_class);
        self.state.exit_class_body();
        self.pop_scope();
        self.state.pop_type_params(saved_tp);
    }

    /// `enum` の定義を検査する。
    pub(super) fn check_enum_def(&mut self, name: &str, variants: &[(String, Option<Expr>)]) {
        // 関数・ブロックの中の `enum` は、外側の型と同じ名前にできない（open_bugs.md #166・利用者の決定 2026-12-26）。型の名前だけでは
        // 2 つを区別できず、以前は `let b: Shade = a`（`a` は外側の `Shade`）が通った。組み込みの型は、最上位と同じく隠せる
        if self.state.in_local_scope() && self.hides_type(name) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Definition(DefinitionError::EnumHidesType { name: name.to_string() }),
                span: None,
            });
        }
        self.declare_type_name(name);
        self.state.declare_local_enum(name, crate::type_check::registry::enum_member_types(name, variants));
        // ── 妥当性検査: バリアント値は `int`（タスク 3.4・検体 N2）─────────
        //
        // ⚠⚠ 実行時の `build_enum_classes` も同じ検査をするが、**定義が実行されない
        //    経路**では見逃していた。呼ばれない関数の中の
        //      fn never_called() -> int:
        //          enum Bad:
        //              A = "x"
        //    はプログラムが最後まで完走していた（実測）。
        // ⚠ これは整合性検査（3 分類）ではなく**妥当性検査**。「2 つの型が適合するか」
        //    ではなく「定義自身が成り立つか」を見る系統（D-14）。
        // ⚠ 推論できない値（`Unresolved`）は見送る。`a = g()` のような式値は
        //    呼び先の戻り値型が付くようになれば自然に検査される。
        for (vname, value) in variants.iter() {
            let Some(expr) = value else { continue };
            let got = self.infer(expr);
            if matches!(got, InferredType::Unresolved | InferredType::Int) {
                continue;
            }
            // 値の式を指す（3-4）。錨が無ければ文の位置（`enum`）。
            self.report_error_at(expr, StaticTypeError {
                kind: TypeErrorKind::Definition(DefinitionError::EnumVariantNotInt {
                    enum_name: name.to_string(),
                    variant: vname.to_string(),
                    got: got.to_string(),
                }),
                span: None,
            });
        }
    }

    /// `name` という型が、もう見えているか（関数・ブロックの中の `enum` か、大域の利用者の型・取り込んだ型）。
    fn hides_type(&self, name: &str) -> bool {
        self.state.local_enum(name).is_some()
            || self.module_toplevel.last().is_some_and(|t| t.contains(name)) && self.registry.is_global_type(name)
    }

    /// クラスの本体のフィールドの宣言を検査する。
    pub(super) fn check_field_decl(&mut self, name: &str, kind: &FieldKind, type_ann: &str, default: Option<&Expr>) {
        // ⚠ 素の容器型注釈は弾く（タスク 8.1・案 A）。
        self.check_ann_not_bare(type_ann, &format!("field `{name}`"));
        let ty = InferredType::from_ann(type_ann).unwrap_or(InferredType::Unresolved);
        if let Some(expr) = default {
            if matches!(kind, FieldKind::Mut | FieldKind::Let) {
                let kind_str = if matches!(kind, FieldKind::Mut) { "mut" } else { "let" };
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Definition(DefinitionError::FieldDefaultNotAllowed {
                        field_name: name.to_string(),
                        kind: kind_str.to_string(),
                    }),
                    span: None,
                });
            }
            // ⚠ 以前は `infer` の結果を**捨てていた**ので `const K: int = "s"` が
            //    通っていた（0-2 のフィールド書き込みと同じ形の漏れ）。
            let got = self.infer(expr);
            let class_name = self
                .state
                .current_class()
                .unwrap_or("<class>")
                .to_string();
            if !matches!(ty, InferredType::Unresolved | InferredType::Any)
                && !self.mentions_type_param(&ty)
            {
                let ctx = format!("default value of field `{name}` of `{class_name}`");
                // 既定値がリストのリテラル・内包なら、作る配列の種類をフィールドの型で決める（2-4 の ②）
                crate::type_check::infer::note_list_kind(expr, &ty);
                // 不一致は既定値の式を指す（3-3）。
                // `new_type` の値（`Meter`）は値の部分を入れる（D-17・2-9）
                self.note_maybe_base(expr, &got, &ty, false);
                if !self.with_anchor_at(expr, |c| c.check_expected(&got, &ty, false, &ctx))
                    && !self.accept_as_base(expr, &got, &ty)
                {
                    self.report_error_at(expr, StaticTypeError {
                        kind: TypeErrorKind::FieldTypeMismatch {
                            field_name: name.to_string(),
                            class_name,
                            expected: ty.clone(),
                            got,
                        },
                        span: None,
                    });
                }
            }
        }
        // ⚠ メンバーは変数として**宣言しない**（name_scope_plan.md の 1-3・`CheckState::in_class_body`）。
        //   型・可変性はレジストリ（`class_field_details` / `field_is_mutable`）が持ち、`self.x` / `C.K` は
        //   そちらから引く。裸の名前で読むと `BareClassMember` になる（`check_name_defined`）。
    }
}
