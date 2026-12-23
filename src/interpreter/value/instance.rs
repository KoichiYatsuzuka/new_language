// ⚠ 評価コアビルド（`native` 無効）では FFI 経路が全部落ちるので、raw レイアウトの読み書き補助が
//   未使用になる。型（`NativeFnRef` / `RawLayout` など）は `Value` が参照するため
//   残す必要があり、**関数だけ** dead になる。⇒ そのビルドに限り警告を抑える。
#![cfg_attr(not(feature = "native"), allow(dead_code))]
// value/instance.rs — インスタンスデータと C ABI raw レイアウト: InstanceData(オフセット参照アクセサ)、RawWidth/RawFieldDesc/RawLayout、シャドウ変換ヘルパー、InstanceData フラグ定数。

use std::rc::Rc;
use super::*;

// ---------------------------------------------------------------------------
// InstanceData flags (u32 in InstanceData.flags)
// ---------------------------------------------------------------------------

/// `let` バインドされたインスタンス: 全フィールドが不変、`mut self` メソッド呼び出し禁止。
pub const INST_IMMUTABLE: u32 = 0x80000000;

/// `raw_fields: Vec<u8>` による int/float フラット バッファが有効。
pub const INST_HAS_RAW_LAYOUT: u32 = 0x40000000;

/// 例外クラスのインスタンス（高速例外型チェック用）。
pub const INST_IS_EXCEPTION: u32 = 0x20000000;

/// `new_type` ラッパーのインスタンス（高速 new_type 判定用）。
pub const INST_IS_NEW_TYPE: u32 = 0x10000000;

// ---------------------------------------------------------------------------
// 先頭のブロックの配列（copy_alloc_speed_plan.md 8-2・D-9・D-13）
// ---------------------------------------------------------------------------

/// インスタンスの先頭のブロック（[`InstanceData::raw`]）のレイアウトの**唯一の定義**。
///
/// [`InstanceData`] の読み書きと、コンパイル済みコードがポインタから直接読み書きする経路（フェーズ 8・
/// `partial_compiler/llvm_codegen`）の両方がこの定数を使う。⚠ レイアウトを変えるときはここだけを変えること
/// （単体テスト `direct_access_matches_field_value` が、生成コードと同じ手順の読み書きと `field_value` /
/// `store_field` の一致を見ている）。
///
/// ```text
/// バイト 0〜7:  管理用の 8 バイト（object_memory_plan.md D-1・参照カウント・借用）
/// バイト 8〜15:  クラスの型記述子へのポインタ（`ClassPtr::addr`・D-4・2-1）
/// バイト 16〜23:  bit 0〜15 = flags ・ bit 16〜63 = フィールド 0〜47 の初期化のフラグ（D-4・2-6 の ⅱ）
///        flags: bit 15 不変 ・ bit 14 raw レイアウト ・ bit 13 例外 ・ bit 12 new_type（`INST_*` の u32 の bit 28〜31 を 16 下げた位置）
/// バイト 24〜: raw レイアウトのクラスのフィールド（C のレイアウト・宣言順）か、ほかのクラスのスロット（`Value` の配列）
/// ```
/// 48 番目から先のフィールドの初期化のフラグと、スロットを持つクラスのフィールドごとの可変のフラグは、プレフィックスの前のビット列に置く
/// （インタープリタだけが使う・D-14・[`InstanceData`]）。
/// ⚠ 2-1 より前はバイト 0〜7 に `class_id`（下位 32 bit）と flags（上位 32 bit）を詰め、フィールドはバイト 8 からだった。2-6 の ⅱ より前は
///   バイト 16〜23 の bit 32〜63 が flags の u32 で、その下位 24 bit が初期化のフラグだった。レイアウトを変えたら `.arc` のレイアウトの版
///   （`arc_format::OBJECT_LAYOUT`）を上げること（古い生成コードは古い位置を読む）。
pub mod block {
    /// 先頭の8 バイト単位の数（フィールドの前）。
    pub const HEAD_WORDS: usize = 3;
    /// 管理用の 8 バイト（バイト 0〜7・D-1）のうち、書く前に倒れていることを見る借用のフラグ（書くために借りているフラグと、読むために借りている数）。
    /// 共有中のフラグは含まない（共有中の値への書き込みは利用者の責任・D-2）。読む前は書きのフラグ（bit 63・管理用の 8 バイトが負）だけを見る
    /// （生成コードの確かめ・object_memory_plan.md 3-12）。
    pub const BORROW_BITS: u64 = super::super::inst_ref::mgmt::WRITE | super::super::inst_ref::mgmt::READ_MASK;
    /// クラスの型記述子へのポインタを置く位置（8 バイト単位の番号）。
    pub const CLASS_WORD: usize = 1;
    /// flags の 8 バイト。
    pub const FLAGS_WORD: usize = 2;
    /// クラスのポインタの位置（ブロックの先頭からのバイト数）。
    pub const CLASS_OFFSET: usize = CLASS_WORD * 8;
    /// flags の 8 バイトの位置（ブロックの先頭からのバイト数）。
    pub const FLAGS_OFFSET: usize = FLAGS_WORD * 8;
    /// `InstanceData::flags` の u32 の値をバイト 16〜23 の下位 16 bit へ置くとき下げる bit 数（`INST_*` は u32 の bit 28〜31）。
    pub const FLAGS_DOWN: u32 = 16;
    /// バイト 16〜23 の flags の bit（下位 16 bit）。
    pub const FLAGS_MASK: u64 = 0xFFFF;
    /// バイト 16〜23 の初期化のフラグが始まる bit。
    pub const INIT_SHIFT: usize = 16;
    /// バイト 16〜23 に初期化のフラグを持てるフィールドの数（0〜47）。
    pub const INIT_IN_WORD: usize = 48;
    /// フィールドの領域が始まる位置（ブロックの先頭からのバイト数）。
    pub const FIELDS_OFFSET: usize = HEAD_WORDS * 8;
    /// flags の 8 バイトの「不変のインスタンス」の bit（`INST_IMMUTABLE`）。
    pub const IMMUTABLE: u64 = (super::INST_IMMUTABLE >> FLAGS_DOWN) as u64;

    /// flags の 8 バイトの、フィールド `idx`（48 未満）の初期化のフラグ。
    #[inline]
    pub const fn init_bit(idx: usize) -> u64 {
        assert!(idx < INIT_IN_WORD, "the flags word holds the init marks of `make_int`..48");
        1u64 << (INIT_SHIFT + idx)
    }

    /// フィールドの位置（ブロックの先頭からのバイト数）。`byte_offset` は [`super::RawFieldDesc::byte_offset`]。
    #[inline]
    pub const fn field_offset(byte_offset: usize) -> usize {
        FIELDS_OFFSET + byte_offset
    }
}


// ---------------------------------------------------------------------------
// Raw field layout (C ABI 準拠のフラット格納 — .claude/skills/c-abi-interop/SKILL.md P1)
// ---------------------------------------------------------------------------

/// raw ブロック内の1フィールドの格納形式。
/// Arrow の `int`/`float` は 8 バイト、C ABI 型（int32 等）は宣言幅で格納される。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RawWidth {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
}


impl RawWidth {
    /// 幅の番号（[`direct_field_info`] に入れる。生成コードの表とポインタを返すコールバックの照合に使う・8-2）。
    pub fn code(self) -> u64 {
        match self {
            RawWidth::I8 => 1,
            RawWidth::I16 => 2,
            RawWidth::I32 => 3,
            RawWidth::I64 => 4,
            RawWidth::U8 => 5,
            RawWidth::U16 => 6,
            RawWidth::U32 => 7,
            RawWidth::U64 => 8,
            RawWidth::F32 => 9,
            RawWidth::F64 => 10,
        }
    }

    pub fn byte_width(self) -> usize {
        match self {
            RawWidth::I8 | RawWidth::U8 => 1,
            RawWidth::I16 | RawWidth::U16 => 2,
            RawWidth::I32 | RawWidth::U32 | RawWidth::F32 => 4,
            RawWidth::I64 | RawWidth::U64 | RawWidth::F64 => 8,
        }
    }
    /// 型注釈文字列から格納形式を導出する。プリミティブでない場合は `None`。
    pub fn from_ann(ann: &str) -> Option<RawWidth> {
        match ann {
            "int" => Some(RawWidth::I64),
            "float" => Some(RawWidth::F64),
            "int8" => Some(RawWidth::I8),
            "int16" => Some(RawWidth::I16),
            "int32" => Some(RawWidth::I32),
            "int64" => Some(RawWidth::I64),
            "uint8" => Some(RawWidth::U8),
            "uint16" => Some(RawWidth::U16),
            "uint32" => Some(RawWidth::U32),
            "uint64" => Some(RawWidth::U64),
            "float32" => Some(RawWidth::F32),
            "float64" => Some(RawWidth::F64),
            _ => None,
        }
    }
}


/// raw ブロック内の1フィールドの位置と形式（スロットインデックス順）。
#[derive(Debug, Clone, Copy)]
pub struct RawFieldDesc {
    /// フィールド領域先頭（ブロック先頭 + 8）からのバイトオフセット。C アラインメント規則で計算。
    pub byte_offset: usize,
    pub width: RawWidth,
}


/// クラスの raw ブロックレイアウト記述子。
/// 全 own フィールドがプリミティブ（int/float/C ABI 型）かつ trait 継承なし、
/// フィールド数 ≤ 24（`INST_FIELD_INIT_MASK` の制約）のクラスにのみ付与される。
#[derive(Debug, Clone)]
pub struct RawLayout {
    /// スロットインデックス → 記述子（宣言順 = field_index 順）。
    pub fields: Vec<RawFieldDesc>,
    /// フィールド領域の総バイト数（末尾パディング込み、8 の倍数に切り上げ）。
    pub total_bytes: usize,
}


impl RawLayout {
    /// (名前, 型注釈) の宣言順リストからレイアウトを構築する。
    /// 非プリミティブフィールドを含む場合や 24 フィールド超は `None`。
    pub fn from_fields(fields: &[(String, String)]) -> Option<RawLayout> {
        if fields.is_empty() || fields.len() > 24 {
            return None;
        }
        let mut descs = Vec::with_capacity(fields.len());
        let mut offset = 0usize;
        for (_, ann) in fields {
            let width = RawWidth::from_ann(ann)?;
            let w = width.byte_width();
            // C のアラインメント規則: オフセットを型幅に切り上げ
            offset = offset.div_ceil(w) * w;
            descs.push(RawFieldDesc { byte_offset: offset, width });
            offset += w;
        }
        let total_bytes = offset.div_ceil(8) * 8;
        Some(RawLayout { fields: descs, total_bytes })
    }

    /// クラスの raw レイアウト（**持つかどうかの唯一の判定**・8-2）: trait を実装せず（`no_bases`）、インスタンスの
    /// フィールドが全部このクラスのもので（`field_count` が `own_fields` の数と同じ）、全部が数値（[`RawWidth::from_ann`]）、
    /// 24 個以下。実行時のクラスの定義（`exec/definitions.rs`）と、コンパイル済みコードの静的なレイアウト
    /// （[`static_class_layout`]）が同じこの関数を通る。
    pub fn for_class(no_bases: bool, own_fields: &[(String, String)], field_count: usize) -> Option<RawLayout> {
        if !no_bases || own_fields.len() != field_count {
            return None;
        }
        RawLayout::from_fields(own_fields)
    }

    /// C の sizeof（最後のフィールドの終わりを、いちばん大きいフィールドの幅に切り上げたもの・4-6）。配列の要素の間隔。
    /// ⚠ `total_bytes` は 8 の倍数に切り上げてあるので C の sizeof とは限らない（`unsigned char` 4 つは C では 4 バイト）。
    pub fn c_size(&self) -> usize {
        let align = self.fields.iter().map(|f| f.width.byte_width()).max().unwrap_or(1);
        let end = self.fields.iter().map(|f| f.byte_offset + f.width.byte_width()).max().unwrap_or(0);
        end.div_ceil(align) * align
    }
}


/// クラスインスタンスの実行時データのうち、インタープリタだけが使う部分（プレフィックス・object_memory_plan.md D-14・2-2）。
/// [`InstRef`] が持つ 1 回の確保の先頭にあり、直後にブロック（並びは [`block`]）が続く。値として作ることはない（作るのは
/// [`Self::new_empty`] / [`Self::from_c_bytes`] / [`Self::copy_of`] で、作りたてのインスタンス [`NewInstance`] を返す）。
///
/// メンバー:
/// - `prefix_class`（`Option<Rc<ClassValue>>`・private）: このインスタンスを作ったスレッドのクラスの定義。読むのは [`Self::class`]
///   （共有中のインスタンスは、使うスレッドのコピーを引く・object_memory_plan.md 2-10・`thread_classes`）。空（`None`）なら、
///   ブロックのバイト 8〜15 の型記述子からこのスレッドのクラスを引く（クラスの型記述子だけで作ったインスタンス・3-19 の ⅱ）
/// - `block`（`NonNull<u64>`・private）: ブロックの先頭へのポインタ（同じ確保の中・この構造体の直後）
/// - `words`（`usize`・private）: ブロックの8 バイト単位の数（[`block::HEAD_WORDS`] 以上）
/// - `slots`（`usize`・private）: ブロックの中のスロット（[`FieldSlot`]）の数。raw レイアウトのクラスは 0
///
/// 関数（フィールドの領域）: [`Self::field_ref`] / [`Self::slot_at`]（raw レイアウトを持たないクラスの型ごとのスロット・
/// 初期化のフラグはバイト 16〜23 とビット列・可変のフラグはビット列）、[`Self::raw_bytes`] / [`Self::raw_bytes_mut`]（raw レイアウトの数）。
/// 確保の並び: [ビット列（8 × `ext_words` バイト）][この構造体][ブロック]（2-6 の ⅱ）。
///
/// ブロック: バイト 0〜7 は管理用の 8 バイト（参照カウント・借用・`InstRef` だけが触る）、バイト 8〜15 はクラスの型記述子のポインタ、バイト 16〜23 は flags、その後ろに
/// raw レイアウトのクラスならプリミティブフィールドが C ABI レイアウト（宣言順）で、ほかのクラスならスロットのレイアウト（2-3）が続く。
/// 外部言語へは raw レイアウトのフィールドの領域（[`Self::raw_bytes`]）を構造体先頭として渡せる（Case C レイアウト）。
/// ⚠ ブロックは `block` のポインタから読み書きする（この構造体への参照の範囲の外）。バイト 0〜7 を覆う参照は作らない（借用のフラグの書き換えと重なる）。
/// ⚠ 8 バイト境界（`align(8)`）: 直後のブロックが 8 バイト境界になるように、大きさを 8 の倍数にする（32 ビットの wasm のフロントエンドも
///   同じコードをビルドする）。
#[repr(C, align(8))]
pub struct InstanceData {
    /// ⚠ 共有中（D-2）のインスタンスでは、作ったスレッドのほかは読まない・数えない（[`Self::class`]）。捨てるときも、共有中なら
    ///   参照を返さない（`Drop`: ほかのスレッドが作ったクラスの数に触らない・クラスは解放しない D-12 と同じ扱い）
    /// ⚠ 空（`None`）のインスタンスは、作ったスレッドの表（`thread_classes`）にクラスがあること（作る所が入れる）。
    prefix_class: std::mem::ManuallyDrop<Option<Rc<ClassValue>>>,
    block: std::ptr::NonNull<u64>,
    /// ブロックの8 バイト単位の数（下位 32 bit）・スロットの数（bit 32〜47）・プレフィックスの前のビット列の 8 バイト単位の数（bit 48〜63）
    sizes: u64,
    /// クラスのスロットのレイアウト（[`ClassValue::slot_descs`] の先頭・空なら null）。クラスを引かずにスロットの位置を求める（2-6 の ⅲ。`class` が
    /// 並びを生かしている）。プレフィックスのクラスが空なら型記述子のスロットの配列（[`super::ClassDesc::slot_descs`]・解放しない）
    descs: *const SlotDesc,
}

