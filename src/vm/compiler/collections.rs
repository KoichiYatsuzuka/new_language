// vm/compiler/collections.rs — コレクションのリテラル（list / tuple / set / dict）・添字・スライス。

use crate::ast::{DictEntry, Expr, ListElemKind, SeqEntry};
use crate::vm::op::Op;

use super::kinds::may_rebind_locals;
use super::Compiler;

impl Compiler {
    /// 展開の無い要素を順に積み、数を返す。
    fn compile_seq_items(&mut self, items: &[SeqEntry]) -> Option<u16> {
        for it in items {
            self.compile_expr(it.expr())?;
        }
        u16::try_from(items.len()).ok()
    }

    /// 展開を含む列リテラルを「蓄積リスト ＋ `SeqExtend`」へコンパイルする。
    ///
    /// `[a, *b, c]` なら:
    /// ```text
    /// BuildList(0)          # 蓄積先
    /// a を push → BuildList(1) → SeqExtend   # 連続する通常要素はまとめて足す
    /// b を push → SeqExtend                  # 展開元はそのまま足す
    /// c を push → BuildList(1) → SeqExtend
    /// ```
    /// 仕上げは `SeqFinish(tag)`（list = 0 / tuple = 1 / set = 2 の作り分け）。
    ///
    /// ⚠ **順序どおりに足す**こと。`{*a, *b}` の重複排除は `SeqFinish` が最後に行う。
    fn compile_seq_spread(&mut self, items: &[SeqEntry], tag: u8) -> Option<()> {
        self.out.emit(Op::BuildList(0)); // 蓄積先
        let mut rest = items;
        while let Some(first) = rest.first() {
            // 先頭が展開なら 1 つ、そうでなければ次の展開の手前まで
            let run = if first.is_spread() { 0 } else { rest.iter().take_while(|it| !it.is_spread()).count() };
            let (now, later) = rest.split_at(run.max(1));
            let n = self.compile_seq_items(now)?;
            if run > 0 {
                self.out.emit(Op::BuildList(n));
            }
            self.out.emit(Op::SeqExtend);
            rest = later;
        }
        self.out.emit(Op::SeqFinish(tag));
        Some(())
    }

    /// `[..]`。`elem_kind` は型検査が決めた配列の種類（`list[float]` は `f64` の配列・2-4 の ②）。
    pub(super) fn compile_list(&mut self, items: &[SeqEntry], elem_kind: ListElemKind) -> Option<()> {
        let typed = elem_kind != ListElemKind::Val;
        // 展開が無ければ 1 命令
        if items.iter().any(|e| e.is_spread()) {
            self.compile_seq_spread(items, 0)?;
            self.emit_pack_elems(elem_kind);
        } else if items.is_empty() && typed {
            // 型の付いた空の `[]`（`mut xs: list[float] = []`・2-4 の ②）
            self.out.emit(Op::BuildEmptyListOf(elem_kind as u8));
        } else {
            let n = self.compile_seq_items(items)?;
            self.out.emit(if typed { Op::BuildListOf(n, elem_kind as u8) } else { Op::BuildList(n) });
        }
        Some(())
    }

    /// 積んである list / dict を型検査が決めた種類の配列に詰める（`Val` なら何も出さない）。
    fn emit_pack_elems(&mut self, elem_kind: ListElemKind) {
        if elem_kind != ListElemKind::Val {
            self.out.emit(Op::PackElems(elem_kind as u8));
        }
    }

    /// tuple（`tag` = 1）・set（`tag` = 2）のリテラル。展開が無ければ 1 命令 `build`（要素の数を渡す）。
    pub(super) fn compile_tuple_or_set(&mut self, items: &[SeqEntry], tag: u8, build: fn(u16) -> Op) -> Option<()> {
        if items.iter().any(|e| e.is_spread()) {
            return self.compile_seq_spread(items, tag);
        }
        let n = self.compile_seq_items(items)?;
        self.out.emit(build(n));
        Some(())
    }

