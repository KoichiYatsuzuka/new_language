// llvm_codegen/owned_lists.rs — ポインタで持つ数の `list` のローカルと仮引数、数の `list` のスロット（object_memory_plan.md 3-11 の ⅰ〜ⅳ）。
//
// `mut xs: list[float] = [..]` / `mut xs: list[int] = [..]`（要素は展開の無い式・配列の種類は型検査が決めた `F64` / `I64`）の `xs` を、
// アリーナに積まずに作った `list` の持っているポインタで持つ（名前の領域 `%_owN`・3-9 の後始末に載せる）。領域はブロックのポインタを 8 バイトで持つので、
// インスタンスの `list` のスロットと同じ形（スロットのポインタ）として 3-3 の経路（`@_ar_list_push_num` / field 134・136）にそのまま渡せる:
// - 作る: field 148 `alloc_list`（配列の種類・要素の数で空の `list` を確保・インタープリターの状態を使わない）→ 要素を末尾に書く
// - `xs.append(<数>)`: `emit_inline_list_push_num`（容量の内ならその場で書き、外れたら field 134）
// - `len(xs)` / `xs[i]` / `xs[i] = v` / `xs[i] op= v`: `@_ar_list_len_num` / `@_ar_list_get_num` / `@_ar_list_set_num`（`coll_inline.rs`）。タグが
//   違う・借用中・共有中・範囲の外・エラーが積まれていれば、ポインタからハンドルを作って従来の経路（エラーの文面も今までどおり）
// - `for e in xs`: スロットのポインタで入る経路（`emit_num_for_view_at` / `emit_num_for_begin_at`）
// - `return xs` とほかの形で読む所（安全網）: ポインタからハンドル（`CB_OBJ_TO_HANDLE`）
// ポインタが空（作る所でエラーが積まれていた）ならスロットのポインタも空として渡し、従来の経路（エラーが積まれていれば何もしない）へ回る。
//
// 当てはまる変数（[`GenCtx::addr_list_candidates`]）: 関数の中で宣言が 1 つだけの `mut` で、ほかに現れるのが全部上の形のもの。入れ子の
// 関数・`gen`・`async` の本体に現れたら外す。`let` は束縛で凍らせる（書けない・返した値も凍っている）ので外す。
//
// ポインタで受け取る数の `list` の仮引数（3-11 の ⅱ・[`GenCtx::bind_addr_list_params`]）: 注釈が `list[float]` / `list[int]` で、本体に現れるのが
// 全部上の形の仮引数（`let` も `mut` も）は、入口で `CB_HANDLE_OBJ` を 1 回呼んでブロックの借りたポインタを領域 `%_lpN` に入れ、上と同じ経路で操作する。
// ポインタは仮引数のハンドルが関数の終わりまで生かす（手放さない）。外れたときの経路はポインタからハンドルを作らず、仮引数のハンドルをそのまま使う。
// `mut` の仮引数は呼ぶ側と共有するので、呼ぶ側も書き込みと伸びた長さを見る（長さ・領域のポインタは操作のたびにブロックから読む）。
//
// ポインタで渡す（3-11 の ⅲ）: 自由関数の `mut` の数の `list` の仮引数は `GenCtx::addr_params` に注釈（`list[float]` / `list[int]`）として載り、
// `_pre` の `ptr %_bpa{i}` でも受け取る（空でなければ `CB_HANDLE_OBJ` を呼ばない・[`GenCtx::list_param_at`]）。呼ぶ側
// （`gen_addr_call_args`）は、ポインタで持つ `mut` の数の `list` のローカルを、同じ要素の型のその仮引数へ、ブロックのポインタとハンドル 0 で渡す（写さない・
// 共有）。走査（`LScan::allow_pass`）はその形の引数を候補の使い方として数える。ポインタで渡された仮引数はハンドルが 0 なので、読み・書き・長さの
// 外れたときの経路はポインタからハンドルを作り（`AddrList::passed`・経路の中で巻き戻す）、`append` と `for` の入口はスロットのポインタが空でなければそれを使うので
// 仮引数のハンドルのまま（`addr_list_raw_handle`）。
//
// 文字列の `list` のローカル `mut xs: list[str] = [<文字列のリテラル>..]`（3-24 の ⅹⅳ・[`AddrList::is_text`]）も同じ領域で持つ:
// - 作る: 実行時の表の `CB_ALLOC_LIST`（値の配列）→ リテラルを末尾に足す
// - `xs.append(s)`: 領域へ書ける文字列（連結・`str(..)`・ポインタで持つ `str` の名前など）は一時の `str` の領域へ書き、実行時の表の
//   `CB_LIST_PUSH_TEXT` がボックスを `list` へ移す（書けなければ今までの `CB_PUSH_TEXT`）。ほかの値はハンドルで field 135
// - `len(xs)`: 実行時の表の `CB_LIST_LEN`（読めなければ今までの `CB_LEN`）
// - `for s in xs`: スロットのポインタで入る経路（数の `list` と同じ）。添字・引数に渡す形は候補にしない
//
// インスタンスのポインタの配列の空の `list` のローカル `mut xs: list[C] = []`（3-11 の ⅶ・[`AddrList::obj`]）も同じ領域で持つ（操作は
// `obj_lists.rs`）。`list[C]` の仮引数（3-11 の ⅹ）も ⅱ・ⅲ と同じく入口でブロックを取り、`mut` の仮引数はポインタで渡される（`list_param_elem`）。数の配列の経路（添字の読み書き）は通らず、`xs[i]` をそのまま読む形は従来の経路（領域のブロックからハンドルを作る）。
//
// 数の `list` のスロット（3-11 の ⅳ・[`ListAt::Field`]）: `len(x.f)` / `x.f[i]` / `x.f[i] = v` / `x.f[i] op= v`（`x` は名前・`f` は型の決まったスロットを持つ
// クラスの `list[float]` / `list[int]` のスロット・添字は何も起こさない `int` の式・書く値は要素と同じ種類の数）は、スロットのポインタ（3-1 の ⅴ の ①・
// `gen_ref_slot_read_saving`）を上と同じインラインの関数へ渡す。スロットが空（初期化のフラグが無い・ブロックが取れない）なら今までの読み出しの `x.f` の
// ハンドルで従来の経路（読んだ値は使い終えたら巻き戻す）、ほかの外れたときの経路はスロットのブロックのポインタからハンドルを作る（借りたポインタ）。添字の評価は
// スロットのポインタを得た後なので、何かを起こしうる添字（呼び出し）は従来の経路（`slot_list_index_ok`）。

