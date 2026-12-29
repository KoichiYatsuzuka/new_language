//! import_fs.rs — import の処理が**外界に触る所**の唯一の窓口
//! （ファイル・ディレクトリ・環境変数・カレントディレクトリ・Python の場所）。
//!
//! # なぜ要るか（`implementation_plans/editor_import_resolution_plan.md` 2-1）
//!
//! VS Code 拡張（`crates/arrow-frontend` の wasm）でも CLI と**同じ import の処理**
//! （`parser/imports/`・[`crate::module_path`]・`ar_config`・.NET のメタデータ…）を使うため。
//! wasm はファイルも環境変数も持たないので、拡張ではここだけをホスト（拡張の TypeScript 側・
//! `vscode-extension/src/wasm_host.ts`）に頼む実装に差し替える（3-1）。import の探索・読み込みの
//! **規則**は呼び出し側に 1 つだけあり、ここは「読む」「在るか見る」だけを受け持つ（判断をしない）。
//!
//! ⚠⚠ import の処理は `std::fs` / `std::env` を**直接呼ばない**こと。ここを通さない呼び出しは
//!    拡張では動かない（CLI だけで動いて拡張では型が付かない、という食い違いに戻る）。
//!
//! # wasm 版のパスの形
//!
//! wasm の `std::path` は Unix の規則なので、Windows のパスは `/D:/a/b.ar` の形で受け渡す
//! （ホストが境界で変換する・`wasm_host.ts` の `toWasmPath`）。ここで受け取るパスも返すパスも
//! この形で、Rust 側は区別しなくてよい。
//!
//! ⚠ Windows のドライブ（`/D:`）の上には wasm だけに `/` がある。親をたどって探す所は、探す場所の
//!   一覧が利用者に見える（エラーの文面）なら [`ancestors`] を使う（CLI と同じく `D:\` で止まる）。
//!   それ以外の親のループが `/` を覗いても、ホストはドライブの無いパスを「無い」と答える。
//!
//! ⚠⚠ **テキストから読んだパス**（`ar_config.json` の `crates_path` / `search_paths` など）は
//!    [`path_from_text`] で `PathBuf` にすること。`PathBuf::from` だと wasm では `C:/a` が**相対パス**に
//!    なり、設定ファイルの場所に連結されて黙って見つからなくなる（3-2 で `import[rs]` が実際に外れた）。

#[cfg(not(target_arch = "wasm32"))]
pub use native::*;
#[cfg(target_arch = "wasm32")]
pub use host::*;

/// `arrow` のフォルダ `dir` から見た、付属の標準ライブラリ `std_lib/` のあるディレクトリ（metafn_env_plan.md D-10・D-11）。無ければ `None`。
///
/// `dir` そのもの（リリースが `arrow` の隣に置く）。Cargo が作った `arrow`（`target/release/` など）の隣には無いので、上のディレクトリのうち
/// `Cargo.toml` のあるもの（このリポジトリ）の `std_lib/` を、写さずに読む。
fn std_lib_near(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let has_lib = |d: &std::path::Path| is_dir(&d.join(crate::module_path::STD_LIB));
    if has_lib(dir) {
        return Some(dir.to_path_buf());
    }
    ancestors(dir).into_iter().skip(1).find(|d| is_file(&d.join("Cargo.toml")) && has_lib(d))
}