    /// `{k: v, ..}`。`elem_kind` は型検査が決めた値の配列の種類（`dict[str, float]` は `f64` の配列・2-4 の ③）。
    pub(super) fn compile_dict(&mut self, entries: &[DictEntry], elem_kind: ListElemKind) -> Option<()> {
        // 展開が無ければ 1 命令
        if entries.iter().all(|e| matches!(e, DictEntry::Pair(..))) {
            self.compile_dict_pairs(entries)?;
        } else {
            // `{a: 1, **b, c: 2}` → 連続するペアを束ねた辞書を作り、
            // 展開元も辞書として `DictMerge` で合成していく。
            // ⚠ **順序どおりに合成する**（後から来たキーが勝つ）。
            self.out.emit(Op::BuildDict(0)); // 合成先
            let mut rest = entries;
            while let Some(first) = rest.first() {
                rest = if let DictEntry::Spread(src) = first {
                    self.compile_expr(src)?;
                    &rest[1..]
                } else {
                    let (now, later) = rest.split_at(rest.iter().take_while(|e| matches!(e, DictEntry::Pair(..))).count());
                    self.compile_dict_pairs(now)?;
                    later
                };
                self.out.emit(Op::DictMerge);
            }
        }
        self.emit_pack_elems(elem_kind);
        Some(())
    }

    /// 展開の無い `k: v` の列を積んで 1 つの辞書にする。
    fn compile_dict_pairs(&mut self, pairs: &[DictEntry]) -> Option<()> {
        let n = u16::try_from(pairs.len()).ok()?;
        for e in pairs {
            let DictEntry::Pair(k, v) = e else { unreachable!("the caller passes pairs only") };
            self.compile_expr(k)?;
            self.compile_expr(v)?;
        }
        self.out.emit(match self.overwritten_dict(pairs) {
            Some(at) => Op::BuildDictOver(n, at),
            None => Op::BuildDict(n),
        });
        Some(())
    }

    /// スライスの `b:e:s` を 3 つ積む。省略された要素は `Op::Nil`（= `Value::None`）。
    pub(super) fn compile_slice_parts(&mut self, parts: [&Option<Box<Expr>>; 3]) -> Option<()> {
        for part in parts {
            match part {
                Some(e) => self.compile_expr(e)?,
                None => {
                    self.out.emit(Op::Nil);
                }
            }
        }
        Some(())
    }

    /// 容器 `object` を積まずに、鍵 `index` の後で frame から借りて読み書きできれば、そのスロット（speed_plan.md 3-8）。
    /// 局所変数で、鍵の評価が局所変数を束縛し直せない形だけ（そのとき容器は前後で同じ・順は見えない）。
    pub(super) fn container_local(&self, object: &Expr, index: &Expr) -> Option<u16> {
        self.as_local(object).filter(|_| !may_rebind_locals(index))
    }

    /// `object[index]` の読み。
    pub(super) fn compile_subscript(&mut self, object: &Expr, index: &Expr, node_id: u32) -> Option<()> {
        match (index, self.container_local(object, index)) {
            (Expr::Slice { begin, end, step }, _) => {
                self.compile_expr(object)?;
                self.compile_slice_parts([begin, end, step])?;
                self.out.emit(Op::SubscriptSlice);
            }
            // 鍵が文字列の定数なら、鍵を積まない命令にする（`SubscriptLocalConst`・layout_plan.md 2-4）。
            // ⚠ 整数の定数（`xs[0]`）は対象にしない（`SubscriptLocal` は内側のループ〔`run_hot`〕が扱う）
            (Expr::Str(s), Some(slot)) => {
                let c = self.out.add_const(crate::interpreter::Value::Str(s.clone()));
                self.out.emit(Op::SubscriptLocalConst(slot, c));
            }
            (_, Some(slot)) => {
                self.compile_expr(index)?;
                self.out.emit(Op::SubscriptLocal(slot));
            }
            (_, None) => {
                self.compile_expr(object)?;
                self.compile_expr(index)?;
                self.out.emit(Op::Subscript);
            }
        }
        // `py_list` / `py_dict` から読んだ要素の照合（型検査が載せたときだけ・pandas_import_plan.md の 2-12）
        if self.annotations.py_read(node_id).is_some() {
            self.out.emit(Op::CheckPyRead(node_id));
        }
        Some(())
    }
}