/// プレフィックス（[`InstanceData`]）の大きさとスロットの位置（バイト）。生成コードが型記述子だけでインスタンスを作るとき、プレフィックスをここに合わせて書く
/// （`partial_compiler::llvm_codegen::heap_ops`・object_memory_plan.md 3-23 の ⅱ）。⚠ プレフィックスを変えたら `arc_format::OBJECT_LAYOUT` を上げる。
pub mod prefix_layout {
    /// プレフィックスの大きさ（確保の並びは [ビット列（8 × `ext` バイト）][プレフィックス][ブロック]）。
    pub const BYTES: usize = std::mem::size_of::<super::InstanceData>();
    /// プレフィックスのクラス（`Option<Rc<ClassValue>>`・空は null）。
    pub const CLASS: usize = std::mem::offset_of!(super::InstanceData, prefix_class);
    /// ブロックのポインタ。
    pub const BLOCK: usize = std::mem::offset_of!(super::InstanceData, block);
    /// 大きさの 8 バイト（ブロックの8 バイト単位の数・スロットの数 << 32・ビット列の 8 バイト単位の数 << 48）。
    pub const SIZES: usize = std::mem::offset_of!(super::InstanceData, sizes);
    /// スロットのレイアウトのポインタ（スロットが無ければ null）。
    pub const DESCS: usize = std::mem::offset_of!(super::InstanceData, descs);

    /// スロットを `slots` 個持つクラスの、スロット `idx` の可変のフラグの 8 バイトの、ブロックのポインタ（バイト 0〜7）からの位置（バイト・負）。確保のレイアウトは
    /// [ビット列（8 × `ext` バイト・バイト 0 から可変のフラグ）][プレフィックス][ブロック]。生成コードがスロットへ最初に書くとき、フラグも書く（object_memory_plan.md 3-24 の ⅷ・
    /// `InstanceData::put_slot` と同じ）。
    ///
    /// 例: スロット 3 個のクラスのスロット 0 は `-(8 + BYTES)`（ビット列は 8 バイト）
    pub fn mut_word_offset(slots: usize, idx: usize) -> i64 {
        assert!(idx < slots, "the field is one of the class's slots");
        (idx / 64 * 8) as i64 - (super::ext_words_for(slots) * 8 + BYTES) as i64
    }
}

/// raw レイアウトを持たないクラスのフィールドのスロットの種類（object_memory_plan.md 2-6 の ⅲ）。スロットはブロックの先頭の 8 バイトの直後に、クラスの
/// [`ClassValue::slot_descs`] のレイアウトで置く。初期化したかはバイト 16〜23（48 番目から先はプレフィックスの前のビット列）、可変かはプレフィックスの前の bit の
/// 並び（2-6 の ⅱ）。⚠ 未初期化のスロットの中身は 0 のまま（読まない・捨てない）。
/// ⚠ 2-3〜2-6 の ⅰ は全部のスロットが `Option<(Value, bool)>`（40 バイト）、2-6 の ⅱ〜3-6 の ⅰ は型の決まらないスロットが `Value`（32 バイト）だった。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SlotKind {
    /// どの値も入るスロット: タグ付きの 16 バイト（D-13・object_memory_plan.md 3-6 の ⅱ・`tagged_slot.rs`）
    Val = 0,
    /// `float`（`f64`）
    F64 = 1,
    /// `int`（`i64`）
    I64 = 2,
    /// `bool`（0 / 1 の 8 バイト）
    Bool = 3,
    /// `str`（`SharedText`: ボックスのポインタの 8 バイト・D-11・object_memory_plan.md 3-6）
    Str = 4,
    /// `list[T]`（`ListRef`・8 バイトのポインタ）
    List = 5,
    /// `dict[K, V]`（`DictRef`・8 バイトのポインタ）
    Dict = 6,
    /// Arrow の利用者のクラス（`InstRef`・8 バイトのポインタ）
    Inst = 7,
}

impl SlotKind {
    /// スロットの8 バイト単位の数。
    #[inline(always)]
    pub const fn words(self) -> usize {
        match self {
            SlotKind::Val => 2,
            _ => 1,
        }
    }
}

// スロットの8 バイト単位の数は 64 ビットの大きさ（⚠ 64 ビットの対象だけ: wasm32 のフロントエンドも同じコードをビルドするが、値を作らない）
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Value>() == 32 && std::mem::size_of::<crate::shared_text::SharedText>() == 8);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<InstRef>() == 8 && std::mem::size_of::<ListRef>() == 8 && std::mem::size_of::<DictRef>() == 8);

/// フィールド 1 つのスロット（種類と、スロットのレイアウトの先頭からの 8 バイトの位置）。
///
/// - `elem`: `list` のスロットの、宣言の要素の型の配列の種類（`list[float]` → `F64`・`list[C]` → `Obj`・ほかのスロットは `Val`）。空の `Value` の配列を
///   スロットへ書くときにこの種類へ詰める（[`write_slot`]・object_memory_plan.md 3-11 の ⅷ）
/// ⚠ C のレイアウト（`word` の 4 バイト・`kind` と `elem` の 1 バイトずつ・8 バイト）: `.arc` の DLL がクラスの型記述子と一緒に同じレイアウトで出す
///   （`llvm_codegen::class_descs` の `{ i32, i8, i8 }`・3-19 の ⅲ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct SlotDesc {
    pub word: u32,
    pub kind: SlotKind,
    pub elem: crate::ast::ListElemKind,
}
const _: () = assert!(std::mem::size_of::<SlotDesc>() == 8 && std::mem::align_of::<SlotDesc>() == 4);

impl SlotDesc {
    /// スロットのレイアウトを持たないクラス（全部が `Value` のスロット）のフィールド `idx` のスロット。
    #[inline(always)]
    pub const fn value_at(idx: usize) -> SlotDesc {
        SlotDesc { kind: SlotKind::Val, word: (idx * 2) as u32, elem: crate::ast::ListElemKind::Val }
    }

    /// クラスのフィールドの型のフラグ（`field_tags` / `field_checks`）からスロットのレイアウトを決める。全部が `Value` のスロットなら空（[`Self::value_at`]）。
    /// `is_arrow_class`: クラス名が Arrow の利用者のクラスか（そのスロットには `Value::Instance` しか入らない）。
    ///
    /// 例: `SlotDesc::for_fields(&[TypeTag::Float, TypeTag::Str], &[FieldCheck::None, FieldCheck::None], |_| false)`
    pub fn for_fields(
        tags: &[crate::vm::op::TypeTag],
        checks: &[FieldCheck],
        is_arrow_class: impl Fn(&str) -> bool,
    ) -> Rc<[SlotDesc]> {
        use crate::type_check::InferredType;
        use crate::vm::op::TypeTag;
        let mut word = 0usize;
        let descs: Vec<SlotDesc> = tags
            .iter()
            .zip(checks)
            .map(|(tag, check)| {
                let kind = match (tag, check) {
                    (TypeTag::Float, _) => SlotKind::F64,
                    (TypeTag::Int, _) => SlotKind::I64,
                    (TypeTag::Bool, _) => SlotKind::Bool,
                    (TypeTag::Str, _) => SlotKind::Str,
                    (TypeTag::Other, FieldCheck::Typed(t)) if matches!(**t, InferredType::ListOf(_)) => SlotKind::List,
                    (TypeTag::Other, FieldCheck::Typed(t)) if matches!(**t, InferredType::DictOf(..)) => SlotKind::Dict,
                    (TypeTag::Other, FieldCheck::Class(n)) if is_arrow_class(n) => SlotKind::Inst,
                    _ => SlotKind::Val,
                };
                let elem = match check {
                    FieldCheck::Typed(t) if kind == SlotKind::List => crate::type_check::list_elem_kind(t),
                    _ => crate::ast::ListElemKind::Val,
                };
                let d = SlotDesc { kind, word: word as u32, elem };
                word += kind.words();
                d
            })
            .collect();
        if descs.iter().all(|d| d.kind == SlotKind::Val) {
            return Rc::from(Vec::new());
        }
        Rc::from(descs)
    }
}

/// クラス `class` のスロットのレイアウトの8 バイト単位の数。
fn slot_words_of(class: &ClassValue) -> usize {
    match class.slot_descs.last() {
        Some(d) => d.word as usize + d.kind.words(),
        None => class.field_count * 2,
    }
}

/// スロット `p`（種類 `kind`）の値を捨てる（数は何もしない）。
///
/// # Safety
/// `p` は初期化済みのスロット（`kind` の値が入っている）で、この後で読まない・捨てないこと。
#[inline]
unsafe fn drop_slot(p: *mut u64, kind: SlotKind) {
    // SAFETY: 呼ぶ側の約束
    unsafe {
        match kind {
            SlotKind::Val => super::tagged_slot::drop_at(p),
            SlotKind::Str => std::ptr::drop_in_place(p as *mut crate::shared_text::SharedText),
            SlotKind::List => std::ptr::drop_in_place(p as *mut ListRef),
            SlotKind::Dict => std::ptr::drop_in_place(p as *mut DictRef),
            SlotKind::Inst => std::ptr::drop_in_place(p as *mut InstRef),
            SlotKind::F64 | SlotKind::I64 | SlotKind::Bool => {}
        }
    }
}

/// 空の `Value` の配列 `l` を種類 `elem` の配列に詰める（[`write_slot`] の `list` のスロット・3-11 の ⅷ）。借りている者がいれば詰めない。
/// ⚠ 呼び出しの外に出す（`write_slot` はインラインで、多くの格納の経路に展開される）。
#[inline(never)]
fn pack_empty_list(l: &ListRef, elem: crate::ast::ListElemKind) {
    if let Ok(mut d) = l.try_borrow_mut() {
        if d.is_empty() && d.kind() == crate::ast::ListElemKind::Val {
            d.pack(elem);
        }
    }
}

/// 空のスロット `p`（種類 `kind`）に `v` を置く。スロットに入らない種類の値なら置かずに `v` を返す（`int` は `float` のスロットに昇格して入る）。
///
/// # Safety
/// `p` は空のスロット（未初期化か、中身を捨てた）であること。
#[inline]
unsafe fn write_slot(p: *mut u64, desc: SlotDesc, v: Value) -> Result<(), Value> {
    let kind = desc.kind;
    // SAFETY: 呼ぶ側の約束（スロットは `kind` の大きさで、8 バイト境界）
    unsafe {
        match (kind, v) {
            (SlotKind::Val, v) => super::tagged_slot::write(p, v),
            (SlotKind::F64, Value::Float(f)) => *(p as *mut f64) = f,
            (SlotKind::F64, Value::Int(n)) => *(p as *mut f64) = n as f64,
            (SlotKind::I64, Value::Int(n)) => *(p as *mut i64) = n,
            (SlotKind::Bool, Value::Bool(b)) => *p = b as u64,
            (SlotKind::Str, Value::Str(s)) => std::ptr::write(p as *mut crate::shared_text::SharedText, s),
            (SlotKind::List, Value::List(l)) => {
                // 空の `Value` の配列（型の付かない `[]`）は宣言の要素の型の配列に詰める（生成コードがポインタで読み書きできる並びにする・
                // 3-11 の ⅷ）。配列の種類は値の意味を変えない。空のときだけ詰める（中を見ない）。借りている者がいれば詰めない
                if desc.elem != crate::ast::ListElemKind::Val {
                    pack_empty_list(&l, desc.elem);
                }
                std::ptr::write(p as *mut ListRef, l)
            }
            (SlotKind::Dict, Value::Dict(d)) => std::ptr::write(p as *mut DictRef, d),
            (SlotKind::Inst, Value::Instance(r)) => std::ptr::write(p as *mut InstRef, r),
            (_, v) => return Err(v),
        }
    }
    Ok(())
}

/// スロット `p`（種類 `kind`・初期化済み）の値を、写さずに見せる（[`ElemRef`]）。
///
/// # Safety
/// `p` は初期化済みのスロットで、返した値を使い終わるまで書き換えないこと（`'a` はインスタンスの借用）。
#[inline(always)]
unsafe fn view_slot<'a>(p: *mut u64, kind: SlotKind) -> ElemRef<'a> {
    // SAFETY: 呼ぶ側の約束。ポインタのスロットは参照カウントを足さずに値の形で見せる（捨てない・`ElemRef::view`）
    unsafe {
        match kind {
            SlotKind::Val => super::tagged_slot::view(p),
            SlotKind::F64 => ElemRef::num(Value::Float(*(p as *const f64))),
            SlotKind::I64 => ElemRef::num(Value::Int(*(p as *const i64))),
            SlotKind::Bool => ElemRef::view(Value::Bool(*p != 0)),
            SlotKind::Str => ElemRef::view(Value::Str(std::ptr::read(p as *const crate::shared_text::SharedText))),
            SlotKind::List => ElemRef::view(Value::List(std::ptr::read(p as *const ListRef))),
            SlotKind::Dict => ElemRef::view(Value::Dict(std::ptr::read(p as *const DictRef))),
            SlotKind::Inst => ElemRef::view(Value::Instance(std::ptr::read(p as *const InstRef))),
        }
    }
}

