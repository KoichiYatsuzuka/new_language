// exec/exceptions_async.rs — 例外処理・非同期・イベントの実行: freeze / raise / try、async 代入、イベント購読・解除、外部イベントの排出。

use {
    crate::ast::{
        Expr,
        Stmt,
    },
    crate::token::Span,
    crate::interpreter::{
        ExecResult,
        Interpreter, RaisedError,
        StackFrame, Value, Var,
        RAISE_SENTINEL,
    },
};

impl Interpreter {
    /// `freeze name` 文を実行する: `let name = name` と**同じ結果**にする（python_builtins_plan.md のタスク 1-9）。
    ///
    /// 値の深いコピーを不変にし（`bind_copy` の `CopyFreeze`・`let` と同じ 1 実装）、変数をそのコピーへ束縛し直して
    /// 不変の変数に降格する。⚠ 以前はコピーせず**その場で**不変にしていたので、同じオブジェクトを
    /// 持つ相手（呼び出し側の `mut` の変数など）まで不変になり、`let` と結果が違っていた。
    /// ⚠ 関数の中の変数（VM の slot）はここを通らない。VM は `LoadLocal` + `StoreLocalCopyFreeze`
    ///   （`let x = <mut 変数>` と同じ命令）にする。ここへ来るのは最上位・モジュール本体・デバッガの変数。
    pub(crate) fn exec_freeze(&mut self, name: &str, span: &Span) -> Result<ExecResult, String> {
        let var = self
            .get_var(name)
            .ok_or_else(|| format!("{span}: NameError: '{name}' is not defined"))?;
        if !var.is_mutable() {
            return Err(format!(
                "{span}: TypeError: cannot freeze immutable variable '{name}'"
            ));
        }
        if var.is_closure_cell() {
            return Err(format!(
                "{span}: TypeError: cannot freeze '{name}' because it is captured by a closure"
            ));
        }
        // ⚠ 変数がまだ値を持っているので `bind_copy` の「誰とも共有していなければ写さない」には当たらない（必ず写す）。
        let frozen = self.bind_copy(crate::interpreter::BindCopy::CopyFreeze, var.get_value())?;
        self.assign_var(name, frozen)
            .map_err(|e| format!("{span}: {e}"))?;
        self.make_var_immutable(name);
        Ok(ExecResult::Normal)
    }

    /// `raise [exc]` 文を実行する。例外値を評価して `ExecResult::Raise` を返す。引数なしは再 raise。
    pub(crate) fn exec_raise(&mut self, exc: &Option<Expr>, span: &Span) -> Result<ExecResult, String> {
        if exc.is_none() {
            match &self.handled {
                Some(err) => {
                    let err = (**err).clone();
                    return Ok(ExecResult::Raise(err));
                }
                None => return Err("RuntimeError: no active exception to re-raise".to_string()),
            }
        }

        let exc_val = self.eval(exc.as_ref().unwrap())?;
        // 組み立ては 1 箇所（#77）。ここは**結果の返し方**だけを持つ。
        Ok(ExecResult::Raise(self.build_raised_error(exc_val, span)))
    }

