// llvm_codegen/type_tests.rs — ポインタで持つ値とタグ付きのスロットの `x is T` を機械語で判定する（object_memory_plan.md 3-27 の ⅱ）。
//
// - インスタンスのブロック（ポインタ `p`・空でない）: クラスが静的に決まり、答えが名前だけで決まるなら（[`GenCtx::is_type_of_class`]）定数。ほかは `p` の
//   型記述子（ブロックのバイト 8〜15）を箇所ごとの 4 組の IC（`@_istN`・`[4 x i64]`・要素は「型記述子 | 答え」）と照らす。外れたら今までの経路
//   （値をハンドルにして `CB_IS_TYPE_IC`）で答え、このスレッドにエラーが積まれていなければ IC の先頭へ入れる（ほかを 1 つずつ後ろへずらし、末尾を捨てる）。
//   型記述子はクラスごとに 1 つで解放しない（D-12）。64 バイト境界なので下位 1 bit が空き、答えは型記述子と名前だけで決まる（`ar_is_type_ic` と同じ）。
//   Arrow のクラスはクラスを継承しない（trait だけ）ので、先祖の配列を引かなくても、型記述子ごとの答えを覚えれば足りる。
// - タグ付きのスロットの値（`r.f is T`・`f` は `Any` / Union などのタグ付きのスロット）: タグが `None` / `int` / `float` / `bool` / `str` なら答えは名前だけで
//   決まる（実行時と同じ表 `primitive_ann_matches` を見本の値で引く。表に無い名前は今までの経路）。インスタンスなら上の IC。ほかのタグは今までの経路。
//
// ⚠ IC の要素は 1 つずつ不可分に読み書きする（`monotonic`）。ほかのスレッドと同時に入れると要素が重なったり 1 つ落ちたりするが、どの要素も
//   「型記述子 | その答え」の組なので、誤った答えは返さない。

use crate::ast::Expr;

use super::*;

/// IC の組の数。
const IC_WAYS: usize = 4;

/// 値を読めていないタグ（どのタグの番号とも重ならない）。タグ付きの値の判定（[`GenCtx::emit_tag_is`]）は今までの経路で答える。
pub(super) const NO_TAG: i64 = -1;

/// タグ `tag` の値についての `x is t` の答えが名前だけで決まるなら（`None` / `int` / `float` / `bool` / `str` のタグだけ）。実行時の判定
/// （`value_is_type`）が最初に引く表 `primitive_ann_matches` を見本の値で引く: 表が答えれば、名前がどう束縛されていても同じ答え。
///
/// 例: `tag_answer(INT, "int")` は `Some(true)`、`tag_answer(STR, "Node")` は `None`（表に無い名前）
pub(super) fn tag_answer(tag: u64, t: &str) -> Option<bool> {
    use crate::interpreter::value::tagged_tag as tg;
    use crate::interpreter::Value;
    let sample = match tag {
        tg::NONE => Value::None,
        tg::INT => Value::Int(0),
        tg::FLOAT => Value::Float(0.0),
        tg::BOOL => Value::Bool(false),
        tg::STR => Value::str(""),
        _ => return None,
    };
    crate::interpreter::ops::typecheck::primitive_ann_matches(t.trim(), &sample)
}

/// インスタンスについての `x is t` の答えが、実行時の判定が最初に引く表（`primitive_ann_matches`）で決まるなら（`None` / `int` などは偽、
/// `object` / `Any` は真）。`function` は `__call__` を持つかで決まるので `None`（IC で答える）。
///
/// 例: `inst_answer("None")` は `Some(false)`、`inst_answer("object")` は `Some(true)`、`inst_answer("Node")` は `None`
pub(super) fn inst_answer(t: &str) -> Option<bool> {
    let t = t.trim();
    if t == "function" || t.starts_with("function[") || t.starts_with("function->") {
        return None;
    }
    if t == "Undefined" {
        return Some(false);
    }
    // 見本は組み込みの値でもポインタでもない値（表の名前のうち、インスタンスと同じ答えになるのは `Any` / `object` だけ）
    crate::interpreter::ops::typecheck::primitive_ann_matches(t, &crate::interpreter::Value::Undefined)
}

