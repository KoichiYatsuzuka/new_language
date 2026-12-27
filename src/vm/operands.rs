// vm/operands.rs — 命令が持つ**索引**の表（局所変数のスロット・セル・飛び先）。
//
// 命令を足したら、どの索引を持つかをここで 1 度だけ決める。読むのは 2 か所:
// - [`super::peephole`]: 命令を消したときの飛び先の書き換え
// - `compiler::code` の `verify_storage_indices`（debug ビルド）: 出来上がった `Chunk` のスロットとセルが範囲の中か
//
// ⚠⚠ **`match` に `_` を書かないこと。** 命令を足すとここでビルドが止まり、「この命令は飛び先を持つのか・スロットを持つのか」を
//   必ず決めさせられる（#86・#87）。飛び先の登録を忘れても **テストも例題も通ってしまう**（#27-d で `StaticInit` を忘れた実例。
//   除去の対象がたまたま無かっただけ）。
// ⚠ 分類は**命令の doc** で決める（#86 の教訓 — 名前で分類すると取りこぼす）。
// ⚠ 以前は飛び先の表（peephole.rs）と記憶域の表（compiler/mod.rs）が別々にあり、記憶域の表は debug ビルドにしか無かった。
//   release を見るゲートは全部緑のまま `cargo test` だけがビルドできない期間が 73 コミット続いたことがある（`15aa677`）。
//   1 つの表にしたので、登録を忘れると release のビルドも止まる。

use super::op::Op;

/// 命令 1 つが持つ索引。
#[derive(Default)]
pub(super) struct OpOperands<'a> {
    /// 局所変数のスロット（`Chunk::n_locals` が上限）。続きのスロットを使う命令は、いちばん上を出す。
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub(super) locals: [Option<u16>; 2],
    /// セルの索引（`Chunk::n_cells` が上限）。⚠ スロットとは**別の記憶域**なので混ぜない（混ぜると `LoadCell` が別の値を読む）。
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub(super) cell: Option<u16>,
    /// 飛び先（コードの索引）。⚠ 1 命令に 1 つという前提。2 つ持つ命令を足すときは、まずこの型から直すこと（書き換える
    /// `peephole` の 2 つの関数も見直しが要る）。
    pub(super) target: Option<&'a mut u32>,
}

impl<'a> OpOperands<'a> {
    fn local(a: u16) -> Self {
        Self::two(Some(a), None)
    }

    fn two(a: Option<u16>, b: Option<u16>) -> Self {
        OpOperands { locals: [a, b], ..Self::default() }
    }

    fn cell(i: u16) -> Self {
        OpOperands { cell: Some(i), ..Self::default() }
    }

    fn jump(target: &'a mut u32) -> Self {
        OpOperands { target: Some(target), ..Self::default() }
    }

    /// 1 歩で反復子を進め、終われば飛ぶ命令。
    fn step(iter: u16, item: u16, exit: &'a mut u32) -> Self {
        OpOperands { locals: [Some(iter), Some(item)], target: Some(exit), ..Self::default() }
    }
}

