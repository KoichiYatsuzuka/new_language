// interpreter/value/init_calc.rs — 合成した `__init__` が引数の後に計算して格納するフィールド（クラスの値テンプレート）の計算。

use super::{SlotDesc, SlotKind};
use crate::ast::InitExpr;

/// [`InitExpr`] の名前を、フィールドの番号に直したもの。VM の計画（`AutoInitPlan`）と生成コードの直接の生成が共有する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitCalc {
    Int(i64),
    Slot(usize),
    Len(usize),
    Neg(Box<InitCalc>),
    Sum(Box<InitCalc>, bool, Box<InitCalc>),
}

impl InitCalc {
    pub fn new(e: &InitExpr<'_>, slot: &dyn Fn(&str) -> Option<usize>) -> Option<InitCalc> {
        Some(match e {
            InitExpr::Int(n) => InitCalc::Int(*n),
            InitExpr::Field(n) => InitCalc::Slot(slot(n)?),
            InitExpr::Len(n) => InitCalc::Len(slot(n)?),
            InitExpr::Neg(e) => InitCalc::Neg(Box::new(InitCalc::new(e, slot)?)),
            InitExpr::Sum(l, minus, r) => InitCalc::Sum(Box::new(InitCalc::new(l, slot)?), *minus, Box::new(InitCalc::new(r, slot)?)),
        })
    }

    /// 長さを読むフィールドが、どれも `list` のポインタのスロットか。
    pub(super) fn reads_lists(&self, slots: &[SlotDesc]) -> bool {
        match self {
            InitCalc::Int(_) | InitCalc::Slot(_) => true,
            InitCalc::Len(i) => slots[*i].kind == SlotKind::List,
            InitCalc::Neg(e) => e.reads_lists(slots),
            InitCalc::Sum(l, _, r) => l.reads_lists(slots) && r.reads_lists(slots),
        }
    }

    /// 値の絶対値の上限（あふれを見ずに 64 ビットで計算してよいかの判定）。上限の無い `int` のフィールドを読むなら `None`。
    /// `known` は、先に計算したフィールドの上限。
    pub(super) fn bound(&self, known: &[(usize, i64)]) -> Option<i64> {
        Some(match self {
            InitCalc::Int(n) => n.checked_abs()?,
            InitCalc::Slot(i) => known.iter().find(|(k, _)| k == i)?.1,
            // 要素が 1 バイトでも、アドレス空間に収まる長さ
            InitCalc::Len(_) => 1 << 48,
            InitCalc::Neg(e) => e.bound(known)?,
            InitCalc::Sum(l, _, r) => l.bound(known)?.checked_add(r.bound(known)?)?,
        })
    }
}

/// `calcs`（番号, 計算）が、どれも `int` のスロットに入り、あふれを見ずに 64 ビットで計算できるか。
pub(super) fn all_bounded(calcs: &[(usize, InitCalc)], slots: &[SlotDesc]) -> bool {
    let mut known: Vec<(usize, i64)> = Vec::with_capacity(calcs.len());
    calcs.iter().all(|(idx, c)| {
        slots[*idx].kind == SlotKind::I64 && c.reads_lists(slots) && c.bound(&known).map(|b| known.push((*idx, b))).is_some()
    })
}

/// 計算するフィールドの並び（番号, 計算）の印。生成コードの格納の順の表の、先頭の項目の上の 32 ビットに入れる（無ければ 0）。
/// 実行時のクラスが、生成コードの知っているクラスと同じ計算をするかを照らす（`Interpreter::auto_init_direct_ok`）。
pub fn init_calc_mark<'a>(calcs: impl Iterator<Item = (usize, &'a InitCalc)>) -> i64 {
    // FNV-1a（ビルドの間で変わらない）
    let mut hash = 0u32;
    for c in calcs {
        for b in format!("{c:?}").bytes() {
            hash = (if hash == 0 { 0x811c_9dc5 } else { hash } ^ u32::from(b)).wrapping_mul(0x0100_0193);
        }
    }
    if hash == 0 { 0 } else { i64::from(hash & 0x7fff_ffff | 1) << 32 }
}