impl<'a> GenCtx<'a> {
    /// 箇所ごとの型の判定の IC（`[4 x i64]` の大域・初期値 0）を 1 つ作り、`@_istN` を返す。
    fn type_ic(&mut self) -> String {
        let g = format!("_ist{}", self.ic_ctr);
        self.ic_ctr += 1;
        self.str_globals.push_str(&format!("@{g} = internal global [{IC_WAYS} x i64] zeroinitializer, align 8\n"));
        format!("@{g}")
    }

    /// IC `ic` の `i` 番目の要素のポインタ。
    fn type_ic_entry(&mut self, ic: &str, i: usize) -> String {
        let ep = self.fresh_reg();
        self.ec(&format!("{ep} = getelementptr inbounds [{IC_WAYS} x i64], ptr {ic}, i64 0, i64 {i}"));
        ep
    }

    /// IC `ic` を型記述子 `key`（`i64`）で引く。戻り値は (当たったか, 答え)（どちらも `i1`・分岐しない）。
    fn emit_type_ic_lookup(&mut self, ic: &str, key: &str) -> (String, String) {
        let (mut hit, mut ans) = ("false".to_string(), "false".to_string());
        for i in 0..IC_WAYS {
            let ep = self.type_ic_entry(ic, i);
            let e = self.fresh_reg();
            self.ec(&format!("{e} = load atomic i64, ptr {ep} monotonic, align 8"));
            let k = self.fresh_reg();
            self.ec(&format!("{k} = and i64 {e}, -2"));
            let h = self.fresh_reg();
            self.ec(&format!("{h} = icmp eq i64 {k}, {key}"));
            let b = self.fresh_reg();
            self.ec(&format!("{b} = trunc i64 {e} to i1"));
            let hb = self.fresh_reg();
            self.ec(&format!("{hb} = and i1 {h}, {b}"));
            let (nh, na) = (self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{nh} = or i1 {hit}, {h}"));
            self.ec(&format!("{na} = or i1 {ans}, {hb}"));
            (hit, ans) = (nh, na);
        }
        (hit, ans)
    }

    /// IC `ic` の先頭へ「型記述子 `key` | 答え `ans`（`i1`）」を入れる（ほかは 1 つずつ後ろへ・末尾は捨てる）。このスレッドにエラーが積まれていれば
    /// 入れない（名前を読めなかったときの偽を覚えない・`ar_is_type_ic` と同じ）。
    fn emit_type_ic_insert(&mut self, ic: &str, key: &str, ans: &str) {
        let pf = self.pending_flag_ptr();
        let k = self.fresh_reg();
        self.ec(&format!("{k} = load atomic i32, ptr {pf} monotonic, align 4"));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = icmp eq i32 {k}, 0"));
        let (b_ins, b_after) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_ins, &b_after);
        self.start_block(&b_ins);
        for i in (1..IC_WAYS).rev() {
            let src = self.type_ic_entry(ic, i - 1);
            let dst = self.type_ic_entry(ic, i);
            let e = self.fresh_reg();
            self.ec(&format!("{e} = load atomic i64, ptr {src} monotonic, align 8"));
            self.ec(&format!("store atomic i64 {e}, ptr {dst} monotonic, align 8"));
        }
        let z = self.fresh_reg();
        self.ec(&format!("{z} = zext i1 {ans} to i64"));
        let v = self.fresh_reg();
        self.ec(&format!("{v} = or i64 {key}, {z}"));
        let e0 = self.type_ic_entry(ic, 0);
        self.ec(&format!("store atomic i64 {v}, ptr {e0} monotonic, align 8"));
        self.br(&b_after);
        self.start_block(&b_after);
    }

