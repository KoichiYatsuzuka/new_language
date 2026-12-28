/// `.arc` compiled module — writer, native compilation, and the runtime cache of embedded DLLs.
///
/// ⚠ The file format (and the reader) lives in `crate::arc_format`: the import processing reads the
///   embedded source with it, in the VS Code extension's wasm too (editor_import_resolution_plan.md 3-2).
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::llvm_codegen as codegen;
use super::stub_gen;
use crate::arc_format::{MAGIC, OBJECT_LAYOUT, VERSION_V0, VERSION_V5, VERSION_V6};
use crate::ast::Stmt;
use crate::build_target::Target;
use crate::target_parts::TargetParts;
use crate::cpp_header::TargetOs;
use crate::type_check::AstAnnotations;

// ---------------------------------------------------------------------------
// Thread-local cache: module_name → ModuleNative
// Populated by the parser (load_ar) and rs_loader; consumed by exec/native_module.rs.
// ---------------------------------------------------------------------------

/// 読み込むモジュールの機械語の在りか。
#[derive(Clone)]
pub enum NativePayload {
    /// `.arc` に埋め込んだ DLL（`import[rs]` は中継の DLL）の中身
    Dll(Vec<u8>),
    /// この exe に直接リンクしてある（`crate::linked`・full_compile_plan.md 6-7）
    Linked,
}

thread_local! {
    static NATIVE_CACHE: RefCell<HashMap<(String, String), ModuleNative>> = RefCell::new(HashMap::new());
}

/// 読み込んだモジュールの機械語。
pub struct ModuleNative {
    pub payload: NativePayload,
    /// `.arc` に書いたモジュールの名前（公開の記号の頭・`llvm_codegen::public_names`）。`import[rs]` の中継は `None`（頭が無い）。
    pub module: Option<String>,
    /// `.arc` を読んだときの表示名（エラーに出すソースのファイル名・`llvm_codegen::src_names`）。`import[rs]` の中継は `None`。
    pub file: Option<String>,
}

/// `.arc` に埋め込んだ機械語（公開する関数と DLL）。
pub type NativeData = (Vec<codegen::FnExport>, NativePayload);

/// import のタグ `lang`（`ar-auto` / `ar` / `arc` / `rs`）で読んだモジュール `module_name`（`a.util`）の機械語を取り出す（無ければ `None`）。
pub fn take_native_bytes(lang: &str, module_name: &str) -> Option<ModuleNative> {
    NATIVE_CACHE.with(|c| c.borrow_mut().remove(&(lang.to_string(), module_name.to_string())))
}

/// モジュールの機械語を、本体を走らせるまで置いておく。`module_name` は**プログラムの中で一意な名前**（パーサが決めるモジュールの名前）。
/// ⚠ 以前は `.arc` に書いた名前（ファイル名だけ）で置いていたので、`a/util.arc` と `b/util.arc` を両方読むと、後から読んだ機械語を
///   先のモジュールが使っていた（full_compile_plan.md 2-2）。
/// ⚠ `lang` も鍵にするのは、`import[ar] m` は `.ar` を読み、機械語を持たないから。同じファイルを `import m` と両方で読むと、先に読んだほうの
///   1 つのモジュールになる（open_bugs.md #157）。
pub fn cache_native(lang: &str, module_name: &str, native: ModuleNative) {
    NATIVE_CACHE.with(|c| c.borrow_mut().insert((lang.to_string(), module_name.to_string()), native));
}

// ── public API ────────────────────────────────────────────────────────────────

/// Compile `source` (already parsed into `stmts`) and write `.arc` + `.ars`
/// next to the original `source_path`.
///
/// If native compilation succeeds, the `.arc` is written as **version 3** (version 1 plus the callback-table size, known_bugs.md #29)
/// with the DLL bytes embedded inside it.  No separate `_tl.*` file is
/// created.  If the compiler is unavailable or the module has no statement at all,
/// the `.arc` is written as version 0 (source-only) and a warning is printed. Code for another machine (`--target`) has no use for a
/// source-only `.arc`, so there a failed compilation is an error and nothing is written.
///
/// Returns the paths of the two output files (`.arc`, `.ars`) on success.
///
/// `written` は依存型の構文と、テンプレートのメソッドの宣言を消す前の構文木（`.ars` には書いたとおりの `<|N|>`・`{..}`・`fn conv[T]` を載せる）。
///
/// `annotations` は型検査が生成した AST 型解決層の注釈（#16 段階(c)）。codegen が
/// node-id 索引で解決型を引き、自前の型再導出を置き換えるために使う。
pub fn compile(
    source: &str,
    written: &[Stmt],
    stmts: &[Stmt],
    source_path: &Path,
    annotations: &AstAnnotations,
    target: Target,
) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("module");

    let parent = source_path.parent().unwrap_or(Path::new("."));

    let tlc_path = parent.join(format!("{stem}.arc"));
    let src_file = source_path.to_string_lossy();
    let tls_path = parent.join(format!("{stem}.ars"));

    // Attempt native compilation.
    let native = compile_native(stmts, annotations, &src_file, stem, Purpose::Module, target);
    if let (Err(e), true) = (&native, target != Target::HOST) {
        return Err(std::io::Error::other(e.clone()));
    }
    let native = native.and_then(|n| n.ok_or_else(|| "the module is empty".to_string()));

    let stub = stub_gen::generate_stub(written);
    std::fs::write(&tls_path, &stub)?;

    let arc = match native {
        Ok(n) => {
            println!(
                "NativeLib: {} function(s) (DLL) embedded in {}",
                n.functions, tlc_path.display()
            );
            arc_with_native(Some(source), stem, &n.exports, &n.code, n.callbacks)
        }
        Err(e) => {
            eprintln!("NativeLib: skipped ({e})");
            arc_of_source(source, stem)
        }
    };
    std::fs::write(&tlc_path, arc)?;

    Ok((tlc_path, tls_path))
}

