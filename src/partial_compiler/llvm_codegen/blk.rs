// llvm_codegen/blk.rs — ポインタで呼ぶ変種（`@X_blk`・copy_alloc_speed_plan.md 7-14・object_memory_plan.md 3-1 の ⅵ の ④）:
// 候補の配列（`blk_sig_of`）、本体の出力（`emit_fn_blk`）、本体の中の `self.f` / `self.c.f` の読み書きと呼び出し、
// 呼ぶ側の確かめと呼び出し（`emit_blk_method_call`）。

use crate::ast::{CallArg, Expr, Param, Stmt};
use super::*;
use super::expr::CallSite;

/// ポインタで呼ぶ変種（`@X_blk`・copy_alloc_speed_plan.md 7-14）の仮引数 1 つの受け方。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum BlkOp {
    /// `mut self`: レシーバの先頭のブロックのポインタ（`ptr`）。呼ぶ側がクラス・全フィールドの初期化・不変でないことを確かめてある
    Ptr(String),
    /// `let self` / `let` のクラスの仮引数: そのクラスの数値のフィールドを宣言の順に生値で（呼んだときのコピー・`_fast` と同じ）
    Flat(String),
    /// `let` の `int` / `float`: 生値
    Num(Ty),
    /// スロットを持つクラス（`GenCtx::slot_classes`）の `let self`: レシーバの先頭のブロックのポインタ（`ptr`）。呼ぶ側がクラス・全フィールドの
    /// 初期化を確かめてある。本体はコールバックを呼ばず書きもしないので、ブロックを読むのは呼んだときのコピーを読むのと同じ
    /// （object_memory_plan.md 3-1 の ⅵ の ④）
    Ref(String),
}

/// ポインタで呼ぶ変種の本体が `self.c`（スロットを持つクラスの子のインスタンスのスロット）をたどるときに、呼ぶ側が確かめておくこと
/// （object_memory_plan.md 3-1 の ⅵ の ④）。呼ぶ側はレシーバのブロックのスロットから子のポインタを読み、子のバイト 8〜15（クラスの型記述子）がその呼び出しの
/// セル（`CB_INST_BLOCK` が表と照合して埋める）と同じこと・子の全フィールドの初期化のフラグ・`writes` なら不変のフラグが立っていないことを
/// 確かめる。本体は子のポインタを確かめずに読み書きする。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct BlkChildReq {
    /// レシーバのフィールドの名前（`self.c` の `c`）
    pub(super) attr: String,
    /// 子のクラス（フィールドの宣言の型）
    pub(super) class: String,
    /// 本体が子へ書く（子の `mut self` のメソッドを呼ぶ・`self.c.f = v`）
    pub(super) writes: bool,
}

/// `reqs` に `add` を足す（同じ子は `writes` を「どちらか」でまとめる）。並びは名前の順。
pub(super) fn merge_blk_reqs(reqs: &mut Vec<BlkChildReq>, add: &[BlkChildReq]) {
    for r in add {
        match reqs.iter_mut().find(|q| q.attr == r.attr && q.class == r.class) {
            Some(q) => q.writes |= r.writes,
            None => reqs.push(r.clone()),
        }
    }
    reqs.sort();
}

/// ポインタで呼ぶ変種の配列（レシーバを含む仮引数の順・戻り値）。[`blk_sig_of`] が作る。
#[derive(Clone, Debug)]
pub(super) struct BlkSig {
    pub(super) params: Vec<BlkOp>,
    /// `float` → `double`・`int` → 生の `i64`・`None` → `i64` の 0（`_impl` と同じ内部 ABI）
    pub(super) ret: Ty,
}

/// このメソッドにポインタで呼ぶ変種を作る候補なら、その並び（7-14）。候補は、このモジュールの raw レイアウトのクラスかスロットを持つ
/// クラス（スロットを持つクラスは object_memory_plan.md 3-1 の ⅵ の ④）のメソッドで、仮引数が `self`・
/// `let` の `int` / `float`・`let` の raw レイアウトのクラス（本体が書き換えない）だけ、既定値なし、戻り値が `None` / `int` /
/// `float` のもの。スロットを持つクラスの `let self` はポインタで受ける（[`BlkOp::Ref`]）。本体がコールバックを要するかは生成してから
/// 決める（[`GenCtx::emit_fn_blk`]）。
pub(super) fn blk_sig_of(
    f: &EligibleFn<'_>,
    raw_classes: &HashMap<String, crate::interpreter::value::StaticRawClass>,
    slot_classes: &HashMap<String, crate::interpreter::value::StaticSlotClass>,
) -> Option<BlkSig> {
    let cls = f.class_name.as_deref()?;
    let raw = |c: &str| raw_classes.get(c).is_some();
    let slot = slot_classes.get(cls).is_some();
    if f.is_gen || !(raw(cls) || slot) {
        return None;
    }
    let ret = match f.return_type {
        None | Some("None") => Ty::Handle,
        Some(t) => match ann_ty(Some(t)) {
            t @ (Ty::Int | Ty::Float) => t,
            _ => return None,
        },
    };
    let mut params = Vec::with_capacity(f.params.len());
    for (i, p) in f.params.iter().enumerate() {
        if p.default.is_some() || p.variadic {
            return None;
        }
        let op = if i == 0 && p.name == "self" {
            if p.mutable {
                BlkOp::Ptr(cls.to_string())
            } else if slot {
                BlkOp::Ref(cls.to_string())
            } else if param_prereadable(p, f.body) {
                BlkOp::Flat(cls.to_string())
            } else {
                return None;
            }
        } else {
            match p.type_ann.as_deref() {
                _ if p.mutable => return None,
                Some(t) if matches!(ann_ty(Some(t)), Ty::Int | Ty::Float) => BlkOp::Num(ann_ty(Some(t))),
                Some(t) if raw(t) && param_prereadable(p, f.body) => BlkOp::Flat(t.to_string()),
                _ => return None,
            }
        };
        params.push(op);
    }
    matches!(params.first(), Some(BlkOp::Ptr(_) | BlkOp::Flat(_) | BlkOp::Ref(_))).then_some(BlkSig { params, ret })
}

/// ポインタで呼ぶ変種の本体が呼んでよいコールバック（object_memory_plan.md 3-1 の ⅵ の ④ の ②）: エラーを積むだけのもの。int のあふれ
/// （`CB_INT_OVERFLOW`）と 0 での割り算（`CB_ZERO_DIV`）は、エラーの文面を作ってスレッドの状態に積むだけで、利用者のコードを走らせず、
/// アリーナにもインスタンスにも触れない。本体は呼んだらすぐ状態 1 を返して戻り（`emit_exception_return`）、呼ぶ側が状態を
/// 見て抜ける（`check_exc_after_call` と [`blk_fail_key`]）。
pub(super) fn blk_allowed_cb(field: usize) -> bool {
    matches!(field, CB_INT_OVERFLOW | CB_ZERO_DIV | CB_PUSH_FRAME)
}

