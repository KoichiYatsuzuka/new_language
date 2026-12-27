// tests/mod.rs — インタープリタ単体テストのモジュール束ね。
// 共通テストヘルパー(run/eval_expr/run_get/run_exc/assert_* 等)を定義し、機能別サブモジュールを宣言する。

use super::*;
use crate::ast::Stmt;
use crate::lexer::Lexer;
use crate::parser::Parser;

/// テストソースを**本番と同じ配線**でパースし、実行可能なインタプリタを作る（#36）。
///
/// `run_program`（lib.rs）と同じ 4 点を揃える。1 つでも欠けると、正しいコードでも
/// `VmForceError` になる（`--vm=on` は「解決情報が揃っている」前提の経路）:
///
/// 1. `resolve_program` … ローカル slot・グローバル参照の解決（Phase R）
/// 2. `check_program` … AST 型解決層の注釈（#16）。`mustbe`/`=>` の検査指示はこれが無いと
///    出ないので、**注釈を渡さないと `Expr::MustBe`/`Cast` を含む文が丸ごと bail する**
/// 3. `set_toplevel_globals` … 最上位 Chunk が「この名前は `scopes[0]`」と判断する集合
///
/// ⚠ #33 で `--vm` とツリーウォークは削除された（実行経路は VM 一本）ので、
/// モードの設定は不要になった。**解決情報の供給だけが本番との差**になる。
///
/// ⚠ **型エラーは無視する**。テストには静的検査が弾く形を意図的に実行するものがあり、
/// ここで弾くと検査対象が変わってしまう。欲しいのは注釈だけ。
///
/// ⚠ テストが**本番と同じ経路**（バイトコード VM）を検査することがこの関数の目的。
/// 以前は既定の `Off`＝ツリーウォークで走っており、**本番と違う実装をテストしていた**（#36）。
fn prepare(src: &str) -> Result<(Vec<Stmt>, Interpreter), String> {
    prepare_at(src, None)
}

/// [`prepare`] の、構文解析の起点（エントリのディレクトリ）を指定する版。
/// import 先を探す起点になる（`import[py] m` の `m.py` を構文解析の時点で見つけるため）。
fn prepare_at(src: &str, dir: Option<std::path::PathBuf>) -> Result<(Vec<Stmt>, Interpreter), String> {
    let tokens = Lexer::new(src, "").tokenize();
    let mut parser = Parser::new(tokens, dir);
    let stmts = parser.parse_program()?;
    // ⚠ 展開も本番と同じく先に済ませる（D36・タスク 2-16）。テンプレートの具体化は展開時に作り、
    //   実行時には作らないので、これが無いとテンプレートを使うテストが全部落ちる。
    let mut stmts =
        crate::meta_expand::expand_program(stmts, parser.node_counter(), parser.known_traits())?;
    // ⚠ 配線は 1 箇所（#88）。⚠ この入口は**型エラーを無視する**（下の doc の理由）。
    let (_errors, _warnings, annotations) =
        super::resolver::resolve_and_annotate(&mut stmts);
    let mut interp = Interpreter::new();
    interp.wire_resolution(
        annotations,
        super::resolver::toplevel_declared_globals(&stmts),
        crate::interpreter::GlobalsMode::Replace,
    );
    Ok((stmts, interp))
}

/// 静的型検査だけを走らせてエラー一覧を返す（#36）。
///
/// ⚠ **ブロックスコープの再宣言のように「本番では静的検査が捕まえる」規則**は、
/// `run` では検査できない（`prepare` は注釈を得るために型エラーを無視するし、
/// VM の最上位 Chunk は内側 `let` を slot 宣言に落とすので実行時の重複検査を通らない）。
/// そういう規則はこちらで固定する。
fn static_errors(src: &str) -> Vec<crate::type_check::StaticTypeError> {
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse");
    crate::type_check::TypeChecker::check(&stmts)
}

/// テストソースを字句解析・構文解析・実行する。エラーがあれば `Err` を返す。
fn run(src: &str) -> Result<(), String> {
    let (stmts, mut interp) = prepare(src)?;
    for stmt in &stmts {
        let _ = interp.exec(stmt)?;
    }
    Ok(())
}

