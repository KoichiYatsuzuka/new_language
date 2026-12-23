// vm/compiler/decl_stmt.rs — 名前を束縛する文: `let` / `mut` / `const` / `static mut` / `let a, b = t` / 入れ子の `fn`・`gen`・`enum` / `freeze`。
//
// ⚠ 最上位の宣言は slot ではなく**大域**（`DeclareGlobal`・#10-c）。文の内側の宣言は slot かセル（`names.rs`）。

use std::rc::Rc;

use crate::ast::{Expr, Param, Stmt, TemplateParam, TupleTarget};
use crate::token::Span;
use crate::vm::chunk::{ChunkEnumDef, ChunkFnDef, LetShare, TupleDecl};
use crate::vm::op::{DeclKind, Op};

use super::decls::{let_bind, LetBind};
use super::diag::bail;
use super::names::{Captures, FnGroup, Storage};
use super::Compiler;

/// 入れ子の `fn` / `gen` の定義（`Stmt::FnDef` / `Stmt::GenDef` の共通部分）。
pub(super) struct NestedFn<'a> {
    pub(super) name: &'a str,
    pub(super) template_params: &'a [TemplateParam],
    pub(super) params: &'a [Param],
    pub(super) body: &'a [Stmt],
    pub(super) decorators: &'a [Expr],
    /// 戻り値の型（`gen` は産出する値の型）。
    pub(super) return_type: &'a Option<String>,
    pub(super) is_generator: bool,
    /// 続けて定義した入れ子の関数の組（メンバーの名前・自分の位置）。組でなければ `None`（3-3）。
    pub(super) group: Option<FnGroup>,
}

impl Compiler {
    /// `const x = e`・`mut x = e`。最上位モード（#10-c）では slot ではなくグローバルへ宣言する（`DeclareGlobal`）。
    /// `const` は写さない・フリーズしない。`mut` は常に写す（deep_copy）。
    pub(super) fn compile_const_or_mut(&mut self, name: &str, type_ann: &Option<String>, e: &Expr, is_mut: bool) -> Option<()> {
        self.compile_expr(e)?;
        self.emit_coerce_binding(type_ann, e);
        if name == "_" {
            self.out.emit(Op::Pop);
        } else if let Some(ni) = self.toplevel_decl_name(name) {
            self.out.emit(Op::DeclareGlobal(ni, if is_mut { DeclKind::Mut } else { DeclKind::Const }));
        } else if let Some(&i) = self.names.cells.get(name) {
            // 入れ子 `fn` に可変キャプチャされるローカル（#27-d 段階 2b）。`const` は、同じ名前の `mut` が捕まえられてセルに
            // なったとき（known_bugs.md #58）
            self.fresh_cell_for_decl(i);
            self.out.emit(if is_mut { Op::StoreCellDeepCopy(i) } else { Op::StoreCell(i) });
        } else {
            let slot = self.names.slot_of(name)?;
            self.out.emit(if is_mut { Op::StoreLocalDeepCopy(slot) } else { Op::StoreLocal(slot) });
        }
        Some(())
    }

    /// 最上位の `let x = e`（#10-c）。ソースが識別子のときの可変性は**コンパイル時に
    /// 分からない**ので、予測せず `LetFromIdent` でソース名を渡し、`exec_let` と同じ判断を実行時に行う（#27-c）。
    fn compile_toplevel_let(&mut self, name: &str, type_ann: &Option<String>, e: &Expr) -> Option<()> {
        let kind = match let_bind(e, |_| None) {
            LetBind::Share => DeclKind::LetPlain,
            LetBind::FromName(src) => DeclKind::LetFromIdent(self.out.add_name(src)),
            LetBind::CopyFreezeExpr => DeclKind::LetFreezeInstance,
            // 可変性を渡していない（`|_| None`）ので名前は全部 `FromName` になる。
            LetBind::CopyFreezeName => unreachable!("top-level let: source mutability is not known here"),
        };
        let ni = self.out.add_name(name);
        self.compile_expr(e)?;
        self.emit_coerce_binding(type_ann, e);
        self.out.emit(Op::DeclareGlobal(ni, kind));
        Some(())
    }

