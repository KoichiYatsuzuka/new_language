// type_check/errors/call.rs — 呼び出し: 引数の数と型・オーバーロード・呼べない値。

use super::{hl_bt, hl_q};
use crate::type_check::types::InferredType;

/// trait の名前から使えない理由（[`CallError::TraitMethodThroughName`]）。
#[derive(Debug, Clone, Copy)]
pub enum NotThroughTrait {
    /// `static fn`
    Static,
    /// 本体が `...`
    Abstract,
    /// 型引数を持つ trait
    TypeParams,
}

/// 呼び出し: 引数の数と型・オーバーロード・呼べない値。[`super::TypeErrorKind::Call`] の中身。
#[derive(Debug, Clone)]
pub enum CallError {
    /// 関数呼び出しの引数数が宣言と一致しない（少なすぎる / 多すぎる）。
    CallArgCountMismatch {
        func_name: String,
        /// 最小必須引数数（デフォルト引数を除いた引数数）。
        expected_min: usize,
        /// 最大許容引数数（全引数数）。
        expected_max: usize,
        /// 実際に渡された引数数。
        got: usize,
        /// 関数が可変長（`let ...: T`）を持ち、値は `... = a, b` で渡す決まりか（文面で書き方を案内する・open_bugs.md の #36）。
        keyword_variadic: bool,
    },
    /// 関数呼び出しの特定位置の引数型が宣言の型と不一致。
    CallArgTypeMismatch {
        func_name: String,
        /// 0始まりの引数インデックス。
        param_index: usize,
        expected: InferredType,
        got: InferredType,
    },
    /// 関数に存在しないキーワード引数が渡された。
    UnknownKeywordArg {
        func_name: String,
        arg_name: String,
    },
    /// 1 つの仮引数に値を 2 回渡した（`f(1, x=2)`・`f(x=1, x=2)`・open_bugs.md #194）。
    ArgGivenTwice { func_name: String, param_name: String },
    /// 必須の仮引数に値が無い（個数は足りる `f(y=2)`・`fn f(let x: int, let y: int = 0)`・open_bugs.md #194）。
    MissingArg { func_name: String, param_name: String },
    /// オーバーロード関数でどのオーバーロードにも引数数が一致しない。
    NoMatchingOverload {
        func_name: String,
        /// 実際に渡された引数数。
        got: usize,
        /// 各オーバーロードが受け付ける引数数のリスト。
        available: Vec<usize>,
    },
    /// メソッドの `self` / `cls` パラメータの型注釈がクラス名と不一致。
    SelfTypeMismatch {
        method: String,
        param_name: String,
        expected_class: String,
        got_class: String,
    },
    /// 呼び出しの `*xs` / `**d` に展開できない型を渡した。
    ///
    /// ⚠ 実行時（`expand_spread_into`）と**同じ意味**の検査を静的に行う。
    SpreadArgNotIterable {
        /// 実際に渡された型。
        got: String,
        /// `**`（キーワード展開）なら `true`、`*`（位置展開）なら `false`。
        kw: bool,
    },
    /// 辞書リテラルの `**src` に辞書以外を渡した。
    ///
    /// ⚠ 実行時（`DictEntry::Spread` / `Op::DictMerge`）と**同じ意味**の検査を静的に行う。
    DictSpreadNotADict {
        /// 実際に渡された型。
        got: String,
    },
    /// `mut` パラメータに不変変数（`let`/`const`）を渡した。
    CallMutParamWithImmutableArg {
        func_name: String,
        param_name: String,
    },
    /// `static` / `class_method` のメソッドをインスタンス経由で呼び出した・値として読んだ（クラス名経由でのみ使える）。
    StaticMethodOnInstance {
        method_name: String,
        class_name: String,
        /// `class_method fn` か（`static fn` でなく）
        class_method: bool,
    },
    /// trait の名前からは使えないメソッドを、trait の名前から呼んだ・読んだ（open_bugs.md #94・利用者の決定 2026-12-26）。使えるのは
    /// `class_method` と、本体を持つふつうのメソッド（`T.m(obj, ..)`）。
    TraitMethodThroughName {
        trait_name: String,
        method_name: String,
        why: NotThroughTrait,
    },
    /// `__freeze__` メソッドを直接呼び出した（`freeze` キーワード経由でのみ使用可能）。
    DirectFreezeCall,
    /// プロトコルをインスタンス化しようとした（`MyProtocol()` はエラー）。
    ProtocolInstantiation {
        protocol_name: String,
    },
    /// `enum` を呼んだ（`Mode(1)`）。メンバーは名前で書く（open_bugs.md #43・2026-12-26 の利用者の決定。CPython の `Mode(1)` は
    /// 値からメンバーを引く）。値になった `enum` の呼び出しで静的に分からないものは、実行時の `TypeError`。
    EnumCalled {
        enum_name: String,
    },
    /// テンプレート（クラス／関数）を**型引数なしで**呼んだ。
    ///
    /// ⚠ Arrow に暗黙実体化は無い（`add_all(3, 4)` は通らない）。実行時は
    /// `TemplateError: template must be called with explicit type arguments` になるが、
    /// 静的エラーが先に出るとそちらに到達しないので、**同じことを静的に言う**。
    /// ⚠ これが無いと、シグネチャの型変数が具体型と突き合わされて
    /// `argument 0 of 'Box.__init__' expects 'T' but got 'int'` という
    /// **型変数を漏らした読めないメッセージ**になっていた（実測）。
    TemplateMissingTypeArgs {
        name: String,
    },
    /// メソッドに、その宣言に合わない型引数を書いた（`c.conv[int, str](1)`・open_bugs.md #36）。
    MethodTypeArgs {
        /// `C.conv`
        method: String,
        args: Vec<String>,
        /// 宣言した型引数の数（テンプレートでないメソッドは 0）
        params: usize,
        /// 数が合うときの、型引数の制約
        constraints: Vec<String>,
    },
    /// 今の Arrow から正しく呼べない C/C++ の関数を使った（ffi_value_exchange_plan.md 1-2）。
    ///
    /// C の文字列・ポインタを返す、`void*` / 関数ポインタ / 出力バッファ（`char*`）/ `wchar_t*` を受け取る、
    /// レイアウトの分からない構造体を受け渡す、など（`CFnSig::unsupported_reason`）。以前はこうした関数も
    /// 呼べてしまい、戻り値が黙って `None` になる・ハンドル番号をポインタとして渡して落ちる・書き込みが
    /// 失われる、といった形で壊れていた。型スタブの関数に付いたフラグ（`FFI_UNSUPPORTED_MARK`）から引く。
    FfiUnsupported {
        /// 何の関数か（`C function` / `C# method`）。
        what: String,
        function: String,
        reason: String,
    },
    /// Arrow のソースで `object()` を呼んだ（python_builtins_plan.md のタスク 6-10）。
    ///
    /// ⚠ `object()` は Arrow のコードからは呼べない（決定・Python のコードの `object()` は CPython が作る）。型としての
    ///   `object`（`x is object`・注釈）は使える。実行時もクラスの値を呼ぶとエラー（`instantiate_evaled`）。
    ObjectCallInArrow,
    /// オーバーロードのどれも**実引数の型**を受け付けない（タスク 5.7）。
    ///
    /// ⚠⚠ [`Self::NoMatchingOverload`] は**個数**だけを見る。個数が合う候補が
    /// 2 つ以上あると、以前はそこで検査を**丸ごと諦めて**いた（`count_matching.len() != 1`
    /// で `return`）。⇒ 個数さえ合えばどんな型でも通る穴になっていた（検体 `C12`）。
    NoOverloadForArgTypes {
        func_name: String,
        got: Vec<InferredType>,
    },
    /// 同じブロックの同名の `fn`（オーバーロードの組）で、ある実引数の配列が前の候補（`other_line` 行）とこの候補の両方に
    /// 合いうる（known_bugs.md #67・`TypeChecker::check_overload_groups`）。呼び出しは書いた順で先の候補を選ぶので、この候補は
    /// その実引数では選ばれない。仮引数の型・名前・`let` / `mut`・戻り値の型だけが違う組、既定値で個数が重なる組、型が部分型で
    /// 重なる組（`Sized` と `list[int]`・2026-11-27 の利用者の決定）、要素の型だけが違う容器（空の容器が両方に合い、実行時の照合は
    /// 外側しか見ない）は、どれもこのエラー。`other_line` が 0 なら、比べた相手はフィールドから合成した `__init__`。
    OverloadNotDistinguishable {
        func_name: String,
        other_line: usize,
    },
    /// 呼び出せない型の呼び出し（タスク 7.1・検体 `C13`）。
    ///
    /// ⚠ クラスは `__call__` を定義できるので素通しする。
    NotCallable { ty: InferredType },
    /// `len()` の引数が大きさを持たない型（タスク 7.4）。
    ///
    /// ⚠ 「大きさを持つ型」は `InferredType` に無いので、専用の文言にする
    /// （`expects 'str'` のような**嘘の期待型**を出さないため）。
    NotSized { ty: InferredType },
}

