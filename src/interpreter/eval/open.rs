// eval/open.rs — 組み込みの `open()`: 引数の解釈（Arrow の形と Python の形）・ファイルを開く・失敗の例外。

use {
    crate::ast::CallArg,
    crate::interpreter::{ByteModeRust, FileData, FileOpenModeRust, Interpreter, Value},
};

impl Interpreter {
    /// `open` の失敗を例外の文字列にする（`[Errno 2] No such file or directory: 'p'`・`args` は `(errno, strerror)`・
    /// `filename` はパス。`open_error_kind` / `os_error`・known_bugs.md の #9）。
    /// ⚠ 以前の文言は `cannot open '..': <OS の文言>` で、`errno` / `strerror` / `filename` は無かった。
    fn open_error(&mut self, e: &std::io::Error, file_path: &str) -> String {
        let (class, errno, strerror) = open_error_kind(e);
        self.os_error(class, errno, &strerror, file_path)
    }

    /// 組み込み関数 `open()` を実行してファイルオブジェクト (`Value::FileObject`) を返す。
    /// 引数 `file_path`, `open_mode`, `start_point`, `byte_recognizing`, `encoding`, `exclusion` を解析し、
    /// 対応する `std::fs::OpenOptions` を構築してファイルを開く。
    pub(crate) fn eval_builtin_open(&mut self, args: &[CallArg]) -> Result<Value, String> {
        let evaled = self.eval_call_args(args)?;
        self.eval_builtin_open_evaled(evaled)
    }

    /// 評価済み引数版の `open()`（VM の `CallBuiltin` 用・#27-c）。`eval_builtin_open` の本体。
    pub(crate) fn eval_builtin_open_evaled(
        &mut self,
        evaled: Vec<(Option<String>, Value, bool)>,
    ) -> Result<Value, String> {
        use std::collections::HashMap as HMap;
        use std::fs::OpenOptions;
        use std::io::Read as IoRead;
        let mut kw: HMap<String, Value> = HMap::new();
        let mut pos: Vec<Value> = Vec::new();
        for (k, v, _) in evaled {
            match k {
                Some(n) => {
                    kw.insert(n, v);
                }
                None => pos.push(v),
            }
        }
        // Python の形（`open(path, "w", encoding="utf-8")`・タスク 5-2）は Arrow の列挙の値へ写して同じ経路を通す。
        let py_form = py_open_form(&pos, &kw)?;
        let file_path = extract_path_str(
            get_arg(&pos, &kw, 0, "file_path")
                .or_else(|| py_form.as_ref().and_then(|_| kw.get("file")))
                .ok_or("TypeError: open() missing required argument 'file_path'")?,
        )?;
        let open_mode_int = match &py_form {
            Some(f) => f.open_mode_for(&file_path),
            None => extract_enum_int(
                get_arg(&pos, &kw, 1, "open_mode")
                    .ok_or("TypeError: open() missing required argument 'open_mode'")?,
                "FileOpenMode",
            )?,
        };
        let start_point_int: i64 = match &py_form {
            Some(f) => f.start_point_for(&file_path),
            None => get_arg(&pos, &kw, 2, "start_point")
                .map(|v| extract_enum_int(v, "StartPoint"))
                .transpose()?
                .unwrap_or(0),
        };
        let byte_mode_int: i64 = match &py_form {
            Some(f) => i64::from(!f.binary),
            None => get_arg(&pos, &kw, 3, "byte_recognizing")
                .map(|v| extract_enum_int(v, "ByteRecognizingMode"))
                .transpose()?
                .unwrap_or(1),
        };
        let enc_int: i64 = match &py_form {
            Some(f) => f.enc_int,
            None => get_arg(&pos, &kw, 4, "encoding")
                .map(|v| extract_enum_int(v, "Encoding"))
                .transpose()?
                .unwrap_or(1),
        };
        if enc_int == 3 {
            return Err("NotImplementedError: Shift-JIS encoding is not yet supported".to_string());
        }
        // ⚠ Python の形の 6 番目は `newline`（`py_open_form` が見た）。
        let _exclusion: bool = get_arg(&pos, &kw, 5, "exclusion")
            .filter(|_| py_form.is_none())
            .map(|v| match v {
                Value::Bool(b) => Ok(*b),
                _ => Err("TypeError: open() 'exclusion' must be bool".to_string()),
            })
            .transpose()?
            .unwrap_or(true);

        let mode = match open_mode_int {
            0 => FileOpenModeRust::Write,
            1 => FileOpenModeRust::Rewrite,
            2 => FileOpenModeRust::Read,
            3 => FileOpenModeRust::MakeAndWrite,
            n => return Err(format!("TypeError: invalid FileOpenMode value {n}")),
        };
        let byte_mode = if byte_mode_int == 0 {
            ByteModeRust::Byte
        } else {
            ByteModeRust::Text
        };

        let std_path = std::path::Path::new(&file_path);
        // ⚠ Python の形の `"x"` は CPython と同じ `FileExistsError`（`create_new` の失敗・`open_error`）にする。
        if mode == FileOpenModeRust::MakeAndWrite && std_path.exists() && py_form.is_none() {
            return Err(format!(
                "RuntimeError: open() make_and_write: file '{}' already exists",
                file_path
            ));
        }

        let (file, content) = match mode {
            FileOpenModeRust::Read => {
                let mut f = OpenOptions::new()
                    .read(true)
                    .open(std_path)
                    .map_err(|e| self.open_error(&e, &file_path))?;
                let mut c = Vec::new();
                f.read_to_end(&mut c)
                    .map_err(|e| self.open_error(&e, &file_path))?;
                (f, c)
            }
            FileOpenModeRust::Write => {
                let mut f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(std_path)
                    .map_err(|e| self.open_error(&e, &file_path))?;
                let mut c = Vec::new();
                f.read_to_end(&mut c)
                    .map_err(|e| self.open_error(&e, &file_path))?;
                (f, c)
            }
            FileOpenModeRust::Rewrite => {
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(std_path)
                    .map_err(|e| self.open_error(&e, &file_path))?;
                (f, Vec::new())
            }
            FileOpenModeRust::MakeAndWrite => {
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(std_path)
                    .map_err(|e| self.open_error(&e, &file_path))?;
                (f, Vec::new())
            }
        };

        let (content, bom_skip) = if enc_int == 2 && content.starts_with(&[0xEF, 0xBB, 0xBF]) {
            (content[3..].to_vec(), 3usize)
        } else {
            (content, 0usize)
        };
        let _ = bom_skip;
        let pointer = if start_point_int == 1 {
            content.len()
        } else {
            0
        };

        let fd = FileData {
            path: file_path,
            mode,
            byte_mode,
            content,
            pointer,
            is_closed: false,
            file_handle: Some(file),
            detached: false,
            owner: 0,
            // Python の形で開いたファイルは read / write を CPython の意味にする（タスク 5-4）。
            py_mode: py_form.map(|f| f.mode),
        };
        Ok(Value::FileObject(crate::interpreter::value::SharedColl::from_data(fd)))
    }
}