use crate::ast::{CallArg, Expr, Param, SeqEntry, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use std::collections::{HashMap, HashSet};
use super::*;
use super::owned::ObjTy;

/// ポインタで持つ数の `list` 1 つ（[`GenCtx::addr_lists`] の値）。
///
/// - `al`: ブロックのポインタの領域（ローカルは持っているポインタの `%_owN`、仮引数は借りたポインタの `%_lpN`）
/// - `elem`: 要素の型（`Int` / `Float`）
/// - `param`: 仮引数なら、そのハンドルを入れた変数の領域（外れたときの経路はこのハンドルを使う・3-11 の ⅱ）。ローカルは `None`（外れたときの経路は
///   ポインタからハンドルを作る）
#[derive(Clone, Debug)]
pub(super) struct AddrList {
    pub(super) al: String,
    pub(super) elem: Ty,
    pub(super) param: Option<String>,
    /// 呼ぶ側がポインタで渡しうる仮引数か（そのときハンドルは 0 でありうる・外れたときの経路はポインタからハンドルを作る・3-11 の ⅲ）
    pub(super) passed: bool,
    /// インスタンスのポインタの配列（`list[C]`・3-11 の ⅶ）なら要素のクラス `C`（`elem` は `Handle`）。数の配列は `None`
    pub(super) obj: Option<String>,
}

impl AddrList {
    /// 要素の型（ポインタの種類の番号と、外れたときの経路でハンドルを作るときに使う）。
    fn elem_type(&self) -> crate::type_check::InferredType {
        use crate::type_check::InferredType as T;
        match (&self.obj, self.elem) {
            (Some(c), _) => T::NamedInstance(c.clone()),
            (None, Ty::Float) => T::Float,
            (None, Ty::Int) => T::Int,
            (None, _) => T::Str,
        }
    }

    /// 文字列の `list`（3-24 の ⅹⅳ）か。要素の型が `Handle` でインスタンスの配列でないもの（数の配列は `Int` / `Float`、インスタンスの
    /// 並びは `obj` を持つ）。
    pub(super) fn is_text(&self) -> bool {
        self.elem == Ty::Handle && self.obj.is_none()
    }

    /// 数の配列（`list[int]` / `list[float]`）か。
    fn is_num(&self) -> bool {
        self.obj.is_none() && !self.is_text()
    }
}

/// 長さ・読み・書きの相手の `list`（スロットのポインタと外れたときの経路のハンドルの出どころ）。
///
/// - `Local`: ポインタで持つ数の `list` のローカル・仮引数（3-11 の ⅰ〜ⅲ）。スロットのポインタは領域（ブロックが空なら空）
/// - `Field`: インスタンスの数の `list` のスロット `x.f`（3-11 の ⅳ）。`slot` はスロットのポインタ（空なら今までの読み出しの `x.f` のハンドル `lh`）
#[derive(Clone, Debug)]
pub(super) enum ListAt {
    Local(AddrList),
    Field { slot: String, lh: String, elem: Ty },
}

impl ListAt {
    fn elem(&self) -> Ty {
        match self {
            ListAt::Local(l) => l.elem,
            ListAt::Field { elem, .. } => *elem,
        }
    }
}

/// 本体の走査（[`GenCtx::addr_list_candidates`] の材料）。
#[derive(Default)]
struct LScan {
    decls: HashMap<String, usize>,
    /// 候補の宣言 → (初期化式のポインタ, 要素の型, インスタンスの配列なら注釈の要素の型の名前)
    cands: HashMap<String, (usize, Ty, Option<String>)>,
    /// 上の形のほかに現れた名前
    bad: HashSet<String>,
    /// 名前の呼び出し `f(.., xs, ..)`（位置引数だけ）の素の名前の引数を覚えるか（ローカルの候補の走査だけ・3-11 の ⅲ）。覚えない走査では
    /// 引数の名前は `bad`
    allow_pass: bool,
    /// 上の引数 → (名前, 呼ぶ名前, 位置, 引数の数)。ポインタで受け取る `mut` の仮引数への引数なら外さない
    args: Vec<(String, String, usize, usize)>,
    /// 添字で読み書きした名前（文字列の `list` の候補にしない・3-24 の ⅹⅳ）
    subs: HashSet<String>,
}

fn lscan_stmts(body: &[Stmt], nested: bool, s: &mut LScan) {
    for st in body {
        lscan_stmt(st, nested, s);
    }
}

/// 配列の種類から要素の型（数の配列だけ）。
fn elem_of(kind: crate::ast::ListElemKind) -> Option<Ty> {
    match kind {
        crate::ast::ListElemKind::F64 => Some(Ty::Float),
        crate::ast::ListElemKind::I64 => Some(Ty::Int),
        _ => None,
    }
}

fn lscan_stmt(stmt: &Stmt, nested: bool, s: &mut LScan) {
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
    match stmt {
        Stmt::Mut(name, Some(ann), e @ Expr::List(items, kind), _) if !nested => {
            if let (Some(t), true) = (elem_of(kind.get()), items.iter().all(|i| matches!(i, SeqEntry::Item(_)))) {
                s.cands.insert(name.clone(), (e as *const Expr as usize, t, None));
            }
            // 文字列の `list`（3-24 の ⅹⅳ・要素の型 `Handle` でクラスなし）: 要素は文字列のリテラルだけ
            if kind.get() == crate::ast::ListElemKind::Val
                && ann.trim() == "list[str]"
                && items.iter().all(|i| matches!(i, SeqEntry::Item(Expr::Str(_))))
            {
                s.cands.insert(name.clone(), (e as *const Expr as usize, Ty::Handle, None));
            }
            // インスタンスのポインタの配列の空の `list`（3-11 の ⅶ）。要素のクラスは注釈から（候補にするかは後でクラスを見て決める）
            if kind.get() == crate::ast::ListElemKind::Obj && items.is_empty() {
                if let Some(c) = ann.trim().strip_prefix("list[").and_then(|r| r.strip_suffix(']')) {
                    s.cands.insert(name.clone(), (e as *const Expr as usize, Ty::Handle, Some(c.trim().to_string())));
                }
            }
            for i in items {
                lscan_expr(i.expr(), nested, s);
            }
            return;
        }
        // `xs[i] = v` / `xs[i] op= v`
        Stmt::AttrAssign { target: Expr::Subscript { object, index, .. }, value, .. }
        | Stmt::AttrCompoundAssign { target: Expr::Subscript { object, index, .. }, value, .. }
            if !nested && ident_name(object).is_some() && !matches!(**index, Expr::Slice { .. }) =>
        {
            s.subs.insert(ident_name(object).unwrap_or_default().to_string());
            lscan_expr(index, nested, s);
            lscan_expr(value, nested, s);
            return;
        }
        Stmt::For { iter, body, .. } if !nested && ident_name(iter).is_some() => {
            lscan_stmts(body, nested, s);
            return;
        }
        Stmt::Return(Some(e), _) if !nested && ident_name(e).is_some() => return,
        _ => {}
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => lscan_expr(e, nested, s),
        StmtPart::Control(b) => lscan_stmts(b, nested, s),
        StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
        StmtPart::TargetName(n) => {
            s.bad.insert(n.to_string());
        }
        StmtPart::FnBody { params, body } => {
            for p in params {
                *s.decls.entry(p.name.clone()).or_default() += 1;
            }
            lscan_stmts(body, true, s);
        }
        StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => lscan_stmts(b, true, s),
        StmtPart::ModuleBody(_) => {}
    });
}

