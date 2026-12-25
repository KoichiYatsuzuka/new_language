// interpreter/py_interop/dll.rs — `python3XY.dll`（Linux は `libpython3.X.so`・7-3、macOS は `libpython3.X.dylib`・7-10）を初めて使うときに読む（full_compile_plan.md 3-1・D-3）。
//
// ⚠⚠ `arrow.exe` は `python3XY.dll` を import しない。pyo3 が参照する `__imp_<名前>` のスロットと関数の入口は `build.rs` が作り、
//   このクレートのオブジェクトに入る（`python312.lib` の中身はリンクされない）。ここはそのスロットを `LoadLibrary` / `GetProcAddress`
//   で埋める。⇒ Python を使わないプログラムは `python3XY.dll` が無くても動く。
//   Linux の形は `build/py_elf.rs` の先頭: 関数は同じ。データは、参照する側の表に入っている仮の番地を、読んだ後に書き換える（[`data_refs`]）。
//   macOS の形は `build/py_macho.rs` の先頭: 表には 0 が入っていて、名前で引いて書き換える。
// ⚠ 読むのは次のどれかが最初に起きたとき:
//   - Arrow が CPython を使い始める入口（`import[py]`・`=> py_list[T]` などのキャスト）が [`require_python`] を呼んだとき。
//     読めなければ例外（`RuntimeError`）にする。
//   - それ以外の経路で pyo3 が CPython の関数を呼んだとき（関数のスロットははじめ読み込みの入口を指す）。読めなければ
//     理由を出して終わる（exit 1）。⚠ 入口を通さずに CPython へ入る経路を作らないこと（例外にできない）。
// DLL の探し方（Windows・3-5）:
//   1. `LoadLibrary` の既定（exe のフォルダ・System32・PATH など）。3-1 より前の `arrow.exe` が起動時に探したのと同じで、PATH で選べる。
//   2. 無ければ、登録された Python（PEP 514・`import_fs::registered_python_dir`）のフォルダの DLL。python.org のインストーラーは PATH に
//      足さなくても登録する。DLL が頼る `vcruntime140.dll` もそのフォルダから読む（`LOAD_WITH_ALTERED_SEARCH_PATH`）。
// ⚠ 標準ライブラリは CPython が DLL の隣（`Lib\os.py`）に探す。2 は `Lib\os.py` が無ければ使わない（CPython の初期化は失敗すると
//   プロセスごと止まり、例外にできない）。1 は確かめない（3-1 より前と同じ。PYTHONHOME などで CPython が別に見つけることがある）。
// 探し方（Linux・7-3）:
//   0. 環境変数 `AR_PYTHON_LIB`（`libpython3.X.so` のパス）があれば、それだけ。
//   1. OS のローダーの既定（`LD_LIBRARY_PATH`・`/etc/ld.so.cache`）で `libpython3.X.so.1.0`。
//   2. PATH の `python3.X` / `python3` / `python` のうち同じ版のものに、共有ライブラリの場所を尋ねる（自分でビルドした Python・pyenv など）。
//   ⚠ `RTLD_GLOBAL` で読む: Linux の拡張モジュール（numpy など）は `libpython` をリンクせず、全体から見える名前に頼る。
// 探し方（macOS・7-10）: 0 は Linux と同じ。1 は PATH の `python3.X`、2 は python.org と Homebrew の決まった場所（[`standard_places`]）、
//   3 は PATH の `python3` / `python`。⚠ `python3` を後にする: 開発ツールの無い macOS の `/usr/bin/python3` は、インストールを勧める窓を出す。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/py_dll_slots.rs"));

extern "C" {
    /// `build.rs` が作ったスロット（`__imp_<名前>` が並ぶ）。関数のスロットははじめ `__ar_py_lazy_<i>` を指し、データは 0。
    static __ar_py_slots: [AtomicUsize; PY_SLOTS];
}

/// 読み込んだ結果（1 回だけ読む。失敗も覚えておき、同じ理由を返す）。成功なら、DLL に無かった関数のスロットの番号。
static LOADED: OnceLock<Result<Vec<usize>, String>> = OnceLock::new();

