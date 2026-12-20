// llvm_codegen/tagged_stores.rs — タグ付きのスロットへ、作りたてのインスタンスと連結の `str` をポインタのまま移す（object_memory_plan.md 3-21 の ⅸ）。
//
// タグ付きのスロット（`Any`・Union などのフィールド・`SlotKind::Val`・D-13）はタグの 8 バイトと中身の 8 バイトの 16 バイトで、インスタンスと `str` は中身にポインタを持つ
// （`tagged_slot.rs`）。数・真偽値・`None` は 3-21 の ⅷ（`GenCtx::emit_tagged_write`）が書く。ここはポインタを持つ値の 2 つの形:
// - `obj.f = C(..)`（位置引数だけの生成か、`C` を持っているポインタで返す関数・メソッドの呼び出し・[`GenCtx::owned_call_of`]）: 子をアリーナに
//   積まずに作り（3-10 の ⅰ）、タグ `INST` とブロックのポインタを書く
// - `obj.f = <連結>`: 連結の結果を一時の `str` の領域に作り（`CB_STR_CONCAT_INTO(_H)`・アリーナに積まない）、タグ `STR` とボックスのポインタを書く。
//   リテラル `obj.f = "lit"` はボックスを作って領域へ置く（`@_ar_str_lit_into`・3-21 の ⅹ・3-22 の ⅴ）
// どちらも、スロットの宣言の型が値の型そのものを受けるとき（`Any` か、その型を含む Union・[`GenCtx::tagged_slot_accepting`]）で、`f` は `mut`、
// `C` は `__copy__` を持たない（作りたての値は VM の格納も写さない）。
//
// レシーバ: ポインタで持つ `mut` のローカル（3-10 の ⅱ）・ポインタで受け取る `mut` 仮引数（3-10 の ⅶ）・ほかの名前（`self` を含む・ハンドルから
// `CB_INST_BLOCK` でブロックを取る。注釈で決めたレシーバはクラスが違えば空 → 外れたときの経路）。ポインタで呼ぶ変種の本体（`blk_mode`）と typed の変種は外す。
//
// 評価の順は VM と同じ: 値（連結は結果まで）→ レシーバ → 書き込み。高速パスの条件は 3-10 の ⅸ の子のスロットと同じ（[`GenCtx::emit_child_move_paths`]:
// 親のブロックと値のポインタが空でない・不変のフラグがクリアされてスロットの初期化のフラグが立つ・書き・読みの借用と共有中のフラグが無い。共有中の親は、入れる値に
// 共有中のフラグを立てる従来の経路）。高速パスは前のタグと中身を読み、新しいタグと中身を書き、前の値がポインタかボックスなら
// `@_ar_tagged_drop` で捨てる（`str` とインスタンスは機械語・ほかは表の `CB_DROP_TAGGED`・3-22 の ⅳ）。外れたときの経路は値をアリーナへ移したハンドルを今までの格納（`CB_ASSIGN_ATTR_FRESH` / `_IC`）で入れる。

use crate::ast::{BinOp, Expr};
use crate::interpreter::value::tagged_tag as tag;
use crate::type_check::InferredType as T;

use super::owned::ObjTy;
use super::owned_locals::AddrLocal;
use super::owned_stores::MoveInto;
use super::*;

/// レシーバのブロックの取り方。
enum Parent {
    /// ポインタで持つ `mut` のローカル
    Local(AddrLocal),
    /// ポインタで受け取る `mut` 仮引数
    Param,
    /// ほかの名前（ハンドルからブロックを取る）
    Handle,
}

/// レシーバのブロックを読んだ結果: (高速パスのブロック〔空なら外れる〕, 外れたときの経路で親のハンドルを作るブロック, そのハンドル)。`Parent::Handle` はブロックの 2 つ目が空で、
/// ハンドルをそのまま使う。
struct ParentBlock {
    p: String,
    real: Option<String>,
    h: String,
}

