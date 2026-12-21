// llvm_codegen/owned_tests/instances.rs — ポインタで持つインスタンスの受け渡しの単体テスト（object_memory_plan.md 3-10・3-12・3-17）。
//
// ポインタで受け取る仮引数・持っているポインタで返す戻り値・`list` へ移す生成・子のスロット・`mut` 仮引数・`_blk` のレシーバ・メソッドのポインタの受け渡し。
// 経路をたどる道具（[`super::slots_live_at_ret`] など）は `owned_tests/mod.rs`。

use super::*;

/// ポインタで受け取る `let` 仮引数（object_memory_plan.md 3-10 の ⅲ）: 数のフィールドを読むだけの `let` 仮引数を持つ関数は `_pre` でポインタも
/// 受け取り（`_impl` は空のポインタで `_pre` を呼ぶ）、呼ぶ側は生成をアリーナに積まずに作ってポインタを渡し、呼んだ後で放す（呼ばれた側の例外で
/// 抜ける経路でも放す）。`let` のポインタで持つローカルは領域のポインタを渡す。`mut` の変数・値として使う仮引数は今までどおり。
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
    // 値として使う仮引数はポインタで受け取らない（入口の先読みのためのブロックは受け取る: `%_bpb0`・object_memory_plan.md 3-24 の ⅲ）
    assert!(ir.contains("define internal { i64, i64 } @keep_pre(i64 %_h0, ptr %_bpb0)"), "a parameter used as a value is a handle");
    let impl_body = body("area_impl").join("\n");
    assert!(impl_body.contains("call { i64, double } @area_pre(") && impl_body.contains("ptr null"), "{impl_body}");
    let c = body("caller_impl");
    let pre_calls = c.iter().filter(|l| l.contains("call { i64, double } @area_pre(")).count();
    let impl_calls = c.iter().filter(|l| l.contains("call { i64, double } @area_impl(")).count();
    assert_eq!((pre_calls, impl_calls), (2, 1), "a construction and a let local by address, the mut variable by handle");
    let bad = slots_live_at_ret(&c);
    assert!(bad.is_empty(), "caller: slots still hold an address at ret: {bad:?}");
}

/// 戻り値を持っているポインタで返す関数（object_memory_plan.md 3-10 の ⅳ）: `return` が全部 `P(..)` の関数は本体を `@f_own`（`{ ptr, i64 }`）で出し、
/// `_impl` はポインタをハンドルにする包み。呼ぶ側の `let p = f(..)` とポインタで受け取る仮引数への引数 `f(..)` は `@f_own` を呼び、どの経路でも
/// 領域が空に戻る。共有の値を返しうる関数・`try` を含む関数は今までどおり。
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
    assert!(impl_body.contains("call { i64, { ptr, i64 } } @mk_own("), "{impl_body}");
    let c = body("caller_impl");
    let own_calls = c.iter().filter(|l| l.contains("call { i64, { ptr, i64 } } @mk_own(")).count();
    assert_eq!(own_calls, 2, "a let local and an argument by address");
    for f in ["caller_impl", "mk_own"] {
        let bad = slots_live_at_ret(&body(f));
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
}

/// `list[C]` へ入れる生成（object_memory_plan.md 3-10 の ⅴ）: `xs.append(C(..))` / `x.f.append(C(..))` / `xs.append(f(..))`（`f` は持っている
/// ポインタで返す関数）は、アリーナに積まずに作り、ポインタのままリストへ移す（`CB_LIST_PUSH_OWNED`）。生成の後のエラー（引数の評価・レシーバの評価）
/// で抜ける経路を含め、どの経路でも `ret` までに領域が空に戻る。要素の型が違うリスト（`list[Any]`）・`__copy__` を持つクラスは今までどおり。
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
    // `slot_list` の `b` はブロックも受け取る仮引数なので本体は `_pre`（object_memory_plan.md 3-24 の ⅲ）
    for (f, owned) in [("local_list_impl", 2), ("slot_list_pre", 1)] {
        let b = body(f);
        assert_eq!(calls(&b, super::super::CB_LIST_PUSH_OWNED), owned, "{f}: owned constructions moved into the list");
        let bad = slots_live_at_ret(&b);
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
    let k = body("kept_impl");
    assert_eq!((calls(&k, super::super::CB_LIST_PUSH_OWNED), calls(&k, super::super::CB_ALLOC_INSTANCE)), (0, 0), "kept as handles:\n{k:?}");
}

