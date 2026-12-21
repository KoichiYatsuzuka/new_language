// llvm_codegen/owned_tests/lists_strs.rs — ポインタで持つ `list` と `str` の単体テスト（object_memory_plan.md 3-7・3-11・3-13）。
//
// 数の `list` とインスタンスの `list` のローカル・仮引数・スロット、借用の確かめ、`str` のローカル・ループ・仮引数・戻り値、生成の引数へ渡す `list`。
// 経路をたどる道具（[`super::slots_live_at_ret`] など）は `owned_tests/mod.rs`。

use super::*;

/// 本体 `b` の、数の配列の空の `list` を生成コードの `@_ar_list_new` で作る呼び出しの数（`CB_ALLOC_LIST` はその関数の中だけ・
/// object_memory_plan.md 3-23 の ⅴ）。
fn list_news(b: &[String]) -> usize {
    b.iter().filter(|l| l.contains("call ptr @_ar_list_new(i64 ")).count()
}

/// ポインタで持つ数の `list` のローカル（object_memory_plan.md 3-11 の ⅰ）: `mut xs: list[float] = []` は `CB_ALLOC_LIST` でポインタとして作り、
/// `append`・`len`・添字・`for` は領域をスロットのポインタとして 3-3 の経路とインラインの関数で行う（ハンドルの経路は外れたときの経路だけ）。どの経路でも領域を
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
    assert_eq!(list_news(&b), 1, "{b:?}");
    assert_eq!((calls(&b, super::super::CB_MAKE_SEQ_OF), calls(&b, super::super::CB_LIST_PUSH_NUM)), (0, 0), "{b:?}");
    for f in ["@_ar_list_push_num(", "@_ar_list_get_num(", "@_ar_list_set_num(", "@_ar_list_len_num("] {
        assert!(b.iter().any(|l| l.contains(f)), "{f}: {b:?}");
    }
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let p = body("passed_impl");
    assert_eq!((calls(&p, super::super::CB_ALLOC_LIST) + list_news(&p)), 0, "a list used as a value keeps the handle: {p:?}");
}

/// ポインタで持つローカルの束縛し直し（object_memory_plan.md 3-17）: `p = C(..)` / `p = f(..)`（作りたてを返す関数）は、`p` をポインタで持つ
/// ローカルのまま、新しいポインタを領域へ移して前のポインタを手放す（ハンドルの生成・ポインタからハンドルへの変換をしない）。作りたてでない値で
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
    assert_eq!(calls(&c, super::super::CB_ALLOC_INSTANCE), 2, "both the declaration and the rebinding build by address: {c:?}");
    assert_eq!(calls(&c, super::super::CB_OBJ_GIVE_HANDLE), 0, "{c:?}");
    let l = body("loop_call_impl");
    assert_eq!(l.iter().filter(|x| x.contains("call { i64, { ptr, i64 } } @mk_own(")).count(), 2, "{l:?}");
    assert_eq!((calls(&l, super::super::CB_OBJ_GIVE_HANDLE), calls(&l, super::super::CB_INST_BLOCK)), (0, 0), "{l:?}");
    for f in ["loop_ctor_impl", "loop_call_impl"] {
        let bad = slots_live_at_ret(&body(f));
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
    let n = body("not_fresh_impl");
    assert_eq!(calls(&n, super::super::CB_ALLOC_INSTANCE), 0, "a name rebound to a shared value keeps the handle: {n:?}");
}

/// ポインタで受け取る数の `list` の仮引数（object_memory_plan.md 3-11 の ⅱ）: `append`・`len`・添字・`for` だけで使う `list[float]` / `list[int]` の
/// 仮引数は、入口で `CB_HANDLE_OBJ` を 1 回だけ呼んでブロックのポインタを取り、操作はインラインの関数で行う。値として使う仮引数は今までどおり。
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
    // `mut` の仮引数は呼ぶ側がポインタで渡しうるので、本体は `_pre`（3-11 の ⅲ）
    let s = body("scale_pre");
    assert_eq!(calls(&s, super::super::CB_HANDLE_OBJ), 1, "the block is taken once at the entry: {s:?}");
    for f in ["@_ar_list_push_num(", "@_ar_list_get_num(", "@_ar_list_set_num(", "@_ar_list_len_num("] {
        assert!(s.iter().any(|l| l.contains(f)), "{f}: {s:?}");
    }
    assert_eq!(calls(&s, super::super::CB_LIST_PUSH_NUM), 0, "{s:?}");
    let t = body("take_impl");
    assert_eq!(calls(&t, super::super::CB_HANDLE_OBJ), 1, "{t:?}");
    let p = body("passes_impl");
    assert_eq!(calls(&p, super::super::CB_HANDLE_OBJ), 0, "a parameter used as a value keeps the handle: {p:?}");
}