/// CLI（と、ネイティブでビルドした `arrow-frontend` のテスト）: `std::fs` / `std::env` をそのまま使う。
/// [`mount`] したディレクトリの下だけは、メモリの中のファイルの表で答える（1 つの exe にまとめたプログラム・full_compile_plan.md 4-1）。
#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    /// メモリの中のファイルの表（[`mount`]）。鍵は [`key`] の形。
    struct Mount {
        /// 表を置いたディレクトリの鍵（`root_key` の下のパスは表だけで答え、ディスクを見ない）。
        root_key: String,
        files: HashMap<String, (PathBuf, Vec<u8>)>,
        /// ディレクトリ（`root` 自身と、ファイルの祖先で `root` の下のもの）→ 中の項目のパス。
        dirs: HashMap<String, (PathBuf, Vec<PathBuf>)>,
    }

    static MOUNT: OnceLock<Mount> = OnceLock::new();

    /// ディレクトリ `root` の下に、メモリの中のファイル `files`（`root` からの相対のパス・`/` 区切り）を置く。以後 `root` の下のパスは
    /// この表だけで答える（同じ場所にディスクのファイルがあっても見ない）。1 つの exe にまとめたプログラム（full_compile_plan.md 4-1）が、
    /// 目標 1 のフォルダの `modules/` と同じ場所（exe のフォルダの `modules`）に置く。import の探索・モジュールの名前・エラーに出す
    /// ファイル名は、ディスクから読む目標 1 と同じになる。
    /// `/` で終わる名前は空のディレクトリ（中身は空・`crate::bundle`）。
    /// ⚠ 1 つのプロセスで 1 回だけ（2 回目はエラー）。`..` を含む・空の名前はエラー。
    pub fn mount(root: &Path, files: Vec<(String, Vec<u8>)>) -> Result<(), String> {
        let root = crate::module_path::absolute(root);
        let root_key = key(&root);
        let mut table = Mount { root_key: root_key.clone(), files: HashMap::new(), dirs: HashMap::new() };
        table.dirs.insert(root_key, (root.clone(), Vec::new()));
        for (rel, bytes) in files {
            let (name, is_dir) = match rel.strip_suffix('/') {
                Some(d) => (d, true),
                None => (rel.as_str(), false),
            };
            let parts: Vec<&str> = name.split('/').collect();
            if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") || (is_dir && !bytes.is_empty()) {
                return Err(format!("a bundled file has a bad name: '{rel}'"));
            }
            let mut dir = root.clone();
            for (i, part) in parts.iter().enumerate() {
                let path = dir.join(part);
                let k = key(&path);
                let last = i + 1 == parts.len() && !is_dir;
                let parent = table.dirs.get_mut(&key(&dir)).expect("the parent is registered first");
                if !parent.1.contains(&path) {
                    parent.1.push(path.clone());
                }
                if last {
                    if table.dirs.contains_key(&k) || table.files.insert(k, (path.clone(), bytes.clone())).is_some() {
                        return Err(format!("a bundled file is given twice: '{rel}'"));
                    }
                } else {
                    if table.files.contains_key(&k) {
                        return Err(format!("a bundled file is also a folder: '{rel}'"));
                    }
                    table.dirs.entry(k).or_insert_with(|| (path.clone(), Vec::new()));
                }
                dir = path;
            }
        }
        MOUNT.set(table).map_err(|_| "the bundled files are already mounted".to_string())
    }

    /// [`mount`] した表の、`.py` のファイル（パスと中身）。Python がメモリから import するのに使う（`py_interop`）。表が無ければ `None`。
    pub fn mounted_python_files() -> Option<(PathBuf, Vec<(PathBuf, &'static [u8])>)> {
        let m = MOUNT.get()?;
        let root = m.dirs.get(&m.root_key).map(|(p, _)| p.clone())?;
        let files = m
            .files
            .values()
            .filter(|(p, _)| p.extension().is_some_and(|e| e == "py"))
            .map(|(p, b)| (p.clone(), b.as_slice()))
            .collect();
        Some((root, files))
    }

    /// 表で答えるパスの鍵（絶対パスにして `.` / `..` を解き、Windows は `\\?\` を外して小文字にする）。
    fn key(p: &Path) -> String {
        let s = crate::module_path::absolute(p).to_string_lossy().into_owned();
        if cfg!(windows) {
            let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
            s.replace('/', "\\").to_lowercase()
        } else {
            s
        }
    }

    /// `p` が表の下なら、表（と `p` の鍵）。
    fn mounted(p: &Path) -> Option<(&'static Mount, String)> {
        let m = MOUNT.get()?;
        let k = key(p);
        let sep = if cfg!(windows) { '\\' } else { '/' };
        let under = k == m.root_key || (k.starts_with(&m.root_key) && k[m.root_key.len()..].starts_with(sep));
        under.then_some((m, k))
    }

    fn not_found(p: &Path) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::NotFound, format!("'{}' is not in the bundled files", p.display()))
    }

    /// `p` が在るか（ファイルでもディレクトリでも）。
    pub fn exists(p: &Path) -> bool {
        match mounted(p) {
            Some((m, k)) => m.files.contains_key(&k) || m.dirs.contains_key(&k),
            None => p.exists(),
        }
    }

    /// `p` がディレクトリか。
    pub fn is_dir(p: &Path) -> bool {
        match mounted(p) {
            Some((m, k)) => m.dirs.contains_key(&k),
            None => p.is_dir(),
        }
    }

    /// `p` がファイルか。
    pub fn is_file(p: &Path) -> bool {
        match mounted(p) {
            Some((m, k)) => m.files.contains_key(&k),
            None => p.is_file(),
        }
    }

    /// `p` を絶対パスにし、シンボリックリンクなどを解いた形（同じファイルを 1 回だけ読むための鍵）。
    /// 取れなければ `None`（呼び出し側は元のパスを使う）。表の下は、表に置いたときのパス（`\\?\` は付かない）。
    pub fn canonicalize(p: &Path) -> Option<PathBuf> {
        match mounted(p) {
            Some((m, k)) => m.files.get(&k).map(|(p, _)| p).or_else(|| m.dirs.get(&k).map(|(p, _)| p)).cloned(),
            None => std::fs::canonicalize(p).ok(),
        }
    }

    /// ディレクトリ `p` の中の項目のパス（順不同）。
    pub fn read_dir(p: &Path) -> std::io::Result<Vec<PathBuf>> {
        match mounted(p) {
            Some((m, k)) => m.dirs.get(&k).map(|(_, items)| items.clone()).ok_or_else(|| not_found(p)),
            None => Ok(std::fs::read_dir(p)?.flatten().map(|e| e.path()).collect()),
        }
    }

    /// `p` の中身（バイト列）。
    pub fn read(p: &Path) -> std::io::Result<Vec<u8>> {
        match mounted(p) {
            Some((m, k)) => m.files.get(&k).map(|(_, b)| b.clone()).ok_or_else(|| not_found(p)),
            None => std::fs::read(p),
        }
    }

    /// `p` の中身（UTF-8 のテキスト）。
    pub fn read_to_string(p: &Path) -> std::io::Result<String> {
        if mounted(p).is_none() {
            return std::fs::read_to_string(p);
        }
        String::from_utf8(read(p)?)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"))
    }

    /// テキストに書かれたパス（設定ファイルの値など）を `PathBuf` にする（冒頭 doc）。
    pub fn path_from_text(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// `p` とその祖先（近い順・`Path::ancestors` と同じ）。
    pub fn ancestors(p: &Path) -> Vec<PathBuf> {
        p.ancestors().map(Path::to_path_buf).collect()
    }

    /// 環境変数 `name` を**1 つのパス**として読む。無ければ `None`。
    pub fn env_path(name: &str) -> Option<PathBuf> {
        std::env::var(name).ok().map(PathBuf::from)
    }

    /// 環境変数 `name` を**パスの配列**（`PATH` と同じ区切り）として読む。無ければ空。
    pub fn env_paths(name: &str) -> Vec<PathBuf> {
        match std::env::var(name) {
            Ok(v) => std::env::split_paths(&v).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 付属の標準ライブラリ `std_lib/` を置いたディレクトリ（絶対パス）: 動いている `arrow` のフォルダから探す（`std_lib_near`）。無ければ `None`。
    /// ⚠ 単独で動くプログラムの実行時（VM の無い lib）は、いつも `None`: 使うモジュールはプログラムの中の `std_lib/` に入っている。
    pub fn std_lib_home() -> Option<PathBuf> {
        static HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
        let find = || {
            let exe = std::env::current_exe().ok().filter(|_| cfg!(any(feature = "vm", feature = "editor")))?;
            // PATH に置いたシンボリックリンクから走らせても、本体の隣を見る（Windows の `canonicalize` は `\\?\` を付けるので使わない）
            let exe = if cfg!(windows) { exe } else { std::fs::canonicalize(&exe).unwrap_or(exe) };
            super::std_lib_near(exe.parent()?)
        };
        HOME.get_or_init(find).clone()
    }

    /// カレントディレクトリ。取れなければ `None`。
    pub fn current_dir() -> Option<PathBuf> {
        std::env::current_dir().ok()
    }

    /// 動いている `arrow` のフォルダ（記号リンクは解く）。配布物の `ar_config.json` と JS の中継がある（`ar_config::arrow_config`）。
    /// ⚠ 作ったプログラム（feature `vm` の無い lib）では `None`: 走らせる機械の設定で結果が変わらないようにする。
    pub fn arrow_dir() -> Option<PathBuf> {
        static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
        if !cfg!(feature = "vm") {
            return None;
        }
        DIR.get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let real = std::fs::canonicalize(&exe).unwrap_or(exe);
            // `canonicalize` が付ける `\\?\` は、Node.js や clang に渡せない
            let real = match real.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
                Some(s) => PathBuf::from(s.strip_prefix(r"UNC\").map_or(s.to_string(), |share| format!(r"\\{share}"))),
                None => real,
            };
            real.parent().map(Path::to_path_buf)
        })
        .clone()
    }

    /// 動いている OS の名前（`windows` / `linux` / `macos`・ffi_value_exchange_plan.md 7-32 の `cpp_header::target`）。
    /// CLI は Arrow を作った OS。ほかの OS は `None`。
    pub fn host_os() -> Option<String> {
        if cfg!(windows) {
            Some("windows".to_string())
        } else if cfg!(target_os = "linux") {
            Some("linux".to_string())
        } else if cfg!(target_os = "macos") {
            Some("macos".to_string())
        } else {
            None
        }
    }

    /// Python の**標準ライブラリ・ユーザーの site-packages・site-packages の場所**（この順）。Python が見つからなければ空。
    ///
    /// Python プロセスを 1 回だけ起動して `sysconfig` / `site` に尋ねる（`OnceLock` で保持する）。
    /// ⚠ import の処理で外部プロセスを起動するのはここだけ。拡張ではホストが一度だけ調べて渡す
    ///   （`wasm_host.ts` の `queryPythonDirs`・**同じ問い合わせ**を保つこと。実行に使う版は wasm からホストへ渡す・open_bugs.md の #177）。
    /// ⚠ ユーザーの site-packages（`site.getusersitepackages()`・Windows では `AppData\Roaming\Python\..`）は、CPython の
    ///   `sys.path` と同じく、使えるとき（`site.ENABLE_USER_SITE` が真でディレクトリがある）だけ、site-packages の**前**に置く
    ///   （同じ名前なら CPython はこちらを使う・pandas_import_plan.md の 1-5）。以前は探さず、pandas が要る `dateutil` /
    ///   `six` の型が見つからなかった（`import[py] dateutil.parser` が `cannot find its types`）。
    /// ⚠ site-packages は 1 つとは限らない（`site.getsitepackages()`・full_compile_plan.md 7-2）: Debian / Ubuntu の `apt` は
    ///   `/usr/lib/python3/dist-packages`、Fedora の拡張モジュールは `/usr/lib64/python3.X/site-packages` に入り、`purelib` とは別。
    /// ⚠ 先頭は標準ライブラリ。
    pub fn python_lib_dirs() -> &'static [PathBuf] {
        found_python().map_or(&[], |(_, dirs)| dirs.as_slice())
    }

    /// [`python_lib_dirs`] を答えた Python の実行ファイル（`py` / `python` / `python3` か、登録された Python の `python.exe`）。
    /// `--standalone` がプログラムの Python のモジュールの import をたどるのに使う（full_compile_plan.md 3-5）。
    pub fn python_command() -> Option<&'static std::ffi::OsStr> {
        found_python().map(|(exe, _)| exe.as_os_str())
    }

    /// Python が見つからないとき（[`python_lib_dirs`] が空）の、何が足りないかの説明。見つかれば `None`。
    pub fn python_not_found() -> Option<String> {
        if found_python().is_some() {
            return None;
        }
        let ver = python_version().map_or(String::new(), |v| format!(" {v}"));
        let registry = match python_version() {
            Some(v) if cfg!(windows) => format!(" and no Python{ver} is registered (Software\\Python\\PythonCore\\{v})"),
            _ => String::new(),
        };
        Some(format!(
            "Python{ver} was not found (no `py` / `python` / `python3` on PATH{registry}); install Python{ver} (64-bit) from python.org"
        ))
    }

    /// このビルドの pyo3 が使う Python の版（`3.12`）。`build.rs` が決める（初めて使うときに Python を読む OS で、feature `native` のときだけ。
    /// ほか・`arrow-frontend` は `None`）。
    pub fn python_version() -> Option<&'static str> {
        option_env!("ARROW_PY_VERSION")
    }

    /// [`python_version`] の Python を登録した場所（PEP 514: `HKEY_CURRENT_USER`、次に `HKEY_LOCAL_MACHINE` の
    /// `Software\Python\PythonCore\<版>\InstallPath` の既定の値）。python.org のインストーラーは PATH に足さなくても必ず書く。
    /// 版が分からない・Windows でない・登録が無いなら `None`。
    /// ⚠ 環境変数 `AR_PY_NO_REGISTRY=1` は登録を見ない（試験用: Python の入っていない機械の代わり。`standalone_gate.ps1`・`dll.rs` のテスト）。
    pub fn registered_python_dir() -> Option<PathBuf> {
        if std::env::var_os("AR_PY_NO_REGISTRY").is_some_and(|v| v == "1") {
            return None;
        }
        let ver = python_version()?;
        registry::install_path(&format!("Software\\Python\\PythonCore\\{ver}\\InstallPath"))
    }

    /// Python を 1 回だけ探し、プロセスを 1 回起動して `sysconfig` / `site` に尋ねる（`OnceLock` で保持する）。
    /// 順は `py`・`python`・`python3`（PATH）、次に登録された Python（[`registered_python_dir`]・3-5）。
    /// ⚠ 実行に使う版（[`python_version`]）と同じ版のものを選び、どれも違うときだけ、はじめに答えたものを使う。以前は版を見なかったので、
    ///   新しい版も入れた機械で `py` がそちらを答え、実行に使う版の site-packages（numpy など）が見つからなかった（7-8）。
    fn found_python() -> Option<&'static (PathBuf, Vec<PathBuf>)> {
        use std::sync::OnceLock;
        static FOUND: OnceLock<Option<(PathBuf, Vec<PathBuf>)>> = OnceLock::new();
        FOUND
            .get_or_init(|| {
                let script = concat!(
                    "import os, site, sys, sysconfig; ",
                    "print('%d.%d' % sys.version_info[:2]); ",
                    "u = site.getusersitepackages(); ",
                    "user = [u] if site.ENABLE_USER_SITE and os.path.isdir(u) else []; ",
                    "site_dirs = [p for p in site.getsitepackages() if p.endswith('-packages') and os.path.isdir(p)]; ",
                    "paths = [sysconfig.get_path('stdlib')] + user + [sysconfig.get_path('purelib')] + site_dirs; ",
                    "print('\\n'.join(dict.fromkeys(p for p in paths if p)))"
                );
                #[cfg(windows)]
                let mut candidates: Vec<PathBuf> = ["py", "python", "python3"].map(PathBuf::from).to_vec();
                // 版が決まっていれば（`python_version`）、その版の名前を先に試す（`python3` が別の版のことがある）
                #[cfg(not(windows))]
                let mut candidates: Vec<PathBuf> =
                    python_version().map(|v| PathBuf::from(format!("python{v}"))).into_iter().chain(["python3", "python"].map(PathBuf::from)).collect();
                if let Some(dir) = registered_python_dir() {
                    candidates.push(dir.join(format!("python{}", std::env::consts::EXE_SUFFIX)));
                }
                let mut other = None;
                for exe in candidates {
                    let Ok(out) = std::process::Command::new(&exe).args(["-c", script]).output() else {
                        continue;
                    };
                    if !out.status.success() {
                        continue;
                    }
                    if let Ok(s) = String::from_utf8(out.stdout) {
                        let mut lines = s.lines().map(str::trim).filter(|l| !l.is_empty());
                        let version = lines.next();
                        let dirs: Vec<PathBuf> = lines.map(PathBuf::from).collect();
                        if dirs.is_empty() {
                            continue;
                        }
                        if python_version().is_none() || python_version() == version {
                            return Some((exe, dirs));
                        }
                        other.get_or_insert((exe, dirs));
                    }
                }
                other
            })
            .as_ref()
    }

    /// レジストリの文字列の値（Windows だけ）。
    #[cfg(windows)]
    mod registry {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use std::path::PathBuf;

        #[link(name = "advapi32")]
        extern "system" {
            fn RegGetValueW(
                hkey: isize,
                sub_key: *const u16,
                value: *const u16,
                flags: u32,
                kind: *mut u32,
                data: *mut u16,
                bytes: *mut u32,
            ) -> i32;
        }
        const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
        const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
        const RRF_RT_REG_SZ: u32 = 0x0000_0002;

        /// `HKEY_CURRENT_USER`、次に `HKEY_LOCAL_MACHINE` の `key` の既定の値（文字列）。空・無いなら `None`。
        pub(super) fn install_path(key: &str) -> Option<PathBuf> {
            let key: Vec<u16> = std::ffi::OsStr::new(key).encode_wide().chain([0]).collect();
            for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
                let mut buf = vec![0u16; 1024];
                let mut bytes = (buf.len() * 2) as u32;
                let r = unsafe {
                    RegGetValueW(root, key.as_ptr(), std::ptr::null(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr(), &mut bytes)
                };
                if r != 0 {
                    continue;
                }
                let len = (bytes as usize / 2).min(buf.len());
                let s = std::ffi::OsString::from_wide(&buf[..len]);
                let s = s.to_string_lossy();
                let s = s.trim_end_matches('\0').trim();
                if !s.is_empty() {
                    return Some(PathBuf::from(s));
                }
            }
            None
        }
    }

    #[cfg(not(windows))]
    mod registry {
        pub(super) fn install_path(_key: &str) -> Option<std::path::PathBuf> {
            None
        }
    }
}

