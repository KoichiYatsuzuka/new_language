// target_parts.rs — プログラムを作るための部品の置き場（full_compile_plan.md 3-4・8-3）: TargetParts。
//
// ```text
// <arrow のフォルダ>/                        この機械の部品: 付属 DLL・起動用 exe・静的ライブラリ・出来合いの exe（配ったものには lib/ も）
// <arrow のフォルダ>/targets/linux-aarch64/  別の OS・CPU 向けの部品（同じ 4 つと lib/・third_party/）
// ```
//
// 別の相手の部品は、`scripts/platforms/cross_build.py <相手> --parts` が作る。中身は相手だけで決まり、どの機械で使うときも同じ（D-28）。
// `lib/` は、リンクに要る名前だけのライブラリと、プログラムの始まり（`scripts/platforms/target_parts.py`・Windows は `windows_parts.py`・macOS は
// `macos_parts.py`）。Windows 向けに Windows SDK と VC++ は要らず（8-6）、macOS 向けに macOS SDK と Mac は要らない（8-7）。
// 配る `arrow`（Linux・Windows）の隣にも `lib/` を置く（8-5・D-30）。この機械向けに作るときも、`lib/` があれば使う。無ければ、この機械にある OS のものと
// リンクする（ソースから `cargo build` しただけの arrow。Windows では Windows SDK と VC++ が要る）。macOS の `arrow` の隣には、配るときも置かない:
// clang の入っているコマンドライン ツールに、SDK も Apple のリンカーも入っている。
// Linux では、`lib/` を使うと、作ったプログラムが、作った機械より古い glibc（2.34 まで）でも動く。無ければ、その機械の glibc か、より新しいものを要る。
//
// ⚠ 部品は、この arrow と同じソース・設定から作ったものでなければならない（生成コードと部品の約束はソースで決まる）。`crate::build_id` の印で照らす。

use crate::build_id;
use crate::build_target::Target;
use crate::cpp_header::TargetOs;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 別の相手の部品を置くフォルダ（arrow のフォルダの中）。
const TARGETS_DIR: &str = "targets";
/// 付属 DLL の名前（ファイル名は `Target::lib_file`: `arrow_runtime.dll`）。起動用 exe が自分のフォルダで探す。
pub const RUNTIME_DLL: &str = "arrow_runtime";
const LAUNCHER: &str = "arrow_launcher";
/// 実行時の静的ライブラリの名前（`Target::static_lib_file`）。
const RUNTIME_LIB: &str = "arrow_standalone_rt";
/// `--bundle` が束を付ける元の exe（VM の無い出来合いの exe・`crates/arrow-standalone`・4-1）の名前。
const BASE_EXE: &str = "arrow_standalone";

/// リンクに要る、部品の `lib/` の中のファイル。
fn link_files(os: TargetOs) -> &'static [&'static str] {
    match os {
        TargetOs::Linux => &["start.o", "libc.so", "libm.so", "libgcc_s.so", "libld.so"],
        TargetOs::Windows => &["start.o", "windows.lib"],
        // プログラムの始まりは要らない: OS のローダーが `main` を呼ぶ
        TargetOs::MacOs => &["libSystem.tbd", "python_data.tbd"],
    }
}

/// 出力のフォルダに写す起動用 exe と付属 DLL（full_compile_plan.md 3-4）。
#[derive(Clone)]
pub struct RuntimeFiles {
    pub launcher: PathBuf,
    pub dll: PathBuf,
}

/// `target` 向けの部品の置き場。
pub struct TargetParts {
    /// arrow のフォルダ
    home: PathBuf,
    /// 部品のフォルダ
    dir: PathBuf,
    target: Target,
    /// `lib/`。`None` は、この機械の OS のライブラリとリンクする
    lib: Option<PathBuf>,
}