/// `compile` の、ファイルに書かずに `.arc` の中身と公開する関数の数を返す版（単独で動くプログラムのビルド・full_compile_plan.md 2-3）。
///
/// 違い: 元のソースは入れない（version 6・6-6）。機械語を作れなければ（clang が無い・失敗した・機械語にならない関数や文がある）エラーにする:
/// 付属 DLL と出来合いの exe に VM は無い（6-5）ので、残した関数はどこでも走らない。文の無いモジュールだけは、機械語の無い `.arc`
/// （関数の数は 0）になる。`module` は `.arc` に書く名前（DLL の記号の頭にもなる・プログラムの中で一意にする）。
pub fn compile_to_bytes(
    stmts: &[Stmt],
    source_path: &Path,
    module: &str,
    annotations: &AstAnnotations,
    target: Target,
) -> Result<(Vec<u8>, usize), String> {
    Ok(match compile_native(stmts, annotations, &source_path.to_string_lossy(), module, Purpose::Standalone, target)? {
        Some(n) => (arc_with_native(None, module, &n.exports, &n.code, n.callbacks), n.functions),
        None => (arc_with_native(None, module, &[], &[], (0, 0)), 0),
    })
}

/// exe に直接リンクするモジュール 1 つ（[`compile_to_object`]）。
pub struct ModuleObject {
    /// オブジェクトファイルの中身
    pub bytes: Vec<u8>,
    /// 公開の記号の名前（モジュールの名前の頭を含む）
    pub symbols: Vec<String>,
    /// 機械語になった関数の数
    pub functions: usize,
}

/// [`compile_to_bytes`] の、`.arc` ではなくリンクする前のオブジェクトを返す版（full_compile_plan.md 6-7）。文の無いモジュールは `None`。
pub fn compile_to_object(
    stmts: &[Stmt],
    source_path: &Path,
    module: &str,
    annotations: &AstAnnotations,
    target: Target,
) -> Result<Option<ModuleObject>, String> {
    let native = compile_native(stmts, annotations, &source_path.to_string_lossy(), module, Purpose::Linked, target)?;
    Ok(native.map(|n| ModuleObject { bytes: n.code, symbols: n.symbols, functions: n.functions }))
}

/// この機械の共有ライブラリの拡張子（`dll` / `so` / `dylib`）。埋め込みの DLL を読み込むときに使う。
pub fn native_lib_ext() -> &'static str {
    Target::HOST.native_lib_ext()
}

/// 読み込む DLL の中身 `bytes` を一時ディレクトリに置き、そのパスを返す（copy_alloc_speed_plan.md 7-8）。
///
/// 名前は `{prefix}_{中身のハッシュ}.{ext}`。**同じ中身のファイルが既にあれば書き直さない**（更新日時だけ新しくする）。
/// 書いたばかりの DLL は読み込みのたびにウイルス対策の検査を受け、`LoadLibrary` が 1 回 0.6〜0.8 s かかる
/// （実測 2026-11-17・130 KB の DLL。変えていないファイルなら別のプロセスからでも約 30 ms。更新日時を変えても速いまま）。
/// 以前は実行のたびに `{stem}_tl.dll` を書き直していて、コンパイル済みモジュールを読むプロセスが毎回これを払っていた
/// （速度の調査のベンチで、6 区間の合計 0.56 s に対して起動が 0.7 s）。
///
/// - 中身ごとに名前が違うので、違う版のモジュール（違う exe が作った `.arc`）を同時に走らせても互いのファイルを
///   書き換えない（以前は、ほかのプロセスが読み込んでいる DLL は書けず、ツリーウォークに落ちていた）。
/// - 書くときは別名に書いてから名前を変える（ほかのプロセスが書きかけのファイルを読まない）。名前を変えられなかった
///   ときは、同じ中身を別のプロセスが先に置いた場合だけ成功とする。
/// - 新しく書いたときに、同じ `prefix` のファイルのうち 7 日以上使われていないもの（更新日時が古いもの）を消す。
/// - ⚠ **1 つのプロセスで同じパスを 2 回返さない**。DLL は同じパスを 2 回読み込むと同じ実体になり、中の大域
///   （IC のセル・クラスの表のセル）を 2 つのモジュールが共有してしまう（同じソースの 2 つのモジュール・同じプロセスの
///   別のインタープリタ〔`cargo test` のスレッド〕）。2 回目からはコピーの番号を混ぜた名前の別のファイルにする
///   （以前はここで、読み込み中の DLL を書けずにツリーウォークに落ちていた）。
pub fn materialize_native_lib(prefix: &str, bytes: &[u8]) -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir();
    let name = hand_out_native_lib_name(&dir, prefix, bytes);
    if place_native_lib(&dir, &name, bytes)? {
        remove_stale_native_libs(&dir, prefix, &name);
    }
    Ok(dir.join(name))
}