fn lscan_expr(expr: &Expr, nested: bool, s: &mut LScan) {
    match expr {
        // `xs.append(v)`
        Expr::Call { func, args, .. } if !nested => {
            if let Expr::Attr { object, attr, .. } = &**func {
                if ident_name(object).is_some() && attr == "append" && matches!(args.as_slice(), [CallArg::Positional(_)]) {
                    lscan_expr(args[0].expr(), nested, s);
                    return;
                }
            }
            // `len(xs)`
            if ident_name(func) == Some("len") && matches!(args.as_slice(), [CallArg::Positional(a)] if ident_name(a).is_some()) {
                return;
            }
            // `f(.., xs, ..)`（3-11 の ⅲ）: 素の名前の引数は覚えておき、外すかは後で呼ぶ先の仮引数で決める
            if let Some(callee) = ident_name(func).filter(|_| s.allow_pass) {
                if args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
                    s.bad.insert(callee.to_string());
                    for (i, a) in args.iter().enumerate() {
                        match ident_name(a.expr()) {
                            Some(n) => s.args.push((n.to_string(), callee.to_string(), i, args.len())),
                            None => lscan_expr(a.expr(), nested, s),
                        }
                    }
                    return;
                }
            }
        }
        // `xs[i]`
        Expr::Subscript { object, index, .. } if !nested && ident_name(object).is_some() && !matches!(**index, Expr::Slice { .. }) => {
            s.subs.insert(ident_name(object).unwrap_or_default().to_string());
            lscan_expr(index, nested, s);
            return;
        }
        e if ident_name(e).is_some() => {
            s.bad.insert(ident_name(e).unwrap_or_default().to_string());
            return;
        }
        _ => {}
    }
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => lscan_expr(e, nested, s),
        SubPart::Body(b) => lscan_stmts(b, nested, s),
        SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
    });
}

impl<'a> GenCtx<'a> {
    /// 関数（仮引数 `params`・本体 `body`）の中でポインタで持てる数の `list` のローカル → (初期化式のポインタ, 要素の型)（このファイルの先頭の条件）。
    /// ⚠ `xs.append` / `len(xs)` / `xs[i]` の形は名前だけを見るので、候補でない名前（インスタンスなど）にも当てはまるが、候補は数の `list` の
    /// 宣言から始めるので関係しない。
    pub(super) fn addr_list_candidates(&self, params: &[Param], body: &[Stmt]) -> HashMap<String, (usize, Ty, Option<String>)> {
        let mut s = LScan { allow_pass: true, ..LScan::default() };
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        lscan_stmts(body, false, &mut s);
        let mut out = s.cands.clone();
        out.retain(|n, (_, elem, obj)| {
            s.decls.get(n) == Some(&1)
                && !s.bad.contains(n)
                // インスタンスの配列は、要素がこのモジュールのポインタで読めるクラスのとき（3-11 の ⅶ）
                && obj.as_deref().is_none_or(|c| self.annotations.is_arrow_class(c) && self.has_direct_table(c))
                // 文字列の `list`（3-24 の ⅹⅳ）は添字で読み書きせず、引数に渡さない
                && (*elem != Ty::Handle || obj.is_some() || (!s.subs.contains(n) && !s.args.iter().any(|(a, ..)| a == n)))
                // 引数に渡すのは、同じ要素の型の `list` をポインタで受け取る `mut` の仮引数へだけ（共有・3-11 の ⅲ）
                // ほかに、このモジュールのクラスの生成の引数へ（借りたブロックのポインタのまま渡し、格納が写す・3-7 の ③）
                && s.args.iter().filter(|(a, ..)| a == n).all(|(_, callee, i, k)| {
                    !s.decls.contains_key(callee)
                        && ((self.list_param_at(callee, *i) == Some((*elem, obj.clone())) && self.direct_callee(callee, *k, false))
                            || self.is_module_construct(callee))
                })
        });
        out
    }

    /// 自由関数 `callee` の位置 `i` の仮引数が、ポインタで受け取る `list` の `mut` 仮引数なら、その (要素の型, インスタンスの配列なら要素の
    /// クラス)（3-11 の ⅲ・ⅹ）。
    pub(super) fn list_param_at(&self, callee: &str, i: usize) -> Option<(Ty, Option<String>)> {
        if !self.mut_addr_params.contains(&(callee.to_string(), i)) {
            return None;
        }
        self.list_param_elem(self.addr_params.get(callee)?.get(i)?.as_deref()?)
    }

    /// ポインタで受け取れる `list` の仮引数の注釈 `ann` の (要素の型, インスタンスの配列なら要素のクラス): `list[float]` / `list[int]`（3-11 の ⅱ）と、
    /// `list[C]`（`C` はポインタで読める表を持つこのモジュールのクラス・3-11 の ⅹ）。
    fn list_param_elem(&self, ann: &str) -> Option<(Ty, Option<String>)> {
        match ann {
            "list[float]" => Some((Ty::Float, None)),
            "list[int]" => Some((Ty::Int, None)),
            a => {
                let c = a.strip_prefix("list[")?.strip_suffix(']')?.trim();
                (self.annotations.is_arrow_class(c) && self.has_direct_table(c)).then(|| (Ty::Handle, Some(c.to_string())))
            }
        }
    }

