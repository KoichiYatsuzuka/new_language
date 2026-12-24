// type_check/infer/subscript.rs — 添字とスライスの型。

use super::*;

impl TypeChecker {
    /// 添字 `object[index]` の型。
    pub(super) fn infer_subscript(&mut self, object: &Expr, index: &Expr, node_id: u32) -> InferredType {
        let assign_target = std::mem::take(&mut self.subscript_is_assign_target);
        let obj_ty = self.infer(object);
        if self.check_not_optional(object, &obj_ty, "subscript") {
            return InferredType::Unresolved;
        }
        let idx_ty = if self.takes_foreign_slices(&obj_ty) {
            self.infer_foreign_index(index)
        } else {
            self.infer(index)
        };
        let idx_ty = self.uint_index(&obj_ty, index, idx_ty);
        // ⚠ 添字の型を検査する（タスク 5.2b・検体 L6 / L7）。
        self.check_subscript_index(&obj_ty, &idx_ty);
        // CPython のオブジェクトの添字に Arrow の list などをキャストせずに使わない（`df[["a", "b"]]`・D-12・2-11）
        if self.is_python_value(&obj_ty) {
            self.check_no_arrow_collection_to_python(&idx_ty, format!("subscript of `{obj_ty}`"));
        }
        // 利用者のクラスの添字（`g[i]`）は `g.__getitem__(i)` の呼び出し: 添字を仮引数で照らし、戻り値の型を返す
        // （open_bugs.md の #65・スライスの添字も同じ）。代入の左辺（`g[i] = v`・実行時は `__setitem__`）は照らさない。
        if !assign_target {
            if let Some(result) = self.class_subscript(&obj_ty, &idx_ty, index) {
                self.annotations.set_resolved(node_id, result.clone());
                return result;
            }
        }
        // ⚠⚠ **スライス添字は要素ではなく「同じ種類の容器」を返す**（タスク 5.2b）。
        //    以前は添字がスライスでも要素型を返していたので
        //    `let y: int = xs[0:2]` が**黙って通り**、実行時は `[1, 2]` が入っていた。
        //    実測（`eval_subscript_slice`）: list→list ／ str→str ／ tuple→tuple ／
        //    クラスは `__getitem__` へ委譲 ／ それ以外は実行時 TypeError。
        if Self::is_slice_type(&idx_ty) {
            let result = match &obj_ty {
                // `py_list` の切り出しは CPython の新しい list（D-12・2-7）
                InferredType::List
                | InferredType::ListOf(_)
                | InferredType::PyList(_)
                | InferredType::Str
                | InferredType::Bytes => obj_ty.clone(),
                // 境界がリテラルならその範囲の組。ほかの境界は要素数が決まらないので、要素の分からない組
                InferredType::Tuple(ts) => literal_slice(index, ts).map_or(InferredType::TupleAny, InferredType::Tuple),
                // ⚠ fixed_list / list_like / set / dict はスライスできない
                //    （実行時 TypeError）。診断は出さず判定不能に倒す。
                _ => InferredType::Unresolved,
            };
            self.annotations.set_resolved(node_id, result.clone());
            return result;
        }
        // protocol の型の値（`xs: Sequence[int]`）は `__getitem__` の要求のシグネチャで検査する（6-7）
        if let InferredType::Protocol(p, pargs) = self.resolve_protocols(&obj_ty) {
            let result = self.protocol_subscript(&p, &pargs, &obj_ty, &idx_ty);
            self.annotations.set_resolved(node_id, result.clone());
            return result;
        }
        // CPython のオブジェクト（`py_list` / `py_dict`）から読む要素は、読むたびに宣言の型と照合する（2-12）
        let python_read = matches!(obj_ty, InferredType::PyList(_) | InferredType::PyDict(..));
        let result = match obj_ty {
            InferredType::ListOf(elem)
            | InferredType::FixedListOf(elem)
            | InferredType::ListLikeOf(elem)
            | InferredType::PyList(elem) => *elem,
            InferredType::PyDict(_, val) => *val,
            InferredType::PySet(_) => InferredType::Unresolved,
            // ⚠⚠ `set` は**添字アクセスできない**（実測: `'set' object is not
            //    subscriptable`）。以前はここで要素型を返していたので、
            //    **必ず実行時エラーになるコードに嘘の型**を与えていた。
            //    診断は `check_subscript_index` が出す。
            InferredType::Set
            | InferredType::SetOf(_)
            | InferredType::FrozenSet
            | InferredType::FrozenSetOf(_) => InferredType::Unresolved,
            InferredType::DictOf(_, val) => *val,
            InferredType::Tuple(types) => {
                // 整数リテラル（負も）の位置はその要素の型、ほかの位置は要素の型の合成（リストのリテラルと同じ・open_bugs.md の #98）。
                // ⚠ 以前は 0 以上のリテラルのほかは `Unresolved` で、`let z: bool = t[i]` に `int` がそのまま入った。
                match literal_int(index) {
                    Some(n) => {
                        let at = if n < 0 { n + types.len() as i64 } else { n };
                        // 範囲の外は実行時の `IndexError`
                        usize::try_from(at).ok().and_then(|i| types.into_iter().nth(i)).unwrap_or(InferredType::Unresolved)
                    }
                    None => self.join_elem_types(types),
                }
            }
            // バイト列の添字は 0〜255 の `int`（3-1）
            InferredType::Bytes => {
                if matches!(idx_ty, InferredType::Int) { InferredType::Int } else { InferredType::Unresolved }
            }
            InferredType::Str => {
                // 文字列の添字は文字列を返す
                if matches!(idx_ty, InferredType::Int) { InferredType::Str } else { InferredType::Unresolved }
            }
            _ => InferredType::Unresolved,
        };
        // ── AST 型解決層（#16）── 添字アクセスの**要素結果型**を焼く。
        self.annotations.set_resolved(node_id, result.clone());
        if python_read {
            if let Some(check) = result.python_read_check() {
                self.annotations.set_py_read(node_id, check);
            }
        }
        result
    }

