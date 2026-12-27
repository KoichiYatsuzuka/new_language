use super::*;
use std::rc::Rc;

/// `num_field_ptr`（copy_alloc_speed_plan.md 7-16）: 数値のフィールドの値のポインタ。返すのは IC が当たり（public）、スロットが
/// 初期化済みで可変のフラグが立ち、種類どおりの `Int` / `Float` を持つときだけ。ポインタへ書いた値はフィールドの値になる。
/// `let` のフィールド・凍ったインスタンス・未初期化・種類の違い・private・空のセル・インスタンスでない・先に積まれた
/// エラーは空（生成コードは従来の経路へ回る）。
#[test]
fn num_field_ptr_only_for_initialized_mutable_numbers() {
    use crate::interpreter::value::{ClassPtr, ClassValue, InstanceData};
    let cls = Rc::new(ClassValue {
        field_index: [("hits", 0usize), ("mass", 1), ("id", 2), ("unset", 3)]
            .into_iter()
            .map(|(n, i)| (n.to_string(), i))
            .collect(),
        field_count: 4,
        field_mutability_vec: vec![true, true, false, true],
        ..ClassValue::synthetic("Counter", ClassPtr::new_user("Counter"))
    });
    let new_counter = || {
        let mut inst = InstanceData::new_empty(cls.clone(), 0);
        assert!(inst.store_field(0, Value::Int(7), true));
        assert!(inst.store_field(1, Value::Float(1.5), true));
        assert!(inst.store_field(2, Value::Int(9), false));
        crate::interpreter::InstRef::new(inst)
    };
    let cell = |idx: usize, access: u8| {
        let c = crate::ast::AttrCache::default();
        c.fill(cls.desc.ic_key(), idx, access);
        c.0.get()
    };
    let field = |rc: &crate::interpreter::InstRef, idx: usize| rc.borrow().field_value(idx);
    let ptr = |h: i64, name: &str, c: &mut u64, kind: i32| ar_num_field_ptr(h, name.as_ptr(), name.len() as i32, c, kind);
    let rc = new_counter();
    let b = push_handle(Value::Instance(rc.clone()));
    let (mut hits, mut mass, mut id, mut unset) = (cell(0, 0), cell(1, 0), cell(2, 0), cell(3, 0));

    // `int` / `float`: ポインタへ書いた値がフィールドの値になる
    let p = ptr(b, "hits", &mut hits, 0);
    assert!(!p.is_null());
    unsafe { *p.cast::<i64>() += 5 };
    assert!(matches!(field(&rc, 0), Some(Value::Int(12))));
    let p = ptr(b, "mass", &mut mass, 1);
    assert!(!p.is_null());
    unsafe { *p.cast::<f64>() += 1.0 };
    assert!(matches!(field(&rc, 1), Some(Value::Float(f)) if f == 2.5));
    // 種類の違い・`let` のフィールド・未初期化
    assert!(ptr(b, "hits", &mut hits, 1).is_null());
    assert!(ptr(b, "mass", &mut mass, 0).is_null());
    assert!(ptr(b, "id", &mut id, 0).is_null());
    assert!(ptr(b, "unset", &mut unset, 0).is_null());
    // private のフィールド（IC の access が public でない）も同じポインタ（アクセスは型検査が確かめた・call_speed_plan.md 5-5。
    // 以前は空を返して従来の経路へ回していた）。空のセル・インスタンスでない
    let mut private = cell(0, 1);
    assert_eq!(ptr(b, "hits", &mut private, 0), ptr(b, "hits", &mut hits, 0));
    let mut empty = 0u64;
    assert!(ptr(b, "hits", &mut empty, 0).is_null());
    assert!(ptr(TL_NONE, "hits", &mut hits, 0).is_null());
    // 凍ったインスタンス（スロットの可変のフラグがクリアされる）
    let frozen = new_counter();
    crate::interpreter::Interpreter::freeze_instance(&frozen);
    let fh = push_handle(Value::Instance(frozen.clone()));
    assert!(ptr(fh, "hits", &mut hits, 0).is_null());
    // 読み出しのポインタ（`num_field_read_ptr`・speed_plan.md 2-5）: 可変のフラグを見ない（`let` のフィールド・凍ったインスタンスも返す）。
    // ほかの条件は同じ
    let read = |h: i64, name: &str, c: &mut u64, kind: i32| ar_num_field_read_ptr(h, name.as_ptr(), name.len() as i32, c, kind);
    assert_eq!(read(b, "hits", &mut hits, 0), ptr(b, "hits", &mut hits, 0));
    assert_eq!(unsafe { *read(b, "id", &mut id, 0).cast::<i64>() }, 9);
    assert_eq!(unsafe { *read(fh, "hits", &mut hits, 0).cast::<i64>() }, 7);
    assert_eq!(unsafe { *read(fh, "mass", &mut mass, 1).cast::<f64>() }, 1.5);
    for (h, name, c, kind) in [
        (b, "hits", &mut hits, 1),
        (b, "mass", &mut mass, 0),
        (b, "unset", &mut unset, 0),
        (b, "hits", &mut empty, 0),
        (TL_NONE, "hits", &mut id, 0),
    ] {
        assert!(read(h, name, c, kind).is_null(), "{name} as {kind}");
    }
    // 先に積まれたエラーがあれば空（エラーはそのまま）
    set_native_error("ValueError: earlier".to_string());
    assert!(ptr(b, "hits", &mut hits, 0).is_null());
    assert!(read(b, "hits", &mut hits, 0).is_null());
    assert!(take_error().is_some_and(|e| e.contains("earlier")));
    assert!(matches!(field(&rc, 0), Some(Value::Int(12))));
}

/// `iter_next_at`（copy_alloc_speed_plan.md 7-15）: 保存点まで巻き戻してから次の要素。反復のコピーの要素は取り出して積み、
/// 元のリストは変わらない。保存点 -1 は巻き戻さない（`iter_next` と同じ）。終わり（`TL_STOP_ITER`）でも巻き戻す。
#[test]
fn iter_next_at_rewinds_and_takes_elements_from_the_copy() {
    let items = crate::interpreter::ListRef::new(vec![Value::str("a"), Value::str("b")]);
    let lh = push_handle(Value::List(items.clone()));
    let it = ar_iter_from(lh);
    let len = || with_state(|s| s.borrow().arena.len());
    let text = |h: i64| match clone_value_at(h) {
        Value::Str(s) => s.to_string(),
        other => panic!("not a str: {other:?}"),
    };
    let save = len();
    // 1 回目: 巻き戻さない（-1）。反復の中で一時値を 1 つ積む
    let h1 = ar_iter_next_at(it, -1);
    assert_eq!(text(h1), "a");
    push_handle(Value::str("round temporary"));
    assert_eq!(len(), save + 2);
    // 2 回目: 1 回目の値（要素と一時値）を捨ててから次の要素を積む
    let h2 = ar_iter_next_at(it, save as i64);
    assert_eq!(h2, save as i64, "the next element takes the first freed slot");
    assert_eq!(text(h2), "b");
    assert_eq!(len(), save + 1);
    // 終わり: 巻き戻して `TL_STOP_ITER`
    assert_eq!(ar_iter_next_at(it, save as i64), TL_STOP_ITER);
    assert_eq!(len(), save);
    // 元のリストは要素を持ったまま（取り出したのは写しから）
    let kept: Vec<String> = items.borrow().iter().map(|v| match &*v {
        Value::Str(s) => s.to_string(),
        other => panic!("not a str: {other:?}"),
    }).collect();
    assert_eq!(kept, ["a", "b"]);
    // `iter_next` は今までどおり巻き戻さない
    let it2 = ar_iter_from(lh);
    let before = len();
    let h = ar_iter_next(it2);
    assert_eq!(text(h), "a");
    assert_eq!(len(), before + 1);
    ar_iter_drop(it2);
    ar_iter_drop(it);
    assert!(take_error().is_none());
}

/// `iter_begin`（copy_alloc_speed_plan.md 7-20）: 写す型は要素を全部アリーナへ積み、ハンドルの配列（ポインタと個数）を返す。
/// 並びのハンドルは `push_value` と同じ（`None`・真偽値・小さい整数は決まったハンドル、ほかは順に新しいスロット）で、要素は
/// 入口のときのもの（後でリストを変えても並びの値は変わらない）。並びを `iter_next_at` で進めるのはエラー。写さない型（集合）は
/// 個数 -1 で、`iter_next_at` が 1 つずつ取る。先に積まれたエラーがあれば `TL_NONE` と 0 個の配列。
#[test]
fn iter_begin_pushes_every_element_and_returns_the_handle_run() {
    let inner = crate::interpreter::ListRef::new(vec![Value::Int(1)]);
    let items = crate::interpreter::ListRef::new(vec![
        Value::None,
        Value::Bool(true),
        Value::Int(7),
        Value::Int(1_000_000),
        Value::str("s"),
        Value::List(inner.clone()),
    ]);
    let lh = push_handle(Value::List(items.clone()));
    let len = || with_state(|s| s.borrow().arena.len());
    let before = len() as i64;
    let mut out = [7i64, 7];
    let it = ar_iter_begin(lh, out.as_mut_ptr());
    assert!(it <= -2, "an iterator handle: {it}");
    assert_eq!(out[1], 6);
    // SAFETY: 並びは `iter_drop` まで動かない
    let run = unsafe { std::slice::from_raw_parts(out[0] as *const i64, 6) }.to_vec();
    assert_eq!(&run[..3], &[TL_NONE, TL_TRUE, int_cache_handle(7)]);
    assert_eq!(&run[3..], &[before, before + 1, before + 2], "the other elements take new slots in order");
    assert_eq!(len() as i64, before + 3);
    assert!(matches!(clone_value_at(run[3]), Value::Int(1_000_000)));
    assert!(matches!(clone_value_at(run[4]), Value::Str(ref s) if &**s == "s"));
    assert!(matches!(clone_value_at(run[5]), Value::List(ref l) if crate::interpreter::ListRef::ptr_eq(l, &inner)), "the element itself");
    // 後でリストを変えても並びの値は変わらない（入口で要素の参照を足してある）
    items.borrow_mut().replace_all(Vec::new());
    assert!(matches!(clone_value_at(run[4]), Value::Str(ref s) if &**s == "s"));
    // 並びを `iter_next_at` で進めない
    assert_eq!(ar_iter_next_at(it, -1), TL_STOP_ITER);
    assert!(take_error().is_some_and(|e| e.contains("handle run")));
    ar_iter_drop(it);
    assert!(take_error().is_none());
    // 空のリスト: 0 個の配列
    let eh = push_handle(Value::List(crate::interpreter::ListRef::new(Vec::new())));
    let it = ar_iter_begin(eh, out.as_mut_ptr());
    assert!(it <= -2 && out[1] == 0, "{it} {out:?}");
    ar_iter_drop(it);
    // 写さない型（集合）は 1 つずつ（反復プロトコルはインタープリタを呼ぶ）
    let set = Value::Set(crate::interpreter::SetRef::new(vec![Value::Int(1), Value::Int(2), Value::Int(3)].into()));
    let mut interp = crate::interpreter::Interpreter::new();
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let sh = push_handle(set);
    let it = ar_iter_begin(sh, out.as_mut_ptr());
    assert!(it <= -2 && out[1] == -1, "{it} {out:?}");
    let mut sum = 0;
    loop {
        let h = ar_iter_next_at(it, -1);
        if h == TL_STOP_ITER {
            break;
        }
        match clone_value_at(h) {
            Value::Int(n) => sum += n,
            other => panic!("not an int: {other:?}"),
        }
    }
    assert_eq!(sum, 6);
    ar_iter_drop(it);
    assert!(take_error().is_none());
    // 先に積まれたエラー: 何も作らない
    set_native_error("ValueError: earlier".to_string());
    out = [7, 7];
    assert_eq!(ar_iter_begin(lh, out.as_mut_ptr()), TL_NONE);
    assert_eq!(out, [0, 0]);
    assert!(take_error().is_some_and(|e| e.contains("earlier")));
    super::abort_native_call(outermost);
}

/// 並びの積み方（`push_run`・copy_alloc_speed_plan.md 7-21）: 空きエントリへ直接書く種類（インスタンス・文字列・float・
/// 整数）も、`Value::clone` で写す種類（リスト）も、決まったハンドル（`None`・真偽値・小さい整数）を挟んで順に
/// 新しいスロットへ入り、アリーナの長さは積んだ数だけ伸びる。要素は同じもの（`Rc` は参照カウントが 1 つ増え、スロットを捨てると戻る）。
/// 写しから積む型（タプル）はコピーの要素を動かして積む。
#[test]
fn iter_begin_writes_each_kind_into_its_own_slot() {
    use crate::interpreter::value::{ClassPtr, ClassValue, InstanceData};
    let cls = Rc::new(ClassValue::synthetic("Item", ClassPtr::new_user("Item")));
    let inst = crate::interpreter::InstRef::new(InstanceData::new_empty(cls, 0));
    let s = crate::shared_text::SharedText::from("text");
    let inner = crate::interpreter::ListRef::new(vec![Value::Int(1)]);
    let items = vec![
        Value::Instance(inst.clone()),
        Value::None,
        Value::Str(s.clone()),
        Value::Bool(false),
        Value::Float(2.5),
        Value::Int(255),
        Value::Int(256),
        Value::Int(-1),
        Value::List(inner.clone()),
        Value::Bool(true),
    ];
    let lh = push_handle(Value::List(crate::interpreter::ListRef::new(items.clone())));
    let len = || with_state(|s| s.borrow().arena.len());
    let (inst_rc, str_rc, list_rc) = (inst.strong_count(), crate::shared_text::SharedText::ref_count(&s), inner.strong_count());
    let before = len() as i64;
    let mut out = [7i64, 7];
    let it = ar_iter_begin(lh, out.as_mut_ptr());
    assert!(it <= -2 && out[1] == 10, "{it} {out:?}");
    // SAFETY: 並びは `iter_drop` まで動かない
    let run = unsafe { std::slice::from_raw_parts(out[0] as *const i64, 10) }.to_vec();
    let b = before;
    assert_eq!(
        run,
        [b, TL_NONE, b + 1, TL_FALSE, b + 2, int_cache_handle(255), b + 3, b + 4, b + 5, TL_TRUE],
        "fixed handles in between, the others in new slots in order"
    );
    assert_eq!(len() as i64, before + 6, "the arena grows by the pushed elements only");
    assert!(matches!(clone_value_at(run[0]), Value::Instance(ref r) if crate::interpreter::InstRef::ptr_eq(r, &inst)));
    assert!(matches!(clone_value_at(run[2]), Value::Str(ref r) if crate::shared_text::SharedText::ptr_eq(r, &s)));
    assert!(matches!(clone_value_at(run[4]), Value::Float(f) if f == 2.5));
    assert!(matches!(clone_value_at(run[6]), Value::Int(256)));
    assert!(matches!(clone_value_at(run[7]), Value::Int(-1)));
    assert!(matches!(clone_value_at(run[8]), Value::List(ref r) if crate::interpreter::ListRef::ptr_eq(r, &inner)));
    // 参照カウントは配列の分だけ 1 つ増える（`clone_value_at` のコピーはもう捨ててある）
    assert_eq!(inst.strong_count(), inst_rc + 1);
    assert_eq!(crate::shared_text::SharedText::ref_count(&s), str_rc + 1);
    assert_eq!(inner.strong_count(), list_rc + 1);
    ar_iter_drop(it);
    // スロットを捨てると戻る
    with_state(|st| st.borrow_mut().arena.truncate(before as usize));
    assert_eq!(inst.strong_count(), inst_rc);
    assert_eq!(crate::shared_text::SharedText::ref_count(&s), str_rc);
    assert_eq!(inner.strong_count(), list_rc);
    // 写しから積む型（タプル）: 同じハンドルの配列になる
    let th = push_handle(Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(items))));
    let before = len() as i64;
    let it = ar_iter_begin(th, out.as_mut_ptr());
    assert!(it <= -2 && out[1] == 10, "{it} {out:?}");
    let run = unsafe { std::slice::from_raw_parts(out[0] as *const i64, 10) }.to_vec();
    let b = before;
    assert_eq!(run, [b, TL_NONE, b + 1, TL_FALSE, b + 2, int_cache_handle(255), b + 3, b + 4, b + 5, TL_TRUE]);
    assert_eq!(len() as i64, before + 6);
    assert!(matches!(clone_value_at(run[0]), Value::Instance(ref r) if crate::interpreter::InstRef::ptr_eq(r, &inst)));
    assert!(matches!(clone_value_at(run[8]), Value::List(ref r) if crate::interpreter::ListRef::ptr_eq(r, &inner)));
    ar_iter_drop(it);
    assert!(take_error().is_none());
}

/// ガードが外れたときの戻り値の開け方（`expect_ret`・7-5）: 宣言の型の値だけを開け、違う型は黙って変換せずに TypeError。
/// 先に積まれたエラー・例外は上書きしない。
#[test]
fn expect_ret_unboxes_only_the_declared_type() {
    let name = "Body.kinetic";
    let call = |h: i64, kind: i32| ar_expect_ret(h, kind, name.as_ptr(), name.len() as i32);
    // int: 小さい整数（番号で表す）・大きい整数
    assert_eq!(call(push_handle(Value::Int(7)), 0), 7);
    assert_eq!(call(push_handle(Value::Int(1 << 40)), 0), 1 << 40);
    assert_eq!(call(push_handle(Value::Int(-3)), 0), -3);
    // float: ビット列で返る
    assert_eq!(f64::from_bits(call(push_handle(Value::Float(2.5)), 1) as u64), 2.5);
    assert!(take_error().is_none());
    // 宣言と違う型: float に int・int に float・bool・None・文字列
    for (h, kind, got) in [
        (push_handle(Value::Int(3)), 1, "int"),
        (push_handle(Value::Float(3.0)), 0, "float"),
        (TL_TRUE, 0, "bool"),
        (TL_NONE, 1, "NoneType"),
        (ar_make_str(b"x".as_ptr(), 1), 1, "str"),
    ] {
        assert_eq!(call(h, kind), 0);
        let want = if kind == 1 { "float" } else { "int" };
        assert_eq!(
            take_error(),
            Some(format!("TypeError: method 'Body.kinetic' is declared to return '{want}', but the call returned '{got}'"))
        );
    }
    // 先に積まれたエラーは上書きしない
    set_native_error("ValueError: raised inside the method".to_string());
    assert_eq!(call(TL_NONE, 1), 0);
    assert_eq!(take_error().as_deref(), Some("ValueError: raised inside the method"));
}

/// スロットへ直接作る形（speed_plan.md 2-34）は、値を渡して積む形（`push_handle`）と同じ: 決まった持ち手の値は積まず、ほかは新しいスロットに
/// 同じ値を 1 つ積む（持ち物は共有する）。
#[test]
fn values_built_in_place_are_pushed_like_handed_over_ones() {
    use crate::shared_text::SharedText;
    let arena_len = || with_state(|s| s.borrow().arena.len());
    let shown = |h: i64| format!("{:?}", clone_value_at(h));
    let text = SharedText::from("text");
    let list = crate::interpreter::ListRef::new(vec![Value::Int(1)]);
    let ints = [i64::MIN, -1, 0, 1, 255, 256, i64::MAX].map(Value::Int);
    let others = [Value::None, Value::Bool(true), Value::Bool(false), Value::UInt(3), Value::Float(-0.0), Value::Str(text.clone()), Value::List(list.clone())];
    for v in ints.into_iter().chain(others) {
        let start = arena_len();
        let handed = push_handle(v.clone());
        let pushed = arena_len() - start;
        let cloned = with_state(|s| push_clone(&mut s.borrow_mut().arena, &v));
        assert_eq!((arena_len() - start, shown(cloned)), (pushed * 2, shown(handed)), "{v:?}");
        assert_eq!(cloned == handed, pushed == 0, "{v:?}");
        let direct = match v {
            Value::Int(n) => ar_make_int(n),
            Value::Float(f) => ar_make_float(f),
            _ => continue,
        };
        assert_eq!((arena_len() - start, shown(direct)), (pushed * 3, shown(handed)), "{v:?}");
    }
    assert_eq!((SharedText::ref_count(&text), list.strong_count()), (3, 3), "the copies share what they hold");

    // 文字列のリテラル: 2 度目からは表の文字列を共有して、評価のたびに 1 つ積む
    let mut cell = 0u64;
    let literal = "a literal";
    let start = arena_len();
    let handles = [(); 3].map(|()| ar_make_str_ic(&mut cell, literal.as_ptr(), literal.len() as i32));
    assert_eq!(arena_len(), start + 3);
    let texts = handles.map(|h| match clone_value_at(h) {
        Value::Str(t) => t,
        other => panic!("{other:?}"),
    });
    assert!(texts.iter().all(|t| &**t == literal && SharedText::ptr_eq(t, &texts[0])));
    // 表 1 つ・スロット 3 つ・ここで取り出した 3 つ
    assert_eq!(SharedText::ref_count(&texts[0]), 7);
    assert!(take_error().is_none());

    // エラーが積まれていれば、数の文字列は作らない
    set_native_error("ValueError: earlier".to_string());
    let start = arena_len();
    assert_eq!((ar_str_of_int(1000), ar_str_of_float(1.5), arena_len()), (TL_NONE, TL_NONE, start));
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
}

