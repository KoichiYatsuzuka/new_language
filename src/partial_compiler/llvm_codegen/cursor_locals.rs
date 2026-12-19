// llvm_codegen/cursor_locals.rs — 連結をたどる `mut` のローカル（カーソル）を番地で持つ（object_memory_plan.md 3-24 の ⅻ）。
//
// `mut cur: Option[Node] = head` と `while cur is not None: total += cur.val; cur = cur.next` の `cur` を、番地で持つローカル
// （`owned_locals.rs` の [`AddrLocal`]・`al` は持っている番地か null・`var` は速い道なら 0）で持つ:
// - 宣言: 初期化式（素の名前）を評価して塊を借り（`CB_INST_BLOCK`・クラスが表のとおりなら）、`CB_COPY_FOR_STORE` で写した塊を持つ
//   （`mut` の束縛は写す。名前の値は名前が持つので、格納の写しもいつも写す。どちらも `deep_copy_unfrozen`・不変の印を外す）。写しの
//   クラスの語を置き場 `%_cwN` に覚える。塊が取れなければ（`None`・別のクラス・誤りが積まれた）今までの束縛（`CB_BIND_VALUE`）で
//   ハンドルを `var` に入れ、番地は null
// - `cur.f`（数のフィールド）の読み書き: 番地で持つローカルと同じ（`BlockSrc::Owned`）
// - `cur is None` / `cur is not None`: 番地が空でなければ `None` でない、番地が空で `var` が 0 なら `None`、ほかは今までの `CB_IS_TYPE_IC`
// - `cur = cur.g`（`g` は `Option[C]` などの札つきの欄か、`C` の子のインスタンスの欄）: VM の再代入（`reassign_keeps` の (a)）が写さない
//   形だけを番地で行う。今の塊の参照の数がちょうど 1（このローカルだけが持つ）で欄が初期化済み・読みの借用が無く、欄の値が `None` なら
//   今の塊を手放して番地を空にする。子のインスタンスで、クラスの語が覚えた語と同じで参照の数がちょうど 1（今の塊の欄だけが持つ）なら、
//   子の参照を 1 つ足して置き場へ入れ、今の塊を手放す（欄が子を手放すので子の数は 1 に戻る）。ほかは今の塊をアリーナへ移し
//   （`CB_OBJ_GIVE_HANDLE`）、`var` にそのハンドルを入れて今までの再代入（`CB_GET_ATTR_IC` → `CB_REASSIGN_VALUE`）。以後このローカルは
//   ハンドルで持つ（番地は空のまま）
//
// 当てはまる変数（[`GenCtx::cursor_local_candidates`]）: 宣言が 1 つだけ（仮引数・`for` の変数・入れ子の関数の中も数える）の
// `mut x: T = 名前` で、`T` が `C` か `Option[C]`（`C` は欄を持つこのモジュールのクラスで `__copy__` を持たない）、ほかに現れるのが全部
// `x.f` / `x.f = v` / `x.f op= v`（`f` は番地から読める数のフィールド）・`x is None` / `x is not None`・`x = x.g` のもの。入れ子の関数・`gen`・
// `async` の本体に現れたら外す。

use crate::ast::{Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};

use super::owned::{Addr, ObjTy, Own};
use super::owned_locals::AddrLocal;
use super::*;

/// 本体を走査して集めたもの（[`GenCtx::cursor_local_candidates`] の材料）。
///
/// - `decls`: 名前ごとの宣言の数
/// - `inits`: 初期化式が素の名前の `mut` の宣言 → 注釈
/// - `fields`: `x.f` の形の出現（読み・代入先・複合代入の先）→ (名前, 属性)
/// - `steps`: `x = x.g` → (名前, `g`)
/// - `bad`: ほかの形で現れた名前
#[derive(Default)]
struct CurScan {
    decls: HashMap<String, usize>,
    inits: HashMap<String, Option<String>>,
    fields: Vec<(String, String)>,
    steps: Vec<(String, String)>,
    bad: HashSet<String>,
}

impl CurScan {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }
}

