// bundle.rs — 1 つの exe にまとめたプログラムのモジュールの束（full_compile_plan.md 4-1）。
//
// exe の後ろに、`modules/` に置くファイルを 1 つにまとめて付ける。`arrow --bundle` は、出来合いの exe（`arrow_standalone.exe`）に `--standalone` の
// フォルダの `modules/` の全部を、`arrow --standalone-exe` は、機械語をリンクした exe に `.arc` のほかの全部を付ける（6-7）。
// exe は起動すると自分のファイルの末尾から束を探し、`import_fs::mount` で exe のフォルダの `modules` に置いたものとして読む。
//
// ```text
// 束      = b"ARBF" | 版 u32 | 個数 u32 | 項目 × 個数
// 項目    = 名前の長さ u32 | 名前（UTF-8・`modules/` からの相対・`/` 区切り）| 中身の長さ u64 | 中身
// 末尾    = 束の長さ u64（`ARBF` から項目の終わりまで）| b"ARBUNDLE"
// ```
//
// 名前が `/` で終わる項目は空のディレクトリ（中身は空）。`__init__` の無い空のパッケージ（`import empty`）は、ファイルが無いので
// これで残す（版 2・4-2。版 1 では落ちていた）。
//
// 数は全部リトルエンディアン。exe の後ろに付けても exe は動く（Windows のローダーは PE の後ろを読まない）。
// ⚠ 中身は読み込むたびに全部メモリに載せる（`.arc` は数 MB まで。大きくなったら写像に変える）。

use std::path::Path;

const HEAD: &[u8; 4] = b"ARBF";
/// 2: 空のディレクトリの項目（名前が `/` で終わる）を足した（4-2）。
const VERSION: u32 = 2;
const TRAILER_MAGIC: &[u8; 8] = b"ARBUNDLE";
const TRAILER_LEN: usize = 16;

/// 束のファイル（`modules/` からの相対の名前・`/` 区切りと、中身）。
pub type Files = Vec<(String, Vec<u8>)>;

/// `files` を束にし、末尾（[`find`] が探す印）まで付けたバイト列。
pub fn pack(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut b = HEAD.to_vec();
    b.extend(VERSION.to_le_bytes());
    b.extend((files.len() as u32).to_le_bytes());
    for (name, data) in files {
        b.extend((name.len() as u32).to_le_bytes());
        b.extend(name.as_bytes());
        b.extend((data.len() as u64).to_le_bytes());
        b.extend(data);
    }
    let len = b.len() as u64;
    b.extend(len.to_le_bytes());
    b.extend(TRAILER_MAGIC);
    b
}

/// `bytes`（exe の中身）の末尾に付いた束の位置（`ARBF` から項目の終わりまで）。付いていなければ `None`。
pub fn find(bytes: &[u8]) -> Option<std::ops::Range<usize>> {
    let t = bytes.len().checked_sub(TRAILER_LEN)?;
    if &bytes[t + 8..] != TRAILER_MAGIC {
        return None;
    }
    let len = u64::from_le_bytes(bytes[t..t + 8].try_into().ok()?);
    let start = t.checked_sub(usize::try_from(len).ok()?)?;
    Some(start..t)
}

/// 束（[`find`] の範囲）を読む。壊れていればエラー。
pub fn parse(bytes: &[u8]) -> Result<Files, String> {
    let mut at = 0usize;
    let mut take = |n: usize| -> Result<&[u8], String> {
        let end = at.checked_add(n).filter(|&e| e <= bytes.len()).ok_or("the bundled modules are truncated")?;
        let s = &bytes[at..end];
        at = end;
        Ok(s)
    };
    if take(4)? != HEAD {
        return Err("the bundled modules have no header".to_string());
    }
    let u32_of = |s: &[u8]| u32::from_le_bytes(s.try_into().expect("4 bytes"));
    let version = u32_of(take(4)?);
    if version != VERSION {
        return Err(format!("the bundled modules are version {version}, but this program reads version {VERSION}"));
    }
    let count = u32_of(take(4)?);
    let mut files = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let n = u32_of(take(4)?) as usize;
        let name = std::str::from_utf8(take(n)?).map_err(|_| "a bundled file name is not UTF-8")?.to_string();
        let len = u64::from_le_bytes(take(8)?.try_into().expect("8 bytes"));
        let len = usize::try_from(len).map_err(|_| "a bundled file is too large")?;
        files.push((name, take(len)?.to_vec()));
    }
    if at != bytes.len() {
        return Err("the bundled modules have extra bytes".to_string());
    }
    Ok(files)
}