/// `python3XY.dll` を読み、スロットを埋める（2 回目からは結果を返すだけ）。`what` は使おうとしたもの（エラーの文に入れる）。
pub(crate) fn require_python(what: &str) -> Result<(), String> {
    match LOADED.get_or_init(load) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("RuntimeError: this program uses Python ({what}), but {e}")),
    }
}

/// このビルドが使う Python の版（`3.12`・`build.rs`）。
const PY_VERSION: &str = env!("ARROW_PY_VERSION");

#[cfg(windows)]
use libloading::os::windows::Library;
#[cfg(unix)]
use libloading::os::unix::Library;

/// `python3XY.dll` を探して読む（探し方はこのファイルの先頭）。見つからなければ、何が足りないかの説明。
#[cfg(windows)]
fn open_python_dll() -> Result<Library, String> {
    use libloading::os::windows::LOAD_WITH_ALTERED_SEARCH_PATH;
    let on_path = match unsafe { Library::new(PY_DLL) } {
        Ok(lib) => return Ok(lib),
        Err(e) => load_error(&e),
    };
    let Some(dir) = crate::import_fs::registered_python_dir() else {
        return Err(format!(
            "Python {PY_VERSION} was not found: {PY_DLL} is not next to the program, in System32 or on PATH ({on_path}), \
             and no Python {PY_VERSION} is registered (HKEY_CURRENT_USER or HKEY_LOCAL_MACHINE \
             Software\\Python\\PythonCore\\{PY_VERSION}); install Python {PY_VERSION} (64-bit) from python.org"
        ));
    };
    let landmark = dir.join("Lib").join("os.py");
    if !landmark.is_file() {
        return Err(format!(
            "the Python {PY_VERSION} registered at '{}' has no standard library ('{}' is missing); reinstall Python {PY_VERSION}",
            dir.display(),
            landmark.display()
        ));
    }
    let path = dir.join(PY_DLL);
    unsafe { Library::load_with_flags(&path, LOAD_WITH_ALTERED_SEARCH_PATH) }.map_err(|e| {
        format!("{PY_DLL} of the Python {PY_VERSION} registered at '{}' could not be loaded ({})", dir.display(), load_error(&e))
    })
}

/// `libpython3.X.so` を探して読む（探し方はこのファイルの先頭）。見つからなければ、何が足りないかの説明。
#[cfg(unix)]
fn open_python_dll() -> Result<Library, String> {
    use libloading::os::unix::{RTLD_GLOBAL, RTLD_NOW};
    // SAFETY: CPython の共有ライブラリ（読み込みのときに走る初期化は無い）
    let open = |path: &std::ffi::OsStr| unsafe { Library::open(Some(path), RTLD_NOW | RTLD_GLOBAL) };
    if let Some(path) = std::env::var_os("AR_PYTHON_LIB").filter(|p| !p.is_empty()) {
        return open(&path).map_err(|e| {
            format!("Python {PY_VERSION} was not found: AR_PYTHON_LIB is '{}', which could not be loaded ({})", path.to_string_lossy(), load_error(&e))
        });
    }
    let versioned = format!("python{PY_VERSION}");
    let first = |paths: Vec<std::path::PathBuf>| paths.iter().find_map(|p| open(p.as_os_str()).ok());
    if cfg!(target_os = "macos") {
        let found = first(libraries_of_python_on_path(&[&versioned]))
            .or_else(|| first(standard_places()))
            .or_else(|| first(libraries_of_python_on_path(&["python3", "python"])));
        return found.ok_or_else(|| {
            format!(
                "Python {PY_VERSION} was not found: no Python {PY_VERSION} on PATH has a shared library, and there is none in \
                 /Library/Frameworks/Python.framework or Homebrew's folders; install it (python.org, or \
                 `brew install python@{PY_VERSION}`), or set AR_PYTHON_LIB to the path of its shared library"
            )
        });
    }
    let by_name = match open(PY_DLL.as_ref()) {
        Ok(lib) => return Ok(lib),
        Err(e) => load_error(&e),
    };
    if let Some(lib) = first(libraries_of_python_on_path(&[&versioned, "python3", "python"])) {
        return Ok(lib);
    }
    Err(format!(
        "Python {PY_VERSION} was not found: {PY_DLL} is not in the system's library folders ({by_name}), and no Python {PY_VERSION} on PATH \
         has a shared library; install it (Debian / Ubuntu: `apt install libpython{PY_VERSION}`; Fedora: `dnf install python3-libs`), \
         or set AR_PYTHON_LIB to the path of {PY_DLL}"
    ))
}