/// ポインタで呼ぶ変種の本体がエラーを積みうるかを `failing_fns` / `overflow_fns` に入れるときの名前（3-1 の ⅵ の ④ の ②・
/// [`fast_fail_key`] と同じ形。`#` は識別子に現れない）。
pub(super) fn blk_fail_key(sym: &str) -> String {
    format!("{sym}#blk")
}

/// モジュールの頭に置く、数だけを計算する内部の関数（Python の `//` / `%`・何も呼ばず何にも書かない）。ポインタで呼ぶ変種の本体から
/// 呼んでよい（object_memory_plan.md 3-1 の ⅵ の ④ の ②）。
const BLK_PURE_HELPERS: [&str; 4] = ["@_tl_idiv", "@_tl_imod", "@_tl_fmod", "@_tl_ffloordiv"];

/// 本体の文面の `call` が LLVM の組み込み（`@llvm.*`）・数だけの内部の関数（[`BLK_PURE_HELPERS`]）・ほかのポインタで呼ぶ変種（`@X_blk`・本体の中の呼び出し・
/// object_memory_plan.md 3-1 の ⅵ の ④）・エラーを積むだけのコールバック（[`blk_allowed_cb`]・④ の ②）だけか（7-14）。
/// コールバックは `call_cb` が `blk_failed` を立てるが、直接呼び出し（`@X_impl` など）・関数の値の呼び出しはここで見る。
/// コールバックは表のエントリのポインタ（`getelementptr inbounds %ArCallbacks` / `%ArRuntime`）から読んだレジスタを呼ぶので、そのエントリの番号をたどる。
/// ⚠ 呼ぶ先を読めない `call` は「組み込みでない」に倒す。
pub(super) fn calls_only_intrinsics(code: &str) -> bool {
    // レジスタ → コールバックのスロットの番号（スロットのポインタと、そこから読んだ関数のポインタ）
    let mut cb_regs: HashMap<&str, usize> = HashMap::new();
    code.lines().all(|line| {
        let body = line.trim_start();
        // エントリのポインタ（実行時の表のエントリも・`cb_field_of_gep`）
        if let Some((dst, n)) = super::cb_field_of_gep(body) {
            if let Some(n) = n {
                cb_regs.insert(dst, n);
            }
            return true;
        }
        if let Some((dst, rest)) = body.split_once(" = ") {
            if let Some(src) = rest.strip_prefix("load ptr, ptr ") {
                if let Some(&n) = cb_regs.get(src.trim()) {
                    cb_regs.insert(dst, n);
                }
                return true;
            }
        }
        let at = if body.starts_with("call ") { Some(0) } else { body.find(" call ").map(|i| i + 1) };
        let Some(at) = at else { return true };
        let rest = &body[at + "call ".len()..];
        let Some(s) = rest.find(['%', '@']) else { return false };
        let callee = &rest[s..];
        let name = callee.split('(').next().unwrap_or("");
        callee.starts_with("@llvm.")
            || BLK_PURE_HELPERS.contains(&name)
            || (name.starts_with('@') && name.ends_with("_blk"))
            || cb_regs.get(name).is_some_and(|&n| blk_allowed_cb(n))
    })
}

impl<'a> GenCtx<'a> {
    /// ポインタで呼ぶ変種の呼ぶ側が初期化のフラグを確かめる、`class` のフィールドの数（raw レイアウトのクラスか、
    /// スロットを持つクラス。ほかは `None`・7-14・object_memory_plan.md 3-1 の ⅵ の ④）。
    pub(super) fn blk_block_fields(&self, class: &str) -> Option<usize> {
        match self.raw_classes.get(class) {
            Some(rc) => Some(rc.layout.fields.len()),
            None => self.slot_classes.get(class).map(|sc| sc.fields.len()),
        }
    }

    /// 確かめ済みのポインタ `p`（クラスが `class` の表のとおりで、全フィールドが初期化済み）から `attr` を検査なしで読む
    /// （ポインタで呼ぶ変種・7-14）。読めない型・幅なら何も出さずに `None`。
    pub(super) fn emit_trusted_read(&mut self, class: &str, p: &str, attr: &str, ty: Ty) -> Option<(String, Ty)> {
        use crate::interpreter::value::block;
        let (_, desc, (ity, ext)) = self.direct_read_plan(class, attr, ty)?;
        let offset = block::field_offset(desc.byte_offset);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        let rawv = self.fresh_reg();
        self.ec(&format!("{rawv} = load {ity}, ptr {fp}, align {}", desc.width.byte_width()));
        Some(match ext {
            None => (rawv, ty),
            Some(op) => {
                let w = self.fresh_reg();
                self.ec(&format!("{w} = {op} {ity} {rawv} to {}", llvm_ty(ty)));
                (w, ty)
            }
        })
    }

    /// 確かめ済みのポインタ `p`（全フィールドが初期化済みで、不変でない）へ `attr` を検査なしで書く（7-14）。書けない
    /// （`let` のフィールド・値の型が入らない）なら何も出さずに `false`。初期化のフラグは立っているので触らない。
    pub(super) fn emit_trusted_write(&mut self, class: &str, p: &str, attr: &str, v: &str, vt: Ty) -> bool {
        use crate::interpreter::value::block;
        let Some((_, desc, (ity, conv))) = self.direct_write_plan(class, attr, vt) else { return false };
        let offset = block::field_offset(desc.byte_offset);
        let stored = match conv {
            None => v.to_string(),
            Some(op) => {
                let c = self.fresh_reg();
                self.ec(&format!("{c} = {op} {v} to {ity}"));
                c
            }
        };
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.ec(&format!("store {ity} {stored}, ptr {fp}, align {}", desc.width.byte_width()));
        true
    }

    /// ポインタで呼ぶ変種の本体の `self.attr`（`mut self` をポインタで受けた・7-14）。読めなければ変種を捨てる（`blk_failed`）。
    pub(super) fn emit_blk_self_read(&mut self, attr: &str) -> (String, Ty) {
        let p = self.blk_self.clone().expect("only inside a `_blk` body with a `mut self` block");
        let class = self.current_class.clone();
        let ty = class.as_ref().and_then(|c| self.class_fields.get(c)).and_then(|f| f.get(attr)).copied();
        if let (Some(c), Some(t)) = (class, ty) {
            if let Some(r) = self.emit_trusted_read(&c, &p, attr, t) {
                return r;
            }
        }
        self.blk_failed = true;
        ("0".to_string(), Ty::Int)
    }

    /// ポインタで呼ぶ変種の本体の `self.attr = v`（7-14）。書けなければ変種を捨てる（`blk_failed`）。`let self` をポインタで受けた
    /// 本体（[`BlkOp::Ref`]）は書かない（型検査が止める形だが、来たら変種を捨てる）。
    pub(super) fn emit_blk_self_write(&mut self, attr: &str, v: &str, vt: Ty) {
        let p = self.blk_self.clone().expect("only inside a `_blk` body with a `mut self` block");
        let ok = match self.current_class.clone() {
            Some(c) if self.blk_self_mut && matches!(vt, Ty::Int | Ty::Float) => self.emit_trusted_write(&c, &p, attr, v, vt),
            _ => false,
        };
        if !ok {
            self.blk_failed = true;
        }
    }