/// ファイル `exe` の末尾に付いた束を読む。付いていなければ `Ok(None)`。
/// ⚠ 束の部分だけを読む（exe の全体を読まない）。
pub fn read_from_file(exe: &Path) -> Result<Option<Files>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let fail = |e: std::io::Error| format!("cannot read '{}': {e}", exe.display());
    let mut f = std::fs::File::open(exe).map_err(fail)?;
    let size = f.metadata().map_err(fail)?.len();
    if size < TRAILER_LEN as u64 {
        return Ok(None);
    }
    let mut trailer = [0u8; TRAILER_LEN];
    f.seek(SeekFrom::Start(size - TRAILER_LEN as u64)).map_err(fail)?;
    f.read_exact(&mut trailer).map_err(fail)?;
    if &trailer[8..] != TRAILER_MAGIC {
        return Ok(None);
    }
    let len = u64::from_le_bytes(trailer[..8].try_into().expect("8 bytes"));
    let start = (size - TRAILER_LEN as u64)
        .checked_sub(len)
        .ok_or_else(|| format!("'{}' has a broken bundle (it is longer than the file)", exe.display()))?;
    let mut bytes = vec![0u8; usize::try_from(len).map_err(|_| "the bundled modules are too large".to_string())?];
    f.seek(SeekFrom::Start(start)).map_err(fail)?;
    f.read_exact(&mut bytes).map_err(fail)?;
    parse(&bytes).map(Some).map_err(|e| format!("'{}': {e}", exe.display()))
}

/// ディレクトリ `dir` の下の全ファイル（`dir` からの相対の名前・`/` 区切り・名前の順）。空のディレクトリは `/` で終わる名前の空の項目。
pub fn collect_folder(dir: &Path) -> std::io::Result<Files> {
    fn walk(dir: &Path, prefix: &str, out: &mut Files) -> std::io::Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        if entries.is_empty() && !prefix.is_empty() {
            out.push((format!("{prefix}/"), Vec::new()));
        }
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().into_string().map_err(|n| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, format!("a file name is not Unicode: {n:?}"))
            })?;
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if e.file_type()?.is_dir() {
                walk(&e.path(), &rel, out)?;
            } else {
                out.push((rel, std::fs::read(e.path())?));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 束は exe の後ろに付けても読め、付いていないものは `None`。壊れた束はエラー。
    #[test]
    fn packs_and_finds_after_an_exe() {
        let files: Files = vec![
            ("standalone.json".into(), b"{}".to_vec()),
            ("app/x.arc".into(), vec![0, 1, 2, 255]),
            ("app/empty/".into(), Vec::new()),
        ];
        let mut exe = b"MZ fake exe".to_vec();
        assert_eq!(find(&exe), None);
        exe.extend(pack(&files));
        let range = find(&exe).expect("the bundle is found");
        assert_eq!(&exe[..range.start], b"MZ fake exe");
        assert_eq!(parse(&exe[range.clone()]).unwrap(), files);
        let mut cut = exe[range].to_vec();
        cut.pop();
        assert!(parse(&cut).unwrap_err().contains("truncated"));

        let path = std::env::temp_dir().join(format!("ar_bundle_test_{}.exe", std::process::id()));
        std::fs::write(&path, &exe).unwrap();
        assert_eq!(read_from_file(&path).unwrap(), Some(files));
        std::fs::write(&path, b"MZ no bundle").unwrap();
        assert_eq!(read_from_file(&path).unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }
}
