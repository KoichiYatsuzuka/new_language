use crate::ast::{Accessibility, Expr};
use crate::token::Span;

use super::errors::{MutabilityError, StaticTypeError, StaticTypeWarning, TypeErrorKind};
use super::types::{InferredType, ModuleVars, VarAttr, VarInfo};
use super::TypeChecker;

impl TypeChecker {
    // ── CheckState への委譲 ───────────────────────────────────────────────────
    // 呼び出し側（infer.rs / check.rs / call_check.rs 等）が `self.declare(…)` の
    // ままで済むように薄いラッパを置く。実体は state.rs。

    /// 新しいスコープをスタックに積む。
    pub(super) fn push_scope(&mut self) {
        self.state.push_scope();
    }

    /// 現在のスコープをスタックから取り除く。グローバルスコープは取り除かない。
    pub(super) fn pop_scope(&mut self) {
        self.state.pop_scope();
    }

    /// 現在スコープに変数を宣言する。同名の変数があれば上書きする。
    pub(super) fn declare(&mut self, name: String, ty: InferredType, mutable: bool) {
        let pending = self.take_pending_binding(&name);
        self.state.declare(name.clone(), ty, mutable);
        if let Some(idx) = pending {
            self.state.set_binding(&name, idx);
        }
    }

    /// 直前の束縛の記録が `name` のものなら取り出す（`note_binding` の直後の宣言を結び付ける・2-2）。
    fn take_pending_binding(&mut self, name: &str) -> Option<usize> {
        match self.pending_binding.take() {
            Some((n, idx)) if n == name => Some(idx),
            other => {
                self.pending_binding = other;
                None
            }
        }
    }

    /// 型ガードで絞り込んだ変数を今のスコープに宣言し直す。**付け替え・中身の書き換えの可否は元の
    /// 束縛のまま**（`from m import X` の `X` は付け替えられないが中身は書き換えられることがある）。
    /// 絞り込む前の型（[`VarInfo::narrowed_from`]）を覚え、代入はその型で照らす（open_bugs.md #33）。
    pub(super) fn declare_narrowed(&mut self, name: String, ty: InferredType) {
        let (mutable, contents_mutable, binding, from) = self
            .lookup(&name)
            // `Result` の中の値に絞り込んだスロット（付け替えられない）は、その中の値の型から絞り込む
            .map(|i| {
                let from = match &i.narrowed_from {
                    Some(f) if i.result_inner.is_none() => f.clone(),
                    _ => i.ty.clone(),
                };
                (i.mutable, i.contents_mutable, i.binding, Some(from))
            })
            .unwrap_or((false, false, None, None));
        let hidden = self.lookup(&name).is_some_and(|i| self.may_hide_new_type(i, &ty));
        let origins = self.lookup(&name).map(|i| i.origins.clone()).unwrap_or_default();
        self.state.declare_with_contents(name.clone(), ty, mutable, contents_mutable);
        self.state.add_origins(&name, origins);
        if let Some(from) = from {
            self.state.set_narrowed_from(&name, from);
        }
        if hidden {
            self.state.set_may_be_new_type(&name);
        }
        // 絞り込みは同じ変数の宣言し直しなので、元の束縛を指したままにする（2-2）。
        if let Some(idx) = binding {
            self.state.set_binding(&name, idx);
        }
    }

    /// `if r.is_OK():` / `if r.is_ERR():` の分岐で、`Result` の変数 `r` を中の値の型 `ty` に絞り込んで宣言し直す（open_bugs.md #31）。
    /// 読みは実行時に中の値を取り出す（`VarInfo::result_inner` を読みの AST ノードへ写す）。
    /// ⚠ 分岐の中では**付け替えも中身の書き換えもできない**（`let` と同じ）。記憶域にあるのは `Ok(..)` / `Err(..)` のままなので、
    ///   `r = 5` を許すと分岐の後の `r`（型は `Result`）に中の型の値が残り、中身の書き換え（`r.append(..)`）は取り出した値の
    ///   側に効くとは限らない。
    pub(super) fn declare_result_narrowed(&mut self, name: String, ty: InferredType, is_ok: bool) {
        let (binding, from) = self.lookup(&name).map(|i| (i.binding, Some(i.ty.clone()))).unwrap_or((None, None));
        self.state.declare_with_contents(name.clone(), ty, false, false);
        self.state.set_result_inner(&name, is_ok);
        // 元の `Result` の型（`r.is_OK()` のレシーバとして読むとき・`keep_result_read`・open_bugs.md #33）
        if let Some(from) = from {
            self.state.set_narrowed_from(&name, from);
        }
        if let Some(idx) = binding {
            self.state.set_binding(&name, idx);
        }
    }

    /// ループの本体を検査する `f`（`while` の条件も含めて渡す）。検査の間に**ループの外で絞り込んだ**変数の絞り込みが外れたら
    /// （本体で違う型の値を代入した）、その検査の診断と記録を捨てて、外れた型のまま本体を検査し直す（open_bugs.md #33）。
    /// 2 回目以降は代入の後の型で読むので、1 回目の検査（代入の前の読みは絞り込んだ型）だけでは足りない。
    /// 外れるものが無くなるまで繰り返す（外れるたびに絞り込みが減るので終わる）。
    pub(super) fn with_loop_recheck(&mut self, mut f: impl FnMut(&mut Self)) {
        let depth = self.state.scope_depth();
        loop {
            let diag_mark = self.diags.mark();
            let bindings_len = self.bindings.as_ref().map(Vec::len);
            let uses_len = self.uses.as_ref().map(Vec::len);
            let widen_mark = self.state.widen_mark();
            let reads_len = self.new_type_reads.len();
            f(self);
            if !self.state.widened_at_or_below(widen_mark, depth) {
                return;
            }
            self.diags.rollback(diag_mark);
            if let (Some(v), Some(n)) = (self.bindings.as_mut(), bindings_len) {
                v.truncate(n);
            }
            if let (Some(v), Some(n)) = (self.uses.as_mut(), uses_len) {
                v.truncate(n);
            }
            self.pending_binding = None;
            for id in self.new_type_reads.split_off(reads_len) {
                self.annotations.clear_maybe_base(id);
            }
        }
    }