/// ポインタで持つ数の `list` のローカルを `mut` の仮引数へ渡す（object_memory_plan.md 3-11 の ⅲ）: ポインタで受け取る `mut` の `list` の仮引数を持つ
/// 自由関数は `_pre` でブロックのポインタも受け取り（空でなければ `CB_HANDLE_OBJ` を呼ばない）、呼ぶ側はポインタで持つローカルのブロックとハンドル 0 を渡す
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
    assert!(ir.contains("define internal { i64, i64 } @grow_pre(i64 %_h0, i64 %_h1, ptr %_bpa0)"), "a mut list parameter by address");
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let s = body("shared_impl");
    assert_eq!(list_news(&s), 1, "{s:?}");
    assert!(s.iter().any(|l| l.contains("@grow_pre(i64 0, ")), "the block is passed with handle 0: {s:?}");
    let bad = slots_live_at_ret(&s);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let r = body("read_impl");
    assert_eq!((calls(&r, super::super::CB_ALLOC_LIST) + list_news(&r)), 0, "a local passed to a let parameter keeps the handle: {r:?}");
}

/// 数の `list` のスロットをスロットのポインタで読み書きする（object_memory_plan.md 3-11 の ⅳ）: `len(x.f)` / `x.f[i]` / `x.f[i] = v` / `x.f[i] op= v` はスロットのポインタから
/// インラインの関数で行う。添字が何かを起こしうる（呼び出し）なら従来の経路。インラインの関数の後では、変数のブロックの領域を空にする確かめを
/// 出さない（何も呼ばずエラーも積まない）。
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
    // インラインの関数の直後にエラーのフラグを見ない
    for b in [&s, &a, &p] {
        for (i, l) in b.iter().enumerate() {
            if l.contains("call ") && l.contains("@_ar_list_") {
                assert!(!b[i + 1].contains("%_pfk"), "no pending check after an inline list helper: {b:?}");
            }
        }
    }
}

/// インスタンスの配列（`list[C]`）のスロットをポインタで読み書きする（object_memory_plan.md 3-11 の ⅴ）: `len(x.f)` は `@_ar_list_len_obj`、
/// `x.f[i].a` / `x.f[i].a = v` は `@_ar_list_get_obj` で要素のブロックを取って直接読み書きする。添字に呼び出しがあれば従来の経路。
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

/// 作りたてのインスタンスを `list[C]` のスロットへ足す（object_memory_plan.md 3-11 の ⅵ）: 作りたての値が何も共有しないクラス（継承が無く既定値が
/// リテラルだけ）なら、まず `@_ar_list_push_obj` で容量の内に直接書き、書けなければ `list_push_owned`。継承を持つクラスはコールバックだけ。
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
    assert_eq!(count(&q, &format!("i32 0, i32 {}", super::super::CB_LIST_PUSH_OWNED)), 1, "the callback stays for a full or shared run");
    let r = body("Pile__add_r_pre");
    assert_eq!(count(&r, "@_ar_list_push_obj("), 0, "{r:?}");
}

/// ポインタで持つインスタンスの配列のローカル（object_memory_plan.md 3-11 の ⅶ）: `mut xs: list[C] = []` は `CB_ALLOC_LIST` で作って名前の領域に
/// 持ち、`append(C(..))` は容量の内なら直接書き、`len` / `xs[i].a` / `for` は領域をスロットのポインタとして使う。ほかの関数へ渡すローカルは今までどおり。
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
    assert_eq!(calls(&b, super::super::CB_ALLOC_LIST), 1, "{b:?}");
    assert_eq!(
        (count(&b, "@_ar_list_push_obj("), count(&b, "@_ar_list_get_obj("), count(&b, "@_ar_list_len_obj(")),
        (1, 1, 1),
        "{b:?}"
    );
    assert_eq!(calls(&b, super::super::CB_ITER_BEGIN_PINNED_AT), 1, "the loop enters with the slot: {b:?}");
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let p = body("passes_impl");
    assert_eq!(calls(&p, super::super::CB_ALLOC_LIST), 0, "a local passed to a let parameter keeps the handle: {p:?}");
}

