// vm/compiler/calls.rs — 呼び出しのコンパイル（引数・キーワード・FFI 情報・書き戻し先・async 投入）。
//
// ⚠ **FFI 境界検査の表示情報（`ffi_call_info`）を落とすと VM 経路だけ素通りする**（#22-a と同型）。
// ⚠ native の `mut` ポインタ書き戻しは**引数式が有るコンパイル時に**先を決めて副表へ置く（#48）。


use std::collections::HashSet;

use crate::ast::{
    CallArg, Expr, Param, Stmt, Resolution,
};

use crate::interpreter::FastBuiltin;
use crate::vm::op::Op;
use super::*;


impl Compiler {
    /// メソッド呼び出しの表示名と位置を副表へ記録する（#27-b・FFI 境界検査のメッセージ用）。
    ///
    /// ツリーウォークの `callee_display_name` と**同じ規則**で作ること
    /// （`obj.attr` 形は `base.attr`、それ以外は `attr`）。ずれると off/auto で
    /// エラーメッセージが食い違う（`ffi_boundary_check_error.ar` が検出した）。
    pub(super) fn record_ffi_call_info(
        &mut self,
        node_id: u32,
        object: &Expr,
        attr: &str,
        span: &crate::token::Span,
    ) {
        if node_id == 0 {
            return; // 未採番（合成 AST 等）は検査キーが引けない
        }
        let display = match object {
            Expr::Ident { name, .. } => format!("{name}.{attr}"),
            _ => attr.to_string(),
        };
        let ni = self.add_name(&display);
        let si = self.add_span(span);
        self.chunk.ffi_call_info.insert(node_id, (ni, si));
    }

    /// 入れ子 `fn` がキャプチャする外側ローカル（名前, slot）を求める（#27）。
    ///
    /// `capture_env` と**同じ自由変数の定義**（参照 − 自前の名前）を使い、現在の `slots`
    /// （＝外側関数のローカル）と交わるものを返す。交わらなければ空 Vec（キャプチャなし）。
    /// ⚠ **`capture_env` と定義がずれると閉包変数が黙って消える**。片方を変えたら両方見ること。
    ///
    /// **可変ローカルを 1 つでも掴むなら `None`**。ツリーウォークはそこで `Var::Cell` へ昇格して
    /// 外側と共有するが、VM のフラット slot（`Value` 直値）では共有セルを表現できない。
    ///
    /// 返す順序は **slot 昇順**（決定的。`captured_env` は `HashMap` なので順序は挙動に影響しないが、
    /// Chunk が実行ごとに変わらないようにするため）。
    #[allow(clippy::type_complexity)]
    pub(super) fn nested_fn_captures(
        &mut self,
        params: &[Param],
        body: &[Stmt],
    ) -> Option<(Vec<(String, u16)>, Vec<(String, u16)>, Vec<(String, u32)>)> {
        // ⚠ 自由変数は [`crate::interpreter::fn_free_names`] 1 箇所（B7）。既定値の式が読む名前も入る（#14）。
        let referenced = crate::interpreter::fn_free_names(params, body);

        let mut caps: Vec<(String, u16)> = Vec::new();
        let mut cell_caps: Vec<(String, u16)> = Vec::new();
        let mut static_caps: Vec<(String, u32)> = Vec::new();
        // `add_span` が `&mut self` を要るので、走査順を安定させるためソートしてから回す。
        let mut referenced: Vec<&String> = referenced.iter().collect();
        referenced.sort();
        for n in referenced {
            // `static mut` のキャプチャ（#27-d 段階 2b）。セルは `Interpreter::static_cells` に
            // あるので、span を運んで実行時に共有する（値のコピーでは書き戻りが消える）。
            if let Some(span) = self.statics.get(n).cloned() {
                let si = self.add_span(&span);
                static_caps.push((n.clone(), si));
                continue;
            }
            // 外側フレームのセル変数のキャプチャ（#27-d 段階 2b）。セル index をそのまま渡す。
            if let Some(&i) = self.cells.get(n) {
                cell_caps.push((n.clone(), i));
                continue;
            }
            let Some(&slot) = self.slots.get(n) else {
                continue; // 外側ローカルでない（グローバル等）＝キャプチャ対象外
            };
            // ループ変数は、ループの間だけ temp のスロットに置く（`take_for_target`）。temp のスロットにも関数の枠のスロットにも宣言の可変性は無い
            // （枠のスロットはいつも可変）ので、ループに入ったときに控えた `for` / `for mut` を見る。⚠ 以前は temp のスロットを「可変」とみなして諦め、ループ変数を捕まえる入れ子の `fn` が
            // `VmForceError` になった（open_bugs.md #56）。`let` と同じく、定義した時の値を写して捕まえる
            let mutable = match self.for_targets.get(n) {
                Some(&m) => m,
                None => self.slot_mut.get(slot as usize).copied().unwrap_or(true),
            };
            if mutable {
                // 可変ローカルのキャプチャ。セル化は `nested_fn_free_names` の
                // 事前解析が担うので、ここへ来るのは解析漏れ（保守的に諦める）。
                return None;
            }
            caps.push((n.clone(), slot));
        }
        caps.sort_by_key(|(_, s)| *s);
        cell_caps.sort_by_key(|(_, i)| *i);
        static_caps.sort_by(|a, b| a.0.cmp(&b.0));
        Some((caps, cell_caps, static_caps))
    }

