// type_check/binop_types.rs — 二項演算の型の規則: 結果の型・順序比較できる組・等値比較を見送る型（型だけで決まり、検査の状態を見ない）。

use super::types::InferredType;
use crate::ast::BinOp;

/// 二項演算子と両辺の型から演算結果の型を推論して返す。
///
/// ⚠⚠ **「結果型」と「可否」を同時に決める**（決定 D-9）。`Unresolved` は
/// 「この組み合わせは演算できない」を意味し、`check_arith` がそれをエラーにする。
pub(crate) fn infer_binop_result(
    op: &BinOp,
    lt: &InferredType,
    rt: &InferredType,
) -> InferredType {
    use InferredType::*;
    if *lt == Any || *rt == Any {
        return Unresolved;
    }
    if matches!(lt, Union(_)) || matches!(rt, Union(_)) {
        return Unresolved;
    }
    // ── set 同士の演算（`|` `&` `^` `-`）───────────────────────────────────
    //
    // ⚠⚠ **素の `Set` だけ見てはいけない。** タスク 2.7 以降 set リテラルは
    //    `SetOf(T)` に推論されるので、`*lt == Set` だけだと `set[int] | set[int]` が
    //    この分岐を外れてビット演算の表へ落ち、**偽エラー**になる
    //    （`collections/collection.ar` が実際に落ちた）。
    // ⚠ 要素型も返す（D-9）。`|` `^` は両方の要素が現れるので join、
    //    `&` `-` は結果が左辺の部分集合なので左辺の要素型。
    // ⚠ 戻り値を明示する。`Some(None)` だけでは内側の型が決まらない。
    //    外側 `Some` = set である／内側 `Some` = 要素型が判っている。
    // ⚠⚠ **`use InferredType::*` が効いているので `None` は `InferredType::None` に
    //    解決される。** `Option` の `None` は `Option::None` と明示すること
    //    （ここで 1 度コンパイルエラーにして気づいた）。
    // ⚠ frozenset も同じ（タスク 3-1）。結果は**左の種類**（`frozenset | set` は frozenset・実行時と同じ）。
    //   大小比較は包含関係（`a <= b`）で bool。
    let set_elem = |t: &InferredType| -> Option<Option<InferredType>> {
        match t {
            Set | FrozenSet => Some(Option::None),
            SetOf(e) | FrozenSetOf(e) => Some(Some((**e).clone())),
            _ => Option::None,
        }
    };
    if let Some(r) = py_collection_binop(op, lt, rt) {
        return r;
    }
    if let (Some(a), Some(b)) = (set_elem(lt), set_elem(rt)) {
        let frozen = matches!(lt, FrozenSet | FrozenSetOf(_));
        let of = |e: InferredType| if frozen { FrozenSetOf(Box::new(e)) } else { SetOf(Box::new(e)) };
        let bare = if frozen { FrozenSet } else { Set };
        return match op {
            BinOp::BitOr | BinOp::BitXor => match (a, b) {
                (Some(x), Some(y)) => of(join2(&x, &y)),
                _ => bare,
            },
            BinOp::BitAnd | BinOp::Sub => match a {
                Some(x) => of(x),
                Option::None => bare,
            },
            BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => Bool,
            _ => Unresolved,
        };
    }
    match op {
        BinOp::Eq
        | BinOp::RefEq
        | BinOp::NotEq
        | BinOp::Lt
        | BinOp::Gt
        | BinOp::LtEq
        | BinOp::GtEq
        | BinOp::In
        | BinOp::NotIn => Bool,
        // ── `and` / `or` は**被演算子型の join**（決定 D-10・タスク 2.5）──────
        //
        // ⚠⚠ **以前は無条件 `Bool` と宣言していた。** しかし実行時は
        //    **被演算子をそのまま返す**（Python 流 `a and b` は a か b を返す）ので、
        //    静的には `Bool` と言いながら実行時には非 bool が入る **嘘**になっていた:
        //      let a: int = 1
        //      let b: int = 2
        //      let r: bool = a and b    # 静的に通る
        //      print(r)                 # 2   ← bool 変数に int が入る
        //    `__cast__` に続く 2 件目の「型検査が嘘をつく」箇所だった。
        //
        // ⚠ **実行時の意味論は変えない**（案 (a)）。結果型を正直にするだけ。
        //    `x = a or default` の定番が書けなくなる案 (b) は採らなかった。
        // ⚠⚠ これは **D-12（`if`/`while` の条件を `bool` 厳密に）の前提**。
        //    結果型が `Bool` のままだと、条件を厳密にしても `if a and b:`（非 bool）が
        //    静的に通ってしまう。
        // ⚠ `Any` / `Union` の被演算子はこの関数の冒頭で `Unresolved` に落ちている
        //    （`check_binop` が `OperationOnAny` / `OperationOnUnion` を報告済み）ので、
        //    ここで `Union` が入れ子になることはない。
        // ⚠⚠ **join は `join2` に寄せる**（タスク 5.5）。ここには同じ規則の
        //    **3 つ目の写し**が書いてあり、`Unresolved` を潰さないまま
        //    `Union[bool, unknown]` を作っていた。タスク 5.5 で条件を `bool` 厳密に
        //    したときに `examples/apps/spider_render.ar`（import が解決しない単体解析）で
        //    **偽陽性**として表に出た。
        // ⚠ `Unresolved` を返しても `check_arith` の対象外（`check_binop` の
        //   `And`/`Or` は `_ => {}` に落ちる）なので、可否の誤判定にはならない。
        BinOp::And | BinOp::Or => join2(lt, rt),
        // ── 算術・ビット演算（タスク 4.4 で**実測に合わせて正確にした**）────────
        //
        // ⚠⚠ **ここは「結果型」と同時に「可否」も決める**（決定 D-9）。`Unresolved` を
        //    返した組み合わせが `check_arith` でエラーになるので、**取りこぼしは
        //    偽陽性に直結する**。以前は
        //      - `Add` が list / tuple の連結を知らなかった（`[1] + [2]` が Unresolved）
        //      - `Mul` が `str * int` / `list * int` を知らなかった
        //      - `Mod` が `str % 任意`（書式化）を知らなかった
        //      - `Div` が**無条件 `Float`**（`"a" / 2` を見逃す）
        //      - ビット演算が**無条件 `Int`**（`1.5 & 2` / `"a" & 1` を見逃す）
        //    ⇒ 実行時の挙動を 1 つずつ実測して表を作り直した（下のコメントが根拠）。
        // ⚠ `set` 同士は関数冒頭の専用分岐で先に処理される（`|` `&` `^` `-` `==`）。
        BinOp::Add => match (lt, rt) {
            (Int, Int) => Int,
            (Float, Float) | (Int, Float) | (Float, Int) => Float,
            (Complex, Complex)
            | (Complex, Float) | (Float, Complex)
            | (Complex, Int)   | (Int, Complex) => Complex,
            (Str, Str) => Str,
            // bytes の連結（タスク 3-1）。`b"a" + "b"` は TypeError（CPython と同じ）。
            (Bytes, Bytes) => Bytes,
            // メタ関数の中の断片の連結
            (Code, Code) => Code,
            // 実測: `[1] + [2]` → `[1, 2]` ／ `(1,) + (2,)` → `(1, 2)`
            // ⚠ 要素型は合成する（連結なのでどちらの要素も現れる）。
            (ListOf(a), ListOf(b)) => ListOf(Box::new(join2(a, b))),
            (List, ListOf(_)) | (ListOf(_), List) | (List, List) => List,
            (Tuple(a), Tuple(b)) => {
                let mut v = a.clone();
                v.extend(b.iter().cloned());
                Tuple(v)
            }
            // ⚠ 実測: `{1} + {2}` は **TypeError**（set の連結は無い）。
            _ => Unresolved,
        },
        BinOp::Sub => match (lt, rt) {
            (Int, Int) => Int,
            (Float, Float) | (Int, Float) | (Float, Int) => Float,
            (Complex, Complex)
            | (Complex, Float) | (Float, Complex)
            | (Complex, Int)   | (Int, Complex) => Complex,
            // 実測: `"ab" - "a"` / `[1] - [2]` は TypeError
            _ => Unresolved,
        },
        BinOp::Mul => match (lt, rt) {
            (Int, Int) => Int,
            (Float, Float) | (Int, Float) | (Float, Int) => Float,
            (Complex, Complex)
            | (Complex, Float) | (Float, Complex)
            | (Complex, Int)   | (Int, Complex) => Complex,
            // 実測: `"ab" * 2` / `2 * "ab"` → "abab" という文字列（`"a" * 1.5` は TypeError）
            (Str, Int) | (Int, Str) => Str,
            (Bytes, Int) | (Int, Bytes) => Bytes,
            // 実測: `[1] * 2` → `[1, 1]` ／ `(1,) * 2` → `(1, 1)`
            (ListOf(a), Int) => ListOf(a.clone()),
            (Int, ListOf(a)) => ListOf(a.clone()),
            (List, Int) | (Int, List) => List,
            (Tuple(a), Int) | (Int, Tuple(a)) => Tuple(a.clone()),
            _ => Unresolved,
        },
        // 実測: `1.5 ** 2` → 2.25 ／ `"ab" ** 2` は TypeError
        BinOp::Pow => match (lt, rt) {
            (Int, Int) => Int,
            (Float, Float) | (Int, Float) | (Float, Int) => Float,
            _ => Unresolved,
        },
        // 実測: `1 / 2` → 0.5 ／ **`"a" / 2` は TypeError**（以前は無条件 Float だった）
        BinOp::Div => match (lt, rt) {
            (Complex, Complex)
            | (Complex, Float) | (Float, Complex)
            | (Complex, Int)   | (Int, Complex) => Complex,
            (Int, Int) | (Float, Float) | (Int, Float) | (Float, Int) => Float,
            _ => Unresolved,
        },
        // 実測: `1 // 2` → 0 ／ `1.5 // 2` → 1.0（float が混ざれば float・python_builtins_plan.md のタスク 1-2。
        //       以前は TypeError だった）
        BinOp::FloorDiv => match (lt, rt) {
            (Int, Int) => Int,
            (Float, Float) | (Int, Float) | (Float, Int) => Float,
            _ => Unresolved,
        },
        // 実測: `1 % 2` → 1 ／ `1.5 % 2` → 1.5（float・タスク 1-2）／ **`"a" % 2` → `a`・`"a" % 2.5` → `a`**（書式化）
        //       `2 % "a"` は TypeError
        BinOp::Mod => match (lt, rt) {
            (Int, Int) => Int,
            (Float, Float) | (Int, Float) | (Float, Int) => Float,
            (Str, _) => Str,
            _ => Unresolved,
        },
        // 実測: `1 & 2` → 0 ／ **`1.5 & 2` / `"a" & 1` は TypeError**
        //       （以前は無条件 `Int` だった）。set 同士は冒頭の専用分岐。
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::LShift | BinOp::RShift => {
            match (lt, rt) {
                (Int, Int) => Int,
                _ => Unresolved,
            }
        }
    }
}