    /// インスタンスのブロックのポインタ `p`（空でない）についての `x is t`（`i1`）。`class` はブロックのクラスが静的に決まるならそのクラス
    /// （答えが名前だけで決まれば定数）。ほかは型記述子の IC で、外れたら `slow` が今までの経路で答えを出す（`slow` は今のブロックにコードを出し、
    /// 答えの `i1` を返す）。
    pub(super) fn emit_inst_block_is(&mut self, p: &str, class: Option<&str>, t: &str, slow: &mut dyn FnMut(&mut Self) -> String) -> String {
        if let Some(b) = inst_answer(t).or_else(|| class.and_then(|c| self.is_type_of_class(c, t))) {
            return b.to_string();
        }
        let ic = self.type_ic();
        let kp = self.fresh_reg();
        self.ec(&format!(
            "{kp} = getelementptr inbounds i8, ptr {p}, i64 {}",
            crate::interpreter::value::block::CLASS_OFFSET
        ));
        let key = self.fresh_reg();
        self.ec(&format!("{key} = load i64, ptr {kp}, align 8"));
        let (hit, ans) = self.emit_type_ic_lookup(&ic, &key);
        let from = self.cur_blk.clone();
        let (b_miss, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&hit, &b_done, &b_miss);
        self.start_block(&b_miss);
        let r = slow(self);
        self.emit_type_ic_insert(&ic, &key, &r);
        let miss_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let res = self.fresh_reg();
        self.ec(&format!("{res} = phi i1 [ {ans}, %{from} ], [ {r}, %{miss_end} ]"));
        res
    }

    /// ポインタで持つローカル（[`AddrLocal`](super::owned_locals::AddrLocal)・カーソル・フィールドの値の束縛）`x` の `x is t`。ポインタが空でなければブロックは
    /// 必ず `al.class` のインスタンス（[`Self::emit_inst_block_is`]）。ポインタが空で変数が 0 なら `None`、ほかは変数のハンドルで今までの経路。
    pub(super) fn gen_addr_local_is_type(&mut self, x: &Expr, t: &str) -> Option<String> {
        let al = self.addr_local_of(x)?;
        // `None` の答え（`None` でありうるローカルだけ）: 表が答えるか、`t` がクラス・trait（`None` はどれでもない）。ほかのローカルはポインタが空なら
        // 変数がハンドル（`None` でない）
        let none_ans = if al.nullable {
            tag_answer(crate::interpreter::value::tagged_tag::NONE, t).or_else(|| self.is_type_of_class(&al.class, t).map(|_| false))
        } else {
            None
        };
        let (p, h) = self.load_addr_local(&al);
        let (b_ptr, b_h, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
        self.br_cond(&pnull, &b_h, &b_ptr);

        // ポインタがある: ブロックの型記述子で答える
        self.start_block(&b_ptr);
        let class = al.class.clone();
        let r1 = self.emit_inst_block_is(&p, Some(&class), t, &mut |s: &mut Self| {
            let region = s.begin_fallback_region();
            let hh = s.owned_inst_handle(&p, &h);
            let r = s.emit_is_type(&hh, t);
            s.end_fallback_region(region);
            r
        });
        let ptr_end = self.cur_blk.clone();
        self.br(&b_done);

        // ポインタが空: 変数が 0 なら `None`
        self.start_block(&b_h);
        match none_ans {
            Some(_) => {
                let hz = self.fresh_reg();
                self.ec(&format!("{hz} = icmp eq i64 {h}, 0"));
                self.br_cond(&hz, &b_done, &b_slow);
            }
            None => self.br(&b_slow),
        }

        self.start_block(&b_slow);
        let r = self.emit_is_type(&h, t);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);

        self.start_block(&b_done);
        let res = self.fresh_reg();
        let none_in = none_ans.map(|b| format!(", [ {b}, %{b_h} ]")).unwrap_or_default();
        self.ec(&format!("{res} = phi i1 [ {r1}, %{ptr_end} ]{none_in}, [ {r}, %{slow_end} ]"));
        Some(res)
    }