/// 子の数のフィールド（object_memory_plan.md 3-10 の ⅵ）: `p.c.f` の読み書き・複合代入だけに使う `let` / `mut` のローカルはポインタで持ち
/// （`CB_ALLOC_INSTANCE`・名前の領域）、`p.c.f` だけを読む `let` 仮引数はポインタでも受け取る（`_pre` の `%_bpa`）。子を値として使う
/// ローカル・仮引数は今までどおり。どの経路でも `ret` までに領域が空に戻る。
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
    assert_eq!(calls(&l, super::super::CB_ALLOC_INSTANCE), 2, "the local and its child are built without the arena");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(ir.contains("define internal { i64, double } @reads_pre(i64 %_h0, ptr %_bpa0)"), "a parameter read through its child");
    assert_eq!(calls(&body("as_value_impl"), super::super::CB_ALLOC_INSTANCE), 1, "only the child moved into the slot is built owned");
    assert!(!ir.contains("@takes_child_pre("), "a parameter whose child is used as a value");
}

/// `mut` の仮引数（object_memory_plan.md 3-10 の ⅶ）: `p.f` / `p.c.f` の読み書きだけに使う `mut` 仮引数はポインタでも受け取り（`_pre` の
/// `%_bpa`）、読み書きのたびにエラーのフラグを見る（`select`）。呼ぶ側は `mut` のポインタで持つローカルのポインタを渡す（写さない）。値として使う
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
    assert!(ir.contains("define internal { i64, i64 } @bump_pre(i64 %_h0, double %_h1, ptr %_bpa0)"), "a mut parameter by address");
    let b = body("bump_pre");
    assert!(b.iter().any(|l| l == "store ptr %_r5, ptr %_ip_b"), "the block starts the variable's slot:\n{b:?}");
    assert!(!b.iter().any(|l| l.contains("load atomic i32")), "writes do not look at the thread's error flag:\n{b:?}");
    let r = body("run_impl");
    let calls: Vec<&String> = r.iter().filter(|l| l.contains("@bump_pre(")).collect();
    assert_eq!(calls.len(), 2, "{r:?}");
    assert!(calls.iter().all(|l| !l.ends_with("ptr null)")), "the mut local's block is passed: {calls:?}");
    let bad = slots_live_at_ret(&r);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(!ir.contains("@keep_pre("), "a mut parameter used as a value");
}

/// メソッドのレシーバ（object_memory_plan.md 3-10 の ⅷ）: ポインタで呼ぶ変種（`_blk`）を持つメソッドのレシーバにだけ使うローカル・仮引数は
/// ポインタで持ち・受け取り、`_blk` へブロックをそのまま渡す。`_blk` を持たないメソッドのレシーバは今までどおり。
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
    assert_eq!(calls(&l, super::super::CB_ALLOC_INSTANCE), 1, "the receiver is held by address");
    assert!(l.iter().any(|x| x.contains("@V__scale_blk(")) && l.iter().any(|x| x.contains("@V__dot_blk(")), "{l:?}");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(ir.contains("define internal { i64, double } @param_pre(i64 %_h0, double %_h1, ptr %_bpa0)"), "a receiver parameter by address");
    assert_eq!(calls(&body("shown_impl"), super::super::CB_ALLOC_INSTANCE), 0, "a method without `_blk` keeps the handle");
}

/// 作りたての子の格納（object_memory_plan.md 3-10 の ⅸ）: `mut` のポインタで持つローカル・ポインタで受け取る `mut` 仮引数の `p.c = C(..)` は、
/// 子をポインタで作ってスロットへ移し（古い子を手放す）、子のポインタを覚えた領域を新しい子にする。ポインタで持つ `mut` のローカルを子を差し替える
/// `mut` 仮引数へ渡した後は、その子の領域を空にする。変数の値の格納・`let` の変数は今までどおり。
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
    // 管理用の 8 バイトの借用・共有中のフラグを見て、古い子を手放す
    let word_check = |b: &[String]| b.iter().any(|l| l.contains("and i64") && l.ends_with(", -281474976710656"));
    assert!(ir.contains("define internal { i64, i64 } @put_pre(i64 %_h0, double %_h1, ptr %_bpa0)"), "a mut parameter that stores a child");
    let p = body("put_pre");
    assert!(word_check(&p), "{p:?}");
    assert_eq!(calls(&p, super::super::CB_ALLOC_INSTANCE), 1, "{p:?}");
    // 古い子を手放す低速パスは `@_ar_inst_drop`（object_memory_plan.md 3-23 の ⅲ）
    let drops = |b: &[String]| b.iter().filter(|l| l.contains("call void @_ar_inst_drop(")).count();
    // 古い子の 1 つと、子を持ったまま格納の経路が失敗して抜ける 2 つ（4-3 の ⅰ）
    assert_eq!((drops(&p), calls(&p, super::super::CB_OBJ_RC_SLOW)), (3, 0), "the old child is released: {p:?}");
    assert_eq!(calls(&p, super::super::CB_ASSIGN_ATTR_FRESH), 1, "the slow path stores the handle: {p:?}");
    let l = body("local_impl");
    assert!(word_check(&l), "{l:?}");
    assert_eq!(calls(&l, super::super::CB_ALLOC_INSTANCE), 3, "the local, its first child and the stored child: {l:?}");
    // 子の領域: 宣言で空・格納で新しい子（高速パス）か空・`put` を呼んだ後で空
    let cb: Vec<&String> = l.iter().filter(|x| x.starts_with("store ptr ") && x.contains(", ptr %_cb")).collect();
    assert!(cb.iter().any(|x| !x.starts_with("store ptr null")), "the fast path remembers the new child: {cb:?}");
    let after_put = l.iter().position(|x| x.contains("@put_pre(")).expect("put is called directly");
    assert!(l[after_put..].iter().any(|x| x.starts_with("store ptr null, ptr %_cb")), "the child slot is forgotten after the call");
    let bad = slots_live_at_ret(&l);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    // 変数の値の格納（3-10 の ⅺ）: `mut b` はポインタで受け取るが、`let v` は凍ったコピーを作る従来の経路（ポインタで受け取らない）
    // `let v` はブロックだけ受け取る（ハンドルは今までどおり・`%_bpb1`・object_memory_plan.md 3-24 の ⅲ）
    assert!(ir.contains("define internal { i64, i64 } @copied_pre(i64 %_h0, i64 %_h1, ptr %_bpa0, ptr %_bpb1)"), "only the mut parameter by address: {:?}", ir.lines().find(|l| l.contains("@copied_pre(i")));
    assert_eq!(calls(&body("copied_pre"), super::super::CB_COPY_FOR_STORE), 0);
}