    /// `raise <expr>` の値と位置から [`RaisedError`] を組む — **唯一の実装**（#77）。
    ///
    /// ① 例外インスタンスへ `file` / `line` / `col` / `code_context`（および `Error::` 修飾名）を
    /// 直接書き込み、② raise 地点の [`StackFrame`] を 1 つ持つ `RaisedError` を返す。
    ///
    /// ⚠⚠ **#77 以前は `exec_raise`（ツリーウォーク）と `vm_raise`（VM）に同じ 40 行が
    /// 書かれていた** — しかも `vm_raise` の doc は「`exec_raise` と同一意味論」と**明記**していた。
    /// **2 経路で違ってよいのは「組んだ結果をどう返すか」だけ**:
    /// `exec_raise` は `ExecResult::Raise` で返し、`vm_raise` は `current_exception` へ積んで
    /// `RAISE_SENTINEL` を返す。⇒ 組み立てはここに集約する（`*_evaled` 版とずれた実装を作らない）。
    fn build_raised_error(&self, exc_val: Value, span: &Span) -> RaisedError {
        // ⚠ 位置の文字列（ファイル名・前後の 5 行）は箇所ごとに 1 度だけ作り、共有する（speed_plan.md 2-28）。
        let (file, context) = self.raise_site_texts(span);

        if let Value::Instance(ref inst_rc) = exc_val {
            let cls = inst_rc.borrow().class().clone();
            let slots = cls.slots();
            let mut inst = inst_rc.borrow_mut();
            for (idxs, val) in [
                (&slots.file, &file),
                (&slots.line, &Value::Int(span.line as i64)),
                (&slots.col, &Value::Int(span.col as i64)),
                (&slots.code_context, &Value::Str(context.clone())),
            ] {
                for &idx in idxs {
                    if slots.exc_trusted {
                        inst.store_field_trusted(idx, val.clone(), false);
                    } else {
                        inst.store_field(idx, val.clone(), false);
                    }
                }
            }
        }

        let fn_name = self.current_call_name().unwrap_or("<module>").to_string();
        RaisedError {
            exception: exc_val,
            frames: vec![StackFrame {
                file: span.file.clone(),
                line: span.line,
                col: span.col,
                fn_name,
                context,
            }],
        }
    }

    // ── VM 例外サポート（vm/run.rs のハンドラスタックが使う。current_exception 等は
    //     interpreter モジュール private なのでここにヘルパを置く） ──

    /// VM: `raise expr`。`exec_raise`（bare でない側）と**同一意味論**
    /// — 組み立ては [`Self::build_raised_error`] に 1 本化してあるので、
    /// **その「同一」は仕様ではなく実装で保証されている**（#77）。
    ///
    /// フレーム付き `RaisedError` を `current_exception` に設定して `RAISE_SENTINEL` を返す
    /// （呼び出し側が Err で伝播）。⚠ **2 経路で違うのはこの 2 行だけ**。
    pub(crate) fn vm_raise(&mut self, exc_val: Value, span: &Span) -> String {
        self.current_exception = Some(self.build_raised_error(exc_val, span));
        RAISE_SENTINEL.to_string()
    }

    /// VM: bare `raise` と、どの `except` にも合わなかったとき・`finally` の後の送出し直し。今処理している例外があれば
    /// RAISE_SENTINEL、なければエラー文字列。
    ///
    /// ⚠ 以前は `current_exception`（最後に送出した例外）をそのまま使い、内側で別の例外を捕まえた後の `raise`・`finally` の後の
    ///   送出し直しが、その別の例外を送出していた（処理し終えた例外を、`except` の外の `raise` が送出し直してもいた。known_bugs.md #63）。
    pub(crate) fn vm_reraise(&mut self) -> String {
        match &self.handled {
            Some(r) => {
                self.current_exception = Some((**r).clone());
                RAISE_SENTINEL.to_string()
            }
            None => "RuntimeError: no active exception to re-raise".to_string(),
        }
    }

    /// VM・コンパイル済みコード: 例外の処理に入る。`err` が RAISE_SENTINEL なら `current_exception`、それ以外は内部エラーを
    /// RaisedError へ変換したものを「今処理している例外」にして、その値を返す（外側で処理していた例外は積んでおき、
    /// [`Self::vm_end_handling`] で戻す）。例外にできなければ `None`（＝伝播）。
    pub(crate) fn vm_begin_handling(&mut self, err: &str) -> Option<Value> {
        let raised = if err == RAISE_SENTINEL {
            self.current_exception.take()
        } else {
            self.make_internal_raised_error(err)
        }?;
        let v = raised.exception.clone();
        let outer = self.handled.replace(Box::new(raised));
        self.handling.push(outer);
        Some(v)
    }

