// vm/compiler/overwritten/nested.rs — 代入 `x = ..` の右辺の、入れ子の生成・辞書・リスト・タプルの中に、`x` の今の値が 1 回だけある形を控える
// （`x = {"k": x}`・`x = Box([x])`・`x = T(Wrap(x), 1)`・open_bugs.md の #79・2026-12-25）。`x` は、変数からたどったフィールド（`self.d`）でもよい。
//
// 右辺そのものの生成の引数（`x = C(.., x, ..)`）は親のモジュールが控える。ここは、それより深い所と、辞書のリテラル。控えないと、格納のたびに
// 変数と共有しているとみなして、つなぐたびに連なり全体を写した。
//
// 控えてよいのは、`x` を読んでから代入が終わるまで、変数の値に触れるコードが走らないとき:
// - `x` は右辺に 1 回だけ現れ、右辺に文を持つ式（ブロック式など）が無い
// - 囲む生成は、値をフィールドへ入れるだけのクラス（コンパイル時には分からないので、実行時に確かめる・`vm/run/overwritten.rs`）
// - 局所変数でなければ（呼んだ関数からも届く。フィールドも）、ほかの部分式はどれも数・文字列のリテラルか名前

use crate::ast::{CallArg, DictEntry, Expr, SeqEntry};
use crate::expr_walk::SubPart;
use crate::vm::chunk::{Enclosing, FieldPlace, NestedOverwrite, OverwrittenArgs, PlaceRoot};

use super::super::kinds::{as_const_lit, static_plain};
use super::super::names::Storage;
use super::super::Compiler;
use super::{is_place, Target};

/// 右辺から `x` までの経路の 1 段（外から）。
enum Step<'e> {
    /// 生成 `class(..)` の、積む順で `arg` 番目の引数の中（引数は `n_args` 個）
    Call { node_id: u32, class: &'e str, arg: usize, n_args: usize },
    /// 辞書のリテラルの `value` 番目の値の中
    Dict { entries: &'e [DictEntry], value: usize },
    /// リスト・タプルのリテラルの要素の中（組み立ては写さないので、控えるものは無い）
    Seq,
}

/// `target` が `e` に現れる回数。文を持つ式があれば、分からないので 2 以上にする。
fn occurrences(e: &Expr, target: &Target) -> usize {
    let mut n = usize::from(is_place(e, target));
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => n += occurrences(e, target),
        SubPart::Body(_) | SubPart::ForTarget(_) => n += 2,
    });
    n
}

impl Compiler {
    /// `target = value` の、入れ子の中にある `target` の今の値を控える。`local` は、`target` がこの関数のスロットの変数か。
    pub(super) fn record_nested_overwrite(&mut self, target: &Target, local: bool, value: &Expr) {
        if !matches!(value, Expr::Call { .. } | Expr::Dict(..) | Expr::List(..) | Expr::Tuple(..)) || occurrences(value, target) != 1 {
            return;
        }
        let mut steps = Vec::new();
        let mut others = Vec::new();
        if !self.path_to(value, target, &mut steps, &mut others) {
            return;
        }
        // 右辺そのものの生成の引数は、親のモジュールが控えた
        if matches!(steps[..], [Step::Call { .. }]) {
            return;
        }
        let plain = |e: &&Expr| as_const_lit(e).is_some() || matches!(e, Expr::Str(_) | Expr::None) || (matches!(e, Expr::Ident { .. }) && static_plain(&self.annotations, e));
        if !local && !others.iter().all(plain) {
            return;
        }
        let Some(root) = self.place_root(target.0) else { return };
        let place = FieldPlace { root, path: target.1.iter().map(|f| f.to_string()).collect() };
        let mut classes = Vec::new();
        let last = steps.len() - 1;
        for (depth, step) in steps.into_iter().enumerate() {
            match step {
                Step::Seq => {}
                Step::Call { node_id, class, arg, n_args } => {
                    let Some(class) = self.place_root(class).filter(|c| matches!(c, PlaceRoot::Global(_) | PlaceRoot::Name(_))) else { return };
                    classes.push(Enclosing { class, arg: arg as u32, n_args: n_args as u32 });
                    let bit = 1u32 << arg;
                    let (mask, inside) = if depth == last { (bit, 0) } else { (0, bit) };
                    let nested = Some(Box::new(NestedOverwrite { place: place.clone(), inside, classes: classes.clone() }));
                    self.out.chunk.overwritten_args.insert(node_id, OverwrittenArgs { mask, reachable: !local, field: None, nested });
                }
                Step::Dict { entries, value } => {
                    let Ok(at) = u16::try_from(self.out.chunk.overwritten_dicts.len()) else { return };
                    self.out.chunk.overwritten_dicts.push(NestedOverwrite { place: place.clone(), inside: value as u32, classes: classes.clone() });
                    self.overwritten_dicts.push((entries.as_ptr() as usize, at));
                }
            }
        }
    }