    /// `let x = e`。最上位の宣言なら [`Self::compile_toplevel_let`]。
    pub(super) fn compile_let(&mut self, name: &str, type_ann: &Option<String>, e: &Expr) -> Option<()> {
        if self.toplevel_decl_name(name).is_some() && name != "_" {
            return self.compile_toplevel_let(name, type_ann, e);
        }
        if name == "_" {
            self.compile_expr(e)?;
            self.out.emit(Op::Pop);
        } else {
            // 同じ名前の `mut`（兄弟のブロックなど）が入れ子の `fn` に捕まえられると、名前はセルになる（known_bugs.md #58）。
            // 束縛の規則（複製・フリーズ）は slot への格納で行い、できた値をセルへ移す。
            let cell = self.names.cells.get(name).copied();
            let slot = match cell {
                Some(_) => self.out.alloc_temp()?,
                None => self.names.slot_of(name)?,
            };
            // ソースの種類で store op を選ぶ（exec_let のセマンティクスに一致）。
            //
            // ⚠ **`exec_let` は `Resolution` を見ない**。`Expr::Ident` なら何であれ
            // `get_var(src)` の可変性で分岐する。よってここも**識別子は全て識別子として
            // 扱う**こと（`Resolution::Global` を非識別子式の枝へ落とすと、可変グローバルを
            // ソースにした `let` でコピー＆フリーズが漏れる）。
            // ident ソースのうち**可変性がコンパイル時に分かる**もの（＝slot にある）。
            // 可変なら copy+freeze、不変ならそのまま。slot に無い ident（グローバル・未定義）は
            // **実行時に**ソースの可変性を見る（`FromName`）。判断そのものは `let_bind`（ネイティブと共有）。
            let store = match let_bind(e, |e| self.names.source_mutability(e)) {
                LetBind::Share => Op::StoreLocal(slot),
                LetBind::CopyFreezeName => Op::StoreLocalCopyFreeze(slot),
                LetBind::CopyFreezeExpr => Op::StoreLocalFreezeInstance(slot),
                LetBind::FromName(nm) => {
                    let ni = self.out.add_name(nm);
                    Op::StoreLocalFromIdent(slot, ni)
                }
            };
            self.compile_expr(e)?;
            self.emit_coerce_binding(type_ann, e);
            self.out.emit(store);
            if let Some(i) = cell {
                self.fresh_cell_for_decl(i);
                self.out.emit(Op::LoadLocal(slot));
                self.out.emit(Op::StoreCell(i));
                self.out.free_temp();
            }
        }
        Some(())
    }

    /// 型注釈が `float` の宣言なら、スタックトップを昇格する op を出す（案 B・2026-09-08）。
    ///
    /// ⚠ **`compile_expr` の直後・ストア op の直前**に呼ぶこと。ツリーウォークの
    /// [`crate::interpreter::exec::vars::coerce_binding`] と同じ位置・同じ判断にする。
    /// 位置がずれると `let b: float = 3` の値がツリーウォークと VM で食い違う。
    /// ⚠ 初期化子が**既に float リテラル**なら op を出さない。昇格が確実に no-op である
    /// ことがコンパイル時に判るケースで、`bench_*` 例題にも入るため A/B 計測を濁さないよう
    /// 落としておく。⚠ **int リテラルは落とさない** — こちらは実際に昇格が起きる。
    pub(super) fn emit_coerce_binding(&mut self, type_ann: &Option<String>, init: &Expr) {
        if matches!(init, Expr::Float(_)) {
            return;
        }
        let Some(ann) = type_ann.as_deref() else { return };
        // C ABI 別名（`float32` / `float64`）も基底型で判定する。
        let ann = crate::ast::c_abi_base_type(ann).unwrap_or(ann);
        if ann == "float" {
            self.out.emit(Op::CoerceFloat);
        }
    }

    /// 捕まえられた変数（セル `i`）の宣言で、書く前に新しいセルに取り替える（`FreshCell`・open_bugs.md #83）。
    ///
    /// ブロックのスコープでは、宣言を実行するたびに新しい変数ができる。VM は関数の枠に名前ごとに 1 つのセルを置くので、宣言が
    /// 中身を書き換えるだけだと、ループの本体の宣言を捕まえた関数が全部の反復で 1 つの変数を共有し、ループの後で呼ぶと全部
    /// 最後の反復の値になった（#77 のループ変数と同じ）。取り替えるのは、ループの中の宣言（2 回目からの実行）と、同じセルを前の
    /// 宣言でもう書いたとき（兄弟のブロックの同じ名前・known_bugs.md #58。前のブロックで作った関数が後の宣言の値を見ない）。
    /// どちらでもない宣言（セルの最初の宣言）は取り替えない（枠の始めの空のセルに書けばよい・命令列も変わらない）。
    /// ⚠ 右辺を評価した後に出す（右辺が同じ名前の前の変数を読むことは無い〔同じ名前を外側で宣言し直すのは静的なエラー〕が、
    ///   命令の配列を宣言の書き込みの直前にそろえる）。
    fn fresh_cell_for_decl(&mut self, i: u16) {
        let again = !self.names.declared_cells.insert(i);
        if again || !self.flow.loops.is_empty() {
            self.out.emit(Op::FreshCell(i));
        }
    }

