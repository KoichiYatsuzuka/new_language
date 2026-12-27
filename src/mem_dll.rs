// mem_dll.rs — `.arc` に埋め込んだ DLL を、ファイルに書かずにメモリから読み込む（Windows・full_compile_plan.md 4-3・D-8）。
//
// 使うのは、`.arc` を import する `arrow.exe`・`--standalone` のフォルダの付属 DLL・`--bundle` の exe。`--standalone-exe` の exe は機械語を直接
// リンクするので使わない（6-7・`crate::linked`）。
//
// 以前は中身を `%TEMP%` に書いてから `LoadLibrary` で読み、プロセスをまたいで使い回していた（`materialize_native_lib`）。読み込んだ DLL は
// 走っている間は消せず、消す予約（`FILE_FLAG_DELETE_ON_CLOSE`）をしても終わった後に残るので、ファイルが一時フォルダに溜まった。
// ここでは OS のローダーがすることを自分でする:
//
// 1. 大きさ `SizeOfImage` のメモリを取り、ヘッダと各節を仮想アドレスの位置へ写す
// 2. 再配置（`IMAGE_REL_BASED_DIR64` だけ）を取ったアドレスに合わせる
// 3. import を `LoadLibraryA` / `GetProcAddress` で埋める（KERNEL32 と、C ランタイムの `api-ms-win-crt-*`）
// 4. 節ごとに保護を付け、例外の表（`.pdata`）を `RtlAddFunctionTable` で登録する（スタックをたどれるように）
// 5. 入口（静的にリンクした C ランタイムの `_DllMainCRTStartup`。部品の `lib/` とリンクした DLL には無い・8-6）を `DLL_PROCESS_ATTACH` で呼ぶ
// 6. 公開した名前の表（export）から記号を引く
//
// ⚠ 読み込める DLL は生成コードの形だけ: PE32+・この CPU 向け・TLS の表と遅延 import が無い・節の境界がページの大きさ以上。
//   ほかはエラーにする（黙って OS のローダーへ回さない）。Rust の DLL（`import[rs]` の中継）は TLS を使うので、ファイルから読む。
// ⚠ 一度読み込んだものは解放しない（生成コードの関数のポインタ・型記述子をプロセスの終わりまで持つ・D-12）。OS はこの DLL を知らないので、
//   スレッドの開始・終了の通知（`DLL_THREAD_ATTACH`）は来ない。静的な C ランタイムはスレッドごとの領域を FLS で必要なときに作るので要らない。
// ⚠ プロセスが CFG（Control Flow Guard）を強制すると、ここで読み込んだ関数への間接呼び出しが止められる。`arrow.exe` と付属の exe・DLL は
//   CFG を有効にしていない（`IMAGE_DLL_CHARACTERISTICS_GUARD_CF` が無い）。
// ⚠ デバッガ・スタックのサンプリング（`scripts/prof_stacks.ps1`）からはモジュールとして見えない。`AR_NATIVE_FROM_FILE=1` で前のとおり
//   ファイルから読む（`partial_compiler::native_from_file`）。

use std::collections::HashMap;
use std::ffi::c_void;

/// メモリから読み込んだ DLL。解放しない。
pub struct MemoryDll {
    /// 公開した名前 → アドレス
    exports: HashMap<String, usize>,
}

impl MemoryDll {
    /// 公開した記号 `name` のアドレス。無ければ `None`。
    pub fn symbol(&self, name: &str) -> Option<*const c_void> {
        self.exports.get(name).map(|&a| a as *const c_void)
    }

