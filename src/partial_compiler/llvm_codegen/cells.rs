// llvm_codegen/cells.rs — 入れ子の関数が捕まえる `mut` の変数と `static mut` の置き場（セル）、値として持つ入れ子の関数の生成
// （full_compile_plan.md 5-5・D-12）。
//
// セルは VM のクロージャと同じ `Rc<RefCell<Value>>` で、生成コードは中の値（`{ i64 タグ, i64 中身 }`）へのポインタを持つ。読み書きは最上位の変数と同じ
// 生成（`module_globals.rs` の `Place::Cell`）を使う。
// - 宣言: ふつうのローカルとして出してから、値をセルへ移す（[`GenCtx::promote_declared`]）。セルの参照は持っているポインタの領域（`owned.rs` の
//   `ObjTy::Cell`）に置くので、ブロックの終わりと抜ける経路の全部で手放す。ループの本体の宣言は、反復ごとに新しいセルになる
// - `static mut`: インタープリターの表が持つセルを借りる。初めて通ったときだけ初期値の式を評価して作る（[`GenCtx::gen_static`]）
// - 捕まえた側（持ち上げた関数）: 仮引数 `$cell`（[`lift::cell_ann`]）で、値の代わりにセルの中の値のポインタを受け取る
//
// 値として持つ入れ子の関数は、定義の文で `CB_MAKE_FN` が関数の値を作る。渡すのは定義の行（`@_ar_clo{番号}`・[`rows_ir`]: 構文木の定義の番号・
// 名前・機械語の入口・捕まえる名前と種類）と、捕まえた値の配列。

use super::distinct_names::shown_name;
use super::lift::{self, CapKind};
use super::*;

/// DLL の外へ出す、入れ子の関数の定義の表の名前（`{ i64 数, [数 x ptr] }`）。
pub(super) const ROWS_TABLE: &str = "ar_closures";

/// 関数（シンボル）ごとの、セルに置く変数と値として持つ入れ子の関数。どれも持たない関数は入れない（生成 IR は変わらない）。
pub(super) type Frames = HashMap<String, FrameInfo>;

/// 関数 1 つ分（[`Frames`]）。
#[derive(Default)]
pub(super) struct FrameInfo {
    /// 宣言したらセルに置く名前 → 宣言で決まる数の型区分
    pub(super) cells: HashMap<String, Option<Ty>>,
    /// 値として持つ入れ子の関数の定義の文（ポインタ）→ 作り方
    pub(super) defs: HashMap<usize, DefPlan>,
    /// `async` の文（ポインタ）→ タスクの行の番号と、本体の仮引数の (名前, 値の元)（`tasks.rs`）
    pub(super) tasks: HashMap<usize, (usize, Vec<(String, i64)>)>,
}

/// 値として持つ入れ子の関数 1 つの作り方。
#[derive(Clone)]
pub(super) struct DefPlan {
    /// 定義の行の番号（`@_ar_clo{row}`）
    pub(super) row: usize,
    /// 捕まえる名前と種類（行と同じ順）
    pub(super) captures: Vec<(String, CapKind)>,
    /// 同じブロックで先に書いた同名の `fn` とまとめるか（多重定義）
    pub(super) merge: bool,
    /// 続けて定義した組の最後のメンバーなら、組のメンバーの名前（作った後で互いに繋ぐ）
    pub(super) link: Option<Vec<String>>,
}

/// 入れ子の関数を持つ関数の生成が使う表。
#[derive(Default)]
pub(super) struct CellTables {
    /// 直接呼べる入れ子の関数（[`lift::LiftedCalls`]）。入れ子の定義か `static mut` を持つ関数と、入れ子の関数の全部が鍵にある
    pub(super) calls: lift::LiftedCalls,
    pub(super) frames: Frames,
    pub(super) rows: Vec<ClosureRow>,
    pub(super) task_rows: Vec<tasks::TaskRow>,
    /// 入れ子の関数・`async` の本体の、捕まえた変数の仮引数を除いた仮引数の数（`async` の本体は 0）
    pub(super) own_params: HashMap<String, usize>,
}