    /// 例外の処理を抜ける: 外側で処理していた例外を戻す。
    pub(crate) fn vm_end_handling(&mut self) {
        // 積んだものは必ず 1 回だけ戻す（`vm_begin_handling` と対）ので、空のことは無い
        self.handled = self.handling.pop().flatten();
    }

    /// ジェネレータの中断: いちばん外の `n` 個（中断するフレームの中で入った分）の処理を外して返す。処理している例外も一緒に外し、
    /// 再開した側のものを戻す（CPython のジェネレータが自分の例外の状態を持つのと同じ）。
    pub(crate) fn vm_take_handling(&mut self, n: usize) -> Vec<Option<Box<RaisedError>>> {
        let mut taken = self.handling.split_off(self.handling.len().saturating_sub(n));
        // 先頭は「フレームのいちばん外の処理に入る前の例外」＝再開した側のもの。処理している例外と入れ替える
        if let Some(first) = taken.first_mut() {
            std::mem::swap(first, &mut self.handled);
        }
        taken
    }

    /// ジェネレータの再開: [`Self::vm_take_handling`] で外した処理を戻す。
    pub(crate) fn vm_put_handling(&mut self, mut taken: Vec<Option<Box<RaisedError>>>) {
        if let Some(first) = taken.first_mut() {
            std::mem::swap(first, &mut self.handled);
            self.handling.append(&mut taken);
        }
    }

    /// VM: `except TypeName` の型マッチ（`exc_matches` と同一）。
    ///
    /// 修飾名（`except m.Err:`・python_builtins_plan.md のタスク 4-3）は `x is m.Err` と同じ経路
    /// （`value_is_type`: モジュールの別名を引いて同じクラスか、修飾名の基底に載っているか）で見る。
    pub(crate) fn vm_exc_matches(&self, exc: &Value, type_name: &str) -> bool {
        // Python で定義した例外（CPython のオブジェクトのまま・pandas_import_plan.md の 2-1）: `except m.Err:` は `x is m.Err`
        // と同じ（CPython の `isinstance`）、`except ValueError:` / `except Exception:` は CPython の組み込みのクラスとの `isinstance`
        if let Value::PyObject(h) = exc {
            if type_name.contains('.') {
                return self.value_is_type(exc, type_name);
            }
            return crate::interpreter::py_interop::py_exception_is(h, type_name);
        }
        if let Value::Instance(inst_rc) = exc {
            // 修飾名（`except m.Err:`）も、引いた値がクラス・trait・protocol なら記述で照らす。⚠ 以前は `x is m.Err` と同じ名前の道で、
            // モジュールの trait（`except m.Retryable:`）はどの例外も捕まえなかった
            if type_name.contains('.') {
                return match self.qualified_except_target(type_name) {
                    Some(target) => inst_rc.borrow().class_desc().is_or_descends(target),
                    None => self.value_is_type(exc, type_name),
                };
            }
            // 名前を今の大域で引いたクラス・trait・protocol の記述と、例外のクラスの記述の先祖の並びで照らす（object_memory_plan.md
            // 3-20 の ⅳ・D-22）。⚠ 以前は名前で照らし（`ClassValue::is_a`）、自分の名前で一致したときだけ今の場所で引いたクラスと
            // 同じか見ていた（known_bugs.md #30）。基は名前のままだったので、モジュールが組み込みと同じ名前のクラス
            // （`class LookupError(Error)`）を定義すると、その `except LookupError:` が組み込みの `KeyError` を捕まえていた。
            let desc = inst_rc.borrow().class_desc();
            if let Some(target) = self.except_target(type_name) {
                return desc.is_or_descends(target);
            }
            // 名前がクラス・trait・protocol に束縛されていない（Python のクラスの名前など）: 今までどおり名前で照らす
            let class = inst_rc.borrow().class().clone();
            if !Self::exc_matches(&class, type_name) {
                return false;
            }
            if class.name == type_name && self.names_another_class(&class, type_name) {
                return class.bases.iter().any(|b| b == type_name);
            }
            true
        } else {
            false
        }
    }

