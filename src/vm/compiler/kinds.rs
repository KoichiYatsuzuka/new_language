// vm/compiler/kinds.rs — 式の形と型の判定（コンパイラの状態を使わない関数）。
//
// ⚠ 型は命令を選ぶヒントで、意味論の根拠ではない（#15e）: 型特化の命令は、実行時の値の種類が違えば汎用の計算をする。

use crate::ast::{BinOp, ConstLit, Expr};
use crate::interpreter::Value;
use crate::type_check::{AstAnnotations, BinOperandKind, InferredType};

/// 式の評価で、この関数の局所変数（frame のスロット）が束縛し直されうるか（保守的・speed_plan.md 3-8 の `SubscriptLocal`）。
/// 束縛し直しは文（`StoreLocal`）でしか起きないので、文を持つ式（`block` / `if` / `for` / `while` / `match` の式）を含めば真。
/// 関数の呼び出しは呼び出し側のスロットを書き換えない（入れ子の関数が書き換える名前はセルになり、スロットを持たない）。
/// ⚠ 分からない形は真（融合しない側）に倒す。
pub(super) fn may_rebind_locals(e: &Expr) -> bool {
    use crate::ast::CallArg;
    match e {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::ImaginaryLit(_)
        | Expr::Str(_)
        | Expr::Bool(_)
        | Expr::None
        | Expr::Undefined
        | Expr::Ident { .. } => false,
        Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => may_rebind_locals(object),
        Expr::BinOp { left, right, .. } => may_rebind_locals(left) || may_rebind_locals(right),
        Expr::UnaryOp { operand, .. } => may_rebind_locals(operand),
        Expr::Subscript { object, index, .. } => may_rebind_locals(object) || may_rebind_locals(index),
        Expr::Cast { object, .. } => may_rebind_locals(object),
        Expr::IsType { expr, .. } | Expr::MustBe { expr, .. } => may_rebind_locals(expr),
        Expr::Call { func, args, .. } => {
            may_rebind_locals(func)
                || args.iter().any(|a| match a {
                    CallArg::Positional(e) | CallArg::Keyword { value: e, .. } | CallArg::VariadicSpread(e) => may_rebind_locals(e),
                    CallArg::Variadic(es) => es.iter().any(may_rebind_locals),
                    _ => true,
                })
        }
        _ => true,
    }
}

/// 式が数値/真偽リテラルなら定数値を返す（超命令の融合判定, #2）。
pub(super) fn as_const_lit(e: &Expr) -> Option<Value> {
    match e {
        Expr::Int(n) => Some(Value::Int(*n)),
        Expr::Float(f) => Some(Value::Float(*f)),
        Expr::Bool(b) => Some(Value::Bool(*b)),
        // 最上位の `const` の読み（speed_plan.md 2-14）
        Expr::Ident { konst, .. } => konst.get().map(const_lit_value),
        _ => None,
    }
}

/// 両オペランドのプリミティブ型名が一致していれば特化種別に落とす。
pub(super) fn pair_kind(l: &str, r: &str) -> Option<BinOperandKind> {
    use BinOperandKind as K;
    if l != r {
        return None;
    }
    match l {
        "int" => Some(K::Int),
        "float" => Some(K::Float),
        _ => None,
    }
}

/// 特化してよい op かを判定する（種別ごとの許可リスト）。
/// `specialized_bin_kind` / `specialized_bin_kind_slot` の共通判断。
pub(super) fn gate_bin_kind(
    kind: BinOperandKind,
    op: &BinOp,
) -> Option<BinOperandKind> {
    use BinOperandKind as K;
    let allowed = match kind {
        // int/int は `apply_binop` の Int/Int アームを全て特化できる。
        K::Int => matches!(
            op,
            BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::FloorDiv
                | BinOp::Mod
                | BinOp::Pow
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::LShift
                | BinOp::RShift
                | BinOp::Lt
                | BinOp::Gt
                | BinOp::LtEq
                | BinOp::GtEq
                | BinOp::Eq
                | BinOp::NotEq
        ),
        // float は算術と比較のみ。ビット演算のアームは無い。`//`・`%` はアームがある（タスク 1-2）が特化しない
        // （ゼロ除算の文言と CPython の手順 `ops::py_float_div_mod` を `apply_binop` の 1 か所に保つ）。
        K::Float => matches!(
            op,
            BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Pow
                | BinOp::Lt
                | BinOp::Gt
                | BinOp::LtEq
                | BinOp::GtEq
                | BinOp::Eq
                | BinOp::NotEq
        ),
    };
    if allowed {
        Some(kind)
    } else {
        None
    }
}

/// 注釈テーブルが焼いた**結果型**からプリミティブ型名を引く（#2b）。
/// スロットの型注釈（`SlotTable::prim`）では届かないノード（属性読みなど）用。
pub(super) fn annot_prim(annotations: &AstAnnotations, node_id: u32) -> Option<&'static str> {
    match annotations.resolved_type(node_id)? {
        InferredType::Int => Some("int"),
        InferredType::Float => Some("float"),
        _ => None,
    }
}