/// 文の並びを走査する。`nested` は入れ子の関数（別のフレーム）の中か（そこでの出現は全部 `bad`）。
fn scan_stmts(body: &[Stmt], nested: bool, s: &mut CurScan) {
    for st in body {
        scan_stmt(st, nested, s);
    }
}

fn scan_stmt(stmt: &Stmt, nested: bool, s: &mut CurScan) {
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| s.declare(n));
    if !nested {
        match stmt {
            // `mut x: T = 名前`: 覚え、初期化式は下で走査する（名前は `bad` になる）
            Stmt::Mut(name, ann, init, _) if ident_name(init).is_some() => {
                s.inits.insert(name.clone(), ann.clone());
            }
            // `x = x.g`
            Stmt::Assign { name, value: Expr::Attr { object, attr, .. }, .. } if ident_name(object) == Some(name.as_str()) => {
                s.steps.push((name.clone(), attr.clone()));
                return;
            }
            // `x.f = v` / `x.f op= v`
            Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
            | Stmt::AttrCompoundAssign { target: Expr::Attr { object, attr, .. }, value, .. }
                if ident_name(object).is_some() =>
            {
                s.fields.push((ident_name(object).unwrap_or_default().to_string(), attr.clone()));
                scan_expr(value, nested, s);
                return;
            }
            _ => {}
        }
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => scan_expr(e, nested, s),
        StmtPart::Control(b) => scan_stmts(b, nested, s),
        StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) => s.declare(n),
        StmtPart::TargetName(n) => {
            s.bad.insert(n.to_string());
        }
        StmtPart::FnBody { params, body } => {
            for p in params {
                s.declare(&p.name);
            }
            scan_stmts(body, true, s);
        }
        StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => {
            scan_stmts(b, true, s)
        }
        // 別のモジュールの本体（このフレームの名前とは無関係）
        StmtPart::ModuleBody(_) => {}
    });
}

fn scan_expr(expr: &Expr, nested: bool, s: &mut CurScan) {
    if !nested {
        match expr {
            // `x.f`（メソッドの呼び出し `x.m(..)` の `x.m` もここに来る。`m` は数のフィールドでないので候補から外れる）
            Expr::Attr { object, attr, .. } if ident_name(object).is_some() => {
                s.fields.push((ident_name(object).unwrap_or_default().to_string(), attr.clone()));
                return;
            }
            // `x is None` / `x is not None`
            Expr::IsType { expr: e, type_name, .. } if type_name.trim() == "None" && ident_name(e).is_some() => return,
            _ => {}
        }
    }
    if let Some(n) = ident_name(expr) {
        s.bad.insert(n.to_string());
        return;
    }
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => scan_expr(e, nested, s),
        SubPart::Body(b) => scan_stmts(b, nested, s),
        SubPart::ForTarget(n) => s.declare(n),
    });
}

/// 注釈 `ann` が `C` か `Option[C]`（`Union[C, None]`）なら `C`。
///
/// 例: `cursor_ann_class("Option[Node]")` は `Some("Node")`、`cursor_ann_class("list[Node]")` は `None`
fn cursor_ann_class(ann: &str) -> Option<String> {
    match T::from_ann(ann)? {
        T::NamedInstance(c) => Some(c),
        T::Union(ms) if ms.len() == 2 && ms.contains(&T::None) => ms.into_iter().find_map(|m| match m {
            T::NamedInstance(c) => Some(c),
            _ => None,
        }),
        _ => None,
    }
}

