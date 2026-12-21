// llvm_codegen/field_views.rs — フィールドの値を束縛した `let` のローカル（`let nx = b.next`）をポインタで持つ（object_memory_plan.md 3-24 の ⅹⅲ）。
//
// `let nx = b.next` / `let lb = b.label`（`b` は `let` のローカルか仮引数）の `nx` / `lb` を、`b` のブロックのスロットから読んだ値で持つ:
// - インスタンス（スロットの宣言の型が `C` か `Option[C]`・`C` はブロックをポインタで読めるこのモジュールのクラス〔スロットを持つか raw レイアウト〕）:
//   ポインタで持つローカル（`owned_locals.rs` の
//   [`AddrLocal`]・`nullable`）。高速パスは子のブロックの参照を 1 つ足して持ち（`var` は 0）、`None` ならポインタは空で `var` も 0。
// - `str`（スロットの宣言の型が `str` か `Option[str]`）: [`StrView`]。高速パスはボックスの参照を 1 つ足して領域に持ち、`None` なら領域は空で
//   `var` も 0。
// スロットが読めなければ（ブロックが無い・スロットが初期化されていない・書くために借りている者がいる・タグが `None` / `STR` / インスタンスでない・子のクラスが
// 違う）今までの読み（`CB_GET_ATTR_IC`）と束縛（`CB_BIND_VALUE`）でハンドルを `var` に入れ、ポインタ（領域）は空にする。子のクラスは
// 箇所ごとのセルと照らし、外れたら `CB_ATTR_BLOCK` が照合してセルを埋める（属性の IC のセルは外れたときの経路の読みと同じ・最初の 1 回で埋まる）。
//
// ⚠ VM の `let nx = b.next` は式からの束縛で、写して凍らせる（`LetBind::CopyFreezeExpr`）。ポインタの経路は写さずに `b` の子を借りる。
//   見分けられないのは次の理由: `b` は `let` なので、`b` のスロットにも子にも誰も書けない（静的なエラー・`let` の値はほかの持ち主から
//   変わらない）。`nx` を読む形は数のフィールドの読みと `is` の判定・`len` だけで（走査が確かめる）、同一性も書き込みも見ない。
//   コピーで動く利用者のコードを持ちうるクラス（`__copy__` / `__freeze__`）は外す。
// - `nx.f`（数のフィールド）: ポインタで持つローカルと同じ（`BlockSrc::Owned`）
// - `nx is T`（`not` も）: ポインタが空でなければ `C` のブロックの型記述子で（3-27 の ⅱ・`type_tests.rs`）、ポインタが空で `var` が 0 なら `None`、
//   ほかは今までの `CB_IS_TYPE_IC`（カーソルと同じ・`cursor_locals.rs`）
// - `lb is T`（`T` は答えが名前だけで決まる `None` / `str` / `int` など・`not` も）・`len(lb)`: 領域が空でなければ `str`（長さは `@_ar_text_len`）、
//   空で `var` が 0 なら `None`、ほかは `var` のハンドルで従来の経路
//
// 当てはまる変数（[`GenCtx::field_view_candidates`]）: 宣言が 1 つだけ（仮引数・`for` の変数・入れ子の関数の中も数える）の
// `let x = r.f`（注釈は無いかスロットと同じ型）で、`r` は `self` でない名前・宣言が 1 つだけの `let`（`binding_mut` が `false`）・型検査の
// 注釈がスロットを持つこのモジュールのクラス。ほかに現れるのが上の形だけのもの。入れ子の関数・`gen`・`async` の本体に現れたら外す。

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};

use super::expr::PartLen;
use super::owned::ObjTy;
use super::owned_locals::AddrLocal;
use super::*;

/// 束縛した値の種類（[`ViewCand`]）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ViewKind {
    /// クラス `C` のインスタンス（か `None`）
    Inst(String),
    /// `str`（か `None`）
    Str,
    /// どの値でもよいタグ付きのスロット（`Any` / Union など・16 バイトで持つ・3-27 の ⅲ・`tagged_views.rs`）
    Tagged,
}

