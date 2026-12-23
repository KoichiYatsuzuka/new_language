// vm/run.rs — バイトコード VM のディスパッチループ（Phase V, V-A）。
//
// 値スタックは呼び出し側が持つ単一バッファ（`buf`）を共有し、per-call 確保を避ける。
// フレームローカルは `buf[base .. base+n_locals]`、オペランドスタックはその上（`buf[base+n_locals ..]`）。
//
// 算術・比較は int/float の高速パスを VM ループ内にインライン展開し、それ以外
// （文字列・インスタンス演算子・混在型・ゼロ除算など）は既存の `apply_binop_dyn` へ委譲する。
// 高速パスは `apply_binop` の該当アームと**同一のセマンティクス**（`a + b` 等、オーバーフロー
// 挙動も含め）で書く。属性読み・真偽判定・単項も既存実装へ委譲するので結果はツリーウォークと一致する。

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::BinOp;
use crate::interpreter::value::RaisedError;
use crate::interpreter::{Interpreter, Value, RAISE_SENTINEL};
use crate::interpreter::BindCopy;

use super::chunk::{Chunk, TryDepth};
pub(crate) use super::depth::enter_depth;
use super::op::{Op, Operand};

mod attr_ops;
mod call_ops;
mod exec_op;
mod hot;
mod item_ops;
mod iter_ops;
mod op_helpers;
mod rare_ops;
mod scalar_ops;
mod test_ops;

use self::attr_ops::*;
use self::call_ops::*;
use self::exec_op::*;
use self::item_ops::*;
use self::iter_ops::*;
use self::op_helpers::*;
use self::rare_ops::*;
use self::scalar_ops::*;
use self::test_ops::*;

/// 1 命令実行後の制御フロー。
enum Flow {
    /// 次の命令へ（ip += 1）。
    Next,
    /// 次の命令へ（ip += 1）。**ただし直前に他のコードを実行した**（呼び出し系 op）。
    ///
    /// `Next` と分けているのは、呼び出しの中で `break_point` が発火して
    /// **デバッグセッションが始まっている可能性がある**のがここだけだから（#1）。
    /// このフレームは既に走り始めているので `run` 入口の判定を通過済みで、
    /// ここで拾わないと停止判定を持たないまま最後まで走ってしまう。
    /// 呼び出しは元々数百 ns かかるので、この再判定のコストは無視できる。
    NextAfterCall,
    /// 絶対 index へジャンプ。
    Jump(usize),
    /// `yield` で**中断**する（bug_fix.md B13）。産出値を持つ。
    ///
    /// ⚠ これが出るのはジェネレータ本体のチャンクだけ。段階 A で
    /// 「`yield` は `gen` 本体の直下だけ」を静的に保証してあるので、
    /// **中断は `run_dispatch` を 1 回抜けるだけ**で済む。
    Suspend(Value),
    /// 関数から値を返す。
    Return(Value),
    /// 呼ばれる側のフレームを `interp.vm_frames` に積んだ（コールスタック・speed_plan.md 3-1）。ループが今のフレームの状態を
    /// その記録へ移し、呼ばれる側の 0 番目の命令へ進む（[`enter_frame`]）。
    /// ⚠ 出すのは `exec_op::<true>`（`run_normal`）だけ。ほかのループは今までどおり Rust の再帰で呼ぶ。
    Enter,
}

/// コールスタックへ関数を積もうとした結果（`Interpreter::vm_enter_fn` / `vm_enter_fn_shaped`・speed_plan.md 3-10）。
pub(crate) enum EnterCall {
    /// 近道に載らない（何も変えていない・呼ぶ側は汎用の経路へ）。
    NotTaken,
    /// 段を積んだ（呼ぶ側のループが呼ばれる側の 0 番目の命令へ進む）。
    Entered,
    /// 積まずに呼び終えた（`__cast__` の要る呼び出しを一般の束縛で呼んだ）。戻り値は関数の値の位置に置いてある（積み場は
    /// `split` の長さ）。⚠ 値を持たせないのは、`exec_op` のアームに後始末のコードを展開しないため（vm-pitfalls §2）。
    Done,
}

/// 呼び出しの位置を持たない呼び出し（メソッド）の [`CallFrame::span_idx`]。
pub(crate) const NO_CALL_SPAN: u32 = u32::MAX;

/// コールスタックの 1 段（speed_plan.md 3-1）: `run_normal` の中で呼んだ Arrow の関数・メソッドの、**呼んだ側の続きの状態**と、
/// 抜けるときに戻すオブジェクト。
///
/// 以前は呼び出しのたびに `run_vm_method` → `vm::run` → `run_dispatch` → `run_normal` と Rust の関数を入れ直し、呼ばれる側の
/// ディスパッチループを新しく始めていた（入口の判定・大きなループ関数のフレーム・値の積み場の出し入れを毎回払う）。今は
/// `Op::Call` / `Op::CallMethod(Local)` の近道に載る呼び出しは、同じループの中でこの記録を積んで呼ばれる側へ進み、`Return` で
/// 降ろして呼んだ側の続きへ戻る（CPython 3.11 以降と同じ形）。
///
/// ⚠ 入る・抜ける手順は汎用の経路（`run_direct` → `run_vm_method` → `vm::run`）と**同じ順**にする（`Interpreter::vm_push_frame`・
///   [`pop_frame_ok`] / [`pop_frame_err`]）。大域の差し替え・クラスの文脈・呼び出し名（デバッガの深さとトレースバック）・
///   再帰の深さ・戻り値の昇格・エラーのトレースバックの枠。
/// ⚠ 呼ばれる側の枠は呼んだ側と**同じ積み場**（`buf`）の上に作る（以前は呼び出しごとに別の `Vec`）。位置は全部 `buf` の
///   絶対位置なので（`Handler::stack_len` も）、そのまま成り立つ。
/// ⚠ 各ループは入口の高さ（`floor`）より上の段だけを扱う。Rust を経由する呼び出し（`sorted(key=)`・`__init__`・特殊メソッド・
///   ジェネレータの再開・コンパイル済みコードからの呼び戻し）は今までどおり新しいループを始め、その中で積んだ段は抜ける前に
///   全部降ろす。
pub(crate) struct CallFrame {
    /// 呼んだ側のチャンク。⚠ 生ポインタ: 入口のチャンク（`run_normal` の引数で、ループの間ずっと借りている）か、一つ下の段の
    /// `callee` が持っている（段は積んだ逆の順にしか降ろさない）。
    pub(crate) chunk: *const Chunk,
    /// 呼んだ側の、呼び出しの命令の位置（戻ったら次の命令から）。
    pub(crate) ip: usize,
    /// 積んでいる間は呼んだ側の枠の始まり（`exec_op` が積んだ直後だけ、呼ばれる側の枠の始まり。[`enter_frame`] が入れ替える）。
    pub(crate) base: usize,
    /// 呼ばれる側のチャンク（走っている間、生かしておく）。トレースバックの枠と `Interpreter::current_call_name` が読む関数の名前も
    /// ここにある（[`Chunk::fn_name`]）。段に積む呼び出しは、名前のスタック（`Interpreter::call_stack`）に名前を写さない（呼ぶたびの
    /// 文字列のコピーが 9 ns だった・call_speed_plan.md 1-1）。
    /// ⚠ 以前は呼んだ式の名前へのポインタを段の記録に持ち、`cb(1)` で呼んだ関数の枠が `in cb` になっていた（CPython は関数の名前・
    ///   open_bugs.md の #12・2026-12-23）。
    pub(crate) callee: Rc<Chunk>,
    /// レシーバ（メソッド）。汎用の経路と同じく、呼び終えて大域を戻すまで持っている。⚠ この段のクラスの文脈もここから決まる
    /// （`Interpreter::class_context`・call_speed_plan.md 5-5。以前は呼ぶ前の文脈を `prev_class` に覚えて張り替えていた）。
    /// レシーバの無い呼び出しは `None`、ただしメソッドの中で定義した関数は定義したときのクラス（`Value::Class`・`FnValue::owner_class`）。
    /// ⚠ 段の記録は関数の値を持たない（戻り値の昇格は呼ばれる側のチャンクの `Chunk::ret_float`・call_speed_plan.md 6-1）。
    pub(crate) self_val: Option<Value>,
    /// 呼ぶ前の大域。
    pub(crate) prev_globals: u32,
    /// 入るとき呼んだ側のハンドラとセルを `Interpreter::vm_saved` へ退けたか（[`enter_frame`]・call_speed_plan.md 6-1）。偽なら
    /// 呼んだ側にはどちらも無く、呼ばれる側にもセルが無い（降ろすときハンドラを空にするだけ）。
    /// ⚠ 以前は段の記録が呼んだ側のハンドラとセルの `Vec` を持ち、入る・降ろすたびに入れ替えていた（空でも 48 バイト）。
    pub(crate) saved: bool,
    /// 戻り値を置く位置（呼んだ側の積み場をここまで縮めてから積む。関数・積み場のレシーバは `split - 1`、枠の変数のレシーバは `split`）。
    pub(crate) result_at: usize,
    /// 呼んだ位置（呼んだ側の `chunk.spans` の番号・トレースバックの枠）。無ければ [`NO_CALL_SPAN`]。
    pub(crate) span_idx: u32,
    /// 実行時間分布の計測（`--features prof`）: 抜けるとき呼び出し元の op へ戻す（`vm::run` の入口のガードと同じ）。
    #[cfg(feature = "prof")]
    pub(crate) _prof: crate::prof::CurGuard,
}

