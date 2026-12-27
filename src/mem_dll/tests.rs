use super::*;

/// C のソースを clang で DLL にした中身。clang が無ければ `None`。
fn c_dll(name: &str, source: &str) -> Option<Vec<u8>> {
    c_dll_with(name, source, &[])
}

fn c_dll_with(name: &str, source: &str, flags: &[&str]) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("ar_mem_dll_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (src, dll) = (dir.join("m.c"), dir.join("m.dll"));
    std::fs::write(&src, source).unwrap();
    let out = std::process::Command::new("clang").args(["-O2", "-shared", "-o"]).arg(&dll).arg(&src).args(flags).output();
    let bytes = match out {
        Ok(o) if o.status.success() => std::fs::read(&dll).ok(),
        Ok(o) => panic!("clang failed: {}", String::from_utf8_lossy(&o.stderr)),
        Err(_) => None,
    };
    let _ = std::fs::remove_dir_all(&dir);
    if bytes.is_none() {
        eprintln!("SKIPPED: clang is not available");
    }
    bytes
}

/// 読み込んだ DLL の関数を呼べ、同じ中身を 2 回読み込むと大域は別々（別のアドレスへ再配置される）。C ランタイムの関数（import）も動く。
#[test]
fn loads_a_dll_from_memory_twice() {
    let source = "\
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static int counter = 40;
__declspec(dllexport) int add(int a, int b) { return a + b; }
__declspec(dllexport) int bump(void) { return ++counter; }
__declspec(dllexport) int format(char *out, int n) {
    char *p = malloc(32);
    snprintf(p, 32, \"n=%d\", n);
    strcpy(out, p);
    free(p);
    return (int)strlen(out);
}
";
    let Some(bytes) = c_dll("ok", source) else { return };
    type Add = unsafe extern "C" fn(i32, i32) -> i32;
    type Bump = unsafe extern "C" fn() -> i32;
    type Format = unsafe extern "C" fn(*mut u8, i32) -> i32;
    // SAFETY: 上の C のソースから作った DLL。型は C の宣言のとおり
    unsafe {
        let a = MemoryDll::load(&bytes).unwrap();
        let b = MemoryDll::load(&bytes).unwrap();
        let add: Add = std::mem::transmute(a.symbol("add").unwrap());
        assert_eq!(add(40, 2), 42);
        let (bump_a, bump_b): (Bump, Bump) =
            (std::mem::transmute(a.symbol("bump").unwrap()), std::mem::transmute(b.symbol("bump").unwrap()));
        assert_eq!((bump_a(), bump_a(), bump_b()), (41, 42, 41));
        let format: Format = std::mem::transmute(b.symbol("format").unwrap());
        let mut buf = [0u8; 32];
        let n = format(buf.as_mut_ptr(), 7) as usize;
        assert_eq!(&buf[..n], b"n=7");
        assert!(a.symbol("missing").is_none());
    }
}

/// 番地を持つデータの無い DLL（C ランタイムの入口も無い）は再配置の表が無いが、どこにでも置ける。リンカーが表を捨てた DLL は断る。
#[test]
fn a_dll_without_addresses_can_be_moved() {
    let source = "__declspec(dllexport) int twice(int a) { return a * 2; }\n";
    let bare = ["-nostdlib", "-Wl,/NOENTRY"];
    let Some(bytes) = c_dll_with("bare", source, &bare) else { return };
    assert_eq!(Pe::parse(&bytes).unwrap().dirs[DIR_BASERELOC].1, 0);
    // SAFETY: 上の C のソースから作った DLL。型は C の宣言のとおり
    unsafe {
        let dll = MemoryDll::load(&bytes).unwrap();
        let twice: unsafe extern "C" fn(i32) -> i32 = std::mem::transmute(dll.symbol("twice").unwrap());
        assert_eq!(twice(21), 42);
        let fixed = c_dll_with("fixed", source, &[bare[0], bare[1], "-Wl,/FIXED"]).unwrap();
        assert!(MemoryDll::load(&fixed).err().unwrap().contains("cannot be moved"));
    }
}

/// 読み込めない形はエラー: DLL でないもの・壊れたもの・TLS を使う DLL。
#[test]
fn refuses_what_it_cannot_load() {
    // SAFETY: どれも入口を呼ぶ前に断る
    unsafe {
        assert!(MemoryDll::load(b"not a dll").err().unwrap().contains("no MZ header"));
        let exe = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(MemoryDll::load(&exe).err().unwrap().contains("not a DLL"));
        let Some(bytes) = c_dll("tls", "__declspec(thread) int t = 1;\n__declspec(dllexport) int get(void) { return t; }\n") else {
            return;
        };
        assert!(MemoryDll::load(&bytes).err().unwrap().contains("thread-local storage"));
    }
}

/// 途中で切れた DLL は、節が範囲の外になってエラー。
#[test]
fn refuses_a_truncated_dll() {
    let Some(bytes) = c_dll("cut", "__declspec(dllexport) int one(void) { return 1; }\n") else { return };
    // SAFETY: 入口を呼ぶ前に断る
    let e = unsafe { MemoryDll::load(&bytes[..bytes.len() / 2]) }.err().unwrap();
    assert!(e.contains("out of range") || e.contains("truncated"), "{e}");
}