    /// `mut name = expr` をポインタで持つ数の `list` として出す（当てはまらなければ `false`・何も出さない）。
    pub(super) fn gen_addr_list_decl(&mut self, name: &str, expr: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some((key, elem, obj)) = self.addr_list_cands.get(name).cloned() else { return false };
        if key != expr as *const Expr as usize {
            return false;
        }
        let Expr::List(items, kind) = expr else { return false };
        // 文字列の `list`（3-24 の ⅹⅳ）: 値の配列を作り、リテラルを末尾に足す（リテラルの評価は何も起こさない）
        if elem == Ty::Handle && obj.is_none() {
            let blk = self.call_list_new(kind.get(), items.len().max(4));
            let al = self.new_owned_slot(name, ObjTy::List(crate::type_check::InferredType::Str));
            self.ec(&format!("store ptr {blk}, ptr {al}"));
            let l = AddrList { al, elem, param: None, passed: false, obj: None };
            self.addr_lists.insert(name.to_string(), l.clone());
            for i in items {
                self.gen_addr_text_list_append(&l, i.expr());
            }
            return true;
        }
        // 要素を先に評価する（VM と同じく、要素の後に `list` を作る）
        let vals: Vec<String> = items
            .iter()
            .map(|i| {
                let (v, vt) = self.gen_expr(i.expr());
                self.num_bits(&v, vt, elem)
            })
            .collect();
        let cap = vals.len().max(4);
        // 数の配列は生成コードの `@_ar_list_new` が exe の確保の関数で作る（3-23 の ⅴ）
        let blk = self.call_list_new(kind.get(), cap);
        let l = AddrList { al: String::new(), elem, param: None, passed: false, obj };
        let al = self.new_owned_slot(name, ObjTy::List(l.elem_type()));
        self.ec(&format!("store ptr {blk}, ptr {al}"));
        self.addr_lists.insert(name.to_string(), AddrList { al: al.clone(), ..l });
        for bits in vals {
            let slot = self.addr_list_slot(&al);
            self.emit_inline_list_push_num(&slot, "0", &bits, elem == Ty::Float);
        }
        true
    }

    /// 数の値 `v` を要素の型 `elem` の配列に書く `i64` の bit にする（`float` は `double` の bit・`int` はそのまま）。
    fn num_bits(&mut self, v: &str, vt: Ty, elem: Ty) -> String {
        match elem {
            Ty::Float => {
                let f = self.to_f64(v, vt);
                let b = self.fresh_reg();
                self.ec(&format!("{b} = bitcast double {f} to i64"));
                b
            }
            _ => self.to_i64(v, vt),
        }
    }

    /// ポインタで持つ `list` の領域 `al` を、3-3 の経路へ渡すスロットのポインタにする: ブロックのポインタが空なら空（従来の経路へ回る）、ほかは領域そのもの。
    pub(super) fn addr_list_slot(&mut self, al: &str) -> String {
        let (b, isnull, sel) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{b} = load ptr, ptr {al}"));
        self.ec(&format!("{isnull} = icmp eq ptr {b}, null"));
        self.ec(&format!("{sel} = select i1 {isnull}, ptr null, ptr {al}"));
        sel
    }

    /// `e` がポインタで持つ数の `list` の名前なら、その表の値。
    pub(super) fn addr_list_of(&self, e: &Expr) -> Option<AddrList> {
        self.addr_lists.get(ident_name(e)?).cloned()
    }

    /// ポインタで持つ `list` のハンドル（安全網・外れたときの経路）: 仮引数ならそのハンドル。ローカルはブロックのポインタが空でなければアリーナへ積む（空なら
    /// ハンドル 0）。
    pub(super) fn addr_list_handle(&mut self, l: &AddrList) -> String {
        if let Some(var) = &l.param {
            let h = self.fresh_reg();
            self.ec(&format!("{h} = load i64, ptr {var}"));
            if !l.passed {
                return h;
            }
            // ポインタで渡されたなら（ハンドルが 0）、ブロックのポインタからハンドルを作る
            let (z, b, sel) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{z} = icmp eq i64 {h}, 0"));
            self.ec(&format!("{b} = load ptr, ptr {}", l.al));
            self.ec(&format!("{sel} = select i1 {z}, ptr {b}, ptr null"));
            let a = super::owned::Addr { reg: sel, own: super::owned::Own::Borrowed, obj: ObjTy::List(l.elem_type()), nullable: true };
            return self.addr_to_handle(&a, &h);
        }
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {}", l.al));
        self.addr_list_block_handle(&b, l)
    }

    /// ポインタで持つ `list` のローカル `l` のブロックのポインタ `b`（読んだ値・空でありうる）のハンドル（空ならハンドル 0）。
    pub(super) fn addr_list_block_handle(&mut self, b: &str, l: &AddrList) -> String {
        let a = super::owned::Addr { reg: b.to_string(), own: super::owned::Own::Borrowed, obj: ObjTy::List(l.elem_type()), nullable: true };
        self.addr_to_handle(&a, "0")
    }

    /// 生成 `func(args)` の引数 `e` をポインタで渡せるなら（3-7 の ③）、ポインタで持つ `list` のローカルのブロックのポインタを読んだレジスタ（`ptr`・空で
    /// ありうる・`addr_list_vals` に載せる）。渡せるのは、仮引数でないポインタで持つ `list` のローカル（数の配列もインスタンスの配列も）。
    /// 受けるのは [`Self::spill_args_by_addr`]（種類 3）で、ほかの経路は [`Self::spill_args`] がハンドルへ直す。
    pub(super) fn addr_list_construct_arg(&mut self, e: &Expr) -> Option<(String, Ty)> {
        if self.terminated || self.typed_mode || self.blk_mode {
            return None;
        }
        let l = self.addr_list_of(e).filter(|l| l.param.is_none())?;
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {}", l.al));
        self.addr_list_vals.insert(b.clone(), l);
        Some((b, Ty::Handle))
    }

    /// `name(..)`（位置引数だけ）が、生成コードがクラスの生成として出す呼び出しか（`gen_call` の `construct`・3-7 の ③）。
    pub(super) fn is_module_construct(&self, name: &str) -> bool {
        self.all_class_fields.contains_key(name)
            && !self.locals.contains_key(name)
            && !self.fn_param_trampolines.contains_key(name)
            && !crate::vm::compiler::VM_BUILTIN_NAMES.contains(&name)
    }