/// 要素のメソッドを要素のブロックで呼ぶ（object_memory_plan.md 3-11 の ⅸ）: `x.f[i].m(..)` の `m` がポインタで呼ぶ変種を持ち、結果が数か使わない値なら、
/// `@_ar_list_get_obj` で取った要素のブロックを `@C__m_blk` へ渡す。結果がハンドルのメソッドは従来の経路。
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
    assert!(g.iter().any(|l| l.contains("call { i64, i64 } @C__bump_blk(")), "{g:?}");
}

/// ポインタで受け取るインスタンスの配列の仮引数（object_memory_plan.md 3-11 の ⅹ）: `list[C]` の仮引数は入口でブロックを 1 回だけ取り（`CB_HANDLE_OBJ`）、
/// `mut` の仮引数は `_pre` の `%_bpa{i}` でも受け取る。呼ぶ側はポインタで持つ `list[C]` のローカルをブロックとハンドル 0 で渡す。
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
    assert!(ir.contains("define internal { i64, i64 } @grow_pre(i64 %_h0, i64 %_h1, ptr %_bpa0)"), "a mut list[C] parameter by address");
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let g = body("grow_pre");
    assert_eq!(calls(&g, super::super::CB_HANDLE_OBJ), 1, "{g:?}");
    assert!(g.iter().any(|l| l.contains("@_ar_list_push_obj(")) && g.iter().any(|l| l.contains("@_ar_list_len_obj(")), "{g:?}");
    let f = body("first_x_impl");
    assert!(f.iter().any(|l| l.contains("@_ar_list_get_obj(")), "{f:?}");
    let m = body("make_impl");
    assert!(m.iter().any(|l| l.contains("@grow_pre(i64 0, ")), "the local is passed by address: {m:?}");
}

/// 借用の確かめを命令で行う（object_memory_plan.md 3-12・D-1・1-3 の L1）: 直接の読み書きとポインタで呼ぶ変種の入口は、ブロックのバイト 0〜7（管理用の 8 バイト）を
/// 読む。書く所（直接の書き込み・`mut self` のレシーバ）は借用のフラグ（`block::BORROW_BITS`）が倒れていること、読む所は管理用の 8 バイトが負でないことを見て、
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

/// ポインタで持つ `str` のローカル（object_memory_plan.md 3-13 の ⅰ）: 領域（16 バイト）を作り、`s += ..` / `s = s + ..` は連結を領域へ書く
/// `str_concat_into`（部分が定数・数・領域だけ）で、アリーナに積まない。`len(s)` は `@_ar_text_len`、`return s` は `str_slot_handle`。抜ける所で領域を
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
    // `-> str` で最後が値の `return` なので、本体は呼ぶ側の領域へ書く `@build_str`（3-13 の ⅲ）
    let b = body("build_str");
    assert!(b.iter().any(|l| l.starts_with("%_os") && l.contains("= alloca ptr")), "a one-word slot: {b:?}");
    // `s += ..`・`s = s + ..`・`return ..`（呼ぶ側の領域 `%_rs` へ）。リテラルの初期化は箇所ごとのボックスを置く（3-21 の ⅹ）
    assert_eq!((b.iter().filter(|l| l.contains("call void @_ar_concat_into(")).count(), calls(&b, super::super::CB_STR_CONCAT_INTO_H)), (3, 0), "{b:?}");
    assert_eq!(b.iter().filter(|l| l.contains("call void @_ar_str_lit_into(")).count(), 1, "{b:?}");
    assert!(b.iter().any(|l| l.contains("(ptr %_rs, ptr %_text")), "the result is written to the caller's slot: {b:?}");
    assert_eq!(calls(&b, super::super::CB_STR_CONCAT), 0, "{b:?}");
    assert!(b.iter().any(|l| l.contains("call i64 @_ar_text_len(")), "{b:?}");
    assert!(!b.iter().any(|l| l.ends_with(&format!("i32 0, i32 {}", super::super::CB_COMPACT_MANY))), "nothing is kept at the latch: {b:?}");
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    // `k = word(i)` は `word` が領域へ書く関数なので、`k` の領域を `@word_str` に渡す（3-13 の ⅲ）
    let k = body("keep_str");
    assert!(k.iter().any(|l| l.contains("call { i64, i64 } @word_str(i64 ") && l.contains(", ptr %_os")), "{k:?}");
    assert_eq!(calls(&k, super::super::CB_STR_CONCAT), 0, "{k:?}");
}