/// 拡張（wasm）: ホストの関数（`vscode-extension/src/wasm_host.ts` の `hostImports`）に頼む。
///
/// 値を返す関数は、ホストが結果を保留に置いて長さ（無ければ負）を返し、こちらが領域を確保してから
/// `host_take` で写させる（[`take`]）。
#[cfg(target_arch = "wasm32")]
mod host {
    use std::path::{Path, PathBuf};

    #[link(wasm_import_module = "arrow_host")]
    extern "C" {
        fn host_stat(ptr: *const u8, len: usize) -> i32;
        fn host_read(ptr: *const u8, len: usize) -> i32;
        fn host_read_dir(ptr: *const u8, len: usize) -> i32;
        fn host_realpath(ptr: *const u8, len: usize) -> i32;
        fn host_path(ptr: *const u8, len: usize) -> i32;
        fn host_env_path(ptr: *const u8, len: usize, list: i32) -> i32;
        fn host_cwd() -> i32;
        fn host_arrow_dir() -> i32;
        fn host_python_lib_dirs(version: *const u8, len: usize) -> i32;
        fn host_platform() -> i32;
        fn host_take(dst: *mut u8);
    }

    /// ホストの失敗の戻り値（`wasm_host.ts` の `NOT_FOUND` / `OTHER_ERROR`）。
    const NOT_FOUND: i32 = -1;

