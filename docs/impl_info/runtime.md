# 実行時の仕組み

## 属性

| 操作 | 入口（`src/interpreter/eval/attrs.rs`） |
|---|---|
| `obj.x` の読み | `get_attr_val`（CPython の `object.__getattribute__` と同じ順: データディスクリプタ → フィールド → 非データディスクリプタ → クラス側の値 → メソッド） |
| `obj.x = v` | `attr_assign_evaled`（データディスクリプタなら `__set__`） |
| `setattr` などの名前による書き込み | `set_attr_val` |

- ディスクリプタはこの 3 つの入口だけで扱う。型検査の側は `TypeChecker::class_descriptor`。
- アクセス制御は型検査が確かめる。実行時に `field_access` / `method_access` と照らすのは、名前を文字列で渡す `getattr` / `hasattr` /
  `setattr` だけ。
- **束縛メソッド**（`obj.m` を値として読む）は `FnValue::bound`（`BoundMethod { receiver, target }`・`target` は `Methods` / `Gen` /
  `Builtin`）。`Value` に種類を足さず、呼ぶと `exec_fn_evaled` の入口で `call_bound_method` へ回る。
- 組み込みの `property` は、名前を初めて引いたときに Rust で組み立てるクラス（`eval/py_property.rs`）。メソッドは Rust の関数（`NativeClosure::rust`）。
- 組み込みの値の特殊メソッド（`[1].__len__()`・protocol の照合）の表は `src/type_check/builtin_members.rs` の `members_of` 1 つ。

## 例外

- **送出**: `raise` が `RaisedError`（例外の値とフレームの列）を作る。文の実行は `ExecResult::Raise` で、式の評価は
  `Err(RAISE_SENTINEL)` と `Interpreter::current_exception` で伝える。最上位まで来たら `Interpreter::format_error_report` が
  トレースバックを作る。
- **`try`**: VM は `try` の本体の命令の範囲を例外の表（`Chunk::try_ranges`）に持ち、例外が起きたら landing pad へ跳ぶ。
  本体に命令を足さないので、例外が起きなければ費用は 0。アームの照合は `Op::ExcMatch`。
- **照合**: `ClassValue::is_a`。例外のクラスの名前が一致するか、`bases` に載っていれば当たる。組み込みの例外は祖先を `bases` に
  平らに並べて持つ（親で捕まえると子も捕まる）。`Error` を実装した利用者の例外は `Exception` の子として扱う。
- 組み込みの例外は `__init__` を持たず、作るときの位置引数を `instantiate_evaled` が `args` に入れる（CPython の `__new__` と同じ位置）。

## 組み込みの表の置き場所

| 表 | 場所 |
|---|---|
| 組み込みの名前（型検査） | `src/type_check/names.rs` の `RUNTIME_BUILTIN_NAMES` |
| 組み込みの名前（実行時） | `src/interpreter/eval/builtins.rs` の `BUILTIN_VALUE_NAMES`・`vm::compiler::VM_BUILTIN_NAMES`（テスト `checker_knows_every_runtime_builtin_name` が型検査の表と照らす） |
| 組み込みの例外の階層（名前と親） | `src/type_check/names.rs` の `BUILTIN_EXCEPTIONS`（実行時の登録・型検査が同じ表を読む） |
| 組み込みの protocol の宣言 | `src/built_in_stab/builtins.ars` |
| Python 互換の組み込みの本体 | `src/interpreter/eval/py_builtins.rs`（数は `numeric.rs`・並べ替えは `sorting.rs`・`open` は `open.rs`・クラスは `builtin_classes.rs`） |
| 書式指定の小言語 | `src/interpreter/ops/format_spec.rs` |
| 文字コード | `src/interpreter/ops/codecs.rs` |
| 表示できる文字の判定（`isprintable`・`repr`） | `src/interpreter/ops/unicode_printable.rs`（CPython 3.12.2 から生成） |
| 静的なエラーと警告の種類 | `src/type_check/errors.rs` の `TypeErrorKind` / `TypeWarningKind` |
| メタ関数の射影 | `src/interpreter/value/meta_projection.rs` の `Projection` |