/// メモリから読み込んだ `.arc` の DLL（`crate::mem_dll` / `crate::mem_so`・full_compile_plan.md 4-3・7-4）の名前: `<memory>\{prefix}_{中身のハッシュ}.{ext}`。
/// 読み込んだ DLL の表（`Interpreter::native_libs`）の鍵とエラーの表示に使う。ファイルは無い。名前の付け方は
/// [`materialize_native_lib`] と同じで、1 つのプロセスで同じ名前を 2 回返さない（2 回読み込んだ同じ中身を別のものとして持つ）。
pub fn memory_native_lib_name(prefix: &str, bytes: &[u8]) -> std::path::PathBuf {
    let dir = Path::new("<memory>");
    dir.join(hand_out_native_lib_name(dir, prefix, bytes))
}

/// `AR_NATIVE_FROM_FILE` が空でない値で設定されているか: `.arc` の DLL をメモリからでなく、前のとおり一時ディレクトリのファイルから読む
/// （デバッガ・スタックのサンプリング〔`scripts/prof_stacks.ps1`〕がモジュールとして見られるように・full_compile_plan.md 4-3）。
pub fn native_from_file() -> bool {
    std::env::var("AR_NATIVE_FROM_FILE").is_ok_and(|v| !v.is_empty())
}

/// `dir` の DLL の名前 `{prefix}_{中身のハッシュ}.{ext}` を決める。このプロセスで既に返したパスなら、コピーの番号を混ぜたハッシュにする
/// （[`materialize_native_lib`] の ⚠）。
fn hand_out_native_lib_name(dir: &Path, prefix: &str, bytes: &[u8]) -> String {
    static HANDED_OUT: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());
    let fnv = |h: u64, b: u8| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    let base = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| fnv(h, b));
    // ⚠ 毒された（ほかのスレッドが持ったまま panic した）ときも中身はパスの一覧なので、そのまま使ってよい
    let mut handed = HANDED_OUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut copy: u64 = 0;
    loop {
        let hash = if copy == 0 { base } else { copy.to_le_bytes().iter().fold(base, |h, &b| fnv(h, b)) };
        let name = format!("{prefix}_{hash:016x}.{}", native_lib_ext());
        let path = dir.join(&name);
        if handed.contains(&path) {
            copy += 1;
            continue;
        }
        handed.push(path);
        return name;
    }
}

/// `dir/name` に中身 `bytes` のファイルを置く。同じ中身が既にあれば書かずに更新日時だけ新しくする。
/// 書いたら `true`（`materialize_native_lib`）。
///
/// ⚠⚠ **ほかのプロセスが読み込んでいるかもしれないファイルを、書ける形で開かない・置き換えない**（full_compile_plan.md 2-4・
///   open_bugs.md #5 / #14）。Windows の `LoadLibrary` は、ほかの誰かが書ける形で開いている DLL を開けない（os error 32）。
///   以前は更新日時を変えるために書ける形で開き、同時に起動したプロセスの読み込みがまれに失敗して、モジュールが黙って VM で動いた
///   （書ける形で開いたままの DLL を読むと必ず失敗することを確かめた）。今は属性だけを書ける形で開く。置くときも、別名に書いてから
///   既にあるファイルを置き換えないリンクで名前を付ける（同じ名前は同じ中身なので、先に置いたプロセスのものをそのまま使う）。
fn place_native_lib(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<bool> {
    let path = dir.join(name);
    if same_contents(&path, bytes) {
        // ⚠ 失敗は無視してよい: 更新日時は古いファイルを消す目安にしか使わない（消されたら次に書き直すだけ）
        if let Ok(f) = open_to_touch(&path) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
        return Ok(false);
    }
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    let linked = std::fs::hard_link(&tmp, &path);
    // ⚠ 片付けの失敗は無視してよい（一時ファイルが残るだけ）
    let _ = std::fs::remove_file(&tmp);
    if linked.is_ok() || same_contents(&path, bytes) {
        // リンクできた・先にほかのプロセスが置いた（同じ名前は同じ中身）
        return Ok(true);
    }
    // 中身の違うファイル（壊れた古いもの）がある・リンクを作れないファイルシステム: 置き換える名前の変更
    std::fs::write(&tmp, bytes)?;
    let renamed = std::fs::rename(&tmp, &path);
    let _ = std::fs::remove_file(&tmp);
    match renamed {
        Ok(()) => Ok(true),
        Err(_) if same_contents(&path, bytes) => Ok(true),
        Err(e) => Err(e),
    }
}

/// 更新日時を変えるためにファイルを開く。Windows では属性だけを書ける形にする（`place_native_lib` の ⚠⚠）。
fn open_to_touch(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        options.access_mode(FILE_WRITE_ATTRIBUTES);
    }
    #[cfg(not(windows))]
    options.write(true);
    options.open(path)
}