/// 同じ形の関数を返す `return g(..)`（object_memory_plan.md 3-10 の ⅹ）: `g` も持っているポインタで返すなら、`@f_own` は `@g_own` を呼んでポインタを
/// そのまま移す（再帰も）。呼ぶ先が持っているポインタで返さない関数・ローカルの名前（関数の値）ならポインタで返さない。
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
    assert!(a.iter().any(|l| l.contains("call { i64, { ptr, i64 } } @mk_own(")), "{a:?}");
    assert!(!a.iter().any(|l| l.ends_with(&format!("i32 0, i32 {}", super::super::CB_OBJ_GIVE_HANDLE))), "the address is moved, not given to the arena: {a:?}");
    let r = body("rec_own");
    assert!(r.iter().any(|l| l.contains("call { i64, { ptr, i64 } } @rec_own(")), "{r:?}");
    for f in ["again_own", "rec_own"] {
        let bad = slots_live_at_ret(&body(f));
        assert!(bad.is_empty(), "{f}: slots still hold an address at ret: {bad:?}");
    }
}

/// 変数の値の格納（object_memory_plan.md 3-10 の ⅺ）: `mut` の値の `p.c = q` は `CB_COPY_FOR_STORE` でコピーをポインタで作ってスロットへ移す。`let` の値は
/// VM のコピーが凍ったフラグも写すのでポインタで受け取らず、今までの格納（ハンドル）で写す。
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
    assert!(ir.contains("define internal { i64, i64 } @put_pre(i64 %_h0, i64 %_h1, ptr %_bpa0, ptr %_bpa1)"), "both by address");
    let p = body("put_pre");
    assert_eq!(calls(&p, super::super::CB_COPY_FOR_STORE), 1, "{p:?}");
    // 古い子を手放す低速パスは `@_ar_inst_drop`（object_memory_plan.md 3-23 の ⅲ）
    let drops = p.iter().filter(|l| l.contains("call void @_ar_inst_drop(")).count();
    // 古い子の 1 つと、子を持ったまま格納の経路が失敗して抜ける 2 つ（4-3 の ⅰ）
    assert_eq!((drops, calls(&p, super::super::CB_OBJ_RC_SLOW)), (3, 0), "the old child is released: {p:?}");
    let bad = slots_live_at_ret(&p);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    // `let v` はブロックだけ受け取る（`%_bpb1`・3-24 の ⅲ）
    assert!(ir.contains("define internal { i64, i64 } @keep_pre(i64 %_h0, i64 %_h1, ptr %_bpa0, ptr %_bpb1)"), "the let value is not taken by address: {:?}", ir.lines().find(|l| l.contains("@keep_pre(i")));
    assert_eq!(calls(&body("keep_pre"), super::super::CB_COPY_FOR_STORE), 0);
}

/// 戻り値を持っているポインタで返すメソッド（object_memory_plan.md 3-10 の ⅻ）: `return C(..)` / `return self.m(..)` だけのメソッドは `_own` を
/// 持ち、レシーバのクラスが確かな呼び出し（`self`・注釈の仮引数）のフラグを付けた所（`let p = x.m(..)` など）は `_own` を呼ぶ。ガードつきの
/// レシーバ（注釈から決めたローカル）は今までどおり。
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
    let own_calls = |f: &str| body(f).iter().filter(|l| l.contains("call { i64, { ptr, i64 } } @V__scaled_own(")).count();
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

