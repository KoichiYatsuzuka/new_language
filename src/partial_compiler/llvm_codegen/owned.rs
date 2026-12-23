// llvm_codegen/owned.rs — 持っているポインタ・借りたポインタ（object_memory_plan.md 3-9・D-8 / D-9 の包む段）。
//
// 生成コードがオブジェクト（インスタンス・`list` / `dict` / `set`・文字列のボックス）をブロックの先頭へのポインタで持つための骨組み:
// - 値の種類: [`Addr`]（ポインタのレジスタ・持っているか借りたか〔[`Own`]〕・静的な型〔[`ObjTy`]〕）
// - 参照カウントの増減: [`GenCtx::emit_rc`] の 1 か所だけが出す（共有中でなく生きていて上限に届かない管理用の 8 バイトは命令で、ほかはコールバック
//   `CB_OBJ_RC_SLOW`。最後の参照を手放すのも低速パスで、そこで放す）
// - 持っているポインタを入れたローカル: 領域（[`OwnedSlot`]・入口で null）に置き、文の配列の終わり（`gen_stmts`）と、そこを抜ける
//   全部の経路で手放す: `return`・`break` / `continue`（`loop_owned_depth`）・`block_return`（`BlockCtx::owned_depth`）・`finally` を
//   走らせて抜ける経路（`emit_finallys`）・`except` への飛び（`TryCtx::owned`）・エラーを積んで戻る経路（`emit_fn_return_after_error`）。
//   手放した領域は null に戻す（同じ領域をもう一度手放す経路があっても 2 回減らさない）
// - ハンドルとの行き来: ハンドルを期待する所へは [`GenCtx::addr_to_handle`]（アリーナへ積む・`CB_OBJ_TO_HANDLE`）、ハンドルからは
//   [`GenCtx::borrow_from_handle`]（借りたポインタ・`CB_HANDLE_OBJ`）
//
// ⚠ この段（3-9）ではポインタを作る所は試験用のフラグ（[`owned_test_from_env`]・`AR_OWNED_ADDR_TEST=1` で `--compile`）でだけ有効にする:
//   `let` / `mut` で束縛したオブジェクトを、変数のハンドルとは別に持っているポインタでも持ち（[`GenCtx::owned_test_decl`]）、ポインタからハンドルへ
//   戻した値を変数に入れる。動作は変えず（同じオブジェクトを指す）、後始末の経路を `scripts/obj_census.ps1 -OwnedTest` で確かめる。フラグが無いとき
//   領域は 1 つも作られず、生成 IR は変わらない（`scripts/compare_native_ir.ps1`）。ポインタを値として流すのは 3-10 から。

use crate::interpreter::value::owned_addr::HeapKind;
use crate::type_check::InferredType;
use super::*;

/// ポインタの指すオブジェクトの静的な型。
///
/// - `Instance(クラス)`: インスタンス
/// - `List(要素の型)`: `list[T]`（`list` は `Any`）
/// - `Dict` / `Set`: `dict` / `set`
/// - `Str`: 文字列のボックス（⚠ ポインタだけからはハンドルに戻せない・`value::owned_addr` の先頭）
/// - `Cell`: 捕まえた `mut` の変数のセル（`cells.rs`・参照カウントは `Rc` のもので、手放すのは `CB_CELL_DROP`）
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ObjTy {
    Instance(String),
    List(InferredType),
    Dict,
    Set,
    Str,
    Cell,
}

impl ObjTy {
    /// コールバックへ渡す種類。
    pub(super) fn heap_kind(&self) -> HeapKind {
        match self {
            ObjTy::Instance(_) => HeapKind::Instance,
            ObjTy::List(_) => HeapKind::List,
            ObjTy::Dict => HeapKind::Dict,
            ObjTy::Set => HeapKind::Set,
            ObjTy::Str => HeapKind::Str,
            ObjTy::Cell => unreachable!("a cell is not a value on the heap (`GenCtx::release` handles it first)"),
        }
    }

