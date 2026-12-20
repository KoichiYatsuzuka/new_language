// llvm_codegen/dict_inline.rs — `dict` の表を生成コードが引く（object_memory_plan.md 3-3 の ⅳ）。
//
// `dict[int | str, int | float]` の、関数の中で束縛し直さない名前（仮引数・宣言が 1 つだけのローカル・入れ子の関数に現れない）は、
// 束縛した所（仮引数は入口）で `CB_HANDLE_OBJ`（3-15 の Bridge）を 1 回呼んでブロックのポインタを領域 `%_dpN` に持つ（借りたポインタ: 名前のハンドルが
// 生かす・手放さない）。次の形はそのポインタから表を読み（`value::dict_block` の位置・`dict_table.rs` の配列）、コールバックを呼ばない:
// - `d[k]`（数の値）・`k in d` / `k not in d`・`len(d)`・既にあるキーへの `d[k] = v`（数の値）
// キーは生の整数の式か、文字列のリテラル（`raw_key` の種類 0 / 2）。整数のキーは要素が 8 個を超えた表の索引も引く（ハッシュの種は
// field 155 で 1 回だけ受け取って DLL の大域に覚える）。文字列のキーは 8 個以下の表だけ（前から比べる）。
// 外れたときの経路（ポインタが空・借用中・共有中・エラーが積まれている・値の配列の種類が違う・キーが無い・大きな表の文字列のキー）は、今までの
// コールバック（`CB_SUBSCRIPT_NUM` など）を名前のハンドルで呼ぶ（キーが無いときの `KeyError` などは今までどおり）。
// `set[int]` / `set[str]` の名前の `s.add(v)`（3-24 の ⅹⅴ・[`GenCtx::set_addr_slot`]）もポインタを取る形に数え、整数・領域へ書いた文字列を
// ポインタの領域ごと実行時の表のエントリ 33 / 34 へ渡して足す（決まらなければ今までの `CB_SET_ADD_NUM` / `CB_PUSH_TEXT`）。

use std::collections::HashSet;