impl CallError {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::CallArgCountMismatch { .. } => "CallArgCountMismatch",
            Self::CallArgTypeMismatch { .. } => "CallArgTypeMismatch",
            Self::UnknownKeywordArg { .. } => "UnknownKeywordArg",
            Self::ArgGivenTwice { .. } => "ArgGivenTwice",
            Self::MissingArg { .. } => "MissingArg",
            Self::NoMatchingOverload { .. } => "NoMatchingOverload",
            Self::SelfTypeMismatch { .. } => "SelfTypeMismatch",
            Self::SpreadArgNotIterable { .. } => "SpreadArgNotIterable",
            Self::DictSpreadNotADict { .. } => "DictSpreadNotADict",
            Self::CallMutParamWithImmutableArg { .. } => "CallMutParamWithImmutableArg",
            Self::StaticMethodOnInstance { .. } => "StaticMethodOnInstance",
            Self::TraitMethodThroughName { .. } => "TraitMethodThroughName",
            Self::DirectFreezeCall => "DirectFreezeCall",
            Self::ProtocolInstantiation { .. } => "ProtocolInstantiation",
            Self::EnumCalled { .. } => "EnumCalled",
            Self::TemplateMissingTypeArgs { .. } => "TemplateMissingTypeArgs",
            Self::MethodTypeArgs { .. } => "MethodTypeArgs",
            Self::FfiUnsupported { .. } => "FfiUnsupported",
            Self::ObjectCallInArrow => "ObjectCallInArrow",
            Self::NoOverloadForArgTypes { .. } => "NoOverloadForArgTypes",
            Self::OverloadNotDistinguishable { .. } => "OverloadNotDistinguishable",
            Self::NotCallable { .. } => "NotCallable",
            Self::NotSized { .. } => "NotSized",
        }
    }

    /// 詳細メッセージ（ANSI の装飾つき）。
    pub(super) fn detail(&self) -> String {
        match self {
            Self::CallArgCountMismatch { func_name, expected_min, expected_max, got, keyword_variadic } => {
                let base = if expected_min == expected_max {
                    format!("{} takes {expected_min} argument(s) but {got} were given", hl_q(func_name))
                } else {
                    format!("{} takes {expected_min} to {expected_max} argument(s) but {got} were given", hl_q(func_name))
                };
                if *keyword_variadic {
                    format!("{base}; pass the variadic values as {}", hl_bt("... = a, b"))
                } else {
                    base
                }
            }
            Self::CallArgTypeMismatch { func_name, param_index, expected, got } => {
                // ⚠ `param_index == usize::MAX` は**可変長引数**を表す番兵（`check_call_args`）。
                //    そのまま出すと `argument 18446744073709551615 of ...` になる
                //    （タスク 5.2c で可変長の検査が効くようになって初めて表に出た）。
                let which = if *param_index == usize::MAX {
                    "the variadic argument".to_string()
                } else {
                    format!("argument {param_index}")
                };
                // `str` を `bytes` の引数（C の `const char*` など）へ渡したら、文字コードを書かせる（D-13・4-3）。
                // 黙って UTF-8 にすると、Shift-JIS などのライブラリで文字化けが黙って起きるため。
                let mentions_bytes = |t: &InferredType| match t {
                    InferredType::Bytes => true,
                    InferredType::Union(ts) => ts.contains(&InferredType::Bytes),
                    _ => false,
                };
                let hint = if *got == InferredType::Str && mentions_bytes(expected) {
                    "; encode the str with the encoding the library expects (e.g. s.encode(\"utf-8\") or s.encode(\"cp932\"))"
                } else {
                    ""
                };
                format!(
                    "{which} of {} expects {} but got {}{hint}",
                    hl_q(func_name), hl_q(expected), hl_q(got)
                )
            }
            Self::UnknownKeywordArg { func_name, arg_name } => format!(
                "{} has no parameter named {}", hl_q(func_name), hl_q(arg_name)
            ),
            Self::ArgGivenTwice { func_name, param_name } => {
                format!("the parameter {} of {} is given twice", hl_q(param_name), hl_q(func_name))
            }
            Self::MissingArg { func_name, param_name } => {
                format!("missing the argument {} of {}", hl_q(param_name), hl_q(func_name))
            }
            Self::NoMatchingOverload { func_name, got, available } => {
                let avail = available.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ");
                format!("no overload of {} takes {got} argument(s) (overloads take: {avail})", hl_q(func_name))
            }
            Self::SelfTypeMismatch { method, param_name, expected_class, got_class } => format!(
                "parameter {} of {} expects {} = {} but got {}",
                hl_q(param_name), hl_q(method), hl_q("Self"), hl_q(expected_class), hl_q(got_class)
            ),
            Self::SpreadArgNotIterable { got, kw } => {
                if *kw {
                    format!(
                        "`**` in a call expects a {}, not {}",
                        hl_bt("dict"),
                        hl_q(got)
                    )
                } else {
                    // ⚠ 呼び出し引数と列リテラル（`[*a]` / `(*a,)` / `{*a}`）で共有する
                    //   文言なので、どちらでも通じる言い方にする。
                    format!("`*` expects an iterable, not {}", hl_q(got))
                }
            }
            Self::DictSpreadNotADict { got } => format!(
                "`**` in a dict literal expects a {}, not {}",
                hl_bt("dict"),
                hl_q(got)
            ),
            Self::CallMutParamWithImmutableArg { func_name, param_name } => format!(
                "parameter {} of {} expects a mutable argument, but got an immutable value",
                hl_q(param_name), hl_q(func_name)
            ),
            Self::StaticMethodOnInstance { method_name, class_name, class_method } => format!(
                "{} method {} must be called on {}, not an instance",
                if *class_method { "class" } else { "static" },
                hl_q(method_name), hl_bt(class_name)
            ),
            Self::TraitMethodThroughName { trait_name, method_name, why } => format!(
                "method {} cannot be used through the name of trait {}: {}; use a class that implements {}",
                hl_q(method_name),
                hl_q(trait_name),
                match why {
                    NotThroughTrait::Static => "it is a static method",
                    NotThroughTrait::Abstract => "it has no body",
                    NotThroughTrait::TypeParams => "the trait has type parameters",
                },
                hl_q(trait_name)
            ),
            Self::DirectFreezeCall => format!(
                "{} cannot be called directly; use the {} keyword instead",
                hl_bt("__freeze__"), hl_bt("freeze")
            ),
            Self::ProtocolInstantiation { protocol_name } => format!(
                "cannot instantiate protocol {}; protocols are for type-checking only",
                hl_q(protocol_name)
            ),
            Self::EnumCalled { enum_name } => format!(
                "enum {} cannot be called; name a member instead (e.g. {})",
                hl_q(enum_name),
                hl_q(&format!("{enum_name}.Member"))
            ),
            Self::TemplateMissingTypeArgs { name } => format!(
                "template {} must be called with explicit type arguments (e.g. {})",
                hl_q(name),
                hl_q(&format!("{name}[T](...)"))
            ),
            Self::MethodTypeArgs { method, params: 0, .. } => format!("{} takes no type arguments", hl_q(method)),
            Self::MethodTypeArgs { method, args, params, .. } if args.len() != *params => {
                format!("{} takes {params} type argument(s), got {} ({})", hl_q(method), args.len(), args.join(", "))
            }
            Self::MethodTypeArgs { method, args, constraints, .. } if constraints.is_empty() => format!(
                "the type argument(s) {} cannot be passed to {}, because its module has another type of the same name; rename one of them",
                hl_q(&args.join(", ")),
                hl_q(method)
            ),
            Self::MethodTypeArgs { method, args, constraints, .. } => format!(
                "the type argument(s) {} do not satisfy the constraints of {} ({})",
                hl_q(&args.join(", ")),
                hl_q(method),
                constraints.join(", ")
            ),
            Self::FfiUnsupported { what, function, reason } => format!(
                "{what} {} cannot be used from Arrow yet: {reason}",
                hl_q(function)
            ),
            Self::ObjectCallInArrow => format!(
                "{} cannot be called from Arrow code — it is available only in Python modules ({}); {} can still be used as a type ({})",
                hl_q("object()"), hl_q("import[py]"), hl_q("object"), hl_q("x is object")
            ),
            Self::NoOverloadForArgTypes { func_name, got } => {
                let list = got.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ");
                format!(
                    "no overload of {} accepts argument types ({})",
                    hl_q(func_name), hl_q(&list)
                )
            }
            Self::OverloadNotDistinguishable { func_name, other_line } => {
                let other = if *other_line == 0 {
                    format!("the {} generated from the fields", hl_q("__init__"))
                } else {
                    format!("the one at line {other_line}")
                };
                format!(
                    "this overload of {} cannot be told apart from {other}: some arguments match both (overloads must differ in \
                     the number of arguments or in argument types that no value has in common; {} / {} and the return type do \
                     not count)",
                    hl_q(func_name), hl_bt("let"), hl_bt("mut")
                )
            }
            Self::NotCallable { ty } => {
                format!("{} is not callable", hl_q(&ty.to_string()))
            }
            Self::NotSized { ty } => format!(
                "object of type {} has no {}",
                hl_q(&ty.to_string()), hl_bt("len()")
            ),
        }
    }
}