/// 単一の式文を評価して `Value` を返すテストヘルパー。
///
/// ⚠ **ここはバイトコード経路を通らない**（#36）。`interp.eval()` を直接呼ぶ
/// （VM も一部の式評価をこの関数へ委譲する）ので、VM の配線（`resolve_program` 等）は不要。
/// ⚠ 裏を返すと**このヘルパーを使うテストは VM を検査していない**。
fn eval_expr(src: &str) -> Value {
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().unwrap();
    let mut interp = Interpreter::new();
    interp
        .eval(match &stmts[0] {
            Stmt::Expr(e, ..) => e,
            _ => panic!("not an expr"),
        })
        .unwrap()
}

/// テストソースを**本番と同じ配線**で実行し、実行後のインタプリタを返す（#36）。
/// 複数の変数を読む／エラー後の状態を見るテスト用（`run_get` は 1 変数だけ）。
pub(crate) fn run_interp(src: &str) -> Interpreter {
    let (stmts, mut interp) = prepare(src).unwrap();
    for stmt in &stmts {
        interp.exec(stmt).unwrap();
    }
    interp
}

/// テストソースを**本番と同じ配線**で実行し、最初に返った内部エラー文字列を返す（#36）。
/// エラーが出なければ空文字列。
fn run_err_msg(src: &str) -> String {
    let (stmts, mut interp) = prepare(src).unwrap();
    for stmt in &stmts {
        if let Err(e) = interp.exec(stmt) {
            return e;
        }
    }
    String::new()
}

/// テストソースを実行して変数 `var` の値を返すテストヘルパー。
fn run_get(src: &str, var: &str) -> Value {
    let (stmts, mut interp) = prepare(src).unwrap();
    for stmt in &stmts {
        let _ = interp.exec(stmt).unwrap();
    }
    interp.get_val(var).unwrap()
}

/// Python（`import[py]`）のテスト用: examples/ ディレクトリを Python 検索パスに追加して実行する
/// ⚠ `native` 限定（評価コアビルドでは `py_interop` がスタブなので成立しない・#6）。
///
/// ⚠ 構文解析も `examples/interop/test_modules` を起点にする。未解決の import はエラーなので
///   （`editor_import_resolution_plan.md` 1-2）、型の出所（`py_calculator.py`）は構文解析の時点で
///   見つからなければならない。以前は構文解析が見つけられず、黙って型なしで通っていた。
#[cfg(feature = "native")]
pub(crate) fn run_py_get(src: &str, var: &str) -> Value {
    let (stmts, mut interp) =
        prepare_at(src, Some(std::path::PathBuf::from("examples/interop/test_modules"))).unwrap();
    interp.add_python_search_dir(std::path::PathBuf::from("examples"));
    interp.add_python_search_dir(std::path::PathBuf::from("examples/interop/test_modules"));
    for stmt in &stmts {
        let _ = interp.exec(stmt).unwrap();
    }
    interp.get_val(var).unwrap()
}