/// 文字列の連結（`str_concat`・speed_plan.md 2-2）: 部分を左から足すのと同じ値。文字列でない値があれば、今までの演算と同じ順・同じエラー。
#[test]
fn concatenation_in_one_call() {
    use crate::interpreter::native_api::ArTextPart;
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let str_h = |t: &str| ar_make_str(t.as_ptr(), t.len() as i32);
    let shown = |h: i64| match clone_value_at(h) {
        Value::Str(t) => t.to_string(),
        other => panic!("{other:?}"),
    };
    let handle = |h: i64| ArTextPart { kind: 0, a: h, b: 0 };
    let lit = |t: &'static str| ArTextPart { kind: 1, a: t.as_ptr() as i64, b: t.len() as i64 };
    let int = |n: i64| ArTextPart { kind: 2, a: n, b: 0 };
    let float = |f: f64| ArTextPart { kind: 3, a: f.to_bits() as i64, b: 0 };
    let concat = |first: i64, parts: &[ArTextPart]| ar_str_concat(first, parts.as_ptr(), parts.len() as i32);

    let arena_len = || with_state(|s| s.borrow().arena.len());
    let (a, e) = (str_h("a"), str_h("é"));
    let before = arena_len();
    let h = concat(-1, &[handle(a), lit("#"), int(i64::MIN), handle(e), float(-0.0), lit(""), float(1e16), int(0)]);
    assert_eq!(shown(h), "a#-9223372036854775808é-0.01e+160");
    assert_eq!(arena_len(), before + 1, "only the result is pushed");
    assert_eq!(shown(concat(-1, &[])), "");
    assert_eq!(shown(concat(a, &[])), "a");
    assert_eq!(shown(concat(h, &[lit("|"), handle(h)])), format!("{0}|{0}", shown(h)));
    // 数がいくつあっても、部分の順どおり（数の領域の読み直し）
    let many: Vec<ArTextPart> = (0..40i64).flat_map(|i| [int(i - 20), lit(","), float(i as f64 / 8.0), handle(e)]).collect();
    let want: String = (0..40i64).map(|i| format!("{},{:?}é", i - 20, i as f64 / 8.0)).collect();
    assert_eq!(shown(concat(-1, &many)), want);
    assert_eq!(shown(concat(a, &many)), format!("a{want}"));
    // 数の文字列でいちばん長いもの
    assert_eq!(shown(concat(a, &[float(-2.2250738585072014e-308), int(i64::MIN)])), "a-2.2250738585072014e-308-9223372036854775808");
    // 長い文字列は領域を通らない（数があっても・先頭でなくても・2-32）
    let long = str_h(&"x".repeat(1 << 17));
    assert_eq!(shown(concat(long, &[handle(long)])).len(), 1 << 18);
    assert_eq!(shown(concat(-1, &[int(7), handle(long), int(8)])), format!("7{}8", "x".repeat(1 << 17)));
    assert_eq!(shown(concat(long, &[int(12)])).len(), (1 << 17) + 2);
    assert!(with_state(|s| s.borrow().number_scratch.capacity()) <= 1 << 12);
    // 同じ値から枝分かれしても、持ち手を共有する変数（`let t = s`）の中身は変わらない
    let root = concat(a, &[lit("b")]);
    let (left, right) = (concat(root, &[lit("L"), int(1)]), concat(-1, &[handle(root), lit("R")]));
    let twice = concat(left, &[handle(left), handle(root)]);
    let same = concat(root, &[lit("")]);
    assert_eq!([root, left, right, twice, same].map(shown), ["ab", "abL1", "abR", "abL1abL1ab", "ab"]);
    assert!(take_error().is_none());

    // 文字列でない値: 左から `+` と同じエラー
    let number = push_handle(Value::Int(5));
    let list = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(1)])));
    for (first, parts, l, r) in [
        (-1, vec![handle(a), handle(number)], a, number),
        (-1, vec![handle(number), lit("a")], number, a),
        (-1, vec![lit("a"), handle(TL_NONE), handle(number)], a, TL_NONE),
        (list, vec![handle(a)], list, a),
        (number, vec![lit("a")], number, a),
    ] {
        assert_eq!(concat(first, &parts), TL_NONE);
        let err = take_error();
        ar_binop(OP_ADD, l, r);
        let want = take_error();
        assert!(want.is_some());
        assert_eq!(err, want);
    }
    // `s += ..` の `s` が文字列でなく、`+` できるとき（先頭 + (部分の連結)）
    let sum = concat(number, &[handle(push_handle(Value::Int(2)))]);
    assert!(matches!(clone_value_at(sum), Value::Int(7)));
    // 先に積まれたエラーは上書きしない
    set_native_error("ValueError: earlier".to_string());
    let before = arena_len();
    assert_eq!(concat(-1, &[lit("a")]), TL_NONE);
    assert_eq!(concat(-1, &[handle(number)]), TL_NONE);
    assert_eq!(arena_len(), before);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// 番号で呼ぶメソッド（`call_method_fast`〜`list_push_num`・speed_plan.md 2-4）: 名前で呼ぶ `call_method_ic` と同じ値・同じエラー。リストへの追加は何も積まない。
#[test]
fn methods_by_number_answer_like_the_ones_by_name() {
    use crate::interpreter::FastMethod;
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let str_h = |t: &str| ar_make_str(t.as_ptr(), t.len() as i32);
    let list_h = |items: Vec<Value>| push_handle(Value::List(crate::interpreter::ListRef::new(items)));
    let shown = |h: i64| {
        let v = clone_value_at(h);
        (crate::interpreter::ops::typecheck::runtime_type_name(&v).to_string(), interp.display(&v))
    };
    let arena_len = || with_state(|s| s.borrow().arena.len());
    // 辞書・集合（`get` / `add` はレシーバと引数を借りたまま計算する・2-29）。引数の "-" を持つものと持たないもの
    let dict_h = |pairs: Vec<(Value, Value)>| {
        let mut d = crate::interpreter::DictData::new("Any".into(), "Any".into());
        for (k, v) in pairs {
            crate::interpreter::Interpreter::dict_set_pure(&mut d, k, v).unwrap();
        }
        push_handle(Value::Dict(crate::interpreter::DictRef::new(d)))
    };
    let set_h = |items: Vec<Value>| push_handle(Value::Set(crate::interpreter::SetRef::new(items.into())));
    // レシーバは書き換わるので、そのつど作る
    let receivers = || {
        vec![
            str_h("a-b-c"),
            str_h(" É "),
            str_h(""),
            list_h(vec![Value::Int(1), Value::str("x")]),
            list_h(vec![]),
            push_handle(Value::Int(5)),
            TL_NONE,
            dict_h(vec![(Value::str("-"), Value::Int(1)), (Value::Int(2), Value::str("x"))]),
            dict_h(vec![(Value::Int(2), Value::str("x"))]),
            set_h(vec![Value::str("-"), Value::Int(1)]),
            set_h(vec![Value::Int(1)]),
        ]
    };
    let mut undecided = 0;
    for id in FastMethod::ALL {
        for i in 0..receivers().len() {
            for n in 0..4usize {
                let args = [str_h("-"), str_h("+"), push_handle(Value::Int(1))];
                let (r1, r2) = (receivers()[i], receivers()[i]);
                let got = ar_call_method_fast(id as i32, r1, args.as_ptr(), n as i32, 0);
                let err = take_error();
                let mut cell = 0u64;
                let name = id.name();
                let want = ar_call_method_ic(
                    &mut cell, r2, name.as_ptr(), name.len() as i32, args.as_ptr(), n as i32, 0, std::ptr::null(), 0,
                );
                let want_err = take_error();
                assert_eq!(err, want_err, "{name} of {:?} with {n} argument(s)", shown(r2));
                assert_eq!(shown(got), shown(want), "{name}");
                assert_eq!(shown(r1), shown(r2), "the receiver after {name}");
                undecided += usize::from(want_err.is_some());
            }
        }
    }
    assert!(undecided > 10, "the errors are covered too");

    // 追加: 数・値・作りたての値
    let xs = list_h(vec![]);
    let before = arena_len();
    ar_list_push_num(xs, 7, 0);
    ar_list_push_num(xs, (-2.5f64).to_bits() as i64, 1);
    assert_eq!(arena_len(), before, "nothing is pushed");
    let item = list_h(vec![Value::Int(1)]);
    ar_list_push(xs, item, 0);
    let fresh = list_h(vec![Value::Int(2)]);
    ar_list_push(xs, fresh, 1);
    assert!(matches!(clone_value_at(fresh), Value::None), "a fresh slot is taken");
    ar_list_push(xs, TL_TRUE, 1);
    assert_eq!(shown(xs).1, "[7, -2.5, [1], [2], True]");
    ar_list_push(xs, xs, 0);
    assert_eq!(shown(xs).1, "[7, -2.5, [1], [2], True, [7, -2.5, [1], [2], True]]");
    // 共有している値は写す
    if let (Value::List(a), Value::List(b)) = (clone_value_at(item), clone_value_at(xs)) {
        let stored = b.borrow().value_at(2);
        assert!(!matches!(stored, Value::List(p) if crate::interpreter::ListRef::ptr_eq(&p, &a)), "a shared list is copied");
    } else {
        panic!("lists");
    }
    assert!(take_error().is_none());
    // 静的な型と違うレシーバは、名前の入口のエラー
    let before = with_state(|s| s.borrow().arena.len());
    ar_list_push_num(TL_NONE, 1, 0);
    assert!(take_error().is_some_and(|e| e.contains("'append'")), "{before}");
    ar_list_push(str_h("s"), TL_TRUE, 0);
    assert!(take_error().is_some_and(|e| e.contains("append")));
    // 知らない番号・先に積まれたエラー
    assert_eq!(ar_call_method_fast(99, xs, std::ptr::null(), 0, 0), TL_NONE);
    assert_eq!(take_error().as_deref(), Some("NativeError: unknown method number 99"));
    let n_items = shown(xs);
    set_native_error("ValueError: earlier".to_string());
    ar_list_push_num(xs, 1, 0);
    ar_list_push(xs, TL_TRUE, 0);
    assert_eq!(ar_call_method_fast(FastMethod::Pop as i32, xs, std::ptr::null(), 0, 0), TL_NONE);
    assert_eq!(shown(xs), n_items);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// `call_method_fast_lit`（speed_plan.md 2-29）: 文字列のリテラルの引数を `ArStrLit` のポインタで受けても、ハンドルで受ける `call_method_fast` と同じ値・
/// 同じエラー。箇所を初めて通るとき（定数表に作る）と 2 回目（表から借りる）の両方。2 回目からは結果のほかに何も積まない。
#[test]
fn literal_method_arguments_answer_like_handles() {
    use crate::interpreter::FastMethod;
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let str_h = |t: &str| ar_make_str(t.as_ptr(), t.len() as i32);
    let shown = |h: i64| {
        let v = clone_value_at(h);
        (crate::interpreter::ops::typecheck::runtime_type_name(&v).to_string(), interp.display(&v))
    };
    let arena_len = || with_state(|s| s.borrow().arena.len());
    let dict_h = || {
        let mut d = crate::interpreter::DictData::new("Any".into(), "Any".into());
        crate::interpreter::Interpreter::dict_set_pure(&mut d, Value::str("-"), Value::Int(1)).unwrap();
        push_handle(Value::Dict(crate::interpreter::DictRef::new(d)))
    };
    let set_h = || push_handle(Value::Set(crate::interpreter::SetRef::new(vec![Value::str("é")].into())));
    // レシーバは書き換わるので、そのつど作る
    let receivers = || vec![str_h("a-é-b"), str_h(""), dict_h(), set_h(), push_handle(Value::Int(5)), TL_NONE];
    let texts = ["-", "é"];
    let mut lits: Vec<ArStrLit> = texts.iter().map(|t| ArStrLit { cell: 0, ptr: t.as_ptr(), len: t.len() as i64 }).collect();
    let lit = |lits: &mut Vec<ArStrLit>, k: usize| unsafe { lits.as_mut_ptr().add(k) } as i64;
    for _round in 0..2 {
        for id in FastMethod::ALL {
            for i in 0..receivers().len() {
                for n in 1..=2usize {
                    for mask in 1..(1u32 << n) {
                        let (r1, r2) = (receivers()[i], receivers()[i]);
                        let handles = [str_h(texts[0]), str_h(texts[1])];
                        let mut args = handles;
                        for (k, a) in args.iter_mut().enumerate().take(n) {
                            if mask & (1 << k) != 0 {
                                *a = lit(&mut lits, k);
                            }
                        }
                        let got = ar_call_method_fast_lit(id as i32, r1, args.as_ptr(), n as i32, 0, mask);
                        let err = take_error();
                        let want = ar_call_method_fast(id as i32, r2, handles.as_ptr(), n as i32, 0);
                        let want_err = take_error();
                        let name = id.name();
                        assert_eq!(err, want_err, "{name} of {:?} with {n} argument(s), literals {mask:b}", shown(r2));
                        assert_eq!(shown(got), shown(want), "{name}");
                        assert_eq!(shown(r1), shown(r2), "the receiver after {name}");
                    }
                }
            }
        }
    }
    // 2 回目からは結果だけを積む（リテラルは表から借りる）
    let r = str_h("a-b");
    let args = [lit(&mut lits, 0), lit(&mut lits, 1)];
    let before = arena_len();
    let got = ar_call_method_fast_lit(FastMethod::Replace as i32, r, args.as_ptr(), 2, 0, 0b11);
    assert_eq!((shown(got).1, arena_len()), ("aéb".to_string(), before + 1), "only the result is pushed");
    // 先に積まれたエラー・生成コードが出さない引数の数
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(ar_call_method_fast_lit(FastMethod::Replace as i32, r, args.as_ptr(), 2, 0, 0b11), TL_NONE);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    let three = [args[0], args[1], args[0]];
    assert_eq!(ar_call_method_fast_lit(FastMethod::Replace as i32, r, three.as_ptr(), 3, 0, 0b111), TL_NONE);
    assert_eq!(take_error().as_deref(), Some("NativeError: 3 argument(s) with string literals"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// 大域の読み（`get_global_ic`・`get_global_num`・speed_plan.md 2-14）: スロットの番号をセルに覚え、覚えたスロットの名前が違えば引き直す（非同期のスレッドの
/// インタープリタはスロットのレイアウトが違いうる）。大域に無ければ組み込みの値、どちらにも無ければ `NameError`。
#[test]
fn globals_are_read_through_the_cell() {
    let mut interp = crate::interpreter::Interpreter::new();
    let declare = |i: &mut crate::interpreter::Interpreter, name: &str, v: Value| {
        i.scopes[0].insert(name.to_string(), crate::interpreter::Var::new(v, true));
    };
    declare(&mut interp, "first", Value::Int(1));
    declare(&mut interp, "n", Value::Int(1 << 40));
    declare(&mut interp, "x", Value::Float(2.5));
    declare(&mut interp, "s", Value::str("text"));
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let get = |cell: &mut u64, name: &str| clone_value_at(ar_get_global_ic(cell, name.as_ptr(), name.len() as i32));
    let num = |cell: &mut u64, name: &str, kind: i32| ar_get_global_num(cell, name.as_ptr(), name.len() as i32, kind);
    let arena_len = || with_state(|s| s.borrow().arena.len());

    let mut cell = 0u64;
    assert!(matches!(get(&mut cell, "n"), Value::Int(v) if v == 1 << 40));
    let found = cell;
    assert_ne!(found, 0);
    assert!(matches!(get(&mut cell, "n"), Value::Int(_)));
    assert_eq!(cell, found, "the slot is remembered");
    // 覚えた番号が別の名前のスロットを指していれば引き直す
    cell = found - 1;
    assert!(matches!(get(&mut cell, "n"), Value::Int(v) if v == 1 << 40));
    assert_eq!(cell, found);
    cell = u64::MAX;
    assert!(matches!(get(&mut cell, "s"), Value::Str(t) if &*t == "text"));
    // 大域に無い組み込みの値・どこにも無い名前
    let mut other = 0u64;
    assert!(matches!(get(&mut other, "repr"), Value::Type(t) if t == "repr"));
    assert_eq!(other, 0, "a builtin is not in the globals");
    assert!(take_error().is_none());
    assert!(matches!(get(&mut other, "missing"), Value::None));
    assert_eq!(take_error().as_deref(), Some("NameError: 'missing' is not defined"));

    // 数
    let before = arena_len();
    let (mut a, mut b) = (0u64, 0u64);
    assert_eq!(num(&mut a, "n", 0), 1 << 40);
    assert_eq!(f64::from_bits(num(&mut b, "x", 1) as u64), 2.5);
    interp.scopes[0].insert("n".to_string(), crate::interpreter::Var::new(Value::Int(-3), true));
    assert_eq!(num(&mut a, "n", 0), -3, "the value is read each time");
    assert_eq!(arena_len(), before, "nothing is pushed");
    assert!(take_error().is_none());
    // 静的な型と違う値は黙って変換しない
    assert_eq!(num(&mut b, "x", 0), 0);
    assert!(take_error().is_some_and(|e| e.starts_with("TypeError: expected 'int'")));
    assert_eq!(num(&mut b, "s", 1), 0);
    assert!(take_error().is_some_and(|e| e.contains("got 'str'")));
    assert_eq!(num(&mut b, "missing", 1), 0);
    assert_eq!(take_error().as_deref(), Some("NameError: 'missing' is not defined"));
    // 先に積まれたエラーは上書きしない
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(num(&mut a, "n", 0), 0);
    assert!(matches!(get(&mut cell, "missing"), Value::None));
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// 番号で呼ぶ組み込み（`call_fast_builtin`〜`str_of_float`・speed_plan.md 2-13）: 名前で呼ぶ `call_builtin` と同じ値・同じエラー。数を返す `num_of` は値を積まない。
#[test]
fn builtins_by_number_answer_like_the_ones_by_name() {
    use crate::interpreter::FastBuiltin;
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let str_h = |t: &str| ar_make_str(t.as_ptr(), t.len() as i32);
    let mut values = vec![
        TL_NONE,
        TL_TRUE,
        push_handle(Value::Int(3)),
        push_handle(Value::Int(-(1 << 40))),
        push_handle(Value::Float(-2.75)),
        push_handle(Value::Float(f64::NAN)),
        push_handle(Value::UInt(7)),
        push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(4), Value::Int(1)]))),
        push_handle(Value::List(crate::interpreter::ListRef::new(Vec::new()))),
    ];
    for t in ["", "a", "é", "ab", " 12 ", "1.5", "nan"] {
        values.push(str_h(t));
    }
    // 値の比べ方: 型と表示（NaN も同じ表示）
    let shown = |h: i64| {
        let v = clone_value_at(h);
        (crate::interpreter::ops::typecheck::runtime_type_name(&v).to_string(), interp.display(&v))
    };
    let arena_len = || with_state(|s| s.borrow().arena.len());
    for id in FastBuiltin::ALL {
        for &a in &values {
            for args in [vec![a], vec![a, values[2]], vec![a, values[2], values[3]]] {
                let n = args.len() as i32;
                let by_number = ar_call_fast_builtin(id as i32, args.as_ptr(), n);
                let err = take_error();
                let name = id.name();
                let by_name = if id.is_type() {
                    let vals = args.iter().map(|h| clone_value_at(*h)).collect();
                    // 型の名前は値として引いて呼ぶのと同じ入口
                    match unsafe { &mut *with_state(|s| s.borrow().interp_ptr) }.call_type_by_name_evaled(name, vals) {
                        Ok(v) => push_handle(v),
                        Err(e) => {
                            set_native_error(e);
                            TL_NONE
                        }
                    }
                } else {
                    ar_call_builtin(name.as_ptr(), name.len() as i32, args.as_ptr(), n)
                };
                let want_err = take_error();
                assert_eq!(err, want_err, "{name} of {:?}", args.iter().map(|h| shown(*h)).collect::<Vec<_>>());
                assert_eq!(shown(by_number), shown(by_name), "{name}");
                // 数を返す版
                if n == 1 && matches!(id, FastBuiltin::Int | FastBuiltin::Float | FastBuiltin::Ord) {
                    let before = arena_len();
                    let bits = ar_num_of(a, id as i32);
                    assert_eq!(take_error(), want_err, "{name}");
                    if want_err.is_none() {
                        assert_eq!(arena_len(), before, "nothing is pushed");
                        match clone_value_at(by_name) {
                            Value::Int(n) => assert_eq!(bits, n, "{name}"),
                            Value::Float(f) => assert_eq!(bits as u64, f.to_bits(), "{name}"),
                            other => panic!("{name}: {other:?}"),
                        }
                    } else {
                        assert_eq!(bits, 0);
                    }
                }
            }
        }
        // 引数なし
        let none = ar_call_fast_builtin(id as i32, std::ptr::null(), 0);
        let err = take_error();
        match id {
            FastBuiltin::Int | FastBuiltin::Float | FastBuiltin::Str | FastBuiltin::Bool => assert!(err.is_none(), "{id:?}"),
            _ => {
                assert!(err.is_some_and(|e| e.starts_with("TypeError: ")), "{id:?}");
                assert_eq!(none, TL_NONE);
            }
        }
    }
    for f in [0.0, -0.0, 0.1, 1e16, 2.5e-7, f64::NAN, f64::NEG_INFINITY] {
        assert_eq!(shown(ar_str_of_float(f)).1, interp.display(&Value::Float(f)));
    }
    for n in [0, -5, i64::MIN, i64::MAX] {
        assert_eq!(shown(ar_str_of_int(n)).1, n.to_string());
    }
    assert!(take_error().is_none());
    // 知らない番号はエラー（この arrow より新しい生成コードは表の大きさで止まるが、壊れた呼び出しを黙って通さない）
    assert_eq!(ar_call_fast_builtin(99, values.as_ptr(), 1), TL_NONE);
    assert_eq!(take_error().as_deref(), Some("NativeError: unknown builtin number 99"));
    // 先に積まれたエラーは上書きせず、何も積まない
    set_native_error("ValueError: earlier".to_string());
    let before = arena_len();
    assert_eq!(ar_call_fast_builtin(FastBuiltin::Str as i32, values.as_ptr(), 1), TL_NONE);
    assert_eq!(ar_num_of(values[0], FastBuiltin::Int as i32), 0);
    assert_eq!((ar_str_of_float(1.0), ar_str_of_int(1)), (TL_NONE, TL_NONE));
    assert_eq!(ar_len(values[2]), 0);
    assert_eq!(arena_len(), before);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// 真偽を 0 / 1 で返すコールバック（`cond_binop`・`is_type_ic`・speed_plan.md 2-11）: ボックスを作る演算（`binop`）と同じ答えで、値を積まない。
/// `x is T` はクラスごとの答えを箇所のセルに覚え、別のクラスの値が来たら判定し直す。
#[test]
fn truth_callbacks_answer_like_the_boxed_operations() {
    use crate::interpreter::value::{ClassPtr, ClassValue, InstanceData};
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let str_h = |t: &str| ar_make_str(t.as_ptr(), t.len() as i32);
    let mut values = vec![TL_NONE, TL_TRUE, push_handle(Value::Int(3)), push_handle(Value::Int(1 << 40)), push_handle(Value::Float(f64::NAN))];
    for t in ["", "a", "ab", "b", "é"] {
        values.push(str_h(t));
    }
    let list = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::str("a"), Value::Int(3)])));
    let arena_len = || with_state(|s| s.borrow().arena.len());

    for op in [OP_EQ, OP_NE, OP_LT, OP_LE, OP_GT, OP_GE, OP_IN, OP_NOTIN, OP_REF_EQ] {
        for &a in &values {
            for &b in values.iter().chain([&list]) {
                let before = arena_len();
                let got = ar_cond_binop(op, a, b);
                let err = take_error();
                assert_eq!(arena_len(), before, "nothing is pushed");
                let boxed = ar_binop(op, a, b);
                let want_err = take_error();
                assert_eq!(err, want_err, "op {op}, {a}, {b}");
                if want_err.is_none() {
                    assert_eq!(got, i32::from(boxed == TL_TRUE), "op {op}, {a}, {b}");
                } else {
                    assert_eq!(got, 0);
                }
            }
        }
    }
    // 先に積まれたエラーは上書きしない
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(ar_cond_binop(OP_EQ, values[5], values[5]), 0);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));

    // `x is T`
    let (v, w) = (
        Rc::new(ClassValue::synthetic("Vee", ClassPtr::new_user("Vee"))),
        Rc::new(ClassValue::synthetic("Wye", ClassPtr::new_user("Wye"))),
    );
    let inst = |c: &Rc<ClassValue>| push_handle(Value::Instance(crate::interpreter::InstRef::new(InstanceData::new_empty(c.clone(), 0))));
    let (hv, hw) = (inst(&v), inst(&w));
    let mut cell = 0u64;
    let name = "Vee";
    let mut is_vee = |h: i64| ar_is_type_ic(&mut cell, h, name.as_ptr(), name.len() as i32);
    let before = arena_len();
    assert_eq!([is_vee(hv), is_vee(hv), is_vee(hw), is_vee(hw), is_vee(hv), is_vee(TL_NONE), is_vee(values[6])], [1, 1, 0, 0, 1, 0, 0]);
    assert_eq!(arena_len(), before, "nothing is pushed");
    assert_ne!(cell, 0, "the answer for the class is remembered");
    let mut int_cell = 0u64;
    let mut is_int = |h: i64| ar_is_type_ic(&mut int_cell, h, b"int".as_ptr(), 3);
    assert_eq!([is_int(values[2]), is_int(values[3]), is_int(TL_TRUE), is_int(hv)], [1, 1, 0, 0]);
    assert!(take_error().is_none());
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// 作りたての値の束縛（`bind_value` の `FRESH_BIT`）は、値がいちばん上のスロットにあればその場で行う（speed_plan.md 2-1）: 同じスロットの
/// ハンドルを返し、スロットは増えない。共有していない値は写さない。いちばん上でなければ今までどおり新しいスロットに積む。
#[test]
fn binding_a_fresh_value_reuses_the_top_slot() {
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let fresh = crate::interpreter::BindCopy::FRESH_BIT;
    let deep = crate::interpreter::BindCopy::DeepCopy as i32;
    let arena_len = || with_state(|s| s.borrow().arena.len());
    let ptr_of = |h: i64| match clone_value_at(h) {
        Value::List(l) => l.addr(),
        _ => panic!("a list"),
    };

    // いちばん上・共有なし: 同じスロット・同じオブジェクト
    let h = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(1)])));
    let (len, p) = (arena_len(), ptr_of(h));
    assert_eq!(ar_bind_value(deep | fresh, h), h);
    assert_eq!((arena_len(), ptr_of(h)), (len, p));

    // いちばん上だが、ほかのオブジェクトも持っている値: 写す（同じスロットに、別のオブジェクト）
    let shared = crate::interpreter::ListRef::new(vec![Value::Int(2)]);
    let h = push_handle(Value::List(shared.clone()));
    let len = arena_len();
    assert_eq!(ar_bind_value(deep | fresh, h), h);
    assert_eq!(arena_len(), len);
    assert_ne!(ptr_of(h), shared.addr());

    // いちばん上でない: 新しいスロット（元のスロットは触らない）
    let h = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(3)])));
    let _above = push_handle(Value::str("above"));
    let (len, p) = (arena_len(), ptr_of(h));
    let bound = ar_bind_value(deep | fresh, h);
    assert_ne!(bound, h);
    assert_eq!(arena_len(), len + 1);
    assert_eq!(ptr_of(h), p);

    // 作りたてのフラグが無ければ必ず写す
    let h = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(4)])));
    let bound = ar_bind_value(deep, h);
    assert_ne!(ptr_of(bound), ptr_of(h));

    // 先に積まれたエラーがあれば何もしない（スロットも取り出さない）
    let h = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(5)])));
    let len = arena_len();
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(ar_bind_value(deep | fresh, h), TL_NONE);
    assert_eq!(arena_len(), len);
    assert!(take_error().is_some());
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// ボックスに入った数を取り出すコールバック（`expect_num`〜`iter_begin_num`・speed_plan.md 2-10）: 種類どおりの値だけを取り出し、違う型は黙って
/// 変換せずに TypeError。値はアリーナに積まない。
#[test]
fn number_callbacks_take_only_values_of_the_static_type() {
    let mismatch = |want: &str, got: &str| {
        Some(format!("TypeError: expected '{want}' (the static type of the value), but got '{got}' at run time"))
    };
    let arena_len = || with_state(|s| s.borrow().arena.len());

    // `expect_num`: 小さい整数（番号）・大きい整数・float のビット
    let (small, big, f) = (push_handle(Value::Int(7)), push_handle(Value::Int(1 << 40)), push_handle(Value::Float(2.5)));
    let before = arena_len();
    assert_eq!(ar_expect_num(small, 0), 7);
    assert_eq!(ar_expect_num(big, 0), 1 << 40);
    assert_eq!(f64::from_bits(ar_expect_num(f, 1) as u64), 2.5);
    assert!(take_error().is_none());
    for (h, kind, want, got) in [(small, 1, "float", "int"), (f, 0, "int", "float"), (TL_TRUE, 0, "int", "bool"), (TL_NONE, 1, "float", "NoneType")] {
        assert_eq!(ar_expect_num(h, kind), 0);
        assert_eq!(take_error(), mismatch(want, got));
    }
    assert_eq!(arena_len(), before, "nothing is pushed");

    // `subscript_num`: リスト（負の添字も）・種類の違う要素
    let xs = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Float(1.5), Value::Int(3), Value::Float(-2.0)])));
    let before = arena_len();
    assert_eq!(f64::from_bits(ar_subscript_num(xs, 0, 0, 1) as u64), 1.5);
    assert_eq!(f64::from_bits(ar_subscript_num(xs, -1, 0, 1) as u64), -2.0);
    assert_eq!(ar_subscript_num(xs, 1, 0, 0), 3);
    assert!(take_error().is_none());
    // インタープリタが無いと、その場で済まない形（範囲外・種類の違い）はエラー（種類が合う要素はインタープリタを呼ばない）
    assert_eq!(ar_subscript_num(xs, 9, 0, 1), 0);
    assert!(take_error().is_some());
    assert_eq!(arena_len(), before, "nothing is pushed");

    // `iter_begin_num`: 数の配列。反復の途中のリストの変更は効かない
    let items = crate::interpreter::ListRef::new(vec![Value::Float(1.0), Value::Float(2.0)]);
    let lh = push_handle(Value::List(items.clone()));
    let before = arena_len();
    let mut out = [7i64; 2];
    let it = ar_iter_begin_num(lh, 1, out.as_mut_ptr());
    assert!(it <= -2);
    items.borrow_mut().replace_all(Vec::new());
    let run: Vec<f64> = unsafe { std::slice::from_raw_parts(out[0] as *const f64, out[1] as usize) }.to_vec();
    assert_eq!(run, [1.0, 2.0]);
    ar_iter_drop(it);
    assert_eq!(arena_len(), before, "nothing is pushed");
    assert!(take_error().is_none());
    // 種類の違う要素・リストでない値: 0 個の配列と TypeError
    for (v, got) in [
        (Value::List(crate::interpreter::ListRef::new(vec![Value::Float(1.0), Value::Int(2)])), mismatch("float", "int")),
        (Value::str("ab"), Some("TypeError: expected a 'list' (the static type of the value), but got 'str' at run time".to_string())),
    ] {
        let h = push_handle(v);
        let mut out = [7i64; 2];
        assert_eq!(ar_iter_begin_num(h, 1, out.as_mut_ptr()), TL_NONE);
        assert_eq!(out, [0, 0]);
        assert_eq!(take_error(), got);
    }
    // 先に積まれたエラーがあれば何もしない（上書きしない）
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(ar_expect_num(f, 0), 0);
    assert_eq!(ar_subscript_num(xs, 0, 0, 1), 0);
    let mut out = [7i64; 2];
    assert_eq!(ar_iter_begin_num(lh, 1, out.as_mut_ptr()), TL_NONE);
    assert_eq!(out, [0, 0]);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
}

