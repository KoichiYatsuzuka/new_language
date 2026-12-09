// llvm_codegen/owned_tests.rs — 持っている番地の後始末の道の単体テスト（object_memory_plan.md 3-9・`owned.rs`）。
//
// 試験用の印つきで生成した IR の制御の流れを、関数ごとにたどって確かめる（[`slots_live_at_ret`]）: 置き場（`%_owN`）へ番地を
// 入れた後、`ret` に着くまでのどの道でも、置き場が空（`store ptr null`）に戻っていること。道ごとの手放し忘れはここで落ちる。
// 実行して数が合うか（2 回の手放し・数え違い）は `scripts/obj_census.ps1 -OwnedTest` が見る。

use std::collections::{HashMap, HashSet};

use super::generate_llvm_module_with;
use crate::lexer::Lexer;
use crate::parser::Parser;

/// `src` を解決して、試験用の印 `owned_test` で生成した IR。
fn ir_of(src: &str, owned_test: bool) -> String {
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    generate_llvm_module_with(&stmts, &annotations, owned_test).expect("eligible functions").0
}

/// IR の関数の本体（`define` の行から `}` まで）を、シンボルごとに。
fn functions(ir: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut cur: Option<(String, Vec<String>)> = None;
    for line in ir.lines() {
        if line.starts_with("define ") {
            let sym = line.split('@').nth(1).and_then(|s| s.split('(').next()).expect("symbol").to_string();
            cur = Some((sym, Vec::new()));
        } else if line == "}" {
            out.extend(cur.take());
        } else if let Some((_, body)) = cur.as_mut() {
            body.push(line.trim().to_string());
        }
    }
    out
}

/// 本体の区画: 名前 → 命令の並び（最初の区画は `entry`）。
fn blocks(body: &[String]) -> (Vec<String>, HashMap<String, Vec<String>>) {
    let mut order = Vec::new();
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let mut cur = "entry".to_string();
    for line in body {
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(label) = line.strip_suffix(':').filter(|l| !l.contains(' ')) {
            cur = label.to_string();
            continue;
        }
        if !map.contains_key(&cur) {
            order.push(cur.clone());
        }
        map.entry(cur.clone()).or_default().push(line.clone());
    }
    (order, map)
}

/// 区画の終わりの飛び先（`br`）。`ret` なら空。
fn successors(term: &str) -> Vec<String> {
    term.split("label %").skip(1).map(|s| s.split([',', ' ']).next().unwrap_or("").to_string()).collect()
}

/// 関数の本体で、置き場に番地を入れたまま `ret` に着く道があれば、その `ret` の区画と置き場（無ければ空）。
/// 道は区画と「番地を入れている置き場の集まり」の組でたどる（条件は見ない＝どちらへも進める）。
fn slots_live_at_ret(body: &[String]) -> Vec<(String, Vec<String>)> {
    let (order, map) = blocks(body);
    let Some(first) = order.first() else { return Vec::new() };
    let mut seen: HashSet<(String, Vec<String>)> = HashSet::new();
    let mut todo: Vec<(String, Vec<String>)> = vec![(first.clone(), Vec::new())];
    let mut bad = Vec::new();
    while let Some((label, live)) = todo.pop() {
        if !seen.insert((label.clone(), live.clone())) {
            continue;
        }
        let mut live: HashSet<String> = live.into_iter().collect();
        let insts = map.get(&label).unwrap_or_else(|| panic!("no block {label}"));
        for inst in insts {
            if let Some(rest) = inst.strip_prefix("store ptr ") {
                if let Some((val, slot)) = rest.split_once(", ptr ") {
                    let slot = slot.split(',').next().unwrap_or("").trim();
                    if slot.starts_with("%_ow") {
                        if val == "null" {
                            live.remove(slot);
                        } else {
                            live.insert(slot.to_string());
                        }
                    }
                }
            }
        }
        let term = insts.last().expect("a block ends with a terminator");
        let mut live: Vec<String> = live.into_iter().collect();
        live.sort();
        if term.starts_with("ret ") {
            if !live.is_empty() {
                bad.push((label.clone(), live));
            }
            continue;
        }
        assert!(term.starts_with("br "), "unexpected terminator `{term}` in {label}");
        for s in successors(term) {
            todo.push((s, live.clone()));
        }
    }
    bad
}

/// 置き場の数（入口の `alloca ptr`）。
fn slot_count(body: &[String]) -> usize {
    body.iter().filter(|l| l.starts_with("%_ow") && l.contains("= alloca ptr")).count()
}

/// いろいろな道で抜ける関数（gate/ffi/test_modules/owned_exit_paths_module.ar と同じ形）。
const EXITS: &str = "\
class Cell:
    mut v: int
    mut tag: str