/// `open` の失敗の例外の種類・errno・文言（CPython と同じ・python_builtins_plan.md のタスク 4-1 / known_bugs.md の #9）。
/// errno と文言は C の値（Windows の CPython も `open` は C ランタイムの errno を出す: 無いファイルは 2、ディレクトリを
/// 開くのは `PermissionError` の 13）。
/// ⚠ この 5 種類のほかは `IOError` で、errno は OS のエラーの番号（Windows では Win32 の番号）、文言は OS の文言
///   （CPython は C の errno の `OSError`・例えば `[Errno 22] Invalid argument`）。
fn open_error_kind(e: &std::io::Error) -> (&'static str, Value, String) {
    use std::io::ErrorKind as K;
    let c = |class, errno, text: &str| (class, Value::Int(errno), text.to_string());
    match e.kind() {
        K::NotFound => c("FileNotFoundError", 2, "No such file or directory"),
        K::PermissionDenied => c("PermissionError", 13, "Permission denied"),
        K::AlreadyExists => c("FileExistsError", 17, "File exists"),
        K::IsADirectory => c("IsADirectoryError", 21, "Is a directory"),
        K::NotADirectory => c("NotADirectoryError", 20, "Not a directory"),
        _ => {
            let shown = e.to_string();
            // Rust の文言の末尾の ` (os error 123)` は errno に入れるので外す。
            let text = match shown.rfind(" (os error ") {
                Some(at) => shown[..at].to_string(),
                None => shown,
            };
            ("IOError", e.raw_os_error().map_or(Value::None, |n| Value::Int(i64::from(n))), text)
        }
    }
}