impl CellTables {
    /// 関数 `symbol`（仮引数 `params`・解析 `frame`）の表と、その中の機械語にする入れ子の関数（`eligible` の後ろ・外側が先）を足す。
    pub(super) fn add<'a>(&mut self, symbol: &str, params: &[Param], frame: Option<&'a lift::Frame<'a>>, eligible: &mut Vec<EligibleFn<'a>>) {
        self.add_calls(symbol, frame, None);
        self.add_frame(symbol, params, frame);
        for d in frame.map_or(&[][..], |f| &f.defs).iter().filter(|d| d.why.is_none()) {
            eligible.push(EligibleFn {
                symbol: d.symbol.clone(),
                orig_name: d.name,
                class_name: None,
                params: &d.params,
                return_type: d.return_type,
                body: d.body,
                is_gen: d.is_gen(),
                internal: true,
            });
            self.own_params.insert(d.symbol.clone(), d.params.len() - d.extra_args().len());
            let inner = d.frame.as_deref();
            self.add(&d.symbol, &d.params, inner, eligible);
            // 本体の中の再帰
            self.add_calls(&d.symbol, inner, d.recursion.then(|| (d.name.to_string(), (d.symbol.clone(), d.extra_args()))));
        }
        for t in frame.map_or(&[][..], |f| &f.tasks) {
            eligible.push(EligibleFn {
                symbol: t.symbol.clone(),
                // 枠の名前は、VM が走らせるタスクの本体と同じ
                orig_name: module_init::FRAME,
                class_name: None,
                params: &t.params,
                return_type: None,
                body: t.body,
                is_gen: false,
                internal: true,
            });
            self.own_params.insert(t.symbol.clone(), 0);
            self.add(&t.symbol, &t.params, t.frame.as_deref(), eligible);
        }
    }

    fn add_calls(&mut self, symbol: &str, frame: Option<&lift::Frame>, own: Option<(String, (String, Vec<String>))>) {
        let mut calls = frame.map(lift::Frame::direct_calls).unwrap_or_default();
        calls.extend(own);
        self.calls.insert(symbol.to_string(), calls);
    }

    fn add_frame(&mut self, symbol: &str, params: &[Param], frame: Option<&lift::Frame>) {
        if !frame.is_some_and(lift::Frame::framed) && !params.iter().any(|p| lift::cell_param_num(p).is_some()) {
            return;
        }
        let mut info = FrameInfo::default();
        if let Some(f) = frame {
            info.cells = f.cells.clone();
            for t in &f.tasks {
                let params = t.params.iter().map(|p| p.name.clone()).zip(t.sources.iter().copied()).collect();
                info.tasks.insert(t.stmt as *const Stmt as usize, (self.task_rows.len(), params));
                self.task_rows.push(tasks::TaskRow::new(t));
            }
            for d in f.defs.iter().filter(|d| d.value) {
                let plan = DefPlan {
                    row: self.rows.len(),
                    captures: d.captures.iter().map(|(n, k, _)| (n.clone(), *k)).collect(),
                    merge: d.merge,
                    link: d.link.clone(),
                };
                info.defs.insert(d.stmt as *const Stmt as usize, plan);
                self.rows.push(ClosureRow {
                    index: d.index,
                    name: shown_name(d.name).to_string(),
                    symbol: d.why.is_none().then(|| d.symbol.clone()),
                    is_gen: d.is_gen(),
                    captures: d.captures.iter().map(|(n, k, native)| (shown_name(n).to_string(), *k, *native)).collect(),
                });
            }
        }
        self.frames.insert(symbol.to_string(), info);
    }
}