impl<'a> GenCtx<'a> {
    /// `object.attr = value` をタグ付きのスロットへポインタのまま移す格納として出す（このファイルの先頭）。当てはまらなければ何も出さずに `false`
    /// （呼ぶ側が従来の経路を使う）。
    ///
    /// 例: `n.next = Node(v)`（`mut next: Union[Node, None]`）・`self.label = "#" + str(i)`（`mut label: Union[str, None]`）
    pub(super) fn gen_tagged_obj_store(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() {
            return false;
        }
        let Some((pclass, parent)) = self.tagged_parent(object) else { return false };
        if let Some((cc, key)) = self.owned_call_of(value) {
            // 値のクラスは表を持つ（スロットを持つクラスか raw レイアウトのクラス・どちらもポインタで作れる）
            if !self.has_direct_table(&cc) || self.copy_hook_classes.contains(&cc) {
                return false;
            }
            let Some(loc) = self.tagged_slot_accepting(&pclass, attr, &T::NamedInstance(cc)) else { return false };
            self.gen_tagged_child_move(object, &pclass, parent, attr, value, key, loc);
            return true;
        }
        // 数・真偽値・`None`・リテラルの `str` だけの `list` / タプル / `dict` のリテラル（3-21 の ⅻ）
        if let Some((kind, elem, parts)) = self.tagged_container_parts(value) {
            // スロットの宣言の型が受けるか: `Any` はどれも受ける。ほかは部分の型から決めた容器の型（空の容器は決まらないので外す）
            let loc = self.tagged_slot_accepting(&pclass, attr, &T::Any).or_else(|| {
                let want = self.container_literal_ty(kind, &parts)?;
                self.tagged_slot_accepting(&pclass, attr, &want)
            });
            let Some(loc) = loc else { return false };
            self.gen_tagged_container_store(object, &pclass, parent, attr, (kind, elem), &parts, loc);
            return true;
        }
        let concat = matches!(value, Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right))
            || matches!(value, Expr::Str(_));
        if !concat || self.value_ty(value) != Some(T::Str) {
            return false;
        }
        let Some(loc) = self.tagged_slot_accepting(&pclass, attr, &T::Str) else { return false };
        self.gen_tagged_str_move(object, &pclass, parent, attr, value, loc);
        true
    }

    /// レシーバ `object` の (クラス, ブロックの取り方)。ポインタで持つ `let` のローカルと、スロットを持たない・表の無いクラスは `None`。
    fn tagged_parent(&self, object: &Expr) -> Option<(String, Parent)> {
        ident_name(object)?;
        let (class, parent) = match self.addr_local_of(object) {
            Some(al) if al.is_let => return None,
            Some(al) => (al.class.clone(), Parent::Local(al)),
            None => match self.mut_addr_param_of(object) {
                Some(c) => (c, Parent::Param),
                None => (self.receiver_class(object)?.class, Parent::Handle),
            },
        };
        (self.slot_classes.contains_key(&class) && self.has_direct_table(&class)).then_some((class, parent))
    }

    /// レシーバのブロックを読むコードを出す（値を評価した後で呼ぶ）。
    fn load_tagged_parent(&mut self, object: &Expr, class: &str, parent: &Parent) -> ParentBlock {
        match parent {
            Parent::Local(al) => {
                let (p, h) = self.load_addr_local(al);
                ParentBlock { p: p.clone(), real: Some(p), h }
            }
            Parent::Param => {
                let name = ident_name(object).expect("checked by `tagged_parent`");
                let (p, real, h) = self.addr_param_src(name).expect("a registered parameter");
                ParentBlock { p, real: Some(real), h }
            }
            Parent::Handle => {
                let (ov, ot) = self.gen_expr(object);
                let h = self.to_handle(&ov, ot);
                let p = self.emit_block_ptr(class, &h).expect("checked by `tagged_parent` (`has_direct_table`)");
                ParentBlock { p, real: None, h }
            }
        }
    }

    /// 外れたときの経路で使う親のハンドル。
    fn tagged_parent_handle(&mut self, pb: &ParentBlock) -> String {
        match &pb.real {
            Some(real) => self.owned_inst_handle(real, &pb.h),
            None => pb.h.clone(),
        }
    }

    /// `object.attr = C(..)`（[`Self::gen_tagged_obj_store`] の生成の形）。`key` は値の呼び出しのフラグ、`loc` はスロットの (番号, 位置)。
    #[allow(clippy::too_many_arguments)]
    fn gen_tagged_child_move(
        &mut self,
        object: &Expr,
        pclass: &str,
        parent: Parent,
        attr: &str,
        value: &Expr,
        key: usize,
        loc: (usize, usize),
    ) {
        // 値を先に評価し、レシーバを後に読む（VM と同じ順・known_bugs.md #70）
        self.owned_build_for.insert(key);
        let (v, vt) = self.gen_expr(value);
        self.owned_build_for.remove(&key);
        if self.terminated {
            return;
        }
        let pb = self.load_tagged_parent(object, pclass, &parent);
        let Some((blk, tmp)) = self.owned_built.get(&v).cloned() else {
            // 値を従来の経路で作った（ポインタで作らない生成・持っているポインタで返さなかった）: 親のハンドルへ今までの格納
            if !self.terminated {
                let ph = self.tagged_parent_handle(&pb);
                self.emit_attr_assign_typed(&ph, attr, &v, vt);
            }
            return;
        };
        let fallback = |s: &mut Self| {
            let vh = s.settle_owned(&v, false);
            let ph = s.tagged_parent_handle(&pb);
            s.emit_attr_assign(&ph, attr, &vh);
        };
        let p = pb.p.clone();
        self.emit_child_move_paths(&p, loc, &blk, &tmp, None, MoveInto::Tagged(tag::INST), fallback);
        self.owned_built.remove(&v);
        self.forget_owned_slot(&tmp);
    }

    /// `object.attr = <連結>`（[`Self::gen_tagged_obj_store`] の `str` の形）。結果は一時の `str` の領域に作る（エラーが積まれれば空のまま →
    /// 外れたときの経路は空のハンドルを入れようとして何もしない）。
    fn gen_tagged_str_move(&mut self, object: &Expr, pclass: &str, parent: Parent, attr: &str, value: &Expr, loc: (usize, usize)) {
        let tmp = match value {
            // リテラルは箇所ごとのボックスを使い回す（3-21 の ⅹ）
            Expr::Str(t) => {
                let tmp = self.new_temp_owned_slot(ObjTy::Str);
                self.emit_str_lit_into(&tmp, t.as_bytes());
                tmp
            }
            _ => {
                let cp = self.concat_parts_ir_with(value, false);
                if self.terminated {
                    self.release_concat_temps(&cp);
                    return;
                }
                let tmp = self.new_temp_owned_slot(ObjTy::Str);
                let arr = self.spill_text_parts(&cp);
                self.call_concat_into(&tmp, &arr, cp.parts.len(), cp.has_handles);
                self.release_concat_temps(&cp);
                tmp
            }
        };
        let pb = self.load_tagged_parent(object, pclass, &parent);
        let text = self.fresh_reg();
        self.ec(&format!("{text} = load ptr, ptr {tmp}"));
        let fallback = |s: &mut Self| {
            // 領域の値をアリーナへ移す（領域は空になる・空なら `None` のハンドルで、エラーが積まれているので格納は何もしない）
            let vh = s.call_cb(CB_STR_SLOT_GIVE, &[format!("ptr {tmp}")]);
            s.fresh_regs.insert(vh.clone());
            let ph = s.tagged_parent_handle(&pb);
            s.emit_attr_assign(&ph, attr, &vh);
        };
        let p = pb.p.clone();
        self.emit_child_move_paths(&p, loc, &text, &tmp, None, MoveInto::Tagged(tag::STR), fallback);
        self.forget_owned_slot(&tmp);
    }

    /// `value` がタグ付きのスロットへ作って置ける容器のリテラル（3-21 の ⅻ）なら (種類〔0 = `list`・1 = タプル・2 = `dict`〕, 配列の種類, 部分の式
    /// 〔`dict` はキーと値が交互〕)。部分はどれも、リテラルの `str` / `None` / `True` / `False` か、型が数・真偽値の式（展開は無い）。
    fn tagged_container_parts<'e>(&self, value: &'e Expr) -> Option<(i32, crate::ast::ListElemKind, Vec<&'e Expr>)> {
        use crate::ast::{DictEntry, ListElemKind, SeqEntry};
        let items = |xs: &'e [SeqEntry]| -> Option<Vec<&'e Expr>> {
            xs.iter().map(|e| if let SeqEntry::Item(e) = e { Some(e) } else { None }).collect()
        };
        let (kind, elem, parts) = match value {
            Expr::List(xs, ek) => (0, ek.get(), items(xs)?),
            Expr::Tuple(xs) => (1, ListElemKind::Val, items(xs)?),
            Expr::Dict(pairs, ek) => {
                let kv: Option<Vec<[&Expr; 2]>> =
                    pairs.iter().map(|p| if let DictEntry::Pair(k, v) = p { Some([k, v]) } else { None }).collect();
                (2, ek.get(), kv?.into_iter().flatten().collect())
            }
            _ => return None,
        };
        let plain = |e: &Expr| self.tagged_part_ty(e).is_some();
        parts.iter().all(|e| plain(e)).then_some((kind, elem, parts))
    }

    /// 容器のリテラルの部分 `e` の型（リテラルの `str` / `None` / 真偽値 / 数か、型が数・真偽値の式。ほかは `None`）。
    fn tagged_part_ty(&self, e: &Expr) -> Option<T> {
        match e {
            Expr::Str(_) => Some(T::Str),
            Expr::None => Some(T::None),
            Expr::Bool(_) => Some(T::Bool),
            Expr::Int(_) => Some(T::Int),
            Expr::Float(_) => Some(T::Float),
            e => self.value_ty(e).filter(|t| matches!(t, T::Int | T::Float | T::Bool)),
        }
    }

    /// [`Self::tagged_container_parts`] の容器の型（型検査はリテラルの容器に型のフラグを付けないので、部分の型から決める）: `list` は要素の型が
    /// 1 つに揃うときの `list[T]`、タプルは `tuple[..]`、`dict` はキーと値の型がそれぞれ揃うときの `dict[K, V]`。空の容器は決めない。
    fn container_literal_ty(&self, kind: i32, parts: &[&Expr]) -> Option<T> {
        let tys: Vec<T> = parts.iter().map(|e| self.tagged_part_ty(e)).collect::<Option<_>>()?;
        fn same<'t>(mut ts: impl Iterator<Item = &'t T>) -> Option<T> {
            let first = ts.next()?.clone();
            ts.all(|t| *t == first).then_some(first)
        }
        match kind {
            0 => Some(T::ListOf(Box::new(same(tys.iter())?))),
            1 => (!tys.is_empty()).then(|| T::Tuple(tys)),
            _ => {
                let k = same(tys.iter().step_by(2))?;
                let v = same(tys.iter().skip(1).step_by(2))?;
                Some(T::DictOf(Box::new(k), Box::new(v)))
            }
        }
    }

    /// `object.attr = <容器のリテラル>`（[`Self::tagged_container_parts`]・object_memory_plan.md 3-21 の ⅻ）。部分を先に評価し（VM と同じく
    /// レシーバより前）、親のエントリへ書けるなら、実行時の表の `CB_TAGGED_OF` が部分から容器を作って一時の 16 バイトへ置き、生成コードがエントリの前の値と
    /// 入れ替える（前の値は `@_ar_tagged_drop` で捨てる）。リテラルの `str` は `@_ar_str_lit_into` で一時領域へ置いて渡す（容器へ移る）。
    /// 部分が全部数の `list[float]` / `list[int]` は、表の代わりに生成コードが `@_ar_list_new` で作って書く（3-23 の ⅴ）。
    /// 書けなければ従来の経路（評価済みの部分からハンドルの容器を作り、今までの格納）。
    #[allow(clippy::too_many_arguments)]
    fn gen_tagged_container_store(
        &mut self,
        object: &Expr,
        pclass: &str,
        parent: Parent,
        attr: &str,
        (kind, elem): (i32, crate::ast::ListElemKind),
        parts: &[&Expr],
        loc: (usize, usize),
    ) {
        // リテラルの `str` は評価しない（副作用が無い・経路ごとに作る）
        let vals: Vec<Option<(String, Ty)>> = parts.iter().map(|e| (!matches!(e, Expr::Str(_))).then(|| self.gen_expr(e))).collect();
        if self.terminated {
            return;
        }
        let pb = self.load_tagged_parent(object, pclass, &parent);
        let p = pb.p.clone();
        let (idx, offset) = loc;
        let (bfast, bput, bdrop, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.emit_slot_writable_branch(&p, idx, None, &bfast, &bslow);

        self.start_block(&bfast);
        let n = parts.len();
        let mut kas: Vec<(i64, String)> = Vec::with_capacity(n);
        for (e, v) in parts.iter().zip(&vals) {
            let ka = match (e, v) {
                (Expr::Str(t), _) => {
                    let slot = format!("%_tps{}", self.reg);
                    self.reg += 1;
                    self.ea(&format!("{slot} = alloca ptr, align 8"));
                    self.ec(&format!("store ptr null, ptr {slot}"));
                    self.emit_str_lit_into(&slot, t.as_bytes());
                    let a = self.fresh_reg();
                    self.ec(&format!("{a} = ptrtoint ptr {slot} to i64"));
                    (5, a)
                }
                (_, Some((v, vt))) => self.tagged_part(e, v, *vt),
                (_, None) => unreachable!("only `str` literals are left unevaluated"),
            };
            kas.push(ka);
        }
        let out = format!("%_tpo{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{out} = alloca [2 x i64], align 8"));
        // 数の配列の `list`（部分が全部その種類の数）は、生成コードが `@_ar_list_new` で作って要素を書く（3-23 の ⅴ）
        let num_part = match elem {
            crate::ast::ListElemKind::F64 => Some(2),
            crate::ast::ListElemKind::I64 => Some(1),
            _ => None,
        };
        if kind == 0 && num_part.is_some_and(|want| kas.iter().all(|(k, _)| *k == want)) {
            self.emit_num_list_into(&out, elem, &kas, &bput, &bdone);
        } else {
            self.emit_tagged_of(&out, (kind, elem), &kas, &bput, &bdone);
        }

        // 作った値とスロットの前の値を入れ替える（16 バイトはタグどおりの参照をスロットへ移す）
        self.start_block(&bput);
        let (ob, t, b, tp, bp, old_t, old_b, held) = (
            self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(),
            self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(),
        );
        self.ec(&format!("{t} = load i64, ptr {out}, align 8"));
        self.ec(&format!("{ob} = getelementptr inbounds i8, ptr {out}, i64 8"));
        self.ec(&format!("{b} = load i64, ptr {ob}, align 8"));
        self.ec(&format!("{tp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {p}, i64 {}", offset + 8));
        self.ec(&format!("{old_t} = load i64, ptr {tp}, align 8"));
        self.ec(&format!("{old_b} = load i64, ptr {bp}, align 8"));
        self.ec(&format!("store i64 {b}, ptr {bp}, align 8"));
        self.ec(&format!("store i64 {t}, ptr {tp}, align 8"));
        self.ec(&format!("{held} = icmp ugt i64 {old_t}, {}", tag::BOOL));
        self.br_cond(&held, &bdrop, &bdone);
        self.start_block(&bdrop);
        self.emit_drop_tagged(&old_t, &old_b);
        self.br(&bdone);

        // 従来の経路: 評価済みの部分からハンドルの容器を作り、親のハンドルへ格納する（作りたての値は取り出して入れる）
        self.start_block(&bslow);
        let region = self.begin_fallback_region();
        let hv: Vec<(String, Ty)> = parts.iter().zip(&vals).map(|(e, v)| v.clone().unwrap_or_else(|| self.gen_expr(e))).collect();
        let vh = match kind {
            2 => self.make_dict(elem, &hv),
            k => self.make_seq(k, elem, &hv),
        };
        self.fresh_regs.insert(vh.clone());
        let ph = self.tagged_parent_handle(&pb);
        self.emit_attr_assign(&ph, attr, &vh);
        self.end_fallback_region(region);
        self.br(&bdone);

        self.start_block(&bdone);
    }

    /// 部分 `kas`（(種類, 8 バイトの値)）から実行時の表の `CB_TAGGED_OF` で容器（`kind`・配列の種類 `elem`）を作って 16 バイト `out` へ置き、置いたら `bput`、
    /// 置かなければ（エラーが積まれている）`bdone` へ進む（[`Self::gen_tagged_container_store`]）。
    fn emit_tagged_of(&mut self, out: &str, (kind, elem): (i32, crate::ast::ListElemKind), kas: &[(i64, String)], bput: &str, bdone: &str) {
        let n = kas.len();
        let arr = if n == 0 {
            "null".to_string()
        } else {
            let a = format!("%_tpa{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{a} = alloca [{n} x {{ i64, i64 }}], align 8"));
            a
        };
        for (i, (k, a)) in kas.iter().enumerate() {
            let (kp, ap) = (self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{kp} = getelementptr inbounds [{n} x {{ i64, i64 }}], ptr {arr}, i32 0, i32 {i}, i32 0"));
            self.ec(&format!("store i64 {k}, ptr {kp}"));
            self.ec(&format!("{ap} = getelementptr inbounds [{n} x {{ i64, i64 }}], ptr {arr}, i32 0, i32 {i}, i32 1"));
            self.ec(&format!("store i64 {a}, ptr {ap}"));
        }
        let ok = self.call_cb(CB_TAGGED_OF, &[
            format!("ptr {out}"), format!("i32 {kind}"), format!("ptr {arr}"), format!("i32 {n}"), format!("i32 {}", elem as u8),
        ]);
        let put = self.fresh_reg();
        self.ec(&format!("{put} = icmp ne i32 {ok}, 0"));
        self.br_cond(&put, bput, bdone);
    }

    /// 数の部分 `kas`（値は `i64` か `double` のビット・全部が配列の種類 `elem` の数）から、数の配列の `list` を `@_ar_list_new`（容量は
    /// 部分の数）で作って要素と長さを書き、タグ `LIST` とポインタを 16 バイト `out` へ置いて `bput` へ進む。作れなければ（エラーが積まれている）`bdone`
    /// （3-23 の ⅴ・`CB_TAGGED_OF` の `ListData::packed` と同じ値: 要素が全部入るので数の配列・容量は部分の数）。
    fn emit_num_list_into(&mut self, out: &str, elem: crate::ast::ListElemKind, kas: &[(i64, String)], bput: &str, bdone: &str) {
        use crate::interpreter::value::list_block;
        let blk = self.call_list_new(elem, kas.len());
        let (isnull, bfill) = (self.fresh_reg(), self.fresh_blk());
        self.ec(&format!("{isnull} = icmp eq ptr {blk}, null"));
        self.br_cond(&isnull, bdone, &bfill);
        self.start_block(&bfill);
        if !kas.is_empty() {
            let (pp, buf, lp) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{pp} = getelementptr inbounds i8, ptr {blk}, i64 {}", list_block::PTR));
            self.ec(&format!("{buf} = load ptr, ptr {pp}, align 8"));
            for (i, (_, a)) in kas.iter().enumerate() {
                let ep = self.fresh_reg();
                self.ec(&format!("{ep} = getelementptr inbounds i64, ptr {buf}, i64 {i}"));
                self.ec(&format!("store i64 {a}, ptr {ep}, align 8"));
            }
            self.ec(&format!("{lp} = getelementptr inbounds i8, ptr {blk}, i64 {}", list_block::LEN));
            self.ec(&format!("store i64 {}, ptr {lp}, align 8", kas.len()));
        }
        let (bi, ob) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("store i64 {}, ptr {out}, align 8", tag::LIST));
        self.ec(&format!("{bi} = ptrtoint ptr {blk} to i64"));
        self.ec(&format!("{ob} = getelementptr inbounds i8, ptr {out}, i64 8"));
        self.ec(&format!("store i64 {bi}, ptr {ob}, align 8"));
        self.br(bput);
    }

    /// 容器の部分 `e`（評価済みの値 `v`・`vt`）の (種類, 8 バイトの値)（[`GenCtx::gen_tagged_container_store`] の `CB_TAGGED_OF` の部分）。
    fn tagged_part(&mut self, e: &Expr, v: &str, vt: Ty) -> (i64, String) {
        match (vt, e) {
            (Ty::Int, _) => (1, v.to_string()),
            (Ty::Float, _) => {
                let b = self.fresh_reg();
                self.ec(&format!("{b} = bitcast double {v} to i64"));
                (2, b)
            }
            (Ty::Bool, _) => {
                let b = self.fresh_reg();
                self.ec(&format!("{b} = zext i1 {v} to i64"));
                (3, b)
            }
            (Ty::Handle, Expr::Bool(x)) => (3, i64::from(*x).to_string()),
            (Ty::Handle, Expr::None) => (4, "0".to_string()),
            // 型は数・真偽値だが値がハンドル（呼び出しの結果など）: 型どおりに取り出す
            (Ty::Handle, _) => match self.value_ty(e) {
                Some(T::Float) => {
                    let f = self.to_f64(v, vt);
                    let b = self.fresh_reg();
                    self.ec(&format!("{b} = bitcast double {f} to i64"));
                    (2, b)
                }
                Some(T::Bool) => {
                    let c = self.to_cond(v, vt);
                    let b = self.fresh_reg();
                    self.ec(&format!("{b} = zext i1 {c} to i64"));
                    (3, b)
                }
                _ => (1, self.to_i64(v, vt)),
            },
        }
    }

    /// 高速パスの書き込み（[`Self::emit_child_move_paths`] のタグ付きのスロット）: ブロック `p` の `offset` のタグ付きのスロットの前のタグと中身を読み、タグ `t` と
    /// ポインタ `blk` を書き、一時領域 `tmp` を空にし（参照はスロットへ移した）、前の値がポインタかボックス（タグが `BOOL` より大きい）なら
    /// `@_ar_tagged_drop` で捨てる（新しい値を置いてから捨てる・3-21 の ⅷ と同じ）。
    pub(super) fn emit_tagged_swap(&mut self, p: &str, offset: usize, blk: &str, t: u64, tmp: &str) {
        let (tp, bp, old_t, old_b, bi, held) =
            (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{tp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {p}, i64 {}", offset + 8));
        self.ec(&format!("{old_t} = load i64, ptr {tp}, align 8"));
        self.ec(&format!("{old_b} = load i64, ptr {bp}, align 8"));
        self.ec(&format!("{bi} = ptrtoint ptr {blk} to i64"));
        self.ec(&format!("store i64 {bi}, ptr {bp}, align 8"));
        self.ec(&format!("store i64 {t}, ptr {tp}, align 8"));
        self.ec(&format!("store ptr null, ptr {tmp}"));
        self.ec(&format!("{held} = icmp ugt i64 {old_t}, {}", tag::BOOL));
        let (bdrop, bnext) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&held, &bdrop, &bnext);
        self.start_block(&bdrop);
        self.emit_drop_tagged(&old_t, &old_b);
        self.br(&bnext);
        self.start_block(&bnext);
    }
}
