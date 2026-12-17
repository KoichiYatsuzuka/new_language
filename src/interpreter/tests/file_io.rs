// tests/file_io.rs — ファイル I/O のテスト。

use super::*;

// ---------------------------------------------------------------------------
// ファイル I/O テスト
// ---------------------------------------------------------------------------

/// テスト用の一時ファイルパスを生成する（ユニークなサフィックス付き）。
fn temp_path(suffix: &str) -> String {
    format!("target/test_tmp_{suffix}.txt")
}

/// テスト後に一時ファイルを削除する。
fn cleanup(path: &str) {
    let _ = std::fs::remove_file(path);
}

/// file_open_mode_enum のテスト。
#[test]
fn test_file_open_mode_enum() {
    // FileOpenMode enum が正しくグローバルスコープに登録されているかを確認する
    let src = "let m = FileOpenMode.read\nlet v = m.value\n";
    let val = run_get(src, "v");
    assert!(
        matches!(val, Value::Int(2)),
        "FileOpenMode.read.value should be 2"
    );
}

/// file_start_point_enum のテスト。
#[test]
fn test_file_start_point_enum() {
    let src = "let s = StartPoint.end\nlet v = s.value\n";
    let val = run_get(src, "v");
    assert!(
        matches!(val, Value::Int(1)),
        "StartPoint.end.value should be 1"
    );
}

/// file_path_type のテスト。
#[test]
fn test_file_path_type() {
    // `Path` 型のインスタンスを生成できることを確認する（7-25 で `path` から改名）
    let src = "let p = Path(\"foo.txt\")\nlet v = p.value\n";
    let val = run_get(src, "v");
    assert!(
        matches!(val, Value::Str(s) if &*s == "foo.txt"),
        "Path.value should be 'foo.txt'"
    );
}

/// file_rewrite_and_read のテスト。
#[test]
fn test_file_rewrite_and_read() {
    let p = temp_path("rewrite_read");
    cleanup(&p);
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.rewrite)\nf.write(\"hello\")\nclose(f)\n\
         let g = open(\"{p}\", FileOpenMode.read)\nlet r = g.read()\nclose(g)\n",
    );
    run(&src).expect("file rewrite + read should succeed");
    let src2 = format!("let g = open(\"{p}\", FileOpenMode.read)\nlet r = g.read()\nclose(g)\n");
    let val = run_get(&src2, "r");
    cleanup(&p);
    assert!(
        matches!(val, Value::Str(s) if &*s == "hello"),
        "read() should return written text"
    );
}

/// file_write_line のテスト。
#[test]
fn test_file_write_line() {
    let p = temp_path("write_line");
    cleanup(&p);
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.rewrite)\n\
         f.write_line(\"line1\")\nf.write_line(\"line2\")\nclose(f)\n"
    );
    run(&src).expect("write_line should succeed");
    let src2 = format!("let g = open(\"{p}\", FileOpenMode.read)\nlet r = g.read()\nclose(g)\n");
    let val = run_get(&src2, "r");
    cleanup(&p);
    assert!(
        matches!(val, Value::Str(s) if &*s == "line1\nline2\n"),
        "write_line should append newline"
    );
}

/// file_read_line_forward のテスト。
#[test]
fn test_file_read_line_forward() {
    let p = temp_path("read_line_fwd");
    cleanup(&p);
    std::fs::write(&p, "alpha\nbeta\n").unwrap();
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.read)\n\
         let a = f.read_line()\nlet b = f.read_line()\nclose(f)\n"
    );
    let interp = run_interp(&src);
    let a = interp.get_val("a").unwrap();
    let b = interp.get_val("b").unwrap();
    cleanup(&p);
    assert!(
        matches!(a, Value::Str(s) if &*s == "alpha\n"),
        "first read_line should be 'alpha\\n'"
    );
    assert!(
        matches!(b, Value::Str(s) if &*s == "beta\n"),
        "second read_line should be 'beta\\n'"
    );
}