    /// `xs.append(v)`（`xs` はポインタで持つ数の `list`）を出す。当てはまらなければ `None`（何も出さない）。
    pub(super) fn gen_addr_list_append(&mut self, func: &Expr, args: &[CallArg]) -> Option<String> {
        let Expr::Attr { object, attr, .. } = func else { return None };
        let l = self.addr_list_of(object).filter(|_| attr == "append")?;
        let [CallArg::Positional(a)] = args else { return None };
        if let Some(class) = l.obj.clone() {
            return Some(self.gen_addr_obj_list_append(&l, &class, a));
        }
        if l.is_text() {
            self.gen_addr_text_list_append(&l, a);
            return Some("0".to_string());
        }
        let (v, vt) = self.gen_expr(a);
        let bits = self.num_bits(&v, vt, l.elem);
        let slot = self.addr_list_slot(&l.al);
        // スロットのポインタが空なら、仮引数はそのハンドルで従来の経路（ローカルはエラーが積まれているので何もしない）
        let h = self.addr_list_raw_handle(&l);
        self.emit_inline_list_push_num(&slot, &h, &bits, l.elem == Ty::Float);
        Some("0".to_string())
    }

    /// `len(xs)` の `xs` がポインタで持つ数の `list` なら、長さ（`i64`）を出す。
    pub(super) fn gen_addr_list_len(&mut self, a: &Expr) -> Option<String> {
        let l = self.addr_list_of(a)?;
        if l.obj.is_some() {
            let slot = self.addr_list_slot(&l.al);
            return Some(self.emit_obj_list_len(&slot, |s| s.addr_list_handle(&l)));
        }
        if l.is_text() {
            return Some(self.emit_text_list_len(&l));
        }
        Some(self.emit_list_len_at(&ListAt::Local(l)))
    }

    /// `xs.append(a)`（`xs` はポインタで持つ文字列の `list` のローカル `l`・3-24 の ⅹⅳ）。領域へ書ける文字列（[`Self::str_slot_friendly`]）か
    /// ポインタで持つ `str` の名前なら、一時の `str` の領域へ書いて（名前は参照を 1 つ足して写す）実行時の表の `CB_LIST_PUSH_TEXT` でボックスを移す。
    /// ブロックが空（作る所でエラーが積まれていた）か `list` を書けなければ、今までの `CB_PUSH_TEXT`（`list` のハンドルはブロックから作る）。ほかの値は
    /// ハンドルにして、領域をスロットのポインタとして field 135。
    pub(super) fn gen_addr_text_list_append(&mut self, l: &AddrList, a: &Expr) {
        let held = self.str_slot_of(a);
        if held.is_none() && !self.str_slot_friendly(a) {
            let (v, vt) = self.gen_expr(a);
            let h = self.to_handle(&v, vt);
            let fresh = if self.built_regs.contains(&h) { 2 } else { i32::from(self.fresh_regs.contains(&h)) };
            let slot = self.addr_list_slot(&l.al);
            self.call_cb(CB_LIST_PUSH_AT, &[format!("ptr {slot}"), "i64 0".to_string(), format!("i64 {h}"), format!("i32 {fresh}")]);
            return;
        }
        let tmp = format!("%_pt{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{tmp} = alloca ptr, align 8"));
        self.ea(&format!("store ptr null, ptr {tmp}"));
        match held {
            Some(src) => self.emit_str_slot_copy(&tmp, &src),
            None => self.emit_str_into(&tmp, None, a),
        }
        let slot = self.addr_list_slot(&l.al);
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {slot}, null"));
        let (b_try, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&isnull, &b_slow, &b_try);
        self.start_block(&b_try);
        let r = self.call_cb(CB_LIST_PUSH_TEXT, &[format!("ptr {slot}"), format!("ptr {tmp}")]);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = icmp ne i32 {r}, 0"));
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        let lh = self.addr_list_handle(l);
        self.call_cb(CB_PUSH_TEXT, &[format!("i64 {lh}"), format!("ptr {tmp}"), "i32 1".to_string()]);
        self.end_fallback_region(region);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// `len(xs)`（`xs` はポインタで持つ文字列の `list` のローカル `l`・3-24 の ⅹⅳ）: 実行時の表の `CB_LIST_LEN`。読めなければ（-1）、ブロックから作った
    /// ハンドルで今までの `CB_LEN`。
    fn emit_text_list_len(&mut self, l: &AddrList) -> String {
        let slot = self.addr_list_slot(&l.al);
        let n = self.call_cb(CB_LIST_LEN, &[format!("ptr {slot}")]);
        let neg = self.fresh_reg();
        self.ec(&format!("{neg} = icmp slt i64 {n}, 0"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&neg, &b_slow, &b_done);
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        let h = self.addr_list_handle(l);
        let slow = self.call_cb(CB_LEN, &[format!("i64 {h}")]);
        self.end_fallback_region(region);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {n}, %{from} ], [ {slow}, %{slow_end} ]"));
        r
    }

    /// `len(x.f)`（`x.f` は数の `list` のスロット・[`Self::slot_num_list`]）なら、スロットのポインタで長さ（`i64`）を出す（3-11 の ⅳ）。
    pub(super) fn gen_slot_list_len(&mut self, a: &Expr) -> Option<String> {
        let elem = self.slot_num_list(a)?;
        let (slot, lh, miss) = self.gen_ref_slot_read_saving(a, crate::interpreter::value::SlotKind::List)?;
        let r = self.emit_list_len_at(&ListAt::Field { slot: slot.clone(), lh, elem });
        self.rewind_slot_miss(&slot, miss);
        Some(r)
    }

    /// `at` の長さ。タグが違う・スロットのポインタが空なら、外れたときの経路のハンドルで `CB_LEN`。
    fn emit_list_len_at(&mut self, at: &ListAt) -> String {
        let tag = list_tag(at.elem());
        let slot = self.list_at_slot(at);
        let n = self.fresh_reg();
        self.ec(&format!("{n} = call i64 @_ar_list_len_num(ptr {slot}, i64 {tag})"));
        let neg = self.fresh_reg();
        self.ec(&format!("{neg} = icmp slt i64 {n}, 0"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&neg, &b_slow, &b_done);
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        let h = self.list_at_handle(at);
        let slow = self.call_cb(CB_LEN, &[format!("i64 {h}")]);
        self.end_fallback_region(region);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {n}, %{from} ], [ {slow}, %{slow_end} ]"));
        r
    }