impl<'a> GenCtx<'a> {
    /// 関数（仮引数 `params`・本体 `body`）の中でカーソルとして番地で持つローカル → クラス（このファイルの先頭の条件）。
    ///
    /// 例: `fn walk(mut head: Node) -> int: mut cur: Option[Node] = head; while cur is not None: ..; cur = cur.next` なら
    /// `{"cur": "Node"}`
    pub(super) fn cursor_local_candidates(&self, params: &[Param], body: &[Stmt]) -> HashMap<String, String> {
        let mut s = CurScan::default();
        for p in params {
            s.declare(&p.name);
        }
        scan_stmts(body, false, &mut s);
        let mut out = HashMap::new();
        for (name, ann) in &s.inits {
            if s.decls.get(name) != Some(&1) || s.bad.contains(name) {
                continue;
            }
            let Some(class) = ann.as_deref().and_then(cursor_ann_class) else { continue };
            if !self.slot_classes.contains_key(&class) || !self.has_direct_table(&class) || self.copy_hook_classes.contains(&class) {
                continue;
            }
            let fields_ok = s.fields.iter().filter(|(n, _)| n == name).all(|(_, f)| self.num_field_readable(&class, f));
            let steps_ok = s.steps.iter().filter(|(n, _)| n == name).all(|(_, g)| self.cursor_step_slot(&class, g).is_some());
            if fields_ok && steps_ok {
                out.insert(name.clone(), class);
            }
        }
        out
    }

    /// クラス `class` のフィールド `g` が、`x = x.g` を番地でたどれる欄なら (slot, 塊の先頭からの位置, 札つきの欄か): `class` の子の
    /// インスタンスの欄（`SlotKind::Inst`）か、宣言の型が `class` のインスタンスを受ける札つきの欄（`Option[C]`・`Any` など・値は実行時に札で見る）。
    ///
    /// 例: `class Node: mut next: Option[Node]` の `cursor_step_slot("Node", "next")` は `Some((1, <位置>, true))`
    pub(super) fn cursor_step_slot(&self, class: &str, g: &str) -> Option<(usize, usize, bool)> {
        use crate::interpreter::value::block;
        if let Some((idx, off)) = self.inst_slot_of(class, g, class) {
            return Some((idx, off, false));
        }
        let sc = self.slot_classes.get(class)?;
        let idx = sc.fields.iter().position(|(n, _)| n == g)?;
        self.tagged_field_accepts(class, idx, &T::NamedInstance(class.to_string()))
            .then(|| (idx, block::field_offset(sc.slots[idx].word as usize * 8), true))
    }

    /// カーソルの候補 `name`（クラス `class`）の宣言 `mut name: T = expr` を出す（このファイルの先頭）。表を出せないクラスなら何も出さずに
    /// 値を評価して返す（呼ぶ側が今までどおり束縛する）。番地で持ったなら `None`（束縛まで済んだ）。
    pub(super) fn gen_cursor_decl(&mut self, name: &str, class: &str, expr: &Expr) -> Option<(String, Ty)> {
        if self.direct_class_desc(class).is_none() {
            return Some(self.gen_expr(expr));
        }
        let (v, vt) = self.gen_expr(expr);
        let h = self.to_handle(&v, vt);
        let p = self.emit_block_ptr(class, &h).expect("the class has a table");
        let var = self.alloca_var(name, Ty::Handle);
        let al = self.new_owned_slot(name, ObjTy::Instance(class.to_string()));
        let cw = format!("%_cw{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{cw} = alloca i64, align 8"));
        self.ea(&format!("store i64 0, ptr {cw}"));
        let (b_copy, b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
        self.br_cond(&pnull, &b_slow, &b_copy);

        self.start_block(&b_copy);
        let c = self.call_cb(CB_COPY_FOR_STORE, &[format!("ptr {p}")]);
        let cnull = self.fresh_reg();
        self.ec(&format!("{cnull} = icmp eq ptr {c}, null"));
        self.br_cond(&cnull, &b_slow, &b_fast);

        // 写しを置き場へ（変数は 0）。クラスの語を覚える（`x = x.g` の子と照らす）
        self.start_block(&b_fast);
        self.ec(&format!("store ptr {c}, ptr {al}"));
        self.store_val(Ty::Handle, "0", &var);
        let cls = self.load_block_class(&c);
        self.ec(&format!("store i64 {cls}, ptr {cw}"));
        self.br(&b_done);

        // 今までの束縛（`mut` は写す）。番地は空のまま
        self.start_block(&b_slow);
        let b = self.bind_decl(&h, vt, true, expr);
        self.store_val(Ty::Handle, &b, &var);
        self.br(&b_done);

        self.start_block(&b_done);
        let local = AddrLocal { al, var, class: class.to_string(), is_let: false, cursor: Some(cw) };
        self.addr_locals.insert(name.to_string(), local);
        None
    }