/// レシーバのクラスのガード（`method_guard`）: セルが埋まっていればクラスの名前を読まない（7-9）。セルが空のときだけ名前を
/// 検査し、正しくない UTF-8 ならエラー
#[test]
fn method_guard_reads_the_class_name_only_to_fill_the_cell() {
    use crate::interpreter::value::{ClassPtr, ClassValue, InstanceData, INST_IMMUTABLE};
    use std::rc::Rc;
    let cls = Rc::new(ClassValue::synthetic("Vec2", ClassPtr::new_user("Vec2")));
    let inst = |immutable: bool| {
        let mut d = InstanceData::new_empty(cls.clone(), 0);
        if immutable {
            d.flags_or(INST_IMMUTABLE);
        }
        push_handle(Value::Instance(crate::interpreter::InstRef::new(d)))
    };
    let bad = [0xFFu8, 0xFE];
    let mut cell = cls.desc.addr() as u64;
    // セルが当たる: 名前（正しくない UTF-8）は読まず、エラーにもならない
    assert_eq!(ar_method_guard(inst(false), bad.as_ptr(), 2, &mut cell, 0), 1);
    assert_eq!(ar_method_guard(inst(false), bad.as_ptr(), 2, &mut cell, 1), 1);
    // `mut self` のメソッドに不変のインスタンス・別のクラスのセル・インスタンスでない値は外れ
    assert_eq!(ar_method_guard(inst(true), bad.as_ptr(), 2, &mut cell, 1), 0);
    let mut other = cell + 1;
    assert_eq!(ar_method_guard(inst(false), bad.as_ptr(), 2, &mut other, 0), 0);
    assert_eq!(ar_method_guard(push_handle(Value::Int(1 << 40)), bad.as_ptr(), 2, &mut cell, 0), 0);
    assert!(take_error().is_none());
    // セルが空: 名前を検査する（正しくない UTF-8 はエラー・セルは空のまま）
    let mut empty = 0u64;
    assert_eq!(ar_method_guard(inst(false), bad.as_ptr(), 2, &mut empty, 0), 0);
    assert_eq!(empty, 0);
    assert!(take_error().is_some_and(|e| e.contains("class name from native code is not valid UTF-8")));
}

/// 合成した `__init__` の生成（`new_instance`・7-11）: 宣言から静的に求めた格納の順（`static_class_layout`）が実行時の計画と
/// 同じクラスにだけ、引数を格納する前のインスタンスを作ってポインタを返す。利用者が書いた `__init__`・違う順・違う表・
/// クラスでない名前・先に積まれたエラーは 0（何も作らない・エラーを積まない）。
#[test]
fn new_instance_makes_only_instances_of_the_described_synthesized_init() {
    use crate::interpreter::value::{block, direct_field_info, static_class_layout, DirectClassDesc, DirectFieldDesc};
    let src = "class V2:\n    mut x: float\n    let n: int32\n    const K: int = 3\n\n\
                   class U2:\n    mut x: float\n    let n: int32\n\n    \
                   fn __init__(mut self, let x: float, let n: int32) -> None:\n        self.x = x\n        self.n = n\n\n\
                   fn not_a_class() -> int:\n    return 1\n";
    let stmts = crate::parser::Parser::new(crate::lexer::Lexer::new(src, "t.ar").tokenize(), None)
        .parse_program()
        .expect("parse");
    let layout = |name: &str| {
        stmts.iter().find_map(|s| match s {
            crate::ast::Stmt::ClassDef { name: n, bases, body, .. } if n == name => static_class_layout(bases, body),
            _ => None,
        })
    };
    // 静的な順: 合成した `__init__` は `const` を受けない。利用者が書いた同じ形の `__init__` は合成したものでない
    let v2 = layout("V2").expect("V2 has a raw layout");
    assert_eq!(v2.auto_init, Some(vec![0, 1]));
    assert_eq!(layout("U2").expect("U2 has a raw layout").auto_init, None);

    let mut interp = crate::interpreter::Interpreter::new();
    for s in &stmts {
        interp.exec(s).expect("exec");
    }
    let outermost = super::enter_native_call(&mut interp as *mut _);
    // 生成コードの表（V2 の順序。U2 も同じ順序）
    #[repr(C)]
    struct Table(DirectClassDesc, [DirectFieldDesc; 2]);
    let table = |name: &'static str| {
        Table(
            DirectClassDesc { name: name.as_ptr(), name_len: name.len() as i64, n_fields: 2 },
            [
                DirectFieldDesc { name: "x".as_ptr(), name_len: 1, info: direct_field_info(v2.layout.fields[0], true) },
                DirectFieldDesc { name: "n".as_ptr(), name_len: 1, info: direct_field_info(v2.layout.fields[1], false) },
            ],
        )
    };
    let (tv, tu) = (table("V2"), table("U2"));
    // 1 つの箇所 = 1 組のセル・表・順（照合のセルは、その箇所の表と順で確かめたクラスを覚える）
    let call = |name: &str, t: &Table, order: &[i64], cells: &mut (u64, u64), out: &mut *mut u64| {
        let (cell, checked) = cells;
        ar_new_instance(cell, checked, name.as_ptr(), name.len() as i32, &t.0, order.as_ptr(), order.len() as i32, out)
    };

    // 表と順のとおり: インスタンスを積み、セルにクラスを覚え、先頭のブロックのポインタを返す。フィールドはまだ書いていない
    let (mut cells, mut out) = ((0u64, 0u64), std::ptr::null_mut());
    let h = call("V2", &tv, &[0, 1], &mut cells, &mut out);
    assert!(h >= 3 && !out.is_null());
    let Value::Instance(rc) = clone_value_at(h) else { panic!("not an instance") };
    let id1 = rc.borrow().class_desc().addr() as u64;
    assert_eq!(cells, (id1, id1));
    assert_eq!(rc.block_ptr(), out);
    // ブロックのバイト 8〜15 はクラスの型記述子のポインタ、バイト 16〜23 は flags（object_memory_plan.md 2-1）
    assert_eq!(unsafe { *out.add(block::CLASS_WORD) }, id1);
    let head = unsafe { *out.add(block::FLAGS_WORD) };
    assert_eq!(head & (block::init_bit(0) | block::init_bit(1)), 0);
    assert!(rc.borrow().field_value(0).is_none());
    // 2 回目はセルから（名前は読まない: 正しくない UTF-8 でも作れる）
    let bad = [0xFFu8, 0xFE];
    let mut out2 = std::ptr::null_mut();
    let h2 = ar_new_instance(&mut cells.0, &mut cells.1, bad.as_ptr(), 2, &tv.0, [0i64, 1].as_ptr(), 2, &mut out2);
    assert!(h2 >= 3 && h2 != h && !out2.is_null() && out2 != out);

    // 外れ（それぞれ別の箇所）: 違う順・違う数・利用者が書いた `__init__`・表と違うクラス・クラスでない名前 → 0。
    // 何も作らず、照合のセルは空のまま、エラーも積まない
    let mut o = std::ptr::null_mut();
    for (name, t, order) in [
        ("V2", &tv, &[1i64, 0][..]),
        ("V2", &tv, &[0][..]),
        ("U2", &tu, &[0, 1][..]),
        ("V2", &tu, &[0, 1][..]),
        ("not_a_class", &tv, &[0, 1][..]),
    ] {
        let mut site = (0u64, 0u64);
        assert_eq!(call(name, t, order, &mut site, &mut o), 0, "{name} {order:?}");
        assert_eq!(site.1, 0);
    }
    assert!(o.is_null());
    assert!(take_error().is_none());
    // 先に積まれたエラーがあれば 0（エラーはそのまま残る）
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(call("V2", &tv, &[0, 1], &mut cells, &mut o), 0);
    assert!(take_error().is_some_and(|e| e.contains("earlier")));
    super::abort_native_call(outermost);
}

/// 同じ親の入れ子のレシーバのポインタをまとめて取るコールバック（`attr_blocks`・copy_alloc_speed_plan.md 7-18）: 1 件ごとの結果は
/// `ar_attr_block` を同じ引数で呼んだのと同じ。表と違うクラスの子・インスタンスでない値・空の IC のセルの件だけ
/// 空で、ほかの件はポインタ。親がインスタンスでない・先に積まれたエラーがあれば全部空（エラーはそのまま）。
#[test]
fn attr_blocks_match_attr_block_for_each_request() {
    use crate::interpreter::value::{
        ClassPtr, direct_field_info, ClassValue, DirectClassDesc, DirectFieldDesc, InstanceData, RawLayout,
    };
    let make_raw = |name: &str, fields: &[(&str, &str)]| -> Rc<ClassValue> {
        let own: Vec<(String, String)> = fields.iter().map(|(n, a)| (n.to_string(), a.to_string())).collect();
        Rc::new(ClassValue {
            field_index: fields.iter().enumerate().map(|(i, (n, _))| (n.to_string(), i)).collect(),
            field_count: fields.len(),
            field_mutability_vec: vec![true; fields.len()],
            raw_layout: RawLayout::for_class(true, &own, own.len()).map(Rc::new),
            ..ClassValue::synthetic(name, ClassPtr::new_user(name))
        })
    };
    let new_inst = |cls: &Rc<ClassValue>| {
        let mut inst = InstanceData::new_empty(cls.clone(), 0);
        let _ = inst.store_field(0, Value::Float(1.5), true);
        let _ = inst.store_field(1, Value::Int(7), true);
        crate::interpreter::InstRef::new(inst)
    };
    let vec2 = make_raw("Vec2", &[("x", "float"), ("n", "int32")]);
    // 同じ名前でレイアウトの違うクラス（表と照合すると外れる）
    let swapped = make_raw("Vec2", &[("n", "int32"), ("x", "float")]);
    // 親（raw レイアウトでない）: v / w / s は子のインスタンス、k は数
    let parent = Rc::new(ClassValue {
        field_index: [("v", 0usize), ("w", 1), ("s", 2), ("k", 3)].into_iter().map(|(n, i)| (n.to_string(), i)).collect(),
        field_count: 4,
        field_mutability_vec: vec![true; 4],
        ..ClassValue::synthetic("H", ClassPtr::new_user("H"))
    });
    let mut pinst = InstanceData::new_empty(parent.clone(), 0);
    let v_child = new_inst(&vec2);
    assert!(pinst.store_field(0, Value::Instance(v_child.clone()), true));
    assert!(pinst.store_field(1, Value::Instance(new_inst(&vec2)), true));
    assert!(pinst.store_field(2, Value::Instance(new_inst(&swapped)), true));
    assert!(pinst.store_field(3, Value::Int(3), true));
    let prc = crate::interpreter::InstRef::new(pinst);
    let ph = push_handle(Value::Instance(prc.clone()));

    #[repr(C)]
    struct Table(DirectClassDesc, [DirectFieldDesc; 2]);
    let layout = vec2.raw_layout.clone().unwrap();
    let table = Table(
        DirectClassDesc { name: "Vec2".as_ptr(), name_len: 4, n_fields: 2 },
        [
            DirectFieldDesc { name: "x".as_ptr(), name_len: 1, info: direct_field_info(layout.fields[0], true) },
            DirectFieldDesc { name: "n".as_ptr(), name_len: 1, info: direct_field_info(layout.fields[1], true) },
        ],
    );
    let desc = &table.0 as *const DirectClassDesc;
    let ic = |idx: usize| {
        let c = crate::ast::AttrCache::default();
        c.fill(parent.desc.ic_key(), idx, 0);
        c.0.get()
    };
    // 件ごとの (名前, 読み出しの IC のセル, クラスのセル)。`attr_block` と同じ値を比べるため、セルは件ごとに別に持つ
    let names = ["v", "w", "s", "k"];
    let mut ics = [ic(0), ic(1), ic(2), ic(3), 0u64];
    let mut class_cells = [0u64; 5];
    let req = |name: &'static str, ic: *mut u64, cc: *mut u64| AttrBlockReq {
        name: name.as_ptr(),
        name_len: name.len() as i64,
        ic_cell: ic,
        desc,
        class_cell: cc,
    };
    let one = |name: &str, ic: &mut u64, cc: &mut u64| ar_attr_block(ph, name.as_ptr(), name.len() as i32, ic, desc, cc);
    let (mut ic79, mut cc79) = ([ic(0), ic(1), ic(2), ic(3)], [0u64; 4]);
    let want: Vec<*mut u64> = (0..4).map(|i| one(names[i], &mut ic79[i], &mut cc79[i])).collect();
    assert!(!want[0].is_null() && !want[1].is_null() && want[0] != want[1]);
    assert!(want[2].is_null() && want[3].is_null(), "a child of another layout / a number has no block");

    // 4 件 + IC のセルが空の件（v をもう 1 度・空のセル）
    let reqs = [
        req("v", &mut ics[0], &mut class_cells[0]),
        req("w", &mut ics[1], &mut class_cells[1]),
        req("s", &mut ics[2], &mut class_cells[2]),
        req("k", &mut ics[3], &mut class_cells[3]),
        req("v", &mut ics[4], &mut class_cells[4]),
    ];
    let mut out = [1usize as *mut u64; 5];
    ar_attr_blocks(ph, 5, reqs.as_ptr(), out.as_mut_ptr());
    assert_eq!(&out[..4], &want[..], "each request gets what `attr_block` returns");
    assert!(out[4].is_null(), "an empty IC cell gives null");
    // 親がインスタンスでない・先に積まれたエラー: 全部空（エラーはそのまま）
    for parent_h in [TL_NONE, push_handle(Value::Float(1.0))] {
        let mut out = [1usize as *mut u64; 2];
        ar_attr_blocks(parent_h, 2, reqs.as_ptr(), out.as_mut_ptr());
        assert!(out.iter().all(|p| p.is_null()));
    }
    // 借りられているインスタンス（7-22・借りずに読む）: 読むだけの借用は通る。可変の借用はその件だけ空（親なら全部空）で、
    // panic しない。`attr_block` も同じ。借用を返せば元どおり
    let blocks = || {
        let mut out = [1usize as *mut u64; 2];
        ar_attr_blocks(ph, 2, reqs.as_ptr(), out.as_mut_ptr());
        out
    };
    {
        let _shared = v_child.borrow();
        assert_eq!(&blocks()[..], &want[..2], "a shared borrow does not stop the read");
    }
    {
        let _held = v_child.borrow_mut();
        let out = blocks();
        assert!(out[0].is_null(), "a mutably borrowed child gives null");
        assert_eq!(out[1], want[1]);
        assert!(one("v", &mut ic79[0], &mut cc79[0]).is_null());
    }
    {
        let _held = prc.borrow_mut();
        assert!(blocks().iter().all(|p| p.is_null()), "a mutably borrowed parent gives nulls");
        assert!(one("w", &mut ic79[1], &mut cc79[1]).is_null());
    }
    assert_eq!(&blocks()[..], &want[..2]);
    assert_eq!(one("v", &mut ic79[0], &mut cc79[0]), want[0]);
    set_native_error("ValueError: earlier".to_string());
    let mut out = [1usize as *mut u64; 2];
    ar_attr_blocks(ph, 2, reqs.as_ptr(), out.as_mut_ptr());
    assert!(out.iter().all(|p| p.is_null()));
    assert!(take_error().is_some_and(|e| e.contains("earlier")));
}