    /// `static mut x = e`（#27-d）。記憶域は `Interpreter::static_cells`（宣言位置がキー）。
    ///
    /// `exec_static_var` は **セルが既にあれば初期化子を評価しない**ので、
    /// 「あればジャンプで飛び越す」形に落とす:
    ///   StaticInit(span, after) ─ セルがあれば after へ
    ///   <初期化子>
    ///   StaticStore(span)       ─ セルを作って値を入れる
    ///   after:
    /// ⚠ ツリーウォークは毎回 `declare_var(name, Var::new_cell(cell))` するが、VM は
    /// 名前の束縛を持たず読み書きを直接セルへ落とすので、宣言そのものは何も出さない。
    pub(super) fn compile_static(&mut self, name: &str, expr: &Expr, span: &Span) -> Option<()> {
        // 採番済みの宣言位置と一致することを前提にする（prepass が入れたもの）。
        let Some(decl_span) = self.names.statics.get(name) else {
            // 入れ子ブロックの中の `static`（prepass が見ていない）は非対応。
            bail("static-nested", None);
            return None;
        };
        debug_assert_eq!(
            (decl_span.line, decl_span.col),
            (span.line, span.col),
            "static の宣言位置が prepass と compile でずれている"
        );
        let si = self.out.add_span(decl_span);
        let guard = self.out.emit(Op::StaticInit(si, 0)); // 飛び先は後でパッチ
        self.compile_expr(expr)?;
        self.out.emit(Op::StaticStore(si));
        self.out.chunk.code[guard] = Op::StaticInit(si, self.out.here());
        Some(())
    }

    /// 関数本体の `enum` 定義（#68）。組み立ては `build_enum_classes`（ツリーウォークと
    /// 同一）で、ここは**記憶域だけ**を決める。
    ///
    /// ⚠ `slot_of` が `None` を返したら bail する＝ **slot を持たない文脈
    /// （最上位・モジュール本体）ではここに載らない**。そこは
    /// `is_toplevel_compile_target` が除外していて `exec_enum_def` が走る。
    /// この 1 行が「載る文脈」を自分で閉じているので、入口ごとの場合分けが要らない。
    pub(super) fn compile_enum_def(&mut self, name: &str, variants: &[(String, Option<Expr>)]) -> Option<()> {
        let slot = self.names.slot_of(name)?;
        for e in variants.iter().filter_map(|(_, e)| e.as_ref()) {
            self.compile_expr(e)?;
        }
        let variants = variants.iter().map(|(n, e)| (n.clone(), e.is_some())).collect();
        let idx = u32::try_from(self.out.chunk.enum_defs.len()).ok()?;
        self.out.chunk.enum_defs.push(ChunkEnumDef { name: name.to_string(), variants, slot });
        self.out.emit(Op::EnumDef(idx));
        Some(())
    }

    /// `freeze x`（#27-c）。`let x = x` と同じ結果にする（python_builtins_plan.md のタスク 1-9）。
    pub(super) fn compile_freeze(&mut self, name: &str, span: &Span) {
        if self.names.is_unbound_local(name) {
            // 見えていない名前の `freeze`（R-1）。`FreezeVar` のミス経路（最上位）と同じ文言。
            self.out.emit_fail(&format!("{span}: NameError: '{name}' is not defined"));
            return;
        }
        match self.names.storage(name) {
            // クロージャが捕まえた変数（`exec_freeze` と同じ文言）。
            Storage::Cell(_) => self
                .out
                .emit_fail(&format!("{span}: TypeError: cannot freeze '{name}' because it is captured by a closure")),
            Storage::Static(_) => self.out.emit_fail(&format!("{span}: TypeError: cannot freeze static variable '{name}'")),
            // ⚠⚠ 関数の中の変数（slot）。以前は `FreezeVar` が名前でスコープを探し、slot に居る
            //   変数を見つけられず `NameError: 'c' is not defined` だった（関数の中の `freeze` が
            //   すべて動かなかった・例題が最上位でしか書いていなかった）。
            //   `let x = <mut 変数>` と同じ命令（深いコピーを不変にして書き戻す）。
            Storage::Local(slot) => {
                self.out.emit(Op::LoadLocal(slot));
                self.out.emit(Op::StoreLocalCopyFreeze(slot));
            }
            Storage::Outside => {
                let ni = self.out.add_name(name);
                self.out.emit(Op::FreezeVar(ni));
            }
        }
    }

