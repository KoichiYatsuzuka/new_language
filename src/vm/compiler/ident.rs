// vm/compiler/ident.rs — **名前の読み書き**: 名前の置き場所（`names.rs`）と入口のモード（`CompileMode`）から、読む命令と書き込み先を決める。
//
// ⚠⚠ 判定の順（見えていない → セル → `static mut` → 解放済みの `for` の変数 → 局所変数 → 大域）に意味がある。順を変えると、書かれて
//   いない枠を**黙って**読む。

use crate::ast::{Expr, Resolution};
use crate::vm::chunk::WbStore;
use crate::vm::op::Op;

use super::diag::{bail, bail_expr};
use super::kinds::as_const_lit;
use super::names::Storage;
use super::Compiler;

/// 変数への書き込み先（#10-b）。`store_target` が決める。
pub(super) enum StoreTarget {
    /// VM フレームの slot（`StoreLocal`）。
    Local(u16),
    /// `scopes[0]` のグローバル（`StoreGlobal`）。値は (name プール index, キャッシュ枠 index)。
    Global(u32, u32),
    /// `static mut` の共有セル（`StoreStatic`）。値は宣言位置の span index（#27-d）。
    Static(u32),
    /// セル変数（`StoreCell`）。値はフレームのセル表の index（#27-d 段階 2b）。
    Cell(u16),
    /// 名前で引いて代入する（`StoreName`・#42）。値は name プール index。
    /// **import モジュール本体**専用（`scopes[0]` 限定の `StoreGlobal` では届かない）。
    Name(u32),
}

impl Compiler {
    /// 自由な識別子を**名前で読む**か（`LoadName`）。偽なら `LoadGlobal`（`scopes[0]` 限定）。
    ///
    /// ⚠ **`toplevel_globals` の空・非空を見る**のはモードに畳めないため（`CompileMode` の doc）。
    /// 最上位モードで「その名前が最上位で宣言されている」ことは条件では**ない** —
    /// 集合が非空でありさえすれば名前引きに落ちる（#27-c）。
    #[inline]
    pub(super) fn reads_by_name(&self) -> bool {
        self.mode.uses_name_lookup() || self.writes_toplevel_globals()
    }

    /// 「slot に無い名前をグローバルへ書ける」モードか（#10-b）。
    /// ⚠ 空・非空の判定そのものが条件（`reads_by_name` と同じ理由でモードに畳めない）。
    #[inline]
    pub(super) fn writes_toplevel_globals(&self) -> bool {
        !self.names.toplevel_globals.is_empty()
    }

    // ── 読み ──