/// ポインタを返すコールバック（`inst_block`・8-2）: クラスが生成コードの表のとおりのときだけポインタを返し、セルに覚える。
/// 表と 1 つでも違うクラス・インスタンスでない値・先に積まれたエラーがあるときは空。
#[test]
fn inst_block_returns_the_block_only_for_the_described_class() {
    use crate::interpreter::value::{
        ClassPtr, block, direct_field_info, ClassValue, DirectClassDesc, DirectFieldDesc, InstanceData,
        RawLayout,
    };
    use std::rc::Rc;
    let make_class = |name: &str, fields: &[(&str, &str, bool)]| -> Rc<ClassValue> {
        let own: Vec<(String, String)> = fields.iter().map(|(n, a, _)| (n.to_string(), a.to_string())).collect();
        Rc::new(ClassValue {
            field_index: fields.iter().enumerate().map(|(i, (n, _, _))| (n.to_string(), i)).collect(),
            field_count: fields.len(),
            field_mutability_vec: fields.iter().map(|(_, _, m)| *m).collect(),
            raw_layout: RawLayout::for_class(true, &own, own.len()).map(Rc::new),
            ..ClassValue::synthetic(name, ClassPtr::new_user(name))
        })
    };
    let new_inst = |cls: &Rc<ClassValue>| {
        let mut inst = InstanceData::new_empty(cls.clone(), 0);
        // レイアウトの違うクラスでは型が合わず入らないものがある（ポインタが返らないことだけを見るので構わない）
        let _ = inst.store_field(0, Value::Float(1.5), true);
        let _ = inst.store_field(1, Value::Int(7), true);
        push_handle(Value::Instance(crate::interpreter::InstRef::new(inst)))
    };
    // 生成コードの表: 先頭 + フィールド 2 つ（`repr(C)` の配列のまま 1 つの定数にする）
    #[repr(C)]
    struct Table(DirectClassDesc, [DirectFieldDesc; 2]);
    let vec2 = make_class("Vec2", &[("x", "float", true), ("n", "int32", true)]);
    let layout = vec2.raw_layout.clone().unwrap();
    let table = Table(
        DirectClassDesc { name: "Vec2".as_ptr(), name_len: 4, n_fields: 2 },
        [
            DirectFieldDesc { name: "x".as_ptr(), name_len: 1, info: direct_field_info(layout.fields[0], true) },
            DirectFieldDesc { name: "n".as_ptr(), name_len: 1, info: direct_field_info(layout.fields[1], true) },
        ],
    );
    let desc = &table.0 as *const DirectClassDesc;
    let mut cell = 0u64;

    // 表のとおりのクラス: ポインタが返り、セルが埋まる。ブロックのバイト 8〜15 はクラスの型記述子のポインタ、フィールドは表の位置にある
    let h = new_inst(&vec2);
    let p = ar_inst_block(h, desc, &mut cell);
    assert!(!p.is_null());
    assert_eq!(cell, direct_cell_value(vec2.desc));
    assert_eq!(unsafe { *p.add(block::CLASS_WORD) }, vec2.desc.addr() as u64);
    let head = unsafe { *p.add(block::FLAGS_WORD) };
    assert_ne!(head & block::init_bit(0), 0);
    let x_at = (table.1[0].info & 0xFFFF) as usize;
    assert_eq!(unsafe { (p as *const u8).add(x_at).cast::<f64>().read_unaligned() }, 1.5);
    // 2 回目は同じポインタ（セルが当たる）
    assert_eq!(ar_inst_block(h, desc, &mut cell), p);

    // 同じ名前でレイアウトの違うクラス（フィールドの順・幅・`let`）は空。セルは変わらない
    for other in [
        make_class("Vec2", &[("n", "int32", true), ("x", "float", true)]),
        make_class("Vec2", &[("x", "float", true), ("n", "int", true)]),
        make_class("Vec2", &[("x", "float", true), ("n", "int32", false)]),
        make_class("Vec3", &[("x", "float", true), ("n", "int32", true)]),
        make_class("Vec2", &[("x", "float", true), ("n", "int32", true), ("z", "float", true)]),
    ] {
        let h = new_inst(&other);
        assert!(ar_inst_block(h, desc, &mut cell).is_null(), "class {:?} must not match", other.field_index);
        assert_eq!(cell, direct_cell_value(vec2.desc));
    }
    // private のフィールドを持つ同じレイアウトのクラスはポインタが返る（アクセスは型検査が確かめる・object_memory_plan.md 3-25 の ⅰ）
    let mut private = make_class("Vec2", &[("x", "float", true), ("n", "int32", true)]);
    Rc::get_mut(&mut private).unwrap().field_access.insert("n".to_string(), crate::ast::Accessibility::Private);
    let mut private_cell = 0u64;
    assert!(!ar_inst_block(new_inst(&private), desc, &mut private_cell).is_null(), "a private field does not change the layout");

    // インスタンスでない値・小さい番号・空の引数
    assert!(ar_inst_block(push_handle(Value::Float(1.0)), desc, &mut cell).is_null());
    assert!(ar_inst_block(TL_NONE, desc, &mut cell).is_null());
    assert!(ar_inst_block(h, std::ptr::null(), &mut cell).is_null());
    assert!(ar_inst_block(h, desc, std::ptr::null_mut()).is_null());
    // 可変に借りられているインスタンスは空で、panic しない（借りずに読む・7-22）。借用を返せば同じポインタ
    let rc = match clone_value_at(h) {
        Value::Instance(rc) => rc,
        other => panic!("not an instance: {other:?}"),
    };
    {
        let _held = rc.borrow_mut();
        assert!(ar_inst_block(h, desc, &mut cell).is_null(), "a mutably borrowed instance gives null");
    }
    assert_eq!(ar_inst_block(h, desc, &mut cell), p);
    // 先に積まれたエラーがあれば空（エラーはそのまま残る）
    set_native_error("ValueError: earlier".to_string());
    assert!(ar_inst_block(h, desc, &mut cell).is_null());
    assert!(take_error().is_some_and(|e| e.contains("earlier")));
    assert!(!ar_inst_block(h, desc, &mut cell).is_null());

    // ── 数値の書き込みの命中経路（8-8）: 当たれば 1 回の借用で検査と格納。エラーの文面は今までと同じ ──
    {
        use crate::vm::op::TypeTag;
        let body = Rc::new(ClassValue {
            field_index: [("name", 0usize), ("mass", 1), ("hits", 2), ("id", 3)]
                .into_iter()
                .map(|(n, i)| (n.to_string(), i))
                .collect(),
            field_count: 4,
            field_mutability_vec: vec![true, true, true, false],
            field_tags: vec![TypeTag::Str, TypeTag::Float, TypeTag::Int, TypeTag::Int],
            ..ClassValue::synthetic("Body", ClassPtr::new_user("Body"))
        });
        let new_body = |flags: u32| {
            let mut inst = InstanceData::new_empty(body.clone(), 0);
            assert!(inst.store_field(0, Value::Str("b".into()), true));
            assert!(inst.store_field(1, Value::Float(1.0), true));
            assert!(inst.store_field(2, Value::Int(0), true));
            assert!(inst.store_field(3, Value::Int(9), false));
            inst.flags_or(flags);
            push_handle(Value::Instance(crate::interpreter::InstRef::new(inst)))
        };
        let field = |h: i64, idx: usize| match clone_value_at(h) {
            Value::Instance(rc) => rc.borrow().field_value(idx),
            other => panic!("{other:?}"),
        };
        let cell_for = |idx: usize| {
            let c = crate::ast::AttrCache::default();
            c.fill(body.desc.ic_key(), idx, crate::ast::AttrCache::PUBLIC);
            c.0.get()
        };
        let (mut mass, mut hits, mut id) = (cell_for(1), cell_for(2), cell_for(3));
        let b = new_body(0);
        // 当たり: float・int・`int` を `float` のフィールドへ（昇格）
        ar_assign_float_field_ic(b, "mass".as_ptr(), 4, 2.5, &mut mass);
        ar_assign_int_field_ic(b, "hits".as_ptr(), 4, 7, &mut hits);
        assert!(take_error().is_none());
        assert!(matches!(field(b, 1), Some(Value::Float(f)) if f == 2.5));
        assert!(matches!(field(b, 2), Some(Value::Int(7))));
        ar_assign_int_field_ic(b, "mass".as_ptr(), 4, 3, &mut mass);
        assert!(take_error().is_none());
        assert!(matches!(field(b, 1), Some(Value::Float(f)) if f == 3.0));
        // 型の合わない値・`let` のフィールド・不変のインスタンス: 共有の検査（`store_field_checked`）と同じ文面で、値は変わらない
        ar_assign_float_field_ic(b, "hits".as_ptr(), 4, 1.5, &mut hits);
        assert_eq!(take_error().as_deref(), Some("TypeError: value does not match declared type of field 'hits'"));
        assert!(matches!(field(b, 2), Some(Value::Int(7))));
        ar_assign_int_field_ic(b, "id".as_ptr(), 2, 1, &mut id);
        assert_eq!(take_error().as_deref(), Some("TypeError: cannot assign to immutable field 'id'"));
        assert!(matches!(field(b, 3), Some(Value::Int(9))));
        let frozen = new_body(crate::interpreter::value::INST_IMMUTABLE);
        ar_assign_float_field_ic(frozen, "mass".as_ptr(), 4, 9.0, &mut mass);
        // 同じ形のもう 1 つのインスタンスに、共有の検査を直接かけた結果と比べる（エラーも、格納された値も）
        let twin = new_body(crate::interpreter::value::INST_IMMUTABLE);
        let direct = {
            let Value::Instance(rc) = clone_value_at(twin) else { panic!() };
            let mut inst = rc.borrow_mut();
            crate::interpreter::Interpreter::store_field_checked(&mut inst, 1, "mass", Value::Float(9.0), true)
        };
        assert_eq!(take_error(), direct.err(), "the same error as the shared check");
        assert!(matches!((field(frozen, 1), field(twin, 1)), (Some(Value::Float(a)), Some(Value::Float(b))) if a == b));
        // 先に積まれたエラーがあれば書かない（エラーはそのまま）
        set_native_error("ValueError: earlier".to_string());
        ar_assign_float_field_ic(b, "mass".as_ptr(), 4, 8.0, &mut mass);
        assert!(take_error().is_some_and(|e| e.contains("earlier")));
        assert!(matches!(field(b, 1), Some(Value::Float(f)) if f == 3.0));
        // 当たらない（別のクラスのセル・空のセル・インスタンスでない）ときは命中経路は何もしない
        let mut other = cell_for(1) ^ (1u64 << 40);
        assert!(!assign_number_ic_hit(b, "mass".as_ptr(), 4, Value::Float(8.0), &mut other));
        let mut empty = 0u64;
        assert!(!assign_number_ic_hit(b, "mass".as_ptr(), 4, Value::Float(8.0), &mut empty));
        assert!(!assign_number_ic_hit(TL_NONE, "mass".as_ptr(), 4, Value::Float(8.0), &mut mass));
        assert!(matches!(field(b, 1), Some(Value::Float(f)) if f == 3.0));
    }

    // ── 入れ子のレシーバ（8-7）: 親のフィールドが持っているインスタンスのポインタ。積まない ──
    let holder = Rc::new(ClassValue {
        field_index: [("p".to_string(), 0usize), ("tag".to_string(), 1)].into_iter().collect(),
        field_count: 2,
        field_mutability_vec: vec![true, true],
        ..ClassValue::synthetic("Holder", ClassPtr::new_user("Holder"))
    });
    let child = match clone_value_at(new_inst(&vec2)) {
        Value::Instance(rc) => rc,
        other => panic!("{other:?}"),
    };
    let mut hinst = InstanceData::new_empty(holder.clone(), 0);
    assert!(hinst.store_field(0, Value::Instance(child.clone()), true));
    assert!(hinst.store_field(1, Value::Int(3), true));
    let ph = push_handle(Value::Instance(crate::interpreter::InstRef::new(hinst)));
    let mut ic = 0u64;
    let mut ccell = 0u64;
    // 読み出しの IC のセルが空のうちは空（生成コードが `get_attr_ic` で読んでセルを埋める）
    assert!(ar_attr_block(ph, "p".as_ptr(), 1, &mut ic, desc, &mut ccell).is_null());
    let cache = crate::ast::AttrCache::default();
    cache.fill(holder.desc.ic_key(), 0, crate::ast::AttrCache::PUBLIC);
    ic = cache.0.get();
    let arena_len = with_state(|s| s.borrow().arena.len());
    let cp = ar_attr_block(ph, "p".as_ptr(), 1, &mut ic, desc, &mut ccell);
    assert_eq!(cp, child.block_ptr(), "the block of the instance the field holds");
    assert_eq!(with_state(|s| s.borrow().arena.len()), arena_len, "nothing is pushed");
    // slot が持っている値がインスタンスでない・親が別のクラス（IC が外れる）・親がインスタンスでない
    cache.fill(holder.desc.ic_key(), 1, crate::ast::AttrCache::PUBLIC);
    let mut ic_tag = cache.0.get();
    assert!(ar_attr_block(ph, "tag".as_ptr(), 3, &mut ic_tag, desc, &mut ccell).is_null());
    assert!(ar_attr_block(h, "p".as_ptr(), 1, &mut ic, desc, &mut ccell).is_null());
    assert!(ar_attr_block(TL_NONE, "p".as_ptr(), 1, &mut ic, desc, &mut ccell).is_null());
}

/// `iter_begin_pinned`（object_memory_plan.md 3-1 の ⅱ の ⑤）: `list[クラス]` の要素が全部表のとおりなら、要素をアリーナへ積まずに
/// ブロックのポインタの配列とピン留めのスロットを返す。スロットの値は反復ごとにポインタを書いた要素になり、巻き戻し・詰め直しで消えない。要素は入口のコピーが
/// 生かし、イテレータを捨てると参照カウントが戻る。入れないとき（ほかの値が混ざる・空・スロットが足りない・先に積まれたエラー）は `iter_begin` と同じ。
#[test]
fn iter_begin_pinned_walks_the_elements_without_pushing_them() {
    use crate::interpreter::value::{ClassPtr, ClassValue, DirectClassDesc, DirectFieldDesc, InstanceData, RawLayout, direct_field_info};
    use crate::interpreter::native_api::{PINNED_BASE, PINNED_SLOTS};
    let own = vec![("x".to_string(), "float".to_string())];
    let vec1 = Rc::new(ClassValue {
        field_index: [("x".to_string(), 0usize)].into_iter().collect(),
        field_count: 1,
        field_mutability_vec: vec![true],
        raw_layout: RawLayout::for_class(true, &own, 1).map(Rc::new),
        ..ClassValue::synthetic("Vec1", ClassPtr::new_user("Vec1"))
    });
    let layout = vec1.raw_layout.clone().unwrap();
    #[repr(C)]
    struct Table(DirectClassDesc, [DirectFieldDesc; 1]);
    let table = Table(
        DirectClassDesc { name: "Vec1".as_ptr(), name_len: 4, n_fields: 1 },
        [DirectFieldDesc { name: "x".as_ptr(), name_len: 1, info: direct_field_info(layout.fields[0], true) }],
    );
    let desc = &table.0 as *const DirectClassDesc;
    let mut cell = 0u64;
    let new_inst = |x: f64| {
        let mut inst = InstanceData::new_empty(vec1.clone(), 0);
        assert!(inst.store_field(0, Value::Float(x), true));
        crate::interpreter::InstRef::new(inst)
    };
    let elems: Vec<_> = (0..3).map(|i| new_inst(i as f64)).collect();
    let items = crate::interpreter::ListRef::new(elems.iter().cloned().map(Value::Instance).collect());
    let lh = push_handle(Value::List(items.clone()));
    let len = || with_state(|s| s.borrow().arena.len());
    let before = len();
    let mut out = [7i64; 4];
    let it = ar_iter_begin_pinned(lh, out.as_mut_ptr(), desc, &mut cell);
    assert!(it <= -2, "an iterator handle: {it}");
    assert_eq!((out[1], out[3]), (3, PINNED_BASE), "the first pinned slot");
    assert_ne!(out[2], 0);
    assert_eq!(len(), before, "nothing is pushed");
    // 配列は要素のブロックのポインタ。要素はコピーが 1 つずつ生かす
    // SAFETY: 並びは `iter_drop` まで動かない
    let ptrs = unsafe { std::slice::from_raw_parts(out[0] as *const *mut u64, 3) }.to_vec();
    for (p, e) in ptrs.iter().zip(&elems) {
        assert_eq!(*p, e.block_ptr());
        assert_eq!(e.strong_count(), 3, "this test, the list and the snapshot");
    }
    // スロットの値は書いたポインタの要素（反復ごとに替わる）。スロットから写すと参照が 1 つ増え、捨てると戻る
    let pinned = out[3];
    for (k, p) in ptrs.iter().enumerate() {
        // SAFETY: 生成コードと同じく、スロットの値の中の `InstRef` のスロットへ要素のブロックのポインタを書く
        unsafe { *(out[2] as *mut *mut u64) = *p };
        match clone_value_at(pinned) {
            Value::Instance(r) => {
                assert!(crate::interpreter::InstRef::ptr_eq(&r, &elems[k]));
                assert_eq!(elems[k].strong_count(), 4);
            }
            other => panic!("not an instance: {other:?}"),
        }
        assert_eq!(elems[k].strong_count(), 3);
    }
    // 巻き戻し・詰め直しで消えない（スロットのハンドルのまま）
    let save = ar_arena_save();
    push_handle(Value::Float(2.5));
    assert_eq!(ar_arena_compact(pinned, save), pinned);
    assert_eq!(len() as u64, save);
    let mut kept = [0i64; 2];
    let fh = push_handle(Value::Float(3.5));
    ar_compact_many([pinned, fh].as_ptr(), 2, save, kept.as_mut_ptr());
    assert_eq!(kept, [pinned, save as i64]);
    assert!(matches!(clone_value_at(pinned), Value::Instance(_)));
    // 入れ子のループは次のスロット。捨てると同じスロットを使い直す
    let mut out2 = [7i64; 4];
    let it2 = ar_iter_begin_pinned(lh, out2.as_mut_ptr(), desc, &mut cell);
    assert_eq!(out2[3], PINNED_BASE + 1);
    ar_iter_drop(it2);
    let it2 = ar_iter_begin_pinned(lh, out2.as_mut_ptr(), desc, &mut cell);
    assert_eq!(out2[3], PINNED_BASE + 1);
    ar_iter_drop(it2);
    // 入口の後でリストを変えてもコピーが要素を生かす
    items.borrow_mut().replace_all(Vec::new());
    assert_eq!(elems[0].strong_count(), 2);
    // 並びを `iter_next_at` で進めない
    assert_eq!(ar_iter_next_at(it, -1), TL_STOP_ITER);
    assert!(take_error().is_some_and(|e| e.contains("handle run")));
    ar_iter_drop(it);
    assert!(take_error().is_none());
    for e in &elems {
        assert_eq!(e.strong_count(), 1, "dropping the iterator drops the snapshot");
    }

    // ── 入れないとき: `iter_begin` と同じ順序・`out[2]` は 0 ──
    let mixed = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Instance(elems[0].clone()), Value::Float(1.0)])));
    let empty = push_handle(Value::List(crate::interpreter::ListRef::new(Vec::new())));
    for (h, n) in [(mixed, 2), (empty, 0)] {
        let mut out = [7i64; 4];
        let it = ar_iter_begin_pinned(h, out.as_mut_ptr(), desc, &mut cell);
        assert!(it <= -2 && out[1] == n && out[2] == 0 && out[3] == 0, "{it} {out:?}");
        ar_iter_drop(it);
    }
    // スロットが全部使われていれば従来の経路
    let full = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Instance(elems[0].clone())])));
    let its: Vec<i64> = (0..PINNED_SLOTS)
        .map(|k| {
            let mut out = [7i64; 4];
            let it = ar_iter_begin_pinned(full, out.as_mut_ptr(), desc, &mut cell);
            assert_eq!(out[3], PINNED_BASE + k as i64);
            it
        })
        .collect();
    let mut out = [7i64; 4];
    let it = ar_iter_begin_pinned(full, out.as_mut_ptr(), desc, &mut cell);
    assert!(it <= -2 && out[1] == 1 && out[2] == 0, "{it} {out:?}");
    ar_iter_drop(it);
    ar_iter_drop(its[0]);
    // 先に積まれたエラー: 何も作らない（`iter_begin` と同じ）
    set_native_error("ValueError: earlier".to_string());
    let mut out = [7i64; 4];
    assert_eq!(ar_iter_begin_pinned(full, out.as_mut_ptr(), desc, &mut cell), TL_NONE);
    assert_eq!(out, [0, 0, 0, 0]);
    assert!(take_error().is_some_and(|e| e.contains("earlier")));
}

