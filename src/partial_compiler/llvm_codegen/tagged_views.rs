// llvm_codegen/tagged_views.rs — タグ付きのスロットの値を束縛した `let` のローカル（`let s = h.shape`・`shape` は `Any` / Union などの
// タグ付きのスロット）を、タグと中身の 16 バイトで持つ（object_memory_plan.md 3-27 の ⅲ）。
//
// `field_views.rs` の束縛（インスタンスか `str` か `None` に決まるスロット）を、どの値でも入るタグ付きのスロットへ広げたもの:
// - 宣言: `r` のブロックのスロットが読めれば（ブロックがある・初期化済み・書くために借りている者がいない）、タグと中身をそのまま領域
//   `%_tvN`（`[2 x i64]`）へ写す（参照は足さない・借りる）。変数は 0。読めなければ今までの読み（`CB_GET_ATTR_IC`）と束縛（`bind_decl`）でハンドルを
//   変数に入れ、領域のタグは [`NO_TAG`]
// - `s is T`（`not` も）: タグと中身で判定する（[`GenCtx::emit_tag_is`]・インスタンスは型記述子の IC）
// - `s.f`（`s` の型が絞り込みでクラス `C` に決まり、`f` はポインタから読める数のフィールド）: タグがインスタンスで、クラスの 8 バイトが箇所のセルと同じなら
//   中身のブロックから読む。ほかは安全網のハンドルを `CB_INST_BLOCK` で照らしてセルを埋める（[`BlockSrc::Owned`]）
// - ほかの形で値として読む所（安全網・走査が認めた形の外れたときの経路だけ）: 変数のハンドルか、`r.f` を今までどおり読んだハンドル
//
// ⚠ 借りてよい理由: `r` は `let` の名前（ローカルか仮引数）なので、`r` のスロットには誰も書けない（静的なエラー・`let` の値はほかの持ち主から
//   変わらない）。`r` の宣言は `s` より前で、`s` を使う所は全部 `r` のスコープの中なので、中身は `s` を使う間ずっと生きている。同じ理由で、
//   安全網が `r.f` を読み直しても同じ値になる。
// ⚠ VM の `let s = r.f` は写して凍らせる（`LetBind::CopyFreezeExpr`）。`s` を読む形は `is` の判定と数のフィールドの読みだけ（走査が確かめる）で、
//   同一性も書き込みも見ないので、写さなくても見分けられない（`field_views.rs` と同じ）。
//
// 当てはまる変数は `field_views.rs` の [`GenCtx::field_view_candidates`] が決める（スロットの宣言の型が `C` / `Option[C]` / `str` でないタグ付きのスロット）。

use crate::ast::Expr;

use super::type_tests::NO_TAG;
use super::*;

/// タグと中身の 16 バイトで持つ束縛（宣言の後・[`GenCtx::tagged_views`] の値）。
///
/// - `slot`: タグと中身の領域（`alloca [2 x i64]`・読めなかったらタグは [`NO_TAG`]）
/// - `var`: 変数の領域（`alloca i64`・高速パスなら 0、読めなかったらそのハンドル）
/// - `read`: 束縛の右辺 `r.f`（安全網が読み直す）
#[derive(Clone, Debug)]
pub(super) struct TaggedView {
    slot: String,
    var: String,
    read: Expr,
}

