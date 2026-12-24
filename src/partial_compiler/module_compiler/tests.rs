use super::*;

fn scratch(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ar_native_lib_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// version 5 は 2 つのコールバックの表の大きさとレイアウトの版を書き、読み込みはこの exe の表より大きいか、レイアウトの版が違えばエラーにする
/// （known_bugs.md #29・object_memory_plan.md 2-1・3-18）。表と同じ大きさまでは読む。レイアウトの版 0 の DLL（version 1 / 3）と、
/// 1 つの表から引く version 4 の DLL は読まない。
#[test]
fn load_tlc_refuses_a_dll_needing_more_callbacks() {
    let d = scratch("arc_v5");
    let have = (crate::arc_format::CALLBACK_TABLE_LEN, crate::arc_format::RUNTIME_TABLE_LEN);
    let exports = vec![codegen::FnExport { name: "f".into(), n_params: 1 }];
    let ok = d.join("ok.arc");
    std::fs::write(&ok, arc_with_native(Some("fn f(let x: int) -> int:\n    return x\n"), "ok", &exports, b"dll", have)).unwrap();
    let arc = crate::arc_format::read(&ok).unwrap();
    assert_eq!(arc.native.as_ref().map(|(e, dll)| (e.len(), dll.as_slice())), Some((1, &b"dll"[..])));
    let loaded = load_tlc(&ok).unwrap();
    assert_eq!((loaded.name.as_str(), loaded.native.is_some()), ("ok", true));

    let newer = d.join("newer.arc");
    std::fs::write(&newer, arc_with_native(Some(""), "newer", &exports, b"dll", (have.0 + 1, have.1))).unwrap();
    let err = load_tlc(&newer).err().unwrap().to_string();
    assert!(err.contains("compiled by a newer arrow") && err.contains("--compile"), "{err}");
    // 実行時の表が大きすぎる（3-18）
    let newer_rt = d.join("newer_rt.arc");
    std::fs::write(&newer_rt, arc_with_native(Some(""), "newer_rt", &exports, b"dll", (have.0, have.1 + 1))).unwrap();
    let err = load_tlc(&newer_rt).err().unwrap().to_string();
    assert!(err.contains("compiled by a newer arrow") && err.contains("runtime callbacks"), "{err}");

    // レイアウトの版が違う version 5（新しい・古い）: 作り直すよう知らせてエラー
    let layout_of = |layout: u32| {
        let p = d.join(format!("layout{layout}.arc"));
        std::fs::write(&p, arc_with_native(Some(""), "lay", &exports, b"dll", have)).unwrap();
        let mut bytes = std::fs::read(&p).unwrap();
        // 版は表の大きさの直後（magic 4・version 4・名前 4+3・ソース 4+0・表の大きさ 4 + 4）
        let at = 4 + 4 + (4 + 3) + 4 + 4 + 4;
        assert_eq!(bytes[at..at + 4], crate::arc_format::OBJECT_LAYOUT.to_le_bytes());
        bytes[at..at + 4].copy_from_slice(&layout.to_le_bytes());
        crate::arc_format::parse(&bytes).err().expect("another object layout must be refused")
    };
    let newer_layout = layout_of(crate::arc_format::OBJECT_LAYOUT + 1);
    assert!(newer_layout.contains("compiled by a newer arrow") && newer_layout.contains("object layout"), "{newer_layout}");
    let older_layout = layout_of(crate::arc_format::OBJECT_LAYOUT - 1);
    assert!(older_layout.contains("compiled by an older arrow") && older_layout.contains("--compile"), "{older_layout}");

    // version 1 / 3（レイアウトの版 0 の DLL）: 書いていた形をそのまま作ると、作り直すよう知らせてエラー
    let mut v1 = Vec::new();
    v1.extend_from_slice(MAGIC);
    v1.extend_from_slice(&crate::arc_format::VERSION_V1.to_le_bytes());
    write_len_prefixed(&mut v1, b"old");
    write_len_prefixed(&mut v1, b"");
    v1.extend_from_slice(&0u32.to_le_bytes());
    write_len_prefixed(&mut v1, b"dll");
    let err = crate::arc_format::parse(&v1).err().expect("a version 1 DLL must be refused");
    assert!(err.contains("compiled by an older arrow") && err.contains("--compile"), "{err}");
    let mut v3 = Vec::new();
    v3.extend_from_slice(MAGIC);
    v3.extend_from_slice(&crate::arc_format::VERSION_V3.to_le_bytes());
    write_len_prefixed(&mut v3, b"old");
    write_len_prefixed(&mut v3, b"");
    v3.extend_from_slice(&have.0.to_le_bytes());
    v3.extend_from_slice(&0u32.to_le_bytes());
    write_len_prefixed(&mut v3, b"dll");
    let err = crate::arc_format::parse(&v3).err().expect("a version 3 DLL must be refused");
    assert!(err.contains("compiled by an older arrow"), "{err}");
    // version 4（1 つの表から全部のスロットを引く・今のレイアウトの版でも・表の大きさに関わらず）: 作り直すよう知らせてエラー
    let v4 = |need: u32| {
        let mut v = Vec::new();
        v.extend_from_slice(MAGIC);
        v.extend_from_slice(&crate::arc_format::VERSION_V4.to_le_bytes());
        write_len_prefixed(&mut v, b"old");
        write_len_prefixed(&mut v, b"");
        v.extend_from_slice(&need.to_le_bytes());
        v.extend_from_slice(&crate::arc_format::OBJECT_LAYOUT.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        write_len_prefixed(&mut v, b"dll");
        crate::arc_format::parse(&v).err().expect("a version 4 DLL must be refused")
    };
    let err = v4(have.0);
    assert!(err.contains("compiled by an older arrow") && err.contains("--compile"), "{err}");
    let err = v4(9999);
    assert!(err.contains("compiled by an older arrow"), "{err}");
    // version 5 は、表の大きさより先に版を照らす: 今より長い表を前提にする古い版（4-3 の ⅱ で表が短くなった）は「古い arrow」
    let v5 = |need: u32, need_rt: u32, layout: u32| {
        let mut v = Vec::new();
        v.extend_from_slice(MAGIC);
        v.extend_from_slice(&crate::arc_format::VERSION_V5.to_le_bytes());
        write_len_prefixed(&mut v, b"m");
        write_len_prefixed(&mut v, b"");
        for n in [need, need_rt, layout, 0] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        write_len_prefixed(&mut v, b"dll");
        crate::arc_format::parse(&v).err().unwrap_or_default()
    };
    let now = crate::arc_format::OBJECT_LAYOUT;
    assert_eq!(v5(have.0, have.1, now), "");
    assert!(v5(9999, 9999, now - 1).contains("compiled by an older arrow"));
    assert!(v5(0, 0, now + 1).contains("compiled by a newer arrow"));
    assert!(v5(have.0 + 1, have.1, now).contains("compiled by a newer arrow"));
    assert!(v5(have.0, have.1 + 1, now).contains("compiled by a newer arrow"));
    // 埋め込みソースだけの version 0 は読む
    let mut v0 = Vec::new();
    v0.extend_from_slice(MAGIC);
    v0.extend_from_slice(&crate::arc_format::VERSION_V0.to_le_bytes());
    write_len_prefixed(&mut v0, b"src");
    write_len_prefixed(&mut v0, b"let x = 1\n");
    assert!(crate::arc_format::parse(&v0).is_ok_and(|a| a.native.is_none() && a.source.as_deref() == Some("let x = 1\n")));

    // version 2（取り除いた JIT のビットコードの形）は今も読まない（新しい形と読み違えない）
    let mut v2 = v1.clone();
    v2[4..8].copy_from_slice(&2u32.to_le_bytes());
    let err = crate::arc_format::parse(&v2).err().expect("version 2 must be refused");
    assert!(err.contains("unsupported .arc version 2"), "{err}");
    let _ = std::fs::remove_dir_all(&d);
}

/// version 6（単独で動くプログラムのモジュール・full_compile_plan.md 6-6）はソースを持たない: 機械語は読め、ソースを使う所
/// （`need_source`）はエラーになる。DLL が空なら機械語の無いモジュール。版は version 5 と同じに照らす。
#[test]
fn an_arc_of_a_standalone_program_holds_no_source() {
    let have = (crate::arc_format::CALLBACK_TABLE_LEN, crate::arc_format::RUNTIME_TABLE_LEN);
    let exports = vec![codegen::FnExport { name: "f".into(), n_params: 1 }];
    let arc = crate::arc_format::parse(&arc_with_native(None, "a.b", &exports, b"dll", have)).unwrap();
    assert_eq!((arc.module_name.as_str(), arc.source.as_deref()), ("a.b", None));
    assert_eq!(arc.native, Some((vec![("f".to_string(), 1)], b"dll".to_vec())));
    let err = crate::arc_format::need_source(arc.source).err().unwrap().to_string();
    assert!(err.contains("holds no source") && err.contains("arrow --compile"), "{err}");

    let empty = crate::arc_format::parse(&arc_with_native(None, "empty", &[], &[], (0, 0))).unwrap();
    assert!(empty.source.is_none() && empty.native.is_none());
    // DLL が空なのに関数がある・version 5 なのに DLL が空: 機械語の無いモジュールとは読まずエラー
    for broken in [arc_with_native(None, "m", &exports, &[], have), arc_with_native(Some(""), "m", &[], &[], have)] {
        assert!(crate::arc_format::parse(&broken).err().is_some_and(|e| e.contains("native library is empty")));
    }

    let newer = crate::arc_format::parse(&arc_with_native(None, "a", &exports, b"dll", (have.0 + 1, have.1)));
    assert!(newer.err().is_some_and(|e| e.contains("compiled by a newer arrow")));
}

/// 生成した IR が使うエントリの最大の番号 + 1 を表ごとに数え、表の型（`%ArCallbacks` / `%ArRuntime`）のエントリの数はこの exe の表と同じ。
#[test]
fn callbacks_required_counts_the_highest_field() {
    let ir = "  %a = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 3\n  %b = load ptr, ptr %a\n  \
                  %c = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 41\n  \
                  %d = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 6\n";
    assert_eq!(codegen::callbacks_required(ir), Ok((42, 7)));
    assert_eq!(codegen::callbacks_required("define void @f() {\n  ret void\n}\n"), Ok((0, 0)));
    assert!(codegen::callbacks_required("  %a = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 %n\n").is_err());
    assert!(codegen::callbacks_required("  %a = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 %n\n").is_err());
    let src = "fn f(let s: str) -> str:\n    return s + \"!\"\n";
    let tokens = crate::lexer::Lexer::new(src, "").tokenize();
    let stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, _) = codegen::generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");
    let ty = ir.lines().find(|l| l.starts_with("%ArCallbacks = type")).expect("callback table type");
    assert_eq!(ty.matches("ptr").count() as u32, crate::arc_format::CALLBACK_TABLE_LEN);
    let ty = ir.lines().find(|l| l.starts_with("%ArRuntime = type")).expect("runtime table type");
    assert_eq!(ty.matches("ptr").count() as u32, crate::arc_format::RUNTIME_TABLE_LEN);
    let (need, need_rt) = codegen::callbacks_required(&ir).unwrap();
    assert!(need > 0 && need <= crate::arc_format::CALLBACK_TABLE_LEN, "{need}");
    assert!(need_rt <= crate::arc_format::RUNTIME_TABLE_LEN, "{need_rt}");
}

/// 同じ中身なら書き直さない・違う中身なら書き直す（7-8）
#[test]
fn place_native_lib_rewrites_only_changed_contents() {
    let d = scratch("place");
    assert!(place_native_lib(&d, "m_tl_x.dll", b"abc").unwrap(), "first placement writes");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(d.join("m_tl_x.dll")).unwrap().set_modified(old).unwrap();
    assert!(!place_native_lib(&d, "m_tl_x.dll", b"abc").unwrap(), "same contents are not rewritten");
    let touched = std::fs::metadata(d.join("m_tl_x.dll")).unwrap().modified().unwrap();
    assert!(touched > old, "reuse refreshes the modification time");
    assert!(place_native_lib(&d, "m_tl_x.dll", b"abcd").unwrap(), "changed contents are rewritten");
    assert_eq!(std::fs::read(d.join("m_tl_x.dll")).unwrap(), b"abcd");
    let left: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left.len(), 1, "no temporary file is left: {left:?}");
    let _ = std::fs::remove_dir_all(&d);
}

