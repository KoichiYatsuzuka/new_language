// type_check/overload_groups.rs — 同じブロックの同名の `fn`（オーバーロードの組）を、実引数で見分けられるか（known_bugs.md #67）。
//
// 呼び出しは、引数の個数と型が合う候補のうち**書いた順で最初の**ものを選ぶ（型検査の `narrow_overloads_by_arg_types`・実行時の
// `Interpreter::dispatch_overload_evaled`）。ある実引数の配列が 2 つの候補の両方に合いうるなら、後の候補はその実引数では選ばれない
// （Python なら後の定義で上書きされる書き方なので気づきにくい）。そうした組を、後の定義の位置で静的なエラーにする。
//
// - 候補の比べ方: 実引数の個数の範囲（必須の数 〜 固定の仮引数の数・`self` は除く）が重なり、重なった最小の個数のどの位置でも、
//   仮引数の型が「1 つの値が両方に合いうる」（[`TypeChecker::param_types_overlap`]）なら重なる。個数を増やすと比べる位置が増える
//   だけなので、最小の個数で重ならなければどの個数でも重ならない。
// - 型の重なり: 注釈が無い・`Any`・`Union` の片方の候補、部分型（片方が片方を受ける・利用者の決定 ⑦: `Sized` と `list[int]`）、
//   両方を満たすクラスがある（2 つの trait を実装する・2 つの protocol を満たす）、実行時の照合で同じ種類になる組み込みの型。
//   ⚠ 実行時の照合（`Interpreter::overload_param_matches`）は容器の外側の種類しか見ない（値に要素の型は無い）。空の容器は
//   どの要素型にも合うので、`list[int]` と `list[str]` は重なる（実行時に見分けられない）。
// - 組: 同じブロック（文の配列・クラスの本体）の同名の `fn`。実行時の `ChunkFnDef::merge`（#42）と同じ。`gen` は組にならない。
//   テンプレート（`fn f[T]`）と装飾子つきの定義は対象外（具体化・装飾子が呼ばれるオブジェクトを変える）。
// - ⚠ `import[py]` のスタブの `@overload` は Python の決まり（書いた順）なので対象外（`select_py_overload`）。

use crate::ast::Stmt;

use super::type_utils::Site;
use super::types::FnSig;
use super::{CallError, InferredType, StaticTypeError, TypeChecker, TypeErrorKind};

impl TypeChecker {
    /// `stmts`（1 つのブロック）のオーバーロードの組を比べ、前の候補と重なる定義をエラーにする（[モジュールの doc](self)）。
    pub(super) fn check_overload_groups(&mut self, stmts: &[Stmt]) {
        // (名前, シグネチャ, 定義の位置・合成した `__init__` は `None`)
        let mut seen: Vec<(&str, FnSig, Option<&crate::token::Span>)> = Vec::new();
        for stmt in stmts {
            let Stmt::FnDef { name, params, return_type, template_params, decorators, .. } = stmt else { continue };
            if !template_params.is_empty() || !decorators.is_empty() {
                continue;
            }
            let ret = return_type.as_deref().and_then(InferredType::from_ann);
            let sig = self.registry.sig_of(params, ret);
            let here = stmt.position();
            let earlier = seen.iter().find(|(n, s, _)| *n == name.as_str() && self.overloads_overlap(s, &sig));
            if let Some(&(_, _, there)) = earlier {
                // 後の定義の位置に出す。後の定義がフィールドから合成した `__init__`（位置が無い・クラスの本体の末尾に足される）なら、
                // 利用者の定義の位置に出す（`other_line` 0 は合成した `__init__`）
                let (at, other) = match here {
                    Some(h) => (Some(h), there),
                    None => (there, None),
                };
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::OverloadNotDistinguishable {
                        func_name: name.clone(),
                        other_line: other.map_or(0, |p| p.line),
                    }),
                    span: at.cloned(),
                });
            }
            seen.push((name.as_str(), sig, here));
        }
    }

    /// 2 つの候補の両方に合う実引数の配列がありうるか。
    fn overloads_overlap(&self, a: &FnSig, b: &FnSig) -> bool {
        let (a_params, a_req) = positional(a);
        let (b_params, b_req) = positional(b);
        let lo = a_req.max(b_req);
        if lo > a_params.len().min(b_params.len()) {
            return false;
        }
        (0..lo).all(|k| self.param_types_overlap(a_params[k].1.as_ref(), b_params[k].1.as_ref()))
    }

    /// 1 つの値が、仮引数の型 `a` と `b` の両方に合いうるか（`None` は注釈の無い仮引数で、何でも受ける）。
    fn param_types_overlap(&self, a: Option<&InferredType>, b: Option<&InferredType>) -> bool {
        use InferredType as IT;
        let (Some(a), Some(b)) = (a, b) else { return true };
        match (a, b) {
            (IT::Any | IT::Unresolved, _) | (_, IT::Any | IT::Unresolved) => return true,
            (IT::Union(xs), _) => return xs.iter().any(|x| self.param_types_overlap(Some(x), Some(b))),
            (_, IT::Union(ys)) => return ys.iter().any(|y| self.param_types_overlap(Some(a), Some(y))),
            _ => {}
        }
        // 実行時の照合で決まる組み込みの型は、種類が重なるか（容器は外側だけ）
        if let (Some(ka), Some(kb)) = (runtime_kinds(a), runtime_kinds(b)) {
            return ka & kb != 0;
        }
        // 部分型（片方が片方を受ける）
        if self.types_compatible(a, b, Site::Other) || self.types_compatible(b, a, Site::Other) {
            return true;
        }
        // 両方を満たすクラスがある
        self.registry.arrow_class_names().iter().any(|c| {
            let t = IT::NamedInstance(c.clone());
            self.types_compatible(&t, a, Site::Other) && self.types_compatible(&t, b, Site::Other)
        })
    }
}