    /// `xs[i]`（`xs` はポインタで持つ数の `list`）を出す。値は要素の型の数。
    pub(super) fn gen_addr_list_get(&mut self, e: &Expr) -> Option<(String, Ty)> {
        let Expr::Subscript { object, index, .. } = e else { return None };
        let l = self.addr_list_of(object).filter(|l| l.is_num())?;
        if matches!(**index, Expr::Slice { .. }) {
            return None;
        }
        let (iv, it) = self.gen_expr(index);
        let idx = self.to_i64(&iv, it);
        Some(self.emit_list_get_at(&ListAt::Local(l), &idx))
    }

    /// `x.f[i]`（`x.f` は数の `list` のスロット・`i` は何も起こさない `int` の式）をスロットのポインタで読む（3-11 の ⅳ）。VM と同じ順: 容器 → 添字。
    pub(super) fn gen_slot_list_get(&mut self, e: &Expr) -> Option<(String, Ty)> {
        let Expr::Subscript { object, index, .. } = e else { return None };
        let elem = self.slot_num_list(object)?;
        if !self.slot_list_index_ok(index) || self.sound_num(e) != Some(elem) {
            return None;
        }
        let (slot, lh, miss) = self.gen_ref_slot_read_saving(object, crate::interpreter::value::SlotKind::List)?;
        let (iv, it) = self.gen_expr(index);
        let idx = self.to_i64(&iv, it);
        let r = self.emit_list_get_at(&ListAt::Field { slot: slot.clone(), lh, elem }, &idx);
        self.rewind_slot_miss(&slot, miss);
        Some(r)
    }