    /// `from m import X` で取り込んだ名前を宣言する。付け替えはできず、中身は元の宣言の属性に従う
    /// （[`VarAttr::Imported`]）。
    pub(super) fn declare_imported(&mut self, name: String, ty: InferredType, contents_mutable: bool) {
        self.state.declare_with_contents(name, ty, false, contents_mutable);
    }

    /// 変数を束縛したことを記録する（[`super::BindingRecord`]・VS Code 拡張の hover / inlay 用）。
    /// 記録しない検査（CLI）では何もしない。`declare` の**直前**に、束縛する型で呼ぶ。
    ///
    /// ⚠ 単相化した具体化（`Box[int]` / `f[str]`）の本体では記録しない。具体化はテンプレートの
    ///   本体と同じ位置を型引数ごとに検査するので、記録すると 1 つの宣言に型が何通りも付く。
    ///   ソースに書かれているのはテンプレートの本体なので、その型（型変数のまま）を残す。
    pub(super) fn note_binding(&mut self, name: &str, ty: &InferredType) {
        if self.bindings.is_none() || self.in_instance_decl() {
            return;
        }
        let pos = self.bind_pos.clone();
        if let Some(records) = self.bindings.as_mut() {
            records.push(super::BindingRecord { pos, name: name.to_string(), ty: ty.clone() });
            self.pending_binding = Some((name.to_string(), records.len() - 1));
        }
    }

    /// スコープスタックを内側から外側へ走査して変数情報を返す。見つからない場合は `None`。
    pub(super) fn lookup(&self, name: &str) -> Option<&VarInfo> {
        self.state.lookup(name)
    }

    /// 変数を宣言すると再宣言（`VariableRedeclaration`）になるか: 見えている名前か、実行時の組み込みの大域が占める名前
    /// （`names::RUNTIME_GLOBAL_NAMES`・ffi_value_exchange_plan.md 7-25）。⚠ 後者は型検査の大域に無いもの（`Signal` /
    /// `Index` …）も含む。以前は型検査を通り、実行時に `NameError: variable '…' is already declared` になった。
    /// ⚠ エントリのファイルの CLI の引数 `args`（`cli_args_type`・open_bugs.md の #30）も大域の変数なので同じ（実行時も最上位の
    ///   `let args = ..` は `NameError: variable 'args' is already declared`）。仮引数の `args` は大域を隠せる（ほかの大域と同じ）。
    pub(super) fn already_declared(&self, name: &str) -> bool {
        // 別のモジュールの trait から継いだメソッドの本体は、trait のモジュールで確かめてある。このファイルの最上位の名前は使わないので、
        // 同じ名前のローカルを宣言してよい（open_bugs.md #38）
        if self.state.in_home_copy {
            return self.state.lookup_depth(name).is_some_and(|d| d > 0);
        }
        if self.meta.is_some() && self.builtin_globals.contains_key(name) {
            // メタ関数の中では、組み込みの大域の名前（`last` など）のローカルを宣言してよい（展開用インタプリタは止めない）
            return self.state.lookup_depth(name).is_some_and(|d| d > 0);
        }
        self.lookup(name).is_some()
            || self.meta.is_none() && (super::names::is_runtime_global_name(name) || self.cli_args_type(name).is_some())
    }