/// macOS の Python の決まった場所: python.org のインストーラーと、Homebrew（AArch64・x86-64）。
#[cfg(unix)]
fn standard_places() -> Vec<std::path::PathBuf> {
    let inside = format!("Python.framework/Versions/{PY_VERSION}/Python");
    ["/Library".to_string(), format!("/opt/homebrew/opt/python@{PY_VERSION}"), format!("/usr/local/opt/python@{PY_VERSION}")]
        .map(|root| std::path::Path::new(&root).join("Frameworks").join(&inside))
        .to_vec()
}

/// PATH の `names` の Python のうち、この版のものが持つ共有ライブラリのパスの候補。
#[cfg(unix)]
fn libraries_of_python_on_path(names: &[&str]) -> Vec<std::path::PathBuf> {
    let script = "import os, sys, sysconfig; v = sysconfig.get_config_var; \
                  print('%d.%d' % sys.version_info[:2]); \
                  [print(os.path.join(d, v('INSTSONAME'))) for d in (v('PYTHONFRAMEWORKPREFIX'), v('LIBDIR'), v('LIBPL'), os.path.join(sys.base_prefix, 'lib')) if d and v('INSTSONAME')]";
    let mut found = Vec::new();
    for exe in names {
        let Ok(out) = std::process::Command::new(exe).args(["-c", script]).output() else { continue };
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut lines = text.lines();
        if out.status.success() && lines.next() == Some(PY_VERSION) {
            found.extend(lines.map(std::path::PathBuf::from));
        }
    }
    found
}

/// 読んだ DLL の中の `name` の番地。無ければ 0。
fn address(lib: &Library, name: &std::ffi::CStr) -> usize {
    // SAFETY: 番地を引くだけ（使う側が、pyo3 の宣言した型で使う）
    let found = unsafe { lib.get::<*const ()>(name.to_bytes_with_nul()) };
    #[cfg(windows)]
    return found.map_or(0, |s| s.into_raw().map_or(0, |f| f as usize));
    #[cfg(unix)]
    return found.map_or(0, |s| s.into_raw() as usize);
}

fn load() -> Result<Vec<usize>, String> {
    // ⚠ 読んだ DLL は手放さない（CPython は終わるまで使い続ける）
    let lib = open_python_dll()?;
    let mut missing = Vec::new();
    for (i, name) in PY_NAMES.iter().enumerate() {
        match address(&lib, name) {
            // SAFETY: `build.rs` が作った、書ける領域のスロット
            a if a != 0 => unsafe { __ar_py_slots[i].store(a, Ordering::Release) },
            // ⚠ DLL に無い名前（版の違う DLL）は、関数ならはじめの値（読み込みの入口）のまま残し、呼ばれたら名前を出して止まる
            //   （`__ar_py_lazy_load`）。データは 0 のまま（読むのは pyo3 だけで、同じ版の DLL なら全部ある）。
            _ if i < PY_FUNCS => missing.push(i),
            _ => {}
        }
    }
    std::mem::forget(lib);
    #[cfg(unix)]
    data_refs::resolve()?;
    Ok(missing)
}

fn load_error(e: &libloading::Error) -> String {
    match std::error::Error::source(e) {
        Some(os) => format!("{os}"),
        None => format!("{e}"),
    }
}

