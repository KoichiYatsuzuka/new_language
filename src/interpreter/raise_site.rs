// raise_site.rs — 送出の箇所の文字列と、送出した例外の組み立て（object_memory_plan.md D-20・3-20 の ⅷ）。
//
// `raise <値>` は、例外のインスタンスへ位置のフィールド（`file` / `line` / `col` / `code_context`）を書き、送出の箇所の枠を 1 つ持つ
// `RaisedError` を組む。ツリーウォーク・VM（`Interpreter::build_raised_error`）と、生成コードの `raise`（実行時のエントリ 17 `raise_at`）が
// 同じ [`build_raised_error`] を使う。違うのは関数の名前の出どころだけ（インタープリターは今の呼び出しの名前、生成コードはコンパイル時に
// 決めた関数の名前）。
// 評価コア（`native` なし）でも VM が使うので、`native_api` の外に置く。
//
// ⚠ 以前は文脈の行（ソースのコピー）と覚えが `Interpreter` のスロット（`raise_texts`）で、生成コードの `raise` は受け取るとき
//   （`vm_raise`）にインタープリターを引いていた。インタープリターなしで動く実行時（D-18）が組めるよう、スレッドの状態にした。
// ⚠ スレッドに 1 つ（以前はインタープリターごと）。ソースを登録するのは最上位のインタープリター（`main.rs`・REPL）だけなので、
//   違うのは同じスレッドの入れ子のインタープリター（`meta` の展開など）の送出が、登録したソースの文脈を持つようになることだけ。
//   タスクのスレッドは以前と同じく何も登録しない（文脈は空）。
//
// 中身:
// - [`add_source`]: ファイルのソースを登録する（同じ名前は置き換え、覚えを捨てる）
// - [`site_texts`]: 箇所のファイル名の値と前後の 5 行（ファイル・行ごとに 1 度だけ作って共有する）
// - [`build_raised_error`]: 例外の値に位置を書き、`RaisedError` を組む
// - [`register_builtin_exception`] / [`builtin_exception_value`]: 組み込みの例外のクラスを覚え、実行時のエラー（ゼロ除算・int の溢れ・
//   typed 変種のエラー）を生成コードが捕まえたときに、インタープリターを引かずに例外のオブジェクトを作る（3-20 の ⅸ）

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use crate::interpreter::{ClassValue, PtRef, RaisedError, StackFrame, Value};
use crate::shared_text::SharedText;
use crate::token::Span;

/// 登録したソースと、送出の箇所の文字列の覚え（スレッドごと・[`SITES`]）。
///
/// - `lines`: ファイル名 → ソースの行
/// - `texts`: ファイル名 → （ファイル名の値, 行 → 前後の 5 行）（speed_plan.md 2-28）
#[derive(Default)]
struct SiteTexts {
    lines: HashMap<String, Vec<String>>,
    texts: HashMap<Arc<str>, (Value, HashMap<usize, SharedText>)>,
}

thread_local! {
    static SITES: RefCell<SiteTexts> = RefCell::new(SiteTexts::default());
    /// 組み込みの例外のクラス（名前 → クラス・[`register_builtin_exception`]）。スレッドで最初に作ったインタープリターのもの。
    static BUILTIN_EXCEPTIONS: RefCell<HashMap<&'static str, PtRef<ClassValue>>> = RefCell::new(HashMap::new());
}

/// 組み込みの例外のクラス `cls`（名前 `name`・`type_check::names::BUILTIN_EXCEPTIONS` の 1 つ）を覚える。インタープリターが大域に
/// 登録するとき（`built_in_types.rs`）に呼ぶ。同じ名前を覚えていれば何もしない（入れ子のインタープリターも同じクラスの型記述子を持つので、
/// `except` / `is` は型記述子で照らし、どのインタープリターのものでも同じに扱われる）。
pub(crate) fn register_builtin_exception(name: &'static str, cls: &PtRef<ClassValue>) {
    BUILTIN_EXCEPTIONS.with(|b| {
        b.borrow_mut().entry(name).or_insert_with(|| cls.clone());
    });
}

/// 組み込みの例外 `name` の新しいオブジェクト（文言 `message`・`args` は文言 1 つの組〔空なら空の組〕・位置のフィールドは既定・タスク 4-2）。
/// インタープリターのエラーを例外にするとき（`make_internal_raised_error`）の、送出の場が `args` を添えなかったときと同じオブジェクト。
/// 例外にしない名前（`SyntaxError` の系統・`builtin_exception_of`）と、このスレッドが覚えていない名前は `None`（呼ぶ側はインタープリターの
/// 経路へ回す）。
///
/// 例: `builtin_exception_value("ZeroDivisionError", "division by zero")`
pub(crate) fn builtin_exception_value(name: &str, message: &str) -> Option<Value> {
    if crate::interpreter::built_in_types::builtin_exception_of(name) != Some(name) {
        return None;
    }
    let cls = BUILTIN_EXCEPTIONS.with(|b| b.borrow().get(name).cloned())?;
    let args = if message.is_empty() { Vec::new() } else { vec![Value::str(message)] };
    let args = Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(args)));
    let data = crate::interpreter::exceptions::new_exception_data(&cls, message.to_string(), args);
    Some(Value::Instance(crate::interpreter::InstRef::new(data)))
}

