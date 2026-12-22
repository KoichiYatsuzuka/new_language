// type_check/errors/annotation.rs — 型の注釈と型ガードに書いた型: 注釈の抜け・無い型・書けない形。

use super::hl_q;
use crate::type_check::types::InferredType;

/// 型の注釈と型ガードに書いた型: 注釈の抜け・無い型・書けない形。[`super::TypeErrorKind::Annotation`] の中身。
#[derive(Debug, Clone)]
pub enum AnnotationError {
    /// 関数パラメータに型アノテーションがない。
    MissingParamTypeAnn {
        func_name: String,
        param_name: String,
    },
    /// 関数定義に戻り値型アノテーションがない。
    MissingReturnTypeAnn {
        func_name: String,
    },
    /// `Result[T, E]` の Ok 型と Err 型が同一または相互に is 判定が成立する。
    ResultSameTypes {
        ok_type: InferredType,
        err_type: InferredType,
    },
    /// 交差型の構成型間で同名のフィールドまたはメソッドが競合している（型・アクセス属性が不一致など）。
    IntersectionMemberConflict {
        member_name: String,
        type_a: String,
        type_b: String,
        reason: String,
    },
    /// 交差型の型ガード節で指定した型が、交差型の構成型制約を満たさない。
    IntersectionGuardTypeFails {
        guard_type: String,
        intersection_type: String,
        reason: String,
    },
    /// 型ガード（`is T` / `match ... is T`）の型名が存在しない。
    ///
    /// ⚠⚠ これを検査しないと**アームが永久に死ぬ**うえ、アームの中では対象がその
    /// 存在しないクラスへ絞り込まれるので**メンバーアクセスが全て無検査**になる（検体 X6）。
    UnknownGuardType { type_name: String },
    /// 型ガード（`is T`）で**判定できない型**（フェーズ10 10-10）。
    ///
    /// 実行時の `is` は値の外側の種類（とクラス名）しか見ないので、`x is list[int]` は「`list` か」しか
    /// 確かめられない。それなのにアームの中では `list[int]` へ絞り込まれる（要素が `str` でも通る）ので弾く。
    /// ⚠ テンプレートの具体化（`is Stack[int]`）は単相化した具体クラスそのものなので判定できる（こちらは通す）。
    GuardTypeNotTestable {
        /// 書かれた型（`list[int]` など）。
        type_name: String,
        /// 代わりに書ける外側の型（`list` など）。無ければ `None`。
        outer: Option<String>,
    },
    /// 総称の protocol の型引数の個数が宣言と違う（素の名前 `Holder` も・pandas_import_plan.md の 6-5）。
    ProtocolTypeArgCount {
        name: String,
        expected: usize,
        got: usize,
        ann: String,
        what: String,
    },
    /// **型引数を取らない型に `[...]` が付いている**（タスク 9.7）。
    ///
    /// ```arrow
    /// let x: str[int] = "s"       // ⛔ str はテンプレートではない
    /// ```
    ///
    /// ⚠⚠ **以前は `parse_type_expr` が `[...]` を読み飛ばして捨てていた**ので、
    /// `str[int]` が `str` になって黙って通っていた。9.7 でパーサが弾くようにしたが、
    /// パーサは import 先のテンプレートを知らないため
    /// `let b: Box[int]`（`Box` は別モジュール）まで**パースエラー**にしてしまった。
    /// ⇒ 判定をここへ移した。レジストリは import 本体も収集しているので正しく決まる。
    TypeTakesNoTypeArgs {
        /// 型引数を付けられた名前（`str` など）。
        name: String,
        /// それを含む注釈全体（`str[int]` など）。
        ann: String,
        /// どこの注釈か。
        what: String,
    },
    /// **注釈に書かれた型名が存在しない**（タスク 8.5）。
    ///
    /// ```arrow
    /// let xs: list[Foo] = []      // ⛔ Foo というクラスはどこにも無い
    /// ```
    ///
    /// ⚠⚠ 右辺と食い違ったときにしか露見しなかった。空リテラル（`list[Never]`）は
    /// 任意の `list[T]` へ上位互換なので、この形では**注釈が丸ごと嘘のまま通っていた**。
    ///
    /// ⚠ 起票時は「妥当性検査（タスク 3.4）が弾く」と書いていたが、**そのような検査は
    /// 無かった**。3.4 が作った `UnknownGuardType` は `is` / `except` / `match` の
    /// **ガード位置**専用で、注釈位置は対象外だった。
    UnknownTypeName {
        /// 見つからなかった名前。
        name: String,
        /// それを含む注釈全体（`list[Foo]` など）。
        ann: String,
        /// どこの注釈か。
        what: String,
    },
    /// **import していないモジュールの型名**（`let t: util.Tag`・2026-10-02）。
    ///
    /// ⚠ 型はプログラム全体の表に修飾名で載るので、以前は「import したモジュールが import した」
    ///   モジュールの型まで、このファイルが import していなくても書けた。
    /// ⚠ 注釈・型テスト（`is` / `mustbe` / `case` / `except`）で出す。値としての `util.Tag(1)` は
    ///   もともと `name 'util' is not defined`。
    UnimportedModuleType {
        /// 書いた型名（`util.Tag`）。
        name: String,
        /// その型のモジュール（`util`）。
        module: String,
        /// このファイルがそのモジュールを別の名前で import していれば、その名前（`t`）。
        alias: Option<String>,
    },
    /// **注釈位置に素の容器型**（`list` / `dict` / `set` / `fixed_list` /
    /// `list_like` / `tuple`）が書かれている（タスク 8.1・案 A）。
    ///
    /// ⚠⚠ 素の容器型は要素型が `Unresolved`（＝**万能受容体**）になるため、
    /// `append` の引数・`for` の要素・添字の結果の検査が**すべて消える**。
    /// 根本原因①の最後の入口で、**利用者が自分の意思で型検査を無効化できる唯一の綴り**
    /// だった。
    ///
    /// ⚠ **型テスト位置（`is` / `mustbe` / `case`）では出さない。** そこでの
    /// `x is list` は「list かどうか」を問う正しい用法。
    BareContainerAnnotation {
        /// 書かれていた綴り（`list` など）。
        ann: String,
        /// どこの注釈か（`variable 'xs'` / `parameter 'v' of function 'f'` など）。
        what: String,
    },
    /// `Ptr[T]` の要素に C の型でも構造体でもない型を書いた（`Ptr[int]` / `Ptr[str]`・ffi_value_exchange_plan.md 3-3）。
    /// ⚠ Arrow の `int` / `float` は C の幅を持たないので、指す先を読めない。
    PtrElemNotCType {
        /// 書かれていた要素の型。
        elem: InferredType,
        /// どこの注釈か。
        what: String,
    },
    /// `py_list` / `py_dict` / `py_set` の要素に Arrow の list / dict / set を書いた（`py_list[list[int]]`・pandas_import_plan.md の
    /// D-12・2-7）。中身は CPython のオブジェクトなので、Arrow のコレクションを置けない。`py_list[py_list[int]]` と書く。
    ArrowCollectionInPython {
        /// 書かれていた要素の型（`list[int]`）。
        elem: InferredType,
        /// どこの注釈か。
        what: String,
    },
}