/// 関数のスロットがまだ読み込みの入口を指しているときに、`build.rs` の `__ar_py_lazy_common` から呼ばれる。`slot` はそのスロットの番地。
/// 戻ると、埋まったスロットへ飛び直す。読めない・DLL にその関数が無いときは理由を出して終わる（ここからは例外にできない）。
/// ⚠ `#[no_mangle]` にしない: アセンブリは `sym` で引き（`build.rs`）、名前を固定すると付属 DLL がこの関数を公開してしまう（3-3）。
extern "C" fn __ar_py_lazy_load(slot: *const AtomicUsize) {
    let base = unsafe { __ar_py_slots.as_ptr() };
    let index = (slot as usize - base as usize) / std::mem::size_of::<AtomicUsize>();
    let name = PY_NAMES.get(index).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let failure = match LOADED.get_or_init(load) {
        Err(e) => Some(format!("RuntimeError: this program uses Python (it called '{name}'), but {e}")),
        Ok(missing) if missing.contains(&index) => Some(format!("RuntimeError: {PY_DLL} has no function '{name}'")),
        Ok(_) => None,
    };
    if let Some(msg) = failure {
        eprintln!("{msg}");
        std::process::exit(1);
    }
}

/// Linux の CPython のデータ（`PyExc_ValueError`・`PyUnicode_Type` など）への参照を、読んだ `libpython` の番地に直す（full_compile_plan.md 7-3）。
///
/// `build/py_elf.rs` は、これらの名前を仮の番地（`__ar_py_slots` の番地 + `PY_MAGIC` + 番号 × `PY_MAGIC_STEP`）として定義する。コードは番地をリンカーの作る表（GOT）
/// から読むので、この共有ライブラリ（か exe）の書ける領域と、起動の後に読み取り専用になった領域（RELRO）から仮の番地を探して書き換える。
#[cfg(target_os = "linux")]
mod data_refs {
    use super::{AtomicUsize, Ordering, PY_FUNCS, PY_MAGIC, PY_MAGIC_STEP, PY_SLOTS, __ar_py_slots};

    /// このコードを含む共有ライブラリ（か exe）の領域。
    #[derive(Default)]
    struct Ranges {
        /// 書ける領域の、ファイルから読んだ部分（始め, 終わり）
        data: Vec<(usize, usize)>,
        /// 起動の後に読み取り専用になった領域（始め, 終わり）
        relro: Option<(usize, usize)>,
    }

    pub(super) fn resolve() -> Result<(), String> {
        let mut ranges = Ranges::default();
        // SAFETY: `find` は渡した `ranges` にだけ書く
        unsafe { libc::dl_iterate_phdr(Some(find), (&mut ranges as *mut Ranges).cast()) };
        if ranges.data.is_empty() {
            return Err("this program's own data could not be found in memory".to_string());
        }
        // SAFETY: 定数を尋ねるだけ
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        // OS のローダーと同じ丸め方（両端とも切り捨て）
        let relro = ranges.relro.map(|(from, to)| (from & !(page - 1), to & !(page - 1))).filter(|(from, to)| from < to);
        let protect = |prot: i32| match relro {
            // SAFETY: このコードを含むライブラリの RELRO の領域。書き換える間だけ書けるようにして、戻す
            Some((from, to)) if unsafe { libc::mprotect(from as *mut libc::c_void, to - from, prot) } != 0 => {
                Err(format!("cannot change the protection of this program's data: {}", std::io::Error::last_os_error()))
            }
            _ => Ok(()),
        };
        let first = (std::ptr::addr_of!(__ar_py_slots) as usize).wrapping_add(PY_MAGIC);
        protect(libc::PROT_READ | libc::PROT_WRITE)?;
        for &(from, to) in &ranges.data {
            for at in (from.next_multiple_of(8)..to & !7).step_by(8) {
                // SAFETY: 書ける領域の中の、揃った 8 バイト
                let word = unsafe { &*(at as *const AtomicUsize) };
                let offset = word.load(Ordering::Relaxed).wrapping_sub(first);
                if offset < (PY_SLOTS - PY_FUNCS) * PY_MAGIC_STEP {
                    // SAFETY: スロットの範囲の中（上で確かめた）
                    let addr = unsafe { __ar_py_slots[PY_FUNCS + offset / PY_MAGIC_STEP].load(Ordering::Relaxed) };
                    // ⚠ 読んだライブラリに無い名前（0）は仮の番地のまま残す。使えばそこで止まる（ありえない番地なので、別のものは読まない）
                    if addr != 0 {
                        word.store(addr + offset % PY_MAGIC_STEP, Ordering::Relaxed);
                    }
                }
            }
        }
        protect(libc::PROT_READ)
    }

