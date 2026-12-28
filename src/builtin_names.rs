// builtin_names.rs — 組み込みの名前の表（例外・protocol・型の名前）。
//
// パーサ（Python の型スタブの読み取り）・型検査・評価器のどれもが引く。どの層にも依存しないここに置き、パーサが型検査器を
// 参照しなくて済むようにする（structure_plan.md 2-2）。
//
// ⚠ protocol と型の名前の正本は、宣言（`built_in_stab/builtins.ars`）と型の表（`InferredType::from_ann`）。ここはその写しで、
//   一致は下のテストが確かめる。宣言に足したらここにも足すこと。

/// 組み込みの例外・警告クラスと、その親（CPython 3.12 の階層・python_builtins_plan.md のタスク 4-1）。
///
/// **唯一の表**。実行時のクラスの登録（`built_in_types.rs` の `register_builtin_globals`）・
/// 内部のエラーの文字列を例外へ変える照合（`exceptions.rs` の `make_internal_raised_error`）・
/// 型検査のレジストリ
/// （`registry/builder.rs`）と大域の束縛（`TypeChecker::new`）が、みなここを読む
/// （以前は 3 つの表を手で揃えていた）。
///
/// - 親が `""` なのは根（`BaseException`）だけ。
/// - `AccessError` は Arrow 独自（アクセス制御の違反）。`BOFError` も Arrow 独自（ファイルを逆向きに読んで先頭に着いた）。
///   `FfiTypeError` / `ForeignError` も Arrow 独自（外部言語との境界・ffi_value_exchange_plan.md 7-4）。
/// - `IOError` / `EnvironmentError` / `WindowsError` は CPython では `OSError` **そのもの**（別名）。
///   ここでは `OSError` の子として載せ、互いに捕まえ合うのは `type_check::names::builtin_exception_bases` で作る。
///   ⚠ クラスは別のまま（`raise IOError("x")` の表示は `IOError: x`。CPython は `OSError: x`）。
/// - ⚠ 意味が要るもの（`SystemExit` / `KeyboardInterrupt` / `ImportError` / `UnicodeDecodeError` /
///   `ExceptionGroup` …）は載せていない（python_builtins_plan.md の 4.3）。
pub(crate) const BUILTIN_EXCEPTIONS: &[(&str, &str)] = &[
    ("BaseException", ""),
    ("GeneratorExit", "BaseException"),
    ("Exception", "BaseException"),
    ("ArithmeticError", "Exception"),
    ("FloatingPointError", "ArithmeticError"),
    ("OverflowError", "ArithmeticError"),
    ("ZeroDivisionError", "ArithmeticError"),
    ("AssertionError", "Exception"),
    ("AttributeError", "Exception"),
    ("BufferError", "Exception"),
    // Arrow のファイルの `read()` / `read_line()` / `read_letter()` が終わりで出す（`EOFError: EOF`・タスク 4-5）。
    // ⚠ 以前は表に無かったので、`except EOFError` は静的なエラー、`except Exception` も素の `except:` も捕まえなかった。
    ("EOFError", "Exception"),
    ("LookupError", "Exception"),
    ("IndexError", "LookupError"),
    ("KeyError", "LookupError"),
    ("NameError", "Exception"),
    ("UnboundLocalError", "NameError"),
    ("OSError", "Exception"),
    ("IOError", "OSError"),
    ("EnvironmentError", "OSError"),
    ("WindowsError", "OSError"),
    ("BlockingIOError", "OSError"),
    ("ChildProcessError", "OSError"),
    ("ConnectionError", "OSError"),
    ("BrokenPipeError", "ConnectionError"),
    ("ConnectionAbortedError", "ConnectionError"),
    ("ConnectionRefusedError", "ConnectionError"),
    ("ConnectionResetError", "ConnectionError"),
    ("FileExistsError", "OSError"),
    ("FileNotFoundError", "OSError"),
    ("InterruptedError", "OSError"),
    ("IsADirectoryError", "OSError"),
    ("NotADirectoryError", "OSError"),
    ("PermissionError", "OSError"),
    ("ProcessLookupError", "OSError"),
    ("TimeoutError", "OSError"),
    ("ReferenceError", "Exception"),
    ("RuntimeError", "Exception"),
    ("NotImplementedError", "RuntimeError"),
    ("RecursionError", "RuntimeError"),
    ("StopIteration", "Exception"),
    // Arrow 独自: 尽きたイテレータの `next()`（`EndOfIteration: generator is exhausted`・`for` が内部で受けるフラグ）。
    // `StopIteration` の子なので `except StopIteration`（Python の書き方）でも `except EndOfIteration` でも捕まる
    // （python_builtins_plan.md のタスク 3-5。以前は表に無い名前で、どの `except` も素通りしてプログラムが止まった）。
    ("EndOfIteration", "StopIteration"),
    ("SyntaxError", "Exception"),
    ("IndentationError", "SyntaxError"),
    ("TabError", "IndentationError"),
    ("SystemError", "Exception"),
    ("TypeError", "Exception"),
    ("ValueError", "Exception"),
    ("UnicodeError", "ValueError"),
    ("UnicodeTranslateError", "UnicodeError"),
    // bytes の符号化・復号の失敗（`ops::codecs`・タスク 3-1）。⚠ CPython の 5 引数の構築子と `encoding` / `start` /
    //   `end` / `reason` の属性は無い（内部で起きたものは文言だけを持つ・4-2 の既知の差と同じ）。
    ("UnicodeDecodeError", "UnicodeError"),
    ("UnicodeEncodeError", "UnicodeError"),
    ("AccessError", "Exception"),
    // 外部言語との境界（ffi_value_exchange_plan.md 7-4・Arrow 独自）: 宣言と食い違う値（`TypeError` の派生なので
    // `except TypeError` でも捕まる）と、相手の言語で投げられた例外。
    ("FfiTypeError", "TypeError"),
    ("ForeignError", "Exception"),
    // Arrow 独自: `AsyncManager(raise_immediately=True)` の `wait_for_finish()` が、タスクの最初のエラーの文言を入れて送出する
    // （open_bugs.md #41）。以前は文字列そのものを送出していたので、`except Exception` で捕まらなかった。
    ("AsyncError", "Exception"),
    // Arrow 独自: ファイルを逆向きに読んで（`read(backward=True)` など）先頭に着いたとき（`BOFError: BOF`・タスク 4-5）。
    // `EOFError` の向きを逆にしたものだが、子にはしない（`except EOFError` が逆向きの終わりまで捕まえると読み違える）。
    ("BOFError", "Exception"),
    ("Warning", "Exception"),
    ("BytesWarning", "Warning"),
    ("DeprecationWarning", "Warning"),
    ("EncodingWarning", "Warning"),
    ("FutureWarning", "Warning"),
    ("ImportWarning", "Warning"),
    ("PendingDeprecationWarning", "Warning"),
    ("ResourceWarning", "Warning"),
    ("RuntimeWarning", "Warning"),
    ("SyntaxWarning", "Warning"),
    ("UnicodeWarning", "Warning"),
    ("UserWarning", "Warning"),
];