impl TargetParts {
    /// この arrow のフォルダから探す。無い・リンクに要るものがそろっていなければ、置き方のエラー。
    pub fn find(target: Target) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| format!("Error: cannot find arrow's own file: {e}"))?;
        Self::under(exe.parent().unwrap_or(Path::new("")), target)
    }

    fn under(home: &Path, target: Target) -> Result<Self, String> {
        let here = target == Target::HOST;
        let dir = if here { home.to_path_buf() } else { home.join(TARGETS_DIR).join(target.name()) };
        let mut parts = TargetParts { home: home.to_path_buf(), dir, target, lib: None };
        if !here && !parts.dir.is_dir() {
            return Err(format!(
                "Error: arrow has no parts for {}: '{}' does not exist (installed: {}); {}",
                target.name(),
                parts.dir.display(),
                installed(home),
                parts.how()
            ));
        }
        let (lib, files) = (parts.dir.join("lib"), link_files(target.os));
        // この機械向けなら、1 つも無いときだけ OS のものを使う
        if !here || files.iter().any(|f| lib.join(f).is_file()) {
            for f in files {
                parts.file(&format!("lib/{f}"))?;
            }
            parts.lib = Some(lib);
        }
        Ok(parts)
    }

    /// clang への、OS と C のライブラリの指定: 作る側の OS のものを探させず、`lib/` のものだけを使う。`None` は、この機械の OS のものを使う。
    fn c_libs(&self) -> Option<Vec<OsString>> {
        let lib = self.lib.as_ref()?;
        match self.target.os {
            TargetOs::Linux => {
                let mut dir = OsString::from("-L");
                dir.push(lib);
                let mut args = vec!["-nostdlib".into(), dir, "-Wl,--as-needed".into()];
                // `ld` は動的ローダー（スレッドごとの変数の `__tls_get_addr`）
                args.extend(["gcc_s", "m", "c", "ld"].map(|l| OsString::from(format!("-l{l}"))));
                Some(args)
            }
            // lld は、この機械向けでも名指しする: 指定が無いと clang は VC++ の `link.exe` を呼ぶ。
            // `/NODEFAULTLIB`: 静的ライブラリのオブジェクトの中にも、VC++ のライブラリを使う指定が書かれている
            TargetOs::Windows => {
                Some(vec!["-fuse-ld=lld".into(), "-nostdlib".into(), "-Wl,/NODEFAULTLIB".into(), lib.join("windows.lib").into()])
            }
            TargetOs::MacOs => Some(vec!["-nostdlib".into(), lib.join("libSystem.tbd").into()]),
        }
    }

    /// モジュールの共有ライブラリのリンクの指定（`None` は [`Self::c_libs`] と同じ）。
    pub fn module_link_args(&self) -> Option<Vec<OsString>> {
        let mut args = self.c_libs()?;
        if self.target.os.is_windows() {
            // 読み込むときに呼ぶ関数（`DllMain`）は無い。モジュールの初期化は `ar_init` を呼んで行う
            args.push("-Wl,/NOENTRY".into());
        }
        Some(args)
    }

    /// 実行ファイルのリンクの指定: 始まり（OS の `Scrt1.o` や VC++ の `libcmt` の代わり）を足したもの。macOS では、CPython のデータの名前の表を足す。
    pub fn program_link_args(&self) -> Option<Vec<OsString>> {
        let mut args = self.c_libs()?;
        let lib = self.lib.as_ref()?;
        if self.target.os == TargetOs::MacOs {
            args.extend(weak_library(lib.join("python_data.tbd").into()));
        } else {
            args.insert(0, lib.join("start.o").into());
        }
        Some(args)
    }

    /// 起動用 exe と付属 DLL（`--standalone`）。
    pub fn runtime_files(&self) -> Result<RuntimeFiles, String> {
        let launcher = self.file(&self.target.exe_file(LAUNCHER))?;
        // 起動用 exe はソースの版に頼らない（`standalone.json` と付属 DLL を照らすだけ）ので、印が無い。どの機械のものかだけを見る
        crate::native_target::check_target(&read(&launcher)?, self.target)
            .map_err(|is| format!("Error: '{}' is {is}, not for {}; {}", launcher.display(), self.target.name(), self.how()))?;
        Ok(RuntimeFiles { launcher, dll: self.same_build(&self.target.lib_file(RUNTIME_DLL))? })
    }

    /// 実行時の静的ライブラリ（`--standalone-exe`）。
    pub fn static_lib(&self) -> Result<PathBuf, String> {
        self.same_build(&self.target.static_lib_file(RUNTIME_LIB))
    }

    /// 出来合いの exe（`--bundle`）。
    pub fn base_exe(&self) -> Result<PathBuf, String> {
        self.same_build(&self.target.exe_file(BASE_EXE))
    }

    fn file(&self, name: &str) -> Result<PathBuf, String> {
        let path = name.split('/').fold(self.dir.clone(), |p, part| p.join(part));
        if path.is_file() {
            return Ok(path);
        }
        if self.target == Target::HOST && name.starts_with("lib/") {
            return Err(format!(
                "Error: '{}' does not exist, but other files of that folder do; unpack arrow-{}-{}.tar.gz again, or remove the folder to link \
                 with this system's own C library",
                path.display(),
                env!("ARROW_VERSION"),
                self.target.name()
            ));
        }
        Err(format!("Error: '{}' does not exist; {}", path.display(), self.how()))
    }

    /// この arrow と同じソース・設定から、相手向けに作ったファイル。違えば、両方の版のエラー。
    fn same_build(&self, name: &str) -> Result<PathBuf, String> {
        let path = self.file(name)?;
        let want = build_id::of_target(self.target);
        let found = match build_id::read_mark(&read(&path)?) {
            Some((id, _)) if id == want => return Ok(path),
            Some((id, version)) => format!("is from arrow {version} (build {id})"),
            None => "has no build id of arrow (it is damaged, or too old)".to_string(),
        };
        Err(format!(
            "Error: '{}' {found}, but this arrow {} needs build {want}: they were made from different sources or settings, or for \
             another system; {}",
            path.display(),
            env!("ARROW_VERSION"),
            self.how()
        ))
    }

    /// 部品をそろえる方法。
    fn how(&self) -> String {
        if self.target == Target::HOST {
            return "build all the parts together: `cargo build --release -p arrow -p arrow-runtime -p arrow-launcher -p arrow-standalone`".to_string();
        }
        let name = self.target.name();
        format!(
            "unpack arrow-{}-target-{name}.tar.gz of the release this arrow came from in '{}', or make the parts from the same sources \
             with `python scripts/platforms/cross_build.py {name} --parts \"{}\"`",
            env!("ARROW_VERSION"),
            self.home.display(),
            self.home.display()
        )
    }
}

