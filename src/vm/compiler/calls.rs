// vm/compiler/calls.rs — 呼び出しのコンパイル（引数・キーワード・FFI 情報・書き戻し先・async 投入）。
//
// ⚠ **FFI 境界検査の表示情報（`ffi_call_info`）を落とすと VM 経路だけ素通りする**（#22-a と同型）。
// ⚠ native の `mut` ポインタ書き戻しは**引数式が有るコンパイル時に**先を決めて副表へ置く（#48）。

use crate::ast::{ArgSource, CallArg, Expr, Resolution, Stmt, KW_SPREAD_ARG_KEY, SPREAD_ARG_KEY};
use crate::interpreter::{FastBuiltin, FastMethod};
use crate::token::Span;
use crate::type_check::InferredType;
use crate::vm::chunk::{AsyncBlock, WbCall, WbStore};
use crate::vm::op::{self, mut_arg_bit, Op};

use super::diag::{bail, has_named_args, has_spread, is_vm_builtin, VM_BUILTIN_KW_NAMES};
use super::kinds::{const_lit_value, may_rebind_locals};
use super::Compiler;

/// 引数の名前（位置引数だけなら `None`）。
type ArgNames = Option<Vec<Option<String>>>;

/// `Op::CallKw` を使えない呼び出し形で名前付き引数が来たら bail する（#27-c）。
fn no_kw(kw: ArgNames) -> Option<()> {
    if kw.is_some() {
        bail("call-arg", None);
        return None;
    }
    Some(())
}

impl Compiler {
    /// `func(args)`。
    pub(super) fn compile_call(&mut self, func: &Expr, args: &[CallArg], span: &Span, node_id: u32) -> Option<()> {
        if let Expr::Attr { object, attr, .. } = func {
            return self.compile_method_call(object, attr, args, span, node_id); // メソッド呼び出しは span 不要
        }
        let site = self.out.add_span(span); // 関数呼び出しはトレースバック用の呼び出し位置を記録
        match func {
            Expr::Ident { name, res, .. } => self.compile_named_call(func, name, res, args, site, node_id),
            // テンプレート呼び出し `Tmpl[T](args)`（#27-c）。ツリーウォークの
            // `eval_call` と同じく「base を評価 → `instantiate_template` 本体」。
            Expr::TemplateInstantiate { base, type_args } => {
                self.compile_expr(base)?;
                // テンプレート実体化は Arrow 関数なので native 書き戻しは無い（#48）。
                let (mask, kw) = self.compile_call_args(args, None)?;
                // 名前付き引数の名前は型引数と同じ番号の副表へ（open_bugs.md #58）
                let ti = u32::try_from(self.out.chunk.type_arg_lists.len()).ok()?;
                self.out.chunk.type_arg_lists.push(type_args.clone());
                self.out.chunk.type_arg_kw_names.push(kw);
                self.out.emit(Op::CallTemplate(ti, args.len() as u16, mask));
                Some(())
            }
            // その他の呼び先式（`block:` 式・添字結果・属性以外の任意式）。
            //
            // ツリーウォークの `eval_call` も「呼び先式を評価 → `call_value_evaled`」なので、
            // 素直に **[callee, args...] を積んで `Call`** すればよい（#27-c）。
            // ⚠ トレースバック表示名は **`<anonymous>`**（`eval_call` の `call_name` が
            // 識別子以外に付ける名前と揃える。ここを関数名にすると off/auto で出力が食い違う）。
            _ => {
                self.compile_expr(func)?;
                self.compile_loaded_call("<anonymous>", args, site, node_id)
            }
        }
    }