use crate::ast::{BinOp, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;

use super::*;

/// ポインタを持つ `dict` / `set` の名前の領域と、値の型区分（`Ty::Int` / `Ty::Float`・`set` は `Ty::Bool`）・キーが整数か・`set` か。
#[derive(Clone)]
pub(super) struct DictAddr {
    al: String,
    val: Ty,
    int_key: bool,
    set: bool,
}

/// 生成コードが `dict` を引く関数（`fn_defs` が使うものだけ・`coll_inline::coll_helpers` が呼ぶ）。
///
/// - `@_ar_dict_find(ptr b, i32 kind, i64 a, i64 n, ptr pf) -> i64`: ブロック `b`（空なら外れ）の表で、キー（種類 0 = 整数 `a`・2 = 文字列の
///   ポインタ `a`・長さ `n`）の位置。無ければ -1、外れ（借用・共有中・エラーが積まれている・ほかの種類・大きな表の文字列のキー）は -2
/// - `@_ar_dict_val(ptr b, i64 pos, i64 tag, ptr out) -> i1`: 位置が 0 以上で値の配列のタグが `tag` なら、その数のビットを `out` へ
/// - `@_ar_dict_put(ptr b, i64 pos, i64 tag, i64 bits) -> i1`: 同じ確かめで、その位置へ書く
/// - `@_ar_dict_len(ptr b) -> i64`: エントリの数（空なら -1）
pub(super) fn dict_helpers(fn_defs: &str) -> String {
    use crate::interpreter::ops::key_hash::KEY_HASH_GOLDEN;
    use crate::interpreter::value::dict_block::{BUSY_MIN, ENTRIES_LEN, ENTRIES_PTR, INDEX_LEN, INDEX_PTR, VALS_PTR, VALS_TAG, WORD};
    use crate::interpreter::value::tagged_tag::{INT, STR};
    use crate::shared_text::{TEXT_DATA_OFFSET, TEXT_USED_OFFSET};
    let mut out = String::new();
    if fn_defs.contains("@_ar_dict_find(") {
        // ハッシュの種は実行時の表のエントリ（3-18）
        let seeds_at = CB_KEY_SEEDS - RT_BASE;
        out.push_str(&format!(
            "
@_ar_key_seeds = internal global ptr null, align 8

define internal ptr @_ar_seeds() {{
entry:
  %s = load ptr, ptr @_ar_key_seeds, align 8
  %n = icmp eq ptr %s, null
  br i1 %n, label %fill, label %done
fill:
  %cb = load ptr, ptr @RT
  %fp = getelementptr inbounds %ArRuntime, ptr %cb, i32 0, i32 {seeds_at}
  %f = load ptr, ptr %fp
  %got = call ptr %f()
  store ptr %got, ptr @_ar_key_seeds, align 8
  br label %done
done:
  %r = phi ptr [ %s, %entry ], [ %got, %fill ]
  ret ptr %r
}}

define internal i64 @_ar_dict_find(ptr %b, i32 %kind, i64 %a, i64 %n, ptr %pf) alwaysinline {{
entry:
  %nul = icmp eq ptr %b, null
  br i1 %nul, label %slow, label %blk
blk:
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %bad = or i1 %busy, %pend
  br i1 %bad, label %slow, label %kinds
kinds:
  %epp = getelementptr inbounds i8, ptr %b, i64 {ENTRIES_PTR}
  %ep = load ptr, ptr %epp, align 8
  %cp = getelementptr inbounds i8, ptr %b, i64 {ENTRIES_LEN}
  %cnt = load i64, ptr %cp, align 8
  %ilp = getelementptr inbounds i8, ptr %b, i64 {INDEX_LEN}
  %ilen = load i64, ptr %ilp, align 8
  %small = icmp eq i64 %ilen, 0
  %isint = icmp eq i32 %kind, 0
  br i1 %isint, label %int, label %notint
notint:
  %isstr = icmp eq i32 %kind, 2
  %strsmall = and i1 %isstr, %small
  br i1 %strsmall, label %sscan, label %slow
int:
  br i1 %small, label %iscan, label %probe
iscan:
  %j = phi i64 [ 0, %int ], [ %j1, %inext ]
  %jend = icmp eq i64 %j, %cnt
  br i1 %jend, label %miss, label %ibody
ibody:
  %joff = mul i64 %j, 24
  %je = getelementptr inbounds i8, ptr %ep, i64 %joff
  %jtp = getelementptr inbounds i8, ptr %je, i64 8
  %jt = load i64, ptr %jtp, align 8
  %jbp = getelementptr inbounds i8, ptr %je, i64 16
  %jb = load i64, ptr %jbp, align 8
  %jti = icmp eq i64 %jt, {INT}
  %jbe = icmp eq i64 %jb, %a
  %jhit = and i1 %jti, %jbe
  br i1 %jhit, label %ifound, label %inext
ifound:
  ret i64 %j
inext:
  %j1 = add i64 %j, 1
  br label %iscan
probe:
  %sd = call ptr @_ar_seeds()
  %s0 = load i64, ptr %sd, align 8
  %s1p = getelementptr inbounds i64, ptr %sd, i64 1
  %s1 = load i64, ptr %s1p, align 8
  %x = xor i64 %a, %s0
  %xw = zext i64 %x to i128
  %m1 = mul i128 %xw, {KEY_HASH_GOLDEN}
  %m1l = trunc i128 %m1 to i64
  %m1s = lshr i128 %m1, 64
  %m1h = trunc i128 %m1s to i64
  %f1 = xor i64 %m1l, %m1h
  %f1w = zext i64 %f1 to i128
  %s1w = zext i64 %s1 to i128
  %m2 = mul i128 %f1w, %s1w
  %m2l = trunc i128 %m2 to i64
  %m2s = lshr i128 %m2, 64
  %m2h = trunc i128 %m2s to i64
  %h = xor i64 %m2l, %m2h
  %ipp = getelementptr inbounds i8, ptr %b, i64 {INDEX_PTR}
  %ip = load ptr, ptr %ipp, align 8
  %mask = sub i64 %ilen, 1
  %i0 = and i64 %h, %mask
  br label %ploop
ploop:
  %i = phi i64 [ %i0, %probe ], [ %i1, %pnext ]
  %slp = getelementptr inbounds i32, ptr %ip, i64 %i
  %sl = load i32, ptr %slp, align 4
  %empty = icmp eq i32 %sl, 0
  br i1 %empty, label %miss, label %pent
pent:
  %pos0 = zext i32 %sl to i64
  %pos = sub i64 %pos0, 1
  %poff = mul i64 %pos, 24
  %pe = getelementptr inbounds i8, ptr %ep, i64 %poff
  %ph = load i64, ptr %pe, align 8
  %ptp = getelementptr inbounds i8, ptr %pe, i64 8
  %pt = load i64, ptr %ptp, align 8
  %pbp = getelementptr inbounds i8, ptr %pe, i64 16
  %pb = load i64, ptr %pbp, align 8
  %phe = icmp eq i64 %ph, %h
  %pti = icmp eq i64 %pt, {INT}
  %pbe = icmp eq i64 %pb, %a
  %ph2 = and i1 %phe, %pti
  %phit = and i1 %ph2, %pbe
  br i1 %phit, label %pfound, label %pnext
pfound:
  ret i64 %pos
pnext:
  %ii = add i64 %i, 1
  %i1 = and i64 %ii, %mask
  br label %ploop
sscan:
  %kp = inttoptr i64 %a to ptr
  br label %sloop
sloop:
  %k = phi i64 [ 0, %sscan ], [ %k1, %snext ]
  %kend = icmp eq i64 %k, %cnt
  br i1 %kend, label %miss, label %sbody
sbody:
  %koff = mul i64 %k, 24
  %ke = getelementptr inbounds i8, ptr %ep, i64 %koff
  %ktp = getelementptr inbounds i8, ptr %ke, i64 8
  %kt = load i64, ptr %ktp, align 8
  %kts = icmp eq i64 %kt, {STR}
  br i1 %kts, label %scheck, label %snext
scheck:
  %kbp = getelementptr inbounds i8, ptr %ke, i64 16
  %kb = load ptr, ptr %kbp, align 8
  %kup = getelementptr inbounds i8, ptr %kb, i64 {TEXT_USED_OFFSET}
  %ku32 = load i32, ptr %kup, align 4
  %ku = zext i32 %ku32 to i64
  %kd = getelementptr inbounds i8, ptr %kb, i64 {TEXT_DATA_OFFSET}
  %keq = call i1 @_ar_bytes_eq(ptr %kd, i64 %ku, ptr %kp, i64 %n)
  br i1 %keq, label %sfound, label %snext
sfound:
  ret i64 %k
snext:
  %k1 = add i64 %k, 1
  br label %sloop
miss:
  ret i64 -1
slow:
  ret i64 -2
}}
"
        ));
    }
    for (name, write) in [("val", false), ("put", true)] {
        if !fn_defs.contains(&format!("@_ar_dict_{name}(")) {
            continue;
        }
        let (params, body) = if write {
            ("ptr %b, i64 %pos, i64 %tag, i64 %bits", "  store i64 %bits, ptr %ep, align 8")
        } else {
            ("ptr %b, i64 %pos, i64 %tag, ptr %out", "  %v = load i64, ptr %ep, align 8\n  store i64 %v, ptr %out, align 8")
        };
        out.push_str(&format!(
            "
define internal i1 @_ar_dict_{name}({params}) alwaysinline {{
entry:
  %neg = icmp slt i64 %pos, 0
  br i1 %neg, label %no, label %chk
chk:
  %tp = getelementptr inbounds i8, ptr %b, i64 {VALS_TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, %tag
  br i1 %other, label %no, label %at
at:
  %dpp = getelementptr inbounds i8, ptr %b, i64 {VALS_PTR}
  %dp = load ptr, ptr %dpp, align 8
  %ep = getelementptr inbounds i64, ptr %dp, i64 %pos
{body}
  ret i1 true
no:
  ret i1 false
}}
"
        ));
    }
    if fn_defs.contains("@_ar_set_find(") {
        out.push_str(&set_find_helper());
    }
    if fn_defs.contains("@_ar_set_len(") {
        use crate::interpreter::value::set_block::{ENTRIES_LEN, STATE};
        use crate::interpreter::value::SET_KEYS_READY;
        out.push_str(&format!(
            "
define internal i64 @_ar_set_len(ptr %b) alwaysinline {{
entry:
  %nul = icmp eq ptr %b, null
  br i1 %nul, label %no, label %st
st:
  %sp = getelementptr inbounds i8, ptr %b, i64 {STATE}
  %s = load i64, ptr %sp, align 8
  %ready = icmp eq i64 %s, {SET_KEYS_READY}
  br i1 %ready, label %len, label %no
len:
  %cp = getelementptr inbounds i8, ptr %b, i64 {ENTRIES_LEN}
  %n = load i64, ptr %cp, align 8
  ret i64 %n
no:
  ret i64 -1
}}
"
        ));
    }
    if fn_defs.contains("@_ar_dict_len(") {
        out.push_str(&format!(
            "
define internal i64 @_ar_dict_len(ptr %b) alwaysinline {{
entry:
  %nul = icmp eq ptr %b, null
  br i1 %nul, label %no, label %len
len:
  %cp = getelementptr inbounds i8, ptr %b, i64 {ENTRIES_LEN}
  %n = load i64, ptr %cp, align 8
  ret i64 %n
no:
  ret i64 -1
}}
"
        ));
    }
    out
}

/// `@_ar_set_find(ptr b, i32 kind, i64 a, i64 n, ptr pf) -> i64`: `set` のブロック `b` の要素のキーのコピー（`SetKeys`・3-3 の ⅴ）で、キー（種類 0 =
/// 整数 `a`・2 = 文字列のポインタ `a`・長さ `n`）と等しい要素の位置。比べ方は set の規則（整数は同じ大きさの `float` の要素とも等しい）。
/// 無ければ -1、外れ（コピーが無い・借用・共有中・エラーが積まれている・ほかの種類）は -2。ハッシュは `value::set_hash` と同じ計算。
fn set_find_helper() -> String {
    use crate::interpreter::value::set_block::{BUSY_MIN, ENTRIES_LEN, ENTRIES_PTR, INDEX_LEN, INDEX_PTR, STATE, WORD};
    use crate::interpreter::value::tagged_tag::{FLOAT, INT, STR};
    use crate::interpreter::value::SET_KEYS_READY;
    use crate::shared_text::{TEXT_DATA_OFFSET, TEXT_USED_OFFSET};
    let c = |x: u64| x as i64;
    let (golden, m1, m2, fnv0, fnvp, strx) = (
        c(0x9e37_79b9_7f4a_7c15),
        c(0xff51_afd7_ed55_8ccd),
        c(0xc4ce_b9fe_1a85_ec53),
        c(0xcbf2_9ce4_8422_2325),
        c(0x0000_0100_0000_01b3),
        c(0x51_7cc1_b727_220a),
    );
    // mix64(x) を `{p}` の名前で出す（結果は `%{p}r`）
    let mix = |p: &str, x: &str| {
        format!(
            "  %{p}a = lshr i64 {x}, 33
  %{p}b = xor i64 {x}, %{p}a
  %{p}c = mul i64 %{p}b, {m1}
  %{p}d = lshr i64 %{p}c, 33
  %{p}e = xor i64 %{p}c, %{p}d
  %{p}f = mul i64 %{p}e, {m2}
  %{p}g = lshr i64 %{p}f, 33
  %{p}r = xor i64 %{p}f, %{p}g
"
        )
    };
    let mix_int = mix("hi", "%hx");
    let mix_str = mix("hs", "%fx");
    format!(
        "
define internal i64 @_ar_set_find(ptr %b, i32 %kind, i64 %a, i64 %n, ptr %pf) alwaysinline {{
entry:
  %nul = icmp eq ptr %b, null
  br i1 %nul, label %slow, label %blk
blk:
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %stp = getelementptr inbounds i8, ptr %b, i64 {STATE}
  %st = load i64, ptr %stp, align 8
  %notready = icmp ne i64 %st, {SET_KEYS_READY}
  %bad0 = or i1 %busy, %pend
  %bad = or i1 %bad0, %notready
  br i1 %bad, label %slow, label %kinds
kinds:
  %epp = getelementptr inbounds i8, ptr %b, i64 {ENTRIES_PTR}
  %ep = load ptr, ptr %epp, align 8
  %cp = getelementptr inbounds i8, ptr %b, i64 {ENTRIES_LEN}
  %cnt = load i64, ptr %cp, align 8
  %ilp = getelementptr inbounds i8, ptr %b, i64 {INDEX_LEN}
  %ilen = load i64, ptr %ilp, align 8
  %ipp = getelementptr inbounds i8, ptr %b, i64 {INDEX_PTR}
  %ip = load ptr, ptr %ipp, align 8
  %mask = sub i64 %ilen, 1
  %small = icmp eq i64 %ilen, 0
  %af = sitofp i64 %a to double
  %isint = icmp eq i32 %kind, 0
  br i1 %isint, label %int, label %notint
notint:
  %isstr = icmp eq i32 %kind, 2
  br i1 %isstr, label %str, label %slow
int:
  br i1 %small, label %iscan, label %ihash
iscan:
  %j = phi i64 [ 0, %int ], [ %j1, %inext ]
  %jend = icmp eq i64 %j, %cnt
  br i1 %jend, label %miss, label %ibody
ibody:
  %joff = mul i64 %j, 24
  %je = getelementptr inbounds i8, ptr %ep, i64 %joff
  %jok = call i1 @_ar_set_num_eq(ptr %je, i64 %a, double %af)
  br i1 %jok, label %ifound, label %inext
ifound:
  ret i64 %j
inext:
  %j1 = add i64 %j, 1
  br label %iscan
ihash:
  %abits = bitcast double %af to i64
  %hx = xor i64 %abits, {golden}
{mix_int}  %ih0 = and i64 %hir, %mask
  br label %iprobe
iprobe:
  %ii = phi i64 [ %ih0, %ihash ], [ %ii1, %ipnext ]
  %isp = getelementptr inbounds i32, ptr %ip, i64 %ii
  %isl = load i32, ptr %isp, align 4
  %iempty = icmp eq i32 %isl, 0
  br i1 %iempty, label %miss, label %ipent
ipent:
  %ipos0 = zext i32 %isl to i64
  %ipos = sub i64 %ipos0, 1
  %ipoff = mul i64 %ipos, 24
  %ipe = getelementptr inbounds i8, ptr %ep, i64 %ipoff
  %iph = load i64, ptr %ipe, align 8
  %iphe = icmp eq i64 %iph, %hir
  br i1 %iphe, label %ipcmp, label %ipnext
ipcmp:
  %ipok = call i1 @_ar_set_num_eq(ptr %ipe, i64 %a, double %af)
  br i1 %ipok, label %ipfound, label %ipnext
ipfound:
  ret i64 %ipos
ipnext:
  %ii2 = add i64 %ii, 1
  %ii1 = and i64 %ii2, %mask
  br label %iprobe
str:
  %kp = inttoptr i64 %a to ptr
  br i1 %small, label %sscan, label %shash
sscan:
  %k = phi i64 [ 0, %str ], [ %k1, %snext ]
  %kend = icmp eq i64 %k, %cnt
  br i1 %kend, label %miss, label %sbody
sbody:
  %koff = mul i64 %k, 24
  %ke = getelementptr inbounds i8, ptr %ep, i64 %koff
  %kok = call i1 @_ar_set_str_eq(ptr %ke, ptr %kp, i64 %n)
  br i1 %kok, label %sfound, label %snext
sfound:
  ret i64 %k
snext:
  %k1 = add i64 %k, 1
  br label %sscan
shash:
  br label %fnv
fnv:
  %fi = phi i64 [ 0, %shash ], [ %fi1, %fstep ]
  %fh = phi i64 [ {fnv0}, %shash ], [ %fh2, %fstep ]
  %fend = icmp eq i64 %fi, %n
  br i1 %fend, label %fdone, label %fstep
fstep:
  %fbp = getelementptr inbounds i8, ptr %kp, i64 %fi
  %fb = load i8, ptr %fbp, align 1
  %fbw = zext i8 %fb to i64
  %fh1 = xor i64 %fh, %fbw
  %fh2 = mul i64 %fh1, {fnvp}
  %fi1 = add i64 %fi, 1
  br label %fnv
fdone:
  %fx = xor i64 %fh, {strx}
{mix_str}  %sh0 = and i64 %hsr, %mask
  br label %sprobe
sprobe:
  %si = phi i64 [ %sh0, %fdone ], [ %si1, %spnext ]
  %ssp = getelementptr inbounds i32, ptr %ip, i64 %si
  %ssl = load i32, ptr %ssp, align 4
  %sempty = icmp eq i32 %ssl, 0
  br i1 %sempty, label %miss, label %spent
spent:
  %spos0 = zext i32 %ssl to i64
  %spos = sub i64 %spos0, 1
  %spoff = mul i64 %spos, 24
  %spe = getelementptr inbounds i8, ptr %ep, i64 %spoff
  %sph = load i64, ptr %spe, align 8
  %sphe = icmp eq i64 %sph, %hsr
  br i1 %sphe, label %spcmp, label %spnext
spcmp:
  %spok = call i1 @_ar_set_str_eq(ptr %spe, ptr %kp, i64 %n)
  br i1 %spok, label %spfound, label %spnext
spfound:
  ret i64 %spos
spnext:
  %si2 = add i64 %si, 1
  %si1 = and i64 %si2, %mask
  br label %sprobe
miss:
  ret i64 -1
slow:
  ret i64 -2
}}

define internal i1 @_ar_set_num_eq(ptr %e, i64 %a, double %af) alwaysinline {{
entry:
  %tp = getelementptr inbounds i8, ptr %e, i64 8
  %t = load i64, ptr %tp, align 8
  %bp = getelementptr inbounds i8, ptr %e, i64 16
  %bits = load i64, ptr %bp, align 8
  %ti = icmp eq i64 %t, {INT}
  %be = icmp eq i64 %bits, %a
  %iok = and i1 %ti, %be
  %tf = icmp eq i64 %t, {FLOAT}
  %fv = bitcast i64 %bits to double
  %fe = fcmp oeq double %fv, %af
  %fok = and i1 %tf, %fe
  %ok = or i1 %iok, %fok
  ret i1 %ok
}}

define internal i1 @_ar_set_str_eq(ptr %e, ptr %kp, i64 %n) alwaysinline {{
entry:
  %tp = getelementptr inbounds i8, ptr %e, i64 8
  %t = load i64, ptr %tp, align 8
  %ts = icmp eq i64 %t, {STR}
  br i1 %ts, label %cmp, label %no
cmp:
  %bp = getelementptr inbounds i8, ptr %e, i64 16
  %box = load ptr, ptr %bp, align 8
  %up = getelementptr inbounds i8, ptr %box, i64 {TEXT_USED_OFFSET}
  %u32 = load i32, ptr %up, align 4
  %u = zext i32 %u32 to i64
  %d = getelementptr inbounds i8, ptr %box, i64 {TEXT_DATA_OFFSET}
  %eq = call i1 @_ar_bytes_eq(ptr %d, i64 %u, ptr %kp, i64 %n)
  ret i1 %eq
no:
  ret i1 false
}}
"
    )
}

/// `dict[int | str, int | float]` の (キーが整数か, 値の型区分, `set` か)。`set[int]` / `set[str]` は値の型区分を `Ty::Bool` にする。
fn dict_num_types(t: &T) -> Option<(bool, Ty, bool)> {
    if let T::SetOf(k) = t {
        return match **k {
            T::Int => Some((true, Ty::Bool, true)),
            T::Str => Some((false, Ty::Bool, true)),
            _ => None,
        };
    }
    let T::DictOf(k, v) = t else { return None };
    let int_key = match **k {
        T::Int => true,
        T::Str => false,
        _ => return None,
    };
    let val = match **v {
        T::Int => Ty::Int,
        T::Float => Ty::Float,
        _ => return None,
    };
    Some((int_key, val, false))
}

/// 名前の走査: 宣言の数・束縛し直す名前（代入先）・入れ子の関数の本体に現れる名前・表を引ける形（`d[..]`・`.. in d`・`len(d)`）に
/// 現れる名前（現れない名前はポインタを取らない: 入口のコールバックが無駄になる）。
#[derive(Default)]
struct DScan {
    decls: std::collections::HashMap<String, usize>,
    bad: HashSet<String>,
    /// 名前 → (整数のキーで引ける形に現れる, 文字列のリテラルのキーで引ける形に現れる)（`len(d)` は両方）
    uses: std::collections::HashMap<String, (bool, bool)>,
}

fn dscan_stmts(body: &[Stmt], nested: bool, s: &mut DScan) {
    for st in body {
        crate::decl_names::each_declared_name(st, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
        crate::stmt_walk::each_subpart(st, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => dscan_expr(e, nested, s),
            StmtPart::Control(b) => dscan_stmts(b, nested, s),
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
            StmtPart::TargetName(n) => {
                s.bad.insert(n.to_string());
            }
            StmtPart::FnBody { params, body } => {
                for p in params {
                    *s.decls.entry(p.name.clone()).or_default() += 1;
                }
                dscan_stmts(body, true, s);
            }
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => dscan_stmts(b, true, s),
            StmtPart::ModuleBody(_) => {}
        });
    }
}

fn dscan_expr(e: &Expr, nested: bool, s: &mut DScan) {
    if !nested {
        let key_use = |k: &Expr| if matches!(k, Expr::Str(_)) { (false, true) } else { (true, false) };
        let used = match e {
            Expr::Subscript { object, index, .. } if !matches!(**index, Expr::Slice { .. }) => ident_name(object).map(|n| (n, key_use(index))),
            Expr::BinOp { op: BinOp::In | BinOp::NotIn, left, right, .. } => ident_name(right).map(|n| (n, key_use(left))),
            Expr::Call { func, args, .. } if ident_name(func) == Some("len") && args.len() == 1 => ident_name(args[0].expr()).map(|n| (n, (true, true))),
            // `s.add(v)`（3-24 の ⅹⅴ・`set` だけがポインタで足す）
            Expr::Call { func, args, .. } if args.len() == 1 => match &**func {
                Expr::Attr { object, attr, .. } if attr == "add" => ident_name(object).map(|n| (n, (true, true))),
                _ => None,
            },
            _ => None,
        };
        if let Some((n, (i, t))) = used {
            let u = s.uses.entry(n.to_string()).or_default();
            u.0 |= i;
            u.1 |= t;
        }
    }
    if let Some(n) = ident_name(e) {
        if nested {
            s.bad.insert(n.to_string());
        }
        return;
    }
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => dscan_expr(e, nested, s),
        SubPart::Body(b) => dscan_stmts(b, nested, s),
        SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
    });
}