/// 置いてある DLL を使い直すときに開いても、ほかのプロセスはその DLL を読み込める（`LoadLibrary` と同じ共有の形で開ける）。
/// 逆に読み込んでいる最中でも、更新日時は新しくなる（full_compile_plan.md 2-4・open_bugs.md #5 / #14）
#[cfg(windows)]
#[test]
fn reusing_a_native_lib_does_not_block_loading_it() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_DELETE: u32 = 4;
    let d = scratch("touch");
    let path = d.join("m_tl_x.dll");
    std::fs::write(&path, b"abc").unwrap();
    let open_like_loader = || std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(&path);
    // 負の対照: 書ける形で開いていると読み込めない（以前の開き方）
    {
        let _writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert!(open_like_loader().is_err());
    }
    {
        let _touching = open_to_touch(&path).unwrap();
        assert!(open_like_loader().is_ok(), "a DLL being touched can be loaded");
    }
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    open_to_touch(&path).unwrap().set_modified(old).unwrap();
    let _loading = open_like_loader().unwrap();
    assert!(!place_native_lib(&d, "m_tl_x.dll", b"abc").unwrap());
    let touched = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert!(touched > old, "a DLL being loaded is touched");
    drop(_loading);
    let _ = std::fs::remove_dir_all(&d);
}