/// str または `Path` インスタンスからファイルパス文字列を取り出す。
fn extract_path_str(val: &Value) -> Result<String, String> {
    match val {
        Value::Str(s) => Ok(s.to_string()),
        Value::Instance(inst_rc) => {
            let inst = inst_rc.borrow();
            if inst.class().name == "Path" {
                if let Some(&idx) = inst.class().field_index.get("value") {
                    if let Some(Value::Str(s)) = inst.field_value(idx) {
                        return Ok(s.to_string());
                    }
                }
            }
            Err(format!(
                "TypeError: open() 'file_path' must be str or Path, got instance of '{}'",
                inst.class().name
            ))
        }
        other => Err(format!(
            "TypeError: open() 'file_path' must be str or path, got '{}'",
            match other {
                Value::Int(_) => "int",
                Value::Float(_) => "float",
                Value::Bool(_) => "bool",
                Value::None => "NoneType",
                _ => "other",
            }
        )),
    }
}

/// enum `expected_enum` のメンバーの整数値を取り出す。そのメンバーでなければエラー。
/// ⚠ メンバーかどうかは `ClassValue::enum_of` で見る（クラス名では見ない）。
fn extract_enum_int(val: &Value, expected_enum: &str) -> Result<i64, String> {
    if let Value::Instance(inst_rc) = val {
        let inst = inst_rc.borrow();
        if inst.class().enum_of.as_deref() == Some(expected_enum) {
            if let Some(&idx) = inst.class().field_index.get("value") {
                if let Some(Value::Int(n)) = inst.field_value(idx) {
                    return Ok(n);
                }
            }
        }
        return Err(format!(
            "TypeError: expected {expected_enum} instance, got instance of '{}'",
            inst.class().name
        ));
    }
    Err(format!("TypeError: expected {expected_enum} instance"))
}

/// 位置引数とキーワード引数のどちらからでも値を取り出すヘルパー。
fn get_arg<'a>(
    pos: &'a [Value],
    kw: &'a std::collections::HashMap<String, Value>,
    idx: usize,
    name: &str,
) -> Option<&'a Value> {
    kw.get(name).or_else(|| pos.get(idx))
}

/// Python の形の `open` の引数を Arrow の列挙の値へ写したもの（python_builtins_plan.md のタスク 5-2）。
pub(crate) struct PyOpenForm {
    /// `FileOpenMode` の値（write=0 / rewrite=1 / read=2 / make_and_write=3）。
    pub(crate) open_mode: i64,
    /// `"a"`（追記）。無ければ作り、あれば末尾から書く。
    pub(crate) append: bool,
    /// `"b"`（バイト列として読み書きする）。
    pub(crate) binary: bool,
    /// `Encoding` の値（ASCII=0 / UTF_8=1 / UTF_8_with_BOM=2）。
    pub(crate) enc_int: i64,
    /// 渡されたモードの文字列（`"r"` / `"wb"` …・`f.mode`・ファイルを Python の意味にするフラグ・タスク 5-4）。
    pub(crate) mode: String,
}

impl PyOpenForm {
    /// 追記で、まだ無いファイルは作る（CPython の `"a"` と同じ）。あれば読み書きで開いて末尾へ。
    pub(crate) fn open_mode_for(&self, path: &str) -> i64 {
        if self.append && !std::path::Path::new(path).exists() {
            1
        } else {
            self.open_mode
        }
    }

    pub(crate) fn start_point_for(&self, path: &str) -> i64 {
        i64::from(self.append && std::path::Path::new(path).exists())
    }
}