/// 文字を回るループ・リテラルとの比べ（object_memory_plan.md 3-13 の ⅳ）: `for c in s` は入口のコールバックを呼ばずに中身のバイトを読み、
/// `c != "x"` は `@_ar_bytes_eq`、`int(c)` は `int_of_text`。`c` を値として使うループは今までどおり。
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
    // `s` はポインタで受け取る `str` の仮引数（3-13 の ⅱ）なので本体は `_pre`
    let s = body("scan_pre");
    assert_eq!((calls(&s, super::super::CB_ITER_BEGIN), calls(&s, super::super::CB_MAKE_STR_IC), calls(&s, super::super::CB_COND_BINOP)), (0, 0, 0), "{s:?}");
    assert!(s.iter().any(|l| l.contains("call i1 @_ar_bytes_eq(")), "{s:?}");
    // `int(c)` は機械語の `@_ar_int_of_text`（読めないときだけ実行時の表・3-22 の ⅲ）
    assert_eq!((s.iter().filter(|l| l.contains("call i64 @_ar_int_of_text(")).count(), calls(&s, super::super::CB_INT_OF_TEXT)), (1, 0), "{s:?}");
    let v = body("values_impl");
    assert_eq!(calls(&v, super::super::CB_ITER_BEGIN), 1, "a loop using the character as a value keeps the old entry: {v:?}");
}

/// ポインタで受け取る `str` の仮引数（object_memory_plan.md 3-13 の ⅱ）: 書き換えない `str` の仮引数は `_pre` で領域のポインタも受け取り、空なら
/// `str_borrow` で借りる。ポインタで持つ `str` のローカルを渡す呼び出しは領域のポインタとハンドル 0 を渡す。返す・ほかの関数へ渡す仮引数は今までどおり。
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
    assert!(ir.contains("define internal { i64, i64 } @size_pre(i64 %_h0, ptr %_bpa0)"), "a str parameter by address");
    assert!(!ir.contains("@same_pre("), "a returned parameter keeps the handle");
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let z = body("size_pre");
    assert_eq!(calls(&z, super::super::CB_STR_BORROW), 1, "{z:?}");
    assert!(z.iter().any(|l| l.contains("call i64 @_ar_text_len(")), "{z:?}");
    let c = body("caller_impl");
    assert!(c.iter().any(|l| l.contains("@size_pre(i64 0, ptr %_os")), "the slot is passed: {c:?}");
    assert_eq!(calls(&c, super::super::CB_STR_SLOT_HANDLE), 0, "{c:?}");
}

/// `str` を呼ぶ側の領域へ書く関数（object_memory_plan.md 3-13 の ⅲ）: 本体は `@f_str(.., ptr %_rs)` で、`return` の値を `%_rs` へ書いて
/// フラグ -7 を返す。`@f_impl` は一時領域へ書かせて `str_slot_give` でアリーナへ移す包み。ポインタで持つローカルの束縛し直し `k = word(i)` と
/// `return word(i)` は領域のポインタをそのまま渡す。終わりまで来うる関数・値の無い `return`・`try` を持つ関数は外す。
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

fn maybe(let b: bool) -> Option[str]:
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
        assert!(ir.contains(&format!("define internal {{ i64, i64 }} @{f}_str(i64 %_h0, ptr %_rs)")), "{f} writes to the caller's slot");
    }
    for f in ["maybe", "bare", "guarded"] {
        assert!(!ir.contains(&format!("@{f}_str(")), "{f} keeps the handle");
    }
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let w = body("word_str");
    assert_eq!((w.iter().filter(|l| l.contains("call void @_ar_concat_into(")).count(), calls(&w, super::super::CB_STR_CONCAT)), (1, 0), "{w:?}");
    assert!(w.iter().any(|l| l.contains("(ptr %_rs, ptr %_text")) && w.iter().any(|l| l.ends_with(", i64 -7, 1")), "{w:?}");
    let wi = body("word_impl");
    assert!(wi.iter().any(|l| l.contains("call { i64, i64 } @word_str(i64 %_h0, ptr %_rs)")), "{wi:?}");
    assert_eq!(calls(&wi, super::super::CB_STR_SLOT_GIVE), 1, "the wrapper moves the value to the arena: {wi:?}");
    let p = body("pick_str");
    assert!(p.iter().any(|l| l.contains("call { i64, i64 } @word_str(i64 ") && l.ends_with(", ptr %_rs)")), "delegated: {p:?}");
    let l = body("last_str");
    assert!(l.iter().any(|x| x.contains("call { i64, i64 } @word_str(i64 ") && x.contains(", ptr %_os")), "the local's slot: {l:?}");
    assert_eq!(calls(&l, super::super::CB_COMPACT_MANY), 0, "nothing is kept at the latch: {l:?}");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
}

