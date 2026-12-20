// llvm_codegen/coll_inline.rs — `list` の中身をコールバックなしで読み書きする生成コード（object_memory_plan.md 3-3）。
//
// `list[float]` / `list[int]` の数の配列は、ブロックの中の位置が決めてある（`value::list_block`: 管理用の 8 バイト・種類のタグ・領域のポインタ・
// 長さ・容量）。生成コードはその位置を読んで、確かめが通れば自分で読み書きし、通らなければ今までのコールバックへ回す。
//
// - [`GenCtx::emit_inline_list_push_num`]: スロットの `list` への `append(<数>)` を、容量の内ならその場で書く（3-3 の ⅰ）
// - [`GenCtx::inert_num_body`] と `GenCtx::emit_num_for_view_at`（`num.rs`）: 本体が何も動かさない `for e in x.f` は、スロットの数の
//   リストを写さずに直接回る（3-3 の ⅱ。読む関数は `@_ar_list_view_num`）
//
// ⚠ 書いてよいのは、管理用の 8 バイトに借用のフラグも共有中のフラグも無く（`list_block::BUSY_MIN` 未満）、タグが値の種類と同じで、このスレッドに
//   エラーが積まれていないときだけ（コールバック `ar_list_push_num_at` が積まれたエラーで何もしないのと同じにする）。

use crate::ast::{BinOp, Expr, Stmt, UnaryOp};

use super::{GenCtx, Ty, CB_LIST_PUSH_NUM_AT};