/// メソッドの引数をポインタで渡す（object_memory_plan.md 3-10 の ⅻ の残り）: レシーバのクラスが確かな呼び出しで、ポインタで受け取る仮引数へ渡す
/// `let` のローカルは領域のポインタを `_pre` へ渡す（写さない）。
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
    // 呼ぶ前に `w` をハンドルにしない（後の `OBJ_TO_HANDLE` は `s.x` の読み出しの外れたときの経路）
    let at = b.iter().position(|l| l.contains("@V__add_own(")).expect("the call");
    assert_eq!(calls(&b[..at], super::super::CB_OBJ_TO_HANDLE), 0, "w is not turned into a handle before the call: {b:?}");
    let bad = slots_live_at_ret(&b);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
}

/// スロットへの格納の右辺がメソッドの呼び出し（object_memory_plan.md 3-10 の ⅻ の残り）: `b.pos = v.add(w)`（`b` は `mut` 仮引数・`v` は注釈の
/// 仮引数）は `b` をポインタで受け取り、`@V__add_own` の結果をスロットへ移す。数のフィールドへメソッドの結果を書く形は今までどおりポインタで受け取る。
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
    assert!(ir.contains("define internal { i64, i64 } @put_pre("), "b by address");
    let p = body("put_pre");
    assert!(p.iter().any(|l| l.contains("call { i64, { ptr, i64 } } @V__add_own(")), "{p:?}");
    assert!(p.iter().any(|l| l.contains("and i64") && l.ends_with(", -281474976710656")), "the fast store path: {p:?}");
    let bad = slots_live_at_ret(&p);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
    assert!(ir.contains("define internal { i64, i64 } @num_pre("), "a number field written from a method result keeps b by address");
}


/// 持っているポインタで返す本体が自分で巻き戻す（object_memory_plan.md 3-14 の ⅴ）: エラーの経路でだけ積む `make` の `@make_own` は、全部の戻りで
/// 結果のハンドルを残して巻き戻し（`@_ar_lazy_rewind_own`）、呼ぶ側は保存点を取らず、ループの「この反復で積んだ」のフラグをポインタが null のときだけ
/// 立てる。どの経路でも積む `make_text` はやめて、今までどおり呼ぶ前にフラグを立てる。
#[test]
fn owned_returns_rewind_themselves() {
    const SRC: &str = "\
class P:
    mut x: float
    mut n: int

fn make(let i: int) -> P:
    if i < 0:
        raise ValueError(\"neg \" + str(i))
    return P(float(i), i % 7)

fn make_text(let i: int) -> P:
    return P(float(i), len(str(i)))

fn swap(let n: int) -> float:
    mut p = P(0.0, 0)
    mut s = 0.0
    for i in range(n):
        p = make(i)
        s += p.x
        p = make_text(i)
        s += p.x
    return s
";
    let ir = ir_of(SRC, false);
    let fns = functions(&ir);
    let body = |name: &str| fns.iter().find(|(s, _)| s == name).map(|(_, b)| b.clone()).unwrap_or_else(|| panic!("no {name}"));
    let mk = body("make_own");
    let rets = mk.iter().filter(|l| l.starts_with("ret { i64, { ptr, i64 } } ")).count();
    let kept = mk.iter().filter(|l| l.contains("call { ptr, i64 } @_ar_lazy_rewind_own(ptr %_fsr, ")).count();
    assert!(rets > 0 && kept == rets, "every return rewinds keeping the result: {mk:?}");
    assert!(!body("make_text_own").iter().any(|l| l.contains("%_fsr")), "a body pushing on every path gives up");
    let s = body("swap_impl");
    let at = |f: &str| s.iter().position(|l| l.contains(&format!("@{f}_own("))).unwrap_or_else(|| panic!("{f} is called: {s:?}"));
    let (m, t) = (at("make"), at("make_text"));
    // 呼ぶ直前の行: `make` はフラグを立てない（呼んだ後で null かを `or` する）、`make_text` は今までどおり立てる
    assert!(!s[m - 1].starts_with("store i8 1, ptr %_ld"), "make: {:?}", &s[m - 2..m + 1]);
    assert!(s[m + 1..m + 6].iter().any(|l| l.contains("icmp eq ptr ") && l.ends_with(", null")), "make: the mark follows the address: {:?}", &s[m..m + 6]);
    assert!(s[t - 1].starts_with("store i8 1, ptr %_ld"), "make_text: {:?}", &s[t - 2..t + 1]);
    let bad = slots_live_at_ret(&s);
    assert!(bad.is_empty(), "slots still hold an address at ret: {bad:?}");
}
