// ops/display.rs — 値の表示・repr 生成: display / display_repr / repr_val。

use {
    std::cell::Cell,
    std::rc::Rc,
    crate::interpreter::{Interpreter, Value},
    crate::thread_stack,
};
use super::*;

/// 深くつながったコレクションの表示のエラー（CPython の文言・open_bugs.md の #59）。
const REPR_TOO_DEEP: &str = "RecursionError: maximum recursion depth exceeded while getting the repr of an object";

thread_local! {
    /// [`Interpreter::display_repr`] が深すぎる値の中を `...` にしたら真（[`Interpreter::display_or_err`] が見る）。
    static CUT_SHORT: Cell<bool> = const { Cell::new(false) };
}

impl Interpreter {
    /// 値を `print()` 出力用の文字列に変換する。
    /// 文字列値はクォートなしでそのまま返す（`display_repr` との違い）。
    ///
    /// - `val`: 表示する値
    ///
    /// 戻り値: 人間が読みやすい表示文字列
    pub(crate) fn display(&self, val: &Value) -> String {
        match val {
            // ⚠ 中身は**未パースのトークン行**なので、そのまま文字列に戻すと
            //   元のソースとは似て非なるものになる。⇒ 行数だけを出す。
            //   `Code` を実行時に表示する場面は展開漏れのときだけなので、これで足りる。
            Value::Code(lines) => format!("<Code: {} line(s)>", lines.len()),
            Value::Meta(m) => format!("<{} {}>", self.type_name(val), m.name),
            // Python と同じ表記（`b'abc\xe9'`）。`print` でも `str()` でも同じ（3-1）。
            Value::Bytes(b) => bytes_repr(b),
            Value::Int(n) => n.to_string(),
            Value::UInt(n) => n.to_string(),
            // CPython の `repr` と同じ（`ops::py_float_repr`・タスク 1-5）。
            Value::Float(f) => super::py_float_repr(*f),
            // CPython の `complex_repr`: 成分は `repr` の書式で `.0` を付けない（`(1+2j)`）。実部が +0 なら
            // 虚部だけで括弧も付けない（`2j`）。虚部は符号を必ず付ける（`(1-0j)`）。
            // ⚠ 以前は成分に `.0` を付け（`(1.0+2.0j)`）、`-0.0` を `0.0` に寄せていた（2.2 の部分的な対応）。
            Value::Complex(re, im) => {
                let im_s = super::py_float_fmt(*im, false);
                if *re == 0.0 && re.is_sign_positive() {
                    format!("{im_s}j")
                } else {
                    let sign = if im_s.starts_with('-') { "" } else { "+" };
                    format!("({}{sign}{im_s}j)", super::py_float_fmt(*re, false))
                }
            }
            Value::Str(s) => s.to_string(),
            Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
            Value::None => "None".to_string(),
            Value::Undefined => "Undefined".to_string(),
            Value::List(items) => {
                let parts: Vec<String> = items
                    .borrow()
                    .iter()
                    .map(|v| self.display_repr(&v))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
            Value::Function(fn_rc) => self.display_function(fn_rc),
            Value::OverloadedFn(fns) => {
                let first = &fns[0];
                let addr = Rc::as_ptr(first) as usize;
                format!(
                    "<function '{}' ({} overloads) at 0x{:x}>",
                    first.name,
                    fns.len(),
                    addr
                )
            }
            Value::Class(c) => format!("<class '{}'>", c.name),
            Value::Instance(i) => self.display_instance(i),
            // 組み込み関数を値として取り出したもの（`repr` / `len` …・タスク 1-7）は CPython と同じ表示。
            Value::Type(name) if !super::typecheck::is_type_value(val) => {
                let name = crate::builtin_names::builtin_instance_base(name).unwrap_or(name);
                format!("<built-in function {name}>")
            }
            Value::Type(name) => format!("<class '{}'>", crate::dep_syntax::without_bound(name)),
            Value::Trait(t) => format!("<trait '{}'>", t.name()),
            Value::Protocol(p) => format!("<protocol '{}'>", p.name()),
            Value::TemplateFn(t) => format!("<template function '{}'>", t.name),
            Value::TemplateClass(t) => format!("<template class '{}'>", t.name),
            Value::GeneratorFn(gf) => format!("<generator function '{}'>", gf.name),
            Value::TemplateGenFn(t) => format!("<template generator function '{}'>", t.name),
            Value::Generator(s) => {
                let state = s.borrow();
                let addr = s.addr();
                let yield_type = if state.values.is_empty() {
                    "Any".to_string()
                } else {
                    self.type_name(&state.values[0]).to_string()
                };
                format!("<generator object[{}] at 0x{:x}>", yield_type, addr)
            }
            Value::Dict(d) => {
                let d = d.borrow();
                if d.is_empty() {
                    "{}".to_string()
                } else {
                    let keys = d.all_keys();
                    let vals = d.all_items();
                    let parts: Vec<String> = keys
                        .iter()
                        .zip(vals.iter())
                        .map(|(k, v)| format!("{}: {}", self.display_repr(k), self.display_repr(v)))
                        .collect();
                    format!("{{{}}}", parts.join(", "))
                }
            }
            Value::Tuple(t) => {
                let vals = t.all_values();
                if vals.len() == 1 {
                    format!("({},)", self.display_repr(&vals[0]))
                } else {
                    let parts: Vec<String> = vals.iter().map(|v| self.display_repr(&v)).collect();
                    format!("({})", parts.join(", "))
                }
            }
            Value::Set(s) => {
                let s = s.borrow();
                if s.is_empty() {
                    "set()".to_string()
                } else {
                    let parts: Vec<String> = s.iter().map(|v| self.display_repr(&v)).collect();
                    format!("{{{}}}", parts.join(", "))
                }
            }
            // CPython の `frozenset({1, 2})` / `frozenset()`（タスク 3-1）。
            Value::FrozenSet(s) => {
                if s.is_empty() {
                    "frozenset()".to_string()
                } else {
                    let parts: Vec<String> = s.iter().map(|v| self.display_repr(&v)).collect();
                    format!("frozenset({{{}}})", parts.join(", "))
                }
            }
            Value::Namespace(ns) => format!("<module '{}'>", ns.name),
            Value::FileObject(fd_rc) => {
                let fd = fd_rc.borrow();
                if fd.is_closed {
                    format!("<FileObject '{}' (closed)>", fd.path)
                } else {
                    format!("<FileObject '{}' pos={}>", fd.path, fd.pointer)
                }
            }
            // ⚠ 評価コアビルドでは `PyObjHandle` が構築不能なのでこのアームへは到達しないが、
            //   **アーム自体は残す**（消すと網羅 match の 2 段強制が崩れる・評価コア切り出し #2）。
            // `print(x)` / `str(x)` は CPython と同じく `str(x)`（`__str__`・例外は文言・numpy の配列は `[1 2]`）。`repr` は
            // `display_repr`（リストの要素など）。⚠ 以前は常に `repr` で、`print(e)` が `ParseFailed('bad')` になっていた
            // （pandas_import_plan.md の 2-1）
            #[cfg(feature = "native")]
            Value::PyObject(h) => crate::interpreter::py_interop::with_py(|py| {
                use pyo3::types::PyAnyMethods;
                h.bind(py)
                    .str()
                    .and_then(|r| r.extract::<String>())
                    .unwrap_or_else(|_| "<PyObject>".to_string())
            }),
            #[cfg(not(feature = "native"))]
            Value::PyObject(_) => "<PyObject>".to_string(),
            Value::NativeFunction(r) => format!("<native function '{}'>", r.fn_name),
            // ⚠ アドレスは出さない（D-3）
            Value::Ptr(p) => p.display(),
            // 境界は `repr`（CPython の `slice('a', 'c', None)`・境界は何でも持てる・pandas_import_plan.md 2-3）
            Value::Slice(s) => {
                let part = |v: &Option<Value>| v.as_ref().map_or_else(|| "None".to_string(), |v| self.display_repr(v));
                format!("slice({}, {}, {})", part(&s.begin), part(&s.end), part(&s.step))
            }
            Value::AsyncManager(rc) => {
                let mgr = rc.borrow();
                format!(
                    "<AsyncManager num_thread={} tasks={}>",
                    mgr.num_thread,
                    mgr.progress.len()
                )
            }
            Value::AsyncStatusVal(s) => s.display_str().to_string(),
            Value::Signal(sig_rc) => {
                let sig = sig_rc.borrow();
                let addr = sig_rc.addr();
                format!("<Signal handlers={} at 0x{:x}>", sig.handlers.len(), addr)
            }
            Value::EventLoop(_) => "<EventLoop>".to_string(),
            Value::CsObject(o) => format!("<CsObject '{}' handle={}>", o.class_name, o.handle),
            Value::JsProcFn(data) => {
                format!("<js function '{}.{}'>", data.module_name, data.fn_name)
            }
            Value::ResultVal { ok, inner } => {
                if *ok {
                    format!("Ok({})", self.display(inner))
                } else {
                    format!("Err({})", self.display(inner))
                }
            }
            Value::FrozenList { state, layout } => {
                let st = state.borrow();
                let parts: Vec<String> = (0..st.len)
                    .map(|i| self.display_repr(&layout.reconstruct_item(&st.data, i)))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
        }
    }

    /// [`Self::display`]（`repr` なら [`Self::display_repr`]）。深すぎて全部を出せなければ、CPython と同じ `RecursionError`。
    pub(super) fn display_or_err(&self, val: &Value, repr: bool) -> Result<String, String> {
        CUT_SHORT.set(false);
        let text = if repr { self.display_repr(val) } else { self.display(val) };
        if CUT_SHORT.get() { Err(REPR_TOO_DEEP.to_string()) } else { Ok(text) }
    }

    /// 関数の表示。
    ///
    /// 束縛メソッド（タスク 1-8）は CPython と同じ形（`<bound method C.m of <C object at 0x..>>`）。
    /// 組み込みの値のメソッド（タスク 1-10）も CPython と同じ形（`<built-in method append of list object at 0x..>`）。
    fn display_function(&self, fn_rc: &crate::interpreter::PtRef<crate::interpreter::FnValue>) -> String {
        if let Some(b) = &fn_rc.bound {
            if let crate::interpreter::value::BoundTarget::Builtin(name) = &b.target {
                let addr = fn_rc.rc().identity_ptr() as usize;
                return format!("<built-in method {name} of {} object at 0x{addr:x}>", self.type_name(&b.receiver));
            }
            let owner = match &b.receiver {
                Value::Instance(i) => i.borrow().class().name.clone(),
                Value::Class(c) => c.name.clone(),
                other => self.type_name(other).to_string(),
            };
            // `getattr` が返す、条件を確かめる入口（dependent_types_plan.md の 3-4）は、元のメソッドの名前で見せる
            let name = fn_rc.name.strip_prefix(crate::dep_syntax::CHECKED).unwrap_or(&fn_rc.name);
            return format!("<bound method {owner}.{name} of {}>", self.display_repr(&b.receiver));
        }
        let addr = fn_rc.addr();
        let sig = format_fn_params(&fn_rc.params); // 具体化の仮引数の型は、内部の綴り（`__mod__.a.Tag`）を持ちうる
        format!("<function '{}'({}) at 0x{:x}>", fn_rc.name, crate::module_path::shown_type(&sig), addr)
    }

    /// インスタンスの表示（例外はメッセージ、ほかは `<C object at 0x..>`。`__str__` は呼ばない）。
    fn display_instance(&self, i: &crate::interpreter::InstRef) -> String {
        let inst = i.borrow();
        // 唯一の値の名前（`Ellipsis` / `NotImplemented`・タスク 6-11 / 6-12）。`str` も `repr` も同じ（CPython と同じ）。
        match inst.class().builtin {
            crate::interpreter::BuiltinClass::Ellipsis => return "Ellipsis".to_string(),
            crate::interpreter::BuiltinClass::NotImplemented => return "NotImplemented".to_string(),
            crate::interpreter::BuiltinClass::Ordinary | crate::interpreter::BuiltinClass::Object => {}
        }
        // 例外はメッセージ（Python の `str(e)` と同じ）。⚠ 以前は `<ValueError object at 0x…>` で、アドレスが
        //   実行のたびに変わった（ffi_value_exchange_plan.md 7-3）。メッセージが無い（`ValueError()`）ときは空文字列。
        // 組み込みの例外の階層（`GeneratorExit` も）は `message` に CPython の `str(e)` が入れてある（タスク 4-2）。
        if Self::in_exception_hierarchy(&inst.class()) || inst.class().is_a("Exception") {
            return exception_message(&inst).map(|m| self.display(&m)).unwrap_or_default();
        }
        let class_name = inst.class().name.clone();
        let addr = i.addr();
        format!("<{} object at 0x{:x}>", class_name, addr)
    }

    /// 値をコレクション内要素の表示用文字列に変換する。
    /// 文字列値は CPython の `repr` の形（`'a'` / `"it's"` / `'a\nb'`・`py_str_repr`・タスク 1-13）、
    /// リストは各要素を再帰的に repr 表示する。
    /// `display` との違い: 文字列値が引用符つきで出力される点。
    ///
    /// - `val`: 表示する値
    ///
    /// 戻り値: repr 形式の表示文字列
    ///
    /// ⚠ エラーを返せないので、スタックの残りが少なくなるまで深い値は中を `...` と出し、[`Self::display_or_err`] に知らせる
    ///   （open_bugs.md の #59）。普通の `repr` / `str` / `print` は [`Self::repr_val`] を通り、`RecursionError` になる。ここに来るのは
    ///   エラーの文言・デバッガの表示と、コンパイル済みのコードの `%`（`display_or_err`）だけ。
    pub(crate) fn display_repr(&self, val: &Value) -> String {
        if thread_stack::nearly_full() {
            CUT_SHORT.set(true);
            return "...".to_string();
        }
        match val {
            Value::Str(s) => super::py_str_repr(s),
            Value::List(items) => {
                let parts: Vec<String> = items
                    .borrow()
                    .iter()
                    .map(|v| self.display_repr(&v))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
            Value::Dict(_) | Value::Tuple(_) | Value::Slice(_) => self.display(val),
            // 組み込みの例外の階層は CPython の `repr(e)`（`ValueError('a', 1)`・タスク 4-2）。
            Value::Instance(i) if Self::in_exception_hierarchy(&i.borrow().class()) => {
                let inst = i.borrow();
                let parts: Vec<String> = match Self::exc_args_of(&inst) {
                    Some(Value::Tuple(t)) => t.values.iter().map(|v| self.display_repr(&v)).collect(),
                    _ => Vec::new(),
                };
                format!("{}({})", inst.class().name, parts.join(", "))
            }
            // 利用者の例外は `MyError('bad value')`（7-3）。メッセージが無ければ `MyError()`
            Value::Instance(i) if i.borrow().class().is_a("Exception") => {
                let inst = i.borrow();
                let message = exception_message(&inst).map(|m| self.display_repr(&m)).unwrap_or_default();
                format!("{}({message})", inst.class().name)
            }
            // CPython のオブジェクトは CPython の `repr`（`print` / `str` の `display` は `str`）
            #[cfg(feature = "native")]
            Value::PyObject(h) => crate::interpreter::py_interop::with_py(|py| {
                use pyo3::types::PyAnyMethods;
                h.bind(py)
                    .repr()
                    .and_then(|r| r.extract::<String>())
                    .unwrap_or_else(|_| "<PyObject>".to_string())
            }),
            _ => self.display(val),
        }
    }

    /// `repr(val)` の実装。ユーザー定義 `__repr__` メソッドを呼び出し、
    /// 定義されていない場合はデフォルトの repr 文字列を返す。
    /// コレクション内のインスタンスに対しても再帰的に `__repr__` を呼び出す。
    ///
    /// 戻り値: `Ok(String)` — repr 文字列。`Err(message)` — `__repr__` 内でエラーが発生した場合。
    ///
    /// ⚠ 深くつながったコレクションは、スタックの残りが少なくなったら CPython と同じ `RecursionError`（open_bugs.md の #59。
    ///   深さの限りは CPython〔再帰の上限の 1000〕より大きい）。
    pub(crate) fn repr_val(&mut self, val: &Value) -> Result<String, String> {
        if thread_stack::nearly_full() {
            return Err(REPR_TOO_DEEP.to_string());
        }
        match val {
            // コレクション: 各要素に repr_val を再帰適用
            Value::List(items) => {
                let items_clone: Vec<Value> = items.borrow().to_vec();
                let parts: Result<Vec<String>, _> =
                    items_clone.iter().map(|v| self.repr_val(v)).collect();
                Ok(format!("[{}]", parts?.join(", ")))
            }
            Value::Dict(d) => {
                let (keys, vals) = {
                    let db = d.borrow();
                    (db.all_keys(), db.all_items())
                };
                if keys.is_empty() {
                    return Ok("{}".to_string());
                }
                let mut parts = Vec::new();
                for (k, v) in keys.iter().zip(vals.iter()) {
                    let kr = self.repr_val(k)?;
                    let vr = self.repr_val(v)?;
                    parts.push(format!("{kr}: {vr}"));
                }
                Ok(format!("{{{}}}", parts.join(", ")))
            }
            Value::Tuple(t) => {
                let vals = t.all_values().to_vec();
                if vals.len() == 1 {
                    let r = self.repr_val(&vals[0])?;
                    Ok(format!("({r},)"))
                } else {
                    let parts: Result<Vec<String>, _> =
                        vals.iter().map(|v| self.repr_val(v)).collect();
                    Ok(format!("({})", parts?.join(", ")))
                }
            }
            Value::Set(s) => {
                let items_clone: Vec<Value> = s.borrow().to_vec();
                if items_clone.is_empty() {
                    return Ok("set()".to_string());
                }
                let parts: Result<Vec<String>, _> =
                    items_clone.iter().map(|v| self.repr_val(v)).collect();
                Ok(format!("{{{}}}", parts?.join(", ")))
            }
            Value::FrozenSet(s) => {
                if s.is_empty() {
                    return Ok("frozenset()".to_string());
                }
                let items = s.clone();
                let parts: Result<Vec<String>, _> = items.iter().map(|v| self.repr_val(v)).collect();
                Ok(format!("frozenset({{{}}})", parts?.join(", ")))
            }
            // インスタンス: new_type_base または __repr__ を優先して使用
            Value::Instance(inst_rc) => {
                let class = inst_rc.borrow().class().clone();

                // new_type でプリミティブを基底とする場合: ClassName(repr_of_value)
                if let Some(ref base) = class.new_type_base {
                    if matches!(base.as_str(), "int" | "float" | "str" | "bool" | "uint") {
                        let inner_val = {
                            let b = inst_rc.borrow();
                            b.class().field_index.get("value").and_then(|&idx| b.field_value(idx))
                        };
                        if let Some(v) = inner_val {
                            let inner = self.repr_val(&v)?;
                            return Ok(format!("{}({})", class.name, inner));
                        }
                    }
                }

                // ユーザー定義 __repr__ を呼び出す
                if class.methods.contains_key("__repr__") {
                    let result = self.eval_method_call_evaled(val.clone(), "__repr__", vec![])?;
                    return match result {
                        Value::Str(s) => Ok(s.to_string()),
                        other => Ok(self.display(&other)),
                    };
                }

                // 組み込みの例外の階層は CPython の `repr(e)`（`ValueError('a', 1)`・タスク 4-2）。
                if Self::in_exception_hierarchy(&class) {
                    let args = Self::exc_args_of(&inst_rc.borrow());
                    let parts: Vec<String> = match args {
                        Some(Value::Tuple(t)) => {
                            t.values.iter().map(|v| self.repr_val(v)).collect::<Result<_, _>>()?
                        }
                        _ => Vec::new(),
                    };
                    return Ok(format!("{}({})", class.name, parts.join(", ")));
                }

                // 利用者の例外は `MyError('bad value')`（7-3）、ほかは <ClassName object at 0xADDR>
                Ok(self.display_repr(val))
            }
            // その他の型はデフォルト表示
            _ => Ok(self.display_repr(val)),
        }
    }

}

/// 例外のメッセージ（`message` スロット・7-3）。まだ入っていなければ `None`。
fn exception_message(inst: &crate::interpreter::InstanceData) -> Option<Value> {
    let idx = *inst.class().field_index.get("message")?;
    inst.field_value(idx)
}

/// バイト列の表記（Python の `repr(bytes)` と同じ・3-1）。印字できる ASCII はそのまま、`\` と引用符はエスケープ、
/// タブ・改行・復帰は `\t` `\n` `\r`、それ以外は `\xNN`。`'` を含み `"` を含まないときだけ `"` で囲む。
pub(crate) fn bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') { '"' } else { '\'' };
    let mut out = String::with_capacity(b.len() + 3);
    out.push('b');
    out.push(quote);
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            c if c as char == quote => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(c as char),
            c => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out.push(quote);
    out
}
