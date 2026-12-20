use super::*;

/// 持ち主が値を置き換える連結（`s += x`）で、伸ばしてよいとき（タスクが走っていない）の `t + s`。⚠ `join_as` / `push_replacing` はほかの
/// テストが走らせる非同期タスクの間は伸ばさないので、ボックスを伸ばすかを確かめるテストは条件を自分で渡す。
fn replace_add(t: &SharedText, s: &str) -> SharedText {
    SharedText::join_sharing(true, Some(t), s.len(), |w| w.push(s))
}

/// 置き換えでない連結（`t = s + x`）。
fn add(t: &SharedText, s: &str) -> SharedText {
    SharedText::join_sharing(false, Some(t), s.len(), |w| w.push(s))
}

/// 置き換えでない連結は新しいボックスに作り、元の値も別名もそのまま（D-11: ボックスの長さは値の長さなので、ほかの値が見るボックスは伸ばさない）。
#[test]
fn joins_make_new_buffers() {
    let long = ["x".repeat(47), "x".repeat(48), "x".repeat(111), "x".repeat(5000)];
    for start in ["", "a", "abc", "日本"].into_iter().chain(long.iter().map(String::as_str)) {
        let root = add(&SharedText::from(start), "c");
        let alias = root.clone();
        let left = add(&root, "L");
        let right = add(&alias, "R");
        let left2 = add(&left, "é");
        let twice = add(&left2, &left2);
        assert!(left.head != root.head && right.head != root.head && left2.head != left.head);
        assert_eq!(&*root, format!("{start}c"));
        assert_eq!(&*alias, &*root);
        assert_eq!(&*left, format!("{start}cL"));
        assert_eq!(&*right, format!("{start}cR"));
        assert_eq!(&*left2, format!("{start}cLé"));
        assert_eq!(&*twice, format!("{start}cLé{start}cLé"));
        drop((root, left, alias));
        assert_eq!(&*right, format!("{start}cR"));
        assert_eq!(&*left2, format!("{start}cLé"));
    }
}

/// 持ち主が 1 つずつ足して置き換えると、ボックスを伸ばす（ボックスを作り直す回数は少なく、写す長さの合計が長さに比例する）。
#[test]
fn replacing_grows_the_buffer() {
    let mut s = SharedText::from("");
    let mut want = String::new();
    let (mut buffers, mut copied) = (1, 0);
    for i in 0..3000 {
        let next = replace_add(&s, ["a", "é", "", "日本語"][i % 4]);
        if next.head != s.head {
            buffers += 1;
            copied += s.len();
        }
        s = next;
        want.push_str(["a", "é", "", "日本語"][i % 4]);
        assert_eq!(&*s, want);
        assert_eq!(SharedText::ref_count(&s), 1);
    }
    assert!(buffers < 45 && copied < 8 * s.len(), "{buffers} buffers, {copied} bytes copied");
}

/// その場の置き換え（VM の `s += x`）: ボックスを指す値が 1 つならボックスを伸ばし、別名があれば新しいボックスに替えて別名はそのまま。
#[test]
fn push_replacing_grows_only_an_unshared_buffer() {
    let mut s = replace_add(&SharedText::from("ab"), "c");
    let first = s.head;
    s.push_replacing(1, |w| w.push("d"));
    assert!(&*s == "abcd" && s.head == first && SharedText::ref_count(&s) == 1);
    let alias = s.clone();
    s.push_replacing(2, |w| w.push("é"));
    assert!(&*s == "abcdé" && s.head != first && &*alias == "abcd" && SharedText::ref_count(&alias) == 1);
}

/// ボックスを指す値がほかにもあれば（別名・共有中のフラグ）、置き換えでも伸ばさず、別名の値もボックスの長さも変わらない。
#[test]
fn an_alias_keeps_the_buffer_as_it_is() {
    let a = replace_add(&SharedText::from("abc"), "d");
    assert_eq!(SharedText::ref_count(&a), 1);
    let alias = a.clone();
    let used = || unsafe { a.head.as_ref() }.used.get();
    let before = used();
    let b = replace_add(&a, "e");
    assert!(&*b == "abcde" && b.head != a.head && &*alias == "abcd" && used() == before);
    drop(alias);
    // 別名が消えれば伸ばす
    let c = replace_add(&a, "f");
    assert!(&*c == "abcdf" && c.head == a.head);
    drop(c);
    // 共有中のフラグのあるボックスは伸ばさない（ほかのスレッドが見うる）
    let t = replace_add(&SharedText::from("xy"), "z");
    t.mark_shared();
    let u = replace_add(&t, "!");
    assert!(&*u == "xyz!" && u.head != t.head && &*t == "xyz");
}

