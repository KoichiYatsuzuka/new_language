// llvm_codegen/self_class.rs — クラスの関数の本体の `Self` を、中の関数からも読めるローカル変数にする（open_bugs.md の #163）。
//
// `Self` は、その関数を呼んだクラス（`new_type D: C` へ写した本体では `D`）。生成コードは、メソッドの本体では `self` のクラスを読み
// （`forms.rs` の `FORM_SELF_CLASS`）、`class_method` では `cls` を読む。`static fn` には手がかりの仮引数が無いので、名前による呼び出しが作る
// クラスの文脈（`Interpreter::class_context`）から読む。直接の呼び出しは文脈を作らないので、`Self` を読む `static fn` は直接呼ばない（`class_fns.rs`）。
//
// 中の関数（入れ子の `fn` / `gen`・`async`）は `self` も文脈も持たない。そこで、外の関数の頭に `let Self$0 = <そのクラス>` を置く。中の関数は
// ほかの変数と同じに捕まえる。例:
//
//     static fn mk(let n: int) -> Self:          static fn mk(let n: int) -> Self:
//         fn inner(let x: int) -> Self:    →         let Self$0 = <今のクラス>
//             return Self(x)                         fn inner(let x: int) -> Self:
//         return inner(n)                                return Self$0(x)
//                                                    return inner(n)
//
// `class_method` の右辺は `cls`、ほかは [`SOURCE`]（`forms.rs` が、`self` のクラスか文脈のクラスを読む式に替える）。
//
// `Self` の読みそのもの（`Self(x)` と、`x => Self` などの型の中の名前）は `forms.rs` が替える。ここは束縛を置くだけ。

use crate::ast::{Expr, Resolution, Stmt};
use crate::self_reads::reads_self;
use crate::token::Span;

/// 束縛の名前。
pub(super) const LOCAL: &str = crate::arc_format::SELF_CLASS_LOCAL;

/// `class_method` でない関数の、束縛の右辺の名前。
pub(super) const SOURCE: &str = "Self$";

/// `stmts`（モジュールの最上位の文）のクラスの関数のうち、要るものの頭に束縛を置く。
pub(super) fn bind(stmts: &mut [Stmt]) {
    for s in stmts {
        let Stmt::ClassDef { body, .. } = s else { continue };
        for m in body {
            let class_method = matches!(m, Stmt::FnDef { is_class_method: true, .. });
            let (Stmt::FnDef { params, body, .. } | Stmt::GenDef { params, body, .. }) = &mut *m else { continue };
            // `self` を持つ本体の直下の `Self` は、`self` から読む
            let has_self = params.first().is_some_and(|p| p.name == "self");
            if reads_self(body, has_self) {
                let cls = params.first().filter(|_| class_method).map(|p| p.name.clone());
                let source = Expr::Ident {
                    name: cls.unwrap_or_else(|| SOURCE.to_string()),
                    node_id: 0,
                    konst: Default::default(),
                    res: Resolution::Unresolved,
                    span: Span::unknown(),
                };
                body.insert(0, Stmt::Let(LOCAL.to_string(), None, source, Span::unknown()));
            }
        }
    }
}

/// 関数の本体（[`bind`] の前でも後でも）が `Self` を読むか。
pub(super) fn uses_self(body: &[Stmt]) -> bool {
    matches!(body.first(), Some(Stmt::Let(n, ..)) if n == LOCAL) || reads_self(body, false)
}