/// テストソースを実行し、最初の `raise` で発生した例外を返すテストヘルパー。例外がなければ `Ok(None)`。
fn run_exc(src: &str) -> Result<Option<RaisedError>, String> {
    let (stmts, mut interp) = prepare(src)?;
    for stmt in &stmts {
        match interp.exec(stmt) {
            Ok(ExecResult::Raise(raised)) => return Ok(Some(raised)),
            Ok(_) => {}
            Err(e) if e == RAISE_SENTINEL => return Ok(interp.take_current_exception()),
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// arithmetic のテスト。

/// `val` が `Str(expected)` であることを表明するテストヘルパー。
fn assert_str(val: Value, expected: &str) {
    if let Value::Str(s) = val {
        assert_eq!(&*s, expected);
    } else {
        panic!("expected Str({:?}), got {:?}", expected, val);
    }
}

/// `val` が `Int(expected)` であることを表明するテストヘルパー。
fn assert_int(val: Value, expected: i64) {
    if let Value::Int(n) = val {
        assert_eq!(n, expected);
    } else {
        panic!("expected Int({}), got {:?}", expected, val);
    }
}

/// `val` が `List([Int(...)])` であることを表明するテストヘルパー。各要素の整数値を検証する。
fn assert_int_list(val: Value, expected: &[i64]) {
    if let Value::List(rc) = val {
        let list = rc.borrow().to_vec();
        assert_eq!(list.len(), expected.len(), "list length mismatch");
        for (i, (v, e)) in list.iter().zip(expected.iter()).enumerate() {
            if let Value::Int(n) = v {
                assert_eq!(n, e, "list[{}] mismatch", i);
            } else {
                panic!("list[{}]: expected Int({}), got {:?}", i, e, v);
            }
        }
    } else {
        panic!("expected List, got {:?}", val);
    }
}

mod basics;
mod control_flow;
mod functions;
mod classes;
mod instances;
mod exceptions;
mod iterator;
mod collections;
mod callables;
mod indexing;
// ⚠ `import[py]` を実際に動かすので `native` 限定（評価コア切り出し #6）。
//   評価コアビルドでは `py_interop` がスタブなので必ず失敗する。
#[cfg(feature = "native")]
mod pyobject;
mod expressions;
mod enum_defaults;
mod file_io;
mod primitives;
mod set_type;
mod async_tests;
mod events_external;
mod unpacking;
mod mustbe;
mod hashing;
mod ptr;
mod alias;
mod modules;

/// A 軸（呼び先の同定）の跨ファイル不変条件を固定するテスト（#22-d）。
///
/// 組み込み呼び出しの判断は **VM コンパイラ（`is_vm_builtin`）と
/// インタプリタ（`eval_builtin_evaled`）の 2 箇所**に分かれている。
/// 集合がずれると `CallBuiltin` を発行したのに実行側が `None` を返し、
/// **`NameError` で落ちる**（しかも VM 経路だけ＝off/auto 不一致になる）。
///
/// この系列では「同じ判断が 2 箇所にある」ことが繰り返し実バグを生んだ
/// （#22-a `JsProcFn` / #22-b `AsyncManager` / #22-c cs ブリッジ）。
/// 畳めない重複はテストで固定する。
mod a_axis_invariants {
    use crate::interpreter::Interpreter;

    /// 大域を作り直しても（メインと各モジュールの大域）、組み込みのクラスは同じクラスの型記述子（known_bugs.md #30）。
    /// ⚠ 型の照合はクラスを型記述子（`ClassValue::desc`）で比べるので、ずれるとモジュールの中で出た `ValueError` を本体の
    ///   `e is ValueError` が偽にする。
    #[test]
    fn builtin_classes_keep_their_class_desc_across_global_scopes() {
        let a = Interpreter::builtin_global_scope(&crate::interpreter::Value::None);
        let b = Interpreter::builtin_global_scope(&crate::interpreter::Value::None);
        let mut classes = 0;
        for (name, var) in a.iter() {
            if let crate::interpreter::Value::Class(ca) = var.get_value() {
                let Some(crate::interpreter::Value::Class(cb)) = b.get(name.as_str()).map(|v| v.get_value()) else {
                    panic!("'{name}' is a class in one scope only");
                };
                assert_eq!(ca.desc, cb.desc, "'{name}' got another class desc in a new global scope");
                assert!(ca.desc.is_builtin(), "'{name}' is a built-in class");
                classes += 1;
            }
        }
        assert!(classes > 40, "expected the built-in exception classes, got {classes} classes");
    }

    /// 型検査の「実行時が宣言なしで解決する名前」の表（`type_check::names::RUNTIME_BUILTIN_NAMES`）が
    /// 実行時とずれていないか（フェーズ10 10-12）。**両方向**を見る。
    /// ⚠ 表に無い組み込みがあると、正しいプログラムが静的に「未定義」になる（偽のエラー）。
    /// ⚠ 表に実行時に無い名前が残ると、未定義の名前を見逃す。
    #[test]
    fn checker_knows_every_runtime_builtin_name() {
        use crate::type_check::names::{is_runtime_builtin_name, RUNTIME_BUILTIN_NAMES};
        let mut interp = Interpreter::new();
        let scope = Interpreter::builtin_global_scope(&crate::interpreter::Value::None);
        // ① 組み込みの大域（型・例外・`Signal`・`EventLoop` …）。足りない名前は全部まとめて言う。
        let mut missing: Vec<&String> =
            scope.iter().map(|(n, _)| n).filter(|n| !is_runtime_builtin_name(n)).collect();
        missing.sort();
        assert!(missing.is_empty(), "組み込みの大域が型検査の表に無い: {missing:?}");
        // ② VM が `CallBuiltin` を出す組み込み関数
        for name in crate::vm::compiler::VM_BUILTIN_NAMES {
            // 具体化した名前（`sum[float]`・open_bugs.md の #201）は型検査が付けるもので、表にあるのは元の名前
            let written = crate::builtin_names::builtin_instance_base(name).unwrap_or(name);
            assert!(is_runtime_builtin_name(written), "組み込み関数 '{name}' が型検査の表に無い");
        }
        // ③ 組み込み関数の表（`eval/builtins.rs` の `"name" =>` のアーム）
        for line in include_str!("../eval/builtins.rs").lines() {
            let t = line.trim_start();
            let Some(head) = t.strip_prefix('"').and_then(|_| t.split("=>").next()) else {
                continue;
            };
            if !t.contains("=>") {
                continue;
            }
            for alt in head.split('|').filter(|a| a.trim().starts_with('"')) {
                let n = alt.trim().trim_matches('"');
                if !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    assert!(is_runtime_builtin_name(n), "組み込み関数 '{n}' が型検査の表に無い");
                }
            }
        }
        // ④ 逆向き: 表の名前は実行時に解決できる
        for name in RUNTIME_BUILTIN_NAMES {
            // ⚠ 名前の探索の最後の段（`builtin_value`）で引ける値も実行時が知っている名前（`property`・タスク 6-1）。
            let known = scope.contains_key(*name)
                || interp.eval_builtin_evaled(name, Vec::new()).is_some()
                || interp.builtin_value(name).is_some();
            assert!(known, "型検査の表の '{name}' を実行時が知らない（古い名前が残っている）");
        }
    }

    /// 型検査が知る「実行時の組み込みの大域が占める名前」（`names::RUNTIME_GLOBAL_NAMES`・ffi_value_exchange_plan.md 7-25）が
    /// 実行時の大域（`builtin_global_scope`）と**同じ集合**か。⚠ ずれると、型検査を通った `let Signal = 1` が実行時に
    /// `NameError` になる（表に無い）か、実行時は書ける名前を型検査が拒む（表に余分）。
    #[test]
    fn checker_knows_the_runtime_global_names() {
        use crate::type_check::names::{BUILTIN_EXCEPTIONS, RUNTIME_GLOBAL_NAMES};
        let scope = Interpreter::builtin_global_scope(&crate::interpreter::Value::None);
        let mut runtime: Vec<&str> = scope.iter().map(|(n, _)| n.as_str()).collect();
        runtime.sort();
        // 組み込みの例外クラスは例外の表から（`is_runtime_global_name` と同じ・python_builtins_plan.md のタスク 4-1）。
        // 組み込みの protocol は protocol の表から（`is_runtime_global_name` と同じ・6-7）。
        let mut table: Vec<&str> = RUNTIME_GLOBAL_NAMES
            .iter()
            .copied()
            .chain(BUILTIN_EXCEPTIONS.iter().map(|(n, _)| *n))
            .chain(crate::builtin_names::BUILTIN_PROTOCOLS.iter().map(|(n, _)| *n))
            .collect();
        table.sort();
        assert_eq!(table, runtime, "RUNTIME_GLOBAL_NAMES と実行時の組み込みの大域が違う");
    }

    /// 組み込み関数の宣言（`src/built_in_stab/builtins.ars`）が実行時とずれていないか。**両方向**を見る。
    /// ⚠ 宣言に実行時に無い関数があると、型検査が NameError になる呼び出しに型を付け、補完が
    ///   存在しない関数を勧める（以前の拡張用 `builtins.ars` は `ord` / `abs` など 18 個を並べていた）。
    /// ⚠ 実行時の組み込み関数が宣言に無いと、その呼び出しに型が付かず、hover にも出ない。
    #[test]
    fn builtins_ars_matches_the_runtime() {
        let mut interp = Interpreter::new();
        let scope = Interpreter::builtin_global_scope(&crate::interpreter::Value::None);
        let declared = crate::type_check::builtins::declared_names();
        assert!(!declared.is_empty(), "builtins.ars が読めていない（構文エラー？）");
        // ① 宣言した名前は実行時に解決できる（組み込み関数・型の変換・組み込みのクラス）
        //    名前の探索の最後の段（`builtin_value`）で引ける値も含む（`property`・python_builtins_plan.md のタスク 6-1）。
        for name in &declared {
            let known = scope.contains_key(name.as_str())
                || interp.builtin_value(name).is_some()
                || interp.eval_builtin_evaled(name, Vec::new()).is_some()
                || match interp.call_type_by_name_evaled(name, Vec::new()) {
                    Ok(_) => true,
                    Err(e) => !e.contains("is not callable"),
                };
            assert!(known, "builtins.ars の '{name}' を実行時が知らない（実在しない関数を宣言している）");
        }
        // ② 実行時の組み込み関数の表（`eval/builtins.rs` の `"name" =>` のアーム）は全部宣言されている
        for line in include_str!("../eval/builtins.rs").lines() {
            let t = line.trim_start();
            let Some(head) = t.strip_prefix('"').and_then(|_| t.split("=>").next()) else {
                continue;
            };
            if !t.contains("=>") {
                continue;
            }
            for alt in head.split('|').filter(|a| a.trim().starts_with('"')) {
                let n = alt.trim().trim_matches('"');
                // ⚠ `__` で始まる名前は内部の組み込み（python_builtins_plan.md）。
                //   利用者が書く名前ではないので宣言しない（補完に出さない・⑤ の `__` のメソッドと同じ扱い）。
                if n.starts_with("__") {
                    continue;
                }
                if !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    assert!(declared.iter().any(|d| d == n), "組み込み関数 '{n}' が builtins.ars に無い");
                }
            }
        }

        // ③ 組み込みの `enum`: 宣言の要素と値が実行時（`built_in_types.rs`）と同じ
        let enums = crate::type_check::builtins::declared_enums();
        for (name, variants) in &enums {
            for (variant, value) in variants {
                let got = super::eval_expr(&format!("{name}.{variant}.value"));
                assert!(
                    matches!((&got, value), (crate::interpreter::Value::Int(g), Some(v)) if g == v),
                    "builtins.ars の {name}.{variant} = {value:?} が実行時の値 {got:?} と違う"
                );
            }
        }
        // ④ 逆向き: 実行時の組み込みの `enum`（メンバーの `enum_of` が自分の名前を指すクラス）は
        //    全部宣言されている。要素の数も揃える（宣言に無い要素は静的に「無い」と言われてしまう）。
        let mut runtime_enums = 0;
        for (name, var) in scope.iter() {
            let is_enum = matches!(var.get_value(), crate::interpreter::Value::Class(c)
                if c.class_vars.values().any(|m| matches!(m, crate::interpreter::Value::Instance(i)
                    if i.borrow().class().enum_of.as_deref() == Some(name.as_str()))));
            if !is_enum {
                continue;
            }
            runtime_enums += 1;
            let Some((_, variants)) = enums.iter().find(|(n, _)| n == name) else {
                panic!("実行時の組み込みの enum '{name}' が builtins.ars に無い");
            };
            let Some(crate::interpreter::Value::Class(cls)) = scope.get(name.as_str()).map(|v| v.get_value()) else {
                panic!("組み込みの enum '{name}' が実行時にクラスとして登録されていない");
            };
            assert_eq!(cls.class_vars.len(), variants.len(), "enum '{name}' の要素の数が実行時と違う");
        }
        // ⚠ 判定が 1 件も当たらないと④は空回りで緑になる。宣言の数と揃うことも見る。
        assert_eq!(runtime_enums, enums.len(), "実行時の組み込みの enum の数が builtins.ars と違う（判定の空回り？）");

        // ⑤ `FileObject` のメソッド: 宣言したものは実行時にある／実行時のもの（`exec_file_method` のアーム）は宣言されている
        let methods: Vec<String> = crate::type_check::builtins::declared_methods("FileObject")
            .into_iter()
            .filter(|m| !m.starts_with("__"))
            .collect();
        assert!(!methods.is_empty(), "builtins.ars に FileObject のメソッドが無い");
        let fd = crate::interpreter::value::FileRef::from_data(crate::interpreter::FileData {
            path: String::new(),
            mode: crate::interpreter::FileOpenModeRust::Read,
            byte_mode: crate::interpreter::ByteModeRust::Text,
            content: Vec::new(),
            pointer: 0,
            is_closed: true,
            file_handle: None,
            detached: false,
            owner: 0,
            py_mode: None,
        });
        for m in &methods {
            let res = interp.exec_file_method(fd.clone(), m, &[]);
            assert!(
                !matches!(&res, Err(e) if e.contains("has no method")),
                "builtins.ars の FileObject.{m} を実行時が知らない"
            );
        }
        let src = include_str!("../classes/object_methods.rs");
        let body = src.split("fn exec_file_method").nth(1).expect("exec_file_method");
        let body = body.split("pub(crate) fn ").next().unwrap_or(body);
        for line in body.lines() {
            let t = line.trim_start();
            if !t.starts_with('"') || !t.contains("=>") {
                continue;
            }
            for alt in t.split("=>").next().unwrap_or("").split('|') {
                let n = alt.trim().trim_matches('"');
                if !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    assert!(methods.iter().any(|d| d == n), "FileObject.{n} が builtins.ars に無い");
                }
            }
        }
    }

    #[test]
    fn vm_builtin_names_are_all_handled() {
        let mut interp = Interpreter::new();
        for name in crate::vm::compiler::VM_BUILTIN_NAMES {
            // 引数は空でよい。ここで見たいのは「その名前を知っているか」だけで、
            // 引数不一致は `Some(Err(..))` になる（`None` は「知らない名前」を意味する）。
            let handled = interp.eval_builtin_evaled(name, Vec::new()).is_some();
            assert!(
                handled,
                "is_vm_builtin に '{name}' があるが eval_builtin_evaled が扱っていない。\n\
                 VM が CallBuiltin を発行して実行時 NameError になる（off/auto 不一致）。\n\
                 eval_builtin_evaled にアームを足すか、VM_BUILTIN_NAMES から外すこと。"
            );
        }
    }
}