/// file_read_letter のテスト。
#[test]
fn test_file_read_letter() {
    let p = temp_path("read_letter");
    cleanup(&p);
    std::fs::write(&p, "AB").unwrap();
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.read)\n\
         let a = f.read_letter()\nlet b = f.read_letter()\nclose(f)\n"
    );
    let interp = run_interp(&src);
    let a = interp.get_val("a").unwrap();
    let b = interp.get_val("b").unwrap();
    cleanup(&p);
    assert!(
        matches!(a, Value::Str(s) if &*s == "A"),
        "first letter should be 'A'"
    );
    assert!(
        matches!(b, Value::Str(s) if &*s == "B"),
        "second letter should be 'B'"
    );
}

/// file_eof_error のテスト。
#[test]
fn test_file_eof_error() {
    let p = temp_path("eof");
    cleanup(&p);
    std::fs::write(&p, "x").unwrap();
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.read, StartPoint.end)\nlet r = f.read()\nclose(f)\n"
    );
    assert!(run(&src).is_err(), "read at EOF should raise EOFError");
    cleanup(&p);
}

/// file_bof_error のテスト。
#[test]
fn test_file_bof_error() {
    let p = temp_path("bof");
    cleanup(&p);
    std::fs::write(&p, "x").unwrap();
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.read)\nlet r = f.read(backward = True)\nclose(f)\n"
    );
    assert!(run(&src).is_err(), "read at BOF should raise BOFError");
    cleanup(&p);
}

/// file_make_and_write_existing_error のテスト。
#[test]
fn test_file_make_and_write_existing_error() {
    let p = temp_path("maw_exist");
    std::fs::write(&p, "existing").unwrap();
    let src = format!("let f = open(\"{p}\", FileOpenMode.make_and_write)\nclose(f)\n");
    assert!(
        run(&src).is_err(),
        "make_and_write on existing file should error"
    );
    cleanup(&p);
}

/// file_write_read_only_error のテスト。
#[test]
fn test_file_write_read_only_error() {
    let p = temp_path("write_ro");
    cleanup(&p);
    std::fs::write(&p, "hello").unwrap();
    let src = format!("let f = open(\"{p}\", FileOpenMode.read)\nf.write(\"x\")\nclose(f)\n");
    assert!(run(&src).is_err(), "write on read-only file should error");
    cleanup(&p);
}

/// file_insert_midpoint のテスト。
#[test]
fn test_file_insert_midpoint() {
    let p = temp_path("insert_mid");
    cleanup(&p);
    // Write "helo", then open and insert "l" at position 3 → "hello"
    std::fs::write(&p, "helo").unwrap();
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.write)\n\
         let _ = f.read_letter()\nlet _ = f.read_letter()\nlet _ = f.read_letter()\n\
         f.write(\"l\")\nclose(f)\n"
    );
    run(&src).expect("insert mid should succeed");
    let content = std::fs::read_to_string(&p).unwrap();
    cleanup(&p);
    assert_eq!(
        content, "hello",
        "inserting 'l' at position 3 should give 'hello'"
    );
}

/// バイト単位のファイルは `bytes` を読み書きする（ffi_value_exchange_plan.md 7-11。以前は `list[int]`）。
#[test]
fn test_file_byte_mode_write_read() {
    let p = temp_path("byte_mode");
    cleanup(&p);
    let src = format!(
        "let f = open(\"{p}\", FileOpenMode.rewrite, StartPoint.top, ByteRecognizingMode.byte)\n\
         f.write(bytes([72, 105]))\nclose(f)\n\
         let g = open(\"{p}\", FileOpenMode.read, StartPoint.top, ByteRecognizingMode.byte)\n\
         let r = g.read()\nclose(g)\n"
    );
    let interp = run_interp(&src);
    let val = interp.get_val("r").unwrap();
    cleanup(&p);
    match val {
        Value::Bytes(b) => assert_eq!(&*b, b"Hi"),
        other => panic!("expected bytes, got {other:?}"),
    }
}

/// テキストで開いたファイルの `read()` は UTF-8 でなければ IOError（7-11。以前は U+FFFD に黙って置き換えていた）。
#[test]
fn test_file_text_read_of_invalid_utf8_is_an_error() {
    let p = temp_path("invalid_utf8");
    cleanup(&p);
    std::fs::write(&p, [b'a', 0xFF, b'b']).unwrap();
    let src = format!(
        "let g = open(\"{p}\", FileOpenMode.read)\n\
         mut msg = \"\"\n\
         try:\n    let r = g.read()\nexcept IOError as e:\n    msg = e.message\n\
         close(g)\n"
    );
    let val = run_get(&src, "msg");
    cleanup(&p);
    match val {
        Value::Str(m) => assert!(m.contains("UTF-8"), "{m}"),
        other => panic!("expected the IOError message, got {other:?}"),
    }
}



