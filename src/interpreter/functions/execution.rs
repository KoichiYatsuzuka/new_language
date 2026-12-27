// functions/execution.rs — 関数・ジェネレータの実行: exec_fn_evaled / exec_fn / exec_generator。

use {
    std::rc::Rc,
    crate::ast::CallArg,
    crate::token::Span,
    crate::vm::run::EnterCall,
    crate::interpreter::value::check_owner,
    crate::interpreter::{
        CapturedVar, FnValue, GenBody, GeneratorFnValue, GeneratorState,
        Interpreter, StackFrame, Value,
        RAISE_SENTINEL,
    },
};

/// 呼び出し名のスタックで、生成コードの呼び出しを表す名前（[`Interpreter::call_from_compiled`]）。識別子にならない名前なので利用者の関数と重ならない。
pub(crate) const COMPILED_CALLER: &str = "<compiled>";

/// `__cast__[T]` を持つクラスか、利用者の `new_type` を 1 つでも定義したか。コンパイル済みの関数へ渡す引数を、変換しうるときだけ束縛し直すために見る（下げない）。
static CAST_METHODS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `__cast__[T]` を持つクラスか、利用者の `new_type` を定義した。
pub(crate) fn note_cast_method() {
    CAST_METHODS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// 束縛で変換しうるクラス（`__cast__[T]` を持つクラス・利用者の `new_type`）が 1 つでもあるか。
pub(crate) fn has_cast_methods() -> bool {
    CAST_METHODS.load(std::sync::atomic::Ordering::Relaxed)
}

impl Interpreter {
    /// 引数の配列の `Vec` を領域から取る（無ければ新しく作る・6-3）。
    #[inline]
    pub(crate) fn take_evaled_buf(&mut self) -> Vec<(Option<String>, Value, bool)> {
        self.evaled_pool.pop().unwrap_or_default()
    }

    /// 呼び終えた引数の配列を空にして領域へ戻す（6-3）。領域は呼び出しの深さ程度しか要らないので、多すぎる分は捨てる。
    #[inline]
    pub(crate) fn recycle_evaled(&mut self, mut v: Vec<(Option<String>, Value, bool)>) {
        v.clear();
        if self.evaled_pool.len() < 32 && v.capacity() <= 16 {
            self.evaled_pool.push(v);
        }
    }

    /// 生成コードのコールバック（関数の値・メソッド・コンストラクタ）から Arrow のコードを `f` で呼ぶ（object_memory_plan.md 4-2 の ⅲ）。
    /// 呼び出し名のスタックに [`COMPILED_CALLER`] を積んでおき、呼ばれた側が例外で抜けるとき `vm_call_failed` が呼んだ側の枠を足さない
    /// ようにする（呼んだ生成コードが位置の分かる自分の枠を足す・4-2 の ⅰ）。⚠ 以前は位置の無い `File "", in <今の VM の関数>` が
    /// 生成コードの枠の内側に入っていた。
    pub(crate) fn call_from_compiled<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let depth = self.call_stack.len();
        self.push_call_name(COMPILED_CALLER);
        let r = f(self);
        debug_assert_eq!(self.call_stack.len(), depth + 1, "the callee left the call-name stack balanced");
        self.pop_call_name();
        r
    }

    /// 呼び出し名スタックへ push する（#12）。汎用の経路の呼び出しとジェネレータの再開だけ（コールスタックの段は積まない・
    /// call_speed_plan.md 1-1）。今の段の数を添える（[`Self::current_call_name`]）。
    /// プールに空きバッファがあれば確保せず詰め直す。
    #[inline]
    fn push_call_name(&mut self, fn_name: &str) {
        let frames = self.vm_frames.len() as u32;
        match self.call_name_pool.pop() {
            Some(mut buf) => {
                buf.clear();
                buf.push_str(fn_name);
                self.call_stack.push((buf, frames));
            }
            None => self.call_stack.push((fn_name.to_string(), frames)),
        }
    }

    /// 呼び出し名スタックから pop し、バッファをプールへ返す（#12）。
    #[inline]
    fn pop_call_name(&mut self) {
        if let Some((buf, _)) = self.call_stack.pop() {
            self.call_name_pool.push(buf);
        }
    }

    /// いちばん内側の呼び出しの名前（トップレベルなら `None`）。名前のスタック（汎用の経路）とコールスタックの段の記録
    /// （呼ばれる側のチャンクの [`crate::vm::Chunk::fn_name`]）を合わせて読む（call_speed_plan.md 1-1）。
    /// どちらも積んだ逆の順にしか降ろさないので、名前を積んだ後に積んだ段（段の数が名前に添えた数より多い）があれば、その最上段が
    /// いちばん内側。
    pub(crate) fn current_call_name(&self) -> Option<&str> {
        let (named, frames_below) = match self.call_stack.last() {
            Some((n, f)) => (Some(n.as_str()), *f as usize),
            None => (None, 0),
        };
        match self.vm_frames.last() {
            Some(f) if self.vm_frames.len() > frames_below => Some(&f.callee.fn_name),
            _ => named,
        }
    }

    /// 呼び出しの深さ（デバッガのステップ判定）: 名前のスタックとコールスタックの段の和（呼び出し 1 回はどちらか一方にだけ
    /// 数える・call_speed_plan.md 1-1）。
    pub(crate) fn call_name_depth(&self) -> usize {
        self.call_stack.len() + self.vm_frames.len()
    }

    /// コンパイル済みの関数の呼び出しがエラー `e` で抜けたとき、呼んだ側の枠がまだ無ければ（`native_frame_due`）、呼んだ位置 `call_span` の
    /// 枠を足す（VM の関数の `vm_call_failed` と同じ枠）。足さなければ、呼んだフレームが抜けるときに文の先頭の位置で足される。
    #[cold]
    pub(crate) fn native_call_failed(&mut self, e: String, call_span: Option<&Span>) -> String {
        if e == RAISE_SENTINEL && call_span.is_some() && self.current_exception.is_some() && std::mem::take(&mut self.native_frame_due) {
            let frame = self.build_caller_frame(call_span);
            if let Some(raised) = self.current_exception.as_mut() {
                raised.frames.push(frame);
            }
        }
        e
    }

    /// 呼び出し元スタックフレーム（トレースバック用）を構築する。
    /// [`Self::current_call_name`] から呼び出し元名を、`call_span` から位置とコンテキスト行を取る。
    pub(crate) fn build_caller_frame(&self, call_span: Option<&Span>) -> StackFrame {
        let caller_name = self
            .current_call_name()
            .unwrap_or("<module>")
            .to_string();
        match call_span {
            Some(span) => StackFrame {
                file: span.file.clone(),
                line: span.line,
                col: span.col,
                fn_name: caller_name,
                context: self.raise_site_texts(span).1,
            },
            None => StackFrame {
                file: "".into(),
                line: 0,
                col: 0,
                fn_name: caller_name,
                context: "".into(),
            },
        }
    }

    /// fn_val に対応する VM Chunk を取得（なければコンパイルしてキャッシュ）。
    ///
    /// キャッシュは 2 段（#30）:
    /// 1. **定義サイト共有**（`fn_val.vm_chunk` = `ChunkFnDef::compiled`）。`Op::MakeFn` で
    ///    作られたクロージャはこちら。実体が何個できても**コンパイルは 1 回**。
    /// 2. **実体ごと**（`self.vm_chunks`・キー = `Rc::as_ptr`）。ツリーウォークの
    ///    `exec_fn_def` 由来やテンプレート実体化など、定義サイトの器を持たない関数用。
    ///    `Weak` 検証でアドレス再利用（テンプレート一時 fn_val）を弾く。
    ///
    /// ⚠ 1 は**注釈テーブルが同じときだけ**再利用する（REPL は入口ごとに差し替える）。
    /// 判定は `Rc::ptr_eq` 1 回なので、HashMap 引き + `Weak::upgrade` より軽い。
    fn get_or_compile_chunk(&mut self, fn_val: &Rc<FnValue>) -> Option<Rc<crate::vm::Chunk>> {
        if let Some(shared) = fn_val.vm_chunk.clone() {
            if let Some(hit) = shared.lookup(&self.annotations) {
                return hit;
            }
            let compiled = self.compile_fn_value(fn_val);
            shared.store(self.annotations.clone(), compiled.clone());
            return compiled;
        }
        let key = Rc::as_ptr(fn_val) as usize;
        match self.vm_chunks.get(&key) {
            Some((weak, cached)) if weak.upgrade().is_some() => cached.clone(),
            _ => {
                let compiled = self.compile_fn_value(fn_val);
                self.vm_chunks
                    .insert(key, (Rc::downgrade(fn_val), compiled.clone()));
                compiled
            }
        }
    }

    /// `fn_val` の本体をバイトコードへコンパイルする（キャッシュ判断は呼び出し側・#30）。
    ///
    /// 不変キャプチャの名前を渡す（#27-d）。コンパイラが末尾に slot を採番し、
    /// 呼び出し側が `chunk.captured_slots` を見て値を書き込む。
    /// 不変キャプチャは slot へ、**可変キャプチャはセルへ**（#27-d 段階 2b）。
    ///
    /// ⚠ 渡す名前の集合は `captured_env`（HashMap）の反復順に依存してはいけない。
    /// 依存しないのは `compile_fn` 側が `sort()` してから採番するため（そこが崩れると
    /// #30 の「実体間で Chunk を共有してよい」根拠も同時に崩れる）。
    /// 捕捉環境を（不変, 可変）の名前列へ分ける。
    ///
    /// ⚠ `fn` と `gen` の両方が使う（B13 段階 E）。分けて書くと片方だけ直す事故になる。
    /// ⚠ 名前の集合は `captured_env`（HashMap）の反復順に依存してはいけない
    ///   —— 依存しないのは `compile_fn` 側が `sort()` してから採番するため。
    /// ⚠ 関数が自分で宣言する名前（仮引数・本体の宣言）は渡さない。表にあるのは、既定値の式が外側の同じ名前を読むからで
    ///   （open_bugs.md #14・`fn_free_names`）、本体はその名前を自分のものとして読む（枠を作ると `capture-slot-conflict`）。
    fn split_captures(
        env: &std::collections::HashMap<String, CapturedVar>,
        params: &[crate::ast::Param],
        body: &[crate::ast::Stmt],
    ) -> (Vec<String>, Vec<String>) {
        let mut captures: Vec<String> = Vec::new();
        let mut mut_captures: Vec<String> = Vec::new();
        let own = if params.iter().any(|p| p.default.is_some()) {
            crate::interpreter::fn_own_names(params, body)
        } else {
            Default::default()
        };
        for (n, c) in env {
            if own.contains(n) {
                continue;
            }
            match c {
                // 自分・組の相手（3-3）も不変の捕捉として枠を持つ。値は呼び出すときに書く（`bind_captures`）。
                CapturedVar::Immutable(_) | CapturedVar::SelfFn | CapturedVar::Sibling(_) => captures.push(n.clone()),
                CapturedVar::Mutable(_) => mut_captures.push(n.clone()),
            }
        }
        (captures, mut_captures)
    }

    fn compile_fn_value(&mut self, fn_val: &Rc<FnValue>) -> Option<Rc<crate::vm::Chunk>> {
        let (captures, mut_captures) = Self::split_captures(&fn_val.captured_env, &fn_val.params, &fn_val.body);
        let compiled = crate::vm::compile_fn(
            &fn_val.params,
            &fn_val.body,
            self.annotations.clone(),
            &captures,
            &mut_captures,
        )
        .map(|mut c| {
            c.readonly_name = self.readonly_fns.contains(&fn_val.name);
            c.confined_writer_name = self.readonly_fns.is_confined_writer(&fn_val.name);
            // 仮引数ごとの束縛の形（`Chunk::param_plain` / `param_float`・speed_plan.md 3-10）
            for (k, p) in fn_val.params.iter().enumerate().take(32) {
                let ann = p.type_ann.as_deref().map(|a| crate::ast::c_abi_base_type(a).unwrap_or(a));
                if ann == Some("float") {
                    c.param_float |= 1 << k;
                }
                if !p.variadic && (p.mutable || matches!(ann, Some("int" | "float" | "bool" | "str"))) {
                    c.param_plain |= 1 << k;
                }
            }
            let ret = fn_val.return_type.as_deref().map(|a| crate::ast::c_abi_base_type(a).unwrap_or(a));
            c.ret_float = ret == Some("float");
            c.fn_name = fn_val.name.clone();
            // 入れ子の関数の `__qualname__`（`outer.<locals>.inner`・タスク 1-14）。
            let outer = match &fn_val.qualname {
                Some(q) => q.to_string(),
                None => fn_val.name.clone(),
            };
            c.set_nested_qualnames(&outer);
            Rc::new(c)
        });
        if crate::interpreter::tw_stats::enabled() {
            crate::interpreter::tw_stats::record_compile("fn", compiled.is_some());
        }
        compiled
    }

    /// ジェネレータ本体に対応する VM Chunk を取得（なければコンパイルしてキャッシュ, タスク #8）。
    /// `get_or_compile_chunk` の `GeneratorFnValue` 版。`Weak` でアドレス再利用を弾く。
    #[cfg(feature = "vm")]
    fn get_or_compile_gen_chunk(
        &mut self,
        gen_fn: &Rc<GeneratorFnValue>,
    ) -> Option<Rc<crate::vm::Chunk>> {
        let key = Rc::as_ptr(gen_fn) as usize;
        match self.vm_gen_chunks.get(&key) {
            Some((weak, cached)) if weak.upgrade().is_some() => cached.clone(),
            _ => {
                // ⚠ 捕捉を関数と**同じ形**で渡す（B13 段階 E）。以前は `&[]` 固定で、
                //   捕捉を持つジェネレータは `VmForceError` で落ちていた（実測）。
                //   名前の集合は `captured_env`（HashMap）の反復順に依存してはいけない
                //   —— `compile_fn` 側が `sort()` してから採番する。
                let (captures, mut_captures) = Self::split_captures(&gen_fn.captured_env, &gen_fn.params, &gen_fn.body);
                let compiled = crate::vm::compile_fn(
                    &gen_fn.params,
                    &gen_fn.body,
                    self.annotations.clone(),
                    &captures,
                    &mut_captures,
                )
                .map(|mut c| {
                    // 入れ子の関数の `__qualname__`（`compile_fn_value` と同じ・タスク 1-14）。
                    c.set_nested_qualnames(gen_fn.qualname.as_deref().unwrap_or(&gen_fn.name));
                    Rc::new(c)
                });
                if crate::interpreter::tw_stats::enabled() {
                    crate::interpreter::tw_stats::record_compile("gen", compiled.is_some());
                }
                self.vm_gen_chunks
                    .insert(key, (Rc::downgrade(gen_fn), compiled.clone()));
                compiled
            }
        }
    }

    /// 中断中の本体を **1 回だけ進める**（`gen_next` / `gen_close` の共通部）。
    ///
    /// `yield` した値を返し（本体が次に進める状態で `prod` に戻る）、本体が最後まで走ったら `None`。`throw` なら中断点へ `GeneratorExit` を
    /// 投げ込む（`close()` 用・B13 段階 D）。
    ///
    /// ⚠⚠ **呼び出しスタックへの push と入口のクラスの文脈の張り直しはここ 1 箇所**。
    /// ジェネレータ本体は「呼び出し」を経ずに走るので、積まないとデバッガの
    /// `StepOut { target }`（`call_name_depth()` が下がったら止まる）が**本体を呼び出し元と
    /// 同じ深さだと誤認**し、step out がジェネレータの中で止まる
    /// （`dbg_generator` の golden が差分を出して見つかった）。
    /// ⚠ 二重に書くと片方だけ直す事故になるので、必ずここを通すこと。
    fn resume_producer(
        &mut self,
        prod: &mut crate::interpreter::GenProducer,
        throw: bool,
    ) -> Result<Option<Value>, String> {
        // 名前は写さずに積み、降ろすときに戻す（speed_plan.md 3-7。再開している間 `prod` の名前を読む所は無い）
        self.call_stack.push((std::mem::take(&mut prod.name), self.vm_frames.len() as u32));
        // ジェネレータメソッドのアクセス制御・Self 依存ディスパッチのため張り直す。
        let prev_class = self.enter_class(prod.self_class.clone());
        // 本体は定義したモジュールの大域で走らせる（`FnValue::globals` と同じ・名前空間の分離）。
        let prev_globals = self.switch_globals(prod.globals);
        let outcome = match &mut prod.body {
            #[cfg(feature = "vm")]
            GenBody::Vm { chunk, buf, frame } => {
                use crate::vm::run::{resume_frame, resume_frame_throwing, Frame, RunOutcome};
                let chunk = chunk.clone();
                let at = std::mem::replace(frame, Frame { ip: 0, handlers: Vec::new(), cells: Vec::new(), handling: Vec::new() });
                let outcome = match throw {
                    true => resume_frame_throwing(self, &chunk, buf, 0, at, "GeneratorExit: generator is being closed"),
                    false => resume_frame(self, &chunk, buf, 0, at).map_err(|e| self.gen_body_failed(e)),
                };
                outcome.map(|o| match o {
                    RunOutcome::Suspended(v, f) => {
                        *frame = f;
                        Some(v)
                    }
                    RunOutcome::Done(_) => None,
                })
            }
            #[cfg(feature = "native")]
            GenBody::Native(g) => g.step(self, throw),
        };
        self.switch_globals(prev_globals);
        self.leave_class(prev_class);
        if let Some((name, _)) = self.call_stack.pop() {
            prod.name = name;
        }
        outcome
    }

    /// VM のジェネレータの本体がエラー `e` で止まったとき、トレースバックに本体の枠を足し、進めた側（`for`・`next(..)`）の枠がまだ無いと
    /// 知らせる（機械語のジェネレータ・関数と同じ・`native_frame_due`）。
    /// ⚠ 以前は本体の枠が無く、進めた側の文の位置だけが出た。`raise` で止まったときは、逆に進めた側の枠が無かった（open_bugs.md #170）。
    #[cfg(feature = "vm")]
    #[cold]
    fn gen_body_failed(&mut self, e: String) -> String {
        let name = self.current_call_name().unwrap_or_default().to_string();
        let e = self.raised_in(e, &name);
        self.native_frame_due = e == RAISE_SENTINEL;
        e
    }

    /// バインド済みのジェネレータ本体から `Value::Generator` を**作るだけ**。
    ///
    /// ⚠⚠ **本体は 1 行も走らせない**（bug_fix.md B13）。以前はここで最後まで実行して
    /// 全 `yield` 値を `Vec` に集めていた（先行評価）ので、**無限ジェネレータがハング**し、
    /// 副作用も消費前に全部起きていた。今は CPython と同じくフレームだけ作る。
    ///
    /// ⚠ `chunk` を `Rc` で受けるのは、中断中のジェネレータが**本体を持ち続ける**ため。
    /// ジェネレータから次の値を 1 つ取り出す（bug_fix.md B13）。`Ok(None)` は枯渇。
    ///
    /// 実態は「**既に手元にある値の列** ＋ **追加を生成する関数**」:
    /// `values` が残っていればそれを返し（`range` / `zip` / list のイテレータ等）、
    /// 尽きたら `producer` を**次の `yield` まで 1 回だけ進める**。
    ///
    /// ⚠⚠ **借用を握ったまま本体を走らせないこと。**
    /// `Op::ForIter` の高速パスは `state.borrow_mut()` を握ったまま値を取っていたので、
    /// その中で再開すると `RefCell already mutably borrowed` で**プロセスごと落ちる**
    /// （B10 で潰した失敗モードへの逆戻り）。この関数は `producer` を `take()` して
    /// 借用を落としてから走らせる。回帰網は `generator_reentrancy.ar` の B。
    ///
    /// ⚠ 取り出した値は**保持しない**（一度限り・メモリ一定。B13 の決定 4）。
    pub(crate) fn gen_next(
        &mut self,
        state: &crate::interpreter::value::GenRef,
    ) -> Result<Option<Value>, String> {
        // 共有中のジェネレータは持ち主のスレッドだけが進める（利用者の決定 2026-12-05・object_memory_plan.md 2-10 の ⅳ）
        check_owner(state, "generator")?;
        let mut prod = {
            let mut s = state.borrow_mut();
            if s.poisoned {
                // 中断中のジェネレータを深くコピーしたもの（`async` 提出など）。
                return Err("ValueError: cannot copy a suspended generator".to_string());
            }
            if let Some(v) = s.take_ready() {
                return Ok(Some(v.clone()));
            }
            if s.running {
                // CPython の `ValueError: generator already executing` 相当。
                return Err("ValueError: generator is already executing".to_string());
            }
            // CPython の反復子（2-4）: 取り出しのたびに 1 つ。⚠ 借用を落としてから CPython を呼ぶ（`__next__` の中から
            //   Arrow へ戻りうる・2-5）。
            if let Some(it) = s.py_iter.take() {
                s.running = true;
                drop(s);
                return self.py_iter_step(state, it);
            }
            // `__next__` を持つ Arrow のインスタンス（#46）: 取り出しのたびに `__next__()`。⚠ 借用を落としてから呼ぶ
            if let Some(obj) = s.obj_iter.take() {
                s.running = true;
                drop(s);
                return self.obj_iter_step(state, obj);
            }
            // `enumerate` / `zip`（3-7）: 組を作る（`for a, b in ..` は組を作らずに `gen_next_pair` を直接呼ぶ）
            if s.pairs.is_some() {
                drop(s);
                let mut pair = Vec::with_capacity(2);
                return Ok(match self.gen_next_pair(state, &mut pair)? {
                    Some(true) => Some(Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(pair)))),
                    _ => None,
                });
            }
            // `map` / `filter` など（full_compile_plan.md 6-1）。⚠ 借用を落としてから利用者の関数を呼ぶ
            if let Some(lazy) = s.lazy.take() {
                s.running = true;
                drop(s);
                return self.lazy_iter_step(state, lazy);
            }
            match s.producer.take() {
                Some(p) => {
                    s.running = true;
                    p
                }
                None => return Ok(None), // 枯渇（実体化済みもここ）
            }
        }; // ⚠ ここで借用が落ちる。以降は本体を走らせるので握っていてはいけない。

        // ⚠⚠ **呼び出しスタックへ積む**（bug_fix.md B13）。
        //    ジェネレータ本体は「呼び出し」を経ずに走るので、積まないと
        //    デバッガの `StepOut { target }`（`call_name_depth()` が下がったら止まる）が
        //    **本体を呼び出し元と同じ深さだと誤認**し、step out がジェネレータの中で止まる。
        //    実際に `dbg_generator` の golden が差分を出して見つかった。
        //    ⚠ トレースバックにもジェネレータ名が出るようになる。
        let outcome = self.resume_producer(&mut prod, false);

        let mut s = state.borrow_mut();
        s.running = false;
        match outcome {
            Ok(Some(v)) => {
                s.producer = Some(prod);
                Ok(Some(v))
            }
            // 本体が最後まで走った / エラー: 以後は枯渇（`producer` を戻さない）。
            // ⚠ この経路で `finally` が走る（本体が最後まで行くので自然に）。
            done => done,
        }
    }

    /// 2 つの値の組を作る反復子（[`GeneratorState::pairs`]・speed_plan.md 3-7）なら 1 つ進め、2 つの値を `out` の後ろへ順に足して
    /// `Some(true)`、尽きたら `Some(false)`（何も足さない）。ほかの反復子・先に渡す値がある・実行中・写したものは、何もせずに
    /// `None`（呼ぶ側が [`Self::gen_next`] で進める。エラーもそちらが出す）。
    ///
    /// エラーが起きたら反復子は尽きる（ジェネレータの本体がエラーで終わったときと同じ）。
    pub(crate) fn gen_next_pair(
        &mut self,
        state: &crate::interpreter::value::GenRef,
        out: &mut Vec<Value>,
    ) -> Result<Option<bool>, String> {
        // ほかのスレッドが持ち主なら何もしない（`gen_next` がエラーにする・2-10 の ⅳ）
        if check_owner(state, "generator").is_err() {
            return Ok(None);
        }
        let mut source = {
            let mut s = state.borrow_mut();
            if s.poisoned || s.running || s.index < s.values.len() {
                return Ok(None);
            }
            // 手元に並んでいる値を取るだけなら、借りたまま進める（利用者のコードは走らない）
            if s.pairs.as_mut().is_some_and(|p| p.step_ready(out)) {
                return Ok(Some(true));
            }
            match s.pairs.take() {
                Some(p) => {
                    s.running = true;
                    p
                }
                None => return Ok(None),
            }
        }; // ⚠ 借用を落としてから元の反復子を進める（`gen_next` と同じ理由）
        // 元の反復子も `enumerate` なら入れ子に Rust の関数を呼ぶので、呼び出しの深さを数える（止めないとスタックが溢れる）
        let stepped = crate::vm::run::enter_depth(self).and_then(|()| {
            let r = self.step_pair(&mut source, out);
            self.call_depth -= 1;
            r
        });
        let mut s = state.borrow_mut();
        s.running = false;
        if let Ok(true) = stepped {
            s.pairs = Some(source);
        }
        stepped.map(Some)
    }

    /// [`Self::gen_next_pair`] の本体: `source` を 1 つ進める。
    fn step_pair(&mut self, source: &mut crate::interpreter::PairSource, out: &mut Vec<Value>) -> Result<bool, String> {
        use crate::interpreter::PairSource;
        match source {
            PairSource::Enumerate { source, next } => {
                let Some(x) = self.gen_next(source)? else { return Ok(false) };
                out.push(Value::Int(*next));
                out.push(x);
                *next = next.wrapping_add(1);
            }
            PairSource::Zip { first, second } => {
                let Some(x) = self.gen_next(first)? else { return Ok(false) };
                let y = match self.gen_next(second) {
                    Ok(Some(y)) => y,
                    Ok(None) => return Ok(false),
                    // 2 つ目の列が `StopIteration` を出したら終わり（`next(second)` を受け止めるのと同じ）
                    Err(e) if self.is_stop_iteration(&e) => return Ok(false),
                    Err(e) => return Err(e),
                };
                out.push(x);
                out.push(y);
            }
            // いつも手元に並んでいる（`step_ready`）ので、ここへ来るのは尽きたとき
            PairSource::Items { .. } => return Ok(source.step_ready(out)),
        }
        Ok(true)
    }

    /// 組み込みの遅延の反復子を 1 つ進める（[`GeneratorState::lazy`]・full_compile_plan.md 6-1）。尽きるかエラーになれば手放す
    /// （ジェネレータの本体がエラーで終わったときと同じ）。
    fn lazy_iter_step(
        &mut self,
        state: &crate::interpreter::value::GenRef,
        mut source: Box<crate::interpreter::LazySource>,
    ) -> Result<Option<Value>, String> {
        // 元の反復子も `map` なら入れ子に Rust の関数を呼ぶので、呼び出しの深さを数える（止めないとスタックが溢れる）
        let stepped = crate::vm::run::enter_depth(self).and_then(|()| {
            let r = self.step_lazy(&mut source);
            self.call_depth -= 1;
            r
        });
        let mut s = state.borrow_mut();
        s.running = false;
        if let Ok(Some(_)) = stepped {
            s.lazy = Some(source);
        }
        stepped
    }

    /// [`Self::lazy_iter_step`] の本体: `source` の次の値（尽きたら `None`）。
    ///
    /// 取り出した要素は、利用者が `mut` の変数を渡したときと同じに渡す（`let` の仮引数は写しを受ける・`mut` の仮引数は要素そのもの）。
    fn step_lazy(&mut self, source: &mut crate::interpreter::LazySource) -> Result<Option<Value>, String> {
        use crate::interpreter::LazySource as L;
        match source {
            L::Map { f, source } => match self.gen_next(source)? {
                Some(x) => self.call_for_lazy(f, vec![x]).map(Some),
                None => Ok(None),
            },
            L::MapMany { f, sources } => match self.next_of_each(sources)? {
                Some(row) => self.call_for_lazy(f, row).map(Some),
                None => Ok(None),
            },
            L::Filter { f, source } => {
                while let Some(x) = self.gen_next(source)? {
                    let keep = match f {
                        Some(f) => {
                            let r = self.call_for_lazy(f, vec![x.clone()])?;
                            self.eval_truthy(&r)?
                        }
                        None => self.eval_truthy(&x)?,
                    };
                    if keep {
                        return Ok(Some(x));
                    }
                }
                Ok(None)
            }
            L::CallUntil { f, sentinel } => {
                let v = self.call_for_lazy(f, Vec::new())?;
                let differs = self.apply_binop_dyn(&crate::ast::BinOp::NotEq, v.clone(), sentinel.clone())?;
                Ok(self.eval_truthy(&differs)?.then_some(v))
            }
            L::Zip { sources } => Ok(self
                .next_of_each(sources)?
                .map(|row| Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(row))))),
            L::FileLines { file } => {
                let line = self.eval_method_call_evaled(file.clone(), "readline", vec![])?;
                match &line {
                    Value::Str(s) if s.is_empty() => Ok(None),
                    Value::Bytes(b) if b.is_empty() => Ok(None),
                    Value::Str(_) | Value::Bytes(_) => Ok(Some(line)),
                    other => Err(format!("TypeError: readline() should have returned str or bytes, not {}", self.type_name(other))),
                }
            }
        }
    }

    /// 反復子 `sources` を前から順に 1 つずつ進めた値。どれかが尽きる（`StopIteration` を出すのも同じ）とそこで `None`（それより後ろは
    /// 進めない・CPython の `zip` と同じ）。列が無ければ `None`。
    fn next_of_each(&mut self, sources: &[crate::interpreter::value::GenRef]) -> Result<Option<Vec<Value>>, String> {
        let mut row = Vec::with_capacity(sources.len());
        for source in sources {
            match self.gen_next(source) {
                Ok(Some(v)) => row.push(v),
                Ok(None) => return Ok(None),
                Err(e) if self.is_stop_iteration(&e) => return Ok(None),
                Err(e) => return Err(e),
            }
        }
        Ok((!row.is_empty()).then_some(row))
    }

    /// 遅延の反復子が、渡された関数 `f` を位置引数 `args` で呼ぶ。
    fn call_for_lazy(&mut self, f: &Value, args: Vec<Value>) -> Result<Value, String> {
        let name = match f {
            Value::Function(v) => v.name.clone(),
            _ => "f".to_string(),
        };
        let evaled: Vec<_> = args.into_iter().map(|v| (None, v, true)).collect();
        self.check_arg_types(f, &evaled)?;
        self.call_value_evaled(f.clone(), evaled, &name, None, 0)
    }

    /// CPython の反復子を 1 つ進める（[`GeneratorState::py_iter`]・2-4）。尽きたら反復子を離す。`__next__` が投げたら
    /// 反復子は残す（CPython と同じく、もう一度取り出せば反復子が答える）。
    fn py_iter_step(
        &mut self,
        state: &crate::interpreter::value::GenRef,
        it: crate::interpreter::PyObjHandle,
    ) -> Result<Option<Value>, String> {
        let r = crate::interpreter::py_interop::py_iter_next(&it);
        let check = {
            let mut s = state.borrow_mut();
            s.running = false;
            match r {
                Ok(None) => return Ok(None),
                Err(e) => {
                    s.py_iter = Some(it);
                    return Err(e);
                }
                Ok(Some(_)) => {
                    s.py_iter = Some(it);
                    s.py_check.clone()
                }
            }
        };
        let item = r?.expect("a value was taken above");
        // 宣言の型と照合する（2-12）。⚠ 借用を落としてから（照合のエラーは例外を作る）
        match check {
            Some(ty) => self.check_python_read(item, &ty).map(Some),
            None => Ok(Some(item)),
        }
    }

    /// `__next__` を持つ Arrow のインスタンスを 1 つ進める（[`GeneratorState::obj_iter`]・open_bugs.md の #46）。`StopIteration`
    /// （`EndOfIteration` を含む）で尽き、インスタンスを離す。ほかのエラーならインスタンスを残す（[`Self::py_iter_step`] と同じ）。
    fn obj_iter_step(
        &mut self,
        state: &crate::interpreter::value::GenRef,
        obj: Value,
    ) -> Result<Option<Value>, String> {
        let r = self.eval_method_call_evaled(obj.clone(), "__next__", vec![]);
        let r = match r {
            Ok(v) => Ok(Some(v)),
            Err(e) if self.is_stop_iteration(&e) => Ok(None),
            Err(e) => Err(e),
        };
        let mut s = state.borrow_mut();
        s.running = false;
        if !matches!(r, Ok(None)) {
            s.obj_iter = Some(obj);
        }
        r
    }

    /// 中断中のジェネレータを閉じる（bug_fix.md B13 段階 D）。
    ///
    /// 中断点へ `GeneratorExit` を投げ込むので、囲む `try` があれば **`finally` が走る**。
    /// 既に枯渇している／実体化済みのジェネレータに対しては何もしない。
    ///
    /// ⚠ `close()` の途中で `yield` したら CPython と同じく `RuntimeError`。
    /// ⚠⚠ **`Drop` からは呼ばない。** Rust の `Drop` は `&mut Interpreter` を持てず、
    /// エラーも返せず、VM が借用中に再入する危険がある。⇒ 明示 `close()` と
    /// プログラム終了時のスイープでだけ走らせる（B13 の決定 3）。
    pub(crate) fn gen_close(&mut self, state: &crate::interpreter::value::GenRef) -> Result<(), String> {
        check_owner(state, "generator")?;
        let mut prod = {
            let mut s = state.borrow_mut();
            if s.running {
                return Err("ValueError: generator is already executing".to_string());
            }
            // 実体化済みの残りも捨てる（閉じたら枯渇）。CPython の反復子は参照を離す（最後の参照なら CPython が
            // 生成器を閉じる・2-4）。
            s.values.clear();
            s.index = 0;
            s.py_iter = None;
            s.pairs = None;
            s.lazy = None;
            s.obj_iter = None;
            match s.producer.take() {
                Some(p) => {
                    s.running = true;
                    p
                }
                None => return Ok(()), // 既に枯渇 / 実体化済み
            }
        }; // ⚠ 借用を落としてから走らせる（`gen_next` と同じ理由）

        let outcome = self.resume_producer(&mut prod, true);
        state.borrow_mut().running = false;

        match outcome {
            Ok(None) => Ok(()),
            // ⚠ `finally` の中で `yield` した等。CPython の RuntimeError と同じ趣旨。
            Ok(Some(_)) => {
                Err("RuntimeError: generator ignored GeneratorExit".to_string())
            }
            // 投げ込んだ `GeneratorExit` がそのまま抜けてくるのは**正常**なので飲む。
            //
            // ⚠⚠ **文字列で見てはいけない。** `try` を抱えていると `finally` のあとの
            //    再送出は `RAISE_SENTINEL` で来て、実体は `current_exception` にある。
            //    実際、最初は `e.starts_with("GeneratorExit")` で書いて
            //    **`try/finally` 付きの close だけ GeneratorExit が外へ漏れた**（実測）。
            Err(e) => {
                let is_exit = if e == crate::interpreter::RAISE_SENTINEL {
                    match self.take_current_exception() {
                        Some(exc) => {
                            let hit = matches!(
                                &exc.exception,
                                Value::Instance(i) if i.borrow().class().name == "GeneratorExit"
                            );
                            if !hit {
                                // 別の例外はそのまま伝播させるので戻す。
                                self.current_exception = Some(exc);
                            }
                            hit
                        }
                        None => false,
                    }
                } else {
                    e.starts_with("GeneratorExit")
                };
                if !is_exit {
                    return Err(e);
                }
                // 飲んだ例外の、呼んだ側の枠は足さない（機械語の本体から来たとき）
                self.native_frame_due = false;
                Ok(())
            }
        }
    }

    #[cfg(feature = "vm")]
    fn make_vm_generator(
        &mut self,
        gen_fn: &Rc<GeneratorFnValue>,
        chunk: std::rc::Rc<crate::vm::Chunk>,
        bindings: Vec<(String, Value, bool, bool)>,
        self_val: &Option<Value>,
    ) -> Result<Value, String> {
        // 自前のバッファにローカルを確保し、バインディングを slot へ詰める（self は slot 0）。
        // ⚠⚠ 共有スタックは使えない。中断中もオペランドスタックを保持するので、
        //    共有側に置くと次に誰かが走った瞬間に領域が再利用されて値が壊れる。
        let mut buf: Vec<Value> = vec![Value::None; chunk.n_locals];
        for (i, (_, val, _, _)) in bindings.into_iter().enumerate() {
            if i < chunk.n_locals {
                buf[i] = val;
            }
        }
        // 不変キャプチャは slot へ書き込む（`bind_captures` と同じ位置づけ・B13 段階 E）。
        // ⚠ 値は clone するだけでよい。`Immutable` は生成時に deep_copy 済み。
        for (cname, slot) in &chunk.captured_slots {
            let v = match gen_fn.captured_env.get(cname) {
                Some(CapturedVar::Immutable(v)) => v.clone(),
                // 自分（自己再帰する入れ子の `gen`）・組の相手（name_scope_plan.md の 3-3）。
                Some(CapturedVar::SelfFn) => Value::GeneratorFn(crate::interpreter::PtRef::new(gen_fn.clone())),
                Some(CapturedVar::Sibling(j)) => match &gen_fn.group {
                    Some(g) => g.member_value(*j),
                    None => continue,
                },
                _ => continue,
            };
            let idx = *slot as usize;
            if idx < buf.len() {
                buf[idx] = v;
            }
        }
        // 可変キャプチャは**セルを共有**する（外側との書き戻りが保たれる）。
        let frame = crate::vm::run::Frame::new(&chunk, Some(&gen_fn.captured_env));
        Ok(self.new_generator(gen_fn, self_val, GenBody::Vm { chunk, buf, frame }))
    }

    /// まだ始めていない本体 `body` のジェネレータを作り、生きているジェネレータの表に足す。
    fn new_generator(&mut self, gen_fn: &GeneratorFnValue, self_val: &Option<Value>, body: GenBody) -> Value {
        // ジェネレータメソッド: 再開のたび入口のクラスの文脈を張り直すために覚えておく
        // （アクセス制御・Self 依存ディスパッチのため）。
        // ⚠ メソッドの中で作った入れ子の `gen` は、定義したときのクラスの文脈で走る（10-6）。
        let self_class = match self_val {
            Some(Value::Instance(inst_rc)) => Some(inst_rc.borrow().class().clone()),
            _ => gen_fn.owner_class.clone(),
        };
        let link = Rc::new(std::cell::Cell::new(0));
        let rc = crate::interpreter::value::GenRef::from_data(GeneratorState {
            producer: Some(Box::new(crate::interpreter::GenProducer {
                globals: gen_fn.globals,
                name: gen_fn.name.clone(),
                body,
                self_class,
                link: crate::interpreter::value::GenLink(link.clone()),
            })),
            ..GeneratorState::materialized(Vec::new())
        });
        link.set(rc.addr());
        // ⚠ プログラム終了時に `finally` を走らせるため登録する（B13 段階 D）。
        //   行はポインタだけを持つので寿命は延びない（本体を捨てると 0 になる・`GenLink`）。⚠ 伸長する前に空の行を掃いて、
        //   ジェネレータを大量に作るプログラムで表が無限に伸びないようにする。
        if self.live_generators.len() == self.live_generators.capacity() {
            self.live_generators.retain(|w| w.get() != 0);
        }
        self.live_generators.push(link);
        Value::Generator(rc)
    }

    /// バインド済みバッファで VM Chunk を実行し、戻り値／例外フレームを組み立てる（fast/general 共通）。
    /// `buf[base..base+n_locals]` にパラメータが束縛済み。入口のクラスの文脈（`enter_class`）を一時設定する。
    // 引数が多いのは VM フレームの起動に要る素材がそのまま並んでいるから
    // （chunk・バッファ・base・self・表示名・呼び出し位置・捕捉環境・クラスの文脈）。
    #[allow(clippy::too_many_arguments)]
    fn run_vm_method(
        &mut self,
        chunk: &crate::vm::Chunk,
        mut buf: Vec<Value>,
        base: usize,
        self_val: &Option<Value>,
        call_span: Option<Span>,
        // クロージャの捕捉環境（#27-d 段階 2b）。可変キャプチャのセルを共有するために渡す。
        captured_env: Option<&std::collections::HashMap<String, CapturedVar>>,
        // `self` の無い呼び出しのクラスの文脈（10-6・`exec_fn_evaled` が決める）。
        owner: Option<Rc<crate::interpreter::ClassValue>>,
    ) -> Result<Value, String> {
        let prev_class = self.vm_enter_class(self_val, owner);
        self.push_call_name(&chunk.fn_name);
        let result = crate::vm::run(self, chunk, &mut buf, base, captured_env);
        self.pop_call_name();
        self.leave_class(prev_class);
        buf.truncate(base);
        self.vm_stack = buf;
        match result {
            Ok(v) => Ok(v),
            Err(e) => Err(self.vm_call_failed(e, &chunk.fn_name, call_span.as_ref())),
        }
    }

    /// 呼ばれる側の入口のクラスの文脈を張り、前の文脈を返す（`run_vm_method`・10-6）。
    /// インスタンスメソッドはレシーバのクラス、それ以外は `owner`（`exec_fn_evaled` が決める）。
    /// ⚠ コールスタックに積む段（`vm_push_frame`）は張らない（段から決まる・`class_context`・call_speed_plan.md 5-5）。
    #[inline]
    fn vm_enter_class(
        &mut self,
        self_val: &Option<Value>,
        owner: Option<Rc<crate::interpreter::ClassValue>>,
    ) -> crate::interpreter::vm_toplevel::EntryClass {
        match self_val {
            Some(Value::Instance(inst_rc)) => {
                let class = inst_rc.borrow().class().clone();
                self.enter_class(Some(class))
            }
            _ => self.enter_class(owner),
        }
    }

    /// 呼ばれた関数 `fn_name` がエラー `e` で抜けたとき、トレースバックの枠を足して呼んだ側へ渡すエラーにする（`run_vm_method` と
    /// コールスタックの段〔`vm::run::pop_frame_err`〕が共有する唯一の実装）。`call_span` は呼んだ位置。
    /// ⚠ 呼び出し名のスタックは呼ばれた側の名前を降ろした後（呼んだ側の枠の名前は `build_caller_frame` が読む）。
    /// ⚠ `build_caller_frame` は**エラー経路でしか使わない**ので遅延させる（#12）。
    /// 以前は成功時にも毎回作っており、その中で `get_context_lines` が
    /// **ソース 5 行を `join` して String を確保**していた（＋呼び出し元名の String clone、
    /// ＋`span.file.to_string()`）。呼び出しごとに 3 回のヒープ確保を無駄に払っていた。
    #[cold]
    #[inline(never)]
    fn vm_call_failed(&mut self, e: String, fn_name: &str, call_span: Option<&Span>) -> String {
        // 呼んだのが生成コードなら、呼んだ側の枠は生成コードが足す（`call_from_compiled`・4-2 の ⅲ）
        let caller_adds_frame = self.current_call_name() == Some(COMPILED_CALLER);
        if e.as_str() == RAISE_SENTINEL {
            if self.current_exception.is_some() && !caller_adds_frame {
                let caller_frame = self.build_caller_frame(call_span);
                if let Some(raised) = self.current_exception.as_mut() {
                    raised.frames.push(caller_frame);
                }
            }
            return RAISE_SENTINEL.to_string();
        }
        let e = self.raised_in(e, fn_name);
        if e == RAISE_SENTINEL && !caller_adds_frame {
            let caller_frame = self.build_caller_frame(call_span);
            if let Some(raised) = self.current_exception.as_mut() {
                raised.frames.push(caller_frame);
            }
        }
        e
    }

    /// 関数 `fn_name` の中で起きた文言のエラー `e` を、失敗した文の枠を持つ例外にして送出する（`RAISE_SENTINEL` を返す）。もう例外のもの・
    /// 例外にならない文言（構文エラーの系統）はそのまま返す。
    fn raised_in(&mut self, e: String, fn_name: &str) -> String {
        if e == RAISE_SENTINEL {
            return e;
        }
        // 失敗した文の位置（`note_error_site`・10-17）。以前は最も内側のフレームが
        // `File "", in f` で、どの行で落ちたかが出なかった。
        let site = self.error_site.take();
        if let Some(mut raised) = self.make_internal_raised_error(&e) {
            raised.frames.push(match site {
                Some(sp) => StackFrame {
                    file: sp.file.clone(),
                    line: sp.line,
                    col: sp.col,
                    fn_name: fn_name.to_string(),
                    context: self.raise_site_texts(&sp).1,
                },
                None => StackFrame {
                    file: "".into(),
                    line: 0,
                    col: 0,
                    fn_name: fn_name.to_string(),
                    context: "".into(),
                },
            });
            self.current_exception = Some(raised);
            RAISE_SENTINEL.to_string()
        } else {
            e
        }
    }

    /// コールスタックへ関数の段を積む（speed_plan.md 3-1）: `buf[fn_at]` が呼ぶ関数の値、`buf[split..]` が位置引数。近道
    /// （[`Self::try_call_fn_direct`]）に載らなければ**何も変えずに** `NotTaken`（呼ぶ側は汎用の経路へ）。積んだら `Entered` で、
    /// 呼ぶ側のループが呼ばれる側の 0 番目の命令へ進む（`vm::run::Flow::Enter`）。
    /// `LOCAL` が偽なら関数の値は積み場の引数のすぐ下（`fn_at == split - 1`・`Op::Call`）で、戻り値はそのスロットに置く。エラーなら呼ぶ側が
    /// 積み場を `split - 1` まで縮める。真なら関数の値は呼んだ側の枠の変数（`Op::CallLocal`・call_speed_plan.md 3-1）で、戻り値は
    /// 引数の始まり（`split`）に置く。エラーなら `split` まで縮める。⚠ 真のときは並べ直す入口（既定値を省いた呼び出し）へ行かず
    /// `NotTaken`（呼ぶ側が関数の値を積んでから `Op::Call` と同じ経路で呼ぶ）。
    #[cfg(feature = "vm")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn vm_enter_fn<const LOCAL: bool>(
        &mut self,
        buf: &mut Vec<Value>,
        fn_at: usize,
        split: usize,
        mut_mask: u32,
        node_id: u32,
        span_idx: u32,
        call_span: Option<&Span>,
    ) -> Result<EnterCall, String> {
        let Value::Function(fv) = &buf[fn_at] else { return Ok(EnterCall::NotTaken) };
        // 既定値を省いた呼び出し（引数が仮引数より少ない）は、並べ直す入口へ（speed_plan.md 3-10）
        if fv.params.len() != buf.len() - split {
            if LOCAL {
                return Ok(EnterCall::NotTaken);
            }
            return self.vm_enter_fn_shaped(buf, split, mut_mask, span_idx, call_span, None);
        }
        let fv = Rc::clone(fv.rc());
        let result_at = if LOCAL { split } else { split - 1 };
        self.vm_enter_fn_owned(buf, fv, split, result_at, mut_mask, node_id, span_idx, call_span)
    }

    /// [`Self::vm_enter_fn`] の本体: 関数 `fv`（引数の数は仮引数と同じと確かめ済み）の段を積む。戻り値は `buf[result_at]` に置く。
    /// 近道に載らなければ何も変えずに `NotTaken`。`Op::CallGlobal` は大域から引いた関数をそのまま渡す（call_speed_plan.md 3-1）。
    #[cfg(feature = "vm")]
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn vm_enter_fn_owned(
        &mut self,
        buf: &mut Vec<Value>,
        fv: Rc<FnValue>,
        split: usize,
        result_at: usize,
        mut_mask: u32,
        node_id: u32,
        span_idx: u32,
        call_span: Option<&Span>,
    ) -> Result<EnterCall, String> {
        // 名前つき引数を型検査が決めた並びで位置引数にした呼び出し（call_speed_plan.md 7-1）は、release では並びを信じる。debug ビルドは
        // レイアウトを決めたときの仮引数の名前と、実際に呼ぶ関数の仮引数の名前を突き合わせる（`trivial_bind_chunk` と同じ扱い）
        debug_assert!(
            self.annotations.arg_order(node_id).is_none_or(|(_, names)| {
                names.len() == fv.params.len() && names.iter().zip(&fv.params).all(|(n, p)| *n == p.name)
            }),
            "AstAnnotations::arg_order of a call to '{}' does not match its parameters",
            fv.name
        );
        let (chunk, plain) = match self.trivial_bind_chunk(&fv, &buf[split..], 0, mut_mask) {
            Some(c) => (c, PLAIN_NO_BIND),
            None => {
                // 実行時に決まった呼び先が `let` の値を `mut` で受けないか（束縛で何もしない呼び出しは、呼び先が静的に決まっている）
                Self::check_let_stack_args(&fv.name, &fv.params, &buf[split..], mut_mask)?;
                match Self::plain_chunk(&fv, &self.annotations, &buf[split..], 0) {
                    Some((c, no_bind)) => (c, if no_bind { PLAIN_NO_BIND } else { PLAIN }),
                    None => match self.direct_chunk(&fv, &buf[split..], 0) {
                        Some(c) => (c, NOT_PLAIN),
                        None => return Ok(EnterCall::NotTaken),
                    },
                }
            }
        };
        // クラスの文脈は張らない（段から決まる・`class_context`・call_speed_plan.md 5-5）。⚠ クラス経由の呼び出しの文脈
        // （`class_call_ctx`）は `exec_fn_evaled` が入口で取るので、ここへ来るときはいつも空
        debug_assert!(self.class_call_ctx.is_none());
        let at = FrameAt { split, result_at, take_recv: false, span_idx, call_span };
        let prev_globals = self.switch_globals(fv.globals);
        self.vm_push_frame::<false>(buf, at, fv, chunk, plain, None, false, mut_mask, node_id, prev_globals)?;
        Ok(EnterCall::Entered)
    }

    /// `Op::CallGlobal`（大域の関数を積まずに呼ぶ・call_speed_plan.md 3-1）の段を積む: 大域の索引キャッシュ `cache` が当たり、
    /// 値が関数なら積んで `Entered`（戻り値は引数の始まり `split` に置く。既定値を省いた呼び出しは並べ直す入口が `Done` も返す）。
    /// ほか（キャッシュが外れた・関数でない・近道に載らない）は何も変えずに `NotTaken`（呼ぶ側が `Op::LoadGlobal` と同じ手順で値を引き、`Op::Call` の経路で呼ぶ）。
    #[cfg(feature = "vm")]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn vm_enter_global_fn(
        &mut self,
        buf: &mut Vec<Value>,
        cache: &crate::ast::SlotCache,
        split: usize,
        mut_mask: u32,
        node_id: u32,
        span_idx: u32,
        call_span: Option<&Span>,
    ) -> Result<EnterCall, String> {
        use crate::interpreter::Var;
        let Some(idx) = cache.get(self.vm_slot_epoch()) else { return Ok(EnterCall::NotTaken) };
        let fv = match self.scopes[0].slot(idx) {
            Some(Var::Immutable(Value::Function(f)) | Var::Mutable(Value::Function(f))) => Rc::clone(f.rc()),
            Some(Var::Cell(rc) | Var::SlotCell(rc)) => match &*rc.borrow() {
                Value::Function(f) => Rc::clone(f.rc()),
                _ => return Ok(EnterCall::NotTaken),
            },
            Some(Var::Global(g)) => match g.get() {
                Value::Function(f) => Rc::clone(f.rc()),
                _ => return Ok(EnterCall::NotTaken),
            },
            _ => return Ok(EnterCall::NotTaken),
        };
        // 既定値を省いた呼び出しは、関数の値を引数の下に置いて並べ直す入口へ（`Op::Call` と同じ形。戻り値の位置は `split` で同じ）。
        // 外れたら置いた値を取り除いて `NotTaken`
        if fv.params.len() != buf.len() - split {
            insert_value(buf, split, Some(fv));
            let r = self.vm_enter_fn_shaped(buf, split + 1, mut_mask, span_idx, call_span, None);
            if matches!(r, Ok(EnterCall::NotTaken)) {
                buf.remove(split);
            }
            return r;
        }
        self.vm_enter_fn_owned(buf, fv, split, split, mut_mask, node_id, span_idx, call_span)
    }

    /// `m.f(..)`（Arrow のモジュールの関数を名前空間から呼ぶ・`Op::CallMethod`）をコールスタックに積む（speed_plan.md 3-10）。
    /// `buf[split - 1]` が名前空間、`buf[split..]` が引数。汎用の経路（`call_method_op` → `vm_method_call_other` →
    /// `eval_method_call_evaled` の名前空間のアーム）は、名前空間からメンバーを引き、Arrow の関数なら呼んだ位置なしで
    /// `call_value_evaled` に渡す。ここでは引いた関数の値をレシーバのスロットに置き、ふつうの関数の呼び出し（[`Self::vm_enter_fn`]）として積む。
    /// ⚠ Python のモジュール・外部言語の関数（`foreign_call_lang`）・関数でないメンバー・無い名前は何も変えずに `NotTaken`
    ///   （汎用の経路が呼ぶ・エラーを出す）。積めなかったらレシーバのスロットを名前空間に戻す。
    /// 引いた関数は呼び出しの場所に覚える（`cache`・`Chunk::ns_fns`）。名前空間のコピー（`members`）から読む名前は、その名前空間の
    /// 間は変わらない（関数・`let` / `const`）。`mut` の名前（`NsLive::Globals` の集合・読むたびに元から引く）は覚えない。
    #[cfg(feature = "vm")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn vm_enter_module_fn(
        &mut self,
        buf: &mut Vec<Value>,
        split: usize,
        name: &str,
        mut_mask: u32,
        node_id: u32,
        cache: Option<&crate::vm::chunk::NsFnCache>,
    ) -> Result<EnterCall, String> {
        let Value::Namespace(ns) = &buf[split - 1] else { return Ok(EnterCall::NotTaken) };
        let hit = match cache.map(|c| c.borrow()).as_deref() {
            Some(Some((at, f))) if *at == ns.id.get() => f.upgrade(),
            _ => None,
        };
        let member = match hit {
            Some(f) => Value::Function(crate::interpreter::PtRef::new(f)),
            None => {
                if matches!(ns.live, Some(crate::interpreter::value::NsLive::Python(_)))
                    || Self::foreign_call_lang(&buf[split - 1], name).is_some()
                {
                    return Ok(EnterCall::NotTaken);
                }
                let Some(member @ Value::Function(_)) = self.namespace_member(ns, name) else {
                    return Ok(EnterCall::NotTaken);
                };
                let live = matches!(&ns.live, Some(crate::interpreter::value::NsLive::Globals(_, names)) if names.contains(name));
                if let (false, Value::Function(f), Some(c)) = (live, &member, cache) {
                    *c.borrow_mut() = Some((ns.id.get(), Rc::downgrade(f.rc())));
                }
                member
            }
        };
        let recv = std::mem::replace(&mut buf[split - 1], member);
        let r = self.vm_enter_fn::<false>(buf, split - 1, split, mut_mask, node_id, crate::vm::run::NO_CALL_SPAN, None);
        if matches!(r, Ok(EnterCall::NotTaken)) {
            buf[split - 1] = recv;
        }
        r
    }

    /// 名前つき引数・既定値を省いた関数の呼び出しを、宣言の順の位置引数に並べ直してコールスタックに積む（speed_plan.md 3-10）。
    /// `buf[split - 1]` が呼ぶ関数、`buf[split..]` が引数（書いた順）、`kw` は名前つき引数の副表（`Op::CallKw`・位置引数だけなら
    /// `None`）。並べ直しの規則は汎用の経路（`exec_fn_evaled_recv` → `positional_evaled`）と同じで、外れたら**何も変えずに**
    /// `NotTaken`（呼ぶ側が汎用の経路へ。エラーの文言も汎用の経路が出す）。
    /// 汎用の経路と同じ順: クラスの文脈を取る → 大域を差し替える → 省いた引数の既定値を仮引数の順に評価する → 束縛する。
    /// 並べ直しは [`Self::shape_order`] / [`Self::apply_shape`]、既定値は [`Self::eval_missing_defaults`]（メソッドの
    /// [`Self::vm_enter_method_shaped`] と共有する）。
    /// ⚠ `__cast__` の要る引数があれば（既定値はもう評価してあるので）、そこからは汎用の経路と同じ `exec_fn_bound` で呼んで `Done`。
    // ⚠ 引数の数がちょうどの呼び出し（`vm_enter_fn` / `vm_enter_method`）に展開しない（展開した版は位置引数のメソッドが 153 → 177 ns）
    #[cfg(feature = "vm")]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn vm_enter_fn_shaped(
        &mut self,
        buf: &mut Vec<Value>,
        split: usize,
        mut_mask: u32,
        span_idx: u32,
        call_span: Option<&Span>,
        kw: Option<&crate::vm::chunk::KwCall>,
    ) -> Result<EnterCall, String> {
        let argc = buf.len() - split;
        let Value::Function(fv) = &buf[split - 1] else { return Ok(EnterCall::NotTaken) };
        if fv.bound.is_some() {
            return Ok(EnterCall::NotTaken);
        }
        let Some(shared) = fv.vm_chunk.as_ref() else { return Ok(EnterCall::NotTaken) };
        let mut order = [crate::vm::chunk::KW_MISSING; 32];
        if !Self::shape_order(&fv.params, argc, kw, shared, &mut order) {
            return Ok(EnterCall::NotTaken);
        }
        let Some(Some(chunk)) = shared.lookup(&self.annotations) else { return Ok(EnterCall::NotTaken) };
        let fv = Rc::clone(fv.rc());
        // ここから先は引き返さない
        let (mask, missing) = Self::apply_shape(buf, split, argc, fv.params.len(), &order, mut_mask, kw.is_none());
        if let Err(e) = Self::check_let_stack_args(&fv.name, &fv.params, &buf[split..], mask) {
            buf.truncate(split);
            return Err(e);
        }
        // 汎用の経路（`exec_fn_evaled_recv`）と同じ大域。クラスの文脈は張らない（`vm_enter_fn_owned` と同じ）
        debug_assert!(self.class_call_ctx.is_none());
        let prev_globals = self.switch_globals(fv.globals);
        if let Err(e) = self.eval_missing_defaults(buf, split, &fv.params, missing, Some(DefaultScope::Fn(&fv))) {
            self.switch_globals(prev_globals);
            buf.truncate(split);
            return Err(e);
        }
        // `__cast__` が起きうる引数があれば、汎用の経路（`exec_fn_evaled_inner` の並べ直しの後）と同じ `exec_fn_bound` で呼ぶ
        if fv.params.iter().zip(&buf[split..]).any(|(p, v)| Self::may_cast_on_bind(p, v)) {
            let mut evaled = self.take_evaled_buf();
            evaled.extend(buf.drain(split..).enumerate().map(|(i, v)| (None, v, crate::vm::op::arg_is_mut(mask, i))));
            let out = self.exec_fn_bound(Rc::clone(&fv), &mut evaled, None, true, call_span.cloned(), fv.owner_class.clone(), Some(chunk));
            self.recycle_evaled(evaled);
            self.switch_globals(prev_globals);
            let out = crate::interpreter::exec::vars::coerce_binding(fv.return_type.as_deref(), out?);
            buf.truncate(split - 1);
            buf.push(out);
            return Ok(EnterCall::Done);
        }
        let plain = if Self::plain_chunk(&fv, &self.annotations, &buf[split..], 0).is_some() { PLAIN } else { NOT_PLAIN };
        let at = FrameAt { split, result_at: split - 1, take_recv: false, span_idx, call_span };
        self.vm_push_frame::<false>(buf, at, fv, chunk, plain, None, false, mask, 0, prev_globals)?;
        Ok(EnterCall::Entered)
    }

    /// 並べ直しの表を作る（[`Self::vm_enter_fn_shaped`] / [`Self::vm_enter_method_shaped`]）: `rest` の仮引数 i へ渡す引数の番号
    /// （書いた順・`KW_MISSING` は省いた＝既定値。`positional_evaled` の `given`）。`rest` はレシーバを除く仮引数、`argc` は引数の数。
    /// 載らない形（可変長・多すぎる・`*xs` / `**d`・知らない名前・重複・既定値の無い省略）は偽（`order` の中身は使わない）。
    /// 名前つきの表は呼び出しの場所に覚える（`KwCall::plan`・定義サイト `shared` の弱い参照で同じ定義かを確かめる）。
    /// ⚠ 表は呼ぶ側の `order`（`KW_MISSING` で埋めて渡す）に書く。`Option<[u8; 32]>` を返すと、1〜8 バイトずつ書いた表を戻り値へ
    ///   16 バイトずつ写す形になって止まっていた（既定値を省く呼び出しの 4%・call_speed_plan.md 5-1）。
    #[cfg(feature = "vm")]
    fn shape_order(
        rest: &[crate::ast::Param],
        argc: usize,
        kw: Option<&crate::vm::chunk::KwCall>,
        shared: &crate::vm::chunk::SharedFnChunk,
        order: &mut [u8; 32],
    ) -> bool {
        use crate::vm::chunk::KW_MISSING;
        let n = rest.len();
        if n > 31 || argc > n || rest.iter().any(|p| p.variadic) {
            return false;
        }
        match kw {
            None => order[..argc].iter_mut().enumerate().for_each(|(i, o)| *o = i as u8),
            Some(kc) => {
                let cached = match &*kc.plan.borrow() {
                    Some((owner, plan)) if shared.is(owner) && plan.len() == n => {
                        order[..n].copy_from_slice(plan);
                        true
                    }
                    _ => false,
                };
                if !cached {
                    for (j, name) in kc.arg_names.iter().enumerate() {
                        let at = match name.as_deref() {
                            None => j,
                            // `*xs` / `**d` は汎用の経路で広げる
                            Some(crate::ast::SPREAD_ARG_KEY) | Some(crate::ast::KW_SPREAD_ARG_KEY) => return false,
                            Some(name) => match rest.iter().position(|p| p.name == name) {
                                Some(at) => at,
                                None => return false,
                            },
                        };
                        if at >= n || order[at] != KW_MISSING {
                            return false;
                        }
                        order[at] = j as u8;
                    }
                    *kc.plan.borrow_mut() = Some((shared.downgrade(), order[..n].to_vec().into_boxed_slice()));
                }
            }
        }
        // 省いた仮引数は既定値を持つこと（無ければ汎用の経路が個数のエラーを出す）
        !rest.iter().zip(&order[..n]).any(|(p, &o)| o == KW_MISSING && p.default.is_none())
    }

    /// 引数を宣言の順に並べ直す（`buf[split..]` の `argc` 個 → `n` 個・省いた所は空き）。値を移すだけで利用者のコードは走らない。
    /// 返すのは（並べ直した引数の `mut` の値かのフラグ, 省いた仮引数のフラグ）。既定値は保守的に `mut`（`positional_evaled` と同じ）。
    /// ⚠ 重ならない引数のフラグ（4-6）は書いた順のものなので使わない（汎用の経路でも、並べ直した後の並びにはフラグが当たらない）。
    #[cfg(feature = "vm")]
    fn apply_shape(
        buf: &mut Vec<Value>,
        split: usize,
        argc: usize,
        n: usize,
        order: &[u8; 32],
        mut_mask: u32,
        positional: bool,
    ) -> (u32, u32) {
        let mut mask = 0u32;
        let mut missing = 0u32;
        if positional {
            // ⚠ 位置引数だけなら省いたのは後ろ（`argc < n <= 31`）なので、`1 << argc` はあふれない
            mask = mut_mask & crate::vm::op::MUT_ARG_MASK & ((1u32 << argc) - 1);
            for i in argc..n {
                push_none(buf);
                missing |= 1 << i;
                mask |= crate::vm::op::mut_arg_bit(i);
            }
        } else {
            for (i, &o) in order[..n].iter().enumerate() {
                if o == crate::vm::chunk::KW_MISSING {
                    push_none(buf);
                    missing |= 1 << i;
                    mask |= crate::vm::op::mut_arg_bit(i);
                } else {
                    let v = std::mem::replace(&mut buf[split + o as usize], Value::None);
                    buf.push(v);
                    if crate::vm::op::arg_is_mut(mut_mask, o as usize) {
                        mask |= crate::vm::op::mut_arg_bit(i);
                    }
                }
            }
            buf.drain(split..split + argc);
        }
        (mask, missing)
    }

    /// 省いた引数（`missing` のフラグ）の既定値を、仮引数の順に評価して `buf[split + i]` に置く（`positional_evaled` と同じ）。
    /// ⚠ 呼ぶ側が呼ばれる関数の大域に差し替えてから呼ぶ（既定値は定義したモジュールの大域で評価する）。
    #[cfg(feature = "vm")]
    fn eval_missing_defaults(
        &mut self,
        buf: &mut [Value],
        split: usize,
        rest: &[crate::ast::Param],
        missing: u32,
        captured: Option<DefaultScope<'_>>,
    ) -> Result<(), String> {
        for (i, p) in rest.iter().enumerate() {
            if missing & (1 << i) != 0 {
                let Some(default) = p.default.as_ref() else { unreachable!("shape_order checked the defaults") };
                // 数・真偽値・`None` の文字どおりの既定値はスロットへ直接書く（`eval` の戻り値〔`Result<Value, String>`〕を受けて置くと、
                // 書いたばかりの値を読み直して止まる・call_speed_plan.md 5-1。`eval` のそのアームと同じ値）
                let slot = &mut buf[split + i];
                match default {
                    crate::ast::Expr::Int(n) => *slot = Value::Int(*n),
                    crate::ast::Expr::Float(f) => *slot = Value::Float(*f),
                    crate::ast::Expr::Bool(b) => *slot = Value::Bool(*b),
                    crate::ast::Expr::None => *slot = Value::None,
                    _ => {
                        *slot = self.eval_default(default, captured)?;
                        continue;
                    }
                }
                // 式の評価の数え上げ（#55）は `eval` を通したときと同じにする
                crate::interpreter::tw_stats::record_eval();
            }
        }
        Ok(())
    }

    /// コールスタックへメソッドの段を積む（[`Self::vm_enter_fn`] のメソッド版・判定は [`Self::try_call_method_direct`] と同じ）。
    /// `recv_at` はレシーバの位置（`take_recv` なら積み場から取り出す〔`CallMethod`〕、偽なら枠の変数を写す〔`CallMethodLocal`〕）。
    /// エラーなら呼ぶ側が積み場を戻り値の位置（`take_recv` なら `split - 1`、偽なら `split`）まで縮める。
    #[cfg(feature = "vm")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn vm_enter_method(
        &mut self,
        buf: &mut Vec<Value>,
        recv_at: usize,
        take_recv: bool,
        method_name: &str,
        split: usize,
        mut_mask: u32,
        recv_mut: bool,
        node_id: u32,
        cache: &crate::ast::AttrCache,
        site: Option<&crate::vm::chunk::MethodFnCache>,
    ) -> Result<EnterCall, String> {
        let Some(f) = Self::direct_method_with(&buf[recv_at], method_name, cache, site) else {
            return Ok(EnterCall::NotTaken);
        };
        // 既定値を省いた呼び出し（引数がレシーバを除く仮引数より少ない）は、並べ直す入口へ（speed_plan.md 3-10）
        if f.params.len() != buf.len() - split + 1 {
            return self.vm_enter_method_shaped(buf, recv_at, take_recv, split, mut_mask, recv_mut, f, None);
        }
        let (chunk, plain) = match self.trivial_bind_chunk(&f, &buf[split..], 1, mut_mask) {
            Some(c) => (c, PLAIN_NO_BIND),
            None => match Self::plain_chunk(&f, &self.annotations, &buf[split..], 1) {
                Some((c, no_bind)) => (c, if no_bind { PLAIN_NO_BIND } else { PLAIN }),
                None => match self.direct_chunk(&f, &buf[split..], 1) {
                    Some(c) => (c, NOT_PLAIN),
                    None => return Ok(EnterCall::NotTaken),
                },
            },
        };
        let obj = if take_recv { std::mem::replace(&mut buf[recv_at], Value::None) } else { clone_recv(&buf[recv_at]) };
        let result_at = if take_recv { split - 1 } else { split };
        let at = FrameAt { split, result_at, take_recv, span_idx: crate::vm::run::NO_CALL_SPAN, call_span: None };
        // インスタンスメソッドのクラスの文脈はレシーバから決まる（段の `self_val`・`class_context`）
        let prev_globals = self.switch_globals(f.globals);
        self.vm_push_frame::<true>(buf, at, f, chunk, plain, Some(obj), recv_mut, mut_mask, node_id, prev_globals)?;
        Ok(EnterCall::Entered)
    }

    /// `o.m(x=..)`（`Op::CallMethodKw`）をコールスタックに積む（speed_plan.md 3-10）: レシーバは `buf[split - 1]`（積み場から取り出す）。
    /// 判定は [`Self::vm_enter_method`] と同じ（IC の当たる単一の公開メソッド）、並べ直しは [`Self::vm_enter_method_shaped`]。
    #[cfg(feature = "vm")]
    pub(crate) fn vm_enter_method_kw(
        &mut self,
        buf: &mut Vec<Value>,
        split: usize,
        method_name: &str,
        kc: &crate::vm::chunk::KwCall,
        cache: &crate::ast::AttrCache,
        site: Option<&crate::vm::chunk::MethodFnCache>,
    ) -> Result<EnterCall, String> {
        let Some(f) = Self::direct_method_with(&buf[split - 1], method_name, cache, site) else {
            return Ok(EnterCall::NotTaken);
        };
        // レシーバの可変性は展開前の引数の個数で読む（`Op::CallMethodKw` の汎用の経路と同じ・6-1）
        let recv_mut = crate::vm::op::recv_is_mut(kc.mut_mask, kc.argc as usize);
        self.vm_enter_method_shaped(buf, split - 1, true, split, kc.mut_mask, recv_mut, f, Some(kc))
    }

    /// 名前つき引数・既定値を省いたメソッドの呼び出しを、宣言の順の位置引数に並べ直してコールスタックに積む（speed_plan.md 3-10）。
    /// `f` は [`Self::direct_method`] で選んだメソッド、レシーバは `buf[recv_at]`（`take_recv` なら積み場から取り出す）。
    /// 汎用の経路（`call_instance_method_evaled` → `exec_fn_evaled_recv` → `positional_evaled`）と同じ順: 大域を差し替える → 省いた引数の
    /// 既定値を評価する → 束縛する（インスタンスメソッドのクラスの文脈はレシーバから張る）。載らなければ何も変えずに `NotTaken`。
    /// ⚠ `__cast__` の要る引数があれば、汎用の経路と同じ `exec_fn_bound` で呼んで戻り値をレシーバの位置に置き `Done`。
    // ⚠ 引数の数がちょうどの呼び出し（`vm_enter_fn` / `vm_enter_method`）に展開しない（展開した版は位置引数のメソッドが 153 → 177 ns）
    #[cfg(feature = "vm")]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn vm_enter_method_shaped(
        &mut self,
        buf: &mut Vec<Value>,
        recv_at: usize,
        take_recv: bool,
        split: usize,
        mut_mask: u32,
        recv_mut: bool,
        f: Rc<FnValue>,
        kw: Option<&crate::vm::chunk::KwCall>,
    ) -> Result<EnterCall, String> {
        let argc = buf.len() - split;
        let Some(shared) = f.vm_chunk.as_ref() else { return Ok(EnterCall::NotTaken) };
        let mut order = [crate::vm::chunk::KW_MISSING; 32];
        if !Self::shape_order(&f.params[1..], argc, kw, shared, &mut order) {
            return Ok(EnterCall::NotTaken);
        }
        let Some(Some(chunk)) = shared.lookup(&self.annotations) else { return Ok(EnterCall::NotTaken) };
        // ここから先は引き返さない。レシーバの持ち方は `vm_enter_method` と同じ
        let obj = if take_recv { std::mem::replace(&mut buf[recv_at], Value::None) } else { buf[recv_at].clone() };
        let result_at = if take_recv { split - 1 } else { split };
        let (mask, missing) = Self::apply_shape(buf, split, argc, f.params.len() - 1, &order, mut_mask, kw.is_none());
        let prev_globals = self.switch_globals(f.globals);
        // メソッドはモジュールの最上位のクラスのもの（捕捉が無い）
        if let Err(e) = self.eval_missing_defaults(buf, split, &f.params[1..], missing, None) {
            self.switch_globals(prev_globals);
            buf.truncate(split);
            return Err(e);
        }
        if f.params[1..].iter().zip(&buf[split..]).any(|(p, v)| Self::may_cast_on_bind(p, v)) {
            let mut evaled = self.take_evaled_buf();
            evaled.extend(buf.drain(split..).enumerate().map(|(i, v)| (None, v, crate::vm::op::arg_is_mut(mask, i))));
            let out = self.exec_fn_bound(Rc::clone(&f), &mut evaled, Some(obj), recv_mut, None, None, Some(chunk));
            self.recycle_evaled(evaled);
            self.switch_globals(prev_globals);
            let out = crate::interpreter::exec::vars::coerce_binding(f.return_type.as_deref(), out?);
            buf.truncate(result_at);
            buf.push(out);
            return Ok(EnterCall::Done);
        }
        let plain = if Self::plain_chunk(&f, &self.annotations, &buf[split..], 1).is_some() { PLAIN } else { NOT_PLAIN };
        let at = FrameAt { split, result_at, take_recv, span_idx: crate::vm::run::NO_CALL_SPAN, call_span: None };
        self.vm_push_frame::<true>(buf, at, f, chunk, plain, Some(obj), recv_mut, mask, 0, prev_globals)?;
        Ok(EnterCall::Entered)
    }

    /// 段を積む本体（関数・メソッド共通）。汎用の経路の `run_direct`（大域を差し替える → 束縛）→ `run_vm_method`（クラスの文脈 →
    /// 呼び出し名）→ `vm::run`（深さの検査 → セル）と**同じ順**で入る。抜けるのは `vm::run::pop_frame_ok` / `pop_frame_err`。
    /// ⚠ 呼び出し名だけは名前のスタックに積まず、段の記録の `name` が持つ（call_speed_plan.md 1-1・`current_call_name`）。
    /// ⚠ 大域は呼ぶ側が差し替えてから渡す（`prev_globals`。既定値の評価を差し替えた大域で行う入口があるため）。エラーなら戻す。
    /// ⚠ `#[inline(always)]`: 呼び手（引数の数がちょうどの入口と並べ直す入口）が増えたところでインライン展開が外れ、12 個の引数を渡す
    ///   呼び出しが毎回乗った（関数の呼び出し 92 → 102 ns・speed_plan.md 3-10 の②で実測）。
    #[cfg(feature = "vm")]
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn vm_push_frame<const HAS_SELF: bool>(
        &mut self,
        buf: &mut Vec<Value>,
        at: FrameAt<'_>,
        fn_val: Rc<FnValue>,
        chunk: Rc<crate::vm::Chunk>,
        plain: u8,
        self_val: Option<Value>,
        recv_mut: bool,
        mut_mask: u32,
        node_id: u32,
        prev_globals: u32,
    ) -> Result<(), String> {
        // 引数がどれも確かめの要らない形なら（`plain`・`plain_chunk`）、引数のコピーの判定は要らない（レシーバの規則だけ残す・
        // `direct_copy_plan` の引数の項はどれも偽になる）
        let (wants_copy, disjoint) = if plain != NOT_PLAIN {
            (HAS_SELF && !fn_val.params[0].mutable && recv_mut, 0)
        } else {
            self.direct_copy_plan(&fn_val, &buf[at.split..], usize::from(HAS_SELF), recv_mut, mut_mask, node_id)
        };
        // 呼ばれる側の枠は、引数が並んでいる所から始める（引数をその場で束縛する・speed_plan.md 3-1）。レシーバは枠の 0 番:
        // 積み場のレシーバ（`CallMethod`）はすぐ下のスロット（取り出して空いた所）、枠の変数のレシーバ（`CallMethodLocal`）は引数の前にスロットを作る
        let base = match (HAS_SELF, at.take_recv) {
            (false, _) => at.split,
            (true, true) => at.split - 1,
            (true, false) => {
                insert_value(buf, at.split, None);
                at.split
            }
        };
        if let Err(e) = self.bind_frame_in_place::<HAS_SELF>(buf, base, &fn_val, &chunk, &self_val, recv_mut, mut_mask, wants_copy, disjoint, plain == PLAIN_NO_BIND) {
            self.switch_globals(prev_globals);
            return Err(e);
        }
        // ⚠ クラスの文脈は張り替えない（積んだ段のレシーバか関数から決まる・`class_context`・call_speed_plan.md 5-5）
        // ⚠ 呼び出し名は名前のスタックに積まない（段の記録の `name` が持つ・call_speed_plan.md 1-1）
        if let Err(e) = crate::vm::run::enter_depth(self) {
            // `vm::run` の入口で止まったときと同じ（`run_vm_method` のエラーの経路）
            let e = self.vm_frame_exit_failed(buf, base, e, &chunk.fn_name, at.call_span);
            self.switch_globals(prev_globals);
            return Err(e);
        }
        // ⚠ セルの無い関数（大多数）では呼ばない（`build_cells` はインライン展開されず、呼ぶだけで 2% だった）
        // ⚠ セルは段の記録に入れない（`vm_next_cells` に置き、`enter_frame` が受け取る・call_speed_plan.md 6-1）
        let cells = match chunk.n_cells {
            0 => None,
            _ => Some(crate::vm::run::build_cells(&chunk, Some(&fn_val.captured_env))),
        };
        // ⚠ レシーバの無い呼び出し（`HAS_SELF = false`）の `self_val` はいつも `None`（呼ぶ側が渡す）。定数の `None` と
        //   書き直して、`Option<Value>` を一時領域から写す形を消す（call_speed_plan.md 2-4）。メソッドの中で定義した関数だけは、
        //   定義したときのクラスを置く（`class_context` が読む・段の記録は関数の値を持たない・call_speed_plan.md 6-1）
        debug_assert!(HAS_SELF || self_val.is_none());
        let self_val = if HAS_SELF {
            self_val
        } else {
            fn_val.owner_class.as_ref().map(|c| Value::Class(crate::interpreter::PtRef::new(Rc::clone(c))))
        };
        // ⚠ スロットごとに直接書く（`vm_frames.push(CallFrame { .. })` は一時領域から `memcpy` で写す形になって止まる・call_speed_plan.md 2-3）
        crate::vm::run::CallFrame::push_in_place(
            &mut self.vm_frames,
            base,
            chunk,
            self_val,
            prev_globals,
            at.result_at,
            at.span_idx,
        );
        if let Some(c) = cells {
            debug_assert!(self.vm_next_cells.is_empty());
            self.vm_next_cells = c;
        }
        Ok(())
    }

    /// コールスタックの段が値を返して抜ける（`run_vm_method` → `run_direct` の後半と同じ順）: 呼ばれた側の枠を捨て、
    /// 大域を戻して、戻り値を宣言の型へ昇格する（呼び出し名とクラスの文脈は段の記録と一緒に降りている・
    /// call_speed_plan.md 1-1 / 5-5）。
    #[cfg(feature = "vm")]
    #[inline]
    pub(crate) fn vm_frame_return(
        &mut self,
        prev_globals: u32,
        ret_float: bool,
        buf: &mut Vec<Value>,
        callee_base: usize,
        v: Value,
    ) -> Value {
        buf.truncate(callee_base);
        self.switch_globals(prev_globals);
        // `coerce_binding(return_type, v)` と同じ（`float` の戻り値の型へ来た `int` だけを昇格する・`Chunk::ret_float`）
        match v {
            Value::Int(n) if ret_float => Value::Float(n as f64),
            v => v,
        }
    }

    /// コールスタックの段がエラー `e` で抜ける（`run_vm_method` のエラーの経路と同じ順）: 呼ばれた
    /// 側の枠を捨て、トレースバックの枠を足したエラーを返す。⚠ 大域は呼ぶ側が戻す（汎用の経路でも `run_direct` が戻していた）。
    /// `fn_name` は抜ける段の関数の名前。⚠ 段の記録は降ろした後に呼ぶ（呼んだ側の枠の名前は `build_caller_frame` が
    /// [`Self::current_call_name`] から読む・call_speed_plan.md 1-1）。
    #[cfg(feature = "vm")]
    #[cold]
    #[inline(never)]
    pub(crate) fn vm_frame_exit_failed(
        &mut self,
        buf: &mut Vec<Value>,
        callee_base: usize,
        e: String,
        fn_name: &str,
        call_span: Option<&Span>,
    ) -> String {
        buf.truncate(callee_base);
        self.vm_call_failed(e, fn_name, call_span)
    }

    /// VM の `Op::Call` の近道（speed_plan.md 3-1）: 関数の値を位置引数だけで呼ぶときは、引数の配列（`evaled`）を作らずに、呼ぶ側の
    /// 積み場 `args` から呼ばれる側の枠へ直接移して呼ぶ。条件と束縛の規則は汎用の経路（`call_value_evaled` → `exec_fn_evaled_recv` →
    /// `try_fast_bind` → `run_vm_method`）の部分集合で、外れたら**何もせずに** `None` を返す（呼ぶ側が汎用の経路へ回す。`args` も
    /// `class_call_ctx` もそのまま）。
    /// ⚠ 汎用の経路へ回すもの: 束縛メソッド・可変長・個数の違い・まだコンパイルしていない関数・`__cast__` が起きうる引数。
    ///   レシーバと引数の束縛（コピーの判定を含む）は [`Self::bind_frame`] で、`try_fast_bind` と同じ。
    /// ⚠ 汎用の経路の順（クラスの文脈を取る → 大域を差し替える → 束縛 → 実行 → 戻す → 戻り値の昇格）を変えないこと。
    /// ⚠ 通常のループ（`run_normal`）は同じ判定でコールスタックに段を積む（[`Self::vm_enter_fn`]）。これを使うのは段を積まない
    ///   ループ（デバッグ中の `run_stepping`・メタ関数の展開中の `run_budgeted`）だけ。
    #[cfg(feature = "vm")]
    pub(crate) fn try_call_fn_direct(
        &mut self,
        fn_val: &Rc<FnValue>,
        args: &mut [Value],
        mut_mask: u32,
        node_id: u32,
        call_span: &Span,
    ) -> Result<Option<Value>, String> {
        let Some(chunk) = self.direct_chunk(fn_val, args, 0) else { return Ok(None) };
        Self::check_let_stack_args(&fn_val.name, &fn_val.params, args, mut_mask)?;
        // ここから先は汎用の経路と同じ（`exec_fn_evaled_recv` のクラスの文脈・大域）
        let owner = match self.class_call_ctx.take() {
            Some(c) => Some(c),
            None => fn_val.owner_class.clone(),
        };
        let out = self.run_direct(fn_val, &chunk, None, false, args, mut_mask, node_id, Some(call_span.clone()), owner);
        Ok(Some(out?))
    }

    /// VM のメソッド呼び出しの近道（speed_plan.md 3-1）: IC が当たった単一のメソッドを位置引数だけで呼ぶときは、[`Self::try_call_fn_direct`]
    /// と同じく引数の配列を作らずに呼ぶ。外れたら何もせずに `None`（呼ぶ側が `call_instance_method_evaled` へ回す）。
    /// 汎用の経路の IC の当たりの経路（`call_instance_method_evaled`）と同じ判定: `copy` でない・IC がこのクラスで当たる・単一の候補・
    /// `mut self` ならレシーバが可変。⚠ 非公開のメソッドも載る（アクセスは型検査が確かめた・call_speed_plan.md 5-5）。
    /// ⚠ 通常のループは [`Self::vm_enter_method`]（`try_call_fn_direct` と同じ使い分け）。
    #[cfg(feature = "vm")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_call_method_direct(
        &mut self,
        recv: &mut Value,
        take_recv: bool,
        method_name: &str,
        args: &mut [Value],
        mut_mask: u32,
        recv_mut: bool,
        node_id: u32,
        cache: &crate::ast::AttrCache,
    ) -> Result<Option<Value>, String> {
        let Some(f) = Self::direct_method(recv, method_name, cache) else { return Ok(None) };
        let Some(chunk) = self.direct_chunk(&f, args, 1) else { return Ok(None) };
        // レシーバの持ち方は汎用の経路と同じ: 積み場のレシーバは取り出し（`CallMethod`）、枠の変数のレシーバは写す（`CallMethodLocal`）
        let obj = if take_recv { std::mem::replace(recv, Value::None) } else { recv.clone() };
        // インスタンスメソッドのクラスの文脈は `run_vm_method` がレシーバから張る（`exec_fn_evaled_recv` と同じく `class_call_ctx` は取らない）
        let out = self.run_direct(&f, &chunk, Some(obj), recv_mut, args, mut_mask, node_id, None, None);
        Ok(Some(out?))
    }

    /// 型検査が束縛で何もしないと示した呼び出し（`MASK_TRIVIAL_BIND`・call_speed_plan.md 5-4）なら、引数を走査せずにチャンクを引く。
    /// フラグが無い・まだコンパイルしていない・`copy_stats` の計測中なら `None`（呼ぶ側は今までの [`Self::plain_chunk`] へ）。
    /// ⚠ フラグは信じる（利用者の決定 2026-11-29: `let` / `mut` のコピーとキャストは静的に決まる）。debug ビルドは、今までの確かめ
    ///   （どの引数も作り直さない値で、`float` の仮引数への `int` が無い）と突き合わせ、違えば止まる。
    #[cfg(feature = "vm")]
    #[inline(always)]
    fn trivial_bind_chunk(&self, fn_val: &FnValue, args: &[Value], skip: usize, mut_mask: u32) -> Option<Rc<crate::vm::Chunk>> {
        if mut_mask & crate::vm::op::MASK_TRIVIAL_BIND == 0 || cfg!(feature = "copy_stats") {
            return None;
        }
        let chunk = fn_val.vm_chunk.as_ref()?.lookup(&self.annotations)??;
        debug_assert!(
            fn_val.bound.is_none()
                && fn_val.params.len() == args.len() + skip
                && fn_val.params[skip..].iter().zip(args).enumerate().all(|(k, (_, v))| {
                    Self::is_plain_scalar(v) && !(chunk.param_float & (1 << (skip + k)) != 0 && matches!(v, Value::Int(_)))
                }),
            "MASK_TRIVIAL_BIND on a call whose arguments need binding work ({})",
            fn_val.name
        );
        Some(chunk)
    }

    /// 引数ごとの確かめの要らない呼び出しならチャンク（speed_plan.md 3-10）: 束縛メソッドでない・個数が合う・仮引数が全部
    /// `Chunk::param_plain`・`let` の仮引数へ来た値が数・文字列。外れたら `None`（呼ぶ側は [`Self::direct_chunk`] の確かめへ）。
    /// [`Self::direct_chunk`] の確かめ（可変長・`__cast__` が起きうるか）は、この形では全部偽なので飛ばせる。
    /// ⚠ `let` の仮引数へインスタンスが来たら `__cast__` が起きうるので、値の種類だけは呼ぶたびに見る（安い確認を 1 つ残す）。
    /// ⚠ `#[inline(always)]`（呼び手が 4 つになって展開が外れ、メソッドの呼び出しの 1.3% になった）。
    #[cfg(feature = "vm")]
    #[inline(always)]
    fn plain_chunk(
        fn_val: &FnValue,
        annotations: &Rc<crate::type_check::AstAnnotations>,
        args: &[Value],
        skip: usize,
    ) -> Option<(Rc<crate::vm::Chunk>, bool)> {
        let n = fn_val.params.len();
        if fn_val.bound.is_some() || n != args.len() + skip || n > 32 {
            return None;
        }
        // 引数を 1 度だけ走査し、`int` の値の位置も覚える（束縛のループが何もしないかを決める・call_speed_plan.md 5-1）
        let mut ints = 0u32;
        for (k, (p, v)) in fn_val.params[skip..].iter().zip(args).enumerate() {
            if !(p.mutable || Self::is_plain_scalar(v)) {
                return None;
            }
            if matches!(v, Value::Int(_)) {
                ints |= 1 << (skip + k);
            }
        }
        let chunk = fn_val.vm_chunk.as_ref()?.lookup(annotations)??;
        let want = (((1u64 << n) - 1) as u32) & !((1u32 << skip) - 1);
        if chunk.param_plain & want != want {
            return None;
        }
        // `float` の仮引数へ来た `int` が無ければ、束縛のループ（昇格だけ）は何もしない。⚠ `copy_stats` の計測では入口を数えるので回す
        let no_bind = !cfg!(feature = "copy_stats") && chunk.param_float & ints == 0;
        Some((chunk, no_bind))
    }

    /// メソッドの近道に載るなら呼ぶメソッド（`try_call_method_direct` と `vm_enter_method` が共有する判定）。汎用の経路の IC の当たりの経路
    /// （`call_instance_method_evaled`）と同じ: レシーバがインスタンス・`copy` でない・IC がこのクラスで当たる・公開・単一の候補・
    /// 最初の仮引数が `self`・`mut self` ならレシーバが可変。
    #[cfg(feature = "vm")]
    fn direct_method(recv: &Value, method_name: &str, cache: &crate::ast::AttrCache) -> Option<Rc<FnValue>> {
        Self::direct_method_with(recv, method_name, cache, None)
    }

    /// [`Self::direct_method`] に、呼び出しの場所の覚え書き（`Chunk::method_fns`・speed_plan.md 3-10）を足したもの。同じクラスの値なら
    /// 覚えたメソッドを返し（IC とメソッドの表の名前引きを飛ばす）、外れたら [`Self::direct_method`] と同じ判定で選んで覚える。
    /// ⚠ `mut self` のメソッドと不変のレシーバの組はレシーバごとに変わるので、当たったときも呼ぶたびに見る。
    #[cfg(feature = "vm")]
    #[inline]
    fn direct_method_with(
        recv: &Value,
        method_name: &str,
        cache: &crate::ast::AttrCache,
        site: Option<&crate::vm::chunk::MethodFnCache>,
    ) -> Option<Rc<FnValue>> {
        let Value::Instance(inst_rc) = recv else { return None };
        if let Some(site) = site {
            let inst = inst_rc.borrow();
            let hit = match &*site.borrow() {
                Some((class, f)) if std::ptr::eq(class.as_ptr(), Rc::as_ptr(&inst.class())) => f.upgrade(),
                _ => None,
            };
            if let Some(f) = hit {
                if f.params[0].mutable && inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                    return None;
                }
                return Some(f);
            }
        }
        let f = Self::direct_method_lookup(recv, method_name, cache)?;
        if let (Some(site), Value::Instance(inst_rc)) = (site, recv) {
            *site.borrow_mut() = Some((Rc::downgrade(&inst_rc.borrow().class()), Rc::downgrade(&f)));
        }
        Some(f)
    }

    /// [`Self::direct_method`] の判定の本体（IC とメソッドの表を引く）。
    #[cfg(feature = "vm")]
    fn direct_method_lookup(recv: &Value, method_name: &str, cache: &crate::ast::AttrCache) -> Option<Rc<FnValue>> {
        let Value::Instance(inst_rc) = recv else { return None };
        if method_name == "copy" {
            return None;
        }
        let inst = inst_rc.borrow();
        // ⚠ アクセスレベルは見ない（`private` / `protected` は型検査が確かめた・call_speed_plan.md 5-5。以前は非公開のメソッドを
        //   検査のある汎用の経路へ回していた）
        cache.get(inst.class_desc().ic_key())?;
        let overloads = inst.class().methods.get(method_name)?;
        if overloads.len() != 1 {
            return None;
        }
        let f = &overloads[0];
        let first = f.params.first().filter(|p| p.name == "self")?;
        if first.mutable && inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
            return None;
        }
        Some(Rc::clone(f))
    }

    /// 近道に載るか（形と `__cast__`）を確かめ、載るならコンパイル済みのチャンク。`skip` はレシーバの仮引数の数（0 か 1）。
    /// ⚠ 外れる呼び出しの費用を小さくするため、引数の確かめをチャンクを引く（`Rc` を 2 つ増やす）より先にする。
    #[cfg(feature = "vm")]
    #[inline]
    fn direct_chunk(&self, fn_val: &Rc<FnValue>, args: &[Value], skip: usize) -> Option<Rc<crate::vm::Chunk>> {
        let params = &fn_val.params;
        if fn_val.bound.is_some() || params.len() != args.len() + skip || params.iter().any(|p| p.variadic) {
            return None;
        }
        if params[skip..].iter().zip(args.iter()).any(|(p, v)| Self::may_cast_on_bind(p, v)) {
            return None;
        }
        match fn_val.vm_chunk.as_ref().map(|shared| shared.lookup(&self.annotations)) {
            Some(Some(Some(chunk))) => Some(chunk),
            _ => None,
        }
    }

    /// 近道の、大域を差し替えてからの束縛・実行・戻り値の昇格（`exec_fn_evaled_recv` ＋ `try_fast_bind` ＋ `run_vm_method` と同じ）。
    #[cfg(feature = "vm")]
    #[allow(clippy::too_many_arguments)]
    fn run_direct(
        &mut self,
        fn_val: &Rc<FnValue>,
        chunk: &Rc<crate::vm::Chunk>,
        self_val: Option<Value>,
        recv_mut: bool,
        args: &mut [Value],
        mut_mask: u32,
        node_id: u32,
        call_span: Option<Span>,
        owner: Option<Rc<crate::interpreter::ClassValue>>,
    ) -> Result<Value, String> {
        let skip = usize::from(self_val.is_some());
        let arg_mut = |i: usize| crate::vm::op::arg_is_mut(mut_mask, i);
        let (wants_copy, disjoint) = self.direct_copy_plan(fn_val, args, skip, recv_mut, mut_mask, node_id);
        let prev_globals = self.switch_globals(fn_val.globals);
        // ⚠ 値は積み場から**移す**（汎用の経路の `try_fast_bind` も同じ）
        let moved = args.iter_mut().enumerate().map(|(i, v)| (std::mem::replace(v, Value::None), arg_mut(i)));
        let bound = match skip {
            0 => self.bind_frame::<false>(fn_val, chunk, &self_val, recv_mut, moved, wants_copy, disjoint),
            _ => self.bind_frame::<true>(fn_val, chunk, &self_val, recv_mut, moved, wants_copy, disjoint),
        };
        let out = match bound {
            Ok((buf, base)) => {
                self.run_vm_method(chunk, buf, base, &self_val, call_span, Some(&fn_val.captured_env), owner)
            }
            Err(e) => Err(e),
        };
        self.switch_globals(prev_globals);
        Ok(crate::interpreter::exec::vars::coerce_binding(fn_val.return_type.as_deref(), out?))
    }

    /// 近道（`run_direct`・コールスタック）のコピーの判定: コピーの判定が要る引数・レシーバがあるか（`try_fast_bind` と同じ）と、重ならない
    /// 引数のフラグ（汎用の経路の `note_disjoint_args` が置くものと同じ表から読む）。`skip` はレシーバの仮引数の数（0 か 1）。
    #[cfg(feature = "vm")]
    fn direct_copy_plan(
        &self,
        fn_val: &FnValue,
        args: &[Value],
        skip: usize,
        recv_mut: bool,
        mut_mask: u32,
        node_id: u32,
    ) -> (bool, u32) {
        let params = &fn_val.params;
        let arg_mut = |i: usize| crate::vm::op::arg_is_mut(mut_mask, i);
        let wants_copy = (skip == 1 && !params[0].mutable && recv_mut)
            || params[skip..].iter().zip(args.iter()).enumerate().any(|(i, (p, v))| Self::arg_wants_copy(p, v, arg_mut(i)));
        let disjoint = if wants_copy && mut_mask & crate::vm::op::MASK_DISJOINT_INFO != 0 && params.len() - skip < 30 {
            // 引数が少ない呼び出しは、コンパイラがフラグを `mut_mask` に詰めている（表を引かない・call_speed_plan.md 7-2）
            match crate::vm::op::packed_disjoint(mut_mask, args.len()) {
                Some(d) => {
                    debug_assert_eq!(d, self.annotations.disjoint_args(node_id) & ((1u32 << args.len()) - 1), "packed disjoint_args of node {node_id}");
                    d
                }
                None => self.annotations.disjoint_args(node_id),
            }
        } else {
            0
        };
        (wants_copy, disjoint)
    }

    /// 呼ばれる側の枠を値の積み場の領域（`vm_stack`）に作り、レシーバと位置引数を束縛する（`try_fast_bind` と近道〔`run_direct`〕）。
    /// 束縛は [`Self::bind_frame_into`]。
    #[allow(clippy::too_many_arguments)]
    fn bind_frame<const HAS_SELF: bool>(
        &mut self,
        fn_val: &Rc<FnValue>,
        chunk: &crate::vm::Chunk,
        self_val: &Option<Value>,
        recv_mut: bool,
        args: impl Iterator<Item = (Value, bool)>,
        wants_copy: bool,
        disjoint: u32,
    ) -> Result<(Vec<Value>, usize), String> {
        let mut buf = std::mem::take(&mut self.vm_stack);
        let base = self.bind_frame_into::<HAS_SELF>(&mut buf, fn_val, chunk, self_val, recv_mut, args, wants_copy, disjoint)?;
        Ok((buf, base))
    }

    /// 呼ばれる側の枠を `buf` の頂上に作り、レシーバと位置引数を束縛して枠の始まりを返す（`try_fast_bind` と近道〔`run_direct`〕）。
    /// `args` はレシーバを除く引数の（値, `mut` の値か）、`wants_copy` はコピーの判定が要る引数・レシーバがあるか、`disjoint` は
    /// 重ならない引数のフラグ。
    /// `HAS_SELF` はレシーバを `self` の仮引数へ束縛するか（レシーバの無い呼び出しの形を別に作る・関数の近道が速い）。
    /// レシーバと引数 1 つずつの束縛の規則は [`Self::bind_self_slot`] / [`Self::bind_call_arg`]（コールスタックの
    /// [`Self::bind_frame_in_place`] と共有する）。⚠ エラーなら作りかけの枠を捨てる（`buf` は呼ぶ前の長さに戻る）。
    #[allow(clippy::too_many_arguments)]
    fn bind_frame_into<const HAS_SELF: bool>(
        &mut self,
        buf: &mut Vec<Value>,
        fn_val: &Rc<FnValue>,
        chunk: &crate::vm::Chunk,
        self_val: &Option<Value>,
        recv_mut: bool,
        args: impl Iterator<Item = (Value, bool)>,
        wants_copy: bool,
        disjoint: u32,
    ) -> Result<usize, String> {
        let params = &fn_val.params;
        let has_self = HAS_SELF;
        let bind_params = if has_self { &params[1..] } else { &params[..] };
        let borrow = wants_copy && chunk.readonly_name && crate::live_tasks::no_live_tasks();
        let base = buf.len();
        buf.resize(base + chunk.n_locals, Value::None);
        let mut slot = 0usize;
        if has_self {
            let self_bound = Self::bind_self_slot(params, self_val.as_ref().unwrap(), borrow, recv_mut);
            if slot < chunk.n_locals {
                buf[base + slot] = self_bound;
            }
            slot += 1;
        }
        for (k, (p, (v, arg_mut))) in bind_params.iter().zip(args).enumerate() {
            let disjoint_here = k < 32 && disjoint & (1 << k) != 0;
            let v = match self.bind_call_arg(chunk, p, v, arg_mut, borrow, disjoint_here) {
                Ok(v) => v,
                Err(e) => {
                    buf.truncate(base);
                    return Err(e);
                }
            };
            if slot < chunk.n_locals {
                buf[base + slot] = v;
            }
            slot += 1;
        }
        if !chunk.captured_slots.is_empty() {
            Self::bind_captures(fn_val, chunk, buf, base);
        }
        Ok(base)
    }

    /// コールスタックの段の枠を、引数が並んでいる所（`buf[base..]`）で作る（speed_plan.md 3-1）: レシーバ（`HAS_SELF` なら
    /// `buf[base]` の空いたスロットへ）と位置引数（`buf[base + HAS_SELF ..]`）を**その場で**束縛し、残りのローカルを `None` で足す。
    /// 束縛の規則は [`Self::bind_frame_into`] と同じ（レシーバは [`Self::bind_self_slot`]、引数は [`Self::bind_call_arg`]。積み場から
    /// 取り出すので数えない持ち手は 0）。`mask` の bit i は引数 i が `mut` の値か。
    /// ⚠ 以前は枠を引数の上に作り、引数を 1 つずつ移して `resize` で埋めていた（`resize` だけで関数の呼び出しの 8%）。
    /// ⚠ エラーなら作りかけの枠を捨てる（`buf` は `base` まで縮む）。
    /// ⚠ `#[inline(always)]`（`vm_push_frame` と同じ理由・呼び手が増えて展開が外れ、関数の呼び出しの 5% になった）。
    #[cfg(feature = "vm")]
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn bind_frame_in_place<const HAS_SELF: bool>(
        &mut self,
        buf: &mut Vec<Value>,
        base: usize,
        fn_val: &Rc<FnValue>,
        chunk: &crate::vm::Chunk,
        self_val: &Option<Value>,
        recv_mut: bool,
        mask: u32,
        wants_copy: bool,
        disjoint: u32,
        no_bind: bool,
    ) -> Result<(), String> {
        let params = &fn_val.params;
        let skip = usize::from(HAS_SELF);
        let borrow = wants_copy && chunk.readonly_name && crate::live_tasks::no_live_tasks();
        if HAS_SELF {
            buf[base] = Self::bind_self_slot(params, self_val.as_ref().unwrap(), borrow, recv_mut);
        }
        // 走査で何もしないと分かった束縛（`plain_chunk` の `no_bind`・call_speed_plan.md 5-1）は、仮引数ごとのループを回さない
        let bind_end = if no_bind { skip } else { params.len() };
        for (k, p) in params[skip..bind_end].iter().enumerate() {
            let at = base + skip + k;
            // コピー・キャスト・検査の要らない仮引数（`Chunk::param_plain`・speed_plan.md 3-10）は、`float` の注釈へ来た `int` を
            // 昇格するだけ（`bind_param_value` の数・文字列の経路・`mut` の仮引数の経路と同じ結果）。⚠ `let` の仮引数は値が数・文字列のときだけ
            // （ほかは下の一般の束縛）。以前は引数ごとに `bind_call_arg` を呼び、値を出し入れしていた（関数の呼び出しの 6.5%）
            let j = skip + k;
            if j < 32 && chunk.param_plain & (1 << j) != 0 && (p.mutable || Self::is_plain_scalar(&buf[at])) {
                // 診断（`copy_stats`）の数え方も汎用の経路（`bind_call_arg` → `bind_param_value`）と同じにする
                if !p.mutable && crate::vm::op::arg_is_mut(mask, k) {
                    use crate::interpreter::copy_stats::{record, CopyKind};
                    if borrow {
                        record(CopyKind::LetParamReadonly, &buf[at], true);
                    }
                    record(CopyKind::LetParam, &buf[at], true);
                }
                if chunk.param_float & (1 << j) != 0 {
                    if let Value::Int(i) = buf[at] {
                        buf[at] = Value::Float(i as f64);
                    }
                }
                continue;
            }
            let v = std::mem::replace(&mut buf[at], Value::None);
            let disjoint_here = k < 32 && disjoint & (1 << k) != 0;
            match self.bind_call_arg(chunk, p, v, crate::vm::op::arg_is_mut(mask, k), borrow, disjoint_here) {
                Ok(v) => buf[at] = v,
                Err(e) => {
                    buf.truncate(base);
                    return Err(e);
                }
            }
        }
        // 残りのローカル（仮引数より多い分）。⚠ 仮引数がローカルの数より多いことは無いはずだが、`bind_frame_into` と同じく
        //   ローカルの外へ束縛した値は捨てる（捨てないと呼ばれる側の積み場の底に残る）
        let end = base + chunk.n_locals;
        if buf.len() > end {
            buf.truncate(end);
        }
        buf.reserve(end - buf.len());
        while buf.len() < end {
            buf.push(Value::None);
        }
        if !chunk.captured_slots.is_empty() {
            Self::bind_captures(fn_val, chunk, buf, base);
        }
        Ok(())
    }

    /// レシーバを `self` の仮引数（`params[0]`）へ束縛する値（[`Self::bind_frame_into`] と [`Self::bind_frame_in_place`] が共有する）。
    /// `let self` は `mut` のレシーバだけ deep_copy（bind_args と同一の規則・6-1・D-8）。
    /// 読むだけの関数（4-3）: `mut` のレシーバを `let self` で受けても複製しない（`borrow`）。
    #[inline(always)]
    fn bind_self_slot(params: &[crate::ast::Param], sv: &Value, borrow: bool, recv_mut: bool) -> Value {
        if borrow && !params[0].mutable && recv_mut {
            use crate::interpreter::copy_stats::{record, CopyKind};
            record(CopyKind::LetSelfReadonly, sv, true);
            record(CopyKind::LetSelf, sv, true);
            clone_recv(sv)
        } else {
            Self::bind_self_value(params[0].mutable, clone_recv(sv), recv_mut)
        }
    }

    /// 高速バインド（タスク #4）: 単純シグネチャの VM 呼び出しで `bind_args` の Vec 確保・名前 clone・
    /// copy/cast の各パスを飛ばし、引数を直接バッファへ束縛する。コピー意味論は `bind_args` ＋ copy ループ
    /// と同一（self 非 mut → deep_copy、let パラメータ + mut 引数 → copy_value）。
    ///
    /// 対応条件（いずれか外れれば `Ok(None)` で一般経路へ）: 可変長なし・キーワード引数なし（既定値・キーワードは
    /// [`Self::positional_evaled`] がそろえる）・実引数数が仮引数数（self 除く）と完全一致・キャスト不要（let パラメータの型注釈と Instance 引数の
    /// クラス名が一致 or 非 Instance）。
    fn try_fast_bind(
        &mut self,
        fn_val: &Rc<FnValue>,
        chunk: &crate::vm::Chunk,
        evaled: &mut [(Option<String>, Value, bool)],
        self_val: &Option<Value>,
        recv_mut: bool,
    ) -> Result<Option<(Vec<Value>, usize)>, String> {
        let params = &fn_val.params;
        let has_self = self_val.is_some() && params.first().is_some_and(|p| p.name == "self");
        let bind_params = if has_self { &params[1..] } else { &params[..] };

        // 単純シグネチャの判定。
        if params.iter().any(|p| p.variadic) {
            return Ok(None);
        }
        if evaled.len() != bind_params.len() {
            return Ok(None);
        }
        if evaled.iter().any(|(k, _, _)| k.is_some()) {
            return Ok(None);
        }
        // キャストの可能性（let パラメータ + 型注釈 + クラス名不一致の Instance 引数）があれば一般経路へ。
        for (p, (_, val, _)) in bind_params.iter().zip(evaled.iter()) {
            if Self::may_cast_on_bind(p, val) {
                return Ok(None);
            }
        }

        // 読むだけの関数へは、`mut` の値を複製せずに渡す（copy_alloc_speed_plan.md 4-3・D-11）。呼ばれた側は受けた値を
        // 書き換えず、中身を外へ出さないので、写しても写さなくても結果は同じ（`crate::readonly_fns`）。
        // ⚠ 走っているタスクがあれば今までどおり複製する（別のスレッドが同じ値を書き換えうる・D-7 / D-8）。
        // 読むだけの関数かは、コンパイルのときに名前の集合を引いた結果（`Chunk::readonly_name`・speed_plan.md 3-1）。
        // ⚠ 以前は複製の起きうる呼び出しのたびに名前をハッシュして引いていた（4-3 の A/B で 4〜11%）。
        // ⚠ 数・文字列（`is_plain_scalar`）は写しても同じ値なので数えない（speed_plan.md 3-1）。以前は `f(1.0)` のように式を渡すと
        //   （式は保守的に `mut`）呼ぶたびに名前の集合を引き、VM の関数呼び出しの 8.6% だった
        let wants_copy = (has_self && !params[0].mutable && recv_mut)
            || bind_params.iter().zip(evaled.iter()).any(|(p, (_, v, arg_mut))| Self::arg_wants_copy(p, v, *arg_mut));
        // 「重ならない引数」のフラグ（4-6）。この呼び出しの引数の配列に置かれたものだけを使う
        let disjoint = if wants_copy && self.pending_disjoint.0 == evaled.as_ptr() as usize && bind_params.len() < 30 {
            self.pending_disjoint.1
        } else {
            0
        };

        // 引数の配列から**移す**（写すと、呼び出しが終わるまで配列がもう 1 つ参照を持ち、Python のオブジェクトの
        // `sys.getrefcount` が CPython より 1 多かった・open_bugs.md #129）
        let args = evaled.iter_mut().map(|(_, v, m)| (std::mem::replace(v, Value::None), *m));
        match has_self {
            true => self.bind_frame::<true>(fn_val, chunk, self_val, recv_mut, args, wants_copy, disjoint).map(Some),
            false => self.bind_frame::<false>(fn_val, chunk, self_val, recv_mut, args, wants_copy, disjoint).map(Some),
        }
    }

    /// 引数 1 つがコピーの判定を要するか（`let` 仮引数へ `mut` の値。数・文字列は写しても同じ値なので数えない）。
    /// `try_fast_bind` と `run_direct` が共有する（speed_plan.md 3-1）。
    fn arg_wants_copy(p: &crate::ast::Param, v: &Value, arg_mut: bool) -> bool {
        !p.mutable && arg_mut && !Self::is_plain_scalar(v)
    }

    /// 位置引数 1 つの束縛（`try_fast_bind` と `run_direct` が共有する・speed_plan.md 3-1）。`borrow` は呼ばれる関数が
    /// 読むだけで走っているタスクが無いか、`disjoint` はこの引数がレシーバ・ほかの引数と重ならないと型検査が言えたか。
    #[allow(clippy::too_many_arguments)]
    fn bind_call_arg(
        &mut self,
        chunk: &crate::vm::Chunk,
        p: &crate::ast::Param,
        v: Value,
        arg_mut: bool,
        borrow: bool,
        disjoint: bool,
    ) -> Result<Value, String> {
        // 読むだけの関数（4-3）: `mut` の値を `let` 仮引数で受けても複製しない（「可変でない値」として束縛する）。
        // ⚠ `__copy__` を持つクラスの値は今までどおり `__copy__` を呼ぶ（利用者のコードが走る）
        let mut skip_copy = borrow && !p.mutable && arg_mut && !self.has_copy_hook(&v);
        // 自分の `mut` 仮引数だけを書き換える関数へ、レシーバ・ほかの引数と重ならない値を渡す（4-6）
        if !skip_copy && !p.mutable && arg_mut && disjoint {
            skip_copy = chunk.confined_writer_name && crate::live_tasks::no_live_tasks() && !self.has_copy_hook(&v);
        }
        if skip_copy {
            use crate::interpreter::copy_stats::{record, CopyKind};
            record(CopyKind::LetParamReadonly, &v, true);
            record(CopyKind::LetParam, &v, true);
        }
        self.bind_param_value(p, v, arg_mut && !skip_copy)
    }

    /// 位置引数 1 つを仮引数 `p` に束縛する値（`try_fast_bind` と、合成した `__init__` の直接格納・10-3 が共有する規則）。
    /// `let` 仮引数 ＋ `mut` の値は `copy_value`（一般経路の複製ループと同一）、それ以外は共有。そのあと `float` 注釈の
    /// 仮引数へ来た `int` を昇格する（案 B・0-B2。⚠ 一般経路の `bind_args` の後のループと同じ規則・同じ位置）。
    /// ⚠ `v` は引数の配列・積み場から移した値を渡すこと（写しを渡すと、作りたての値まで作り直す・`copy_value`）。
    pub(crate) fn bind_param_value(
        &mut self,
        p: &crate::ast::Param,
        v: Value,
        arg_mut: bool,
    ) -> Result<Value, String> {
        // 作り直さない値（`is_plain_scalar`）は、下の検査（Python のオブジェクトか）も複製（`copy_value` が同じ値を返す）も
        // 何もしないので、昇格だけを行う（copy_alloc_speed_plan.md 7-10。生成のたびに仮引数の数だけ通る。以前はこの関数の
        // 自己時間が VM の `Vec3` の生成の 18% だった）。診断の数え方は下と同じにする。
        if Self::is_plain_scalar(&v) {
            if !p.mutable && arg_mut {
                crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetParam, &v, true);
            }
            return Ok(crate::interpreter::exec::vars::coerce_binding(p.type_ann.as_deref(), v));
        }
        Self::check_param_binding(p.mutable, &p.name, &v)?;
        let v = if !p.mutable && arg_mut { self.copy_value(v)? } else { v };
        Ok(crate::interpreter::exec::vars::coerce_binding(p.type_ann.as_deref(), v))
    }

    /// 束縛で値を変えうるか（`let` 仮引数の型注釈とクラス名の違う、`__cast__[T]` を持つクラスのインスタンスと、利用者の `new_type` の値）。起きうるなら一般経路
    /// （`bind_args` の後の自動キャスト）へ回す（`try_fast_bind` と 10-3 が共有する判定）。
    /// ⚠ 以前は `__cast__` を持つかを見ず、`Option[C]`・トレイトの注釈の仮引数はいつも一般経路だった（`let next: Option[Node]` の
    ///   `head = Node(i, head)` が、合成した `__init__` を呼んで連なりを写していた・open_bugs.md の #6・2026-12-23）。
    pub(crate) fn may_cast_on_bind(p: &crate::ast::Param, v: &Value) -> bool {
        let (Some(ta), Value::Instance(rc)) = (&p.type_ann, v) else { return false };
        let inst = rc.borrow();
        let class = inst.class();
        &class.name != ta && ((!p.mutable && class.has_cast_method()) || class.is_user_new_type())
    }

    /// 仮引数 `p` へ束縛する値。`new_type` の値は、型注釈が親の型なら親の型の値（open_bugs.md #44。`mut` の仮引数は呼び出し元と値を
    /// 共有するのでエラー）。型注釈とクラスの違うインスタンスが `__cast__[型]` を持てば、それを呼んだ結果（`mut` の仮引数は変換しない）。
    /// VM の束縛（`exec_fn_bound`）とコンパイル済みの関数・メソッドの束縛（[`Self::bind_native_args`]）の唯一の規則。
    /// ⚠ 静的に決まる引数は、型検査が呼ぶ前に変えるフラグを付ける（`AstAnnotations::arg_cast`）。ここで変えるのは型の分からない引数だけ。
    /// `globals`: 仮引数を宣言した関数の大域（型注釈の名前を引く）。
    pub(crate) fn cast_for_param(&mut self, p: &crate::ast::Param, v: Value, globals: u32) -> Result<Value, String> {
        if !Self::may_cast_on_bind(p, &v) {
            return Ok(v);
        }
        let (Value::Instance(rc), Some(ann)) = (&v, p.type_ann.as_deref()) else { return Ok(v) };
        let class = rc.borrow().class().clone();
        if class.is_user_new_type() {
            let prev = self.switch_globals(globals);
            let steps = if self.overload_param_matches(&v, ann) { None } else { self.new_type_steps_into(rc, ann) };
            self.switch_globals(prev);
            match steps {
                Some(_) if p.mutable => return Err(Self::new_type_to_mut_param(&class)),
                Some(steps) => return self.new_type_value(v, steps),
                None => {}
            }
        }
        if p.mutable {
            return Ok(v);
        }
        match self.cast_method(&class, ann, globals) {
            Some(ov) => self.call_cast(ov, v),
            None => Ok(v),
        }
    }

    /// [`Self::cast_method`] で引いた変換を値 `v` で呼ぶ。
    pub(crate) fn call_cast(&mut self, cast: Vec<Rc<FnValue>>, v: Value) -> Result<Value, String> {
        match cast.as_slice() {
            [one] => self.exec_fn(one.clone(), &[], Some(v), None),
            _ => self.dispatch_overload(cast, &[], Some(v), None),
        }
    }

    /// クロージャの不変キャプチャをフレームの slot へ書き込む（#27-d）。
    ///
    /// ツリーウォークが `captured_env` を base スコープへ注入するのと同じ位置づけ。
    /// **名前で引く**ので `captured_env`（HashMap）の反復順に依存しない。
    /// キャプチャの無い関数では `captured_slots` が空なのでループごと消える。
    ///
    /// ⚠ 値は `clone` するだけでよい。`CapturedVar::Immutable` は
    /// `capture_env` が**生成時に deep_copy 済み**（クロージャ定義時のスナップショット）で、
    /// 呼び出しごとにコピーし直すのはツリーウォークの意味論と違う。
    fn bind_captures(
        fn_val: &Rc<FnValue>,
        chunk: &crate::vm::Chunk,
        buf: &mut [Value],
        base: usize,
    ) {
        if chunk.captured_slots.is_empty() {
            return;
        }
        // 表は関数の値ごとに 1 度だけ、2 回目の呼び出しで作る（`captured_env` を呼ぶたびに名前で引かない・call_speed_plan.md 5-1）。
        // 1 回目（と、チャンクが変わった後の 1 回目）はフラグだけを置いて名前で引く
        let state = match &*fn_val.capture_plan.borrow() {
            Some(p) if p.matches(&chunk.captured_slots) => 2,
            Some(p) if !p.warm => 1,
            _ => 0,
        };
        if state == 0 {
            *fn_val.capture_plan.borrow_mut() = Some(crate::interpreter::value::CapturePlan { items: Vec::new(), warm: false });
            Self::bind_captures_by_name(fn_val, chunk, buf, base);
            return;
        }
        if state == 1 {
            let items = chunk
                .captured_slots
                .iter()
                .map(|(name, slot)| {
                    let src = match fn_val.captured_env.get(name) {
                        Some(CapturedVar::Immutable(v)) => crate::interpreter::value::CaptureSource::Value(v.clone()),
                        Some(CapturedVar::SelfFn) => crate::interpreter::value::CaptureSource::SelfFn,
                        Some(CapturedVar::Sibling(j)) if fn_val.group.is_some() => crate::interpreter::value::CaptureSource::Sibling(*j),
                        _ => crate::interpreter::value::CaptureSource::Skip,
                    };
                    (*slot, name.as_ptr(), src)
                })
                .collect();
            *fn_val.capture_plan.borrow_mut() = Some(crate::interpreter::value::CapturePlan { items, warm: true });
        }
        let plan = fn_val.capture_plan.borrow();
        let Some(plan) = plan.as_ref() else { unreachable!("built above") };
        for (slot, _, src) in &plan.items {
            let v = match src {
                crate::interpreter::value::CaptureSource::Value(v) => v.clone(),
                // 自分の名前（自己再帰）は呼ばれている関数そのもの、組の相手は組から作る（name_scope_plan.md の 3-3）。
                // ⚠ どちらも呼び出しのフレームが持つだけなので循環しない。
                crate::interpreter::value::CaptureSource::SelfFn => Value::Function(crate::interpreter::PtRef::new(fn_val.clone())),
                crate::interpreter::value::CaptureSource::Sibling(j) => match &fn_val.group {
                    Some(g) => g.member_value(*j),
                    None => continue,
                },
                crate::interpreter::value::CaptureSource::Skip => continue,
            };
            let idx = base + *slot as usize;
            if idx < buf.len() {
                buf[idx] = v;
            }
        }
    }

    /// [`Self::bind_captures`] の 1 回目: `captured_env` を名前で引いて置く（表を作る前の今までの手順）。
    fn bind_captures_by_name(fn_val: &Rc<FnValue>, chunk: &crate::vm::Chunk, buf: &mut [Value], base: usize) {
        for (name, slot) in &chunk.captured_slots {
            let v = match fn_val.captured_env.get(name) {
                Some(CapturedVar::Immutable(v)) => v.clone(),
                Some(CapturedVar::SelfFn) => Value::Function(crate::interpreter::PtRef::new(fn_val.clone())),
                Some(CapturedVar::Sibling(j)) => match &fn_val.group {
                    Some(g) => g.member_value(*j),
                    None => continue,
                },
                _ => continue,
            };
            let idx = base + *slot as usize;
            if idx < buf.len() {
                buf[idx] = v;
            }
        }
    }

    /// 評価済み引数リストを用いて関数を実行する。
    ///
    /// 実行フロー:
    /// 1. `bind_args` で引数を仮引数にバインド
    /// 2. グローバルスコープ以外を一時退避し、新しいローカルスコープを構築
    /// 3. メソッド呼び出しの場合は `Self` を現在のクラスにバインド
    /// 4. 関数本体を実行
    /// 5. スコープを復元
    /// 6. 例外が伝播している場合はトレースバックフレームを追加
    ///
    /// - `fn_val`: 実行する関数定義
    /// - `evaled`: 評価済み引数リスト（位置引数は `None`、キーワード引数は `Some(name)`）
    /// - `self_val`: レシーバインスタンス（メソッド呼び出し時は `Some`、通常関数は `None`）
    ///
    /// 戻り値: `Ok(Value)` — `return` 値または `None`。`Err(message)` — ランタイムエラーまたは例外センチネル
    /// 関数を評価済み引数で実行する。
    ///
    /// ⚠⚠ **戻り値の `float` 昇格はここに 1 箇所だけ置く**（案 B・0-B2）。
    /// ツリーウォークも VM も関数呼び出しは最終的にここへ来る
    /// （VM の `Op::Call` → `call_value_evaled` → ここ）ので、`Stmt::Return` と
    /// `Op::Return` の両方に手を入れるより**ずれようがない**。
    pub(crate) fn exec_fn_evaled(
        &mut self,
        fn_val: Rc<FnValue>,
        evaled: &mut [(Option<String>, Value, bool)],
        self_val: Option<Value>,
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        // レシーバの可変性が分からない呼び出し: `let self` は保守的に複製する（6-1）。
        self.exec_fn_evaled_recv(fn_val, evaled, self_val, true, call_span)
    }

    /// インタープリタからコンパイル済みの関数・メソッドへ渡す引数を、宣言（仮引数 `params`）どおりに束縛する
    /// （native_object_access_plan.md 6-3・1-11）。インタープリタの呼び出しと同じ `bind_args`（位置・名前つき引数・既定値・
    /// 個数の検査・`let self` の複製）と、同じ複製（`let` 仮引数 ← `mut` の値は `copy_value`）を通し、宣言の順の値
    /// （`self` を含む）を返す。既定値は定義したモジュールの大域 `globals` で評価する（`exec_fn_evaled` と同じ）。
    /// ⚠ 以前は評価済みの引数を呼び出しの順にそのまま渡しており、`let` で受けても複製せず（§0.3 ⑬）、名前つき引数が
    ///   位置で束縛され（⑭）、既定値を省くと引数の配列の外を読んでいた（⑮）。
    /// `name` という関数へ渡す `mut` の値を、複製せずに渡してよいか（copy_alloc_speed_plan.md 4-3・4-4）:
    /// 読むだけの関数（`crate::readonly_fns`）で、走っているタスクが無い（D-8）。
    /// ⚠ 名前の集合を引くので、**複製が起きる呼び出しでだけ**呼ぶこと。
    pub(crate) fn may_borrow_for(&self, name: &str) -> bool {
        crate::live_tasks::no_live_tasks() && self.readonly_fns.contains(name)
    }

    pub(crate) fn bind_native_args(
        &mut self,
        fn_name: &str,
        params: &[crate::ast::Param],
        globals: u32,
        evaled: &mut [(Option<String>, Value, bool)],
        self_val: Option<Value>,
        recv_mut: bool,
        // 入れ子の関数なら、既定値の式が読む捕捉（full_compile_plan.md 5-5）。最上位の関数は `None`
        captured: Option<&Rc<FnValue>>,
    ) -> Result<Vec<Value>, String> {
        // 位置引数だけで個数が合い、既定値も可変長も無い（大半の呼び出し）: `try_fast_bind` と同じ条件・同じ束縛を、
        // `bind_args` の名前の複製なしで作る（6-3 の A/B で、一般の束縛が呼び出しの費用を 1.7 倍にしたため）。
        let has_self = self_val.is_some() && params.first().is_some_and(|p| p.name == "self");
        let rest = if has_self { &params[1..] } else { params };
        if evaled.len() == rest.len()
            && evaled.iter().all(|(k, _, _)| k.is_none())
            && !params.iter().any(|p| p.variadic)
        {
            // 読むだけの関数へは `mut` の値を複製せずに渡す（`try_fast_bind` と同じ・4-4）
            let wants_copy = (has_self && !params[0].mutable && recv_mut)
                || rest.iter().zip(evaled.iter()).any(|(p, (_, _, arg_mut))| !p.mutable && *arg_mut);
            let borrow = wants_copy && self.may_borrow_for(fn_name);
            let mut out = Vec::with_capacity(params.len());
            if let (true, Some(sv)) = (has_self, self_val) {
                if borrow && !params[0].mutable && recv_mut {
                    crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetSelf, &sv, true);
                    out.push(sv);
                } else {
                    out.push(Self::bind_self_value(params[0].mutable, sv, recv_mut));
                }
            }
            for (p, (_, v, arg_mut)) in rest.iter().zip(evaled) {
                // 引数の配列から移す（`try_fast_bind` と同じ）
                let v = std::mem::replace(v, Value::None);
                Self::check_param_binding(p.mutable, &p.name, &v)?;
                let skip_copy = borrow && !p.mutable && *arg_mut && !self.has_copy_hook(&v);
                if skip_copy {
                    crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetParam, &v, true);
                }
                let bound = if !p.mutable && *arg_mut && !skip_copy { self.copy_value(v)? } else { v };
                out.push(if has_cast_methods() { self.cast_for_param(p, bound, globals)? } else { bound });
            }
            return Ok(out);
        }
        let prev = self.switch_globals(globals);
        let defaults = self.missing_defaults(params, evaled, self_val.is_some(), captured.map(DefaultScope::Fn));
        self.switch_globals(prev);
        let defaults = defaults?;
        let bindings = Self::bind_args(params, evaled, self_val, recv_mut, &defaults)?;
        evaled.iter_mut().for_each(|(_, v, _)| *v = Value::None);
        let mut out = Vec::with_capacity(bindings.len());
        for (name, val, param_mutable, arg_is_mutable) in bindings {
            Self::check_param_binding(param_mutable, &name, &val)?;
            // `exec_fn_evaled` の一般経路の複製ループと同じ規則
            let bound = if !param_mutable && name != "self" && arg_is_mutable { self.copy_value(val)? } else { val };
            out.push(match params.iter().find(|p| p.name == name) {
                Some(p) if has_cast_methods() && name != "self" => self.cast_for_param(p, bound, globals)?,
                _ => bound,
            });
        }
        Ok(out)
    }

    /// [`Self::exec_fn_evaled`] の、レシーバが `mut` の値か（`recv_mut`）が分かる版（6-1・D-8）。
    /// `let self` は `recv_mut` のときだけ複製する。`self_val` が `None` なら `recv_mut` は使わない。
    pub(crate) fn exec_fn_evaled_recv(
        &mut self,
        fn_val: Rc<FnValue>,
        evaled: &mut [(Option<String>, Value, bool)],
        self_val: Option<Value>,
        recv_mut: bool,
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        // 束縛メソッド（`obj.method` を読んだ値・タスク 1-8）は実体へ回す。関数の値を呼ぶ経路は
        // ツリーウォークも VM も組み込み（`sorted(key=)` / `map` …）もここを通る。
        if let Some(bound) = fn_val.bound.clone() {
            return self.call_bound_method(&bound, evaled, call_span);
        }
        // 戻り値の型は関数の値から読む（`Rc` を 1 つ増やすだけ）。⚠ 以前は `return_type`（`Option<String>`）を呼び出しのたびに
        // 写していた（戻り値の型を書いた関数は 1 回ごとに文字列を 1 つ確保・copy_alloc_speed_plan.md 6-3）。
        let declared = Rc::clone(&fn_val);
        // クラスの文脈（10-6）。インスタンスメソッドは `self` のクラス（`run_vm_method` が張る）。
        // それ以外は定義したときのクラス（入れ子の関数）か、クラス経由の呼び出しのクラス。
        // ⚠ `class_call_ctx` は**ここで取り去る**（`Interpreter::class_call_ctx` の doc）。
        let owner = match &self_val {
            Some(Value::Instance(_)) => None,
            _ => match self.class_call_ctx.take() {
                Some(c) => Some(c),
                None => fn_val.owner_class.clone(),
            },
        };
        // ⚠⚠ 本体は**定義したモジュールの大域で**走らせる（`FnValue::globals`・名前空間の分離）。
        //   失敗で抜けるときも戻す。
        let prev_globals = self.switch_globals(fn_val.globals);
        let out = self.exec_fn_evaled_inner(fn_val, evaled, self_val, recv_mut, call_span, owner);
        self.switch_globals(prev_globals);
        let out = out?;
        Ok(crate::interpreter::exec::vars::coerce_binding(
            declared.return_type.as_deref(),
            out,
        ))
    }

    fn exec_fn_evaled_inner(
        &mut self,
        fn_val: Rc<FnValue>,
        evaled: &mut [(Option<String>, Value, bool)],
        self_val: Option<Value>,
        recv_mut: bool,
        call_span: Option<Span>,
        owner: Option<Rc<crate::interpreter::ClassValue>>,
    ) -> Result<Value, String> {
        // Rust で書いた本体（組み込みのクラスのメソッド・full_compile_plan.md 6-1）
        if let Some(body) = fn_val.closure.as_ref().and_then(|c| c.rust) {
            let vals = self.bind_native_args(&fn_val.name, &fn_val.params, fn_val.globals, evaled, self_val, recv_mut, Some(&fn_val))?;
            crate::vm::run::enter_depth(self)?;
            let r = body(self, vals);
            self.call_depth -= 1;
            return r;
        }
        // 機械語の本体を持つ関数は、それを走らせる（full_compile_plan.md 5-5・5-6）
        #[cfg(feature = "native")]
        if let (Some(c), None | Some(Value::Instance(_))) = (&fn_val.closure, &self_val) {
            let owner = match &self_val {
                Some(Value::Instance(inst)) => Some(inst.borrow().class().clone()),
                _ => owner,
            };
            let vals = self.bind_native_args(&fn_val.name, &fn_val.params, fn_val.globals, evaled, self_val, recv_mut, Some(&fn_val))?;
            let prev = self.enter_class(owner);
            let r = self.call_native_closure(&fn_val, c, vals);
            self.leave_class(prev);
            return r.map_err(|e| self.native_call_failed(e, call_span.as_ref()));
        }
        // ── VM チャンクを1回だけ取得（fast/general 両経路で共有） ──
        // 対象: フリー関数（self なし）＋ インスタンスメソッド（self=Instance）。非 Python・クロージャなし。
        // #1 完了により **デバッグ中でも VM を使う**（`vm/run.rs` の `run_stepping` が
        // 文境界で停止判定する）。以前はここでデバッグ中の VM を丸ごと無効化していた。
        // クロージャは**キャプチャの種類を問わず** VM に載る（#27-d 段階 2b）。
        // 不変は `captured_slots` の slot へ値を書き込み、可変は `captured_cells` の
        // セル index へ **`Rc` を共有**する（外側との書き戻りが保たれる）。
        // ⚠⚠ #71: 以前は Python から変換した関数（pandas_import_plan.md の 3-3 で変換器ごと削除）を条件で外して
        // いた。#33 でツリーウォークのフォールバックが消えた後は、ここで偽にすると**そのまま `VmForceError`**
        // になり、`import[py]` の関数呼び出しが**丸ごと死んでいた**（#71 で発見）。
        // ⇒ #56（`is_builtin_callee`・削除済み）・#68（`enum`）と**同型の 5 度目**。
        let vm_eligible = matches!(self_val, None | Some(Value::Instance(_)));
        // 診断フック（#27）: **なぜ VM に載せなかったか**を計上する。
        // `vm_eligible` が偽だと `compile_fn` を呼ばないので bail 統計に現れず、
        // 「クロージャがどれだけツリーウォークへ落ちているか」が測れなかった。
        if crate::interpreter::tw_stats::enabled() && !vm_eligible {
            crate::interpreter::tw_stats::record_ineligible("self-kind");
        }
        let chunk_opt: Option<Rc<crate::vm::Chunk>> = if vm_eligible {
            self.get_or_compile_chunk(&fn_val)
        } else {
            None
        };
        // #25/#33: **フォールバックは存在しない**。関数本体が載らなければ止める。
        // ⚠ `vm_eligible` が偽（クロージャ等）も**失敗として扱う**。そこを見逃すと
        //    「bail 0 なのにツリーウォークが残る」というゲートの穴になる（#27 の `vm_ineligible` 20 件）。
        if chunk_opt.is_none() {
            return Err(crate::vm::not_runnable(&format!("function '{}'", fn_val.name)));
        }
        // キーワード引数・省いた引数を、宣言の順の位置引数にそろえる（2-12。そろえられない形は一般経路がエラーを出す）
        let mut positional = self.positional_evaled(&fn_val.params, evaled, self_val.is_some(), Some(DefaultScope::Fn(&fn_val)))?;
        let out = self.exec_fn_bound(fn_val, positional.as_deref_mut().unwrap_or(evaled), self_val, recv_mut, call_span, owner, chunk_opt);
        if let Some(v) = positional {
            self.recycle_evaled(v);
        }
        out
    }

    /// キーワード引数・省いた引数（既定値）のある呼び出しの引数を、宣言の順の位置引数の配列にする（2-12）。そろえる必要が無い・
    /// そろえられない（可変長・引数の過不足・知らない名前・重複）なら `None`。
    ///
    /// 既定値は**省いた引数の分だけ**、仮引数の順に評価する（今の大域＝関数を定義したモジュールの大域で）。
    /// ⚠ 以前は、引数を渡していても既定値の式を毎回評価していた（known_bugs.md #52。副作用のある既定値が余計に走り、コンパイル済み
    ///   コードの直接呼び出しと食い違った）。
    fn positional_evaled(
        &mut self,
        params: &[crate::ast::Param],
        evaled: &mut [(Option<String>, Value, bool)],
        has_self_val: bool,
        captured: Option<DefaultScope<'_>>,
    ) -> Result<Option<Vec<(Option<String>, Value, bool)>>, String> {
        let has_self = has_self_val && params.first().is_some_and(|p| p.name == "self");
        let rest = if has_self { &params[1..] } else { params };
        let all_positional = evaled.iter().all(|(k, _, _)| k.is_none());
        if (all_positional && evaled.len() == rest.len()) || evaled.len() > rest.len() || rest.iter().any(|p| p.variadic) {
            return Ok(None);
        }
        // 仮引数の番号 → 引数の番号
        let mut given: Vec<Option<usize>> = vec![None; rest.len()];
        // 位置引数は前から順に仮引数へ（書いた位置ではない。名前つき引数の後の `*xs` の要素が、名前つき引数で埋まった仮引数に
        // 当たれば重複・open_bugs.md #38。以前は書いた位置で当て、`k(a=1, *[2, 3])` がエラーにならず a=1, b=2, c=3 になった）
        let mut next_positional = 0;
        for (i, (key, _, _)) in evaled.iter().enumerate() {
            let at = match key {
                None => {
                    next_positional += 1;
                    next_positional - 1
                }
                Some(name) => match rest.iter().position(|p| p.name == *name) {
                    Some(at) => at,
                    None => return Ok(None),
                },
            };
            if given[at].replace(i).is_some() {
                return Ok(None);
            }
        }
        if rest.iter().zip(&given).any(|(p, g)| g.is_none() && p.default.is_none()) {
            return Ok(None);
        }
        let mut out = self.take_evaled_buf();
        for (p, g) in rest.iter().zip(given) {
            out.push(match (g, &p.default) {
                (Some(i), _) => (None, std::mem::replace(&mut evaled[i].1, Value::None), evaled[i].2),
                // 既定値は保守的に mutable 扱い（`bind_args` と同じ）
                (None, Some(e)) => (None, self.eval_default(e, captured)?, true),
                (None, None) => unreachable!("checked above"),
            });
        }
        Ok(Some(out))
    }

    /// 仮引数の既定値の式を評価する。呼ぶたびに、関数を定義したモジュールの大域（呼ぶ側が差し替える）と、関数が捕捉した外側の
    /// ローカル（`captured`）で評価する（open_bugs.md #14・2026-12-15 の利用者の決定「②」）。以前は大域だけで、入れ子の関数の
    /// 既定値が外側の関数のローカルを読むと、型検査は通るのに `NameError` になった。
    /// 捕捉は一時のスコープに置く（`exec_async_assign` が捕捉を見せるのと同じ形）。`mut` の捕捉はセルを共有するので、外側の
    /// 関数が後で書き換えた値が見える（本体と同じ）。
    fn eval_default(
        &mut self,
        expr: &crate::ast::Expr,
        captured: Option<DefaultScope<'_>>,
    ) -> Result<Value, String> {
        // 式を走らせるまでもない `= None`（Rust で書いた本体の省ける引数もこの形）
        if matches!(expr, crate::ast::Expr::None) {
            return Ok(Value::None);
        }
        let (env, group) = match captured {
            Some(DefaultScope::Fn(f)) => (&f.captured_env, f.group.as_ref()),
            Some(DefaultScope::Gen(g)) => (&g.captured_env, g.group.as_ref()),
            None => return self.eval(expr),
        };
        if env.is_empty() {
            return self.eval(expr);
        }
        let saved_floor = self.frame_floor;
        let saved_len = self.scopes.len();
        self.frame_floor = saved_len;
        self.push_scope();
        for (name, cv) in env {
            let var = match cv {
                CapturedVar::Immutable(v) => crate::interpreter::Var::new(v.clone(), false),
                CapturedVar::Mutable(cell) => crate::interpreter::Var::Cell(cell.clone()),
                // 自分の名前・組の相手は呼び出しのときに作る（`bind_captures` と同じ）
                CapturedVar::SelfFn => crate::interpreter::Var::new(
                    match captured {
                        Some(DefaultScope::Fn(f)) => Value::Function(crate::interpreter::PtRef::new(Rc::clone(f))),
                        Some(DefaultScope::Gen(g)) => Value::GeneratorFn(crate::interpreter::PtRef::new(Rc::clone(g))),
                        None => unreachable!("returned above"),
                    },
                    false,
                ),
                CapturedVar::Sibling(j) => match group {
                    Some(g) => crate::interpreter::Var::new(g.member_value(*j), false),
                    None => continue,
                },
            };
            self.declare_var(name.clone(), var);
        }
        let r = self.eval(expr);
        self.scopes.truncate(saved_len);
        self.frame_floor = saved_floor;
        r
    }

    /// 省いた引数の既定値を評価する（`bind_args` に渡す並び）。渡した引数の分は評価せずに領域だけ（使われない・個数のエラーの文言を
    /// 変えないため `Some`）。
    fn missing_defaults(
        &mut self,
        params: &[crate::ast::Param],
        evaled: &[(Option<String>, Value, bool)],
        has_self_val: bool,
        captured: Option<DefaultScope<'_>>,
    ) -> Result<Vec<Option<Value>>, String> {
        if !params.iter().any(|p| p.default.is_some()) {
            return Ok(Vec::new());
        }
        let skip = usize::from(has_self_val && params.first().is_some_and(|p| p.name == "self"));
        let n_positional = evaled.iter().filter(|(k, _, _)| k.is_none()).count();
        let mut out = Vec::with_capacity(params.len());
        for (i, p) in params.iter().enumerate() {
            let is_given = || i < skip + n_positional || evaled.iter().any(|(k, _, _)| k.as_deref() == Some(p.name.as_str()));
            out.push(match &p.default {
                Some(_) if is_given() => Some(Value::None),
                Some(expr) => Some(self.eval_default(expr, captured)?),
                None => None,
            });
        }
        Ok(out)
    }

    /// [`Self::exec_fn_evaled_inner`] の、引数をそろえた後の束縛と実行。
    #[allow(clippy::too_many_arguments)]
    fn exec_fn_bound(
        &mut self,
        fn_val: Rc<FnValue>,
        evaled: &mut [(Option<String>, Value, bool)],
        self_val: Option<Value>,
        recv_mut: bool,
        call_span: Option<Span>,
        owner: Option<Rc<crate::interpreter::ClassValue>>,
        chunk_opt: Option<Rc<crate::vm::Chunk>>,
    ) -> Result<Value, String> {
        // ── 高速バインド（タスク #4）: 単純シグネチャ + キャスト不要なら bind_args を介さず直接実行 ──
        if let Some(chunk) = &chunk_opt {
            if let Some((buf, base)) = self.try_fast_bind(&fn_val, chunk, evaled, &self_val, recv_mut)? {
                return self.run_vm_method(chunk, buf, base, &self_val, call_span, Some(&fn_val.captured_env), owner);
            }
        }

        // 省いた引数の既定値を評価する（self パラメータは常に None）。
        let evaluated_defaults = self.missing_defaults(&fn_val.params, evaled, self_val.is_some(), Some(DefaultScope::Fn(&fn_val)))?;

        let mut bindings = Self::bind_args(
            &fn_val.params,
            evaled,
            self_val.clone(),
            recv_mut,
            &evaluated_defaults,
        )?;
        // 値は `bindings` へ移った。配列に残すと呼び出しの間もう 1 つ参照を持つ（open_bugs.md #129）
        evaled.iter_mut().for_each(|(_, v, _)| *v = Value::None);

        // `let` パラメータ（self 除く）に copy() を適用する。
        // - let param + mutable arg → deepcopy（呼び出し元の mut 変数を保護）
        // - let param + let arg   → コピー不要（呼び出し元が不変ならエイリアス共有で安全）
        // - mut param             → コピー不要（参照共有が意図された動作）
        for binding in &mut bindings {
            let (name, val, param_mutable, arg_is_mutable) = binding;
            Self::check_param_binding(*param_mutable, name, val)?;
            if !*param_mutable && name != "self" && *arg_is_mutable {
                let taken = std::mem::replace(val, Value::None);
                *val = self.copy_value(taken)?;
            }
        }

        // 案 B（0-B2）: `float` 注釈の仮引数へ Int が来たら昇格する。
        // ⚠ 高速経路（`try_fast_bind`）と**同じ規則**にすること。片方だけ直すと
        //   「単純シグネチャのときだけ昇格する」という読めない差になる。
        // ⚠ `self` は注釈を持たないので対象外（`coerce_binding` が `None` で素通しする）。
        for (name, val, _, _) in &mut bindings {
            if let Some(p) = fn_val.params.iter().find(|p| &p.name == name) {
                let taken = std::mem::replace(val, Value::None);
                *val = crate::interpreter::exec::vars::coerce_binding(
                    p.type_ann.as_deref(),
                    taken,
                );
            }
        }

        // 自動キャスト: `let` パラメータに型アノテーションがあり、渡された値がインスタンスで
        // かつ型が異なる場合、__cast__[TypeName] メソッドが定義されていれば自動的にキャストする。
        // `mut` パラメータは自動キャストしない。
        if has_cast_methods() {
            for (name, val, _, _) in &mut bindings {
                if name == "self" {
                    continue;
                }
                if let Some(p) = fn_val.params.iter().find(|p| &p.name == name) {
                    let taken = std::mem::replace(val, Value::None);
                    *val = self.cast_for_param(p, taken, fn_val.globals)?;
                }
            }
        }

        // ── Phase V: バイトコード VM 経路（一般バインド）── 上で取得済みの chunk_opt を再利用。
        // fast-bind に載らなかった呼び出し（キャスト・キーワード引数・デフォルト等）はここで
        // bindings（bind_args + copy + cast 済み）から buffer を埋めて実行する。
        if let Some(chunk) = &chunk_opt {
            let mut buf = std::mem::take(&mut self.vm_stack);
            let base = buf.len();
            buf.resize(base + chunk.n_locals, Value::None);
            for (slot, (_, val, _, _)) in buf[base..].iter_mut().zip(bindings) {
                *slot = val;
            }
            Self::bind_captures(&fn_val, chunk, &mut buf, base); // #27-d
            return self.run_vm_method(chunk, buf, base, &self_val, call_span, Some(&fn_val.captured_env), owner);
        }

        // #33: ツリーウォークのフォールバックは無い。ここへ来るのは `chunk_opt` が None の
        // ときだけだが、それは上の `VmForceError` で既に return 済み（到達不能）。
        unreachable!("chunk_opt is None was already rejected as VmForceError")
    }
    /// 束縛メソッド（`obj.method` を読んだ値）を呼ぶ（python_builtins_plan.md のタスク 1-8）。
    ///
    /// `obj.method(..)` と同じ判定で同じ実体を走らせる:
    /// - レシーバが不変（`let` の束縛・`freeze` の後）なら `mut self` のメソッドは呼べない
    ///   （`eval_method_call` と同じ文言）。⚠ 束縛すること自体はエラーにしない（関数の値が不変であることと、
    ///   その関数がレシーバを書き換えることは両立する。書き換えが起きるのは呼んだときだけ）
    /// - オーバーロードは `dispatch_overload_evaled`
    /// - ネイティブのメソッド（`--compile` したクラス）はそちらへ
    /// ⚠ アクセス制御は**読んだ時点で**見ている（`get_attr_val`）。呼ぶ時点では見ない — クラスの中で
    ///   `self._key` を渡したコールバックが、外（`sorted` の中など）で呼ばれても止めない（字句の規則）。
    pub(crate) fn call_bound_method(
        &mut self,
        bound: &crate::interpreter::value::BoundMethod,
        evaled: &mut [(Option<String>, Value, bool)],
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        use crate::interpreter::value::BoundTarget;
        let receiver = bound.receiver.clone();
        let methods = match &bound.target {
            BoundTarget::Methods(m) => m,
            // `class_method` は `C.m(..)` と同じ入口（クラスを第 1 引数に足す・open_bugs.md の #82）
            BoundTarget::Class(m) => return self.eval_method_call_full(receiver, &m[0].name, evaled.to_vec(), None),
            // `gen` メソッドは `obj.gen_m(..)` と同じく不変性で振り分けない（直接呼びも振り分けない）。
            // レシーバが `mut` の値かは分からないので `let self` は保守的に複製する（`exec_fn_evaled` と同じ `true`・6-1）。
            BoundTarget::Gen(g) => return self.exec_generator_evaled(g.clone(), evaled.to_vec(), Some(receiver), true),
            // 組み込みの値のメソッドは名前で同じ入口へ（`xs.append(..)` と同じ・タスク 1-10）。
            BoundTarget::Builtin(name) => return self.eval_method_call_full(receiver, name, evaled.to_vec(), None),
        };
        let method_name = methods[0].name.clone();
        // ネイティブのメソッド: `obj.m(..)`（`call_instance_method_evaled`）と同じ入口・同じ順序（不変性で振り分ける前）。
        // `recv_mut` は上の `Gen` と同じく保守的に `true`。
        if let Some(result) = crate::interpreter::native_api::try_dispatch_native_method_evaled(
            self,
            receiver.clone(),
            &method_name,
            evaled,
            true,
        ) {
            return result;
        }
        let [only] = methods.as_slice() else {
            return self.dispatch_method_overload(methods, evaled.to_vec(), receiver, true, call_span);
        };
        if let Value::Instance(inst_rc) = &receiver {
            let immutable = inst_rc.borrow().flags() & crate::interpreter::value::INST_IMMUTABLE != 0;
            if immutable && only.params.first().is_some_and(|p| p.name == "self" && p.mutable) {
                return Err(format!(
                    "TypeError: cannot call mutable method '{method_name}' on immutable instance of '{}'",
                    inst_rc.borrow().class().name
                ));
            }
        }
        self.exec_fn_evaled(only.clone(), evaled, Some(receiver), call_span)
    }

    /// 呼び出し引数式リストを評価してから関数を実行する。`exec_fn_evaled` の呼び出しラッパー。
    ///
    /// - `fn_val`: 実行する関数定義
    /// - `call_args`: 評価前の呼び出し引数リスト（AST の `CallArg`）
    /// - `self_val`: レシーバインスタンス（メソッド用）
    ///
    /// 戻り値: 関数の実行結果（`exec_fn_evaled` と同じ）
    pub(crate) fn exec_fn(
        &mut self,
        fn_val: Rc<FnValue>,
        call_args: &[CallArg],
        self_val: Option<Value>,
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        let mut evaled = self.eval_call_args(call_args)?;
        let callee = Value::Function(crate::interpreter::PtRef::new(fn_val));
        if self_val.is_none() {
            self.check_let_args(&callee, &evaled)?;
        }
        let Value::Function(fn_val) = callee else { unreachable!("built above") };
        self.exec_fn_evaled(fn_val.rc().clone(), &mut evaled, self_val, call_span)
    }

    /// 評価済み引数でジェネレータメソッドを実行する（VM の CallMethod 用）。`exec_generator_evaled` の本体。
    pub(crate) fn exec_generator_evaled(
        &mut self,
        gen_fn: Rc<GeneratorFnValue>,
        evaled: Vec<(Option<String>, Value, bool)>,
        self_val: Option<Value>,
        recv_mut: bool,
    ) -> Result<Value, String> {
        // 既定値は定義したモジュールの大域で評価する（関数の既定値と同じ・open_bugs.md #52。差し替えないと、
        // ほかのモジュールから呼んだときに既定値の中の名前を呼ぶ側の大域で引いて NameError になった）
        let prev = self.switch_globals(gen_fn.globals);
        let evaluated_defaults = self.missing_defaults(&gen_fn.params, &evaled, self_val.is_some(), Some(DefaultScope::Gen(&gen_fn)));
        self.switch_globals(prev);
        let evaluated_defaults = evaluated_defaults?;
        let mut bindings = Self::bind_args(
            &gen_fn.params,
            &evaled,
            self_val.clone(),
            recv_mut,
            &evaluated_defaults,
        )?;

        // `let` パラメータ（self 除く）に copy() を適用する
        // let param + mutable arg → deepcopy、let param + let arg → スキップ
        // ⚠ ジェネレータ関数の引数は Python のオブジェクトでも `let` で受けられる（`gen` の引数は `mut` にできないので・pandas_import_plan.md
        //   の 2-13・D-3 の例外）。⇒ Python のオブジェクトの検査（`check_param_binding`）をしない
        for binding in &mut bindings {
            let (name, val, param_mutable, arg_is_mutable) = binding;
            if !*param_mutable && name != "self" && *arg_is_mutable {
                *val = self.copy_value(val.clone())?;
            }
        }

        // ── VM 経路（タスク #8）: 本体をバイトコードへ載せ、**中断可能なフレーム**を作る ──
        // 対象: フリージェネレータ（self なし）＋ Instance レシーバのジェネレータメソッド。
        // クロージャキャプチャあり・非対応構文（`Self` 参照等）はツリーウォークへフォールバック。
        // ⚠ B13 段階 E で `captured_env.is_empty()` の条件を外した。捕捉は既存のセル／slot
        //   機構でそのまま扱える（不変は slot、可変はセル共有）。
        let vm_eligible = matches!(self_val, None | Some(Value::Instance(_)));
        if vm_eligible {
            // 機械語の本体を持つなら、それを中断できるフレームで走らせる（full_compile_plan.md 5-7）
            #[cfg(feature = "native")]
            if let Some(c) = gen_fn.closure.clone() {
                let args = bindings.into_iter().map(|(_, v, _, _)| v).collect();
                let body = crate::interpreter::native_api::gen_frames::NativeGen::new(gen_fn.clone(), c, args);
                return Ok(self.new_generator(&gen_fn, &self_val, GenBody::Native(body)));
            }
            #[cfg(feature = "vm")]
            if let Some(chunk) = self.get_or_compile_gen_chunk(&gen_fn) {
                return self.make_vm_generator(&gen_fn, chunk, bindings, &self_val);
            }
        }
        // #3/#33: フォールバックは存在しない（ジェネレータ本体もツリーウォークごと削除）。
        Err(crate::vm::not_runnable(&format!("generator '{}'", gen_fn.name)))
    }

}