/// 「同じ演算は**書き方**で特化が変わらない」を固定するテスト（#2b）。
///
/// `x <op>= e` と `x = x <op> e` は同じ二項演算だが、型特化の判断は
/// **`Expr::BinOp`（infer.rs）と `Stmt::CompoundAssign`（stmt/check.rs）の 2 箇所**にある。
/// 片方が注釈を焼き忘れると複合代入だけが汎用 `Op::Bin` に落ちる（実測 1.9x 遅い）。
/// 実際 #2b 着手時点ではその状態だった。
///
/// 挙動は変わらない（特化 op は想定外型なら汎用へフォールバックする）ため
/// `compare_vm_modes.ps1` では検知できない。命令列を直接見て固定する。
mod bin_specialization_invariants {
    use crate::lexer::Lexer;
    use crate::parser::Parser;
    use crate::vm::op::Op;

    /// ソース中の関数 `name` をコンパイルして op 列を返す。
    fn compile(src: &str, name: &str) -> Vec<Op> {
        let tokens = Lexer::new(src, "").tokenize();
        let mut stmts = Parser::new(tokens, None).parse_program().unwrap();
        // ⚠ 配線は 1 箇所（#88）。
        let (_errs, _warns, annots) =
            crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
        let annots = std::rc::Rc::new(annots);
        for s in &stmts {
            if let crate::ast::Stmt::FnDef { name: n, params, body, .. } = s {
                if n == name {
                    return crate::vm::compile_fn(params, body, annots, &[], &[])
                        .unwrap_or_else(|| panic!("`{name}` が VM コンパイルできなかった"))
                        .code;
                }
            }
        }
        panic!("`{name}` が見つからない");
    }