/// `open` の引数が Python の形か（`open(path)` / `open(path, "w")` / `open(path, mode="rb", encoding="utf-8")`）を
/// 見て、そうなら Arrow の列挙の値へ写す（タスク 5-2）。Arrow の形（2 番目が `FileOpenMode` の値・
/// `open_mode=`）なら `None`。
///
/// 文言は CPython と同じ（`invalid mode: 'q'` / `binary mode doesn't take an encoding argument` …）。
/// ⚠ 受けない形は黙って意味を変えずに止める:
///   - `"r+"`: Arrow の `write` は**位置へ挿入する**（CPython は上書き）ので写せない
///   - `newline="\r"` / `"\r\n"`: Arrow は改行を変換しない。`newline=None`（既定）も変換しない
///     （CPython は Windows で `\r\n` ⇔ `\n` を変換する）
///   - UTF-8 / UTF-8-SIG / ASCII 以外の `encoding`、`errors="strict"` 以外
pub(crate) fn py_open_form(
    pos: &[Value],
    kw: &std::collections::HashMap<String, Value>,
) -> Result<Option<PyOpenForm>, String> {
    if kw.contains_key("open_mode") || !matches!(pos.get(1), None | Some(Value::Str(_))) {
        return Ok(None);
    }
    // CPython の位置引数: file, mode, buffering, encoding, errors, newline
    if pos.len() > 6 {
        return Err(format!("TypeError: open() takes at most 6 positional arguments here ({} given)", pos.len()));
    }
    for k in kw.keys() {
        if !matches!(k.as_str(), "file" | "mode" | "buffering" | "encoding" | "errors" | "newline") {
            return Err(format!("TypeError: '{k}' is an invalid keyword argument for open()"));
        }
    }
    let get = |i: usize, name: &str| pos.get(i).or_else(|| kw.get(name));
    let mode: String = match get(1, "mode") {
        None => "r".to_string(),
        Some(Value::Str(s)) => s.to_string(),
        Some(_) => return Err("TypeError: open() argument 'mode' must be str".to_string()),
    };
    let invalid = || format!("ValueError: invalid mode: '{mode}'");
    let (mut kind, mut binary, mut text, mut plus) = (None, false, false, false);
    let mut seen = String::new();
    for c in mode.chars() {
        if !"rwxabt+".contains(c) || seen.contains(c) {
            return Err(invalid());
        }
        seen.push(c);
        match c {
            'r' | 'w' | 'x' | 'a' if kind.is_some() => {
                return Err("ValueError: must have exactly one of create/read/write/append mode".to_string())
            }
            'r' | 'w' | 'x' | 'a' => kind = Some(c),
            'b' => binary = true,
            't' => text = true,
            _ => plus = true,
        }
    }
    if binary && text {
        return Err("ValueError: can't have text and binary mode at once".to_string());
    }
    let Some(kind) = kind else {
        return Err(
            "ValueError: Must have exactly one of create/read/write/append mode and at most one plus".to_string(),
        );
    };
    let (open_mode, append) = match kind {
        'r' if plus => {
            return Err(format!(
                "NotImplementedError: open() mode '{mode}' is not supported \
                 (Arrow's write inserts at the position instead of overwriting)"
            ))
        }
        'r' => (2, false),
        'w' => (1, false),
        'x' => (3, false),
        _ => (0, true),
    };
    let enc_int = match get(3, "encoding") {
        None | Some(Value::None) => 1,
        Some(Value::Str(_)) if binary => {
            return Err("ValueError: binary mode doesn't take an encoding argument".to_string())
        }
        Some(Value::Str(e)) => match e.to_ascii_lowercase().replace('_', "-").as_str() {
            "utf-8" | "utf8" => 1,
            "utf-8-sig" => 2,
            "ascii" | "us-ascii" => 0,
            _ => {
                return Err(format!(
                    "NotImplementedError: open() encoding '{e}' is not supported (UTF-8 / UTF-8-SIG / ASCII only)"
                ))
            }
        },
        Some(_) => return Err("TypeError: open() argument 'encoding' must be str or None".to_string()),
    };
    match get(4, "errors") {
        None | Some(Value::None) => {}
        Some(_) if binary => return Err("ValueError: binary mode doesn't take an errors argument".to_string()),
        Some(Value::Str(s)) if &**s == "strict" => {}
        Some(_) => {
            return Err("NotImplementedError: open() errors= other than 'strict' is not supported".to_string())
        }
    }
    match get(5, "newline") {
        None | Some(Value::None) => {}
        Some(_) if binary => return Err("ValueError: binary mode doesn't take a newline argument".to_string()),
        Some(Value::Str(s)) if s.is_empty() || &**s == "\n" => {}
        Some(Value::Str(s)) if &**s == "\r" || &**s == "\r\n" => {
            return Err(format!(
                "NotImplementedError: open() newline={:?} is not supported (Arrow does not translate newlines)",
                &**s
            ))
        }
        Some(Value::Str(s)) => return Err(format!("ValueError: illegal newline value: {s}")),
        Some(_) => return Err("TypeError: open() argument 'newline' must be str or None".to_string()),
    }
    Ok(Some(PyOpenForm { open_mode, append, binary, enc_int, mode }))
}