    /// 識別子 `name`（`expr` 自身）の読み。
    pub(super) fn compile_ident(&mut self, expr: &Expr, name: &str, res: &Resolution) -> Option<()> {
        // **見えていない名前**の読み（ブロックの外・宣言より前・name_scope_plan.md の R-1）。
        // ⚠⚠ **どの記憶域よりも先に見る**（セル・`Resolution::Local`・`slots` のどれに当たっても、読むのは書かれていない枠か
        //    前の反復の値で、黙って `None` / 古い値になる）。注釈は**ヒントであって意味論ではない**（B4 と同じ理由）。
        // 読むのはブロックの外の束縛（組み込み・大域）。呼び出し（`calls.rs`）と同じ（open_bugs.md の #9）。外側にも
        // 束縛が無ければ `LoadGlobal` が実行時に `NameError` にする（型検査が先に静的なエラーにする）。
        if self.names.is_unbound_local(name) {
            self.emit_callee_load(name);
            return Some(());
        }
        // **セル変数**の読み（#27-d 段階 2b）。slot を持たないので slot 系より先に判定する。
        if let Some(&i) = self.names.cells.get(name) {
            self.out.emit(Op::LoadCell(i));
            return Some(());
        }
        // `static mut` の読み（#27-d）。**slot 系より先に判定する**（slot を持たない名前）。
        // ⚠ `Resolution::Local` より先に置くこと。`static` を含む関数はリゾルバが
        // 解決を諦める（`collect_base_decls` が未対応の宣言文で false を返す）ので
        // 実際には `Local` は付かないが、順序で守っておく。
        if let Some(span) = self.names.statics.get(name) {
            let si = self.out.add_span(span);
            self.out.emit(Op::LoadStatic(si));
            return Some(());
        }
        // ループを抜けて解放された `for` ターゲットの読み（規則 2・B4）。
        //
        // ⚠⚠ **リゾルバの注釈より優先させる**。リゾルバはループ変数に
        //    フレーム slot を振ったままなので、ここを `Resolution::Local` より
        //    後ろに置くと `LOAD_LOCAL <未書き込み slot>` が出て**黙って `None`** になる（実測）。
        // ⚠ bail せず `Op::Fail` にするのは、bail だと `VmForceError` になり
        //   同じコードが最上位だと `NameError` という食い違いになるため
        //   （`Stmt::Break` が囲むループ無しのときに `Op::Fail` を使うのと同じ理由）。
        if self.names.is_released(name) {
            self.out.emit_unbound_local(name);
            return Some(());
        }
        // 最上位の `const` の数・真偽値の読みは定数（speed_plan.md 2-14。型検査が読みのノードに値を書く）
        if !self.mode.is_debug_repl() {
            if let Some(v) = as_const_lit(expr) {
                self.out.emit_const(v);
                return Some(());
            }
        }
        match res {
            Resolution::Local(slot) => {
                // ⚠ 採番のずれをデバッグビルドで捕まえる（#86。`local_slot` の doc）。
                let s = self.names.local_slot(name, *slot)?;
                // セル化された base slot（#27-d 段階 2b）。slot は穴なので読んではいけない。
                match self.names.cell_by_slot.get(&s) {
                    Some(&i) => self.out.emit(Op::LoadCell(i)),
                    None => self.out.emit(Op::LoadLocal(s)),
                };
            }
            // 解決済みグローバル参照（R2-b）。リゾルバが「最上位宣言かつ非シャドウ」と
            // 確定した読み取りなので、slots 走査も builtin 判定も要らず直接 LoadGlobal。
            Resolution::Global(_) => self.out.emit_load_global(name),
            // 未解決 Ident は slot にあればローカル読み、無ければグローバル読み。
            Resolution::Unresolved => match self.names.slots.get(name) {
                // メソッド本体の `Self` を値として読む（#27）。呼び出し以外の位置でも使える。`self` の無い本体（`static` / `class_method`・
                // メソッドの中の関数・open_bugs.md の #80）でも、クラスの文脈（`Interpreter::class_context`）から決まる
                None if name == "Self" => {
                    self.out.emit(Op::LoadSelfClass);
                }
                // デバッグモードでは停止スコープからの名前引き（LoadName）。
                Some(slot) if !self.mode.is_debug_repl() => {
                    self.out.emit(Op::LoadLocal(slot));
                }
                _ => self.emit_callee_load(name),
            },
        }
        Some(())
    }

    /// `local::name` の読み（可変長パラメータの `local::args` など・#27）。ツリーウォークは `get_val("local::args")`
    /// だが、VM では `entry::fn_names` が同名で slot を採番しているので slot 読みで足りる。
    /// slot が無い＝可変長パラメータを持たない関数での参照＝ツリーウォークでも
    /// `NameError` になる形なので、そちらへ委ねる。
    ///
    /// ⚠ **`cells` を `slots` より先に引く**（[`Self::compile_ident`] と同じ順序）。
    ///   入れ子 `fn` に可変キャプチャされる名前は slot からセルへ昇格し、
    ///   **slot は穴として残る**ので、slot だけを見ると読めない or 別物を読む。
    ///   `mut ...` の可変長パラメータがまさにこれで、`let ...` は動くのに
    ///   `mut ...` だけ `VmForceError` になっていた（B7）。
    pub(super) fn compile_local_var(&mut self, expr: &Expr, name: &str) -> Option<()> {
        let key = format!("local::{name}");
        if let Some(&i) = self.names.cells.get(&key) {
            self.out.emit(Op::LoadCell(i));
        } else if let Some(slot) = self.names.slots.get(&key) {
            self.out.emit(Op::LoadLocal(slot));
        } else {
            bail_expr("localvar-unbound", expr);
            return None;
        }
        Some(())
    }

