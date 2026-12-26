// llvm_codegen/owned_tests/mod.rs — 持っているポインタの後始末の経路の単体テスト（object_memory_plan.md 3-9・`owned.rs`）。
//
// 試験用のフラグつきで生成した IR の制御の流れを、関数ごとにたどって確かめる（[`slots_live_at_ret`]）: 領域（`%_owN`）へポインタを
// 入れた後、`ret` に着くまでのどの経路でも、領域が空（`store ptr null`）に戻っていること。経路ごとの手放し忘れはここで落ちる。
// 実行して数が合うか（2 回の手放し・数え違い）は `scripts/obj_census.ps1 -OwnedTest` が見る。
//
// ファイル（2026-12-09 に 1 つのファイルから分けた）:
// - このファイル: IR をたどる道具（`ir_of` / `functions` / `blocks` / `successors` / `slots_live_at_ret` / `slot_count`）と、
//   後始末の経路そのもののテスト（抜ける経路・例外・子・ポインタで持つローカル）
// - `instances.rs`: ポインタで持つインスタンスの受け渡し（仮引数・戻り値・`list` へ移す・子のスロット・メソッド）
// - `lists_strs.rs`: ポインタで持つ `list` と `str`（ローカル・仮引数・スロット・借用・生成の引数）
// - `overwritten.rs`: `x = C(.., x)` の `x` の今の値を、写さずに生成へ渡すフラグ（`overwritten_args.rs`）

mod instances;
mod lists_strs;
mod overwritten;

use std::collections::{HashMap, HashSet};

use super::generate_llvm_module_with;
use crate::lexer::Lexer;
use crate::parser::Parser;

/// `src` を解決して、試験用のフラグ `owned_test` で生成した IR。
fn ir_of(src: &str, owned_test: bool) -> String {
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    // 実行時の表のエントリを引く行は通し番号の `%ArCallbacks` の行に読み替える（`flat_cb_ir`・3-18）
    super::flat_cb_ir(&generate_llvm_module_with(&stmts, &annotations, owned_test, "", super::Target::HOST, &mut Vec::new()).expect("eligible functions").0)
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

/// 本体の区画: 名前 → 命令の配列（最初の区画は `entry`）。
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
    term.split("label %").skip(1).map(|s| s.split([',', ' ', ']']).next().unwrap_or("").to_string()).collect()
}

/// 関数の本体で、領域にポインタを入れたまま `ret` に着く経路があれば、その `ret` の区画と領域（無ければ空）。
/// 経路は区画と「ポインタを入れている領域の集まり」の組でたどる（条件は見ない＝どちらへも進める）。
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
        // `gen` の中断: 既定の先は止まって戻るだけ（変数はフレームに残る）。再開（0）と、途中で捨てる（1）をたどる
        let suspends = term.starts_with("switch i8 ") && term.contains(", label %_gend [");
        assert!(suspends || term.starts_with("br "), "unexpected terminator `{term}` in {label}");
        for s in successors(term).into_iter().skip(usize::from(suspends)) {
            todo.push((s, live.clone()));
        }
    }
    bad
}

/// 領域の数（入口の `alloca ptr`）。
fn slot_count(body: &[String]) -> usize {
    body.iter().filter(|l| l.starts_with("%_ow") && l.contains("= alloca ptr")).count()
}

/// いろいろな経路で抜ける関数（gate/ffi/test_modules/owned_exit_paths_module.ar と同じ形）。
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

