// interpreter/py_interop/errors.rs — Python の例外と Arrow の例外の橋渡し。

use super::*;

// ---------------------------------------------------------------------------
// 呼び出しヘルパー
// ---------------------------------------------------------------------------

/// Arrow の値を Python へ渡せなかった（`ar_to_py`・ffi_value_exchange_plan.md 7-24）。Arrow 側の型のエラーなので
/// `TypeError`（`PyErr` の表記 `TypeError: cannot pass an Arrow value of type 'Point' to Python` のまま）。
/// ⚠ Python が投げた例外（[`python_raised`]）と分ける。以前はどちらも呼び出しの種類の例外（`RuntimeError: Python call
///   failed: TypeError: …`）に包まれていた
pub(super) fn arrow_side(e: PyErr) -> String {
    e.to_string()
}

/// Python が投げた例外（pandas_import_plan.md の 2-1）。文言は CPython のトレースバックの最後の行と同じ
/// （`ValueError: bad`・Python で定義したクラスは `pandas.errors.ParserError: bad`）。
///
/// 例外のオブジェクトは [`RAISED`] に控え、`try` が捕まえるときに [`take_python_exception`] が Arrow の例外の値にする:
/// - 組み込みの例外（`__module__` が `builtins` で、Arrow が同じ名前の例外を持つ）は**同じ名前の Arrow の例外**。`args` は
///   Python の `args` を Arrow の値にしたもの（`KeyError` のキー・`OSError` の `errno` … も CPython と同じ）
/// - Python で定義した例外（と Arrow の持たない組み込みの例外）は **CPython のオブジェクトのまま**。`except m.Err:` は
///   CPython の `isinstance` で、`except ValueError:` / `except Exception:` は CPython の組み込みのクラスとの `isinstance`
///   で捕まる（`Interpreter::vm_exc_matches`）。属性（`e.args`・利用者のスロット）は CPython から読む
///
/// どれも Python の中の枠（[`traceback_frames`]）を持つ（open_bugs.md の #13・2026-12-23。以前は Arrow の側の枠だけで、Python のどの行で
/// 起きたかが出なかった）。
///
/// ⚠ 以前（7-24）は C# / JS と同じく `ForeignError: ValueError: bad` で、`except ValueError:` で捕まらなかった。
pub(super) fn python_raised(e: PyErr) -> String {
    with_py(|py| {
        let value = e.value_bound(py).clone();
        // Arrow の関数（2-5）が投げた例外が Python の中を通って戻ってきた: 元の Arrow の例外（文言も元のまま）
        let back = ARROW_RAISED.with(|r| {
            let mut r = r.borrow_mut();
            let pos = r.iter().position(|s| s.exc.as_ptr() == value.as_ptr());
            pos.map(|i| r.remove(i))
        });
        if let Some(ArrowStash { text, raised, traceback_len, .. }) = back {
            if let Some(mut raised) = raised {
                raised.frames.extend(traceback_frames(py, &e, traceback_len));
                RAISED.with(|r| *r.borrow_mut() = Some((text.clone(), PyRaised::Arrow(raised))));
            }
            return text;
        }
        let frames = traceback_frames(py, &e, 0);
        let text = exception_line(&value);
        let ty = value.get_type();
        let name = ty.qualname().map(|s| s.to_string()).unwrap_or_default();
        let module = ty.getattr("__module__").ok().and_then(|m| m.extract::<String>().ok()).unwrap_or_default();
        let builtin = module == "builtins"
            && crate::interpreter::built_in_types::builtin_exception_of(&name) == Some(name.as_str());
        let raised = if builtin {
            let args = value
                .getattr("args")
                .ok()
                .and_then(|a| a.iter().ok().map(|it| it.filter_map(|x| x.ok()).map(|x| py_to_tl(py, &x)).collect()))
                .unwrap_or_default();
            PyRaised::Builtin(args, frames)
        } else {
            PyRaised::Object(PyObjHandle::from_bound(&value), frames)
        };
        RAISED.with(|r| *r.borrow_mut() = Some((text.clone(), raised)));
        text
    })
}

/// CPython のトレースバック `e.__traceback__` の段の数。
pub(super) fn traceback_len(py: Python<'_>, e: &PyErr) -> usize {
    traceback_steps(py, e).len()
}

/// CPython のトレースバックの段（外側から）。
fn traceback_steps<'py>(py: Python<'py>, e: &PyErr) -> Vec<Bound<'py, PyAny>> {
    let mut steps = Vec::new();
    let mut next = e.traceback_bound(py).map(|t| t.into_any());
    while let Some(tb) = next {
        next = tb.getattr("tb_next").ok().filter(|t| !t.is_none());
        steps.push(tb);
    }
    steps
}