    /// `dl_iterate_phdr` の相手: `__ar_py_slots` を含むものを見つけたら、領域を `out` に写して終わる。
    unsafe extern "C" fn find(info: *mut libc::dl_phdr_info, _size: usize, out: *mut libc::c_void) -> libc::c_int {
        // SAFETY: OS が渡す有効なポインタ
        let info = unsafe { &*info };
        let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
        let base = info.dlpi_addr as usize;
        let own = std::ptr::addr_of!(__ar_py_slots) as usize;
        let start = |h: &libc::Elf64_Phdr| base + h.p_vaddr as usize;
        let writable = |h: &&libc::Elf64_Phdr| h.p_type == libc::PT_LOAD && h.p_flags & libc::PF_W != 0;
        if !headers.iter().filter(writable).any(|h| (start(h)..start(h) + h.p_memsz as usize).contains(&own)) {
            return 0;
        }
        // SAFETY: `resolve` が渡した `Ranges`
        let out = unsafe { &mut *out.cast::<Ranges>() };
        out.data = headers.iter().filter(writable).map(|h| (start(h), start(h) + h.p_filesz as usize)).collect();
        out.relro = headers.iter().find(|h| h.p_type == libc::PT_GNU_RELRO).map(|h| (start(h), start(h) + h.p_memsz as usize));
        1
    }
}

/// macOS の CPython のデータへの参照を、読んだ `libpython` の番地に直す（full_compile_plan.md 7-10・`build/py_macho.rs`）。
///
/// コードは番地をリンカーの作る表（`__got`）から読む。起動のときに入るのは 0 なので、値では探せない。表のどの行がどの名前かは、ファイルの記号の表
/// （間接の記号の表）に書いてあり、起動した後もメモリーにある。
/// ⚠ 表を通さない参照（Rust の `static` の初期値に `&PyUnicode_Type` と書いたもの）は直せない。いまは 1 つも無く、`platform_gate.py` の
///   `python_data_refs` が確かめる。
#[cfg(target_os = "macos")]
mod data_refs {
    use super::{AtomicUsize, Ordering, PY_FUNCS, PY_NAMES, PY_SLOTS, __ar_py_slots};
    use std::ffi::{c_char, CStr};

    // `<mach-o/loader.h>` の値
    const LC_SYMTAB: u32 = 0x2;
    const LC_DYSYMTAB: u32 = 0xb;
    const LC_SEGMENT_64: u32 = 0x19;
    const S_NON_LAZY_SYMBOL_POINTERS: u32 = 6;
    /// 起動の後に読み取り専用になる領域（`__DATA_CONST`）の印
    const SG_READ_ONLY: u32 = 0x10;
    /// 間接の記号の表の、名前の無い行（同じ exe の中の番地）の印
    const INDIRECT_SYMBOL_LOCAL_OR_ABS: u32 = 0xc000_0000;
    const VM_PROT_READ: i32 = 1;
    const VM_PROT_WRITE: i32 = 2;
    const VM_PROT_COPY: i32 = 0x10;

    extern "C" {
        static mach_task_self_: u32;
        fn vm_protect(task: u32, address: usize, size: usize, set_maximum: i32, protection: i32) -> i32;
    }

    /// `at` にある値。
    /// # Safety
    /// `at` は、OS が読み込んだこのファイルの中の `T` の番地であること。
    unsafe fn read<T: Copy>(at: usize) -> T {
        unsafe { std::ptr::read_unaligned(at as *const T) }
    }