/// 3-1 の ⅲ の ③・④: ポインタの配列（`list[クラス]`）は、ピン留めの入口が配列を写さずに共有し（要素の参照カウントは変えない）、入口の後で
/// リストに書くと書く側が配列を写す（共有した配列は変わらない）。今までの入口（`iter_begin`）も要素を積む。数の配列も今までの入口で数を
/// 積む（コピーの並びを作らない）。
#[test]
fn iter_begin_reads_address_and_numeric_stores() {
    use crate::ast::ListElemKind;
    use crate::interpreter::value::{ClassPtr, ClassValue, DirectClassDesc, DirectFieldDesc, InstanceData, RawLayout, direct_field_info};
    use crate::interpreter::native_api::PINNED_BASE;
    let own = vec![("x".to_string(), "float".to_string())];
    let vec1 = Rc::new(ClassValue {
        field_index: [("x".to_string(), 0usize)].into_iter().collect(),
        field_count: 1,
        field_mutability_vec: vec![true],
        raw_layout: RawLayout::for_class(true, &own, 1).map(Rc::new),
        ..ClassValue::synthetic("Vec1", ClassPtr::new_user("Vec1"))
    });
    let layout = vec1.raw_layout.clone().unwrap();
    #[repr(C)]
    struct Table(DirectClassDesc, [DirectFieldDesc; 1]);
    let table = Table(
        DirectClassDesc { name: "Vec1".as_ptr(), name_len: 4, n_fields: 1 },
        [DirectFieldDesc { name: "x".as_ptr(), name_len: 1, info: direct_field_info(layout.fields[0], true) }],
    );
    let desc = &table.0 as *const DirectClassDesc;
    let mut cell = 0u64;
    let elems: Vec<_> = (0..3)
        .map(|i| {
            let mut inst = InstanceData::new_empty(vec1.clone(), 0);
            assert!(inst.store_field(0, Value::Float(i as f64), true));
            crate::interpreter::InstRef::new(inst)
        })
        .collect();
    let data = crate::interpreter::ListData::packed(elems.iter().cloned().map(Value::Instance).collect(), ListElemKind::Obj);
    assert_eq!(data.kind(), ListElemKind::Obj);
    let list = crate::interpreter::ListRef::from_data(data);
    let lh = push_handle(Value::List(list.clone()));
    // ピン留めの入口: 配列は要素のブロックのポインタ（リストの配列そのもの）。照合のセルは先頭の要素で埋まる
    let mut out = [7i64; 4];
    let it = ar_iter_begin_pinned(lh, out.as_mut_ptr(), desc, &mut cell);
    assert!(it <= -2, "an iterator handle: {it}");
    assert_eq!((out[1], out[3]), (3, PINNED_BASE));
    assert_ne!(cell, 0, "the first element fills the cell");
    assert_eq!(out[0], list.borrow().obj_run().map(|r| r.as_ptr() as i64).unwrap(), "the run is shared, not copied");
    // SAFETY: 並びは `iter_drop` まで動かない
    let ptrs = unsafe { std::slice::from_raw_parts(out[0] as *const *mut u64, 3) }.to_vec();
    for (p, e) in ptrs.iter().zip(&elems) {
        assert_eq!(*p, e.block_ptr());
        assert_eq!(e.strong_count(), 2, "this test and the (shared) run");
    }
    // 入口の後でリストに書くと、リストが配列を写す（共有した配列は変わらない・要素は写した配列の分だけ参照が増える）
    list.borrow_mut().pop();
    assert_eq!(list.borrow().len(), 2);
    // SAFETY: 同上
    let after = unsafe { std::slice::from_raw_parts(out[0] as *const *mut u64, 3) }.to_vec();
    assert_eq!(after, ptrs, "the shared run is unchanged");
    assert_eq!((elems[0].strong_count(), elems[2].strong_count()), (3, 2));
    ar_iter_drop(it);
    assert_eq!((elems[0].strong_count(), elems[2].strong_count()), (2, 1));
    list.borrow_mut().push(Value::Instance(elems[2].clone()));
    // 今までの入口: 要素を積む
    let mut out2 = [7i64; 2];
    let it2 = ar_iter_begin(lh, out2.as_mut_ptr());
    assert_eq!(out2[1], 3);
    // SAFETY: 並びは `iter_drop` まで動かない
    let hs = unsafe { std::slice::from_raw_parts(out2[0] as *const i64, 3) }.to_vec();
    for (h, e) in hs.iter().zip(&elems) {
        assert!(matches!(clone_value_at(*h), Value::Instance(r) if crate::interpreter::InstRef::ptr_eq(&r, e)));
    }
    ar_iter_drop(it2);
    // 数の配列も今までの入口で積む
    let fl = crate::interpreter::ListData::packed(vec![Value::Float(0.5), Value::Float(1.5)], ListElemKind::F64);
    let fh = push_handle(Value::List(crate::interpreter::ListRef::from_data(fl)));
    let mut out3 = [7i64; 2];
    let it3 = ar_iter_begin(fh, out3.as_mut_ptr());
    assert_eq!(out3[1], 2);
    // SAFETY: 同上
    let hs = unsafe { std::slice::from_raw_parts(out3[0] as *const i64, 2) }.to_vec();
    assert_eq!(format!("{:?}", hs.iter().map(|h| clone_value_at(*h)).collect::<Vec<_>>()), "[Float(0.5), Float(1.5)]");
    ar_iter_drop(it3);
}

/// 正しい UTF-8 は `str` になる（日本語を含む）。
#[test]
fn make_str_accepts_valid_utf8() {
    let text = "日本語 abc";
    let h = ar_make_str(text.as_ptr(), text.len() as i32);
    assert!(take_error().is_none());
    assert!(matches!(clone_value_at(h), Value::Str(s) if &*s == text));
    // 長さ 0 は NULL でも空文字列（`from_raw_parts` に NULL を渡さない）
    let h = ar_make_str(std::ptr::null(), 0);
    assert!(take_error().is_none());
    assert!(matches!(clone_value_at(h), Value::Str(s) if s.is_empty()));
}

/// 不正な UTF-8・負の長さ・長さのある NULL は、黙って受け取らずにエラーになる（1-4）。
#[test]
fn make_str_rejects_invalid_input() {
    let cp932 = [0x93u8, 0xfa, 0x96, 0x7b]; // 「日本」の CP932
    assert_eq!(ar_make_str(cp932.as_ptr(), cp932.len() as i32), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("not valid UTF-8")));

    assert_eq!(ar_make_str(b"abc".as_ptr(), -1), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("invalid string")));

    assert_eq!(ar_make_str(std::ptr::null(), 3), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("invalid string")));
}

/// C の文字列へは str だけ。None などや NUL を含む str は、黙って空文字列にせずエラーで NULL（1-2）。
#[test]
fn to_cstr_accepts_only_str_without_nul() {
    let h = ar_make_str(b"abc".as_ptr(), 3);
    let p = ar_to_cstr(h);
    assert!(!p.is_null());
    assert_eq!(unsafe { std::ffi::CStr::from_ptr(p as *const std::ffi::c_char) }.to_bytes(), b"abc");
    assert!(take_error().is_none());

    assert!(ar_to_cstr(TL_NONE).is_null());
    assert!(take_error().is_some_and(|e| e.contains("needs a str") && e.contains("NoneType")));

    let h = ar_make_str(b"a\0b".as_ptr(), 3);
    assert!(ar_to_cstr(h).is_null());
    assert!(take_error().is_some_and(|e| e.contains("NUL")));
}

/// 数値でない値は 0 にせずエラーにする。最初のエラーを残す。数値どうしは C の暗黙の変換のまま（7-12）。
#[test]
fn to_int_and_to_float_reject_non_numbers() {
    let s = ar_make_str(b"abc".as_ptr(), 3);
    assert_eq!(ar_pending_error(), 0);
    assert_eq!(ar_to_int(s), 0);
    assert_eq!(ar_pending_error(), 1);
    // 2 つ目のエラーで 1 つ目を上書きしない
    assert_eq!(ar_to_float(TL_NONE), 0.0);
    assert!(take_error().is_some_and(|e| e.contains("int argument must be a number") && e.contains("'str'")));
    assert_eq!(ar_pending_error(), 0);
    assert_eq!(ar_to_float(TL_NONE), 0.0);
    assert!(take_error().is_some_and(|e| e.contains("float argument") && e.contains("NoneType")));
    let xs = ar_make_list(std::ptr::null(), 0);
    assert_eq!(ar_to_int(xs), 0);
    assert!(take_error().is_some_and(|e| e.contains("'list'")));
    // 数値どうし
    assert_eq!(ar_to_int(push_handle(Value::Float(3.7))), 3);
    assert_eq!(ar_to_int(TL_TRUE), 1);
    assert_eq!(ar_to_int(push_handle(Value::Int(1 << 40))), 1 << 40);
    assert_eq!(ar_to_float(push_handle(Value::Int(5))), 5.0);
    assert!(take_error().is_none());
}

/// `bool` の引数は `True` / `False` だけ。以前は `True` 以外を黙って偽にしていた（7-12）。
#[test]
fn to_bool_accepts_only_bools() {
    assert_eq!(ar_to_bool(TL_TRUE), 1);
    assert_eq!(ar_to_bool(TL_FALSE), 0);
    assert!(take_error().is_none());
    // 小さい整数はアリーナに入らない（番号で表す）ので、型名を取り違えない
    assert_eq!(ar_to_bool(push_handle(Value::Int(1))), 0);
    assert!(take_error().is_some_and(|e| e.contains("must be a bool") && e.contains("'int'")));
    assert_eq!(ar_to_bool(TL_NONE), 0);
    assert!(take_error().is_some_and(|e| e.contains("NoneType")));
}

/// `char*` の戻り値は bytes、ほかのポインタは借用の Ptr、NULL は None（4-3）。
#[test]
fn raw_pointer_returns() {
    let text = b"hi\0";
    let h = ar_make_bytes(text.as_ptr(), 2);
    assert!(matches!(clone_value_at(h), Value::Bytes(b) if &*b == b"hi"));
    assert!(matches!(clone_value_at(ar_make_bytes(std::ptr::null(), 0)), Value::Bytes(b) if b.is_empty()));
    assert_eq!(ar_make_ptr(0, b"void".as_ptr(), 4), TL_NONE);
    let p = ar_make_ptr(0x1000, b"Db".as_ptr(), 2);
    match clone_value_at(p) {
        Value::Ptr(p) => {
            assert_eq!(p.elem_type(), "Db");
            assert!(p.release().unwrap_err().contains("borrowed"), "Arrow never frees a raw pointer");
        }
        other => panic!("{other:?}"),
    }
    assert!(take_error().is_none());
}

/// `const char*` の引数は bytes か None。str・NUL を含む bytes はエラー（4-3・D-13）。
#[test]
fn bytes_arg_takes_bytes_or_none() {
    let b = push_handle(Value::bytes(b"abc".to_vec()));
    let p = ar_bytes_arg(b);
    assert_eq!(unsafe { std::ffi::CStr::from_ptr(p as *const std::ffi::c_char) }.to_bytes(), b"abc");
    assert!(ar_bytes_arg(TL_NONE).is_null());
    assert!(take_error().is_none(), "None is NULL, not an error");
    let s = ar_make_str(b"abc".as_ptr(), 3);
    assert!(ar_bytes_arg(s).is_null());
    assert!(take_error().is_some_and(|e| e.contains("needs bytes, not 'str'") && e.contains("encode")));
    let nul = push_handle(Value::bytes(b"a\0b".to_vec()));
    assert!(ar_bytes_arg(nul).is_null());
    assert!(take_error().is_some_and(|e| e.contains("NUL")));
}

/// `void*` / 構造体ポインタの引数は Ptr（要素型を照合）か None（4-3）。
#[test]
fn ptr_arg_checks_the_element_type() {
    let db = ar_make_ptr(0x2000, b"Db".as_ptr(), 2);
    assert_eq!(ar_ptr_arg(db, b"Db".as_ptr(), 2), 0x2000);
    assert_eq!(ar_ptr_arg(db, b"void".as_ptr(), 4), 0x2000, "any Ptr goes to void*");
    assert_eq!(ar_ptr_arg(TL_NONE, b"Db".as_ptr(), 2), 0);
    assert!(take_error().is_none());
    assert_eq!(ar_ptr_arg(db, b"File".as_ptr(), 4), 0);
    assert!(take_error().is_some_and(|e| e.contains("Ptr[File]") && e.contains("Ptr[Db]")));
    assert_eq!(ar_ptr_arg(push_handle(Value::Int(1 << 40)), b"void".as_ptr(), 4), 0);
    assert!(take_error().is_some_and(|e| e.contains("needs a Ptr or None") && e.contains("'int'")));
}

/// 名前を受け取るコールバックも同じ検査を通る（不正なら呼び出しのエラー）。
#[test]
fn name_callbacks_reject_invalid_utf8() {
    let bad = [0xffu8, 0xfe];
    assert_eq!(ar_get_global(bad.as_ptr(), bad.len() as i32), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("global name") && e.contains("not valid UTF-8")));
}

/// `fn_typed_ptr`・`typed_error`（speed_plan.md 2-12）: 関数の値の typed 変種のポインタは、`.arc` の関数で形が合うときだけ返す。関数の値に付いた入口
/// （`FnValue::native`）からも返す。typed 変種の例外はエラーとして積む（先のエラーを上書きしない）。
#[test]
fn typed_variant_of_a_function_value() {
    use crate::interpreter::value::{AbiTy, FnValue, NativeFnRef, TypedSig};
    use std::sync::atomic::AtomicUsize;
    let native = |params: Vec<AbiTy>, ret: AbiTy, globals: Option<u32>, ptr: usize| {
        std::sync::Arc::new(NativeFnRef {
            lib_path: std::path::PathBuf::new(),
            fn_name: "f".into(),
            n_params: params.len(),
            min_params: params.len(),
            param_defaults: Vec::new(),
            param_mutabilities: vec![false; params.len()],
            ptr_params: Vec::new(),
            cached_fn_ptr: AtomicUsize::new(0),
            typed_fn_ptr: AtomicUsize::new(ptr),
            typed_sig: (ptr != 0).then_some(TypedSig { params, ret }),
            unavailable: None,
            globals,
            from_rust: false,
        })
    };
    // 形: 下位から 2 ビットずつ、戻り値・仮引数の順（1 = int・2 = float）
    let (if_f, ii_i) = (2 | 1 << 2 | 2 << 4, 1 | 1 << 2 | 1 << 4);
    let value = |r| push_handle(Value::NativeFunction(r));
    let h = value(native(vec![AbiTy::I64, AbiTy::F64], AbiTy::F64, Some(0), 0x1234));
    assert_eq!(ar_fn_typed_ptr(h, if_f), 0x1234);
    for other in [ii_i, 2 | 1 << 2, if_f | 1 << 6, 2 | 2 << 2 | 1 << 4, 1 | 1 << 2 | 2 << 4, 0] {
        assert_eq!(ar_fn_typed_ptr(h, other), 0, "{other:b}");
    }
    // typed 変種が無い・C / C++ の関数・関数でない値・無いハンドル
    assert_eq!(ar_fn_typed_ptr(value(native(vec![AbiTy::I64, AbiTy::F64], AbiTy::F64, Some(0), 0)), if_f), 0);
    assert_eq!(ar_fn_typed_ptr(value(native(vec![AbiTy::I64, AbiTy::F64], AbiTy::F64, None, 0x1234)), if_f), 0);
    assert_eq!(ar_fn_typed_ptr(push_handle(Value::Int(1)), if_f), 0);
    assert_eq!(ar_fn_typed_ptr(i64::MAX, if_f), 0);
    // 関数の値（入口が付いているときだけ）
    let plain = Rc::new(FnValue {
        native: Default::default(),
        capture_plan: Default::default(),
        closure: None,
        name: "f".into(),
        params: Vec::new(),
        body: Rc::from(Vec::new()),
        captured_env: Default::default(),
        return_type: None,
        vm_chunk: None,
        globals: 0,
        bound: None,
        qualname: None,
        owner_class: None,
        group: None,
    });
    let h = push_handle(Value::Function(crate::interpreter::PtRef::new(plain.clone())));
    assert_eq!(ar_fn_typed_ptr(h, ii_i), 0);
    let _ = plain.native.set(native(vec![AbiTy::I64, AbiTy::I64], AbiTy::I64, Some(0), 0x40));
    assert_eq!(ar_fn_typed_ptr(h, ii_i), 0x40);

    let (kind, msg) = ("ValueError", "negative");
    let err = ErrSlot { type_ptr: kind.as_ptr(), type_len: kind.len() as u64, msg_ptr: msg.as_ptr(), msg_len: msg.len() as u64, ..ErrSlot::default() };
    ar_typed_error(&err);
    assert_eq!(ar_fn_typed_ptr(h, ii_i), 0, "a pending error");
    let again = ErrSlot { msg_len: 3, ..err };
    ar_typed_error(&again);
    assert_eq!(take_error().as_deref(), Some("ValueError: negative"), "the first error stays");
}

/// 実行時のエラーのスロット（object_memory_plan.md 3-20 の ⅰ）: ゼロ除算・int の溢れ・typed 変種のエラーは、組み込みの例外の型記述子と文面で
/// 積み、インタープリターへ渡す文字列は以前と同じ。先に積まれたエラーは残る。組み込みの例外でない名前は文字列のまま積む。
#[test]
fn runtime_errors_are_builtin_descriptors_with_the_old_text() {
    use crate::interpreter::value::ClassPtr;
    assert!(take_error().is_none());
    ar_zero_div(0);
    assert_eq!(crate::interpreter::native_api::pending_builtin_class(), Some(ClassPtr::builtin("ZeroDivisionError")));
    let want = format!("ZeroDivisionError: {}", crate::interpreter::ops::ZERO_DIV_MESSAGES[0]);
    assert_eq!(take_error(), Some(want));
    assert_eq!(crate::interpreter::native_api::pending_builtin_class(), None);

    ar_int_overflow(1);
    assert_eq!(crate::interpreter::native_api::pending_builtin_class(), Some(ClassPtr::builtin("OverflowError")));
    ar_zero_div(0);
    let want = format!("OverflowError: {}", crate::interpreter::ops::ARITH_ERRORS[1].1);
    assert_eq!(take_error(), Some(want), "the first error stays");

    let slot = |kind: &'static str, msg: &'static str| ErrSlot {
        type_ptr: kind.as_ptr(),
        type_len: kind.len() as u64,
        msg_ptr: msg.as_ptr(),
        msg_len: msg.len() as u64,
        ..ErrSlot::default()
    };
    ar_typed_error(&slot("ValueError", "negative"));
    assert_eq!(crate::interpreter::native_api::pending_builtin_class(), Some(ClassPtr::builtin("ValueError")));
    assert_eq!(take_error().as_deref(), Some("ValueError: negative"));
    ar_typed_error(&slot("NotAnException", "x"));
    assert_eq!(crate::interpreter::native_api::pending_builtin_class(), None);
    assert_eq!(take_error().as_deref(), Some("NotAnException: x"));
    ar_typed_error(&slot("", ""));
    assert_eq!(take_error().as_deref(), Some("RuntimeError: "));
}

/// `raise_value`（3-20 の ⅱ）: 生成コードの `raise <値>` は値と位置をエラーのスロットに積むだけで、インタープリターの例外にするのは渡すとき
/// （`take_error`）。渡すと `current_exception` に例外が置かれ（位置のフィールドとフレーム）、フラグの文字列が返る。先に積まれたエラーは残る。
#[test]
fn a_compiled_raise_becomes_the_exception_when_handed_over() {
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let exc = interp.make_internal_raised_error("ValueError: boom").expect("a built-in exception").exception;
    let line_of = |v: &Value| match v {
        Value::Instance(i) => {
            let b = i.borrow();
            b.class().field_index.get("line").and_then(|&idx| b.field_value(idx))
        }
        _ => None,
    };
    let file = "m.ar";
    let h = push_handle(exc.clone());
    ar_raise_value(h, file.as_ptr(), file.len() as i32, 7, 3);
    assert!(interp.take_current_exception().is_none(), "nothing is handed to the interpreter yet");
    assert!(!matches!(line_of(&exc), Some(Value::Int(7))), "the position is written when it is handed over");
    assert_eq!(take_error().as_deref(), Some(crate::interpreter::RAISE_SENTINEL));
    let raised = interp.take_current_exception().expect("the raised exception");
    assert!(matches!(&raised.exception, Value::Instance(a) if matches!(&exc, Value::Instance(b) if crate::interpreter::InstRef::ptr_eq(a, b))));
    assert!(matches!(line_of(&raised.exception), Some(Value::Int(7))));
    assert_eq!((&*raised.frames[0].file, raised.frames[0].line, raised.frames[0].col), (file, 7, 3));

    set_argument_error("ValueError: earlier".to_string());
    ar_raise_value(h, file.as_ptr(), file.len() as i32, 8, 1);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"), "the first error stays");
    assert!(interp.take_current_exception().is_none());

    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
    ar_raise_value(h, file.as_ptr(), file.len() as i32, 9, 1);
    assert_eq!(take_error().as_deref(), Some("NativeError: interpreter not set for raise"));
}

