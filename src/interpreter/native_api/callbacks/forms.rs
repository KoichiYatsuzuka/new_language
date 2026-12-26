// callbacks/forms.rs — 生成コードに専用の経路が無い形を走らせるコールバック（full_compile_plan.md 5-6・D-13）。
//
// 形の種類は `arc_format` の `FORM_*`。生成コード（`llvm_codegen/forms.rs`）が、部分の式を VM と同じ順に評価して並べて渡す。ここは VM の命令
// （`Op::Cast` / `Op::MustBe` / `Op::CallKw` …）と同じ関数を呼ぶだけで、意味を持たない。

use super::*;
use crate::arc_format as code;
use crate::interpreter::Interpreter;

/// 評価済みの引数 1 つ: 名前・値・`mut` の値か。
type Evaled = (Option<String>, Value, bool);

/// 文字列の部分の区切り（`llvm_codegen/forms.rs` の `PART` / `ITEM` と同じ）。
const PART: char = '\x1e';
const ITEM: char = '\x1f';

/// `value_form` / `call_form` の本体。引数は表の宣言（`ArCallbacks::value_form`）のとおり。
#[allow(clippy::too_many_arguments)]
pub(super) extern "C-unwind" fn ar_form(
    form: i32,
    aux: i32,
    text_ptr: *const u8,
    text_len: i32,
    args: *const ArArg,
    n: i32,
    mut_mask: u32,
    fresh: u32,
) -> i64 {
    let Some(text) = native_str(text_ptr, text_len, "the text of a form") else { return TL_NONE };
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err {
        return TL_NONE;
    }
    if interp_ptr.is_null() {
        set_native_error("NativeError: interpreter not set (a form of compiled code)".to_string());
        return TL_NONE;
    }
    // SAFETY: 生成コードが並べた `n` 個
    let args = if n <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(args, n as usize) } };
    let vals: Vec<Value> = args
        .iter()
        .enumerate()
        .map(|(i, a)| ar_arg_value(a, fresh & 1u32.checked_shl(i as u32 + 1).unwrap_or(0) != 0))
        .collect();
    // SAFETY: 生成コードを呼んだインタープリター
    let interp = unsafe { &mut *interp_ptr };
    let r = if form >= code::FORM_FIRST_CALL {
        call_form(interp, form, aux, text, vals, mut_mask)
    } else {
        value_form(interp, form, aux, text, vals)
    };
    match r {
        Ok(v) => push_handle(v),
        Err(e) => {
            set_native_error(e);
            TL_NONE
        }
    }
}

/// 渡された値の数が種類と合わない（生成コードの誤り）。
fn bad_form(form: i32, n: usize) -> String {
    format!("NativeError: form {form} from compiled code cannot take {n} value(s)")
}

/// 値の並びを決まった数の配列にする。
fn exactly<const N: usize>(form: i32, vals: Vec<Value>) -> Result<[Value; N], String> {
    let n = vals.len();
    vals.try_into().map_err(|_| bad_form(form, n))
}

/// `Self` のクラス: メソッドの `self` ならそのクラス、クラスの値（`llvm_codegen/self_class.rs` の束縛）ならそれ。
fn class_of(v: &Value) -> Result<std::rc::Rc<crate::interpreter::ClassValue>, String> {
    match v {
        Value::Instance(inst) => Ok(inst.borrow().class().clone()),
        Value::Class(c) => Ok(c.rc().clone()),
        _ => Err("NameError: 'Self' is not defined".to_string()),
    }
}