/// `self` を除いた位置の仮引数と、必須の数。
fn positional(sig: &FnSig) -> (&[(String, Option<InferredType>)], usize) {
    match sig.params.first() {
        Some((n, _)) if n == "self" => (&sig.params[1..], sig.required_count.saturating_sub(1)),
        _ => (&sig.params[..], sig.required_count),
    }
}

/// 実行時の照合（`primitive_ann_matches`）が値の種類だけで決める型の、種類の集まり（ビット）。ほか（クラス・trait・protocol・
/// 関数・`type[X]` …）は `None`。
fn runtime_kinds(t: &InferredType) -> Option<u32> {
    use InferredType as IT;
    const INT: u32 = 1;
    const FLOAT: u32 = 1 << 1;
    const COMPLEX: u32 = 1 << 2;
    const STR: u32 = 1 << 3;
    const BYTES: u32 = 1 << 4;
    const BOOL: u32 = 1 << 5;
    const NONE: u32 = 1 << 6;
    const LIST: u32 = 1 << 7;
    const FIXED_LIST: u32 = 1 << 8;
    const DICT: u32 = 1 << 9;
    const SET: u32 = 1 << 10;
    const FROZENSET: u32 = 1 << 11;
    const TUPLE: u32 = 1 << 12;
    const PY_LIST: u32 = 1 << 13;
    const PY_DICT: u32 = 1 << 14;
    const PY_SET: u32 = 1 << 15;
    const GENERATOR: u32 = 1 << 16;
    Some(match t {
        IT::Int => INT,
        IT::Float => FLOAT,
        IT::Complex => COMPLEX,
        IT::Str => STR,
        IT::Bytes => BYTES,
        IT::Bool => BOOL,
        IT::None => NONE,
        IT::List | IT::ListOf(_) => LIST,
        IT::FixedList | IT::FixedListOf(_) => FIXED_LIST,
        IT::ListLike | IT::ListLikeOf(_) => LIST | FIXED_LIST,
        IT::Dict | IT::DictOf(..) => DICT,
        IT::Set | IT::SetOf(_) => SET,
        IT::FrozenSet | IT::FrozenSetOf(_) => FROZENSET,
        IT::Tuple(_) | IT::TupleAny => TUPLE,
        IT::PyList(_) => PY_LIST,
        IT::PyDict(..) => PY_DICT,
        IT::PySet(_) => PY_SET,
        IT::IteratorOf(_) => GENERATOR,
        _ => return None,
    })
}
