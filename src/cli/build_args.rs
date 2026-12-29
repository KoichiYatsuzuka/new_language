//! ファイルを作るコマンド（`--compile`・`--standalone` など）の引数の読み取り（full_compile_plan.md 8-4）: [`BuildArgs`]。
//!
//! ⚠ 使わない引数は 1 つでもエラーにする。前は黙って捨てていたので、`--target` を付けてもこの機械向けのものができ、終了コードは 0 だった。

use crate::build_target::Target;

/// コマンドの形。
pub struct Command {
    pub flag: &'static str,
    /// 何をするか（`arrow --help` に出す）
    pub what: &'static str,
    /// 入力の説明（使い方に出す）
    input: &'static str,
    out: Out,
    target: bool,
}

/// 出力の指定（`-o`）。中身は説明。
enum Out {
    Needed(&'static str),
    Optional(&'static str),
    /// 出力の場所は入力で決まる
    Beside,
}

/// ファイルを作るコマンドの全部。
pub const COMMANDS: &[Command] = &[
    Command {
        flag: "--compile",
        what: "Compile a module to machine code: <file>.arc, and its type stub <file>.ars.",
        input: "<file.ar>",
        out: Out::Beside,
        target: true,
    },
    Command {
        flag: "--standalone",
        what: "Build a program that runs without arrow, as a folder.",
        input: "<entry.ar>",
        out: Out::Needed("<output folder>"),
        target: true,
    },
    Command {
        flag: "--standalone-exe",
        what: "Build a program that runs without arrow, as one file.",
        input: "<entry.ar>",
        out: Out::Needed("<output folder>"),
        target: true,
    },
    Command {
        flag: "--bundle",
        what: "Pack a folder made by --standalone into one file.",
        input: "<folder made by --standalone>",
        out: Out::Needed("<program.exe>"),
        target: true,
    },
    Command {
        flag: "--gen-cs-exports",
        what: "Write the C# functions through which import[cs-dll] calls a .NET DLL.",
        input: "<managed.dll>",
        out: Out::Optional("<file.cs>"),
        target: false,
    },
    Command {
        flag: "--compile-cs",
        what: "Write the type stub <file>.ars of a .NET DLL.",
        input: "<file.dll>",
        out: Out::Beside,
        target: false,
    },
];

/// 読み取った引数。
#[derive(Debug, PartialEq)]
pub struct BuildArgs {
    pub input: String,
    /// `-o`（[`Out::Needed`] のコマンドでは必ずある）
    pub out: Option<String>,
    /// `--target`。`None` は、書いていない（この機械。`--bundle` ではフォルダを作った相手）
    pub target: Option<Target>,
}

impl Command {
    /// `arg` がコマンドの名前なら、その形。`-compile` と `-compile-cs` も読む。
    pub fn named(arg: &str) -> Option<&'static Command> {
        COMMANDS.iter().find(|c| c.flag == arg || (c.flag.starts_with("--compile") && c.flag[1..] == *arg))
    }

    /// コマンドの名前の後ろの引数 `args` を読む。順序は問わない。エラーは表示する文字列。
    pub fn read(&self, args: &[String]) -> Result<BuildArgs, String> {
        self.parse(args).map_err(|e| format!("Error: {}: {e}\nusage: {}", self.flag, self.usage()))
    }

    pub fn usage(&self) -> String {
        let out = match self.out {
            Out::Needed(what) => format!(" -o {what}"),
            Out::Optional(what) => format!(" [-o {what}]"),
            Out::Beside => String::new(),
        };
        let target = if self.target { " [--target <os>-<cpu>]" } else { "" };
        format!("arrow {} {}{out}{target}", self.flag, self.input)
    }

    fn parse(&self, args: &[String]) -> Result<BuildArgs, String> {
        let (mut input, mut out, mut target) = (None, None, None);
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            let mut value = |what: &str| rest.next().filter(|v| !v.starts_with('-')).cloned().ok_or(format!("'{arg}' needs {what}"));
            let (slot, text) = match (arg.as_str(), &self.out) {
                ("-o" | "--out", Out::Needed(what) | Out::Optional(what)) => (&mut out, value(what)?),
                ("--target", _) if self.target => (&mut target, value("a target, such as linux-aarch64")?),
                ("--target", _) => return Err("'--target' does not work with this command".to_string()),
                (a, _) if a.starts_with('-') => return Err(format!("unknown option '{a}'")),
                (_, _) if input.is_some() => return Err(format!("unexpected argument '{arg}'")),
                _ => (&mut input, arg.clone()),
            };
            if slot.replace(text).is_some() {
                return Err(format!("'{arg}' is written twice"));
            }
        }
        if out.is_none() {
            if let Out::Needed(what) = self.out {
                return Err(format!("'-o {what}' is missing"));
            }
        }
        Ok(BuildArgs {
            input: input.ok_or_else(|| format!("{} is missing", self.input))?,
            out,
            target: target.map(|name| Target::parse(&name)).transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(command: &str) -> Result<BuildArgs, String> {
        let words: Vec<String> = command.split_whitespace().map(str::to_string).collect();
        Command::named(&words[0]).expect("a command").read(&words[1..])
    }

    #[test]
    fn options_come_in_any_order() {
        let target = Target::parse("linux-riscv64").unwrap();
        let want = BuildArgs { input: "a.ar".into(), out: Some("d".into()), target: Some(target) };
        assert_eq!(read("--standalone a.ar -o d --target linux-riscv64").as_ref(), Ok(&want));
        assert_eq!(read("--standalone --target linux-riscv64 --out d a.ar").as_ref(), Ok(&want));
        assert_eq!(read("-compile a.ar"), Ok(BuildArgs { input: "a.ar".into(), out: None, target: None }));
        assert_eq!(read("--gen-cs-exports a.dll").unwrap().out, None);
    }

    #[test]
    fn what_is_not_used_is_an_error() {
        for (command, why) in [
            ("--compile", "<file.ar> is missing"),
            ("--compile a.ar b.ar", "unexpected argument 'b.ar'"),
            ("--compile a.ar -o d", "unknown option '-o'"),
            ("--compile a.ar --target", "'--target' needs a target"),
            ("--compile a.ar --target linux-z80", "unknown target 'linux-z80'"),
            ("--compile a.ar --target linux-riscv64 --target linux-aarch64", "'--target' is written twice"),
            ("--standalone a.ar", "'-o <output folder>' is missing"),
            ("--standalone a.ar -o", "'-o' needs <output folder>"),
            ("--standalone a.ar -o d --fast", "unknown option '--fast'"),
            ("--compile-cs a.dll --target linux-riscv64", "'--target' does not work with this command"),
            ("--bundle d", "'-o <program.exe>' is missing"),
            ("--compile-cs a.dll b", "unexpected argument 'b'"),
        ] {
            let e = read(command).expect_err(command);
            assert!(e.contains(why) && e.contains("\nusage: arrow --"), "{command}: {e}");
        }
        assert!(Command::named("--compiler").is_none() && Command::named("-standalone").is_none());
    }
}