    /// `block_return` 障壁の内側で `f` を実行する（`block`/`if`/`match` 式・関数本体用）。
    /// 進入時に深さを 0 にし、`f` の実行後に必ず元の深さへ戻す。enter/exit を1つの
    /// メソッドに閉じ込めることで復元漏れを構造的に防ぐ。
    ///
    /// Drop ガードではなくクロージャで包むのは、`f` が `self.check_stmts()` 等で
    /// `TypeChecker` 全体を可変借用するため、`CheckState` を借用し続ける RAII ガードだと
    /// 借用が衝突するため。
    pub(super) fn with_barrier<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved = self.state.enter_barrier();
        let r = f(self);
        self.state.exit_barrier(saved);
        r
    }

    /// `for`/`while` 式の本体として `f` を実行する（進入時に深さ +1、終了時に -1）。
    pub(super) fn with_loop_expr<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.state.enter_loop_expr();
        let r = self.with_jump_frame(super::state::JumpFrame::LoopExpr, f);
        self.state.exit_loop_expr();
        r
    }

    /// 行き先になる構文 `frame` の中で `f` を実行する（open_bugs.md #34）。
    pub(super) fn with_jump_frame<R>(&mut self, frame: super::state::JumpFrame, f: impl FnOnce(&mut Self) -> R) -> R {
        self.state.push_jump_frame(frame);
        let r = f(self);
        self.state.pop_jump_frame();
        r
    }

    /// **`block:` / `if:` / `match:` 式の本体**として `f` を実行する（タスク 5.2）。
    /// `expected` はその式の `->T` 注釈で、内側の `block_return` の照合先になる。
    ///
    /// ⚠ `with_barrier` と必ず**組にして**使うこと（`block_return` の可否と照合先は
    /// 同じ 1 つの構文が決めるので、片方だけ積むと食い違う）。
    pub(super) fn with_block_expr<R>(
        &mut self,
        expected: Option<InferredType>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.state.push_block_expr_expected(expected);
        let r = self.with_jump_frame(super::state::JumpFrame::BlockExpr, |c| c.with_barrier(f));
        self.state.pop_block_expr_expected();
        r
    }

    /// **`for`/`while` 式の本体**として `f` を実行する（タスク 5.2）。
    /// `expected` はその式の `->list[T]` 注釈**そのもの**（要素を取り出すのは
    /// `loop_yield` 側）。`block_return` の可否は `with_loop_expr` が見る。
    pub(super) fn with_loop_expr_yielding<R>(
        &mut self,
        expected: Option<InferredType>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.state.push_block_expr_expected(expected);
        let r = self.with_loop_expr(f);
        self.state.pop_block_expr_expected();
        r
    }

    /// **関数・`gen` の本体**として `f` を実行する（タスク 5.2）。
    ///
    /// ⚠⚠ **`None` を積む**（継承しない）。入れ子 `fn` の `block_return` /
    /// `loop_yield` が外側のブロック式の注釈と照合されると嘘の判定になる
    /// （`current_fn_return` / `in_gen_body` を張り替えているのと同じ理由）。
    pub(super) fn with_fn_body<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.state.push_block_expr_expected(None);
        let r = self.with_jump_frame(super::state::JumpFrame::Fn, |c| c.with_barrier(f));
        self.state.pop_block_expr_expected();
        r
    }

    /// 静的型エラーをエラーリストに追加する。
    ///
    /// ⚠ 位置を持たないエラーには、**推論中の式の錨**（`expr_anchor`・diagnostic_position_plan.md の 2-2）、
    ///   それが無ければ**今検査している文の位置**（フェーズ10 10-17・`check_stmt`）を付ける
    ///   （[`Self::fallback_span`]）。10-17 より前は表の `File` が `<unknown>` に、2-2 より前は
    ///   エラーが全部文の先頭（`while running:` の未定義の `running` が `while`）を指していた。
    pub(super) fn report_error(&mut self, mut err: StaticTypeError) {
        if err.span.is_none() {
            err.span = self.fallback_span();
        }
        let from_instance = self.in_instance_decl();
        self.diags.report_error(err, from_instance, self.stmt_pos.clone());
    }

    /// エラーを**式 `at` の錨**で報告する（diagnostic_position_plan.md のフェーズ 3）。
    ///
    /// 推論が終わってから出すエラー（引数の型・`let x: T = e` の不一致など）は、錨が外側に戻った後に出るので、
    /// 主語の式を渡して指させる。`at` が錨を持たない（リテラル・表示）ときは今の錨か文の位置のまま
    /// （[`Self::report_error`] と同じ）。錨を張り替えて報告するだけなので、ファイルの検査
    /// （[`Self::fallback_span`] の alias の注記）もそのまま効く。
    pub(super) fn report_error_at(&mut self, at: &Expr, err: StaticTypeError) {
        self.with_anchor_at(at, |c| c.report_error(err));
    }

    /// `f` の間だけ錨を**式 `at` の錨**にする（`at` が錨を持たなければ張り替えない）。
    ///
    /// 値を期待型と照合する検査（`check_expected` は protocol の適合検査のエラーも中で出す）を丸ごと包み、
    /// 照合で出るエラーを全部その値に指させる（diagnostic_position_plan.md の 3-3）。
    pub(super) fn with_anchor_at<R>(&mut self, at: &Expr, f: impl FnOnce(&mut Self) -> R) -> R {
        self.with_anchor(at.anchor_span().cloned(), f)
    }

    /// `f` の間だけ錨を `anchor` にする（`None` なら張り替えない・[`Self::with_anchor_at`]）。
    pub(super) fn with_anchor<R>(&mut self, anchor: Option<Span>, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(anchor) = anchor else { return f(self) };
        let outer = self.expr_anchor.replace(anchor);
        let r = f(self);
        self.expr_anchor = outer;
        r
    }

    /// 静的型警告を警告リストに追加する。
    ///
    /// ⚠⚠ **単相化した具体化の本体では警告を出さない**（タスク 2-8 段階 2）。型変数に関係しない
    /// 警告はテンプレートの本体の検査で必ず出る。具体化でだけ出る警告は型引数が決めたもので、
    /// 作者が書いたものではない（`Box[Drawable]` の `get() -> T` が「protocol を返している」
    /// と警告された・実測）。
    pub(super) fn report_warning(&mut self, mut w: StaticTypeWarning) {
        if self.in_instance_decl() {
            return;
        }
        // 位置を持たない警告には錨か今の文の位置を付ける（`report_error` と同じ・10-17・2-2）。
        if w.span.is_none() {
            w.span = self.fallback_span();
        }
        self.diags.report_warning(w);
    }

    /// 位置を持たないエラー・警告に付ける位置（diagnostic_position_plan.md の 2-2）: 推論中の式の錨、無ければ文の位置。
    ///
    /// ⚠ 錨の**ファイルが文と違えば**文の位置を使う。式位置の `alias` は定義した右辺の AST に置き換わる
    ///   （パーサの `parse_primary`）ので、その中の識別子は alias を定義したファイルの位置を持つ。
    ///   エディタは開いているファイルのエラーしか出さないので、別のファイルを指すとエラーが消えてしまう。
    pub(super) fn fallback_span(&self) -> Option<crate::token::Span> {
        match (&self.expr_anchor, &self.stmt_pos) {
            (Some(a), Some(s)) if a.file != s.file => Some(s.clone()),
            (Some(a), _) => Some(a.clone()),
            (None, s) => s.clone(),
        }
    }

    /// 今、単相化した具体化（`Box[int]` / `ident[str]`）の本体を検査しているか（タスク 2-8 段階 2）。
    pub(super) fn in_instance_decl(&self) -> bool {
        self.state.current_class().is_some_and(|c| c.contains('['))
            || self.state.current_fn().is_some_and(|f| f.contains('['))
    }

    /// アクセスパスの**根になっている識別子**を返す（`a` / `a[0][1]` / `o.f.g` → `a` / `o`）。
    ///
    /// ⚠ 「その値が誰のものか」を決めるのに使う。規則 1（**要素は変数の属性を再帰的に
    /// 引き継ぐ**）を実装する土台で、`let a` の要素は `let`、`mut a` の要素は `mut`。
    /// ⚠ 根が識別子でない式（リテラル・呼び出しの戻り値）は `None`。
    /// **その場合は一時値なので、誰とも共有していない**＝可変性を問う意味が無い。
    pub(super) fn path_root_ident(expr: &Expr) -> Option<&str> {
        match expr {
            Expr::Ident { name, .. } => Some(name.as_str()),
            Expr::Subscript { object, .. } => Self::path_root_ident(object),
            // `o::T.f`（trait 修飾）も同じ経路。以前は `None`（一時値）に倒れ、`let q` の `q::T.n = 5` が静的に止まらなかった
            // （open_bugs.md #4）。
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => Self::path_root_ident(object),
            _ => None,
        }
    }

    /// レシーバの**中身を書き換える**組み込みコレクションメソッド。
    ///
    /// ⚠⚠ **ここに足し忘れると「`let` なのに書き換えられる」穴が開く。**
    /// `src/interpreter/classes/` の `list_methods.rs` / `dict_methods.rs` / `set_methods.rs` /
    /// `frozen_list_methods.rs` に変更メソッドを足したら**必ずここにも足すこと**（`src/readonly_fns.rs` の `MUTATING` にも）。
    pub(crate) const MUTATING_COLLECTION_METHODS: &'static [&'static str] = &[
        "append", "pop", "add", "clear", "discard", "remove", "sort", "popitem", "setdefault", "update", "extend",
        "insert", "reverse",
    ];

    /// アクセスパスの**可変性**（中身を書き換えられるか）。根が識別子でない（一時値）／未宣言なら `None`。
    ///
    /// ⚠⚠ **経路の途中に書き換えられないものがあれば不変**（[`Self::readonly_on_path`]）。`mut c` の
    ///   `c.L`（`L` はクラスの `const`）も、`g.L`（モジュールの `const` / `let`）も書き換えられない。
    ///   以前は根の束縛だけを見ていたので `c.L.append(2)` / `f(c.L)`（`mut` の仮引数）が通っていた。
    /// ⚠⚠ **根が型の値・モジュールなら「値の束縛」ではない**（`check_attr_assign` と同じ区別）。
    ///   `Counter.items`（`static mut`）・`g.ML`（モジュールの `mut`）は書ける。
    /// ⚠ 根の変数は**中身を書き換えられるか**（`VarInfo::contents_mutable`）で見る。
    pub(super) fn path_is_mutable(&mut self, expr: &Expr) -> Option<bool> {
        if self.readonly_on_path(expr).is_some() {
            return Some(false);
        }
        let name = Self::path_root_ident(expr)?;
        let info = self.lookup(name)?;
        if matches!(
            info.ty,
            InferredType::TypeValOf(_) | InferredType::Namespace(..) | InferredType::PyNamespace(..)
        ) {
            return None;
        }
        Some(info.contents_mutable)
    }

    /// `expr` が**不変と証明できた経路**か（copy_alloc_speed_plan.md 3-1・D-4 / D-10）: `let self` / `let` 仮引数へ
    /// 渡すときに複製しなくてよい式。条件は全部:
    /// 1. 名前・属性・添字だけの経路で、[`Self::path_is_mutable`] が `Some(false)`（根の束縛が書き換えられない）
    /// 2. 根が `for` のループ変数なら、その反復対象も証明できた経路だった（一時値を回したループ変数は除く）
    /// 3. 途中の段を全部、Arrow のクラスのインスタンスのフィールドか組み込みのコンテナの要素と解決できた
    ///    （型の値・モジュール・Python のオブジェクト・解決できない型が途中にあれば `false`）
    /// ⚠ `false` は「複製する」側。迷ったら `false` を返す。
    pub(super) fn proven_immutable_path(&mut self, expr: &Expr) -> bool {
        if !matches!(expr, Expr::Ident { .. } | Expr::Attr { .. } | Expr::Subscript { .. }) {
            return false;
        }
        if self.path_is_mutable(expr) != Some(false) {
            return false;
        }
        let Some(root) = Self::path_root_ident(expr) else { return false };
        if let Some(proven) = self.for_var_proof.iter().rev().find_map(|m| m.get(root)) {
            if !*proven {
                return false;
            }
        }
        self.path_steps_resolved(expr)
    }

    /// 経路の途中の段（属性・添字のレシーバ）の型が、インスタンスのフィールド / コンテナの要素と分かるものか。
    fn path_steps_resolved(&mut self, expr: &Expr) -> bool {
        match expr {
            Expr::Ident { .. } => true,
            Expr::Attr { object, .. } => {
                let arrow_instance = match self.infer_quietly(object) {
                    InferredType::NamedInstance(c) => self.registry.arrow_class_names().contains(&c),
                    _ => false,
                };
                arrow_instance && self.path_steps_resolved(object)
            }
            Expr::Subscript { object, .. } => {
                let container = matches!(
                    self.infer_quietly(object),
                    InferredType::ListOf(_)
                        | InferredType::FixedListOf(_)
                        | InferredType::DictOf(..)
                        | InferredType::Tuple(_)
                );
                container && self.path_steps_resolved(object)
            }
            _ => false,
        }
    }

    /// 呼び出しのレシーバ・引数の式を、証明できれば注釈表に記録する（3-1）。
    pub(super) fn note_immutable_path(&mut self, expr: &Expr) {
        if let Some(id) = expr.node_id() {
            if id != 0 && self.proven_immutable_path(expr) {
                self.annotations.set_immutable_path(id);
            }
        }
    }

    /// 型だけが欲しい推論（**診断を出さない**）。
    ///
    /// ⚠ 書き込み先の経路（`C.L` の `C`）を調べるために、本来の検査とは別にもう一度推論する。
    ///   診断をそのまま残すと、同じエラー（未定義の名前など）が二重に出る。
    pub(super) fn infer_quietly(&mut self, expr: &Expr) -> InferredType {
        let mark = self.diags.mark();
        let ty = self.infer(expr);
        self.diags.rollback(mark);
        ty
    }

    /// `object.attr` の `attr` の**持ち主**と、それが型の値経由か。
    ///
    /// - `self` → 今のクラス
    /// - 型の値（`Counter` / `Color` / `Box[int]`）→ そのクラス（型の値経由）
    /// - インスタンス（`c` / `Box[int]` の値 / trait 型の値）→ そのクラス・trait
    /// - モジュール（`g` / 別名 `t`）→ そのモジュール（メンバーとグローバル変数の属性）
    pub(super) fn member_owner(&mut self, object: &Expr) -> Option<(MemberOwner, bool)> {
        if matches!(object, Expr::Ident { name, .. } if name == "self") {
            return self.state.current_class().map(|c| (MemberOwner::Class(c.to_string()), false));
        }
        match self.infer_quietly(object) {
            InferredType::TypeValOf(inner) => match *inner {
                InferredType::NamedInstance(c) => Some((MemberOwner::Class(c), true)),
                ref generic @ InferredType::GenericInstance { .. } => self
                    .registry
                    .instance_class(&generic.to_string())
                    .map(|c| (MemberOwner::Class(c.clone()), true)),
                _ => None,
            },
            InferredType::Namespace(members, _, vars) => Some((
                MemberOwner::Module { members: members.into_keys().collect(), vars: *vars },
                false,
            )),
            ty => self.class_and_subst(&ty).map(|(c, _)| (MemberOwner::Class(c), false)),
        }
    }

    /// 書き込み先の**経路の途中にある、書き換えられないもの**。無ければ `None`。
    ///
    /// - クラス・trait の `const`・enum のメンバー（[`Self::is_const_member`]）→ [`ReadOnly::Const`]
    /// - モジュールのグローバル変数（`g.X`）→ **属性で決める**（[`VarAttr`]）: `const` は
    ///   [`ReadOnly::Const`]、`let` と中身を書き換えられない取り込んだ名前は [`ReadOnly::Immutable`]、
    ///   `mut` は書き換えられる
    ///
    /// `C.L[0]` / `c.O.x` の `c.O` / `self.L` / `g.L` のように、経路のどこかが書き換えられないなら、
    /// その先の要素・フィールドも書き換えられない（規則 1「要素・フィールドは根の属性を継ぐ」を
    /// 経路の途中に広げたもの）。根の識別子そのもの（`const X`）は束縛の属性（`VarInfo`）が見る。
    pub(super) fn readonly_on_path(&mut self, path: &Expr) -> Option<ReadOnly> {
        match path {
            Expr::Attr { object, attr, .. } => {
                match self.member_owner(object) {
                    Some((MemberOwner::Class(c), _)) if self.is_const_member(&c, attr) => {
                        return Some(ReadOnly::Const { owner: c, member: attr.clone() });
                    }
                    // インスタンスの `let` フィールド: 中身も書き換えられない（embedded_let_plan.md D-1）
                    Some((MemberOwner::Class(c), false)) if self.instance_field_mutable(&c, attr) == Some(false) => {
                        return Some(ReadOnly::LetField { class_name: c, field_name: attr.clone() });
                    }
                    Some((MemberOwner::Module { vars, .. }, _)) => {
                        match vars.attrs.get(attr.as_str()) {
                            Some(VarAttr::Const) => {
                                return Some(ReadOnly::Const { owner: vars.name, member: attr.clone() });
                            }
                            Some(a) if !a.contents_mutable() => {
                                return Some(ReadOnly::Immutable { name: format!("{}.{attr}", vars.name) });
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
                self.readonly_on_path(object)
            }
            // `o::T.f`: 持ち主は trait `T`（open_bugs.md #4）
            Expr::TraitAccess { object, trait_name, attr } => {
                if self.is_const_member(trait_name, attr) {
                    return Some(ReadOnly::Const { owner: trait_name.clone(), member: attr.clone() });
                }
                if self.instance_field_mutable(trait_name, attr) == Some(false) {
                    return Some(ReadOnly::LetField { class_name: trait_name.clone(), field_name: attr.clone() });
                }
                self.readonly_on_path(object)
            }
            Expr::Subscript { object, .. } => self.readonly_on_path(object),
            _ => None,
        }
    }

    /// `let` の値に対する**変更メソッド**の呼び出しを弾く（bug_fix.md B8）。
    ///
    /// ⚠⚠ 添字代入（`a[0] = 9`）は元から弾いていたのに、**メソッド経由
    /// （`a.append(9)`）だけ素通り**していた。同じ「書き換え」なのに入口で扱いが割れていた。
    ///
    /// ⚠ **レシーバの型がコレクションのときだけ**検査する。ユーザー定義クラスは
    /// `mut self` メソッドの実行時ガード（`INST_IMMUTABLE`）が別にあるので、ここで
    /// メソッド名だけを見て弾くと `let` インスタンスの `remove()` のような**正しい
    /// 呼び出しまで落ちる**。
    ///
    /// ⚠ **判定はパスの根**（規則 1: 要素は根の属性を再帰的に引き継ぐ）。
    /// `let o = K([1]); o.xs.append(9)` も `let w = [[1]]; w[0].append(9)` も弾く。
    /// ⚠ 根が識別子でない式（リテラル・戻り値）は**一時値**なので通す。
    ///
    /// ⚠ 型が `Unresolved`（注釈が供給されない import モジュール本体など）のときは
    /// **検査しない**。誤検出を出さない代わりに、そこだけ穴が残る。
    pub(super) fn check_mutating_method_receiver(
        &mut self,
        object: &Expr,
        attr: &str,
        obj_ty: &InferredType,
        span: &Span,
    ) {
        if !Self::MUTATING_COLLECTION_METHODS.contains(&attr) {
            return;
        }
        if !Self::is_mutable_collection(obj_ty) {
            return;
        }
        // ⚠ `const` の中身（`C.L.append(..)` / `self.L.append(..)` / `g.L.append(..)`）と、モジュールの
        //   `let` の中身（`g.LL.append(..)`）は、根の束縛が `mut` でも書き換えられない。
        match self.readonly_on_path(object) {
            Some(ReadOnly::Const { owner, member }) => {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Mutability(MutabilityError::ModifyConst { owner, member }),
                    span: Some(span.clone()),
                });
                return;
            }
            Some(ReadOnly::Immutable { name }) => {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Mutability(MutabilityError::MutatingMethodOnImmutable { method: attr.to_string(), root_name: name }),
                    span: Some(span.clone()),
                });
                return;
            }
            Some(ro @ ReadOnly::LetField { .. }) => {
                self.report_error(StaticTypeError { kind: ro.modify_error(), span: Some(span.clone()) });
                return;
            }
            None => {}
        }
        self.note_temp_write(object, false, || format!("calling '{attr}' on it"), Some(span.clone()));
        if self.path_is_mutable(object) != Some(false) {
            return;
        }
        let root_name = Self::path_root_ident(object).unwrap_or("").to_string();
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Mutability(MutabilityError::MutatingMethodOnImmutable {
                method: attr.to_string(),
                root_name,
            }),
            span: Some(span.clone()),
        });
    }

    /// 中身を書き換えるメソッドを持つ、組み込みの容器の型か。
    pub(super) fn is_mutable_collection(ty: &InferredType) -> bool {
        use InferredType as T;
        matches!(
            ty,
            T::List | T::ListOf(_) | T::FixedList | T::FixedListOf(_) | T::ListLike | T::ListLikeOf(_) | T::Set | T::SetOf(_) | T::Dict | T::DictOf(_, _)
        )
    }

    /// 変更できない値に対する **`mut self` メソッド**の呼び出しを弾く（フェーズ10 10-15）。
    ///
    /// [`Self::check_mutating_method_receiver`]（組み込みコレクションの `append` など）のクラス版。
    /// 判定はメソッドの**名前ではなく `self` の宣言**で行う（`mut self` のメソッドだけが書き換える）。
    /// 以前は実行時のガード（`INST_IMMUTABLE`）任せで、次の形が静的に止まらなかった:
    ///   - `let b = Box(1)` / `freeze b` の後の `b.set(2)` → 実行時の `TypeError`
    ///   - `let` 仮引数・`mut` でない `self` の先のフィールド（`self.b.set(5)`）→ **コピーを黙って書き換えて
    ///     何も起きない**（実行時にも止まらない・実測）
    ///
    /// ⚠ 多重定義に `mut self` でないものが 1 つでもあれば、ここでは通す。引数で選んだ定義が `mut self` かは、引数の型が揃ってから
    ///   見る（`check_method_sigs_of`・open_bugs.md の #64）。
    /// ⚠ `gen` メソッドは通す。実行時の `gen` メソッドの呼び出しは不変性フィルタより前に振り分けられ、
    ///   `mut self` でも止まらない。シグネチャの戻り値がジェネレータのものは `gen` とみなして見送る
    ///   （`-> generator` の `fn` も見送ることになるが、誤検出はしない側に倒す）。
    /// ⚠ 判定はパスの根（`path_is_mutable`）。根が識別子でない一時値は通す。
    pub(super) fn check_mut_self_method_receiver(
        &mut self,
        object: &Expr,
        class_name: &str,
        method: &str,
        span: &Span,
    ) {
        if self.method_mutates_self(class_name, method) {
            self.report_mut_self_receiver(object, method, span);
        }
    }

    /// クラス・trait・protocol `class_name` のメソッド `method` の宣言が、どれも `mut self` か。
    pub(super) fn method_mutates_self(&self, class_name: &str, method: &str) -> bool {
        // trait・protocol の型の値は、宣言が `mut self` なら書き換わりうる（実装するクラスは `self` の宣言を `mut self` で
        // 実装できないので、宣言だけで決まる・open_bugs.md の #48）
        match self.registry.class_methods(class_name).or_else(|| self.registry.trait_methods(class_name)) {
            Some(methods) => methods.get(method).is_some_and(|sigs| Self::all_sigs_mutate_self(sigs)),
            None => self
                .registry
                .protocol(class_name)
                .is_some_and(|p| p.methods.iter().any(|m| m.name == method) && p.methods.iter().filter(|m| m.name == method).all(|m| m.mut_receiver)),
        }
    }

    /// `mut self` のメソッド `method` のレシーバ `object` が変更できなければエラーにする（[`Self::check_mut_self_method_receiver`] と、
    /// 引数でオーバーロードを選んだ後の検査が使う）。
    pub(super) fn report_mut_self_receiver(&mut self, object: &Expr, method: &str, span: &Span) {
        // `let` フィールドの先（`p.a.bump()`）は、根の変数ではなくそのフィールドを示す（embedded_let_plan.md D-1）
        if let Some(ReadOnly::LetField { class_name, field_name }) = self.readonly_on_path(object) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Mutability(MutabilityError::ModifyLetField { class_name, field_name }),
                span: Some(span.clone()),
            });
            return;
        }
        self.note_temp_write(object, true, || format!("calling '{method}' on it"), Some(span.clone()));
        if self.path_is_mutable(object) != Some(false) {
            return;
        }
        let root_name = Self::path_root_ident(object).unwrap_or("").to_string();
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Mutability(MutabilityError::MutatingMethodOnImmutable {
                method: method.to_string(),
                root_name,
            }),
            span: Some(span.clone()),
        });
    }

    /// メソッドの多重定義が**すべて `mut self`**（レシーバを書き換える）か。`gen` メソッドは数えない
    /// （実行時の `gen` メソッドの呼び出しは不変性で振り分けない）。
    /// [`Self::check_mut_self_method_receiver`] と束縛メソッドの型（タスク 1-11）が使う。
    pub(super) fn all_sigs_mutate_self(sigs: &[super::types::FnSig]) -> bool {
        !sigs.is_empty()
            && sigs.iter().all(|sig| {
                let is_gen = matches!(&sig.return_type, Some(InferredType::IteratorOf(_)))
                    || matches!(&sig.return_type, Some(InferredType::NamedInstance(n)) if n == "generator");
                sig.takes_mut_self() && !is_gen
            })
    }

    /// `class_name` のメンバー（フィールド・メソッド）`member_name` へのアクセスが現在のコンテキストで
    /// 許可されているか検査する。
    ///
    /// ⚠⚠ **メソッドも見る**（フェーズ10 10-6）。以前は先頭で「フィールドでなければ見ない」と
    ///   返していたので、`private:` の下のメソッドを**クラスの外から呼べた**（静的にも実行時にも
    ///   止まらなかった・実測）。アクセス指定はフィールドもメソッドも同じ表（`member_access`）に
    ///   入っていて、載っていないメンバーは public なので、表を引くだけでよい。
    pub(super) fn check_member_access_static(
        &mut self,
        class_name: &str,
        member_name: &str,
        span: Option<Span>,
    ) {
        let access = self.registry.member_access(class_name, member_name);
        match access {
            Accessibility::Public => {}
            Accessibility::Private => {
                if self.state.current_class() == Some(class_name) {
                    return;
                }
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::PrivateAccessError {
                        member_name: member_name.to_string(),
                        class_name: class_name.to_string(),
                    },
                    span,
                });
            }
            Accessibility::Protected => {
                if let Some(cur) = self.state.current_class().map(str::to_string) {
                    if cur == class_name {
                        return;
                    }
                    if self
                        .registry
                        .class_bases(&cur)
                        .is_some_and(|b| b.contains(&class_name.to_string()))
                    {
                        return;
                    }
                }
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::ProtectedAccessError {
                        member_name: member_name.to_string(),
                        class_name: class_name.to_string(),
                    },
                    span,
                });
            }
        }
    }

    /// 属性・添字への代入（複合代入も）の書き込み先を検査する。**可否は属性で決める**。
    ///
    /// 1. `obj.attr = ..` で `attr` が書き換えられないメンバーなら:
    ///    - クラス・trait の `const`・enum のメンバー（[`Self::is_const_member`]）→ `AssignToConst`
    ///      （クラス名経由・インスタンス経由・`__init__` の中の `self.LIMIT` のどれでも）
    ///    - モジュールのグローバル変数（`g.X`）→ 属性で: `const` は `AssignToConst`、`let` と取り込んだ名前は
    ///      `AssignToImmutable`、`mut` は代入できる。変数でないメンバー（関数・クラス）も付け替えられない
    /// 2. 書き込む先の**入れ物の経路に書き換えられないもの**がある（`C.L[0] = ..` / `C.O.x = ..` /
    ///    `g.LL[0] = ..`）なら `ModifyConst` / `AssignToImmutable`（[`Self::readonly_on_path`]）。
    /// 3. `obj.attr = ..` で `attr` が `let` フィールドなら `AssignToImmutableField`（`__init__` の中の `self` は除く）。
    ///    実装する trait が宣言した `let` フィールドも同じ（[`Self::instance_field_mutable`]）。
    ///
    /// `obj::T.attr = ..`（trait 修飾）は、持ち主を trait `T` として同じ 1〜3 を見る（open_bugs.md #4）。
    ///
    /// ⚠⚠ **1・2 は `__init__` の免除より先に見る**。`__init__` で許すのは `let` フィールドの初回代入で、
    ///    `const` は `__init__` の中でも書き換えられない（実行時も `TypeError: cannot assign to class
    ///    variable`）。
    pub(super) fn check_immutable_field_assign(&mut self, target: &Expr) {
        // ⚠ 添字（`Expr::Subscript`）は位置を持たないので、文の位置で知らせる（`report_error` が補う）。
        let (object, attr, span): (&Expr, Option<&str>, Option<Span>) = match target {
            // 属性のエラーは**属性名**を指す（`.` ではない・diagnostic_position_plan.md の 3-5）。合成した属性参照（位置 0）は `.`。
            Expr::Attr { object, attr, span, attr_span, .. } => {
                let at = if attr_span.line != 0 { attr_span } else { span };
                (object.as_ref(), Some(attr.as_str()), Some(at.clone()))
            }
            // ⚠ `Expr::TraitAccess` も位置を持たない（文の位置で知らせる）。
            Expr::TraitAccess { object, attr, .. } => (object.as_ref(), Some(attr.as_str()), None),
            Expr::Subscript { object, .. } => (object.as_ref(), None, None),
            _ => return,
        };
        let owner = match (target, attr) {
            (Expr::TraitAccess { trait_name, .. }, _) => Some((MemberOwner::Class(trait_name.clone()), false)),
            (_, Some(_)) => self.member_owner(object),
            (_, None) => None,
        };
        // インスタンス経由のデータディスクリプタへの代入は `__set__` を呼ぶだけでメンバーを書き換えない
        // （python_builtins_plan.md のタスク 1-12）。`const` に置いたディスクリプタでもエラーにしない。
        // ⚠ 経路の途中の `const`（`readonly_on_path`）と、クラス経由の `C.x = ..`（メンバーの代入）は従来どおり。
        let data_descriptor = match (&owner, attr) {
            (Some((MemberOwner::Class(c), false)), Some(a)) => self.class_descriptor(c, a).is_some_and(|d| d.is_data),
            _ => false,
        };
        if let (Some((o, _)), Some(attr)) = (&owner, attr) {
            let kind = match o {
                MemberOwner::Class(c) if self.is_const_member(c, attr) && !data_descriptor => {
                    Some(TypeErrorKind::Mutability(MutabilityError::AssignToConst { owner: c.clone(), member: attr.to_string() }))
                }
                MemberOwner::Class(_) => None,
                MemberOwner::Module { members, vars } => match vars.attrs.get(attr) {
                    Some(VarAttr::Const) => {
                        Some(TypeErrorKind::Mutability(MutabilityError::AssignToConst { owner: vars.name.clone(), member: attr.to_string() }))
                    }
                    Some(VarAttr::Mut) => None,
                    Some(VarAttr::Let | VarAttr::Imported { .. }) => {
                        Some(TypeErrorKind::Mutability(MutabilityError::AssignToImmutable { name: format!("{}.{attr}", vars.name) }))
                    }
                    // 変数でないメンバー（関数・クラス・サブモジュール）は付け替えられない。
                    None if members.contains(attr) => {
                        Some(TypeErrorKind::Mutability(MutabilityError::AssignToImmutable { name: format!("{}.{attr}", vars.name) }))
                    }
                    None => None,
                },
            };
            if let Some(kind) = kind {
                self.report_error(StaticTypeError { kind, span });
                return;
            }
        }
        if let Some(ro) = self.readonly_on_path(object) {
            self.report_error(StaticTypeError { kind: ro.modify_error(), span });
            return;
        }
        let (Some((MemberOwner::Class(class_name), via_type_value)), Some(attr)) = (owner, attr) else {
            return;
        };
        // ⚠ 型の値経由で書けるのは `static mut` だけ。`let` / `mut` フィールドを型の値経由で
        //   書く形（`Counter.own = 1`）はここでは判定しない（以前と同じ）。
        let is_self = matches!(object, Expr::Ident { name: n, .. } if n == "self");
        if via_type_value || data_descriptor || (is_self && self.state.current_fn() == Some("__init__")) {
            return;
        }
        if self.instance_field_mutable(&class_name, attr) == Some(false) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Mutability(MutabilityError::AssignToImmutableField {
                    field_name: attr.to_string(),
                    class_name,
                }),
                span,
            });
        }
    }

    /// インスタンスのフィールド `owner.field` が `mut` 宣言か。`owner` がクラスなら、自分の宣言と**実装する trait の宣言**
    /// （`declared_field_type` と同じ範囲）、trait ならその宣言を見る。宣言が見つからなければ `None`。
    ///
    /// ⚠ 以前は書き込みの検査がクラス自身の表（`registry.field_is_mutable`）だけを引いたので、trait の `let` の
    ///   フィールドへの代入（`q.name = ..`・`self.name = ..`・`q.items.append(..)`）が通っていた（open_bugs.md #4）。
    /// ⚠ 2 つの trait が同じ名前を持つときの無修飾の名前は `None`（`AmbiguousTraitField` が知らせる）。
    /// ⚠ 組み込みの `Error` と組み込みの例外のフィールド（`e.message = ..`・`e.args = ..`）は `class_field_details` にだけ載っているので、
    ///   最後にそこを見る（どれも `let`。以前は見ておらず、書き換えが通っていた・open_bugs.md #31・2026-12-23 の利用者の決定）。
    pub(super) fn instance_field_mutable(&self, owner: &str, field: &str) -> Option<bool> {
        if let Some(m) = self.registry.field_is_mutable(owner, field) {
            return Some(m);
        }
        if self.ambiguous_trait_field(owner, field).is_some() {
            return None;
        }
        std::iter::once(owner)
            .chain(self.registry.class_bases(owner).unwrap_or(&[]).iter().map(String::as_str))
            .find_map(|t| self.registry.trait_field_details(t)?.get(field))
            .map(|(kind, _)| !matches!(kind, crate::ast::FieldKind::Let))
            .or_else(|| match self.collect_class_field_details(owner).get(field) {
                Some((crate::ast::FieldKind::Let, _)) => Some(false),
                _ => None,
            })
    }

    /// `enum` の `name` のメンバー名 → 型。関数・ブロックの中の `enum` は今のスコープから、最上位のものはレジストリから引く
    /// （open_bugs.md #136）。
    pub(super) fn enum_members(&self, name: &str) -> Option<&std::collections::HashMap<String, InferredType>> {
        self.state.local_enum(name).or_else(|| self.registry.enum_members(name))
    }

    /// `owner.member` が **`const` なメンバー**か（代入できないメンバー）。
    ///
    /// - クラスの `const`（`FieldKind::Const`・基底クラスの分も含む）
    /// - trait の `const`（クラスが実装する trait・trait 型の値）
    /// - enum のメンバー（`registry.enum_members`）。メンバーは値で、**暗黙に `const`**
    ///   （`implementation_plans/enum_member_type_plan.md` 5-1〜5-3）
    ///
    /// ⚠ enum のメンバーの `value` は `const` ではなく、メンバーごとの不変のフィールド（`let`）。
    pub(super) fn is_const_member(&self, owner: &str, member: &str) -> bool {
        if self.enum_members(owner).is_some_and(|m| m.contains_key(member)) {
            return true;
        }
        if self
            .collect_class_field_details(owner)
            .get(member)
            .is_some_and(|(kind, _)| matches!(kind, crate::ast::FieldKind::Const))
        {
            return true;
        }
        self.trait_has_const(owner, member, 0)
    }

    /// `name`（trait・クラス）自身か、その基底の trait が `member` を `const` として宣言しているか。
    /// ⚠ trait のフィールドはクラスの表（`class_field_details`）ではなく `trait_field_details` にある。
    fn trait_has_const(&self, name: &str, member: &str, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        if self
            .registry
            .trait_field_details(name)
            .and_then(|f| f.get(member))
            .is_some_and(|(kind, _)| matches!(kind, crate::ast::FieldKind::Const))
        {
            return true;
        }
        self.registry
            .class_bases(name)
            .unwrap_or(&[])
            .iter()
            .any(|b| self.trait_has_const(b, member, depth + 1))
    }
}

