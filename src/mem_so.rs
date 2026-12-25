// mem_so.rs — `.arc` に埋め込んだ共有ライブラリを、名前の付いたファイルを残さずに読み込む（Windows 以外・full_compile_plan.md 7-4・D-8）。
//
// Windows は自前のローダー（`mem_dll.rs`）。ほかの OS は、どこからも名前で見えないファイルを作り、OS のローダー（`dlopen`）に読ませる:
//
// - Linux: `memfd_create` で作ったメモリの上のファイルを `/proc/self/fd/<番号>` で開く。ディスクには書かない。
// - ほかの Unix（macOS）と、`memfd_create` か `/proc` が使えない Linux: 一時フォルダに書き、読み込んだらすぐに消す（読み込んだ中身は残る）。
//
// ⚠ 読み込んだものは解放しない（`NativeLibWrapper::from_unnamed`）。同じファイルをもう一度は開けないので、参照の数を増やす方法が無い。

use libloading::Library;
use std::path::PathBuf;

/// 共有ライブラリの中身 `bytes` を読み込む。`name` はデバッガなどに見える名前の頭。
///
/// # Safety
/// `bytes` は信頼できるライブラリ（今の exe か版の合う arrow が作った生成コード）であること。初期化の関数を実行する。
pub unsafe fn load(name: &str, bytes: &[u8]) -> Result<Library, String> {
    #[cfg(target_os = "linux")]
    if let Some(file) = memory_file(name, bytes) {
        use std::os::fd::AsRawFd;
        // `/proc` が無いなどで開けなければ、下の方法へ
        if let Ok(lib) = Library::new(format!("/proc/self/fd/{}", file.as_raw_fd())) {
            // ⚠ 番号を閉じない: 閉じると次のモジュールが同じ番号になり、`dlopen` は同じ名前のもの（前のモジュール）を返す
            std::mem::forget(file);
            return Ok(lib);
        }
    }
    let path = private_file(name, bytes).map_err(|e| format!("cannot write a temporary file: {e}"))?;
    let lib = Library::new(&path).map_err(|e| e.to_string());
    // ⚠ 片付けの失敗は無視してよい（ファイルが残るだけ）
    let _ = std::fs::remove_file(&path);
    lib
}

/// メモリの上のファイルに `bytes` を書いたもの。作れなければ `None`（古いカーネル・制限された環境）。
#[cfg(target_os = "linux")]
fn memory_file(name: &str, bytes: &[u8]) -> Option<std::fs::File> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    /// 実行できる形で写像する（カーネル 6.3 から。`vm.memfd_noexec` が 1 の環境では、付けないと読み込めない）
    const MFD_EXEC: libc::c_uint = 0x10;
    let name = std::ffi::CString::new(name).ok()?;
    // SAFETY: `name` は 0 で終わる文字列
    let mut fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | MFD_EXEC) };
    if fd < 0 {
        // `MFD_EXEC` を知らないカーネル
        // SAFETY: 同上
        fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    }
    if fd < 0 {
        return None;
    }
    // SAFETY: 上で作った番号で、ほかに持ち主はいない
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(bytes).ok()?;
    Some(file)
}

/// 一時フォルダに、このプロセスだけが使う名前で `bytes` を書く（ほかの利用者は読み書きできない）。
fn private_file(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    let file = format!("{name}_{}_{}.{}", std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed), std::env::consts::DLL_EXTENSION);
    let path = std::env::temp_dir().join(file);
    // ⚠ `create_new`: 前からある名前（ほかの利用者が先に置いたもの）には書かない
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&path)?;
    match f.write_all(bytes) {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::load;

    /// 続けて読み込んだ 2 つのライブラリを取り違えない（同じ中身でも、別のものになる）。
    #[test]
    fn every_load_is_a_separate_library() {
        let dir = std::env::temp_dir().join(format!("ar_mem_so_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let build = |n: i32| {
            let (c, so) = (dir.join(format!("m{n}.c")), dir.join(format!("m{n}.so")));
            std::fs::write(&c, format!("static int v = {n}; int next(void) {{ return v++; }}")).unwrap();
            let done = std::process::Command::new("cc").args(["-shared", "-fPIC", "-o"]).arg(&so).arg(&c).status();
            done.is_ok_and(|s| s.success()).then(|| std::fs::read(&so).unwrap())
        };
        let (Some(a), Some(b)) = (build(10), build(20)) else {
            println!("SKIPPED: no C compiler (cc)");
            return;
        };
        let _ = std::fs::remove_dir_all(&dir);
        // SAFETY: 上で作ったライブラリ
        let next = |bytes: &[u8]| unsafe {
            let lib = std::mem::ManuallyDrop::new(load("m", bytes).unwrap());
            *lib.get::<unsafe extern "C" fn() -> i32>(b"next\0").unwrap()
        };
        let (f, g, h) = (next(&a), next(&b), next(&a));
        assert_eq!(unsafe { (f(), f(), g(), h()) }, (10, 11, 20, 10));
    }
}
