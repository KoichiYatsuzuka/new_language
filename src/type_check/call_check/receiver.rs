// type_check/call_check/receiver.rs — 呼び先の式の読み取り: レシーバの型・メソッドの有無・呼び先の名前。

use super::*;
use crate::token::Span;
use crate::type_check::errors::NotThroughTrait;

/// `x.f(..)` の形の呼び出しのレシーバを調べた結果（[`TypeChecker::infer_receiver`]）。ほかの形の呼び出しでは既定値のまま。
#[derive(Default)]
pub(super) struct Receiver {
    /// レシーバの型・メソッド名・位置（組み込みの値のメソッドの検査に使う。引数の型が揃ってから使う）。
    pub(super) builtin: Option<(InferredType, String, Span)>,
    /// レシーバの型が protocol（`h: Holder[int]`）なら、その名前と型引数。メソッドの引数と戻り値は protocol の要求の
    /// シグネチャで検査する（pandas_import_plan.md の 6-5・`check_protocol_method_call`）。
    pub(super) protocol: Option<(String, Vec<InferredType>)>,
    /// レシーバがインスタンス（クラスの値でない）か。trait の宣言のシグネチャで検査するのはインスタンスの呼び出しだけ（U-3）
    pub(super) is_instance: bool,
    /// レシーバのクラスとメソッドの名前。`Some` ならレシーバはもう推論してあるので、呼び先の式を推論し直さない
    /// （二度推論すると、レシーバのエラーが重なる）。
    pub(super) method: Option<(String, String)>,
}