    /// 展開の無い辞書のリテラル `pairs` が控えたもの（[`Self::record_nested_overwrite`]）なら、`Chunk::overwritten_dicts` の番号。
    pub(in crate::vm::compiler) fn overwritten_dict(&self, pairs: &[DictEntry]) -> Option<u16> {
        self.overwritten_dicts.iter().find(|(at, _)| *at == pairs.as_ptr() as usize).map(|(_, i)| *i)
    }

    /// 変数 `name` の今の値を、生成の直前に読む所。`static mut` は `None`（位置で引く別の記憶域・まれなので今までどおり写す）。
    pub(super) fn place_root(&self, name: &str) -> Option<PlaceRoot> {
        Some(match self.names.storage(name) {
            Storage::Local(slot) => PlaceRoot::Local(slot),
            Storage::Cell(i) => PlaceRoot::Cell(i),
            Storage::Static(_) => return None,
            Storage::Outside if self.reads_by_name() => PlaceRoot::Name(name.to_string()),
            Storage::Outside => PlaceRoot::Global(name.to_string()),
        })
    }

    /// `e` から `target` までの経路を `steps` に積む。途中の、`target` を含まない部分式は `others` へ。生成・辞書・リスト・タプルのほかの
    /// 式を通るなら偽。
    fn path_to<'e>(&self, e: &'e Expr, target: &Target, steps: &mut Vec<Step<'e>>, others: &mut Vec<&'e Expr>) -> bool {
        if is_place(e, target) {
            return true;
        }
        // (`target` を含む部分式, その段)
        let (inner, step) = match e {
            Expr::Call { func, args, node_id, .. } if *node_id != 0 && args.iter().all(|a| matches!(a, CallArg::Positional(_) | CallArg::Keyword { .. })) => {
                let Expr::Ident { name: class, .. } = func.as_ref() else { return false };
                let Some(pushed) = self.pushed_args(args, *node_id) else { return false };
                let Some(arg) = pushed.iter().position(|a| a.is_some_and(|a| occurrences(a, target) > 0)) else { return false };
                if arg >= 32 {
                    return false;
                }
                others.extend(pushed.iter().enumerate().filter(|(i, _)| *i != arg).filter_map(|(_, a)| *a));
                (pushed[arg].expect("the argument was found by its expression"), Step::Call { node_id: *node_id, class, arg, n_args: pushed.len() })
            }
            Expr::Dict(entries, _) if entries.iter().all(|e| matches!(e, DictEntry::Pair(..))) => {
                let mut found = None;
                for (i, entry) in entries.iter().enumerate() {
                    let DictEntry::Pair(k, v) = entry else { return false };
                    others.push(k);
                    if occurrences(v, target) > 0 {
                        found = Some((v, i));
                    } else {
                        others.push(v);
                    }
                }
                // キーの中（`{x: 1}`）は今までどおり写す
                let Some((v, i)) = found else { return false };
                (v, Step::Dict { entries, value: i })
            }
            Expr::List(items, _) | Expr::Tuple(items) if items.iter().all(|i| matches!(i, SeqEntry::Item(_))) => {
                let mut found = None;
                for item in items {
                    let SeqEntry::Item(v) = item else { return false };
                    if occurrences(v, target) > 0 {
                        found = Some(v);
                    } else {
                        others.push(v);
                    }
                }
                let Some(v) = found else { return false };
                (v, Step::Seq)
            }
            _ => return false,
        };
        steps.push(step);
        self.path_to(inner, target, steps, others)
    }
}