/// 生成コードが `list` の中身を読み書きする関数（`fn_defs` が使うものだけ）。
///
/// - `@_ar_list_push_num(ptr slot, i64 bits, i64 tag, ptr pf) -> i1`: スロットのポインタ `slot`（空なら偽）の `list` がタグ `tag` の数の配列で、
///   書けて（借用・共有中のフラグが無い）、容量の内で、エラーのフラグ `pf` が立っていなければ、`bits` を末尾に書いて真。ほかは何もせず偽
/// - `@_ar_list_view_num(ptr slot, i64 tag, ptr out, ptr pf) -> i1`: 同じ確かめ（容量は見ない）が通れば、領域のポインタを `out[0]`・長さを
///   `out[1]` へ書いて真（`CB_ITER_BEGIN_NUM_AT` の `out` と同じ形）。ほかは何も書かずに偽
///
/// 例: `module.push_str(&coll_helpers(&ctx.fn_defs));`
pub(super) fn coll_helpers(fn_defs: &str) -> String {
    use crate::interpreter::value::list_block::{BUSY_MIN, CAP, LEN, PTR, TAG, WORD};
    let mut out = String::new();
    if fn_defs.contains("@_ar_list_push_num(") {
        out.push_str(&format!(
            "\ndefine internal i1 @_ar_list_push_num(ptr %slot, i64 %bits, i64 %tag, ptr %pf) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, %tag
  %bad = or i1 %busy, %other
  br i1 %bad, label %no, label %room
room:
  %lp = getelementptr inbounds i8, ptr %b, i64 {LEN}
  %len = load i64, ptr %lp, align 8
  %cp = getelementptr inbounds i8, ptr %b, i64 {CAP}
  %cap = load i64, ptr %cp, align 8
  %full = icmp uge i64 %len, %cap
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %stop = or i1 %full, %pend
  br i1 %stop, label %no, label %put
put:
  %dp = getelementptr inbounds i8, ptr %b, i64 {PTR}
  %data = load ptr, ptr %dp, align 8
  %ep = getelementptr inbounds i64, ptr %data, i64 %len
  store i64 %bits, ptr %ep, align 8
  %len1 = add i64 %len, 1
  store i64 %len1, ptr %lp, align 8
  ret i1 true
no:
  ret i1 false
}}
"
        ));
    }
    if fn_defs.contains("@_ar_list_view_num(") {
        out.push_str(&format!(
            "
define internal i1 @_ar_list_view_num(ptr %slot, i64 %tag, ptr %out, ptr %pf) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, %tag
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %bad0 = or i1 %busy, %other
  %bad = or i1 %bad0, %pend
  br i1 %bad, label %no, label %view
view:
  %dp = getelementptr inbounds i8, ptr %b, i64 {PTR}
  %data = load ptr, ptr %dp, align 8
  %lp = getelementptr inbounds i8, ptr %b, i64 {LEN}
  %len = load i64, ptr %lp, align 8
  store ptr %data, ptr %out, align 8
  %o1 = getelementptr inbounds i64, ptr %out, i64 1
  store i64 %len, ptr %o1, align 8
  ret i1 true
no:
  ret i1 false
}}
"
        ));
    }
    // ポインタで持つ数の `list`（object_memory_plan.md 3-11 の ⅰ・`owned_lists.rs`）の長さ・読み・書き。確かめは `@_ar_list_push_num` と同じ
    // （読みも借用・共有中のフラグを見る）。添字は負なら長さを足し、範囲の外なら偽（呼ぶ側が従来の経路で `IndexError` にする）
    if fn_defs.contains("@_ar_list_len_num(") {
        out.push_str(&format!(
            "
define internal i64 @_ar_list_len_num(ptr %slot, i64 %tag) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, %tag
  br i1 %other, label %no, label %len
len:
  %lp = getelementptr inbounds i8, ptr %b, i64 {LEN}
  %n = load i64, ptr %lp, align 8
  ret i64 %n
no:
  ret i64 -1
}}
"
        ));
    }
    for (name, write) in [("get", false), ("set", true)] {
        if !fn_defs.contains(&format!("@_ar_list_{name}_num(")) {
            continue;
        }
        let (params, body) = if write {
            ("ptr %slot, i64 %idx, i64 %bits, i64 %tag, ptr %pf", "  store i64 %bits, ptr %ep, align 8")
        } else {
            ("ptr %slot, i64 %idx, i64 %tag, ptr %out, ptr %pf", "  %v = load i64, ptr %ep, align 8
  store i64 %v, ptr %out, align 8")
        };
        out.push_str(&format!(
            "
define internal i1 @_ar_list_{name}_num({params}) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, %tag
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %bad0 = or i1 %busy, %other
  %bad = or i1 %bad0, %pend
  br i1 %bad, label %no, label %range
range:
  %lp = getelementptr inbounds i8, ptr %b, i64 {LEN}
  %len = load i64, ptr %lp, align 8
  %neg = icmp slt i64 %idx, 0
  %wrapped = add i64 %idx, %len
  %i = select i1 %neg, i64 %wrapped, i64 %idx
  %in = icmp ult i64 %i, %len
  br i1 %in, label %at, label %no
at:
  %dp = getelementptr inbounds i8, ptr %b, i64 {PTR}
  %data = load ptr, ptr %dp, align 8
  %ep = getelementptr inbounds i64, ptr %data, i64 %i
{body}
  ret i1 true
no:
  ret i1 false
}}
"
        ));
    }
    // 文字列の中身どうしが同じか（object_memory_plan.md 3-13 の ⅳ・`str_views.rs`）: 長さが同じで、バイトが全部同じ。片方はリテラルが多い
    // （インラインに展開すると LLVM が長さを定数にして畳む）
    // `dict` を引く関数（3-3 の ⅳ・`dict_inline.rs`）。文字列のキーの比べに `@_ar_bytes_eq` を使う
    out.push_str(&super::dict_inline::dict_helpers(fn_defs));
    // `s[i]` の 1 バイト（3-3 の ⅵ・`str_views.rs`）: 領域のボックスがあり、添字が 0 以上で範囲の内、先頭から添字までが ASCII なら、その文字の
    // ポインタを `out` へ書いて真（文字の番号とバイトの位置が同じ）。ほかは偽
    if fn_defs.contains("@_ar_text_char_at(") {
        use crate::shared_text::{TEXT_DATA_OFFSET, TEXT_USED_OFFSET};
        out.push_str(&format!(
            "
define internal i1 @_ar_text_char_at(ptr %slot, i64 %i, ptr %out) alwaysinline {{
entry:
  %box = load ptr, ptr %slot, align 8
  %nul = icmp eq ptr %box, null
  %neg = icmp slt i64 %i, 0
  %bad = or i1 %nul, %neg
  br i1 %bad, label %no, label %len
len:
  %up = getelementptr inbounds i8, ptr %box, i64 {TEXT_USED_OFFSET}
  %u32 = load i32, ptr %up, align 4
  %u = zext i32 %u32 to i64
  %in = icmp slt i64 %i, %u
  br i1 %in, label %scan, label %no
scan:
  %data = getelementptr inbounds i8, ptr %box, i64 {TEXT_DATA_OFFSET}
  br label %loop
loop:
  %k = phi i64 [ 0, %scan ], [ %k1, %next ]
  %bp = getelementptr inbounds i8, ptr %data, i64 %k
  %b = load i8, ptr %bp, align 1
  %ascii = icmp sge i8 %b, 0
  br i1 %ascii, label %next, label %no
next:
  %k1 = add i64 %k, 1
  %more = icmp sle i64 %k1, %i
  br i1 %more, label %loop, label %yes
yes:
  %cp = getelementptr inbounds i8, ptr %data, i64 %i
  store ptr %cp, ptr %out, align 8
  ret i1 true
no:
  ret i1 false
}}
"
        ));
    }
    // 文字列の中身の辞書順（3-24 の ⅹⅹ・`text_cmp.rs`）: 符号なしのバイトで比べ、短い方が先。-1 / 0 / 1。長さ -1（空の領域）は 0 と読む
    if fn_defs.contains("@_ar_bytes_cmp(") {
        out.push_str(
            "
define internal i64 @_ar_bytes_cmp(ptr %a, i64 %alen0, ptr %b, i64 %blen0) {
entry:
  %an = icmp slt i64 %alen0, 0
  %alen = select i1 %an, i64 0, i64 %alen0
  %bn = icmp slt i64 %blen0, 0
  %blen = select i1 %bn, i64 0, i64 %blen0
  %ashort = icmp slt i64 %alen, %blen
  %n = select i1 %ashort, i64 %alen, i64 %blen
  br label %loop
loop:
  %i = phi i64 [ 0, %entry ], [ %i1, %next ]
  %done = icmp sge i64 %i, %n
  br i1 %done, label %tail, label %cmp
cmp:
  %pa = getelementptr inbounds i8, ptr %a, i64 %i
  %pb = getelementptr inbounds i8, ptr %b, i64 %i
  %x = load i8, ptr %pa, align 1
  %y = load i8, ptr %pb, align 1
  %eq = icmp eq i8 %x, %y
  %i1 = add i64 %i, 1
  br i1 %eq, label %next, label %diff
next:
  br label %loop
diff:
  %lt = icmp ult i8 %x, %y
  %r = select i1 %lt, i64 -1, i64 1
  ret i64 %r
tail:
  %l = icmp slt i64 %alen, %blen
  %g = icmp sgt i64 %alen, %blen
  %lv = select i1 %l, i64 -1, i64 0
  %rv = select i1 %g, i64 1, i64 %lv
  ret i64 %rv
}
",
        );
    }
    // `needle in hay`（3-24 の ⅹⅹ）: 先頭から 1 バイトずつずらして `@_ar_bytes_eq`（UTF-8 は文字の途中から一致しない）。空の `needle` は
    // 常に真。長さ -1（空の領域）は偽
    if fn_defs.contains("@_ar_bytes_find(") {
        out.push_str(
            "
define internal i1 @_ar_bytes_find(ptr %h, i64 %hl, ptr %n, i64 %nl) {
entry:
  %nneg = icmp slt i64 %nl, 0
  %hneg = icmp slt i64 %hl, 0
  %bad = or i1 %nneg, %hneg
  br i1 %bad, label %no, label %chk
chk:
  %empty = icmp eq i64 %nl, 0
  br i1 %empty, label %yes, label %fit
fit:
  %last = sub i64 %hl, %nl
  %over = icmp slt i64 %last, 0
  br i1 %over, label %no, label %outer
outer:
  %s = phi i64 [ 0, %fit ], [ %s1, %onext ]
  %hp = getelementptr inbounds i8, ptr %h, i64 %s
  %m = call i1 @_ar_bytes_eq(ptr %hp, i64 %nl, ptr %n, i64 %nl)
  br i1 %m, label %yes, label %onext
onext:
  %s1 = add i64 %s, 1
  %more = icmp sle i64 %s1, %last
  br i1 %more, label %outer, label %no
yes:
  ret i1 true
no:
  ret i1 false
}
",
        );
    }
    if fn_defs.contains("@_ar_bytes_eq(")
        || fn_defs.contains("@_ar_bytes_find(")
        || fn_defs.contains("@_ar_dict_find(")
        || fn_defs.contains("@_ar_set_find(")
        || fn_defs.contains("@_ar_text_char_at(")
    {
        out.push_str(
            "
define internal i1 @_ar_bytes_eq(ptr %a, i64 %alen, ptr %b, i64 %blen) alwaysinline {
entry:
  %same = icmp eq i64 %alen, %blen
  br i1 %same, label %loop, label %no
loop:
  %i = phi i64 [ 0, %entry ], [ %i1, %next ]
  %done = icmp sge i64 %i, %alen
  br i1 %done, label %yes, label %cmp
cmp:
  %pa = getelementptr inbounds i8, ptr %a, i64 %i
  %pb = getelementptr inbounds i8, ptr %b, i64 %i
  %x = load i8, ptr %pa, align 1
  %y = load i8, ptr %pb, align 1
  %eq = icmp eq i8 %x, %y
  %i1 = add i64 %i, 1
  br i1 %eq, label %next, label %no
next:
  br label %loop
yes:
  ret i1 true
no:
  ret i1 false
}
",
        );
    }
    // インスタンスのポインタの配列（`list[クラス]`・object_memory_plan.md 3-11 の ⅴ・`obj_lists.rs`）の長さと要素のブロック。タグの次の 8 バイトがレイアウトの頭
    // （`ObjBuf`）のポインタで、頭の決まった位置に領域のポインタと長さがある
    if fn_defs.contains("@_ar_list_len_obj(") || fn_defs.contains("@_ar_list_get_obj(") || fn_defs.contains("@_ar_list_push_obj(") {
        use crate::interpreter::value::{
            list_block::OBJ_BUF, LIST_TAG_OBJ, OBJ_BUF_CAP_OFFSET, OBJ_BUF_LEN_OFFSET, OBJ_BUF_PTR_OFFSET, OBJ_BUF_SHARES_OFFSET,
        };
        use crate::interpreter::value::block::CLASS_OFFSET;
        if fn_defs.contains("@_ar_list_len_obj(") {
            out.push_str(&format!(
                "
define internal i64 @_ar_list_len_obj(ptr %slot) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, {LIST_TAG_OBJ}
  br i1 %other, label %no, label %len
len:
  %bfp = getelementptr inbounds i8, ptr %b, i64 {OBJ_BUF}
  %buf = load ptr, ptr %bfp, align 8
  %lp = getelementptr inbounds i8, ptr %buf, i64 {OBJ_BUF_LEN_OFFSET}
  %n = load i64, ptr %lp, align 8
  ret i64 %n
no:
  ret i64 -1
}}
"
            ));
        }
        // 作りたてのインスタンスの持っているポインタ `e` を末尾に書く（3-11 の ⅵ）: `list` が書ける状態（借用・共有中のフラグが無い）で、タグがポインタの
        // 並びで、エラーが積まれておらず、並びを `for` の入口と共有しておらず（共有の数が 1・`ObjRun::unique` と同じ読み）、容量の内なら、
        // 書いて長さを 1 つ足して真（参照は並びへ移る）。ほかは何もせず偽（呼ぶ側が field 146 で入れる）
        if fn_defs.contains("@_ar_list_push_obj(") {
            out.push_str(&format!(
                "
define internal i1 @_ar_list_push_obj(ptr %slot, ptr %e, ptr %pf) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, {LIST_TAG_OBJ}
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %bad0 = or i1 %busy, %other
  %bad = or i1 %bad0, %pend
  br i1 %bad, label %no, label %run
run:
  %bfp = getelementptr inbounds i8, ptr %b, i64 {OBJ_BUF}
  %buf = load ptr, ptr %bfp, align 8
  %sp = getelementptr inbounds i8, ptr %buf, i64 {OBJ_BUF_SHARES_OFFSET}
  %sh = load atomic i64, ptr %sp acquire, align 8
  %shared = icmp ne i64 %sh, 1
  %lp = getelementptr inbounds i8, ptr %buf, i64 {OBJ_BUF_LEN_OFFSET}
  %len = load i64, ptr %lp, align 8
  %cp = getelementptr inbounds i8, ptr %buf, i64 {OBJ_BUF_CAP_OFFSET}
  %cap = load i64, ptr %cp, align 8
  %full = icmp uge i64 %len, %cap
  %stop = or i1 %shared, %full
  br i1 %stop, label %no, label %put
put:
  %dp = getelementptr inbounds i8, ptr %buf, i64 {OBJ_BUF_PTR_OFFSET}
  %data = load ptr, ptr %dp, align 8
  %ep = getelementptr inbounds ptr, ptr %data, i64 %len
  store ptr %e, ptr %ep, align 8
  %len1 = add i64 %len, 1
  store i64 %len1, ptr %lp, align 8
  ret i1 true
no:
  ret i1 false
}}
"
            ));
        }
        // 要素のブロック: `list` が書ける状態（借用・共有中のフラグが無い）で、エラーが積まれておらず、添字が範囲の内（負なら長さを足す）で、要素の
        // バイト 8〜15（クラスの型記述子）が照合のセル `cell` と同じで、要素を書くために借りている者がいない（バイト 0〜7 が負でない）ときだけブロックのポインタ。ほかは空
        if fn_defs.contains("@_ar_list_get_obj(") {
            out.push_str(&format!(
                "
define internal ptr @_ar_list_get_obj(ptr %slot, i64 %idx, ptr %cell, ptr %pf) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, {LIST_TAG_OBJ}
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %bad0 = or i1 %busy, %other
  %bad = or i1 %bad0, %pend
  br i1 %bad, label %no, label %range
range:
  %bfp = getelementptr inbounds i8, ptr %b, i64 {OBJ_BUF}
  %buf = load ptr, ptr %bfp, align 8
  %lp = getelementptr inbounds i8, ptr %buf, i64 {OBJ_BUF_LEN_OFFSET}
  %len = load i64, ptr %lp, align 8
  %neg = icmp slt i64 %idx, 0
  %wrapped = add i64 %idx, %len
  %i = select i1 %neg, i64 %wrapped, i64 %idx
  %in = icmp ult i64 %i, %len
  br i1 %in, label %at, label %no
at:
  %dp = getelementptr inbounds i8, ptr %buf, i64 {OBJ_BUF_PTR_OFFSET}
  %data = load ptr, ptr %dp, align 8
  %ep = getelementptr inbounds ptr, ptr %data, i64 %i
  %e = load ptr, ptr %ep, align 8
  %cp = getelementptr inbounds i8, ptr %e, i64 {CLASS_OFFSET}
  %cw = load i64, ptr %cp, align 8
  %cv = load atomic i64, ptr %cell monotonic, align 8
  %same = icmp eq i64 %cw, %cv
  %w0 = load i64, ptr %e, align 8
  %free = icmp sge i64 %w0, 0
  %ok = and i1 %same, %free
  br i1 %ok, label %yes, label %no
yes:
  ret ptr %e
no:
  ret ptr null
}}
"
            ));
        }
    }
    out
}