    /// 入れ子 `fn` 定義（#27）。捕捉の扱いは `fn` と `gen` で同じ（B13 段階 E）。
    ///
    /// ⚠ **本体はここではコンパイルしない**。`Op::MakeFn` が参照する `ChunkFnDef` に積むだけで、
    /// 実際のコンパイルは初回呼び出し時に**定義サイト単位**で行う（#30）。
    pub(super) fn compile_nested_fn_def(&mut self, def: NestedFn) -> Option<()> {
        let NestedFn { name, params, body, is_generator, group, .. } = def;
        if !def.template_params.is_empty() {
            bail("nested-fn-template", None);
            return None;
        }
        if !def.decorators.is_empty() {
            bail("nested-fn-decorator", None);
            return None;
        }
        let Some(Captures { slots: captures, cells: cell_captures, statics }) = self.names.nested_fn_captures(params, body) else {
            // 事前解析（`nested_fn_free_names`）が拾えなかった可変キャプチャ。
            bail("nested-fn-mutable-capture", None);
            return None;
        };
        let static_captures = statics.into_iter().map(|(n, span)| (n, self.out.add_span(&span))).collect();
        // 定義の時点でまだ見えていない外側の名前を捕まえる形（R-1・name_scope_plan.md の D-1 = (a)）。
        // 入れ子の関数は定義した時点の値を写すので、その時点に無い名前は写せない。以前は書かれていない枠
        // （`None`）を写し、後で `print(x)` が `None`、`b()` が `'NoneType' object is not callable` になっていた。
        // ⚠ **自分の名前と組の相手は対象外**（name_scope_plan.md のフェーズ 3）。値を写さず、呼び出すときに
        //   自分（`CapturedVar::SelfFn`）・組から作った相手（`CapturedVar::Sibling`）を渡す（`run.rs` の `make_fn`）。
        let members: Rc<[String]> = group.as_ref().map(|(m, _)| m.clone()).unwrap_or_else(|| Rc::from([]));
        if let Some(unbound) = captures
            .iter()
            .chain(cell_captures.iter())
            .map(|(n, _)| n.as_str())
            .find(|n| *n != name && !members.iter().any(|m| m == n) && self.names.is_unbound_local(n))
        {
            self.out.emit_unbound_local(unbound);
            return Some(());
        }
        let slot = self.names.slot_of(name)?;
        // 同じブロックで先に書いた同名の `fn` だけを多重定義にまとめる（known_bugs.md #42）。枠は関数全体で 1 つの平らな表
        // なので、枠の値を見るだけでは、前の反復・並んだ別のブロックの同名の関数が残っている。
        let merge = !is_generator && self.names.redefines_fn(name);
        let idx = u32::try_from(self.out.chunk.fn_defs.len()).ok()?;
        // 最後のメンバーの `MakeFn` が、組の最初のメンバーの添字から組を繋ぐ（3-3）。
        let group_first = match &group {
            Some((_, 0)) => {
                self.names.group_start = Some(idx);
                None
            }
            Some((m, k)) if *k + 1 == m.len() => self.names.group_start.take(),
            _ => None,
        };
        let copy_captures: Vec<String> =
            captures.iter().filter(|(n, _)| self.names.for_targets.contains_key(n)).map(|(n, _)| n.clone()).collect();
        self.out.chunk.fn_defs.push(ChunkFnDef {
            name: name.to_string(),
            params: params.to_vec(),
            // #45: ここで 1 回だけ複製する。以降の実体は Rc を clone するだけ。
            body: Rc::from(body),
            return_type: def.return_type.clone(),
            is_generator,
            slot,
            captures,
            copy_captures,
            cell_captures,
            static_captures,
            // #30: 実体ごとではなく**定義サイトごと**に本体をコンパイルする。
            // 最初の呼び出しで埋まり、以降の実体は同じ `Rc<Chunk>` を共有する。
            compiled: Default::default(),
            // 外側の名前はコンパイラが知らない（呼び出し側が `Chunk::set_nested_qualnames` で埋める）。
            qualname: None,
            group: members,
            group_first,
            merge,
        });
        self.out.emit(Op::MakeFn(idx));
        Some(())
    }