/// 組み込みの例外クラスの名前か。
pub(crate) fn is_builtin_exception(name: &str) -> bool {
    BUILTIN_EXCEPTIONS.iter().any(|(n, _)| *n == name)
}

/// 組み込みの protocol（pandas_import_plan.md の 6-7）の名前と、型引数の個数。`builtins.ars` の宣言の順。
pub(crate) const BUILTIN_PROTOCOLS: &[(&str, usize)] = &[
    ("Iterable", 1),
    ("Iterator", 1),
    ("Reversible", 1),
    ("Sized", 0),
    ("Container", 1),
    ("Collection", 1),
    ("Sequence", 1),
    ("Mapping", 2),
    ("Hashable", 0),
    ("SupportsIndex", 0),
    ("SupportsInt", 0),
    ("SupportsFloat", 0),
    ("SupportsComplex", 0),
    ("SupportsBytes", 0),
    ("SupportsAbs", 1),
    ("SupportsRound", 1),
];

/// 組み込みの protocol（`Iterable` / `Sized` …）の名前か。組み込みの型名と同じく実行時の大域を占める
/// （`type_check::names::is_runtime_global_name`）。
pub(crate) fn is_builtin_protocol(name: &str) -> bool {
    protocol_arity(name).is_some()
}

/// 組み込みの protocol の型引数の個数（`Sequence` は 1・`Mapping` は 2・`Sized` は 0）。組み込みの protocol でなければ `None`。
/// Python の型スタブの `Sequence`（型引数なし）を `Sequence[Any]` と読むのに使う（pandas_import_plan.md の 6-8）。
pub(crate) fn protocol_arity(name: &str) -> Option<usize> {
    BUILTIN_PROTOCOLS.iter().find(|(n, _)| *n == name).map(|(_, arity)| *arity)
}

/// 小文字で始まる組み込みの型の名前（C ABI の型は `ast::c_abi_base_type`）。
const LOWERCASE_TYPE_NAMES: &[&str] = &[
    "int", "uint", "float", "complex", "str", "bytes", "bool", "list", "fixed_list", "list_like", "dict", "set",
    "frozenset", "py_list", "py_set", "py_dict", "tuple", "type", "object", "function", "meta_instance", "meta_function",
    "meta_class", "meta_member", "meta_new_type", "meta_param", "meta_condition", "meta_template_param", "meta_value_param",
    "meta_location",
];