    /// ホストが保留に置いた `len` バイトを受け取る。`len` が負なら `Err(len)`。
    fn take(len: i32) -> Result<Vec<u8>, i32> {
        if len < 0 {
            return Err(len);
        }
        // ⚠ 確保でメモリが伸びてもよい（ホストは `host_take` の中でメモリを取り直す）。
        let mut buf = vec![0u8; len as usize];
        unsafe { host_take(buf.as_mut_ptr()) };
        Ok(buf)
    }

    fn io_error(code: i32, what: &str, p: &Path) -> std::io::Error {
        let kind = if code == NOT_FOUND {
            std::io::ErrorKind::NotFound
        } else {
            std::io::ErrorKind::Other
        };
        std::io::Error::new(kind, format!("cannot {what} '{}'", p.display()))
    }

    /// パスを渡して長さを受け取る呼び出し。
    fn call(f: unsafe extern "C" fn(*const u8, usize) -> i32, p: &Path) -> i32 {
        let s = p.to_string_lossy();
        unsafe { f(s.as_ptr(), s.len()) }
    }

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// `\n` 区切りの並び（空なら空）。
    fn lines(bytes: Vec<u8>) -> Vec<String> {
        let s = text(bytes);
        if s.is_empty() {
            return Vec::new();
        }
        s.split('\n').map(str::to_string).collect()
    }