/// 実行時の表の `push_frame`（object_memory_plan.md 4-2 の ⅰ・D-7 のエラースタック）: 積まれたエラーへ生成コードのフレームの枠を足し、渡すときに
/// 例外の枠の後ろへつなぐ（文字列・組み込みの例外は例外にしてから）。渡した例外は「呼んだ側の枠がまだ無い」印を持つ。何も積まれていなければ
/// 捨てる。積み直すと前の枠は消える。
#[test]
fn compiled_frames_are_added_to_the_pending_error() {
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let site = |line: i64, f: &'static str| crate::interpreter::native_api::ArRaiseSite {
        file: "<compiled:m>".as_ptr(),
        file_len: 12,
        line,
        col: 5,
        fn_name: f.as_ptr(),
        fn_len: f.len() as i64,
    };
    let names = |r: &crate::interpreter::RaisedError| r.frames.iter().map(|f| (f.fn_name.clone(), f.line)).collect::<Vec<_>>();
    // 何も積まれていない: 捨てる
    ar_push_frame(&site(1, "lost"));
    assert!(take_error().is_none());
    // 組み込みの例外（ゼロ除算）: 例外にして枠をつなぐ
    ar_zero_div(0);
    ar_push_frame(&site(3, "d"));
    ar_push_frame(&site(9, "e"));
    assert_eq!(take_error().as_deref(), Some(crate::interpreter::RAISE_SENTINEL));
    assert!(std::mem::take(&mut interp.native_frame_due), "the caller's frame is due");
    let raised = interp.take_current_exception().expect("the exception");
    assert_eq!(names(&raised), [("d".to_string(), 3), ("e".to_string(), 9)]);
    assert_eq!(&*raised.frames[0].file, "<compiled:m>");
    // 枠の無いエラーは以前と同じ文字列
    ar_zero_div(0);
    assert!(take_error().is_some_and(|e| e.starts_with("ZeroDivisionError: ")));
    assert!(!std::mem::take(&mut interp.native_frame_due));
    // 積み直すと前の枠は消える
    set_argument_error("ValueError: first".to_string());
    ar_push_frame(&site(4, "old"));
    let _ = take_error();
    let _ = interp.take_current_exception();
    interp.native_frame_due = false;
    // 送出した場で組んだ例外（`Thrown`）: 送出の箇所の枠の後ろへ
    let exc = interp.make_internal_raised_error("ValueError: boom").expect("a built-in exception").exception;
    let span = crate::token::Span { file: "<compiled:m>".into(), line: 2, col: 9 };
    crate::interpreter::native_api::set_thrown_error(crate::interpreter::raise_site::build_raised_error(exc, &span, "h"));
    ar_push_frame(&site(6, "g"));
    // `except` の入口が取り出しても同じ枠
    let raised = crate::interpreter::native_api::take_runtime_catchable().expect("a catchable exception");
    assert_eq!(names(&raised), [("h".to_string(), 2), ("g".to_string(), 6)]);
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// typed の入口の `ErrSlot`（object_memory_plan.md 4-2 の ⅱ）: 箇所が無ければ以前と同じ文字列、あれば例外を組んで箇所の枠をつなぐ。
/// `raise` なら最初の箇所が送出の位置、演算のエラーなら枠だけ。`ERR_SLOT_SITES` を超えた分は省いた数の枠 1 つ。生成コードが書くオフセット。
#[test]
fn typed_err_slot_carries_sites() {
    use crate::interpreter::native_api::{ArRaiseSite, ErrSlot, TypedAbiError};
    // 組み込みの例外のクラス（`raise_site::BUILTIN_EXCEPTIONS`）はインタープリターが登録する
    let _interp = crate::interpreter::Interpreter::new();
    assert_eq!(std::mem::offset_of!(ErrSlot, n_sites), 32);
    assert_eq!(std::mem::offset_of!(ErrSlot, raised), 40);
    assert_eq!(std::mem::offset_of!(ErrSlot, sites), 48);
    let max = crate::arc_format::ERR_SLOT_SITES;
    let names: Vec<String> = (0..max + 4).map(|i| format!("f{i}")).collect();
    let sites: Vec<ArRaiseSite> = names
        .iter()
        .enumerate()
        .map(|(i, f)| ArRaiseSite { file: "<compiled:m>".as_ptr(), file_len: 12, line: 10 + i as i64, col: 5, fn_name: f.as_ptr(), fn_len: f.len() as i64 })
        .collect();
    let slot = |ty: &'static str, msg: &'static str, n: usize, raised: u64| {
        let mut e = ErrSlot { type_ptr: ty.as_ptr(), type_len: ty.len() as u64, msg_ptr: msg.as_ptr(), msg_len: msg.len() as u64, ..ErrSlot::default() };
        for (i, s) in sites.iter().take(n.min(max)).enumerate() {
            e.sites[i] = std::mem::MaybeUninit::new(s as *const ArRaiseSite);
        }
        e.n_sites = n as u64;
        e.raised = raised;
        e
    };
    let frames = |r: &crate::interpreter::RaisedError| r.frames.iter().map(|f| (f.fn_name.clone(), f.line)).collect::<Vec<_>>();
    // 箇所が無い（cpp の中継）: 文字列
    assert!(matches!(slot("ValueError", "x", 0, 0).into_typed_error(), TypedAbiError::Text(t) if t == "ValueError: x"));
    // 組み込みでない名前: 文字列のまま（黙って別の例外にしない）
    assert!(matches!(slot("NoSuchError", "x", 1, 1).into_typed_error(), TypedAbiError::Text(t) if t == "NoSuchError: x"));
    // `raise`: 送出の箇所の枠のあとに呼び出しの箇所
    let TypedAbiError::Raised(r) = slot("ValueError", "boom", 3, 1).into_typed_error() else { panic!("raised") };
    assert_eq!(frames(&r), [("f0".to_string(), 10), ("f1".to_string(), 11), ("f2".to_string(), 12)]);
    assert_eq!(&*r.frames[0].file, "<compiled:m>");
    // 演算のエラー: 枠だけ
    let TypedAbiError::Raised(r) = slot("ZeroDivisionError", "integer division by zero", 2, 0).into_typed_error() else { panic!("raised") };
    assert_eq!(frames(&r), [("f0".to_string(), 10), ("f1".to_string(), 11)]);
    // 箇所の列を超えた: 16 個の枠と、省いた数の枠
    let TypedAbiError::Raised(r) = slot("ValueError", "deep", max + 4, 1).into_typed_error() else { panic!("raised") };
    assert_eq!(r.frames.len(), max + 1);
    assert_eq!(r.frames[max].fn_name, "<4 compiled frames omitted>");
    assert_eq!(r.frames[max - 1].fn_name, format!("f{}", max - 1));
}

/// `subscript_num`・`subscript_lit_num`・`subscript_key`・`contains_key`（speed_plan.md 2-15）: ボックスを作らないキーの添字と `in` は、値のキーの経路（`subscript`・`cond_binop`）と同じ答え・エラー。
/// エラーが積まれていれば何もしない。知らないキーの種類は誤り。
#[test]
fn raw_keys_agree_with_boxed_keys() {
    use crate::interpreter::DictData;
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let list = |items: Vec<Value>| Value::List(crate::interpreter::ListRef::new(items));
    let mut d = DictData::new("Any".into(), "Any".into());
    for (k, v) in [(Value::str("a"), Value::Int(1)), (Value::Int(7), Value::Float(2.5)), (Value::str(""), Value::str("empty"))] {
        crate::interpreter::Interpreter::dict_set_pure(&mut d, k, v).unwrap();
    }
    let objs = [
        list(vec![Value::Int(10), Value::Float(1.5), Value::str("a")]),
        Value::Dict(crate::interpreter::DictRef::new(d)),
        Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(vec![Value::Int(3), Value::str("x")]))),
        Value::str("aé"),
        Value::Set(crate::interpreter::SetRef::new(vec![Value::Int(7), Value::str("a")].into())),
        Value::Int(5),
        Value::None,
        // 決まった持ち手で返る値（2-31: 積まずに返す）・非 ASCII の文字（1 文字の経路）
        list(vec![Value::Int(5), Value::None, Value::Bool(true), Value::Int(-3), Value::Bool(false), Value::Int(255), Value::Int(256)]),
        Value::str("日本語x"),
    ];
    let shown = |h: i64| format!("{:?} / {:?}", clone_value_at(h), take_error());
    for obj in &objs {
        let h = push_handle(obj.clone());
        for n in [-8, -4, -1, 0, 1, 2, 3, 5, 6, 7, 300] {
            let boxed = shown(ar_subscript(h, ar_make_int(n)));
            // 今までの入口（`eval_subscript`）とも同じ（`subscript` と 107 は同じ高速パスを通るので、それだけでは照らせない）
            let entry = match interp.eval_subscript(obj.clone(), Value::Int(n)) {
                Ok(v) => format!("{v:?} / None"),
                Err(e) => format!("{:?} / {:?}", Value::None, Some(e)),
            };
            assert_eq!(boxed, entry, "{obj:?}[{n}] against the entry");
            assert_eq!(shown(ar_subscript_key(h, 0, n, 0)), boxed, "{obj:?}[{n}]");
            assert_eq!(shown(ar_subscript_key(h, 1, ar_make_int(n), 0)), boxed);
            let boxed = (ar_cond_binop(OP_IN, ar_make_int(n), h), take_error());
            assert_eq!((ar_contains_key(h, 0, n, 0), take_error()), boxed, "{n} in {obj:?}");
            assert_eq!((ar_contains_key(h, 1, ar_make_int(n), 0), take_error()), boxed);
            for kind in [0, 1] {
                let boxed = (ar_subscript_num(h, ar_make_int(n), 1, kind), take_error());
                assert_eq!((ar_subscript_num(h, n, 0, kind), take_error()), boxed, "{obj:?}[{n}] as {kind}");
            }
        }
        for t in ["a", "", "é", "nothing"] {
            let key_h = ar_make_str(t.as_ptr(), t.len() as i32);
            let (p, n) = (t.as_ptr() as i64, t.len() as i64);
            let boxed = shown(ar_subscript(h, key_h));
            assert_eq!(shown(ar_subscript_key(h, 2, p, n)), boxed, "{obj:?}[{t:?}]");
            let boxed = (ar_cond_binop(OP_IN, key_h, h), take_error());
            assert_eq!((ar_contains_key(h, 2, p, n), take_error()), boxed, "{t:?} in {obj:?}");
            for kind in [0, 1] {
                let boxed = (ar_subscript_num(h, key_h, 1, kind), take_error());
                assert_eq!((ar_subscript_lit_num(h, t.as_ptr(), t.len() as i32, kind), take_error()), boxed, "{obj:?}[{t:?}] as {kind}");
            }
        }
    }
    let h = push_handle(objs[0].clone());
    assert_eq!(ar_subscript_key(h, 9, 0, 0), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("unknown key kind 9")));
    assert_eq!(ar_contains_key(h, -1, 0, 0), 0);
    assert!(take_error().is_some_and(|e| e.contains("unknown key kind -1")));
    // エラーが積まれている
    with_state(|s| s.borrow_mut().error.set("ValueError: before".into()));
    assert_eq!((ar_subscript_key(h, 0, 0, 0), ar_contains_key(h, 0, 10, 0)), (TL_NONE, 0));
    assert_eq!((ar_subscript_num(h, 0, 0, 0), ar_subscript_lit_num(h, b"a".as_ptr(), 1, 0)), (0, 0));
    assert_eq!(take_error().as_deref(), Some("ValueError: before"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// `enum_member_ic`・`eq_enum_member`（speed_plan.md 2-16）: enum のメンバーの読みは箇所ごとに 1 回だけ引き、比較は借りたまま。別のインタープリタから呼ばれたら
/// 覚えた値を捨てる。無い名前・enum でない名前は今までの読みの誤り。
#[test]
fn enum_members_are_remembered_per_interpreter() {
    let prepare = || {
        let src = "enum Color:\n    RED = 1\n    BLUE = 3\nclass C:\n    const K: int = 7\n";
        let tokens = crate::lexer::Lexer::new(src, "").tokenize();
        let mut stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse error");
        let (errors, _, _) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
        assert!(errors.is_empty(), "{errors:?}");
        let mut interp = Box::new(crate::interpreter::Interpreter::new());
        for s in &stmts {
            interp.exec(s).unwrap();
        }
        interp
    };
    let class_of = |h: i64| match clone_value_at(h) {
        Value::Instance(i) => i.borrow().class_desc(),
        other => panic!("{other:?}"),
    };
    let mut cells = [0u64; 4];
    let [red, blue, missing, konst] = &mut cells;
    let read = |cell: &mut u64, class: &str, name: &str| {
        ar_enum_member_ic(cell, class.as_ptr(), class.len() as i32, name.as_ptr(), name.len() as i32)
    };
    let eq = |h: i64, cell: &mut u64, name: &str| {
        ar_eq_enum_member(h, cell, b"Color".as_ptr(), 5, name.as_ptr(), name.len() as i32)
    };
    let mut first = prepare();
    with_state(|s| s.borrow_mut().interp_ptr = &mut *first);
    let h = read(red, "Color", "RED");
    let id = class_of(h);
    assert_eq!(class_of(read(red, "Color", "RED")), id);
    let b = read(blue, "Color", "BLUE");
    assert_eq!((eq(h, red, "RED"), eq(b, red, "RED"), eq(b, blue, "BLUE"), eq(ar_make_int(1), red, "RED")), (1, 0, 1, 0));
    assert!(take_error().is_none());
    assert_eq!(read(missing, "Color", "GREEN"), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("GREEN")));
    assert_eq!(eq(h, missing, "GREEN"), 0);
    assert!(take_error().is_some_and(|e| e.contains("GREEN")));
    assert_eq!(read(missing, "Nothing", "GREEN"), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("Nothing")));
    // enum でない値は覚えないが、読める
    assert!(matches!(clone_value_at(read(konst, "C", "K")), Value::Int(7)));
    // エラーが積まれている
    with_state(|s| s.borrow_mut().error.set("ValueError: before".into()));
    assert_eq!((read(red, "Color", "RED"), eq(h, red, "RED")), (TL_NONE, 0));
    assert_eq!(take_error().as_deref(), Some("ValueError: before"));
    // 別のインタープリタ（同じセル）
    let mut second = prepare();
    with_state(|s| s.borrow_mut().interp_ptr = &mut *second);
    let member = read(red, "Color", "RED");
    let other = class_of(member);
    assert_eq!(eq(h, red, "RED"), ar_cond_binop(OP_EQ, h, member), "a member of the other interpreter's enum");
    assert_ne!(other, id);
    with_state(|s| s.borrow_mut().interp_ptr = &mut *first);
    assert_eq!(class_of(read(red, "Color", "RED")), id);
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// `construct_args`（speed_plan.md 2-6）: 数をボックスに入れない生成は、ボックスに入れて渡す `construct_ic` と同じ結果・同じエラー。直接作れるときは引数を
/// 積まない（増えるスロットは結果の 1 つ）。作りたてのフラグのある値はスロットから取り出し、写さずに格納する。フラグの無い値は写す。
#[test]
fn construct_args_agrees_with_construct_ic() {
    let src = "class B:\n    mut name: str\n    mut x: float\n    mut n: int\n    mut xs: list[int]\n\n\
               class N:\n    mut name: str\n    mut small: int8\n\n\
               class R:\n    mut x: float\n    let k: int32\n\n\
               class O:\n    mut name: str\n    mut twice: int\n    fn __init__(mut self, let n: int) -> None:\n        self.name = \"o\"\n        self.twice = n * 2\n\n\
               class E(Error):\n    mut msg: str\n    mut num: int\n\n\
               class L:\n    mut name: str\n    let k: int\n    let xs: list[int]\n\n\
               fn not_a_class(let a: int) -> int:\n    return a + 1\n";
    let stmts = crate::parser::Parser::new(crate::lexer::Lexer::new(src, "t.ar").tokenize(), None).parse_program().expect("parse");
    let mut interp = crate::interpreter::Interpreter::new();
    for s in &stmts {
        interp.exec(s).expect("exec");
    }
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let h = |v: i64| ArArg { kind: 0, a: v };
    let int = |v: i64| ArArg { kind: 1, a: v };
    let float = |v: f64| ArArg { kind: 2, a: v.to_bits() as i64 };
    let len = || with_state(|s| s.borrow().arena.len());
    let args_call = |cell: &mut u64, name: &str, args: &[ArArg], mask: u32, fresh: u32| {
        ar_construct_args(cell, name.as_ptr(), name.len() as i32, args.as_ptr(), args.len() as i32, mask, fresh)
    };
    let ic_call = |cell: &mut u64, name: &str, args: &[i64], mask: u32| {
        ar_construct_ic(cell, name.as_ptr(), name.len() as i32, args.as_ptr(), args.len() as i32, mask)
    };
    let boxed = |a: &ArArg| match a.kind {
        1 => push_handle(Value::Int(a.a)),
        2 => push_handle(Value::Float(f64::from_bits(a.a as u64))),
        _ => a.a,
    };
    let text = |h: i64| format!("{:?}", clone_value_at(h));
    let name = push_handle(Value::str("b"));
    let xs = push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(1)])));
    // 同じ結果・同じエラー（1 回目は名前から、2 回目はセルから）
    let cases: Vec<(&str, Vec<ArArg>)> = vec![
        ("B", vec![h(name), float(1.5), int(3), h(xs)]),
        ("B", vec![h(name), int(1), int(3), h(xs)]),
        ("B", vec![h(name), float(1.5), float(3.0), h(xs)]),
        ("B", vec![int(1), float(1.5), int(3), h(xs)]),
        ("B", vec![h(name), float(1.5), int(3)]),
        ("B", vec![]),
        ("N", vec![h(name), int(5)]),
        ("N", vec![h(name), int(500)]),
        ("R", vec![float(1.5), int(7)]),
        ("R", vec![float(1.5), int(1 << 40)]),
        ("O", vec![int(21)]),
        ("E", vec![h(name), int(2)]),
        ("not_a_class", vec![int(1)]),
        ("missing", vec![int(1)]),
    ];
    for (class, args) in &cases {
        let (mut c1, mut c2) = (0u64, 0u64);
        for round in 0..2 {
            let handles: Vec<i64> = args.iter().map(boxed).collect();
            let want = ic_call(&mut c1, class, &handles, 0);
            let want = (text(want), take_error());
            let got = args_call(&mut c2, class, args, 0, 0);
            assert_eq!((text(got), take_error()), want, "{class} {} args, round {round}", args.len());
            assert_eq!(c2, c1, "{class}");
        }
    }
    // 直接作るとき、積むのは結果だけ
    let mut cell = 0u64;
    args_call(&mut cell, "B", &cases[0].1, 0, 0);
    let before = len();
    args_call(&mut cell, "B", &cases[0].1, 0, 0);
    assert_eq!(len(), before + 1);
    // `let` のフィールドは書けないフラグ
    let l = args_call(&mut 0u64, "L", &[h(name), int(4), h(xs)], 0, 0);
    let Value::Instance(l) = clone_value_at(l) else { panic!() };
    let marks = { let inst = l.borrow(); (0..inst.field_count()).filter_map(|i| inst.field_mutable(i)).collect::<Vec<_>>() };
    assert_eq!(marks, [true, false, false]);
    // 作りたてのフラグ: 値を取り出して写さない。フラグが無ければ写す
    let list_of = |b: i64| match clone_value_at(b) {
        Value::Instance(i) => match i.borrow().field_value(3) {
            Some(Value::List(l)) => l.addr(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let new_list = || push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(1)])));
    let ptr = |h: i64| match clone_value_at(h) {
        Value::List(l) => l.addr(),
        other => panic!("{other:?}"),
    };
    let fresh = new_list();
    let p = ptr(fresh);
    let b = args_call(&mut cell, "B", &[h(name), float(1.0), int(1), h(fresh)], 0, 1 << 4);
    assert_eq!(list_of(b), p);
    assert!(matches!(clone_value_at(fresh), Value::None), "taken out of its slot");
    for mask in [0, 1 << 4] {
        let kept = new_list();
        let b = args_call(&mut cell, "B", &[h(name), float(1.0), int(1), h(kept)], mask, 0);
        assert_ne!(list_of(b), ptr(kept));
    }
    // 作りたてのフラグがあっても、ほかの持ち手のある値は写す
    let shared = crate::interpreter::ListRef::new(vec![Value::Int(1)]);
    let s = push_handle(Value::List(shared.clone()));
    let b = args_call(&mut cell, "B", &[h(name), float(1.0), int(1), h(s)], 0, 1 << 4);
    assert_ne!(list_of(b), shared.addr());
    // 決まったスロット（小さい整数・None）はフラグがあっても取り出さない
    let small = ar_make_int(3);
    args_call(&mut cell, "B", &[h(name), float(1.0), h(small), h(xs)], 0, 1 << 3);
    assert!(matches!(clone_value_at(ar_make_int(3)), Value::Int(3)));
    // 先に積まれたエラーがあれば何も作らず、スロットも取り出さない
    let fresh = new_list();
    let before = len();
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(args_call(&mut cell, "B", &[h(name), float(1.0), h(TL_NONE), h(fresh)], 0, 1 << 4), TL_NONE);
    assert_eq!(len(), before);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    assert!(matches!(clone_value_at(fresh), Value::List(_)));
    super::abort_native_call(outermost);
}

