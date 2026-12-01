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