/// 文字列の連結の連なり（`a + "#" + str(n)`・f 文字列）の部分を左から並べる（speed_plan.md 3-4）。`e` 自身が連なりでなければ空。
/// 連なりは `+` の両辺がどれも静的に `str`（リテラルか、型検査が `str` を焼いた式）の `+` だけをたどる。
/// ⚠ 型は最適化のヒント（`Op::StrConcat` は文字列でない値が来ても `+` を左から順に行う）。
pub(super) fn str_concat_leaves<'e>(annotations: &AstAnnotations, e: &'e Expr) -> Vec<&'e Expr> {
    fn walk<'e>(annotations: &AstAnnotations, e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match e {
            Expr::BinOp { op: BinOp::Add, left, right, .. } if static_str(annotations, left) && static_str(annotations, right) => {
                walk(annotations, left, out);
                walk(annotations, right, out);
            }
            e => out.push(e),
        }
    }
    let mut out = Vec::new();
    if let Expr::BinOp { op: BinOp::Add, left, right, .. } = e {
        if static_str(annotations, left) && static_str(annotations, right) {
            walk(annotations, e, &mut out);
        }
    }
    out
}

/// 式の値が、写しても同じ値（数・真偽値・`None`・文字列・bytes）と静的に分かるか。再代入（`x = e`）がこの値ならコピーの命令を出さない
/// （open_bugs.md #75）。⚠ 外れてもコピーの命令が実行時に数・文字列を見てそのまま置くので、結果は変わらない（速さだけ）。
pub(super) fn static_plain(annotations: &AstAnnotations, e: &Expr) -> bool {
    use InferredType as T;
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None => true,
        e if static_str(annotations, e) => true,
        e => e
            .node_id()
            .filter(|n| *n != 0)
            .and_then(|n| annotations.resolved_type(n))
            .is_some_and(|t| matches!(t, T::Int | T::UInt | T::Float | T::Bool | T::None | T::Str | T::Bytes)),
    }
}

/// 式の値が Python のオブジェクトでありうるか（静的な型がそうか、`Any` か、型が付いていない）。使い終えた値を一時のスロットに残すと CPython の
/// 参照カウントが 1 多く見えるので、残さない経路を選ぶときに使う（open_bugs.md #130）。
pub(super) fn may_be_python(annotations: &AstAnnotations, e: &Expr) -> bool {
    use InferredType as T;
    fn of_type(annotations: &AstAnnotations, t: &InferredType) -> bool {
        match t {
            T::Any | T::Unresolved => true,
            T::Union(ts) => ts.iter().any(|t| of_type(annotations, t)),
            t => annotations.is_python_type(t),
        }
    }
    let ty = e.node_id().filter(|n| *n != 0).and_then(|n| annotations.resolved_type(n));
    ty.is_none_or(|t| of_type(annotations, t))
}

/// 式の静的な型が `str` か（文字列のリテラル・型検査が `str` を焼いた式・その連結）。
pub(super) fn static_str(annotations: &AstAnnotations, e: &Expr) -> bool {
    match e {
        Expr::Str(_) => true,
        Expr::BinOp { op: BinOp::Add, left, right, .. } => static_str(annotations, left) && static_str(annotations, right),
        e => e
            .node_id()
            .filter(|n| *n != 0)
            .and_then(|n| annotations.resolved_type(n))
            .is_some_and(|t| matches!(t, InferredType::Str)),
    }
}

/// 評価が局所変数を束縛し直さない式か: ブロック式（`if` / `for` / `while` / `match` / `block` の式）を含まない形（保守的な一覧・ほかの形は偽）。
pub(super) fn no_block_expr(e: &Expr) -> bool {
    use crate::ast::CallArg;
    match e {
        Expr::Str(_) | Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::None | Expr::Ident { .. } | Expr::LocalVar(_) => true,
        Expr::BinOp { left, right, .. } => no_block_expr(left) && no_block_expr(right),
        Expr::UnaryOp { operand, .. } => no_block_expr(operand),
        Expr::Attr { object, .. } => no_block_expr(object),
        Expr::Subscript { object, index, .. } => no_block_expr(object) && no_block_expr(index),
        Expr::Call { func, args, .. } => {
            no_block_expr(func)
                && args.iter().all(|a| match a {
                    CallArg::Positional(v) | CallArg::Keyword { value: v, .. } => no_block_expr(v),
                    _ => false,
                })
        }
        _ => false,
    }
}

/// 評価が利用者のコードを呼ばない文字列の部分か（リテラルか名前の読み）。
pub(super) fn pure_str_part(e: &Expr) -> bool {
    matches!(e, Expr::Str(_) | Expr::Ident { .. })
}

/// 文字どおりの既定値（`ConstLit`）の値（焼き入れた既定値を定数として積む・call_speed_plan.md 5-1 / 7-1）。
pub(super) fn const_lit_value(lit: ConstLit) -> Value {
    match lit {
        ConstLit::Int(n) => Value::Int(n),
        ConstLit::Float(f) => Value::Float(f),
        ConstLit::Bool(b) => Value::Bool(b),
    }
}