/// `Option<Value>` の `None` の種類の 1 バイト（`Value` の種類の番号の空きを使う）。下の `const _` が、この 1 バイトだけで `None` に
/// 読めることを確かめる（[`CallFrame::push_in_place`]）。
const OPT_VALUE_NONE_TAG: u8 = {
    let n = std::mem::ManuallyDrop::new(None::<Value>);
    // SAFETY: `Option<Value>` の先頭の 1 バイトを読むだけ
    unsafe { *(&n as *const std::mem::ManuallyDrop<Option<Value>> as *const u8) }
};
// 段の記録の大きさ（call_speed_plan.md 6-1: 160 → 104 バイト。関数の値・呼んだ側のハンドラとセルの `Vec` を外した。その後、呼び出し名の
// ポインタも外して 88 バイト）。スロットを足すときは
// 積む・降ろす手間が呼び出しのたびに増えることを測ってから直す
// ⚠ 64 ビットの対象だけで見る: `src/vm` は VS Code 拡張の wasm フロントエンド（`wasm32`・ポインタが 4 バイト）にも入るので、
//   そこでは大きさが違う（0.12.0 のリリースで wasm のビルドが止まって見つけた）。
#[cfg(all(not(feature = "prof"), target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<CallFrame>() == 88);
const _: () = {
    let mut m = std::mem::MaybeUninit::<Option<Value>>::zeroed();
    // SAFETY: 0 で埋めたスロットの先頭に種類の 1 バイトを書いて `None` として読む（読めなければコンパイルのエラー）
    unsafe {
        *(m.as_mut_ptr() as *mut u8) = OPT_VALUE_NONE_TAG;
        assert!(m.assume_init_ref().is_none());
    }
};

impl CallFrame {
    /// 段を `frames` の末尾へ**スロットごとに直接書いて**積む（`chunk` / `ip` / `handlers` は [`enter_frame`] が書くまでの仮の値）。
    ///
    /// ⚠⚠ `frames.push(CallFrame { .. })` と書かないこと（call_speed_plan.md 2-3）。記録（88 バイト）をスタックの一時領域に
    ///   8 / 16 バイトずつ書いて組み、`memcpy`（`vcruntime140` の `memmove`・32 バイトずつ読む）でスロットへ写す形になり、書いた直後の
    ///   値を幅の違う読み込みで読み直すので止まる（store forwarding の失敗・関数の呼び出しの約 7%。生成コードで確かめた）。
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn push_in_place(
        frames: &mut Vec<CallFrame>,
        base: usize,
        callee: Rc<Chunk>,
        self_val: Option<Value>,
        prev_globals: u32,
        result_at: usize,
        span_idx: u32,
    ) {
        frames.reserve(1);
        let len = frames.len();
        // SAFETY: `reserve(1)` で `len` 番のスロットは確保してある。全部のスロットを 1 回ずつ書いてから長さを伸ばす（途中で抜ける経路は無い）
        unsafe {
            let slot = frames.as_mut_ptr().add(len);
            std::ptr::addr_of_mut!((*slot).chunk).write(std::ptr::null());
            std::ptr::addr_of_mut!((*slot).ip).write(0);
            std::ptr::addr_of_mut!((*slot).base).write(base);
            std::ptr::addr_of_mut!((*slot).callee).write(callee);
            // ⚠ `None`（関数の呼び出し）は種類の 1 バイトだけを書く（`Option<Value>` を一時領域に組んで 32 バイトで写す形は、
            //   書いたばかりの 1 バイトを 16 バイトで読み直して止まる・関数の呼び出しの 4.6%・call_speed_plan.md 5-1）
            match self_val {
                Some(v) => std::ptr::addr_of_mut!((*slot).self_val).write(Some(v)),
                None => std::ptr::addr_of_mut!((*slot).self_val).cast::<u8>().write(OPT_VALUE_NONE_TAG),
            }
            std::ptr::addr_of_mut!((*slot).prev_globals).write(prev_globals);
            std::ptr::addr_of_mut!((*slot).saved).write(false);
            std::ptr::addr_of_mut!((*slot).result_at).write(result_at);
            std::ptr::addr_of_mut!((*slot).span_idx).write(span_idx);
            #[cfg(feature = "prof")]
            std::ptr::addr_of_mut!((*slot)._prof).write(crate::prof::CurGuard::new());
            frames.set_len(len + 1);
        }
    }
}

