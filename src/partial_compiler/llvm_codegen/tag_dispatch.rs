// llvm_codegen/tag_dispatch.rs — 呼ぶ側で引数のタグを分けて、具体化した変種を呼ぶ（object_memory_plan.md 3-27 の ⅸ）。
//
// 引数の静的な型が Union の自由関数の呼び出し `f(x)`（`spec.rs` の `SpecPlan::dispatch` が決める）を、実行時の値のタグで分ける:
// - `int` / `float`: 生の値で、`f$as.int` / `f$as.float` を呼ぶ
// - このモジュールのクラス: タグがインスタンスで型記述子が合えば（`emit_tag_is`）、ハンドルのまま `f$as.C` を呼ぶ（本体は具象のクラスの仮引数の経路）
// - ほか（`None`・`str`・ボックス入りなど）: 今までどおり元の関数 `f`（ハンドル）
// 呼び出し規約は変わらない（変種は 3-4 の ⅴ で作っていたもの）。
//
// タグの読み方:
// - 引数がタグ付きのローカル（`for x in <list[Any]>` の変数・3-27 の ⅲ / ⅳ）なら、その 16 バイトを読む（ハンドルを作らない）。元の関数へ渡すときだけ
//   安全網のハンドルにする（[`GenCtx::tagged_view_handle`]）
// - ほかの引数は評価したハンドルの値のタグと中身を `CB_HANDLE_TAGGED` で書いてもらう（借りる・引数のハンドルは呼び出しの間生きている）
//
// ⚠ 変種の本体は元の関数と同じ AST で、仮引数の注釈だけが違う。値が要素の型に決まった枝だけが変種を呼ぶので、結果は元の関数と同じ。

use crate::ast::{CallArg, Expr};

use super::*;

impl<'a> GenCtx<'a> {
    /// 呼び出し `func(..)`（`func` の式のポインタ）をタグで分けるなら、(引数の位置, [(要素の型, 変種のシンボル)])。具体化した変種の本体の中では
    /// 元の関数のシンボルで引く（本体は同じ）。
    pub(super) fn spec_dispatch_at(&self, func_addr: usize) -> Option<spec::Dispatch> {
        let own = self.spec_dispatch.get(&(self.lift_fn.clone(), func_addr));
        own.or_else(|| self.spec_dispatch.get(&(spec::base_symbol(&self.lift_fn).to_string(), func_addr))).cloned()
    }

