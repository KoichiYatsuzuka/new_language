// llvm_codegen/gens.rs — `gen` の本体を、値を 1 つ渡すたびに中断する関数にする（full_compile_plan.md 5-7・D-15）。
//
// LLVM のコルーチン（`presplitcoroutine`・`llvm.coro.*`）で書く。中断をまたぐ変数とレジスタは LLVM がフレーム（確保した領域）へ移す。
// - 入口 `@{記号}_gen(ptr 引数のハンドルの配列, i32 個数, ptr セル)`: フレームを確保し、最初の `yield` まで走る
// - `yield e`: 値と種類（`arc_format::GEN_*`）をセルへ書いて中断する
// - 再開と後始末は、入口がセルに書いた関数のポインタ（`@_ar_gen_resume` / `@_ar_gen_destroy`・モジュールに 1 つずつ）にフレームを渡す
// - `return`・本体の終わり・例外は、種類（`GEN_DONE` / `GEN_FAILED`）を書いてフレームを放す。例外の中身は `fn` と同じくスレッドの状態にある
// - セルの `throw` が 0 でない再開は、積んである例外を `yield` の位置で投げる（`close()`。囲む `except` / `finally` が走る）
// - 中断したまま捨てるときは、持っているポインタだけを手放してフレームを放す（`finally` は走らせない・VM と同じ）
//
// セルの並びは `native_api/gen_frames.rs` の `GenCell` と同じ。ハンドルはジェネレータごとのアリーナの位置なので、中断をまたいでも変わらない。
// 中断している間に、ほかのコードが共有している値を書き換えうる。⇒ 値をポインタで持つ形は、セルを持つ関数と同じく使わず（`begin_body` の
// `framed`）、本体に `yield` のあるループは、反復の間リストが変わらないことに頼る形を使わない（[`body_yields`]）。

use super::status_ret::EXC_RET_MARK;
use super::*;
use crate::arc_format as a;
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;

/// 生成したコルーチンの属性（モジュールがコルーチンを持つかの目印にも使う）。
const CORO_ATTR: &str = "presplitcoroutine";

/// ジェネレータのセル（`GenCell`）の型とフィールドの番号。
const CELL_TY: &str = "{ i64, i64, ptr, ptr, ptr, i64, ptr, ptr }";
const F_VALUE: usize = 0;
const F_KIND: usize = 1;
const F_FRAME: usize = 2;
const F_RESUME: usize = 3;
const F_DESTROY: usize = 4;
const F_THROW: usize = 5;
const F_ALLOC: usize = 6;
const F_FREE: usize = 7;

/// セルのフィールド `f` の位置を `reg` に求める行。
fn field(reg: &str, f: usize) -> String {
    format!("{reg} = getelementptr inbounds {CELL_TY}, ptr %_gs, i32 0, i32 {f}")
}

/// `gen` の本体 `stmts` のこのフレームに `yield` があるか（中で定義した関数の中は見ない）。
pub(super) fn body_yields(stmts: &[Stmt]) -> bool {
    fn in_expr(e: &Expr) -> bool {
        let mut hit = false;
        crate::expr_walk::each_subpart(e, &mut |part| {
            hit |= match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => in_expr(x),
                SubPart::Body(b) => body_yields(b),
                SubPart::ForTarget(_) => false,
            }
        });
        hit
    }
    stmts.iter().any(|s| {
        let mut hit = matches!(s, Stmt::Yield(..));
        crate::stmt_walk::each_subpart(s, &mut |part| {
            hit |= match part {
                StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e),
                StmtPart::Control(b) => body_yields(b),
                StmtPart::ForTarget(_)
                | StmtPart::ExceptAlias(_)
                | StmtPart::TargetName(_)
                | StmtPart::FnBody { .. }
                | StmtPart::GenBody(_)
                | StmtPart::TypeBody(_)
                | StmtPart::ProtocolBody(_)
                | StmtPart::ModuleBody(_)
                | StmtPart::AsyncBody(_) => false,
            }
        });
        hit
    })
}