/// 型の注釈 `ann` が関数の型（`function`・`function[..]->R`・`function{..}->R`・`function->R`）なら、`function` の後ろ。
/// 型検査・実行時の型の照合・生成コードの全部が、関数の型かをこれで見分ける。
///
/// 例: `fn_type_rest("function[int]->str")` は `Some("[int]->str")`、`fn_type_rest("functional")` は `None`
/// ⚠ 以前は `function` で始まる名前を全部、関数の型と読んだ（クラス `functional` を注釈に書くと静的なエラー・open_bugs.md の #25・
///   2026-12-23）。実行時の側は `function{..}` を知らず、クラスの名前として探した。
pub(crate) fn fn_type_rest(ann: &str) -> Option<&str> {
    let rest = ann.strip_prefix("function")?;
    (rest.is_empty() || rest.starts_with(['[', '{']) || rest.starts_with("->")).then_some(rest)
}

/// 小文字で始まる名前 `name` が、組み込みの型の名前か（`int` / `py_list` / `int32` …）。
/// ⚠ 大文字で始まる名前（`Any` / `Self` …）は見ない。型検査器の `builtins::is_conversion` は両方を見る。
pub(crate) fn is_lowercase_type_name(name: &str) -> bool {
    LOWERCASE_TYPE_NAMES.contains(&name) || crate::ast::c_abi_base_type(name).is_some()
}

/// 組み込みの型の名前 `t`（`is` / `isinstance` に書いた名前）が、型の書き方 `base`（`new_type Ids: list[int]` の `list[int]`）の値を受けるか。
/// 実行時の表 `primitive_ann_matches` と同じく、容器は外側だけ見て、`int` と `uint` は互いに受ける。
///
/// 例: `("list", "list[int]")`・`("int", "int32")`・`("function", "function[int]->str")` は真、`("int", "float")`・`("list", "Option[list[int]]")` は偽
pub(crate) fn builtin_type_covers(t: &str, base: &str) -> bool {
    fn outer(s: &str) -> &str {
        let s = s.trim();
        let s = crate::ast::c_abi_base_type(s).unwrap_or(s);
        match fn_type_rest(s) {
            Some(_) => "function",
            None => s[..s.find('[').unwrap_or(s.len())].trim_end(),
        }
    }
    let (t, base) = (outer(t), outer(base));
    t == base || matches!((t, base), ("int", "uint") | ("uint", "int") | ("list_like", "list" | "fixed_list"))
}

#[cfg(test)]
#[path = "builtin_names/tests.rs"]
mod tests;

/// 組み込みの `new_type`（`Path` / `Index` / `Size` / `pointer`）と、元の型。親の型の値への変換の対象外（組み込み関数は包まずに
/// 返すことがある・object_memory_plan.md D-17）。
///
/// ⚠ 実行時の登録（`interpreter/built_in_types.rs`）と揃えること。`pointer` は実行時に「`new_type pointer: uint` 相当のラッパークラス」
///   として登録されているのに、ここに無かったので `let p: pointer = id(x)` や `p is pointer` が「知らない型」になっていた。
pub(crate) const BUILTIN_NEW_TYPES: [(&str, &str); 4] = [("Path", "str"), ("Index", "int"), ("Size", "int"), ("pointer", "uint")];

/// 具体化した組み込み関数の名前（open_bugs.md の #201）。結果の型が `float` / `complex` と分かる `sum` の呼び出しを、型検査の後でこの名前にする
/// （`crate::builtin_instances`）。足すものが無くても `0.0` / `0j`。`[` は利用者の名前に使えない。
pub(crate) const FLOAT_SUM: &str = "sum[float]";
pub(crate) const COMPLEX_SUM: &str = "sum[complex]";

/// 具体化した組み込み関数の名前なら、元の名前（`sum[float]` → `sum`）。
pub(crate) fn builtin_instance_base(name: &str) -> Option<&'static str> {
    matches!(name, FLOAT_SUM | COMPLEX_SUM).then_some("sum")
}

/// `name` は組み込みの `new_type` か（型レジストリでの別の綴り `__builtins__.Path` も・`module_path::builtin_name`）。
pub(crate) fn is_builtin_new_type(name: &str) -> bool {
    let name = crate::module_path::builtin_name(name).unwrap_or(name);
    BUILTIN_NEW_TYPES.iter().any(|(n, _)| *n == name)
}