    /// `x is None`（`negated` なら `x is not None`・`x` はカーソル）の真偽を出す。`x` がカーソルでなければ何も出さずに `None`。
    pub(super) fn gen_cursor_is_none(&mut self, x: &Expr, negated: bool) -> Option<(String, Ty)> {
        let al = self.addr_local_of(x).filter(|al| al.cursor.is_some())?;
        let (p, h) = self.load_addr_local(&al);
        let (b_h, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
        let from = self.cur_blk.clone();
        self.br_cond(&pnull, &b_h, &b_done);

        self.start_block(&b_h);
        let hz = self.fresh_reg();
        self.ec(&format!("{hz} = icmp eq i64 {h}, 0"));
        self.br_cond(&hz, &b_done, &b_slow);

        self.start_block(&b_slow);
        let r = self.emit_is_type(&h, "None");
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);

        self.start_block(&b_done);
        let res = self.fresh_reg();
        self.ec(&format!("{res} = phi i1 [ false, %{from} ], [ true, %{b_h} ], [ {r}, %{slow_end} ]"));
        if !negated {
            return Some((res, Ty::Bool));
        }
        let nr = self.fresh_reg();
        self.ec(&format!("{nr} = xor i1 {res}, true"));
        Some((nr, Ty::Bool))
    }