/// 本体の戻り（`ret i64 ..`）を、種類を書いてフレームを放す区画への分岐に替える。
fn branch_rets(code: &str) -> String {
    code.split_inclusive('\n')
        .map(|line| match (line.starts_with("  ret i64 "), line.trim_end().ends_with(EXC_RET_MARK)) {
            (false, _) => line,
            (true, false) => "  br label %_gdone\n",
            (true, true) => "  br label %_gfail\n",
        })
        .collect()
}

impl GenCtx<'_> {
    /// `gen name(params): body` の入口と本体。引数は宣言の順で、入れ子の `gen` は後ろに捕まえた値が続く（`lift.rs`）。
    pub(super) fn emit_gen_fn(&mut self, name: &str, params: &[Param], body: &[Stmt]) {
        self.begin_body(name, params, body, true);
        self.in_init = false;
        self.len_ret = false;
        self.ret_counts = (0, 0);
        self.current_fn_ret = Ty::Handle;
        self.own_ret = None;
        self.str_ret = false;
        self.tup_ret = None;
        self.self_rewind = false;
        self.sr_used = false;
        self.cur_fn = name.to_string();
        self.param_classes.clear();
        self.flat_list_params.clear();
        self.set_param_types(params);

        for (i, p) in params.iter().enumerate() {
            self.ec(&format!("%_a{i} = getelementptr inbounds i64, ptr %args, i32 {i}"));
            self.ec(&format!("%_h{i} = load i64, ptr %_a{i}"));
            if self.bind_cell_param(i, p) {
                continue;
            }
            let pt = ann_ty(p.type_ann.as_deref());
            let ptr = self.alloca_var(&p.name, store_ty(pt));
            let v = match pt {
                Ty::Int => self.call_cb(CB_TO_INT, &[format!("i64 %_h{i}")]),
                Ty::Float => self.call_cb(CB_TO_FLOAT, &[format!("i64 %_h{i}")]),
                Ty::Bool | Ty::Handle => format!("%_h{i}"),
            };
            self.store_val(store_ty(pt), &v, &ptr);
        }
        let owned_depth = self.owned_scopes.len();
        self.promote_params(params);
        self.gen_stmts(body);
        self.end_owned_scope(owned_depth);
        self.ret_handle("0");
        self.finish_block_cache();

        // 変数の領域の確保は入口の先頭（LLVM がフレームへ移せる位置）、その初期化はフレームを作った後
        let (allocas, inits): (Vec<&str>, Vec<&str>) = self.alloca_buf.split_inclusive('\n').partition(|l| l.contains(" = alloca "));
        let vis = self.target.export_attr();
        self.fn_defs.push_str(&format!(
            "\ndefine {vis}void @{name}_gen(ptr %args, i32 %_n, ptr %_gs) {CORO_ATTR} {{
entry:
{allocas}  %_gid = call token @llvm.coro.id(i32 0, ptr null, ptr null, ptr null)
  %_gsz = call i64 @llvm.coro.size.i64()
  {alloc_at}
  %_gal = load ptr, ptr %_gap
  %_gmem = call ptr %_gal(i64 %_gsz)
  %_gh = call ptr @llvm.coro.begin(token %_gid, ptr %_gmem)
  {frame_at}
  store ptr %_gh, ptr %_gfr
  {resume_at}
  store ptr @_ar_gen_resume, ptr %_grs
  {destroy_at}
  store ptr @_ar_gen_destroy, ptr %_gds
  {kind_at}
{inits}{code}
_gdone:
  store i64 {done}, ptr %_gk
  br label %_gfree
_gfail:
  store i64 {failed}, ptr %_gk
  br label %_gfree
_gfree:
  %_gm = call ptr @llvm.coro.free(token %_gid, ptr %_gh)
  {free_at}
  %_gff = load ptr, ptr %_gfp
  call void %_gff(ptr %_gm)
  br label %_gend
_gend:
  call void @llvm.coro.end(ptr %_gh, i1 false, token none)
  ret void
}}
",
            allocas = allocas.concat(),
            alloc_at = field("%_gap", F_ALLOC),
            frame_at = field("%_gfr", F_FRAME),
            resume_at = field("%_grs", F_RESUME),
            destroy_at = field("%_gds", F_DESTROY),
            kind_at = field("%_gk", F_KIND),
            inits = inits.concat(),
            code = branch_rets(&self.code_buf),
            done = a::GEN_DONE,
            failed = a::GEN_FAILED,
            free_at = field("%_gfp", F_FREE),
        ));
    }

    /// `yield e`: 値をセルへ書いて中断し、再開したら続ける。
    pub(super) fn gen_yield(&mut self, e: &Expr) {
        let (v, t) = self.gen_expr(e);
        if self.terminated {
            return;
        }
        let (bits, kind) = match t {
            Ty::Int => (v, a::GEN_INT),
            Ty::Float => {
                let r = self.fresh_reg();
                self.ec(&format!("{r} = bitcast double {v} to i64"));
                (r, a::GEN_FLOAT)
            }
            Ty::Bool | Ty::Handle => {
                let h = self.to_handle(&v, t);
                let kind = if self.fresh_regs.contains(&h) { a::GEN_FRESH } else { a::GEN_HANDLE };
                (h, kind)
            }
        };
        let at = self.fresh_reg();
        self.ec(&field(&at, F_VALUE));
        self.ec(&format!("store i64 {bits}, ptr {at}"));
        self.ec(&format!("store i64 {kind}, ptr %_gk"));
        let s = self.fresh_reg();
        self.ec(&format!("{s} = call i8 @llvm.coro.suspend(token none, i1 false)"));
        let (resumed, dropped) = (self.fresh_blk(), self.fresh_blk());
        self.ec(&format!("switch i8 {s}, label %_gend [i8 0, label %{resumed} i8 1, label %{dropped}]"));
        self.terminated = true;

        self.start_block(&dropped);
        self.drop_owned_from(0);
        self.br("_gfree");

        self.start_block(&resumed);
        let (at, thrown, is_thrown) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&field(&at, F_THROW));
        self.ec(&format!("{thrown} = load i64, ptr {at}"));
        self.ec(&format!("{is_thrown} = icmp ne i64 {thrown}, 0"));
        let (exc, cont) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&is_thrown, &exc, &cont);
        self.start_block(&exc);
        self.ec(&format!("store i64 0, ptr {at}"));
        self.note_fail_site();
        self.emit_exception_exit();
        self.start_block(&cont);
    }
}