    /// `object.attr(args)`（#27-b）。**レシーバの型を問わない**: 実行時の `vm_method_call_other` が
    /// ツリーウォークと同じ統一実装（`eval_method_call_full`）へ委ねるので、
    /// list/str/dict/CsObject/Signal… どれでも同じ結果になる。
    /// 以前は `Value::Instance` 専用経路しか無く `object_is_instance` で
    /// 弾いていた（最上位・関数あわせて 110 件が bail していた）。
    ///
    /// ⚠ `node_id` を必ず渡すこと。FFI 戻り値検査のキーで、落とすと
    /// 外部言語メソッドの検査が VM 経路だけ素通りする。
    fn compile_method_call(&mut self, object: &Expr, attr: &str, args: &[CallArg], span: &Span, node_id: u32) -> Option<()> {
        // FFI 境界検査のエラーメッセージ用（#27-b）。ツリーウォークは
        // `callee_display_name(func)`（= `L.get_int`）と呼び出し位置を渡すので、
        // 同じものをコンパイル時に作って副表へ置く（op は太らせない）。
        self.record_ffi_call_info(node_id, object, attr, span);
        // ⚠ **レシーバを push するかは引数をコンパイルする前に決める**（#27-c）。
        // 名前付き引数があると `CallMethodLocal`（frame 直読み融合）は使えないので、
        // 引数の形を先に見て融合の可否を確定させる。
        // 引数を照らす命令は、レシーバを引数の下に見る（`CheckArgTypes`）
        let untyped = self.annotations.is_untyped_call(node_id);
        let fuse_slot = if has_named_args(args) || untyped { None } else { self.as_local(object) };
        // レシーバが `let` の名前なら `let self` は共有する（6-1・D-8）。規則は引数と同じ
        // `arg_is_mutable`（名前でない式は保守的に `mut`）。引数が 32 個なら bit 31 は引数のもの。
        let recv_bit = if args.len() < 32 && !self.arg_is_mutable(object) { op::MASK_RECV_LET } else { 0 };
        if fuse_slot.is_none() {
            self.compile_expr(object)?; // receiver を push
        }
        let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
        let mask = mask | recv_bit;
        let ni = self.out.add_name(attr);
        // 名前付き／可変長引数（#27-c）。dispatcher は同じで、引数名を `kw_calls` 経由で運ぶだけ。
        // メソッドは call_span=None で呼ぶので span は使わない（0）。
        if let Some(arg_names) = kw {
            let i = self.out.add_kw_call(args.len(), mask, ni, 0, node_id, arg_names, untyped)?;
            self.out.emit(Op::CallMethodKw(i));
            return Some(());
        }
        if untyped && !args.is_empty() {
            self.out.emit(Op::CheckArgTypes(u16::try_from(args.len()).ok()?, ni + 1));
        }
        let mask = mask | self.disjoint_info_bit(args.len(), node_id) | self.trivial_bind_bit(args.len(), node_id);
        let id = FastMethod::from_name(attr);
        self.out.emit(match fuse_slot {
            // 超命令融合（#16 段階(b)(i)）: レシーバが局所変数なら push せず frame 直読み。
            Some(slot) => Op::CallMethodLocal(slot, ni, args.len() as u16, mask, node_id, id),
            None => Op::CallMethod(ni, args.len() as u16, mask, node_id, id),
        });
        Some(())
    }