    /// スライス `begin:end:step`（`bounds` の順）の型。
    ///
    /// ⚠ スライスの境界は `int` でなければならない（タスク 5.2b・検体 L8）。
    ///    実測: `begin` / `end` は `int`・`Index`・`None`、`step` は `int`・`None`。
    pub(super) fn infer_slice(&mut self, bounds: [Option<&Expr>; 3]) -> InferredType {
        for (part, what) in bounds.into_iter().zip(["begin", "end", "step"]) {
            if let Some(e) = part {
                let ty = self.infer(e);
                // `uint` の境界は `int` にしてから使う（open_bugs.md #1）
                let ty = self.uint_index(&InferredType::ListOf(Box::new(InferredType::Any)), e, ty);
                self.check_int_position(&ty, &format!("`{what}` of slice"));
            }
        }
        InferredType::NamedInstance("slice".to_string())
    }
}

/// 整数リテラル（`1` / `-1`）の値。
fn literal_int(e: &Expr) -> Option<i64> {
    match e {
        Expr::Int(n) => Some(*n),
        Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } => match operand.as_ref() {
            Expr::Int(n) => n.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}

/// 境界が全部リテラルか省略のスライス `index` で、要素の型 `types` の組から切り出した要素の型。境界を静的に決められなければ `None`。
///
/// 例: `t[1:]`（`t: tuple[int, str, bool]`）は `[str, bool]`
fn literal_slice(index: &Expr, types: &[InferredType]) -> Option<Vec<InferredType>> {
    let Expr::Slice { begin, end, step } = index else { return None };
    let bound = |e: &Option<Box<Expr>>| match e {
        None => Some(None),
        Some(e) => literal_int(e).map(Some),
    };
    let (begin, end, step) = (bound(begin)?, bound(end)?, bound(step)?.unwrap_or(1));
    let len = types.len() as i64;
    // CPython の `slice.indices(len)`
    let (low, high) = if step > 0 { (0, len) } else { (-1, len - 1) };
    let clamp = |v: Option<i64>, default: i64| match v {
        None => default,
        Some(v) => (if v < 0 { v.saturating_add(len) } else { v }).clamp(low, high),
    };
    let (from, to) = if step > 0 { (clamp(begin, low), clamp(end, high)) } else { (clamp(begin, high), clamp(end, low)) };
    let mut out = Vec::new();
    let mut at = from;
    while (step > 0 && at < to) || (step < 0 && at > to) {
        out.push(types[usize::try_from(at).ok()?].clone());
        at = at.saturating_add(step);
    }
    // 刻み 0 は実行時の `ValueError`
    (step != 0).then_some(out)
}