    /// 型特化に乗らなかった二項演算 op の数。
    ///
    /// ⚠ `Op::Bin` だけを数えるのでは**不十分**（負の対照で確認済み）。融合だけ効いて特化が
    /// 落ちると `BinLocalConst`/`BinLocalLocal` になり、`Op::Bin` は 0 のまま通ってしまう。
    fn unspecialized_bins(code: &[Op]) -> usize {
        code.iter()
            .filter(|o| {
                matches!(
                    o,
                    Op::Bin(_) | Op::BinLocalLocal(..) | Op::BinLocalConst(..) | Op::Test(..)
                )
            })
            .count()
    }

    /// 番号を持つ組み込みの、引数が局所変数かリテラル 1 つの呼び出しは、引数を積まない（speed_plan.md 3-3）。ほかの引数・
    /// 番号の無い組み込み・同じ名前のローカルは、今までの呼び出し。
    #[test]
    fn one_argument_builtins_read_their_argument_in_place() {
        use crate::vm::op::Operand::{Const, Local};
        let ops = |body: &str| {
            let src = format!("class K:\n    mut s: str\nfn f(let s: str, let xs: list[int], let k: K, let n: int) -> Any:\n    return {body}\n");
            compile(&src, "f")
        };
        for (body, at) in [("len(s)", Local(0)), ("len(xs)", Local(1)), ("sorted(xs)", Local(1)), ("abs(n)", Local(3)), ("len(\"abc\")", Const(0))] {
            let code = ops(body);
            assert!(code.iter().any(|o| matches!(o, Op::CallBuiltin1(_, x, _) if *x == at)), "{body}: {code:?}");
            assert!(!code.iter().any(|o| matches!(o, Op::LoadLocal(_) | Op::Const(_))), "{body}: {code:?}");
        }
        for body in ["len(k.s)", "max(n, 1)", "sum(xs)", "len(s + s)"] {
            let code = ops(body);
            assert!(!code.iter().any(|o| matches!(o, Op::CallBuiltin1(..))), "{body}: {code:?}");
        }
    }