    /// DLL の中身 `bytes` を読み込み、入口を呼ぶ。
    ///
    /// # Safety
    /// `bytes` は信頼できる DLL（今の exe か版の合う arrow が作った生成コード）であること。入口と import した関数を実行する。
    pub unsafe fn load(bytes: &[u8]) -> Result<MemoryDll, String> {
        let pe = Pe::parse(bytes)?;
        let size = pe.size_of_image as usize;
        let base = VirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize;
        if base == 0 {
            return Err(format!("cannot allocate {size} bytes for the DLL: {}", std::io::Error::last_os_error()));
        }
        // ⚠ ここから先の失敗ではメモリを返す（入口を呼ぶ前なので、どこからも指されていない）
        let loaded = map(&pe, bytes, base).and_then(|()| {
            relocate(&pe, base)?;
            resolve_imports(&pe, base)?;
            protect(&pe, base)?;
            register_unwind(&pe, base)?;
            exports(&pe, base)
        });
        let exports = match loaded {
            Ok(e) => e,
            Err(e) => {
                VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
                return Err(e);
            }
        };
        FlushInstructionCache(GetCurrentProcess(), base as *const c_void, size);
        if pe.entry != 0 {
            type DllMain = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
            // SAFETY: 入口は節の中のコード（`Pe::parse` が範囲を確かめた）。保護は付け終えた
            let main: DllMain = std::mem::transmute(base + pe.entry as usize);
            if main(base as *mut c_void, DLL_PROCESS_ATTACH, std::ptr::null_mut()) == 0 {
                // ⚠ 初期化に失敗した DLL のメモリは返さない（途中で登録したものが指しているかもしれない）
                return Err("the DLL's initialisation (DllMain) failed".to_string());
            }
        }
        Ok(MemoryDll { exports })
    }
}

// ── PE の読み方 ───────────────────────────────────────────────────────────────

const DLL_PROCESS_ATTACH: u32 = 1;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_EXECUTE: u32 = 0x10;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_SIZE: u32 = 0x1000;

#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = 0x8664;
#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = 0xAA64;
/// `RUNTIME_FUNCTION` の大きさ（x64: 開始・終わり・巻き戻しの情報、ARM64: 開始・情報）。
#[cfg(target_arch = "x86_64")]
const RUNTIME_FUNCTION_SIZE: u32 = 12;
#[cfg(target_arch = "aarch64")]
const RUNTIME_FUNCTION_SIZE: u32 = 8;

const DIR_EXPORT: usize = 0;
const DIR_IMPORT: usize = 1;
const DIR_EXCEPTION: usize = 3;
const DIR_BASERELOC: usize = 5;
const DIR_TLS: usize = 9;
const DIR_DELAY_IMPORT: usize = 13;

/// 節 1 つ。
struct Section {
    name: String,
    virtual_address: u32,
    virtual_size: u32,
    raw_offset: u32,
    raw_size: u32,
    characteristics: u32,
}

/// 読んだ PE のヘッダ。
struct Pe {
    image_base: u64,
    /// `ImageBase` のほかの場所には置けない（リンカーが再配置の表を捨てた）
    fixed: bool,
    size_of_image: u32,
    size_of_headers: u32,
    entry: u32,
    dirs: Vec<(u32, u32)>,
    sections: Vec<Section>,
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(truncated)
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().expect("4 bytes"))).ok_or_else(truncated)
}

fn u64_at(b: &[u8], at: usize) -> Result<u64, String> {
    b.get(at..at + 8).map(|s| u64::from_le_bytes(s.try_into().expect("8 bytes"))).ok_or_else(truncated)
}

fn truncated() -> String {
    "the DLL is truncated".to_string()
}

