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

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};

use super::*;

/// 関数を出す間に控えるもの（`GenCtx::overwritten`）。
#[derive(Default)]
pub(super) struct Overwritten {
    /// 今の値を生成へ写さずに渡してよいローカル変数（[`overwritten_candidates`]・関数ごと）。
    pub(super) cands: HashSet<String>,
    /// いま値を出している代入 `x = C(..)` / `r.f = C(..)`: (右辺の引数の配列のポインタ, 代入先)。
    now: Option<(usize, Place)>,
    /// `x = C(.., x, ..)` の引数に渡した `x` の今の値のレジスタ。
    regs: HashSet<String>,
    /// `r.f = C(..)` の右辺の中で、フィールドの値を新しいアリーナのスロットへ積んだ読み出し（`CB_GET_ATTR_IC`）のレジスタ → `r.f` の今の値を渡す引数か。
    fields: HashMap<String, bool>,
}

impl Overwritten {
    /// 本体を出し始める前に、前に出した本体の控えを消す（`cands` は [`GenCtx::overwritten`] を作り直す所が入れ直す）。
    pub(super) fn clear(&mut self) {
        self.now = None;
        self.regs.clear();
        self.fields.clear();
    }

    /// レジスタ `v` が、書き換えるフィールドの今の値を渡す引数か（`ArArg` の種類 4）。
    pub(super) fn is_field_arg(&self, v: &str) -> bool {
        self.fields.get(v) == Some(&true)
    }
}

/// 代入先。
enum Place {
    /// 候補のローカル変数（[`overwritten_candidates`]）
    Local(String),
    /// ふつうのフィールド（[`GenCtx::plain_field_path`] の文字列）
    Field(String),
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
    /// `name = value` の値を出す。`value` がクラスの生成で `name` が候補（[`overwritten_candidates`]）なら、引数の `name` を控えさせる
    /// （[`Self::mark_overwritten_args`]）。
    pub(super) fn gen_assigned_value(&mut self, name: &str, value: &Expr) -> (String, Ty) {
        if let Expr::Call { args, .. } = value {
            if !args.is_empty() && self.overwritten.cands.contains(name) && !self.typed_mode && !self.blk_mode {
                self.overwritten.now = Some((args.as_ptr() as usize, Place::Local(name.to_string())));
            }
        }
        let r = self.gen_expr(value);
        self.overwritten.now = None;
        r
    }

    /// `r.f = value` の値を出す前に呼ぶ。`value` がクラスの生成で `r.f` がふつうのフィールドなら、引数の `r.f` を控えさせる
    /// （[`Self::mark_overwritten_args`]）。当てはまらなければ、前の文の控えを消す。
    pub(super) fn note_overwritten_field(&mut self, target: &Expr, value: &Expr) {
        self.overwritten.now = match value {
            Expr::Call { args, .. } if !args.is_empty() && !self.typed_mode && !self.blk_mode => {
                self.plain_field_path(target).map(|p| (args.as_ptr() as usize, Place::Field(p)))
            }
            _ => None,
        };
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

    /// 代入 `r.f = C(..)` の右辺を出している間に、`CB_GET_ATTR_IC` がフィールドの値を積んだレジスタ `r` を控える。値は新しいスロットにあり、
    /// 生成コードはほかの所でそのスロットを読まない（引数の式ごとに読み直す）ので、生成のコールバックが取り出してよい。
    pub(super) fn note_field_value(&mut self, r: &str) {
        if matches!(self.overwritten.now, Some((_, Place::Field(_)))) {
            self.overwritten.fields.insert(r.to_string(), false);
        }
    }

    /// クラスの生成（書いた引数 `args`・評価済みの `vals`）が代入 `x = C(..)` / `r.f = C(..)` の右辺そのものなら、代入先の今の値を渡す引数の
    /// レジスタを控える。型がこのモジュールの外のクラスでもよいが、インスタンスか `None` と分かるものだけ（`list` などはポインタを覚える経路が別にある）。
    pub(super) fn mark_overwritten_args(&mut self, args: &[CallArg], vals: &[(String, Ty)]) {
        // 引数の配列のポインタで、右辺そのものの呼び出しと照らす（右辺の引数の中の生成と取り違えない）
        let Some((_, place)) = self.overwritten.now.take_if(|(at, _)| *at == args.as_ptr() as usize) else { return };
        if args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return;
        }
        // 後ろから見て、フィールドの値を変えうる引数に当たったら、それより前は控えない（変数は、候補の条件が引数の中の代入を外している）
        for (a, (v, vt)) in args.iter().zip(vals).rev() {
            let e = a.expr();
            let instance = *vt == Ty::Handle && self.static_type(e).is_some_and(is_instance_or_none);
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

/// `t` が、クラスのインスタンスか `None` だけの型か（`Node`・`Option[Node]`・絞り込んだ `None`）。
fn is_instance_or_none(t: &T) -> bool {
    match t {
        T::NamedInstance(_) | T::None => true,
        T::Union(ts) => ts.iter().all(is_instance_or_none),
        _ => false,
    }
}