// プレフィックスは 32 バイト（⚠ 64 ビットの対象だけ・wasm32 のフロントエンドも同じコードをビルドする）。フィールドの無いブロック（24 バイト）と
// 合わせて 56 バイト（2-2 より前は `Rc` のボックス 64 バイトとブロックの 2 回、2-3 より前はスロットのレイアウトも別の確保）
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<InstanceData>() == 32);

/// スロットを持つクラスの、プレフィックスの前のビット列の 8 バイト単位の数: 可変のフラグ（フィールドごとに 1 bit）と、48 番目から先の初期化のフラグ。
#[inline]
fn ext_words_for(slots: usize) -> usize {
    slots.div_ceil(64) + slots.saturating_sub(block::INIT_IN_WORD).div_ceil(64)
}

/// クラスのインスタンスのレイアウト（[`InstanceData::new_empty`] が作るブロックの形・object_memory_plan.md 3-19 の ⅰ）。
///
/// メンバー: `inst_flags`（クラスで決まる `INST_*`）・`words`（ブロックの8 バイト単位の数）・`slots`（スロットの数・raw レイアウトは 0）・`ext`（プレフィックスの前の
/// ビット列の 8 バイト単位の数）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceShape {
    pub inst_flags: u32,
    pub words: usize,
    pub slots: usize,
    pub ext: usize,
}

/// クラス `class` のインスタンスのレイアウト（**唯一の定義**）。`class` の定義が型記述子に書き（[`ClassPtr::new_class`]）、型記述子がレイアウトを持たない
/// クラスはインスタンスを作るたびにこれで求める（[`InstanceData::new_empty`]）。
pub fn instance_shape(class: &ClassValue) -> InstanceShape {
    let inst_flags = if class.is_exception { INST_IS_EXCEPTION } else { 0 }
        | if class.new_type_base.is_some() { INST_IS_NEW_TYPE } else { 0 }
        | if class.raw_layout.is_some() { INST_HAS_RAW_LAYOUT } else { 0 };
    let (extra_words, slots) = match &class.raw_layout {
        Some(l) => (l.total_bytes.div_ceil(8), 0),
        None => (slot_words_of(class), class.field_count),
    };
    InstanceShape::of_parts(inst_flags, extra_words, slots)
}

impl InstanceShape {
    /// ブロックのヘッダの後ろの8 バイト単位の数 `extra_words`・スロットの数 `slots` のレイアウト。
    fn of_parts(inst_flags: u32, extra_words: usize, slots: usize) -> InstanceShape {
        InstanceShape { inst_flags, words: block::HEAD_WORDS + extra_words, slots, ext: ext_words_for(slots) }
    }
}

/// クラスの宣言から静的に求めた型記述子の中身（`.arc` の DLL が出す・3-19 の ⅲ）: [`ClassPtr::new_class`] が実行時に作る型記述子と同じ
/// フラグ・レイアウト・スロットのレイアウト（全部が `Value` のスロットなら空: [`SlotDesc::for_fields`] と同じ）。
///
/// メンバー: `flags`（`DESC_*`）・`shape`（[`InstanceShape`]）・`slots`（スロットのレイアウト）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticClassDesc {
    pub flags: u64,
    pub shape: InstanceShape,
    pub slots: Vec<SlotDesc>,
}

/// raw レイアウトのクラス `raw` か、スロットのレイアウトのクラス `slot`（本体は `body`）の型記述子（[`StaticClassDesc`]）。
/// ⚠ 静的な答えは**ヒント**: `class` の定義が実行時のクラスと照らし（[`ClassDesc::agrees_with`]）、違えば使わない。
pub fn static_class_desc(
    raw: Option<&StaticRawClass>,
    slot: Option<&StaticSlotClass>,
    body: &[crate::ast::Stmt],
) -> Option<StaticClassDesc> {
    use crate::ast::{FieldKind, Stmt};
    // インスタンスのフィールドの既定値（`exec_class_def` の `field_defaults`。`const` / `static mut` の値は入らない）
    let has_defaults =
        body.iter().any(|m| matches!(m, Stmt::Field { kind: FieldKind::Let | FieldKind::Mut, default: Some(_), .. }));
    let flags = DESC_LAYOUT | if has_defaults { 0 } else { DESC_NO_DEFAULTS };
    let (shape, slots) = match (raw, slot) {
        (Some(r), _) => (InstanceShape::of_parts(INST_HAS_RAW_LAYOUT, r.layout.total_bytes.div_ceil(8), 0), Vec::new()),
        (None, Some(s)) => {
            let words = s.slots.last().map_or(0, |d| d.word as usize + d.kind.words());
            let all_val = s.slots.iter().all(|d| d.kind == SlotKind::Val);
            (InstanceShape::of_parts(0, words, s.fields.len()), if all_val { Vec::new() } else { s.slots.clone() })
        }
        (None, None) => return None,
    };
    Some(StaticClassDesc { flags, shape, slots })
}

/// 組み込みの `Error` trait のインスタンスのフィールド（**唯一の定義**・宣言の順: 名前・型）。`Error` を実装するクラスのスロットの先頭に
/// この順で並ぶ（`Interpreter::build_field_index` が trait のフィールドを先に置く）。実行時の `trait_field_order` の `Error` と、
/// 生成コードが例外のクラスの型記述子を静的に求める経路（[`static_exception_desc`]・object_memory_plan.md 3-20 の ⅵ）が使う。
/// ⚠ 型検査器の `Error`（`parser::Parser::new` の `known_traits`・`built_in_stab/error.ars`）と同じ名前・型・順に保つこと。
pub const ERROR_TRAIT_FIELDS: [(&str, &str); 5] =
    [("message", "str"), ("code_context", "str"), ("file", "str"), ("line", "int"), ("col", "int")];

/// 組み込みの `Error` を実装するモジュールの例外のクラス（基は `Error` と、`field_less` が真になるフィールドの無い trait だけ・本体は
/// `body`）の型記述子（[`StaticClassDesc`]・object_memory_plan.md 3-20 の ⅵ）。スロットは [`ERROR_TRAIT_FIELDS`] の後に自分のフィールド
/// （宣言の順）で、種類は [`static_slot_layout`] と同じ規則（`name_of` は定義の時点のフィールドの型の名前）。`Error` を基に持たない
/// クラス・ほかの基を持つクラス・`Error` のフィールドを宣言し直すクラス（型検査が弾く）は `None`。
/// 型記述子は `except E` をポインタで照らすためのもので、生成コードはこのクラスを型記述子だけでは作らない（`Error` のフィールドの位置の値は
/// 送出のときに書く・既定値の無いフラグ [`DESC_NO_DEFAULTS`] は実行時の型記述子と揃えるだけ）。
/// ⚠ 静的な答えは**ヒント**: `class` の定義が実行時のクラスと照らし（[`ClassDesc::agrees_with`]）、違えば使わない。
///
/// 例: `static_exception_desc(&["Error".into()], &body, |_| false, |_| FieldTypeName::Other)`
pub fn static_exception_desc(
    bases: &[String],
    body: &[crate::ast::Stmt],
    field_less: impl Fn(&str) -> bool,
    name_of: impl Fn(&str) -> FieldTypeName,
) -> Option<StaticClassDesc> {
    use crate::ast::{FieldKind, Stmt};
    if !bases.iter().any(|b| b == "Error") || !bases.iter().all(|b| b == "Error" || field_less(b)) {
        return None;
    }
    let mut names: Vec<&str> = ERROR_TRAIT_FIELDS.iter().map(|(n, _)| *n).collect();
    let mut kinds: Vec<(SlotKind, crate::ast::ListElemKind)> =
        ERROR_TRAIT_FIELDS.iter().map(|(_, t)| static_field_slot(t, &name_of)).collect();
    let mut has_defaults = false;
    for st in body {
        let Stmt::Field { name, kind, type_ann, default, .. } = st else { continue };
        if matches!(kind, FieldKind::Const | FieldKind::StaticMut) {
            continue;
        }
        if names.contains(&name.as_str()) {
            return None;
        }
        has_defaults |= default.is_some();
        names.push(name);
        kinds.push(static_field_slot(type_ann, &name_of));
    }
    let mut word = 0u32;
    let slots: Vec<SlotDesc> = kinds
        .into_iter()
        .map(|(kind, elem)| {
            let d = SlotDesc { kind, word, elem };
            word += kind.words() as u32;
            d
        })
        .collect();
    let all_val = slots.iter().all(|d| d.kind == SlotKind::Val);
    let flags = DESC_LAYOUT | if has_defaults { 0 } else { DESC_NO_DEFAULTS };
    let shape = InstanceShape::of_parts(0, word as usize, names.len());
    Some(StaticClassDesc { flags, shape, slots: if all_val { Vec::new() } else { slots } })
}

impl InstanceShape {
    /// 型記述子 `d` が持つレイアウト（`d` に [`DESC_LAYOUT`] があること）。
    #[inline(always)]
    fn of_desc(d: &ClassDesc) -> InstanceShape {
        InstanceShape { inst_flags: d.inst_flags as u32, words: d.words as usize, slots: d.slots as usize, ext: d.ext as usize }
    }
}

impl Drop for InstanceData {
    /// ブロックの中のスロットの値と、プレフィックスのクラスの参照（空なら何もしない）を捨てる。`InstRef` が最後の参照を捨てるときだけ呼ばれる。
    /// ⚠ 共有中（D-2）のインスタンスのクラスの参照は返さない: 最後の参照を捨てるのは作ったスレッドとは限らず、そのクラスの参照の
    ///   数は作ったスレッドだけが数える（object_memory_plan.md 2-10）。クラスはプロセスの終わりまで残る（D-12 と同じ）。
    fn drop(&mut self) {
        for idx in 0..self.slots() {
            if self.slot_initialized(idx) {
                let d = self.slot_desc(idx);
                // SAFETY: 初期化済みのスロット。これより後に読む者はいない
                unsafe { drop_slot(self.slot_ptr(d), d.kind) };
            }
        }
        if !self.is_shared() {
            // SAFETY: 捨てるのはここだけで、これより後に読まない
            unsafe { std::mem::ManuallyDrop::drop(&mut self.prefix_class) };
        }
    }
}

impl std::fmt::Debug for InstanceData {
    /// 2-2 より前の `#[derive(Debug)]`（`raw` / `class` / `boxed_fields`）と同じ形。バイト 0〜7（管理用の 8 バイト）は 0 と出す。スロットは以前の
    /// `Option<(値, 可変か)>` の形で出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // ⚠ スロットのレイアウトは `raw` に入れない（2-3 より前と同じく、`raw` は先頭の 8 バイトと raw レイアウトのフィールドだけ）
        let raw_words = if self.slots() > 0 { block::HEAD_WORDS } else { self.words() };
        let mut raw = Vec::with_capacity(raw_words);
        raw.push(0u64);
        raw.extend((1..raw_words).map(|i| self.word(i)));
        let boxed: Vec<Option<(Value, bool)>> =
            (0..self.slots()).map(|i| self.field_ref(i).map(|v| (v.to_value(), self.mut_bit(i)))).collect();
        f.debug_struct("InstanceData").field("raw", &raw).field("class", self.class()).field("boxed_fields", &boxed).finish()
    }
}

impl InstanceData {
    /// プレフィックスの中身（[`InstRef`] の確保が使う）。`class` が空なら、型記述子 `desc` のスロットのレイアウトを使う（型記述子はレイアウトを持つこと）。
    pub(super) fn from_parts(
        class: Option<Rc<ClassValue>>,
        desc: super::ClassPtr,
        block: std::ptr::NonNull<u64>,
        words: usize,
        slots: usize,
        ext: usize,
    ) -> Self {
        assert!(words <= u32::MAX as usize && slots <= 0xFFFF && ext <= 0xFFFF, "an instance has too many fields");
        let descs = match &class {
            Some(c) if c.slot_descs.is_empty() => std::ptr::null(),
            Some(c) => c.slot_descs.as_ptr(),
            None => {
                let d = desc.desc();
                assert!(d.flags & DESC_LAYOUT != 0, "an instance without its class needs a descriptor with the layout");
                if slots == 0 { std::ptr::null() } else { d.slot_descs }
            }
        };
        InstanceData {
            prefix_class: std::mem::ManuallyDrop::new(class),
            block,
            sizes: words as u64 | (slots as u64) << 32 | (ext as u64) << 48,
            descs,
        }
    }

    /// このインスタンスのクラス（メソッドを引く・型を調べる）。共有中（D-2）のインスタンスは、このスレッドの写し
    /// （`thread_classes::class_ptr_for_desc`・同じ型記述子を持つ）を返す: 作ったスレッドのクラスの参照カウント・メソッドのキャッシュに
    /// ほかのスレッドから触らない（object_memory_plan.md 2-10）。
    ///
    /// 例: `let cls = inst_rc.borrow().class().clone();`
    #[inline(always)]
    pub fn class(&self) -> &Rc<ClassValue> {
        match &*self.prefix_class {
            Some(c) if !self.is_shared() => c,
            _ => self.class_of_thread(),
        }
    }

    /// プレフィックスのクラスを、同じ型記述子の `class` に付け替える（非同期タスクが返したインスタンスを、受け取ったスレッドのクラスに・
    /// open_bugs.md #79・`async_mgr::rehome_result`）。付け替えたら真。共有中のインスタンス（クラスは使うスレッドの表から引く）と、
    /// もう `class` を持つインスタンスは何もしない。
    ///
    /// ⚠ 呼ぶのは、元のクラス（タスクのスレッドのコピー）を数えるスレッドがもういないとき（タスクのスレッドを join した後）だけ。
    pub(crate) fn rehome_class(&mut self, class: &Rc<ClassValue>) -> bool {
        if self.is_shared() || matches!(&*self.prefix_class, Some(c) if Rc::ptr_eq(c, class)) {
            return false;
        }
        debug_assert_eq!(class.desc.addr(), self.class_desc().addr(), "rehome to a class with another descriptor");
        // スロットのレイアウトは同じ型記述子なので同じ中身（`from_parts` と同じ選び方で、新しいクラスの並びを指す）
        if !self.descs.is_null() || !class.slot_descs.is_empty() {
            self.descs = if class.slot_descs.is_empty() { std::ptr::null() } else { class.slot_descs.as_ptr() };
        }
        let old = std::mem::replace(&mut *self.prefix_class, Some(class.clone()));
        drop(old);
        true
    }