    /// 番地の表（`__got`）の 1 つ。
    struct Pointers {
        address: usize,
        count: usize,
        /// 間接の記号の表の、はじめの行
        first: usize,
        /// 書き換える間だけ書けるようにする領域（番地, 大きさ）
        locked: Option<(usize, usize)>,
    }

    pub(super) fn resolve() -> Result<(), String> {
        let own = std::ptr::addr_of!(__ar_py_slots);
        let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
        // SAFETY: このファイルの中の番地を尋ねるだけ
        if unsafe { libc::dladdr(own.cast(), &mut info) } == 0 {
            return Err("this program's own data could not be found in memory".to_string());
        }
        // SAFETY: OS が読み込んだこのファイルの先頭。下の読み込みは、どれも先頭からの記述のとおりの番地
        unsafe { rewrite(info.dli_fbase as usize) }
    }

    unsafe fn rewrite(header: usize) -> Result<(), String> {
        let (mut text, mut linkedit, mut symtab, mut indirect) = (None, None, None, None);
        let mut tables = Vec::new();
        let mut at = header + 32;
        for _ in 0..unsafe { read::<u32>(header + 16) } {
            let (kind, size) = unsafe { (read::<u32>(at), read::<u32>(at + 4)) };
            let word = |offset: usize| unsafe { read::<u32>(at + offset) } as usize;
            match kind {
                LC_SYMTAB => symtab = Some((word(8), word(16))),
                LC_DYSYMTAB => indirect = Some(word(56)),
                LC_SEGMENT_64 => {
                    let long = |offset: usize| unsafe { read::<u64>(at + offset) } as usize;
                    let name = unsafe { read::<[u8; 16]>(at + 8) };
                    let (address, bytes, file) = (long(24), long(32), long(40));
                    if name.starts_with(b"__TEXT\0") {
                        text = Some(address);
                    } else if name.starts_with(b"__LINKEDIT\0") {
                        linkedit = Some((address, file));
                    }
                    let locked = (word(68) as u32 & SG_READ_ONLY != 0).then_some((address, bytes));
                    for i in 0..word(64) {
                        let section = 72 + i * 80;
                        if word(section + 64) as u32 & 0xff == S_NON_LAZY_SYMBOL_POINTERS {
                            tables.push(Pointers {
                                address: long(section + 32),
                                count: long(section + 40) / 8,
                                first: word(section + 68),
                                locked,
                            });
                        }
                    }
                }
                _ => {}
            }
            at += size as usize;
        }
        let (Some(text), Some(linkedit), Some((symbols, strings)), Some(indirect)) = (text, linkedit, symtab, indirect) else {
            return Err("this program has no symbol table (it was changed after it was built)".to_string());
        };
        // ファイルに書いてある番地と、読み込まれた番地の差
        let slide = header.wrapping_sub(text);
        let in_file = |offset: usize| linkedit.0.wrapping_add(slide).wrapping_sub(linkedit.1).wrapping_add(offset);
        let datas: std::collections::HashMap<&CStr, usize> = (PY_FUNCS..PY_SLOTS).map(|i| (PY_NAMES[i], i)).collect();
        for t in &tables {
            unsafe { protect(t.locked, slide, VM_PROT_READ | VM_PROT_WRITE | VM_PROT_COPY)? };
            for i in 0..t.count {
                let symbol: u32 = unsafe { read(in_file(indirect) + (t.first + i) * 4) };
                if symbol & INDIRECT_SYMBOL_LOCAL_OR_ABS != 0 {
                    continue;
                }
                let name = in_file(strings) + unsafe { read::<u32>(in_file(symbols) + symbol as usize * 16) } as usize;
                // C の名前の前の `_` を飛ばす
                let name = unsafe { CStr::from_ptr(name as *const c_char) };
                let Some(name) = name.to_bytes().strip_prefix(b"_").map(|_| unsafe { CStr::from_ptr(name.as_ptr().add(1)) }) else { continue };
                if let Some(&slot) = datas.get(name) {
                    // ⚠ 読んだライブラリに無い名前は 0 のまま残る（使えばそこで止まる）
                    let address = unsafe { __ar_py_slots[slot].load(Ordering::Relaxed) };
                    unsafe { &*((t.address.wrapping_add(slide) + i * 8) as *const AtomicUsize) }.store(address, Ordering::Relaxed);
                }
            }
            unsafe { protect(t.locked, slide, VM_PROT_READ)? };
        }
        Ok(())
    }