fn same_contents(path: &Path, bytes: &[u8]) -> bool {
    match std::fs::read(path) {
        Ok(b) => b == bytes,
        Err(_) => false,
    }
}

/// `prefix` の DLL のうち、7 日以上使われていないものを消す（`materialize_native_lib`）。
fn remove_stale_native_libs(dir: &Path, prefix: &str, keep: &str) {
    const STALE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);
    let head = format!("{prefix}_");
    let tail = format!(".{}", native_lib_ext());
    // ⚠ ここの失敗は全部無視してよい: 片付けなので、読めない・消せない（ほかのプロセスが読み込んでいる）ファイルは残すだけ
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(n) = file_name.to_str() else { continue };
        if n == keep || !n.starts_with(&head) || !n.ends_with(&tail) {
            continue;
        }
        // 名前の残りが 16 桁の 16 進数のものだけ（`{prefix}_x` という別のモジュールの DLL を消さない）
        let mid = &n[head.len()..n.len() - tail.len()];
        if mid.len() != 16 || !mid.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > STALE);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 一時ディレクトリの下に、**このプロセスだけが使う**作業ディレクトリ（`<prefix>_<pid>_<連番>`）を作る。
///
/// ⚠ 以前は cpp-dll の中継のビルド（`_tl_cpp_bridge.rs` と rustc の中間）・`import[rs]` の cargo のプロジェクト
///   （`ar_rs_<crate>`）・`--compile` の clang の入出力が一時ディレクトリの**固定の名前**を使っていたので、同時に走る
///   arrow.exe どうし（ゲートの並列実行・別のセッション）が同じファイルを書き合い、rustc のリンクの失敗・cargo の
///   プロジェクトが消えるなどで落ちた（gate_speed_plan.md 2-1）。
/// ⚠ **読み込む DLL**（`.arc` から取り出す DLL・cpp-dll の中継 DLL）はここに置かない。中身のハッシュの名前で
///   プロセスをまたいで使い回す `materialize_native_lib`（copy_alloc_speed_plan.md 7-8）が置く。プロセスごとに
///   書き直すと、読み込みのたびにウイルス対策の検査を受ける。
///
/// 前に作った同じ接頭辞のディレクトリのうち 1 時間より古いものは、ここで消す（途中で止まったプロセスの残り）。
/// ⚠ 消すのは失敗しても構わない（使用中のものは消せずに残るだけ）。1 時間は、ビルドの途中のディレクトリを消さない
/// ための余裕。
pub fn private_temp_dir(prefix: &str) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir();
    sweep_stale_private_dirs(&root, prefix);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = root.join(format!("{prefix}_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// `private_temp_dir` の後始末: `<prefix>_<数字>_<数字>` の形で、更新が 1 時間より前のディレクトリを消す（失敗は無視）。
fn sweep_stale_private_dirs(root: &Path, prefix: &str) {
    const STALE: std::time::Duration = std::time::Duration::from_secs(60 * 60);
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let head = format!("{prefix}_");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(rest) = name.strip_prefix(&head) else { continue };
        // `<pid>_<連番>` の形のものだけ（同じ接頭辞で始まる別の名前のディレクトリは消さない。`import[rs]` は接頭辞にクレートの名前を含むので、別のクレートの接頭辞の先頭が重なることがある）
        let mut parts = rest.split('_');
        let is_ours = matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None)
            if !a.is_empty() && !b.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()));
        if !is_ours {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STALE);
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// 読み込んだ `.arc`。
pub struct LoadedArc {
    /// `.arc` に書いた名前（`arrow --compile` はファイル名だけ。⚠ 一意ではない）
    pub name: String,
    /// 埋め込みのソース（`arc_format::ArcFile::source`）
    pub source: Option<String>,
    pub native: Option<NativeData>,
}