    /// `name(args)`（`func` は `name` の読みの式）。
    ///
    /// ⚠ **見る順は値の読み（`compile_ident`）と同じ**にすること。割れると、`g = f` と一旦別名に入れれば動くのに
    ///   `f(x)` だけ落ちる、のような非対称が出る（A7-b・B6）。
    fn compile_named_call(&mut self, func: &Expr, name: &str, res: &Resolution, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        // 絞り込んだ `Result` の中の関数を呼ぶ（`if f.is_OK(): f(1)`・open_bugs.md #31）: 名前のスロットを直接読む呼び出しにせず、
        // 呼び先の式として読んで（`ResultInner` を通して）呼ぶ
        if func.result_inner().is_some() {
            self.compile_expr(func)?;
            return self.compile_loaded_call(name, args, site, node_id);
        }
        let callee_node = func.node_id().unwrap_or(0);
        // 見えていない名前を呼ぶ（R-1）: ブロックの外の束縛（組み込み・大域）を呼ぶ（open_bugs.md の #9）。
        // `fn f():` の中の `if True: fn float(..)` の後の `float(1)` は組み込みの `float`（型検査も組み込みと見る）。
        // ⚠ 枠（`slots` / `cells`）は見ない。枠にはブロックの中の値が残っている（`Resolution` も見ない: 本体の直下の
        //   宣言より前の読みは、リゾルバが `Local` を付ける）。
        // ⚠ 以前はここで `NameError` にしていた（関数の中だけ。最上位はスコープを積むので組み込みに落ちた）。
        //   外側にも束縛が無ければ、`LoadGlobal` が実行時に `NameError` にする（型検査が先に静的なエラーにする）。
        if self.names.is_unbound_local(name) {
            return self.compile_outer_name_call(name, callee_node, args, site, node_id);
        }
        match res {
            // 解決済みグローバル関数呼び出し（R2-b）。
            // 分類はリゾルバ済みなので builtin/slots の判定は不要。
            // ただしデバッグモードは停止スコープの名前引きに合わせる。
            // ⚠ ここもヘルパ経由（B6）。リゾルバが最上位グローバルと確定した名前なので
            //    本来 `LoadGlobal` で足りるが、判定を 2 種類持つと再び割れる。
            Resolution::Global(_) => return self.compile_global_call(name, callee_node, args, site, node_id),
            // 解決済みローカル関数値の呼び出し。
            // ⚠ 採番のずれをデバッグビルドで捕まえる（#86）。
            Resolution::Local(slot) => {
                let s = self.names.local_slot(name, *slot)?;
                return self.compile_local_call(s, name, args, site, node_id);
            }
            Resolution::Unresolved => {}
        }
        let slot = self.names.slots.get(name);
        // ── VM 対応組み込み（print/range/len）── 評価済み引数で直接呼ぶ。
        // ローカル slot に同名（シャドウ）がなければ組み込みとして扱う。
        if slot.is_none() && is_vm_builtin(name) {
            return self.compile_vm_builtin_call(name, args, site, node_id);
        }
        // ⚠⚠ **捕捉変数（セル）が関数値を保持している場合**（A7-b）。
        //    ここが無かったため `f(x)` が下の `emit_callee_load` へ落ち、
        //    グローバル名として引かれて `NameError: 'f' is not defined` に
        //    なっていた。**値として読む経路（`compile_ident`）は `cells` を
        //    先に見ている**のに、呼び出し先の解決だけが見ていなかった。
        //    ⚠ **`slots` より先に引く**（セルは slot を持たない）。
        if let Some(&ci) = self.names.cells.get(name) {
            self.out.emit(Op::LoadCell(ci));
            return self.compile_loaded_call(name, args, site, node_id);
        }
        // ローカル/パラメータが関数値を保持している場合は slot 読み。
        if let Some(slot) = slot {
            return self.compile_local_call(slot, name, args, site, node_id);
        }
        if name != "Self" {
            return self.compile_outer_name_call(name, callee_node, args, site, node_id);
        }
        // メソッド本体の `Self(...)`（#27）: 今のクラスを積んで通常の `Call` へ流す（`call_value_evaled` の `Value::Class` アーム）。
        // 本体の外の `Self` はパーサのエラー
        self.out.emit(Op::LoadSelfClass);
        self.compile_loaded_call(name, args, site, node_id)
    }

    /// この関数の中に束縛の無い `name` の呼び出し: VM 対応の組み込み・型の変換・大域。
    fn compile_outer_name_call(&mut self, name: &str, callee_node: u32, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        if is_vm_builtin(name) {
            return self.compile_vm_builtin_call(name, args, site, node_id);
        }
        // `int(x)` / `float(x)` / `str(x)` / `bool(x)`（speed_plan.md 2-13）
        if let Some(id) = self.type_conversion(name, args) {
            let ni = self.out.add_name(name);
            let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
            no_kw(kw)?; // 位置引数 1 つだけ（`type_conversion` が確かめた）
            let mask = mask | self.disjoint_info_bit(args.len(), node_id);
            self.out.emit(Op::CallType(id, ni, mask, site, node_id));
            return Some(());
        }
        // 自由な名前の呼び出し。⚠ **読み側と同じ判定**（`emit_callee_load`）。
        // デバッガ REPL とモジュール本体・最上位は名前引き、関数本体は
        // 索引キャッシュ付き `LoadGlobal`。B6 はここが割れていたのが原因。
        self.compile_global_call(name, callee_node, args, site, node_id)
    }