    unsafe fn protect(range: Option<(usize, usize)>, slide: usize, protection: i32) -> Result<(), String> {
        let Some((address, size)) = range else { return Ok(()) };
        match unsafe { vm_protect(mach_task_self_, address.wrapping_add(slide), size, 0, protection) } {
            0 => Ok(()),
            code => Err(format!("cannot change the protection of this program's data (vm_protect: {code})")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::PyAnyMethods;
    use std::process::Command;

    /// 子のプロセスで走らせるテスト（`AR_PY_DLL_CHILD` が無ければ何もしない）。テストのプロセスは 1 つなので、ほかのテストが
    /// DLL を読んだ後では、はじめの状態を試せない。
    #[test]
    fn child() {
        let Ok(mode) = std::env::var("AR_PY_DLL_CHILD") else { return };
        match mode.as_str() {
            // `require_python` を通らずに pyo3 が CPython へ入る: スロットのはじめの値（読み込みの入口）が DLL を読み、呼び出しを続ける
            "lazy" => {
                assert!(LOADED.get().is_none());
                let v: i64 =
                    pyo3::Python::with_gil(|py| py.eval_bound("6 * 7", None, None).unwrap().extract().unwrap());
                assert_eq!(v, 42);
                assert!(matches!(LOADED.get(), Some(Ok(_))));
            }
            // DLL が見つからない: 入口は例外の文を返し、それ以外の経路は理由を出して exit 1
            "missing" => {
                let e = require_python("test").unwrap_err();
                let head = format!("RuntimeError: this program uses Python (test), but Python {PY_VERSION} was not found: ");
                assert!(e.starts_with(&head), "{e}");
                let how = if cfg!(windows) { "(64-bit) from python.org" } else { "could not be loaded" };
                assert!(e.contains(how), "{e}");
                pyo3::Python::with_gil(|_| ());
                unreachable!("the lazy entry should have exited");
            }
            other => panic!("unknown AR_PY_DLL_CHILD={other}"),
        }
    }

    /// `narrow`: PATH を System32 と Windows だけにする。`registry`: 登録された Python を見るか（見ないのは Python の無い機械の代わり）。
    fn run_child(mode: &str, narrow: bool, registry: bool) -> std::process::Output {
        let name = format!("{}::child", module_path!().split_once("::").map_or(module_path!(), |(_, rest)| rest));
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", &name, "--nocapture", "--test-threads=1"]).env("AR_PY_DLL_CHILD", mode);
        if narrow && cfg!(windows) {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            cmd.env("PATH", format!(r"{root}\System32;{root}"));
        }
        if !registry {
            cmd.env("AR_PY_NO_REGISTRY", "1");
            #[cfg(unix)]
            cmd.env("AR_PYTHON_LIB", "/nonexistent/libpython.so");
        }
        cmd.output().unwrap()
    }

    #[test]
    fn python_dll_is_loaded_on_first_use() {
        let out = run_child("lazy", false, true);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&out.stdout));
    }

    /// PATH に無くても、登録された Python（PEP 514）の DLL を読み、CPython が標準ライブラリを見つけて動く（3-5）。
    #[test]
    #[cfg(windows)]
    fn python_dll_is_found_through_the_registry() {
        if crate::import_fs::registered_python_dir().is_none() {
            println!("SKIPPED: no Python {PY_VERSION} is registered");
            return;
        }
        let out = run_child("lazy", true, true);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&out.stdout));
    }

    #[test]
    fn a_missing_python_dll_is_reported() {
        let out = run_child("missing", true, false);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("RuntimeError: this program uses Python (it called '"), "{stderr}");
        assert!(stderr.contains(&format!("but Python {PY_VERSION} was not found: ")), "{stderr}");
    }
}
