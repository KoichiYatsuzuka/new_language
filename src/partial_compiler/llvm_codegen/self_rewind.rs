// llvm_codegen/self_rewind.rs — 自分で巻き戻す関数（object_memory_plan.md 3-14 の ⅱ）。
//
// 呼ばれた側がアリーナへ積みうる（`pushing_fns`）と、呼ぶ側は呼び出しの前後で保存点を取って巻き戻す（2 つのコールバック）。
// 積む箇所が低速パス（ポインタの取れないとき・生成の確保に失敗したとき）にしか無い関数でも、呼ぶたびにこれを払っていた（gate の
// 生成した値のスロットを読む関数を呼ぶループ・`World.trail_total` の `b.trail_sum()`）。
//
// 結果がアリーナのスロットにならない関数（`int` / `float` / `bool` / `None` を返す関数・真偽値と `None` は決まった持ち手）は、本体が
// 自分で巻き戻す:
// - 領域 `%_fsr`（入口で -1）。積む箇所（`GenCtx::note_push` / `call_cb` が数える箇所）の前で `@_ar_lazy_save` を呼び、領域が -1
//   なら保存点を取って書く（初めの 1 回だけコールバック・あとは読んで比べるだけ）
// - 本体の中で取ったほかの保存点（ループ・低速パス・例外の経路・呼び出しの前）は、場所が -1 ならその値を書く（コールバックなし）。
//   ⚠ 書かないと、場所を取る前に取った保存点まで巻き戻した後の積む値が、場所より下に来て巻き戻されない
// - 戻る前（本体の全部の `ret` の前）に `@_ar_lazy_rewind` を呼び、場所が保存点（0 以上）ならそこまで巻き戻す
// 呼ぶ側は保存点を取らない（`pushing_fns` に入れない）。低速パスを通らなかった呼び出しは何も呼ばない。
//
// VM から呼ばれたとき（`_tl` の入口）も同じく巻き戻す（インタープリターも呼び出しを抜けるときに入ったときの長さまで巻き戻すので、
// 積んだ呼び出しでは 2 つのコールバックが余る）。⚠ 以前は `_tl` がスレッドごとのフラグを立て、本体が入口で読んで下ろして巻き戻しを
// 省いていた。省けたのは gate の全部の正常系でアリーナのコールバック 22.9 万回のうち 378 回で、入口で毎回フラグを読み書きする分、
// 速度の調査のベンチの k4（`len(b.label())`）が 5 % 遅くなったのでやめた（3-14 の ⅱ で測った）。
//
// 場所がいつも本体の積んだ値の最も下を指す理由: 場所を書くのは、本体の初めての積む箇所の前か、初めて取った保存点のどちらか
// 早い方。アリーナがその後で場所より短くなるのは、この本体で取った保存点まで巻き戻すときだけで、その保存点は場所より後に
// 取った（＝領域以上）か、領域そのもの。呼ばれた関数は入口の長さより下を巻き戻さない。
//
// 領域の読み書きは全部 `volatile`: 読むのは低速パスと戻る前だけなので、メモリに置いたままにする。`volatile` でないと LLVM が領域を
// レジスタに上げ、高速パスのループの間も 1 つ占めて、ほかの値がスタックへ溢れる（`World.total_energy` のループで 1 回に 2 つの
// 退避・k2 が 1 割遅くなった・3-14 の ⅱ で測った）。コールバックを呼ぶ部分は `noinline cold` の関数に出す。
//
// どの経路でも積む本体（入口からどの `ret` へも積む箇所を通らずには行けない・[`pushes_on_every_path`]）は自分で巻き戻すのをやめ、
// 今までどおり呼ぶ側が保存点を取る: 呼ぶたびに保存点と巻き戻しを払うのは同じで、本体に場所の読み書きが増えるだけ（`for b in
// self.bodies` の `World.total_energy`・速度の調査のベンチの k2 が数 % 遅くなった）。領域の行には `; sr` を付けて、やめるときに
// 消す。⚠ `_fast` の変種はやめない（呼ぶ側は `_impl` の `pushing_fns` を見るので、`_impl` が自分で巻き戻すなら `_fast` も巻き戻す）。
//
// 戻り値を持っているポインタで返す関数の本体（`@f_own`・`owned_returns.rs`）も自分で巻き戻す（3-14 の ⅴ）: 戻る前に、領域が保存点なら
// 結果のハンドル（ポインタで返す経路は 0）だけを残して巻き戻す（`@_ar_lazy_rewind_own`）。ポインタで返す経路は何も残さないので、呼ぶ側は
// ポインタが null のときだけ積んだと数える（反復ごとに巻き戻すループの「この反復で積んだ」のフラグも、そのときだけ立てる）。⚠ 以前は呼ぶ側が
// 呼ぶたびにフラグを立て、高速パスしか通らない `p = make(i + 1)` のループでも反復ごとに `CB_COMPACT_MANY` を払っていた。
//
// 関数:
// - [`self_rewind_ret`]: 戻り値の注釈が自分で巻き戻せる型か
// - [`rewind_helpers`]: 使った補助関数（`@_ar_lazy_save` / `@_ar_lazy_rewind` とコールバックを呼ぶ部分）の定義
// - [`pushes_on_every_path`]: 本体がどの経路でも積むか
// - `GenCtx::begin_self_rewind` / `note_push` / `sr_lazy_save` / `sr_note_save` / `finish_self_rewind`

