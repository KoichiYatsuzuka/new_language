// llvm_codegen/late_defs.rs — 定義の文より前に走りうる呼び出しを見つける（open_bugs.md の #172）。
//
// 関数の本体は、モジュールの最上位で後から束縛する名前を読める（前方参照）。その関数が、名前の定義の文より前に呼ばれると `NameError` になる。
// 直接の呼び出しは束縛を見ないので、以前は定義の前でも呼べてしまい、VM と答えが違った。例:
//
//     fn f() -> int:
//         return g()      # ここへ来るとき、g は未定義でありうる
//     let x = f()         # NameError: 'g' is not defined
//     fn g() -> int:
//         return 1
//
// 未定義でありうるのは、呼び先の定義より前にある最上位の文が、呼ぶ側を走らせうるときだけ。走らせうるかは、その文が使う名前から、宣言の本体が
// 使う名前へとたどって決める（値の中の関数も、どこかで名前を使って入れてある）。そのときは名前で引いて呼ぶ（`forms.rs`）。ほかは直接呼ぶ。

use crate::ast::{DictEntry, Expr, SeqEntry, Stmt};
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};
use std::collections::{HashMap, HashSet};

/// 最上位の、関数・クラス・import の位置と、それぞれが走りうるようになる位置。
pub(super) struct LateDefs {
    /// 名前 → 束縛する文の番号（2 度束縛するなら後のもの）
    at: HashMap<String, usize>,
    /// 番号 → その文が宣言するものを走らせうる、いちばん前の文の番号（無ければ [`usize::MAX`]）
    first_run: Vec<usize>,
}

impl LateDefs {
    pub(super) fn new(stmts: &[Stmt]) -> LateDefs {
        let mut late = LateDefs { at: HashMap::new(), first_run: vec![usize::MAX; stmts.len()] };
        let mut decls: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, s) in stmts.iter().enumerate() {
            let callable = matches!(s, Stmt::FnDef { .. } | Stmt::GenDef { .. } | Stmt::ClassDef { .. } | Stmt::Import { .. } | Stmt::FromImport { .. });
            crate::decl_names::each_declared_name(s, &mut |n, _, _| {
                if callable {
                    late.at.insert(n.to_string(), i);
                }
                decls.entry(template_base(n).to_string()).or_default().push(i);
            });
        }
        let last = late.at.values().copied().max().unwrap_or(0);
        for (r, s) in stmts.iter().enumerate().take(last).filter(|(_, s)| runs_code(s)) {
            // この文が宣言するものも（`@deco` は、受け取った関数をその場で呼びうる）
            late.first_run[r] = late.first_run[r].min(r);
            let mut todo = vec![s];
            while let Some(s) = todo.pop() {
                let mut names = HashSet::new();
                used_names(std::slice::from_ref(s), &mut names);
                for i in names.iter().filter_map(|n| decls.get(n)).flatten() {
                    if late.first_run[*i] == usize::MAX {
                        late.first_run[*i] = r;
                        todo.push(&stmts[*i]);
                    }
                }
            }
        }
        late
    }

    /// 最上位の `from` 番目の文の中の関数が走るとき、`name` がまだ束縛されていないことがあるか。
    pub(super) fn may_be_unbound(&self, from: usize, name: &str) -> bool {
        self.at.get(name).is_some_and(|&at| from < at && self.first_run[from] < at)
    }
}

/// 具体化の名前（`Box[int]`）なら、テンプレートの名前（使う側は `Box` と型引数に分けて書く）。
fn template_base(name: &str) -> &str {
    name.split('[').next().unwrap_or(name)
}