    /// 呼び先の値を積んだ後の `(args)`。`name` はトレースバックの表示名。
    fn compile_loaded_call(&mut self, name: &str, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
        let ni = self.out.add_name(name);
        self.emit_call(args.len(), mask, ni, site, node_id, kw)
    }

    /// メソッド呼び出しの表示名と位置を副表へ記録する（#27-b・FFI 境界検査のメッセージ用）。
    ///
    /// ツリーウォークの `callee_display_name` と**同じ規則**で作ること
    /// （`obj.attr` 形は `base.attr`、それ以外は `attr`）。ずれると off/auto で
    /// エラーメッセージが食い違う（`ffi_boundary_check_error.ar` が検出した）。
    pub(super) fn record_ffi_call_info(&mut self, node_id: u32, object: &Expr, attr: &str, span: &Span) {
        if node_id == 0 {
            return; // 未採番（合成 AST 等）は検査キーが引けない
        }
        let display = match object {
            Expr::Ident { name, .. } => format!("{name}.{attr}"),
            _ => attr.to_string(),
        };
        let ni = self.out.add_name(&display);
        let si = self.out.add_span(span);
        self.out.chunk.ffi_call_info.insert(node_id, (ni, si));
    }

    /// 束縛で何もしない呼び出し（型検査の `trivial_binds`）のフラグ [`op::MASK_TRIVIAL_BIND`]（call_speed_plan.md 5-4）。
    /// 引数が 29 個以上なら立てない（bit 29 が引数のフラグと重なる）。
    pub(super) fn trivial_bind_bit(&self, argc: usize, node_id: u32) -> u32 {
        if argc < 29 && self.annotations.is_trivial_bind(node_id) {
            op::MASK_TRIVIAL_BIND
        } else {
            0
        }
    }

    /// 呼び出しに「重ならない引数」のフラグ（型検査の注釈）があれば [`op::MASK_DISJOINT_INFO`]（4-6）。
    /// 引数が [`op::DISJOINT_PACK_MAX`] 個以下なら、フラグそのものも `mut_mask` に詰める（実行時に表を引かない・
    /// call_speed_plan.md 7-2）。⚠ `argc` は命令の引数の数（焼き入れた既定値を含む）。詰めたフラグが `mut` の値かのフラグ（ビット 0〜argc-1）と
    /// 重ならないように、命令の数で決める。
    pub(super) fn disjoint_info_bit(&self, argc: usize, node_id: u32) -> u32 {
        use op::{DISJOINT_PACK_MAX, DISJOINT_SHIFT, MASK_DISJOINT_INFO};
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

    /// 呼び出し引数の `is_mutable`（`eval_call_args` と同じ判定: 変数 ident は変数の可変性、
    /// それ以外の式は保守的に true）。
    pub(super) fn arg_is_mutable(&self, e: &Expr) -> bool {
        // 型検査が不変と証明した経路（`let` が根の属性・添字・`let` のコンテナのループ変数）は複製しない
        // （copy_alloc_speed_plan.md 3-2）。載っていない式は下の今までの規則（迷ったら「可変」＝複製する）。
        if e.node_id().is_some_and(|id| self.annotations.is_immutable_path(id)) {
            return false;
        }
        match e {
            Expr::Ident { name, res, .. } => self.names.ident_is_mutable(name, res),
            _ => true,
        }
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
        let mut targets: Vec<(u8, WbStore)> = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            let CallArg::Positional(e) = arg else { continue };
            let Expr::Ident { name, .. } = e else { continue };
            if !self.arg_is_mutable(e) {
                continue;
            }
            if let Some(t) = self.wb_store_target(name) {
                mask |= 1 << i;
                targets.push((i as u8, t));
            }
        }
        if !targets.is_empty() {
            self.out.chunk.wb_targets.insert(node_id, WbCall { mask, targets });
        }
    }

