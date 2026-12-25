// llvm_codegen/overwritten_args.rs — `head = Node(i, head)` の `head` を写さずに生成へ渡す（open_bugs.md の #6・2026-12-23）。
//
// 生成の引数が、その文が書き換える変数の今の値なら、文を終えると変数の参照は無くなる。生成のコールバックへそう知らせ
// （`ArgOrigins::overwritten`）、入れ子の値をたどらずに格納させる。知らせないと、変数と共有しているとみなして、つなぐたびに連なり全体を写した。
//
// 知らせ方: 生成のコールバックのフラグ `built`（bit i = 引数 i が生成の結果）を、作りたてのフラグ `fresh` 無しで立てる（[`GenCtx::overwritten_mask`]）。
// 生成の結果はいつも `fresh` も立つので、組み合わせで見分けられる。⚠ この組み合わせを知らない exe は「生成の結果で、参照カウントが 1」を確かめて外れ、
// 今までどおり写す（結果は同じ・`OBJECT_LAYOUT` は変えなくてよい）。
//
// ⚠ コンパイル済みコードの変数はアリーナのスロットのハンドルで、同じスロットのハンドルをほかの所が持っていても参照カウントに出ない。そこで、変数の
// ハンドルがほかの所に残らないと分かる変数（[`overwritten_candidates`]）だけを対象にする:
// - 関数の中で 1 度だけ `mut` で宣言した変数（仮引数は、呼んだ側の変数のハンドルそのものなので外す）
// - 文をまたいで値を持ち続ける所に現れない: `for` の対象・`match` の対象・`const` の初期化式・`let a, let b = ..`・`yield` など・
//   ブロック式の中・`finally` の中・`finally` を持つ `try` の中の `return`・入れ子の関数や `async` の本体
//
// 今の値が右辺の入れ子の中にある形（`t = T(Wrap(t), 1)`・`b = Box([b])`・`self.d = {"k": self.d}`）は [`GenCtx::note_nested_value`]
// （open_bugs.md の #79）。

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::init_moves::InitMoves;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};

use super::*;

/// 関数を出す間に控えるもの（`GenCtx::overwritten`）。
#[derive(Default)]
pub(super) struct Overwritten {
    /// 今の値を生成へ写さずに渡してよいローカル変数（[`overwritten_candidates`]・関数ごと）。
    pub(super) cands: HashSet<String>,
    /// いま値を出している代入 `x = ..` / `r.f = ..` の、代入先の今の値を渡す所。
    now: Option<Now>,
    /// `x = C(.., x, ..)` の引数に渡した `x` の今の値のレジスタ。
    regs: HashSet<String>,
    /// `r.f = C(..)` の右辺の中で、フィールドの値を新しいアリーナのスロットへ積んだ読み出し（`CB_GET_ATTR_IC`）のレジスタ → `r.f` の今の値を渡す引数か。
    fields: HashMap<String, bool>,
    /// 代入先の今の値を中に持つリテラルを、生成の引数に渡したレジスタ（`b = Box([b])` の `[b]`）。
    holders: HashSet<String>,
}

/// 代入の右辺の中の、代入先の今の値を渡す所（式と引数の配列は、AST のポインタで照らす）。
struct Now {
    place: Place,
    /// 値そのものを引数に取る生成（引数の配列）
    direct: Option<usize>,
    /// 値を中に持つリテラルを引数に取る生成（引数の配列, 引数の番号）
    literals: Vec<(usize, usize)>,
    /// 値そのものを要素に持つリテラルの、その要素の式
    item: Option<usize>,
}

impl Now {
    fn new(place: Place) -> Now {
        Now { place, direct: None, literals: Vec::new(), item: None }
    }
}

impl Overwritten {
    /// 本体を出し始める前に、前に出した本体の控えを消す（`cands` は [`GenCtx::overwritten`] を作り直す所が入れ直す）。
    pub(super) fn clear(&mut self) {
        self.now = None;
        self.regs.clear();
        self.fields.clear();
        self.holders.clear();
    }

    /// レジスタ `v` が、代入先の今の値を中に持つリテラルか。
    pub(super) fn is_holder(&self, v: &str) -> bool {
        self.holders.contains(v)
    }

    /// レジスタ `v` が、書き換えるフィールドの今の値を渡す引数か（`ArArg` の種類 4）。
    pub(super) fn is_field_arg(&self, v: &str) -> bool {
        self.fields.get(v) == Some(&true)
    }
}