/// フレームのセル表を作る（#27-d 段階 2b）。
///
/// - **可変キャプチャ**（`chunk.captured_cells`）は `captured_env` のセルを**そのまま入れる**
///   （`Rc` を clone するだけ＝外側と同じセルを指す）。ツリーウォークが `Var::Cell` を
///   共有するのと同じ効果。
/// - それ以外の index は**呼び出しごとに新しいセル**（入れ子 `fn` に可変キャプチャされる
///   自分のローカル用。呼び出しごとに別のセルになるのもツリーウォークと同じ）。
///
/// ⚠ `n_cells == 0`（大多数の関数）では `Vec::new()` を返すので**確保は起きない**。
#[inline]
pub(crate) fn build_cells(
    chunk: &Chunk,
    captured_env: Option<&std::collections::HashMap<String, crate::interpreter::CapturedVar>>,
) -> Vec<Rc<RefCell<Value>>> {
    if chunk.n_cells == 0 {
        return Vec::new();
    }
    let mut cells: Vec<Rc<RefCell<Value>>> = (0..chunk.n_cells)
        .map(|_| Rc::new(RefCell::new(Value::None)))
        .collect();
    if let Some(env) = captured_env {
        for (name, idx) in &chunk.captured_cells {
            if let Some(crate::interpreter::CapturedVar::Mutable(cell)) = env.get(name) {
                if let Some(slot) = cells.get_mut(*idx as usize) {
                    *slot = cell.clone(); // ⚠ 中身ではなく **Rc を共有**する
                }
            }
        }
    }
    cells
}

/// 例外の処理（`except` の照合と本体・`finally` の例外の経路）の中のフラグ。例外を受けたとき（[`unwind_to_handler`]）に積み、
/// `Op::EndHandling` か巻き戻しで降ろす。降ろすとき `handling::end_handling` で、外側で処理していた例外を戻す（known_bugs.md #63）。
///
/// - `try_id`: 例外を受けた `try` の番号（[`super::chunk::TryRange::id`]）。巻き戻しで、例外の表の範囲より内側のフラグかを決める
///
/// ⚠ `try` の本体はここに積まない（例外の表 `Chunk::try_ranges`・speed_plan.md 3-12。以前は本体ごとに積み降ろししていた）。
/// ⚠ 外側の例外をここに持たせない（`Handler` に解放の処理が付くと、どの呼び出しの終わりも遅くなる）。
pub(crate) struct Handler {
    try_id: u32,
}

impl Handler {
    /// 例外の処理を抜ける（`Op::EndHandling`・巻き戻し）: 外側で処理していた例外を戻す。
    pub(super) fn leave(self) {
        crate::interpreter::handling::end_handling();
    }
}

/// 中断したフレームへ移していた例外の処理を戻す（再開）。
fn resume_handling(frame: &mut Frame) {
    crate::interpreter::handling::put_handling(std::mem::take(&mut frame.handling));
}

/// 中断したフレームの記録を作る（`yield`）。
fn suspend(ip: usize, handlers: Vec<Handler>, cells: Vec<Rc<RefCell<Value>>>) -> Frame {
    let n = handlers.len();
    let handling = crate::interpreter::handling::take_handling(n);
    Frame { ip, handlers, cells, handling }
}

/// チャンク実行の**再開に必要な状態**（bug_fix.md B13 段階 B）。
///
/// 以前は 3 つとも ディスパッチループ の**ローカル変数**だったので、中断して戻ってくる
/// ことが原理的にできなかった。CPython のフレーム（`f_lasti` + ブロック/例外表 +
/// cell/free）と対応する。
///
/// ⚠ オペランドスタックとローカルは `buf[base..]` にあり、**ここには入らない**。
///   中断する側（ジェネレータ）は共有スタックを使わず**自前のバッファ**を持つ
///   （CPython が `gi_iframe` に記憶域を持つのと同じ理由）。
/// ディスパッチループの抜け方（bug_fix.md B13）。
pub(crate) enum RunOutcome {
    /// 本体が最後まで走った（戻り値）。
    Done(Value),
    /// `yield` で中断した。産出値と、再開に要る状態。
    Suspended(Value, Frame),
}

pub(crate) struct Frame {
    /// 次に実行する命令の index（CPython の `f_lasti` 相当）。
    pub(crate) ip: usize,
    /// 例外ハンドラのスタック。中断中も保持しないと `try` の中で yield できない。
    pub(crate) handlers: Vec<Handler>,
    /// セル表（#27-d 段階 2b）。捕捉は既存の `Rc<RefCell<Value>>` をそのまま共有する。
    pub(crate) cells: Vec<Rc<RefCell<Value>>>,
    /// 例外の処理の中で中断したとき、そのフレームが処理している例外（`handling::take_handling`）。
    pub(crate) handling: Vec<Option<Box<RaisedError>>>,
}

impl Frame {
    /// チャンクの先頭から始めるフレームを作る（ジェネレータ生成用）。
    ///
    /// ⚠ `captured_env` を渡すと**可変キャプチャのセルを共有**する（#27-d 段階 2b と同じ機構）。
    ///   ジェネレータのクロージャ化（B13 段階 E）はこれをそのまま使う。
    pub(crate) fn new(
        chunk: &Chunk,
        captured_env: Option<&std::collections::HashMap<String, crate::interpreter::CapturedVar>>,
    ) -> Self {
        Frame { ip: 0, handlers: Vec::new(), cells: build_cells(chunk, captured_env), handling: Vec::new() }
    }
}

/// `chunk` を走らせることを診断に出す（`AR_VM_RUNS=1`・`crate::run_report`）。
#[inline]
fn note_run(interp: &Interpreter, chunk: &Chunk, kind: &str) {
    crate::run_report::note_vm(kind, || {
        let stage = if interp.is_meta_expanding() { "expand" } else { "run" };
        (stage, chunk.spans.first().map_or_else(|| "?".to_string(), |s| format!("{}:{}", s.file, s.line)))
    });
}