fn make(let n: int) -> Cell:
    return Cell(n, \"c\")

fn fall_through(let n: int) -> int:
    let c = make(n)
    mut xs: list[int] = [n, n + 1]
    let d: dict[str, int] = {\"a\": n}
    let s: set[int] = {n}
    let t = \"t\" + str(n)
    if n > 0:
        let inner = make(n + 10)
        xs.append(inner.v)
    else:
        let other: list[str] = [\"x\"]
        xs.append(len(other))
    return c.v + xs[2] + d[\"a\"] + len(s) + len(t)

fn loop_exits(let n: int) -> int:
    mut acc = 0
    mut keep = make(0)
    for i in range(n):
        let c = make(i)
        keep = c
        if i == 1:
            continue
        if i == 5:
            break
        if i == 100:
            return -1
        acc += c.v
    mut j = 0
    while j < n:
        let w = make(j)
        j += 1
        if w.v == 3:
            return acc + w.v
    return acc + keep.v

fn expr_exits(let n: int) -> int:
    let a = block -> int:
        let c = make(n)
        if n > 2:
            block_return c.v * 2
        block_return 1
    let b = for i in range(n) -> list[int]:
        let c = make(i)
        if i == 3:
            break
        loop_yield c.v
    return a + len(b)

fn try_exits(let n: int) -> int:
    mut out = 0
    for i in range(n):
        let c = make(i)
        try:
            let xs: list[int] = [i]
            if i % 3 == 0:
                raise ValueError(\"v\")
            if i % 3 == 1:
                continue
            out += xs[0]
        except ValueError as e:
            let tag = str(e)
            out += len(tag)
        finally:
            let f = make(c.v)
            out += f.v
    try:
        let z = make(7)
        return out + z.v
    finally:
        let y: list[int] = [1]
        out += y[0]

fn raise_out(let n: int) -> int:
    let c = make(n)
    for i in range(3):
        let inner = make(i)
        if i == n:
            raise ValueError(\"out\")
    return c.v

fn finally_break(let n: int) -> int:
    mut out = 0
    for i in range(n):
        let c = make(i)
        try:
            try:
                let a: list[int] = [i]
                if i == 2:
                    break
                out += a[0]
            finally:
                let b = make(1)
                out += b.v
        finally:
            out += c.v
    return out

gen counted(let n: int) -> int:
    for i in range(n):
        let c = make(i)
        if i == 4:
            break
        yield c.v

fn match_exit(let n: int) -> str:
    let c = make(n)
    match n:
        case 0:
            let s = \"zero\"
            return s + c.tag
        case _:
            let xs: list[str] = [\"one\"]
            return xs[0]
";

/// 印なしでは置き場もコールバック（fields 140〜142）も出さない（生成 IR は印を入れる前と同じ・`compare_native_ir.ps1`）。
#[test]
fn no_owned_slots_without_the_test_flag() {
    // 印なしの置き場は、アリーナに積まずに作る生成（`CB_ALLOC_INSTANCE`）か、戻り値を持っている番地で返す関数の呼び出し（`@f_own`）を
    // 持つ関数（3-10）にだけ現れる。試験用の印は、そのほかの関数にも置き場と参照の数のコールバックを足す
    let plain = ir_of(EXITS, false);
    let alloc = format!("i32 0, i32 {}", super::CB_ALLOC_INSTANCE);
    let mut plain_slots = 0;
    for (sym, body) in functions(&plain) {
        let n = slot_count(&body);
        plain_slots += n;
        if n > 0 {
            let owned = body.iter().any(|l| l.ends_with(&alloc) || l.contains("{ ptr, i64 } @"));
            assert!(owned, "{sym}: a slot without the flag outside the owned constructions");
        }
    }
    let flagged = ir_of(EXITS, true);
    let flagged_slots: usize = functions(&flagged).iter().map(|(_, b)| slot_count(b)).sum();
    assert!(flagged_slots > plain_slots, "the flag makes slots ({flagged_slots} vs {plain_slots})");
    for f in [super::CB_OBJ_RC_SLOW, super::CB_OBJ_TO_HANDLE, super::CB_HANDLE_OBJ] {
        assert!(flagged.contains(&format!("i32 0, i32 {f}
")), "callback {f} with the flag");
    }
    // 参照を借りて数を足す試験用の道（`CB_HANDLE_OBJ`）は印なしでは出ない（出るのは `dict` の塊の番地を取る所だけ・3-3 の ⅳ）
    let dict_addrs = plain.lines().filter(|l| l.trim_start().starts_with("%_dp") && l.contains("= alloca ptr")).count();
    assert_eq!(plain.matches(&format!("i32 0, i32 {}
", super::CB_HANDLE_OBJ)).count(), dict_addrs, "borrowing a handle without the flag");
}

/// 印つきの IR で、どの関数のどの道でも、番地を入れた置き場は `ret` までに空に戻る（文の並びの終わり・`return`・`break` /
/// `continue`・`block_return`・`finally`・`except` への飛び・誤りで戻る道）。
#[test]
fn every_path_to_ret_releases_owned_slots() {
    let ir = ir_of(EXITS, true);
    let mut with_slots = Vec::new();
    for (sym, body) in functions(&ir) {
        if slot_count(&body) == 0 {
            continue;
        }
        with_slots.push(sym.clone());
        let bad = slots_live_at_ret(&body);
        assert!(bad.is_empty(), "{sym}: slots still hold an address at ret: {bad:?}");
    }
    // 番地を持つ変数のある関数は全部、本体（`_impl`）に置き場がある
    for f in ["fall_through", "loop_exits", "expr_exits", "try_exits", "raise_out", "finally_break", "counted", "match_exit"] {
        assert!(with_slots.iter().any(|s| s == &format!("{f}_impl")), "{f}_impl has slots: {with_slots:?}");
    }
}

/// たどり方そのものの確かめ: 手放さずに戻る道を入れた本体は見つける。
#[test]
fn the_path_check_finds_a_missing_release() {
    let body: Vec<String> = [
        "%_ow1 = alloca ptr, align 8",
        "store ptr null, ptr %_ow1",
        "store ptr %_r1, ptr %_ow1",
        "br i1 %_r2, label %_bb1, label %_bb2",
        "_bb1:",
        "store ptr null, ptr %_ow1",
        "ret i64 0",
        "_bb2:",
        "ret i64 1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(slots_live_at_ret(&body), vec![("_bb2".to_string(), vec!["%_ow1".to_string()])]);
}

/// 参照の数の増減は 1 か所（`emit_rc`）が出す形: 速い道は語を読んで 1 足す / 引く、遅い道はコールバック 140。手放す道の速い道は
/// 数が 2 以上のときだけ（最後の参照はコールバックで放す）。
#[test]
fn reference_counts_change_in_one_shape() {
    let ir = ir_of(EXITS, true);
    let slow = format!("i32 0, i32 {}\n", super::CB_OBJ_RC_SLOW);
    assert!(ir.contains(&slow));
    // 足す道（数 1 以上）と手放す道（数 2 以上）の比べ方
    assert!(ir.lines().any(|l| l.trim().ends_with(", 1") && l.contains("= sub i64")), "the retain check subtracts 1");
    assert!(ir.lines().any(|l| l.trim().ends_with(", 2") && l.contains("= sub i64")), "the release check subtracts 2");
    assert!(ir.contains("monotonic, align 8"), "the count word is read and written as a relaxed atomic");
}

/// 欄へ移す子の生成（object_memory_plan.md 3-10 の ⅰ）: 印なしで、子はアリーナに積まずに作り（`CB_ALLOC_INSTANCE`）、持っている番地を
/// 一時の置き場に持つ。子を作った後・欄へ移す前の誤りで抜ける道（0 除算・呼んだ関数の例外）を含め、どの道でも `ret` までに置き場が
/// 空に戻る。アリーナへ移すのは今までの道だけ（`CB_OBJ_GIVE_HANDLE`）。値として使う生成（`len([P(..)])`）は今までどおり。
#[test]
fn owned_children_are_released_on_every_path() {
    const SRC: &str = "\
class P:
    mut x: float
    mut y: float

class Seg:
    mut a: P
    mut b: P
    mut tag: str

class Wrap:
    mut s: Seg
    mut n: int

fn fail_if(let n: int) -> float:
    if n == 7:
        raise ValueError(\"seven\")
    return float(n)

fn make_seg(let n: int) -> Seg:
    return Seg(P(1.0, 2.0), P(float(10 // n), fail_if(n)), \"t\" + str(n))

fn make_wrap(let n: int) -> Wrap:
    return Wrap(Seg(P(float(n), 0.5), P(0.25, float(100 // n)), \"w\"), n)

fn plain(let n: int) -> int:
    let xs = [P(1.0, float(n))]
    return len(xs)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    // どちらも `return` が生成だけなので本体は `@f_own`（3-10 の ⅳ）で、外の生成もアリーナに積まずに作る（子 + 1）
    for (f, allocs) in [("make_seg_own", 3), ("make_wrap_own", 4)] {
        let b = body(f);
        assert_eq!(calls(&b, super::CB_ALLOC_INSTANCE), allocs, "{f}: children built without the arena");
        assert_eq!(slot_count(&b), allocs, "{f}: one temporary slot per owned construction");
        assert!(calls(&b, super::CB_OBJ_GIVE_HANDLE) >= 1, "{f}: the old path gives children to the arena");
        let bad = slots_live_at_ret(&b);
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
    // 外の生成（`Wrap`）が欄へ移す `Seg` は、残りの欄を番地の版で格納する
    assert_eq!(calls(&body("make_wrap_own"), super::CB_INIT_SLOTS_AT), 1);
    let p = body("plain_impl");
    assert_eq!((calls(&p, super::CB_ALLOC_INSTANCE), slot_count(&p)), (0, 0), "a construction kept as a handle");
}

/// 番地で持つローカル（object_memory_plan.md 3-10 の ⅱ）: 印なしで、`let p = P(..)` / `mut p = P(..)` のうち数のフィールドの読み書き
/// だけに使う変数は、アリーナに積まずに作って名前の置き場に持ち、どの道（文の並びの終わり・`return`・`break` / `continue`・
/// 例外で抜ける道）でも `ret` までに置き場が空に戻る。作りたての値での束縛し直しも番地で作る（3-17）。ほかの形で使う変数（値として
/// 渡す・入れ子の関数が捕まえる・`let` で `__freeze__` を持つクラス）は今までどおりハンドルで持つ。
#[test]
fn addr_locals_are_released_on_every_path() {
    const SRC: &str = "\
class P:
    mut x: float
    mut y: float

class F:
    mut v: float
    fn __freeze__(mut self) -> None:
        self.v = 0.0

fn fail_if(let n: int) -> float:
    if n == 7:
        raise ValueError(\"seven\")
    return float(n)

fn in_loop(let n: int) -> float:
    mut s = 0.0
    for i in range(n):
        let p = P(float(i), 2.0)
        if i == 3:
            continue
        if i == 9:
            break
        s += p.x * p.y
    return s

fn bump(let n: int) -> float:
    mut p = P(1.0, 0.0)
    for i in range(n):
        p.y += p.x
        p.x = fail_if(i)
    if n > 5:
        return p.y
    return p.x + p.y

fn caught(let n: int) -> float:
    try:
        mut p = P(1.0, 2.0)
        p.x = fail_if(n)
        return p.x
    except ValueError:
        return -1.0

fn passed(let n: int) -> float:
    let p = P(1.0, 2.0)
    let q = p
    return q.x

fn rebound(let n: int) -> float:
    mut p = P(1.0, 2.0)
    p = P(3.0, 4.0)
    return p.x

fn hooked(let n: int) -> float:
    let f = F(2.0)
    mut g = F(3.0)
    return f.v + g.v
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    // `rebound` は束縛し直しも番地で作る（3-17）
    for (f, allocs) in [("in_loop_impl", 1), ("bump_impl", 1), ("caught_impl", 1), ("hooked_impl", 1), ("rebound_impl", 2)] {
        let b = body(f);
        assert_eq!(calls(&b, super::CB_ALLOC_INSTANCE), allocs, "{f}: locals built without the arena");
        let bad = slots_live_at_ret(&b);
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
    for f in ["passed_impl"] {
        let b = body(f);
        assert_eq!((calls(&b, super::CB_ALLOC_INSTANCE), slot_count(&b)), (0, 0), "{f}: a local kept as a handle");
    }
}

/// 番地で受け取る `let` 仮引数（object_memory_plan.md 3-10 の ⅲ）: 数のフィールドを読むだけの `let` 仮引数を持つ関数は `_pre` で番地も
/// 受け取り（`_impl` は空の番地で `_pre` を呼ぶ）、呼ぶ側は生成をアリーナに積まずに作って番地を渡し、呼んだ後で放す（呼ばれた側の例外で
/// 抜ける道でも放す）。`let` の番地で持つローカルは置き場の番地を渡す。`mut` の変数・値として使う仮引数は今までどおり。
#[test]
fn addr_params_receive_blocks() {
    const SRC: &str = "\
class P:
    mut x: float
    mut y: float

fn area(let p: P, let s: float) -> float:
    if s < 0.0:
        raise ValueError(\"neg\")
    return p.x * p.y * s

fn keep(let p: P) -> P:
    return p

fn caller(let n: int) -> float:
    mut t = 0.0
    let q = P(2.0, 3.0)
    mut m = P(1.0, 1.0)
    for i in range(n):
        t += area(P(float(i), 2.0), 0.5)
        t += area(q, 1.0)
        t += area(m, float(i) - 3.0)
    return t
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    assert!(fns.iter().any(|(s, _)| s == "area_pre"), "area receives blocks");
    assert!(!fns.iter().any(|(s, _)| s == "keep_pre"), "a parameter used as a value is a handle");
    let impl_body = body("area_impl").join("\n");
    assert!(impl_body.contains("call double @area_pre(") && impl_body.contains("ptr null"), "{impl_body}");
    let c = body("caller_impl");
    let pre_calls = c.iter().filter(|l| l.contains("call double @area_pre(")).count();
    let impl_calls = c.iter().filter(|l| l.contains("call double @area_impl(")).count();
    assert_eq!((pre_calls, impl_calls), (2, 1), "a construction and a let local by address, the mut variable by handle");
    let bad = slots_live_at_ret(&c);
    assert!(bad.is_empty(), "caller: slots still hold an address at ret: {bad:?}");
}

/// 戻り値を持っている番地で返す関数（object_memory_plan.md 3-10 の ⅳ）: `return` が全部 `P(..)` の関数は本体を `@f_own`（`{ ptr, i64 }`）で出し、
/// `_impl` は番地をハンドルにする包み。呼ぶ側の `let p = f(..)` と番地で受け取る仮引数への引数 `f(..)` は `@f_own` を呼び、どの道でも
/// 置き場が空に戻る。共有の値を返しうる関数・`try` を含む関数は今までどおり。
#[test]
fn owned_returns_hand_over_blocks() {
    const SRC: &str = "\
class P:
    mut x: float
    mut y: float

let G = P(0.0, 0.0)

fn mk(let i: int) -> P:
    if i < 0:
        raise ValueError(\"neg\")
    return P(float(i), 2.0)

fn pick(let i: int) -> P:
    if i > 0:
        return P(1.0, 2.0)
    return G

fn tried(let i: int) -> P:
    try:
        return P(1.0, float(i))
    except ValueError:
        return P(0.0, 0.0)

fn area(let p: P, let s: float) -> float:
    return p.x * p.y * s

fn caller(let n: int) -> float:
    mut s = 0.0
    for i in range(n):
        let p = mk(i)
        s += p.x + area(mk(i), 1.0)
        if i == 5:
            break
    return s
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    assert!(fns.iter().any(|(s, _)| s == "mk_own"), "mk returns by address");
    for f in ["pick_own", "tried_own"] {
        assert!(!fns.iter().any(|(s, _)| s == f), "{f}: may return a shared value / has try");
    }
    let impl_body = body("mk_impl").join("\n");
    assert!(impl_body.contains("call { ptr, i64 } @mk_own("), "{impl_body}");
    let c = body("caller_impl");
    let own_calls = c.iter().filter(|l| l.contains("call { ptr, i64 } @mk_own(")).count();
    assert_eq!(own_calls, 2, "a let local and an argument by address");
    for f in ["caller_impl", "mk_own"] {
        let bad = slots_live_at_ret(&body(f));
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
}

/// `list[C]` へ入れる生成（object_memory_plan.md 3-10 の ⅴ）: `xs.append(C(..))` / `x.f.append(C(..))` / `xs.append(f(..))`（`f` は持っている
/// 番地で返す関数）は、アリーナに積まずに作り、番地のままリストへ移す（`CB_LIST_PUSH_OWNED`）。生成の後の誤り（引数の評価・受け手の評価）
/// で抜ける道を含め、どの道でも `ret` までに置き場が空に戻る。要素の型が違うリスト（`list[Any]`）・`__copy__` を持つクラスは今までどおり。
#[test]
fn owned_appends_move_blocks_into_lists() {
    const SRC: &str = "\
class P:
    mut x: float
    mut y: float

class Bag:
    mut items: list[P]
    mut tag: str

class K:
    mut v: float
    fn __copy__(let self) -> K:
        return K(self.v + 1.0)

fn fail_if(let n: int) -> float:
    if n == 7:
        raise ValueError(\"seven\")
    return float(n)

fn mk(let n: int) -> P:
    return P(float(n), 0.5)

fn local_list(let n: int) -> int:
    mut xs: list[P] = []
    mut i = 0
    while i < n:
        xs.append(P(float(i), fail_if(i)))
        xs.append(mk(i))
        i += 1
    return len(xs)

fn slot_list(mut b: Bag, let n: int) -> int:
    b.items.append(P(float(n), fail_if(n)))
    return len(b.items)

fn kept(let n: int) -> int:
    mut ys: list[Any] = []
    ys.append(P(1.0, float(n)))
    mut ks: list[K] = []
    ks.append(K(1.0))
    return len(ys) + len(ks)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    for (f, owned) in [("local_list_impl", 2), ("slot_list_impl", 1)] {
        let b = body(f);
        assert_eq!(calls(&b, super::CB_LIST_PUSH_OWNED), owned, "{f}: owned constructions moved into the list");
        let bad = slots_live_at_ret(&b);
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
    let k = body("kept_impl");
    assert_eq!((calls(&k, super::CB_LIST_PUSH_OWNED), calls(&k, super::CB_ALLOC_INSTANCE)), (0, 0), "kept as handles:\n{k:?}");
}

/// 子の数のフィールド（object_memory_plan.md 3-10 の ⅵ）: `p.c.f` の読み書き・複合代入だけに使う `let` / `mut` のローカルは番地で持ち
/// （`CB_ALLOC_INSTANCE`・名前の置き場）、`p.c.f` だけを読む `let` 仮引数は番地でも受け取る（`_pre` の `%_bpa`）。子を値として使う
/// ローカル・仮引数は今までどおり。どの道でも `ret` までに置き場が空に戻る。
#[test]
fn child_fields_keep_addresses() {
    const SRC: &str = "\
class V:
    mut x: float
    mut y: float

class Node:
    mut name: str
    mut at: V
    mut w: float

fn fail_if(let n: int) -> float:
    if n == 7:
        raise ValueError(\"seven\")
    return float(n)

fn local(let n: int) -> float:
    mut b = Node(\"a\", V(1.0, 2.0), 0.5)
    b.at.x += fail_if(n)
    b.at.y = b.at.x * 2.0
    return b.at.y + b.w

fn reads(let b: Node) -> float:
    return b.at.x + b.at.y

fn as_value(let n: int) -> float:
    let b = Node(\"a\", V(1.0, 2.0), 0.5)
    let v = b.at
    return v.x

fn takes_child(let b: Node) -> V:
    return b.at
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let l = body("local_impl");
    assert_eq!(calls(&l, super::CB_ALLOC_INSTANCE), 2, "the local and its child are built without the arena");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(ir.contains("define internal double @reads_pre(i64 %_h0, ptr %_bpa0)"), "a parameter read through its child");
    assert_eq!(calls(&body("as_value_impl"), super::CB_ALLOC_INSTANCE), 1, "only the child moved into the slot is built owned");
    assert!(!ir.contains("@takes_child_pre("), "a parameter whose child is used as a value");
}

/// `mut` の仮引数（object_memory_plan.md 3-10 の ⅶ）: `p.f` / `p.c.f` の読み書きだけに使う `mut` 仮引数は番地でも受け取り（`_pre` の
/// `%_bpa`）、読み書きのたびに誤りの印を見る（`select`）。呼ぶ側は `mut` の番地で持つローカルの番地を渡す（写さない）。値として使う
/// `mut` 仮引数は今までどおり。
#[test]
fn mut_params_receive_blocks() {
    const SRC: &str = "\
class V:
    mut x: float

class B:
    mut name: str
    mut pos: V
    mut n: int

fn bump(mut b: B, let d: float) -> None:
    b.pos.x += d
    b.n += 1

fn run(let k: int) -> int:
    mut b = B(\"b\", V(0.0), 0)
    bump(b, 1.5)
    bump(b, 2.5)
    return b.n

fn keep(mut b: B) -> B:
    return b
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    assert!(ir.contains("define internal i64 @bump_pre(i64 %_h0, double %_h1, ptr %_bpa0)"), "a mut parameter by address");
    let b = body("bump_pre");
    assert!(b.iter().any(|l| l.contains("select i1") && l.ends_with("ptr null")), "writes look at the pending flag:\n{b:?}");
    let r = body("run_impl");
    let calls: Vec<&String> = r.iter().filter(|l| l.contains("@bump_pre(")).collect();
    assert_eq!(calls.len(), 2, "{r:?}");
    assert!(calls.iter().all(|l| !l.ends_with("ptr null)")), "the mut local's block is passed: {calls:?}");
    let bad = slots_live_at_ret(&r);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(!ir.contains("@keep_pre("), "a mut parameter used as a value");
}

/// メソッドの受け手（object_memory_plan.md 3-10 の ⅷ）: 番地で呼ぶ変種（`_blk`）を持つメソッドの受け手にだけ使うローカル・仮引数は
/// 番地で持ち・受け取り、`_blk` へ塊をそのまま渡す。`_blk` を持たないメソッドの受け手は今までどおり。
#[test]
fn blk_receivers_keep_addresses() {
    const SRC: &str = "\
class V:
    mut x: float
    mut y: float

    fn dot(let self, let k: float) -> float:
        return (self.x + self.y) * k

    fn scale(mut self, let k: float) -> None:
        self.x = self.x * k
        self.y = self.y * k

    fn show(let self) -> str:
        return str(self.x)

fn local(let n: int) -> float:
    mut v = V(float(n), 1.0)
    v.scale(2.0)
    return v.dot(0.5)

fn param(mut v: V, let k: float) -> float:
    v.scale(k)
    return v.dot(1.0)

fn shown(let n: int) -> int:
    let v = V(float(n), 1.0)
    return len(v.show())
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let l = body("local_impl");
    assert_eq!(calls(&l, super::CB_ALLOC_INSTANCE), 1, "the receiver is held by address");
    assert!(l.iter().any(|x| x.contains("@V__scale_blk(")) && l.iter().any(|x| x.contains("@V__dot_blk(")), "{l:?}");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(ir.contains("define internal double @param_pre(i64 %_h0, double %_h1, ptr %_bpa0)"), "a receiver parameter by address");
    assert_eq!(calls(&body("shown_impl"), super::CB_ALLOC_INSTANCE), 0, "a method without `_blk` keeps the handle");
}

/// 作りたての子の格納（object_memory_plan.md 3-10 の ⅸ）: `mut` の番地で持つローカル・番地で受け取る `mut` 仮引数の `p.c = C(..)` は、
/// 子を番地で作って欄へ移し（古い子を手放す）、子の番地を覚えた置き場を新しい子にする。番地で持つ `mut` のローカルを子を差し替える
/// `mut` 仮引数へ渡した後は、その子の置き場を空にする。変数の値の格納・`let` の変数は今までどおり。
#[test]
fn fresh_children_move_into_fields() {
    const SRC: &str = "\
class V:
    mut x: float

class B:
    mut name: str
    mut pos: V
    mut n: int

fn put(mut b: B, let x: float) -> None:
    b.pos = V(x)
    b.n += 1

fn local(let k: int) -> float:
    mut b = B(\"b\", V(0.0), 0)
    let a = b.pos.x
    b.pos = V(float(k))
    put(b, 2.0)
    return a + b.pos.x

fn copied(mut b: B, let v: V) -> None:
    b.pos = v
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    // 管理用の語の借用・共有中の印を見て、古い子を手放す
    let word_check = |b: &[String]| b.iter().any(|l| l.contains("and i64") && l.ends_with(", -281474976710656"));
    assert!(ir.contains("define internal i64 @put_pre(i64 %_h0, double %_h1, ptr %_bpa0)"), "a mut parameter that stores a child");
    let p = body("put_pre");
    assert!(word_check(&p), "{p:?}");
    assert_eq!(calls(&p, super::CB_ALLOC_INSTANCE), 1, "{p:?}");
    assert_eq!(calls(&p, super::CB_OBJ_RC_SLOW), 1, "the old child is released: {p:?}");
    assert_eq!(calls(&p, super::CB_ASSIGN_ATTR_FRESH), 1, "the slow path stores the handle: {p:?}");
    let l = body("local_impl");
    assert!(word_check(&l), "{l:?}");
    assert_eq!(calls(&l, super::CB_ALLOC_INSTANCE), 3, "the local, its first child and the stored child: {l:?}");
    // 子の置き場: 宣言で空・格納で新しい子（速い道）か空・`put` を呼んだ後で空
    let cb: Vec<&String> = l.iter().filter(|x| x.starts_with("store ptr ") && x.contains(", ptr %_cb")).collect();
    assert!(cb.iter().any(|x| !x.starts_with("store ptr null")), "the fast path remembers the new child: {cb:?}");
    let after_put = l.iter().position(|x| x.contains("@put_pre(")).expect("put is called directly");
    assert!(l[after_put..].iter().any(|x| x.starts_with("store ptr null, ptr %_cb")), "the child slot is forgotten after the call");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    // 変数の値の格納（3-10 の ⅺ）: `mut b` は番地で受け取るが、`let v` は凍った写しを作る今までの道（番地で受け取らない）
    assert!(ir.contains("define internal i64 @copied_pre(i64 %_h0, i64 %_h1, ptr %_bpa0)"), "only the mut parameter by address");
    assert_eq!(calls(&body("copied_pre"), super::CB_COPY_FOR_STORE), 0);
}

/// 同じ形の関数を返す `return g(..)`（object_memory_plan.md 3-10 の ⅹ）: `g` も持っている番地で返すなら、`@f_own` は `@g_own` を呼んで番地を
/// そのまま移す（再帰も）。呼ぶ先が持っている番地で返さない関数・ローカルの名前（関数の値）なら番地で返さない。
#[test]
fn returned_calls_hand_over_blocks() {
    const SRC: &str = "\
class P:
    mut x: float

let G = P(0.0)

fn mk(let i: int) -> P:
    return P(float(i))

fn again(let i: int) -> P:
    return mk(i)

fn rec(let n: int) -> P:
    if n <= 0:
        return P(1.0)
    return rec(n - 1)

fn shared(let i: int) -> P:
    return G

fn via_shared(let i: int) -> P:
    return shared(i)

fn local(let i: int) -> P:
    fn mk(let j: int) -> P:
        return G
    return mk(i)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    for f in ["again_own", "rec_own"] {
        assert!(fns.iter().any(|(s, _)| s == f), "{f}: returns a call of a function returning by address");
    }
    for f in ["shared_own", "via_shared_own", "local_own"] {
        assert!(!fns.iter().any(|(s, _)| s == f), "{f}: may return a shared value");
    }
    let a = body("again_own");
    assert!(a.iter().any(|l| l.contains("call { ptr, i64 } @mk_own(")), "{a:?}");
    assert!(!a.iter().any(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_OBJ_GIVE_HANDLE))), "the address is moved, not given to the arena: {a:?}");
    let r = body("rec_own");
    assert!(r.iter().any(|l| l.contains("call { ptr, i64 } @rec_own(")), "{r:?}");
    for f in ["again_own", "rec_own"] {
        let bad = slots_live_at_ret(&body(f));
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
}

/// 変数の値の格納（object_memory_plan.md 3-10 の ⅺ）: `mut` の値の `p.c = q` は `CB_COPY_FOR_STORE` で写しを番地で作って欄へ移す。`let` の値は
/// VM の写しが凍った印も写すので番地で受け取らず、今までの格納（ハンドル）で写す。
#[test]
fn variable_values_are_copied_by_address() {
    const SRC: &str = "\
class V:
    mut x: float

class B:
    mut name: str
    mut pos: V

fn put(mut b: B, mut v: V) -> None:
    b.pos = v

fn keep(mut b: B, let v: V) -> None:
    b.pos = v
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    assert!(ir.contains("define internal i64 @put_pre(i64 %_h0, i64 %_h1, ptr %_bpa0, ptr %_bpa1)"), "both by address");
    let p = body("put_pre");
    assert_eq!(calls(&p, super::CB_COPY_FOR_STORE), 1, "{p:?}");
    assert_eq!(calls(&p, super::CB_OBJ_RC_SLOW), 1, "the old child is released: {p:?}");
    let bad = slots_live_at_ret(&p);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(ir.contains("define internal i64 @keep_pre(i64 %_h0, i64 %_h1, ptr %_bpa0)"), "the let value is not taken by address");
    assert_eq!(calls(&body("keep_pre"), super::CB_COPY_FOR_STORE), 0);
}

/// 戻り値を持っている番地で返すメソッド（object_memory_plan.md 3-10 の ⅻ）: `return C(..)` / `return self.m(..)` だけのメソッドは `_own` を
/// 持ち、受け手のクラスが確かな呼び出し（`self`・注釈の仮引数）の印を付けた所（`let p = x.m(..)` など）は `_own` を呼ぶ。ガードつきの
/// 受け手（注釈から決めたローカル）は今までどおり。
#[test]
fn methods_hand_over_blocks() {
    const SRC: &str = "\
class V:
    mut x: float

    fn scaled(let self, let k: float) -> V:
        return V(self.x * k)

    fn twice(let self) -> V:
        return self.scaled(2.0)

    fn kept(let self) -> V:
        return self

    fn sum(let self, let k: float) -> float:
        let d = self.scaled(k)
        return d.x

fn param(let v: V, let k: float) -> float:
    let w = v.scaled(k)
    return w.x

fn local(let k: float) -> float:
    let a = V(k)
    let c = a.scaled(2.0)
    return c.x
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    for f in ["V__scaled_own", "V__twice_own"] {
        assert!(fns.iter().any(|(s, _)| s == f), "{f}: returns by address");
    }
    assert!(!fns.iter().any(|(s, _)| s == "V__kept_own"), "returns self: not fresh");
    let own_calls = |f: &str| body(f).iter().filter(|l| l.contains("call { ptr, i64 } @V__scaled_own(")).count();
    assert_eq!(own_calls("V__twice_own"), 1, "return self.m(..) moves the address on");
    let sum = fns.iter().find(|(s, _)| s.starts_with("V__sum_") && !s.ends_with("_tl")).map(|(s, _)| s.clone()).expect("sum");
    assert_eq!(own_calls(&sum), 1, "a self call held by a let local");
    let p = fns.iter().find(|(s, _)| s.starts_with("param_") && !s.ends_with("_tl")).map(|(s, _)| s.clone()).expect("param");
    assert_eq!(own_calls(&p), 1, "an annotated parameter's call held by a let local");
    assert_eq!(own_calls("local_impl"), 0, "a guarded receiver keeps the handle path");
    for f in ["V__twice_own", sum.as_str(), p.as_str()] {
        let bad = slots_live_at_ret(&body(f));
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
}

/// メソッドの引数を番地で渡す（object_memory_plan.md 3-10 の ⅻ の残り）: 受け手のクラスが確かな呼び出しで、番地で受け取る仮引数へ渡す
/// `let` のローカルは置き場の番地を `_pre` へ渡す（写さない）。
#[test]
fn method_arguments_pass_blocks() {
    const SRC: &str = "\
class V:
    mut x: float

    fn add(let self, let o: V) -> V:
        return V(self.x + o.x)

fn run(let v: V, let k: float) -> float:
    let w = V(k)
    let s = v.add(w)
    return s.x
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let r = fns.iter().find(|(s, _)| s.starts_with("run_") && !s.ends_with("_tl")).map(|(s, _)| s.clone()).expect("run");
    let b = body(&r);
    let call = b.iter().find(|l| l.contains("@V__add_own(")).unwrap_or_else(|| panic!("add is called by address: {b:?}"));
    assert!(!call.ends_with("ptr null)"), "w's block is passed: {call}");
    // 呼ぶ前に `w` をハンドルにしない（後の `OBJ_TO_HANDLE` は `s.x` の読み出しの外れた道）
    let at = b.iter().position(|l| l.contains("@V__add_own(")).expect("the call");
    assert_eq!(calls(&b[..at], super::CB_OBJ_TO_HANDLE), 0, "w is not turned into a handle before the call: {b:?}");
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
}

/// 欄への格納の右辺がメソッドの呼び出し（object_memory_plan.md 3-10 の ⅻ の残り）: `b.pos = v.add(w)`（`b` は `mut` 仮引数・`v` は注釈の
/// 仮引数）は `b` を番地で受け取り、`@V__add_own` の結果を欄へ移す。数のフィールドへメソッドの結果を書く形は今までどおり番地で受け取る。
#[test]
fn method_results_move_into_fields() {
    const SRC: &str = "\
class V:
    mut x: float

    fn add(let self, let o: V) -> V:
        return V(self.x + o.x)

    fn dot(let self, let o: V) -> float:
        return self.x * o.x

class B:
    mut name: str
    mut pos: V
    mut m: float

fn put(mut b: B, let v: V, let w: V) -> None:
    b.pos = v.add(w)

fn num(mut b: B, let v: V, let w: V) -> None:
    b.m = v.dot(w)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    assert!(ir.contains("define internal i64 @put_pre("), "b by address");
    let p = body("put_pre");
    assert!(p.iter().any(|l| l.contains("call { ptr, i64 } @V__add_own(")), "{p:?}");
    assert!(p.iter().any(|l| l.contains("and i64") && l.ends_with(", -281474976710656")), "the fast store path: {p:?}");
    let bad = slots_live_at_ret(&p);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(ir.contains("define internal i64 @num_pre("), "a number field written from a method result keeps b by address");
}

/// 番地で持つ数の `list` のローカル（object_memory_plan.md 3-11 の ⅰ）: `mut xs: list[float] = []` は `CB_ALLOC_LIST` で番地として作り、
/// `append`・`len`・添字・`for` は置き場を欄の番地として 3-3 の道とインラインの関数で行う（ハンドルの道は外れた道だけ）。どの道でも置き場を
/// 手放す。値として使う形（`f(xs)`）は今までどおり。
#[test]
fn number_lists_are_held_by_address() {
    const SRC: &str = "\
fn build(let n: int) -> float:
    mut xs: list[float] = []
    for i in range(n):
        xs.append(float(i))
    mut s = 0.0
    for e in xs:
        s += e
    xs[0] += 1.0
    return s + xs[0] + float(len(xs))

fn take(let ys: list[float]) -> int:
    return len(ys)

fn passed(let n: int) -> int:
    mut xs: list[float] = []
    xs.append(1.0)
    return take(xs)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let b = body("build_impl");
    assert_eq!(calls(&b, super::CB_ALLOC_LIST), 1, "{b:?}");
    assert_eq!((calls(&b, super::CB_MAKE_SEQ_OF), calls(&b, super::CB_LIST_PUSH_NUM)), (0, 0), "{b:?}");
    for f in ["@_ar_list_push_num(", "@_ar_list_get_num(", "@_ar_list_set_num(", "@_ar_list_len_num("] {
        assert!(b.iter().any(|l| l.contains(f)), "{f}: {b:?}");
    }
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let p = body("passed_impl");
    assert_eq!(calls(&p, super::CB_ALLOC_LIST), 0, "a list used as a value keeps the handle: {p:?}");
}

/// 番地で持つローカルの束縛し直し（object_memory_plan.md 3-17）: `p = C(..)` / `p = f(..)`（作りたてを返す関数）は、`p` を番地で持つ
/// ローカルのまま、新しい番地を置き場へ移して前の番地を手放す（ハンドルの生成・番地からハンドルへの変換をしない）。作りたてでない値で
/// 束縛し直す名前は今までどおり。
#[test]
fn addr_locals_are_rebound_by_address() {
    const SRC: &str = "\
class P:
    mut x: float

let G = P(0.0)

fn mk(let i: int) -> P:
    return P(float(i))

fn shared(let i: int) -> P:
    return G

fn loop_ctor(let n: int) -> float:
    mut p = P(0.0)
    mut s = 0.0
    for i in range(n):
        p = P(float(i))
        s += p.x
    return s

fn loop_call(let n: int) -> float:
    mut p = mk(0)
    mut s = 0.0
    for i in range(n):
        p = mk(i)
        s += p.x
    return s

fn not_fresh(let n: int) -> float:
    mut p = P(0.0)
    p = shared(n)
    return p.x
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let c = body("loop_ctor_impl");
    assert_eq!(calls(&c, super::CB_ALLOC_INSTANCE), 2, "both the declaration and the rebinding build by address: {c:?}");
    assert_eq!(calls(&c, super::CB_OBJ_GIVE_HANDLE), 0, "{c:?}");
    let l = body("loop_call_impl");
    assert_eq!(l.iter().filter(|x| x.contains("call { ptr, i64 } @mk_own(")).count(), 2, "{l:?}");
    assert_eq!((calls(&l, super::CB_OBJ_GIVE_HANDLE), calls(&l, super::CB_INST_BLOCK)), (0, 0), "{l:?}");
    for f in ["loop_ctor_impl", "loop_call_impl"] {
        let bad = slots_live_at_ret(&body(f));
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
    let n = body("not_fresh_impl");
    assert_eq!(calls(&n, super::CB_ALLOC_INSTANCE), 0, "a name rebound to a shared value keeps the handle: {n:?}");
}

/// 番地で受け取る数の `list` の仮引数（object_memory_plan.md 3-11 の ⅱ）: `append`・`len`・添字・`for` だけで使う `list[float]` / `list[int]` の
/// 仮引数は、入口で `CB_HANDLE_OBJ` を 1 回だけ呼んで塊の番地を取り、操作はインラインの関数で行う。値として使う仮引数は今までどおり。
#[test]
fn number_list_params_are_used_by_address() {
    const SRC: &str = "\
fn scale(mut xs: list[float], let k: float) -> float:
    mut i = 0
    while i < len(xs):
        xs[i] *= k
        i += 1
    xs.append(k)
    mut s = 0.0
    for e in xs:
        s += e
    return s

fn take(let ys: list[float]) -> int:
    return len(ys)

fn passes(let ys: list[float]) -> int:
    return take(ys)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    // `mut` の仮引数は呼ぶ側が番地で渡しうるので、本体は `_pre`（3-11 の ⅲ）
    let s = body("scale_pre");
    assert_eq!(calls(&s, super::CB_HANDLE_OBJ), 1, "the block is taken once at the entry: {s:?}");
    for f in ["@_ar_list_push_num(", "@_ar_list_get_num(", "@_ar_list_set_num(", "@_ar_list_len_num("] {
        assert!(s.iter().any(|l| l.contains(f)), "{f}: {s:?}");
    }
    assert_eq!(calls(&s, super::CB_LIST_PUSH_NUM), 0, "{s:?}");
    let t = body("take_impl");
    assert_eq!(calls(&t, super::CB_HANDLE_OBJ), 1, "{t:?}");
    let p = body("passes_impl");
    assert_eq!(calls(&p, super::CB_HANDLE_OBJ), 0, "a parameter used as a value keeps the handle: {p:?}");
}

/// 番地で持つ数の `list` のローカルを `mut` の仮引数へ渡す（object_memory_plan.md 3-11 の ⅲ）: 番地で受け取る `mut` の `list` の仮引数を持つ
/// 自由関数は `_pre` で塊の番地も受け取り（空でなければ `CB_HANDLE_OBJ` を呼ばない）、呼ぶ側は番地で持つローカルの塊とハンドル 0 を渡す
/// （写さない・共有）。`let` の仮引数へ渡すローカルは今までどおりハンドルで持つ。
#[test]
fn number_lists_are_passed_by_address() {
    const SRC: &str = "\
fn grow(mut xs: list[float], let n: int) -> None:
    for i in range(n):
        xs.append(float(i))

fn total(let xs: list[float]) -> float:
    mut s = 0.0
    for e in xs:
        s += e
    return s

fn shared(let n: int) -> int:
    mut xs: list[float] = []
    grow(xs, n)
    return len(xs)

fn read(let n: int) -> float:
    mut xs: list[float] = []
    grow(xs, n)
    return total(xs)
";
    let ir = ir_of(SRC, false);
    assert!(ir.contains("define internal i64 @grow_pre(i64 %_h0, i64 %_h1, ptr %_bpa0)"), "a mut list parameter by address");
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let s = body("shared_impl");
    assert_eq!(calls(&s, super::CB_ALLOC_LIST), 1, "{s:?}");
    assert!(s.iter().any(|l| l.contains("@grow_pre(i64 0, ")), "the block is passed with handle 0: {s:?}");
    let bad = slots_live_at_ret(&s);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let r = body("read_impl");
    assert_eq!(calls(&r, super::CB_ALLOC_LIST), 0, "a local passed to a let parameter keeps the handle: {r:?}");
}

/// 数の `list` の欄を欄の番地で読み書きする（object_memory_plan.md 3-11 の ⅳ）: `len(x.f)` / `x.f[i]` / `x.f[i] = v` / `x.f[i] op= v` は欄の番地から
/// インラインの関数で行う。添字が何かを起こしうる（呼び出し）なら今までの道。インラインの関数の後では、変数の塊の置き場を空にする確かめを
/// 出さない（何も呼ばず誤りも積まない）。
#[test]
fn number_list_fields_are_used_by_address() {
    const SRC: &str = "\
class T:
    mut ns: list[int]
    mut xs: list[float]

    fn size(let self) -> int:
        return len(self.ns) + len(self.xs)

    fn at(let self, let i: int) -> float:
        return self.xs[i - 1]

    fn put(mut self, let i: int, let v: int) -> None:
        self.ns[i] = v
        self.ns[0] += v

    fn k(let self) -> int:
        return 0

    fn by_call(let self) -> int:
        return self.ns[self.k()]
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let count = |b: &[String], f: &str| b.iter().filter(|l| l.contains(f)).count();
    let s = body("T__size_pre");
    assert_eq!(count(&s, "@_ar_list_len_num("), 2, "{s:?}");
    let a = body("T__at_pre");
    assert_eq!(count(&a, "@_ar_list_get_num("), 1, "{a:?}");
    let p = body("T__put_pre");
    assert_eq!((count(&p, "@_ar_list_set_num("), count(&p, "@_ar_list_get_num(")), (2, 1), "{p:?}");
    let c = body("T__by_call_pre");
    assert_eq!(count(&c, "@_ar_list_get_num("), 0, "an index that may run code keeps the old path: {c:?}");
    // インラインの関数の直後に誤りの印を見ない
    for b in [&s, &a, &p] {
        for (i, l) in b.iter().enumerate() {
            if l.contains("call ") && l.contains("@_ar_list_") {
                assert!(!b[i + 1].contains("%_pfk"), "no pending check after an inline list helper: {b:?}");
            }
        }
    }
}

/// インスタンスの並び（`list[C]`）の欄を番地で読み書きする（object_memory_plan.md 3-11 の ⅴ）: `len(x.f)` は `@_ar_list_len_obj`、
/// `x.f[i].a` / `x.f[i].a = v` は `@_ar_list_get_obj` で要素の塊を取って直接読み書きする。添字に呼び出しがあれば今までの道。
#[test]
fn instance_list_fields_are_used_by_address() {
    const SRC: &str = "\
class P:
    mut x: float

class B:
    mut ps: list[P]

    fn size(let self) -> int:
        return len(self.ps)

    fn first_x(let self, let i: int) -> float:
        return self.ps[i].x

    fn put(mut self, let i: int, let v: float) -> None:
        self.ps[i].x = v

    fn k(let self) -> int:
        return 0

    fn by_call(let self) -> float:
        return self.ps[self.k()].x
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let count = |b: &[String], f: &str| b.iter().filter(|l| l.contains(f)).count();
    assert_eq!(count(&body("B__size_pre"), "@_ar_list_len_obj("), 1);
    assert_eq!(count(&body("B__first_x_pre"), "@_ar_list_get_obj("), 1);
    assert_eq!(count(&body("B__put_pre"), "@_ar_list_get_obj("), 1);
    assert_eq!(count(&body("B__by_call_pre"), "@_ar_list_get_obj("), 0, "an index that may run code keeps the old path");
}

/// 作りたてのインスタンスを `list[C]` の欄へ足す（object_memory_plan.md 3-11 の ⅵ）: 作りたての値が何も共有しないクラス（継承が無く既定値が
/// リテラルだけ）なら、まず `@_ar_list_push_obj` で容量の内に直接書き、書けなければ field 146。継承を持つクラスはコールバックだけ。
#[test]
fn owned_instances_are_appended_in_place() {
    const SRC: &str = "\
trait T:
    mut w: int

class Q:
    mut v: int

class R(T):
    mut v: int

class Pile:
    mut qs: list[Q]
    mut rs: list[R]

    fn add_q(mut self, let i: int) -> None:
        self.qs.append(Q(i))

    fn add_r(mut self, let i: int) -> None:
        self.rs.append(R(i, i))
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let count = |b: &[String], f: &str| b.iter().filter(|l| l.contains(f)).count();
    let q = body("Pile__add_q_pre");
    assert_eq!(count(&q, "@_ar_list_push_obj("), 1, "{q:?}");
    assert_eq!(count(&q, &format!("i32 0, i32 {}", super::CB_LIST_PUSH_OWNED)), 1, "the callback stays for a full or shared run");
    let r = body("Pile__add_r_pre");
    assert_eq!(count(&r, "@_ar_list_push_obj("), 0, "{r:?}");
}

/// 番地で持つインスタンスの並びのローカル（object_memory_plan.md 3-11 の ⅶ）: `mut xs: list[C] = []` は `CB_ALLOC_LIST` で作って名前の置き場に
/// 持ち、`append(C(..))` は容量の内なら直接書き、`len` / `xs[i].a` / `for` は置き場を欄の番地として使う。ほかの関数へ渡すローカルは今までどおり。
#[test]
fn instance_list_locals_are_held_by_address() {
    const SRC: &str = "\
class P:
    mut x: float

fn build(let n: int) -> float:
    mut xs: list[P] = []
    for i in range(n):
        xs.append(P(float(i)))
    mut s = 0.0
    for p in xs:
        s += p.x
    return s + xs[0].x + float(len(xs))

fn keep(let ys: list[P]) -> int:
    return 0

fn passes(let n: int) -> int:
    mut xs: list[P] = []
    xs.append(P(1.0))
    return keep(xs)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let count = |b: &[String], f: &str| b.iter().filter(|l| l.contains(f)).count();
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let b = body("build_impl");
    assert_eq!(calls(&b, super::CB_ALLOC_LIST), 1, "{b:?}");
    assert_eq!(
        (count(&b, "@_ar_list_push_obj("), count(&b, "@_ar_list_get_obj("), count(&b, "@_ar_list_len_obj(")),
        (1, 1, 1),
        "{b:?}"
    );
    assert_eq!(calls(&b, super::CB_ITER_BEGIN_PINNED_AT), 1, "the loop enters with the slot: {b:?}");
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let p = body("passes_impl");
    assert_eq!(calls(&p, super::CB_ALLOC_LIST), 0, "a local passed to a let parameter keeps the handle: {p:?}");
}

/// 要素のメソッドを要素の塊で呼ぶ（object_memory_plan.md 3-11 の ⅸ）: `x.f[i].m(..)` の `m` が番地で呼ぶ変種を持ち、結果が数か使わない値なら、
/// `@_ar_list_get_obj` で取った要素の塊を `@C__m_blk` へ渡す。結果がハンドルのメソッドは今までの道。
#[test]
fn element_methods_are_called_by_address() {
    const SRC: &str = "\
class C:
    mut n: int

    fn bump(mut self, let d: int) -> int:
        self.n += d
        return self.n

class S:
    mut cs: list[C]

    fn go(mut self, let i: int) -> int:
        return self.cs[i].bump(1)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let g = body("S__go_pre");
    assert_eq!(g.iter().filter(|l| l.contains("@_ar_list_get_obj(")).count(), 1, "{g:?}");
    assert!(g.iter().any(|l| l.contains("call i64 @C__bump_blk(")), "{g:?}");
}

/// 番地で受け取るインスタンスの並びの仮引数（object_memory_plan.md 3-11 の ⅹ）: `list[C]` の仮引数は入口で塊を 1 回だけ取り（`CB_HANDLE_OBJ`）、
/// `mut` の仮引数は `_pre` の `%_bpa{i}` でも受け取る。呼ぶ側は番地で持つ `list[C]` のローカルを塊とハンドル 0 で渡す。
#[test]
fn instance_list_params_are_used_by_address() {
    const SRC: &str = "\
class P:
    mut x: float

fn grow(mut ps: list[P], let n: int) -> int:
    for i in range(n):
        ps.append(P(float(i)))
    return len(ps)

fn first_x(let ps: list[P]) -> float:
    return ps[0].x

fn make(let n: int) -> int:
    mut xs: list[P] = []
    return grow(xs, n)
";
    let ir = ir_of(SRC, false);
    assert!(ir.contains("define internal i64 @grow_pre(i64 %_h0, i64 %_h1, ptr %_bpa0)"), "a mut list[C] parameter by address");
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let g = body("grow_pre");
    assert_eq!(calls(&g, super::CB_HANDLE_OBJ), 1, "{g:?}");
    assert!(g.iter().any(|l| l.contains("@_ar_list_push_obj(")) && g.iter().any(|l| l.contains("@_ar_list_len_obj(")), "{g:?}");
    let f = body("first_x_impl");
    assert!(f.iter().any(|l| l.contains("@_ar_list_get_obj(")), "{f:?}");
    let m = body("make_impl");
    assert!(m.iter().any(|l| l.contains("@grow_pre(i64 0, ")), "the local is passed by address: {m:?}");
}

/// 借用の確かめを命令で行う（object_memory_plan.md 3-12・D-1・1-3 の L1）: 直接の読み書きと番地で呼ぶ変種の入口は、塊の語 0（管理用の語）を
/// 読む。書く所（直接の書き込み・`mut self` の受け手）は借用の印（`block::BORROW_BITS`）が倒れていること、読む所は語が負でないことを見て、
/// 外れたら今までのコールバックへ回る。
#[test]
fn borrows_are_checked_inline() {
    use crate::interpreter::value::block;
    const SRC: &str = "\
class V:
    mut x: float

    fn add(mut self, let d: float) -> None:
        self.x = self.x + d

fn poke(mut v: V, let d: float) -> float:
    v.x = d
    return v.x

fn call(mut v: V, let d: float) -> None:
    v.add(d)
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let mask = "and i64 %_r";
    let bits = format!(", {}", block::BORROW_BITS as i64);
    let writes = |b: &[String]| b.iter().filter(|l| l.contains(mask) && l.ends_with(&bits)).count();
    let reads = |b: &[String]| b.iter().filter(|l| l.contains("= icmp sge i64 ") && l.ends_with(", 0")).count();
    let p = body("poke_pre");
    assert!(writes(&p) >= 1, "the direct write checks the borrow bits: {p:?}");
    assert!(reads(&p) >= 1, "the direct read checks the write bit: {p:?}");
    let c = body("call_pre");
    assert!(c.iter().any(|l| l.contains("@V__add_blk(")), "{c:?}");
    assert!(writes(&c) >= 1, "a mut self receiver is checked before the _blk call: {c:?}");
}

/// 番地で持つ `str` のローカル（object_memory_plan.md 3-13 の ⅰ）: 置き場（16 バイト）を作り、`s += ..` / `s = s + ..` は連結を置き場へ書く
/// field 149（部分が定数・数・置き場だけ）で、アリーナに積まない。`len(s)` は `@_ar_text_len`、`return s` は field 151。抜ける所で置き場を
/// 手放す。ループの中で呼び出しの結果を束縛する名前は今までどおりハンドル。
#[test]
fn str_locals_are_held_by_address() {
    const SRC: &str = "\
fn build(let n: int) -> str:
    mut s = \"\"
    mut i = 0
    while i < n:
        s += \"x\" + str(i)
        s = s + \"!\"
        i += 1
    return s + str(len(s))

fn word(let i: int) -> str:
    return \"w\" + str(i)

fn keep(let n: int) -> str:
    mut k = \"\"
    for i in range(n):
        k = word(i)
    return k
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    // `-> str` で最後が値の `return` なので、本体は呼ぶ側の置き場へ書く `@build_str`（3-13 の ⅲ）
    let b = body("build_str");
    assert!(b.iter().any(|l| l.starts_with("%_os") && l.contains("= alloca ptr")), "a one-word slot: {b:?}");
    // 初期化・`s += ..`・`s = s + ..`・`return ..`（呼ぶ側の置き場 `%_rs` へ）
    assert_eq!((calls(&b, super::CB_STR_CONCAT_INTO), calls(&b, super::CB_STR_CONCAT_INTO_H)), (4, 0), "{b:?}");
    assert!(b.iter().any(|l| l.contains("(ptr %_rs, ptr %_text")), "the result is written to the caller's slot: {b:?}");
    assert_eq!(calls(&b, super::CB_STR_CONCAT), 0, "{b:?}");
    assert!(b.iter().any(|l| l.contains("call i64 @_ar_text_len(")), "{b:?}");
    assert!(!b.iter().any(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_COMPACT_MANY))), "nothing is kept at the latch: {b:?}");
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    // `k = word(i)` は `word` が置き場へ書く関数なので、`k` の置き場を `@word_str` に渡す（3-13 の ⅲ）
    let k = body("keep_str");
    assert!(k.iter().any(|l| l.contains("call i64 @word_str(i64 ") && l.contains(", ptr %_os")), "{k:?}");
    assert_eq!(calls(&k, super::CB_STR_CONCAT), 0, "{k:?}");
}

/// 文字を回るループ・リテラルとの比べ（object_memory_plan.md 3-13 の ⅳ）: `for c in s` は入口のコールバックを呼ばずに中身のバイトを読み、
/// `c != "x"` は `@_ar_bytes_eq`、`int(c)` は field 152。`c` を値として使うループは今までどおり。
#[test]
fn str_loops_read_the_bytes() {
    const SRC: &str = "\
fn scan(let s: str) -> int:
    mut t = 0
    for c in s:
        if c != \"x\":
            t += int(c)
    return t

fn values(let s: str) -> list[str]:
    mut xs: list[str] = []
    for c in s:
        xs.append(c)
    return xs
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    // `s` は番地で受け取る `str` の仮引数（3-13 の ⅱ）なので本体は `_pre`
    let s = body("scan_pre");
    assert_eq!((calls(&s, super::CB_ITER_BEGIN), calls(&s, super::CB_MAKE_STR_IC), calls(&s, super::CB_COND_BINOP)), (0, 0, 0), "{s:?}");
    assert!(s.iter().any(|l| l.contains("call i1 @_ar_bytes_eq(")), "{s:?}");
    assert_eq!(calls(&s, super::CB_INT_OF_TEXT), 1, "{s:?}");
    let v = body("values_impl");
    assert_eq!(calls(&v, super::CB_ITER_BEGIN), 1, "a loop using the character as a value keeps the old entry: {v:?}");
}

/// 番地で受け取る `str` の仮引数（object_memory_plan.md 3-13 の ⅱ）: 書き換えない `str` の仮引数は `_pre` で置き場の番地も受け取り、空なら
/// field 153 で借りる。番地で持つ `str` のローカルを渡す呼び出しは置き場の番地とハンドル 0 を渡す。返す・ほかの関数へ渡す仮引数は今までどおり。
#[test]
fn str_params_are_used_by_address() {
    const SRC: &str = "\
fn size(let s: str) -> int:
    return len(s) + len(s + \"!\")

fn same(let s: str) -> str:
    return s

fn caller(let n: int) -> int:
    mut s = \"\"
    for i in range(n):
        s += \"x\"
    return size(s)
";
    let ir = ir_of(SRC, false);
    assert!(ir.contains("define internal i64 @size_pre(i64 %_h0, ptr %_bpa0)"), "a str parameter by address");
    assert!(!ir.contains("@same_pre("), "a returned parameter keeps the handle");
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let z = body("size_pre");
    assert_eq!(calls(&z, super::CB_STR_BORROW), 1, "{z:?}");
    assert!(z.iter().any(|l| l.contains("call i64 @_ar_text_len(")), "{z:?}");
    let c = body("caller_impl");
    assert!(c.iter().any(|l| l.contains("@size_pre(i64 0, ptr %_os")), "the slot is passed: {c:?}");
    assert_eq!(calls(&c, super::CB_STR_SLOT_HANDLE), 0, "{c:?}");
}

/// `str` を呼ぶ側の置き場へ書く関数（object_memory_plan.md 3-13 の ⅲ）: 本体は `@f_str(.., ptr %_rs)` で、`return` の値を `%_rs` へ書いて
/// 印 -7 を返す。`@f_impl` は一時の置き場へ書かせて field 154 でアリーナへ移す包み。番地で持つローカルの束縛し直し `k = word(i)` と
/// `return word(i)` は置き場の番地をそのまま渡す。終わりまで来うる関数・値の無い `return`・`try` を持つ関数は外す。
#[test]
fn str_returns_write_to_the_callers_slot() {
    const SRC: &str = "\
fn word(let i: int) -> str:
    return \"w\" + str(i)

fn pick(let i: int) -> str:
    if i < 0:
        raise ValueError(\"neg\")
    return word(i)

fn last(let n: int) -> str:
    mut k = \"\"
    for i in range(n):
        k = word(i)
    return k

fn maybe(let b: bool) -> str:
    if b:
        return \"yes\"

fn bare(let b: bool) -> str:
    if b:
        return
    return \"x\"

fn guarded(let i: int) -> str:
    try:
        return word(i)
    except ValueError:
        return \"e\"
";
    let ir = ir_of(SRC, false);
    for f in ["word", "pick", "last"] {
        assert!(ir.contains(&format!("define internal i64 @{f}_str(i64 %_h0, ptr %_rs)")), "{f} writes to the caller's slot");
    }
    for f in ["maybe", "bare", "guarded"] {
        assert!(!ir.contains(&format!("@{f}_str(")), "{f} keeps the handle");
    }
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let w = body("word_str");
    assert_eq!((calls(&w, super::CB_STR_CONCAT_INTO), calls(&w, super::CB_STR_CONCAT)), (1, 0), "{w:?}");
    assert!(w.iter().any(|l| l.contains("(ptr %_rs, ptr %_text")) && w.iter().any(|l| l == "ret i64 -7"), "{w:?}");
    let wi = body("word_impl");
    assert!(wi.iter().any(|l| l.contains("call i64 @word_str(i64 %_h0, ptr %_rs)")), "{wi:?}");
    assert_eq!(calls(&wi, super::CB_STR_SLOT_GIVE), 1, "the wrapper moves the value to the arena: {wi:?}");
    let p = body("pick_str");
    assert!(p.iter().any(|l| l.contains("call i64 @word_str(i64 ") && l.ends_with(", ptr %_rs)")), "delegated: {p:?}");
    let l = body("last_str");
    assert!(l.iter().any(|x| x.contains("call i64 @word_str(i64 ") && x.contains(", ptr %_os")), "the local's slot: {l:?}");
    assert_eq!(calls(&l, super::CB_COMPACT_MANY), 0, "nothing is kept at the latch: {l:?}");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
}

/// 生成の引数へ番地で渡す `list` のローカル（object_memory_plan.md 3-7 の ③）: このモジュールのクラスの生成の引数にしか使わない
/// `mut tr: list[float] = []` は `CB_ALLOC_LIST` で番地として作り、番地へ書く欄を持つ生成（`CB_INIT_SLOTS`）へは塊の番地のまま
/// （`ArArg` の種類 3）渡す（`CB_MAKE_SEQ_OF` も `CB_OBJ_TO_HANDLE` も呼ばない）。番地へ書く欄の無いクラスの生成（今までの道）へは、
/// 塊の番地からハンドルを作って渡す。
#[test]
fn list_locals_are_passed_to_constructions_by_address() {
    const SRC: &str = "\
class T:
    mut name: str
    mut xs: list[float]
    mut hits: int

class L:
    mut xs: list[float]

fn slot(let n: int) -> int:
    mut tr: list[float] = []
    tr.append(1.0)
    let t = T(\"a\", tr, n)
    return t.hits

fn rest(let n: int) -> int:
    mut tr: list[float] = []
    tr.append(1.0)
    let l = L(tr)
    return n
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let s = body("slot_impl");
    assert_eq!((calls(&s, super::CB_ALLOC_LIST), calls(&s, super::CB_MAKE_SEQ_OF)), (1, 0), "{s:?}");
    // `let t` は番地で持つローカル（アリーナに積まずに作る `CB_INIT_SLOTS_AT`）
    assert_eq!(calls(&s, super::CB_INIT_SLOTS) + calls(&s, super::CB_INIT_SLOTS_AT), 1, "{s:?}");
    assert!(s.iter().any(|l| l.contains("store i64 3, ptr")), "the block is passed as kind 3: {s:?}");
    // 番地へ書く道は番地のまま。`list` のハンドルを作るのは外れた道（`CB_CONSTRUCT_ARGS`）の 1 か所だけ
    let list_kind = crate::interpreter::value::owned_addr::HeapKind::List.code();
    let list_handles = |b: &[String]| b.iter().filter(|l| l.starts_with("%_r") && l.contains("call i64 (ptr, i32)") && l.ends_with(&format!(", i32 {list_kind})"))).count();
    assert_eq!(list_handles(&s), 1, "{s:?}");
    let bad = slots_live_at_ret(&s);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let r = body("rest_impl");
    assert_eq!((calls(&r, super::CB_ALLOC_LIST), calls(&r, super::CB_MAKE_SEQ_OF)), (1, 0), "{r:?}");
    assert_eq!((calls(&r, super::CB_INIT_SLOTS) + calls(&r, super::CB_INIT_SLOTS_AT), list_handles(&r)), (0, 1), "{r:?}");
    assert!(!r.iter().any(|l| l.contains("store i64 3, ptr")), "{r:?}");
}