/// `int ** int` の結果の型（known_bugs.md #44・利用者の決定 2026-11-26）: 指数が負でない整数のリテラルなら `int`、ほかは `int | float`
/// （CPython と同じく、負の指数は `float` を返す: `2 ** -1` は `0.5`）。`int` の変数へ入れるには明示のダウンキャストが要る。
/// ⚠ 以前は常に `int` で、`let x: int = 2 ** -1` が型検査を通り、VM では `0.5`（`float`）が入り、コンパイル済みは `0` に切り捨てた。
pub(crate) fn int_pow_result(
    op: &BinOp,
    lt: &InferredType,
    rt: &InferredType,
    exponent: Option<&crate::ast::Expr>,
    result: InferredType,
) -> InferredType {
    let int = |t: &InferredType| matches!(t, InferredType::Int);
    let nonneg_literal = matches!(exponent, Some(crate::ast::Expr::Int(n)) if *n >= 0);
    if matches!(op, BinOp::Pow) && int(lt) && int(rt) && int(&result) && !nonneg_literal {
        return InferredType::Union(vec![InferredType::Int, InferredType::Float]);
    }
    result
}

/// `py_list` / `py_dict` / `py_set`（中身は CPython のオブジェクト・pandas_import_plan.md の D-12・2-7）の演算の結果の型。どちらの辺も
/// それらでなければ `None`。演算は Python の意味で、**同じ種類どうし**だけ（`py_list + list` は `Unresolved`＝エラー。Arrow の
/// list は `=>` で写す）。
/// - `py_list`: `+`（連結）・`*` int・比較（要素ごと）
/// - `py_set`: `|` `^`（要素は join）・`&` `-`（左の要素）・比較（包含関係）
/// - `py_dict`: `|`（併合）・`==` / `!=`
/// - `in` / `not in` / `===` / `and` / `or` は一般の規則（`None` を返す）
pub(crate) fn py_collection_binop(op: &BinOp, lt: &InferredType, rt: &InferredType) -> Option<InferredType> {
    use InferredType::*;
    let is_py = |t: &InferredType| matches!(t, PyList(_) | PyDict(..) | PySet(_));
    if !is_py(lt) && !is_py(rt) {
        return Option::None;
    }
    if matches!(op, BinOp::In | BinOp::NotIn | BinOp::RefEq | BinOp::And | BinOp::Or) {
        return Option::None;
    }
    let compare = matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq);
    let r = match (op, lt, rt) {
        (BinOp::Add, PyList(a), PyList(b)) => PyList(Box::new(join2(a, b))),
        (BinOp::Mul, PyList(a), Int) | (BinOp::Mul, Int, PyList(a)) => PyList(a.clone()),
        (_, PyList(_), PyList(_)) | (_, PySet(_), PySet(_)) if compare => Bool,
        (BinOp::Eq | BinOp::NotEq, PyDict(..), PyDict(..)) => Bool,
        (BinOp::BitOr | BinOp::BitXor, PySet(a), PySet(b)) => PySet(Box::new(join2(a, b))),
        (BinOp::BitAnd | BinOp::Sub, PySet(a), PySet(_)) => PySet(a.clone()),
        (BinOp::BitOr, PyDict(ak, av), PyDict(bk, bv)) => {
            PyDict(Box::new(join2(ak, bk)), Box::new(join2(av, bv)))
        }
        _ => Unresolved,
    };
    Some(r)
}