/// `.arc` を読む。
///
/// ⚠ DLL がこの exe の表より大きいコールバックの表を前提にする（この exe より新しい arrow でコンパイルした）`.arc` は
///   読み取り（`arc_format::parse`）がエラーにするので、ここへは来ない（known_bugs.md #29）。以前は照らさず、DLL が
///   表の外のポインタを呼んでアクセス違反で落ちた。
pub fn load_tlc(path: &Path) -> std::io::Result<LoadedArc> {
    let arc = crate::arc_format::read(path)?;
    // 診断 `obj_census` の VM だけの実行（`AR_OBJ_CENSUS_VM_ONLY=1`・object_memory_plan.md 3-8）は、埋め込んだ機械語を使わず、
    // 埋め込んだソースだけを VM で走らせる（feature の無いビルドでは常に偽）
    // `assume` を確かめるモードも同じ（機械語は、`assume` を確かめない形でコンパイルしてある）
    let vm_only = crate::obj_census::vm_only() || crate::dep_syntax::checks_assumes();
    let native = arc.native.filter(|_| !vm_only).map(|(exports, dll)| {
        let exports = exports.into_iter().map(|(name, n_params)| codegen::FnExport { name, n_params }).collect();
        (exports, NativePayload::Dll(dll))
    });
    Ok(LoadedArc { name: arc.module_name, source: arc.source, native })
}

// ── native compilation ────────────────────────────────────────────────────────

/// 何のための機械語か。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// `arrow --compile`: 機械語にならない関数は、理由を表示して VM に残す
    Module,
    /// 単独で動くプログラムの `.arc`: 機械語にならない関数があればエラー（VM が無い）
    Standalone,
    /// exe に直接リンクするオブジェクト（6-7）。機械語にならない関数は `Standalone` と同じくエラー
    Linked,
}

/// [`compile_native`] の結果。
struct CompiledNative {
    /// DLL（[`Purpose::Linked`] ならオブジェクト）の中身
    code: Vec<u8>,
    /// 公開の記号の名前（[`Purpose::Linked`] だけ。ほかは空）
    symbols: Vec<String>,
    /// 公開する関数
    exports: Vec<codegen::FnExport>,
    /// 2 つのコールバックの表の大きさ（インタープリターの表, 実行時の表）（3-18）
    callbacks: (u32, u32),
    /// 機械語になった関数の数
    functions: usize,
}

/// Compile eligible functions to machine code (`Ok(None)` when the module has none).
///
/// Emits LLVM IR text via `llvm_codegen`, then compiles it to a shared library (an object file for [`Purpose::Linked`])
/// with the external `clang` driver. `src_file` は構文解析に渡したファイル名（送出の箇所のファイル名・`src_names`）、`module` は
/// 公開の記号の頭にする名前（`public_names`）。
///
/// 機械語にならない関数は、`purpose` によって、理由を 1 行ずつ標準エラーに出す（`NativeLib: `f` stays interpreted: ..`・
/// full_compile_plan.md 5-1）か、全部を並べたエラーにする（6-5）。
/// 環境変数 `AR_NATIVE_REPORT=<file>` があれば、全部の関数の結果を 1 行 1 つ（`ファイル \t 名前 \t native|interpreted|template \t 理由`）
/// でそのファイルに足す（`scripts/native_coverage.ps1` が数える）。clang が失敗したら、IR を作った関数も `interpreted` と書く。
fn compile_native(
    stmts: &[Stmt],
    annotations: &AstAnnotations,
    src_file: &str,
    module: &str,
    purpose: Purpose,
    target: Target,
) -> Result<Option<CompiledNative>, String> {
    let mut report = Vec::new();
    let result = compile_native_reporting(stmts, annotations, src_file, module, purpose, target, &mut report);
    if let Err(e) = &result {
        let first = e.lines().next().unwrap_or_default();
        for s in &mut report {
            let why = format!("the module's DLL could not be built ('{first}')");
            match s.outcome {
                codegen::FnOutcome::Native => s.outcome = codegen::FnOutcome::Interpreted(why),
                codegen::FnOutcome::DefNative => s.outcome = codegen::FnOutcome::DefInterpreted(why),
                codegen::FnOutcome::TopNative => s.outcome = codegen::FnOutcome::TopInterpreted(why),
                codegen::FnOutcome::NestedNative => s.outcome = codegen::FnOutcome::NestedInterpreted(why),
                // もともと VM で動くもの・テンプレートの定義
                codegen::FnOutcome::Interpreted(_)
                | codegen::FnOutcome::DefInterpreted(_)
                | codegen::FnOutcome::TopInterpreted(_)
                | codegen::FnOutcome::NestedInterpreted(_)
                | codegen::FnOutcome::Template => {}
            }
        }
    }
    if let Err(e) = write_native_report(src_file, &report) {
        eprintln!("NativeLib: cannot write AR_NATIVE_REPORT: {e}");
    }
    result
}