    /// カーソル `name` の `name = value`（`value` は `name.g`）を出す（このファイルの先頭）。`name` がカーソルでないか、`value` が
    /// その形でなければ何も出さずに `false`（呼ぶ側が今までどおり代入する）。
    pub(super) fn gen_cursor_step(&mut self, name: &str, value: &Expr) -> bool {
        use crate::interpreter::value::{block, mgmt, owned_addr::HeapKind, tagged_tag};
        let Some(al) = self.addr_locals.get(name).cloned() else { return false };
        let Some(cw) = al.cursor.clone() else { return false };
        let Expr::Attr { object, attr: g, .. } = value else { return false };
        if ident_name(object) != Some(name) || self.terminated {
            return false;
        }
        let Some((idx, off, tagged)) = self.cursor_step_slot(&al.class, g) else { return false };
        let mask = (mgmt::SHARED | mgmt::COUNT) as i64;
        let obj = ObjTy::Instance(al.class.clone());
        let (b_chk, b_inst, b_fast, b_none, b_slow, b_give, b_assign, b_done) = (
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
        );
        let old = self.fresh_reg();
        self.ec(&format!("{old} = load ptr, ptr {}", al.al));
        let onull = self.fresh_reg();
        self.ec(&format!("{onull} = icmp eq ptr {old}, null"));
        self.br_cond(&onull, &b_slow, &b_chk);

        // 今の塊: 欄が初期化済み・読みの借用が無い・参照の数がちょうど 1（共有中の印も無い）
        self.start_block(&b_chk);
        let flp = self.block_flags_ptr(&old);
        let fl = self.fresh_reg();
        self.ec(&format!("{fl} = load i64, ptr {flp}, align 8"));
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = and i64 {fl}, {}", block::init_bit(idx)));
        let inited = self.fresh_reg();
        self.ec(&format!("{inited} = icmp ne i64 {bit}, 0"));
        let free = self.emit_borrow_ok(&old, false);
        let w = self.fresh_reg();
        self.ec(&format!("{w} = load atomic i64, ptr {old} monotonic, align 8"));
        let wm = self.fresh_reg();
        self.ec(&format!("{wm} = and i64 {w}, {mask}"));
        let one = self.fresh_reg();
        self.ec(&format!("{one} = icmp eq i64 {wm}, 1"));
        let ok0 = self.fresh_reg();
        self.ec(&format!("{ok0} = and i1 {inited}, {free}"));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {ok0}, {one}"));
        let b_read = self.fresh_blk();
        self.br_cond(&ok, &b_read, &b_slow);

        // 欄を読む: 札つきなら札で分け（`None` / インスタンス / ほか）、子のインスタンスの欄なら番地
        self.start_block(&b_read);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {old}, i64 {off}"));
        let child = self.fresh_reg();
        if tagged {
            let tag = self.fresh_reg();
            self.ec(&format!("{tag} = load i64, ptr {fp}, align 8"));
            let bp = self.fresh_reg();
            self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {fp}, i64 8"));
            self.ec(&format!("{child} = load ptr, ptr {bp}, align 8"));
            let is_none = self.fresh_reg();
            self.ec(&format!("{is_none} = icmp eq i64 {tag}, {}", tagged_tag::NONE));
            let b_tag = self.fresh_blk();
            self.br_cond(&is_none, &b_none, &b_tag);
            self.start_block(&b_tag);
            let is_inst = self.fresh_reg();
            self.ec(&format!("{is_inst} = icmp eq i64 {tag}, {}", tagged_tag::INST));
            self.br_cond(&is_inst, &b_inst, &b_slow);
        } else {
            self.ec(&format!("{child} = load ptr, ptr {fp}, align 8"));
            self.br(&b_inst);
        }

        // 子: クラスの語が覚えた語と同じで、参照の数がちょうど 1（今の塊の欄だけが持つ）
        self.start_block(&b_inst);
        let cls = self.load_block_class(&child);
        let want = self.fresh_reg();
        self.ec(&format!("{want} = load i64, ptr {cw}"));
        let same = self.fresh_reg();
        self.ec(&format!("{same} = icmp eq i64 {cls}, {want}"));
        let cwd = self.fresh_reg();
        self.ec(&format!("{cwd} = load atomic i64, ptr {child} monotonic, align 8"));
        let cm = self.fresh_reg();
        self.ec(&format!("{cm} = and i64 {cwd}, {mask}"));
        let cone = self.fresh_reg();
        self.ec(&format!("{cone} = icmp eq i64 {cm}, 1"));
        let cok = self.fresh_reg();
        self.ec(&format!("{cok} = and i1 {same}, {cone}"));
        self.br_cond(&cok, &b_fast, &b_slow);

        // 子を持ち、今の塊を手放す（欄が子を手放し、子の数は 1 に戻る）
        self.start_block(&b_fast);
        self.emit_rc(&child, HeapKind::Instance, 1);
        self.ec(&format!("store ptr {child}, ptr {}", al.al));
        self.release(Addr { reg: old.clone(), own: Own::Owned, obj: obj.clone(), nullable: false });
        self.br(&b_done);

        // `None`: 今の塊を手放して番地を空にする（変数は 0 = `None`）
        self.start_block(&b_none);
        self.ec(&format!("store ptr null, ptr {}", al.al));
        self.release(Addr { reg: old.clone(), own: Own::Owned, obj, nullable: false });
        self.store_val(Ty::Handle, "0", &al.var);
        self.br(&b_done);

        // 外れた道: 今の塊をアリーナへ移し（番地が空なら変数がもうハンドルを持つ）、今までの再代入
        self.start_block(&b_slow);
        self.br_cond(&onull, &b_assign, &b_give);
        self.start_block(&b_give);
        let hh = self.call_cb(CB_OBJ_GIVE_HANDLE, &[format!("ptr {old}"), format!("i32 {}", HeapKind::Instance.code())]);
        self.ec(&format!("store ptr null, ptr {}", al.al));
        self.store_val(Ty::Handle, &hh, &al.var);
        self.br(&b_assign);
        self.start_block(&b_assign);
        let (v, vt) = self.gen_expr(value);
        let h = self.to_handle(&v, vt);
        let r = self.reassign_bind(name, &al.var, &h, vt, value);
        self.store_val(Ty::Handle, &r, &al.var);
        self.br(&b_done);

        self.start_block(&b_done);
        true
    }
}