/// 型の名前を引く形の値（1 つ目）と、`Self` のクラス（型が `Self` を含むときの 2 つ目）で `run` を走らせる。クラスがあれば、その文脈で引く。
fn with_self_class(
    interp: &mut Interpreter,
    form: i32,
    mut vals: Vec<Value>,
    run: impl FnOnce(&mut Interpreter, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let class = if vals.len() == 2 { vals.pop().map(|c| class_of(&c)).transpose()? } else { None };
    let [v] = exactly(form, vals)?;
    let Some(class) = class else { return run(interp, v) };
    let prev = interp.enter_class(Some(class));
    let out = run(interp, v);
    interp.leave_class(prev);
    out
}

/// 値の形。`aux` と `text` の意味は `arc_format` の `FORM_*` のとおり。
fn value_form(interp: &mut Interpreter, form: i32, aux: i32, text: &str, vals: Vec<Value>) -> Result<Value, String> {
    match form {
        code::FORM_CAST => {
            with_self_class(interp, form, vals, |interp, v| interp.call_from_compiled(|me| me.eval_cast_evaled(v, text)))
        }
        code::FORM_MUSTBE => {
            let (guard, at) = text.split_once(ITEM).ok_or_else(|| bad_form(form, 1))?;
            with_self_class(interp, form, vals, |interp, v| interp.mustbe_check(v, guard, &at))
        }
        code::FORM_UNDEFINED => Ok(Value::Undefined),
        code::FORM_IMAGINARY => match exactly(form, vals)? {
            [Value::Float(f)] => Ok(Value::Complex(0.0, f)),
            [_] => Err(bad_form(form, 1)),
        },
        code::FORM_SLICE => {
            let [begin, end, step] = exactly(form, vals)?;
            interp.slice_from_values(begin, end, step)
        }
        code::FORM_SEQ_EXTEND => {
            let [acc, src] = exactly(form, vals)?;
            interp.call_from_compiled(|me| me.vm_seq_extend(&acc, src))?;
            Ok(acc)
        }
        code::FORM_DICT_MERGE => {
            let [acc, src] = exactly(form, vals)?;
            interp.call_from_compiled(|me| me.vm_dict_merge(&acc, src))?;
            Ok(acc)
        }
        code::FORM_SEQ_FINISH => {
            let [acc] = exactly(form, vals)?;
            // 数の下の 8 ビットが容器の種類、その上が要素の配列の種類
            let (kind, elem) = ((aux & 0xff) as u8, crate::ast::ListElemKind::from_u8((aux >> 8) as u8));
            let made = if kind == 3 { acc } else { interp.call_from_compiled(|me| me.vm_seq_finish(acc, kind))? };
            match &made {
                Value::List(l) => l.borrow_mut().pack(elem),
                Value::Dict(d) => d.borrow_mut().pack_values(elem),
                _ => {}
            }
            Ok(made)
        }
        code::FORM_SELF_CLASS => {
            // `static fn` の本体は値を渡さない: 名前による呼び出しが作った文脈から読む（直接は呼ばない・`llvm_codegen/class_fns.rs`）
            if vals.is_empty() {
                return interp.class_context().map(Value::class).ok_or_else(|| "NameError: name 'Self' is not defined".to_string());
            }
            let [this] = exactly(form, vals)?;
            class_of(&this).map(Value::class)
        }
        code::FORM_IS_SELF => {
            // 文字列が空なのは、以前の版で作った `.arc`（型は `Self` だけだった）
            let t = if text.is_empty() { "Self" } else { text };
            with_self_class(interp, form, vals, |interp, v| Ok(Value::Bool(interp.value_is_type(&v, t) != (aux != 0))))
        }
        code::FORM_RESULT_INNER => {
            let [v] = exactly(form, vals)?;
            interp.result_inner(v, aux != 0)
        }
        code::FORM_AS_BASE => {
            let [v] = exactly(form, vals)?;
            interp.new_type_value(v, u8::try_from(aux).map_err(|_| bad_form(form, 1))?)
        }
        code::FORM_MAYBE_BASE => {
            let [v] = exactly(form, vals)?;
            interp.new_type_as_base(v, text)
        }
        code::FORM_UINT_TO_INT => {
            let [v] = exactly(form, vals)?;
            interp.uint_to_int(v)
        }
        code::FORM_SUBSCRIBE => {
            let [source, handler] = exactly(form, vals)?;
            interp.event_subscribe_evaled(source, handler, aux & 1 != 0, aux & 2 != 0).map(|_| Value::None)
        }
        code::FORM_UNSUBSCRIBE => {
            let [source, handler] = exactly(form, vals)?;
            interp.event_unsubscribe_evaled(source, handler).map(|_| Value::None)
        }
        code::FORM_ENUM => {
            let n = vals.len();
            let mut parts = text.split(ITEM);
            let name = parts.next().unwrap_or_default();
            let mut vals = vals.into_iter();
            let mut variants = Vec::new();
            for p in parts {
                variants.push(match p.strip_suffix('=') {
                    Some(v) => (v, Some(vals.next().ok_or_else(|| bad_form(form, n))?)),
                    None => (p, None),
                });
            }
            match vals.next() {
                None => interp.call_from_compiled(|me| me.vm_enum_def(name, variants)),
                Some(_) => Err(bad_form(form, n)),
            }
        }
        _ => Err(format!("NativeError: unknown form {form} from compiled code")),
    }
}

/// 呼び出しの形。`text` は「引数の名前の並び・外部言語の戻り値の照合の情報・付け足し」。
fn call_form(interp: &mut Interpreter, form: i32, aux: i32, text: &str, vals: Vec<Value>, mut_mask: u32) -> Result<Value, String> {
    let bad = || format!("NativeError: malformed call form from compiled code: {text:?}");
    let mut parts = text.splitn(3, PART);
    let (Some(names), Some(info), Some(extra)) = (parts.next(), parts.next(), parts.next()) else { return Err(bad()) };
    let info = Some(info).filter(|i| !i.is_empty());
    let mut vals = vals.into_iter();
    // 引数の前の値（組み込みは名前で渡すので無い）
    let head = if form == code::FORM_BUILTIN { None } else { Some(vals.next().ok_or_else(bad)?) };
    let first = usize::from(head.is_some());
    // 名前の並びが空なら、全部が位置引数
    let mut names = (!names.is_empty()).then(|| names.split(ITEM));
    let mut evaled: Vec<Evaled> = Vec::with_capacity(vals.len());
    for (i, v) in vals.enumerate() {
        let name = match &mut names {
            Some(ns) => ns.next().ok_or_else(bad)?,
            None => "",
        };
        evaled.push(((!name.is_empty()).then(|| name.to_string()), v, mask_arg_is_mut(mut_mask, i + first)));
    }
    if names.is_some_and(|mut ns| ns.next().is_some()) {
        return Err(bad());
    }
    let recv_mut = mask_arg_is_mut(mut_mask, 0);
    // `*xs` / `**d` の印を、位置引数・名前つき引数に広げる（VM の `Op::CallKw` と同じ）
    let expand = |interp: &mut Interpreter, evaled| interp.call_from_compiled(|me| me.expand_spread_args(evaled));
    match (form, head) {
        (code::FORM_CALL, Some(callee)) => {
            let evaled = expand(interp, evaled)?;
            interp.check_let_args(&callee, &evaled)?;
            let c_fn = match &callee {
                Value::NativeFunction(f) if aux != 0 && f.has_writeback() => Some(f.clone()),
                _ => None,
            };
            with_written(interp, aux as u32, c_fn, evaled, |interp, evaled| call_value_checked(interp, callee, evaled, info))
        }
        (code::FORM_METHOD, Some(obj)) => {
            let evaled = expand(interp, evaled)?;
            interp.check_let_method_args(&obj, extra, &evaled)?;
            let c_fn = if aux == 0 { None } else { Interpreter::vm_namespace_writeback_fn(&obj, extra) };
            with_written(interp, aux as u32, c_fn, evaled, |interp, evaled| call_method_evaled(interp, obj, extra, evaled, recv_mut, info))
        }
        (code::FORM_TEMPLATE, Some(template)) => {
            let evaled = expand(interp, evaled)?;
            let type_args: Vec<String> = extra.split(ITEM).map(str::to_string).collect();
            interp.call_from_compiled(|me| me.instantiate_template_evaled(template, &type_args, evaled))
        }
        (code::FORM_BUILTIN, None) => call_builtin_named(interp, extra, evaled),
        _ => Err(format!("NativeError: unknown call form {form} from compiled code")),
    }
}

/// 呼び出しを走らせ、`mask` が 0 でなければ、引数へ書いた値を戻り値と並べた組にする（[`code::FORM_FIRST_CALL`]）。`c_fn` は引数へ書きうる C の関数
/// （VM の `op_helpers::native_call_with_wb` と同じ入口）。無ければ `call` で呼び、どの引数も書いていないとする。
fn with_written(
    interp: &mut Interpreter,
    mask: u32,
    c_fn: Option<std::sync::Arc<crate::interpreter::value::NativeFnRef>>,
    evaled: Vec<Evaled>,
    call: impl FnOnce(&mut Interpreter, Vec<Evaled>) -> Result<Value, String>,
) -> Result<Value, String> {
    if mask == 0 {
        return call(interp, evaled);
    }
    let mut out = Vec::new();
    let r = match c_fn {
        Some(f) => interp.call_from_compiled(|me| {
            let (vals, flags) = me.native_positional(&f, evaled)?;
            me.dispatch_native_evaled_wb(&f, vals, &flags, mask, &mut out)
        })?,
        None => call(interp, evaled)?,
    };
    let mut parts = vec![r];
    for i in (0..32u8).filter(|i| mask >> i & 1 == 1) {
        let written = out.iter().position(|(k, _)| *k == i).map(|k| out.swap_remove(k).1);
        parts.push(Value::Bool(written.is_some()));
        parts.push(written.unwrap_or(Value::None));
    }
    Ok(interp.vm_build_tuple(parts))
}

/// 組み込み `name` を名前つき引数で呼ぶ（VM の `Op::CallBuiltinKw` と同じ: 大域に同じ名前の束縛があればそちらを呼ぶ）。
fn call_builtin_named(interp: &mut Interpreter, name: &str, evaled: Vec<Evaled>) -> Result<Value, String> {
    let missing = || format!("NameError: '{name}' is not defined");
    interp.call_from_compiled(|me| {
        if me.builtin_is_shadowed_global(name) {
            let callee = me.vm_load_name(name).ok_or_else(missing)?;
            let evaled = evaled.into_iter().map(|(k, v, _)| (k, v, false)).collect();
            return me.call_value_evaled(callee, evaled, name, None, 0);
        }
        me.check_let_elements(name, &evaled)?;
        me.eval_builtin_evaled_named(name, evaled.into_iter().map(|(k, v, _)| (k, v)).collect()).unwrap_or_else(|| Err(missing()))
    })
}