/// コルーチンを持つモジュールに要る宣言と、フレームを再開・後始末する関数。
pub(super) fn coroutine_helpers(fn_defs: &str) -> &'static str {
    if !fn_defs.contains(CORO_ATTR) {
        return "";
    }
    "
declare token @llvm.coro.id(i32, ptr, ptr, ptr)
declare i64 @llvm.coro.size.i64()
declare ptr @llvm.coro.begin(token, ptr)
declare i8 @llvm.coro.suspend(token, i1)
declare ptr @llvm.coro.free(token, ptr)
declare void @llvm.coro.end(ptr, i1, token)
declare void @llvm.coro.resume(ptr)
declare void @llvm.coro.destroy(ptr)

define internal void @_ar_gen_resume(ptr %h) {
  call void @llvm.coro.resume(ptr %h)
  ret void
}

define internal void @_ar_gen_destroy(ptr %h) {
  call void @llvm.coro.destroy(ptr %h)
  ret void
}
"
}

/// LLVM 22 より前の clang 向けの IR: `llvm.coro.end` が `i1` を返す宣言にする（22 からは `void`）。コルーチンが無ければ `None`。
///
/// 例: `call void @llvm.coro.end(..)` → `%_gce = call i1 @llvm.coro.end(..)`
pub(in crate::partial_compiler) fn with_old_coro_end(ir: &str) -> Option<String> {
    ir.contains(CORO_ATTR).then(|| {
        ir.replace("declare void @llvm.coro.end(", "declare i1 @llvm.coro.end(")
            .replace("  call void @llvm.coro.end(", "  %_gce = call i1 @llvm.coro.end(")
    })
}
