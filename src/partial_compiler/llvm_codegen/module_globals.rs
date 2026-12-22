// llvm_codegen/module_globals.rs — モジュールの最上位の変数（`let` / `mut` / `const`）を、置き場のセルへの読み書きにする
// （full_compile_plan.md 5-2・D-9）。
//
// 変数の並びはここで決め、名前の表 `ar_globals`（`{ i64 数, [数 x { ptr, i64 }] }`）として DLL の外へ出す。読み込む側
// （`exec/native_module.rs`）がその並びの置き場（`interpreter/global_block.rs`: 1 つ 24 バイトのセル `{ i64 状態, i64 タグ, i64 中身 }`）を
// 作り、最上位の文はそこへ束縛する。生成コードは:
// - 置き場の先頭を、関数で最初に使う所で 1 回だけ受け取る（`CB_GLOBALS_BLOCK`・領域 `%_globals`）
// - 読み: 数はタグを確かめて中身を読む。ほかは束縛済みなら値をハンドルにする（`CB_TAGGED_HANDLE`）。文字列の連結・長さは、セルの中身を
//   `str` のスロットとしてそのまま渡す（[`GenCtx::gen_global_str_slot`]）
// - 代入: 数・真偽値・`None` は、書き換えられる束縛で古い値が参照を持たなければ直接書く。`str` の連結とリテラルはセルの中身へ直接書く
//   （`s += ..` はその場で伸ばす）。ほかは `CB_STORE_GLOBAL`（共有していれば写す・VM の `CopyForAssign` と同じ）
// - `freeze` は `CB_FREEZE_GLOBAL`
//
// ⚠ 束縛がまだ無い（状態 0）・タグが違うときは、どれも名前で引くコールバック（`CB_GET_GLOBAL_IC` / `CB_GET_GLOBAL_NUM` /
//   `CB_STORE_GLOBAL`）に回る。`NameError`・同じ名前の組み込み・型の違うエラーの文面はそこで決まる。
// ⚠ 関数・クラス・import した名前・`static mut` は並びに入れない（full_compile_plan.md 5-3）。

use super::expr::ConcatParts;
use super::num::kind_of;
use super::*;
use crate::interpreter::global_block::{MUT, UNBOUND};
use crate::interpreter::value::tagged_tag as tag;
use crate::type_check::InferredType;

/// DLL の外へ出す表の名前。
pub(super) const TABLE: &str = "ar_globals";
/// 1 つのセルの大きさ（バイト・`global_block::Cell`）。
const CELL: usize = 24;

/// モジュールの最上位の変数。
#[derive(Default)]
pub(super) struct ModuleGlobals {
    /// 並び（宣言の順）
    names: Vec<String>,
    /// 名前 → 番号
    index: HashMap<String, usize>,
    /// `mut` で宣言した名前と、宣言の型が数ならその型区分
    muts: HashMap<String, Option<Ty>>,
}

impl ModuleGlobals {
    pub(super) fn new(stmts: &[Stmt], annotations: &AstAnnotations) -> ModuleGlobals {
        use crate::decl_names::DeclOrigin as D;
        let mut g = ModuleGlobals::default();
        for s in stmts {
            crate::decl_names::each_declared_name(s, &mut |n, origin, _| {
                if !matches!(origin, D::Let | D::Mut | D::TupleLet | D::TupleMut) || n == "_" {
                    return;
                }
                if !g.index.contains_key(n) {
                    g.index.insert(n.to_string(), g.names.len());
                    g.names.push(n.to_string());
                }
                if matches!(origin, D::Mut | D::TupleMut) {
                    g.muts.insert(n.to_string(), declared_num(s, annotations));
                }
            });
        }
        g
    }

    /// 関数から代入できる変数か。
    pub(super) fn is_mut(&self, name: &str) -> bool {
        self.muts.contains_key(name)
    }

    /// 名前の表の IR。`names` は名前ごとの定数（`ptr @_sN`, 長さ）。変数が無ければ空。
    pub(super) fn table_ir(&self, names: &[(String, usize)], windows: bool) -> String {
        src_names::name_table_ir(TABLE, names, windows)
    }

