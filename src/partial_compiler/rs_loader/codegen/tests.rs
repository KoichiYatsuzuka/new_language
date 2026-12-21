use super::*;

/// bytes / 数値の Vec・slice / list[str] / Option の変換を生成する（5-4）。16 進文字列はもう作らない。
#[test]
fn collection_conversions() {
    assert!(param_conversion(0, "xs", "&[i32]").contains("_num_vec_arg::<i32>(*args.add(0), \"xs\")"));
    assert!(param_conversion(1, "v", "Vec<u8>").contains("_bytes_arg(*args.add(1), \"v\")"));
    assert!(param_conversion(0, "ws", "&[&str]").contains("_str_vec_arg(*args.add(0), \"ws\")"));
    let opt = param_conversion(2, "s", "Option<String>");
    assert!(opt.contains("if *args.add(2) == TL_NONE { None }") && opt.contains("Some(_some_s)"), "{opt}");
    assert_eq!(return_conversion_expr("f()", Some("Vec<i32>")), "_ptr_from_vec::<i32>(f())");
    let b = return_conversion_expr("f()", Some("Vec<u8>"));
    assert!(b.contains("make_bytes") && !b.contains("02x"), "{b}");
    let o = return_conversion_expr("f()", Some("Option<i64>"));
    assert!(o.contains("Some(_o) => cb_make_int(_o)") && o.contains("None => TL_NONE"), "{o}");
}

/// 中継のソースは表の宣言（`relay_source`）を 1 つだけ持ち、公開の入口は値の本体（`_value`）を呼んで状態を返す（object_memory_plan.md 4-3 の ⅱ）。
#[test]
fn the_exported_entries_return_a_status() {
    let sig = RsFnSig { name: "add".into(), params: vec![], return_type: Some("i64".into()), digest_type: None };
    let src = lib_rs(&[sig], &[], "some_crate");
    assert_eq!(src.matches("struct ArRelay {").count(), 1, "{src}");
    assert!(src.contains("pub unsafe extern \"C\" fn add_tl(args: *const i64, n: i32, out: *mut i64) -> i32 { _finish(add_tl_value(args, n), out) }"), "{src}");
    assert!(src.contains("unsafe fn add_tl_value(args: *const i64, _n: i32) -> i64 {"), "{src}");
    assert!(!src.contains("ArCallbacks"), "{src}");
}