    pub fn exists(p: &Path) -> bool {
        call(host_stat, p) != 0
    }

    pub fn is_dir(p: &Path) -> bool {
        call(host_stat, p) == 2
    }

    pub fn is_file(p: &Path) -> bool {
        call(host_stat, p) == 1
    }

    pub fn canonicalize(p: &Path) -> Option<PathBuf> {
        take(call(host_realpath, p)).ok().map(|b| PathBuf::from(text(b)))
    }

    pub fn read_dir(p: &Path) -> std::io::Result<Vec<PathBuf>> {
        let names = take(call(host_read_dir, p)).map_err(|c| io_error(c, "read directory", p))?;
        Ok(lines(names).into_iter().map(|n| p.join(n)).collect())
    }

    pub fn read(p: &Path) -> std::io::Result<Vec<u8>> {
        take(call(host_read, p)).map_err(|c| io_error(c, "read", p))
    }

    pub fn read_to_string(p: &Path) -> std::io::Result<String> {
        String::from_utf8(read(p)?)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"))
    }

    /// `p` とその祖先（近い順）。⚠ Windows のドライブ（`/D:`）より上の `/` は含めない（冒頭 doc・
    ///   CLI の `Path::ancestors` は `D:\` で止まる）。
    pub fn ancestors(p: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = p.ancestors().map(Path::to_path_buf).collect();
        let under_drive = out.iter().any(|a| is_drive(a));
        if under_drive && out.last().is_some_and(|a| a.as_os_str() == "/") {
            out.pop();
        }
        out
    }