/// `AR_NATIVE_REPORT` のファイルに `report` を足す（無ければ何もしない・[`compile_native`]）。
fn write_native_report(src_file: &str, report: &[codegen::FnStatus]) -> std::io::Result<()> {
    let Some(path) = std::env::var_os("AR_NATIVE_REPORT").filter(|p| !p.is_empty()) else { return Ok(()) };
    let mut text = String::new();
    for s in report {
        let (kind, why) = match &s.outcome {
            codegen::FnOutcome::Native => ("native", ""),
            codegen::FnOutcome::Interpreted(w) => ("interpreted", w.as_str()),
            codegen::FnOutcome::Template => ("template", ""),
            codegen::FnOutcome::DefNative => ("definition-native", ""),
            codegen::FnOutcome::DefInterpreted(w) => ("definition-interpreted", w.as_str()),
            codegen::FnOutcome::TopNative => ("toplevel-native", ""),
            codegen::FnOutcome::TopInterpreted(w) => ("toplevel-interpreted", w.as_str()),
            codegen::FnOutcome::NestedNative => ("nested-native", ""),
            codegen::FnOutcome::NestedInterpreted(w) => ("nested-interpreted", w.as_str()),
        };
        // 区切りのタブと改行は理由に現れない（理由はここで作る文）。名前・ファイルにも現れない
        text.push_str(&format!("{src_file}\t{}\t{kind}\t{}\n", s.name, why.replace(['\t', '\n'], " ")));
    }
    use std::io::Write as _;
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(text.as_bytes())
}