    /// 自由関数 `name` の呼び出し `func(args)` を、引数のタグで分けて具体化した変種を呼ぶ（このファイルの先頭）。分けない呼び出しなら何も出さずに `None`。
    ///
    /// 例: `acc += inc(x)`（`x` は `list[Union[int, None]]` の `for` の変数）は、タグが `int` なら `inc$as.int(中身)`、ほかは `inc(ハンドル)`
    pub(super) fn gen_tag_dispatch_call(&mut self, name: &str, func: &Expr, args: &[CallArg]) -> Option<(String, Ty)> {
        use crate::interpreter::value::tagged_tag as tg;
        // 静的な型で具体化した変種を呼ぶ呼び出し（変種の本体の中で、元の本体では Union だった引数）は分けない
        if self.typed_mode || self.blk_mode || self.terminated || spec::is_spec_variant(name) {
            return None;
        }
        let (pos, arms) = self.spec_dispatch_at(func as *const Expr as usize)?;
        let ret = self.fn_sigs.get(name)?.ret;
        let arms: Vec<(String, String)> = arms
            .into_iter()
            .filter(|(_, s)| self.module_fns.contains(s.as_str()) && self.fn_sigs.get(s).is_some_and(|g| g.ret == ret))
            .collect();
        if arms.is_empty() {
            return None;
        }
        let arg = args.get(pos)?.expr();
        let view = self.tagged_view_slot(arg);

        let passed = self.passed_mut_locals(args);
        // タグ付きのローカルは評価しない（ハンドルを作らない）: その位置は後で枝ごとに埋める
        let saved = std::mem::replace(&mut self.deferred_arg, if view.is_some() { arg as *const Expr as usize } else { 0 });
        let (mut vals, blocks, temps) = self.gen_module_fn_args(name, args);
        self.deferred_arg = saved;

        let (tag, bits) = match &view {
            Some(slot) => {
                let tag = self.fresh_reg();
                self.ec(&format!("{tag} = load i64, ptr {slot}, align 8"));
                let bp = self.fresh_reg();
                self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {slot}, i64 8"));
                let bits = self.fresh_reg();
                self.ec(&format!("{bits} = load i64, ptr {bp}, align 8"));
                (tag, bits)
            }
            None if vals[pos].1 == Ty::Handle => {
                let out = format!("%_htg{}", self.reg);
                self.reg += 1;
                self.ea(&format!("{out} = alloca [2 x i64], align 8"));
                self.call_cb(CB_HANDLE_TAGGED, &[format!("i64 {}", vals[pos].0), format!("ptr {out}")]);
                let tag = self.fresh_reg();
                self.ec(&format!("{tag} = load i64, ptr {out}, align 8"));
                let bp = self.fresh_reg();
                self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {out}, i64 8"));
                let bits = self.fresh_reg();
                self.ec(&format!("{bits} = load i64, ptr {bp}, align 8"));
                (tag, bits)
            }
            // 生の値で評価できた引数（静的な型は Union でも）: 分けずに元の関数（渡すときにハンドルにする）
            None => {
                let r = self.emit_module_fn_call_with(name, args, &vals, &blocks, None);
                self.finish_dispatch(temps, &passed);
                return Some(r);
            }
        };

        let b_done = self.fresh_blk();
        let mut incoming: Vec<(String, String)> = Vec::new();
        for (member, sym) in &arms {
            let (b_hit, b_next) = (self.fresh_blk(), self.fresh_blk());
            let hit = match member.as_str() {
                "int" | "float" => {
                    let k = if member == "int" { tg::INT } else { tg::FLOAT };
                    let eq = self.fresh_reg();
                    self.ec(&format!("{eq} = icmp eq i64 {tag}, {k}"));
                    eq
                }
                class => {
                    // このモジュールのクラスのインスタンスのタグは必ずインスタンス: ほかのタグは次の枝へ（判定の外れたときの経路を通らない）
                    let is_inst = self.fresh_reg();
                    self.ec(&format!("{is_inst} = icmp eq i64 {tag}, {}", tg::INST));
                    let b_inst = self.fresh_blk();
                    self.br_cond(&is_inst, &b_inst, &b_next);
                    self.start_block(&b_inst);
                    let body = self.fresh_reg();
                    self.ec(&format!("{body} = inttoptr i64 {bits} to ptr"));
                    let h = vals[pos].0.clone();
                    self.emit_tag_is(&tag, &body, class, &mut |s: &mut Self| match &view {
                        Some(_) => {
                            let region = s.begin_fallback_region();
                            let h = s.tagged_view_handle(arg).expect("a tagged view");
                            let r = s.emit_is_type(&h, class);
                            s.end_fallback_region(region);
                            r
                        }
                        None => s.emit_is_type(&h, class),
                    })
                }
            };
            self.br_cond(&hit, &b_hit, &b_next);
            self.start_block(&b_hit);
            let mut v = vals.clone();
            let mut blk = None;
            v[pos] = match member.as_str() {
                "int" => (bits.clone(), Ty::Int),
                "float" => {
                    let f = self.fresh_reg();
                    self.ec(&format!("{f} = bitcast i64 {bits} to double"));
                    (f, Ty::Float)
                }
                _ => {
                    // 型記述子で確かめたブロックを、変種のブロックも受け取る仮引数へ渡す（入口で `CB_INST_BLOCK` を呼ばない）
                    let p = self.fresh_reg();
                    self.ec(&format!("{p} = inttoptr i64 {bits} to ptr"));
                    blk = Some((pos, p));
                    (self.dispatch_handle(arg, view.is_some(), &vals[pos].0), Ty::Handle)
                }
            };
            self.dispatch_blk = blk;
            let (r, _) = self.emit_module_fn_call_with(sym, args, &v, &blocks, None);
            self.dispatch_blk = None;
            incoming.push((r, self.cur_blk.clone()));
            self.br(&b_done);
            self.start_block(&b_next);
        }
        // ほかのタグ: 元の関数
        vals[pos] = (self.dispatch_handle(arg, view.is_some(), &vals[pos].0), Ty::Handle);
        let (r, _) = self.emit_module_fn_call_with(name, args, &vals, &blocks, None);
        incoming.push((r, self.cur_blk.clone()));
        self.br(&b_done);
        self.start_block(&b_done);
        let p = self.fresh_reg();
        let inc: Vec<String> = incoming.iter().map(|(r, b)| format!("[ {r}, %{b} ]")).collect();
        self.ec(&format!("{p} = phi {} {}", llvm_ty(ret), inc.join(", ")));
        self.finish_dispatch(temps, &passed);
        Some((p, ret))
    }

    /// 分けた引数のハンドル: タグ付きのローカルなら安全網のハンドル、ほかは評価したハンドル `h`。
    fn dispatch_handle(&mut self, arg: &Expr, view: bool, h: &str) -> String {
        if view {
            self.tagged_view_handle(arg).expect("a tagged view")
        } else {
            h.to_string()
        }
    }

    /// 呼び出しの後始末（[`GenCtx::gen_module_fn_call`] と同じ）: 一時領域を放し、`mut` で渡したローカルの子の覚えを捨てる。
    fn finish_dispatch(&mut self, temps: Vec<String>, passed: &[String]) {
        for t in temps {
            self.release_temp_owned(&t);
        }
        self.forget_passed_children(passed);
    }
}