/// `assign_attr_fresh`（speed_plan.md 2-6）: 作りたての値の格納は、値をスロットから取り出す（いちばん上ならスロットごと消す）。写すかどうか・エラーは
/// `assign_attr_ic` と同じ。
#[test]
fn assign_attr_fresh_takes_the_value() {
    let src = "class B:\n    mut name: str\n    mut xs: list[int]\n    let k: list[int]\n";
    let stmts = crate::parser::Parser::new(crate::lexer::Lexer::new(src, "t.ar").tokenize(), None).parse_program().expect("parse");
    let mut interp = crate::interpreter::Interpreter::new();
    for s in &stmts {
        interp.exec(s).expect("exec");
    }
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let new_list = || push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(1)])));
    let args = [push_handle(Value::str("b")), new_list(), new_list()];
    let mut cell = 0u64;
    let b = ar_construct_ic(&mut cell, b"B".as_ptr(), 1, args.as_ptr(), 3, 0);
    let len = || with_state(|s| s.borrow().arena.len());
    let ptr = |h: i64| match clone_value_at(h) {
        Value::List(l) => l.addr(),
        other => panic!("{other:?}"),
    };
    let field = || match clone_value_at(b) {
        Value::Instance(i) => match i.borrow().field_value(1) {
            Some(Value::List(l)) => l.addr(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let mut ic = 0u64;
    let mut assign = |name: &str, v: i64| ar_assign_attr_fresh(b, name.as_ptr(), name.len() as i32, v, &mut ic);
    // いちばん上: 写さず、スロットが消える（1 回目は名前から、2 回目は IC から）
    for _ in 0..2 {
        let v = new_list();
        let (p, before) = (ptr(v), len());
        assign("xs", v);
        assert_eq!((field(), len()), (p, before - 1));
    }
    // いちばん上でない: スロットは空になるだけ
    let v = new_list();
    let above = push_handle(Value::str("above"));
    let (p, before) = (ptr(v), len());
    assign("xs", v);
    assert_eq!((field(), len()), (p, before));
    assert!(matches!(clone_value_at(v), Value::None) && matches!(clone_value_at(above), Value::Str(_)));
    // ほかの持ち手のある値は写す
    let shared = crate::interpreter::ListRef::new(vec![Value::Int(2)]);
    assign("xs", push_handle(Value::List(shared.clone())));
    assert_ne!(field(), shared.addr());
    // 決まったスロットは取り出さない
    let before = len();
    assign("xs", TL_NONE);
    assert_eq!(len(), before);
    // `None` は `list[int]` のスロットに入らない（2-6 の ⅲ でポインタのスロットにした・静的にもエラー）
    assert!(take_error().is_some());
    assign("xs", new_list());
    assert!(take_error().is_none());
    // `let` のフィールド・違う型はエラー（`assign_attr_ic` と同じ）
    let mut ic2 = 0u64;
    for name in ["k", "missing"] {
        ar_assign_attr_ic(b, name.as_ptr(), name.len() as i32, new_list(), &mut ic2);
        let want = take_error();
        assert!(want.is_some(), "{name}");
        let mut ic3 = 0u64;
        ar_assign_attr_fresh(b, name.as_ptr(), name.len() as i32, new_list(), &mut ic3);
        assert_eq!(take_error(), want, "{name}");
    }
    // 先に積まれたエラーがあれば何もしない
    let v = new_list();
    let before = (len(), field());
    set_native_error("ValueError: earlier".to_string());
    ar_assign_attr_fresh(b, b"xs".as_ptr(), 2, v, &mut ic2);
    assert_eq!((len(), take_error().as_deref()), (before.0, Some("ValueError: earlier")));
    assert_eq!(field(), before.1);
    super::abort_native_call(outermost);
}

/// 作りたてのインスタンスの束縛（speed_plan.md 2-6）: 誰とも共有していなければ写さず、`let` はその場でフリーズする。中に共有された
/// 値があるインスタンス・`__freeze__` のあるクラスの `let`・数でない要素のリストは今までの束縛（写す・フックを呼ぶ）。
#[test]
fn binding_a_fresh_instance_in_place() {
    use crate::interpreter::{BindCopy, Interpreter};
    let src = "class V:\n    mut x: float\n\nclass H:\n    mut name: str\n    mut v: V\n\n\
               class F:\n    mut x: float\n    fn __freeze__(mut self) -> None:\n        self.x = 9.0\n\n";
    let mut stmts = crate::parser::Parser::new(crate::lexer::Lexer::new(src, "t.ar").tokenize(), None).parse_program().expect("parse");
    let (errors, _, _) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let mut interp = Interpreter::new();
    for s in &stmts {
        interp.exec(s).expect("exec");
    }
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let construct = |name: &str, args: &[i64]| {
        ar_construct_ic(&mut 0u64, name.as_ptr(), name.len() as i32, args.as_ptr(), args.len() as i32, 0)
    };
    let v = construct("V", &[push_handle(Value::Float(1.0))]);
    let h = construct("H", &[push_handle(Value::str("h")), v]);
    let f = construct("F", &[push_handle(Value::Float(3.0))]);
    let (v, h, f) = (clone_value_at(v), clone_value_at(h), clone_value_at(f));
    let make = |v: &Value| {
        let Value::Instance(rc) = Interpreter::deep_copy_value(v.clone()) else { panic!("{v:?}") };
        rc
    };
    let frozen = |rc: &crate::interpreter::InstRef| {
        let i = rc.borrow();
        (i.flags() & crate::interpreter::value::INST_IMMUTABLE != 0, (0..i.field_count()).filter_map(|k| i.field_mutable(k)).all(|m| !m))
    };
    // 今までの束縛（写すだけ）の結果のフラグ
    let bound_marks = |interp: &mut Interpreter, mode: BindCopy, rc: &crate::interpreter::InstRef| {
        let Ok(Value::Instance(i)) = interp.bind_copy_held(mode, Value::Instance(rc.clone()), None) else { panic!() };
        let inner = match i.borrow().field_value(1) {
            Some(Value::Instance(v)) => Some(frozen(&v)),
            _ => None,
        };
        (frozen(&i), inner)
    };
    for mode in [BindCopy::DeepCopy, BindCopy::CopyFreeze] {
        for (name, value) in [("v", &v), ("h", &h)] {
            let rc = make(value);
            let want = bound_marks(&mut interp, mode, &rc);
            let p = rc.addr();
            let h = push_handle(Value::Instance(rc));
            assert_eq!(ar_bind_value(mode as i32 | BindCopy::FRESH_BIT, h), h);
            let Value::Instance(got) = clone_value_at(h) else { panic!() };
            assert_eq!(got.addr(), p, "{name}");
            let inner = match got.borrow().field_value(1) {
                Some(Value::Instance(v)) => Some(frozen(&v)),
                _ => None,
            };
            assert_eq!((frozen(&got), inner), want, "{name}");
            assert_eq!(want.0 .0, mode == BindCopy::CopyFreeze);
        }
        // 入れ子を別の所も持っている: 写し、元はそのまま
        let rc = make(&h);
        let want = bound_marks(&mut interp, mode, &rc);
        let inner = rc.borrow().field_value(1);
        let h = push_handle(Value::Instance(rc));
        assert_eq!(ar_bind_value(mode as i32 | BindCopy::FRESH_BIT, h), h);
        let Some(Value::Instance(inner)) = inner else { panic!() };
        let Value::Instance(got) = clone_value_at(h) else { panic!() };
        let Some(Value::Instance(bound)) = got.borrow().field_value(1) else { panic!() };
        assert!(!crate::interpreter::InstRef::ptr_eq(&inner, &bound));
        assert_eq!((frozen(&got), Some(frozen(&bound))), want);
        assert!(!frozen(&inner).0);
    }
    // `__freeze__` は呼ばれる
    let h = push_handle(Value::Instance(make(&f)));
    let bound = ar_bind_value(BindCopy::CopyFreeze as i32 | BindCopy::FRESH_BIT, h);
    let Value::Instance(got) = clone_value_at(bound) else { panic!() };
    assert!(matches!(got.borrow().field_value(0), Some(Value::Float(x)) if x == 9.0));
    let plain = |xs: Vec<Value>| Interpreter::bind_fresh_in_place(BindCopy::DeepCopy, &Value::List(crate::interpreter::ListRef::new(xs)));
    assert!(plain(vec![Value::Int(1), Value::str("a")]) && !plain(vec![Value::List(crate::interpreter::ListRef::new(vec![]))]));
    assert!(!Interpreter::bind_fresh_in_place(BindCopy::CopyFreeze, &Value::Int(1)));
    super::abort_native_call(outermost);
}

/// `set_item`・`elem_num_ptr`（speed_plan.md 2-7）: 添字への代入は VM の `SetIndex` と同じ結果・同じエラー（キーと値の渡し方に依らない）。作りたての値は
/// 写さず、ほかの持ち手のある値は写す。ポインタが返るのは種類どおりの数の要素だけ。
#[test]
fn item_assignment_agrees_with_the_interpreter() {
    let mut interp = crate::interpreter::Interpreter::new();
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let list = |xs: Vec<Value>| Value::List(crate::interpreter::ListRef::new(xs));
    let dict = || {
        let mut d = crate::interpreter::DictData::new("str".to_string(), "int".to_string());
        d.push_prehashed(crate::interpreter::ops::key_hash::hash_str("a"), Value::str("a"), Value::Int(1));
        Value::Dict(crate::interpreter::DictRef::new(d))
    };
    let typed_list = || list(vec![Value::Int(1), Value::Float(2.5), Value::str("s")]);
    let shown = |v: &Value| format!("{v:?}");
    // (容器, キー, 値): ボックスで渡した `set_item` と、VM の入口
    let keys = [Value::Int(0), Value::Int(-1), Value::Int(3), Value::Int(-4), Value::str("a"), Value::str("new"), Value::Bool(true), Value::Float(1.0)];
    let values = [Value::Int(7), Value::Float(1.25), Value::str("v"), Value::Bool(false), Value::None, list(vec![Value::Int(9)])];
    for make in [&typed_list as &dyn Fn() -> Value, &dict, &|| Value::Int(3), &|| Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(vec![Value::Int(1)])))] {
        for key in &keys {
            for value in &values {
                let want = {
                    let obj = make();
                    let r = match interp.set_item_fast(&obj, key, value.clone()) {
                        Ok(()) => Ok(()),
                        Err(v) => interp.eval_setitem(obj.clone(), key.clone(), v),
                    };
                    (shown(&obj), r.err())
                };
                let obj = make();
                let h = push_handle(obj.clone());
                let run = |kind: i32, a: i64, b: i64, vk: i32, v: i64| {
                    ar_set_item(h, kind, a, b, vk, v);
                    (shown(&obj), take_error())
                };
                let (kind, a, b) = match key {
                    Value::Int(n) => (0, *n, 0),
                    Value::Str(s) => (2, s.as_ptr() as i64, s.len() as i64),
                    other => (1, push_handle(other.clone()), 0),
                };
                let (vk, v) = match value {
                    Value::Int(n) => (1, *n),
                    Value::Float(f) => (2, f.to_bits() as i64),
                    other => (0, push_handle(other.clone())),
                };
                assert_eq!(run(kind, a, b, vk, v), want, "{key:?} = {value:?}");
                // キーをボックスで
                let obj = make();
                let h = push_handle(obj.clone());
                let boxed_key = push_handle(key.clone());
                ar_set_item(h, 1, boxed_key, 0, vk, v);
                assert_eq!((shown(&obj), take_error()), want, "boxed {key:?} = {value:?}");
            }
        }
    }
    // 辞書の値の型は、差し替えるときも確かめる
    let d = dict();
    assert!(interp.set_item_fast(&d, &Value::str("a"), Value::str("v")).is_err());
    let dh = push_handle(d.clone());
    let text = push_handle(Value::str("v"));
    ar_set_item(dh, 2, b"a".as_ptr() as i64, 1, 0, text);
    assert!(take_error().is_some_and(|e| e.starts_with("TypeError")), "{d:?}");
    // 写すか: 作りたてのスロットの値は写さず（スロットは空になる）、フラグが無いか、ほかの持ち手があれば写す
    let xs = list(vec![Value::None]);
    let h = push_handle(xs.clone());
    let inner = |xs: &Value| match xs {
        Value::List(l) => match &l.borrow().value_at(0) {
            Value::List(i) => i.addr(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    for (vk, shared, copied) in [(3, false, false), (3, true, true), (0, false, true)] {
        let item = crate::interpreter::ListRef::new(vec![Value::Int(1)]);
        let p = item.addr();
        let keep = shared.then(|| item.clone());
        let v = push_handle(Value::List(item));
        ar_set_item(h, 0, 0, 0, vk, v);
        assert_eq!(inner(&xs) != p, copied, "kind {vk}, shared {shared}");
        assert_eq!(matches!(clone_value_at(v), Value::None), vk == 3);
        drop(keep);
    }
    // ポインタ: 種類どおりの数だけ
    let obj = typed_list();
    let h = push_handle(obj.clone());
    let p = ar_elem_num_ptr(h, 0, 0, 0, 0);
    assert!(!p.is_null());
    unsafe { *p.cast::<i64>() = 40 };
    let q = ar_elem_num_ptr(h, 0, -2, 0, 1);
    assert!(!q.is_null());
    unsafe { *q.cast::<f64>() = -0.5 };
    assert_eq!(shown(&obj), shown(&list(vec![Value::Int(40), Value::Float(-0.5), Value::str("s")])));
    for (i, kind) in [(0, 1), (1, 0), (2, 0), (2, 1), (3, 0), (-4, 0)] {
        assert!(ar_elem_num_ptr(h, 0, i, 0, kind).is_null(), "{i} {kind}");
    }
    let d = dict();
    let dh = push_handle(d.clone());
    let p = ar_elem_num_ptr(dh, 2, b"a".as_ptr() as i64, 1, 0);
    assert!(!p.is_null());
    unsafe { *p.cast::<i64>() += 5 };
    assert!(shown(&d).contains('6'), "{d:?}");
    assert!(ar_elem_num_ptr(dh, 2, b"z".as_ptr() as i64, 1, 0).is_null());
    assert!(ar_elem_num_ptr(dh, 2, b"a".as_ptr() as i64, 1, 1).is_null());
    assert!(ar_elem_num_ptr(TL_NONE, 0, 0, 0, 0).is_null());
    assert!(take_error().is_none());
    // 知らない種類は誤り。先に積まれたエラーがあれば何もしない
    ar_set_item(h, 0, 0, 0, 9, 1);
    assert!(take_error().is_some_and(|e| e.contains("unknown value kind")));
    ar_set_item(h, 9, 0, 0, 1, 1);
    assert!(take_error().is_some_and(|e| e.contains("unknown key kind")));
    set_native_error("ValueError: earlier".to_string());
    ar_set_item(h, 0, 0, 0, 1, 99);
    ar_set_item(h, 0, 0, 0, 0, dh);
    assert!(ar_elem_num_ptr(h, 0, 0, 0, 0).is_null());
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    assert!(shown(&obj).contains("40"));
    super::abort_native_call(outermost);
}

/// `unpack`（speed_plan.md 2-20）: 分解は VM の `let_tuple_values` と同じ検査・同じ値。数は種類どおりのときだけ数のまま、`let` は共有、
/// `mut` は写し、`_` は捨て、`*` は残りを全部捨てる。
#[test]
fn unpacking_checks_and_binds_like_the_interpreter() {
    use crate::ast::TupleTarget as T;
    let mut interp = crate::interpreter::Interpreter::new();
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let tuple = |vs: Vec<Value>| Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(vs)));
    let run = |v: &Value, spec: &[u8], n: usize| {
        let h = push_handle(v.clone());
        let names = b"a\x1fb\x1fc";
        let mut out = vec![99i64; n];
        let ok = ar_unpack(h, spec.as_ptr(), n as i32, names.as_ptr(), names.len() as i32, out.as_mut_ptr());
        (ok, out, take_error())
    };
    // 検査の文言（VM の `let_tuple_values` と同じ）
    let targets: [(&[u8], Vec<T>); 4] = [
        (b"Lll", vec![T::Let("a".into()), T::Let("b".into())]),
        (b"Lm", vec![T::Mut("a".into())]),
        (b"Ll*", vec![T::Let("a".into()), T::Wildcard]),
        // 書き換えられうる右辺の `let`（写して凍らせる・known_bugs.md #59）
        (b"Lcc", vec![T::Let("a".into()), T::Let("b".into())]),
    ];
    for v in [
        tuple(vec![]),
        tuple(vec![Value::Int(1)]),
        tuple(vec![Value::Int(1), Value::str("b")]),
        tuple(vec![Value::Int(1), Value::str("b"), Value::None]),
        Value::Int(3),
        Value::List(crate::interpreter::ListRef::new(vec![Value::Int(1), Value::Int(2)])),
    ] {
        for (spec, targets) in &targets {
            let want = interp.let_tuple_values(targets, v.clone(), !spec.contains(&b'c'));
            let (ok, out, err) = run(&v, spec, targets.len());
            match want {
                Ok(vals) => {
                    assert_eq!((ok, err), (1, None), "{v:?}");
                    for (i, w) in vals {
                        assert_eq!(format!("{:?}", clone_value_at(out[i])), format!("{w:?}"));
                    }
                }
                Err(e) => assert_eq!((ok, err), (0, Some(e)), "{v:?}"),
            }
        }
    }
    let three = tuple(vec![Value::Int(1 << 40), Value::Float(0.5), Value::str("s")]);
    // `for`: 文言と例外の種類が違う
    assert_eq!(run(&three, b"Fff", 2).2.as_deref(), Some("ValueError: not enough values to unpack (expected 2, got 3)"));
    assert_eq!(run(&Value::Int(1), b"Fff", 2).2.as_deref(), Some("TypeError: cannot unpack non-tuple value in for loop"));
    // 数のまま・捨てる
    let (ok, out, err) = run(&three, b"Fid_", 3);
    assert_eq!((ok, out[0], f64::from_bits(out[1] as u64), out[2], err), (1, 1 << 40, 0.5, TL_NONE, None));
    for spec in [b"Fii_", b"Fdd_", b"F_fi"] {
        let (ok, _, err) = run(&three, spec, 3);
        assert_eq!(ok, 0);
        assert!(err.is_some_and(|e| e.contains("the static type of the value")), "{spec:?}");
    }
    // `let` は共有、`mut` は写し
    let list = crate::interpreter::ListRef::new(vec![Value::Int(1)]);
    let (_, out, _) = run(&tuple(vec![Value::List(list.clone()), Value::List(list.clone())]), b"Llm", 2);
    let same = |h: i64| matches!(clone_value_at(h), Value::List(l) if crate::interpreter::ListRef::ptr_eq(&l, &list));
    assert_eq!((same(out[0]), same(out[1])), (true, false));
    // 1 つの変数: Python のオブジェクトでなければ何もしない
    let before = with_state(|s| s.borrow().arena.len());
    assert_eq!(run(&three, b"S_", 1).0, 1);
    assert_eq!(with_state(|s| s.borrow().arena.len()), before + 1, "only the argument");
    // 先に積まれたエラー
    set_native_error("ValueError: earlier".to_string());
    for spec in [&b"Lll"[..], b"S_"] {
        let h = push_handle(three.clone());
        let mut out = [0i64; 2];
        assert_eq!(ar_unpack(h, spec.as_ptr(), spec.len() as i32 - 1, b"a".as_ptr(), 1, out.as_mut_ptr()), 0);
    }
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    super::abort_native_call(outermost);
}

/// `iter_begin_items`（speed_plan.md 2-20）: `d.items()` の並びはキーと値が交互。数は数のまま（積まない）、ほかはハンドル。辞書でない値・種類の違う
/// 数はエラーで 0 個。
#[test]
fn dict_items_are_laid_out_in_pairs() {
    let mut interp = crate::interpreter::Interpreter::new();
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let mut d = crate::interpreter::DictData::new("Any".to_string(), "Any".to_string());
    for (k, v) in [("a", 1 << 40), ("b", 2)] {
        d.push_prehashed(crate::interpreter::ops::key_hash::hash_str(k), Value::str(k), Value::Int(v));
    }
    let h = push_handle(Value::Dict(crate::interpreter::DictRef::new(d)));
    let run = |h: i64, kk: i32, vk: i32| {
        let mut out = [0i64; 2];
        let it = ar_iter_begin_items(h, kk, vk, out.as_mut_ptr());
        // SAFETY: 並びは表の `NativeIter::Run` が持つ
        let run = if out[1] == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(out[0] as *const i64, out[1] as usize) }.to_vec() };
        (it, run, take_error())
    };
    let before = with_state(|s| s.borrow().arena.len());
    let (it, items, err) = run(h, 0, 1);
    assert!(it <= -2 && err.is_none());
    assert_eq!((items.len(), items[1], items[3]), (4, 1 << 40, 2));
    assert!(matches!(clone_value_at(items[0]), Value::Str(s) if &*s == "a"));
    assert!(matches!(clone_value_at(items[2]), Value::Str(s) if &*s == "b"));
    assert_eq!(with_state(|s| s.borrow().arena.len()), before + 2, "the keys");
    let (_, items, _) = run(h, 0, 0);
    assert!(matches!(clone_value_at(items[1]), Value::Int(n) if n == 1 << 40));
    for (h, kk, vk) in [(h, 1, 1), (h, 0, 2), (push_handle(Value::Int(3)), 0, 0)] {
        let (it, items, err) = run(h, kk, vk);
        assert_eq!((it, items.len()), (TL_NONE, 0));
        assert!(err.is_some_and(|e| e.starts_with("TypeError") && e.contains("the static type of the value")));
    }
    set_native_error("ValueError: earlier".to_string());
    let (it, _, err) = run(h, 0, 0);
    assert_eq!((it, err.as_deref()), (TL_NONE, Some("ValueError: earlier")));
    super::abort_native_call(outermost);
}