    /// `let a, b = t`（#27-c）。
    ///
    /// 束縛先は slot（制御フロー内の宣言）とグローバル宣言（最上位の宣言文）の 2 通り。
    /// `collect_nested_decls` が入れ子のターゲットにだけ slot を割り当てるので、その有無で判別できる。
    /// ⚠ 混ぜると `for` の 2 回目で「already declared」になる（`built_in.ar` の `zx`）。
    pub(super) fn compile_let_tuple(&mut self, stmt: &Stmt, targets: &[TupleTarget], value: &Expr) -> Option<()> {
        let name_of = |t: &TupleTarget| match t {
            TupleTarget::Let(n) | TupleTarget::Bare(n) | TupleTarget::Mut(n) => Some(n.clone()),
            TupleTarget::Wildcard => None,
        };
        let slots: Vec<Option<u16>> = targets
            .iter()
            .map(|t| name_of(t).and_then(|n| self.names.slots.get(&n)))
            .collect();
        // 入れ子の `fn` に可変に捕捉された名前は、slot からセルへ移っている（known_bugs.md #51）。
        let cells: Vec<Option<u16>> = targets
            .iter()
            .map(|t| name_of(t).and_then(|n| self.names.cells.get(&n).copied()))
            .collect();
        let any_slot = slots.iter().chain(&cells).any(|s| s.is_some());
        if any_slot {
            // 一部だけ slot に載る形は想定外（`collect_nested_decls` は全ターゲットを
            // まとめて登録する）。取りこぼしを黙って混ぜないよう弾く。
            if targets
                .iter()
                .zip(slots.iter().zip(&cells))
                .any(|(t, (s, c))| name_of(t).is_some_and(|n| n != "_") && s.is_none() && c.is_none())
            {
                bail("let-tuple-partial-slots", Some(stmt));
                return None;
            }
        } else if !self.writes_toplevel_globals() {
            // 最上位モードでないのに slot も無い ＝ 束縛先が決まらない。
            bail("let-tuple-no-target", Some(stmt));
            return None;
        }
        // `let` の要素を写すか（known_bugs.md #59 の ②・`let x = <右辺>` と同じ判断）。書き換えられない名前の組だけ共有する
        let local = |e: &Expr| match self.writes_toplevel_globals() {
            true => None,
            false => self.names.source_mutability(e),
        };
        let share = match let_bind(value, local) {
            LetBind::Share => LetShare::Share,
            LetBind::FromName(n) => LetShare::FromName(self.out.add_name(n)),
            LetBind::CopyFreezeName | LetBind::CopyFreezeExpr => LetShare::Copy,
        };
        let exact = any_slot && !targets.iter().any(|t| matches!(t, TupleTarget::Wildcard));
        // 右辺が同じ数の組の表示なら、組を作らずに受ける（`LetTupleParts`・speed_plan.md 3-7）
        let parts = match value {
            Expr::Tuple(items) if exact && items.len() == targets.len() && !items.iter().any(|e| e.is_spread()) => Some(items),
            _ => None,
        };
        match parts {
            Some(items) => {
                // `Expr::Tuple` と同じく、要素には深さを渡さない
                self.flow.pending = None;
                for item in items {
                    self.compile_expr(item.expr())?;
                }
            }
            None => self.compile_expr(value)?,
        }
        if any_slot {
            for &c in cells.iter().flatten() {
                self.fresh_cell_for_decl(c);
            }
        }
        let i = u32::try_from(self.out.chunk.tuple_decls.len()).ok()?;
        self.out.chunk.tuple_decls.push(TupleDecl {
            exact,
            share,
            targets: targets.to_vec(),
            slots: if any_slot { slots } else { Vec::new() },
            cells: if any_slot { cells } else { Vec::new() },
        });
        match parts {
            Some(items) => self.out.emit(Op::LetTupleParts(i, u16::try_from(items.len()).ok()?)),
            None => self.out.emit(Op::LetTuple(i)),
        };
        Some(())
    }
}
