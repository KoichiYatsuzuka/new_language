// lexer/fstring_scan.rs — f-string の置換フィールドと、その中の文字列リテラルの終わりを探す（字句解析と構文解析が共有する）。
//
// 置換フィールドの式の中の文字列（`f"{'{'}"`・`f"{d["a"]}"`・入れ子の f-string）は、括弧も引用符も中身として数えない（CPython 3.12 の
// PEP 701・open_bugs.md の #56・2026-12-23）。書式指定（`:` の後ろ）の引用符はただの文字（`f"{x:'>10}"` の埋め字）。
//
// ⚠ 以前は、文字列の中の `{` / `}` も対応を数えていて、`f"{'{'}"` が「文字列が閉じていない」という合わないエラーになった。

/// `chars[at..]` が（空白を飛ばして）名前と `.` で始まるか（置換フィールドの `::` が trait 修飾アクセスか・#74）。
pub(crate) fn trait_access_follows(chars: &[char], at: usize) -> bool {
    let skip = |mut m: usize, f: fn(char) -> bool| {
        while chars.get(m).is_some_and(|&c| f(c)) {
            m += 1;
        }
        m
    };
    let name = skip(at, char::is_whitespace);
    if !chars.get(name).is_some_and(|&c| c.is_alphabetic() || c == '_') {
        return false;
    }
    let end = skip(name, |c| c.is_alphanumeric() || c == '_');
    chars.get(skip(end, char::is_whitespace)) == Some(&'.')
}

/// 位置 `at` の引用符の前に f-string の接頭辞（`f` / `rf` / `fr`）があるか。
fn is_fstring_quote(chars: &[char], at: usize) -> bool {
    let len = chars[..at].iter().rev().take_while(|c| c.is_alphanumeric() || **c == '_').count();
    matches!(chars[at - len..at], ['f'] | ['r', 'f'] | ['f', 'r'])
}

/// 位置 `at` の引用符で始まる文字列リテラルの、閉じる引用符の次の位置。閉じていなければ `None`。`multiline` が偽なら、三重引用符でない
/// 文字列が行をまたぐときも `None`（書き間違いの引用符が、後ろの行の引用符と組にならないように）。
pub(crate) fn string_end(chars: &[char], at: usize, multiline: bool) -> Option<usize> {
    let quote = chars[at];
    let triple = chars.get(at + 1) == Some(&quote) && chars.get(at + 2) == Some(&quote);
    // f-string なら、中の `{式}` も文字列を含みうる
    let formatted = is_fstring_quote(chars, at);
    let mut i = at + if triple { 3 } else { 1 };
    loop {
        match *chars.get(i)? {
            '\\' => i += 2,
            '\n' if !triple && !multiline => return None,
            c if c == quote && !triple => return Some(i + 1),
            c if c == quote && chars.get(i + 1) == Some(&quote) && chars.get(i + 2) == Some(&quote) => return Some(i + 3),
            '{' if formatted && chars.get(i + 1) == Some(&'{') => i += 2,
            '{' if formatted => i = field_end(chars, i + 1)? + 1,
            _ => i += 1,
        }
    }
}

/// 位置 `start`（`{` の次）から始まる置換フィールドを閉じる `}` の位置。無ければ `None`。閉じていない引用符は、ただの文字として進む。
pub(crate) fn field_end(chars: &[char], start: usize) -> Option<usize> {
    let (mut braces, mut parens) = (0usize, 0usize);
    let mut i = start;
    // 式の部分。`:`（括弧の外）から後ろは書式指定
    loop {
        match *chars.get(i)? {
            '\'' | '"' => {
                i = string_end(chars, i, false).unwrap_or(i + 1);
                continue;
            }
            '(' | '[' => parens += 1,
            ')' | ']' => parens = parens.saturating_sub(1),
            '{' => braces += 1,
            '}' if braces == 0 => return Some(i),
            '}' => braces -= 1,
            ':' if braces == 0 && parens == 0 => {
                if chars.get(i + 1) != Some(&':') || !trait_access_follows(chars, i + 2) {
                    break;
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    // 書式指定。`{` は中の置換フィールド
    loop {
        match *chars.get(i)? {
            '}' => return Some(i),
            '{' => i = field_end(chars, i + 1)? + 1,
            _ => i += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(src: &str) -> Option<usize> {
        field_end(&src.chars().collect::<Vec<_>>(), 0)
    }

    #[test]
    fn braces_and_quotes_inside_strings_do_not_count() {
        assert_eq!(end("'{'}x"), Some(3));
        assert_eq!(end("'}'}x"), Some(3));
        assert_eq!(end("\"}\"}\"y}\""), Some(3));
        assert_eq!(end("d['a}']}"), Some(7));
        assert_eq!(end("r'\\'}' + b}"), Some(10));
        assert_eq!(end("'''}'}'''}"), Some(9));
        // 入れ子の f-string は、中の `{式}` の文字列もたどる
        assert_eq!(end("f\"{\"}\"}\"}"), Some(8));
        assert_eq!(end("f'{{'}"), Some(5));
        // `if` は接頭辞ではない
        assert_eq!(end("a if'{'else b}"), Some(13));
    }

    #[test]
    fn quotes_in_a_format_spec_are_ordinary_characters() {
        assert_eq!(end("x:'>10} it's"), Some(6));
        assert_eq!(end("x:{'}'}<{w}}"), Some(11));
        // 括弧の中の `:` は書式指定ではない
        assert_eq!(end("x[1:'}'.n]}"), Some(10));
        // `x::T.n`（trait 修飾アクセス）は式の一部
        assert_eq!(end("x::T.f('}')}"), Some(11));
        assert_eq!(end("x::'>10}"), Some(7));
    }

    #[test]
    fn unclosed_quotes_fall_back_to_ordinary_characters() {
        assert_eq!(end("it's}\nit's}"), Some(4));
        assert_eq!(end("{1: 2}"), None);
        assert_eq!(end("x"), None);
    }
}
