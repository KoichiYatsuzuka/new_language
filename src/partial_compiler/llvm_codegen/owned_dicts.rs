// llvm_codegen/owned_dicts.rs — ポインタで持つ `dict` / `set` のローカル（object_memory_plan.md 3-27 の ⅴ）。
//
// `mut d: dict[K, V] = {..}`（`K` は `int` / `str`・`V` は `int` / `float`）と `mut s: set[K] = {..}` / `set()` の名前を、アリーナに積まずに作った
// ブロックの持っているポインタで持つ（名前の領域 `%_owN`・3-9 の後始末に載せる）。ハンドルは作らない:
// - 作る: 実行時の表の `CB_ALLOC_COLL`（`dict` は値の配列の種類で詰める・`set` は要素のキーのコピーを作っておく）→ リテラルのエントリを順に足す
// - キー: 整数の式は生の整数、文字列の式は中身のポインタと長さ（`text_operand`・リテラルは文字列を作らない）
// - 引く: `@_ar_dict_find` / `@_ar_set_find`（3-3 の ⅳ・ⅴ）。大きな表の文字列のキーなど決まらなければ実行時の表の `CB_COLL_FIND_AT`
// - `d[k]`: 引いた位置の値（`@_ar_dict_val`）。無いキー（`KeyError`）・値の配列の種類が違うときだけ、ポインタからハンドルを作って今までの
//   `CB_SUBSCRIPT_NUM` / `CB_SUBSCRIPT_LIT_NUM`（エラーの文面は今までどおり）
// - `d[k] = v` / `d[k] op= v`（`+` `-` `*`）: 既にあるキーはその場で書き（`@_ar_dict_put`）、無いキーは実行時の表の `CB_DICT_PUT_AT` が足す
// - `k in d` / `k not in d`・`len(d)`・`s.add(k)`（`CB_SET_ADD_AT`）
// - `return d` とほかの形で読む所（安全網）: ポインタからハンドル（`CB_OBJ_TO_HANDLE`）
//
// 当てはまる名前（[`GenCtx::owned_dict_candidates`]）: 関数の中で宣言が 1 つだけの `mut` で、ほかに現れるのが全部上の形（入れ子の関数・`gen`・
// `async` の本体の外）のもの。キーは静的な型が `K`、書く値は `V`（`op=` の右辺は `int`、`V` が `float` なら `float` も）。名前をほかへ渡さず
// `for` で回らないので、ブロックはこの関数だけが持ち、借用中・共有中にならない（実行時の表のエントリはそれを前提に決める）。

use crate::ast::{BinOp, CallArg, DictEntry, Expr, Param, SeqEntry, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};
use super::*;
use super::owned::{Addr, ObjTy, Own};

/// ポインタで持つ `dict` / `set` の名前 1 つ（[`GenCtx::owned_dicts`] の値）。
///
/// - `al`: ブロックの持っているポインタの領域（`%_owN`）
/// - `int_key`: キーが整数か（偽なら文字列）
/// - `val`: 値の型区分（`Ty::Int` / `Ty::Float`・`set` は `Ty::Bool`）
/// - `set`: `set` か
#[derive(Clone, Debug)]
pub(super) struct OwnedDict {
    al: String,
    int_key: bool,
    val: Ty,
    set: bool,
}

/// 注釈の型の (キーが整数か, 値の型区分, `set` か)。当てはまらなければ `None`。
fn coll_types(t: &T) -> Option<(bool, Ty, bool)> {
    let key = |k: &T| match k {
        T::Int => Some(true),
        T::Str => Some(false),
        _ => None,
    };
    match t {
        T::SetOf(k) => Some((key(k)?, Ty::Bool, true)),
        T::DictOf(k, v) => {
            let val = match **v {
                T::Int => Ty::Int,
                T::Float => Ty::Float,
                _ => return None,
            };
            Some((key(k)?, val, false))
        }
        _ => None,
    }
}

