//! `code:` の行の検査（`fragment.rs`）が、正しいコードの行を誤りにしないこと。

use super::*;

fn line(src: &str, cut: bool, whole: bool) -> Option<String> {
    let tokens = crate::lexer::Lexer::new(src, "t.ar").tokenize().into_iter().filter(|t| !matches!(t.token, Token::Newline | Token::Eof)).collect();
    FragmentLine { tokens, cut, whole }.error().map(|(span, message)| format!("{}: {message}", span.col))
}

#[test]
fn a_line_that_no_continuation_can_fix_is_an_error() {
    for bad in ["let = 3", "x = = 3", "fn (a)", "class 5:", "return return", "for in xs:", "let a: = 1", "xs.5x", "a b c", "1 if c else 2"] {
        assert!(line(bad, false, false).is_some(), "{bad}");
        assert!(line(bad, false, true).is_some(), "{bad}");
    }
    // 差し込みより前の誤り
    assert!(line("let = ", true, false).is_some());
}

#[test]
fn an_unfinished_line_is_not_an_error() {
    for part in [
        "let a: int", ", let a: int = 3", "mut self", "a, b", ", *xs", "a = 1", "+ 1", ".name", "for x in xs", ": int", "-> int",
        "-> int:", "= 3", "int, str", "1", "not x", "is int", "{0 < n}", "(let a: int) -> int:",
    ] {
        assert_eq!(line(part, false, false), None, "{part}");
    }
    for header in [
        "if x:", "elif x:", "else:", "except ValueError as e:", "finally:", "case 1:", "is int:", "public:", "class C(Unknown):", "@deco",
        "@deco(1)", "@[a, b(1)]", "meta f(m: meta_class) -> None:", "pre f():", "quote c", "code:",
    ] {
        assert_eq!(line(header, false, true), None, "{header}");
    }
    // 行のまま置くなら、行の終わりで終わっていなければならない
    for open in ["let x =", "return a +", "foo(a).", "if x"] {
        assert_eq!(line(open, false, false), None, "{open}");
        assert!(line(open, false, true).is_some(), "{open}");
        assert_eq!(line(open, true, true), None, "{open}");
    }
    // `p` がモジュールかは、行だけでは分からない
    for given in ["use(reflect(p.Vec<|2|>), reflect(p.Box[int]))", "use(reflect(p.sub.Pt[int]<|2|>))", "use(reflect(Vec).fields[0])"] {
        assert_eq!(line(given, false, true), None, "{given}");
    }
    // 差し込みの手前（`zeros<|3|><! args !>`）
    assert_eq!(line("let x = zeros<|3|>", true, true), None);
}

/// `gate/` の正常なテストの全部の行を、1 行ずつの断片として読む。
#[test]
fn every_line_of_a_valid_program_is_accepted() {
    // このテストは crates/arrow-frontend（リポジトリの 2 段下）からも走る
    let above = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors();
    let root = above.map(|d| d.join("gate")).find(|d| d.join("lang").is_dir()).expect("gate/");
    let mut dirs = vec![root.join("lang"), root.join("modules"), root.join("async")];
    let (mut lines, mut wrong) = (0, Vec::new());
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("gate/").flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "ar") && !path.to_string_lossy().contains("_error") {
                let shown = path.display().to_string();
                let src = std::fs::read_to_string(&path).expect("read");
                let tokens = crate::lexer::Lexer::new(&src, shown.as_str()).tokenize();
                let breaks = |t: &Token| matches!(t, Token::Newline | Token::Indent | Token::Dedent | Token::Eof);
                for run in tokens.split(|t| breaks(&t.token)).filter(|run| !run.is_empty()) {
                    // `code:` の中に `code:` は書けない。差し込みは型検査が置き換えてから渡す
                    if run.iter().any(|t| matches!(t.token, Token::Code | Token::SpliceOpen)) {
                        continue;
                    }
                    lines += 1;
                    // 行の全部と、途中（差し込みで切れた形）
                    let whole = FragmentLine { tokens: run.to_vec(), cut: false, whole: true };
                    let half = FragmentLine { tokens: run[..run.len().div_ceil(2)].to_vec(), cut: true, whole: true };
                    for read in [whole, half] {
                        if let Some((span, message)) = read.error() {
                            wrong.push(format!("{span}: {message}"));
                        }
                    }
                }
            }
        }
    }
    assert!(lines > 10_000, "{lines} lines");
    assert!(wrong.is_empty(), "{} of {lines} lines\n{}", wrong.len(), wrong.join("\n"));
}