/// チャンクを実行する。**入れ子の深さをここで数える**（bug_fix.md B10 系統）。
///
/// ⚠⚠ 以前は上限が**全く無かった**ので、深さ ~134 の再帰で
/// `thread 'main' has overflowed its stack` となり**プロセスごと落ちていた**
/// （トレースバックなし・catch 不能・exit 127）。
///
/// ⚠ **関数呼び出し側（`exec_fn_evaled`）ではなくここで数える**。
/// ジェネレータの本体は `exec_fn_evaled` を通らないので、関数側だけを守っても
/// **再帰するジェネレータが落ちたまま**だった（実測）。チャンク実行は
/// 関数・メソッド・ジェネレータ・最上位の全てが通る絞り所。
/// ⚠ ほかに数えるのはコールスタックに段を積むとき（`Interpreter::vm_push_frame` が同じ [`enter_depth`] を呼び、降ろすときに
///   減らす・speed_plan.md 3-1）。段は Rust のスタックを使わないが、上限の意味（`RecursionError` の深さ）は変えない。
///
/// ⚠ 増減を**このラッパーだけ**で行うのは、本体（`run_frame`。旧 `run_inner` を統合済み）に早期 `return` が
/// 多く、中で増減させると**必ずどこかで戻し忘れる**ため。
pub fn run(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    captured_env: Option<&std::collections::HashMap<String, crate::interpreter::CapturedVar>>,
) -> Result<Value, String> {
    note_run(interp, chunk, "call");
    enter_depth(interp)?;
    // 実行時間分布の計測（`--features prof`）: 抜けるとき呼び出し元の op へ戻す。
    // ⚠ B13 段階 B で `run_inner` を統合（`run_inner` は削除済み）したとき一度落としてしまった。
    //   `--features prof` は既定ビルドで消えるので**コンパイラは何も言わない**——
    //   落とすと `prof_dist.ps1` の計測が黙って壊れる。
    #[cfg(feature = "prof")]
    let _cur = crate::prof::CurGuard::new();
    // ⚠ **ここで `Frame` を作らない**。`Frame` は中断の記録であって実行中の表現では無いので、
    //   新規実行は切り出し前と同じく 3 つのローカルを作って値渡しする。
    //   中断が生まれたときにだけ `Frame` を組み立てる（段階 C）。
    let r = run_dispatch(
        interp, chunk, buf, base,
        0,
        Vec::new(),
        build_cells(chunk, captured_env),
    );
    interp.call_depth -= 1;
    match r {
        Ok(RunOutcome::Done(v)) => Ok(v),
        // ⚠ ここには来ない。段階 A で「`yield` は `gen` 本体の直下だけ」を
        //   静的エラーで保証しているので、非ジェネレータのチャンクに `Yield` は出ない。
        Ok(RunOutcome::Suspended(..)) => {
            Err("RuntimeError: internal: yield outside a generator body".to_string())
        }
        Err(e) => Err(e),
    }
}

/// **中断したフレームから再開**する（B13 段階 B で用意、段階 C から使う）。
///
/// ⚠ 新規実行（[`run`]）と**同じディスパッチループ**を使う。違いは初期値だけ。
/// ⚠ この段階では呼ばれない（中断が存在しないのでフレームも生まれない）。
/// 中断中のフレームの**その位置へ例外を投げ込んで**再開する（bug_fix.md B13 段階 D）。
///
/// `close()` が `GeneratorExit` を投げ込むのに使う。囲む `try` があれば `finally` が走る。
/// ⚠ ハンドラが無ければ本体はそこで終わる（`Ok(None)` 相当）。それが正常な `close`。
pub(crate) fn resume_frame_throwing(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    mut frame: Frame,
    err: &str,
) -> Result<RunOutcome, String> {
    resume_handling(&mut frame);
    // 例外の位置は止まっている `yield`（`frame.ip` はその次）。始まる前（`ip` が 0）なら囲む `try` は無い
    let at = frame.ip.checked_sub(1).unwrap_or(usize::MAX);
    match unwind_to_handler(interp, chunk, buf, base, at, &mut frame.handlers, err) {
        Some(landing) => {
            frame.ip = landing;
            resume_frame(interp, chunk, buf, base, frame)
        }
        // 囲む `try` が無い＝走らせる `finally` も無い。本体はここで終わり。
        None => Ok(RunOutcome::Done(Value::None)),
    }
}

pub(crate) fn resume_frame(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    mut frame: Frame,
) -> Result<RunOutcome, String> {
    // ⚠⚠ **ここでも深さを数える**（bug_fix.md B10）。
    //    再帰するジェネレータは入れ子の分だけここを通るので、`run` だけ守っても
    //    **スタックが満ちてプロセスごと落ちる**。B13 の実装中に実際に再発させ、
    //    `recursion_limit.ar` §5 が捕まえた。
    note_run(interp, chunk, "resume");
    enter_depth(interp)?;
    resume_handling(&mut frame);
    let r = run_dispatch(interp, chunk, buf, base, frame.ip, frame.handlers, frame.cells);
    interp.call_depth -= 1;
    r
}

/// 命令ディスパッチの本体。**新規実行と再開の両方がここを通る**。
///
/// ⚠ 引数を全て**値渡し**にしてあるのは、切り出し前の `run_inner`（削除済み）と**同じコード形状**
/// に保つため（既存の `run_stepping` も同じ形）。`&mut Frame` 越しに毎命令使うと
/// Vec の ptr/len をレジスタに保てなくなる。
///
/// 速度の A/B（別 worktree を cargo に直接ビルドさせて実測。負の対照 ±0.6%）:
///
/// | ベンチ | 切り出し前 → 後 |
/// |---|---|
/// | `bench_for` / `bench_arith` | 変化なし |
/// | `bench_method_call` | **約 4% 速い** |
/// | `bottleneck_bench` | **約 3.5% 遅い** |
///
/// ⚠ 両方向で一貫した符号なのでノイズではないが、**向きが逆**なので
/// 系統的なコストではなくコード配置の差と見ている。B13 全体（段階 A〜E）では
/// 全ベンチが負の対照帯内で、**正反両方向で打ち消し合った**。
///
/// ⚠⚠ **測り方の罠**: 最初の測定は「新しい方だけ exe をコピーする」形で取っていて、
/// Windows Defender が新規ファイルをスキャンする分が B 側にだけ乗り、
/// **一貫して「遅い」という偽の結果**になった（最終的には複製自体がブロックされた）。
/// ⇒ **A/B は両方を cargo に直接ビルドさせる**こと（`git worktree` + 別 target）。
/// ⚠ `Frame` は**中断したときの記録**であって、実行中の表現ではない。
/// ⚠ 中断するとき（段階 C）はここで `Frame` を**組み立ててから**抜けること。
/// 例外を最内ハンドラへ巻き戻し、landing pad の ip を返す（`None` = 伝播）。
///
/// - `chunk` / `base`: 例外が起きた段のチャンクと、その局所変数の始まり
/// - `ip`: 例外が起きた命令の位置（呼び出しの中で起きたなら呼び出しの命令。`close()` なら止まっている `yield`）。
///   この位置を含む `try` の本体を例外の表（`Chunk::try_ranges`・speed_plan.md 3-12）から引く
/// - `handlers`: 例外の処理の中のフラグ（書き換える: 抜ける処理のフラグを降ろし、受けたら受けた `try` のフラグを積む）
///
/// ⚠ 通常のディスパッチと `close()`（中断点への例外注入・段階 D）で**同じ処理を使う**。
///   分けて書くと片方だけ直したときに黙ってずれる。
fn unwind_to_handler(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    ip: usize,
    handlers: &mut Vec<Handler>,
    e: &str,
) -> Option<usize> {
    if e == RAISE_SENTINEL {
        interp.locate_caller_frame(|| failed_site(chunk, ip));
    }
    // `ip` を囲む `try` の本体のうち、いちばん内側のもの。その本体の中で始めた例外の処理（フラグ）は抜ける（外側のフラグは残す）。
    // 受ける `try` が無ければ全部の処理を抜けて伝播する。
    let range = chunk.try_range_at(ip).copied();
    while let Some(h) = handlers.last() {
        if range.is_some_and(|r| !r.encloses(h.try_id)) {
            break;
        }
        handlers.pop().expect("checked above").leave();
    }
    let range = range?;
    // オペランドを本体の入口の深さへ巻き戻し、例外値を積み landing pad へ（処理中のフラグを積む）。
    // 変換できない（active exception なし等）なら伝播する（抜ける例外の処理は終える）。
    let stack_len = match range.depth {
        TryDepth::Fixed(d) => base + chunk.n_locals + d as usize,
        TryDepth::Slot(s) => match &buf[base + s as usize] {
            Value::Int(n) => *n as usize,
            other => unreachable!("SaveStackLen wrote {other:?}"),
        },
    };
    debug_assert!(stack_len <= buf.len(), "try の入口の深さ {stack_len} が今の積み場 {} より深い", buf.len());
    buf.truncate(stack_len);
    // 例外のオブジェクトでないエラー（`IndexError: ..` の文字列）と枠を持たない例外は、失敗した文の位置の枠を持つ例外にする（合う `except` が
    // 無くて抜けたときのトレースバック・open_bugs.md #61）。`raise` 文の例外は自分で位置を持つので足さない
    let Some(exc_val) = interp.vm_begin_handling_at(e, stmt_site(chunk, ip)) else {
        handlers.drain(..).rev().for_each(|h| h.leave());
        return None;
    };
    handlers.push(Handler { try_id: range.id });
    buf.push(exc_val);
    Some(range.handler as usize)
}