impl TypeChecker {
    /// `class` のインスタンスから、クラスの関数 `attr`（`static fn` / `class_method fn`）を呼ぶ・読むのは `StaticMethodOnInstance`。
    ///
    /// ⚠ Python のクラスの静的メソッド・クラスメソッドはインスタンスからも使える（CPython と同じ・known_bugs.md の #5）。
    /// ⚠ 以前は `static fn` の呼び出しだけを見ていて、`c.who()`（`class_method`）と値としての読み（`let f = c.who`）は、型検査を通って
    ///   必ず実行時の `AttributeError` になっていた（open_bugs.md の #82・2026-12-23）。
    pub(in crate::type_check) fn check_class_function_on_instance(&mut self, class: &str, attr: &str, span: &Span) {
        let class_method = self.registry.is_class_method(class, attr);
        if !(class_method || self.registry.is_static_method(class, attr)) || self.registry.is_cpython_class(class) {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Call(CallError::StaticMethodOnInstance {
                method_name: attr.to_string(),
                class_name: class.to_string(),
                class_method,
            }),
            span: Some(span.clone()),
        });
    }

    /// trait の名前（`object`）から `method` を呼ぶ・読む形が、使えるものかを確かめる（open_bugs.md #94）。
    ///
    /// ⚠ 見るのは trait の名前を書いた形だけ。`type[T]` の変数（`class_method` の `cls`）は、実装するクラスを持つのでそのまま使える。
    pub(in crate::type_check) fn check_trait_name_member(&mut self, object: &Expr, obj_ty: &InferredType, method: &str, span: &Span) {
        let InferredType::TypeValOf(inner) = obj_ty else { return };
        let InferredType::NamedInstance(name) = &**inner else { return };
        let written = match object {
            Expr::Ident { name, .. } => name.clone(),
            Expr::Attr { object, attr, .. } => match self.module_path_of_expr(object) {
                Some(path) => format!("{path}.{attr}"),
                None => return,
            },
            _ => return,
        };
        if !self.registry.is_known_trait(name)
            || self.registry.resolve(&written) != self.registry.resolve(name)
            || !self.registry.trait_methods(name).is_some_and(|m| m.contains_key(method))
        {
            return;
        }
        let why = if self.registry.is_static_method(name, method) {
            NotThroughTrait::Static
        } else if self.registry.is_abstract_trait_method(name, method) {
            NotThroughTrait::Abstract
        } else if self.registry.template_params(name).is_some_and(|p| !p.is_empty()) {
            NotThroughTrait::TypeParams
        } else {
            return;
        };
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Call(CallError::TraitMethodThroughName {
                trait_name: name.clone(),
                method_name: method.to_string(),
                why,
            }),
            span: Some(span.clone()),
        });
    }

    /// `x.f(..)` のレシーバ `x` を 1 度だけ推論し、メソッドの有無・アクセス制御・可変性を検査する。
    ///
    /// 対象: インスタンスのメソッド（`obj.method()`）・クラスのメソッド（`ClassName.method()`）・メソッドの連鎖
    /// （`Builder(1).set(5)`）。`Err` は、レシーバだけで呼び出しの型が決まったとき（`Result` の `is_OK()` など）のその型。
    pub(super) fn infer_receiver(&mut self, func: &Expr, args: &[CallArg]) -> Result<Receiver, InferredType> {
        let mut recv = Receiver::default();
        let Expr::Attr { object, attr, span, attr_span, .. } = func else { return Ok(recv) };
        // 属性のエラーは**属性名**を指す（`.` ではない・diagnostic_position_plan.md の 3-5）。合成した属性参照（位置 0）は `.`。
        let span = if attr_span.line != 0 { attr_span } else { span };
        // `Result` の中の値に絞り込んだ変数（早期 return の後ろ）の `r.is_OK()` / `r.is_ERR()` は、元の `Result` の値を読んで
        // 確かめ直す（中の値を取り出さない・open_bugs.md #33）
        let keep = (attr == "is_OK" || attr == "is_ERR")
            && args.is_empty()
            && matches!(object.as_ref(), Expr::Ident { name, .. } if self.lookup(name).is_some_and(|v| v.result_inner.is_some()));
        let prev_keep = std::mem::replace(&mut self.keep_result_read, keep);
        let obj_ty = self.infer(object);
        self.keep_result_read = prev_keep;
        self.note_method_use(Some(&obj_ty), attr);
        if let InferredType::Protocol(p, pargs) = self.resolve_protocols(&obj_ty) {
            recv.protocol = Some((p, pargs));
        }
        self.check_mutating_method_receiver(object, attr, &obj_ty, span);
        // ⚠ 組み込みコレクションメソッドの引数型は `arg_data` が揃ってから検査する
        //    （タスク 5.2c・検体 `L14`）。レシーバの型をここで控えておく。
        recv.builtin = Some((obj_ty.clone(), attr.clone(), span.clone()));

        // Result[T, E] の is_OK() / is_ERR() は特別扱いして bool を返す。
        // 他のメソッドやアトリビュートアクセスは OperationOnUnion エラーを発生させる。
        // 型は組み込みの値のメソッドの表（`builtin_method_sigs`・拡張と同じ・open_bugs.md #66）。
        if let IT::Result(_, _) = &obj_ty {
            if let Some(ret) = crate::type_check::builtin_method_types::table_method_return(&obj_ty, attr).filter(|_| args.is_empty()) {
                return Err(ret);
            } else {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Operation(OperationError::OperationOnUnion {
                        union_type: obj_ty.to_string(),
                        op: format!("method/attribute `{attr}`"),
                    }),
                    span: Some(span.clone()),
                });
                return Err(InferredType::Unresolved);
            }
        }

        // ⚠⚠ **テンプレートの具体化（`Box[int]`）もレシーバとして解決する**（タスク 2-8 段階 2）。
        //   以前は `GenericInstance` が下の `_ => None` に落ち、メソッド呼び出しの検査が
        //   **丸ごと飛ばされていた**（型違いの引数・戻り値・存在しないメソッド・アクセス制御・
        //   `static` の誤用がすべて通った。フェーズ10 の発端）。単相化したクラスがあれば
        //   それを普通のクラスとして使う。
        let instance_cls: Option<String> = match &obj_ty {
            InferredType::GenericInstance { .. } => {
                self.registry.instance_class(&obj_ty.to_string()).cloned()
            }
            _ => None,
        };
        let is_instance = matches!(obj_ty, InferredType::NamedInstance(_)) || instance_cls.is_some();
        let cls_name_opt: Option<String> = match &obj_ty {
            // protocol の型の値（6-5）は protocol の名前でメンバーの有無を見る（`member_exists`）
            _ if recv.protocol.is_some() => recv.protocol.as_ref().map(|(p, _)| p.clone()),
            InferredType::GenericInstance { .. } => instance_cls.clone(),
            InferredType::NamedInstance(cls) => Some(cls.clone()),
            InferredType::TypeValOf(inner) => match inner.as_ref() {
                InferredType::NamedInstance(cls) => Some(cls.clone()),
                // 具体化を値として使う形（`Stack[int].empty()`・10-9）は単相化した具体クラス。
                InferredType::GenericInstance { .. } => {
                    self.registry.instance_class(&inner.to_string()).cloned()
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(cls_name) = cls_name_opt {
            if is_instance {
                self.check_class_function_on_instance(&cls_name, attr, span);
            }
            // アクセス制御（`infer` の属性の読みと同じ）。⚠ クラス経由の呼び出し
            // （`Cls.m()`・静的メソッド）も同じく見る（10-6）。
            self.check_member_access_static(&cls_name, attr, Some(span.clone()));
            // 変更できないレシーバへの `mut self` メソッド（10-15）。
            if is_instance || recv.protocol.is_some() {
                self.check_mut_self_method_receiver(object, &cls_name, attr, span);
            }
            recv.is_instance = is_instance;
            self.check_trait_name_member(object, &obj_ty, attr, span);
            // ⚠⚠ **メソッド呼び出しは `infer_attr` を通らない**（オブジェクトを
            //    二度推論しないよう `self.infer(object)` を直接呼んでいる）。
            //    ⇒ 存在検査（タスク 7.5）を**ここにも**書く必要がある。
            //    検体 `M1`（フィールドの読み）は `infer_attr` 側で閉じたが、
            //    `M2`（メソッドの呼び出し）はこの経路なので別に閉じる。
            // ⚠ `__getattr__` を上書きした Python のクラスのインスタンスは、無い名前も上書きが答える（読んで呼ぶ・#11）。
            let answered_by_hook = is_instance && self.getattr_hook_type(&cls_name).is_some();
            if self.check_template_method_named(&cls_name, attr, span) {
                return Err(InferredType::Unresolved);
            }
            if !self.member_exists(&cls_name, attr) && !answered_by_hook {
                let kind = self.no_such_member(&cls_name, attr);
                self.report_error(StaticTypeError { kind, span: Some(span.clone()) });
            }
            recv.method = Some((cls_name, attr.clone()));
        }
        Ok(recv)
    }

    /// 呼び先の名前（関数・クラスの表を引く名前。値のメソッドでは表示にだけ使う）。
    pub(super) fn callee_name(&self, func: &Expr) -> Option<String> {
        match func {
            Expr::Ident { name, .. } => Some(name.clone()),
            // ⚠ モジュールの名前空間のメンバー（`t.Tag(1)` / `t.make(1)`）は修飾名で引く
            //   （フェーズ10 10-8）。素の `Tag` で引くとメインの同名クラスを見てしまう（実測）。
            // ⚠ 呼び先のレシーバがモジュールの連鎖（`a.b.f(..)`・`import a.b` は `a` を束縛する）なら、
            //   修飾名 `a.b.f` で引く（CPython 準拠・2026-10-02）。
            Expr::Attr { object, attr, .. } if self.module_path_of_expr(object).is_some() => {
                self.module_path_of_expr(object).map(|p| format!("{p}.{attr}"))
            }
            Expr::Attr { object, attr, .. } => match object.as_ref() {
                Expr::Ident { name, .. } => match self.lookup(name).map(|v| &v.ty) {
                    // ⚠ `import[py]` のモジュール（`PyNamespace`）も修飾名で引く（`zoo.Dog`）。以前は素の `Dog` で
                    //   引いていたので、`z.Dog()` がメインの同名クラスの `__init__` で検査されていた（実測）。
                    Some(InferredType::Namespace(..) | InferredType::PyNamespace(..)) => {
                        // ⚠ 外部言語のモジュール（cpp / cs …）は素の名前で登録したまま。
                        Some(self.registry.scopes.module_member(name, attr).unwrap_or_else(|| attr.clone()))
                    }
                    // ⚠ 型の分からないレシーバ（エディタで読めていない `import` の別名など）の `x.f(..)` を、
                    //   素の名前 `f` でレジストリから引かない（10-8）。引くとメインの同名クラス・関数を
                    //   見てしまう（エディタだけが偽のエラーを出した・`compare_wasm_frontend` で実測）。
                    None | Some(InferredType::Unresolved) => None,
                    _ => Some(attr.clone()),
                },
                _ => Some(attr.clone()),
            },
            _ => None,
        }
    }

    /// 値のメソッド `x.f(..)`（レシーバがモジュールでも型が分からない名前でもない）の `f` は関数の名前ではない。表示には使うが、
    /// 関数の表を引かない（pandas_import_plan.md の 6-1）。⚠ 以前は引いていたので、numpy を import すると pandas の
    /// `.mean()` が numpy の同じ名前の関数として検査された。Arrow の `fn upper` があると `"a".upper()` も同じ。
    pub(super) fn is_method_of_value(&self, func: &Expr) -> bool {
        match func {
            Expr::Attr { object, .. } if self.module_path_of_expr(object).is_none() => match object.as_ref() {
                Expr::Ident { name, .. } => !matches!(
                    self.lookup(name).map(|v| &v.ty),
                    None | Some(InferredType::Unresolved | InferredType::Namespace(..) | InferredType::PyNamespace(..))
                ),
                _ => true,
            },
            _ => false,
        }
    }
}