/// 定義の行 1 つ（DLL の定数）。
pub(super) struct ClosureRow {
    /// 構文木の定義の番号（[`crate::nested_defs`]）
    pub(super) index: usize,
    pub(super) name: String,
    /// 機械語の本体のシンボル。`None` なら本体は VM が走らせる
    pub(super) symbol: Option<String>,
    /// `gen` か（入口は `@{symbol}_gen`・`gens.rs`）
    pub(super) is_gen: bool,
    /// 捕まえる名前・種類・機械語の本体の仮引数か（既定値の式だけが読む名前は、仮引数にしない）
    pub(super) captures: Vec<(String, CapKind, bool)>,
}

impl ClosureRow {
    /// 名前と種類の並びの定数 `table`（要素は `{ ptr 名前, i64 長さ, i64 種類 }`）の (IR, 参照)。空なら `null`。
    pub(super) fn names_ir<'n>(
        table: &str,
        names: impl Iterator<Item = (&'n str, i64)>,
        name_ptr: &mut impl FnMut(&str) -> String,
    ) -> (String, String) {
        let items: Vec<String> =
            names.map(|(n, code)| format!("{{ ptr, i64, i64 }} {{ {}, i64 {}, i64 {code} }}", name_ptr(n), n.len())).collect();
        if items.is_empty() {
            return (String::new(), "ptr null".to_string());
        }
        let decl = format!("{table} = private constant [{} x {{ ptr, i64, i64 }}] [{}], align 8\n", items.len(), items.join(", "));
        (decl, format!("ptr {table}"))
    }
}

/// 定義の行と表の IR。`name_ptr` は名前を DLL の定数にする（`ptr @_sN`）。行が無ければ空。
///
/// 行は `{ i64 番号, ptr 名前, i64 長さ, ptr 入口, i64 捕まえる数, ptr 捕まえる名前の配列 }`、配列の要素は `{ ptr 名前, i64 長さ, i64 種類 }`
/// （種類は [`CapKind::code`]。機械語の仮引数でないものは [`crate::arc_format::CAPTURE_ENV_ONLY`] を足す）。読む側は `callbacks/closures.rs`。
pub(super) fn rows_ir(rows: &[ClosureRow], mut name_ptr: impl FnMut(&str) -> String, windows: bool) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for (k, r) in rows.iter().enumerate() {
        let caps = r.captures.iter().map(|(n, kind, native)| {
            (n.as_str(), kind.code() + if *native { 0 } else { crate::arc_format::CAPTURE_ENV_ONLY })
        });
        let (decl, caps_ptr) = ClosureRow::names_ir(&format!("@_ar_clo{k}_caps"), caps, &mut name_ptr);
        out.push_str(&decl);
        let suffix = if r.is_gen { "gen" } else { "tl" };
        let entry = r.symbol.as_ref().map_or("ptr null".to_string(), |s| format!("ptr @{s}_{suffix}"));
        out.push_str(&format!(
            "@_ar_clo{k} = private constant {{ i64, ptr, i64, ptr, i64, ptr }} {{ i64 {}, {}, i64 {}, {entry}, i64 {}, {caps_ptr} }}, align 8\n",
            r.index,
            name_ptr(&r.name),
            r.name.len(),
            r.captures.len(),
        ));
    }
    let ptrs: Vec<String> = (0..rows.len()).map(|k| format!("ptr @_ar_clo{k}")).collect();
    out.push_str(&format!(
        "@{ROWS_TABLE} = {}constant {{ i64, [{n} x ptr] }} {{ i64 {n}, [{n} x ptr] [{}] }}, align 8\n",
        if windows { "dllexport " } else { "" },
        ptrs.join(", "),
        n = rows.len(),
    ));
    out
}