/// ディスパッチループの振り分け。
///
/// ⚠⚠ **振り分けは大きなループ関数の外で行う**（`#[inline(always)]`）。ループ関数は `exec_op` を
///   丸ごと展開した大きなフレームを持つので、ループ関数の中から別のループ関数を呼ぶと、再帰の
///   1 段ごとに大きなフレームが 2 つ積まれる。展開中のループ（`run_budgeted`）をそうしたら、
///   デバッグビルドでメタ関数の再帰が深さの上限に届く前にスタックがあふれた（実測）。
#[inline(always)]
fn run_dispatch(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    ip: usize,
    handlers: Vec<Handler>,
    cells: Vec<Rc<RefCell<Value>>>,
) -> Result<RunOutcome, String> {
    // 展開中（メタ関数の本体）は命令数を数えるループへ（D5・`meta_ops_left` の doc）。
    if interp.is_meta_expanding() {
        run_budgeted(interp, buf, Resume { chunk, base, ip, handlers, cells })
    } else {
        run_normal(interp, chunk, buf, base, ip, handlers, cells)
    }
}

/// 通常のディスパッチループ。Arrow の関数・メソッドの呼び出しは、近道に載るものは**このループの中で**フレームを積んで
/// 呼ぶ（[`CallFrame`]・speed_plan.md 3-1）。
fn run_normal(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    mut ip: usize,
    mut handlers: Vec<Handler>,
    mut cells: Vec<Rc<RefCell<Value>>>,
) -> Result<RunOutcome, String> {

    // デバッグセッション中はステップ判定つきのループへ（#1）。
    // ⚠ **通常経路には何も足さない**のがこの分岐の目的。文境界ごとの停止判定を
    // このループに入れると、#12/#2b/#2a で削ったコストを毎命令ぶん戻すことになる。
    if crate::interpreter::debugger::dbg_active() {
        return run_stepping(interp, buf, Resume { chunk, base, ip, handlers, cells });
    }
    // このループが扱うのは、ここより上に積んだ段だけ
    let floor = interp.vm_frames.len();
    let mut chunk = chunk;
    let mut base = base;
    // ⚠⚠ 命令列は `chunk` と別に持つ（段を移るときだけ取り直す）。`chunk` は段を移ると変わるので、`chunk.code[ip]` と書くと
    //   命令のたびに「`chunk` を読む → その命令列の先頭・長さを読む」の 2 段の読み出しが振り分けの経路に乗り、呼び出しの無い
    //   命令まで遅くなった（`field_read` 15 → 18 ns・何もしないループ 6%。生成コードで確かめた）。引数の `chunk` だった
    //   切り出し前は、命令列の先頭・長さをループの外で 1 回だけ読んでいた。
    let mut code: &[Op] = &chunk.code;
    loop {
        // 実行時間分布の計測（`--features prof`）。既定ビルドでは消える。
        // 軽い命令は内側のループで回す（call_speed_plan.md 4-3）。⚠ 命令の数え上げ（`--features prof`）では通らない
        #[cfg(not(feature = "prof"))]
        if hot::starts_hot(&code[ip]) {
            ip = hot::run_hot(chunk, code, buf, base, ip);
        }
        #[cfg(feature = "prof")]
        crate::prof::note_op(&code[ip]);
        // ⚠ `handlers` と `cells` は**別フィールド**なので同時に借りられる。
        let e = match exec_op::<true>(interp, chunk, code, buf, base, ip, &mut handlers, &mut cells) {
            Ok(Flow::Next) => {
                ip += 1;
                continue;
            }
            Ok(Flow::Jump(t)) => {
                ip = t;
                continue;
            }
            Ok(Flow::Return(v)) => {
                if interp.vm_frames.len() == floor {
                    return Ok(RunOutcome::Done(v));
                }
                let v = pop_frame_ok(interp, buf, &mut chunk, &mut base, &mut ip, &mut handlers, &mut cells, v);
                code = &chunk.code;
                buf.push(v);
                ip += 1;
                // 戻った直後の再判定（下の `NextAfterCall` と同じ）
                if crate::interpreter::debugger::dbg_active() {
                    return run_stepping_frames(interp, floor, chunk, buf, base, ip, handlers, cells);
                }
                continue;
            }
            Ok(Flow::Enter) => {
                enter_frame(interp, &mut chunk, &mut base, &mut ip, &mut handlers, &mut cells);
                code = &chunk.code;
                // 束縛の中で利用者のコード（`__copy__`）が `break_point` を呼んだかもしれない（汎用の経路では呼ばれる側の
                // `run_normal` の入口が見ていた）
                if crate::interpreter::debugger::dbg_active() {
                    return run_stepping_frames(interp, floor, chunk, buf, base, ip, handlers, cells);
                }
                continue;
            }
            // ⚠ 再開は `yield` の**次**の命令から。`ip` のままだと同じ yield を無限に繰り返す。
            Ok(Flow::Suspend(v)) => {
                if interp.vm_frames.len() == floor {
                    return Ok(RunOutcome::Suspended(v, suspend(ip + 1, handlers, cells)));
                }
                // ⚠ ここには来ない（`yield` は `gen` 本体の直下だけで、`gen` の本体は段に積まない）。汎用の経路の `vm::run` と
                //   同じく、呼び出しのエラーとして呼んだ側へ渡す
                drop(v);
                let r = unwind_frames(interp, floor, buf, std::mem::take(&mut handlers), std::mem::take(&mut cells), base, yield_outside_gen())?;
                (chunk, base, ip, handlers, cells) = (r.chunk, r.base, r.ip, r.handlers, r.cells);
                code = &chunk.code;
                continue;
            }
            // 呼び出しから戻った直後にデバッグセッションが始まっていることがある
            // （ネストした `break_point`）。**この再判定が無いと、既に走っている VM フレームが
            // 停止判定を持たないまま最後まで走り抜ける**（step-out が効かない実バグだった）。
            // 検査は「呼び出しから戻った直後」だけなので、通常のホット命令には影響しない。
            Ok(Flow::NextAfterCall) => {
                ip += 1;
                if crate::interpreter::debugger::dbg_active() {
                    return run_stepping_frames(interp, floor, chunk, buf, base, ip, handlers, cells);
                }
                continue;
            }
            Err(e) => e,
        };
        match unwind_to_handler(interp, chunk, buf, base, ip, &mut handlers, &e) {
            Some(landing) => ip = landing,
            None => {
                note_error_site(interp, chunk, ip, &e);
                if interp.vm_frames.len() == floor {
                    return Err(e);
                }
                // 呼ばれた側を抜けて、呼んだ側のハンドラを探す（汎用の経路では `run_vm_method` がエラーを返し、呼んだ側の
                // ループがここへ来ていた）
                let r = unwind_frames(interp, floor, buf, std::mem::take(&mut handlers), std::mem::take(&mut cells), base, e)?;
                (chunk, base, ip, handlers, cells) = (r.chunk, r.base, r.ip, r.handlers, r.cells);
                code = &chunk.code;
            }
        }
    }
}