    /// `/D:`（wasm の形の Windows のドライブ）か。
    fn is_drive(p: &Path) -> bool {
        let s = p.to_string_lossy();
        let b = s.as_bytes();
        b.len() == 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':'
    }

    /// ホストのパスの書き方（`C:\a\b`）を wasm の形（`/C:/a/b`）に直してもらう（`toWasmPath`）。
    pub fn path_from_text(s: &str) -> PathBuf {
        let len = unsafe { host_path(s.as_ptr(), s.len()) };
        PathBuf::from(take(len).map(text).unwrap_or_else(|_| s.to_string()))
    }

    fn env(name: &str, list: bool) -> Option<Vec<PathBuf>> {
        let len = unsafe { host_env_path(name.as_ptr(), name.len(), list as i32) };
        take(len).ok().map(|b| lines(b).into_iter().map(PathBuf::from).collect())
    }

    pub fn env_path(name: &str) -> Option<PathBuf> {
        env(name, false).and_then(|v| v.into_iter().next())
    }

    pub fn env_paths(name: &str) -> Vec<PathBuf> {
        env(name, true).unwrap_or_default()
    }

    /// 利用者の `arrow` が読む `std_lib/` のあるディレクトリ（`std_lib_near`・metafn_env_plan.md D-11）。
    /// ⚠ 答えを持ち続けない: ホストは解析を始めた後で `arrow` の場所を決め、設定 `arrow.executablePath` も途中で変わる。
    pub fn std_lib_home() -> Option<PathBuf> {
        super::std_lib_near(&arrow_dir()?)
    }

