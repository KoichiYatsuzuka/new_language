// imports/standalone.rs — 単独で動くプログラムのビルド（`--standalone`）のために、読んだモジュールを記録する（full_compile_plan.md 2-3）。
//
// 記録するのは import の処理が実際に読んだファイルそのもの。ビルドの側（`partial_compiler::standalone`）はそれを元の位置関係のまま写すので、
// 出来たフォルダでも同じ探索の規則（`crate::module_path`）で同じモジュールに届く。
// パーサはビルドの間だけ持つ（`Parser::standalone`）。

use crate::module_path;
use crate::token::Span;
use std::path::PathBuf;

/// 読んだ Arrow のモジュール 1 つ。
#[derive(Clone, Debug)]
pub struct ScannedModule {
    /// 読んだファイル（`.ar` か `.arc`）の絶対パス
    pub path: PathBuf,
    /// 出来たプログラムの中での位置（付属の標準ライブラリのほかは `path` と同じ・[`module_path::program_place`]）
    pub place: PathBuf,
    /// ソース（`.arc` なら埋め込みのもの）
    pub source: String,
    /// 構文解析に渡したファイル名（エラーに出す `.ar` の名前）
    pub filename: String,
    /// `import` 文の本体につく名前（`pkg.util`・[`crate::module_path`]）。入口のファイルは空
    pub name: String,
    /// import のタグ（`ar-auto` / `ar` / `arc`）。入口のファイルは空
    pub lang: &'static str,
}

/// 入口から届くものの記録。
#[derive(Default, Debug)]
pub struct StandaloneScan {
    /// 読んだ順。同じモジュールを `.ar` と `.arc` の両方で読むと 2 つになる
    pub modules: Vec<ScannedModule>,
    /// `__init__` の無いパッケージ（空の名前空間）の、[`ScannedModule::place`] と同じ形のディレクトリ
    pub namespace_dirs: Vec<PathBuf>,
    /// 最初の `import[py]` の位置
    pub python_import: Option<Span>,
    /// 型を読んだプログラムの Python のファイル（`.py` / `.pyi`）と、それを見つけた探索先（どちらも絶対パス・3-5）。探索先は
    /// エントリのディレクトリ・`python.search_paths`・相対の起点だけ（`Parser::python_program_dirs`）。Python の標準ライブラリと
    /// site-packages・PYTHONPATH のものは、走らせる機械の Python が持つので記録しない
    pub python_files: Vec<(PathBuf, PathBuf)>,
}

impl crate::parser::Parser {
    /// 記録したモジュール `module` を、入口のディレクトリが `root_dir` のプログラムから import したときのように読めるようにする: 探索の起点を
    /// そろえ、`module` を含むパッケージを先に読む（`load_ar` と同じ順。読まないと、パッケージの `__init__` が `module` の import する相手を
    /// 取り込むとき、正しいプログラムが循環 import のエラーになる・open_bugs.md #196）。
    pub(crate) fn read_as_scanned(&mut self, root_dir: PathBuf, module: &ScannedModule) -> Result<(), String> {
        self.set_root_dir(root_dir);
        if module.lang.is_empty() {
            return Ok(());
        }
        let name: Vec<String> = module.name.split('.').map(str::to_string).collect();
        let is_init = module.path.file_stem().is_some_and(|s| s == "__init__");
        // `a/b/c.ar`（`a.b.c`）も `a/b/__init__.ar`（`a.b`）も、`a/b` と `a`。`__init__` 自身も import したモジュールとして読んでおく: 入口として
        // 読んでいる間に、そのサブモジュールが同じパッケージのほかのモジュールを取り込むと、`__init__` をもう 1 度読みに来る
        let packages = if is_init { name.len() } else { name.len() - 1 };
        let dirs: Vec<&std::path::Path> = module.path.ancestors().skip(1).take(packages).collect();
        for (i, dir) in dirs.iter().rev().enumerate() {
            let prefix = &name[..=i];
            if prefix[i] != module_path::PARENT_SEGMENT {
                self.load_ar_package(module.lang, dir, prefix)?;
            }
        }
        Ok(())
    }

    /// `--compile` に渡したファイル `file` がパッケージの `__init__` なら、読みかけのモジュールにする: サブモジュールが同じパッケージのほかの
    /// モジュールを取り込んでも、`__init__` を import 先として読み直さない（読み直すと循環 import のエラーになる・open_bugs.md #196）。
    pub(crate) fn reading_package_init(&mut self, file: &std::path::Path) {
        if file.file_stem().is_some_and(|s| s == "__init__") {
            self.loading.insert(module_path::absolute(file));
        }
    }
}

impl StandaloneScan {
    pub(super) fn note_module(&mut self, module: ScannedModule) {
        self.modules.push(module);
    }

    pub(super) fn note_python_file(&mut self, dir: PathBuf, file: PathBuf) {
        if !self.python_files.iter().any(|(_, f)| *f == file) {
            self.python_files.push((dir, file));
        }
    }

    pub(super) fn note_namespace_dir(&mut self, dir: PathBuf) {
        if !self.namespace_dirs.contains(&dir) {
            self.namespace_dirs.push(dir);
        }
    }

    /// `import[lang]` を見つけた。Arrow と Python のほかの言語は、位置を付けたエラー（D-1）。
    /// ⚠ 許す言語を並べる（後から足した言語が黙って通らないように）。廃止した `py-int` は、廃止を知らせるエラーに任せる。
    pub(super) fn note_import_lang(&mut self, lang: &str, span: &Span) -> Result<(), String> {
        if module_path::is_arrow_source_lang(lang) || lang == "py-int" {
            return Ok(());
        }
        if lang == "py" {
            self.python_import.get_or_insert_with(|| span.clone());
            return Ok(());
        }
        Err(format!(
            "`import[{lang}]` cannot be used in a standalone program: only Arrow modules can be compiled into it \
             (and `import[py]` runs on the installed Python) at {}:{}:{}",
            span.file, span.line, span.col
        ))
    }
}