impl Pe {
    fn parse(b: &[u8]) -> Result<Pe, String> {
        if b.get(..2) != Some(b"MZ") {
            return Err("not a DLL (no MZ header)".to_string());
        }
        let nt = u32_at(b, 0x3C)? as usize;
        if b.get(nt..nt + 4) != Some(b"PE\0\0") {
            return Err("not a DLL (no PE header)".to_string());
        }
        let file = nt + 4;
        let machine = u16_at(b, file)?;
        if machine != MACHINE {
            return Err(format!("the DLL is for another CPU (machine 0x{machine:04X})"));
        }
        let n_sections = u16_at(b, file + 2)? as usize;
        let opt_size = u16_at(b, file + 16)? as usize;
        const IMAGE_FILE_DLL: u16 = 0x2000;
        const IMAGE_FILE_RELOCS_STRIPPED: u16 = 0x0001;
        let characteristics = u16_at(b, file + 18)?;
        if characteristics & IMAGE_FILE_DLL == 0 {
            return Err("the file is not a DLL".to_string());
        }
        let opt = file + 20;
        if u16_at(b, opt)? != 0x20B {
            return Err("the DLL is not PE32+".to_string());
        }
        let entry = u32_at(b, opt + 16)?;
        let image_base = u64_at(b, opt + 24)?;
        let section_alignment = u32_at(b, opt + 32)?;
        let size_of_image = u32_at(b, opt + 56)?;
        let size_of_headers = u32_at(b, opt + 60)?;
        let n_dirs = (u32_at(b, opt + 108)? as usize).min(16);
        if section_alignment < PAGE_SIZE {
            return Err(format!("the DLL's sections are aligned to {section_alignment} bytes (less than a page)"));
        }
        let mut dirs = Vec::with_capacity(16);
        for i in 0..16 {
            dirs.push(if i < n_dirs { (u32_at(b, opt + 112 + i * 8)?, u32_at(b, opt + 116 + i * 8)?) } else { (0, 0) });
        }
        let mut sections = Vec::with_capacity(n_sections);
        let table = opt + opt_size;
        for i in 0..n_sections {
            let s = table + i * 40;
            let name = b.get(s..s + 8).ok_or_else(truncated)?;
            let name = String::from_utf8_lossy(name).trim_end_matches('\0').to_string();
            sections.push(Section {
                name,
                virtual_size: u32_at(b, s + 8)?,
                virtual_address: u32_at(b, s + 12)?,
                raw_size: u32_at(b, s + 16)?,
                raw_offset: u32_at(b, s + 20)?,
                characteristics: u32_at(b, s + 36)?,
            });
        }
        let fixed = characteristics & IMAGE_FILE_RELOCS_STRIPPED != 0;
        let pe = Pe { image_base, fixed, size_of_image, size_of_headers, entry, dirs, sections };
        // 読み込めない形は先に断る（黙って OS のローダーへ回さない）
        if pe.dirs[DIR_TLS].1 != 0 {
            return Err("the DLL uses thread-local storage (a TLS directory), which cannot be loaded from memory".to_string());
        }
        if pe.dirs[DIR_DELAY_IMPORT].1 != 0 {
            return Err("the DLL has delay-loaded imports, which cannot be loaded from memory".to_string());
        }
        if size_of_headers > size_of_image || b.len() < size_of_headers as usize {
            return Err(truncated());
        }
        for s in &pe.sections {
            let end = s.virtual_address as u64 + s.virtual_size.max(s.raw_size) as u64;
            let raw_end = s.raw_offset as u64 + s.raw_size as u64;
            if end > size_of_image as u64 || raw_end > b.len() as u64 {
                return Err(format!("the DLL's section '{}' is out of range", s.name));
            }
        }
        if entry != 0 && entry >= size_of_image {
            return Err("the DLL's entry point is out of range".to_string());
        }
        for &(rva, size) in &pe.dirs {
            if size != 0 && rva as u64 + size as u64 > size_of_image as u64 {
                return Err("a directory of the DLL is out of range".to_string());
            }
        }
        Ok(pe)
    }
}

/// 読み込んだメモリ（`base` から `size_of_image` バイト）の、`rva` から `len` バイトを読む。
///
/// # Safety
/// `base` は [`map`] が写したメモリ。範囲は呼ぶ側が `size_of_image` の中であることを確かめる。
unsafe fn image<'a>(base: usize, rva: u32, len: usize) -> &'a [u8] {
    std::slice::from_raw_parts((base + rva as usize) as *const u8, len)
}

/// `rva` が範囲の中か（`len` バイトを読める）。
fn in_image(pe: &Pe, rva: u32, len: usize) -> Result<(), String> {
    if rva as u64 + len as u64 > pe.size_of_image as u64 {
        Err("the DLL points outside itself".to_string())
    } else {
        Ok(())
    }
}

/// 読み込んだメモリの `rva` から、0 で終わる文字列。
unsafe fn c_str_at(pe: &Pe, base: usize, rva: u32) -> Result<String, String> {
    in_image(pe, rva, 1)?;
    let max = (pe.size_of_image - rva) as usize;
    let s = image(base, rva, max);
    let end = s.iter().position(|&c| c == 0).ok_or("a name in the DLL does not end")?;
    Ok(String::from_utf8_lossy(&s[..end]).into_owned())
}