/// `let x = r.f` の候補 1 つ（[`GenCtx::field_view_candidates`] の答え）。
///
/// - `root_class`: `r` のクラス（スロットを持つクラス）
/// - `kind`: 値の種類
/// - `idx` / `off`: `f` のスロットの番号とブロックの先頭からの位置（バイト）
/// - `tagged`: タグ付きのスロットか（ほかは子のインスタンスのスロットか `str` のスロット）
#[derive(Clone, Debug)]
pub(super) struct ViewCand {
    root_class: String,
    kind: ViewKind,
    idx: usize,
    off: usize,
    tagged: bool,
}

/// ポインタで持つ `str` の束縛（宣言の後・[`GenCtx::str_views`] の値）。
///
/// - `slot`: ボックスのポインタの領域（`%_osN`・空なら `None` か従来の経路）
/// - `var`: 変数の領域（`alloca i64`・高速パスなら 0、従来の経路ならそのハンドル）
#[derive(Clone, Debug)]
pub(super) struct StrView {
    pub(super) slot: String,
    pub(super) var: String,
}

/// 本体を走査して集めたもの。
///
/// - `decls`: 名前ごとの宣言の数
/// - `views`: `let x = r.f` → (`r` の式, `f`, 注釈)
/// - `fields`: `x.f` の形の出現 → (名前, 属性)
/// - `tests`: `x is T` / `x is not T` → (名前, `T`)
/// - `lens`: `len(x)` の名前
/// - `bad`: ほかの形で現れた名前
#[derive(Default)]
struct VScan {
    decls: HashMap<String, usize>,
    views: HashMap<String, (Expr, String, Option<String>)>,
    fields: Vec<(String, String)>,
    tests: Vec<(String, String)>,
    lens: HashSet<String>,
    bad: HashSet<String>,
}

impl VScan {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }
}

/// 文の配列を走査する。`nested` は入れ子の関数（別のフレーム）の中か（そこでの出現は全部 `bad`）。
fn scan_stmts(body: &[Stmt], nested: bool, s: &mut VScan) {
    for st in body {
        scan_stmt(st, nested, s);
    }
}