    pub(super) fn names(&self) -> &[String] {
        &self.names
    }
}

/// `mut x: int = ..` / `mut x = <数の式>` の型区分。数と決まらなければ `None`。
fn declared_num(s: &Stmt, annotations: &AstAnnotations) -> Option<Ty> {
    let Stmt::Mut(_, ann, value, _) = s else { return None };
    match ann.as_deref().map(str::trim) {
        Some("int") => Some(Ty::Int),
        Some("float") => Some(Ty::Float),
        Some(_) => None,
        None => match value {
            Expr::Int(_) => Some(Ty::Int),
            Expr::Float(_) => Some(Ty::Float),
            value => {
                let id = super::expr::expr_node_id(value).filter(|&n| n != 0)?;
                match annotations.resolved_type(id)? {
                    InferredType::Int => Some(Ty::Int),
                    InferredType::Float => Some(Ty::Float),
                    _ => None,
                }
            }
        },
    }
}

impl GenCtx<'_> {
    /// 関数を出し始める所: 置き場の先頭はまだ受け取っていない。関数が自分で宣言する名前を覚える。
    pub(super) fn begin_module_globals(&mut self, params: &[Param], body: &[Stmt]) {
        self.globals_slot = false;
        self.own_names = super::owned_locals::declared_names(params, body);
    }

    /// `name` が置き場にある最上位の変数なら、その番号。関数が自分で宣言する名前（どこかのブロックだけでも）なら `None`。
    ///
    /// ⚠ `locals` に無いことでは決められない: ポインタで持つローカル（`str_locals` など）は `locals` に入らない。関数より**後**に宣言した
    ///   最上位の変数は、ローカルと同じ名前でありうる（先にあれば再宣言の静的なエラー）。
    pub(super) fn module_global(&self, name: &str) -> Option<usize> {
        if self.own_names.contains(name) {
            return None;
        }
        self.globals.index.get(name).copied()
    }

    /// `i` 番目のセルのポインタ。置き場の先頭は関数で 1 回だけ受け取る。
    fn global_cell(&mut self, i: usize) -> String {
        if !std::mem::replace(&mut self.globals_slot, true) {
            self.ea("%_globals = alloca ptr, align 8");
            self.ea("store ptr null, ptr %_globals, align 8");
        }
        let (b_fetch, b_have) = (self.fresh_blk(), self.fresh_blk());
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr %_globals, align 8"));
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {p}, null"));
        let from = self.cur_blk.clone();
        self.br_cond(&isnull, &b_fetch, &b_have);
        self.start_block(&b_fetch);
        let got = self.call_cb(CB_GLOBALS_BLOCK, &[format!("ptr @{TABLE}")]);
        self.ec(&format!("store ptr {got}, ptr %_globals, align 8"));
        let fetch_end = self.cur_blk.clone();
        self.br(&b_have);
        self.start_block(&b_have);
        let base = self.fresh_reg();
        self.ec(&format!("{base} = phi ptr [ {p}, %{from} ], [ {got}, %{fetch_end} ]"));
        self.gep_bytes(&base, i * CELL)
    }

    fn gep_bytes(&mut self, p: &str, off: usize) -> String {
        let r = self.fresh_reg();
        self.ec(&format!("{r} = getelementptr inbounds i8, ptr {p}, i64 {off}"));
        r
    }

    /// ポインタ `p` の `i64` を読んで `cond`（`icmp` の述語と右辺）を確かめた `i1`。
    fn word_is(&mut self, p: &str, cond: &str) -> String {
        let v = self.fresh_reg();
        self.ec(&format!("{v} = load i64, ptr {p}, align 8"));
        let (pred, rhs) = cond.split_once(' ').expect("`<predicate> <value>`");
        let r = self.fresh_reg();
        self.ec(&format!("{r} = icmp {pred} i64 {v}, {rhs}"));
        r
    }

    /// 2 つの経路が出した `i64` を 1 つにする。
    fn join_i64(&mut self, a: (&str, &str), b: (&str, &str)) -> String {
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {}, %{} ], [ {}, %{} ]", a.0, a.1, b.0, b.1));
        r
    }

    /// 最上位の名前 `name` の値のハンドル。
    pub(super) fn emit_get_global(&mut self, name: &str) -> String {
        let Some(i) = self.module_global(name) else { return self.emit_get_global_by_name(name) };
        let cell = self.global_cell(i);
        let bound = self.word_is(&cell, &format!("ne {UNBOUND}"));
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&bound, &b_fast, &b_slow);
        self.start_block(&b_fast);
        let slot = self.gep_bytes(&cell, 8);
        let fast = self.call_cb(CB_TAGGED_HANDLE, &[format!("ptr {slot}")]);
        let fast_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_slow);
        let slow = self.emit_get_global_by_name(name);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        self.join_i64((&fast, &fast_end), (&slow, &slow_end))
    }

    /// 最上位の名前を名前で読む（箇所のセルにスロットの番号を覚える・`CB_GET_GLOBAL_IC`）。
    fn emit_get_global_by_name(&mut self, name: &str) -> String {
        let cell = self.ic_cell();
        let ptr = self.str_const(name.as_bytes());
        self.call_cb(CB_GET_GLOBAL_IC, &[cell, ptr, format!("i32 {}", name.len())])
    }

    /// 静的な型が数の最上位の変数を読む。型が違えば `TypeError`（`CB_GET_GLOBAL_NUM`）。
    pub(super) fn emit_get_global_num(&mut self, name: &str, t: Ty) -> (String, Ty) {
        let bits = match self.module_global(name) {
            None => self.emit_get_global_num_by_name(name, t),
            Some(i) => {
                let cell = self.global_cell(i);
                let tag_at = self.gep_bytes(&cell, 8);
                let want = if t == Ty::Float { tag::FLOAT } else { tag::INT };
                let ok = self.word_is(&tag_at, &format!("eq {want}"));
                let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
                self.br_cond(&ok, &b_fast, &b_slow);
                self.start_block(&b_fast);
                let body = self.gep_bytes(&cell, 16);
                let fast = self.fresh_reg();
                self.ec(&format!("{fast} = load i64, ptr {body}, align 8"));
                self.br(&b_done);
                self.start_block(&b_slow);
                let slow = self.emit_get_global_num_by_name(name, t);
                let slow_end = self.cur_blk.clone();
                self.br(&b_done);
                self.start_block(&b_done);
                self.join_i64((&fast, &b_fast), (&slow, &slow_end))
            }
        };
        self.num_from_bits(&bits, t)
    }

    fn emit_get_global_num_by_name(&mut self, name: &str, t: Ty) -> String {
        let cell = self.ic_cell();
        let ptr = self.str_const(name.as_bytes());
        self.call_cb(CB_GET_GLOBAL_NUM, &[cell, ptr, format!("i32 {}", name.len()), format!("i32 {}", kind_of(t))])
    }

    /// `e` が `str` の最上位の変数なら、セルの中身を `str` のスロットとして読む（[`Self::gen_ref_slot_read`] と同じ約束: スロットのポインタか
    /// 空と、空のときの値のハンドル）。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_global_str_slot(&mut self, e: &Expr) -> Option<(String, String)> {
        let name = ident_name(e)?;
        if self.typed_mode || self.blk_mode || self.fast_flattened.contains(name) || self.static_type(e) != Some(&InferredType::Str) {
            return None;
        }
        let i = self.module_global(name)?;
        let cell = self.global_cell(i);
        let tag_at = self.gep_bytes(&cell, 8);
        let ok = self.word_is(&tag_at, &format!("eq {}", tag::STR));
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &bfast, &bslow);
        Some(self.emit_slot_paths((&bfast, &bslow, &bdone), |s| s.gep_bytes(&cell, 16), |s| s.emit_get_global_by_name(name)))
    }

    /// `name = value`（`name` は `mut` の最上位の変数）。
    pub(super) fn gen_global_assign(&mut self, name: &str, value: &Expr) {
        let i = self.module_global(name).expect("`stmt_eligible` admits only the module's own `mut` variables");
        // 文字列の連結とリテラル: セルの中身へ直接書く
        let concat = matches!(value, Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right));
        if concat {
            let cp = self.concat_parts_ir_with(value, false);
            self.emit_global_concat(name, i, &cp, false);
            return;
        }
        if let Expr::Str(text) = value {
            let (b_slow, b_done) = self.begin_global_str_write(i);
            self.emit_str_lit_into(&b_slow.slot, text.as_bytes());
            self.br(&b_done);
            self.start_block(&b_slow.label);
            let (v, vt) = self.gen_expr(value);
            self.emit_store_global(name, &b_slow.cell, &v, vt, None);
            self.br(&b_done);
            self.start_block(&b_done);
            return;
        }
        let save = self.save_for_global_copy(value);
        let (v, vt) = self.gen_expr(value);
        let cell = self.global_cell(i);
        let save = save.filter(|_| !self.plain_seqs.contains(&v));
        self.emit_store_global(name, &cell, &v, vt, save.as_deref());
    }

    /// `name op= value`（`name` は `mut` の最上位の変数）。VM と同じ順: 変数の値 → 右辺 → 演算 → 代入。文字列の書き足しで右辺が利用者の
    /// コードを動かさなければ、その場で伸ばす（VM の `StrAppendGlobal`）。
    pub(super) fn gen_global_augassign(&mut self, name: &str, op: &BinOp, value: &Expr) {
        let i = self.module_global(name).expect("`stmt_eligible` admits only the module's own `mut` variables");
        let text = *op == BinOp::Add && !self.typed_mode && !self.blk_mode && self.value_ty(value) == Some(InferredType::Str);
        if text {
            let mut leaves: Vec<&Expr> = Vec::new();
            self.concat_leaves(value, &mut leaves);
            if leaves.iter().all(|l| self.concat_leaf_inert(l)) {
                let cp = self.concat_parts_ir_with(value, false);
                self.emit_global_concat(name, i, &cp, true);
                return;
            }
        }
        let num = self.globals.muts.get(name).copied().flatten();
        // 数でない結果は写しうる。保存点は変数の値を積む前に取る
        let save = (num.is_none() && !text).then(|| self.call_cb(CB_ARENA_SAVE, &[]));
        let (lv, lt) = match num {
            Some(t) => self.emit_get_global_num(name, t),
            None => (self.emit_get_global(name), Ty::Handle),
        };
        let (res, rt) = if text {
            (self.gen_concat(Some(&lv), value), Ty::Handle)
        } else {
            let (rv, rt) = self.gen_expr(value);
            self.specialize_binop(op, &lv, lt, &rv, rt)
        };
        let cell = self.global_cell(i);
        self.emit_store_global(name, &cell, &res, rt, save.as_deref());
    }

    /// `freeze name`（`name` は `mut` の最上位の変数）。
    pub(super) fn gen_global_freeze(&mut self, name: &str) {
        let ptr = self.str_const(name.as_bytes());
        self.call_cb(CB_FREEZE_GLOBAL, &[ptr, format!("i32 {}", name.len())]);
    }

    /// 代入する式 `value` の値を写しうるなら、評価する前のアリーナの高さを取る（`store_global` が、評価の途中のハンドルを持ち手に
    /// 数えないため）。数・文字列など写さない値なら `None`。
    fn save_for_global_copy(&mut self, value: &Expr) -> Option<String> {
        if self.sound_plain(value) || self.num_expr_ty(value).is_some() {
            return None;
        }
        Some(self.call_cb(CB_ARENA_SAVE, &[]))
    }

    /// 評価済みの値を最上位の変数 `name`（セル `cell`）へ代入する。`save` は [`Self::save_for_global_copy`]。
    fn emit_store_global(&mut self, name: &str, cell: &str, v: &str, vt: Ty, save: Option<&str>) {
        if vt == Ty::Handle {
            self.emit_store_global_handle(name, cell, v, save);
            return;
        }
        // 数・真偽値: 書き換えられる束縛で、古い値が参照を持たなければ直接書く
        let (new_tag, body) = self.emit_tagged_scalar_body(v, vt);
        let tag_at = self.gep_bytes(cell, 8);
        let is_mut = self.word_is(cell, &format!("eq {MUT}"));
        let light = self.word_is(&tag_at, &format!("ule {}", tag::BOOL));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {is_mut}, {light}"));
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_fast, &b_slow);
        self.start_block(&b_fast);
        let body_at = self.gep_bytes(cell, 16);
        self.ec(&format!("store i64 {body}, ptr {body_at}, align 8"));
        self.ec(&format!("store i64 {new_tag}, ptr {tag_at}, align 8"));
        self.br(&b_done);
        self.start_block(&b_slow);
        let h = self.to_handle(v, vt);
        self.emit_store_global_handle(name, cell, &h, None);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    fn emit_store_global_handle(&mut self, name: &str, cell: &str, h: &str, save: Option<&str>) {
        let ptr = self.str_const(name.as_bytes());
        // 作りたての値は、保存点より下に詰め直されていても、このハンドルだけが持つ
        let fresh = i32::from(self.fresh_regs.contains(h));
        self.call_cb(CB_STORE_GLOBAL, &[
            format!("ptr {cell}"), ptr, format!("i32 {}", name.len()), format!("i64 {h}"), format!("i64 {}", save.unwrap_or("-1")), format!("i32 {fresh}"),
        ]);
    }

    /// 連結の部分 `cp`（`append` なら先頭に変数の今の値を足す）の結果を、最上位の変数 `name`（`i` 番目）へ代入する。
    fn emit_global_concat(&mut self, name: &str, i: usize, cp: &ConcatParts, append: bool) {
        let (slow, b_done) = self.begin_global_str_write(i);
        let mut parts = cp.parts.clone();
        if append {
            // 先頭の部分はセルの中身そのもの（部分の種類 4・タグを確かめたので空でない）
            let at = self.fresh_reg();
            self.ec(&format!("{at} = ptrtoint ptr {} to i64", slow.slot));
            parts.insert(0, ["i64 4".to_string(), format!("i64 {at}"), "i64 0".to_string()]);
        }
        let fast = ConcatParts { parts, lens: Vec::new(), slot_parts: true, has_handles: cp.has_handles, temps: Vec::new() };
        let arr = self.spill_text_parts(&fast);
        self.call_concat_into(&slow.slot, &arr, fast.parts.len(), cp.has_handles);
        self.br(&b_done);

        self.start_block(&slow.label);
        let first = append.then(|| self.emit_get_global(name));
        let res = self.emit_concat_call(first.as_deref(), cp);
        self.emit_store_global(name, &slow.cell, &res, Ty::Handle, None);
        self.br(&b_done);

        self.start_block(&b_done);
        self.release_concat_temps(cp);
    }

    /// セルの中身へ `str` を直接書ける（書き換えられる束縛で、今の値が `str`）ときのブロックに入る。戻り値は、書けないときの
    /// ブロックと、終わりのブロック。
    fn begin_global_str_write(&mut self, i: usize) -> (StrWrite, String) {
        let cell = self.global_cell(i);
        let tag_at = self.gep_bytes(&cell, 8);
        let is_mut = self.word_is(&cell, &format!("eq {MUT}"));
        let is_str = self.word_is(&tag_at, &format!("eq {}", tag::STR));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {is_mut}, {is_str}"));
        let (b_fast, label, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_fast, &label);
        self.start_block(&b_fast);
        let slot = self.gep_bytes(&cell, 16);
        (StrWrite { cell, slot, label }, b_done)
    }
}

/// [`GenCtx::begin_global_str_write`] の答え。
struct StrWrite {
    /// セル
    cell: String,
    /// セルの中身（`str` のスロット）
    slot: String,
    /// 直接書けないときのブロック
    label: String,
}
