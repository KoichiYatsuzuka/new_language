//! `arrow --version` と `arrow --help` の表示。
//!
//! ファイルを作るコマンドの使い方は [`COMMANDS`] から作る（足したコマンドが使い方から漏れない）。

use super::build_args::COMMANDS;
use crate::build_id;
use crate::build_target::Target;
use std::io::Write;

/// プログラムを走らせる形の書き方。知らない引数のエラーにも出す。
pub const RUN_USAGE: &str = "arrow <file.ar> [--<name> [<value>] ..]";

/// ファイルを作るコマンドのほかの形: (書き方, 説明)
const RUN: &[(&str, &str)] = &[
    (RUN_USAGE, "Run a program. What follows the file is its `args`."),
    ("arrow", "Run a program read from the standard input."),
    ("arrow --repl", "Start an interactive session."),
    ("arrow --check-assume <file.ar>", "Run a program and test the tag at every `x assume Tag`."),
];

const SHOW: &[(&str, &str)] = &[
    ("arrow --version  (-V)", "Show the version, the system and the build."),
    ("arrow --help  (-h)", "Show this text."),
];

/// `arg` が表示の指定なら、その文。
pub fn text_for(arg: &str) -> Option<String> {
    match arg {
        "--version" | "-V" => Some(version()),
        "--help" | "-h" => Some(help()),
        _ => None,
    }
}

/// 標準出力に書く。⚠ 読み手が先に閉じても（`arrow --help | head -1`）エラーにしない: 見たい所まで読んだということ。
pub fn show(text: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{text}").and_then(|()| out.flush());
}

fn version() -> String {
    format!("arrow {} ({}, build {})", env!("ARROW_VERSION"), Target::HOST.name(), build_id::HERE)
}

fn help() -> String {
    let mut text = version();
    let mut add = |usage: &str, what: &str| text.push_str(&format!("\n  {usage}\n      {what}"));
    for (usage, what) in RUN {
        add(usage, what);
    }
    for command in COMMANDS {
        add(&command.usage(), command.what);
    }
    for (usage, what) in SHOW {
        add(usage, what);
    }
    let targets = Target::all().map(Target::name).collect::<Vec<_>>().join(", ");
    text + "\n\nWithout --target, files are made for this machine. The targets are " + &targets + "."
}