    /// **自由な名前**（組み込み型名 `Signal` / `dict`、大域、リゾルバがシャドウ懸念で外した名前など）をスタックへ積む。
    /// 値として読むときも、呼び出し先・演算対象として読むときもここを通る。
    ///
    /// - 最上位・モジュール本体・定義文脈・デバッガ（[`Self::reads_by_name`]）は `LoadName`（`vm_load_name` = `get_val`）。
    ///   ツリーウォークの `Resolution::Unresolved` は `get_val(name)` そのもので、**エラー文言まで同一**（#27-c）。
    ///   ⚠ **関数本体では `LoadName` は使えない**。スコープの隔離は `frame_floor` が担うが、VM フレームは
    ///   `exec_fn_evaled` の `frame_floor` 前進より手前で分岐するので、`get_val` が**呼び出し元のローカルまで見えてしまう**。
    ///   最上位は `toplevel_vm_candidate` が `scopes.len() == 1` を保証するので安全。
    /// - 関数本体は `LoadGlobal`（**`scopes[0]` だけを見る**・索引キャッシュつき・#27）。ここへ来る名前が
    ///   **この関数のローカルではない**ことはコンパイル時に確定している: base slot の採番と `collect_nested_decls` が
    ///   本体の全宣言（for ターゲット・入れ子ブロックの宣言を含む）を**先に** `slots` へ入れるので、`slots` を引いて
    ///   外れた名前はどの束縛にも当たらない。よってツリーウォークの `get_val`（`scopes[frame_floor..]` を走査 → `scopes[0]`）と
    ///   **結果が一致する**（前段の走査は必ず外れる）。未定義時の `NameError: '<name>' is not defined` も文言まで同一。
    ///
    /// ⚠⚠ bug_fix.md の B6 は、読みが [`Self::reads_by_name`] で切っていたのに
    /// 呼び出し側が `is_debug_repl()` だけを特別扱いして `LoadGlobal` に落ちていたのが原因。
    /// ⇒ **同じ名前・同じ文の位置なのに、被呼び出し位置かどうかだけで命令が違った**
    /// （`let G = hello` は `LOAD_NAME` で通り、`hello("bob")` は `LOAD_GLOBAL` で外す）。
    /// モジュール本体は `exec_module` が `push_scope()` するので宣言が `scopes[0]` に無く、
    /// `LoadGlobal` は必ず外す。最上位が動いていたのは**宣言が `scopes[0]` そのものだから**
    /// という偶然でしかない。⇒ 判定を 1 箇所に閉じ、二度と割れないようにする。
    ///
    /// ⚠ **`LoadName` は索引キャッシュを持たない**（`get_val` のスコープ鎖引き）。
    /// #11 R2-c（ファイルごとのグローバル配列）が入れば、モジュール本体からの呼び出しも
    /// 索引アクセスのままでよくなり、ここを `LoadGlobal` へ戻せる。
    /// 経緯と実測は [FUTURE_FEATURE.md](../../../implementation_logs/FUTURE_FEATURE.md) の
    /// 「#11 R2-c … 消費者が現れた」を参照。
    pub(super) fn emit_callee_load(&mut self, name: &str) {
        if self.reads_by_name() {
            self.out.emit_load_name(name);
        } else {
            self.out.emit_load_global(name);
        }
    }

    // ── 書き込み先 ──

    /// 最上位宣言の名前なら name プールの index を返す（#10-c）。
    ///
    /// 条件は 2 つ: **最上位モードであること**（`toplevel_globals` が非空）と、
    /// **その名前が slot に無いこと**。後者が要るのは、最上位文の内側（ループ本体・
    /// ブロック式の中）の宣言は slot だから — そちらは従来どおり `StoreLocal*` に落とす。
    pub(super) fn toplevel_decl_name(&mut self, name: &str) -> Option<u32> {
        self.is_toplevel_decl(name).then(|| self.out.add_name(name))
    }

    /// [`Self::toplevel_decl_name`] の判定だけ（表に積まない）。
    pub(super) fn is_toplevel_decl(&self, name: &str) -> bool {
        // ⚠ セル変数（入れ子 `fn` に可変キャプチャされるローカル）は最上位の宣言ではない（ffi_value_exchange_plan.md 7-22）。
        //   セルへ移した名前は `slots` から外れるので、ここで除かないと非同期タスクの本体（名前で書くモード）では
        //   `DeclareGlobal` になり、閉包が見るセルが `None` のまま残った。最上位のモードではセルは空なので変わらない
        self.writes_toplevel_globals() && !self.names.slots.contains(name) && !self.names.cells.contains_key(name)
    }