use super::*;

/// 自分で巻き戻す関数の領域（本体の入口で確保する `i64`）。-1: まだ取っていない・0 以上: 保存点。
const SR_SLOT: &str = "%_fsr";

/// 領域のために本体へ足した行のフラグ（行末の注釈）。自分で巻き戻すのをやめるときにこのフラグの行を消す。
const SR_LINE_MARK: &str = " ; sr";

/// 本体 `body`（`entry` の行から始まる。ブロックの名前は行頭の `名前:`）が、入口からどの `ret` へ行くにも `@_ar_lazy_save`
/// の行を通るか。分岐先は行の中の `label %名前` で読む。
///
/// 例: `"  call void @_ar_lazy_save(ptr %_fsr) ; sr\n  ret i64 0\n"` → `true`、
///     `"  br i1 %c, label %a, label %b\n\na:\n  ret i64 0\n\nb:\n  call void @_ar_lazy_save(ptr %_fsr) ; sr\n  ret i64 1\n"` → `false`
pub(super) fn pushes_on_every_path(body: &str) -> bool {
    // (名前, 行) の並び。最初のブロックは入口（名前なし）
    let mut blocks: Vec<(&str, Vec<&str>)> = vec![("", Vec::new())];
    for line in body.lines() {
        let is_label = !line.starts_with(' ') && line.ends_with(':') && !line.starts_with(';');
        if is_label {
            blocks.push((line.trim_end_matches(':'), Vec::new()));
        } else if let Some(last) = blocks.last_mut() {
            last.1.push(line);
        }
    }
    let index: HashMap<&str, usize> = blocks.iter().enumerate().map(|(i, (name, _))| (*name, i)).collect();
    let mut seen = vec![false; blocks.len()];
    let mut stack = vec![0usize];
    while let Some(i) = stack.pop() {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        let lines = &blocks[i].1;
        if lines.iter().any(|l| l.contains("@_ar_lazy_save(")) {
            continue;
        }
        if lines.iter().any(|l| l.starts_with("  ret ")) {
            return false;
        }
        for line in lines {
            for (pos, _) in line.match_indices("label %") {
                let rest = &line[pos + "label %".len()..];
                let name = rest.split(|c: char| c == ',' || c == ' ' || c == ']').next().unwrap_or("");
                match index.get(name) {
                    Some(&j) => stack.push(j),
                    // 名前の分からない分岐先は積まずに戻りうるとみなす（自分で巻き戻すのは常に正しい）
                    None => return false,
                }
            }
        }
    }
    true
}