    /// ブロック式・内包の結果は、一時のスロットから取り出す（`TakeLocal`・speed_plan.md 3-3）。写して読むと、スロットが参照を持ち続けて、
    /// 束縛が結果を丸ごと写す。変数の読みは今までどおり写す。
    #[test]
    fn results_of_block_expressions_are_taken_out_of_their_slot() {
        let bodies = [
            ("[x for x in xs]", 2),
            ("if n == 1 ->int:\n        block_return 1\n    else:\n        block_return 2", 1),
            ("block ->int:\n        block_return n", 2),
            ("match n ->int:\n        case 1:\n            block_return 2\n        case _:\n            block_return 3", 1),
            ("for x in xs ->list[int]:\n        loop_yield x", 2),
            ("while n < 0 ->list[int]:\n        loop_yield n", 2),
            ("xs", 0),
        ];
        for (body, count) in bodies {
            let code = compile(&format!("fn f(let xs: list[int], let n: int) -> Any:\n    let r = {body}\n    return r\n"), "f");
            assert_eq!(code.iter().filter(|o| matches!(o, Op::TakeLocal(_))).count(), count, "{body}: {code:?}");
        }
    }

    /// 判定の命令は、局所変数・リテラル・`大域.属性` を積まずに読む（speed_plan.md 3-14）。`Stack` になるのは、ほかの式と、
    /// 右の評価が局所変数を束縛し直せるときの左・右を積むときの左の `大域.属性`。
    #[test]
    fn tests_read_operands_in_place() {
        use crate::ast::BinOp;
        use crate::vm::op::Operand::{Const, Local, Member, Stack};
        let test_of = |body: &str| {
            let src = format!(
                "enum Color:\n    RED\nclass K:\n    mut s: str\nfn g() -> Color:\n    return Color.RED\n\
                 fn f(let c: Color, let s: str, let t: str, let d: dict[str, int], let k: K, let n: int) -> Any:\n    return {body}\n"
            );
            let found: Vec<Op> = compile(&src, "f").into_iter().filter(|o| matches!(o, Op::Test(..) | Op::IsType(..))).collect();
            let [op] = &found[..] else { panic!("{body}: {found:?}") };
            op.clone()
        };
        let cases = [
            ("s == t", BinOp::Eq, Local(1), Local(2)),
            ("s != \"a\"", BinOp::NotEq, Local(1), Const(0)),
            ("\"a\" in d", BinOp::In, Const(0), Local(3)),
            ("s not in d", BinOp::NotIn, Local(1), Local(3)),
            ("k.s == s", BinOp::Eq, Stack, Local(1)),
            ("s == k.s", BinOp::Eq, Local(1), Stack),
            ("k.s == k.s", BinOp::Eq, Stack, Stack),
            ("c == Color.RED", BinOp::Eq, Local(0), Member(0)),
            ("Color.RED == c", BinOp::Eq, Member(0), Local(0)),
            ("Color.RED == Color.RED", BinOp::Eq, Member(0), Member(1)),
            // `大域.属性` は失敗しうるので、右を積む前には読まず、右の後に回しもしない
            ("Color.RED == g()", BinOp::Eq, Stack, Stack),
            ("g() == Color.RED", BinOp::Eq, Stack, Member(0)),
            ("s == block ->str:\n        block_return t", BinOp::Eq, Stack, Stack),
        ];
        for (body, op, a, b) in cases {
            let got = test_of(body);
            assert!(matches!(&got, Op::Test(o, x, y) if (o, x, y) == (&op, &a, &b)), "{body}: {got:?}");
        }
        assert!(matches!(test_of("c is not Color"), Op::IsType(Local(0), 0)));
        assert!(matches!(test_of("k.s is str"), Op::IsType(Stack, 0)));
        // 型が数に決まった比較は、今までどおり型特化の命令
        assert!(compile("fn f(let n: int) -> bool:\n    return n == 1\n", "f").iter().any(|o| matches!(o, Op::IntBinLC(0, _, BinOp::Eq))));
    }