    /// 呼び出し引数の `is_mutable`（`eval_call_args` と同じ判定: 変数 ident は変数の可変性、
    /// それ以外の式は保守的に true）。VM は base ローカルしか読まないので slot_mut で判定できる。
    /// 呼び出しに「重ならない引数」のフラグ（型検査の注釈）があれば [`crate::vm::op::MASK_DISJOINT_INFO`]（4-6）。
    /// 束縛で何もしない呼び出し（型検査の `trivial_binds`）のフラグ [`crate::vm::op::MASK_TRIVIAL_BIND`]（call_speed_plan.md 5-4）。
    /// 引数が 29 個以上なら立てない（bit 29 が引数のフラグと重なる）。
    pub(super) fn trivial_bind_bit(&self, argc: usize, node_id: u32) -> u32 {
        if argc < 29 && self.annotations.is_trivial_bind(node_id) {
            crate::vm::op::MASK_TRIVIAL_BIND
        } else {
            0
        }
    }

    /// 引数が [`crate::vm::op::DISJOINT_PACK_MAX`] 個以下なら、フラグそのものも `mut_mask` に詰める（実行時に表を引かない・
    /// call_speed_plan.md 7-2）。⚠ `argc` は命令の引数の数（焼き入れた既定値を含む）。詰めたフラグが `mut` の値かのフラグ（ビット 0〜argc-1）と
    /// 重ならないように、命令の数で決める。
    pub(super) fn disjoint_info_bit(&self, argc: usize, node_id: u32) -> u32 {
        use crate::vm::op::{DISJOINT_PACK_MAX, DISJOINT_SHIFT, MASK_DISJOINT_INFO};
        let disjoint = self.annotations.disjoint_args(node_id);
        if argc >= 30 || disjoint == 0 {
            return 0;
        }
        if argc <= DISJOINT_PACK_MAX {
            MASK_DISJOINT_INFO | ((disjoint & ((1u32 << argc) - 1)) << DISJOINT_SHIFT)
        } else {
            MASK_DISJOINT_INFO
        }
    }

    pub(super) fn arg_is_mutable(&self, e: &Expr) -> bool {
        // 型検査が不変と証明した経路（`let` が根の属性・添字・`let` のコンテナのループ変数）は複製しない
        // （copy_alloc_speed_plan.md 3-2）。載っていない式は下の今までの規則（迷ったら「可変」＝複製する）。
        if e.node_id().is_some_and(|id| self.annotations.is_immutable_path(id)) {
            return false;
        }
        match e {
            Expr::Ident { name, res: Resolution::Local(slot), .. } => {
                // ⚠ 採番のずれをデバッグビルドで捕まえる（#86）。ここは可変性を引くだけだが、
                // **ずれた slot の可変性を読む**と `mut` 引数の判定が別の変数のものになる。
                let s = self.local_slot(name, *slot);
                s.and_then(|s| self.slot_mut.get(s as usize).copied())
                    .or_else(|| self.toplevel_mut(name))
                    .unwrap_or(true)
            }
            Expr::Ident { name, res: Resolution::Unresolved, .. } => self
                .slots
                .get(name)
                .and_then(|&s| self.slot_mut.get(s as usize).copied())
                .or_else(|| self.toplevel_mut(name))
                .unwrap_or(true),
            // ⚠ **ここが無かった**（C の修正）。`Resolution::Global` は `_ => true` に落ち、
            // プログラム最上位の `let` 変数が一律「可変」と判定されていた（実測）。
            Expr::Ident { name, res: Resolution::Global(_), .. } => {
                self.toplevel_mut(name).unwrap_or(true)
            }
            _ => true,
        }
    }

