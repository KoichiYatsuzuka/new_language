use super::*;

/// 余白へ書き足してよいときの `t + s`。⚠ `append` はほかのテストが走らせる非同期タスクの間は書き足さないので、
/// 箱を共有するかを確かめるテストは条件を自分で渡す。
fn add(t: &SharedText, s: &str) -> SharedText {
    SharedText::join_sharing(true, Some(t), s.len(), |w| w.push(s))
}

/// 同じ箱から枝分かれした値は、どちらが先に伸びても、片方を捨てても、自分の中身のまま。
#[test]
fn branches_keep_their_own_text() {
    let long = ["x".repeat(47), "x".repeat(48), "x".repeat(111), "x".repeat(5000)];
    for start in ["", "a", "abc", "日本"].into_iter().chain(long.iter().map(String::as_str)) {
        let root = add(&SharedText::from(start), "c");
        let alias = root.clone();
        let left = add(&root, "L");
        let right = add(&alias, "R");
        let left2 = add(&left, "é");
        let twice = add(&left2, &left2);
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

/// 1 つずつ足しても、途中の値は全部そのまま残り、箱を作り直す回数は少ない（写す長さの合計が長さに比例する）。
#[test]
fn growing_keeps_all_prefixes() {
    let mut s = SharedText::from("");
    let mut want = String::new();
    let mut olds = Vec::new();
    let (mut buffers, mut copied) = (1, 0);
    for i in 0..3000 {
        let next = add(&s, ["a", "é", "", "日本語"][i % 4]);
        if next.head != s.head {
            buffers += 1;
            copied += s.len();
        }
        olds.push((std::mem::replace(&mut s, next), want.clone()));
        want.push_str(["a", "é", "", "日本語"][i % 4]);
        assert_eq!(&*s, want);
    }
    assert!(olds.iter().all(|(t, w)| **t == **w));
    assert!(buffers < 45 && copied < 8 * s.len(), "{buffers} buffers, {copied} bytes copied");
}

/// 同じ箱の長さの違う値は別の物（束縛メソッドの受け手の比較）。参照の数は箱で 1 つ。
#[test]
fn values_in_one_buffer_are_different_objects() {
    let a = add(&SharedText::from("abc"), "d");
    let b = add(&a, "e");
    assert!(a.head == b.head, "the second append uses the spare room");
    assert!(a.identity_ptr() != b.identity_ptr() && !SharedText::ptr_eq(&a, &b));
    assert!(a.identity_ptr() == a.clone().identity_ptr() && SharedText::ptr_eq(&a, &a.clone()));
    assert_eq!(SharedText::ref_count(&a), 2);
    drop(b);
    assert_eq!(SharedText::ref_count(&a), 1);
    // `From<&str>` はいつも新しい箱（スレッドへ送る値を作り直すのに使う）
    let copy = SharedText::from(&*a);
    assert!(copy == a && copy.head != a.head && SharedText::ref_count(&a) == 1);
}

/// ほかのスレッドが同じ箱を見うる間は、余白があっても書き足さず、箱の書いた長さも変えない。
#[test]
fn nothing_is_written_into_a_buffer_that_other_threads_may_see() {
    let a = add(&SharedText::from("abc"), "d");
    let used = || unsafe { a.head.as_ref() }.used.get();
    let before = used();
    let b = SharedText::join_sharing(false, Some(&a), 1, |w| w.push("e"));
    assert!(&*b == "abcde" && b.head != a.head);
    assert_eq!(used(), before);
    // 書き足してよくなれば、残っている余白を使う
    assert!(add(&a, "f").head == a.head);
}

/// 走っているタスクがあれば、`append` は余白へ書き足さない。⚠ 数が増えている間だけを確かめる（ほかのテストが数を変えても崩れない）。
#[test]
fn append_does_not_share_while_a_task_is_running() {
    use std::sync::atomic::Ordering;
    let live = &crate::interpreter::async_mgr::LIVE_TASKS;
    let a = add(&SharedText::from("abc"), "d");
    live.fetch_add(1, Ordering::SeqCst);
    let b = a.append(1, |w| w.push("e"));
    live.fetch_sub(1, Ordering::SeqCst);
    assert!(&*b == "abcde" && b.head != a.head, "append wrote into a buffer a task may read");
}

/// 途中でパニックしても、元の値も箱もそのまま使える。
#[test]
fn a_panic_in_append_changes_nothing() {
    let a = add(&SharedText::from("abc"), "d");
    for add_len in [2, 5000] {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| SharedText::join_sharing(true, Some(&a), add_len, |w| w.push("x"))));
        assert!(r.is_err());
        assert_eq!(&*a, "abcd");
        assert_eq!(SharedText::ref_count(&a), 1);
    }
    assert_eq!(&*add(&a, "yz"), "abcdyz");
}

/// `head` の無い連結は余白を作らない（その後の書き足しは新しい箱）。
#[test]
fn a_join_without_a_head_is_exact() {
    for share in [true, false] {
        let t = SharedText::join_sharing(share, None, 3, |w| w.push("abc"));
        assert_eq!((&*t, unsafe { t.head.as_ref() }.capacity), ("abc", 3));
        assert!(add(&t, "d").head != t.head);
    }
    assert_eq!(&*SharedText::join(None, 0, |_| {}), "");
}

/// 余白は箱の大きさの 1/4（小さければ 16 バイト）より少ない。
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

/// 共有中の印（object_memory_plan.md 2-7）: 立てた箱は 2 つのスレッドから同時に複製・解放しても数が合う。
#[test]
fn shared_text_counts_atomically_across_threads() {
    let t = SharedText::from("shared across threads");
    t.mark_shared();
    assert!(SharedText::is_shared(&t));
    assert_eq!(SharedText::ref_count(&t), 1);
    struct SendPtr(*const SharedText);
    // SAFETY: 印を立てた箱は原子的に数える（このテストが確かめること）。`t` は join まで生きている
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