/// 戻り値の注釈 `ret_ann` が、結果がアリーナのスロットにならない型か: `int` / `float`（生の値）、`bool` / `None`（決まった持ち手）。
/// 注釈の無い関数は含めない（推論した型は生成コードの型と限らない）。
///
/// 例: `self_rewind_ret(Some("float"))` → `true`、`self_rewind_ret(Some("str"))` → `false`
pub(super) fn self_rewind_ret(ret_ann: Option<&str>) -> bool {
    matches!(ann_ty(ret_ann), Ty::Int | Ty::Float) || matches!(ret_ann, Some("bool") | Some("None"))
}

/// 本体が呼んだ補助関数（`fn_defs` に呼び出しがあるもの）の定義。比べる部分は `alwaysinline`（LLVM が呼ぶ箇所へ展開する）、
/// コールバックを呼ぶ部分は `noinline cold`。
/// - `@_ar_lazy_save(ptr %slot)`: 領域が -1 なら保存点（`arena_save`）を取って書く（`@_ar_take_save`）
/// - `@_ar_lazy_rewind(ptr %slot)`: 領域が保存点（0 以上）ならそこまで巻き戻す（`@_ar_do_rewind`・`arena_compact`・残す値なし）
pub(super) fn rewind_helpers(fn_defs: &str) -> String {
    let mut out = String::new();
    if fn_defs.contains("@_ar_lazy_save(") {
        out.push_str(&format!(
            "\ndefine internal void @_ar_lazy_save(ptr %slot) alwaysinline {{
entry:
  %v = load volatile i64, ptr %slot, align 8
  %none = icmp eq i64 %v, -1
  br i1 %none, label %take, label %done
take:
  call void @_ar_take_save(ptr %slot)
  br label %done
done:
  ret void
}}

define internal void @_ar_take_save(ptr %slot) noinline cold {{
entry:
  %cb = load ptr, ptr @CB
  %fp = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 {CB_ARENA_SAVE}
  %f = load ptr, ptr %fp
  %s = call i64 () %f()
  store volatile i64 %s, ptr %slot, align 8
  ret void
}}
"
        ));
    }
    if fn_defs.contains("@_ar_lazy_rewind_own(") {
        out.push_str(&format!(
            "\ndefine internal {{ ptr, i64 }} @_ar_lazy_rewind_own(ptr %slot, {{ ptr, i64 }} %pair) alwaysinline {{
entry:
  %v = load volatile i64, ptr %slot, align 8
  %taken = icmp sge i64 %v, 0
  br i1 %taken, label %rewind, label %done
rewind:
  %h = extractvalue {{ ptr, i64 }} %pair, 1
  %k = call i64 @_ar_do_rewind_keep(i64 %h, i64 %v)
  %kept = insertvalue {{ ptr, i64 }} %pair, i64 %k, 1
  br label %done
done:
  %r = phi {{ ptr, i64 }} [ %pair, %entry ], [ %kept, %rewind ]
  ret {{ ptr, i64 }} %r
}}

define internal i64 @_ar_do_rewind_keep(i64 %h, i64 %v) noinline cold {{
entry:
  %cb = load ptr, ptr @CB
  %fp = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 {CB_ARENA_COMPACT}
  %f = load ptr, ptr %fp
  %r = call i64 (i64, i64) %f(i64 %h, i64 %v)
  ret i64 %r
}}
"
        ));
    }
    if fn_defs.contains("@_ar_lazy_rewind(") {
        out.push_str(&format!(
            "\ndefine internal void @_ar_lazy_rewind(ptr %slot) alwaysinline {{
entry:
  %v = load volatile i64, ptr %slot, align 8
  %taken = icmp sge i64 %v, 0
  br i1 %taken, label %rewind, label %done
rewind:
  call void @_ar_do_rewind(i64 %v)
  br label %done
done:
  ret void
}}

define internal void @_ar_do_rewind(i64 %v) noinline cold {{
entry:
  %cb = load ptr, ptr @CB
  %fp = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 {CB_ARENA_COMPACT}
  %f = load ptr, ptr %fp
  %r = call i64 (i64, i64) %f(i64 0, i64 %v)
  ret void
}}
"
        ));
    }
    out
}