    /// 静的な型がポインタで持てるオブジェクトなら、その型。ほか（数・タプル・共用体・Python のオブジェクトなど）は `None`（ハンドルのまま）。
    ///
    /// 例: `ObjTy::of(&InferredType::ListOf(Box::new(InferredType::Int)))` は `Some(ObjTy::List(Int))`
    pub(super) fn of(t: &InferredType) -> Option<ObjTy> {
        use InferredType as T;
        Some(match t {
            T::NamedInstance(c) => ObjTy::Instance(c.clone()),
            T::List => ObjTy::List(T::Any),
            T::ListOf(e) => ObjTy::List((**e).clone()),
            T::Dict | T::DictOf(..) => ObjTy::Dict,
            T::Set | T::SetOf(_) => ObjTy::Set,
            T::Str => ObjTy::Str,
            _ => return None,
        })
    }

    /// ポインタからハンドルへ戻せるか（文字列は長さが要る・D-11 の後）。
    fn has_handle(&self) -> bool {
        !matches!(self, ObjTy::Str | ObjTy::Cell)
    }
}

/// ポインタを持っているか（参照カウントを 1 つ持つ・手放すときに減らす）、借りたか（数えない・ほかの持ち主が生かしている間だけ使う）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Own {
    Owned,
    Borrowed,
}

/// 生成コードのポインタの値。
///
/// - `reg`: ポインタのレジスタ（LLVM の `ptr`）
/// - `own`: 持っているか借りたか
/// - `obj`: 指すオブジェクトの静的な型
/// - `nullable`: 空でありうるか（ハンドルから借りたポインタは、値がその種類のオブジェクトでなければ空）
#[derive(Clone, Debug)]
pub(super) struct Addr {
    pub(super) reg: String,
    pub(super) own: Own,
    pub(super) obj: ObjTy,
    pub(super) nullable: bool,
}

/// 持っているポインタを入れたローカルの領域（入口で null・`GenCtx::owned_scopes` に宣言の順に積む）。
///
/// - `name`: 変数の名前（代入で引く）
/// - `al`: 領域（`alloca ptr`）のレジスタ
/// - `obj`: 入れるオブジェクトの静的な型
#[derive(Clone, Debug)]
pub(super) struct OwnedSlot {
    name: String,
    al: String,
    obj: ObjTy,
}

/// 試験用のフラグ（3-9）: 環境変数 `AR_OWNED_ADDR_TEST` が空でない値で設定されていれば真（`generate_llvm_module` が読む）。
pub(super) fn owned_test_from_env() -> bool {
    std::env::var("AR_OWNED_ADDR_TEST").is_ok_and(|v| !v.is_empty())
}

