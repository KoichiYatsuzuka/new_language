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
    write_tlc_native("fn f(let x: int) -> int:\n    return x\n", "ok", &exports, b"dll", have, &ok).unwrap();
    let arc = crate::arc_format::read(&ok).unwrap();
    assert_eq!(arc.native.as_ref().map(|(e, dll)| (e.len(), dll.as_slice())), Some((1, &b"dll"[..])));
    assert_eq!(load_tlc(&ok).unwrap().0, "ok");
    let _ = take_native_bytes("ok");

    let newer = d.join("newer.arc");
    write_tlc_native("", "newer", &exports, b"dll", (have.0 + 1, have.1), &newer).unwrap();
    let err = load_tlc(&newer).unwrap_err().to_string();
    assert!(err.contains("compiled by a newer arrow") && err.contains("--compile"), "{err}");
    assert!(take_native_bytes("newer").is_none(), "a refused DLL must not be registered");
    // 実行時の表が大きすぎる（3-18）
    let newer_rt = d.join("newer_rt.arc");
    write_tlc_native("", "newer_rt", &exports, b"dll", (have.0, have.1 + 1), &newer_rt).unwrap();
    let err = load_tlc(&newer_rt).unwrap_err().to_string();
    assert!(err.contains("compiled by a newer arrow") && err.contains("runtime callbacks"), "{err}");
    assert!(take_native_bytes("newer_rt").is_none(), "a refused DLL must not be registered");

    // レイアウトの版が違う version 5（新しい・古い）: 作り直すよう知らせてエラー
    let layout_of = |layout: u32| {
        let p = d.join(format!("layout{layout}.arc"));
        write_tlc_native("", "lay", &exports, b"dll", have, &p).unwrap();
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
    assert!(crate::arc_format::parse(&v0).is_ok_and(|a| a.native.is_none() && a.source == "let x = 1\n"));

    // version 2（取り除いた JIT のビットコードの形）は今も読まない（新しい形と読み違えない）
    let mut v2 = v1.clone();
    v2[4..8].copy_from_slice(&2u32.to_le_bytes());
    let err = crate::arc_format::parse(&v2).err().expect("version 2 must be refused");
    assert!(err.contains("unsupported .arc version 2"), "{err}");
    let _ = std::fs::remove_dir_all(&d);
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