/// `body` の全部の `ret` の行の前に `@_ar_lazy_rewind` の呼び出しを差し込む（[`GenCtx::finish_self_rewind`]）。
///
/// 例: `"  %_r1 = add i64 1, 2\n  ret i64 %_r1\n"` → `"  %_r1 = add i64 1, 2\n  call void @_ar_lazy_rewind(ptr %_fsr)\n  ret i64 %_r1\n"`
/// 持っているポインタで返す本体（`ret { ptr, i64 } %x`）では、結果のハンドルを残して巻き戻した組を返す（`@_ar_lazy_rewind_own`・3-14 の ⅴ）:
/// `"  ret { ptr, i64 } %_r3\n"` → `"  %_srk0 = call { ptr, i64 } @_ar_lazy_rewind_own(ptr %_fsr, { ptr, i64 } %_r3)\n  ret { ptr, i64 } %_srk0\n"`
fn insert_rewinds(body: &str) -> String {
    const PAIR_RET: &str = "  ret { ptr, i64 } ";
    let mut out = String::with_capacity(body.len() + 256);
    let mut kept = 0usize;
    for line in body.split_inclusive('\n') {
        if let Some(v) = line.strip_prefix(PAIR_RET) {
            // 例外で抜ける戻りの印（`status_ret.rs`）は書き換えた `ret` の行に残す
            let v = v.trim_end();
            let (v, mark) = match v.strip_suffix(super::status_ret::EXC_RET_MARK) {
                Some(v) => (v.trim_end(), super::status_ret::EXC_RET_MARK),
                None => (v, ""),
            };
            out.push_str(&format!(
                "  %_srk{kept} = call {{ ptr, i64 }} @_ar_lazy_rewind_own(ptr {SR_SLOT}, {{ ptr, i64 }} {v})\n{PAIR_RET}%_srk{kept}{mark}\n"
            ));
            kept += 1;
            continue;
        }
        if line.starts_with("  ret ") {
            out.push_str(&format!("  call void @_ar_lazy_rewind(ptr {SR_SLOT})\n"));
        }
        out.push_str(line);
    }
    out
}

/// 領域のために足した行（行末が [`SR_LINE_MARK`]）を `body` から消す（自分で巻き戻すのをやめた本体・[`GenCtx::finish_self_rewind`]）。
///
/// 例: `"  call void @_ar_lazy_save(ptr %_fsr) ; sr\n  ret i64 0\n"` → `"  ret i64 0\n"`
fn strip_sr_lines(body: &str) -> String {
    body.split_inclusive('\n').filter(|l| !l.trim_end().ends_with(SR_LINE_MARK)).collect()
}

/// 自分で巻き戻す本体の入口の行: 領域を -1（まだ取っていない）にする。
fn entry_lines() -> String {
    format!("  store volatile i64 -1, ptr {SR_SLOT}, align 8\n")
}

impl<'a> GenCtx<'a> {
    /// 本体を出し始めるときに呼ぶ: 戻り値の注釈 `ret_ann` が [`self_rewind_ret`] なら、この本体を自分で巻き戻す本体にする。
    /// typed の変種はコールバックを持たないので対象にしない。
    /// 戻り値を持っているポインタで返す本体（`own_ret`・3-14 の ⅴ）も対象にする。
    pub(super) fn begin_self_rewind(&mut self, ret_ann: Option<&str>) {
        self.self_rewind = !self.typed_mode && (self_rewind_ret(ret_ann) || self.own_ret.is_some());
        self.sr_used = false;
    }

    /// アリーナへ積む箇所を 1 つ数える。自分で巻き戻す本体なら、その前で場所の保存点を取る（初めの 1 回だけ）。
    /// ⚠ 積む箇所は必ずここか `call_cb` で数える（数えずに積むと、領域より下に積んだ値が巻き戻されない）。
    pub(super) fn note_push(&mut self) {
        self.push_sites += 1;
        self.sr_lazy_save();
        self.mark_loops_dirty();
    }

    /// 囲んでいる反復ごとに巻き戻すループの全部に「この反復で積んだ」のフラグを立てる（object_memory_plan.md 3-14 の ⅳ・`loop_dirty`）。
    /// 外のループも立てる（内のループの巻き戻しが残した値は、外の反復の終わりに捨てる）。届かない位置では何もしない。
    fn mark_loops_dirty(&mut self) {
        if self.terminated {
            return;
        }
        self.loop_lazy_saves();
        for m in self.enclosing_marks() {
            self.ec(&format!("store i8 1, ptr {}{}", m.dirty, m.tag));
        }
    }