impl GenCtx<'_> {
    /// `for <target> in x.f`（数のリストのスロット）の本体 `body` が、リストにも外の何にも触れないか（写さずに回ってよいか・3-3 の ⅱ）。
    /// 当てはまるのは、数のローカル変数（`target` を含む）への代入・複合代入（`+` / `-` / `*`）、条件が数の比べ（とその `and` / `or`）の `if`、`break` /
    /// `continue` / `pass` だけからなる本体。値は数のリテラル・数のローカル変数とその `+` / `-` / `*` / 符号反転だけ。
    /// ⚠ 呼び出し・属性・添字・宣言・入れ子のループ・`return` は入れない（利用者のコードが走るとリストが変わりうる・作り直されうる）。
    ///
    /// 例: `for e in self.trail: s += e` は真、`for e in self.trail: self.trail.append(e)` は偽
    pub(super) fn inert_num_body(&self, body: &[Stmt], target: &str) -> bool {
        body.iter().all(|st| self.inert_num_stmt(st, target))
    }

    fn inert_num_stmt(&self, st: &Stmt, target: &str) -> bool {
        let num_local = |name: &str| {
            name == target || self.locals.get(name).is_some_and(|(_, t)| matches!(t, Ty::Int | Ty::Float))
        };
        match st {
            Stmt::Assign { name, value, .. } => num_local(name) && self.inert_num_expr(value, target),
            Stmt::CompoundAssign { name, op, value, .. } => {
                matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul) && num_local(name) && self.inert_num_expr(value, target)
            }
            Stmt::If { branches, else_body, .. } => {
                branches.iter().all(|(c, b)| self.inert_num_cond(c, target) && self.inert_num_body(b, target))
                    && else_body.as_ref().is_none_or(|b| self.inert_num_body(b, target))
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Pass => true,
            _ => false,
        }
    }

    /// 数の比べ（`<` / `>` / `<=` / `>=` / `==` / `!=`）で両辺が [`Self::inert_num_expr`] のもの、とその `and` / `or`。
    fn inert_num_cond(&self, e: &Expr, target: &str) -> bool {
        match e {
            Expr::BinOp { op: BinOp::And | BinOp::Or, left, right, .. } => {
                self.inert_num_cond(left, target) && self.inert_num_cond(right, target)
            }
            Expr::BinOp { op, left, right, .. } => {
                matches!(op, BinOp::Lt | BinOp::Gt | BinOp::LtEq | BinOp::GtEq | BinOp::Eq | BinOp::NotEq)
                    && self.inert_num_expr(left, target)
                    && self.inert_num_expr(right, target)
            }
            _ => false,
        }
    }

    /// 数のリテラル・数のローカル変数（`target` を含む）と、その `+` / `-` / `*` / 符号反転（[`GenCtx::numeric_leaf`] にループ変数を足したもの）。
    fn inert_num_expr(&self, e: &Expr, target: &str) -> bool {
        match e {
            Expr::Ident { name, .. } if name == target => true,
            Expr::UnaryOp { op: UnaryOp::Neg, operand } => self.inert_num_expr(operand, target),
            Expr::BinOp { op, left, right, .. } => {
                matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
                    && self.inert_num_expr(left, target)
                    && self.inert_num_expr(right, target)
            }
            e => self.numeric_leaf(e),
        }
    }

    /// スロットのポインタ `slot`（空なら従来の経路）の `list` へ数 `bits`（`i64` のビット・`float` なら `bitcast` 済み）を足す。
    /// `float_kind` は値が `float` か（偽なら `int`）。容量の内で書けるならその場で書き（[`coll_helpers`] の `@_ar_list_push_num`）、
    /// 書けなければ `CB_LIST_PUSH_NUM_AT`（`slot` が空なら `list_h` のハンドルで追加する）。
    ///
    /// 例: `self.emit_inline_list_push_num(&a, &lh, &bits, true)`（`x.trail.append(e)`・`e: float`）
    pub(super) fn emit_inline_list_push_num(&mut self, slot: &str, list_h: &str, bits: &str, float_kind: bool) {
        use crate::interpreter::value::{LIST_TAG_F64, LIST_TAG_I64};
        let tag = if float_kind { LIST_TAG_F64 } else { LIST_TAG_I64 };
        let pf = self.pending_flag_ptr();
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_list_push_num(ptr {slot}, i64 {bits}, i64 {tag}, ptr {pf})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        self.call_cb(CB_LIST_PUSH_NUM_AT, &[
            format!("ptr {slot}"),
            format!("i64 {list_h}"),
            format!("i64 {bits}"),
            format!("i32 {}", i32::from(float_kind)),
        ]);
        self.br(&b_done);
        self.start_block(&b_done);
    }
}