    /// 呼び出し引数をスタックへ積み、`(mut_mask, 引数名)` を返す（#27-c）。mask は各引数の is_mutable を bit にしたもの（フラグは引数 29 個目まで。後ろは読む側が
    /// 保守的に `mut` と読む・[`op::MUT_ARG_BITS`]・open_bugs.md #64）。
    ///
    /// 引数名が全て `None`（＝純粋な位置引数）なら 2 番目は `None` を返し、呼び出し側は
    /// `Op::Call` を使う。1 つでも名前付き・可変長があれば `Some(names)` になり、
    /// **`Op::CallKw` を使える呼び出し形でだけ**受け付ける（それ以外は `no_kw` で bail）。
    ///
    /// 可変長 `f(... = A, B, C)` は要素を積んでから `BuildList` で 1 値に畳む。
    /// `eval_call_args` が作る `(Some("..."), Value::List, true)` と同じ形。
    pub(super) fn compile_call_args(&mut self, args: &[CallArg], wb_node: Option<u32>) -> Option<(u32, ArgNames)> {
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
                        mask |= mut_arg_bit(i);
                    }
                    self.compile_expr(e)?;
                    names.push(None);
                }
                CallArg::Keyword { name, value } => {
                    if self.arg_is_mutable(value) {
                        mask |= mut_arg_bit(i);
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
                    // 展開した要素が `mut` の値かは、展開元と同じ（`expand_spread_into`）
                    if self.arg_is_mutable(e) {
                        mask |= mut_arg_bit(i);
                    }
                    self.compile_expr(e)?;
                    names.push(Some(SPREAD_ARG_KEY.to_string()));
                    any_named = true;
                }
                CallArg::KwSpread(e) => {
                    if self.arg_is_mutable(e) {
                        mask |= mut_arg_bit(i);
                    }
                    self.compile_expr(e)?;
                    names.push(Some(KW_SPREAD_ARG_KEY.to_string()));
                    any_named = true;
                }
                CallArg::Variadic(exprs) => {
                    let n = u16::try_from(exprs.len()).ok()?;
                    for e in exprs {
                        self.compile_expr(e)?;
                    }
                    self.out.emit(Op::BuildList(n));
                    mask |= mut_arg_bit(i); // variadic は保守的に mutable 扱い（ツリーウォークと同じ）
                    names.push(Some("...".to_string()));
                    any_named = true;
                }
            }
        }
        Some((mask, any_named.then_some(names)))
    }

    /// 組み込み `name` が、`let` の値（の要素）を引数の関数へ渡しうる呼び出しか（`map(f, xs)`・`sorted(xs, key=f)`）。
    fn passes_let_elements(&self, name: &str, args: &[CallArg]) -> bool {
        let items = match name {
            // 展開なら、関数も要素も中に入りうる
            "map" | "filter" if has_spread(args) => args,
            "map" | "filter" => args.get(1..).unwrap_or_default(),
            "sorted" | "min" | "max" if args.iter().any(|a| matches!(a, CallArg::Keyword { name, .. } if name == "key")) => args,
            _ => return false,
        };
        items.iter().any(|a| matches!(a, CallArg::Positional(e) | CallArg::Spread(e) if !self.arg_is_mutable(e)))
    }

    /// VM 対応の組み込み（`is_vm_builtin`: print / range / len …）を、評価済みの引数で直接呼ぶ。
    /// 局所の枠に同じ名前が無い呼び出しと、見えていない名前（ブロックの外の組み込み・open_bugs.md の #9）の呼び出しが使う。
    pub(super) fn compile_vm_builtin_call(&mut self, name: &str, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        // 引数が局所変数かリテラル 1 つなら、積まずに借りて計算する（speed_plan.md 3-3）
        let id = FastBuiltin::from_name(name);
        if let (true, [CallArg::Positional(x)]) = (id != FastBuiltin::Other, args) {
            if let Some(at) = self.direct_operand(x) {
                let ni = self.out.add_name(name);
                self.out.emit(Op::CallBuiltin1(id, at, ni));
                return Some(());
            }
        }
        // 組み込みは `mut` ポインタ引数を取らないので書き戻し記録は不要（#48）。
        let (mask, kw) = self.compile_call_args(args, None)?;
        let ni = self.out.add_name(name);
        // `mut_mask` が要るのは、`let` の容器の要素を関数へ渡す形だけ（open_bugs.md の #102）。名前なしの引数もこの命令で運ぶ
        let mask = if self.passes_let_elements(name, args) { mask } else { op::MUT_ARG_MASK };
        if mask != op::MUT_ARG_MASK && kw.is_none() {
            let i = self.out.add_kw_call(args.len(), mask, ni, site, node_id, vec![None; args.len()], false)?;
            self.out.emit(Op::CallBuiltinKw(i));
            return Some(());
        }
        match kw {
            None => {
                self.out.emit(Op::CallBuiltin(ni, args.len() as u16, id));
            }
            // 名前付き引数（#27-c）。解釈を確認済みの組み込みだけ引数名ごと運ぶ。
            // それ以外は `eval_builtin_evaled` が名前を受け取れないので bail。展開の中の名前は実行時に見る。
            Some(arg_names) if VM_BUILTIN_KW_NAMES.contains(&name) || has_spread(args) => {
                let i = self.out.add_kw_call(args.len(), mask, ni, site, node_id, arg_names, false)?;
                self.out.emit(Op::CallBuiltinKw(i));
            }
            Some(_) => {
                bail("call-arg", None);
                return None;
            }
        }
        Some(())
    }

    /// 型の名前の 1 引数の呼び出し（`Op::CallType`）にできる形なら、その番号（speed_plan.md 2-13）。`name` は局所に束縛の無い
    /// 自由な名前であること（大域の束縛は実行時に見る）。
    /// ⚠ デバッガの REPL は停止したスコープの名前を引くので、今までの `LoadName` ＋ `Call` のまま。
    pub(super) fn type_conversion(&self, name: &str, args: &[CallArg]) -> Option<FastBuiltin> {
        let id = FastBuiltin::from_name(name);
        (id.is_type() && matches!(args, [CallArg::Positional(_)]) && !self.mode.is_debug_repl()).then_some(id)
    }

    /// 通常の呼び出しを発行する（#27-c）。名前付き引数の有無で `Call` / `CallKw` を選ぶ。
    fn emit_call(&mut self, argc: usize, mask: u32, name_idx: u32, span_idx: u32, node_id: u32, kw: ArgNames) -> Option<()> {
        let untyped = self.annotations.is_untyped_call(node_id);
        match kw {
            None => {
                if untyped && argc != 0 {
                    self.out.emit(Op::CheckArgTypes(u16::try_from(argc).ok()?, 0));
                }
                let mask = mask | self.disjoint_info_bit(argc, node_id);
                self.out.emit(Op::Call(argc as u16, mask, name_idx, span_idx, node_id))
            }
            Some(arg_names) => {
                let i = self.out.add_kw_call(argc, mask, name_idx, span_idx, node_id, arg_names, untyped)?;
                self.out.emit(Op::CallKw(i))
            }
        };
        Some(())
    }

    /// 局所変数 `slot` の関数を呼ぶ `name(args)`（call_speed_plan.md 3-1）。位置引数だけで、引数の評価が局所変数を束縛し直せない
    /// 形（[`may_rebind_locals`]）なら関数の値を積まない `CallLocal` を出し、ほかは今までどおり `LoadLocal` + `Call` / `CallKw`。
    pub(super) fn compile_local_call(&mut self, slot: u16, name: &str, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        let ni = self.out.add_name(name);
        // 引数を照らす命令は、関数の値を引数の下に見る（`CheckArgTypes`）
        let fuse = !has_named_args(args)
            && !self.annotations.is_untyped_call(node_id)
            && !args.iter().any(|a| match a {
                CallArg::Positional(e) => may_rebind_locals(e),
                _ => true,
            });
        match u16::try_from(ni) {
            Ok(ni16) if fuse => {
                let (mask, kw) = self.compile_call_args(args, Some(node_id))?;
                no_kw(kw)?; // 位置引数だけ（`has_named_args` が確かめた）
                let mask = mask | self.disjoint_info_bit(args.len(), node_id);
                self.out.emit(Op::CallLocal(slot, args.len() as u16, ni16, mask, site, node_id));
            }
            _ => {
                self.out.emit(Op::LoadLocal(slot));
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
    ///
    /// 名前つき引数は、型検査が決めた仮引数の順（`AstAnnotations::arg_order`・call_speed_plan.md 7-1）に積んで位置引数の
    /// 呼び出しにする。引数の式はその順に評価する（型検査が、書いた順と変わらない並びのときだけ載せる）。
    fn compile_global_call(&mut self, name: &str, callee_node: u32, args: &[CallArg], site: u32, node_id: u32) -> Option<()> {
        // 型検査が関数と見た名前だけ（クラスの生成などは `CallGlobal` の外れの経路が `Op::Call` より遅い）。⚠ 型は命令を選ぶ
        // 手がかりにだけ使う（`CallGlobal` はどの値が来ても `LoadGlobal` + `Call` と同じ結果）
        let is_fn = matches!(self.annotations.resolved_type(callee_node), Some(InferredType::Function { .. }));
        // ⚠ デバッガの REPL は止まった段の局所変数を名前で引くので、型検査が見た関数と違う関数が来うる（使わない）
        let order = match self.annotations.arg_order(node_id) {
            Some((order, _)) if !self.mode.is_debug_repl() => Some(order.to_vec()),
            _ => None,
        };
        let direct = is_fn
            && !self.annotations.is_untyped_call(node_id)
            && !self.reads_by_name()
            && args.iter().all(|a| (order.is_some() || matches!(a, CallArg::Positional(_))) && self.is_direct_read(a.expr()));
        let fits = u16::try_from(self.out.chunk.names.len()).ok().zip(u16::try_from(self.out.chunk.global_caches.len()).ok());
        let fused = fits.filter(|_| direct);
        let ni = if fused.is_some() {
            let ni = self.out.add_name(name);
            self.out.add_global_cache();
            ni
        } else {
            self.emit_callee_load(name);
            self.out.add_name(name)
        };
        let (argc, mask, kw) = match &order {
            Some(order) => (order.len(), self.compile_ordered_args(args, order, node_id)?, None),
            None => match self.compile_call_args(args, Some(node_id))? {
                (mask, None) => {
                    let (argc, mask) = self.push_baked_defaults(node_id, args.len(), mask);
                    (argc, mask, None)
                }
                (mask, kw) => (args.len(), mask, kw),
            },
        };
        let mask = if kw.is_none() { mask | self.trivial_bind_bit(argc, node_id) } else { mask };
        match fused {
            Some((ni16, ci16)) => {
                no_kw(kw)?; // 位置引数だけ
                let mask = mask | self.disjoint_info_bit(argc, node_id);
                self.out.emit(Op::CallGlobal(argc as u16, ni16, ci16, mask, site, node_id));
                Some(())
            }
            None => self.emit_call(argc, mask, ni, site, node_id, kw),
        }
    }

    /// [`Self::compile_global_call`] の名前つき引数を仮引数の順に積み、`mut` の値かのフラグを返す（焼き入れた既定値は
    /// [`Self::push_baked_defaults`] と同じく `mut` の値の扱い）。書き戻し先（#48）は位置引数だけを書いた順の番号で記録する
    /// （位置引数は名前つき引数より前に書くので、仮引数の順に並べても番号は変わらない）。
    fn compile_ordered_args(&mut self, args: &[CallArg], order: &[ArgSource], node_id: u32) -> Option<u32> {
        self.record_wb_targets(node_id, args);
        let mut mask = 0u32;
        for (i, src) in order.iter().enumerate() {
            match *src {
                ArgSource::Written(j) => {
                    let Some(e) = args.get(j as usize).map(|a| a.expr()) else {
                        bail("ordered-args", None);
                        return None;
                    };
                    if self.arg_is_mutable(e) {
                        mask |= mut_arg_bit(i);
                    }
                    self.compile_expr(e)?;
                }
                ArgSource::Baked(lit) => {
                    let ci = self.out.add_const(const_lit_value(lit));
                    self.out.emit(Op::Const(ci));
                    mask |= mut_arg_bit(i);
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
            let ci = self.out.add_const(const_lit_value(*lit));
            self.out.emit(Op::Const(ci));
            mask |= 1 << (argc + j);
        }
        (argc + baked.len(), mask)
    }

    /// `target <- async->T: body` をコンパイルする（タスク #9）。
    /// 本体の自由変数のうち enclosing フレームの slot にあるもの（`fn_free_names ∩ slots`）を捕捉対象に記録し、
    /// マネージャをスタックへロードして `AsyncSubmit(idx)` を発行する。実行時は frame から捕捉値を読み、
    /// グローバルと合わせて `capture_env` で env を組む（ツリーウォークの `exec_async_assign` と同一）。
    /// 捕捉は「本体が参照する slot」に限定（未参照ローカルは env に載せない）＝task 挙動は byte-identical。
    pub(super) fn compile_async_assign(&mut self, target: &str, stmts: &[Stmt]) -> Option<()> {
        // 本体の自由変数を収集し、enclosing frame の slot と交差したものを捕捉する。
        // ⚠ 本体が自分で宣言する名前（ループ変数など）は外す: 送り出した関数が後ろで同じ名前を宣言していると、その slot を捕捉して本体の slot と
        //   ぶつかり、タスクが VmForceError になっていた（open_bugs.md の #54・2026-12-23。見えている外側の名前を宣言し直すのは静的なエラー）。
        let refs = crate::interpreter::fn_free_names(&[], stmts);
        let mut captures: Vec<(String, u16, bool)> = refs
            .iter()
            .filter_map(|name| {
                // ⚠ ここは `slot_of` を使わない。**当たらないのが正常**（グローバル参照は
                // 捕捉対象外）で、`slot_of` を通すと計測に幻の bail が 35 件載る。
                // 「対象外」と「失敗」を同じ `None` で表さないこと（#27-c で再発）。
                let slot = self.names.slots.get(name)?;
                let is_mut = self.names.slots.is_mutable(slot).unwrap_or(false);
                Some((name.clone(), slot, is_mut))
            })
            .collect();
        // 決定的順序（HashSet は非決定）: slot 昇順。env の順序は task 挙動に影響しないが再現性のため固定。
        captures.sort_by_key(|(_, slot, _)| *slot);
        // 入れ子の関数も捕まえる `mut` の変数は、slot でなくセルにある。⚠ 以前は渡さず、タスクが `NameError` で失敗していた
        let mut cell_captures: Vec<(String, u16)> = refs.iter().filter_map(|n| Some((n.clone(), *self.names.cells.get(n)?))).collect();
        cell_captures.sort_by_key(|(_, i)| *i);

        let idx = u32::try_from(self.out.chunk.async_blocks.len()).ok()?;
        self.out.chunk.async_blocks.push(AsyncBlock {
            body: stmts.to_vec(),
            captures,
            cell_captures,
            self_class: refs.contains("Self"),
        });
        // マネージャ値をスタックへ（ローカル slot 優先、なければ自由な名前として読む）。
        // ⚠ `emit_callee_load` 経由（B6）。ここも `emit_load_global` 直呼びで、
        //    **モジュール本体の `mng <- async` が `NameError` になっていた**（実測）。
        if let Some(slot) = self.names.slots.get(target) {
            self.out.emit(Op::LoadLocal(slot));
        } else if let Some(&i) = self.names.cells.get(target) {
            self.out.emit(Op::LoadCell(i));
        } else {
            self.emit_callee_load(target);
        }
        self.out.emit(Op::AsyncSubmit(idx));
        Some(())
    }
}
