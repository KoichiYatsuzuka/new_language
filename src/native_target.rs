// native_target.rs — `.arc` に埋め込んだ機械語が、どの OS・CPU 向けかを見分ける（full_compile_plan.md 7-4）。
//
// `.arc` の形式には書いていないので、機械語のファイルそのもの（Windows の PE・Linux の ELF・macOS の Mach-O）の先頭から読む。違う機械で作った
// `.arc` を OS のローダーに渡すと、`invalid ELF header` のような、何をすればよいか分からないエラーになる。

use crate::build_target::Target;

/// 実行ファイル・共有ライブラリの中身 `bytes` が `target` 向けか。違えば、何か（エラーに出す）。
pub fn check_target(bytes: &[u8], target: Target) -> Result<(), String> {
    // 知らない OS の ELF を Linux と同じに扱うのは `Target::HOST` と同じ
    let format = match target_of(bytes) {
        None => return Err("not a program this arrow knows (not PE, ELF or Mach-O)".to_string()),
        Some((os @ ("windows" | "macos"), cpu)) => (os, cpu),
        Some((_, cpu)) => ("linux", cpu),
    };
    if format == (target.os.name(), target.cpu) { Ok(()) } else { Err(format!("for {}-{}", format.0, format.1)) }
}

/// 機械語 `bytes` がこの arrow の OS・CPU 向けか。違えば、どちら向けかと、直し方のエラー。
#[cfg(feature = "native")]
pub fn check(bytes: &[u8]) -> Result<(), String> {
    let here = (std::env::consts::OS, std::env::consts::ARCH);
    match target_of(bytes) {
        Some(t) if t == here => Ok(()),
        Some((os, arch)) => Err(format!(
            "its native code is for {} {arch}, but this arrow runs on {} {}; recompile it with `arrow --compile` on this machine",
            os_name(os),
            os_name(here.0),
            here.1
        )),
        None => Err("its native code is not a file this arrow knows (not PE, ELF or Mach-O); recompile it with `arrow --compile`".to_string()),
    }
}

#[cfg(feature = "native")]
fn os_name(os: &str) -> &str {
    match os {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        other => other,
    }
}

/// 機械語の（OS, CPU）。名前は `std::env::consts` と同じ（知らない CPU は `unknown CPU`）。形が分からなければ `None`。
///
/// ⚠ ELF は OS を区別しない（FreeBSD の共有ライブラリも同じ形）。ELF の OS で動く arrow は、その OS のものとみなす。
fn target_of(b: &[u8]) -> Option<(&'static str, &'static str)> {
    const UNKNOWN: &str = "(unknown CPU)";
    let u16_at = |at: usize| Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
    if b.starts_with(b"MZ") {
        let pe = u32_at(0x3C)? as usize;
        if b.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        return Some(("windows", match u16_at(pe + 4)? {
            0x8664 => "x86_64",
            0xAA64 => "aarch64",
            0x014C => "x86",
            _ => UNKNOWN,
        }));
    }
    if b.starts_with(b"\x7fELF") {
        let os = if cfg!(any(windows, target_vendor = "apple")) { "linux" } else { std::env::consts::OS };
        let is_64 = *b.get(4)? == 2;
        return Some((os, match (u16_at(18)?, is_64) {
            (62, true) => "x86_64",
            (183, true) => "aarch64",
            (243, true) => "riscv64",
            (258, true) => "loongarch64",
            (21, true) => "powerpc64",
            (3, false) => "x86",
            (40, false) => "arm",
            _ => UNKNOWN,
        }));
    }
    // 64 bit のリトルエンディアンの Mach-O
    if u32_at(0) == Some(0xFEED_FACF) {
        return Some(("macos", match u32_at(4)? {
            0x0100_0007 => "x86_64",
            0x0100_000C => "aarch64",
            _ => UNKNOWN,
        }));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 先頭だけの偽のファイル
    fn pe(machine: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x80];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C] = 0x40;
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x44..0x46].copy_from_slice(&machine.to_le_bytes());
        b
    }

    fn elf(machine: u16) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[..6].copy_from_slice(b"\x7fELF\x02\x01");
        b[18..20].copy_from_slice(&machine.to_le_bytes());
        b
    }

    #[test]
    fn the_target_is_read_from_the_header() {
        assert_eq!(target_of(&pe(0x8664)), Some(("windows", "x86_64")));
        assert_eq!(target_of(&pe(0xAA64)), Some(("windows", "aarch64")));
        assert_eq!(target_of(&elf(183)).unwrap().1, "aarch64");
        assert_eq!(target_of(&elf(243)).unwrap().1, "riscv64");
        let mach = [0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0, 0, 1];
        assert_eq!(target_of(&mach), Some(("macos", "aarch64")));
        assert_eq!(target_of(b"not code"), None);
        assert_eq!(target_of(b"MZ"), None);
    }

    #[test]
    fn code_for_another_machine_is_named() {
        let other = if cfg!(windows) { elf(183) } else { pe(0xAA64) };
        let e = check(&other).unwrap_err();
        let (os, here) = if cfg!(windows) { ("Linux", "Windows") } else { ("Windows", os_name(std::env::consts::OS)) };
        assert!(e.starts_with(&format!("its native code is for {os} aarch64, but this arrow runs on {here} ")), "{e}");
        assert!(check(b"??").unwrap_err().contains("not PE, ELF or Mach-O"));
    }
}