    /// このスレッドの表から、型記述子でクラスを引く（共有中のインスタンス・プレフィックスのクラスが空のインスタンス）。
    #[inline(never)]
    fn class_of_thread(&self) -> &Rc<ClassValue> {
        // SAFETY: 表の項目は `Box` で、スレッドが終わるまで消さない（`thread_classes`）。返す参照は、このインスタンスの借用
        //   （このスレッドの中）より長く生きない
        unsafe { &*super::thread_classes::class_ptr_for_desc(self.class_desc().addr()) }
    }

    /// このインスタンスのクラスの型記述子（型の判定・IC の照合）。[`Self::class`] と同じ型記述子で、ブロックのバイト 8 から読む（作った後に
    /// 変えない 8 バイト・型記述子は解放しない）。
    ///
    /// 例: `if inst.class_desc() == want { .. }`
    #[inline(always)]
    pub fn class_desc(&self) -> super::ClassPtr {
        // SAFETY: バイト 8〜15 は作るとき（`new_empty` / `copy_of`）に型記述子のポインタを書いた 8 バイト
        match unsafe { super::ClassPtr::from_addr(self.word(block::CLASS_WORD) as usize) } {
            Some(d) => d,
            None => unreachable!("an instance block holds its class descriptor"),
        }
    }

    /// スロットのレイアウト（`field_index`・`raw_layout`・`field_mutability_vec`・`field_checks`・`field_count`）を読むためのクラス。
    /// 共有中かを見ずにプレフィックスのクラスを返す: これらは作った後に変えないスロットで、コピーと同じ中身。⚠ 読むのは `Rc` / `Cell` /
    /// `RefCell` を数えも書きもしないスロットだけ（メソッド・`static mut`・キャッシュは [`Self::class`]）。空ならこのスレッドの表から引く。
    #[inline(always)]
    fn shape(&self) -> &ClassValue {
        match &*self.prefix_class {
            Some(c) => c,
            None => self.class_of_thread(),
        }
    }

    /// プレフィックス `prefix` のクラス（作ったスレッドのもの）を、借用を取らずに読む。共有中のフラグを立てる前（作ったスレッドの中）だけ
    /// 使う（`InstRef::mark_shared` → `thread_classes::prepare_for_sharing`）。プレフィックスのクラスが空なら、このスレッドの表から引く。
    ///
    /// # Safety
    /// `prefix` は生きているインスタンスのプレフィックスで、このスレッドだけが持つ（共有中でない）こと。返す参照はインスタンスより長く
    /// 使わないこと。`prefix_class` は作った後に書かないスロットなので、このスレッドが書く借用を持っていても読める。
    #[inline]
    pub(super) unsafe fn own_class_of<'a>(prefix: *const InstanceData) -> &'a Rc<ClassValue> {
        // SAFETY: 呼ぶ側の約束。スロットのポインタから読む（プレフィックス全体への参照は作らない）
        let class = unsafe { &*std::ptr::addr_of!((*prefix).prefix_class).cast::<Option<Rc<ClassValue>>>() };
        match class {
            Some(c) => c,
            None => {
                // SAFETY: 呼ぶ側の約束（生きているプレフィックス）。ブロックのバイト 8〜15 は型記述子のポインタ。表の項目はスレッドが終わるまで消さない
                unsafe {
                    let block = std::ptr::addr_of!((*prefix).block).read();
                    let desc = block.as_ptr().add(block::CLASS_WORD).read() as usize;
                    &*super::thread_classes::class_ptr_for_desc(desc)
                }
            }
        }
    }

    /// 共有中のフラグ（D-2）が立っているか（ブロックのバイト 0〜7 を読む）。
    #[inline(always)]
    fn is_shared(&self) -> bool {
        super::inst_ref::mgmt::load(self.block.as_ptr()) & super::inst_ref::mgmt::SHARED != 0
    }

    /// ブロックの中のスロットの数。
    #[inline(always)]
    pub(super) fn slots(&self) -> usize {
        ((self.sizes >> 32) & 0xFFFF) as usize
    }

    /// プレフィックスの前のビット列の 8 バイト単位の数。
    #[inline(always)]
    pub(super) fn ext_words(&self) -> usize {
        (self.sizes >> 48) as usize
    }

    /// フィールド `idx`（スロットを持つクラス・範囲の内）のスロット。
    #[inline(always)]
    fn slot_desc(&self, idx: usize) -> SlotDesc {
        debug_assert!(idx < self.slots());
        if self.descs.is_null() {
            return SlotDesc::value_at(idx);
        }
        // SAFETY: レイアウトはクラスのスロットの数（= `slots`）だけあり、`class` が生かしている。`idx` は範囲の内（呼ぶ側が確かめた）
        unsafe { *self.descs.add(idx) }
    }

    /// スロット `d` のポインタ（ブロックの中）。
    #[inline(always)]
    fn slot_ptr(&self, d: SlotDesc) -> *mut u64 {
        // SAFETY: スロットはブロックの先頭の 8 バイトの直後（`new_empty` がクラスのスロットのレイアウトの大きさで確保した）
        unsafe { self.block.as_ptr().add(block::HEAD_WORDS + d.word as usize) }
    }

    /// スロットを持つクラスのフィールド `idx` に `val` を置く（初期化済みなら古い値を捨ててから）。スロットに入らない種類の値なら置かずに
    /// `val` を返す。初期化のフラグ・可変のフラグも書く。
    fn put_slot(&mut self, idx: usize, val: Value, mutable: bool) -> Result<(), Value> {
        if idx >= self.slots() {
            return Err(val);
        }
        let d = self.slot_desc(idx);
        let p = self.slot_ptr(d);
        if self.slot_initialized(idx) {
            // 入るかを先に見る（入らない値で古い値を捨てない）
            let fits = matches!(
                (d.kind, &val),
                (SlotKind::Val, _)
                    | (SlotKind::F64, Value::Float(_) | Value::Int(_))
                    | (SlotKind::I64, Value::Int(_))
                    | (SlotKind::Bool, Value::Bool(_))
                    | (SlotKind::Str, Value::Str(_))
                    | (SlotKind::List, Value::List(_))
                    | (SlotKind::Dict, Value::Dict(_))
                    | (SlotKind::Inst, Value::Instance(_))
            );
            if !fits {
                return Err(val);
            }
            // SAFETY: 初期化済みのスロットの古い値を捨て、すぐ下で置き直す
            unsafe { drop_slot(p, d.kind) };
        }
        // SAFETY: 空のスロット（未初期化か、捨てた）
        if let Err(v) = unsafe { write_slot(p, d, val) } {
            return Err(v);
        }
        self.mark_initialized(idx);
        self.set_mut_bit(idx, mutable);
        Ok(())
    }

    /// プレフィックスの前のビット列の 8 バイト `w` のポインタ（バイト 0〜: 可変のフラグ、その後ろ: 48 番目から先の初期化のフラグ）。
    #[inline(always)]
    fn ext_word_ptr(&self, w: usize) -> *mut u64 {
        debug_assert!(w < self.ext_words());
        // SAFETY: ビット列はプレフィックス（この構造体）の直前に 8 × `ext_words` バイト（`InstRef::alloc`）
        unsafe { (self as *const InstanceData as *mut u64).sub(self.ext_words() - w) }
    }

    /// スロット `idx` の可変のフラグ。
    #[inline(always)]
    fn mut_bit(&self, idx: usize) -> bool {
        // SAFETY: スロットを持つクラスのビット列は生きている確保の中
        unsafe { *self.ext_word_ptr(idx / 64) & (1u64 << (idx % 64)) != 0 }
    }

    /// スロット `idx` の可変のフラグを書く。
    #[inline(always)]
    fn set_mut_bit(&mut self, idx: usize, mutable: bool) {
        let p = self.ext_word_ptr(idx / 64);
        let bit = 1u64 << (idx % 64);
        // SAFETY: 同上（書くために借りているか作りたて）
        unsafe { *p = if mutable { *p | bit } else { *p & !bit } }
    }

    /// スロット `idx` の初期化のフラグのポインタと bit（48 番目から先はビット列）。
    #[inline(always)]
    fn init_cell(&self, idx: usize) -> (*mut u64, u64) {
        if idx < block::INIT_IN_WORD {
            // SAFETY: バイト 16〜23 はブロックの中
            (unsafe { self.block.as_ptr().add(block::FLAGS_WORD) }, block::init_bit(idx))
        } else {
            let k = idx - block::INIT_IN_WORD;
            (self.ext_word_ptr(self.slots().div_ceil(64) + k / 64), 1u64 << (k % 64))
        }
    }

    /// スロット `idx` を初期化済みにする。
    #[inline(always)]
    fn mark_initialized(&mut self, idx: usize) {
        let (p, bit) = self.init_cell(idx);
        // SAFETY: `init_cell` のポインタは生きている確保の中（書くために借りているか作りたて）
        unsafe { *p |= bit }
    }

    /// スロット `idx` を未初期化に戻す（中身は捨てない: まだ値を入れていないコピー・[`Self::copy_unfilled`]）。
    fn clear_initialized(&mut self, idx: usize) {
        let (p, bit) = self.init_cell(idx);
        // SAFETY: 同上
        unsafe { *p &= !bit }
    }

    /// ブロックの8 バイト単位の数。
    #[inline]
    pub(super) fn words(&self) -> usize {
        (self.sizes & 0xFFFF_FFFF) as usize
    }

    /// ブロックの 8 バイト `i`（1 以上）。
    #[inline(always)]
    fn word(&self, i: usize) -> u64 {
        debug_assert!(i >= 1 && i < self.words());
        // SAFETY: ブロックは同じ確保の中で 8 × `words` バイト。バイト 0〜7 は読まない
        unsafe { self.block.as_ptr().add(i).read() }
    }

    /// ブロックの 8 バイト `i`（1 以上）を書く。
    #[inline(always)]
    fn set_word(&mut self, i: usize, v: u64) {
        debug_assert!(i >= 1 && i < self.words());
        // SAFETY: 同上（書くために借りているか作りたて）
        unsafe { self.block.as_ptr().add(i).write(v) }
    }

    /// ブロックの先頭へのポインタ（テスト: 生成コードと同じ手順で読み書きする）。⚠ バイト 0〜7 は書かないこと。
    #[cfg(test)]
    pub fn block_ptr(&self) -> *mut u64 {
        self.block.as_ptr()
    }

    /// クラス定義に従って空インスタンス（全スロット未初期化）を生成する。
    /// `extra_flags` に `INST_IMMUTABLE` 等を渡せる。クラス由来のフラグ
    /// （is_exception / new_type / raw_layout）は自動で立つ。
    ///
    /// 例: `let r = InstRef::new(InstanceData::new_empty(class, 0));`
    pub fn new_empty(class: Rc<ClassValue>, extra_flags: u32) -> NewInstance {
        const _: () = assert!(block::HEAD_WORDS == 3 && block::CLASS_WORD == 1 && block::FLAGS_WORD == 2);
        // レイアウトは型記述子から読む（`class` の定義で作った型記述子・3-19 の ⅰ）。型記述子がレイアウトを持たないクラスはクラスから求める
        let d = class.desc.desc();
        let shape = if d.flags & DESC_LAYOUT != 0 { InstanceShape::of_desc(d) } else { instance_shape(&class) };
        debug_assert_eq!(shape, instance_shape(&class), "the class descriptor of '{}' disagrees with the class", class.name);
        let flags = extra_flags | shape.inst_flags;
        let cls = class.desc.addr() as u64;
        let fl = (flags >> block::FLAGS_DOWN) as u64;
        // バイト 8 から先（バイト 0〜7 は `alloc` が書く）。ビット列は 0（未初期化・不変）。スロットは埋めない（未初期化のスロットは読まない・`InstRef::alloc`）
        let desc = class.desc;
        InstRef::alloc(Some(class), desc, shape.words, shape.slots, shape.ext, |b| {
            // SAFETY: ブロックは 8 × `shape.words` バイト（8 × `HEAD_WORDS` 以上）
            unsafe {
                b.add(block::CLASS_WORD).write(cls);
                b.add(block::FLAGS_WORD).write(fl);
            }
        })
    }

    /// クラスの型記述子 `desc`（レイアウトを持つ・既定値の無いクラス）だけで作る空のインスタンス（object_memory_plan.md 3-19 の ⅳ・インタープリターに
    /// 触らない）。プレフィックスのクラスは空（このスレッドの表から引く・3-19 の ⅱ: 型記述子を使った `class` の定義が表に入れた）。スロットを持つクラスは
    /// 可変のフラグのバイト 0〜7 を `mut_bits` にする（[`Self::apply_mut_words`] と同じ・スロット 0〜63）。`new_empty(class, 0)` と同じブロックになる。
    ///
    /// 例: `InstRef::new(InstanceData::new_from_desc(p, mut_bits)).into_block()`（`ar_alloc_instance_desc`）
    pub fn new_from_desc(desc: super::ClassPtr, mut_bits: u64) -> NewInstance {
        let d = desc.desc();
        assert!(d.flags & DESC_LAYOUT != 0, "an instance made from its descriptor needs the layout");
        let shape = InstanceShape::of_desc(d);
        let cls = desc.addr() as u64;
        let fl = (shape.inst_flags >> block::FLAGS_DOWN) as u64;
        let mut inst = InstRef::alloc(None, desc, shape.words, shape.slots, shape.ext, |b| {
            // SAFETY: ブロックは 8 × `shape.words` バイト（8 × `HEAD_WORDS` 以上）
            unsafe {
                b.add(block::CLASS_WORD).write(cls);
                b.add(block::FLAGS_WORD).write(fl);
            }
        });
        if shape.slots > 0 {
            inst.apply_mut_words(&[(u64::MAX, mut_bits)]);
        }
        inst
    }