    /// ポインタで呼ぶ変種の本体の `self.attr`（`self` はスロットを持つクラスで、`attr` は子のインスタンスのスロット）の子の先頭のブロックのポインタを、
    /// レシーバのブロックのスロットから検査なしで読む（object_memory_plan.md 3-1 の ⅵ の ④）。戻り値は (ポインタ, 子のクラス)。子を
    /// 呼ぶ側が確かめるオブジェクト（[`BlkChildReq`]）に足す（`writes` は本体が子へ書くか）。たどれなければ何も出さずに `None`。
    /// ⚠ 呼ぶ側（[`Self::emit_blk_method_call`]）は、レシーバの全フィールドの初期化・子のクラス・子の全フィールドの初期化
    ///   （`writes` なら不変でないこと）を確かめてから呼ぶ。本体はコールバックを呼ばないので、呼んでいる間に子は差し替わらない。
    pub(super) fn emit_blk_child_ptr(&mut self, attr: &str, writes: bool) -> Option<(String, String)> {
        let p = self.blk_self.clone()?;
        if writes && !self.blk_self_mut {
            return None;
        }
        let pclass = self.current_class.clone()?;
        let sc = self.slot_classes.get(&pclass)?;
        let idx = sc.fields.iter().position(|(n, _)| n == attr)?;
        let class = sc.inst_types.get(idx)?.clone()?;
        let (_, offset) = self.inst_slot_of(&pclass, attr, &class)?;
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        let child = self.fresh_reg();
        self.ec(&format!("{child} = load ptr, ptr {fp}, align 8"));
        merge_blk_reqs(&mut self.blk_cur_reqs, &[BlkChildReq { attr: attr.to_string(), class: class.clone(), writes }]);
        Some((child, class))
    }

    /// ポインタで呼ぶ変種の本体の `self.c.attr`（3-1 の ⅵ の ④）。読めなければ変種を捨てる（`blk_failed`）。
    pub(super) fn emit_blk_child_read(&mut self, child_attr: &str, attr: &str) -> (String, Ty) {
        if let Some((cp, class)) = self.emit_blk_child_ptr(child_attr, false) {
            let ty = self.class_fields.get(&class).and_then(|f| f.get(attr)).copied();
            if let Some(r) = ty.and_then(|t| self.emit_trusted_read(&class, &cp, attr, t)) {
                return r;
            }
        }
        self.blk_failed = true;
        ("0".to_string(), Ty::Int)
    }

    /// ポインタで呼ぶ変種の本体の `self.c.attr = v`（3-1 の ⅵ の ④）。書けなければ変種を捨てる（`blk_failed`）。
    pub(super) fn emit_blk_child_write(&mut self, child_attr: &str, attr: &str, v: &str, vt: Ty) {
        let ok = matches!(vt, Ty::Int | Ty::Float)
            && match self.emit_blk_child_ptr(child_attr, true) {
                Some((cp, class)) => self.emit_trusted_write(&class, &cp, attr, v, vt),
                None => false,
            };
        if !ok {
            self.blk_failed = true;
        }
    }