impl GenCtx<'_> {
    /// 関数の入口: ポインタを持てる `dict` の名前の候補を決め、候補の仮引数のブロックのポインタをハンドルから 1 回だけ取る。
    pub(super) fn bind_dict_addrs(&mut self, params: &[Param], body: &[Stmt]) {
        self.dict_addr_cands.clear();
        if self.typed_mode || self.blk_mode {
            return;
        }
        let mut s = DScan::default();
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        dscan_stmts(body, false, &mut s);
        self.dict_addr_uses = s.uses;
        self.dict_addr_cands =
            s.decls.into_iter().filter(|(n, c)| *c == 1 && !s.bad.contains(n) && self.dict_addr_uses.contains_key(n)).map(|(n, _)| n).collect();
        for p in params {
            let Some(ann) = p.type_ann.as_deref() else { continue };
            let Some((int_key, val, set)) = T::from_ann(ann.trim()).as_ref().and_then(dict_num_types) else { continue };
            if p.name == "self" || !self.dict_addr_cands.contains(&p.name) {
                continue;
            }
            let Some((var, Ty::Handle)) = self.locals.get(&p.name).cloned() else { continue };
            self.take_dict_addr(&p.name, &var, int_key, val, set);
        }
    }

    /// 宣言 `let d = ..` / `mut d = ..` の後（`var` は名前のハンドルの領域）: 候補の `dict` ならブロックのポインタを取る。
    pub(super) fn after_dict_decl(&mut self, name: &str, ann: &Option<String>, expr: &Expr, var: &str) {
        if self.typed_mode || self.blk_mode || self.terminated || !self.dict_addr_cands.contains(name) {
            return;
        }
        let t = match ann {
            Some(a) => T::from_ann(a.trim()),
            None => self.static_type(expr).cloned(),
        };
        let Some((int_key, val, set)) = t.as_ref().and_then(dict_num_types) else { return };
        self.take_dict_addr(name, var, int_key, val, set);
    }

    /// 名前のハンドル（領域 `var`）の `dict` のブロックのポインタを領域 `%_dpN` に入れる（`dict` でなければ空）。領域は入口で空にする。
    /// キーの種類の形で表を引く所が無ければ何もしない。
    fn take_dict_addr(&mut self, name: &str, var: &str, int_key: bool, val: Ty, set: bool) {
        let (int_use, str_use) = self.dict_addr_uses.get(name).copied().unwrap_or_default();
        if !(if int_key { int_use } else { str_use }) {
            return;
        }
        let al = match self.dict_addrs.get(name) {
            Some(d) => d.al.clone(),
            None => {
                let al = format!("%_dp{}", self.reg);
                self.reg += 1;
                self.ea(&format!("{al} = alloca ptr, align 8"));
                self.ea(&format!("store ptr null, ptr {al}"));
                al
            }
        };
        let h = self.fresh_reg();
        self.ec(&format!("{h} = load i64, ptr {var}"));
        let kind = if set { crate::interpreter::owned_addr::HeapKind::Set } else { crate::interpreter::owned_addr::HeapKind::Dict };
        let b = self.call_cb(CB_HANDLE_OBJ, &[format!("i64 {h}"), format!("i32 {}", kind as i32)]);
        self.ec(&format!("store ptr {b}, ptr {al}"));
        self.dict_addrs.insert(name.to_string(), DictAddr { al, val, int_key, set });
    }

    /// `e` がポインタを持つ `set` の名前で、要素が整数か（`int_key`）文字列なら、ブロックの借りたポインタを持つ領域（`%_dpN`・中身は空でありうる）。
    /// `s.add(v)` を実行時の表で足す所（3-24 の ⅹⅴ）が使う。コードは出さない。
    pub(super) fn set_addr_slot(&self, e: &Expr, int_key: bool) -> Option<String> {
        self.dict_addr_of(e).filter(|d| d.set && d.int_key == int_key).map(|d| d.al)
    }

    /// ポインタを持つ `dict` の名前が 1 つでもあるか（無ければ呼ぶ側は生のキーを作らない）。
    pub(super) fn dict_addrs_any(&self) -> bool {
        !self.dict_addrs.is_empty()
    }

    /// `e` がポインタを持つ `dict` の名前なら、その記録。
    fn dict_addr_of(&self, e: &Expr) -> Option<DictAddr> {
        if self.typed_mode || self.blk_mode {
            return None;
        }
        self.dict_addrs.get(ident_name(e)?).cloned()
    }

    /// ブロックのポインタを読む。
    fn load_dict_block(&mut self, d: &DictAddr) -> String {
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {}", d.al));
        b
    }

    /// 生のキー `key`（[`Self::raw_key`] の 3 つ組）で表（`set` は要素のキーのコピー）を引いた位置（-1 = 無い・-2 = 外れ）。
    fn emit_dict_find(&mut self, d: &DictAddr, b: &str, key: &[String; 3]) -> String {
        let pf = self.pending_flag_ptr();
        let pos = self.fresh_reg();
        let [k, a, n] = key;
        let f = if d.set { "@_ar_set_find" } else { "@_ar_dict_find" };
        self.ec(&format!("{pos} = call i64 {f}(ptr {b}, {k}, {a}, {n}, ptr {pf})"));
        pos
    }

    /// 生のキーが表を引ける種類か（整数の `dict` は整数・文字列の `dict` は文字列のリテラル）。
    fn dict_key_fits(d: &DictAddr, key: &[String; 3]) -> bool {
        key[0] == if d.int_key { "i32 0" } else { "i32 2" }
    }

    /// `d[k]`（数の値・`t`・容器とキーは評価済みで、`key` は生のキー）を表から読む。外れたら `slow`（今までのコールバックで数のビットを
    /// 返す）。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_dict_get_num(&mut self, object: &Expr, key: &[String; 3], t: Ty, slow: impl FnOnce(&mut Self) -> String) -> Option<(String, Ty)> {
        let d = self.dict_addr_of(object).filter(|d| d.val == t && !d.set)?;
        if !Self::dict_key_fits(&d, key) {
            return None;
        }
        let out = format!("%_dgo{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{out} = alloca i64, align 8"));
        let b = self.load_dict_block(&d);
        let pos = self.emit_dict_find(&d, &b, key);
        let tag = super::owned_lists::list_tag(t);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_dict_val(ptr {b}, i64 {pos}, i64 {tag}, ptr {out})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        // 外れたときの経路は名前のハンドルと生のキーを渡して数のビットを受けるだけ（何も積まない）
        let bits = slow(self);
        self.ec(&format!("store i64 {bits}, ptr {out}"));
        self.br(&b_done);
        self.start_block(&b_done);
        let bits = self.fresh_reg();
        self.ec(&format!("{bits} = load i64, ptr {out}"));
        Some(self.num_from_bits(&bits, t))
    }

    /// `k in d` / `k not in d`（`d` はポインタを持つ `dict`・容器とキーは評価済みで、`key` は生のキー）を表で決める。外れたら `slow`（今までの
    /// コールバック）。当てはまらなければ `None`（何も出さない）。
    pub(super) fn gen_dict_contains(&mut self, op: &BinOp, right: &Expr, key: &[String; 3], slow: impl FnOnce(&mut Self) -> String) -> Option<String> {
        let d = self.dict_addr_of(right)?;
        if !Self::dict_key_fits(&d, key) {
            return None;
        }
        let res = format!("%_dci{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{res} = alloca i1, align 1"));
        let b = self.load_dict_block(&d);
        let pos = self.emit_dict_find(&d, &b, key);
        let found = self.fresh_reg();
        self.ec(&format!("{found} = icmp sge i64 {pos}, 0"));
        let answer = self.fresh_reg();
        let flip = if matches!(op, BinOp::NotIn) { "true" } else { "false" };
        self.ec(&format!("{answer} = xor i1 {found}, {flip}"));
        self.ec(&format!("store i1 {answer}, ptr {res}"));
        let fallback = self.fresh_reg();
        self.ec(&format!("{fallback} = icmp eq i64 {pos}, -2"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&fallback, &b_slow, &b_done);
        self.start_block(&b_slow);
        let c = slow(self);
        self.ec(&format!("store i1 {c}, ptr {res}"));
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i1, ptr {res}"));
        Some(r)
    }

    /// 式の中の `k in d` / `k not in d`（`d` はポインタを持つ `dict`・キーは整数の式か文字列のリテラル）: 左辺 → 右辺の順に評価して表で決める
    /// （文字列のリテラルは文字列を作らない）。外れたら今までの `CB_CONTAINS_KEY`。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_dict_in_expr(&mut self, op: &BinOp, left: &Expr, right: &Expr) -> Option<String> {
        use crate::type_check::InferredType as T;
        if !matches!(op, BinOp::In | BinOp::NotIn) {
            return None;
        }
        let d = self.dict_addr_of(right)?;
        let key = match left {
            Expr::Str(_) if !d.int_key => {
                let (r, rt) = self.gen_expr(right);
                let rh = self.to_handle(&r, rt);
                let key = self.raw_key(left, None)?;
                let (rh2, key2, op2) = (rh, key.clone(), op.clone());
                return self.gen_dict_contains(op, right, &key, move |s| s.emit_contains_key(&op2, &rh2, key2));
            }
            _ if d.int_key && (matches!(left, Expr::Int(_)) || self.value_ty(left) == Some(T::Int)) => {
                let (l, lt) = self.gen_expr(left);
                let (r, rt) = self.gen_expr(right);
                if lt != Ty::Int {
                    // 静的には整数でも値がハンドル: 従来の経路（評価は済んだ）
                    let lh = self.to_handle(&l, lt);
                    let rh = self.to_handle(&r, rt);
                    return Some(self.emit_cond_binop(op, &lh, &rh));
                }
                let rh = self.to_handle(&r, rt);
                (["i32 0".to_string(), format!("i64 {l}"), "i64 0".to_string()], rh)
            }
            _ => return None,
        };
        let (key, rh) = key;
        let (key2, op2) = (key.clone(), op.clone());
        self.gen_dict_contains(op, right, &key, move |s| s.emit_contains_key(&op2, &rh, key2))
    }

    /// `len(d)`（`d` はポインタを持つ `dict`）。外れたら今までの `CB_LEN`。当てはまらなければ `None`。
    pub(super) fn gen_dict_len(&mut self, a: &Expr) -> Option<String> {
        let d = self.dict_addr_of(a)?;
        let (v, vt) = self.gen_expr(a);
        let b = self.load_dict_block(&d);
        let n = self.fresh_reg();
        let f = if d.set { "@_ar_set_len" } else { "@_ar_dict_len" };
        self.ec(&format!("{n} = call i64 {f}(ptr {b})"));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = icmp sge i64 {n}, 0"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let fast_end = self.cur_blk.clone();
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        let h = self.to_handle(&v, vt);
        let slow = self.call_cb(CB_LEN, &[format!("i64 {h}")]);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {n}, %{fast_end} ], [ {slow}, %{slow_end} ]"));
        Some(r)
    }

    /// `d[k] = v`（数の値 `v`・型 `vt`・容器とキーは評価済み）を、既にあるキーなら表の値の配列へ書く。外れたら `slow`（今までの格納）。
    /// 当てはまらなければ `false`（何も出さない）。
    pub(super) fn gen_dict_put_num(&mut self, object: &Expr, key: &[String; 3], v: &str, vt: Ty, slow: impl FnOnce(&mut Self)) -> bool {
        let Some(d) = self.dict_addr_of(object).filter(|d| d.val == vt && !d.set) else { return false };
        if !Self::dict_key_fits(&d, key) {
            return false;
        }
        let b = self.load_dict_block(&d);
        let pos = self.emit_dict_find(&d, &b, key);
        let tag = super::owned_lists::list_tag(vt);
        let bits = match vt {
            Ty::Float => {
                let r = self.fresh_reg();
                self.ec(&format!("{r} = bitcast double {v} to i64"));
                r
            }
            _ => v.to_string(),
        };
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_dict_put(ptr {b}, i64 {pos}, i64 {tag}, i64 {bits})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        slow(self);
        self.br(&b_done);
        self.start_block(&b_done);
        true
    }
}