    /// 変数への書き込み先を決める（#10-b）。
    ///
    /// 1. セル変数 → `Cell` ／ `static mut` → `Static`（どちらも slot を持たない・**slot より先**）
    /// 2. VM の slot にある名前 → `Local`（関数本体でもブロック内宣言でもここに来る）
    /// 3. それ以外 → [`Self::outer_store_target`]（書けないモードは bail）
    ///
    /// ⚠ 順序が重要（`NameScopes::storage`）。ループ本体の `let` は毎回スコープに入る**ローカル**なので、
    /// 同名グローバルより先に slot を見なければならない。
    pub(super) fn store_target(&mut self, name: &str) -> Option<StoreTarget> {
        match self.names.storage(name) {
            Storage::Cell(i) => Some(StoreTarget::Cell(i)),
            Storage::Static(span) => Some(StoreTarget::Static(self.out.add_span(&span))),
            Storage::Local(slot) => Some(StoreTarget::Local(slot)),
            Storage::Outside => {
                let target = self.outer_store_target(name);
                if target.is_none() {
                    bail("store-target-name-lookup", None);
                }
                target
            }
        }
    }

    /// native の `mut` ポインタ引数の**書き戻し先**を 1 つ解決する（#48）。
    ///
    /// [`Self::store_target`] と**同じ順序で同じ記憶域を見る**が、決められないときに `bail` しない。
    /// ここは「載せられるか」ではなく「書き戻し先が判るか」の判定であり、
    /// 判らない＝**書き戻さない（従来どおり）**で正しく、プログラムを拒否してはいけない。
    ///
    /// ⚠ `static mut` は対象外（`Interpreter::static_cells` を span キーで直読みする別経路。
    /// native 書き戻しの実例が無いので `None` にして黙って見送る）。
    pub(super) fn wb_store_target(&mut self, name: &str) -> Option<WbStore> {
        match self.names.storage(name) {
            Storage::Cell(i) => Some(WbStore::Cell(i)),
            Storage::Static(_) => None,
            Storage::Local(slot) => Some(WbStore::Local(slot)),
            Storage::Outside => match self.outer_store_target(name)? {
                StoreTarget::Name(ni) => Some(WbStore::Name(ni)),
                StoreTarget::Global(ni, ci) => Some(WbStore::Global(ni, ci)),
                StoreTarget::Local(_) | StoreTarget::Static(_) | StoreTarget::Cell(_) => {
                    unreachable!("a name outside this function is stored by name or as a global")
                }
            },
        }
    }

    /// この関数のローカルでもキャプチャでもない名前の書き込み先（#39）。
    ///
    /// - モジュール本体（`CompileMode::Module`）→ `Name`（push 済みスコープに名前がある・チェーン探索・#42）
    /// - 名前で読むモード（定義文脈・デバッガ REPL）→ `None`: 停止フレーム／外側スコープの**生の変数**へ書く必要があるが、
    ///   `scopes[0]` 限定の `StoreGlobal` では別の変数を書いてしまう。読み側が `LoadName` に落ちているのと同じ理由。
    ///   ⚠ チャンク内で宣言したローカルは slot で先に拾われるので影響しない。
    /// - ほか → `Global`
    ///
    /// 根拠は `Op::LoadGlobal` を関数本体で使うのと同じ（#27）: base slot の採番と
    /// `collect_nested_decls` が本体の全宣言を**先に** `slots` へ入れ、可変キャプチャは
    /// `capture_env` が作った集合ごと `cells` に入る。つまり `slots`/`cells`/`statics` を
    /// 引いて外れた名前は、ツリーウォークの `assign_var` でもローカル走査を必ず素通りして
    /// グローバル分岐へ落ちる。⇒ `scopes[0]` へ書く `StoreGlobal` と答えが一致する。
    ///
    /// ⚠ **最上位で宣言されているか（`toplevel_globals`）は条件にしない**。未宣言の名前は
    /// `vm_assign_global` が `NameError: '<name>' is not defined` を返し、これも
    /// ツリーウォークと同一文言（以前はここで bail し、関数本体からのグローバル代入が
    /// 丸ごと `VmForceError` になっていた）。
    fn outer_store_target(&mut self, name: &str) -> Option<StoreTarget> {
        if self.mode.is_module_body() {
            return Some(StoreTarget::Name(self.out.add_name(name)));
        }
        if self.mode.uses_name_lookup() {
            return None;
        }
        let ni = self.out.add_name(name);
        Some(StoreTarget::Global(ni, self.out.add_global_cache()))
    }
}