/// `yield` が `gen` の本体の外で起きた（内部のエラー・`vm::run` と同じ文言）。
#[cold]
fn yield_outside_gen() -> String {
    "RuntimeError: internal: yield outside a generator body".to_string()
}

/// エラーで段を降ろしたあとに走らせるフレームの状態（[`unwind_frames`] が返す）。
///
/// ⚠ インライン展開しない関数（[`unwind_frames`]）へループの変数を `&mut` で渡さず、値で受けて値で返す（ポインタを持った変数は
///   レジスタに置けない）。インライン展開する [`enter_frame`] / [`pop_frame_ok`] は `&mut` でよい。
struct Resume<'a> {
    chunk: &'a Chunk,
    base: usize,
    ip: usize,
    handlers: Vec<Handler>,
    cells: Vec<Rc<RefCell<Value>>>,
}

/// `exec_op` が積んだ段（[`Flow::Enter`]）へ入る: 今のフレームの状態をその記録へ移し、呼ばれる側の状態を取り出す。
#[inline(always)]
fn enter_frame<'a>(
    interp: &mut Interpreter,
    chunk: &mut &'a Chunk,
    base: &mut usize,
    ip: &mut usize,
    handlers: &mut Vec<Handler>,
    cells: &mut Vec<Rc<RefCell<Value>>>,
) {
    let f = interp.vm_frames.last_mut().expect("exec_op pushed a frame");
    f.chunk = *chunk as *const Chunk;
    f.ip = *ip;
    std::mem::swap(base, &mut f.base);
    // SAFETY: 呼ばれる側のチャンクは、この段が降ろされるまで `f.callee` が持っている。降ろすとき（`pop_frame_*`）は、
    // 呼んだ側のチャンクへ戻してから `callee` を放す
    let callee: &'a Chunk = unsafe { &*Rc::as_ptr(&f.callee) };
    // 呼んだ側のハンドラ・セルは、あるときだけ退ける（ふつうは空のハンドラの `Vec` をそのまま呼ばれる側が使う・6-1）
    if !handlers.is_empty() || !cells.is_empty() || callee.n_cells != 0 {
        f.saved = true;
        let callee_cells = std::mem::take(&mut interp.vm_next_cells);
        interp.vm_saved.push((std::mem::take(handlers), std::mem::replace(cells, callee_cells)));
    }
    *chunk = callee;
    *ip = 0;
}

/// 降ろす段の呼んだ側のハンドラ・セルを戻す（[`enter_frame`] が退けたなら `vm_saved` から、退けていなければ呼んだ側には
/// どちらも無かった）。`handlers` / `cells` は呼ばれた側のオブジェクト（捨てる。ハンドラは `try` の中から戻ったときだけ残っている。
/// 以前と同じく抜けの処理〔`Handler::leave`〕はしない）。
#[inline(always)]
fn restore_caller_state(
    interp: &mut Interpreter,
    saved: bool,
    handlers: &mut Vec<Handler>,
    cells: &mut Vec<Rc<RefCell<Value>>>,
) {
    if saved {
        let (h, c) = interp.vm_saved.pop().expect("saved with the frame");
        *handlers = h;
        *cells = c;
    } else {
        handlers.clear();
        debug_assert!(cells.is_empty());
    }
}

/// 呼ばれた側が値を返した: 段を降ろして呼んだ側の状態を戻し、呼んだ側へ渡す値を返す（汎用の経路の `vm::run` → `run_vm_method` →
/// `run_direct` → `exec_op` の後半と同じ順）。`*ip` は呼び出しの命令の位置になる（続きは呼ぶ側が +1）。
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn pop_frame_ok<'a>(
    interp: &mut Interpreter,
    buf: &mut Vec<Value>,
    chunk: &mut &'a Chunk,
    base: &mut usize,
    ip: &mut usize,
    handlers: &mut Vec<Handler>,
    cells: &mut Vec<Rc<RefCell<Value>>>,
    v: Value,
) -> Value {
    // ⚠⚠ `vm_frames.pop()` と書かないこと（call_speed_plan.md 2-3）。記録（88 バイト）を `memcpy` で一時領域へ写す形になり、
    //   積んだとき・`enter_frame` が書いた値を幅の違う読み込みで読み直して止まる（[`CallFrame::push_in_place`] と同じ）。
    //   スロットごとに読んでから長さを縮める（⚠ 読み終える前に利用者のコードを走らせうるオブジェクト〔捨てる・`vm_frame_return`〕を呼ばない。
    //   その中で段を積むと同じスロットに上書きされる）。
    let frames = &mut interp.vm_frames;
    let n = frames.len().checked_sub(1).expect("a frame above the floor");
    // SAFETY: `n` 番は積んである段。全部のスロットを 1 回ずつ読み出し（所有するオブジェクトは取り出し）、そのあと長さを `n` にするので、二重に
    //   捨てることも捨て漏れも無い
    let (saved, f_base, f_ip, f_chunk, callee, self_val, prev_globals, result_at) = unsafe {
        let slot = frames.as_ptr().add(n);
        let r = (
            std::ptr::read(std::ptr::addr_of!((*slot).saved)),
            std::ptr::read(std::ptr::addr_of!((*slot).base)),
            std::ptr::read(std::ptr::addr_of!((*slot).ip)),
            std::ptr::read(std::ptr::addr_of!((*slot).chunk)),
            std::ptr::read(std::ptr::addr_of!((*slot).callee)),
            std::ptr::read(std::ptr::addr_of!((*slot).self_val)),
            std::ptr::read(std::ptr::addr_of!((*slot).prev_globals)),
            std::ptr::read(std::ptr::addr_of!((*slot).result_at)),
        );
        frames.set_len(n);
        r
    };
    // SAFETY: 上と同じ（長さを縮めた後だが、まだ何も積んでいないのでスロットはそのまま）
    #[cfg(feature = "prof")]
    let prof = unsafe { std::ptr::read(std::ptr::addr_of!((*frames.as_ptr().add(n))._prof)) };
    // 呼ばれた側のハンドラ・セルを捨て（汎用の経路では呼ばれた側のループを抜けたとき）、呼んだ側のオブジェクトを戻す
    restore_caller_state(interp, saved, handlers, cells);
    let callee_base = std::mem::replace(base, f_base);
    *ip = f_ip;
    // SAFETY: [`CallFrame::chunk`] の doc
    *chunk = unsafe { &*f_chunk };
    interp.call_depth -= 1;
    let v = interp.vm_frame_return(prev_globals, callee.ret_float, buf, callee_base, v);
    // レシーバは大域を戻してから放す（汎用の経路の `run_direct` の引数と同じ）
    drop(self_val);
    // 局所変数の多くは数なので、捨てる関数を呼ばずに縮める（speed_plan.md 3-8）
    truncate_values(buf, result_at);
    // 記録の残り（`pop()` で返した記録を捨てたときと同じ順: 宣言の順に `callee` → `_prof`）
    drop(callee);
    #[cfg(feature = "prof")]
    drop(prof);
    v
}