/// 2 つの型の join（同じならその型・違えば `Union`）。連結演算と `and` / `or`（D-10）の
/// 結果型に使う。
///
/// ⚠⚠ **片方が `Unresolved` なら結果も `Unresolved`。** `join_elem_types`
/// （コレクションリテラル用）はそう書いてあったのに、ここだけ `Union[bool, unknown]`
/// のような**「半分だけ判っている」型**を作っていた。タスク 5.5 で条件を `bool` 厳密に
/// したときに、`examples/apps/spider_render.ar`（import が解決しない単体解析）で
/// `the condition of 'if' must be 'bool', got 'Union[bool, unknown]'` という
/// **偽陽性**として表に出た。
/// ⇒ 判らない側が混ざったら**全体が判らない**。2 つの join を同じ規則に揃える。
pub(crate) fn join2(a: &InferredType, b: &InferredType) -> InferredType {
    if matches!(a, InferredType::Unresolved) || matches!(b, InferredType::Unresolved) {
        return InferredType::Unresolved;
    }
    if a == b {
        a.clone()
    } else {
        InferredType::Union(vec![a.clone(), b.clone()])
    }
}

/// 2 つの型が順序比較可能な組み合わせかどうかを判定する。
/// `NamedInstance` は `__lt__` 等のダンダーメソッドを持つ可能性があるため常に許可する。
pub(crate) fn ordered_comparable(lt: &InferredType, rt: &InferredType) -> bool {
    use InferredType::*;
    if matches!(lt, NamedInstance(_)) || matches!(rt, NamedInstance(_)) {
        return true;
    }
    match (lt, rt) {
        // list 同士・tuple 同士は要素ごと（python_builtins_plan.md のタスク 1-3・実行時は `seq_ordered_cmp`）。
        // ⚠ tuple は**短い方の長さまでのすべての位置**が比べられることを求める。実行時は最初に違う位置しか
        //   比べない（`(1, "a") < (2, 3)` は CPython でも真）が、どの位置で決まるかは値次第なので、
        //   比べられない位置がある組は静的に弾く（Arrow の `<` の厳しさに合わせる）。
        // ⚠ `[]`（要素型 `Never`）はどの list とも比べられる。素の `list` / `tuple`（Python 由来）は要素が分からないので通す。
        (ListOf(a), ListOf(b)) | (PyList(a), PyList(b)) => {
            matches!(**a, Never) || matches!(**b, Never) || ordered_comparable(a, b)
        }
        (PySet(_), PySet(_)) => true,
        (List, List | ListOf(_)) | (ListOf(_), List) => true,
        (Tuple(a), Tuple(b)) => a.iter().zip(b).all(|(x, y)| ordered_comparable(x, y)),
        (TupleAny, TupleAny | Tuple(_)) | (Tuple(_), TupleAny) => true,
        // set / frozenset どうしは包含関係（実行時は `apply_binop` の集合の比較・タスク 3-1）。
        (Set | SetOf(_) | FrozenSet | FrozenSetOf(_), Set | SetOf(_) | FrozenSet | FrozenSetOf(_)) => true,
        // 要素の `Union`（`[1, 2.5]` は `list[Union[int, float]]`）は、どの構成型も相手と比べられれば通す。
        // ⚠ 最上位の `Union` はここへ届かない（`check_binop` の冒頭が `OperationOnUnion` で弾く）。
        (Union(ts), _) => ts.iter().all(|t| ordered_comparable(t, rt)),
        (_, Union(ts)) => ts.iter().all(|t| ordered_comparable(lt, t)),
        _ => matches!(
            (lt, rt),
            (Unresolved, _)
                | (_, Unresolved)
                | (Int, Int)
                | (Float, Float)
                | (Int, Float)
                | (Float, Int)
                | (Str, Str)
                | (Bytes, Bytes)
        ),
    }
}