/// コールスタックに積む段の、呼ぶ側の積み場での位置（[`Interpreter::vm_push_frame`]）。
#[cfg(feature = "vm")]
struct FrameAt<'a> {
    /// 位置引数の始まり。
    split: usize,
    /// 戻り値を置く位置（`vm::run::CallFrame::result_at`）。
    result_at: usize,
    /// レシーバを積み場から取り出したか（`CallMethod`。枠はそのスロットから始まる）。偽なら枠の変数のレシーバ（`CallMethodLocal`）か関数。
    take_recv: bool,
    /// 呼んだ位置（呼ぶ側の `chunk.spans` の番号・無ければ `vm::run::NO_CALL_SPAN`）と、その位置（深さの上限で止まったときの
    /// トレースバック用）。
    span_idx: u32,
    call_span: Option<&'a Span>,
}

/// レシーバの値のコピー（`v.clone()` と同じ結果）。インスタンスは参照カウントを足してスロットごと写す（call_speed_plan.md 5-1）。
/// ⚠ `Value::clone` は種類の 1 バイトと `Rc` の 8 バイトを一時領域に別々に書き、段を積む途中でそれを 16 バイトずつ読み直して
///   止まっていた（メソッドの呼び出しの 6%）。
#[inline(always)]
fn clone_recv(v: &Value) -> Value {
    match v {
        Value::Instance(rc) => {
            // SAFETY: `rc` は生きている `Rc`。参照カウントを 1 足したので、`Rc` のコピーを 1 つ持ってよい（`Rc::clone` と同じ）
            unsafe {
                rc.increment_strong_count();
                std::ptr::read(v)
            }
        }
        _ => v.clone(),
    }
}

