// build_id.rs — ビルドの識別子（full_compile_plan.md 3-4・8-3）: 同じソース・同じ設定から作った部品かを見分ける。
//
// `build.rs` が、ソース・feature・プロファイル・Rust のターゲットから作る。ターゲットは最後に混ぜるので、ほかの相手（`--target`）の部品の
// 識別子も、混ぜる前の値から計算できる（[`of_target`]）。
//
// 部品（付属 DLL・静的ライブラリ・出来合いの exe）には [`MARK`] が文字列で入っている。相手の DLL は読み込めないので、ファイルの中から読む
// （[`read_mark`]）。この機械の部品も同じ方法で照らす。

use crate::build_target::Target;

#[path = "../build/fnv.rs"]
mod fnv;

const PREFIX: &str = "arrow-build-id:";
const ID_LEN: usize = 16;

/// この arrow の識別子。
pub const HERE: &str = env!("ARROW_BUILD_ID");

/// 部品に入れる印: `arrow-build-id:<識別子>:<版>;`。
pub const MARK: &str = concat!("arrow-build-id:", env!("ARROW_BUILD_ID"), ":", env!("ARROW_VERSION"), ";");

/// この arrow と同じソース・設定から `target` 向けに作った部品の識別子。
pub fn of_target(target: Target) -> String {
    match target.rust_triple() {
        Some(triple) if target != Target::HOST => {
            let seed = u64::from_str_radix(env!("ARROW_BUILD_SEED"), 16).expect("build.rs writes a hexadecimal number");
            format!("{:016x}", fnv::feed(seed, triple.as_bytes()))
        }
        _ => HERE.to_string(),
    }
}

/// `target` 向けの付属 DLL が答える版（[`crate::runtime_version`]）。
pub fn runtime_version_of(target: Target) -> String {
    version_text(env!("ARROW_VERSION"), &of_target(target))
}

/// `runtime_version_of` の逆: 版 `text` の部品の相手。この arrow と違うソース・設定のものなら `None`。
pub fn target_of_runtime(text: &str) -> Option<Target> {
    std::iter::once(Target::HOST).chain(Target::all()).find(|t| runtime_version_of(*t) == text)
}

/// この arrow の部品の版。⚠ 印を通して作る: 印がコンパイラに消されず、文字列のまま部品に残る。
pub fn runtime_version_here() -> String {
    let (id, version) = read_mark(std::hint::black_box(MARK).as_bytes()).expect("the mark has the form `read_mark` reads");
    version_text(&version, &id)
}

fn version_text(version: &str, id: &str) -> String {
    format!("{version} layout {} build {id}", crate::arc_format::OBJECT_LAYOUT)
}

/// ファイルの中身 `bytes` の印の（識別子, 版）。印が無ければ `None`。
/// ⚠ 部品には、探すための `PREFIX` だけの文字列も入っている。後ろに識別子と版が続くものだけを印とする。
pub fn read_mark(bytes: &[u8]) -> Option<(String, String)> {
    let first = PREFIX.as_bytes()[0];
    let mut rest = bytes;
    loop {
        rest = &rest[rest.iter().position(|b| *b == first)?..];
        if let Some(found) = rest.strip_prefix(PREFIX.as_bytes()).and_then(fields) {
            return Some(found);
        }
        rest = &rest[1..];
    }
}

/// `PREFIX` の後ろの `<識別子>:<版>;`。
fn fields(after: &[u8]) -> Option<(String, String)> {
    let (id, rest) = after.split_at_checked(ID_LEN)?;
    if !id.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let version = rest.strip_prefix(b":")?;
    // 版は短い（`0.14.3`）。遠くの `;` まで読まない
    let end = version.iter().take(32).position(|b| *b == b';')?;
    let text = |b: &[u8]| std::str::from_utf8(b).ok().map(str::to_string);
    Some((text(id)?, text(&version[..end])?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_is_found_among_other_bytes() {
        let mut file = b"\0arrow-build-id:\0 arrow-build-id:0123;".to_vec();
        assert_eq!(read_mark(&file), None);
        file.extend(MARK.as_bytes());
        assert_eq!(read_mark(&file), Some((HERE.to_string(), env!("ARROW_VERSION").to_string())));
        assert_eq!(crate::runtime_version().to_string_lossy(), runtime_version_of(Target::HOST));
    }

    #[test]
    fn the_id_of_a_target_is_what_its_build_makes() {
        // この機械の名前から計算した値は、`build.rs` がこの機械向けに作った値と同じ（ターゲットを最後に混ぜる約束）
        let triple = Target::HOST.rust_triple().expect("tests run on a known target");
        let seed = u64::from_str_radix(env!("ARROW_BUILD_SEED"), 16).unwrap();
        assert_eq!(format!("{:016x}", fnv::feed(seed, triple.as_bytes())), HERE);
        let other = Target::parse(if Target::HOST.name() == "linux-riscv64" { "linux-aarch64" } else { "linux-riscv64" }).unwrap();
        assert_ne!(of_target(other), HERE);
        for t in [Target::HOST, other] {
            assert_eq!(target_of_runtime(&runtime_version_of(t)), Some(t));
        }
        assert_eq!(target_of_runtime("0.1.0 layout 1 build 0123456789abcdef"), None);
    }
}