/// ヘッダと各節を写す（節の残りは 0 のまま: `VirtualAlloc` が 0 で埋める）。
unsafe fn map(pe: &Pe, bytes: &[u8], base: usize) -> Result<(), String> {
    let dst = base as *mut u8;
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, pe.size_of_headers as usize);
    for s in &pe.sections {
        let n = s.raw_size.min(if s.virtual_size == 0 { s.raw_size } else { s.virtual_size }) as usize;
        if n > 0 {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().add(s.raw_offset as usize), dst.add(s.virtual_address as usize), n);
        }
    }
    Ok(())
}

/// 再配置: 取ったアドレスと `ImageBase` の差を、印のある 64 ビットの値に足す。
unsafe fn relocate(pe: &Pe, base: usize) -> Result<(), String> {
    let delta = (base as u64).wrapping_sub(pe.image_base);
    if delta == 0 {
        return Ok(());
    }
    if pe.fixed {
        return Err("the DLL cannot be moved (its relocations were removed)".to_string());
    }
    // 表が空なのは、番地を持つデータが 1 つも無い小さい DLL（C ランタイムの入口が無いときにできる・8-6）。どこに置いても動く
    let (rva, size) = pe.dirs[DIR_BASERELOC];
    let table = image(base, rva, size as usize);
    let mut at = 0usize;
    while at + 8 <= table.len() {
        let page = u32_at(table, at)?;
        let block = u32_at(table, at + 4)? as usize;
        if block < 8 || at + block > table.len() {
            return Err("the DLL's relocations are broken".to_string());
        }
        for k in (at + 8..at + block).step_by(2) {
            let e = u16_at(table, k)?;
            let (kind, off) = (e >> 12, (e & 0xFFF) as u32);
            match kind {
                0 => {} // IMAGE_REL_BASED_ABSOLUTE: 詰め物
                10 => {
                    // IMAGE_REL_BASED_DIR64
                    in_image(pe, page + off, 8)?;
                    let p = (base + (page + off) as usize) as *mut u64;
                    p.write_unaligned(p.read_unaligned().wrapping_add(delta));
                }
                k => return Err(format!("the DLL has a relocation of kind {k}, which cannot be loaded from memory")),
            }
        }
        at += block;
    }
    Ok(())
}

/// import を埋める。
unsafe fn resolve_imports(pe: &Pe, base: usize) -> Result<(), String> {
    let (rva, size) = pe.dirs[DIR_IMPORT];
    if size == 0 {
        return Ok(());
    }
    let mut desc = rva;
    loop {
        in_image(pe, desc, 20)?;
        let d = image(base, desc, 20);
        let (original, name, first) = (u32_at(d, 0)?, u32_at(d, 12)?, u32_at(d, 16)?);
        if original == 0 && name == 0 && first == 0 {
            return Ok(());
        }
        let dll = c_str_at(pe, base, name)?;
        let cname = std::ffi::CString::new(dll.clone()).map_err(|_| "a DLL name in the imports has a NUL".to_string())?;
        let module = LoadLibraryA(cname.as_ptr());
        if module.is_null() {
            return Err(format!("cannot load '{dll}', which the DLL imports: {}", std::io::Error::last_os_error()));
        }
        let lookup = if original != 0 { original } else { first };
        let mut i = 0u32;
        loop {
            in_image(pe, lookup + i * 8, 8)?;
            in_image(pe, first + i * 8, 8)?;
            let thunk = u64_at(image(base, lookup + i * 8, 8), 0)?;
            if thunk == 0 {
                break;
            }
            let (proc, what) = if thunk & (1 << 63) != 0 {
                let ordinal = (thunk & 0xFFFF) as usize;
                (GetProcAddress(module, ordinal as *const i8), format!("#{ordinal}"))
            } else {
                let f = c_str_at(pe, base, (thunk as u32) + 2)?;
                let cf = std::ffi::CString::new(f.clone()).map_err(|_| "an imported name has a NUL".to_string())?;
                (GetProcAddress(module, cf.as_ptr()), f)
            };
            if proc.is_null() {
                return Err(format!("'{dll}' has no '{what}', which the DLL imports"));
            }
            ((base + (first + i * 8) as usize) as *mut usize).write_unaligned(proc as usize);
            i += 1;
        }
        desc += 20;
    }
}