impl<'a> GenCtx<'a> {
    /// 参照カウントを 1 足す（`delta` = 1）か、参照を 1 つ手放す（`delta` = -1・0 になったら放す）命令を出す。参照カウントを増減する
    /// 命令はここだけが出す（3-9）。`p` は空でないポインタのレジスタ。
    ///
    /// 高速パスは、共有中でなく生きていて上限に届かない管理用の 8 バイト（足すときは数が 1 以上、手放すときは 2 以上）で、それをふつうに増減する
    /// （`Relaxed` の読み書き・Rust の `inst_ref::mgmt` と同じ）。ほか（共有中・最後の参照・放したオブジェクトのフラグ・上限）は
    /// `CB_OBJ_RC_SLOW` がRust の参照と同じ規則で行う（共有中は原子的な命令・最後の参照なら放す・フラグなら止める）。ただし `str` のボックスを
    /// 手放す低速パスは `@_ar_text_drop`（最後の参照なら exe の解放の関数で放す・3-23 の ⅰ）、インスタンスは `@_ar_inst_drop`（3-23 の ⅲ）。
    pub(super) fn emit_rc(&mut self, p: &str, kind: HeapKind, delta: i32) {
        debug_assert!(delta == 1 || delta == -1, "a reference count changes by one");
        if self.terminated {
            return;
        }
        let (mask, limit) = (kind.rc_mask(), kind.rc_limit());
        let lo: u64 = if delta > 0 { 1 } else { 2 };
        let w = self.fresh_reg();
        self.ec(&format!("{w} = load atomic i64, ptr {p} monotonic, align 8"));
        let x = if mask == u64::MAX {
            w.clone()
        } else {
            let x = self.fresh_reg();
            // LLVM の整数の定数は符号つきの 10 進で書く（どれも 2^63 未満）
            self.ec(&format!("{x} = and i64 {w}, {}", mask as i64));
            x
        };
        let (y, fast) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{y} = sub i64 {x}, {lo}"));
        self.ec(&format!("{fast} = icmp ult i64 {y}, {}", (limit - lo) as i64));
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&fast, &b_fast, &b_slow);
        self.start_block(&b_fast);
        let w1 = self.fresh_reg();
        self.ec(&format!("{w1} = add i64 {w}, {delta}"));
        self.ec(&format!("store atomic i64 {w1}, ptr {p} monotonic, align 8"));
        self.br(&b_done);
        self.start_block(&b_slow);
        if kind == HeapKind::Str && delta < 0 {
            // `str` のボックスは、最後の参照なら生成コードが exe の解放の関数で放す（`text_ops` の `@_ar_text_drop`・3-23 の ⅰ）
            self.note_cb_use(CB_OBJ_RC_SLOW);
            self.ec(&format!("call void @_ar_text_drop(ptr {p})"));
        } else if kind == HeapKind::List && delta < 0 {
            // `list` は、最後の参照で数の配列なら生成コードが領域とブロックを放す（`heap_ops` の `@_ar_list_drop`・3-23 の ⅳ）
            self.note_cb_use(CB_OBJ_RC_SLOW);
            self.ec(&format!("call void @_ar_list_drop(ptr {p})"));
        } else if kind == HeapKind::Instance && delta < 0 {
            // インスタンスは、最後の参照で放せる形なら生成コードがスロットの子を手放して放す（`heap_ops` の `@_ar_inst_drop`・3-23 の ⅲ）
            self.note_cb_use(CB_OBJ_RC_SLOW);
            self.ec(&format!("call void @_ar_inst_drop(ptr {p})"));
        } else {
            self.call_cb(CB_OBJ_RC_SLOW, &[format!("ptr {p}"), format!("i32 {}", kind.code()), format!("i32 {delta}")]);
        }
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// ポインタ `p` が空でなければ [`Self::emit_rc`] する。
    fn emit_rc_nullable(&mut self, p: &str, kind: HeapKind, delta: i32) {
        if self.terminated {
            return;
        }
        let (b_rc, b_done) = (self.fresh_blk(), self.fresh_blk());
        let null = self.fresh_reg();
        self.ec(&format!("{null} = icmp eq ptr {p}, null"));
        self.br_cond(&null, &b_done, &b_rc);
        self.start_block(&b_rc);
        self.emit_rc(p, kind, delta);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// 借りたポインタを持っているポインタにする（参照カウントを 1 足す）。
    pub(super) fn retain(&mut self, a: Addr) -> Addr {
        debug_assert_eq!(a.own, Own::Borrowed, "only a borrowed address is retained");
        let kind = a.obj.heap_kind();
        match a.nullable {
            true => self.emit_rc_nullable(&a.reg, kind, 1),
            false => self.emit_rc(&a.reg, kind, 1),
        }
        Addr { own: Own::Owned, ..a }
    }

    /// 持っているポインタを手放す（参照カウントを 1 減らし、0 なら放す）。
    pub(super) fn release(&mut self, a: Addr) {
        debug_assert_eq!(a.own, Own::Owned, "only an owned address is released");
        if a.obj == ObjTy::Cell {
            if !self.terminated {
                self.call_cb(CB_CELL_DROP, &[format!("ptr {}", a.reg)]);
            }
            return;
        }
        let kind = a.obj.heap_kind();
        match a.nullable {
            true => self.emit_rc_nullable(&a.reg, kind, -1),
            false => self.emit_rc(&a.reg, kind, -1),
        }
    }

    /// ハンドル `h` の値が `obj` の種類のオブジェクトなら、その借りたポインタ（でなければ空・`CB_HANDLE_OBJ`）。ポインタは、そのハンドルのスロットが値を
    /// 持っている間だけ使える。
    pub(super) fn borrow_from_handle(&mut self, h: &str, obj: ObjTy) -> Addr {
        let r = self.call_cb(CB_HANDLE_OBJ, &[format!("i64 {h}"), format!("i32 {}", obj.heap_kind().code())]);
        Addr { reg: r, own: Own::Borrowed, obj, nullable: true }
    }

    /// ポインタをハンドルにする（アリーナへ積む・参照カウントを 1 足す・`CB_OBJ_TO_HANDLE`）。ポインタは変わらない（持っていれば持ったまま）。
    /// 空でありうるポインタは、空なら `fallback` のハンドル。文字列のポインタは渡さない（[`ObjTy::has_handle`]）。
    pub(super) fn addr_to_handle(&mut self, a: &Addr, fallback: &str) -> String {
        assert!(a.obj.has_handle(), "a str address has no handle until D-11 (object_memory_plan.md 3-6)");
        let kind = a.obj.heap_kind().code();
        if !a.nullable {
            return self.call_cb(CB_OBJ_TO_HANDLE, &[format!("ptr {}", a.reg), format!("i32 {kind}")]);
        }
        let null = self.fresh_reg();
        self.ec(&format!("{null} = icmp eq ptr {}, null", a.reg));
        let (b_conv, b_done) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&null, &b_done, &b_conv);
        self.start_block(&b_conv);
        let h = self.call_cb(CB_OBJ_TO_HANDLE, &[format!("ptr {}", a.reg), format!("i32 {kind}")]);
        let conv_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {h}, %{conv_end} ], [ {fallback}, %{from} ]"));
        r
    }

    /// インスタンスの持っているポインタ `p`（空でありうる）をハンドルにする（空なら `fallback`・[`Self::addr_to_handle`]）。ポインタで持つ
    /// ローカル（3-10 の ⅱ・`owned_locals.rs`）の外れたときの経路と安全網が使う。
    pub(super) fn owned_inst_handle(&mut self, p: &str, fallback: &str) -> String {
        // クラスの名前は種類の番号にしか使わない
        let a = Addr { reg: p.to_string(), own: Own::Owned, obj: ObjTy::Instance(String::new()), nullable: true };
        self.addr_to_handle(&a, fallback)
    }

    /// 名前 `name` の持っているポインタの領域を作り（入口で null）、スコープの表に積む。
    pub(super) fn new_owned_slot(&mut self, name: &str, obj: ObjTy) -> String {
        // `str` の領域は `%_osN`（`SharedText` のレイアウト: ボックスのポインタだけの 8 バイト・3-13・3-6。後始末はその 8 バイトをボックスのポインタとして読む）、ほかは `%_owN`
        let al = format!("{}{}", if obj == ObjTy::Str { "%_os" } else { "%_ow" }, self.reg);
        self.reg += 1;
        self.ea(&format!("{al} = alloca ptr, align 8"));
        self.ea(&format!("store ptr null, ptr {al}"));
        self.owned_scopes.push(OwnedSlot { name: name.to_string(), al: al.clone(), obj });
        al
    }

    /// 領域 `slot` へ持っているポインタ `a` を入れ（領域が持つ）、前に持っていたポインタを手放す。
    fn put_owned(&mut self, slot: &OwnedSlot, a: Addr) {
        debug_assert_eq!(a.own, Own::Owned, "a slot holds owned addresses");
        let old = self.fresh_reg();
        self.ec(&format!("{old} = load ptr, ptr {}", slot.al));
        self.ec(&format!("store ptr {}, ptr {}", a.reg, slot.al));
        self.release(Addr { reg: old, own: Own::Owned, obj: slot.obj.clone(), nullable: true });
    }

    /// `owned_scopes[depth..]` の領域を内側から手放して空にする（抜ける経路・文の配列の終わり）。⚠ 生成の続きのために表は変えない
    /// （抜ける経路の後も、同じスコープの続きを出す）。届かない位置には出さない。
    pub(super) fn drop_owned_from(&mut self, depth: usize) {
        self.drop_owned_range(depth, self.owned_scopes.len());
    }

    /// `owned_scopes[from..to]` の領域を内側から手放して空にする（[`Self::drop_owned_from`] の範囲の版。`finally` を走らせて抜ける経路が、
    /// 先に手放した内側を除くのに使う）。
    pub(super) fn drop_owned_range(&mut self, from: usize, to: usize) {
        let to = to.min(self.owned_scopes.len());
        if self.terminated || to <= from {
            return;
        }
        for slot in self.owned_scopes[from..to].to_vec().into_iter().rev() {
            let old = self.fresh_reg();
            self.ec(&format!("{old} = load ptr, ptr {}", slot.al));
            self.ec(&format!("store ptr null, ptr {}", slot.al));
            self.release(Addr { reg: old, own: Own::Owned, obj: slot.obj, nullable: true });
        }
    }

    /// 文の配列の終わり: `owned_scopes[depth..]`（この順序で宣言した領域）を手放して表から外す（抜けて終わった並びは、抜ける経路で
    /// 手放してあるので外すだけ）。
    pub(super) fn end_owned_scope(&mut self, depth: usize) {
        self.drop_owned_from(depth);
        self.owned_scopes.truncate(depth);
    }

    /// 名前の無い一時領域（入口で null）を作ってスコープの表に積む（3-10 の ⅰ: アリーナに積まずに作った生成の結果を、外の生成が
    /// スロットへ移すまで持つ。その間に抜ける経路は、ほかの領域と同じく手放す）。使い終えたら [`Self::forget_owned_slot`] で表から外す。
    pub(super) fn new_temp_owned_slot(&mut self, obj: ObjTy) -> String {
        self.new_owned_slot("", obj)
    }

    /// 一時領域 `al` のポインタを手放して空にし、表から外す（3-10 の ⅲ: ポインタで渡した生成の結果を、呼んだ後で放す）。
    pub(super) fn release_temp_owned(&mut self, al: &str) {
        self.drop_temp_owned(al);
        self.forget_owned_slot(al);
    }

    /// 一時領域 `al` のポインタをこの位置で手放して空にする（表には残す・ほかの経路で移す呼ぶ側が、全部の経路を出した後で外す）。
    pub(super) fn drop_temp_owned(&mut self, al: &str) {
        if let Some(d) = self.owned_scopes.iter().position(|s| s.al == al) {
            self.drop_owned_range(d, d + 1);
        }
    }

    /// 領域 `al` を表から外す（どの経路でも空にした後・生成のコードの位置は変えない）。
    pub(super) fn forget_owned_slot(&mut self, al: &str) {
        self.owned_scopes.retain(|s| s.al != al);
    }

    /// `r` がアリーナに積まずに作った生成の結果（`owned_built`）なら、ポインタの参照をアリーナへ移したハンドル（従来の経路を通ったなら
    /// その結果のハンドル）にして返す（`CB_OBJ_GIVE_HANDLE`・一時領域は空にする）。ほかの値は `r` のまま。返したハンドルは
    /// 今までの生成の結果と同じ扱い（作りたて・生成の結果・ブロックのポインタ）。`forget` なら一時領域を表から外す（ほかの経路でスロットへ移す
    /// 呼ぶ側は、全部の経路を出した後で外す）。
    pub(super) fn settle_owned(&mut self, r: &str, forget: bool) -> String {
        // 領域へ作った生成の引数の `str`（3-14 の ⅲ）: 領域の値をアリーナへ移す（領域は空になる・空ならエラーが積まれていて `None`）
        if let Some(slot) = self.str_built.get(r).cloned() {
            if forget {
                self.str_built.remove(r);
                self.forget_owned_slot(&slot);
            }
            if self.terminated {
                return r.to_string();
            }
            return self.call_cb(CB_STR_SLOT_GIVE, &[format!("ptr {slot}")]);
        }
        let Some((blk, al)) = self.owned_built.get(r).cloned() else { return r.to_string() };
        if forget {
            self.owned_built.remove(r);
            self.forget_owned_slot(&al);
        }
        if self.terminated {
            return r.to_string();
        }
        let class = self.built_blocks.get(r).map(|(_, c)| c.clone()).expect("an owned result is a built instance");
        let null = self.fresh_reg();
        self.ec(&format!("{null} = icmp eq ptr {blk}, null"));
        let from = self.cur_blk.clone();
        let (b_give, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&null, &b_done, &b_give);
        self.start_block(&b_give);
        let h = self.call_cb(CB_OBJ_GIVE_HANDLE, &[format!("ptr {blk}"), format!("i32 {}", HeapKind::Instance.code())]);
        let give_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let nr = self.fresh_reg();
        self.ec(&format!("{nr} = phi i64 [ {h}, %{give_end} ], [ {r}, %{from} ]"));
        // どちらの経路でも領域は空（ポインタが null なら領域は初めから空。経路によらず書くので、後始末の経路のたどり〔単体テスト〕と合う）
        self.ec(&format!("store ptr null, ptr {al}"));
        self.fresh_regs.insert(nr.clone());
        self.built_regs.insert(nr.clone());
        self.built_blocks.insert(nr.clone(), (blk, class));
        nr
    }

    /// 引数の配列のうちアリーナに積まずに作った生成の結果を、全部アリーナへ移したハンドルに替える（[`Self::settle_owned`]・スロットへ移さない
    /// 呼び出しの前）。
    pub(super) fn settle_owned_args(&mut self, args: &mut [(String, Ty)]) {
        for a in args.iter_mut() {
            a.0 = self.settle_owned(&a.0, true);
        }
    }

    /// 試験用のフラグでポインタを作るか（typed の変種とポインタで呼ぶ変種はコールバックを持たないので作らない）。
    fn owned_test_active(&self) -> bool {
        self.owned_test && !self.typed_mode && !self.blk_mode
    }

    /// 試験用のフラグ（3-9）: `let` / `mut` の `name` に束縛するハンドル `h`（式 `expr` の値）がポインタで持てる型なら、そのオブジェクトを借りて
    /// 参照カウントを足し、新しい領域に持つ。変数へは、ポインタからハンドルへ戻した値（同じオブジェクト）を返す（行き来の変換を通す）。
    /// フラグが無い・ポインタで持てない型なら `h` のまま。
    pub(super) fn owned_test_decl(&mut self, name: &str, h: &str, expr: &Expr) -> String {
        if !self.owned_test_active() || self.terminated {
            return h.to_string();
        }
        let Some(obj) = self.value_ty(expr).as_ref().and_then(ObjTy::of) else {
            return h.to_string();
        };
        let borrowed = self.borrow_from_handle(h, obj.clone());
        let owned = self.retain(borrowed);
        self.new_owned_slot(name, obj.clone());
        let slot = self.owned_scopes.last().cloned().expect("pushed above");
        self.put_owned(&slot, owned.clone());
        match obj.has_handle() {
            true => self.addr_to_handle(&owned, h),
            false => h.to_string(),
        }
    }

    /// 試験用のフラグ（3-9）: 領域のある変数 `name` へハンドル `h` を代入した。同じ種類のオブジェクトなら新しく持ち、前に持っていたポインタを
    /// 手放す（違う種類の値なら領域は空になる）。
    pub(super) fn owned_test_assign(&mut self, name: &str, h: &str) {
        if !self.owned_test_active() || self.terminated {
            return;
        }
        let Some(slot) = self.owned_scopes.iter().rev().find(|s| s.name == name).cloned() else {
            return;
        };
        let borrowed = self.borrow_from_handle(h, slot.obj.clone());
        let owned = self.retain(borrowed);
        self.put_owned(&slot, owned);
    }
}