/// フラグなしでは領域もコールバック（`obj_rc_slow`〜`handle_obj`）も出さない（生成 IR はフラグを入れる前と同じ・`compare_native_ir.ps1`）。
#[test]
fn no_owned_slots_without_the_test_flag() {
    // フラグなしの領域は、アリーナに積まずに作る生成（`CB_ALLOC_INSTANCE`）か、戻り値を持っているポインタで返す関数の呼び出し（`@f_own`）を
    // 持つ関数（3-10）にだけ現れる。試験用のフラグは、そのほかの関数にも領域と参照カウントのコールバックを足す
    let plain = ir_of(EXITS, false);
    let alloc = format!("i32 0, i32 {}", super::CB_ALLOC_INSTANCE);
    let mut plain_slots = 0;
    for (sym, body) in functions(&plain) {
        let n = slot_count(&body);
        plain_slots += n;
        if n > 0 {
            let owned = body.iter().any(|l| l.ends_with(&alloc) || l.contains("{ ptr, i64 } } @"));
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
    // 参照を借りて数を足す試験用の経路（`CB_HANDLE_OBJ`）はフラグなしでは出ない（出るのは `dict` のブロックのポインタを取る所・3-3 の ⅳ と、
    // `raise <値>` が例外のインスタンスのポインタを実行時の表へ渡す所〔送出の箇所の定数 1 つごと〕・3-20 の ⅷ だけ）
    let dict_addrs = plain.lines().filter(|l| l.trim_start().starts_with("%_dp") && l.contains("= alloca ptr")).count();
    // 送出の箇所（`@_rsN`）だけ。エラースタックの枠の箇所（`@_fsN`・4-2 の ⅰ）は同じ形の定数だがポインタを借りない
    let raise_sites = plain.lines().filter(|l| l.starts_with("@_rs") && l.contains("constant { ptr, i64, i64, i64, ptr, i64 } {")).count();
    assert_eq!(plain.matches(&format!("i32 0, i32 {}
", super::CB_HANDLE_OBJ)).count(), dict_addrs + raise_sites, "borrowing a handle without the flag");
}

/// フラグつきの IR で、どの関数のどの経路でも、ポインタを入れた領域は `ret` までに空に戻る（文の配列の終わり・`return`・`break` /
/// `continue`・`block_return`・`finally`・`except` への飛び・エラーで戻る経路）。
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
    // ポインタを持つ変数のある関数は全部、本体（`_impl`・`gen` は `_gen`）に領域がある
    for f in ["fall_through", "loop_exits", "expr_exits", "try_exits", "raise_out", "finally_break", "counted", "match_exit"] {
        assert!(with_slots.iter().any(|s| s == &format!("{f}_impl") || s == &format!("{f}_gen")), "{f} has slots: {with_slots:?}");
    }
}

/// たどり方そのものの確かめ: 手放さずに戻る経路を入れた本体は見つける。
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

/// 参照カウントの増減は 1 か所（`emit_rc`）が出す形: 高速パスは管理用の 8 バイトを読んで 1 足す / 引く、低速パスはコールバック 140。手放す経路の高速パスは
/// 数が 2 以上のときだけ（最後の参照はコールバックで放す）。
#[test]
fn reference_counts_change_in_one_shape() {
    let ir = ir_of(EXITS, true);
    let slow = format!("i32 0, i32 {}\n", super::CB_OBJ_RC_SLOW);
    assert!(ir.contains(&slow));
    // 足す経路（数 1 以上）と手放す経路（数 2 以上）の比べ方
    assert!(ir.lines().any(|l| l.trim().ends_with(", 1") && l.contains("= sub i64")), "the retain check subtracts 1");
    assert!(ir.lines().any(|l| l.trim().ends_with(", 2") && l.contains("= sub i64")), "the release check subtracts 2");
    assert!(ir.contains("monotonic, align 8"), "the count word is read and written as a relaxed atomic");
}

/// スロットへ移す子の生成（object_memory_plan.md 3-10 の ⅰ）: フラグなしで、子はアリーナに積まずに作り（`CB_ALLOC_INSTANCE`）、持っているポインタを
/// 一時領域に持つ。子を作った後・スロットへ移す前のエラーで抜ける経路（0 除算・呼んだ関数の例外）を含め、どの経路でも `ret` までに領域が
/// 空に戻る。アリーナへ移すのは従来の経路だけ（`CB_OBJ_GIVE_HANDLE`）。値として使う生成（`len([P(..)])`）は今までどおり。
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
    // 外の生成（`Wrap`）がスロットへ移す `Seg` は、子とリテラルの `str`（箇所ごとのボックス・3-21 の ⅺ）をポインタで書き、残りのスロットは無い
    assert_eq!(calls(&body("make_wrap_own"), super::CB_INIT_SLOTS_AT), 0);
    assert_eq!(body("make_wrap_own").iter().filter(|l| l.contains("call void @_ar_str_lit_into(")).count(), 1);
    let p = body("plain_impl");
    assert_eq!((calls(&p, super::CB_ALLOC_INSTANCE), slot_count(&p)), (0, 0), "a construction kept as a handle");
}

/// ポインタで持つローカル（object_memory_plan.md 3-10 の ⅱ）: フラグなしで、`let p = P(..)` / `mut p = P(..)` のうち数のフィールドの読み書き
/// だけに使う変数は、アリーナに積まずに作って名前の領域に持ち、どの経路（文の配列の終わり・`return`・`break` / `continue`・
/// 例外で抜ける経路）でも `ret` までに領域が空に戻る。作りたての値での束縛し直しもポインタで作る（3-17）。ほかの形で使う変数（値として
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
    // `rebound` は束縛し直しもポインタで作る（3-17）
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

