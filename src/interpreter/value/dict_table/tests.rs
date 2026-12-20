use super::*;
use crate::interpreter::ops::key_hash::{hash_int, hash_str};

/// キー `k` の (ハッシュ, 値)。偶数は整数、奇数は文字列（ハッシュの衝突も作るため、3 で割った余りが 2 の整数は同じハッシュにする）。
fn key(k: u64) -> (u64, Value) {
    if k % 2 == 0 {
        let h = if k % 3 == 2 { 7 } else { hash_int(k as i64) };
        (h, Value::Int(k as i64))
    } else {
        let s = format!("k{k}");
        (hash_str(&s), Value::str(&s))
    }
}

/// 探す（キーの種類に合う高速パスと、ハッシュと等値判定を渡す経路の両方で、同じ答えになること）。
fn find(t: &DictTable, k: u64) -> Option<usize> {
    let (h, v) = key(k);
    let general = t.find_hashed(h, |x| crate::interpreter::Interpreter::values_eq_pure(x, &v).unwrap_or(false));
    let fast = match &v {
        Value::Int(n) if k % 3 != 2 => Some(t.find_int(*n)),
        Value::Str(s) => Some(t.find_str(s)),
        _ => None,
    };
    if let Some(f) = fast {
        assert_eq!(f, general, "key {k}");
    }
    general
}

/// 足す・引く・途中を取り除く・末尾を取る・空にするを、`Vec` の参照と突き合わせる（索引を作る前後・作り直し・詰める消し方）。
#[test]
fn matches_a_reference_model() {
    let mut t = DictTable::default();
    let mut model: Vec<u64> = Vec::new();
    let mut seed = 12345u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed >> 33
    };
    for round in 0..20000 {
        let op = next() % 10;
        let k = next() % 200;
        match op {
            0..=5 => {
                if find(&t, k).is_none() {
                    let (h, v) = key(k);
                    t.push(h, v);
                    model.push(k);
                }
            }
            6 => {
                if let Some(i) = find(&t, k) {
                    let v = t.remove(i);
                    assert!(crate::interpreter::Interpreter::values_eq_pure(&v, &key(k).1).unwrap());
                    model.remove(i);
                }
            }
            7 | 8 => {
                let got = t.pop();
                assert_eq!(got.is_some(), model.pop().is_some());
            }
            _ if round % 997 == 0 => {
                t.clear();
                model.clear();
            }
            _ => {}
        }
        assert_eq!(t.len(), model.len());
        if round % 50 == 0 {
            for k in 0..200 {
                assert_eq!(find(&t, k), model.iter().position(|&m| m == k), "round {round} key {k}");
            }
            for (i, &m) in model.iter().enumerate() {
                assert_eq!(t.hash_at(i), key(m).0);
            }
        }
    }
}

/// 表がキーの参照を 1 つ持ち、取り除く・空にする・捨てるで返す。
#[test]
fn keys_are_released() {
    let s = crate::shared_text::SharedText::from("held");
    let mut t = DictTable::default();
    for i in 0..20 {
        t.push(hash_int(i), Value::Int(i));
    }
    t.push(hash_str("held"), Value::Str(s.clone()));
    assert_eq!(crate::shared_text::SharedText::ref_count(&s), 2);
    let i = t.find_str("held").expect("found");
    let k = t.remove(i);
    assert_eq!(crate::shared_text::SharedText::ref_count(&s), 2);
    drop(k);
    assert_eq!(crate::shared_text::SharedText::ref_count(&s), 1);
    t.push(hash_str("held"), Value::Str(s.clone()));
    t.clear();
    assert_eq!(crate::shared_text::SharedText::ref_count(&s), 1);
    t.push(hash_str("held"), Value::Str(s.clone()));
    drop(t);
    assert_eq!(crate::shared_text::SharedText::ref_count(&s), 1);
}

/// 生成コードが読む並び: エントリは 24 バイト（ハッシュ・タグ・中身）。
#[test]
fn the_entry_layout_is_fixed() {
    assert_eq!((DICT_ENTRY_SIZE, DICT_ENTRY_KEY_OFFSET), (24, 8));
    let mut t = DictTable::default();
    t.push(99, Value::Int(-5));
    let e = t.entries[0];
    assert_eq!((e.hash, e.key[0], e.key[1] as i64), (99, tagged_slot::tag::INT, -5));
}