/// メンバーの持ち主（[`TypeChecker::member_owner`]）。
pub(super) enum MemberOwner {
    /// クラス・trait・enum（名前）。
    Class(String),
    /// モジュール。`members` はメンバーの名前（変数・関数・クラス…）、`vars` はグローバル変数の属性。
    Module { members: std::collections::HashSet<String>, vars: ModuleVars },
}

/// 書き込み先の経路の途中にある、書き換えられないもの（[`TypeChecker::readonly_on_path`]）。
pub(super) enum ReadOnly {
    /// `const`（クラス・trait の `const`・enum のメンバー・モジュールの `const`）。`owner.member`。
    Const { owner: String, member: String },
    /// 中身を書き換えられない変数（モジュールの `let`・取り込んだ名前）。`name` は `g.LL` の形。
    Immutable { name: String },
    /// インスタンスの `let` フィールド（`class_name.field_name`・embedded_let_plan.md D-1）。
    LetField { class_name: String, field_name: String },
}

impl ReadOnly {
    /// エラーに出す書き方。
    pub(super) fn shown(&self) -> String {
        match self {
            ReadOnly::Const { owner, member } => format!("{owner}.{member}"),
            ReadOnly::Immutable { name } => name.clone(),
            ReadOnly::LetField { class_name, field_name } => format!("{class_name}.{field_name}"),
        }
    }

    /// 経路の途中のこれを書き換えようとしたときのエラー。
    pub(super) fn modify_error(self) -> TypeErrorKind {
        match self {
            ReadOnly::Const { owner, member } => TypeErrorKind::Mutability(MutabilityError::ModifyConst { owner, member }),
            ReadOnly::Immutable { name } => TypeErrorKind::Mutability(MutabilityError::AssignToImmutable { name }),
            ReadOnly::LetField { class_name, field_name } => TypeErrorKind::Mutability(MutabilityError::ModifyLetField { class_name, field_name }),
        }
    }
}
