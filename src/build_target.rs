// build_target.rs — 機械語を作る相手の OS と CPU（full_compile_plan.md 8-2・D-28）: Target。
//
// 相手による違い（IR・clang への指定・ファイルの名前・パスの区切り・C の型の幅）は、全部この値から決める。
// ⚠ 作る側の道具の分岐（`cfg!(windows)` など）を、コンパイルの処理に書かないこと: 別の OS・CPU 向けに作ると（`--target`）、作る側の
//   ものが混ざる。`cfg!` で相手を決めてよいのは [`Target::HOST`] だけ。動いている arrow 自身のこと（DLL の読み込み・一時ファイル・clang の
//   ファイル名）は、今までどおり `cfg!` でよい。

use crate::cpp_header::TargetOs;
use std::path::Path;

/// 機械語を作る相手。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub os: TargetOs,
    /// `std::env::consts::ARCH` の名前（`x86_64`・`aarch64`・`riscv64`）。この機械（[`Target::HOST`]）だけは、[`KNOWN`] に無い CPU もある
    pub cpu: &'static str,
}

/// 名前で指定できる相手: (OS, CPU, clang の `--target`, 部品を作る Rust のターゲット)。
/// macOS の版は、できたプログラムの動くいちばん古い版。部品に入る Rust の標準ライブラリと揃える（`rustc --print deployment-target`）。
const KNOWN: &[(TargetOs, &str, &str, &str)] = &[
    (TargetOs::Windows, "x86_64", "x86_64-pc-windows-msvc", "x86_64-pc-windows-msvc"),
    (TargetOs::Windows, "aarch64", "aarch64-pc-windows-msvc", "aarch64-pc-windows-msvc"),
    (TargetOs::Linux, "x86_64", "x86_64-linux-gnu", "x86_64-unknown-linux-gnu"),
    (TargetOs::Linux, "aarch64", "aarch64-linux-gnu", "aarch64-unknown-linux-gnu"),
    (TargetOs::Linux, "riscv64", "riscv64-linux-gnu", "riscv64gc-unknown-linux-gnu"),
    (TargetOs::MacOs, "x86_64", "x86_64-apple-macos10.12", "x86_64-apple-darwin"),
    (TargetOs::MacOs, "aarch64", "arm64-apple-macos11.0", "aarch64-apple-darwin"),
];

impl Target {
    /// この arrow が動いている機械。Windows と macOS のほかは、Linux と同じ形（ELF・`.so`）として扱う。
    pub const HOST: Target = Target {
        os: if cfg!(windows) {
            TargetOs::Windows
        } else if cfg!(target_os = "macos") {
            TargetOs::MacOs
        } else {
            TargetOs::Linux
        },
        cpu: std::env::consts::ARCH,
    };

    /// `linux-aarch64` の形の名前を読む。
    pub fn parse(name: &str) -> Result<Target, String> {
        Self::all().find(|t| t.name() == name).ok_or_else(|| {
            format!("unknown target '{name}' (the targets are {})", Self::all().map(Target::name).collect::<Vec<_>>().join(", "))
        })
    }

    /// 名前で指定できる相手の全部。
    pub fn all() -> impl Iterator<Item = Target> {
        KNOWN.iter().map(|&(os, cpu, ..)| Target { os, cpu })
    }