/// `buf.insert(at, Value::None)` / `buf.insert(at, Value::Function(f))` と同じ結果で、値を空けたスロットへ直接書く（call_speed_plan.md 5-1）。
/// ⚠ `Vec::insert` は値を一時領域に組んでからスロットへ写す形になり、書いたばかりの値を読み直して止まっていた（4〜5%）。
#[cfg(feature = "vm")]
#[inline(always)]
fn insert_value(buf: &mut Vec<Value>, at: usize, v: Option<Rc<FnValue>>) {
    let n = buf.len();
    assert!(at <= n, "insert_value: index {at} > len {n}");
    buf.reserve(1);
    // SAFETY: `reserve(1)` でスロットが 1 つ空いている。`at..n` を 1 つ上へ動かしてから `at` に書き、長さを伸ばす（途中で抜けない）
    unsafe {
        let p = buf.as_mut_ptr();
        std::ptr::copy(p.add(at), p.add(at + 1), n - at);
        match v {
            None => std::ptr::write(p.add(at), Value::None),
            Some(f) => std::ptr::write(p.add(at), Value::Function(crate::interpreter::PtRef::new(f))),
        }
        buf.set_len(n + 1);
    }
}

/// `buf.push(Value::None)` と同じ結果で、`None` を積み場の次のスロットへ直接書く（call_speed_plan.md 5-1・[`insert_value`] の注意）。
#[inline(always)]
fn push_none(buf: &mut Vec<Value>) {
    buf.reserve(1);
    let n = buf.len();
    // SAFETY: `reserve(1)` で `n` 番のスロットがある。書いてから長さを伸ばす
    unsafe {
        std::ptr::write(buf.as_mut_ptr().add(n), Value::None);
        buf.set_len(n + 1);
    }
}

/// `vm_push_frame` の `plain`（call_speed_plan.md 5-1）: 引数に確かめの要るものがある・確かめの要らない形（`plain_chunk`）・
/// そのうえ束縛のループが何もしない（`float` の仮引数へ来た `int` が無い）。
#[cfg(feature = "vm")]
const NOT_PLAIN: u8 = 0;
#[cfg(feature = "vm")]
const PLAIN: u8 = 1;
#[cfg(feature = "vm")]
const PLAIN_NO_BIND: u8 = 2;

/// 既定値の式を評価するときに見せる捕捉の持ち主（[`Interpreter::eval_default`]・open_bugs.md #14）。
#[derive(Clone, Copy)]
enum DefaultScope<'a> {
    Fn(&'a Rc<FnValue>),
    Gen(&'a Rc<GeneratorFnValue>),
}