/// 同じボックスは同じ値（束縛メソッドのレシーバの比較）。`From<&str>` はいつも新しいボックス。
#[test]
fn one_buffer_is_one_object() {
    let a = replace_add(&SharedText::from("abc"), "d");
    assert!(a.identity_ptr() == a.clone().identity_ptr() && SharedText::ptr_eq(&a, &a.clone()));
    let b = add(&a, "e");
    assert!(a.identity_ptr() != b.identity_ptr() && !SharedText::ptr_eq(&a, &b));
    // `From<&str>` はいつも新しいボックス（スレッドへ送る値を作り直すのに使う）
    let copy = SharedText::from(&*a);
    assert!(copy == a && copy.head != a.head && SharedText::ref_count(&a) == 1);
}

/// 走っているタスクがあれば、置き換える連結もボックスを伸ばさない。⚠ 数が増えている間だけを確かめる（ほかのテストが数を変えても崩れない）。
#[test]
fn replacing_does_not_grow_while_a_task_is_running() {
    use std::sync::atomic::Ordering;
    let live = &crate::interpreter::async_mgr::LIVE_TASKS;
    let a = replace_add(&SharedText::from("abc"), "d");
    live.fetch_add(1, Ordering::SeqCst);
    let b = SharedText::join_as(Some(&a), true, 1, |w| w.push("e"));
    let mut c = a.clone();
    drop(a);
    let before = c.head;
    c.push_replacing(1, |w| w.push("f"));
    live.fetch_sub(1, Ordering::SeqCst);
    assert!(&*b == "abcde" && b.head != before, "join_as grew a buffer a task may read");
    assert!(&*c == "abcdf" && c.head != before, "push_replacing grew a buffer a task may read");
}

/// 途中でパニックしても、元の値もボックスもそのまま使える。
#[test]
fn a_panic_in_append_changes_nothing() {
    let a = replace_add(&SharedText::from("abc"), "d");
    for add_len in [2, 5000] {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| SharedText::join_sharing(true, Some(&a), add_len, |w| w.push("x"))));
        assert!(r.is_err());
        assert_eq!(&*a, "abcd");
        assert_eq!(SharedText::ref_count(&a), 1);
    }
    assert_eq!(&*replace_add(&a, "yz"), "abcdyz");
}

/// `head` の無い連結は余白を作らない（その後の書き足しは新しいボックス）。
#[test]
fn a_join_without_a_head_is_exact() {
    for grow in [true, false] {
        let t = SharedText::join_sharing(grow, None, 3, |w| w.push("abc"));
        assert_eq!((&*t, unsafe { t.head.as_ref() }.capacity), ("abc", 3));
        assert!(replace_add(&t, "d").head != t.head);
    }
    assert_eq!(&*SharedText::join(None, 0, |_| {}), "");
}

/// 余白はボックスの大きさの 1/4（小さければ 16 バイト）より少ない。
#[test]
fn the_spare_room_is_bounded() {
    for len in (0..5000).chain([1 << 16, (1 << 20) + 1, (1 << 27) + 12345]) {
        let spare = roomy_capacity(len) - len;
        assert!(spare < ((HEAD_BYTES + len) / 4).max(16), "{len} {spare}");
    }
}

/// 4 GiB 以上はパニックする（確保する前に止まる）。
#[test]
#[should_panic(expected = "a string must be shorter than 4 GiB")]
#[cfg(target_pointer_width = "64")]
fn a_text_of_4_gib_stops() {
    SharedText::build(1 << 32, 1 << 32, |_| unreachable!("stops before writing"));
}

#[test]
#[should_panic(expected = "only ASCII")]
fn push_ascii_takes_only_ascii() {
    SharedText::build("é".len(), "é".len(), |w| w.push_ascii("é", u8::to_ascii_uppercase));
}

/// 共有中のフラグ（object_memory_plan.md 2-7）: 立てたボックスは 2 つのスレッドから同時に複製・解放しても数が合う。
#[test]
fn shared_text_counts_atomically_across_threads() {
    let t = SharedText::from("shared across threads");
    t.mark_shared();
    assert!(SharedText::is_shared(&t));
    assert_eq!(SharedText::ref_count(&t), 1);
    struct SendPtr(*const SharedText);
    // SAFETY: フラグを立てたボックスは原子的に数える（このテストが確かめること）。`t` は join まで生きている
    unsafe impl Send for SendPtr {}
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let p = SendPtr(&t);
            std::thread::spawn(move || {
                let p = p;
                // SAFETY: 上と同じ
                let t = unsafe { &*p.0 };
                for _ in 0..100_000 {
                    let c = t.clone();
                    assert_eq!(&*c, "shared across threads");
                    drop(c);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(SharedText::ref_count(&t), 1);
}