    pub fn current_dir() -> Option<PathBuf> {
        take(unsafe { host_cwd() }).ok().map(|b| PathBuf::from(text(b)))
    }

    /// 利用者の `arrow` のフォルダ（ホストが設定 `arrow.executablePath` か PATH から決める）。無ければ `None`。
    pub fn arrow_dir() -> Option<PathBuf> {
        take(unsafe { host_arrow_dir() }).ok().map(|b| PathBuf::from(text(b)))
    }

    /// 動いている OS の名前（7-32）: ホストの `process.platform`（`win32` / `linux` / `darwin`）を CLI と同じ名前にする。
    /// 拡張は wasm なので `cfg!(windows)` では分からない。
    pub fn host_os() -> Option<String> {
        let p = take(unsafe { host_platform() }).ok().map(text)?;
        match p.as_str() {
            "win32" => Some("windows".to_string()),
            "linux" => Some("linux".to_string()),
            "darwin" => Some("macos".to_string()),
            _ => None,
        }
    }

    /// ⚠ ホストが**1 度だけ**調べる（`wasm_host.ts`）。ここでも保持する（CLI と同じく、解析ごとに変わらない）。
    ///   実行に使う Python の版（`arrow-frontend` の `build.rs`・分からなければ空）を渡し、その版の Python を選ばせる（open_bugs.md の #177）。
    pub fn python_lib_dirs() -> &'static [PathBuf] {
        use std::sync::OnceLock;
        static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
        DIRS.get_or_init(|| {
            let version = option_env!("ARROW_PY_VERSION").unwrap_or_default();
            take(unsafe { host_python_lib_dirs(version.as_ptr(), version.len()) })
                .map(|b| lines(b).into_iter().map(PathBuf::from).collect())
                .unwrap_or_default()
        })
    }

    /// 拡張は何が足りないかを言わない（ホストが Python を探す。CLI の文面が挙げる PATH や登録の探し方はホストのもの）。
    pub fn python_not_found() -> Option<String> {
        None
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod python_lib_dirs_tests {
    /// ユーザーの site-packages を、CPython の `sys.path` と同じく標準ライブラリの後・site-packages の前に探す
    /// （pandas_import_plan.md の 1-5）。⚠ Python の無い環境では何もしない。
    #[test]
    fn user_site_comes_after_stdlib_and_before_site_packages() {
        let script = "import os, site, sysconfig; u = site.getusersitepackages(); \
                      print(site.ENABLE_USER_SITE and os.path.isdir(u)); print(u); print(sysconfig.get_path('purelib'))";
        let candidates: &[&str] = if cfg!(windows) { &["py", "python", "python3"] } else { &["python3", "python"] };
        let Some(out) = candidates.iter().find_map(|exe| {
            std::process::Command::new(exe).args(["-c", script]).output().ok().filter(|o| o.status.success())
        }) else {
            println!("SKIPPED: no Python");
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let dirs = super::python_lib_dirs();
        assert!(!dirs.is_empty(), "python_lib_dirs is empty although Python runs");
        let pos = |p: &str| dirs.iter().position(|d| d == std::path::Path::new(p));
        let purelib = pos(lines[2]).expect("site-packages must be searched");
        if lines[0] == "True" {
            let user = pos(lines[1]).expect("the user site-packages must be searched when Python uses it");
            assert!(user > 0 && user < purelib, "order: {dirs:?}");
        } else {
            assert!(pos(lines[1]).is_none(), "the user site-packages is searched although Python does not use it: {dirs:?}");
        }
    }
}