/// 生成の引数へポインタで渡す `list` のローカル（object_memory_plan.md 3-7 の ③・3-14 の ⅲ）: このモジュールのクラスの生成の引数にしか使わない
/// `mut tr: list[float] = []` は `CB_ALLOC_LIST` でポインタとして作り、同じ要素の `list` のスロットへは `CB_COPY_NUM_LIST` でブロックのポインタからコピーを作って
/// スロットへ入れる（`CB_MAKE_SEQ_OF` も `CB_OBJ_TO_HANDLE` も呼ばない）。`str` のスロットへ入る連結は一時領域へ作ってスロットへ移す（`CB_STR_CONCAT` を
/// 呼ばない）。ほかの引数（リテラルの `str`）は `CB_INIT_SLOTS_AT` が入れる（`list` は種類 3 のまま並べ、写したスロットは飛ばす）。外れたときの経路
/// （従来の経路）だけ、ブロックのポインタからハンドルを作り、領域の `str` をアリーナへ移す。
#[test]
fn list_locals_are_passed_to_constructions_by_address() {
    const SRC: &str = "class T:
    mut name: str
    mut xs: list[float]
    mut hits: int

class L:
    mut xs: list[float]

class A:
    mut name: str
    mut xs: Any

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

fn moved(let n: int) -> int:
    mut tr: list[float] = []
    tr.append(1.0)
    let t = T(\"s\" + str(n), tr, n)
    return t.hits

fn any_field(let n: int) -> int:
    mut tr: list[float] = []
    tr.append(1.0)
    let a = A(\"a\", tr)
    return n
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let calls = |b: &[String], f: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {f}"))).count();
    let init_slots = |b: &[String]| calls(b, super::super::CB_INIT_SLOTS) + calls(b, super::super::CB_INIT_SLOTS_AT);
    let list_kind = crate::interpreter::value::owned_addr::HeapKind::List.code();
    let list_handles = |b: &[String]| b.iter().filter(|l| l.starts_with("%_r") && l.contains("call i64 (ptr, i32)") && l.ends_with(&format!(", i32 {list_kind})"))).count();
    let s = body("slot_impl");
    assert_eq!((list_news(&s), calls(&s, super::super::CB_MAKE_SEQ_OF)), (1, 0), "{s:?}");
    // `let t` はポインタで持つローカル（アリーナに積まずに作る）。リテラルの `str` は箇所ごとのボックスを領域へ置いてスロットへ（3-21 の ⅺ）、`list` は
    // 写してポインタへ
    assert_eq!((init_slots(&s), calls(&s, super::super::CB_COPY_NUM_LIST), s.iter().filter(|l| l.contains("call void @_ar_str_lit_into(")).count()), (0, 1, 1), "{s:?}");
    // `list` のハンドルを作るのは外れたときの経路（`CB_CONSTRUCT_ARGS`）の 1 か所だけ
    assert_eq!(list_handles(&s), 1, "{s:?}");
    // タグ付きのスロット（`Any`）へ入る `list` は残りの引数で、`CB_INIT_SLOTS` へブロックのポインタのまま渡す（種類 3）
    let a = body("any_field_impl");
    assert_eq!((init_slots(&a), calls(&a, super::super::CB_COPY_NUM_LIST)), (1, 0), "{a:?}");
    assert!(a.iter().any(|l| l.contains("store i64 3, ptr")), "the block is passed as kind 3: {a:?}");
    let bad = slots_live_at_ret(&s);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    let r = body("rest_impl");
    assert_eq!((list_news(&r), calls(&r, super::super::CB_MAKE_SEQ_OF)), (1, 0), "{r:?}");
    assert_eq!((init_slots(&r), calls(&r, super::super::CB_COPY_NUM_LIST), list_handles(&r)), (0, 1, 1), "{r:?}");
    assert!(!r.iter().any(|l| l.contains("store i64 3, ptr")), "{r:?}");
    let m = body("moved_impl");
    assert_eq!((calls(&m, super::super::CB_STR_CONCAT), m.iter().filter(|l| l.contains("call void @_ar_concat_into(")).count()), (0, 1), "{m:?}");
    assert_eq!((init_slots(&m), calls(&m, super::super::CB_COPY_NUM_LIST)), (0, 1), "{m:?}");
    // 領域の `str` はスロットへ移すと空にし、外れたときの経路ではアリーナへ移す
    assert_eq!(calls(&m, super::super::CB_STR_SLOT_GIVE), 1, "{m:?}");
    assert!(m.iter().any(|l| l.starts_with("store ptr null, ptr %_os")), "the slot is emptied after the move: {m:?}");
    let bad = slots_live_at_ret(&m);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
}