/// macOS のリンカーへの、起動のときに無くてもよいライブラリの指定（CPython のデータ・7-10）。
/// ⚠ `-Wl,` は使わない: パスの中の `,` で切れる。
pub fn weak_library(path: OsString) -> [OsString; 4] {
    ["-Xlinker".into(), "-weak_library".into(), "-Xlinker".into(), path]
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("Error: cannot read '{}': {e}", path.display()))
}

/// 部品のある相手の名前（表示用）。
fn installed(home: &Path) -> String {
    let mut names: Vec<String> = std::fs::read_dir(home.join(TARGETS_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| Target::parse(n).is_ok())
        .collect();
    names.sort();
    if names.is_empty() { "none".to_string() } else { names.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 印のある偽の部品を `dir` に書く。
    fn write_part(dir: &Path, name: &str, id: &str) {
        std::fs::write(dir.join(name), format!("..arrow-build-id:{id}:9.9.9;..")).unwrap();
    }

    #[test]
    fn parts_of_another_target_are_checked() {
        let home = std::env::temp_dir().join(format!("ar_target_parts_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let target = Target::parse(if Target::HOST.name() == "linux-riscv64" { "linux-aarch64" } else { "linux-riscv64" }).unwrap();
        let name = target.name();

        // フォルダが無い
        let e = TargetParts::under(&home, target).err().unwrap();
        assert!(e.contains(&format!("no parts for {name}")) && e.contains("(installed: none)") && e.contains(&format!("-target-{name}.tar.gz")), "{e}");

        let dir = home.join("targets").join(&name);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        assert_eq!(installed(&home), name);
        // リンクに要るものがそろっていない
        for f in ["start.o", "libc.so", "libm.so", "libgcc_s.so"] {
            std::fs::write(dir.join("lib").join(f), "").unwrap();
        }
        let e = TargetParts::under(&home, target).err().unwrap();
        assert!(e.contains("libld.so' does not exist"), "{e}");
        std::fs::write(dir.join("lib/libld.so"), "").unwrap();
        let parts = TargetParts::under(&home, target).unwrap();
        // ファイルが無い・別のビルド・印が無い・合っている
        assert!(parts.static_lib().unwrap_err().contains("does not exist"));
        write_part(&dir, "libarrow_standalone_rt.a", build_id::HERE);
        let e = parts.static_lib().unwrap_err();
        assert!(e.contains("is from arrow 9.9.9") && e.contains(&build_id::of_target(target)), "{e}");
        std::fs::write(dir.join("libarrow_standalone_rt.a"), "text").unwrap();
        assert!(parts.static_lib().unwrap_err().contains("has no build id"));
        write_part(&dir, "libarrow_standalone_rt.a", &build_id::of_target(target));
        assert_eq!(parts.static_lib().unwrap(), dir.join("libarrow_standalone_rt.a"));

        // 起動用 exe は、どの機械のものかを見る
        std::fs::write(dir.join("arrow_launcher"), b"MZ").unwrap();
        assert!(parts.runtime_files().err().unwrap().contains("is not a program"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_windows_program_needs_no_sdk() {
        let home = std::env::temp_dir().join(format!("ar_windows_parts_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let target = Target::parse(if Target::HOST.name() == "windows-aarch64" { "windows-x86_64" } else { "windows-aarch64" }).unwrap();
        let lib = home.join("targets").join(target.name()).join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        for f in link_files(TargetOs::Windows) {
            std::fs::write(lib.join(f), "").unwrap();
        }
        let parts = TargetParts::under(&home, target).unwrap();
        let (module, program) = (parts.module_link_args().unwrap(), parts.program_link_args().unwrap());
        for args in [&module, &program] {
            assert!(args.contains(&"-Wl,/NODEFAULTLIB".into()) && args.contains(&lib.join("windows.lib").into()), "{args:?}");
            // VC++ の `link.exe` を呼ばない
            assert!(args.contains(&"-fuse-ld=lld".into()), "{args:?}");
        }
        assert!(module.contains(&"-Wl,/NOENTRY".into()) && !program.contains(&"-Wl,/NOENTRY".into()));
        assert_eq!(program[0], lib.join("start.o"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_macos_program_needs_no_sdk() {
        let home = std::env::temp_dir().join(format!("ar_macos_parts_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let target = Target::parse(if Target::HOST.name() == "macos-aarch64" { "macos-x86_64" } else { "macos-aarch64" }).unwrap();
        let lib = home.join("targets").join(target.name()).join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        for f in link_files(TargetOs::MacOs) {
            std::fs::write(lib.join(f), "").unwrap();
        }
        let parts = TargetParts::under(&home, target).unwrap();
        let (module, program) = (parts.module_link_args().unwrap(), parts.program_link_args().unwrap());
        assert_eq!(module, ["-nostdlib".into(), lib.join("libSystem.tbd").into_os_string()]);
        // CPython のデータの名前は、プログラムだけが使う
        assert_eq!(program[..2], module);
        assert_eq!(program[2..], weak_library(lib.join("python_data.tbd").into()));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_parts_of_this_machine_are_beside_arrow() {
        let parts = TargetParts::under(Path::new("bin"), Target::HOST).unwrap();
        assert_eq!(parts.dir, Path::new("bin"));
        assert!(parts.base_exe().unwrap_err().contains("cargo build --release"));
        // `lib/` が無ければ、OS のライブラリとリンクする
        assert_eq!((parts.module_link_args(), parts.program_link_args()), (None, None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_lib_folder_beside_arrow_is_used() {
        let home = std::env::temp_dir().join(format!("ar_host_lib_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let lib = home.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        // 関係の無い `lib/` は見ない
        std::fs::write(lib.join("other.so"), "").unwrap();
        assert_eq!(TargetParts::under(&home, Target::HOST).unwrap().module_link_args(), None);
        // 一部だけならエラー
        std::fs::write(lib.join("libc.so"), "").unwrap();
        let e = TargetParts::under(&home, Target::HOST).err().unwrap();
        assert!(e.contains("start.o' does not exist") && e.contains("remove the folder"), "{e}");
        for f in link_files(TargetOs::Linux) {
            std::fs::write(lib.join(f), "").unwrap();
        }
        let args = TargetParts::under(&home, Target::HOST).unwrap().program_link_args().unwrap();
        assert!(args.contains(&"-nostdlib".into()) && args.contains(&lib.join("start.o").into()), "{args:?}");
        std::fs::remove_dir_all(&home).unwrap();
    }
}