/// 本体が使う名前を集める（定義なら、その本体・既定値・デコレータ・基底まで。`new_type` は元の型。キャスト `v => T` の `T` も:
/// `new_type` なら作る）。中で束縛した名前との取り違えは、直接呼ぶ箇所を減らすだけなので区別しない。
fn used_names(body: &[Stmt], out: &mut HashSet<String>) {
    for s in body {
        match s {
            Stmt::FnDef { decorators, .. } => decorators.iter().for_each(|d| used_names_in(d, out)),
            Stmt::GenDef { params, .. } => params.iter().filter_map(|p| p.default.as_ref()).for_each(|e| used_names_in(e, out)),
            Stmt::ClassDef { decorators, bases, .. } => {
                decorators.iter().for_each(|d| used_names_in(d, out));
                out.extend(bases.iter().map(|b| template_base(b).to_string()));
            }
            Stmt::NewTypeDef { original, .. } => {
                out.insert(template_base(original).to_string());
            }
            _ => {}
        }
        stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => used_names_in(e, out),
            StmtPart::FnBody { params, body } => {
                params.iter().filter_map(|p| p.default.as_ref()).for_each(|e| used_names_in(e, out));
                used_names(body, out);
            }
            StmtPart::Control(b) | StmtPart::AsyncBody(b) | StmtPart::GenBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => used_names(b, out),
            StmtPart::TargetName(n) => {
                out.insert(n.to_string());
            }
            StmtPart::ModuleBody(_) | StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
        });
    }
}

fn used_names_in(e: &Expr, out: &mut HashSet<String>) {
    match e {
        Expr::Ident { name, .. } => {
            out.insert(template_base(name).to_string());
        }
        Expr::Cast { type_name, .. } => {
            out.extend(type_name.split(|c: char| !(c.is_alphanumeric() || c == '_')).map(str::to_string));
        }
        _ => {}
    }
    expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => used_names_in(x, out),
        SubPart::Body(b) => used_names(b, out),
        SubPart::ForTarget(_) => {}
    });
}

/// 最上位の文 `s` が、走るときに利用者の関数を呼びうるか。
fn runs_code(s: &Stmt) -> bool {
    match s {
        Stmt::FnDef { decorators, .. } => !decorators.is_empty(),
        Stmt::ClassDef { decorators, body, .. } => !decorators.is_empty() || body.iter().any(runs_code),
        Stmt::GenDef { .. }
        | Stmt::TraitDef { .. }
        | Stmt::ProtocolDef { .. }
        | Stmt::NewTypeDef { .. }
        | Stmt::TagDef { .. }
        | Stmt::MetaFnDef { .. }
        | Stmt::Pass
        // import 先のモジュールは、このモジュールの関数の名前を持たない（循環する import で呼び返す形は数えない）
        | Stmt::Import { .. }
        | Stmt::FromImport { .. } => false,
        // 値を束縛する文: 値の式が呼び出しや演算を含むときだけ
        Stmt::Let(..) | Stmt::Mut(..) | Stmt::Const(..) | Stmt::Static(..) | Stmt::LetTuple { .. } | Stmt::Field { .. } | Stmt::EnumDef { .. } => {
            let mut runs = false;
            stmt_walk::each_subpart(s, &mut |p| runs |= !matches!(p, StmtPart::Expr(e) if is_plain_value(e)));
            runs
        }
        // 制御構文・式の文・代入など: 走らせうるとする
        _ => true,
    }
}

/// リテラルと名前と、それを並べた容器だけの式か（演算は、演算子のメソッドを呼びうるので含めない。数の符号だけ許す）。
fn is_plain_value(e: &Expr) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_) | Expr::None | Expr::Ident { .. } => true,
        Expr::UnaryOp { operand, .. } => matches!(**operand, Expr::Int(_) | Expr::Float(_)),
        Expr::List(items, _) | Expr::Tuple(items) => items.iter().all(|i| matches!(i, SeqEntry::Item(e) if is_plain_value(e))),
        // 集合の要素と辞書のキーは `__hash__` / `__eq__` を呼びうるので、リテラルだけ
        Expr::Dict(entries, _) => entries.iter().all(|e| matches!(e, DictEntry::Pair(k, v) if is_literal(k) && is_plain_value(v))),
        _ => false,
    }
}

fn is_literal(e: &Expr) -> bool {
    matches!(e, Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_) | Expr::None)
}