    /// 最上位で宣言された名前の**可変性**。`toplevel_globals` は「名前 → 可変性」
    /// （`resolver::toplevel_declared_globals`）。判らなければ `None`。
    ///
    /// ⚠ **セル変数と `static` を先に引く**（`wb_store_target` / `store_target` と同じ順序）。
    /// セル変数は入れ子 `fn` への**可変**キャプチャ、`static` は `static mut` なので
    /// どちらも常に可変。最上位に同名の `let` があっても、覆っているのはこちら。
    fn toplevel_mut(&self, name: &str) -> Option<bool> {
        if self.cells.contains_key(name) || self.statics.contains_key(name) {
            return Some(true);
        }
        self.toplevel_globals.get(name).copied()
    }

    /// native の `mut` ポインタ引数の**書き戻し先**を 1 つ解決する（#48）。
    ///
    /// [`store_target`](Self::store_target) と**同じ順序で同じ記憶域を見る**が、
    /// 決められないときに `bail` せず `None` を返す点だけが違う。
    /// ここは「載せられるか」ではなく「書き戻し先が判るか」の判定であり、
    /// 判らない＝**書き戻さない（従来どおり）**で正しく、プログラムを拒否してはいけない。
    ///
    /// ⚠ `static mut` は対象外（`Interpreter::static_cells` を span キーで直読みする別経路。
    /// native 書き戻しの実例が無いので `None` にして黙って見送る）。
    pub(super) fn wb_store_target(&mut self, name: &str) -> Option<crate::vm::chunk::WbStore> {
        use crate::vm::chunk::WbStore;
        // セル変数は slot ではなく共有セル。**slot より先に見る**（`store_target` と同順）。
        if let Some(&i) = self.cells.get(name) {
            return Some(WbStore::Cell(i));
        }
        if self.statics.contains_key(name) {
            return None;
        }
        if let Some(&slot) = self.slots.get(name) {
            return Some(WbStore::Local(slot));
        }
        if self.mode.is_module_body() {
            let ni = self.add_name(name);
            return Some(WbStore::Name(ni));
        }
        // デバッガ REPL／定義文脈は停止フレームの生スコープを見るので `StoreGlobal` では
        // 別の変数を書く（`store_target` が bail するのと同じ理由）。書き戻しは見送る。
        if self.mode.uses_name_lookup() {
            return None;
        }
        let ni = self.add_name(name);
        // `Op::StoreGlobal` と同じく emit 1 回につきキャッシュ枠を 1 本割り当てる。
        let ci = self.chunk.global_caches.len() as u32;
        self.chunk.global_caches.push(crate::ast::SlotCache::default());
        Some(WbStore::Global(ni, ci))
    }