fn scan_stmt(stmt: &Stmt, nested: bool, s: &mut VScan) {
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| s.declare(n));
    if !nested {
        // `let x = r.f`: 覚え、初期化式は下で走査する（`r.f` は `r` の属性の出現）
        if let Stmt::Let(name, ann, init @ Expr::Attr { object, attr, .. }, _) = stmt {
            if ident_name(object).is_some() {
                s.views.insert(name.clone(), ((**object).clone(), attr.clone(), ann.clone()));
                scan_expr(init, nested, s);
                return;
            }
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

fn scan_expr(expr: &Expr, nested: bool, s: &mut VScan) {
    if !nested {
        match expr {
            // `x.f`（メソッドの呼び出し `x.m(..)` の `x.m` もここに来る。`m` は数のフィールドでないので候補から外れる）
            Expr::Attr { object, attr, .. } if ident_name(object).is_some() => {
                s.fields.push((ident_name(object).unwrap_or_default().to_string(), attr.clone()));
                return;
            }
            // `x is T` / `x is not T`
            Expr::IsType { expr: e, type_name, .. } if ident_name(e).is_some() => {
                s.tests.push((ident_name(e).unwrap_or_default().to_string(), type_name.trim().to_string()));
                return;
            }
            // `len(x)`
            Expr::Call { func, args, .. }
                if ident_name(func) == Some("len") && matches!(args.as_slice(), [CallArg::Positional(a)] if ident_name(a).is_some()) =>
            {
                s.lens.insert(ident_name(args[0].expr()).unwrap_or_default().to_string());
                return;
            }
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

/// 型 `t` が `C` か `Option[C]`（`Union[C, None]`）なら `C`。
fn inst_or_none(t: &T) -> Option<String> {
    match t {
        T::NamedInstance(c) => Some(c.clone()),
        T::Union(ms) if ms.len() == 2 && ms.contains(&T::None) => ms.iter().find_map(|m| match m {
            T::NamedInstance(c) => Some(c.clone()),
            _ => None,
        }),
        _ => None,
    }
}

/// 型 `t` が `str` か `Option[str]` か。
fn str_or_none(t: &T) -> bool {
    match t {
        T::Str => true,
        T::Union(ms) => ms.len() == 2 && ms.contains(&T::None) && ms.contains(&T::Str),
        _ => false,
    }
}

impl<'a> GenCtx<'a> {
    /// 関数（仮引数 `params`・本体 `body`）の中で、フィールドの値をポインタで持つ `let` のローカル → 候補（このファイルの先頭の条件）。
    ///
    /// 例: `let b = Node(..); let nx = b.next; if nx is Node: total += nx.value` なら `{"nx": Inst("Node")}`
    pub(super) fn field_view_candidates(&self, params: &[Param], body: &[Stmt]) -> HashMap<String, ViewCand> {
        use crate::interpreter::value::{block, SlotKind};
        let mut s = VScan::default();
        for p in params {
            s.declare(&p.name);
        }
        scan_stmts(body, false, &mut s);
        let mut out = HashMap::new();
        for (name, (root, attr, ann)) in &s.views {
            if s.decls.get(name) != Some(&1) || s.bad.contains(name) {
                continue;
            }
            let Some(rname) = ident_name(root) else { continue };
            if rname == "self" || s.decls.get(rname) != Some(&1) || self.binding_mut.get(rname) != Some(&false) {
                continue;
            }
            let Some(rclass) = self.receiver_class(root).map(|r| r.class) else { continue };
            let Some(sc) = self.slot_classes.get(&rclass) else { continue };
            if !self.has_direct_table(&rclass) {
                continue;
            }
            let Some(idx) = sc.fields.iter().position(|(n, _)| n == attr) else { continue };
            let d = sc.slots[idx];
            let fann = self.all_class_fields.get(&rclass).and_then(|fs| fs.iter().find(|(n, _)| n == attr)).map(|(_, a)| a.clone());
            let Some(ft) = fann.as_deref().and_then(T::from_ann) else { continue };
            if ann.as_deref().is_some_and(|a| T::from_ann(a).as_ref() != Some(&ft)) {
                continue;
            }
            let off = block::field_offset(d.word as usize * 8);
            let (kind, tagged) = match d.kind {
                SlotKind::Inst => match inst_or_none(&ft) {
                    Some(c) if self.inst_slot_of(&rclass, attr, &c).is_some() => (ViewKind::Inst(c), false),
                    _ => continue,
                },
                SlotKind::Str if ft == T::Str => (ViewKind::Str, false),
                SlotKind::Val => match inst_or_none(&ft) {
                    Some(c) if self.tagged_field_accepts(&rclass, idx, &T::NamedInstance(c.clone())) => (ViewKind::Inst(c), true),
                    None if str_or_none(&ft) && self.tagged_field_accepts(&rclass, idx, &T::Str) => (ViewKind::Str, true),
                    _ => (ViewKind::Tagged, true),
                },
                _ => continue,
            };
            let tests = s.tests.iter().filter(|(n, _)| n == name);
            let ok = match &kind {
                ViewKind::Inst(c) => {
                    self.has_direct_table(c)
                        && !self.copy_hook_classes.contains(c)
                        && !self.freeze_hook_classes.contains(c)
                        && !s.lens.contains(name)
                        && s.fields.iter().filter(|(n, _)| n == name).all(|(_, f)| self.num_field_readable(c, f))
                }
                // `s.f` はどれかのクラスでポインタから読める数のフィールドだけ（3-27 の ⅲ）
                ViewKind::Tagged => {
                    !s.lens.contains(name) && s.fields.iter().filter(|(n, _)| n == name).all(|(_, f)| self.num_field_somewhere(f))
                }
                ViewKind::Str => {
                    !s.fields.iter().any(|(n, _)| n == name)
                        && tests.clone().all(|(_, t)| {
                            use crate::interpreter::value::tagged_tag;
                            super::type_tests::tag_answer(tagged_tag::STR, t).is_some() && super::type_tests::tag_answer(tagged_tag::NONE, t).is_some()
                        })
                }
            };
            if ok {
                out.insert(name.clone(), ViewCand { root_class: rclass, kind, idx, off, tagged });
            }
        }
        out
    }

    /// 候補 `name` の宣言 `let name = expr`（`expr` は `r.f`）を出す（このファイルの先頭）。候補でなければ何も出さずに `false`
    /// （呼ぶ側が今までどおり束縛する）。
    pub(super) fn gen_view_decl(&mut self, name: &str, expr: &Expr) -> bool {
        use crate::interpreter::value::{block, owned_addr::HeapKind, tagged_tag};
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some(cand) = self.view_cands.get(name).cloned() else { return false };
        let Expr::Attr { object, attr, .. } = expr else { return false };
        // 表を先に出しておく（コードを出してから引き返さない）
        if self.direct_class_desc(&cand.root_class).is_none() {
            return false;
        }
        if cand.kind == ViewKind::Tagged {
            return self.gen_tagged_view_decl(name, expr, &cand.root_class, cand.idx, cand.off);
        }
        let child_table = match &cand.kind {
            ViewKind::Tagged => unreachable!("handled above"),
            ViewKind::Inst(c) => match self.direct_class_desc(c) {
                Some(t) => Some(t),
                None => return false,
            },
            ViewKind::Str => None,
        };
        let (rv, rt) = self.gen_expr(object);
        let rh = self.to_handle(&rv, rt);
        // 属性の IC のセル: 外れたときの経路の読み（`CB_GET_ATTR_IC`）が埋め、`CB_ATTR_BLOCK` が読む（同じセル・`block_src_handle` と同じ）
        let attr_ic = self.ic_cell();
        let pp = self.emit_block_ptr(&cand.root_class, &rh).expect("the class has a table");
        let var = self.alloca_var(name, Ty::Handle);
        let (obj, heap) = match &cand.kind {
            ViewKind::Inst(c) => (ObjTy::Instance(c.clone()), HeapKind::Instance),
            ViewKind::Str => (ObjTy::Str, HeapKind::Str),
            ViewKind::Tagged => unreachable!("handled above"),
        };
        let al = self.new_owned_slot(name, obj);
        let (b_chk, b_read, b_have, b_fast, b_none, b_slow, b_done) = (
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
            self.fresh_blk(),
        );
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {pp}, null"));
        self.br_cond(&pnull, &b_slow, &b_chk);

        // スロットが初期化済みで、書くために借りている者がいない
        self.start_block(&b_chk);
        let flp = self.block_flags_ptr(&pp);
        let fl = self.fresh_reg();
        self.ec(&format!("{fl} = load i64, ptr {flp}, align 8"));
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = and i64 {fl}, {}", block::init_bit(cand.idx)));
        let inited = self.fresh_reg();
        self.ec(&format!("{inited} = icmp ne i64 {bit}, 0"));
        let free = self.emit_borrow_ok(&pp, false);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {inited}, {free}"));
        self.br_cond(&ok, &b_read, &b_slow);

        // スロットを読む: タグ付きならタグで分け（`None` / 値の種類のタグ / ほか）、ほかはポインタ（ボックス）そのもの
        self.start_block(&b_read);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {pp}, i64 {}", cand.off));
        let val = self.fresh_reg();
        if cand.tagged {
            let tag = self.fresh_reg();
            self.ec(&format!("{tag} = load i64, ptr {fp}, align 8"));
            let bp = self.fresh_reg();
            self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {fp}, i64 8"));
            self.ec(&format!("{val} = load ptr, ptr {bp}, align 8"));
            let is_none = self.fresh_reg();
            self.ec(&format!("{is_none} = icmp eq i64 {tag}, {}", tagged_tag::NONE));
            let b_tag = self.fresh_blk();
            self.br_cond(&is_none, &b_none, &b_tag);
            self.start_block(&b_tag);
            let want = if cand.kind == ViewKind::Str { tagged_tag::STR } else { tagged_tag::INST };
            let is_val = self.fresh_reg();
            self.ec(&format!("{is_val} = icmp eq i64 {tag}, {want}"));
            self.br_cond(&is_val, &b_have, &b_slow);
        } else {
            self.ec(&format!("{val} = load ptr, ptr {fp}, align 8"));
            self.br(&b_have);
        }

        // 値: `str` はそのまま。インスタンスはクラスの 8 バイトがセルと同じとき（セルは `CB_ATTR_BLOCK` が子のクラスを表と照合して埋める）
        self.start_block(&b_have);
        let got = match &child_table {
            None => {
                self.br(&b_fast);
                val.clone()
            }
            Some(table) => {
                let class_cell = self.ic_cell();
                let cls = self.load_block_class(&val);
                let want = self.fresh_reg();
                self.ec(&format!("{want} = load atomic i64, {class_cell} monotonic, align 8"));
                let same = self.fresh_reg();
                self.ec(&format!("{same} = icmp eq i64 {cls}, {want}"));
                let b_cell = self.fresh_blk();
                let have_end = self.cur_blk.clone();
                self.br_cond(&same, &b_fast, &b_cell);
                // 外れたら `CB_ATTR_BLOCK` が照合してセルを埋め、子のポインタを返す（空なら従来の経路）
                self.start_block(&b_cell);
                let nm = self.str_const(attr.as_bytes());
                let p2 = self.call_cb(CB_ATTR_BLOCK, &[
                    format!("i64 {rh}"), nm, format!("i32 {}", attr.len()), attr_ic.clone(), table.clone(), class_cell,
                ]);
                let p2null = self.fresh_reg();
                self.ec(&format!("{p2null} = icmp eq ptr {p2}, null"));
                let cell_end = self.cur_blk.clone();
                self.br_cond(&p2null, &b_slow, &b_fast);
                self.start_block(&b_fast);
                let got = self.fresh_reg();
                self.ec(&format!("{got} = phi ptr [ {val}, %{have_end} ], [ {p2}, %{cell_end} ]"));
                got
            }
        };
        if child_table.is_none() {
            self.start_block(&b_fast);
        }
        // 高速パス: 参照を 1 つ足して持つ（変数は 0）
        self.emit_rc(&got, heap, 1);
        self.ec(&format!("store ptr {got}, ptr {al}"));
        self.store_val(Ty::Handle, "0", &var);
        self.br(&b_done);

        // `None`: ポインタは空のまま（変数は 0 = `None`）
        self.start_block(&b_none);
        self.store_val(Ty::Handle, "0", &var);
        self.br(&b_done);

        // 外れたときの経路: 今までの読みと束縛。ポインタは空のまま
        self.start_block(&b_slow);
        let nm = self.str_const(attr.as_bytes());
        let h = self.call_cb(CB_GET_ATTR_IC, &[format!("i64 {rh}"), nm, format!("i32 {}", attr.len()), attr_ic]);
        let b = self.bind_decl(&h, Ty::Handle, false, expr);
        self.store_val(Ty::Handle, &b, &var);
        self.br(&b_done);

        self.start_block(&b_done);
        match &cand.kind {
            ViewKind::Inst(c) => {
                let local = AddrLocal { al, var, class: c.clone(), is_let: true, cursor: None, nullable: true };
                self.addr_locals.insert(name.to_string(), local);
            }
            ViewKind::Str => {
                self.str_views.insert(name.to_string(), StrView { slot: al, var });
            }
            ViewKind::Tagged => unreachable!("handled above"),
        }
        true
    }

    /// `x is T`（`negated` なら `x is not T`）で、`x` がポインタで持つローカル（`owned_locals.rs` の [`AddrLocal`]・カーソル・インスタンスの束縛）か
    /// `str` の束縛なら、その真偽を出す（ローカルは型記述子で・`type_tests.rs`・3-27 の ⅱ）。`str` の束縛は、答えが名前だけで決まる `T`
    /// （`None` / `str` / `int` など・[`super::type_tests::tag_answer`]）だけ。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_view_is_type(&mut self, x: &Expr, type_name: &str, negated: bool) -> Option<(String, Ty)> {
        use crate::interpreter::value::tagged_tag;
        use super::type_tests::tag_answer;
        let t = type_name.trim();
        let res = if self.addr_local_of(x).is_some() {
            self.gen_addr_local_is_type(x, t)?
        } else if let Some(r) = self.gen_tagged_view_is_type(x, t) {
            r
        } else {
            let v = self.str_view_of(x)?;
            let have = tag_answer(tagged_tag::STR, t)?;
            let none_ans = tag_answer(tagged_tag::NONE, t)?;
            let p = self.fresh_reg();
            self.ec(&format!("{p} = load ptr, ptr {}", v.slot));
            let h = self.fresh_reg();
            self.ec(&format!("{h} = load i64, ptr {}", v.var));
            let (b_h, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
            let pnull = self.fresh_reg();
            self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
            let from = self.cur_blk.clone();
            self.br_cond(&pnull, &b_h, &b_done);

            // 領域が空: 変数が 0 なら `None`
            self.start_block(&b_h);
            let hz = self.fresh_reg();
            self.ec(&format!("{hz} = icmp eq i64 {h}, 0"));
            self.br_cond(&hz, &b_done, &b_slow);

            self.start_block(&b_slow);
            let r = self.emit_is_type(&h, t);
            let slow_end = self.cur_blk.clone();
            self.br(&b_done);

            self.start_block(&b_done);
            let res = self.fresh_reg();
            self.ec(&format!("{res} = phi i1 [ {have}, %{from} ], [ {none_ans}, %{b_h} ], [ {r}, %{slow_end} ]"));
            res
        };
        if !negated {
            return Some((res, Ty::Bool));
        }
        let nr = self.fresh_reg();
        self.ec(&format!("{nr} = xor i1 {res}, true"));
        Some((nr, Ty::Bool))
    }

    /// `e` が `str` の束縛（[`StrView`]）の名前なら、その束縛。
    pub(super) fn str_view_of(&self, e: &Expr) -> Option<StrView> {
        self.str_views.get(ident_name(e)?).cloned()
    }

    /// `len(x)`（`x` は `str` の束縛）: 領域が空でなければ `@_ar_text_len`、空なら変数のハンドルを今までの `CB_LEN` で数える。
    pub(super) fn gen_str_view_len(&mut self, a: &Expr) -> Option<String> {
        let v = self.str_view_of(a)?;
        let (addr, isnull) = self.str_slot_addr(&v.slot);
        let h = self.fresh_reg();
        self.ec(&format!("{h} = load i64, ptr {}", v.var));
        Some(self.emit_slot_text_len(&PartLen::Slot { addr, isnull, handle: h, miss: None }))
    }

    /// `str` の束縛 `e` を値として読む所（安全網・走査が認めた形のほか）: 領域が空でなければその値をアリーナへ積んだハンドル
    /// （`str_slot_handle`）、空なら変数のハンドル（`None` は 0）。
    pub(super) fn str_view_handle(&mut self, e: &Expr) -> Option<String> {
        let v = self.str_view_of(e)?;
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {}", v.slot));
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
        let (b_slot, b_var, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&pnull, &b_var, &b_slot);
        self.start_block(&b_slot);
        let hs = self.call_cb(CB_STR_SLOT_HANDLE, &[format!("ptr {}", v.slot)]);
        let slot_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_var);
        let hv = self.fresh_reg();
        self.ec(&format!("{hv} = load i64, ptr {}", v.var));
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {hs}, %{slot_end} ], [ {hv}, %{b_var} ]"));
        Some(r)
    }
}
