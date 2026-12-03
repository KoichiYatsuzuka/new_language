use super::*;

#[test]
fn texts_are_the_same_as_the_ones_of_the_standard_library() {
    let texts = ["", "a", "abc", "a-b--c-", "-", "é", "aéb-é-", "日本-語", "ABC xyz", "ǅß", "a\u{1F600}b"];
    let needles = ["-", "é", "ab", "", "b-", "語", "\u{1F600}", "zz", "c-"];
    for s in texts {
        assert_eq!(&*upper(s), s.to_uppercase());
        assert_eq!(&*lower(s), s.to_lowercase());
        for t in texts {
            assert_eq!(&*concat2(&SharedText::from(s), t), format!("{s}{t}"));
        }
        for n in needles {
            assert_eq!(find(s, n), s.find(n), "{s:?} {n:?}");
            for new in ["", "+", "日本", "--"] {
                assert_eq!(&*replace(s, n, new), s.replace(n, new), "{s:?} {n:?} {new:?}");
            }
            if !n.is_empty() {
                let want: Vec<String> = s.split(n).map(str::to_string).collect();
                assert_eq!(split_parts(s, n, str::to_string), want);
                assert_eq!(&*join(n, want.iter().map(String::as_str)), s, "join undoes split");
            }
        }
    }
    assert_eq!(&*join(", ", [].into_iter()), "");
    assert_eq!(&*join(", ", ["x"].into_iter()), "x");
    assert_eq!(&*join("é", ["", "", "b"].into_iter()), "ééb");
}

/// 期待は CPython 3.12 の `s.split(None, n)` / `s.rsplit(None, n)`（open_bugs.md の #25）。
#[test]
fn whitespace_split_with_a_limit_is_the_one_of_cpython() {
    let cases: [(&str, i64, &[&str], &[&str]); 14] = [
        (" a  b ", 1, &["a", "b "], &[" a", "b"]),
        ("a  b  c", 1, &["a", "b  c"], &["a  b", "c"]),
        ("  a b c  ", 0, &["a b c  "], &["  a b c"]),
        ("a  b  c", 5, &["a", "b", "c"], &["a", "b", "c"]),
        ("   ", 1, &[], &[]),
        ("   ", 0, &[], &[]),
        ("", 0, &[], &[]),
        ("", -1, &[], &[]),
        ("a b", 1, &["a", "b"], &["a", "b"]),
        ("a b ", 1, &["a", "b "], &["a", "b"]),
        (" a b", 1, &["a", "b"], &[" a", "b"]),
        ("\ta\n\u{3000}b c", 2, &["a", "b", "c"], &["\ta", "b", "c"]),
        ("日本 語\u{3000} é ", 1, &["日本", "語\u{3000} é "], &["日本 語", "é"]),
        (" x\t y \n z ", -1, &["x", "y", "z"], &["x", "y", "z"]),
    ];
    for (s, n, split, rsplit) in cases {
        assert_eq!(split_whitespace_limit(s, n, false), split, "{s:?}.split(None, {n})");
        assert_eq!(split_whitespace_limit(s, n, true), rsplit, "{s:?}.rsplit(None, {n})");
    }
    // 無制限は `split_whitespace` と同じ
    for s in ["", " ", "a", " a  b\tc\n", "日本 語\u{3000}é"] {
        let want: Vec<&str> = s.split_whitespace().collect();
        assert_eq!(split_whitespace_limit(s, -1, false), want);
        assert_eq!(split_whitespace_limit(s, -1, true), want);
    }
}

#[test]
#[should_panic(expected = "the text must have the length")]
fn a_text_that_is_too_short_stops() {
    build_text(3, |w| w.push("ab"));
}

#[test]
#[should_panic]
fn a_text_that_is_too_long_stops() {
    build_text(1, |w| w.push("ab"));
}
