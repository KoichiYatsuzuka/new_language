//! 再帰が深すぎてスタックが尽きたことを、終わる前に stderr に出す（full_compile_plan.md 6-7・7-5）。
//!
//! Rust の `main` から始まる exe では標準ライブラリがこれをする。次の 2 つでは付かないので、ここで同じことをする（付けないと、何も出さずに
//! 終了コードだけで落ちる）:
//!
//! - 機械語を直接リンクした exe（`--standalone-exe`・`linked::run`）: `main` は生成したもので、標準ライブラリの準備を通らない。
//! - Linux / macOS の付属の共有ライブラリ（`--standalone`）: 起動用 exe の標準ライブラリとは別の写しがスレッドを作るので、そのスレッドには
//!   「シグナルを受けるための別のスタック」が無い（Windows の例外の処理はプロセスに 1 つなので、起動用 exe のものが効く）。

#[cfg(windows)]
pub(crate) use windows::report;

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    const EXCEPTION_STACK_OVERFLOW: u32 = 0xC000_00FD;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    /// 標準ライブラリの表示と同じ文
    const MESSAGE: &[u8] = b"\nthread 'arrow-main' has overflowed its stack\n";

    /// Windows の `EXCEPTION_RECORD` の先頭
    #[repr(C)]
    struct Record {
        code: u32,
    }

    /// Windows の `EXCEPTION_POINTERS`
    #[repr(C)]
    struct Pointers {
        record: *const Record,
        context: *const c_void,
    }

    extern "system" {
        fn AddVectoredExceptionHandler(first: u32, handler: extern "system" fn(*const Pointers) -> i32) -> *mut c_void;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn WriteFile(file: *mut c_void, bytes: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
    }

    /// プロセスの全部のスレッドに効く。
    pub(crate) fn report() {
        // SAFETY: 処理の関数はプロセスの終わりまで在る
        unsafe { AddVectoredExceptionHandler(0, on_exception) };
    }

    /// ⚠ 残りのスタックはわずか（標準ライブラリがスレッドを作るときに取り分けた分）なので、書式も確保もせず OS に直接書く。
    extern "system" fn on_exception(info: *const Pointers) -> i32 {
        // SAFETY: OS が渡す有効なポインタ
        if unsafe { (*(*info).record).code } == EXCEPTION_STACK_OVERFLOW {
            let mut written = 0;
            // SAFETY: 定数を stderr へ書くだけ。書けなくても、ほかにできることは無い
            unsafe { WriteFile(GetStdHandle(STD_ERROR_HANDLE), MESSAGE.as_ptr(), MESSAGE.len() as u32, &mut written, std::ptr::null_mut()) };
        }
        EXCEPTION_CONTINUE_SEARCH
    }
}

#[cfg(unix)]
pub(crate) use unix::report_on_this_thread;

#[cfg(unix)]
mod unix {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 標準ライブラリの表示と同じ文
    const MESSAGE: &[u8] =
        b"\nthread 'arrow-main' has overflowed its stack\nfatal runtime error: stack overflow, aborting\n";
    /// シグナルを受けるためのスタックの大きさ。カーネルが積むレジスタは、幅の広い SIMD のある CPU で 10 KB を超える
    const SIGNAL_STACK: usize = 64 * 1024;

    /// 見張るスレッドのスタックの終わりの、触れないページ（始め, 終わり）
    static GUARD: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

    /// 呼んだスレッド（`arrow-main`・プロセスに 1 つ）のスタックが尽きたら知らせる。標準ライブラリが既にそうしているスレッドなら何もしない。
    pub(crate) fn report_on_this_thread() {
        // SAFETY: 下の構造体は全部 0 で初期化できる C の構造体。渡すポインタはどれも有効
        unsafe {
            let mut now: libc::stack_t = std::mem::zeroed();
            if libc::sigaltstack(std::ptr::null(), &mut now) != 0 || now.ss_flags & libc::SS_DISABLE == 0 {
                return;
            }
            let Some((from, to)) = guard_pages() else { return };
            // ⚠ 返さない（このスレッドはプロセスの終わりまで走る）
            let stack = libc::mmap(
                std::ptr::null_mut(),
                SIGNAL_STACK,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            if stack == libc::MAP_FAILED {
                return;
            }
            let mut new: libc::stack_t = std::mem::zeroed();
            new.ss_sp = stack;
            new.ss_size = SIGNAL_STACK;
            if libc::sigaltstack(&new, std::ptr::null_mut()) != 0 {
                return;
            }
            GUARD[0].store(from, Ordering::Relaxed);
            GUARD[1].store(to, Ordering::Relaxed);
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            for signal in [libc::SIGSEGV, libc::SIGBUS] {
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    }

    /// ⚠ シグナルの処理の中なので、書式も確保もせず OS に直接書く。
    extern "C" fn on_signal(signal: libc::c_int, info: *mut libc::siginfo_t, _context: *mut libc::c_void) {
        // SAFETY: OS が渡す有効なポインタ。`write` / `abort` / `signal` はシグナルの処理の中で呼んでよい
        unsafe {
            let at = (*info).si_addr() as usize;
            if (GUARD[0].load(Ordering::Relaxed)..GUARD[1].load(Ordering::Relaxed)).contains(&at) {
                libc::write(libc::STDERR_FILENO, MESSAGE.as_ptr().cast(), MESSAGE.len());
                libc::abort();
            }
            // ほかの不正なアクセス: 既定の動作に戻して戻る（同じ命令がもう一度落ち、既定の終わり方をする）
            libc::signal(signal, libc::SIG_DFL);
        }
    }

    /// 今のスレッドのスタックの終わりの、触れないページ。分からなければ `None`。
    /// ⚠ glibc はページをスタックの中に数える版と外に数える版があるので、端の両側を見る（標準ライブラリと同じ）。
    #[cfg(target_os = "linux")]
    unsafe fn guard_pages() -> Option<(usize, usize)> {
        let mut attr: libc::pthread_attr_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::pthread_getattr_np(libc::pthread_self(), &mut attr) } != 0 {
            return None;
        }
        let (mut low, mut size, mut guard) = (std::ptr::null_mut(), 0, 0);
        let ok = unsafe {
            libc::pthread_attr_getstack(&attr, &mut low, &mut size) == 0 && libc::pthread_attr_getguardsize(&attr, &mut guard) == 0
        };
        unsafe { libc::pthread_attr_destroy(&mut attr) };
        ok.then(|| (low as usize - guard, low as usize + guard))
    }

    #[cfg(target_os = "macos")]
    unsafe fn guard_pages() -> Option<(usize, usize)> {
        let this = unsafe { libc::pthread_self() };
        let low = unsafe { libc::pthread_get_stackaddr_np(this) as usize - libc::pthread_get_stacksize_np(this) };
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        Some((low - page, low + page))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    unsafe fn guard_pages() -> Option<(usize, usize)> {
        None
    }
}