/// Python のファイルのメソッド（python_builtins_plan.md のタスク 5-4）: どのファイルにも readline / readlines /
/// close() / for line in f があり、Python の形で開いたファイルだけ read() / write() が CPython の意味。
#[test]
fn test_python_file_methods() {
    let path = temp_path("py_file_methods");
    let src = format!(
        concat!(
            "let w = open(\"{p}\", \"w\")\n",
            "let n = w.write(\"a\\nbb\\nccc\\n\")\n",
            "w.close()\n",
            "let r = open(\"{p}\")\n",
            "let first = r.readline()\n",
            "mut seen: list[str] = []\n",
            "for line in r:\n",
            "    seen.append(line)\n",
            "    break\n",
            "let rest = r.readline()\n",
            "let tail = r.read()\n",
            "let closed_before = r.closed\n",
            "r.close()\n",
            "let a = open(\"{p}\", FileOpenMode.read)\n",
            "let lines = a.readlines()\n",
            "let at_end = a.readline()\n",
            "a.close()\n",
        ),
        p = path
    );
    let interp = run_interp(&src);
    let s = |name: &str| match interp.get_val(name) {
        Some(Value::Str(s)) => s.to_string(),
        other => panic!("{name}: {other:?}"),
    };
    assert!(matches!(interp.get_val("n"), Some(Value::Int(9))));
    assert_eq!(s("first"), "a\n");
    assert_eq!(s("rest"), "ccc\n", "for は 1 行ずつ進む（抜けた後も続きを読める）");
    assert_eq!(s("tail"), "", "Python の形の read() は終わりで \"\"");
    assert!(matches!(interp.get_val("closed_before"), Some(Value::Bool(false))));
    assert!(matches!(interp.get_val("lines"), Some(Value::List(l)) if l.borrow().len() == 3));
    assert_eq!(s("at_end"), "");
    // Arrow の形の read() は従来どおり終わりで EOFError。
    let err = run_err_msg(&format!("let f = open(\"{path}\", FileOpenMode.read)\nlet x = f.read()\nlet y = f.read()\n"));
    assert!(err.contains("EOFError"), "{err}");
    // Python の形の閉じたファイルは CPython の文言、書けないモードは OSError。
    let err = run_err_msg(&format!("let f = open(\"{path}\")\nf.close()\nlet x = f.readline()\n"));
    assert!(err.contains("ValueError: I/O operation on closed file."), "{err}");
    let err = run_err_msg(&format!("let f = open(\"{path}\")\nlet x = f.write(\"z\")\n"));
    assert!(err.contains("OSError: not writable"), "{err}");
    cleanup(&path);
}
/// クラスの `static mut` が自分のインスタンスを持つと参照が輪になり、終わるときに放されなかった（open_bugs.md #53 ①）。
/// 輪の中のインスタンスが持つファイルが閉じられず、書いた内容が出なかった（CPython は 5 バイト書く）。終わるときに
/// `clear_class_statics` が `static mut` の値を捨て、輪を切る（`main` の `ClearClassStatics`）。
#[test]
fn a_file_held_through_a_class_static_is_flushed_at_exit() {
    let path = temp_path("class_static_cycle");
    cleanup(&path);
    let src = format!(
        "class Log:\n    static mut all: list[Log] = []\n    mut f: FileObject\n\n    fn __init__(mut self, let path: str) -> None:\n        self.f = open(path, \"w\")\n        Log.all.append(self)\n\nmut lg = Log(\"{path}\")\nlet n = lg.f.write(\"hello\")\n"
    );
    run(&src).unwrap();
    // 実行が終わり、インタープリタを捨てた後も輪が残る（ファイルはまだ閉じていない）
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "", "the cycle should keep the file open until the statics are cleared");
    crate::interpreter::value::clear_class_statics();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello");
    cleanup(&path);
}