impl GenCtx<'_> {
    /// `name` が関数のローカル（セルに置いたものを含む）か。
    pub(in crate::partial_compiler::llvm_codegen) fn is_local(&self, name: &str) -> bool {
        self.locals.contains_key(name) || self.cells.contains_key(name)
    }

    /// 今出している関数が、セルに置く変数か値として持つ入れ子の関数を持つか。
    pub(super) fn is_framed(&self, symbol: &str) -> bool {
        self.frames.contains_key(symbol)
    }

    /// 関数を出し始める所: 宣言したらセルに置く名前を覚える。
    pub(super) fn begin_cells(&mut self, symbol: &str) {
        self.cell_names = self.frames.get(symbol).map(|f| f.cells.keys().cloned().collect()).unwrap_or_default();
    }

    /// 仮引数 `i` が捕まえたセルのポインタなら、値の代わりにそれを受け取って真を返す。
    pub(super) fn bind_cell_param(&mut self, i: usize, p: &Param) -> bool {
        let Some(num) = lift::cell_param_num(p) else { return false };
        let al = format!("%_cellp_{i}");
        self.ea(&format!("{al} = alloca ptr, align 8"));
        let r = self.fresh_reg();
        self.ec(&format!("{r} = inttoptr i64 %_h{i} to ptr"));
        self.ec(&format!("store ptr {r}, ptr {al}, align 8"));
        self.cells.insert(p.name.clone(), (al, num));
        true
    }

    /// 捕まえられる `mut` の仮引数を、本体の前でセルに置く。
    pub(super) fn promote_params(&mut self, params: &[Param]) {
        for p in params {
            if self.cell_names.contains(&p.name) && !self.cells.contains_key(&p.name) {
                self.promote_to_cell(&p.name);
            }
        }
    }

    /// 文 `stmt` が宣言した名前のうち、捕まえられるものをセルに置く。
    pub(super) fn promote_declared(&mut self, stmt: &Stmt) {
        if self.cell_names.is_empty() || !matches!(stmt, Stmt::Let(..) | Stmt::Mut(..) | Stmt::Const(..) | Stmt::LetTuple { .. }) {
            return;
        }
        let mut names = Vec::new();
        crate::decl_names::each_declared_name(stmt, &mut |n, _, _| {
            if self.cell_names.contains(n) {
                names.push(n.to_string());
            }
        });
        for n in names {
            self.promote_to_cell(&n);
        }
    }

    /// ローカル `name` の値を新しいセルへ移し、以降はセルを読み書きする。
    pub(super) fn promote_to_cell(&mut self, name: &str) {
        let num = self.frames.get(&self.lift_fn).and_then(|f| f.cells.get(name)).copied().flatten();
        let (v, t) = self.load_var(name);
        assert!(self.locals.contains_key(name), "the captured variable '{name}' has a plain local slot");
        let h = self.to_handle(&v, t);
        let slot = self.new_owned_slot("", super::owned::ObjTy::Cell);
        let cell = self.call_cb(CB_CELL_NEW, &[format!("i64 {h}")]);
        self.ec(&format!("store ptr {cell}, ptr {slot}, align 8"));
        self.forget_local(name);
        self.cells.insert(name.to_string(), (slot, num));
    }

    fn forget_local(&mut self, name: &str) {
        self.locals.remove(name);
        self.sound_locals.remove(name);
        if let Some(&s) = self.name_to_slot.get(name) {
            if let Some(e) = self.locals_by_slot.get_mut(s as usize) {
                *e = None;
            }
        }
    }

    /// `static mut name = value`: 宣言の位置のセルを借りる。まだ無ければ、初期値の式を評価して作る（VM の `Op::StaticLoad` / `StaticStore` と同じ）。
    pub(super) fn gen_static(&mut self, stmt: &Stmt, name: &str, ann: Option<&str>, value: &Expr) {
        let al = format!("%_stat{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{al} = alloca ptr, align 8"));
        let Stmt::Static(.., span, args) = stmt else { unreachable!("gen_static is called with a `static mut` declaration") };
        let key = crate::ast::static_key(span, args.as_deref(), |file| src_names::baked_name(&self.src_file, file));
        let (file, len) = self.baked_file_const(&key.file, &span.file);
        let site = [file, format!("i32 {len}"), format!("i32 {}", span.line), format!("i32 {}", span.col)];
        let found = self.call_cb(CB_STATIC_CELL, &site);
        self.ec(&format!("store ptr {found}, ptr {al}, align 8"));
        let none = self.fresh_reg();
        self.ec(&format!("{none} = icmp eq ptr {found}, null"));
        let (b_make, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&none, &b_make, &b_done);
        self.start_block(&b_make);
        let (v, t) = self.gen_expr(value);
        // `static mut x: float = 1` の値は `float`（VM の `coerce_binding` と同じ・open_bugs.md の #57）
        let is_float = ann.is_some_and(|a| crate::ast::c_abi_base_type(a).unwrap_or(a) == "float");
        let (v, t) = if is_float { (self.to_f64(&v, t), Ty::Float) } else { (v, t) };
        let h = self.to_handle(&v, t);
        let made = self.call_cb(CB_STATIC_CREATE, &site.into_iter().chain([format!("i64 {h}")]).collect::<Vec<_>>());
        self.ec(&format!("store ptr {made}, ptr {al}, align 8"));
        self.br(&b_done);
        self.start_block(&b_done);
        let num = super::module_globals::declared_num(stmt, self.annotations);
        self.cells.insert(name.to_string(), (al, num));
    }

    /// セル `name` の中の値のポインタ（`i64`・捕まえる側へ渡す形）。
    pub(super) fn cell_bits(&mut self, name: &str) -> String {
        let (al, _) = self.cells.get(name).cloned().unwrap_or_else(|| panic!("'{name}' is not a captured variable here"));
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {al}, align 8"));
        let r = self.fresh_reg();
        self.ec(&format!("{r} = ptrtoint ptr {p} to i64"));
        r
    }

    /// 入れ子の `fn` / `gen` の定義の文。直接の呼び出しにしか使わない関数（計画に無い）なら何も出さない。
    pub(super) fn gen_nested_def(&mut self, stmt: &Stmt) {
        let key = stmt as *const Stmt as usize;
        let Some(plan) = self.frames.get(&self.lift_fn).and_then(|f| f.defs.get(&key)).cloned() else { return };
        let name = crate::nested_defs::def_name(stmt).expect("a plan belongs to a `fn` / `gen` definition").to_string();
        let caps: Vec<String> = plan
            .captures
            .iter()
            .map(|(n, kind)| match kind {
                // 自分と組の相手の値は、呼び出すときに決まる
                CapKind::SelfFn | CapKind::Sibling(_) => "0".to_string(),
                CapKind::Cell => self.cell_bits(n),
                CapKind::Value | CapKind::Copy => {
                    let (v, t) = self.gen_expr(&lift::capture_ident(n));
                    self.to_handle(&v, t)
                }
            })
            .collect();
        let arr = if caps.is_empty() { "null".to_string() } else { self.spill_handle_array(&caps, "clo") };
        let existing = match plan.merge {
            true => {
                let (v, t) = self.load_var(&name);
                self.to_handle(&v, t)
            }
            false => "-1".to_string(),
        };
        let h = self.call_cb(CB_MAKE_FN, &[
            format!("ptr @_ar_clo{}", plan.row), format!("ptr {arr}"), format!("i32 {}", caps.len()), format!("i64 {existing}"),
        ]);
        let al = self.alloca_var(&name, Ty::Handle);
        self.store_val(Ty::Handle, &h, &al);
        let Some(members) = plan.link else { return };
        let handles: Vec<String> = members.iter().map(|m| self.load_var(m).0).collect();
        let arr = self.spill_handle_array(&handles, "clg");
        self.call_cb(CB_LINK_FNS, &[format!("ptr {arr}"), format!("i32 {}", handles.len())]);
    }
}