/// [`compile_native`] の本体。`report` に関数ごとの結果を足す。
fn compile_native_reporting(
    stmts: &[Stmt],
    annotations: &AstAnnotations,
    src_file: &str,
    module: &str,
    purpose: Purpose,
    target: Target,
    report: &mut Vec<codegen::FnStatus>,
) -> Result<Option<CompiledNative>, String> {
    let generated = codegen::generate_llvm_module_of_file(stmts, annotations, src_file, target, report);
    let left: Vec<(String, &str)> = report
        .iter()
        .filter_map(|s| match &s.outcome {
            codegen::FnOutcome::Interpreted(why)
            | codegen::FnOutcome::TopInterpreted(why)
            | codegen::FnOutcome::NestedInterpreted(why) => Some((format!("`{}`", s.name), why.as_str())),
            codegen::FnOutcome::DefInterpreted(why) => Some((format!("a value in `{}`", s.name), why.as_str())),
            codegen::FnOutcome::Native
            | codegen::FnOutcome::DefNative
            | codegen::FnOutcome::TopNative
            | codegen::FnOutcome::NestedNative
            | codegen::FnOutcome::Template => None,
        })
        .collect();
    match purpose {
        Purpose::Module => left.iter().for_each(|(what, why)| eprintln!("NativeLib: {what} stays interpreted: {why}")),
        Purpose::Standalone | Purpose::Linked if left.is_empty() => {}
        Purpose::Standalone | Purpose::Linked => {
            let lines: String = left.iter().map(|(what, why)| format!("\n  {what}: {why}")).collect();
            return Err(format!("a standalone program contains no interpreter, and these have no machine code:{lines}"));
        }
    }
    let Some((llvm_ir, exports)) = generated else {
        return Ok(None);
    };
    let callbacks = codegen::callbacks_required(&llvm_ir)?;

    // 機械語になった関数の名前（メソッドはクラスの名前を付けない）。公開の表（`exports`）は、数え方の違う `gen` を持たない
    let fn_names: Vec<&str> = report
        .iter()
        .filter(|s| s.outcome == codegen::FnOutcome::Native)
        .map(|s| s.name.rsplit('.').next().unwrap_or(&s.name))
        .collect();
    if purpose == Purpose::Module {
        eprintln!("NativeLib(clang): compiling {} function(s): {}", fn_names.len(), fn_names.join(", "));
    }

    // ⚠ このプロセスだけの作業ディレクトリ（同時に走る `--compile` が同じ名前を書き合わないように・`private_temp_dir`）
    let tmp_dir  = private_temp_dir("ar_native_module")
        .map_err(|e| format!("cannot create a temp dir: {e}"))?;
    let ll_path  = tmp_dir.join("ar_native_module.ll");
    let ext      = if purpose == Purpose::Linked { "obj" } else { target.native_lib_ext() };
    let out_path = tmp_dir.join(format!("ar_native_module.{ext}"));

    // 開発用フック（object_memory_plan.md 3-1 の ⅵ の ①）: `AR_REPLACE_LL=<path>` を指定すると、生成 IR の代わりにそのファイルを
    // clang へ渡す（手で確かめを外した IR で、生成コードのどこに時間があるかを測る）。公開の表・コールバックの数は生成 IR のもの。
    let llvm_ir = match std::env::var("AR_REPLACE_LL") {
        Ok(path) if !path.is_empty() => {
            eprintln!("NativeLib: AR_REPLACE_LL={path} (the generated IR is replaced)");
            std::fs::read_to_string(&path).map_err(|e| format!("cannot read AR_REPLACE_LL {path}: {e}"))?
        }
        _ => llvm_ir,
    };
    // 診断 `AR_CB_COUNT=1`（object_memory_plan.md 3-15）: コールバックを引くたびに DLL の表のエントリへ 1 を足す命令を差し込む（実行の終わりに
    // `crate::cb_count` が読む）。付けないときの IR は変わらない
    let llvm_ir = match std::env::var("AR_CB_COUNT") {
        Ok(v) if !v.is_empty() => super::llvm_codegen::cb_count_instrument(&llvm_ir, target.export_attr()),
        _ => llvm_ir,
    };
    // 公開の記号にモジュールの名前を付ける（full_compile_plan.md 5-8）
    let llvm_ir = super::llvm_codegen::public_names::with_module_names(&llvm_ir, module);
    let (llvm_ir, symbols) = match purpose {
        Purpose::Linked => super::llvm_codegen::public_names::for_linking(&llvm_ir),
        Purpose::Module | Purpose::Standalone => (llvm_ir, Vec::new()),
    };
    // RISC-V の呼び出し規約の印（ほかの CPU では何もしない・full_compile_plan.md 7-6）
    let llvm_ir = super::llvm_codegen::int_ext::for_cpu(llvm_ir, target);
    std::fs::write(&ll_path, &llvm_ir)
        .map_err(|e| format!("cannot write LLVM IR: {e}"))?;

    // 開発用フック（#16 段階(c)）: `AR_DUMP_LL=<path>` を指定すると生成 IR をそこへも保存する。
    // codegen 変更が IR を変えていないこと（byte-identical）を差分で検証するために使う。
    if let Ok(dump) = std::env::var("AR_DUMP_LL") {
        if !dump.is_empty() {
            let _ = std::fs::write(&dump, &llvm_ir);
            // 関数ごとのコールバックの呼び出し箇所の数（インタープリターへの頼り方の診断・object_memory_plan.md 3-15・
            // `scripts/handle_census.ps1`）
            let _ = std::fs::write(format!("{dump}.cb.tsv"), super::llvm_codegen::cb_census_tsv(&llvm_ir));
            // `AR_DUMP_LL_ONLY=1` も付けると clang を呼ばずに失敗として戻る（IR を比べるだけの `scripts/compare_native_ir.ps1`・
            // object_memory_plan.md 3-9）。⚠ 失敗なので `.arc` は機械語なしで書かれる（スクリプトが元に戻す）
            if std::env::var("AR_DUMP_LL_ONLY").is_ok_and(|v| !v.is_empty()) {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Err("AR_DUMP_LL_ONLY: the IR was dumped and clang was not run".to_string());
            }
        }
    }

    let result = invoke_clang(&ll_path, &out_path, purpose, target).or_else(|e| match super::llvm_codegen::gens::with_old_coro_end(&llvm_ir) {
        // 22 より前の clang は `gen` の宣言の 1 つの型が違う
        Some(old) if e.contains("llvm.coro.end") => {
            std::fs::write(&ll_path, old).map_err(|e| format!("cannot write IR: {e}"))?;
            invoke_clang(&ll_path, &out_path, purpose, target)
        }
        _ => Err(e),
    });
    let code = result.and_then(|()| {
        std::fs::read(&out_path).map_err(|e| format!("cannot read the compiled {ext}: {e}"))
    });
    // clang の中間・出力ごと消す（読み込んでいないので消せる）
    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok(Some(CompiledNative { code: code?, symbols, exports, callbacks, functions: fn_names.len() }))
}