/// Python が投げた例外 `e` のトレースバックを、Arrow の枠にしたもの（内側から・[`crate::interpreter::RaisedError::frames`] と同じ順）。
/// `inner` は、もう Arrow の枠の側にある内側の段の数（Arrow を通ってきた例外・[`ArrowStash::traceback_len`]）で、除く。
/// CPython は外側の段を先頭に足していくので、新しい段は先頭から数えられる。
/// 列は CPython の表示と同じく持たない（`col` が 0）。文脈の行も無い（Arrow のソースではない）。
/// ⚠ 利用者のコードでない段は除く: `import` の仕組み（`<frozen importlib._bootstrap>`）、Arrow のインスタンスの包みの型
///   （`arrow_objects.rs` の `PROXY_FACTORY`）、Python を呼ぶときに挟む `lambda`（`calls.rs` の `trampoline`・仮引数の名前で見分ける）。
fn traceback_frames(py: Python<'_>, e: &PyErr, inner: usize) -> Vec<crate::interpreter::StackFrame> {
    let steps = traceback_steps(py, e);
    let new = steps.len().saturating_sub(inner);
    let frame = |tb: &Bound<'_, PyAny>| -> PyResult<Option<crate::interpreter::StackFrame>> {
        let code = tb.getattr("tb_frame")?.getattr("f_code")?;
        let file: String = code.getattr("co_filename")?.extract()?;
        let is_trampoline = || -> PyResult<bool> {
            Ok(file == "<string>" && code.getattr("co_varnames")?.extract::<Vec<String>>()?.first().is_some_and(|v| v == BOX))
        };
        if file.starts_with("<frozen ") || file == PROXY_FACTORY_FILE || is_trampoline()? {
            return Ok(None);
        }
        Ok(Some(crate::interpreter::StackFrame {
            file: file.into(),
            // 位置の無い命令では `None`（CPython も `None` と出す）
            line: tb.getattr("tb_lineno")?.extract::<Option<usize>>()?.unwrap_or(0),
            col: 0,
            fn_name: code.getattr("co_name")?.extract()?,
            context: "".into(),
        }))
    };
    // 段を読めないこと（属性の型が違う）は CPython では起きない。起きたら、その段だけを飛ばす（エラーの報告の途中で別のエラーにしない）
    steps[..new].iter().rev().filter_map(|tb| frame(tb).ok().flatten()).collect()
}

/// 例外のオブジェクトの、CPython のトレースバックの最後の行（組み込みのクラスはモジュールを付けない・`str(e)` が空なら名前だけ）。
pub(super) fn exception_line(value: &Bound<'_, PyAny>) -> String {
    let ty = value.get_type();
    let name = ty.qualname().map(|s| s.to_string()).unwrap_or_else(|_| "Exception".to_string());
    let module = ty.getattr("__module__").ok().and_then(|m| m.extract::<String>().ok()).unwrap_or_default();
    let message = value.str().map(|s| s.to_string()).unwrap_or_default();
    let shown = if module == "builtins" || module.is_empty() { name } else { format!("{module}.{name}") };
    if message.is_empty() { shown } else { format!("{shown}: {message}") }
}

/// Python が投げた例外を Arrow の例外の値にするための控え（[`python_raised`]）。
pub enum PyRaised {
    /// 組み込みの例外: 同じ名前の Arrow の例外にする。中身は `args`（Arrow の値）と Python の中の枠
    Builtin(Vec<Value>, Vec<crate::interpreter::StackFrame>),
    /// Python で定義した例外: CPython のオブジェクトのまま。と、Python の中の枠
    Object(PyObjHandle, Vec<crate::interpreter::StackFrame>),
    /// Arrow の関数（2-5）が投げ、Python の中を通って戻ってきた Arrow の例外: 元の値のまま（通ってきた Python の枠を足してある）
    Arrow(crate::interpreter::RaisedError),
}

thread_local! {
    /// 最後に Python が投げた例外（文言, 控え）。⚠ 文言が一致するときだけ取り出す（別のエラーの控えを拾わない・
    /// `Interpreter::error_args` と同じ）。
    static RAISED: RefCell<Option<(String, PyRaised)>> = const { RefCell::new(None) };
}

/// 文言 `msg` のエラーが Python の投げた例外なら、その控え（[`python_raised`]）を取り出す。
/// `Interpreter::make_internal_raised_error` が `try` で捕まえるときに呼ぶ。
pub fn take_python_exception(msg: &str) -> Option<PyRaised> {
    RAISED.with(|r| {
        let mut r = r.borrow_mut();
        match r.as_ref() {
            Some((text, _)) if text == msg => r.take().map(|(_, raised)| raised),
            _ => None,
        }
    })
}

/// CPython の例外のオブジェクト `h` が、組み込みの例外のクラス `type_name`（`ValueError` / `Exception` …）の
/// インスタンスか（CPython の `isinstance`・`except ValueError:` で Python で定義した例外を捕まえる・2-1）。
/// `type_name` が CPython の組み込みの例外でなければ偽（Arrow で定義したクラスは CPython のオブジェクトと関係が無い）。
pub fn py_exception_is(h: &PyObjHandle, type_name: &str) -> bool {
    with_py(|py| {
        let Ok(builtins) = py.import_bound("builtins") else { return false };
        let Ok(cls) = builtins.getattr(type_name) else { return false };
        let Ok(cls) = cls.downcast_into::<pyo3::types::PyType>() else { return false };
        cls.is_subclass_of::<pyo3::exceptions::PyBaseException>().unwrap_or(false)
            && h.bind(py).is_instance(&cls).unwrap_or(false)
    })
}

/// CPython のオブジェクトの型の名前（`frames.Frame`・組み込みの型はモジュールを付けない・エラーの文言用・D-11）。
pub fn py_type_name(h: &PyObjHandle) -> String {
    with_py(|py| py_type_name_of(&h.bind(py)))
}

/// CPython の例外のオブジェクトの、トレースバックの最後の行（`pkg.MyErr: bad`・[`python_raised`] と同じ形）。
pub fn py_exception_line(h: &PyObjHandle) -> String {
    with_py(|py| exception_line(&h.bind(py).to_owned()))
}