impl<'a> GenCtx<'a> {
    /// 候補 `name` の宣言 `let name = r.f`（`f` は `root_class` のタグ付きのスロット・`idx` 番目・ブロックの先頭から `off` バイト）を出す。
    /// 呼ぶ側が表を出せることを確かめてある。
    pub(super) fn gen_tagged_view_decl(&mut self, name: &str, expr: &Expr, root_class: &str, idx: usize, off: usize) -> bool {
        use crate::interpreter::value::block;
        let Expr::Attr { object, attr, .. } = expr else { return false };
        let (rv, rt) = self.gen_expr(object);
        let rh = self.to_handle(&rv, rt);
        let attr_ic = self.ic_cell();
        let pp = self.emit_block_ptr(root_class, &rh).expect("the class has a table");
        let var = self.alloca_var(name, Ty::Handle);
        let slot = format!("%_tv{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca [2 x i64], align 8"));
        let body_p = self.fresh_reg();
        let (b_chk, b_read, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {pp}, null"));
        self.br_cond(&pnull, &b_slow, &b_chk);

        // スロットが初期化済みで、書くために借りている者がいない
        self.start_block(&b_chk);
        let flp = self.block_flags_ptr(&pp);
        let fl = self.fresh_reg();
        self.ec(&format!("{fl} = load i64, ptr {flp}, align 8"));
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = and i64 {fl}, {}", block::init_bit(idx)));
        let inited = self.fresh_reg();
        self.ec(&format!("{inited} = icmp ne i64 {bit}, 0"));
        let free = self.emit_borrow_ok(&pp, false);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {inited}, {free}"));
        self.br_cond(&ok, &b_read, &b_slow);

        // タグと中身を写す（借りる）
        self.start_block(&b_read);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {pp}, i64 {off}"));
        let tag = self.fresh_reg();
        self.ec(&format!("{tag} = load i64, ptr {fp}, align 8"));
        let bp = self.fresh_reg();
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {fp}, i64 8"));
        let body = self.fresh_reg();
        self.ec(&format!("{body} = load i64, ptr {bp}, align 8"));
        self.ec(&format!("store i64 {tag}, ptr {slot}, align 8"));
        self.ec(&format!("{body_p} = getelementptr inbounds i8, ptr {slot}, i64 8"));
        self.ec(&format!("store i64 {body}, ptr {body_p}, align 8"));
        self.store_val(Ty::Handle, "0", &var);
        self.br(&b_done);

        // 外れたときの経路: 今までの読みと束縛。タグは読めていない印
        self.start_block(&b_slow);
        let nm = self.str_const(attr.as_bytes());
        let h = self.call_cb(CB_GET_ATTR_IC, &[format!("i64 {rh}"), nm, format!("i32 {}", attr.len()), attr_ic]);
        let b = self.bind_decl(&h, Ty::Handle, false, expr);
        self.store_val(Ty::Handle, &b, &var);
        self.ec(&format!("store i64 {NO_TAG}, ptr {slot}, align 8"));
        self.br(&b_done);

        self.start_block(&b_done);
        self.tagged_views.insert(name.to_string(), TaggedView { slot, var, read: expr.clone() });
        true
    }

    /// `e` がタグ付きの束縛（[`TaggedView`]）の名前なら、その束縛。
    fn tagged_view_of(&self, e: &Expr) -> Option<TaggedView> {
        self.tagged_views.get(ident_name(e)?).cloned()
    }

    /// 束縛 `v` の (タグ, 中身のポインタ) を読むコードを出す。
    fn load_tagged_view(&mut self, v: &TaggedView) -> (String, String) {
        let tag = self.fresh_reg();
        self.ec(&format!("{tag} = load i64, ptr {}, align 8", v.slot));
        let bp = self.fresh_reg();
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {}, i64 8", v.slot));
        let body = self.fresh_reg();
        self.ec(&format!("{body} = load ptr, ptr {bp}, align 8"));
        (tag, body)
    }