    fn known(self) -> Option<&'static (TargetOs, &'static str, &'static str, &'static str)> {
        KNOWN.iter().find(|k| (k.0, k.1) == (self.os, self.cpu))
    }

    /// 相手の部品を作るときの Rust のターゲット。`None` は、名前で指定できないこの機械。
    pub fn rust_triple(self) -> Option<&'static str> {
        Some(self.known()?.3)
    }

    pub fn name(self) -> String {
        format!("{}-{}", self.os.name(), self.cpu)
    }

    /// clang に渡す、相手の指定。この機械なら、OS と CPU は clang の既定のまま。
    pub fn clang_flags(self) -> Vec<String> {
        let mut flags = Vec::new();
        if self != Self::HOST {
            let triple = self.known().expect("`parse` gives only the known targets").2;
            // リンカーは、どの相手の形も作れる lld（`-c` では使わないので、その警告は止める）
            flags.extend([format!("--target={triple}"), "-fuse-ld=lld".to_string(), "-Wno-unused-command-line-argument".to_string()]);
            if self.cpu == "riscv64" {
                // 命令と浮動小数の渡し方を、Rust の target（riscv64gc）と揃える
                flags.extend(["-march=rv64gc".to_string(), "-mabi=lp64d".to_string()]);
            }
        }
        if self.cpu == "aarch64" && self.os == TargetOs::Linux {
            // 不可分な操作を命令にする。gcc のある機械では、clang は gcc の静的ライブラリの関数の呼び出しにし、部品の `lib/` には無い
            flags.push("-mno-outline-atomics".to_string());
        }
        flags
    }

    /// 公開する定義に付ける LLVM IR の印（後ろの空白を含む）。Windows の DLL だけが要る。
    pub fn export_attr(self) -> &'static str {
        if self.os.is_windows() { "dllexport " } else { "" }
    }

    /// 共有ライブラリの拡張子（`dll` / `so` / `dylib`）。
    pub fn native_lib_ext(self) -> &'static str {
        match self.os {
            TargetOs::Windows => "dll",
            TargetOs::Linux => "so",
            TargetOs::MacOs => "dylib",
        }
    }

    /// 共有ライブラリのファイル名: `lib_file("arrow_runtime")` → `arrow_runtime.dll`・`libarrow_runtime.so`
    pub fn lib_file(self, stem: &str) -> String {
        format!("{}{stem}.{}", if self.os.is_windows() { "" } else { "lib" }, self.native_lib_ext())
    }

    /// 静的ライブラリのファイル名: `static_lib_file("rt")` → `rt.lib`・`librt.a`
    pub fn static_lib_file(self, stem: &str) -> String {
        if self.os.is_windows() { format!("{stem}.lib") } else { format!("lib{stem}.a") }
    }

    /// 実行ファイルの名前: `exe_file("run")` → `run.exe`・`run`
    pub fn exe_file(self, stem: &str) -> String {
        format!("{stem}{}", if self.os.is_windows() { ".exe" } else { "" })
    }

    /// 相手の機械が読むパスの書き方（区切りを相手のものにする）。
    pub fn path_text(self, path: &Path) -> String {
        let text = path.to_string_lossy();
        let theirs = if self.os.is_windows() { '\\' } else { '/' };
        if theirs == std::path::MAIN_SEPARATOR { text.into_owned() } else { text.replace(std::path::MAIN_SEPARATOR, &theirs.to_string()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_read_back() {
        for (os, cpu, ..) in KNOWN {
            let t = Target { os: *os, cpu };
            assert_eq!(Target::parse(&t.name()), Ok(t));
        }
        let e = Target::parse("beos-x86_64").unwrap_err();
        assert!(e.contains("'beos-x86_64'") && e.contains("linux-riscv64"), "{e}");
    }

    #[test]
    fn the_host_matches_what_rust_says() {
        let host = Target::HOST;
        assert!(!host.clang_flags().iter().any(|f| f.starts_with("--target") || f.starts_with("-fuse-ld")));
        assert_eq!(host.lib_file("a"), format!("{}a{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX));
        assert_eq!(host.exe_file("a"), format!("a{}", std::env::consts::EXE_SUFFIX));
        let path = Path::new("lib").join("util.ar");
        assert_eq!(host.path_text(&path), path.to_string_lossy());
    }

    #[test]
    fn files_and_paths_are_written_for_the_target() {
        let (win, linux, mac) = ("windows-aarch64", "linux-riscv64", "macos-aarch64");
        let [win, linux, mac] = [win, linux, mac].map(|n| Target::parse(n).unwrap());
        let path = Path::new("lib").join("util.ar");
        assert_eq!((win.lib_file("a"), win.static_lib_file("a"), win.exe_file("a")), ("a.dll".into(), "a.lib".into(), "a.exe".into()));
        assert_eq!((linux.lib_file("a"), linux.static_lib_file("a"), linux.exe_file("a")), ("liba.so".into(), "liba.a".into(), "a".into()));
        assert_eq!((mac.lib_file("a"), win.path_text(&path), mac.path_text(&path)), ("liba.dylib".into(), "lib\\util.ar".into(), "lib/util.ar".into()));
    }
}