    /// 呼び出し 1 件ぶんの書き戻し先を採取して副表へ記録する（#48）。
    ///
    /// **呼び先が native かどうかはコンパイル時には判らない**ので、`f(mut x)` の形なら
    /// 一律に記録する。実行時に「呼び先が write-back 持ちの `NativeFunction`」だった
    /// ときだけ引かれるので、余分な記録は害にならない（表が少し太るだけ）。
    ///
    /// ⚠ 記録するのは**引数式が識別子**のものだけ。ツリーウォークの
    /// `call_native_function` が `Expr::Ident` のときだけ書き戻すのと同じ規則。
    pub(super) fn record_wb_targets(&mut self, node_id: u32, args: &[CallArg]) {
        // node_id 0 = 未採番（実行時に引けない）。合成ノードなど。
        if node_id == 0 || args.len() > 32 {
            return;
        }
        let mut mask: u32 = 0;
        let mut targets: Vec<(u8, crate::vm::chunk::WbStore)> = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            let CallArg::Positional(e) = arg else { continue };
            let Expr::Ident { name, .. } = e else { continue };
            if !self.arg_is_mutable(e) {
                continue;
            }
            let name = name.clone();
            if let Some(t) = self.wb_store_target(&name) {
                mask |= 1 << i;
                targets.push((i as u8, t));
            }
        }
        if !targets.is_empty() {
            self.chunk.wb_targets
                .insert(node_id, crate::vm::chunk::WbCall { mask, targets });
        }
    }

    /// 位置引数をスタックへ push し、各引数の is_mutable を bit にした mask を返す（フラグは引数 29 個目まで。後ろは読む側が
    /// 保守的に `mut` と読む・[`crate::vm::op::MUT_ARG_BITS`]・open_bugs.md #64）。
    /// 呼び出し引数をスタックへ積み、`(mut_mask, 引数名)` を返す（#27-c）。
    ///
    /// 引数名が全て `None`（＝純粋な位置引数）なら 2 番目は `None` を返し、呼び出し側は
    /// `Op::Call` を使う。1 つでも名前付き・可変長があれば `Some(names)` になり、
    /// **`Op::CallKw` を使える呼び出し形でだけ**受け付ける（それ以外は `no_kw` で bail）。
    ///
    /// 可変長 `f(... = A, B, C)` は要素を積んでから `BuildList` で 1 値に畳む。
    /// `eval_call_args` が作る `(Some("..."), Value::List, true)` と同じ形。
    #[allow(clippy::type_complexity)]
    pub(super) fn compile_call_args(
        &mut self,
        args: &[CallArg],
        wb_node: Option<u32>,
    ) -> Option<(u32, Option<Vec<Option<String>>>)> {
        // native の `mut` ポインタ書き戻し先を副表へ（#48）。呼び先が native か判らないので
        // 「識別子の mut 引数がある呼び出し」を一律に記録する。組み込み・テンプレートは
        // ポインタ引数を取らないので呼び出し側が `None` を渡して記録しない。
        if let Some(node_id) = wb_node {
            self.record_wb_targets(node_id, args);
        }
        let mut mask: u32 = 0;
        let mut names: Vec<Option<String>> = Vec::new();
        let mut any_named = false;
        for (i, arg) in args.iter().enumerate() {
            match arg {
                CallArg::Positional(e) => {
                    if self.arg_is_mutable(e) {
                        mask |= crate::vm::op::mut_arg_bit(i);
                    }
                    self.compile_expr(e)?;
                    names.push(None);
                }
                CallArg::Keyword { name, value } => {
                    if self.arg_is_mutable(value) {
                        mask |= crate::vm::op::mut_arg_bit(i);
                    }
                    self.compile_expr(value)?;
                    names.push(Some(name.clone()));
                    any_named = true;
                }
                // ★ `f(*xs)` / `f(**d)` — **番兵名で運ぶ**（新しい op を足さない）。
                //   展開元をそのまま 1 つの引数として push し、名前に `"*"` / `"**"` を
                //   付ける。束縛の直前に `expand_spread_args` が位置/キーワード引数列へ
                //   展開して番兵を消す（ツリーウォークと同じ `expand_spread_into` を通る）。
                //   ⚠ 既存の `CallKw` 経路にそのまま乗るので、バイトコードの形は変わらない。
                CallArg::Spread(e) => {
                    self.compile_expr(e)?;
                    mask |= crate::vm::op::mut_arg_bit(i); // 展開した要素は保守的に mutable 扱い
                    names.push(Some(crate::ast::SPREAD_ARG_KEY.to_string()));
                    any_named = true;
                }
                CallArg::KwSpread(e) => {
                    self.compile_expr(e)?;
                    mask |= crate::vm::op::mut_arg_bit(i);
                    names.push(Some(crate::ast::KW_SPREAD_ARG_KEY.to_string()));
                    any_named = true;
                }
                CallArg::Variadic(exprs) => {
                    let n = u16::try_from(exprs.len()).ok()?;
                    for e in exprs {
                        self.compile_expr(e)?;
                    }
                    self.emit(Op::BuildList(n));
                    mask |= crate::vm::op::mut_arg_bit(i); // variadic は保守的に mutable 扱い（ツリーウォークと同じ）
                    names.push(Some("...".to_string()));
                    any_named = true;
                }
            }
        }
        Some((mask, any_named.then_some(names)))
    }

    /// `Op::CallKw` を使えない呼び出し形で名前付き引数が来たら bail する（#27-c）。
    pub(super) fn no_kw(kw: Option<Vec<Option<String>>>) -> Option<()> {
        if kw.is_some() {
            bail("call-arg", None);
            return None;
        }
        Some(())
    }

    /// 型の名前の 1 引数の呼び出し（`Op::CallType`）にできる形なら、その番号（speed_plan.md 2-13）。`name` は局所に束縛の無い
    /// 自由な名前であること（大域の束縛は実行時に見る）。
    /// ⚠ デバッガの REPL は停止したスコープの名前を引くので、今までの `LoadName` ＋ `Call` のまま。
    /// VM 対応の組み込み（`is_vm_builtin`: print / range / len …）を、評価済みの引数で直接呼ぶ。
    /// 局所の枠に同じ名前が無い呼び出しと、見えていない名前（ブロックの外の組み込み・open_bugs.md の #9）の呼び出しが使う。
    pub(super) fn compile_vm_builtin_call(&mut self, name: &str, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        // 引数が局所変数かリテラル 1 つなら、積まずに借りて計算する（speed_plan.md 3-3）
        let id = FastBuiltin::from_name(name);
        if let (true, [CallArg::Positional(x)]) = (id != FastBuiltin::Other, args) {
            if let Some(at) = self.direct_operand(x) {
                let ni = self.add_name(name);
                self.emit(Op::CallBuiltin1(id, at, ni));
                return Some(());
            }
        }
        // 組み込みは mut_mask 不要。
        // 組み込みは `mut` ポインタ引数を取らないので書き戻し記録は不要（#48）。
        let (_, kw) = self.compile_call_args(args, None)?;
        let ni = self.add_name(name);
        match kw {
            None => {
                self.emit(Op::CallBuiltin(ni, args.len() as u16, id));
            }
            // 名前付き引数（#27-c）。解釈を確認済みの組み込みだけ引数名ごと運ぶ。
            // それ以外は `eval_builtin_evaled` が名前を受け取れないので bail。
            Some(arg_names) if VM_BUILTIN_KW_NAMES.contains(&name) => {
                let i = u32::try_from(self.chunk.kw_calls.len()).ok()?;
                self.chunk.kw_calls.push(crate::vm::chunk::KwCall {
                    argc: u16::try_from(args.len()).ok()?,
                    mut_mask: 0, // 組み込みは mut 引数を取らない
                    name_idx: ni,
                    span_idx: site,
                    node_id,
                    arg_names,
                    plan: Default::default(),
                });
                self.emit(Op::CallBuiltinKw(i));
            }
            Some(_) => {
                bail("call-arg", None);
                return None;
            }
        }
        Some(())
    }

    pub(super) fn type_conversion(&self, name: &str, args: &[CallArg]) -> Option<FastBuiltin> {
        let id = FastBuiltin::from_name(name);
        (id.is_type() && matches!(args, [CallArg::Positional(_)]) && !self.mode.is_debug_repl()).then_some(id)
    }

    /// 通常の呼び出しを発行する（#27-c）。名前付き引数の有無で `Call` / `CallKw` を選ぶ。
    pub(super) fn emit_call(
        &mut self,
        argc: usize,
        mask: u32,
        name_idx: u32,
        span_idx: u32,
        node_id: u32,
        kw: Option<Vec<Option<String>>>,
    ) -> Option<()> {
        match kw {
            None => {
                let mask = mask | self.disjoint_info_bit(argc, node_id);
                self.emit(Op::Call(argc as u16, mask, name_idx, span_idx, node_id))
            }
            Some(arg_names) => {
                let i = u32::try_from(self.chunk.kw_calls.len()).ok()?;
                self.chunk.kw_calls.push(crate::vm::chunk::KwCall {
                    argc: u16::try_from(argc).ok()?,
                    mut_mask: mask,
                    name_idx,
                    span_idx,
                    node_id,
                    arg_names,
                    plan: Default::default(),
                });
                self.emit(Op::CallKw(i))
            }
        };
        Some(())
    }

    /// 局所変数 `slot` の関数を呼ぶ `name(args)`（call_speed_plan.md 3-1）。位置引数だけで、引数の評価が局所変数を束縛し直せない
    /// 形（[`Self::may_rebind_locals`]）なら関数の値を積まない `CallLocal` を出し、ほかは今までどおり `LoadLocal` + `Call` / `CallKw`。
    pub(super) fn compile_local_call(&mut self, slot: u16, name: &str, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        let ni = self.add_name(name);
        let fuse = !has_named_args(args)
            && !args.iter().any(|a| match a {
                CallArg::Positional(e) => Self::may_rebind_locals(e),
                _ => true,
            });
        match u16::try_from(ni) {
            Ok(ni16) if fuse => {
                let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
                Self::no_kw(kw)?; // 位置引数だけ（`has_named_args` が確かめた）
                let mask = mask | self.disjoint_info_bit(args.len(), node_id);
                self.emit(Op::CallLocal(slot, args.len() as u16, ni16, mask, site, node_id));
            }
            _ => {
                self.emit(Op::LoadLocal(slot));
                let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
                self.emit_call(args.len(), mask, ni, site, node_id, kw)?;
            }
        }
        Some(())
    }

    /// 大域の名前 `name` の関数を呼ぶ `name(args)`（call_speed_plan.md 3-1）。名前を索引キャッシュで引く形（`emit_callee_load` が
    /// `LoadGlobal` を出す形）で、引数が定数と局所変数の読み出しだけなら関数の値を積まない `CallGlobal` を出す。ほかは今までどおり
    /// `LoadGlobal` / `LoadName` + `Call` / `CallKw`。
    /// ⚠ `CallGlobal` は関数を引数の**後に**読む。引数を定数と局所変数に限るのは、引数の評価が大域を書き換えずエラーも出さないので、
    ///   先に読む `LoadGlobal` と同じ関数を呼び、名前が無いときも同じ `NameError` だけが出るため。
    pub(super) fn compile_global_call(
        &mut self,
        name: &str,
        callee_node: u32,
        args: &[CallArg],
        site: u32,
        node_id: u32,
    ) -> Option<()> {
        // 型検査が関数と見た名前だけ（クラスの生成などは `CallGlobal` の外れの経路が `Op::Call` より遅い）。⚠ 型は命令を選ぶ
        // 手がかりにだけ使う（`CallGlobal` はどの値が来ても `LoadGlobal` + `Call` と同じ結果）
        let is_fn = matches!(
            self.annotations.resolved_type(callee_node),
            Some(crate::type_check::InferredType::Function { .. })
        );
        // 名前つき引数は、型検査が決めた仮引数の順に積んで位置引数の呼び出しにする（call_speed_plan.md 7-1）。⚠ デバッガの REPL は
        // 止まった段の局所変数を名前で引くので、型検査が見た関数と違う関数が来うる（使わない）
        if !self.mode.is_debug_repl() {
            if let Some((order, _)) = self.annotations.arg_order(node_id) {
                let order = order.to_vec();
                return self.compile_ordered_global_call(name, is_fn, args, &order, site, node_id);
            }
        }
        let pure = is_fn
            && !self.reads_by_name()
            && args.iter().all(|a| match a {
                CallArg::Positional(e) => Self::as_const_lit(e).is_some()
                    || matches!(e, Expr::Str(_) | Expr::None)
                    || self.as_local(e).is_some(),
                _ => false,
            });
        let ni = u16::try_from(self.chunk.names.len()).ok();
        let ci = u16::try_from(self.chunk.global_caches.len()).ok();
        match (pure, ni, ci) {
            (true, Some(ni16), Some(ci16)) => {
                let ni = self.add_name(name);
                debug_assert_eq!(ni, u32::from(ni16));
                self.chunk.global_caches.push(crate::ast::SlotCache::default());
                let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
                Self::no_kw(kw)?; // 位置引数だけ
                let (argc, mask) = self.push_baked_defaults(node_id, args.len(), mask);
                let mask = mask | self.disjoint_info_bit(argc, node_id) | self.trivial_bind_bit(argc, node_id);
                self.emit(Op::CallGlobal(argc as u16, ni16, ci16, mask, site, node_id));
            }
            _ => {
                self.emit_callee_load(name);
                let ni = self.add_name(name);
                let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
                let (argc, mask) = if kw.is_none() { self.push_baked_defaults(node_id, args.len(), mask) } else { (args.len(), mask) };
                let mask = if kw.is_none() { mask | self.trivial_bind_bit(argc, node_id) } else { mask };
                self.emit_call(argc, mask, ni, site, node_id, kw)?;
            }
        }
        Some(())
    }

    /// 名前つき引数の呼び出しを、型検査が決めた仮引数の順の配列 `order`（`AstAnnotations::arg_order`・call_speed_plan.md 7-1）で
    /// 位置引数の呼び出しとして出す（[`Self::compile_global_call`] の位置引数の形と同じ命令: `CallGlobal` か `LoadGlobal` + `Call`）。
    /// 引数の式は `order` の順に評価する（型検査が、書いた順と変わらない並びのときだけ載せる）。
    /// ⚠ 重ならない引数のフラグ（4-6）は位置引数だけの呼び出しにしか付かないので、ここでは使わない。
    fn compile_ordered_global_call(
        &mut self,
        name: &str,
        is_fn: bool,
        args: &[CallArg],
        order: &[crate::ast::ArgSource],
        site: u32,
        node_id: u32,
    ) -> Option<()> {
        let pure = is_fn
            && !self.reads_by_name()
            && args.iter().all(|a| {
                let e = a.expr();
                Self::as_const_lit(e).is_some() || matches!(e, Expr::Str(_) | Expr::None) || self.as_local(e).is_some()
            });
        let argc = order.len();
        let ni = u16::try_from(self.chunk.names.len()).ok();
        let ci = u16::try_from(self.chunk.global_caches.len()).ok();
        match (pure, ni, ci) {
            (true, Some(ni16), Some(ci16)) => {
                let ni = self.add_name(name);
                debug_assert_eq!(ni, u32::from(ni16));
                self.chunk.global_caches.push(crate::ast::SlotCache::default());
                let mask = self.compile_ordered_args(args, order, node_id)? | self.trivial_bind_bit(argc, node_id);
                self.emit(Op::CallGlobal(argc as u16, ni16, ci16, mask, site, node_id));
            }
            _ => {
                self.emit_callee_load(name);
                let ni = self.add_name(name);
                let mask = self.compile_ordered_args(args, order, node_id)? | self.trivial_bind_bit(argc, node_id);
                self.emit_call(argc, mask, ni, site, node_id, None)?;
            }
        }
        Some(())
    }

    /// [`Self::compile_ordered_global_call`] の引数を仮引数の順に積み、`mut` の値かのフラグを返す（焼き入れた既定値は
    /// [`Self::push_baked_defaults`] と同じく `mut` の値の扱い）。書き戻し先（#48）は位置引数だけを書いた順の番号で記録する
    /// （位置引数は名前つき引数より前に書くので、仮引数の順に並べても番号は変わらない）。
    fn compile_ordered_args(&mut self, args: &[CallArg], order: &[crate::ast::ArgSource], node_id: u32) -> Option<u32> {
        self.record_wb_targets(node_id, args);
        let mut mask = 0u32;
        for (i, src) in order.iter().enumerate() {
            match *src {
                crate::ast::ArgSource::Written(j) => {
                    let Some(e) = args.get(j as usize).map(|a| a.expr()) else {
                        bail("ordered-args", None);
                        return None;
                    };
                    if self.arg_is_mutable(e) {
                        mask |= crate::vm::op::mut_arg_bit(i);
                    }
                    self.compile_expr(e)?;
                }
                crate::ast::ArgSource::Baked(lit) => {
                    let ci = self.add_const(const_lit_value(lit));
                    self.emit(Op::Const(ci));
                    mask |= crate::vm::op::mut_arg_bit(i);
                }
            }
        }
        Some(mask)
    }

    /// 型検査が焼き入れた既定値（`AstAnnotations::baked_defaults`・call_speed_plan.md 5-1）を、書いた引数の後ろに定数として積む。
    /// 返すのは（積んだ後の引数の数, `mut` の値かのフラグ）。焼き入れた引数は `mut` の値と同じ扱い（汎用の経路で省いた既定値と同じ・
    /// `apply_shape`）。⚠ フラグが `MASK_DISJOINT_INFO` などの上のビットに届く呼び出し（引数 30 個以上）には積まない。
    fn push_baked_defaults(&mut self, node_id: u32, argc: usize, mask: u32) -> (usize, u32) {
        let Some(baked) = self.annotations.baked_defaults(node_id).map(|b| b.to_vec()) else { return (argc, mask) };
        if argc + baked.len() >= 30 {
            return (argc, mask);
        }
        let mut mask = mask;
        for (j, lit) in baked.iter().enumerate() {
            let ci = self.add_const(const_lit_value(*lit));
            self.emit(Op::Const(ci));
            mask |= 1 << (argc + j);
        }
        (argc + baked.len(), mask)
    }

    /// `target <- async->T: body` をコンパイルする（タスク #9）。
    /// 本体が参照する enclosing フレームの slot（`collect_referenced_names ∩ slots`）を捕捉対象に記録し、
    /// マネージャをスタックへロードして `AsyncSubmit(idx)` を発行する。実行時は frame から捕捉値を読み、
    /// グローバルと合わせて `capture_env` で env を組む（ツリーウォークの `exec_async_assign` と同一）。
    /// 捕捉は「本体が参照する slot」に限定（未参照ローカルは env に載せない）＝task 挙動は byte-identical。
    pub(super) fn compile_async_assign(&mut self, target: &str, stmts: &[Stmt]) -> Option<()> {
        // 本体の参照名を収集し、enclosing frame の slot と交差したものを捕捉する。
        let mut refs: HashSet<String> = HashSet::new();
        crate::interpreter::collect_referenced_names(stmts, &mut refs);
        let mut captures: Vec<(String, u16, bool)> = refs
            .iter()
            .filter_map(|name| {
                // ⚠ ここは `slot_of` を使わない。**当たらないのが正常**（グローバル参照は
                // 捕捉対象外）で、`slot_of` を通すと計測に幻の bail が 35 件載る。
                // 「対象外」と「失敗」を同じ `None` で表さないこと（#27-c で再発）。
                let &slot = self.slots.get(name)?;
                let is_mut = self.slot_mut.get(slot as usize).copied().unwrap_or(false);
                Some((name.clone(), slot, is_mut))
            })
            .collect();
        // 決定的順序（HashSet は非決定）: slot 昇順。env の順序は task 挙動に影響しないが再現性のため固定。
        captures.sort_by_key(|(_, slot, _)| *slot);

        let idx = u32::try_from(self.chunk.async_blocks.len()).ok()?;
        self.chunk.async_blocks.push(crate::vm::chunk::AsyncBlock {
            body: stmts.to_vec(),
            captures,
        });
        // マネージャ値をスタックへ（ローカル slot 優先、なければ自由な名前として読む）。
        // ⚠ `emit_callee_load` 経由（B6）。ここも `emit_load_global` 直呼びで、
        //    **モジュール本体の `mng <- async` が `NameError` になっていた**（実測）。
        if let Some(&slot) = self.slots.get(target) {
            self.emit(Op::LoadLocal(slot));
        } else {
            self.emit_callee_load(target);
        }
        self.emit(Op::AsyncSubmit(idx));
        Some(())
    }
}

/// 文字どおりの既定値（`ConstLit`）の値（焼き入れた既定値を定数として積む・call_speed_plan.md 5-1 / 7-1）。
fn const_lit_value(lit: crate::ast::ConstLit) -> crate::interpreter::Value {
    match lit {
        crate::ast::ConstLit::Int(n) => crate::interpreter::Value::Int(n),
        crate::ast::ConstLit::Float(f) => crate::interpreter::Value::Float(f),
        crate::ast::ConstLit::Bool(b) => crate::interpreter::Value::Bool(b),
    }
}