    /// タグ付きの束縛 `e` を値として読む所（安全網）: 宣言で読めなかったなら変数のハンドル、読めたなら `r.f` を今までどおり読み直したハンドル
    /// （このファイルの先頭の ⚠ のとおり同じ値）。
    pub(super) fn tagged_view_handle(&mut self, e: &Expr) -> Option<String> {
        let v = self.tagged_view_of(e)?;
        let tag = self.fresh_reg();
        self.ec(&format!("{tag} = load i64, ptr {}, align 8", v.slot));
        let unread = self.fresh_reg();
        self.ec(&format!("{unread} = icmp eq i64 {tag}, {NO_TAG}"));
        let (b_var, b_re, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&unread, &b_var, &b_re);
        self.start_block(&b_var);
        let hv = self.fresh_reg();
        self.ec(&format!("{hv} = load i64, ptr {}", v.var));
        self.br(&b_done);
        self.start_block(&b_re);
        let (rv, rt) = self.gen_expr(&v.read);
        let hr = self.to_handle(&rv, rt);
        let re_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {hv}, %{b_var} ], [ {hr}, %{re_end} ]"));
        Some(r)
    }

    /// `s is t`（`s` はタグ付きの束縛）: タグと中身で判定する（[`Self::emit_tag_is`]）。束縛でなければ何も出さずに `None`。
    pub(super) fn gen_tagged_view_is_type(&mut self, x: &Expr, t: &str) -> Option<String> {
        let v = self.tagged_view_of(x)?;
        let (tag, body) = self.load_tagged_view(&v);
        Some(self.emit_tag_is(&tag, &body, t, &mut |s: &mut Self| {
            let region = s.begin_fallback_region();
            let h = s.tagged_view_handle(x).expect("a tagged view");
            let r = s.emit_is_type(&h, t);
            s.end_fallback_region(region);
            r
        }))
    }

    /// `s.attr`（`s` はタグ付きの束縛・`known_ty` は数）を中身のブロックから読む: `s` の型が絞り込みでこのモジュールのクラス `C` に決まり、`attr` が
    /// ポインタから読める数のフィールドのとき。当てはまらなければ何も出さずに `None`（呼ぶ側が安全網のハンドルから読む）。
    pub(super) fn emit_tagged_view_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        use crate::interpreter::value::tagged_tag as tg;
        let ty = known_ty.filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        let v = self.tagged_view_of(object)?;
        let class = self.receiver_class(object)?.class;
        self.direct_read_plan(&class, attr, ty)?;
        let table = self.direct_class_desc(&class)?;
        let (tag, body) = self.load_tagged_view(&v);
        let cell = self.ic_cell();
        let (b_cw, b_ok, b_mat, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let is_inst = self.fresh_reg();
        self.ec(&format!("{is_inst} = icmp eq i64 {tag}, {}", tg::INST));
        self.br_cond(&is_inst, &b_cw, &b_mat);

        // インスタンス: クラスの 8 バイトが箇所のセル（`CB_INST_BLOCK` が表と照合して埋める）と同じなら中身のブロック
        self.start_block(&b_cw);
        let cls = self.load_block_class(&body);
        let want = self.fresh_reg();
        self.ec(&format!("{want} = load atomic i64, {cell} monotonic, align 8"));
        let same = self.fresh_reg();
        self.ec(&format!("{same} = icmp eq i64 {cls}, {want}"));
        self.br_cond(&same, &b_ok, &b_mat);
        self.start_block(&b_ok);
        self.br(&b_join);

        // ほか: 安全網のハンドルを `CB_INST_BLOCK` で照らす（クラスが合えばセルを埋めてブロックを返す。合わなければ空で、今までの読み）
        self.start_block(&b_mat);
        let h = self.tagged_view_handle(object).expect("a tagged view");
        let q = self.call_cb(CB_INST_BLOCK, &[format!("i64 {h}"), table, cell]);
        let mat_end = self.cur_blk.clone();
        self.br(&b_join);

        self.start_block(&b_join);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = phi ptr [ {body}, %{b_ok} ], [ {q}, %{mat_end} ]"));
        let hh = self.fresh_reg();
        self.ec(&format!("{hh} = phi i64 [ 0, %{b_ok} ], [ {h}, %{mat_end} ]"));
        self.emit_direct_read(&class, BlockSrc::Owned { p: &p, h: &hh }, attr, ty)
    }

    /// タグ付きの束縛で `s.f` と読めるか（走査・[`GenCtx::field_view_candidates`]）: どれかのクラスで `f` がポインタから読める数のフィールド。
    /// 読む所で `s` の型がそのクラスに決まらなければ、安全網のハンドルから今までどおり読む。
    pub(super) fn num_field_somewhere(&self, f: &str) -> bool {
        self.class_fields.keys().any(|c| self.num_field_readable(c, f))
    }
}