    /// `r.f is t`（`r` は名前・`f` は `r` のクラスのタグ付きのスロット）をスロットのタグと中身で判定する（このファイルの先頭）。当てはまらなければ
    /// 何も出さずに `None`（呼ぶ側が今までどおり `r.f` を評価する）。
    pub(super) fn gen_tagged_is_type(&mut self, x: &Expr, t: &str) -> Option<String> {
        use crate::interpreter::value::{block, SlotKind};
        if self.typed_mode || self.blk_mode || self.terminated {
            return None;
        }
        let Expr::Attr { object, attr, .. } = x else { return None };
        ident_name(object)?;
        let al = self.addr_local_of(object);
        let class = match &al {
            Some(al) => al.class.clone(),
            None => self.receiver_class(object)?.class,
        };
        let sc = self.slot_classes.get(&class)?;
        let idx = sc.fields.iter().position(|(n, _)| n == attr)?;
        let d = sc.slots[idx];
        if d.kind != SlotKind::Val || !self.has_direct_table(&class) {
            return None;
        }
        // 表を先に出しておく（コードを出してから引き返さない）
        self.direct_class_desc(&class)?;
        let off = block::field_offset(d.word as usize * 8);

        // レシーバのブロック（空なら今までの経路）
        let p = match &al {
            Some(al) => self.load_addr_local(al).0,
            None => {
                let (v, vt) = self.gen_expr(object);
                let h = self.to_handle(&v, vt);
                self.emit_block_ptr(&class, &h).expect("the class has a table")
            }
        };
        let from = self.cur_blk.clone();
        let (b_chk, b_read, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
        self.br_cond(&pnull, &b_join, &b_chk);

        // スロットが初期化済みで、書くために借りている者がいない
        self.start_block(&b_chk);
        let flp = self.block_flags_ptr(&p);
        let fl = self.fresh_reg();
        self.ec(&format!("{fl} = load i64, ptr {flp}, align 8"));
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = and i64 {fl}, {}", block::init_bit(idx)));
        let inited = self.fresh_reg();
        self.ec(&format!("{inited} = icmp ne i64 {bit}, 0"));
        let free = self.emit_borrow_ok(&p, false);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {inited}, {free}"));
        let chk_end = self.cur_blk.clone();
        self.br_cond(&ok, &b_read, &b_join);

        // タグと中身を読む（読めなければタグは [`NO_TAG`]・今までの経路）
        self.start_block(&b_read);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {off}"));
        let tag0 = self.fresh_reg();
        self.ec(&format!("{tag0} = load i64, ptr {fp}, align 8"));
        let bp = self.fresh_reg();
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {fp}, i64 8"));
        let body0 = self.fresh_reg();
        self.ec(&format!("{body0} = load ptr, ptr {bp}, align 8"));
        self.br(&b_join);

        self.start_block(&b_join);
        let tag = self.fresh_reg();
        self.ec(&format!("{tag} = phi i64 [ {NO_TAG}, %{from} ], [ {NO_TAG}, %{chk_end} ], [ {tag0}, %{b_read} ]"));
        let body = self.fresh_reg();
        self.ec(&format!("{body} = phi ptr [ null, %{from} ], [ null, %{chk_end} ], [ {body0}, %{b_read} ]"));
        // 今までの経路: `r.f` をハンドルにして `CB_IS_TYPE_IC`（ハンドルは経路の中で巻き戻す）
        Some(self.emit_tag_is(&tag, &body, t, &mut |s: &mut Self| {
            let region = s.begin_fallback_region();
            let (v, vt) = s.gen_expr(x);
            let h = s.to_handle(&v, vt);
            let r = s.emit_is_type(&h, t);
            s.end_fallback_region(region);
            r
        }))
    }

    /// タグ付きの値（タグ `tag`・`i64`、中身 `body`・`ptr`）についての `x is t`（`i1`）。タグが [`NO_TAG`] なら値は読めていない。
    /// - インスタンス: 答えが名前だけで決まれば定数（[`inst_answer`]）、ほかは型記述子の IC（外れたら `slow` で答え、IC へ入れる）
    /// - `None` / `int` / `float` / `bool` / `str`: 答えが名前だけで決まれば定数（[`tag_answer`]）
    /// - ほか（ほかのタグ・[`NO_TAG`]）: `slow`（今のブロックにコードを出し、答えの `i1` を返す）
    pub(super) fn emit_tag_is(&mut self, tag: &str, body: &str, t: &str, slow: &mut dyn FnMut(&mut Self) -> String) -> String {
        use crate::interpreter::value::{block, tagged_tag as tg};
        let (b_inst, b_scal, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let is_inst = self.fresh_reg();
        self.ec(&format!("{is_inst} = icmp eq i64 {tag}, {}", tg::INST));
        self.br_cond(&is_inst, &b_inst, &b_scal);

        // インスタンス: 型記述子の IC（外れたら下の今までの経路で答え、IC へ入れる）
        // （答えが名前だけで決まる `t` なら IC を使わない: `None` / `int` は偽、`object` は真）
        self.start_block(&b_inst);
        let (key, hit, ians, ic) = match inst_answer(t) {
            Some(b) => ("0".to_string(), "true".to_string(), b.to_string(), None),
            None => {
                let kp = self.fresh_reg();
                self.ec(&format!("{kp} = getelementptr inbounds i8, ptr {body}, i64 {}", block::CLASS_OFFSET));
                let key = self.fresh_reg();
                self.ec(&format!("{key} = load i64, ptr {kp}, align 8"));
                let ic = self.type_ic();
                let (hit, ians) = self.emit_type_ic_lookup(&ic, &key);
                (key, hit, ians, Some(ic))
            }
        };
        let inst_end = self.cur_blk.clone();
        self.br_cond(&hit, &b_done, &b_slow);

        // 数・`bool`・`str`・`None`: 答えが名前だけで決まるタグ
        self.start_block(&b_scal);
        let (mut known, mut sans) = ("false".to_string(), "false".to_string());
        for k in [tg::NONE, tg::INT, tg::FLOAT, tg::BOOL, tg::STR] {
            let Some(b) = tag_answer(k, t) else { continue };
            let eq = self.fresh_reg();
            self.ec(&format!("{eq} = icmp eq i64 {tag}, {k}"));
            let nk = self.fresh_reg();
            self.ec(&format!("{nk} = or i1 {known}, {eq}"));
            known = nk;
            if b {
                let na = self.fresh_reg();
                self.ec(&format!("{na} = or i1 {sans}, {eq}"));
                sans = na;
            }
        }
        let scal_end = self.cur_blk.clone();
        self.br_cond(&known, &b_done, &b_slow);

        // 今までの経路。インスタンスで IC が外れたなら答えを IC へ入れる
        self.start_block(&b_slow);
        let k = self.fresh_reg();
        self.ec(&format!("{k} = phi i64 [ {key}, %{inst_end} ], [ 0, %{scal_end} ]"));
        let r = slow(self);
        if let Some(ic) = &ic {
            let (b_ins, b_after) = (self.fresh_blk(), self.fresh_blk());
            let knz = self.fresh_reg();
            self.ec(&format!("{knz} = icmp ne i64 {k}, 0"));
            self.br_cond(&knz, &b_ins, &b_after);
            self.start_block(&b_ins);
            self.emit_type_ic_insert(ic, &k, &r);
            self.br(&b_after);
            self.start_block(&b_after);
        }
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);

        self.start_block(&b_done);
        let res = self.fresh_reg();
        self.ec(&format!("{res} = phi i1 [ {ians}, %{inst_end} ], [ {sans}, %{scal_end} ], [ {r}, %{slow_end} ]"));
        res
    }

    /// `r.f is t` で、`r` がポインタで持つローカルの候補になれるか: `f` が `class` のタグ付きのスロット（[`Self::gen_tagged_is_type`]）。
    pub(super) fn tagged_test_ok(&self, class: &str, attr: &str) -> bool {
        use crate::interpreter::value::SlotKind;
        self.has_direct_table(class)
            && self.slot_classes.get(class).is_some_and(|sc| {
                sc.fields.iter().position(|(n, _)| n == attr).is_some_and(|i| sc.slots[i].kind == SlotKind::Val)
            })
    }
}
