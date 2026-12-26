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
//
// 入れ子の関数が捕まえる `mut` の変数と `static mut` の置き場（`cells.rs`・5-5）も、同じ読み書きを使う（[`Place::Cell`]）。状態の語は無く、
// いつも束縛済みで書き換えられる。⚠ 中の値はタグ付きの 16 バイトではなく VM の `Value`（種類の 1 バイトの番号が違う・`arc_format::CELL_*`）。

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
    /// クラスの名前で直接呼べる `static fn` / `class_method fn`（`class_fns.rs`・open_bugs.md #159）
    pub(super) class_fns: HashMap<String, class_fns::ClassFn>,
}

impl ModuleGlobals {
    pub(super) fn new(stmts: &[Stmt], annotations: &AstAnnotations) -> ModuleGlobals {
        use crate::decl_names::DeclOrigin as D;
        let mut g = ModuleGlobals { class_fns: class_fns::plain_class_fns(stmts), ..Default::default() };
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

/// 名前で読み書きする変数の置き場。
#[derive(Clone)]
pub(super) enum Place {
    /// 最上位の変数の並びの番号
    Global(usize),
    /// 捕まえた変数・`static mut` のセルの、中の値のポインタを入れた領域
    Cell(String),
}

/// 読み書きする値の場所（[`GenCtx::open_place`]）。
struct PlaceAt {
    /// 最上位の変数ならセルの先頭（状態の語）、捕まえた変数なら値の先頭（タグ）
    ptr: String,
    /// 捕まえた変数か（状態の語が無い）
    cell: bool,
}

/// `mut x: int = ..` / `mut x = <数の式>` の型区分。数と決まらなければ `None`。
pub(super) fn declared_num(s: &Stmt, annotations: &AstAnnotations) -> Option<Ty> {
    let (ann, value) = match s {
        Stmt::Mut(_, ann, value, _) | Stmt::Static(_, ann, value, ..) => (ann.as_deref(), value),
        _ => return None,
    };
    match ann.map(str::trim) {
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
        self.cells.clear();
        self.cell_names.clear();
    }

    /// `name` が置き場のある変数（最上位の変数か、捕まえた変数・`static mut`）なら、その置き場。
    pub(super) fn place_of(&self, name: &str) -> Option<Place> {
        if let Some((al, _)) = self.cells.get(name) {
            return Some(Place::Cell(al.clone()));
        }
        self.module_global(name).map(Place::Global)
    }

    /// 置き場 `p` を開く（最上位の変数の並びの先頭は関数で 1 回だけ受け取る）。
    fn open_place(&mut self, p: &Place) -> PlaceAt {
        match p {
            Place::Global(i) => PlaceAt { ptr: self.global_cell(*i), cell: false },
            Place::Cell(al) => {
                let r = self.fresh_reg();
                self.ec(&format!("{r} = load ptr, ptr {al}, align 8"));
                PlaceAt { ptr: r, cell: true }
            }
        }
    }

    /// 値のタグのポインタ。
    fn tag_ptr(&mut self, at: &PlaceAt) -> String {
        if at.cell { at.ptr.clone() } else { self.gep_bytes(&at.ptr, 8) }
    }

    /// 値の中身のポインタ。
    fn body_ptr(&mut self, at: &PlaceAt) -> String {
        self.gep_bytes(&at.ptr, if at.cell { 8 } else { 16 })
    }

    /// 今の値の種類が `t`（`tagged_tag` の番号）かの `i1`。
    fn tag_is(&mut self, at: &PlaceAt, tag_at: &str, t: u64) -> String {
        if !at.cell {
            return self.word_is(tag_at, &format!("eq {t}"));
        }
        let v = self.fresh_reg();
        self.ec(&format!("{v} = load i8, ptr {tag_at}, align 8"));
        let r = self.fresh_reg();
        self.ec(&format!("{r} = icmp eq i8 {v}, {}", cell_tag(t)));
        r
    }

    /// 書き換えられる束縛で、今の値の種類が `t` か（最上位の変数は、`or_plain` なら参照を持たないどの種類でも）の `i1`。
    fn writable_as(&mut self, at: &PlaceAt, tag_at: &str, t: u64, or_plain: bool) -> String {
        if at.cell {
            return self.tag_is(at, tag_at, t);
        }
        let is_mut = self.word_is(&at.ptr, &format!("eq {MUT}"));
        let fits = self.word_is(tag_at, &if or_plain { format!("ule {}", tag::BOOL) } else { format!("eq {t}") });
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {is_mut}, {fits}"));
        ok
    }

    /// 今の値と種類が同じ数・真偽値（種類 `t`・中身 `body`）を書く（最上位の変数は、種類が違ってもよい）。
    fn write_scalar(&mut self, at: &PlaceAt, tag_at: &str, t: u64, body: &str) {
        if at.cell && t == tag::BOOL {
            // `Value::Bool` の中身はバイト 1
            let (b, p) = (self.fresh_reg(), self.gep_bytes(&at.ptr, 1));
            self.ec(&format!("{b} = trunc i64 {body} to i8"));
            self.ec(&format!("store i8 {b}, ptr {p}, align 1"));
            return;
        }
        let body_at = self.body_ptr(at);
        self.ec(&format!("store i64 {body}, ptr {body_at}, align 8"));
        if !at.cell {
            self.ec(&format!("store i64 {t}, ptr {tag_at}, align 8"));
        }
    }

    /// 捕まえた変数の値のハンドル。
    fn cell_handle(&mut self, at: &PlaceAt) -> String {
        self.call_cb(CB_CELL_HANDLE, &[format!("ptr {}", at.ptr)])
    }

    /// 置き場のある変数の、宣言で決まる数の型区分。
    fn place_num(&self, name: &str) -> Option<Ty> {
        match self.cells.get(name) {
            Some((_, t)) => *t,
            None => self.globals.muts.get(name).copied().flatten(),
        }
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

    /// 最上位の名前 `name` の値のハンドル（読むたびに新しいスロット）。
    pub(super) fn emit_get_global(&mut self, name: &str) -> String {
        let h = self.emit_get_global_value(name);
        self.note_field_value(&h);
        h
    }

    fn emit_get_global_value(&mut self, name: &str) -> String {
        let i = match self.place_of(name) {
            Some(Place::Global(i)) => i,
            Some(p @ Place::Cell(_)) => {
                let at = self.open_place(&p);
                return self.cell_handle(&at);
            }
            None => return self.emit_get_global_by_name(name),
        };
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
        let bits = match self.place_of(name) {
            None => self.emit_get_global_num_by_name(name, t),
            Some(p) => {
                let at = self.open_place(&p);
                let tag_at = self.tag_ptr(&at);
                let want = if t == Ty::Float { tag::FLOAT } else { tag::INT };
                let ok = self.tag_is(&at, &tag_at, want);
                let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
                self.br_cond(&ok, &b_fast, &b_slow);
                self.start_block(&b_fast);
                let body = self.body_ptr(&at);
                let fast = self.fresh_reg();
                self.ec(&format!("{fast} = load i64, ptr {body}, align 8"));
                self.br(&b_done);
                self.start_block(&b_slow);
                let slow = if at.cell {
                    let h = self.cell_handle(&at);
                    self.call_cb(CB_EXPECT_NUM, &[format!("i64 {h}"), format!("i32 {}", kind_of(t))])
                } else {
                    self.emit_get_global_num_by_name(name, t)
                };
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
        let p = self.place_of(name)?;
        let at = self.open_place(&p);
        let tag_at = self.tag_ptr(&at);
        let ok = self.tag_is(&at, &tag_at, tag::STR);
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &bfast, &bslow);
        Some(self.emit_slot_paths((&bfast, &bslow, &bdone), |s| s.body_ptr(&at), |s| match at.cell {
            true => s.cell_handle(&at),
            false => s.emit_get_global_by_name(name),
        }))
    }

    /// `name = value`（`name` は `mut` の最上位の変数か、捕まえた変数・`static mut`）。
    pub(super) fn gen_global_assign(&mut self, name: &str, value: &Expr) {
        let place = self.place_of(name).expect("`stmt_eligible` admits only the module's own `mut` variables");
        // 文字列の連結とリテラル: セルの中身へ直接書く
        let concat = matches!(value, Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right));
        if concat {
            let cp = self.concat_parts_ir_with(value, false);
            self.emit_global_concat(name, &place, &cp, false);
            return;
        }
        if let Expr::Str(text) = value {
            let (b_slow, b_done) = self.begin_global_str_write(&place);
            self.emit_str_lit_into(&b_slow.slot, text.as_bytes());
            self.br(&b_done);
            self.start_block(&b_slow.label);
            let (v, vt) = self.gen_expr(value);
            self.emit_store_global(name, &b_slow.at, &v, vt, None);
            self.br(&b_done);
            self.start_block(&b_done);
            return;
        }
        let save = self.save_for_global_copy(value);
        let (v, vt) = self.gen_global_assigned_value(name, value);
        let at = self.open_place(&place);
        let save = save.filter(|_| !self.plain_seqs.contains(&v));
        self.emit_store_global(name, &at, &v, vt, save.as_deref());
    }

    /// `name op= value`（`name` は [`Self::gen_global_assign`] と同じ）。VM と同じ順: 変数の値 → 右辺 → 演算 → 代入。文字列の書き足しで右辺が利用者の
    /// コードを動かさなければ、その場で伸ばす（VM の `StrAppendGlobal`）。
    pub(super) fn gen_global_augassign(&mut self, name: &str, op: &BinOp, value: &Expr) {
        let place = self.place_of(name).expect("`stmt_eligible` admits only the module's own `mut` variables");
        let text = *op == BinOp::Add && !self.typed_mode && !self.blk_mode && self.value_ty(value) == Some(InferredType::Str);
        if text {
            let mut leaves: Vec<&Expr> = Vec::new();
            self.concat_leaves(value, &mut leaves);
            if leaves.iter().all(|l| self.concat_leaf_inert(l)) {
                let cp = self.concat_parts_ir_with(value, false);
                self.emit_global_concat(name, &place, &cp, true);
                return;
            }
        }
        let num = self.place_num(name);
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
        let at = self.open_place(&place);
        self.emit_store_global(name, &at, &res, rt, save.as_deref());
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

    /// 評価済みの値を変数 `name`（置き場 `at`）へ代入する。`save` は [`Self::save_for_global_copy`]。
    fn emit_store_global(&mut self, name: &str, at: &PlaceAt, v: &str, vt: Ty, save: Option<&str>) {
        if vt == Ty::Handle {
            self.emit_store_global_handle(name, at, v, save);
            return;
        }
        // 数・真偽値: 書き換えられる束縛で、古い値が参照を持たなければ直接書く
        let (new_tag, body) = self.emit_tagged_scalar_body(v, vt);
        let tag_at = self.tag_ptr(at);
        let ok = match (at.cell, new_tag) {
            // `None` は少ないので、いつもコールバックで書く
            (true, tag::NONE) => "false".to_string(),
            _ => self.writable_as(at, &tag_at, new_tag, true),
        };
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_fast, &b_slow);
        self.start_block(&b_fast);
        self.write_scalar(at, &tag_at, new_tag, &body);
        self.br(&b_done);
        self.start_block(&b_slow);
        let h = self.to_handle(v, vt);
        self.emit_store_global_handle(name, at, &h, None);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    fn emit_store_global_handle(&mut self, name: &str, at: &PlaceAt, h: &str, save: Option<&str>) {
        // 作りたての値は、保存点より下に詰め直されていても、このハンドルだけが持つ
        let fresh = i32::from(self.fresh_regs.contains(h));
        if at.cell {
            self.call_cb(CB_STORE_CELL, &[
                format!("ptr {}", at.ptr), format!("i64 {h}"), format!("i64 {}", save.unwrap_or("-1")), format!("i32 {fresh}"),
            ]);
            return;
        }
        let ptr = self.str_const(name.as_bytes());
        self.call_cb(CB_STORE_GLOBAL, &[
            format!("ptr {}", at.ptr), ptr, format!("i32 {}", name.len()), format!("i64 {h}"), format!("i64 {}", save.unwrap_or("-1")), format!("i32 {fresh}"),
        ]);
    }

    /// 連結の部分 `cp`（`append` なら先頭に変数の今の値を足す）の結果を、変数 `name`（置き場 `place`）へ代入する。
    fn emit_global_concat(&mut self, name: &str, place: &Place, cp: &ConcatParts, append: bool) {
        let (slow, b_done) = self.begin_global_str_write(place);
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
        self.emit_store_global(name, &slow.at, &res, Ty::Handle, None);
        self.br(&b_done);

        self.start_block(&b_done);
        self.release_concat_temps(cp);
    }

    /// セルの中身へ `str` を直接書ける（書き換えられる束縛で、今の値が `str`）ときのブロックに入る。戻り値は、書けないときの
    /// ブロックと、終わりのブロック。
    fn begin_global_str_write(&mut self, place: &Place) -> (StrWrite, String) {
        let at = self.open_place(place);
        let tag_at = self.tag_ptr(&at);
        let ok = self.writable_as(&at, &tag_at, tag::STR, false);
        let (b_fast, label, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_fast, &label);
        self.start_block(&b_fast);
        let slot = self.body_ptr(&at);
        (StrWrite { at, slot, label }, b_done)
    }
}

/// 種類 `t`（`tagged_tag` の番号）の値の、`Value` の種類の番号。
fn cell_tag(t: u64) -> u8 {
    use crate::arc_format as a;
    match t {
        tag::INT => a::CELL_INT,
        tag::FLOAT => a::CELL_FLOAT,
        tag::BOOL => a::CELL_BOOL,
        tag::STR => a::CELL_STR,
        other => unreachable!("generated code does not access a captured value of kind {other} directly"),
    }
}

/// [`GenCtx::begin_global_str_write`] の答え。
struct StrWrite {
    /// 変数の置き場
    at: PlaceAt,
    /// 値の中身（`str` のスロット）
    slot: String,
    /// 直接書けないときのブロック
    label: String,
}