    /// ポインタで呼ぶ変種の本体の中で、`e` が `self.c`（`self` をポインタで受けた）なら `c`（object_memory_plan.md 3-1 の ⅵ の ④）。
    pub(super) fn blk_self_child<'e>(&self, e: &'e Expr) -> Option<&'e str> {
        match e {
            Expr::Attr { object, attr, .. } if self.blk_self.is_some() && ident_name(object) == Some("self") => Some(attr),
            _ => None,
        }
    }

    /// ポインタで呼ぶ変種の本体の中のメソッド呼び出しを、呼ぶ先のポインタで呼ぶ変種で呼ぶ（object_memory_plan.md 3-1 の ⅵ の ④）。
    /// 当てはまらなければ何も出さずに `None`（呼ぶ側が今までの呼び出しを出し、コールバックを使ったので変種は捨てられる）。
    ///
    /// レシーバは `self`（ポインタで受けた・同じクラス）か `self.c`（子のインスタンスのスロット）。仮引数ごとに:
    /// - `mut self`（[`BlkOp::Ptr`]）: `mut self` のポインタか、`mut self` の子のポインタ
    /// - スロットを持つクラスの `let self`（[`BlkOp::Ref`]）: `self` か子のポインタ
    /// - 平たくする仮引数（[`BlkOp::Flat`]）: `self` / 子のポインタから数値のフィールドを読むか、この本体が平たく受けた仮引数
    ///   （`p.f` の先読み）
    /// - `int` / `float`（[`BlkOp::Num`]）: 式をそのまま評価（本体の中の評価は何も起こさないか、起こすなら変種が捨てられる）
    ///
    /// 呼ぶ先がたどる子（[`BlkChildReq`]）は、レシーバが `self` ならこの本体の確かめるオブジェクトに足す（この本体を呼ぶ側が確かめる）。レシーバが
    /// 子なら、呼ぶ先は子をたどらないこと（確かめるのは 1 段まで）。数の引数を先に全部評価し、その後でポインタ・フィールドを読む
    /// （受ける側のコピーは引数を全部評価した後で取る。ポインタとフィールドの読みは何も起こさない）。
    pub(super) fn emit_blk_inner_call(&mut self, object: &Expr, attr: &str, args: &[CallArg]) -> Option<(String, Ty)> {
        /// ポインタの取り方: 受けた `self` か、その子のスロット
        #[derive(Clone, Copy)]
        enum Src<'e> {
            SelfBlock,
            Child(&'e str),
            /// 平たく受けた仮引数（名前）
            Flat(&'e str),
        }
        let self_class = self.current_class.clone()?;
        let child_class = |s: &Self, c: &str| -> Option<String> {
            let sc = s.slot_classes.get(&self_class)?;
            let idx = sc.fields.iter().position(|(n, _)| n == c)?;
            sc.inst_types.get(idx)?.clone()
        };
        let (recv_class, recv_src) = if ident_name(object) == Some("self") && self.blk_self.is_some() {
            (self_class.clone(), Src::SelfBlock)
        } else if let Some(c) = self.blk_self_child(object) {
            (child_class(self, c)?, Src::Child(c))
        } else {
            return None;
        };
        let sym = self.method_callee(&recv_class, attr, args);
        if !self.blk_ok.contains(&sym) || !self.direct_callee(&sym, args.len(), true) {
            return None;
        }
        let sig = self.blk_sigs.get(&sym)?.clone();
        if sig.params.len() != args.len() + 1 || args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return None;
        }
        let callee_reqs = self.blk_reqs.get(&sym).cloned().unwrap_or_default();
        if matches!(recv_src, Src::Child(_)) && !callee_reqs.is_empty() {
            return None;
        }
        // ── 当てはまるかを、コードを出す前に全部確かめる ──
        let operands: Vec<&Expr> = std::iter::once(object).chain(args.iter().map(|a| a.expr())).collect();
        let mut plan: Vec<Option<Src<'_>>> = Vec::with_capacity(operands.len());
        for (i, (op, want)) in operands.iter().zip(&sig.params).enumerate() {
            let src = match want {
                BlkOp::Num(_) => None,
                BlkOp::Ptr(c) | BlkOp::Ref(c) | BlkOp::Flat(c) => {
                    let writes = matches!(want, BlkOp::Ptr(_));
                    let src = if i == 0 {
                        match recv_src {
                            Src::SelfBlock => Src::SelfBlock,
                            Src::Child(a) => Src::Child(a),
                            Src::Flat(_) => unreachable!("the receiver is a block"),
                        }
                    } else if ident_name(op) == Some("self") && self.blk_self.is_some() {
                        Src::SelfBlock
                    } else if let Some(a) = self.blk_self_child(op) {
                        Src::Child(a)
                    } else if let Some(n) = ident_name(op).filter(|_| matches!(want, BlkOp::Flat(_))) {
                        Src::Flat(n)
                    } else {
                        return None;
                    };
                    let class = match &src {
                        Src::SelfBlock => self_class.clone(),
                        Src::Child(a) => child_class(self, a)?,
                        Src::Flat(n) => self.param_classes.get(*n)?.clone(),
                    };
                    if &class != c {
                        return None;
                    }
                    match (&src, want) {
                        // `mut self` のポインタは書けるポインタからだけ（`let self` の子へは書かない）
                        (Src::SelfBlock | Src::Child(_), _) if writes && !self.blk_self_mut => return None,
                        (Src::SelfBlock | Src::Child(_), BlkOp::Flat(_)) => {
                            let fields = self.class_fields_ord.get(c)?.clone();
                            if fields.iter().any(|(f, t)| self.direct_read_plan(c, f, *t).is_none()) {
                                return None;
                            }
                        }
                        (Src::Flat(n), BlkOp::Flat(_)) => {
                            let fields = self.class_fields_ord.get(c)?.clone();
                            if fields.iter().any(|(f, _)| !self.preread_fields.contains_key(&format!("{n}.{f}"))) {
                                return None;
                            }
                        }
                        (Src::Flat(_), _) => return None,
                        _ => {}
                    }
                    Some(src)
                }
            };
            plan.push(src);
        }
        // `self` をレシーバに呼ぶ先がたどる子は、この本体の呼ぶ側が確かめる
        if matches!(recv_src, Src::SelfBlock) {
            merge_blk_reqs(&mut self.blk_cur_reqs, &callee_reqs);
        }
        // ── 数の引数を先に評価する ──
        let mut nums: Vec<Option<String>> = vec![None; operands.len()];
        for (i, (op, want)) in operands.iter().zip(&sig.params).enumerate() {
            if let BlkOp::Num(t) = want {
                let (v, vt) = self.gen_expr(op);
                let v = if *t == Ty::Float { self.to_f64(&v, vt) } else { self.to_i64(&v, vt) };
                nums[i] = Some(format!("{} {v}", llvm_ty(*t)));
            }
        }
        // ── ポインタとフィールドを読み、呼ぶ ──
        let mut parts: Vec<String> = Vec::new();
        for (i, (src, want)) in plan.iter().zip(&sig.params).enumerate() {
            if let Some(n) = nums[i].take() {
                parts.push(n);
                continue;
            }
            let Some(src) = src else { unreachable!("a class operand has a source") };
            let writes = matches!(want, BlkOp::Ptr(_));
            let ptr = match src {
                Src::SelfBlock => self.blk_self.clone(),
                Src::Child(a) => self.emit_blk_child_ptr(a, writes).map(|(p, _)| p),
                Src::Flat(_) => None,
            };
            match (want, src) {
                (BlkOp::Ptr(_) | BlkOp::Ref(_), _) => parts.push(format!("ptr {}", ptr?)),
                (BlkOp::Flat(c), Src::Flat(n)) => {
                    for (f, t) in self.class_fields_ord.get(c).cloned().unwrap_or_default() {
                        let (al, _) = self.preread_fields.get(&format!("{n}.{f}")).cloned()?;
                        let r = self.fresh_reg();
                        self.ec(&format!("{r} = load {}, ptr {al}", llvm_ty(t)));
                        parts.push(format!("{} {r}", llvm_ty(t)));
                    }
                }
                (BlkOp::Flat(c), _) => {
                    let p = ptr?;
                    for (f, t) in self.class_fields_ord.get(c).cloned().unwrap_or_default() {
                        let (r, _) = self.emit_trusted_read(c, &p, &f, t)?;
                        parts.push(format!("{} {r}", llvm_ty(t)));
                    }
                }
                (BlkOp::Num(_), _) => unreachable!("numbers were evaluated above"),
            }
        }
        let rt = if sig.ret == Ty::Float { "double" } else { "i64" };
        let (st, r) = self.call_status(rt, &format!("@{sym}_blk({})", parts.join(", ")));
        // 呼ぶ先が例外を出しうるなら、状態を見て、この本体からも状態 1 を返して戻る（④ の ②・4-1 の ⅰ）
        self.check_exc_after_call(&blk_fail_key(&sym), &st);
        Some((r, sig.ret))
    }

    /// ポインタで呼ぶ変種（`@X_blk`・copy_alloc_speed_plan.md 7-14）でメソッドを呼ぶ。当てはまらなければ何も出さずに `None`
    /// （呼ぶ側が今までの呼び出しを使う）。
    ///
    /// 当てはまるのは、呼ぶメソッドにポインタで呼ぶ変種があり（`blk_ok`）、レシーバと `let` のクラスの引数が「ローカル変数」か
    /// 「ローカル変数の属性」（`a.b`）、数値の引数が `int` / `float` と分かっている項（[`Self::numeric_leaf`]・値の評価が
    /// 何も起こさない）のとき。出すコード:
    /// 1. レシーバと引数のポインタを取る（覚えたポインタ `%_ip_x` / `%_apN`・8-5 / 7-13）
    /// 2. ポインタごとに: 空でない・全フィールドの初期化のフラグが立っている・`mut self` なら不変のフラグが立っていない。ガード付きの
    ///    レシーバはブロックのバイト 8〜15（クラスの型記述子のポインタ）がガードのセル（名前で引いたクラスの型記述子のポインタ・0 はまだ）と同じ（ポインタを返すコールバックの表の
    ///    照合は名前と順序だけで、本体とモジュールの同じ名前・同じレイアウトのクラスを区別しない）
    /// 3. 平たくして渡す引数（レシーバを除く）が `mut` の値なら、`__copy__` を持つクラスが無い（`let` で受けるコピーが呼ぶ）
    /// 4. そろえば平たくするフィールドを読み（呼んだときのコピー）、`@X_blk` を呼ぶ。外れたら今までの呼び出し
    ///    （[`Self::gen_method_call_expr`]。ガード付きなら先にガードを呼んでセルを埋める）。結果は領域で合流する。
    /// ⚠ 外れたときの経路はレシーバと引数を AST からもう一度評価する（読むのは変数・属性・数の項だけで、何も起こさない）。
    /// ⚠ `let self` のコピーは `__copy__` を呼ばない（`deep_copy_value`・7-7 の `ar_borrow_or_copy` と同じ）ので、レシーバは 3 の対象外。
    pub(super) fn emit_blk_method_call(
        &mut self,
        func: &Expr,
        object: &Expr,
        attr: &str,
        args: &[CallArg],
        site: CallSite<'_>,
    ) -> Option<(String, Ty)> {
        use crate::interpreter::value::block;
        if self.blk_mode && !self.typed_mode && !self.terminated {
            return self.emit_blk_inner_call(object, attr, args);
        }
        // 引数より先に評価したレシーバ（`callee_first.rs`）は、もう 1 度読まずに `gen_expr` を通る経路で使う
        if self.typed_mode || self.blk_mode || self.terminated || self.callee_is_evaluated(object) {
            return None;
        }
        let recv = self.receiver_class(object)?;
        let sym = self.method_callee(&recv.class, attr, args);
        if !self.blk_ok.contains(&sym) || !self.direct_callee(&sym, args.len(), true) {
            return None;
        }
        let sig = self.blk_sigs.get(&sym)?.clone();
        if sig.params.len() != args.len() + 1 || args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return None;
        }
        let operands: Vec<&Expr> = std::iter::once(object).chain(args.iter().map(|a| a.expr())).collect();
        // レシーバがインスタンスの配列の要素 `xs[i]`（3-11 の ⅸ）: 要素のブロックをそのまま渡す。外れたときの経路で取った値を呼んだ後で巻き戻すので、結果が
        // 生の数か使わない値のときだけ
        let elem_recv = matches!(sig.params.first(), Some(BlkOp::Ptr(_) | BlkOp::Ref(_) | BlkOp::Flat(_)))
            && self.elem_receiver_class(object).as_ref() == Some(&recv.class)
            && (matches!(sig.ret, Ty::Float | Ty::Int) || self.call_value_discarded(func));

        // ── 1) 当てはまるかを、コードを出す前に全部確かめる ──
        for (i, (op, want)) in operands.iter().zip(&sig.params).enumerate() {
            match want {
                BlkOp::Ptr(c) | BlkOp::Flat(c) | BlkOp::Ref(c) => {
                    // 要素のレシーバはクラスとブロックを `elem_receiver_class` が確かめた
                    if !(i == 0 && elem_recv) {
                        if self.receiver_class(op).map(|r| r.class).as_ref() != Some(c) {
                            return None;
                        }
                        let local_src = match op {
                            Expr::Attr { object: parent, .. } => self.is_local_ident(parent),
                            e => self.is_local_ident(e),
                        };
                        if !local_src {
                            return None;
                        }
                    }
                    if let BlkOp::Flat(c) = want {
                        let fields = self.class_fields_ord.get(c)?.clone();
                        if fields.iter().any(|(f, t)| self.direct_read_plan(c, f, *t).is_none()) {
                            return None;
                        }
                    }
                }
                BlkOp::Num(_) => {
                    if !self.numeric_leaf(op) {
                        return None;
                    }
                }
            }
        }
        // 呼ぶ先がたどる子（3-1 の ⅵ の ④）: レシーバはローカル変数で、子のスロットがレシーバのクラスの表にあること
        let reqs = self.blk_reqs.get(&sym).cloned().unwrap_or_default();
        let mut req_locs: Vec<(BlkChildReq, usize, usize)> = Vec::with_capacity(reqs.len());
        if !reqs.is_empty() {
            if matches!(object, Expr::Attr { .. }) || elem_recv {
                return None;
            }
            for r in reqs {
                let (idx, offset) = self.inst_slot_of(&recv.class, &r.attr, &r.class)?;
                self.blk_block_fields(&r.class)?;
                req_locs.push((r, idx, offset));
            }
        }
        let ret = sig.ret;
        let rt = if ret == Ty::Float { "double" } else { "i64" };

        // ── 2) レシーバと引数のポインタを取る: (親か変数のハンドル, 入れ子なら属性, ポインタ, 入れ子なら IC のセル) ──
        // 根（ローカル変数）を先に全部読んでからポインタを取る: 同じ親の入れ子のレシーバ（`self.pos.add_scaled(self.vel, dt)`）は
        // `CB_ATTR_BLOCKS` の 1 回でまとめて取る（7-18）。根を読むのは何も起こさないので、順を変えても見分けられない
        type Got = (String, Option<String>, String, Option<String>);
        let mut srcs: Vec<(usize, String, String, Option<String>, Option<String>)> = Vec::new();
        // ポインタで持つローカル・ポインタで受け取る仮引数のレシーバは、ブロックをそのまま使う（ハンドルにしない・3-10 の ⅷ）
        let mut direct: Vec<(usize, String, String, String)> = Vec::new();
        let mut elem_block = None;
        for (i, (op, want)) in operands.iter().zip(&sig.params).enumerate() {
            let (BlkOp::Ptr(c) | BlkOp::Flat(c) | BlkOp::Ref(c)) = want else { continue };
            if i == 0 && elem_recv {
                let (_, eb) = self.gen_slot_elem_block(op).expect("elem_receiver_class said the element block can be taken");
                direct.push((i, eb.p.clone(), eb.p.clone(), eb.h.clone()));
                elem_block = Some(eb);
                continue;
            }
            if i == 0 {
                if let Some((p, real, h)) = self.owned_receiver_block(op) {
                    direct.push((i, p, real, h));
                    continue;
                }
            }
            let (src_e, a, pc) = match op {
                Expr::Attr { object: parent, attr: a, .. } => {
                    (parent.as_ref(), Some(a.clone()), self.receiver_class(parent).map(|r| r.class))
                }
                e => (*e, None, None),
            };
            let (v, t) = self.gen_expr(src_e);
            let h = self.to_handle(&v, t);
            srcs.push((i, c.clone(), h, a, pc));
        }
        let items: Vec<BlockItem> =
            srcs.iter().map(|(_, c, h, a, pc)| (c.clone(), h.clone(), a.clone(), pc.clone())).collect();
        // クラスは raw レイアウトかスロットを持つクラス（`blk_sig_of` で確かめた）なので表があり、必ずポインタのコードを出す
        let blocks = self.emit_block_srcs(&items).expect("a raw-layout or slot class has a direct class table");
        let mut got: Vec<Option<Got>> = vec![None; operands.len()];
        for ((i, _, h, a, _), (p, ic)) in srcs.into_iter().zip(blocks) {
            got[i] = Some((h, a, p, ic));
        }
        for (i, p, _, _) in &direct {
            // ハンドルは外れたときの経路の頭で本当のブロックから作る（下の 5）
            got[*i] = Some(("0".to_string(), None, p.clone(), None));
        }

        // ── 3) 確かめる（外れたら低速パスへ） ──
        let slot = format!("%_bres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca {rt}, align 8"));
        let (b_fast, b_slow, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let guard_cell = recv.guarded.then(|| self.ic_cell());
        for (i, (g, want)) in got.iter().zip(&sig.params).enumerate() {
            let Some((_, _, p, _)) = g else { continue };
            let (BlkOp::Ptr(c) | BlkOp::Flat(c) | BlkOp::Ref(c)) = want else { continue };
            let nonnull = self.fresh_reg();
            self.ec(&format!("{nonnull} = icmp ne ptr {p}, null"));
            let b_chk = self.fresh_blk();
            self.br_cond(&nonnull, &b_chk, &b_slow);
            self.start_block(&b_chk);
            let n_fields = self.blk_block_fields(c).unwrap_or(0);
            let init = (0..n_fields).fold(0u64, |m, k| m | block::init_bit(k));
            let mask = if matches!(want, BlkOp::Ptr(_)) { init | block::IMMUTABLE } else { init };
            let flp = self.block_flags_ptr(p);
            let head = self.fresh_reg();
            self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
            let masked = self.fresh_reg();
            // LLVM の整数の定数は符号つきの 10 進で書く
            self.ec(&format!("{masked} = and i64 {head}, {}", mask as i64));
            let inited = self.fresh_reg();
            self.ec(&format!("{inited} = icmp eq i64 {masked}, {}", init as i64));
            // 借用の確かめ（3-12・1-3 の L1）: `mut self` とポインタで渡す `mut` の引数は誰も借りていない、平たくして渡す（`let`）なら書く
            // ために借りている者がいない。呼ぶ先の本体は何も呼ばないので、フラグを立てずに入口で 1 回だけ見る
            let free = self.emit_borrow_ok(p, !matches!(want, BlkOp::Flat(_)));
            let mut ok = self.fresh_reg();
            self.ec(&format!("{ok} = and i1 {inited}, {free}"));
            if let (0, Some(cell)) = (i, &guard_cell) {
                let cell_ref = cell.trim_start_matches("ptr ").to_string();
                // ブロックのバイト 8〜15（クラスの型記述子のポインタ）をガードのセル（名前で引いたクラスの型記述子のポインタ）と比べる（2-1）
                let cid = self.load_block_class(p);
                let want_id = self.fresh_reg();
                self.ec(&format!("{want_id} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
                let same = self.fresh_reg();
                self.ec(&format!("{same} = icmp eq i64 {cid}, {want_id}"));
                let known = self.fresh_reg();
                self.ec(&format!("{known} = icmp ne i64 {want_id}, 0"));
                let both = self.fresh_reg();
                self.ec(&format!("{both} = and i1 {same}, {known}"));
                let all = self.fresh_reg();
                self.ec(&format!("{all} = and i1 {ok}, {both}"));
                ok = all;
            }
            let b_next = self.fresh_blk();
            self.br_cond(&ok, &b_next, &b_slow);
            self.start_block(&b_next);
        }
        // 呼ぶ先がたどる子: レシーバのスロットの子のバイト 8〜15 がこの呼び出しのセル（0 は「まだ」）と同じ・子の全フィールドが初期化済み・
        // 書くなら不変でない（レシーバのスロットの初期化は上のレシーバのフラグが確かめた・3-1 の ⅵ の ④）
        let recv_p = got.first().cloned().flatten().map(|(_, _, p, _)| p);
        let mut req_cells: Vec<(BlkChildReq, String)> = Vec::with_capacity(req_locs.len());
        for (r, _, offset) in &req_locs {
            let p = recv_p.clone().expect("a receiver with child requirements is a local variable with a block");
            let fp = self.fresh_reg();
            self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
            let child = self.fresh_reg();
            self.ec(&format!("{child} = load ptr, ptr {fp}, align 8"));
            let cell = self.ic_cell();
            let cell_ref = cell.trim_start_matches("ptr ").to_string();
            let cid = self.load_block_class(&child);
            let want_id = self.fresh_reg();
            self.ec(&format!("{want_id} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
            let same = self.fresh_reg();
            self.ec(&format!("{same} = icmp eq i64 {cid}, {want_id}"));
            let known = self.fresh_reg();
            self.ec(&format!("{known} = icmp ne i64 {want_id}, 0"));
            let n_child = self.blk_block_fields(&r.class).unwrap_or(0);
            let init = (0..n_child).fold(0u64, |m, k| m | block::init_bit(k));
            let mask = if r.writes { init | block::IMMUTABLE } else { init };
            let flp = self.block_flags_ptr(&child);
            let head = self.fresh_reg();
            self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
            let masked = self.fresh_reg();
            self.ec(&format!("{masked} = and i64 {head}, {}", mask as i64));
            let inited = self.fresh_reg();
            self.ec(&format!("{inited} = icmp eq i64 {masked}, {}", init as i64));
            let both = self.fresh_reg();
            self.ec(&format!("{both} = and i1 {same}, {known}"));
            // 入れ子のオブジェクトは毎回確かめる（3-12）: 書くなら誰も借りていない、読むだけなら書くために借りている者がいない
            let free = self.emit_borrow_ok(&child, r.writes);
            let both2 = self.fresh_reg();
            self.ec(&format!("{both2} = and i1 {both}, {free}"));
            let ok = self.fresh_reg();
            self.ec(&format!("{ok} = and i1 {both2}, {inited}"));
            let b_next = self.fresh_blk();
            self.br_cond(&ok, &b_next, &b_slow);
            self.start_block(&b_next);
            req_cells.push((r.clone(), cell));
        }
        let flat_mut_arg = operands.iter().zip(&sig.params).skip(1)
            .any(|(op, want)| matches!(want, BlkOp::Flat(_)) && self.operand_is_mutable(op));
        if flat_mut_arg {
            let hooks = self.load_cb_data("i8", CB_COPY_HOOKS);
            let none = self.fresh_reg();
            self.ec(&format!("{none} = icmp eq i8 {hooks}, 0"));
            self.br_cond(&none, &b_fast, &b_slow);
        } else {
            self.br(&b_fast);
        }

        // ── 4) 高速パス: 平たくするフィールドを読み、`@X_blk` を呼ぶ ──
        self.start_block(&b_fast);
        let mut parts: Vec<String> = Vec::new();
        for ((op, want), g) in operands.iter().zip(&sig.params).zip(&got) {
            match (want, g) {
                (BlkOp::Ptr(_) | BlkOp::Ref(_), Some((_, _, p, _))) => parts.push(format!("ptr {p}")),
                (BlkOp::Flat(c), Some((_, _, p, _))) => {
                    let p = p.clone();
                    for (f, t) in self.class_fields_ord.get(c).cloned().unwrap_or_default() {
                        let (r, _) = self.emit_trusted_read(c, &p, &f, t).expect("checked before emitting");
                        parts.push(format!("{} {r}", llvm_ty(t)));
                    }
                }
                (BlkOp::Num(t), _) => {
                    let (v, vt) = self.gen_expr(op);
                    let v = if *t == Ty::Float { self.to_f64(&v, vt) } else { self.to_i64(&v, vt) };
                    parts.push(format!("{} {v}", llvm_ty(*t)));
                }
                _ => unreachable!("class operands always have a block"),
            }
        }
        let (st, r) = self.call_status(rt, &format!("@{sym}_blk({})", parts.join(", ")));
        // 呼ぶ先が例外を出しうるなら、状態を見て抜ける（④ の ②・4-1 の ⅰ）。エラーが積まれたら関数から戻るか `except` へ
        // 飛ぶので、覚えたブロックの領域を使う前に抜ける（`try` の中では、捕まえてフラグが下りてから使う。ブロックは差し替わっていない）
        self.check_exc_after_call(&blk_fail_key(&sym), &st);
        self.ec(&format!("store {rt} {r}, ptr {slot}"));
        self.br(&b_join);

        // ── 5) 低速パス: 今までの呼び出し ──
        self.start_block(&b_slow);
        // 低速パスが積む値（レシーバ・引数のハンドル・結果）は、結果が生の数か使わない値なら経路の中で巻き戻す（7-17）
        let region = (matches!(ret, Ty::Float | Ty::Int) || self.call_value_discarded(func))
            .then(|| self.begin_fallback_region())
            .flatten();
        // ポインタのまま渡したレシーバ（3-10 の ⅷ）: セルを埋める読み出しに使うハンドルを、本当のブロックから作る
        for (i, _, real, h) in &direct {
            let hh = self.owned_inst_handle(real, h);
            if let Some(g) = got[*i].as_mut() {
                g.0 = hh;
            }
        }
        // 次から高速パスを通れるように、空だった入れ子のレシーバ・引数のポインタの読み出しの IC のセルを埋める（`CB_ATTR_BLOCK` は
        // セルが空のうちは空を返す）。ガード付きのレシーバは、ガードのセルが空なら埋める（結果は今までの呼び出しのガードが
        // もう一度決める）。ポインタが取れてほかの検査で外れたとき（`__copy__` を持つクラスがある など）は何も足さない。
        // ⚠ 以前はレシーバのセルしか埋めず、`self.pos.add_scaled(self.vel, dt)` の `self.vel` がいつも空で、毎回この経路を通った。
        for (h, a, p, ic) in got.iter().flatten().cloned().collect::<Vec<_>>() {
            let Some(a) = a else { continue };
            let empty = self.fresh_reg();
            self.ec(&format!("{empty} = icmp eq ptr {p}, null"));
            let (b_fill, b_cont) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&empty, &b_fill, &b_cont);
            self.start_block(&b_fill);
            self.block_src_handle(BlockSrc::Field { parent_h: &h, attr: &a, pclass: None }, ic);
            self.br(&b_cont);
            self.start_block(&b_cont);
        }
        // 呼ぶ先がたどる子のセルが空なら埋める（子を読み、`CB_INST_BLOCK` が子のクラスを表と照合して埋める）。レシーバは
        // ローカル変数（上で確かめた）なので、`h` がレシーバのハンドル。子のクラスが表と違えばセルは空のまま（毎回この経路）
        if let Some(Some((h, _, _, _))) = got.first().cloned() {
            for (r, cell) in &req_cells {
                let cell_ref = cell.trim_start_matches("ptr ").to_string();
                let have = self.fresh_reg();
                self.ec(&format!("{have} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
                let empty = self.fresh_reg();
                self.ec(&format!("{empty} = icmp eq i64 {have}, 0"));
                let (b_fill, b_cont) = (self.fresh_blk(), self.fresh_blk());
                self.br_cond(&empty, &b_fill, &b_cont);
                self.start_block(&b_fill);
                let ch = self.block_src_handle(BlockSrc::Field { parent_h: &h, attr: &r.attr, pclass: None }, None);
                let table = self.direct_class_desc(&r.class).expect("checked by `blk_block_fields`");
                self.call_cb(CB_INST_BLOCK, &[format!("i64 {ch}"), table, cell.clone()]);
                self.br(&b_cont);
                self.start_block(&b_cont);
            }
        }
        if let (Some(cell), Some(Some((h, a, _, ic)))) = (&guard_cell, got.first().cloned()) {
            let cell_ref = cell.trim_start_matches("ptr ").to_string();
            let have = self.fresh_reg();
            self.ec(&format!("{have} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
            let empty = self.fresh_reg();
            self.ec(&format!("{empty} = icmp eq i64 {have}, 0"));
            let (b_fill, b_cont) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&empty, &b_fill, &b_cont);
            self.start_block(&b_fill);
            let oh = match &a {
                Some(a) => self.block_src_handle(BlockSrc::Field { parent_h: &h, attr: a, pclass: None }, ic),
                None => h,
            };
            let cls = recv.class.clone();
            let cptr = self.str_const(cls.as_bytes());
            let need_mut = i32::from(matches!(sig.params[0], BlkOp::Ptr(_)));
            self.call_cb(CB_METHOD_GUARD, &[
                format!("i64 {oh}"), cptr, format!("i32 {}", cls.len()), cell.clone(), format!("i32 {need_mut}"),
            ]);
            self.br(&b_cont);
            self.start_block(&b_cont);
        }
        let (v, vt) = match self.gen_method_call_expr(func, args, site) {
            Some(x) => x,
            None => (self.gen_call(func, args, site), Ty::Handle),
        };
        let v = match ret {
            Ty::Float => self.to_f64(&v, vt),
            Ty::Int => self.to_i64(&v, vt),
            _ => self.to_handle(&v, vt),
        };
        if !self.terminated {
            self.ec(&format!("store {rt} {v}, ptr {slot}"));
        }
        self.end_fallback_region(region);
        self.br(&b_join);

        self.start_block(&b_join);
        let out = self.fresh_reg();
        self.ec(&format!("{out} = load {rt}, ptr {slot}"));
        // 要素のレシーバを従来の経路で取ったなら、取る前の保存点まで巻き戻す（結果は生の数か使わない値）
        if let Some(eb) = elem_block {
            self.end_slot_elem(eb);
        }
        Some((out, ret))
    }

    /// `@{name}_blk(...)` — ポインタで呼ぶ変種（copy_alloc_speed_plan.md 7-14）。仮引数は `sig` のとおり: `mut self` は先頭の
    /// ブロックのポインタ（`ptr %_bp_self`）、`let self` / `let` のクラスの仮引数は数値のフィールドの生値（宣言の順・`_fast` と同じ）、
    /// `int` / `float` は生値。戻り値は `_impl` と同じ内部 ABI。
    ///
    /// 呼ぶ側は、レシーバのクラス（ガード付きならクラスの型記述子）・全フィールドの初期化のフラグ・不変のフラグを確かめてから呼ぶので、
    /// `self.f` の読み書きはポインタへの検査なしの `load` / `store` にする（[`Self::emit_blk_self_read`] /
    /// [`Self::emit_blk_self_write`]）。本体がコールバック（`blk_failed`）・LLVM の組み込みのほかの関数を呼ぶか、平たくした
    /// 仮引数・`mut self` を値として使う（`fast_failed`）なら作らずに `false` を返す。
    pub(super) fn emit_fn_blk(&mut self, name: &str, params: &[Param], ret_ty: Ty, body: &[Stmt], sig: &BlkSig) -> bool {
        self.alloca_buf.clear();
        self.code_buf.clear();
        self.view_iters.clear();
        self.begin_module_globals(params, body);
        self.reg = 0;
        self.blk = 0;
        self.terminated = false;
        self.locals.clear();
        // 持ち上げた入れ子の `fn` の呼び出しを引く鍵（2-24・`lifted_call`）
        self.lift_fn = name.to_string();
        self.name_to_slot = harvest_local_slots(body);
        self.binding_mut = crate::vm::compiler::binding_mutability(params, body);
        let max_slot = self.name_to_slot.values().copied().max().map_or(0, |m| m as usize + 1);
        self.locals_by_slot = vec![None; max_slot];
        self.loop_stack.clear();
        self.loop_dirty.clear();
        self.try_stack.clear();
        self.loop_try_depth.clear();
        self.loop_owned_depth.clear();
        self.owned_scopes.clear();
        self.err_exits.clear();
        self.cur_blk = "entry".to_string();
        self.iter_scopes.clear();
        self.fresh_regs.clear();
        self.built_regs.clear();
        self.overwritten.clear();
        self.built_blocks.clear();
        self.owned_built.clear();
        self.str_built.clear();
        self.owned_build_for.clear();
        self.set_addr_local_cands(params, body);
        self.addr_locals.clear();
        self.addr_lists.clear();
        self.str_slots.clear();
        self.dict_addrs.clear();
        self.dict_addr_cands.clear();
        self.char_views.clear();
        self.read_checked_blocks.clear();
        self.addr_param_blocks.clear();
        self.mut_param_blocks.clear();
        self.end_self_zero();
        self.hoisted_texts.clear();
        self.plain_seqs.clear();
        self.known_num.clear();
        self.sound_locals.clear();
        self.handle_store_log.clear();
        self.declared_log.clear();
        self.ip_vars.clear();
        self.ap_vars.clear();
        self.fp_vars.clear();
        self.block_stack.clear();
        self.preread_fields.clear();
        self.current_fn_ret = ret_ty;
        self.param_classes.clear();
        self.set_param_types(params);
        self.blk_mode = true;
        self.blk_failed = false;
        self.blk_self = None;
        self.blk_self_mut = false;
        self.blk_cur_reqs.clear();
        // 本体がエラーを積みうるか（④ の ②）は、この本体の中で数えた分で決める（数は `_impl` の判定の後なので、終わったら戻す）
        let counts_at_start = (self.fail_sites, self.overflow_sites, self.escape_sites);
        // 平たくした仮引数とポインタで受けた `self` は値として表せない（使ったら `fast_failed`・`_fast` と同じ仕組み）
        self.fast_mode = true;
        self.fast_failed = false;
        self.fast_flattened.clear();

        let mut sig_parts: Vec<String> = Vec::new();
        for (i, (p, op)) in params.iter().zip(&sig.params).enumerate() {
            match op {
                BlkOp::Ptr(_) | BlkOp::Ref(_) => {
                    sig_parts.push("ptr %_bp_self".to_string());
                    self.blk_self = Some("%_bp_self".to_string());
                    self.blk_self_mut = matches!(op, BlkOp::Ptr(_));
                    self.fast_flattened.insert(p.name.clone());
                }
                BlkOp::Flat(cls) => {
                    for (field, ty) in self.class_fields_ord.get(cls).cloned().unwrap_or_default() {
                        let reg = field_reg("fp", &p.name, &field.to_string());
                        let al = field_reg("fpral", &p.name, &field.to_string());
                        let t = llvm_ty(ty);
                        sig_parts.push(format!("{t} {reg}"));
                        self.alloca_buf.push_str(&format!("  {al} = alloca {t}, align 8\n"));
                        self.ec(&format!("store {t} {reg}, ptr {al}"));
                        self.preread_fields.insert(format!("{}.{field}", p.name), (al, ty));
                    }
                    self.fast_flattened.insert(p.name.clone());
                }
                BlkOp::Num(ty) => {
                    let reg = format!("%_fph{i}");
                    sig_parts.push(format!("{} {reg}", llvm_ty(*ty)));
                    let al = self.alloca_var(&p.name, store_ty(*ty));
                    self.store_val(*ty, &reg, &al);
                }
            }
        }

        self.gen_stmts(body);
        if ret_ty == Ty::Float {
            if !self.terminated {
                self.ec("ret double 0.0");
                self.terminated = true;
            }
        } else {
            self.ret_handle("0");
        }

        let ok = !self.blk_failed && !self.fast_failed && calls_only_intrinsics(&self.code_buf);
        if ok {
            // エラーを積みうる変種: 呼ぶ側が状態を見る（`check_exc_after_call`・④ の ②）
            if self.fail_sites > counts_at_start.0 {
                self.fn_fails.insert(blk_fail_key(name));
            }
            if self.overflow_sites > counts_at_start.1 {
                self.fn_overflows.insert(blk_fail_key(name));
            }
            // 呼ぶ側が確かめておく子（3-1 の ⅵ の ④）。`generate_llvm_module` が次の反復の `blk_reqs` にする
            let reqs = std::mem::take(&mut self.blk_cur_reqs);
            if !reqs.is_empty() {
                self.blk_reqs_found.insert(name.to_string(), reqs);
            }
            let impl_ret = if ret_ty == Ty::Float { "double" } else { "i64" };
            // 戻り値は状態との組（4-1 の ⅰ・`status_ret.rs`）
            let code = super::status_ret::wrap_status_rets(&self.code_buf, impl_ret);
            self.fn_defs.push_str(&format!(
                "\ndefine internal {} @{name}_blk({}) {{\nentry:\n{}{code}}}\n",
                super::status_ret::st_ty(impl_ret),
                sig_parts.join(", "),
                self.alloca_buf,
            ));
        }
        self.blk_mode = false;
        self.blk_failed = false;
        self.blk_self = None;
        self.blk_self_mut = false;
        self.blk_cur_reqs.clear();
        (self.fail_sites, self.overflow_sites, self.escape_sites) = counts_at_start;
        self.fast_mode = false;
        self.fast_failed = false;
        self.fast_flattened.clear();
        self.ip_vars.clear();
        self.ap_vars.clear();
        self.fp_vars.clear();
        self.preread_fields.clear();
        ok
    }
}