    /// `except E` の `E`（修飾のない名前）を今の大域で引いた記述（クラス・trait・protocol・`object`）。ほかの値なら `None`。
    /// ⚠ 今の大域（`scopes[0]`）だけを引く（`names_another_class` と同じ理由: クラスとその `import` は最上位にしか書けない）。
    fn except_target(&self, name: &str) -> Option<crate::interpreter::ClassPtr> {
        self.scopes[0].get(name)?.with_value(|v| match v {
            Value::Class(c) => Some(c.desc),
            Value::Trait(t) | Value::Protocol(t) => Some(*t),
            Value::Type(t) if t == "object" => crate::interpreter::ClassPtr::builtin_by_index(0),
            _ => None,
        })
    }

    /// `except m.E` の `m.E`（修飾名）を引いた記述（クラス・trait・protocol）。ほかの値（Python のクラスなど）なら `None`。
    fn qualified_except_target(&self, name: &str) -> Option<crate::interpreter::ClassPtr> {
        match self.dotted_value(name)? {
            Value::Class(c) => Some(c.desc),
            Value::Trait(t) | Value::Protocol(t) => Some(t),
            _ => None,
        }
    }

    /// `target <- async->T: body` 文を実行する。`AsyncManager` にタスクを追加する。
    pub(crate) fn exec_async_assign(&mut self, target: &str, stmts: &[Stmt]) -> Result<ExecResult, String> {
        let mgr_val = self
            .get_var(target)
            .map(|v| v.get_value())
            .ok_or_else(|| format!("NameError: '{}' is not defined", target))?;
        crate::interpreter::async_mgr::ensure_attached(&mgr_val)?;

        let mgr_rc = match mgr_val {
            Value::AsyncManager(rc) => rc,
            other => {
                return Err(format!(
                    "TypeError: '<-' operator requires an AsyncManager, got '{}'",
                    self.type_name(&other)
                ))
            }
        };

        let env = crate::interpreter::async_mgr::capture_env(self);
        // #32: worker スレッドは `Interpreter::new()` を作るので、**親の設定を渡す責任がある**。
        // ⚠ `--vm` は #33 で無くなったが、型注釈（`annotations`）の引き継ぎは今も要る
        //    （渡し忘れるとゲートに穴が開く。実際に開いていた）。
        // 本体の AST は文字列リテラルの箱（`SharedText`）まで作り直して送る（ffi_value_exchange_plan.md 7-21）
        mgr_rc.borrow_mut().add_task(crate::template_subst::unshare_stmts(stmts), env);
        Ok(ExecResult::Normal)
    }

    /// VM の `AsyncSubmit` op 用（タスク #9）。VM フレームには `scopes` が無いため、frame から読み出した
    /// 捕捉ローカル `captured` を一時スコープに積んでから `capture_env` を呼び、ツリーウォークの
    /// `exec_async_assign` と**同一の env**（捕捉ローカル + グローバル・mutable/immutable の deep_clone 規則込み）
    /// を組んで AsyncManager にタスクを投入する。捕捉は本体が参照する slot に限定済み（未参照ローカルは載せない）。
    pub(crate) fn vm_async_submit(
        &mut self,
        mgr: Value,
        body: &[Stmt],
        captured: Vec<(String, Value, bool)>,
    ) -> Result<(), String> {
        crate::interpreter::async_mgr::ensure_attached(&mgr)?;
        let mgr_rc = match mgr {
            Value::AsyncManager(rc) => rc,
            other => {
                return Err(format!(
                    "TypeError: '<-' operator requires an AsyncManager, got '{}'",
                    self.type_name(&other)
                ))
            }
        };
        // 捕捉ローカルだけを可視にする一時スコープを積み、capture_env に globals と合成させる。
        // frame_floor を進めることで capture_env が「現関数ローカル = この一時スコープ」とみなす。
        let saved_floor = self.frame_floor;
        let saved_len = self.scopes.len();
        self.frame_floor = saved_len;
        self.push_scope();
        for (name, value, is_mut) in captured {
            self.declare_var(name, Var::new(value, is_mut));
        }
        let env = crate::interpreter::async_mgr::capture_env(self);
        self.scopes.truncate(saved_len);
        self.frame_floor = saved_floor;
        // 本体の AST は文字列リテラルの箱（`SharedText`）まで作り直して送る（7-21）
        mgr_rc.borrow_mut().add_task(crate::template_subst::unshare_stmts(body), env);
        Ok(())
    }