/// `clang -O3` で `ll_path` を `target` 向けの `out_path`（DLL か、[`Purpose::Linked`] ならオブジェクト）にする。
fn invoke_clang(ll_path: &Path, out_path: &Path, purpose: Purpose, target: Target) -> Result<(), String> {
    let kind = if purpose == Purpose::Linked { "-c" } else { "-shared" };
    let mut args: Vec<&std::ffi::OsStr> =
        vec!["-O3".as_ref(), kind.as_ref(), "-o".as_ref(), out_path.as_os_str(), ll_path.as_os_str()];
    if target.os.is_windows() {
        args.push("-Wno-dll-attribute-on-redeclaration".as_ref());
    } else {
        args.push("-fPIC".as_ref());
    }
    // `pow`・`exp` などは libm にある。`arrow` が読んでいるものに頼ると、それを読んでいない exe（`--standalone`）で名前が見つからない。
    // `-z defs`: 足りない名前があれば、読み込むときではなくここで止める
    if purpose != Purpose::Linked {
        let options: &[&str] = match target.os {
            TargetOs::Linux => &["-lm", "-Wl,-z,defs"],
            // libm は、いつもリンクする libSystem の中にある。ライブラリに書かれる自分の名前は、指定しないと出力のパス（一時フォルダ）になる
            TargetOs::MacOs => &["-Wl,-install_name,@rpath/module.dylib"],
            TargetOs::Windows => &[],
        };
        args.extend(options.iter().map(std::ffi::OsStr::new));
    }
    // 部品の `lib/` があれば、それとリンクする（作る側の OS のライブラリを使わない）。無いのは、この機械向けだけ
    let libs = if purpose == Purpose::Linked { None } else { TargetParts::find(target)?.module_link_args() };
    run_clang(|clang| {
        clang.args(target.clang_flags()).args(&args).args(libs.unwrap_or_default());
    })
}

/// clang を走らせる（引数は `set_up` が足す）。PATH の `clang`、無ければ作業ディレクトリか `arrow` のフォルダの `ar_config.json` の
/// `llvm.path` のもの。
pub(super) fn run_clang(set_up: impl FnOnce(&mut Command)) -> Result<(), String> {
    let clang_exe = if Command::new("clang").arg("--version").output()
        .is_ok_and(|o| o.status.success())
    {
        std::path::PathBuf::from("clang")
    } else {
        let ext = if cfg!(target_os = "windows") { ".exe" } else { "" };
        let in_config = |dir: std::path::PathBuf| {
            let text = std::fs::read_to_string(dir.join("ar_config.json")).ok()?;
            let config: serde_json::Value = serde_json::from_str(&text).ok()?;
            let clang = dir.join(config.get("llvm")?.get("path")?.as_str()?).join("bin").join(format!("clang{ext}"));
            clang.exists().then_some(clang)
        };
        std::env::current_dir().ok().and_then(in_config)
            .or_else(|| crate::import_fs::arrow_dir().and_then(in_config))
            .unwrap_or_else(|| std::path::PathBuf::from("clang"))
    };

    let mut clang = Command::new(&clang_exe);
    set_up(&mut clang);
    match clang.output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let e = String::from_utf8_lossy(&out.stderr);
            // 別の相手向け（`Target::clang_flags`）と、Windows で部品の `lib/` とリンクするとき（`target_parts`）だけ指定する
            let hint = if e.contains("-fuse-ld=lld") { "arrow needs lld (LLVM's linker) next to clang: " } else { "" };
            Err(format!("{hint}clang failed:\n{e}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound =>
            Err("clang not found in PATH (or llvm.path in ar_config.json)".to_string()),
        Err(e) => Err(format!("cannot run clang: {e}")),
    }
}

// ── writers ───────────────────────────────────────────────────────────────────

/// `[u32 LE length][bytes]` を書き出す。
fn write_len_prefixed(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
}

/// ソーステキストのみを埋め込んだ v0 形式の `.arc` の中身。
pub(crate) fn arc_of_source(source: &str, module_name: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&VERSION_V0.to_le_bytes());
    write_len_prefixed(&mut buf, module_name.as_bytes());
    write_len_prefixed(&mut buf, source.as_bytes());
    buf
}

/// ネイティブペイロード(DLL バイト列)付きの `.arc` の中身。`source` があれば version 5、無ければソースを持たない version 6
/// （full_compile_plan.md 6-6）。`callbacks` は DLL が前提にするコールバックの表の大きさの (インタープリターの表, 実行時の表)（[`codegen::callbacks_required`]・known_bugs.md #29・
/// object_memory_plan.md 3-18）。レイアウトの版は [`OBJECT_LAYOUT`]（2-1）。
fn arc_with_native(
    source: Option<&str>,
    module_name: &str,
    exports: &[codegen::FnExport],
    payload: &[u8],
    callbacks: (u32, u32),
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&if source.is_some() { VERSION_V5 } else { VERSION_V6 }.to_le_bytes());
    write_len_prefixed(&mut buf, module_name.as_bytes());
    if let Some(source) = source {
        write_len_prefixed(&mut buf, source.as_bytes());
    }
    buf.extend_from_slice(&callbacks.0.to_le_bytes());
    buf.extend_from_slice(&callbacks.1.to_le_bytes());
    buf.extend_from_slice(&OBJECT_LAYOUT.to_le_bytes());
    buf.extend_from_slice(&(exports.len() as u32).to_le_bytes());
    for exp in exports {
        write_len_prefixed(&mut buf, exp.name.as_bytes());
        buf.extend_from_slice(&(exp.n_params as u32).to_le_bytes());
    }
    write_len_prefixed(&mut buf, payload);
    buf
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod private_temp_dir_tests;