/// 呼ばれた側がエラーで抜けた: 段を降ろし、呼んだ側の状態と、呼んだ側へ渡すエラー（トレースバックの枠を足したもの）を返す
/// （`run_vm_method` のエラーの経路と同じ）。
fn pop_frame_err<'a>(
    interp: &mut Interpreter,
    buf: &mut Vec<Value>,
    handlers: Vec<Handler>,
    cells: Vec<Rc<RefCell<Value>>>,
    callee_base: usize,
    e: String,
) -> (Resume<'a>, String) {
    let (mut handlers, mut cells) = (handlers, cells);
    let f = interp.vm_frames.pop().expect("a frame above the floor");
    restore_caller_state(interp, f.saved, &mut handlers, &mut cells);
    interp.call_depth -= 1;
    // SAFETY: [`CallFrame::chunk`] の doc
    let caller: &'a Chunk = unsafe { &*f.chunk };
    let call_span = (f.span_idx != NO_CALL_SPAN).then(|| &caller.spans[f.span_idx as usize]);
    let e = interp.vm_frame_exit_failed(buf, callee_base, e, &f.callee.fn_name, call_span);
    interp.switch_globals(f.prev_globals);
    // レシーバは大域を戻してから放す（`pop_frame_ok` と同じ）
    drop(f.self_val);
    buf.truncate(f.result_at);
    (Resume { chunk: caller, base: f.base, ip: f.ip, handlers, cells }, e)
}

/// 呼ばれた側で処理されなかったエラーを、段を降ろしながら呼んだ側のハンドラへ渡す。見つかればその段の状態（`ip` は landing pad）、
/// 入口の高さ（`floor`）まで降りても無ければ `Err`（このループの呼び出し元へ）。`handlers` / `cells` / `callee_base` は抜ける段のオブジェクト。
/// ⚠ 呼ぶ前に、抜ける段のエラーの位置（`note_error_site`）は控えてあること（汎用の経路でも呼ばれた側のループが控えていた）。
#[cold]
#[inline(never)]
fn unwind_frames<'a>(
    interp: &mut Interpreter,
    floor: usize,
    buf: &mut Vec<Value>,
    handlers: Vec<Handler>,
    cells: Vec<Rc<RefCell<Value>>>,
    callee_base: usize,
    e: String,
) -> Result<Resume<'a>, String> {
    let (mut r, mut e) = pop_frame_err(interp, buf, handlers, cells, callee_base, e);
    loop {
        match unwind_to_handler(interp, r.chunk, buf, r.base, r.ip, &mut r.handlers, &e) {
            Some(landing) => {
                r.ip = landing;
                return Ok(r);
            }
            None => {
                note_error_site(interp, r.chunk, r.ip, &e);
                if interp.vm_frames.len() == floor {
                    return Err(e);
                }
                (r, e) = pop_frame_err(interp, buf, r.handlers, r.cells, r.base, e);
            }
        }
    }
}

/// デバッグセッションが始まったときに積んであった段を、上から 1 段ずつステップ判定つきのループで走らせる（#1）。
///
/// 汎用の経路では、呼ばれた側のループがそれぞれ自分で `run_stepping` へ移り、戻った呼んだ側のループも `NextAfterCall` で
/// 移っていた。ここではいちばん上の段を `run_stepping` で最後まで走らせ、段を降ろして呼んだ側の続きを同じく走らせる。
/// ⚠ `run_stepping` は段を積まない（`exec_op::<false>`）ので、デバッグ中の呼び出しは今までどおり Rust の再帰。
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_stepping_frames(
    interp: &mut Interpreter,
    floor: usize,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    ip: usize,
    handlers: Vec<Handler>,
    cells: Vec<Rc<RefCell<Value>>>,
) -> Result<RunOutcome, String> {
    let mut r = Resume { chunk, base, ip, handlers, cells };
    loop {
        let (chunk, base) = (r.chunk, r.base);
        let out = run_stepping(interp, buf, r);
        if interp.vm_frames.len() == floor {
            return out;
        }
        // `run_stepping` が抜けた段のハンドラ・セルは捨て終えている
        r = match out {
            Ok(RunOutcome::Done(v)) => {
                let mut s = Resume { chunk, base, ip: 0, handlers: Vec::new(), cells: Vec::new() };
                let v = pop_frame_ok(interp, buf, &mut s.chunk, &mut s.base, &mut s.ip, &mut s.handlers, &mut s.cells, v);
                buf.push(v);
                s.ip += 1;
                s
            }
            // ⚠ ここには来ない（`run_normal` の `Suspend` と同じ）
            Ok(RunOutcome::Suspended(..)) => unwind_frames(interp, floor, buf, Vec::new(), Vec::new(), base, yield_outside_gen())?,
            // エラーの位置は `run_stepping` が控えてある
            Err(e) => unwind_frames(interp, floor, buf, Vec::new(), Vec::new(), base, e)?,
        };
    }
}

/// 処理されずにフレームを抜けるエラーについて、**失敗した文の位置**を控える（フェーズ10 10-17）。
///
/// ⚠ 以前は関数の中で起きたエラーの traceback の最も内側のフレームが `File "", in f` で、どの行で
///   落ちたかが出なかった（呼び出し元の位置しか分からなかった）。`stmt_spans`（文境界の行テーブル・#1）を
///   `ip` から遡って文の先頭を探し、`Interpreter::error_site` に置く。関数の呼び出し（`run_vm_method`）が
///   最も内側のフレームを作るときに取り去る。
/// ⚠ エラーの経路でしか走らない（通常の実行には何も足さない）。`raise` は自分で位置を持つので見送る。
#[cold]
fn note_error_site(interp: &mut Interpreter, chunk: &Chunk, ip: usize, err: &str) {
    if err == RAISE_SENTINEL {
        // 枠を持たない例外（`raise` 文でなく、送出の場が例外のオブジェクトにしたもの・FFI の戻り値の照合など）は、ここで失敗した文の枠を
        // 足す（open_bugs.md #61）。`raise` 文の例外は自分の枠を持つので触らない
        if let Some(sp) = stmt_site(chunk, ip) {
            interp.add_site_frame_if_bare(sp);
        }
        return;
    }
    interp.error_site = stmt_site(chunk, ip);
}