/// `op` の持つ索引。
#[inline]
pub(super) fn operands(op: &mut Op) -> OpOperands<'_> {
    match op {
        Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfFalseOrPop(t) | Op::JumpIfTrueOrPop(t) => OpOperands::jump(t),
        Op::StaticInit(_, t) | Op::DictItems(t) => OpOperands::jump(t),
        Op::LoadLocal(a0) | Op::TakeLocal(a0) => OpOperands::local(*a0),
        Op::StoreLocal(a0) => OpOperands::local(*a0),
        Op::StrAppendLocal(a0, _) => OpOperands::local(*a0),
        Op::SaveStackLen(a0) => OpOperands::local(*a0),
        Op::StoreLocalDeepCopy(a0) => OpOperands::local(*a0),
        Op::StoreLocalCopyFreeze(a0) => OpOperands::local(*a0),
        Op::StoreLocalFreezeInstance(a0) => OpOperands::local(*a0),
        Op::StoreLocalFromIdent(a0, _) => OpOperands::local(*a0),
        Op::StoreLocalImplicit(a0, _) => OpOperands::local(*a0),
        Op::BinLocalLocal(a0, a1, _) => OpOperands::two(Some(*a0), Some(*a1)),
        Op::BinLocalConst(a0, _, _) => OpOperands::local(*a0),
        Op::Test(_, a, b) => OpOperands::two(a.slot(), b.slot()),
        Op::IsType(a, _) | Op::CallBuiltin1(_, a, _) => OpOperands::two(a.slot(), None),
        Op::IntBinLL(a0, a1, _) => OpOperands::two(Some(*a0), Some(*a1)),
        Op::IntBinLC(a0, _, _) => OpOperands::local(*a0),
        Op::FloatBinLL(a0, a1, _) => OpOperands::two(Some(*a0), Some(*a1)),
        Op::FloatBinLC(a0, _, _) => OpOperands::local(*a0),
        Op::CallMethodLocal(a0, _, _, _, _, _) => OpOperands::local(*a0),
        Op::CallLocal(a0, _, _, _, _, _) => OpOperands::local(*a0),
        Op::GetAttrLocal(a0, _, _) => OpOperands::local(*a0),
        Op::GetAttrLocal2(a0, _, _) => OpOperands::local(*a0),
        Op::SetAttrLocal(a0, _) => OpOperands::local(*a0),
        Op::ForIter(a0, a1, t) | Op::ForIterPair(a0, a1, t) => OpOperands::step(*a0, *a1, t),
        // 数のスロットは 3 つ続き（`slot..slot + 3`）なので、いちばん上を範囲の検査に出す
        Op::ForRangePrep(a0, _) => OpOperands::local(*a0 + 2),
        Op::ForRange(a0, a1, t) => OpOperands::step(*a0 + 2, *a1, t),
        Op::SubscriptLocal(a0) => OpOperands::local(*a0),
        Op::SetIndexLocal(a0) => OpOperands::local(*a0),
        Op::SubscriptLocalConst(a0, _) => OpOperands::local(*a0),
        Op::SetAttrLocal2(a0, _, _) => OpOperands::local(*a0),
        Op::ListAppendLocal(a0) => OpOperands::local(*a0),
        Op::UnpackTuple(a0, _) => OpOperands::local(*a0),
        Op::LoadCell(a0) => OpOperands::cell(*a0),
        Op::StoreCell(a0) => OpOperands::cell(*a0),
        Op::StoreCellDeepCopy(a0) => OpOperands::cell(*a0),
        Op::FreshCell(a0) => OpOperands::cell(*a0),
        // ── どの索引も持たない命令 ──
        Op::Const(_)
        // `MakeCode` の被演算子は**定数番号**、`MetaInfo` は**名前プール索引**
        // （どちらもスロット・セル・飛び先ではない）。
        | Op::MakeCode(_)
        | Op::MetaInfo(_)
        | Op::Nil
        | Op::LoadGlobal(_, _)
        | Op::StoreGlobal(_, _)
        | Op::StrAppendGlobal(_, _, _)
        | Op::StoreName(_)
        | Op::CallBuiltinKw(_)
        | Op::CallMethodKw(_)
        | Op::StaticStore(_)
        | Op::LoadStatic(_)
        | Op::StoreStatic(_)
        | Op::Pop
        | Op::Bin(_)
        | Op::IntBinGG(_, _, _)
        | Op::IntBinGC(_, _, _)
        | Op::IntBinSS(_)
        | Op::FloatBinSS(_)
        | Op::Un(_)
        | Op::GetAttr(_, _)
        | Op::SetAttr(_, _)
        | Op::Swap
        | Op::MustBe(_, _)
        | Op::Cast(_)
        | Op::CallBuiltin(_, _, _)
        | Op::CallType(_, _, _, _, _)
        | Op::GetIter
        | Op::GetIterChecked(_)
        | Op::CheckPyRead(_)
        | Op::CheckPyAttr(..)
        | Op::CheckArgTypes(..)
        | Op::StrConcat(_)
        | Op::Call(_, _, _, _, _)
        | Op::CallGlobal(_, _, _, _, _, _)
        | Op::CallMethod(_, _, _, _, _)
        | Op::Return
        | Op::ReturnNil
        | Op::EndHandling
        | Op::Raise(_)
        | Op::Reraise
        | Op::Dup
        | Op::ExcMatch(_)
        | Op::CheckBlockReturn(_, _)
        | Op::CheckLoopYield(_, _)
        | Op::Fail(_)
        | Op::BuildEmptyList
        | Op::ListOrNone
        | Op::LoadName(_)
        | Op::DeclareName(_)
        | Op::MakeFn(_)
        | Op::EnumDef(_)
        | Op::LetTuple(_)
        | Op::LetTupleParts(_, _)
        | Op::FreezeVar(_)
        | Op::EventSubscribe(_, _)
        | Op::EventUnsubscribe
        | Op::CallKw(_)
        | Op::CallTemplate(_, _, _)
        | Op::BuildSlice
        | Op::SubscriptSlice
        | Op::DeclareGlobal(_, _)
        | Op::LoadSelfClass
        | Op::GetTraitAttr(_, _)
        | Op::SetTraitAttr(_, _)
        | Op::BreakPoint(_)
        | Op::Subscript
        | Op::SetIndex
        | Op::BuildList(_)
        // `BuildListOf` の `u8` は配列の種類（`ast::ListElemKind`）＝ slot でも cell でもない
        | Op::BuildListOf(_, _)
        | Op::BuildTuple(_)
        | Op::BuildSet(_)
        | Op::BuildDict(_)
        // `BuildDictOver` の 2 つ目は `Chunk::overwritten_dicts` の番号（中のスロットは変数の置き場所の写しで、コンパイルの後は動かない）
        | Op::BuildDictOver(..)
        | Op::Yield
        | Op::AsyncSubmit(_)
        | Op::CoerceFloat
        // ⚠ 展開系（`{**d}` / `[*a]` / `f(*a)`）。オペランドはスタック上の値だけで、
        //   `SeqFinish` の `u8` は**種別タグ**（list / set / tuple）＝ slot でも cell でもない。
        | Op::DictMerge
        | Op::SeqExtend
        | Op::SeqFinish(_)
        // `PackElems` の `u8` は配列の種類（`ast::ListElemKind`）＝ slot でも cell でもない
        | Op::PackElems(_)
        | Op::BuildEmptyListOf(_)
        | Op::NewTypeValue(_)
        // `NewTypeAsBase` の `u32` は `Chunk::names` の番号
        | Op::NewTypeAsBase(_)
        // `ResultInner` の `bool` は取り出す側（`Ok` / `Err`）＝ slot でも cell でもない
        | Op::ResultInner(_)
        | Op::UIntToInt
        | Op::CopyForAssign
        => OpOperands::default(),
    }
}