/// ファイル `filename` のソース `content` を登録する（トレースバックと例外の `code_context` の文脈の行）。同じ名前で登録し直すと
/// （REPL のブロックごと）、その名前の覚えも捨てる。
///
/// 例: `raise_site::add_source("main.ar", src)`
pub(crate) fn add_source(filename: &str, content: &str) {
    let lines: Vec<String> = content.lines().map(str::to_string).collect();
    SITES.with(|s| {
        let mut st = s.borrow_mut();
        st.lines.insert(filename.to_string(), lines);
        st.texts.remove(filename);
    });
}

/// 送出の箇所 `span` のファイル名の値と、前後の 5 行（登録していないファイルなら空）。ファイル・行ごとに 1 度だけ作って共有する
/// （speed_plan.md 2-28・⚠ 以前は送出のたびにファイル名を 3 回・文脈を 3 回作っていた）。
pub(crate) fn site_texts(span: &Span) -> (Value, SharedText) {
    SITES.with(|s| {
        let st = &mut *s.borrow_mut();
        let entry = match st.texts.get_mut(&*span.file) {
            Some(e) => e,
            None => st.texts.entry(span.file.clone()).or_insert_with(|| (Value::str(&*span.file), Default::default())),
        };
        let file = entry.0.clone();
        let context = match entry.1.get(&span.line) {
            Some(c) => c.clone(),
            None => {
                let c: SharedText = context_lines(&st.lines, &span.file, span.line, 5).into();
                entry.1.insert(span.line, c.clone());
                c
            }
        };
        (file, context)
    })
}

/// 登録したソースの `line`（1 始まり）の前後 `n` 行以内（`\n` 区切り）。ファイルが無い・行が 0 なら空。
fn context_lines(lines: &HashMap<String, Vec<String>>, file: &str, line: usize, n: usize) -> String {
    let Some(lines) = lines.get(file) else { return String::new() };
    if line == 0 || lines.is_empty() {
        return String::new();
    }
    let half = n / 2;
    // 0 始まりに直し、前後に余白を取って範囲を決める
    let start = line.saturating_sub(half + 1);
    let end = (line + half).min(lines.len());
    lines[start..end].join("\n")
}

/// `raise <値>` の値 `exc_val` と位置 `span` から [`RaisedError`] を組む — **唯一の実装**（#77）。`fn_name` は送出した関数の名前。
///
/// ① 例外のインスタンスへ `file` / `line` / `col` / `code_context` を直接書き込み（⚠ 書き換える: 同じインスタンスを持つほかの変数
/// からも見える）、② 送出の箇所の [`StackFrame`] を 1 つ持つ `RaisedError` を返す。
///
/// ⚠⚠ #77 以前は `exec_raise`（ツリーウォーク）と `vm_raise`（VM）に同じ 40 行が書かれていた。経路で違ってよいのは「組んだ結果を
/// どう返すか」と関数の名前の出どころだけ。
///
/// 例: `build_raised_error(v, &span, "parse")`
pub(crate) fn build_raised_error(exc_val: Value, span: &Span, fn_name: &str) -> RaisedError {
    let (file, context) = site_texts(span);
    if let Value::Instance(ref inst_rc) = exc_val {
        let cls = inst_rc.borrow().class().clone();
        let slots = cls.slots();
        let mut inst = inst_rc.borrow_mut();
        for (idxs, val) in [
            (&slots.file, &file),
            (&slots.line, &Value::Int(span.line as i64)),
            (&slots.col, &Value::Int(span.col as i64)),
            (&slots.code_context, &Value::Str(context.clone())),
        ] {
            for &idx in idxs {
                if slots.exc_trusted {
                    inst.store_field_trusted(idx, val.clone(), false);
                } else {
                    inst.store_field(idx, val.clone(), false);
                }
            }
        }
    }
    RaisedError {
        exception: exc_val,
        frames: vec![StackFrame {
            file: span.file.clone(),
            line: span.line,
            col: span.col,
            fn_name: fn_name.to_string(),
            context,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(file: &str, line: usize) -> Span {
        Span { file: file.into(), line, col: 1 }
    }

    /// 登録したソースの前後の行を返し、登録し直すと覚えを捨てる。登録していないファイルは空。
    #[test]
    fn site_texts_read_the_registered_source_and_forget_it_on_reregistration() {
        add_source("<site_test>", "a\nb\nc\nd\ne\nf");
        assert_eq!(&*site_texts(&span("<site_test>", 3)).1, "a\nb\nc\nd\ne");
        add_source("<site_test>", "x\ny");
        assert_eq!(&*site_texts(&span("<site_test>", 1)).1, "x\ny");
        assert_eq!(&*site_texts(&span("<site_test_none>", 1)).1, "");
        // 送出の枠は渡した関数の名前を持つ
        let r = build_raised_error(Value::None, &span("<site_test>", 2), "f");
        assert_eq!((r.frames[0].fn_name.as_str(), r.frames[0].line), ("f", 2));
    }
}
