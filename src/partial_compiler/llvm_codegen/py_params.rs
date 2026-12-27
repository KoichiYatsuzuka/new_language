// llvm_codegen/py_params.rs — `mut` でない仮引数が Python のオブジェクトを受けていないかを、機械語の関数の入口で確かめる（open_bugs.md #121）。
//
// Python のオブジェクトは `mut` の束縛だけが受けられる（pandas_import_plan.md の D-3）。型から分かる引数は型検査が止めるので、確かめるのは
// `Any` のように型から分からない仮引数だけ。VM は束縛のたびに確かめる（`Interpreter::check_param_binding`）。
// ⚠ 以前は、VM から位置引数だけで呼ぶ経路と、機械語の関数どうしの呼び出しが確かめを通らず、`let x: Any` が Python のオブジェクトを受けた。
//   呼ぶ経路ごとに確かめると漏れるので、呼ばれた関数の入口 1 か所で確かめる。`gen` は対象外（仮引数を `mut` にできない・2-13 の例外）。

use super::*;
use crate::type_check::InferredType;

/// モジュールの文 `stmts` の中で、注釈に書ける名前のうち Arrow のクラス・`enum`・`new_type` のもの（Python のオブジェクトは入らない）。
/// import したものは、モジュールの名前と別名のどちらで書いた形も入れる。
///
/// 例: `import tags as t` の `tags.ar` に `class Tag` があれば `{"tags.Tag", "t.Tag"}`
pub(super) fn arrow_class_names(stmts: &[Stmt]) -> HashSet<String> {
    let declared = |body: &[Stmt]| -> Vec<String> {
        body.iter()
            .filter_map(|s| match s {
                Stmt::ClassDef { name, .. } | Stmt::EnumDef { name, .. } | Stmt::NewTypeDef { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect()
    };
    let mut out: HashSet<String> = declared(stmts).into_iter().collect();
    for s in stmts {
        match s {
            Stmt::Import { lang, module, alias, body, .. } if crate::module_path::is_arrow_source_lang(lang) => {
                for n in declared(body) {
                    out.extend(alias.iter().map(|a| format!("{a}.{n}")));
                    out.insert(format!("{}.{n}", module.join(".")));
                }
            }
            Stmt::FromImport { lang, module, names, body, .. } if crate::module_path::is_arrow_source_lang(lang) => {
                for n in declared(body) {
                    out.extend(names.iter().filter(|(name, _)| *name == n).map(|(name, alias)| alias.clone().unwrap_or_else(|| name.clone())));
                    out.insert(format!("{}.{n}", module.join(".")));
                }
            }
            _ => {}
        }
    }
    out
}

/// 型 `t` の変数に Python のオブジェクトが入りうるか。`classes` は [`arrow_class_names`]。分からない名前（protocol・trait など）は入りうるとみなす
/// （確かめが 1 回増えるだけ）。
pub(super) fn may_hold_python(t: &InferredType, classes: &HashSet<String>) -> bool {
    use InferredType as T;
    match t {
        T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None => false,
        T::List | T::ListOf(_) | T::FixedList | T::FixedListOf(_) | T::ListLike | T::ListLikeOf(_) | T::Dict | T::DictOf(..) | T::Set | T::SetOf(_)
        | T::FrozenSet | T::FrozenSetOf(_) | T::Tuple(_) | T::TupleAny | T::IteratorOf(_) | T::Ptr(_) => false,
        T::NamedInstance(n) => !classes.contains(n),
        T::GenericInstance { name, .. } => !classes.contains(name) && !classes.contains(&t.to_string()),
        T::Union(ts) => ts.iter().any(|t| may_hold_python(t, classes)),
        T::Result(a, b) => may_hold_python(a, classes) || may_hold_python(b, classes),
        _ => true,
    }
}

impl<'a> GenCtx<'a> {
    /// 関数 `name` の仮引数 `params` のうち、Python のオブジェクトが入りうる `mut` でないものを確かめる命令を出す（本体の前）。
    /// 捕まえた変数の仮引数（入れ子の関数・`async` の本体）は束縛ではないので確かめない。
    pub(super) fn emit_python_param_checks(&mut self, name: &str, params: &[Param]) {
        let own = self.own_params.get(name).copied().unwrap_or(params.len());
        for i in 0..params.len() {
            if self.fn_sigs[name].param_tys[i] == Ty::Handle {
                self.py_param_regs.push(format!("%_h{i}"));
            }
        }
        for (i, p) in params.iter().enumerate().take(own) {
            if p.mutable || p.name == "self" || self.fn_sigs[name].param_tys[i] != Ty::Handle {
                continue;
            }
            let t = p.type_ann.as_deref().and_then(InferredType::from_ann);
            if t.is_some_and(|t| !may_hold_python(&t, &self.arrow_classes)) {
                continue;
            }
            let ptr = self.str_const(p.name.as_bytes());
            self.call_cb(CB_CHECK_PARAM, &[format!("i64 %_h{i}"), ptr, format!("i32 {}", p.name.len())]);
        }
    }
}