/// 失敗した `ip` の命令の位置: メソッドの呼び出しは呼んだ位置（`Chunk::ffi_call_info`・関数の呼び出しの枠と同じ位置）、ほかの命令（演算子・
/// 組み込みの呼び出し・添字など）と採番していない合成の呼び出しは、その命令を含む文の位置。
#[cold]
fn failed_site(chunk: &Chunk, ip: usize) -> Option<crate::token::Span> {
    let node_id = match &chunk.code[ip] {
        Op::CallMethod(_, _, _, node_id, _) | Op::CallMethodLocal(_, _, _, _, node_id, _) => Some(*node_id),
        Op::CallMethodKw(i) => Some(chunk.kw_calls[*i as usize].node_id),
        _ => None,
    };
    match node_id.and_then(|id| chunk.ffi_call_info.get(&id)) {
        Some(&(_, span)) => chunk.spans.get(span as usize).cloned(),
        None => stmt_site(chunk, ip),
    }
}

/// `ip` の命令を含む文の位置（`stmt_spans` を遡って文の先頭を探す）。無ければ `None`。
#[cold]
fn stmt_site(chunk: &Chunk, ip: usize) -> Option<crate::token::Span> {
    let mut i = ip.min(chunk.stmt_spans.len().saturating_sub(1));
    loop {
        match chunk.stmt_spans.get(i) {
            Some(&v) if v < crate::vm::chunk::STMT_NO_SPAN => return chunk.spans.get(v as usize).cloned(),
            Some(&crate::vm::chunk::STMT_NO_SPAN) | None => return None,
            _ => {}
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}

/// 命令のたびに `before` を呼ぶディスパッチループ（[`run_budgeted`] / [`run_stepping`] の共通部）。`before` のエラーはそのまま返す
/// （利用者の `try` では受けない）。
///
/// 通常の [`run_normal`] と同じ `exec_op` を回すが、段は積まない（`exec_op::<false>`・呼び出しは Rust の再帰）。
/// ⚠ インライン展開する（[`run_dispatch`] と同じ理由: ループ関数から別のループ関数を呼ぶと、再帰の 1 段ごとに大きなフレームが
///   2 つ積まれる）。
#[inline(always)]
fn run_observed(
    interp: &mut Interpreter,
    buf: &mut Vec<Value>,
    r: Resume,
    mut before: impl FnMut(&mut Interpreter, &mut Vec<Value>, usize) -> Result<(), String>,
) -> Result<RunOutcome, String> {
    let Resume { chunk, base, mut ip, mut handlers, mut cells } = r;
    loop {
        before(interp, buf, ip)?;
        match exec_op::<false>(interp, chunk, &chunk.code, buf, base, ip, &mut handlers, &mut cells) {
            Ok(Flow::Next) | Ok(Flow::NextAfterCall) => ip += 1,
            Ok(Flow::Jump(t)) => ip = t,
            Ok(Flow::Return(v)) => return Ok(RunOutcome::Done(v)),
            Ok(Flow::Enter) => unreachable!("exec_op::<false> does not push frames"),
            Ok(Flow::Suspend(v)) => {
                return Ok(RunOutcome::Suspended(v, suspend(ip + 1, handlers, cells)))
            }
            Err(e) => match unwind_to_handler(interp, chunk, buf, base, ip, &mut handlers, &e) {
                Some(landing) => ip = landing,
                None => {
                    note_error_site(interp, chunk, ip, &e);
                    return Err(e);
                }
            },
        }
    }
}

/// **命令数を数える**ディスパッチループ（展開中だけ・D5・タスク 5-0）。
///
/// 命令のたびに残りの命令数を減らす。使い切ったら
/// 終わらないメタ関数とみなして止める（エディタは打つたびに展開するので、止めないと解析が固まる）。
/// ⚠ 呼び出し先のフレームもそれぞれこのループで回る（入口の判定は `run_dispatch` ごと）。
fn run_budgeted(interp: &mut Interpreter, buf: &mut Vec<Value>, r: Resume) -> Result<RunOutcome, String> {
    run_observed(interp, buf, r, |interp, _, _| {
        if interp.meta_ops_left == 0 {
            return Err(format!(
                "MetaError: a metafunction did not finish within {} steps — it probably loops forever \
                 (the compile-time expander stops it so that the build and the editor do not hang)",
                crate::interpreter::META_OPS_BUDGET
            ));
        }
        interp.meta_ops_left -= 1;
        Ok(())
    })
}

/// **文単位のステップ判定つき**ディスパッチループ（#1）。
///
/// 各命令の実行前に
/// 「その ip が文の先頭なら停止判定」を挟むだけ。位置は**ツリーウォークの `exec()` 冒頭と同じ**
/// （文を実行する前）なので、`--vm=off` と同じ順序で止まる。
///
/// このループへ入るのは 2 経路:
/// - `run` の入口でデバッグセッション中だったとき
/// - 呼び出しから戻ったらセッションが始まっていたとき（`Flow::NextAfterCall`）
///
/// ⚠ 通常経路（`run` のループ）には停止判定を**一切入れない**。入れると全命令に
/// 分岐が乗り、#12/#2b/#2a で削ったコストが戻る。
fn run_stepping(interp: &mut Interpreter, buf: &mut Vec<Value>, r: Resume) -> Result<RunOutcome, String> {
    let (chunk, base) = (r.chunk, r.base);
    // 最上位の文の Chunk は、入口の文境界を `exec()` がもう判定した（`skip_vm_entry_pause`・open_bugs.md の #4）
    let mut skip_entry = crate::interpreter::debugger::take_vm_entry_pause_skip();
    run_observed(interp, buf, r, |interp, buf, ip| {
        if std::mem::take(&mut skip_entry) {
            return Ok(());
        }
        // 文の先頭か？（行テーブルは code と 1:1 なので O(1)）
        // 命令を持たない文（`try:`）が先・その位置の命令の文が後（`Chunk::bare_stmt_starts`）
        let bare = chunk.bare_stmt_starts.partition_point(|&(at, _)| (at as usize) < ip);
        let here = chunk.bare_stmt_starts[bare..].iter().take_while(|&&(at, _)| at as usize == ip).map(|&(_, s)| s);
        for span_idx in here.chain(chunk.stmt_spans.get(ip).copied()) {
            if span_idx == super::chunk::NOT_STMT {
                continue;
            }
            if let Some(span) = interp.vm_should_pause(chunk, span_idx) {
                let declared = declared_slots(chunk, ip);
                let at = crate::interpreter::debugger::PauseAt::BeforeStmt;
                interp.vm_debug_pause(chunk, buf, base, &span, &declared, at)?;
            }
        }
        Ok(())
    })
}