    /// `src` と同じブロック（クラスの型記述子・flags・初期化のフラグ・raw フィールド）とビット列（可変のフラグ）を写した新しいインスタンス。
    /// プレフィックスのクラスは `class`、初期化済みのスロットの値は `map` で写す（未初期化のスロットは `Value::None`）。深いコピー・スレッドへ送るコピーが
    /// 使う（raw ブロックは POD なので写すだけ）。
    fn copy_of(src: &InstanceData, class: Rc<ClassValue>, mut map: impl FnMut(&Value) -> Value) -> NewInstance {
        let (words, n, ext) = (src.words(), src.slots(), src.ext_words());
        let head_and_raw = if n > 0 { block::HEAD_WORDS } else { words };
        let desc = src.class_desc();
        let inst = InstRef::alloc(Some(class), desc, words, n, ext, |b| {
            // SAFETY: `src` のブロックの、バイト 8 から始まる先頭の残り（バイト 8〜23）と raw フィールド（バイト 0〜7 とスロットは写さない）。初期化済みのスロットを全部書く
            // （`map` がパニックしたら、書きかけのブロックは捨てずに漏らす: フラグのあるスロットを全部書く前に捨てると、中身の無い値を捨てる）
            unsafe {
                std::ptr::copy_nonoverlapping(src.block.as_ptr().add(1), b.add(1), head_and_raw - 1);
                for i in 0..n {
                    if src.slot_initialized(i) {
                        let d = src.slot_desc(i);
                        let v = map(&view_slot(src.slot_ptr(d), d.kind));
                        if write_slot(b.add(block::HEAD_WORDS + d.word as usize), d, v).is_err() {
                            panic!("copy_of: the copied value of field {i} does not fit its slot");
                        }
                    }
                }
            }
        });
        for w in 0..ext {
            // SAFETY: 同じ数のビット列
            unsafe { *inst.ext_word_ptr(w) = *src.ext_word_ptr(w) };
        }
        inst
    }

    /// [`Self::copy_mapped`] の 1 段目: スロットがまだ空（未初期化）のコピー。中身は [`Self::fill_from`] で入れる（`copy_flat`・open_bugs.md の
    /// #59）。`src` はスロットを持つこと（raw レイアウトのクラスは中に値を持たないので、[`Self::copy_mapped`] で写す）。
    pub(super) fn copy_unfilled(src: &InstanceData, class: Rc<ClassValue>) -> NewInstance {
        let (words, n, ext) = (src.words(), src.slots(), src.ext_words());
        debug_assert!(n > 0, "an instance without slots has nothing to fill");
        let mut inst = InstRef::alloc(Some(class), src.class_desc(), words, n, ext, |b| {
            // SAFETY: ブロックのバイト 8〜23（クラスの型記述子・flags・初期化のフラグ）。初期化のフラグは下で下ろす
            unsafe { std::ptr::copy_nonoverlapping(src.block.as_ptr().add(1), b.add(1), block::HEAD_WORDS - 1) }
        });
        for w in 0..ext {
            // SAFETY: 同じ数のビット列
            unsafe { *inst.ext_word_ptr(w) = *src.ext_word_ptr(w) };
        }
        for i in 0..n {
            inst.clear_initialized(i);
        }
        inst
    }

    /// [`Self::copy_unfilled`] で作ったコピーに、`src` のフィールドの値を `map` で写して入れる。
    pub(super) fn fill_from(&mut self, src: &InstanceData, map: impl Fn(&Value) -> Value) {
        for i in 0..src.slots() {
            if src.slot_initialized(i) {
                let d = src.slot_desc(i);
                // SAFETY: `src` の初期化済みのスロット（借りている間だけ読む）
                let held = unsafe { view_slot(src.slot_ptr(d), d.kind) };
                let v = map(&held);
                // SAFETY: `self` は `src` と同じレイアウトで、スロット `i` はまだ空
                if unsafe { write_slot(self.slot_ptr(d), d, v) }.is_err() {
                    panic!("fill_from: the copied value of field {i} does not fit its slot");
                }
                self.mark_initialized(i);
            }
        }
    }

    /// C の構造体のバイト列から、コンストラクタを呼ばずにインスタンスを作る（値返し・構造体の配列の展開・4-6）。
    /// クラスは C と同じ raw レイアウトを持つこと。全フィールドを初期化済み・書き換え可能にする（C の構造体のクラスは
    /// フィールドがすべて `mut`）。
    pub fn from_c_bytes(class: Rc<ClassValue>, bytes: &[u8]) -> Result<NewInstance, String> {
        let Some(layout) = class.raw_layout.clone() else {
            return Err(format!("TypeError: class '{}' does not have the C layout of a struct", class.name));
        };
        let size = layout.c_size();
        if bytes.len() < size {
            return Err(format!(
                "RuntimeError: struct '{}' needs {size} bytes, but {} were given",
                class.name,
                bytes.len()
            ));
        }
        // 符号なし 64 ビットの 2^63 以上は Arrow の `int` に入らないので、境界で OverflowError（1-6 と同じ。写したまま
        // にすると、フィールドを読んだときに黙って負になる）
        for f in &layout.fields {
            if matches!(f.width, RawWidth::U64) {
                let mut b8 = [0u8; 8];
                b8.copy_from_slice(&bytes[f.byte_offset..f.byte_offset + 8]);
                if u64::from_le_bytes(b8) > i64::MAX as u64 {
                    return Err(format!("OverflowError: {}", super::U64_OVERFLOW_MSG));
                }
            }
        }
        let mut inst = InstanceData::new_empty(class, 0);
        inst.raw_bytes_mut()[..size].copy_from_slice(&bytes[..size]);
        // 初期化済みのフラグ（raw レイアウトは 24 フィールドまで）
        for i in 0..layout.fields.len() {
            inst.mark_initialized(i);
        }
        Ok(inst)
    }

    /// ブロックのバイト 8 から先（クラスの型記述子・flags・raw フィールド）が `other` と同じか（テスト用の比較・スロットを持たないクラス）。
    #[cfg(test)]
    pub(crate) fn same_block(&self, other: &InstanceData) -> bool {
        self.slots() == 0 && other.slots() == 0 && self.words() == other.words() && (1..self.words()).all(|i| self.word(i) == other.word(i))
    }

    /// flags（`INST_*` の u32）。⚠ 初期化のフラグは含まない（[`Self::slot_initialized`]）。
    #[inline]
    pub fn flags(&self) -> u32 {
        ((self.word(block::FLAGS_WORD) & block::FLAGS_MASK) as u32) << block::FLAGS_DOWN
    }

    /// flags（`INST_*` の u32）を書く（初期化のフラグは変えない）。
    #[inline]
    pub fn set_flags(&mut self, f: u32) {
        let init = self.word(block::FLAGS_WORD) & !block::FLAGS_MASK;
        self.set_word(block::FLAGS_WORD, init | ((f >> block::FLAGS_DOWN) as u64 & block::FLAGS_MASK));
    }

    #[inline]
    pub fn flags_or(&mut self, bits: u32) {
        let f = self.flags() | bits;
        self.set_flags(f);
    }

    #[inline]
    pub fn has_raw_layout(&self) -> bool {
        self.flags() & INST_HAS_RAW_LAYOUT != 0
    }

    /// raw レイアウトのフィールドのバイト数（スロットを持つクラスは 0: ブロックの後ろはスロットのレイアウトで、バイトとして見せない）。
    #[inline(always)]
    fn raw_len(&self) -> usize {
        if self.slots() == 0 { (self.words() - block::HEAD_WORDS) * 8 } else { 0 }
    }

    /// raw フィールド領域（ヘッダ直後）へのバイトスライス。raw レイアウトを持たないクラスは空。
    #[inline]
    pub(crate) fn raw_bytes(&self) -> &[u8] {
        let ptr = self.block.as_ptr() as *const u8;
        // SAFETY: フィールドの領域はブロックの中（バイト 0〜7 を含まない）
        unsafe { std::slice::from_raw_parts(ptr.add(block::FIELDS_OFFSET), self.raw_len()) }
    }

    #[inline]
    pub(crate) fn raw_bytes_mut(&mut self) -> &mut [u8] {
        let ptr = self.block.as_ptr() as *mut u8;
        // SAFETY: 同上
        unsafe { std::slice::from_raw_parts_mut(ptr.add(block::FIELDS_OFFSET), self.raw_len()) }
    }