/// 古いものだけ・同じ prefix の 16 桁のハッシュの名前だけを消す
#[test]
fn remove_stale_native_libs_keeps_recent_and_foreign_files() {
    let d = scratch("stale");
    let ext = native_lib_ext();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 24 * 60 * 60);
    let names = [
        format!("m_tl_{:016x}.{ext}", 1),       // 古い → 消す
        format!("m_tl_{:016x}.{ext}", 2),       // 新しい → 残す
        format!("m_tl_{:016x}.{ext}", 3),       // keep（今書いたもの）→ 残す
        format!("m_tl_b_tl_{:016x}.{ext}", 4),  // 別のモジュール（`m_tl_b`）→ 残す
        format!("n_tl_{:016x}.{ext}", 5),       // 別の prefix → 残す
    ];
    for (i, n) in names.iter().enumerate() {
        std::fs::write(d.join(n), b"x").unwrap();
        if i != 1 {
            std::fs::File::options().write(true).open(d.join(n)).unwrap().set_modified(old).unwrap();
        }
    }
    remove_stale_native_libs(&d, "m_tl", &names[2]);
    for (i, n) in names.iter().enumerate() {
        assert_eq!(d.join(n).exists(), i != 0, "{n}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// 1 つのプロセスで同じ中身を 2 回置くと別のパスになる（DLL の実体を共有しない）
#[test]
fn materialize_native_lib_never_hands_out_a_path_twice() {
    let prefix = format!("ar_test_materialize_{}", std::process::id());
    let bytes = b"not really a dll".to_vec();
    let a = materialize_native_lib(&prefix, &bytes).unwrap();
    let b = materialize_native_lib(&prefix, &bytes).unwrap();
    assert_ne!(a, b);
    assert_eq!(std::fs::read(&a).unwrap(), bytes);
    assert_eq!(std::fs::read(&b).unwrap(), bytes);
    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
}