    #[test]
    fn compound_assign_is_specialized_like_plain_assign() {
        // int / float それぞれで、明示形と複合代入形が同じ特化状態になることを見る。
        let src = "\
fn plain_i(let n: int) -> int:
    mut acc = 0
    acc = acc + 3
    return acc

fn comp_i(let n: int) -> int:
    mut acc = 0
    acc += 3
    return acc

fn plain_f(let n: int) -> float:
    mut acc = 0.0
    acc = acc + 1.5
    return acc

fn comp_f(let n: int) -> float:
    mut acc = 0.0
    acc += 1.5
    return acc
";
        for (plain, comp) in [("plain_i", "comp_i"), ("plain_f", "comp_f")] {
            let pc = compile(src, plain);
            let cc = compile(src, comp);
            assert_eq!(
                unspecialized_bins(&pc),
                0,
                "{plain} が特化に乗っていない（テストの前提が崩れている）: {pc:?}"
            );
            // 本命: 両者は同じ演算なので**命令列が完全に一致**するはず。
            // 特化が落ちれば op 種別が、融合が落ちれば命令数が食い違って検知できる。
            // `Op` は `PartialEq` を導出していないので Debug 表現で比較する。
            assert_eq!(
                format!("{pc:?}"),
                format!("{cc:?}"),
                "`{comp}`（`x <op>= e`）と `{plain}`（`x = x <op> e`）の命令列が違う。\n\
                 同じ演算なので同じ命令列になるべき。型検査（stmt/check.rs の CompoundAssign）が\n\
                 binop_kind を焼いているか、VM コンパイラが specialized_bin_kind_slot と\n\
                 emit_bin_fused_slot を通しているかを確認すること。"
            );
        }
    }
}