impl AnnotationError {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::MissingParamTypeAnn { .. } => "MissingParamTypeAnn",
            Self::MissingReturnTypeAnn { .. } => "MissingReturnTypeAnn",
            Self::ResultSameTypes { .. } => "ResultSameTypes",
            Self::IntersectionMemberConflict { .. } => "IntersectionMemberConflict",
            Self::IntersectionGuardTypeFails { .. } => "IntersectionGuardTypeFails",
            Self::UnknownGuardType { .. } => "UnknownGuardType",
            Self::GuardTypeNotTestable { .. } => "GuardTypeNotTestable",
            Self::ProtocolTypeArgCount { .. } => "ProtocolTypeArgCount",
            Self::TypeTakesNoTypeArgs { .. } => "TypeTakesNoTypeArgs",
            Self::UnknownTypeName { .. } => "UnknownTypeName",
            Self::UnimportedModuleType { .. } => "UnimportedModuleType",
            Self::BareContainerAnnotation { .. } => "BareContainerAnnotation",
            Self::PtrElemNotCType { .. } => "PtrElemNotCType",
            Self::ArrowCollectionInPython { .. } => "ArrowCollectionInPython",
        }
    }

    /// 詳細メッセージ（ANSI の装飾つき）。
    pub(super) fn detail(&self) -> String {
        match self {
            Self::MissingParamTypeAnn { func_name, param_name } => format!(
                "parameter {} of function {} is missing a type annotation",
                hl_q(param_name), hl_q(func_name)
            ),
            Self::MissingReturnTypeAnn { func_name } => format!(
                "function {} is missing a return type annotation", hl_q(func_name)
            ),
            Self::ResultSameTypes { ok_type, err_type } => format!(
                "Result[{}, {}]: Ok type and Err type must be different",
                hl_q(ok_type), hl_q(err_type)
            ),
            Self::IntersectionMemberConflict { member_name, type_a, type_b, reason } => format!(
                "intersection member {} from {} and {} conflict: {}",
                hl_q(member_name), hl_q(type_a), hl_q(type_b), reason
            ),
            Self::IntersectionGuardTypeFails { guard_type, intersection_type, reason } => format!(
                "type {} used in type guard does not satisfy {}: {}",
                hl_q(guard_type), hl_q(intersection_type), reason
            ),
            Self::UnknownGuardType { type_name } => format!(
                "unknown type {} in type guard; the branch can never match",
                hl_q(type_name)
            ),
            Self::GuardTypeNotTestable { type_name, outer } => match outer {
                Some(o) => format!(
                    "type guard cannot test {} at runtime (element types are not checked); write `is {}`",
                    hl_q(type_name),
                    o
                ),
                None => format!("type guard cannot test {} at runtime", hl_q(type_name)),
            },
            Self::ProtocolTypeArgCount { name, expected, got: 0, ann, what } => format!(
                "{what} is annotated {} but protocol {} takes {expected} type argument(s); write {} (e.g. {})",
                hl_q(ann),
                hl_q(name),
                hl_q(&format!("{name}[...]")),
                hl_q(&format!("{name}[{}]", vec!["Any"; *expected].join(", ")))
            ),
            Self::ProtocolTypeArgCount { name, expected, got, ann, what } => format!(
                "{what} is annotated {} but protocol {} takes {expected} type argument(s), not {got}",
                hl_q(ann),
                hl_q(name)
            ),
            Self::TypeTakesNoTypeArgs { name, ann, what } => format!(
                "{what} is annotated {} but {} does not take type arguments",
                hl_q(ann), hl_q(name)
            ),
            Self::UnimportedModuleType { name, module, alias } => match alias {
                Some(a) => {
                    let member = name.strip_prefix(&format!("{module}.")).unwrap_or(name);
                    format!(
                        "type {} is not reachable here: module {} is imported as {}; write {}",
                        hl_q(name), hl_q(module), hl_q(a), hl_q(&format!("{a}.{member}"))
                    )
                }
                None => format!(
                    "type {} belongs to module {}, which is not imported here; import it to use its types",
                    hl_q(name), hl_q(module)
                ),
            },
            Self::UnknownTypeName { name, ann, what } => {
                // ⚠ 注釈がその名前そのものなら繰り返さない（`let x: Foo` のとき）。
                if name == ann {
                    format!("{what} is annotated {}, which is not a known type", hl_q(name))
                } else {
                    format!(
                        "{what} is annotated {} but {} is not a known type",
                        hl_q(ann), hl_q(name)
                    )
                }
            }
            Self::BareContainerAnnotation { ann, what } => {
                // ⚠ 容器の**形に合った例**を出す。`dict[int]` は書けないので
                //   一律に `{ann}[int]` とすると**通らない助言**になる。
                let example = match ann.as_str() {
                    "dict" => "dict[str, int]".to_string(),
                    "tuple" => "tuple[int, str]".to_string(),
                    // `Ptr` の要素は C の幅つきの型（3-3）
                    "Ptr" => "Ptr[int32]".to_string(),
                    other => format!("{other}[int]"),
                };
                format!(
                    "{what} is annotated {} without an element type; \
                     write the element type (e.g. {}) — a bare container makes every \
                     element check disappear",
                    hl_q(ann),
                    hl_q(&example),
                )
            }
            Self::PtrElemNotCType { elem, what } => format!(
                "{what}: {} cannot be the element of a Ptr; write a C type with its width                  (int8 … int64, uint8 … uint64, float32, float64), a struct, or void",
                hl_q(&elem.to_string()),
            ),
            Self::ArrowCollectionInPython { elem, what } => format!(
                "{what}: an Arrow {} cannot be an element of py_list / py_dict / py_set (their contents are Python objects); \
                 write the Python collection type instead (e.g. py_list[py_list[int]])",
                hl_q(&elem.to_string()),
            ),
        }
    }
}