/// 等値比較で「判定材料が無い」とみなす型。
///
/// ⚠ `Union` を含めてあるが、実際には `check_binop` の冒頭が `Union` 被演算子を
/// `OperationOnUnion` で先に弾くのでここへは届かない（多重防御）。
/// ⇒ 利用者の決定「`Option` 以外の `None` を弾く」は、
/// **`Option` 側がもともと `is None` を使う**ことで成立している。
/// ⚠ クラス（`NamedInstance` / `GenericInstance`）は**含めない**。変種 C は
/// `__eq__` の宣言を見て判定する。
/// `bare` が要素型の無いコンテナで、`other` が同じ種類のコンテナなら真（7-1）。要素型が無いので、要素が合うかは
/// 実行してみないと分からない（等値は成り立ちうる）。
pub(crate) fn bare_container_matches(bare: &InferredType, other: &InferredType) -> bool {
    use InferredType as T;
    let listish = |t: &T| {
        matches!(t, T::List | T::ListOf(_) | T::ListLike | T::ListLikeOf(_) | T::FixedList | T::FixedListOf(_))
    };
    match bare {
        T::List | T::ListLike | T::FixedList => listish(other),
        T::Set => matches!(other, T::Set | T::SetOf(_)),
        T::Dict => matches!(other, T::Dict | T::DictOf(..)),
        T::TupleAny => matches!(other, T::TupleAny | T::Tuple(_)),
        // 要素型を持つ・コンテナでない型は対象外（ほかの規則で判定する）
        _ => false,
    }
}

pub(crate) fn opaque_for_equality(ty: &InferredType) -> bool {
    use InferredType as T;
    matches!(
        ty,
        T::Unresolved
            | T::Any
            | T::Never
            | T::SelfType
            | T::Protocol(..)
            | T::Union(_)
            | T::Intersection(_)
            | T::Result(_, _)
            | T::Namespace(..)
            | T::PyNamespace(..)
            | T::TypeVal
            | T::TypeValOf(_)
    )
}