/// 節ごとの保護。ヘッダは読むだけにする。
unsafe fn protect(pe: &Pe, base: usize) -> Result<(), String> {
    let mut old = 0u32;
    let set = |rva: u32, len: u32, prot: u32, old: &mut u32| -> Result<(), String> {
        if len == 0 {
            return Ok(());
        }
        if VirtualProtect((base + rva as usize) as *mut c_void, len as usize, prot, old) == 0 {
            return Err(format!("cannot protect the DLL's memory: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    };
    set(0, pe.size_of_headers, PAGE_READONLY, &mut old)?;
    for s in &pe.sections {
        const EXECUTE: u32 = 0x2000_0000;
        const READ: u32 = 0x4000_0000;
        const WRITE: u32 = 0x8000_0000;
        let c = s.characteristics;
        let prot = match (c & EXECUTE != 0, c & READ != 0, c & WRITE != 0) {
            (true, _, true) => PAGE_EXECUTE_READWRITE,
            (true, true, false) => PAGE_EXECUTE_READ,
            (true, false, false) => PAGE_EXECUTE,
            (false, _, true) => PAGE_READWRITE,
            (false, true, false) => PAGE_READONLY,
            (false, false, false) => PAGE_NOACCESS,
        };
        let len = if s.virtual_size == 0 { s.raw_size } else { s.virtual_size };
        set(s.virtual_address, len, prot, &mut old)?;
    }
    Ok(())
}

/// 例外の表（巻き戻しの情報）を登録する。OS が知らないモジュールの関数は、登録しないとスタックをたどれない。
unsafe fn register_unwind(pe: &Pe, base: usize) -> Result<(), String> {
    let (rva, size) = pe.dirs[DIR_EXCEPTION];
    let count = size / RUNTIME_FUNCTION_SIZE;
    if count == 0 {
        return Ok(());
    }
    if RtlAddFunctionTable((base + rva as usize) as *const c_void, count, base as u64) == 0 {
        return Err("cannot register the DLL's unwind table".to_string());
    }
    Ok(())
}

/// 公開した名前の表。名前の無い（番号だけの）関数と、ほかの DLL へ回すもの（forwarder）は載せない。
unsafe fn exports(pe: &Pe, base: usize) -> Result<HashMap<String, usize>, String> {
    let mut out = HashMap::new();
    let (rva, size) = pe.dirs[DIR_EXPORT];
    if size == 0 {
        return Ok(out);
    }
    in_image(pe, rva, 40)?;
    let d = image(base, rva, 40);
    let (n_functions, n_names) = (u32_at(d, 20)?, u32_at(d, 24)?);
    let (functions, names, ordinals) = (u32_at(d, 28)?, u32_at(d, 32)?, u32_at(d, 36)?);
    in_image(pe, functions, n_functions as usize * 4)?;
    in_image(pe, names, n_names as usize * 4)?;
    in_image(pe, ordinals, n_names as usize * 2)?;
    for i in 0..n_names {
        let name = c_str_at(pe, base, u32_at(image(base, names + i * 4, 4), 0)?)?;
        let ordinal = u16_at(image(base, ordinals + i * 2, 2), 0)? as u32;
        if ordinal >= n_functions {
            return Err(format!("the DLL's export '{name}' is broken"));
        }
        let f = u32_at(image(base, functions + ordinal * 4, 4), 0)?;
        // ほかの DLL へ回すもの（アドレスが表の中を指す）は生成コードに無い: 断る
        if f >= rva && f < rva + size {
            return Err(format!("the DLL forwards '{name}' to another DLL, which cannot be loaded from memory"));
        }
        out.insert(name, base + f as usize);
    }
    Ok(out)
}

// ── Windows の関数 ───────────────────────────────────────────────────────────

#[link(name = "kernel32")]
extern "system" {
    fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32;
    fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn LoadLibraryA(name: *const i8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
    fn FlushInstructionCache(process: *mut c_void, addr: *const c_void, size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn RtlAddFunctionTable(table: *const c_void, count: u32, base: u64) -> u8;
}

#[cfg(test)]
mod tests;