    /// 囲んでいる反復ごとに巻き戻すループのフラグ（外から）。
    fn enclosing_marks(&self) -> Vec<LoopMark> {
        let n = self.loop_stack.len().min(self.loop_dirty.len());
        self.loop_dirty[..n].iter().flatten().cloned().collect()
    }

    /// 囲んでいる、保存点を遅らせて取るループ（3-14 の ⅶ）の場所が -1 なら、外のループから順に保存点を取って書く（`@_ar_lazy_save`）。
    /// 積む箇所の前で呼ぶ（`note_push` のフラグ・[`Self::note_own_call_before`]）。外のループの領域は内のループの領域以下になる。
    fn loop_lazy_saves(&mut self) {
        if self.terminated {
            return;
        }
        for m in self.enclosing_marks() {
            if let Some(slot) = &m.lazy {
                self.ec(&format!("call void @_ar_lazy_save(ptr {slot}){}", m.tag));
            }
        }
    }

    /// 本体で取った保存点 `save`（`CB_ARENA_SAVE` の結果）を、囲んでいる保存点を遅らせて取るループの場所のうち -1 のものに書く
    /// （3-14 の ⅶ・[`Self::sr_note_save`] と同じ理由: 書かないと、その保存点まで巻き戻した後に積む値が場所より下に来る）。
    pub(super) fn loop_note_save(&mut self, save: &str) {
        if self.terminated {
            return;
        }
        for m in self.enclosing_marks() {
            let Some(slot) = &m.lazy else { continue };
            let tag = &m.tag;
            let (old, next, none, pick) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{old} = load volatile i64, ptr {slot}, align 8{tag}"));
            // 領域が -1 か（`sr_note_save` と同じく全部の bit を反して 0 と比べる）
            self.ec(&format!("{next} = xor i64 {old}, -1{tag}"));
            self.ec(&format!("{none} = icmp eq i64 {next}, 0{tag}"));
            self.ec(&format!("{pick} = select i1 {none}, i64 {save}, i64 {old}{tag}"));
            self.ec(&format!("store volatile i64 {pick}, ptr {slot}, align 8{tag}"));
        }
    }

    /// 持っているポインタで返す自分で巻き戻す関数（`own_rewinding_fns`）の呼び出しの積む箇所を数える（3-14 の ⅴ）。呼ぶ前に
    /// [`Self::note_own_call_before`]、呼んだ後に [`Self::note_own_call_after`]（`blk`: 返ったポインタ）を呼ぶ。積むのはハンドルで返した
    /// 経路（ポインタが null）の結果のスロットだけなので、ループの「この反復で積んだ」のフラグはそのときだけ立てる（フラグに null かを `or` する）。
    pub(super) fn note_own_call_before(&mut self) {
        self.push_sites += 1;
        self.sr_lazy_save();
        self.loop_lazy_saves();
    }

    /// [`Self::note_own_call_before`] の対。
    pub(super) fn note_own_call_after(&mut self, blk: &str) {
        if self.terminated || self.enclosing_marks().is_empty() {
            return;
        }
        let null = self.fresh_reg();
        self.ec(&format!("{null} = icmp eq ptr {blk}, null"));
        self.note_pushed_if(&null);
    }