    /// ポインタで持つ `list` `l` の添字 `idx`（`i64`）の要素を読む。外れたらポインタからハンドルを作って `CB_SUBSCRIPT_NUM`（範囲の外の `IndexError`
    /// などは今までどおり）。
    fn emit_list_get_at(&mut self, at: &ListAt, idx: &str) -> (String, Ty) {
        let elem = at.elem();
        let tag = list_tag(elem);
        let out = format!("%_lgo{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{out} = alloca i64, align 8"));
        let pf = self.pending_flag_ptr();
        let slot = self.list_at_slot(at);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_list_get_num(ptr {slot}, i64 {idx}, i64 {tag}, ptr {out}, ptr {pf})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        let h = self.list_at_handle(at);
        let bits = self.call_cb(CB_SUBSCRIPT_NUM, &[
            format!("i64 {h}"), format!("i64 {idx}"), "i32 0".to_string(), format!("i32 {}", super::num::kind_of(elem)),
        ]);
        self.ec(&format!("store i64 {bits}, ptr {out}"));
        self.end_fallback_region(region);
        self.br(&b_done);
        self.start_block(&b_done);
        let bits = self.fresh_reg();
        self.ec(&format!("{bits} = load i64, ptr {out}"));
        self.num_from_bits(&bits, elem)
    }

    /// ポインタで持つ `list` `l` の添字 `idx` へ数 `v`（型 `vt`）を書く。外れたらポインタからハンドルを作って今までの格納（`CB_SET_ITEM`）。
    fn emit_list_set_at(&mut self, at: &ListAt, idx: &str, v: &str, vt: Ty) {
        let elem = at.elem();
        let tag = list_tag(elem);
        let bits = self.num_bits(v, vt, elem);
        let pf = self.pending_flag_ptr();
        let slot = self.list_at_slot(at);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_list_set_num(ptr {slot}, i64 {idx}, i64 {bits}, i64 {tag}, ptr {pf})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        let h = self.list_at_handle(at);
        let kind = if elem == Ty::Float { 2 } else { 1 };
        self.call_cb(CB_SET_ITEM, &[
            format!("i64 {h}"), "i32 0".to_string(), format!("i64 {idx}"), "i64 0".to_string(), format!("i32 {kind}"), format!("i64 {bits}"),
        ]);
        self.end_fallback_region(region);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// `xs[i] = v`（`xs` はポインタで持つ数の `list`）を出す（VM と同じ順: 値 → 容器 → 添字）。当てはまらなければ `false`。
    pub(super) fn gen_addr_list_assign(&mut self, object: &Expr, index: &Expr, value: &Expr) -> bool {
        let Some(l) = self.addr_list_of(object).filter(|l| l.is_num()) else { return false };
        if matches!(index, Expr::Slice { .. }) {
            return false;
        }
        let (v, vt) = self.gen_expr(value);
        let (iv, it) = self.gen_expr(index);
        let idx = self.to_i64(&iv, it);
        self.emit_list_set_at(&ListAt::Local(l), &idx, &v, vt);
        true
    }

    /// `x.f[i] = v`（値 `v` は評価済みで、型 `vt` が要素の型と同じ数・`x.f` は数の `list` のスロット・`i` は何も起こさない `int` の式）をスロットのポインタで
    /// 書く（3-11 の ⅳ）。VM と同じ順: 値 → 容器 → 添字。当てはまらなければ何も出さずに `false`。
    pub(super) fn gen_slot_list_set(&mut self, object: &Expr, index: &Expr, v: &str, vt: Ty) -> bool {
        let Some(elem) = self.slot_num_list(object).filter(|&t| t == vt) else { return false };
        if !self.slot_list_index_ok(index) {
            return false;
        }
        let Some((slot, lh, miss)) = self.gen_ref_slot_read_saving(object, crate::interpreter::value::SlotKind::List) else {
            return false;
        };
        let (iv, it) = self.gen_expr(index);
        let idx = self.to_i64(&iv, it);
        self.emit_list_set_at(&ListAt::Field { slot: slot.clone(), lh, elem }, &idx, v, vt);
        self.rewind_slot_miss(&slot, miss);
        true
    }

    /// `xs[i] op= v`（`xs` はポインタで持つ数の `list`）を出す（VM と同じ順: 右辺 → 容器・添字を 1 回 → 読み → 演算 → 書き）。
    pub(super) fn gen_addr_list_compound(&mut self, object: &Expr, index: &Expr, op: &crate::ast::BinOp, value: &Expr) -> bool {
        let Some(l) = self.addr_list_of(object).filter(|l| l.is_num()) else { return false };
        if matches!(index, Expr::Slice { .. }) {
            return false;
        }
        let (rv, rt) = self.gen_expr(value);
        let (iv, it) = self.gen_expr(index);
        let idx = self.to_i64(&iv, it);
        let at = ListAt::Local(l);
        let (old, ot) = self.emit_list_get_at(&at, &idx);
        let (res, rest) = self.specialize_binop(op, &old, ot, &rv, rt);
        self.emit_list_set_at(&at, &idx, &res, rest);
        true
    }

    /// `x.f[i] op= v`（右辺 `rv` は評価済み・`x.f` は数の `list` のスロット・`i` は何も起こさない `int` の式・演算の結果が要素と同じ種類）をスロットの
    /// ポインタで読んで書く（3-11 の ⅳ）。VM と同じ順: 右辺 → 容器・添字を 1 回 → 読み → 演算 → 書き。当てはまらなければ何も出さずに `false`。
    pub(super) fn gen_slot_list_compound(&mut self, object: &Expr, index: &Expr, op: &crate::ast::BinOp, rv: &str, rt: Ty) -> bool {
        use crate::ast::BinOp as B;
        let Some(elem) = self.slot_num_list(object) else { return false };
        // 結果が要素と同じ種類の演算だけ（`fused_item_kind` と同じ規則）
        let keeps = match elem {
            Ty::Int => rt == Ty::Int && matches!(op, B::Add | B::Sub | B::Mul | B::FloorDiv | B::Mod),
            _ => matches!(rt, Ty::Int | Ty::Float) && matches!(op, B::Add | B::Sub | B::Mul | B::Div),
        };
        if !keeps || !self.slot_list_index_ok(index) {
            return false;
        }
        let Some((slot, lh, miss)) = self.gen_ref_slot_read_saving(object, crate::interpreter::value::SlotKind::List) else {
            return false;
        };
        let (iv, it) = self.gen_expr(index);
        let idx = self.to_i64(&iv, it);
        let at = ListAt::Field { slot: slot.clone(), lh, elem };
        let (old, ot) = self.emit_list_get_at(&at, &idx);
        let (res, rest) = self.specialize_binop(op, &old, ot, rv, rt);
        debug_assert_eq!(rest, elem, "only operations that keep the element's type");
        self.emit_list_set_at(&at, &idx, &res, rest);
        self.rewind_slot_miss(&slot, miss);
        true
    }

    /// `x.f` が数の `list` のスロット（3-11 の ⅳ）なら要素の型: `x` は名前で、型の決まったこのモジュールのスロットを持つクラスの `list` のスロット `f`
    /// （[`Self::ref_slot_field`]）、静的な型が `list[float]` / `list[int]`。[`Self::gen_ref_slot_read`] と同じ前提（ポインタで呼ぶ変種の本体・
    /// Python のオブジェクトの属性は外す）。コードは出さない。
    ///
    /// 例: `class B: mut items: list[int]` の `len(self.items)` の `self.items` は `Int`
    fn slot_num_list(&self, e: &Expr) -> Option<Ty> {
        use crate::type_check::InferredType as T;
        match self.slot_list_elem(e)? {
            T::Int => Some(Ty::Int),
            T::Float => Some(Ty::Float),
            _ => None,
        }
    }

    /// `x.f` が `list` のスロット（`x` は名前か `y.c` で、型の決まったスロットを持つクラス・[`Self::ref_slot_field`]）なら、静的な要素の型。
    /// [`Self::gen_ref_slot_read`] と同じ前提（ポインタで呼ぶ変種の本体・Python のオブジェクトの属性は外す）。コードは出さない。
    pub(super) fn slot_list_elem(&self, e: &Expr) -> Option<crate::type_check::InferredType> {
        use crate::type_check::InferredType as T;
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() {
            return None;
        }
        let Expr::Attr { object, attr, node_id, .. } = e else { return None };
        if self.annotations.py_read(*node_id).is_some() {
            return None;
        }
        let class = self.receiver_class(object)?.class;
        self.ref_slot_field(&class, attr, crate::interpreter::value::SlotKind::List)?;
        // レシーバは名前か、その子のインスタンスのスロット（3-24 の ⅶ）
        if !self.slot_read_receiver(object, &class) {
            return None;
        }
        let T::ListOf(t) = self.static_type(e)? else { return None };
        Some((**t).clone())
    }

    /// スロットの `list` の添字として、スロットのポインタを得た後で評価してよいか: 何も起こさず（利用者のコードを動かさずスロットが変わらない）、静的な型が `int`。
    pub(super) fn slot_list_index_ok(&self, index: &Expr) -> bool {
        !matches!(index, Expr::Slice { .. }) && self.effect_free_value(index) && self.int_index(index)
    }

    /// 添字の式の型が `int` と分かるか: `int` のリテラル・型検査が `int` とした式・`int` のローカル、その符号反転と `+` / `-` / `*`。
    fn int_index(&self, e: &Expr) -> bool {
        use crate::ast::{BinOp as B, UnaryOp as U};
        match e {
            Expr::Int(_) => true,
            Expr::UnaryOp { op: U::Neg, operand, .. } => self.int_index(operand),
            Expr::BinOp { op: B::Add | B::Sub | B::Mul, left, right, .. } => self.int_index(left) && self.int_index(right),
            e if matches!(self.static_type(e), Some(crate::type_check::InferredType::Int)) => true,
            e => ident_name(e).is_some_and(|n| self.locals.get(n).is_some_and(|(_, t)| *t == Ty::Int)),
        }
    }

    /// `at` のスロットのポインタ（空なら従来の経路へ回る）。
    fn list_at_slot(&mut self, at: &ListAt) -> String {
        match at {
            ListAt::Local(l) => self.addr_list_slot(&l.al),
            ListAt::Field { slot, .. } => slot.clone(),
        }
    }

    /// `at` の外れたときの経路のハンドル: ローカルは [`Self::addr_list_handle`]。スロットは、スロットのポインタが空なら今までの読み出しのハンドル、ほかはスロットの
    /// ブロックのポインタからハンドルを作る（借りたポインタ・スロットが生かす）。
    fn list_at_handle(&mut self, at: &ListAt) -> String {
        match at {
            ListAt::Local(l) => self.addr_list_handle(l),
            ListAt::Field { slot, lh, elem } => {
                let elem_t = if *elem == Ty::Float { crate::type_check::InferredType::Float } else { crate::type_check::InferredType::Int };
                let (slot, lh) = (slot.clone(), lh.clone());
                self.field_list_handle(&slot, &lh, elem_t)
            }
        }
    }

    /// `list` のスロットのポインタ `slot`（空なら `lh` を使う）の `list` のハンドル: スロットのブロックのポインタからハンドルを作る（借りたポインタ・スロットが生かす）。
    /// `elem` は要素の型（ポインタの種類の番号にしか使わない）。外れたときの経路で今までのコールバックへ渡す。
    pub(super) fn field_list_handle(&mut self, slot: &str, lh: &str, elem: crate::type_check::InferredType) -> String {
        let (b_load, b_join) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {slot}, null"));
        self.br_cond(&isnull, &b_join, &b_load);
        self.start_block(&b_load);
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {slot}, align 8"));
        self.br(&b_join);
        self.start_block(&b_join);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = phi ptr [ null, %{from} ], [ {b}, %{b_load} ]"));
        let a = super::owned::Addr { reg: p, own: super::owned::Own::Borrowed, obj: ObjTy::List(elem), nullable: true };
        self.addr_to_handle(&a, lh)
    }

    /// `for e in xs`（`xs` はポインタで持つ数の `list`）の (スロットのポインタ, ハンドル)。ハンドルはスロットのポインタが空のときだけ使われる: 仮引数はその
    /// ハンドル、ローカルは 0（エラーが積まれている）。
    pub(super) fn addr_list_iter(&mut self, iter: &Expr) -> Option<(String, String)> {
        let l = self.addr_list_of(iter)?;
        let slot = self.addr_list_slot(&l.al);
        let h = self.addr_list_raw_handle(&l);
        Some((slot, h))
    }

    /// スロットのポインタが空のときだけ使うハンドル（`append` の field 134・`for` の入口は、スロットのポインタが空でなければそれを使う）: 仮引数はそのハンドル
    /// （ポインタで渡されたなら 0 だが、そのときブロックが空なのは呼ぶ側にエラーが積まれていたときだけで、従来の経路は何もしない）、ローカルは 0
    /// （エラーが積まれている）。ポインタからハンドルを作らないので、アリーナへ積む箇所にならない。
    pub(super) fn addr_list_raw_handle(&mut self, l: &AddrList) -> String {
        match &l.param {
            Some(var) => {
                let h = self.fresh_reg();
                self.ec(&format!("{h} = load i64, ptr {var}"));
                h
            }
            None => "0".to_string(),
        }
    }

    /// ポインタで受け取る数の `list` の仮引数（3-11 の ⅱ）→ 要素の型: 注釈が `list[float]` / `list[int]` で、本体に現れるのが全部このファイルの
    /// 先頭の形（`append`・`len`・添字の読み書き・`for`・`return`）の仮引数。`let` も `mut` も（`let` の仮引数は書かないので凍ったフラグは
    /// 見えない）。
    ///
    /// 例: `fn total(let xs: list[float]) -> float: for e in xs: ..` の `xs` は `Float`
    pub(super) fn addr_list_param_candidates(&self, params: &[Param], body: &[Stmt]) -> HashMap<String, (Ty, Option<String>)> {
        let mut s = LScan::default();
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        lscan_stmts(body, false, &mut s);
        params
            .iter()
            .filter(|p| p.name != "self" && s.decls.get(&p.name) == Some(&1) && !s.bad.contains(&p.name))
            .filter_map(|p| Some((p.name.clone(), self.list_param_elem(p.type_ann.as_deref()?.trim())?)))
            .collect()
    }

    /// 関数の入口: ポインタで受け取る数の `list` の仮引数（[`Self::addr_list_param_candidates`]）のブロックのポインタをハンドルから 1 回だけ取り
    /// （`CB_HANDLE_OBJ`・借りたポインタ。仮引数のハンドルが関数の終わりまで生かす）、領域 `%_lpN` に入れて [`Self::addr_lists`] に登録する。
    /// 値が数の `list` でなければポインタは空で、どの操作も従来の経路（仮引数のハンドル）を通る。
    pub(super) fn bind_addr_list_params(&mut self, params: &[Param], body: &[Stmt]) {
        if self.typed_mode || self.blk_mode {
            return;
        }
        let cands = self.addr_list_param_candidates(params, body);
        let fname = self.cur_fn.clone();
        for (i, p) in params.iter().enumerate() {
            let Some((elem, obj)) = cands.get(&p.name).cloned() else { continue };
            let Some((var, Ty::Handle)) = self.locals.get(&p.name).cloned() else { continue };
            let al = format!("%_lp{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{al} = alloca ptr, align 8"));
            let elem_t = AddrList { al: String::new(), elem, param: None, passed: false, obj: obj.clone() }.elem_type();
            // 呼ぶ側がポインタで渡しうる `mut` の仮引数（3-11 の ⅲ）: `_pre` の `%_bpa{i}` が空でなければそれ、空ならハンドルから取る
            let passed = self.list_param_at(&fname, i) == Some((elem, obj.clone()));
            let from = if passed {
                let bpa = format!("%_bpa{i}");
                let nul = self.fresh_reg();
                self.ec(&format!("{nul} = icmp eq ptr {bpa}, null"));
                let (b_take, b_done) = (self.fresh_blk(), self.fresh_blk());
                let entry = self.cur_blk.clone();
                self.br_cond(&nul, &b_take, &b_done);
                self.start_block(&b_take);
                let h = self.fresh_reg();
                self.ec(&format!("{h} = load i64, ptr {var}"));
                let a = self.borrow_from_handle(&h, ObjTy::List(elem_t));
                let take_end = self.cur_blk.clone();
                self.br(&b_done);
                self.start_block(&b_done);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = phi ptr [ {bpa}, %{entry} ], [ {}, %{take_end} ]", a.reg));
                r
            } else {
                let h = self.fresh_reg();
                self.ec(&format!("{h} = load i64, ptr {var}"));
                self.borrow_from_handle(&h, ObjTy::List(elem_t)).reg
            };
            self.ec(&format!("store ptr {from}, ptr {al}"));
            self.addr_lists.insert(p.name.clone(), AddrList { al, elem, param: Some(var), passed, obj });
        }
    }
}

/// 要素の型の配列のタグ。
pub(super) fn list_tag(elem: Ty) -> u64 {
    use crate::interpreter::value::{LIST_TAG_F64, LIST_TAG_I64};
    if elem == Ty::Float { LIST_TAG_F64 } else { LIST_TAG_I64 }
}