/// 本体の走査（[`GenCtx::owned_dict_candidates`] の材料）。式はポインタで覚える（走査の間も後も、関数の本体〔AST〕は動かない）。
#[derive(Default)]
struct OScan {
    decls: HashMap<String, usize>,
    /// 候補の宣言 → (初期化式, 注釈)
    cands: HashMap<String, (*const Expr, String)>,
    /// 上の形のほかに現れた名前
    bad: HashSet<String>,
    /// (名前, キーの式)（`d[k]`・`k in d`・`s.add(k)`）
    keys: Vec<(String, *const Expr)>,
    /// (名前, 書く値の式)（`d[k] = v`）
    puts: Vec<(String, *const Expr)>,
    /// (名前, 演算子, 右辺)（`d[k] op= v`）
    compounds: Vec<(String, BinOp, *const Expr)>,
    /// 添字で読み書きした名前（`dict` だけ）・`add` を呼んだ名前（`set` だけ）
    subs: HashSet<String>,
    adds: HashSet<String>,
    /// `k in s` の右辺の名前（`set` は要素のキーのコピーを作って引く）
    tests: HashSet<String>,
}

fn oscan_stmts(body: &[Stmt], nested: bool, s: &mut OScan) {
    for st in body {
        oscan_stmt(st, nested, s);
    }
}

/// 名前の添字（スライスでない）なら (名前, 添字)。
fn name_subscript(e: &Expr) -> Option<(&str, &Expr)> {
    match e {
        Expr::Subscript { object, index, .. } if !matches!(**index, Expr::Slice { .. }) => Some((ident_name(object)?, index)),
        _ => None,
    }
}

fn oscan_stmt(stmt: &Stmt, nested: bool, s: &mut OScan) {
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
    if !nested {
        match stmt {
            Stmt::Mut(name, Some(ann), e, _) if matches!(e, Expr::Dict(..) | Expr::Set(_)) || is_empty_set_call(e) => {
                s.cands.insert(name.clone(), (e as *const Expr, ann.clone()));
                oscan_expr(e, nested, s);
                return;
            }
            Stmt::AttrAssign { target, value, .. } => {
                if let Some((n, index)) = name_subscript(target) {
                    s.subs.insert(n.to_string());
                    s.keys.push((n.to_string(), index as *const Expr));
                    s.puts.push((n.to_string(), value as *const Expr));
                    oscan_expr(index, nested, s);
                    oscan_expr(value, nested, s);
                    return;
                }
            }
            Stmt::AttrCompoundAssign { target, op, value, .. } => {
                if let Some((n, index)) = name_subscript(target) {
                    s.subs.insert(n.to_string());
                    s.keys.push((n.to_string(), index as *const Expr));
                    s.compounds.push((n.to_string(), op.clone(), value as *const Expr));
                    oscan_expr(index, nested, s);
                    oscan_expr(value, nested, s);
                    return;
                }
            }
            Stmt::Return(Some(e), _) if ident_name(e).is_some() => return,
            _ => {}
        }
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => oscan_expr(e, nested, s),
        StmtPart::Control(b) => oscan_stmts(b, nested, s),
        StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
        StmtPart::TargetName(n) => {
            s.bad.insert(n.to_string());
        }
        StmtPart::FnBody { params, body } => {
            for p in params {
                *s.decls.entry(p.name.clone()).or_default() += 1;
            }
            oscan_stmts(body, true, s);
        }
        StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => oscan_stmts(b, true, s),
        StmtPart::ModuleBody(_) => {}
    });
}

/// `set()`（引数なし）か。
fn is_empty_set_call(e: &Expr) -> bool {
    matches!(e, Expr::Call { func, args, .. } if ident_name(func) == Some("set") && args.is_empty())
}