/// 代入先。
#[derive(Clone)]
enum Place {
    /// 候補のローカル変数（[`overwritten_candidates`]）
    Local(String),
    /// ふつうのフィールド（[`GenCtx::plain_field_path`] の文字列）
    Field(String),
    /// 置き場のある変数（最上位の変数・捕まえた変数・`static mut`・[`GenCtx::place_of`]）。フィールドと同じく、読むたびに値を新しいスロットへ積み、
    /// 利用者のほかのコードからも届く
    Global(String),
}

/// 本体を走査して集めたもの（[`overwritten_candidates`] の材料）。
///
/// - `decls`: 名前ごとの宣言の数（仮引数・`for` の変数・入れ子の関数の中も数える）
/// - `muts`: 関数の中の `mut` の宣言の名前
/// - `held`: 値のハンドルが文をまたいで残りうる所に現れた名前
/// - `finally_depth`: いま中にいる、`finally` を持つ `try` の数（`return` の値を持ったまま `finally` の本体が走る）
#[derive(Default)]
struct Scan {
    decls: HashMap<String, usize>,
    muts: HashSet<String>,
    held: HashSet<String>,
    finally_depth: usize,
}

impl Scan {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }

    /// 文の配列を走査する。`held` は、ここに現れた名前を全部外すか。
    fn stmts(&mut self, body: &[Stmt], held: bool) {
        for st in body {
            self.stmt(st, held);
        }
    }

    fn stmt(&mut self, stmt: &Stmt, held: bool) {
        crate::decl_names::each_declared_name(stmt, &mut |n, _, _| self.declare(n));
        // この文の式の値が、文の本体を実行している間や、文の後まで残りうるか
        let keeps = match stmt {
            Stmt::Mut(name, ..) => {
                self.muts.insert(name.clone());
                false
            }
            Stmt::Let(..) | Stmt::Assign { .. } | Stmt::CompoundAssign { .. } | Stmt::AttrAssign { .. } | Stmt::AttrCompoundAssign { .. } => false,
            Stmt::Expr(..) | Stmt::If { .. } | Stmt::While { .. } => false,
            Stmt::Return(..) => self.finally_depth > 0,
            // ⚠ ほかの文（`for`・`match`・`const`・`return`・`raise` など）は全部「残りうる」とする（外すだけなら今までどおり写すので安全）
            _ => true,
        };
        let finally = match stmt {
            Stmt::Try { finally_body: Some(b), .. } => Some(b.as_ptr()),
            _ => None,
        };
        self.finally_depth += usize::from(finally.is_some());
        crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.expr(e, held || keeps),
            StmtPart::Control(b) => self.stmts(b, held || finally == Some(b.as_ptr())),
            StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) => self.declare(n),
            StmtPart::TargetName(n) => {
                if held || keeps {
                    self.held.insert(n.to_string());
                }
            }
            StmtPart::FnBody { params, body } => {
                for p in params {
                    self.declare(&p.name);
                }
                self.stmts(body, true);
            }
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => self.stmts(b, true),
            // 別のモジュールの本体（このフレームの名前とは無関係）
            StmtPart::ModuleBody(_) => {}
        });
        self.finally_depth -= usize::from(finally.is_some());
    }

    fn expr(&mut self, expr: &Expr, held: bool) {
        if held {
            if let Some(n) = ident_name(expr) {
                self.held.insert(n.to_string());
            }
        }
        crate::expr_walk::each_subpart(expr, &mut |part| match part {
            SubPart::Plain(e) => self.expr(e, held),
            // ブロック式の条件・対象・本体（外の式の途中の値が残っている間に走る）
            SubPart::Control(e) | SubPart::MatchPattern(e) => self.expr(e, true),
            SubPart::Body(b) => self.stmts(b, true),
            SubPart::ForTarget(n) => self.declare(n),
        });
    }
}

/// 関数（仮引数 `params`・本体 `body`）の、今の値を生成へ写さずに渡してよいローカル変数。
pub(super) fn overwritten_candidates(params: &[Param], body: &[Stmt]) -> HashSet<String> {
    let mut s = Scan::default();
    for p in params {
        s.declare(&p.name);
    }
    s.stmts(body, false);
    let Scan { decls, muts, held, .. } = s;
    muts.into_iter().filter(|n| decls.get(n) == Some(&1) && !held.contains(n)).collect()
}