    /// スロット `idx` が初期化済みかどうか（バイト 16〜23 の初期化のフラグ・48 番目から先はビット列）。範囲の外は偽。
    /// ⚠ 0〜47 番はバイト 16〜23 だけを見る（フィールドの数より先のフラグは立たないので、範囲を確かめない・クラスを引かない）。
    #[inline(always)]
    pub fn slot_initialized(&self, idx: usize) -> bool {
        if idx < block::INIT_IN_WORD {
            return self.word(block::FLAGS_WORD) & block::init_bit(idx) != 0;
        }
        if idx >= self.slots() {
            return false;
        }
        let (p, bit) = self.init_cell(idx);
        // SAFETY: `init_cell` のポインタは生きている確保の中
        unsafe { *p & bit != 0 }
    }
    /// 属性読み出しの IC の命中判定（**唯一の実装**・native_object_access_plan.md 2-1）。
    ///
    /// `packed` は `AttrCache` の中身（VM・ツリーウォークは `Cell`、ネイティブは DLL 内の `AtomicU64`）。
    /// クラスの鍵（`ClassPtr::ic_key`）が当たれば `(slot, アクセスレベル)`、ほかは `None`（呼ぶ側が `get_attr_val` のミス経路へ回す）。
    /// ⚠ アクセスレベルにかかわらず当てる（`private` / `protected` は型検査が確かめたので実行時は見ない・call_speed_plan.md 5-5。
    /// 以前は VM・ネイティブが public 以外を当てず、検査のあるミス経路へ回していた）。値は呼ぶ側が [`Self::field_value`] で読む
    /// （未初期化の slot は `None` でミス経路へ）。
    /// `name` はデバッグビルドの照合にだけ使う（release では呼ばれないので名前の表を引かない）。
    /// ⚠ 以前は VM の `GetAttr` / `GetAttrLocal` とツリーウォークの `eval_attr` が同じ判定を各自で書いていた。
    /// ⚠⚠ **値の読み出しまでここに入れない**。`#[inline(always)]` で `field_value`（raw レイアウトの幅ごとの
    ///   変換を含む）まで `exec_op` に展開され、`bench_field_access` が 6% 遅くなった（実測・2-1）。
    #[inline(always)]
    pub(crate) fn ic_slot<'n>(
        &self,
        packed: u64,
        name: impl FnOnce() -> &'n str,
    ) -> Option<(usize, u8)> {
        let (idx, access) = crate::ast::AttrCache::probe(packed, self.class_desc().ic_key())?;
        debug_assert_eq!(
            self.shape().field_index.get(name()).copied(),
            Some(idx),
            "attr IC slot mismatch on class {:?}",
            self.class_desc()
        );
        Some((idx, access))
    }

    /// スロット `idx` の値を読み出す（未初期化なら `None`）。raw クラスは幅変換込み。
    pub fn field_value(&self, idx: usize) -> Option<Value> {
        if self.has_raw_layout() {
            if !self.slot_initialized(idx) {
                return None;
            }
            let layout = self.shape().raw_layout.as_ref()?;
            let desc = layout.fields.get(idx)?;
            let bytes = self.raw_bytes();
            let o = desc.byte_offset;
            Some(match desc.width {
                RawWidth::I8 => Value::Int(bytes[o] as i8 as i64),
                RawWidth::U8 => Value::Int(bytes[o] as i64),
                RawWidth::I16 => Value::Int(i16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
                RawWidth::U16 => Value::Int(u16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
                RawWidth::I32 => Value::Int(i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
                RawWidth::U32 => Value::Int(u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
                RawWidth::I64 | RawWidth::U64 => {
                    Value::Int(i64::from_le_bytes(bytes[o..o + 8].try_into().unwrap()))
                }
                RawWidth::F32 => Value::Float(f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as f64),
                RawWidth::F64 => Value::Float(f64::from_le_bytes(bytes[o..o + 8].try_into().unwrap())),
            })
        } else {
            self.field_ref(idx).map(|v| v.to_value())
        }
    }

    /// スロット `idx` の値を、写さずに `f` に渡す（raw レイアウトは数なので、読んだ値を渡す）。
    #[inline]
    pub(crate) fn with_field<R>(&self, idx: usize, f: impl FnOnce(&Value) -> R) -> Option<R> {
        match self.has_raw_layout() {
            true => self.field_value(idx).map(|v| f(&v)),
            // 数のスロットは値を作って渡す（見せる値を作らない・2-6 の ⅲ）
            false => {
                let (kind, p) = self.slot_at(idx)?;
                // SAFETY: `slot_at` は初期化済みのスロット（種類 `kind`）のポインタを返す。値はこの借用の間だけ使う
                Some(unsafe {
                    match kind {
                        SlotKind::F64 => f(&Value::Float(*(p as *const f64))),
                        SlotKind::I64 => f(&Value::Int(*(p as *const i64))),
                        kind => f(&view_slot(p, kind)),
                    }
                })
            }
        }
    }

    /// スロット `idx` の可変フラグを返す（未初期化スロットは None）。
    pub fn field_mutable(&self, idx: usize) -> Option<bool> {
        if self.has_raw_layout() {
            if !self.slot_initialized(idx) {
                return None;
            }
            if self.flags() & INST_IMMUTABLE != 0 {
                return Some(false);
            }
            Some(self.shape().field_mutability_vec.get(idx).copied().unwrap_or(true))
        } else {
            self.slot_initialized(idx).then(|| self.mut_bit(idx))
        }
    }

    /// スロット `idx` へ書き込む（可変性検査なしの生ストア）。
    /// raw クラスで値の型がスロット形式に合わない場合は `false` を返す。
    pub fn store_field(&mut self, idx: usize, val: Value, mutable: bool) -> bool {
        if self.has_raw_layout() {
            // 記述子（`Copy`）だけを写す（並びの `Rc` を写さない・copy_alloc_speed_plan.md 7-10）
            let Some(desc) = self.shape().raw_layout.as_ref().and_then(|l| l.fields.get(idx).copied()) else { return false };
            let o = desc.byte_offset;
            {
                let bytes = self.raw_bytes_mut();
                match (desc.width, &val) {
                    (RawWidth::I8 | RawWidth::U8, Value::Int(n)) => bytes[o] = *n as u8,
                    (RawWidth::I16 | RawWidth::U16, Value::Int(n)) => {
                        bytes[o..o + 2].copy_from_slice(&(*n as u16).to_le_bytes())
                    }
                    (RawWidth::I32 | RawWidth::U32, Value::Int(n)) => {
                        bytes[o..o + 4].copy_from_slice(&(*n as u32).to_le_bytes())
                    }
                    (RawWidth::I64 | RawWidth::U64, Value::Int(n)) => {
                        bytes[o..o + 8].copy_from_slice(&n.to_le_bytes())
                    }
                    (RawWidth::F32, Value::Float(f)) => {
                        bytes[o..o + 4].copy_from_slice(&(*f as f32).to_le_bytes())
                    }
                    (RawWidth::F64, Value::Float(f)) => {
                        bytes[o..o + 8].copy_from_slice(&f.to_le_bytes())
                    }
                    // int → float フィールドの自動昇格
                    (RawWidth::F32, Value::Int(n)) => {
                        bytes[o..o + 4].copy_from_slice(&(*n as f32).to_le_bytes())
                    }
                    (RawWidth::F64, Value::Int(n)) => {
                        bytes[o..o + 8].copy_from_slice(&(*n as f64).to_le_bytes())
                    }
                    _ => return false,
                }
            }
            { let w = self.word(block::FLAGS_WORD); self.set_word(block::FLAGS_WORD, w | block::init_bit(idx)); } // 初期化のフラグ
            true
        } else {
            if idx >= self.slots() {
                return false;
            }
            // ── boxed レイアウトの型検査（A-3）──────────────────────────────
            //
            // ⚠⚠ **以前はここが無検査だった。** raw レイアウト経路（上）は「値がスロット形式に
            //    合うか」を見るのに、boxed 経路は受け取った値をそのまま入れていた。
            //    raw レイアウトが付くのは「trait 継承なし・全フィールドが int/float 系」の
            //    ときだけなので、`str` が 1 つ混ざる／trait を 1 つ実装する／
            //    **テンプレートクラスである**だけで検査が消え、静的検査が届かない経路
            //    （FFI・ネイティブコールバック・`Any` 経由）から**黙って不整合な型**が
            //    入っていた。
            //
            // ⚠ 判定できる種別だけを見る。`TypeTag::Other`（`list[T]`・クラス名・`Union` 等）と
            //    `Any` は通す — 誤検知で正しいコードを落とすより取りこぼす方へ倒す
            //    （`ffi_boundary` の「保守的側」と同じ方針）。
            let tag = self
                .class()
                .field_tags
                .get(idx)
                .copied()
                .unwrap_or(crate::vm::op::TypeTag::Other);
            // `int` → `float` の昇格（案 B）。raw 経路が `(RawWidth::F64, Value::Int)` で
            // 行っているのと同じ規則をここでも適用する。
            let val = match (tag, &val) {
                (crate::vm::op::TypeTag::Float, Value::Int(n)) => Value::Float(*n as f64),
                _ => val,
            };
            // ⚠ `int` と `uint` は**相互に許容する**。`TypeTag::matches` は
            //    `uint` に `Value::UInt` を要求するが、Arrow で `Value::UInt` が生まれるのは
            //    ハンドル値と uint 同士の除算だけで、`let x: uint = 5` も
            //    `f(v: uint)` も**値としては `Value::Int` を束縛する**
            //    （変数・引数・返り値のどの束縛点も `uint` 注釈に対して `Value::Int` を通す）。
            //    ここだけ厳格にすると実バグを 1 つも塞がずに正常なコードを落とすので、
            //    整数族は通し、`str`/`bool` の混入だけを弾く。
            //    ⚠ `TypeTag::matches` 自体は VM の `MustBe`/`IsType` と共有なので変えない。
            //    （`uint` 注釈と `Value::UInt` のずれ自体は別タスク: 計画 §7）
            let tag_ok = match (tag, &val) {
                (crate::vm::op::TypeTag::Any | crate::vm::op::TypeTag::Other, _) => true,
                (crate::vm::op::TypeTag::Int | crate::vm::op::TypeTag::UInt, v) => {
                    matches!(v, Value::Int(_) | Value::UInt(_))
                }
                (t, v) => t.matches(v),
            };
            if !tag_ok {
                return false;
            }
            // ── `Other` タグの追加判定（A-4）──────────────────────────────
            //
            // `TypeTag` は `int`/`float`/`str`/`bool` しか区別しないので、**クラス型・
            // trait 型・protocol 型のフィールドは `Other` に落ちて素通り**していた。
            // そのため A-3 の後もまだ次が黙って通っていた:
            //
            //     mut xs: list = [Cat(2), 3]   # 要素型なし ⇒ xs[0] は Unresolved
            //     h.pet = xs[0]                # pet: Dog なのに Cat が入る
            //
            // ⚠ **判定するのは値が `Value::Instance` のときだけ。** `CsObject`・
            //    ネイティブハンドル・`None` などは判定材料が無いので通す（取りこぼす方へ倒す）。
            if let Value::Instance(v_rc) = &val {
                let ok = match self.shape().field_checks.get(idx) {
                    // ⚠ Arrow はクラス継承を許さない（trait だけが base）ので基本は完全一致。
                    //   ⚠ ただし `Exception` のスロットはすべての例外を受ける（`ClassValue::is_a`・10-19）。
                    Some(FieldCheck::Class(expected)) => {
                        let vb = v_rc.borrow();
                        vb.class().is_a(expected)
                            // new_type ラッパは基底名でも受ける（`new_type M: Dog` を Dog へ）。
                            || vb.class().new_type_base.as_deref() == Some(&**expected)
                    }
                    // trait 型は実装クラスを受ける（自身が同名のこともある）。
                    Some(FieldCheck::Trait(expected)) => {
                        let vb = v_rc.borrow();
                        vb.class().name.as_str() == &**expected
                            || vb.class().bases.iter().any(|b| b.as_str() == &**expected)
                    }
                    // protocol は**構造的**に見る（必須メンバーが全て在るか）。
                    Some(FieldCheck::Protocol(p)) => p.has_members(v_rc.borrow().class()),
                    _ => true,
                };
                if !ok {
                    return false;
                }
            }
            self.put_slot(idx, val, mutable).is_ok()
        }
    }

    /// 確かめなしの格納（speed_plan.md 2-28）: 値がスロットの型そのものと分かっているときだけ（`ClassSlots::defaults_trusted` /
    /// `exc_trusted`）。boxed レイアウトでなければ [`Self::store_field`] と同じ。
    #[inline]
    pub fn store_field_trusted(&mut self, idx: usize, val: Value, mutable: bool) {
        if self.has_raw_layout() {
            self.store_field(idx, val, mutable);
        } else {
            // ⚠ 確かめなしでも、スロットに入らない種類の値は置かない（呼ぶ側がスロットの型そのものと分かっている値だけを渡す）
            let _ = self.put_slot(idx, val, mutable);
        }
    }

    /// フィールドスロット総数。
    #[inline]
    pub fn field_count(&self) -> usize {
        self.shape().field_count
    }

    // ── フィールドを読み書きする入口（object_memory_plan.md 2-6 の ⅰ）──────────────────────────────────────────────
    //
    // ⚠ スロットのレイアウト（`FieldSlot` のレイアウト・raw レイアウトのバイト）はこの型の外へ出さない。2-6 でスロットを型ごとに縮める（ポインタ・タグ付きの
    //   16 バイト）とき、呼ぶ側を変えずに済むように、読み書きはここのメソッドだけで行う（2-4 の `ListData` と同じ考え）。

    /// フィールド `idx` の値（未初期化・範囲の外は `None`）。`&Value` として読む（[`ElemRef`]・raw レイアウトの数は作った値）。
    ///
    /// 例: `if let Some(v) = inst.field_ref(0) { print(&*v) }`
    #[inline(always)]
    pub fn field_ref(&self, idx: usize) -> Option<ElemRef<'_>> {
        if self.has_raw_layout() {
            return self.field_value(idx).map(ElemRef::num);
        }
        if !self.slot_initialized(idx) || idx >= self.slots() {
            return None;
        }
        let d = self.slot_desc(idx);
        // SAFETY: 初期化済みのスロット。返す値の寿命はこの借用
        Some(unsafe { view_slot(self.slot_ptr(d), d.kind) })
    }

    /// raw レイアウトでないクラスの、初期化済みのフィールド `idx` のスロットの種類とポインタ（VM が値を行き先へ直接置く高速パス・
    /// `vm::run::scalar_ops::write_field`）。未初期化・範囲の外・raw レイアウトのクラスは `None`。
    /// ⚠ ポインタは、次にインスタンスを書き換えるまで（読むだけ）。
    #[inline(always)]
    pub(crate) fn slot_at(&self, idx: usize) -> Option<(SlotKind, *mut u64)> {
        if !self.slot_initialized(idx) || idx >= self.slots() {
            return None;
        }
        let d = self.slot_desc(idx);
        Some((d.kind, self.slot_ptr(d)))
    }

    /// raw レイアウトでないクラスの、初期化済みのフィールド `idx` が `int` なら、その数（一時の値を作らない・object_memory_plan.md 4-5）。
    ///
    /// 例: `enum_member.slot_int(0) == Some(2)`
    #[inline(always)]
    pub(crate) fn slot_int(&self, idx: usize) -> Option<i64> {
        let (kind, p) = self.slot_at(idx)?;
        // SAFETY: 初期化済みのスロット。`I64` は 8 バイトの数、`Val` はタグと中身の 16 バイト（`tagged_slot`）
        unsafe {
            match kind {
                SlotKind::I64 => Some(*(p as *const i64)),
                SlotKind::Val if *p == super::tagged_slot::tag::INT => Some(*p.add(1) as i64),
                _ => None,
            }
        }
    }

    /// raw レイアウトでないクラスの、初期化済みのフィールド `idx` がインスタンスなら、そのインスタンス（参照カウントは足さない・
    /// 生成コードへ子のブロックのポインタを渡す経路 `ar_attr_block`）。
    #[inline(always)]
    pub(crate) fn field_instance(&self, idx: usize) -> Option<&InstRef> {
        match self.slot_at(idx)? {
            // SAFETY: 初期化済みのポインタのスロット。参照はこの借用の間だけ使う
            (SlotKind::Inst, p) => Some(unsafe { &*(p as *const InstRef) }),
            (SlotKind::Val, p) => unsafe { super::tagged_slot::instance(p) },
            _ => None,
        }
    }

    /// 初期化済みのフィールドのうち、値として持つもの（raw レイアウトの数のフィールドは含まない: 中に何も持たないので、写すか・
    /// 凍らせるか・共有しているかを見る走査は飛ばしてよい）。
    ///
    /// 例: `inst.held_values().all(|v| Interpreter::is_plain_scalar(&v))`
    #[inline]
    pub fn held_values(&self) -> impl Iterator<Item = ElemRef<'_>> + '_ {
        (0..self.slots()).filter_map(move |i| self.field_ref(i))
    }

    /// インスタンスを凍らせる（不変のフラグを立て、全部のフィールドの可変のフラグを下ろす・`freeze` / `let` の束縛）。
    pub fn freeze_fields(&mut self) {
        self.flags_or(INST_IMMUTABLE);
        // raw レイアウトのクラスは不変のフラグだけで足りる（可変のフラグを持たない）
        for w in 0..self.slots().div_ceil(64) {
            // SAFETY: 可変のフラグの 8 バイト（書くために借りているか作りたて）
            unsafe { *self.ext_word_ptr(w) = 0 };
        }
    }

    /// 凍らせたインスタンスを解く（不変のフラグを下ろし、初期化済みのフィールドの可変のフラグをクラスの宣言から戻す・凍らせた値の
    /// `copy()`）。
    pub fn unfreeze_fields(&mut self) {
        let unfrozen = self.flags() & !INST_IMMUTABLE;
        self.set_flags(unfrozen);
        let class = self.class().clone();
        for idx in 0..self.slots() {
            if self.slot_initialized(idx) {
                self.set_mut_bit(idx, class.field_mutability_vec.get(idx).copied().unwrap_or(true));
            }
        }
    }

    /// 可変のフラグの 8 バイト `w` を、`words[w]` の `(mask, bits)` で `(w & !mask) | bits` にする（mask のスロットのフラグを bits のとおりにまとめて書く・
    /// 合成した `__init__` の計画のフラグ・object_memory_plan.md 3-7）。`words` はスロットの数の 64 で割った切り上げの数まで。
    ///
    /// 例: `inst.apply_mut_words(&[(0b11, 0b01)])` はスロット 0 を可変・スロット 1 を不変にする
    pub(crate) fn apply_mut_words(&mut self, words: &[(u64, u64)]) {
        assert!(words.len() <= self.slots().div_ceil(64), "more mutability words than the instance has");
        for (w, &(mask, bits)) in words.iter().enumerate() {
            let p = self.ext_word_ptr(w);
            // SAFETY: 可変のフラグの 8 バイト（書くために借りているか作りたて）
            unsafe { *p = (*p & !mask) | bits };
        }
    }

    /// `src` と同じブロック（クラスの型記述子・flags・raw フィールド）で、フィールドの値を `map` で写した新しいインスタンス（可変のフラグは
    /// `src` と同じ）。プレフィックスのクラスは `class`。深いコピー・スレッドへ送るコピーが使う。
    ///
    /// 例: `InstanceData::copy_mapped(&inst, inst.class().clone(), Interpreter::deep_copy_elem)`
    pub fn copy_mapped(src: &InstanceData, class: Rc<ClassValue>, map: impl FnMut(&Value) -> Value) -> NewInstance {
        Self::copy_of(src, class, map)
    }

    /// raw レイアウトでないクラスの、初期化済みのフィールド `idx` が種類どおりの数（`float` なら `float`・偽なら `int`）なら、その数の
    /// ポインタ。`write` なら可変のフラグが立っているときだけ。⚠ ポインタは、次にインスタンスを書き換えるまで。
    #[inline]
    pub(crate) fn num_field_ptr(&mut self, idx: usize, float: bool, write: bool) -> Option<*mut u64> {
        if !self.slot_initialized(idx) || (write && !self.mut_bit(idx)) {
            return None;
        }
        if idx >= self.slots() {
            return None;
        }
        let d = self.slot_desc(idx);
        let p = self.slot_ptr(d);
        match (float, d.kind) {
            (true, SlotKind::F64) | (false, SlotKind::I64) => Some(p),
            // SAFETY: 初期化済みのタグ付きのスロット
            (_, SlotKind::Val) => unsafe { super::tagged_slot::num_ptr(p, float) },
            _ => None,
        }
    }

    /// raw レイアウトでないクラスの、初期化済みで可変のフラグが立ったフィールド `idx` の今の値と、`src` の値が同じ種類の何も持たない値
    /// （数・真偽値・`None`）なら、`src` を写して真（VM の `local.f = v` の高速パス・3-13）。ほかは何もせず偽。
    ///
    /// # Safety
    /// `src` は何も持たない値のスロット（`vm::run::scalar_ops::is_plain`）を指すこと。
    #[inline(always)]
    pub(crate) unsafe fn write_plain_field(&mut self, idx: usize, src: *const Value) -> bool {
        if idx >= self.slots() || !self.slot_initialized(idx) || !self.mut_bit(idx) {
            return false;
        }
        let d = self.slot_desc(idx);
        let p = self.slot_ptr(d);
        // SAFETY: 呼ぶ側の約束（`src` は読める何も持たない値のスロット）。数のスロットは同じ種類の数だけを書く
        unsafe {
            match (d.kind, &*src) {
                (SlotKind::F64, Value::Float(f)) => *(p as *mut f64) = *f,
                (SlotKind::I64, Value::Int(n)) => *(p as *mut i64) = *n,
                (SlotKind::Bool, Value::Bool(b)) => *p = *b as u64,
                // 古い値が同じ種類の何も持たない値なら、捨てずに中身を上書きしてよい
                (SlotKind::Val, v) => return super::tagged_slot::write_plain(p, v),
                _ => return false,
            }
        }
        true
    }

    /// raw レイアウトのクラスの、初期化済みで書き換えてよいフィールド `idx`（[`Self::field_mutable`] が真）が 64 ビットの数で、`src` が
    /// 同じ種類の数（`f64` のフィールドに `Float`・`i64` / `u64` のフィールドに `Int`）なら書いて真（VM の `local.a.b = v` の高速パス・layout_plan.md
    /// 2-4）。ほかは何もせず偽（呼ぶ側は `store_field_checked` の経路へ）。書く中身は [`Self::store_field`] の raw のアームと同じ。
    #[inline(always)]
    pub(crate) fn write_plain_raw_field(&mut self, idx: usize, src: &Value) -> bool {
        if self.field_mutable(idx) != Some(true) {
            return false;
        }
        let Some(desc) = self.shape().raw_layout.as_ref().and_then(|l| l.fields.get(idx).copied()) else { return false };
        let o = desc.byte_offset;
        let bytes = match (desc.width, src) {
            (RawWidth::F64, Value::Float(f)) => f.to_le_bytes(),
            (RawWidth::I64 | RawWidth::U64, Value::Int(n)) => n.to_le_bytes(),
            _ => return false,
        };
        self.raw_bytes_mut()[o..o + 8].copy_from_slice(&bytes);
        true
    }

    /// raw レイアウトでないクラスの、まだ空のフィールド `idx` に `val` を入れる（確かめなし・自動の `__init__` が、型の確かめを
    /// 通った値だけを渡す）。空でない・raw レイアウトのクラスなら入れずに `val` を返す。
    pub(crate) fn fill_empty_field(&mut self, idx: usize, val: Value, mutable: bool) -> Result<(), Value> {
        if idx >= self.slots() || self.slot_initialized(idx) {
            return Err(val);
        }
        self.put_slot(idx, val, mutable)
    }
}


// ---------------------------------------------------------------------------
// コンパイル済みコードがポインタから直接読み書きするクラス（copy_alloc_speed_plan.md 8-2・D-13）
// ---------------------------------------------------------------------------

/// クラスの宣言から静的に求めた raw レイアウト（コンパイル済みコードが位置と幅を決めるのに使う・D-13 ②）。
#[derive(Debug, Clone)]
pub struct StaticRawClass {
    pub layout: RawLayout,
    /// インスタンスのフィールド（宣言順 = slot 順）: (名前, `mut` か)。
    pub fields: Vec<(String, bool)>,
    /// `__init__` がパーサの合成したもの（[`crate::ast::synthesized_init`]）なら、仮引数の順に格納するフィールドの slot。
    /// 生成コードが数値の引数をポインタへ直接書いて作るのに使う（copy_alloc_speed_plan.md 7-11）。⚠ ヒントであり、実行時の
    /// 計画と同じ順かは生成のコールバック（`ar_new_instance`）が確かめる。
    pub auto_init: Option<Vec<usize>>,
}

/// クラスの宣言（`Stmt::ClassDef` の `bases` と `body`）から raw レイアウトを求める。持たないクラスは `None`。
///
/// 実行時（`exec_class_def`）と同じ規則: インスタンスのフィールドは `const` / `static mut` 以外の `Stmt::Field` で、
/// 判定は [`RawLayout::for_class`]。⚠ 静的な答えは**ヒント**で、実行時のクラスと合っているかはポインタを返すコールバックが
/// 確かめる（[`ClassValue::matches_direct_desc`]。合わなければ直接の経路を使わない）。
pub fn static_class_layout(bases: &[String], body: &[crate::ast::Stmt]) -> Option<StaticRawClass> {
    use crate::ast::{FieldKind, Stmt};
    let mut own: Vec<(String, String)> = Vec::new();
    let mut fields: Vec<(String, bool)> = Vec::new();
    for st in body {
        if let Stmt::Field { name, kind, type_ann, .. } = st {
            if matches!(kind, FieldKind::Const | FieldKind::StaticMut) {
                continue;
            }
            own.push((name.clone(), type_ann.clone()));
            fields.push((name.clone(), *kind == FieldKind::Mut));
        }
    }
    let layout = RawLayout::for_class(bases.is_empty(), &own, own.len())?;
    // 合成した `__init__` の格納の順（7-11）
    // 計算が続くもの（値テンプレート）は従来の経路
    let auto_init = static_auto_init(body, &fields).filter(|(_, calcs)| calcs.is_empty()).map(|(order, _)| order);
    Some(StaticRawClass { layout, fields, auto_init })
}

/// クラスの本体 `body` の `__init__` が合成したもの（[`crate::ast::synthesized_init`]）なら、仮引数の順に格納するフィールドの slot
/// （`fields` の位置）。`__init__` が 1 つだけで、格納先がどれもインスタンスのフィールドのとき（`const` / `static mut` への格納は
/// 格納ではない・実行時の計画と同じ）。2 つ目は、続けて計算するフィールド（クラスの値テンプレート）。
fn static_auto_init(body: &[crate::ast::Stmt], fields: &[(String, bool)]) -> Option<(Vec<usize>, Vec<(usize, InitCalc)>)> {
    use crate::ast::Stmt;
    let mut inits = body.iter().filter_map(|st| match st {
        Stmt::FnDef { name, params, body, .. } if name == "__init__" => Some((params, body)),
        _ => None,
    });
    match (inits.next(), inits.next()) {
        (Some((params, fbody)), None) => {
            let slot = |n: &str| fields.iter().position(|(f, _)| f == n);
            let (names, values) = crate::ast::synthesized_init(params, fbody)?;
            let order = names.iter().map(|n| slot(n)).collect::<Option<_>>()?;
            let calcs = values.iter().map(|(n, e)| Some((slot(n)?, InitCalc::new(e, &slot)?))).collect::<Option<_>>()?;
            Some((order, calcs))
        }
        _ => None,
    }
}

/// 生成コードが DLL の中に持つ「このクラスだと思って読み書きする」表の先頭（8-2・D-13 ②）。
/// 直後に `n_fields` 個の [`DirectFieldDesc`] が続く（生成コードは 1 つの定数として出す）。
#[repr(C)]
pub struct DirectClassDesc {
    pub name: *const u8,
    pub name_len: i64,
    pub n_fields: i64,
}

/// [`DirectClassDesc`] に続くフィールド 1 つ分。
#[repr(C)]
pub struct DirectFieldDesc {
    pub name: *const u8,
    pub name_len: i64,
    /// [`direct_field_info`] の形。
    pub info: u64,
}

/// [`DirectFieldDesc::info`] の詰め方（**唯一の定義**）: bit 0〜15 = ブロックの先頭からの位置・bit 16〜19 = 幅の番号
/// （[`RawWidth::code`]）・bit 20 = `mut` のフィールド。
pub fn direct_field_info(desc: RawFieldDesc, mutable: bool) -> u64 {
    block::field_offset(desc.byte_offset) as u64 | (desc.width.code() << 16) | (u64::from(mutable) << 20)
}

/// [`DirectFieldDesc::info`] の、スロットを持つクラスのフィールドの詰め方（**唯一の定義**・object_memory_plan.md 3-1 の ⅰ）: bit 0〜15 =
/// ブロックの先頭からの位置・bit 16〜19 = スロットの種類（[`SlotKind`] の番号）・bit 20 = `mut` のフィールド・bit 21 = スロットのフラグ（raw レイアウトの
/// [`direct_field_info`] と取り違えない）。
pub fn direct_slot_field_info(desc: SlotDesc, mutable: bool) -> u64 {
    block::field_offset(desc.word as usize * 8) as u64 | ((desc.kind as u64) << 16) | (u64::from(mutable) << 20) | (1 << 21)
}

/// 生成コードが直接読み書きできるスロットを持つクラスのフィールドの数の上限（初期化のフラグがバイト 16〜23 にある数・[`block::INIT_IN_WORD`]）。
pub const DIRECT_SLOT_FIELDS_MAX: usize = block::INIT_IN_WORD;

/// クラスの宣言から静的に求めたスロットのレイアウト（raw レイアウトを持たないクラス・object_memory_plan.md 3-1 の ⅰ）。
///
/// メンバー:
/// - `fields`（`Vec<(String, bool)>`）: インスタンスのフィールド（宣言順 = slot 順）: (名前, `mut` か)
/// - `slots`（`Vec<SlotDesc>`）: フィールドごとのスロット（`fields` と同じ順・全部 `Value` のスロットのクラスも [`SlotDesc::value_at`] で埋める）
#[derive(Debug, Clone)]
pub struct StaticSlotClass {
    pub fields: Vec<(String, bool)>,
    pub slots: Vec<SlotDesc>,
    /// ポインタのスロット（[`SlotKind::Inst`]）のフィールドの宣言の型の名前（ほかのスロットは `None`）。生成コードが、作ったばかりの子のブロックをそのスロットへ
    /// 移せるか（同じクラスか）を決める（object_memory_plan.md 3-1 の ⅳ の ②）。
    pub inst_types: Vec<Option<String>>,
    /// [`StaticRawClass::auto_init`] と同じ（合成した `__init__` の格納の順）。
    pub auto_init: Option<Vec<usize>>,
    /// `auto_init` の格納に続けて計算するフィールド（値テンプレート・どれも `let` の `int`）。あふれないと分かるものだけ（ほかは `auto_init` が `None`）。
    pub calcs: Vec<(usize, InitCalc)>,
    /// 基の trait のフィールド（(trait の名前, フィールドの名前)・基の順）。修飾した名前 `x::T.f` は、修飾しない `f` と同じスロットを指す
    /// （2 つの trait が同じ名前を持つクラスはスロットのレイアウトを持たない・上の規則）。生成コードが `x::T.f` をポインタで読み書きするのに使う
    /// （object_memory_plan.md 3-24 の ⅹ）。
    pub trait_fields: Vec<(String, String)>,
}

/// フィールドの型の名前が、クラスを定義する時点で何に束縛されているか（[`static_slot_layout`] がスロットの種類を決めるのに使う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldTypeName {
    /// Arrow の利用者のクラス（組み込み・例外でない・スロットはポインタ [`SlotKind::Inst`]）
    ArrowClass,
    /// ほかのもの（trait・protocol・組み込みのクラス・まだ定義していない名前など・スロットは `Value`）
    Other,
}

/// trait の名前 → インスタンスのフィールド（宣言の順: (名前, 書けるか（`mut`）, 型)）。実行時の `Interpreter::trait_field_order` と同じ形
/// （[`static_trait_fields`] が宣言から作り、[`static_slot_layout`] が基の trait のフィールドを引く）。フィールドの無い trait は空の配列。
pub type StaticTraitFields = std::collections::HashMap<String, Vec<(String, bool, String)>>;

/// モジュールの宣言 `stmts` の trait（型引数の無いもの）のフィールドを、実行時の `exec_trait_def` と同じ規則で求める（object_memory_plan.md
/// 3-25 の ⅱ）: 本体の `let` / `mut` のフィールドを宣言の順に（`const` / `static mut` はインスタンスのフィールドではない・open_bugs.md #32）。同じ名前の trait を 2 度宣言するものは
/// 入れない（どちらが基になるかは実行の順で決まる）。組み込みの `Error` は [`ERROR_TRAIT_FIELDS`]（どれも `let`）で入れる（モジュールが
/// `Error` という名前のクラスか trait を宣言するときは入れない）。ここに無い名前（import した trait・テンプレートの trait）は分からない。
///
/// 例: `trait HasId: mut id: int` → `{"HasId": [("id", true, "int")], "Error": [("message", false, "str"), ..]}`
pub fn static_trait_fields(stmts: &[crate::ast::Stmt]) -> StaticTraitFields {
    use crate::ast::{FieldKind, Stmt};
    let mut out = StaticTraitFields::new();
    let mut twice: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut declares_error = false;
    for st in stmts {
        match st {
            Stmt::TraitDef { name, template_params, body, .. } => {
                declares_error |= name == "Error";
                if !template_params.is_empty() || out.contains_key(name) {
                    twice.insert(name);
                    continue;
                }
                let fields = body
                    .iter()
                    .filter_map(|m| match m {
                        Stmt::Field { name, kind: kind @ (FieldKind::Mut | FieldKind::Let), type_ann, .. } => {
                            Some((name.clone(), *kind == FieldKind::Mut, type_ann.clone()))
                        }
                        _ => None,
                    })
                    .collect();
                out.insert(name.clone(), fields);
            }
            Stmt::ClassDef { name, .. } => declares_error |= name == "Error",
            _ => {}
        }
    }
    for t in twice {
        out.remove(t);
    }
    if !declares_error {
        let error = ERROR_TRAIT_FIELDS.iter().map(|(n, t)| (n.to_string(), false, t.to_string())).collect();
        out.insert("Error".to_string(), error);
    }
    out
}

/// クラスの宣言（`Stmt::ClassDef` の `bases` と `body`）からフィールドのレイアウトを求める（object_memory_plan.md 3-1 の ⅰ）。raw レイアウトを
/// 持つクラス・`trait_fields` に無い基を持つクラス・フィールドが [`DIRECT_SLOT_FIELDS_MAX`] 以上のクラス・フィールドの無いクラスは `None`。
/// 基の trait のフィールド（`trait_fields`・[`static_trait_fields`]）は実行時と同じく先頭に、基の順で並ぶ（object_memory_plan.md 3-25 の ⅱ・
/// フィールドの無い trait だけなら自分のフィールドだけ・3-4 の ⅱ）。
///
/// 実行時の規則（`Interpreter::build_field_index` → `classify_field` → [`SlotDesc::for_fields`]）を宣言から写す: 自分のフィールドが trait の
/// フィールドを宣言し直すと同じスロットで `mut` か・型は自分の宣言。2 つの trait が同じ名前のフィールドを持つクラスは `None`（実行時は別々のスロットで
/// 修飾名だけで引く・open_bugs.md #43 の 2026-12-15 の決定。以前はここで 1 つのスロットに畳み、表が実行時のクラスと合わず、ポインタを返す
/// コールバックが毎回外れていた・object_memory_plan.md 3-24 の ⅸ で見つけた）。`name_of` は
/// フィールドの型の名前（`[` を含まない、組み込みの数・文字列でない名前）が定義の時点で何か（実行時は `get_val` で引く）。
/// 組み込みの `Error` を基に持つクラス（例外のクラス）は合成した `__init__` の格納の順（`auto_init`）を持たない（作るのは今までの
/// コールバック・`Error` のフィールドは送出のときに書く）。
/// ⚠ 静的な答えは**ヒント**: 実行時のクラスと合っているかはポインタを返すコールバックが確かめる（[`ClassValue::matches_direct_desc`]）。
///
/// 例: `static_slot_layout(&[], &body, &static_trait_fields(&stmts), |n| if n == "Vec3" { FieldTypeName::ArrowClass } else { FieldTypeName::Other })`
pub fn static_slot_layout(
    bases: &[String],
    body: &[crate::ast::Stmt],
    trait_fields: &StaticTraitFields,
    name_of: impl Fn(&str) -> FieldTypeName,
) -> Option<StaticSlotClass> {
    use crate::ast::{FieldKind, Stmt};
    // raw レイアウトは基底の無いクラスだけ（`RawLayout::for_class`）なので、trait を実装するクラスは数だけでもスロットのレイアウト
    if static_class_layout(bases, body).is_some() {
        return None;
    }
    // (名前, `mut` か, 型) を `build_field_index` と同じ順・同じ共有で積む
    let mut decl: Vec<(String, bool, String)> = Vec::new();
    let mut qualified: Vec<(String, String)> = Vec::new();
    for (i, base) in bases.iter().enumerate() {
        // 同じ trait を 2 度は数えない（実行時も同じ修飾名は同じスロット）
        if bases[..i].contains(base) {
            continue;
        }
        for (fname, mutable, type_ann) in trait_fields.get(base)? {
            if decl.iter().any(|(n, _, _)| n == fname) {
                return None; // 2 つの trait の同じ名前（別々のスロット・上）
            }
            decl.push((fname.clone(), *mutable, type_ann.clone()));
            qualified.push((base.clone(), fname.clone()));
        }
    }
    for st in body {
        let Stmt::Field { name, kind, type_ann, .. } = st else { continue };
        if matches!(kind, FieldKind::Const | FieldKind::StaticMut) {
            continue;
        }
        let field = (name.clone(), *kind == FieldKind::Mut, type_ann.clone());
        match decl.iter_mut().find(|(n, _, _)| n == name) {
            Some(slot) => *slot = field,
            None => decl.push(field),
        }
    }
    if decl.is_empty() || decl.len() >= DIRECT_SLOT_FIELDS_MAX {
        return None;
    }
    let mut fields: Vec<(String, bool)> = Vec::with_capacity(decl.len());
    let mut kinds: Vec<SlotKind> = Vec::with_capacity(decl.len());
    let mut elems: Vec<crate::ast::ListElemKind> = Vec::with_capacity(decl.len());
    let mut inst_types: Vec<Option<String>> = Vec::with_capacity(decl.len());
    for (name, mutable, type_ann) in decl {
        let (k, elem) = static_field_slot(&type_ann, &name_of);
        kinds.push(k);
        inst_types.push((k == SlotKind::Inst).then(|| type_ann.clone()));
        elems.push(elem);
        fields.push((name, mutable));
    }
    // 全部が `Value` のスロットのクラスは、実行時も 32 バイトずつのレイアウト（`SlotDesc::value_at`）
    let mut word = 0u32;
    let slots: Vec<SlotDesc> = kinds
        .into_iter()
        .zip(elems)
        .map(|(kind, elem)| {
            let d = SlotDesc { kind, word, elem };
            word += kind.words() as u32;
            d
        })
        .collect();
    let init = if bases.iter().any(|b| b == "Error") { None } else { static_auto_init(body, &fields) };
    let init = init.filter(|(_, calcs)| {
        let mut known: Vec<(usize, i64)> = Vec::with_capacity(calcs.len());
        calcs.iter().all(|(idx, c)| {
            slots[*idx].kind == SlotKind::I64 && c.reads_lists(&slots) && c.bound(&known).map(|b| known.push((*idx, b))).is_some()
        })
    });
    let (auto_init, calcs) = init.map_or((None, Vec::new()), |(order, calcs)| (Some(order), calcs));
    Some(StaticSlotClass { fields, slots, inst_types, auto_init, calcs, trait_fields: qualified })
}

/// 宣言の型 `type_ann` のフィールドのスロットの種類と `list` の要素の配列（[`static_slot_layout`] と [`static_exception_desc`] の 1 つの定義）。
/// `SlotDesc::for_fields` と同じ対応: `TypeTag` → 数・文字列、`[` つきは宣言の型、ほかは名前の束縛（`name_of`）。
fn static_field_slot(type_ann: &str, name_of: &impl Fn(&str) -> FieldTypeName) -> (SlotKind, crate::ast::ListElemKind) {
    use crate::type_check::InferredType;
    use crate::vm::op::TypeTag;
    let kind = match TypeTag::of(type_ann) {
        TypeTag::Float => SlotKind::F64,
        TypeTag::Int => SlotKind::I64,
        TypeTag::Bool => SlotKind::Bool,
        TypeTag::Str => SlotKind::Str,
        TypeTag::Any | TypeTag::UInt => SlotKind::Val,
        TypeTag::Other if type_ann.contains('[') => match InferredType::from_ann(type_ann) {
            Some(InferredType::ListOf(_)) => SlotKind::List,
            Some(InferredType::DictOf(..)) => SlotKind::Dict,
            _ => SlotKind::Val,
        },
        TypeTag::Other => match name_of(type_ann) {
            FieldTypeName::ArrowClass => SlotKind::Inst,
            FieldTypeName::Other => SlotKind::Val,
        },
    };
    let elem = match (kind, InferredType::from_ann(type_ann)) {
        (SlotKind::List, Some(t)) => crate::type_check::list_elem_kind(&t),
        _ => crate::ast::ListElemKind::Val,
    };
    (kind, elem)
}

impl ClassValue {
    /// このクラスが、生成コードの表（`name` と `fields` = (名前, [`direct_field_info`] / [`direct_slot_field_info`])）のとおりか
    /// （8-2・D-13 ②・object_memory_plan.md 3-1 の ⅰ）。
    ///
    /// ポインタを返すコールバックが、箇所ごとのセルに覚える前に 1 回だけ確かめる。確かめること: クラスの名前・raw レイアウトかスロットの
    /// レイアウトか・フィールドの数・フィールドごとの名前と slot・位置・幅（スロットの種類）・`mut` か。1 つでも違えば `false`
    /// （生成コードは今までのコールバックの経路を使う）。
    /// ⚠ private / protected のフィールドも照らす（object_memory_plan.md 3-25 の ⅰ）。アクセスは型検査が静的に確かめ、生成コードが直接の経路を
    ///   出すのはレシーバの静的な型がこのクラスのときだけなので、ここで外す必要は無い（以前は外していた）。
    /// ⚠ 名前だけで照合しない: 別のモジュールの同じ名前のクラスが来ても、並びが 1 つでも違えば直接の経路には入らない。
    /// ⚠ 名前は値の名前（`self.name`）か型記述子の名前（束縛の名前）のどちらか: 具体化したテンプレートのクラスは値の名前が `Box`、
    ///   型記述子の名前と生成コードの表の名前が `Box[int]`（object_memory_plan.md 3-25 の ⅲ）。
    pub fn matches_direct_desc(&self, name: &str, fields: &[(&str, u64)]) -> bool {
        if (self.name.as_str() != name && self.desc.name() != name) || self.field_count != fields.len() {
            return false;
        }
        let info_of = |idx: usize, mutable: bool| -> Option<u64> {
            match self.raw_layout.as_ref() {
                Some(layout) => layout.fields.get(idx).map(|d| direct_field_info(*d, mutable)),
                None if fields.len() < DIRECT_SLOT_FIELDS_MAX => {
                    let d = self.slot_descs.get(idx).copied().unwrap_or(SlotDesc::value_at(idx));
                    Some(direct_slot_field_info(d, mutable))
                }
                None => None,
            }
        };
        if self.raw_layout.as_ref().is_some_and(|l| l.fields.len() != fields.len()) {
            return false;
        }
        fields.iter().enumerate().all(|(idx, (fname, info))| {
            self.field_index.get(*fname) == Some(&idx)
                && self.field_mutability_vec.get(idx).is_some_and(|m| info_of(idx, *m) == Some(*info))
        })
    }
}


// ---------------------------------------------------------------------------
// C ABI 構造体ポインタ引数のシャドウ変換（.claude/skills/c-abi-interop/SKILL.md P3）
// ---------------------------------------------------------------------------

/// 2つの raw レイアウトが構造的に完全一致するか（フィールド数・各オフセット・幅・総バイト数）。
/// 一致すればインスタンスの raw ブロックをそのまま C 構造体ポインタとしてゼロコピーで渡せる。
pub fn raw_layouts_compatible(a: &RawLayout, b: &RawLayout) -> bool {
    a.total_bytes == b.total_bytes
        && a.fields.len() == b.fields.len()
        && a.fields
            .iter()
            .zip(b.fields.iter())
            .all(|(x, y)| x.byte_offset == y.byte_offset && x.width == y.width)
}


/// バイト列の `desc` 位置へ `Value` を書き込む（`InstanceData::store_field` と同じ幅変換規則、
/// int→float 昇格あり）。スロット形式に値の型が合わなければ `false`。
fn write_raw_field_bytes(bytes: &mut [u8], desc: RawFieldDesc, val: &Value) -> bool {
    let o = desc.byte_offset;
    match (desc.width, val) {
        (RawWidth::I8 | RawWidth::U8, Value::Int(n)) => bytes[o] = *n as u8,
        (RawWidth::I16 | RawWidth::U16, Value::Int(n)) => {
            bytes[o..o + 2].copy_from_slice(&(*n as u16).to_le_bytes())
        }
        (RawWidth::I32 | RawWidth::U32, Value::Int(n)) => {
            bytes[o..o + 4].copy_from_slice(&(*n as u32).to_le_bytes())
        }
        (RawWidth::I64 | RawWidth::U64, Value::Int(n)) => {
            bytes[o..o + 8].copy_from_slice(&n.to_le_bytes())
        }
        (RawWidth::F32, Value::Float(f)) => {
            bytes[o..o + 4].copy_from_slice(&(*f as f32).to_le_bytes())
        }
        (RawWidth::F64, Value::Float(f)) => bytes[o..o + 8].copy_from_slice(&f.to_le_bytes()),
        (RawWidth::F32, Value::Int(n)) => {
            bytes[o..o + 4].copy_from_slice(&(*n as f32).to_le_bytes())
        }
        (RawWidth::F64, Value::Int(n)) => {
            bytes[o..o + 8].copy_from_slice(&(*n as f64).to_le_bytes())
        }
        _ => return false,
    }
    true
}


/// バイト列の `desc` 位置から `Value` を読み出す（`InstanceData::field_value` と同じ幅変換規則）。
fn read_raw_field_bytes(bytes: &[u8], desc: RawFieldDesc) -> Value {
    let o = desc.byte_offset;
    match desc.width {
        RawWidth::I8 => Value::Int(bytes[o] as i8 as i64),
        RawWidth::U8 => Value::Int(bytes[o] as i64),
        RawWidth::I16 => Value::Int(i16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
        RawWidth::U16 => Value::Int(u16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
        RawWidth::I32 => Value::Int(i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
        RawWidth::U32 => Value::Int(u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
        RawWidth::I64 | RawWidth::U64 => {
            Value::Int(i64::from_le_bytes(bytes[o..o + 8].try_into().unwrap()))
        }
        RawWidth::F32 => Value::Float(f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as f64),
        RawWidth::F64 => Value::Float(f64::from_le_bytes(bytes[o..o + 8].try_into().unwrap())),
    }
}


/// インスタンスの各フィールドを**宣言順の位置**で `layout` のフィールド位置へ写した
/// 一時バイト列を構築する。未初期化・型不一致のフィールドがあれば `None`。
pub fn build_shadow_raw(inst: &InstanceData, layout: &RawLayout) -> Option<Vec<u8>> {
    let mut bytes = vec![0u8; layout.total_bytes];
    for (i, desc) in layout.fields.iter().enumerate() {
        let val = inst.field_value(i)?;
        if !write_raw_field_bytes(&mut bytes, *desc, &val) {
            return None;
        }
    }
    Some(bytes)
}


/// C 呼び出し後のバイト列を、インスタンスの各フィールドへ**宣言順**で読み戻す。
/// 型不一致で書き込めないフィールドがあれば `false`。
pub fn apply_shadow_raw(inst: &mut InstanceData, layout: &RawLayout, bytes: &[u8]) -> bool {
    for (i, desc) in layout.fields.iter().enumerate() {
        let val = read_raw_field_bytes(bytes, *desc);
        if !inst.store_field(i, val, true) {
            return false;
        }
    }
    true
}


#[cfg(test)]
mod c_size_tests;


#[cfg(test)]
mod direct_access_tests;