fn oscan_expr(expr: &Expr, nested: bool, s: &mut OScan) {
    if !nested {
        // `d[k]`
        if let Some((n, index)) = name_subscript(expr) {
            s.subs.insert(n.to_string());
            s.keys.push((n.to_string(), index as *const Expr));
            oscan_expr(index, nested, s);
            return;
        }
        match expr {
            // `k in d` / `k not in d`
            Expr::BinOp { op: BinOp::In | BinOp::NotIn, left, right, .. } if ident_name(right).is_some() => {
                s.tests.insert(ident_name(right).unwrap_or_default().to_string());
                s.keys.push((ident_name(right).unwrap_or_default().to_string(), &**left as *const Expr));
                oscan_expr(left, nested, s);
                return;
            }
            Expr::Call { func, args, .. } => {
                // `len(d)`
                if ident_name(func) == Some("len") && matches!(args.as_slice(), [CallArg::Positional(a)] if ident_name(a).is_some()) {
                    return;
                }
                // `s.add(k)`
                if let (Expr::Attr { object, attr, .. }, [CallArg::Positional(a)]) = (&**func, args.as_slice()) {
                    if let Some(n) = ident_name(object).filter(|_| attr == "add") {
                        s.adds.insert(n.to_string());
                        s.keys.push((n.to_string(), a as *const Expr));
                        oscan_expr(a, nested, s);
                        return;
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(n) = ident_name(expr) {
        s.bad.insert(n.to_string());
        return;
    }
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => oscan_expr(e, nested, s),
        SubPart::Body(b) => oscan_stmts(b, nested, s),
        SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
    });
}

impl GenCtx<'_> {
    /// 関数（仮引数 `params`・本体 `body`）の中でポインタで持てる `dict` / `set` のローカル → (初期化式のポインタ, `in` の右辺に現れるか)
    /// （このファイルの先頭の条件）。`in` で引かない `set` は要素のキーのコピーを作らない（足すたびにコピーを保つ手間を省く）。
    pub(super) fn owned_dict_candidates(&self, params: &[Param], body: &[Stmt]) -> HashMap<String, (usize, bool)> {
        let mut s = OScan::default();
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        oscan_stmts(body, false, &mut s);
        // SAFETY: 走査が覚えた式は `body` の中（この関数の間は動かない）
        let at = |p: *const Expr| -> &Expr { unsafe { &*p } };
        // 静的な型（数と文字列のリテラルは注釈を持たないので種類から）
        let ty = |e: &Expr| match e {
            Expr::Int(_) => Some(T::Int),
            Expr::Float(_) => Some(T::Float),
            Expr::Str(_) => Some(T::Str),
            e => self.value_ty(e),
        };
        let mut out = HashMap::new();
        for (n, (init, ann)) in &s.cands {
            let init = at(*init);
            let Some((int_key, val, set)) = T::from_ann(ann.trim()).as_ref().and_then(coll_types) else { continue };
            let key_t = if int_key { T::Int } else { T::Str };
            let is_key = |e: &Expr| ty(e) == Some(key_t.clone());
            let val_t = match val {
                Ty::Int => T::Int,
                _ => T::Float,
            };
            let init_ok = match init {
                Expr::Dict(entries, _) => {
                    !set && entries.iter().all(|e| matches!(e, DictEntry::Pair(k, v) if is_key(k) && ty(v) == Some(val_t.clone())))
                }
                Expr::Set(items) => set && items.iter().all(|i| matches!(i, SeqEntry::Item(k) if is_key(k))),
                e => set && is_empty_set_call(e),
            };
            let ok = init_ok
                && s.decls.get(n) == Some(&1)
                && !s.bad.contains(n)
                && !(set && s.subs.contains(n))
                && !(!set && s.adds.contains(n))
                && s.keys.iter().filter(|(m, _)| m == n).all(|(_, k)| is_key(at(*k)))
                && s.puts.iter().filter(|(m, _)| m == n).all(|(_, v)| ty(at(*v)) == Some(val_t.clone()))
                && s.compounds.iter().filter(|(m, ..)| m == n).all(|(_, op, v)| {
                    matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
                        && match ty(at(*v)) {
                            Some(T::Int) => true,
                            Some(T::Float) => val == Ty::Float,
                            _ => false,
                        }
                });
            if ok {
                out.insert(n.clone(), (init as *const Expr as usize, s.tests.contains(n)));
            }
        }
        out
    }

    /// `e` がポインタで持つ `dict` / `set` の名前なら、その記録。
    fn owned_dict_of(&self, e: &Expr) -> Option<OwnedDict> {
        if self.typed_mode || self.blk_mode {
            return None;
        }
        self.owned_dicts.get(ident_name(e)?).cloned()
    }

    /// `mut name = expr` をポインタで持つ `dict` / `set` として出す（当てはまらなければ `false`・何も出さない）。
    pub(super) fn gen_owned_dict_decl(&mut self, name: &str, ann: &Option<String>, expr: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some(&(at, tested)) = self.owned_dict_cands.get(name) else { return false };
        if at != expr as *const Expr as usize {
            return false;
        }
        let Some((int_key, val, set)) = ann.as_deref().and_then(|a| T::from_ann(a.trim())).as_ref().and_then(coll_types) else { return false };
        let elem = match val {
            Ty::Int => crate::ast::ListElemKind::I64,
            Ty::Float => crate::ast::ListElemKind::F64,
            _ => crate::ast::ListElemKind::Val,
        };
        // 種類: 0 = `dict`・1 = 要素のキーのコピーを作る `set`（`in` で引く）・2 = 作らない `set`
        let kind = if !set { 0 } else if tested { 1 } else { 2 };
        let blk = self.call_cb(CB_ALLOC_COLL, &[format!("i32 {kind}"), format!("i32 {}", elem as u8)]);
        let al = self.new_owned_slot(name, if set { ObjTy::Set } else { ObjTy::Dict });
        self.ec(&format!("store ptr {blk}, ptr {al}"));
        let d = OwnedDict { al, int_key, val, set };
        self.owned_dicts.insert(name.to_string(), d.clone());
        // リテラルのエントリを順に足す（キー → 値の順に評価する）
        match expr {
            Expr::Dict(entries, _) => {
                for e in entries {
                    let DictEntry::Pair(k, v) = e else { unreachable!("candidates have only key: value entries") };
                    let mut temps = Vec::new();
                    let key = self.owned_key(&d, k, &mut temps);
                    let (v, vt) = self.gen_expr(v);
                    let bits = self.owned_val_bits(&v, vt, d.val);
                    self.owned_put(&d, &key.raw, &bits);
                    self.release_temps(&temps);
                }
            }
            Expr::Set(items) => {
                for i in items {
                    self.gen_owned_set_add_key(&d, i.expr());
                }
            }
            _ => {}
        }
        true
    }

    /// ポインタで持つ `dict` / `set` のハンドル（安全網・外れたときの経路）: ブロックのポインタからアリーナへ積む（空ならハンドル 0）。
    fn owned_dict_handle_of(&mut self, d: &OwnedDict) -> String {
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {}", d.al));
        let a = Addr { reg: b, own: Own::Borrowed, obj: if d.set { ObjTy::Set } else { ObjTy::Dict }, nullable: true };
        self.addr_to_handle(&a, "0")
    }

    /// 名前 `e` がポインタで持つ `dict` / `set` なら、そのハンドル（`return d`・安全網）。
    pub(super) fn owned_dict_handle(&mut self, e: &Expr) -> Option<String> {
        let d = self.owned_dict_of(e)?;
        Some(self.owned_dict_handle_of(&d))
    }

    /// キーの式 `k` を評価して生のキーにする（整数は値・文字列は中身のポインタと長さ）。一時領域を作ったら `temps` に積む（呼ぶ側が使い終えて手放す）。
    fn owned_key(&mut self, d: &OwnedDict, k: &Expr, temps: &mut Vec<String>) -> OwnedKey {
        if d.int_key {
            let (v, vt) = self.gen_expr(k);
            let (v, vt) = self.unbox_num(&v, vt);
            let v = self.to_i64(&v, vt);
            return OwnedKey { raw: ["i32 0".to_string(), format!("i64 {v}"), "i64 0".to_string()], text: None };
        }
        // 連結・数の `str(..)` などは一時の `str` の領域へ書いて読む（文字列をアリーナに積まない・3-14 の ⅹ と同じ）。リテラル・見るだけの値・
        // ポインタで持つ `str` はそのまま、ほかはハンドルを借りて読む（`text_operand`）
        let (p, l) = if !matches!(k, Expr::Str(_)) && !self.is_text_view(k) && self.str_slot_friendly(k) {
            let tmp = self.new_temp_owned_slot(ObjTy::Str);
            self.emit_str_into(&tmp, None, k);
            temps.push(tmp.clone());
            self.slot_text_view(&tmp)
        } else {
            self.text_operand(k, temps)
        };
        // 空の領域（エラーが積まれている）の長さ -1 は 0 にして渡す（実行時の表はエラーを見て何もしない）
        let (pi, neg, len) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{pi} = ptrtoint ptr {p} to i64"));
        self.ec(&format!("{neg} = icmp slt i64 {l}, 0"));
        self.ec(&format!("{len} = select i1 {neg}, i64 0, i64 {l}"));
        OwnedKey { raw: ["i32 2".to_string(), format!("i64 {pi}"), format!("i64 {len}")], text: Some((p, len)) }
    }

    fn release_temps(&mut self, temps: &[String]) {
        for t in temps {
            self.release_temp_owned(t);
        }
    }

    /// 書く数 `v` を値の配列のビットにする（`int` はそのまま・`float` は `double` のビット）。
    fn owned_val_bits(&mut self, v: &str, vt: Ty, val: Ty) -> String {
        let (v, vt) = self.unbox_num(v, vt);
        match val {
            Ty::Float => {
                let f = self.to_f64(&v, vt);
                let b = self.fresh_reg();
                self.ec(&format!("{b} = bitcast double {f} to i64"));
                b
            }
            _ => self.to_i64(&v, vt),
        }
    }

    /// 生のキーで表を引いた (ブロックのポインタ, 位置)。位置は 0 以上（`set` は有れば 0）・-1（無い）・-2（決まらない: エラーが積まれている）。
    fn owned_find(&mut self, d: &OwnedDict, key: &[String; 3]) -> (String, String) {
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {}", d.al));
        let pf = self.pending_flag_ptr();
        let [k, a, n] = key;
        let pos0 = self.fresh_reg();
        let f = if d.set { "@_ar_set_find" } else { "@_ar_dict_find" };
        self.ec(&format!("{pos0} = call i64 {f}(ptr {b}, {k}, {a}, {n}, ptr {pf})"));
        let slow = self.fresh_reg();
        self.ec(&format!("{slow} = icmp eq i64 {pos0}, -2"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&slow, &b_slow, &b_done);
        self.start_block(&b_slow);
        // 大きな表の文字列のキーなど（実行時の表が引く）
        let pos1 = self.call_cb(CB_COLL_FIND_AT, &[format!("ptr {}", d.al), format!("i32 {}", i32::from(d.set)), k.clone(), a.clone(), n.clone()]);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let pos = self.fresh_reg();
        self.ec(&format!("{pos} = phi i64 [ {pos0}, %{from} ], [ {pos1}, %{slow_end} ]"));
        (b, pos)
    }

    /// 生のキーの値の位置へ数のビット `bits` を書く（既にあるキーはその場で・無いキーは実行時の表の `CB_DICT_PUT_AT` が足す）。
    fn owned_put(&mut self, d: &OwnedDict, key: &[String; 3], bits: &str) {
        let (b, pos) = self.owned_find(d, key);
        self.owned_put_at(d, key, &b, &pos, bits);
    }

    /// [`Self::owned_put`] の、引いた (ブロックのポインタ `b`, 位置 `pos`) を使う形（`d[k] op= v` が読んだ位置へ書く: 読んでから書くまでに
    /// 表を変える形は無い〔名前はこのファイルの形にしか現れない〕）。
    fn owned_put_at(&mut self, d: &OwnedDict, key: &[String; 3], b: &str, pos: &str, bits: &str) {
        let tag = super::owned_lists::list_tag(d.val);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_dict_put(ptr {b}, i64 {pos}, i64 {tag}, i64 {bits})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        let [k, a, n] = key;
        let vkind = if d.val == Ty::Float { 2 } else { 1 };
        self.call_cb(CB_DICT_PUT_AT, &[format!("ptr {}", d.al), k.clone(), a.clone(), n.clone(), format!("i32 {vkind}"), format!("i64 {bits}")]);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// 生のキーの値を読む（数のビットと、引いた (ブロックのポインタ, 位置)）。無いキー・値の配列の種類が違うときは、ポインタからハンドルを作って
    /// 今までの読み（`KeyError` など）。
    fn owned_get_bits(&mut self, d: &OwnedDict, key: &OwnedKey) -> (String, String, String) {
        let out = format!("%_odg{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{out} = alloca i64, align 8"));
        let (b, pos) = self.owned_find(d, &key.raw);
        let tag = super::owned_lists::list_tag(d.val);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_dict_val(ptr {b}, i64 {pos}, i64 {tag}, ptr {out})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        let h = self.owned_dict_handle_of(d);
        let kind = super::num::kind_of(d.val);
        let bits = match &key.text {
            None => self.call_cb(CB_SUBSCRIPT_NUM, &[format!("i64 {h}"), key.raw[1].clone(), "i32 0".to_string(), format!("i32 {kind}")]),
            Some((p, len)) => {
                let l32 = self.fresh_reg();
                self.ec(&format!("{l32} = trunc i64 {len} to i32"));
                self.call_cb(CB_SUBSCRIPT_LIT_NUM, &[format!("i64 {h}"), format!("ptr {p}"), format!("i32 {l32}"), format!("i32 {kind}")])
            }
        };
        self.ec(&format!("store i64 {bits}, ptr {out}"));
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i64, ptr {out}"));
        (r, b, pos)
    }

    /// `d[k]`（`d` はポインタで持つ `dict`）。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_owned_dict_get(&mut self, e: &Expr) -> Option<(String, Ty)> {
        let (_, index) = name_subscript(e)?;
        let Expr::Subscript { object, .. } = e else { return None };
        let d = self.owned_dict_of(object).filter(|d| !d.set)?;
        let mut temps = Vec::new();
        let key = self.owned_key(&d, index, &mut temps);
        let (bits, ..) = self.owned_get_bits(&d, &key);
        self.release_temps(&temps);
        Some(self.num_from_bits(&bits, d.val))
    }

    /// `d[k] = v`（VM と同じく値 → キーの順に評価する）。当てはまらなければ `false`（何も出さない）。
    pub(super) fn gen_owned_dict_put(&mut self, object: &Expr, index: &Expr, value: &Expr) -> bool {
        let Some(d) = self.owned_dict_of(object).filter(|d| !d.set) else { return false };
        if matches!(index, Expr::Slice { .. }) {
            return false;
        }
        let (v, vt) = self.gen_expr(value);
        let bits = self.owned_val_bits(&v, vt, d.val);
        let mut temps = Vec::new();
        let key = self.owned_key(&d, index, &mut temps);
        self.owned_put(&d, &key.raw, &bits);
        self.release_temps(&temps);
        true
    }

    /// `d[k] op= v`（キー → 今の値 → 右辺の順・`+` `-` `*`）。当てはまらなければ `false`（何も出さない）。
    pub(super) fn gen_owned_dict_compound(&mut self, object: &Expr, index: &Expr, op: &BinOp, value: &Expr) -> bool {
        let Some(d) = self.owned_dict_of(object).filter(|d| !d.set) else { return false };
        if matches!(index, Expr::Slice { .. }) || !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul) {
            return false;
        }
        let mut temps = Vec::new();
        let key = self.owned_key(&d, index, &mut temps);
        let (bits, b, pos) = self.owned_get_bits(&d, &key);
        let (old, ot) = self.num_from_bits(&bits, d.val);
        let (r, rt) = self.gen_expr(value);
        let (r, rt) = self.unbox_num(&r, rt);
        let (nv, nt) = self.specialize_binop(op, &old, ot, &r, rt);
        let bits = self.owned_val_bits(&nv, nt, d.val);
        self.owned_put_at(&d, &key.raw, &b, &pos, &bits);
        self.release_temps(&temps);
        true
    }

    /// `k in d` / `k not in d`（`d` はポインタで持つ `dict` / `set`・`i1`）。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_owned_dict_in(&mut self, op: &BinOp, left: &Expr, right: &Expr) -> Option<String> {
        if !matches!(op, BinOp::In | BinOp::NotIn) {
            return None;
        }
        let d = self.owned_dict_of(right)?;
        let mut temps = Vec::new();
        let key = self.owned_key(&d, left, &mut temps);
        let (_, pos) = self.owned_find(&d, &key.raw);
        self.release_temps(&temps);
        // -2 はエラーが積まれているとき（答えは使われない）
        let found = self.fresh_reg();
        self.ec(&format!("{found} = icmp sge i64 {pos}, 0"));
        let answer = self.fresh_reg();
        let flip = if matches!(op, BinOp::NotIn) { "true" } else { "false" };
        self.ec(&format!("{answer} = xor i1 {found}, {flip}"));
        Some(answer)
    }

    /// `len(d)`（`d` はポインタで持つ `dict` / `set`）。表から読めなければ（要素のキーのコピーを作らない `set`）実行時の表の `CB_COLL_LEN_AT`。
    /// 当てはまらなければ `None`。
    pub(super) fn gen_owned_dict_len(&mut self, a: &Expr) -> Option<String> {
        let d = self.owned_dict_of(a)?;
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {}", d.al));
        let n = self.fresh_reg();
        let f = if d.set { "@_ar_set_len" } else { "@_ar_dict_len" };
        self.ec(&format!("{n} = call i64 {f}(ptr {b})"));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = icmp sge i64 {n}, 0"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let fast_end = self.cur_blk.clone();
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        let slow = self.call_cb(CB_COLL_LEN_AT, &[format!("ptr {}", d.al), format!("i32 {}", i32::from(d.set))]);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {n}, %{fast_end} ], [ {slow}, %{slow_end} ]"));
        Some(r)
    }

    /// `s.add(k)`（`s` はポインタで持つ `set`）。結果は `None` のハンドル。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_owned_set_add(&mut self, func: &Expr, args: &[CallArg]) -> Option<String> {
        let (Expr::Attr { object, attr, .. }, [CallArg::Positional(a)]) = (func, args) else { return None };
        if attr != "add" {
            return None;
        }
        let d = self.owned_dict_of(object).filter(|d| d.set)?;
        self.gen_owned_set_add_key(&d, a);
        Some("0".to_string()) // `None`
    }

    fn gen_owned_set_add_key(&mut self, d: &OwnedDict, k: &Expr) {
        let mut temps = Vec::new();
        let key = self.owned_key(d, k, &mut temps);
        let [kk, a, n] = key.raw;
        self.call_cb(CB_SET_ADD_AT, &[format!("ptr {}", d.al), kk, a, n]);
        self.release_temps(&temps);
    }
}

/// 生のキー（`raw`: `CB_COLL_FIND_AT` などの 3 引数）と、文字列なら中身の (ポインタ, 長さ `i64`)（外れたときの経路が使う）。
struct OwnedKey {
    raw: [String; 3],
    text: Option<(String, String)>,
}