/// `subscript_slice`・`set_slice`（speed_plan.md 2-21）: スライスの読みと代入は、境界の渡し方（省略・生の整数・ハンドル）に依らず、スライスの値を渡した
/// `eval_subscript` / `eval_setitem` と同じ結果・同じエラー。読みの結果は新しいスロット。
#[test]
fn slices_agree_with_the_interpreter() {
    let mut interp = crate::interpreter::Interpreter::new();
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let list = |vs: Vec<Value>| Value::List(crate::interpreter::ListRef::new(vs));
    let ints = |n: i64| (0..n).map(Value::Int).collect::<Vec<_>>();
    let makes: [&dyn Fn() -> Value; 8] = [
        &|| list(ints(5)),
        &|| list(vec![]),
        &|| Value::str("abcde"),
        &|| Value::str("aあbい"),
        &|| Value::bytes(b"abcde".to_vec()),
        &|| Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(ints(4)))),
        &|| Value::Int(3),
        &|| Value::None,
    ];
    let bounds = [Value::None, Value::Int(0), Value::Int(2), Value::Int(-2), Value::Int(9), Value::Int(-9), Value::str("x")];
    let steps = [Value::None, Value::Int(1), Value::Int(2), Value::Int(-1), Value::Int(0)];
    let shown = |v: &Value| format!("{v:?}");
    // 境界 1 つの渡し方: 生（整数と省略）か、ハンドル
    let word = |v: &Value, boxed: bool| match v {
        Value::None if !boxed => (0, 0),
        Value::Int(n) if !boxed => (1, *n),
        v => (2, push_handle(v.clone())),
    };
    for make in makes {
        for b in &bounds {
            for e in &bounds {
                for s in &steps {
                    let slice = interp.slice_from_values(b.clone(), e.clone(), s.clone()).unwrap();
                    let want = interp.eval_subscript(make(), slice.clone());
                    for boxed in [false, true] {
                        let h = push_handle(make());
                        let words = [word(b, boxed), word(e, boxed), word(s, boxed)];
                        let kinds = words[0].0 | words[1].0 << 2 | words[2].0 << 4;
                        let before = with_state(|s| s.borrow().arena.len());
                        let r = ar_subscript_slice(h, kinds, words[0].1, words[1].1, words[2].1);
                        let err = take_error();
                        match &want {
                            Ok(v) => {
                                assert_eq!((shown(&clone_value_at(r)), err), (shown(v), None), "{b:?} {e:?} {s:?}");
                                assert_eq!(r, before as i64, "a new slot");
                            }
                            Err(w) => assert_eq!((r, err.as_ref()), (TL_NONE, Some(w)), "{b:?} {e:?} {s:?}"),
                        }
                        // 代入
                        let rhs = list(vec![Value::Int(7), Value::Int(8)]);
                        let (x, y) = (make(), make());
                        let want = interp.eval_setitem(x.clone(), slice.clone(), rhs.clone()).err();
                        let (h, vh) = (push_handle(y.clone()), push_handle(rhs));
                        ar_set_slice(h, kinds, words[0].1, words[1].1, words[2].1, vh);
                        assert_eq!((shown(&y), take_error()), (shown(&x), want), "{b:?} {e:?} {s:?}");
                    }
                }
            }
        }
    }
    // 先に積まれたエラー
    let x = list(ints(3));
    let h = push_handle(x.clone());
    let v = push_handle(list(vec![]));
    let before = with_state(|s| s.borrow().arena.len());
    set_native_error("ValueError: earlier".to_string());
    assert_eq!(ar_subscript_slice(h, 0, 0, 0, 0), TL_NONE);
    ar_set_slice(h, 0, 0, 0, 0, v);
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    assert_eq!((shown(&x), with_state(|s| s.borrow().arena.len())), (shown(&list(ints(3))), before));
    super::abort_native_call(outermost);
}

/// `make_seq`（speed_plan.md 2-26・2-22）: 列のリテラルは、数をボックスに入れずに渡してもボックスで渡しても同じ値。作りたての要素はスロットから取り出し、
/// set は重なりを除く。
#[test]
fn sequence_literals_take_unboxed_numbers() {
    let mut interp = crate::interpreter::Interpreter::new();
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let s = push_handle(Value::str("s"));
    let int = |v: i64| ArArg { kind: 1, a: v };
    let float = |v: f64| ArArg { kind: 2, a: v.to_bits() as i64 };
    let h = |v: i64| ArArg { kind: 0, a: v };
    let args = [int(1), float(1.5), h(s), int(1 << 40), h(TL_NONE), h(TL_TRUE), int(1), h(ar_make_int(1))];
    let boxed: Vec<ArArg> = args
        .iter()
        .map(|a| match a.kind {
            1 => h(push_handle(Value::Int(a.a))),
            2 => h(push_handle(Value::Float(f64::from_bits(a.a as u64)))),
            _ => *a,
        })
        .collect();
    let make = |kind: i32, args: &[ArArg], fresh: u32| ar_make_seq(kind, args.as_ptr(), args.len() as i32, fresh);
    let text = |h: i64| format!("{:?}", clone_value_at(h));
    for kind in [0, 1, 2] {
        let before = with_state(|s| s.borrow().arena.len());
        let r = make(kind, &args, 0);
        assert_eq!((r as usize, with_state(|s| s.borrow().arena.len())), (before, before + 1), "one new slot");
        assert_eq!(text(r), text(make(kind, &boxed, 0)));
        assert!(matches!(
            (kind, clone_value_at(make(kind, &[], 0))),
            (0, Value::List(_)) | (1, Value::Tuple(_)) | (2, Value::Set(_))
        ));
    }
    match clone_value_at(make(2, &args, 0)) {
        // 1 と 1（ボックス）が重なる
        Value::Set(s) => assert_eq!(s.borrow().len(), 6),
        other => panic!("{other:?}"),
    }
    // 作りたての要素は取り出す（フラグの無い要素は残す）
    let item = || push_handle(Value::List(crate::interpreter::ListRef::new(vec![Value::Int(1)])));
    let (a, b) = (item(), item());
    let l = make(0, &[h(a), h(b)], 1 << 1);
    assert!(matches!(clone_value_at(a), Value::None) && matches!(clone_value_at(b), Value::List(_)));
    match clone_value_at(l) {
        Value::List(l) => assert!(l.borrow().iter().all(|v| matches!(&*v, Value::List(_)))),
        other => panic!("{other:?}"),
    }
    // 先に積まれたエラー
    set_native_error("ValueError: earlier".to_string());
    for kind in [0, 1, 2] {
        assert_eq!(make(kind, &args, 0), TL_NONE);
    }
    assert_eq!(take_error().as_deref(), Some("ValueError: earlier"));
    assert_eq!(make(7, &args, 0), TL_NONE);
    assert!(take_error().is_some_and(|e| e.contains("unknown sequence kind")));
    super::abort_native_call(outermost);
}

/// `make_seq_of`（object_memory_plan.md 3-1 の ⅲ の ②）: リストは渡した配列の種類へ詰め、入らない要素があれば `Value` の配列のまま。
/// 要素は `make_seq` と同じ値。タプルは種類を見ない。
#[test]
fn sequence_literals_of_a_kind_pack_lists() {
    use crate::ast::ListElemKind;
    use crate::interpreter::value::{ClassPtr, ClassValue, InstanceData};
    let mut interp = crate::interpreter::Interpreter::new();
    let outermost = super::enter_native_call(&mut interp as *mut _);
    let int = |v: i64| ArArg { kind: 1, a: v };
    let float = |v: f64| ArArg { kind: 2, a: v.to_bits() as i64 };
    let h = |v: i64| ArArg { kind: 0, a: v };
    let cls = Rc::new(ClassValue::synthetic("Item", ClassPtr::new_user("Item")));
    let inst = || push_handle(Value::Instance(crate::interpreter::InstRef::new(InstanceData::new_empty(cls.clone(), 0))));
    let make = |kind: i32, args: &[ArArg], elem: ListElemKind| {
        ar_make_seq_of(kind, if args.is_empty() { std::ptr::null() } else { args.as_ptr() }, args.len() as i32, 0, elem as i32)
    };
    let kind_of = |h: i64| match clone_value_at(h) {
        Value::List(l) => Some(l.borrow().kind()),
        _ => None,
    };
    let text = |h: i64| format!("{:?}", clone_value_at(h));
    assert_eq!(kind_of(make(0, &[float(1.5), float(2.0)], ListElemKind::F64)), Some(ListElemKind::F64));
    assert_eq!(kind_of(make(0, &[int(3)], ListElemKind::I64)), Some(ListElemKind::I64));
    assert_eq!(kind_of(make(0, &[h(inst()), h(inst())], ListElemKind::Obj)), Some(ListElemKind::Obj));
    // 空のリストも種類を持つ（内包・`loop_yield` の蓄積先・型の付いた `[]`）
    assert_eq!(kind_of(make(0, &[], ListElemKind::F64)), Some(ListElemKind::F64));
    assert_eq!(kind_of(make(0, &[], ListElemKind::Obj)), Some(ListElemKind::Obj));
    // 数の配列へ直接書いた値は、ハンドルで渡した同じ数を詰めたものと同じ（object_memory_plan.md 4-5）
    for (raw, boxed, elem) in [
        (vec![int(3), int(i64::MIN), int(-1)], vec![int(3), h(push_handle(Value::Int(i64::MIN))), int(-1)], ListElemKind::I64),
        (vec![float(-0.0), float(f64::NAN)], vec![h(push_handle(Value::Float(-0.0))), float(f64::NAN)], ListElemKind::F64),
    ] {
        let (a, b) = (make(0, &raw, elem), make(0, &boxed, elem));
        assert_eq!((kind_of(a), text(a)), (Some(elem), text(b)));
        assert_eq!(kind_of(b), Some(elem));
    }
    // 入らない要素があれば詰めない（値は `make_seq` と同じ）
    let mixed = [float(1.0), int(2)];
    let r = make(0, &mixed, ListElemKind::F64);
    assert_eq!((kind_of(r), text(r)), (Some(ListElemKind::Val), text(ar_make_seq(0, mixed.as_ptr(), 2, 0))));
    // タプルは種類を見ない
    assert!(matches!(clone_value_at(make(1, &[float(1.0)], ListElemKind::F64)), Value::Tuple(_)));
    super::abort_native_call(outermost);
}

/// 反復の巻き戻し（`flat_len`・`fn_trampoline`・speed_plan.md 2-30）は、以前の形（残す値を写して縮め、積み直す）と同じ値の持ち手を返し、残す値を
/// 写さない（参照カウントが増えない）。一時的な値は捨て、スロットは残した値の数だけ。決まった持ち手・保存点より下・範囲の外・負の数・同じ持ち手の重なり。
#[test]
fn compact_keeps_the_values_without_copying() {
    let list = |n: i64| crate::interpreter::ListRef::new(vec![Value::Int(n)]);
    let save = INT_CACHE_BASE + 2;
    let candidates: [i64; 13] = [1, 10, -5, 9999, 259, 260, 261, 262, 263, 264, 265, 266, 267];
    let mut rounds = 0;
    for mask in 0u32..(1 << candidates.len()) {
        let picked: Vec<i64> = candidates.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, &h)| h).collect();
        for ins in [picked.clone(), picked.iter().rev().copied().collect(), [picked.clone(), picked.clone()].concat()] {
            // 0〜2・小さい整数のスロット（mod.rs の「Integer handle cache」）と、保存点の下 2 つ・上 7 つ
            let mut arena = vec![Value::None, Value::Bool(true), Value::Bool(false)];
            arena.extend((0..INT_CACHE_END).map(Value::Int));
            let lists: Vec<crate::interpreter::ListRef> = (0..5).map(list).collect();
            arena.extend([Value::List(lists[0].clone()), Value::str("below")]);
            arena.extend([Value::List(lists[1].clone()), Value::str("s"), Value::Int(7), Value::None, Value::List(lists[2].clone())]);
            arena.extend([Value::Bool(true), Value::List(lists[3].clone()), Value::Int(1000)]);
            let before: Vec<String> = ins.iter().map(|&h| match usize::try_from(h) {
                Ok(u) if u < arena.len() => format!("{:?}", arena[u]),
                _ => format!("{:?}", Value::None),
            }).collect();
            // 値が残ったかは、手元に 1 つ持った参照カウントで見る（`list` に弱い参照は無い・D-3）
            let probes: Vec<crate::interpreter::ListRef> = lists.clone();
            drop(lists);
            let mut outs = vec![0i64; ins.len()];
            super::arena::compact_kept(&mut arena, &ins, &mut outs, save);
            let after: Vec<String> = outs.iter().map(|&h| format!("{:?}", arena.get(h as usize).cloned().unwrap_or(Value::None))).collect();
            assert_eq!(after, before, "{ins:?} -> {outs:?}");
            // 残すスロットは保存点から詰め、重なりは 1 つ・決まった持ち手の値は積まない
            let mut kept: Vec<i64> = ins.iter().copied().filter(|&h| (save as i64..=267).contains(&h) && ![263, 264, 266].contains(&h)).collect();
            kept.sort_unstable();
            kept.dedup();
            assert_eq!(arena.len(), save + kept.len(), "{ins:?}");
            for (k, w) in probes.iter().enumerate() {
                let alive = [259, 261, 265, 267][k.min(3)];
                let wanted = k == 0 || (k < 4 && ins.contains(&alive));
                assert_eq!(w.strong_count() - 1, usize::from(wanted && k != 4), "list {k} for {ins:?}");
            }
            for (&h, &o) in ins.iter().zip(&outs) {
                if (0..INT_CACHE_BASE as i64).contains(&h) || (259..save as i64).contains(&h) {
                    assert_eq!(o, h, "{h} stays");
                }
                if h < 0 || h >= 269 {
                    assert_eq!(o, TL_NONE, "{h} is None");
                }
            }
            rounds += 1;
        }
    }
    assert_eq!(rounds, 3 << candidates.len());
}

/// 数・文字列だけのリストの束縛（speed_plan.md 2-33: 1 度の走査で決める経路）は、3 つの検査を通した答えと同じ: 誰とも共有していなければ
/// 写さず、共有している・弱い参照がある・数えない参照カウントが分からない（`held` が `None`）なら写す。入れ子は従来の経路。
#[test]
fn plain_list_binding_copies_only_when_shared() {
    use crate::interpreter::BindCopy;
    let mut interp = crate::interpreter::Interpreter::new();
    let list = |xs: Vec<Value>| crate::interpreter::ListRef::new(xs);
    let bind = |interp: &mut crate::interpreter::Interpreter, mode, rc: crate::interpreter::ListRef, held| match interp.bind_copy_held(mode, Value::List(rc), held) {
        Ok(Value::List(got)) => got,
        other => panic!("{other:?}"),
    };
    for mode in [BindCopy::DeepCopy, BindCopy::CopyFreeze] {
        let plain = list(vec![Value::Int(1), Value::str("a"), Value::Float(2.5), Value::None, Value::Bool(true)]);
        let shown = format!("{:?}", plain.borrow());
        let p = plain.addr();
        let got = bind(&mut interp, mode, plain, Some(0));
        assert_eq!(got.addr(), p, "alone");
        // 数えない参照（アリーナのスロット）が 1 つ
        let extra = got.clone();
        let got = bind(&mut interp, mode, got, Some(1));
        assert_eq!(got.addr(), p, "alone besides the held reference");
        // 共有している
        let copied = bind(&mut interp, mode, got, Some(0));
        assert_ne!(copied.addr(), p, "shared");
        assert_eq!(format!("{:?}", copied.borrow()), shown);
        let copied = bind(&mut interp, mode, extra.clone(), None);
        assert_ne!(copied.addr(), p, "held is unknown");
        drop(extra);
        // 入れ子（従来の経路: 中も共有していなければ写さない・中を共有していれば写す）
        let inner = list(vec![Value::Int(1)]);
        let nested = list(vec![Value::List(inner.clone())]);
        let r = nested.addr();
        assert_ne!(bind(&mut interp, mode, nested, Some(0)).addr(), r, "the inner list is shared");
        let nested = list(vec![Value::List(list(vec![Value::Int(1)]))]);
        let r = nested.addr();
        assert_eq!(bind(&mut interp, mode, nested, Some(0)).addr(), r, "nothing is shared");
        // 空のリスト
        let empty = list(vec![]);
        let r = empty.addr();
        assert_eq!(bind(&mut interp, mode, empty, Some(0)).addr(), r, "empty");
    }
}

/// `set_add_num`（object_memory_plan.md 3-14 の ⅸ）: `s.add(<int>)` は数をボックスに入れずに足し、アリーナに何も積まない。結果は番号で呼ぶ経路
/// （`call_method_fast`）と同じ。レシーバが `set` でなければ名前の呼び出しへ回り、同じエラーになる。エラーが積まれていれば何もしない。
#[test]
fn set_add_num_agrees_with_the_method_call() {
    use crate::interpreter::FastMethod;
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let set = || Value::Set(crate::interpreter::SetRef::new(vec![Value::Int(7), Value::str("a")].into()));
    let (fast, by_number) = (push_handle(set()), push_handle(set()));
    for n in [7, -3, 0, 7, i64::MAX, -3] {
        let before = with_state(|s| s.borrow().arena.len());
        ar_set_add_num(fast, n);
        assert_eq!(with_state(|s| s.borrow().arena.len()), before, "s.add({n}) pushed nothing");
        let arg = ar_make_int(n);
        ar_call_method_fast(FastMethod::Add as i32, by_number, &arg, 1, 0);
        assert_eq!(take_error(), None);
    }
    assert_eq!(format!("{:?}", clone_value_at(fast)), format!("{:?}", clone_value_at(by_number)));
    // `set` でないレシーバは名前の呼び出しへ（同じエラー）
    let not_set = push_handle(Value::Int(5));
    ar_set_add_num(not_set, 1);
    let named = take_error();
    assert!(named.as_deref().is_some_and(|e| e.contains("add")), "{named:?}");
    let arg = ar_make_int(1);
    ar_call_method_fast(FastMethod::Add as i32, not_set, &arg, 1, 0);
    assert_eq!(take_error(), named);
    // エラーが積まれている
    with_state(|s| s.borrow_mut().error.set("ValueError: before".into()));
    ar_set_add_num(fast, 12345);
    assert_eq!(take_error().as_deref(), Some("ValueError: before"));
    assert!(!format!("{:?}", clone_value_at(fast)).contains("12345"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// `push_text`（object_memory_plan.md 3-14 の ⅹ）: 一時の `str` の領域の文字列を `set` / `list` へ足す。領域は空になり、アリーナに
/// 何も積まない。結果は番号で呼ぶ経路（`call_method_fast`）と同じ。レシーバの種類が違えば名前の呼び出しへ回り、同じエラー。領域が空かエラーが
/// 積まれていれば何もしない。
#[test]
fn push_text_agrees_with_the_method_call() {
    use crate::interpreter::FastMethod;
    use crate::shared_text::SharedText;
    let mut interp = crate::interpreter::Interpreter::new();
    with_state(|s| s.borrow_mut().interp_ptr = &mut interp);
    let set = || Value::Set(crate::interpreter::SetRef::new(vec![Value::Int(7), Value::str("a")].into()));
    let list = || Value::List(crate::interpreter::ListRef::new(vec![Value::str("x")]));
    let mut slot: Option<SharedText> = None;
    let slot_ptr = std::ptr::addr_of_mut!(slot).cast::<u8>();
    for (kind, make, method) in [(0, &set as &dyn Fn() -> Value, FastMethod::Add), (1, &list, FastMethod::Append)] {
        let (fast, by_number) = (push_handle(make()), push_handle(make()));
        for t in ["a", "b", "", "é", "b"] {
            unsafe { *slot_ptr.cast::<Option<SharedText>>() = Some(SharedText::from(t)) };
            let before = with_state(|s| s.borrow().arena.len());
            ar_push_text(fast, slot_ptr, kind);
            assert_eq!(with_state(|s| s.borrow().arena.len()), before, "pushed nothing");
            assert!(unsafe { (*slot_ptr.cast::<Option<SharedText>>()).is_none() }, "the slot is emptied");
            let arg = ar_make_str(t.as_ptr(), t.len() as i32);
            ar_call_method_fast(method as i32, by_number, &arg, 1, 0);
            assert_eq!(take_error(), None);
        }
        assert_eq!(format!("{:?}", clone_value_at(fast)), format!("{:?}", clone_value_at(by_number)), "kind {kind}");
        // 領域が空なら何もしない
        ar_push_text(fast, slot_ptr, kind);
        assert_eq!(take_error(), None);
    }
    // レシーバの種類が違う
    let not_set = push_handle(Value::Int(5));
    unsafe { *slot_ptr.cast::<Option<SharedText>>() = Some(SharedText::from("q")) };
    ar_push_text(not_set, slot_ptr, 0);
    let named = take_error();
    assert!(named.as_deref().is_some_and(|e| e.contains("add")), "{named:?}");
    // エラーが積まれている: 取り出して捨てる
    let fast = push_handle(set());
    with_state(|s| s.borrow_mut().error.set("ValueError: before".into()));
    unsafe { *slot_ptr.cast::<Option<SharedText>>() = Some(SharedText::from("late")) };
    ar_push_text(fast, slot_ptr, 0);
    assert_eq!(take_error().as_deref(), Some("ValueError: before"));
    assert!(slot.is_none());
    assert!(!format!("{:?}", clone_value_at(fast)).contains("late"));
    with_state(|s| s.borrow_mut().interp_ptr = std::ptr::null_mut());
}

/// エラーを積みうるコールバックの、失敗を戻り値で伝える約束（`status.rs`）が、生成コードの見方（`cb_fail`）と 1 つ残らず合う
/// （object_memory_plan.md 4-3 の ⅰ）。どちらかだけに足すと、生成コードはエラーの後を走るか、正しい値を失敗と読む。
#[test]
fn status_kinds_agree_with_codegen() {
    let runtime: std::collections::BTreeMap<String, String> = super::status::STATUS_KINDS
        .iter()
        .map(|(name, kind)| {
            let seen_by_codegen = match *kind {
                "unit" | "flag" => "Flag",
                "handle" => "Handle",
                "iter" => "Iter",
                "num" => "Num",
                "float" => "Float",
                "addr" => "Addr",
                other => unreachable!("unknown kind {other}"),
            };
            (name.to_string(), seen_by_codegen.to_string())
        })
        .collect();
    let codegen: std::collections::BTreeMap<String, String> = crate::partial_compiler::llvm_codegen::cb_failure_kinds().into_iter().collect();
    assert_eq!(runtime, codegen);
}

/// 失敗した入口は、本体がどの経路でエラーを積んでも失敗の値を返し、エラーが無ければ本体の値をそのまま返す（object_memory_plan.md 4-3 の ⅰ）。
#[test]
fn status_entries_return_the_failure_value() {
    use super::*;
    let clear = || with_state(|s| s.borrow_mut().error.take());
    clear();
    let text = b"12x";
    assert_eq!(status::int_of_text(text.as_ptr(), 2), 12);
    assert_eq!(status::int_of_text(text.as_ptr(), 3), TL_EXCEPTION);
    assert!(clear().is_some());
    let negative = b"-2";
    // 正しい値の -2 は失敗の値と同じなので、生成コードは `exc_pending` で確かめる
    assert_eq!((status::int_of_text(negative.as_ptr(), 2), ar_exc_pending()), (-2, 0));
    // 値を返さない本体: 成功は 0・失敗は -1
    let mut slot = std::mem::MaybeUninit::<Option<crate::shared_text::SharedText>>::new(None);
    let slot_ptr = slot.as_mut_ptr().cast::<u8>();
    assert_eq!(status::str_borrow(slot_ptr, ar_make_str(text.as_ptr(), 3)), 0);
    assert!(clear().is_none());
    assert_eq!(status::str_borrow(slot_ptr, ar_make_int(1000)), -1);
    assert!(clear().is_some());
    // SAFETY: 領域は初めの値か `str_borrow` が書いた値を持つ
    drop(unsafe { slot.assume_init() });
}