    /// 囲んでいる反復ごとに巻き戻すループの全部の「この反復で積んだ」のフラグに、`i1` の値 `cond` を `or` する（積む箇所の後で、実際に
    /// 積んだかが分かるとき・[`Self::note_own_call_after`] と `let` のコピー（3-14 の ⅷ））。積む箇所の数と保存点は前で数えておく。
    pub(super) fn note_pushed_if(&mut self, cond: &str) {
        if self.terminated {
            return;
        }
        let marks = self.enclosing_marks();
        if marks.is_empty() {
            return;
        }
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = zext i1 {cond} to i8"));
        for m in marks {
            let (d, tag) = (m.dirty, m.tag);
            let (old, new) = (self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{old} = load i8, ptr {d}{tag}"));
            self.ec(&format!("{new} = or i8 {old}, {bit}{tag}"));
            self.ec(&format!("store i8 {new}, ptr {d}{tag}"));
        }
    }

    /// 自分で巻き戻す本体で、場所の保存点を取っていなければ取る（`@_ar_lazy_save`）。届かない位置では何もしない。
    pub(super) fn sr_lazy_save(&mut self) {
        if self.self_rewind && !self.terminated {
            self.sr_used = true;
            self.ec(&format!("call void @_ar_lazy_save(ptr {SR_SLOT}){SR_LINE_MARK}"));
        }
    }

    /// 自分で巻き戻す本体で取った保存点 `save`（`CB_ARENA_SAVE` の結果）を、場所が -1 なら場所に書く（コールバックなし）。
    pub(super) fn sr_note_save(&mut self, save: &str) {
        if !self.self_rewind || self.terminated {
            return;
        }
        self.sr_used = true;
        let (old, next, none, pick) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{old} = load volatile i64, ptr {SR_SLOT}, align 8{SR_LINE_MARK}"));
        // 領域が -1 か（全部の bit を反すと 0）。⚠ `icmp eq .., -1` と書かない（`VIEW_ITER` のフラグと比べる行と同じ形になる）。
        //   `add .., 1` も参照カウントを足す行と同じ形になる
        self.ec(&format!("{next} = xor i64 {old}, -1{SR_LINE_MARK}"));
        self.ec(&format!("{none} = icmp eq i64 {next}, 0{SR_LINE_MARK}"));
        self.ec(&format!("{pick} = select i1 {none}, i64 {save}, i64 {old}{SR_LINE_MARK}"));
        self.ec(&format!("store volatile i64 {pick}, ptr {SR_SLOT}, align 8{SR_LINE_MARK}"));
    }

    /// 本体を出し終えたとき（`fn_defs` へ書く前）に呼ぶ: 領域を使ったなら、入口で確保してフラグから始め、全部の `ret` の前で巻き戻す。
    /// `may_give_up` なら、どの経路でも積む本体（[`pushes_on_every_path`]）は領域の行を消して自分で巻き戻すのをやめる。
    ///
    /// 戻り値: `Some(true)` 自分で巻き戻す（呼ぶ側は保存点を取らない）・`Some(false)`
    /// やめた（呼ぶ側が保存点を取る）・`None` 自分で巻き戻す本体でないか、場所を使わなかった。
    pub(super) fn finish_self_rewind(&mut self, may_give_up: bool) -> Option<bool> {
        let sr = std::mem::take(&mut self.self_rewind);
        let used = std::mem::take(&mut self.sr_used);
        if !sr || !used {
            return None;
        }
        if may_give_up && pushes_on_every_path(&self.code_buf) {
            self.code_buf = strip_sr_lines(&self.code_buf);
            return Some(false);
        }
        self.alloca_buf.push_str(&format!("  {SR_SLOT} = alloca i64, align 8\n"));
        let body = insert_rewinds(&self.code_buf);
        self.code_buf = format!("{}{body}", entry_lines());
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 結果がアリーナのスロットにならない注釈だけが対象。
    #[test]
    fn only_results_outside_the_arena_rewind_themselves() {
        for ann in ["int", "float", "bool", "None", "int32", "float64"] {
            assert!(self_rewind_ret(Some(ann)), "{ann}");
        }
        for ann in [None, Some("str"), Some("list[int]"), Some("Vec3"), Some("Any")] {
            assert!(!self_rewind_ret(ann), "{ann:?}");
        }
    }

    /// どの経路でも積むかは、積む箇所を通らずに `ret` へ行けるかで決まる（ループで戻る分岐・入口のブロック・名前の分からない分岐先）。
    #[test]
    fn bodies_pushing_on_every_path_are_found() {
        let save = format!("  call void @_ar_lazy_save(ptr %_fsr){SR_LINE_MARK}\n");
        // 入口で積む
        assert!(pushes_on_every_path(&format!("{save}  ret i64 0\n")));
        // 片方の経路だけで積む
        let one_side = format!("  br i1 %c, label %a, label %b\n\na:\n  ret i64 0\n\nb:\n{save}  ret i64 1\n");
        assert!(!pushes_on_every_path(&one_side));
        // 両方の経路で積む（合流してから戻る・ループの頭へ戻る分岐を含む）
        let both = format!(
            "  br i1 %c, label %a, label %b\n\na:\n{save}  br label %j\n\nb:\n{save}  br label %j\n\nj:\n  br i1 %d, label %a, label %x\n\nx:\n  ret i64 1\n"
        );
        assert!(pushes_on_every_path(&both));
        // 積む前に戻る経路がある（例外の経路）
        let early = format!("  br i1 %e, label %err, label %go\n\nerr:\n  ret i64 -1\n\ngo:\n{save}  ret i64 0\n");
        assert!(!pushes_on_every_path(&early));
        // 名前の分からない分岐先は積まずに戻りうるとみなす
        assert!(!pushes_on_every_path("  br label %nowhere\n"));
    }

    /// `ret` の行ごとに巻き戻しの呼び出しを 1 つ差し込み、ほかの行は変えない。
    #[test]
    fn rewinds_are_inserted_before_every_return() {
        let body = "  %_r1 = add i64 1, 2\n  br i1 %c, label %a, label %b\n\na:\n  ret i64 %_r1\n\nb:\n  ret i64 -2\n";
        let out = insert_rewinds(body);
        assert_eq!(out.matches("call void @_ar_lazy_rewind(ptr %_fsr)\n  ret ").count(), 2, "{out}");
        assert_eq!(out.replace("  call void @_ar_lazy_rewind(ptr %_fsr)\n", ""), body);
    }

    /// 補助関数は使ったものだけ定義する。巻き戻すのは場所が保存点（0 以上）のときだけ。コールバックは `noinline cold` の関数から呼ぶ。
    #[test]
    fn helpers_are_defined_only_when_called() {
        assert_eq!(rewind_helpers("define i64 @f_impl() {\n  ret i64 0\n}\n"), "");
        let h = rewind_helpers("  call void @_ar_lazy_rewind(ptr %_fsr)\n");
        assert!(h.contains("define internal void @_ar_lazy_rewind(ptr %slot) alwaysinline"), "{h}");
        assert!(h.contains("%taken = icmp sge i64 %v, 0"), "{h}");
        assert!(!h.contains("@_ar_lazy_save") && !h.contains("@_ar_take_save"), "{h}");
        assert!(h.contains("define internal void @_ar_do_rewind(i64 %v) noinline cold"), "{h}");
        assert!(h.contains(&format!("i32 0, i32 {CB_ARENA_COMPACT}")), "{h}");
        let s = rewind_helpers(&format!("  call void @_ar_lazy_save(ptr %_fsr){SR_LINE_MARK}\n"));
        assert!(s.contains("define internal void @_ar_take_save(ptr %slot) noinline cold"), "{s}");
        assert!(s.contains(&format!("i32 0, i32 {CB_ARENA_SAVE}")) && !s.contains("@_ar_lazy_rewind"), "{s}");
    }

    /// どの経路でも積む本体はやめて領域の行を全部消し、ほかの本体は入口で領域を -1 にして全部の `ret` の前で巻き戻す。
    #[test]
    fn finishing_gives_up_bodies_that_always_push() {
        let mark = SR_LINE_MARK;
        let note = format!("  %_r2 = load volatile i64, ptr %_fsr, align 8{mark}\n  store volatile i64 %_r2, ptr %_fsr, align 8{mark}\n");
        let save = format!("  call void @_ar_lazy_save(ptr %_fsr){mark}\n");
        let always = format!("  %_r1 = add i64 1, 2\n{note}{save}  ret i64 %_r1\n");
        assert!(pushes_on_every_path(&always));
        assert_eq!(strip_sr_lines(&always), "  %_r1 = add i64 1, 2\n  ret i64 %_r1\n");
        assert_eq!(entry_lines(), "  store volatile i64 -1, ptr %_fsr, align 8\n");
    }
}