    // ---------------------------------------------------------------------------
    // External event queue draining (C#/Go bridge)
    // ---------------------------------------------------------------------------

    /// 外部イベントキュー（C#/Go ブリッジが ar_event_fire() で書き込んだもの）をすべて処理する。
    pub(crate) fn drain_external_events(&mut self) -> Result<(), String> {
        let events: Vec<crate::interpreter::event_loop::ExternalEvent> = {
            let mut guard = self.events.external_queue.lock().unwrap();
            guard.drain(..).collect()
        };
        for ev in events {
            let sig_rc = self.events.external_handlers.get(&ev.handler_id).cloned();
            if let Some(sig_rc) = sig_rc {
                // データは MessagePack でシリアライズされているが、現時点では str として渡す。
                let val = Value::str(String::from_utf8_lossy(&ev.data).into_owned());
                let handlers = sig_rc.borrow_mut().collect_handlers_for_emit();
                for (h, _) in handlers {
                    self.call_value_with_args(h, vec![val.clone()])?;
                }
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------------------
    // Event handler subscription / unsubscription
    // ---------------------------------------------------------------------------

    /// `source on handler` / `source once handler` — イベントハンドラを登録する。
    pub(crate) fn exec_event_subscribe(
        &mut self,
        source: &crate::ast::Expr,
        handler: &crate::ast::Expr,
        is_once: bool,
        is_async: bool,
    ) -> Result<ExecResult, String> {
        let source_val = self.eval(source)?;
        let handler_val = self.eval(handler)?;
        self.event_subscribe_evaled(source_val, handler_val, is_once, is_async)
    }

    /// 評価済みの source/handler で購読する（VM の `Op::EventSubscribe` 用・#27-c）。
    pub(crate) fn event_subscribe_evaled(
        &mut self,
        source_val: Value,
        handler_val: Value,
        is_once: bool,
        is_async: bool,
    ) -> Result<ExecResult, String> {
        crate::interpreter::async_mgr::ensure_attached(&source_val)?;
        match source_val {
            Value::Signal(sig_rc) => {
                sig_rc
                    .borrow_mut()
                    .subscribe(handler_val, is_once, is_async);
                Ok(ExecResult::Normal)
            }
            other => Err(format!(
                "TypeError: 'on'/'once' operator requires a Signal, got '{}'",
                self.type_name(&other)
            )),
        }
    }

    /// `source off handler` — ハンドラを解除する。
    pub(crate) fn exec_event_unsubscribe(
        &mut self,
        source: &crate::ast::Expr,
        handler: &crate::ast::Expr,
    ) -> Result<ExecResult, String> {
        let source_val = self.eval(source)?;
        let handler_val = self.eval(handler)?;
        self.event_unsubscribe_evaled(source_val, handler_val)
    }

    /// 評価済みの source/handler で解除する（VM の `Op::EventUnsubscribe` 用・#27-c）。
    pub(crate) fn event_unsubscribe_evaled(
        &mut self,
        source_val: Value,
        handler_val: Value,
    ) -> Result<ExecResult, String> {
        crate::interpreter::async_mgr::ensure_attached(&source_val)?;
        match source_val {
            Value::Signal(sig_rc) => {
                sig_rc.borrow_mut().unsubscribe_by_value(&handler_val);
                Ok(ExecResult::Normal)
            }
            other => Err(format!(
                "TypeError: 'off' operator requires a Signal, got '{}'",
                self.type_name(&other)
            )),
        }
    }

    // ---------------------------------------------------------------------------
    // Module loading
    // ---------------------------------------------------------------------------

}