impl GenCtx<'_> {
    /// `name = value` の値を出す。`name` が候補（[`overwritten_candidates`]）なら、`value` の中の `name` を控えさせる
    /// （[`Self::mark_overwritten_args`]）。
    pub(super) fn gen_assigned_value(&mut self, name: &str, value: &Expr) -> (String, Ty) {
        if self.overwritten.cands.contains(name) {
            self.note_overwritten(Place::Local(name.to_string()), value);
        }
        let r = self.gen_expr(value);
        self.overwritten.now = None;
        r
    }

    /// `r.f = value` の値を出す前に呼ぶ。`r.f` がふつうのフィールドなら、`value` の中の `r.f` を控えさせる
    /// （[`Self::mark_overwritten_args`]）。当てはまらなければ、前の文の控えを消す。
    pub(super) fn note_overwritten_field(&mut self, target: &Expr, value: &Expr) {
        self.overwritten.now = None;
        if let Some(p) = self.plain_field_path(target) {
            self.note_overwritten(Place::Field(p), value);
        }
    }

    /// 置き場のある変数への代入 `name = value` の値を出す（[`Self::gen_assigned_value`] の、最上位の変数・捕まえた変数・`static mut` の版）。
    pub(super) fn gen_global_assigned_value(&mut self, name: &str, value: &Expr) -> (String, Ty) {
        self.overwritten.now = None;
        self.note_overwritten(Place::Global(name.to_string()), value);
        let r = self.gen_expr(value);
        self.overwritten.now = None;
        r
    }

    /// 代入 `place = value` の、代入先の今の値を渡す所を控える（当てはまらなければ何も控えない）。
    fn note_overwritten(&mut self, place: Place, value: &Expr) {
        if self.typed_mode || self.blk_mode {
            return;
        }
        let mut now = Now::new(place);
        if !(self.value_uses(value, &now.place) == 1 && self.note_nested_value(value, false, &mut now)) {
            now = Now::new(now.place);
            // 右辺そのものの生成の引数（何回現れてもよい・生成のコールバックが参照カウントを確かめる）
            if let Expr::Call { args, .. } = value {
                now.direct = (!args.is_empty()).then_some(args.as_ptr() as usize);
            }
        }
        self.overwritten.now = (now.direct.is_some() || now.item.is_some()).then_some(now);
    }

    /// 式 `e` が、代入先 `place` の今の値を読むだけの式か。
    fn is_place_value(&self, e: &Expr, place: &Place) -> bool {
        match place {
            Place::Local(name) | Place::Global(name) => ident_name(e) == Some(name.as_str()),
            Place::Field(p) => self.plain_field_path(e).as_deref() == Some(p),
        }
    }

    /// 代入先の値が `e` に現れる回数。文を持つ式があれば、分からないので 2 以上にする。
    fn value_uses(&self, e: &Expr, place: &Place) -> usize {
        let mut n = usize::from(self.is_place_value(e, place));
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => n += self.value_uses(e, place),
            SubPart::Body(_) | SubPart::ForTarget(_) => n += 2,
        });
        n
    }

    /// 右辺の中の式 `e`（代入先の今の値が 1 回だけ現れる）から、値までの経路を控える。`inside` は、右辺そのものでないか。値を写さずに渡せない形
    /// なら偽:
    /// - 囲む生成は、このモジュールの、値をフィールドへ入れるだけのクラス（[`Self::keeps_arg`]。右辺そのものの生成が値を直接取るなら、どのクラスでもよい）
    /// - リテラルのほかの部分は、数・文字列（実行時に、参照カウント 2 の要素を代入先の値とみなす・`Interpreter::is_literal_of_overwritten`）
    /// - フィールドと置き場のある変数は利用者のほかのコードから届くので、ほかの部分の評価が利用者のコードを走らせない
    fn note_nested_value(&self, e: &Expr, inside: bool, now: &mut Now) -> bool {
        use crate::ast::{DictEntry, SeqEntry};
        let reachable = !matches!(now.place, Place::Local(_));
        match e {
            Expr::Call { func, args, .. } if args.iter().all(|a| matches!(a, CallArg::Positional(_))) => {
                let Some(at) = args.iter().position(|a| self.value_uses(a.expr(), &now.place) > 0) else { return false };
                let (list, arg) = (args.as_ptr() as usize, args[at].expr());
                let direct = self.is_place_value(arg, &now.place);
                if direct && !inside {
                    now.direct = Some(list);
                    return true;
                }
                if !ident_name(func).is_some_and(|c| self.keeps_arg(c, at, args.len(), reachable)) {
                    return false;
                }
                if reachable && !args.iter().enumerate().all(|(i, a)| i == at || self.effect_free_value(a.expr())) {
                    return false;
                }
                if direct {
                    now.direct = Some(list);
                    return true;
                }
                if !matches!(arg, Expr::Call { .. }) {
                    now.literals.push((list, at));
                }
                self.note_nested_value(arg, true, now)
            }
            Expr::List(items, _) | Expr::Tuple(items) => {
                let items: Option<Vec<&Expr>> = items.iter().map(|i| if let SeqEntry::Item(e) = i { Some(e) } else { None }).collect();
                items.is_some_and(|items| self.note_literal_item(&items, &items, now))
            }
            Expr::Dict(entries, _) => {
                let pairs: Option<Vec<(&Expr, &Expr)>> =
                    entries.iter().map(|p| if let DictEntry::Pair(k, v) = p { Some((k, v)) } else { None }).collect();
                let Some(pairs) = pairs else { return false };
                let all: Vec<&Expr> = pairs.iter().flat_map(|(k, v)| [*k, *v]).collect();
                let vals: Vec<&Expr> = pairs.iter().map(|(_, v)| *v).collect();
                self.note_literal_item(&vals, &all, now)
            }
            _ => false,
        }
    }

    /// [`Self::note_nested_value`] の、リテラルの部分。`vals` は値になる部分、`all` はキーも含めた全部の部分。
    fn note_literal_item(&self, vals: &[&Expr], all: &[&Expr], now: &mut Now) -> bool {
        let Some(at) = vals.iter().find(|e| self.value_uses(e, &now.place) > 0) else { return false };
        let plain = |e: &&Expr| std::ptr::eq(*e, *at) || self.effect_free_value(e) && (self.sound_plain(e) || self.numeric_leaf(e));
        if !all.iter().all(plain) {
            return false;
        }
        if self.is_place_value(at, &now.place) {
            now.item = Some(*at as *const Expr as usize);
            return true;
        }
        self.note_nested_value(at, true, now)
    }

    /// `class` が、このモジュールの、引数 `arg`（全部で `n_args` 個）をフィールドへ入れるだけのクラスか: 合成した `__init__` か、手で書いた
    /// `__init__` がその仮引数を格納するだけのもの（`InitMoves::keeps`・open_bugs.md の #105。`reachable` は、代入先に利用者のほかのコードから
    /// 届くか）。束縛でも利用者のコードは走らない（引数を `__cast__` で変える呼び出しを持つ関数はコンパイルしない・`ARG_CAST`）。
    fn keeps_arg(&self, class: &str, arg: usize, n_args: usize, reachable: bool) -> bool {
        let Some(sc) = self.slot_classes.get(class).filter(|_| self.is_module_construct(class) && !self.copy_hook_classes.contains(class)) else { return false };
        sc.auto_init.is_some() || InitMoves::pick(&sc.init_moves, n_args).is_some_and(|m| m.keeps(arg, reachable))
    }

    /// リテラルの部分 `items`（評価済みの `vals`）の中に、代入先のフィールドの今の値を読んだものがあれば、リテラルを作るコールバックがスロットから
    /// 取り出すように控えて、その番号を返す（取り出さないと、アリーナのスロットが持つ参照の分だけ共有していると見える）。
    pub(super) fn mark_overwritten_item(&mut self, items: &[&Expr], vals: &[(String, Ty)]) -> Option<usize> {
        let item = self.overwritten.now.as_ref()?.item?;
        let i = items.iter().position(|e| *e as *const Expr as usize == item)?;
        let taken = self.overwritten.fields.get_mut(&vals[i].0)?;
        *taken = true;
        Some(i)
    }

    /// `r.a.b`（`r` は変数）が、このモジュールのクラスのふつうのフィールドだけをたどるなら、その文字列（読んでも利用者のコードは走らず、同じ文の中で
    /// 書き換わらなければ同じ値）。property・Python のオブジェクトの属性・ほかのモジュールのクラスは `None`。
    fn plain_field_path(&self, e: &Expr) -> Option<String> {
        let Expr::Attr { object, attr, node_id, .. } = e else { return None };
        let class = self.receiver_class(object)?.class;
        let declared = self.slot_classes.get(&class).is_some_and(|sc| sc.fields.iter().any(|(f, _)| f == attr));
        if !declared || self.annotations.py_read(*node_id).is_some() {
            return None;
        }
        let root = match ident_name(object) {
            Some(n) => n.to_string(),
            None => self.plain_field_path(object)?,
        };
        Some(format!("{root}.{attr}"))
    }

    /// 代入 `r.f = C(..)` の右辺を出している間に、`CB_GET_ATTR_IC` がフィールドの値を積んだレジスタ `r`（置き場のある変数への代入なら、変数の値を
    /// 積んだもの）を控える。値は新しいスロットにあり、
    /// 生成コードはほかの所でそのスロットを読まない（引数の式ごとに読み直す）ので、生成のコールバックが取り出してよい。
    pub(super) fn note_field_value(&mut self, r: &str) {
        if matches!(self.overwritten.now, Some(Now { place: Place::Field(_) | Place::Global(_), .. })) {
            self.overwritten.fields.insert(r.to_string(), false);
        }
    }

    /// クラスの生成（書いた引数 `args`・評価済みの `vals`）が代入 `x = C(..)` / `r.f = C(..)` の右辺そのものなら、代入先の今の値を渡す引数の
    /// レジスタを控える。型がこのモジュールの外のクラスでもよいが、インスタンスか `None` と分かるものと `Any` だけ（`list` などはポインタを覚える
    /// 経路が別にある）。値を中に持つリテラルを渡す引数も控える。
    pub(super) fn mark_overwritten_args(&mut self, args: &[CallArg], vals: &[(String, Ty)]) {
        // 引数の配列のポインタで、控えた呼び出しと照らす（右辺の中のほかの生成と取り違えない）
        let at = args.as_ptr() as usize;
        let Some(now) = self.overwritten.now.as_mut() else { return };
        for (_, i) in now.literals.iter().filter(|(list, _)| *list == at) {
            self.overwritten.holders.insert(vals[*i].0.clone());
        }
        if now.direct.take_if(|list| *list == at).is_none() {
            return;
        }
        let place = now.place.clone();
        if args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return;
        }
        // 後ろから見て、フィールドの値を変えうる引数に当たったら、それより前は控えない（変数は、候補の条件が引数の中の代入を外している）
        for (a, (v, vt)) in args.iter().zip(vals).rev() {
            let e = a.expr();
            let instance = *vt == Ty::Handle && self.static_type(e).is_some_and(is_instance_or_any);
            match &place {
                Place::Local(name) => {
                    if instance && ident_name(e) == Some(name.as_str()) {
                        self.overwritten.regs.insert(v.clone());
                    }
                }
                Place::Field(target) => match self.plain_field_path(e) {
                    Some(p) if &p == target => {
                        if let Some(taken) = self.overwritten.fields.get_mut(v).filter(|_| instance) {
                            *taken = true;
                        }
                    }
                    Some(_) => {}
                    None if self.effect_free_value(e) => {}
                    None => return,
                },
                Place::Global(name) if ident_name(e) == Some(name.as_str()) => {
                    if let Some(taken) = self.overwritten.fields.get_mut(v).filter(|_| instance) {
                        *taken = true;
                    }
                }
                Place::Global(_) if self.effect_free_value(e) => {}
                Place::Global(_) => return,
            }
        }
    }

    /// 生成の引数の配列（種類とレジスタ）のうち、書き換える変数の今の値（bit i = 引数 i）。
    pub(super) fn overwritten_mask(&self, words: &[(i64, String)]) -> u32 {
        words
            .iter()
            .enumerate()
            .take(31)
            .filter(|(_, (kind, v))| *kind == 0 && self.overwritten.regs.contains(v))
            .fold(0, |m, (i, _)| m | 1 << i)
    }
}

/// `t` が、クラスのインスタンスか `None` だけの型（`Node`・`Option[Node]`・絞り込んだ `None`）か、`Any` か。
fn is_instance_or_any(t: &T) -> bool {
    match t {
        T::NamedInstance(_) | T::None | T::Any => true,
        T::Union(ts) => ts.iter().all(is_instance_or_any),
        _ => false,
    }
}
