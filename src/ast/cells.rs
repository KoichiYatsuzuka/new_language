// ast/cells.rs — AST のノードが持つ実行時のキャッシュと、解析の結果を焼き込むセル。

/// ネイティブ typed 呼び出しのインラインキャッシュ（AST への関数ポインタ焼き込み）。
///
/// `Expr::Call` ノードごとに1つ持ち、呼び出し先が「不変バインディングの
/// ネイティブ関数 + typed ABI あり」と初回解決されたときに
/// `Arc<NativeFnRef>`（type-erased）を格納する。以後の実行はスコープ検索・
/// Value マッチを跳ばして直接 typed ディスパッチに入る。
///
/// - `Clone` は空キャッシュを返す（AST コピー・スレッド間 deep_clone ごとに再解決）
/// - 不変バインディングは再代入・再宣言ともに禁止のため、キャッシュは無効化不要
#[derive(Default)]
pub struct NativeCallCache(
    pub std::cell::RefCell<Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>>,
    /// Arrow 関数呼び先のグローバル slot キャッシュ（R4）。
    /// 呼び先が不変グローバル関数（`fn` 定義）と解決されたとき、`scopes[0]` 内の slot 番号を
    /// `(slot_epoch, index)` で焼き込む。以後の同一呼び出しは builtin 判定・名前引き・`name.clone()`
    /// を跳ばして `scopes[0].slot(idx)` から直接ディスパッチする。`Cell<u64>` なので Send 安全。
    pub SlotCache,
    /// メソッド呼び出し（`obj.method(args)`）のインラインキャッシュ（method IC）。
    /// 呼び先が「単一オーバーロードのインスタンスメソッド
    /// （gen/native/static/class_method でない）」と解決されたときクラスの鍵を焼き込む
    /// （`AttrCache` のパッキングを流用、slot/access は未使用）。以後の同じクラス
    /// は gen_methods/native/static/class_method 判定を跳ばして直接ディスパッチする。
    /// `mut self` のメソッドも載せ、当たりの経路がレシーバの可変性を見る（不変なら低速パスがエラーを出す・speed_plan.md 3-1）。
    /// `Cell<u64>` なので Send 安全。
    pub AttrCache,
);

impl Clone for NativeCallCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for NativeCallCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NativeCallCache(..)")
    }
}

/// 変数スロットキャッシュ（代入文の AST 焼き込み）。
///
/// `Stmt::Assign` / `Stmt::CompoundAssign` の対象がグローバル可変変数と初回解決されたとき、
/// インタープリタの `global_slot_cells` レジストリへのインデックスを焼き込む。
/// 以後の実行はスコープ検索（ハッシュ + 多段プローブ）なしの直接 Vec アクセスになる。
///
/// パック形式: 上位 32bit = slot_epoch、下位 32bit = レジストリインデックス + 1。0 = 未解決。
/// `freeze` で対象変数が不変化されると epoch が進み、全キャッシュが自動失効する。
/// `Clone` は空キャッシュを返す（AST コピー・別インタープリタへの持ち出しごとに再解決）。
#[derive(Default)]
pub struct SlotCache(pub std::cell::Cell<u64>);

impl SlotCache {
    /// (epoch, index) をパックして格納する。
    #[inline]
    pub fn fill(&self, epoch: u32, index: u32) {
        self.0.set(((epoch as u64) << 32) | (index as u64 + 1));
    }

    /// キャッシュが `epoch` 世代で有効ならインデックスを返す。
    #[inline]
    pub fn get(&self, epoch: u32) -> Option<usize> {
        let packed = self.0.get();
        if packed != 0 && (packed >> 32) as u32 == epoch {
            Some((packed as u32 - 1) as usize)
        } else {
            None
        }
    }
}

impl Clone for SlotCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for SlotCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SlotCache(..)")
    }
}

/// モジュールの最上位の `const` に書いた数・真偽値（speed_plan.md 2-14）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConstLit {
    Int(i64),
    Float(f64),
    Bool(bool),
}

/// 名前つき引数の呼び出しを位置引数に並べ直したときの、仮引数 1 つに渡すもの（`AstAnnotations::arg_order`・call_speed_plan.md 7-1）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArgSource {
    /// 書いた引数の番号（書いた順・位置引数も名前つき引数も数える）。
    Written(u8),
    /// 省いた仮引数の既定値（数・真偽値の文字どおりの値）。
    Baked(ConstLit),
}

/// 識別子の読みが指す `const` の値の領域（speed_plan.md 2-14）。型検査が、名前がモジュールの最上位の `const` を指し、その宣言が
/// この読みを含む最上位の文より**前**にあると分かったときだけ書く（`const` は書き換えられず、最上位の文は順に走るので、読むときには
/// 必ず束縛されている）。VM のコンパイラと生成コードは、大域を引く代わりにこの値を使う。
///
/// ⚠ 値を node-id の表（`AstAnnotations`）ではなく**ノード自身**に持つのは、誤った値を使わないため。表は別のプログラム（REPL の
///   前のブロック・別に読んだモジュール）の AST と組になることがあり、最適化のヒントとしてしか使えない。
///
/// 同じ領域に、`if r.is_OK():` / `if r.is_ERR():` で絞り込んだ `Result` の変数の読みのフラグも書く（[`Self::result_inner`]・
/// open_bugs.md #31）。こちらは最適化ではなく**意味**: 読んだ `Ok(..)` / `Err(..)` の中の値を取り出す（ツリーウォーク・VM の
/// `Op::ResultInner`）。型検査がこの読みを中の値の型として検査したので、フラグを見ない実行は型と食い違う。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Default, Clone)]
pub struct ConstCell(std::cell::Cell<Option<IdentMark>>);

/// [`ConstCell`] に書くフラグ。`const` の値と `Result` の中の値の読みは同じ名前に重ならない（`const` のフラグは数・真偽値だけ）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IdentMark {
    /// モジュールの最上位の `const` の値（speed_plan.md 2-14）
    Const(ConstLit),
    /// 絞り込んだ `Result` の中の値を読む（`true` は `Ok` の中・`false` は `Err` の中・open_bugs.md #31）
    ResultInner(bool),
}

impl ConstCell {
    pub fn get(&self) -> Option<ConstLit> {
        match self.0.get() {
            Some(IdentMark::Const(v)) => Some(v),
            _ => None,
        }
    }

    pub fn set(&self, v: ConstLit) {
        self.0.set(Some(IdentMark::Const(v)));
    }

    /// 絞り込んだ `Result` の読みなら、取り出す側（`true` は `Ok`・`false` は `Err`）。
    pub fn result_inner(&self) -> Option<bool> {
        match self.0.get() {
            Some(IdentMark::ResultInner(ok)) => Some(ok),
            _ => None,
        }
    }

    pub fn set_result_inner(&self, ok: bool) {
        self.0.set(Some(IdentMark::ResultInner(ok)));
    }
}

/// `list` の要素の配列の種類（object_memory_plan.md D-16・2-4 の ②）。`list[float]` は `f64` の配列、`list[int]` は `i64` の
/// 配列、要素の型がクラス・trait などの `list` はインスタンスのブロックのポインタの配列（D-5・3-1 の ⅲ）、ほかは `Value` の配列。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ListElemKind {
    /// どの値も入る配列（要素の型が数でない・決まらない）
    #[default]
    Val = 0,
    /// `f64` の配列（`list[float]`）
    F64 = 1,
    /// `i64` の配列（`list[int]`）
    I64 = 2,
    /// インスタンスのブロックのポインタの配列（`list[クラス]`・`list[trait]` など。インスタンスでない値を入れると `Value` の配列に広がる）
    Obj = 3,
}

impl ListElemKind {
    /// `u8` から（VM の命令の被演算子）。知らない数は `Val`（配列の種類は意味を変えないので、遅い側へ倒す）。
    pub fn from_u8(n: u8) -> Self {
        match n {
            1 => Self::F64,
            2 => Self::I64,
            3 => Self::Obj,
            _ => Self::Val,
        }
    }
}

/// リストのリテラル・内包が作る `list` の配列の種類の領域（2-4 の ②）。型検査が、作る値の静的な型（`list[float]` など）から書き、
/// VM のコンパイラとツリーウォークが、作るときの並びをこれで決める。
///
/// ⚠ [`ConstCell`] と同じ理由でノード自身に持つ。⚠ 書かれていなければ `Val`（型検査を通らない合成した AST）。配列の種類は値の
///   意味を変えない（入らない値を入れると配列が `Value` に広がる・`ListData`）ので、ここが外れても遅いだけで結果は同じ。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Default, Clone)]
pub struct ElemKindCell(std::cell::Cell<ListElemKind>);

impl ElemKindCell {
    pub fn get(&self) -> ListElemKind {
        self.0.get()
    }

    pub fn set(&self, k: ListElemKind) {
        self.0.set(k);
    }
}

/// 識別子参照（[`Expr::Ident`]）の**記憶域の解決結果**（Phase R）。
///
/// Phase R のリゾルバ（[`crate::interpreter::resolver`]）がトップレベル関数本体を走査して書き込む。
/// リゾルバは解釈経路の前処理として走るが、ネイティブ codegen も**同じ解決済み AST を消費する**
/// （#11 R2-a′: codegen は slot を採番せずリゾルバの割り当てを収穫する）。
///
/// 以前は `Expr::Ident` / `Expr::LocalRef` / `Expr::GlobalRef` の 3 変種で表していた。
/// 統合の要点は「**未解決かどうかは変種ではなくフィールドの問題**」で、
/// 3 変種のままだと全パスが同じ 3 アームを書く必要があった一方、
/// 名前だけ欲しい大多数のサイトはその区別を使っていなかった。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub enum Resolution {
    /// 未解決。実行時にスコープチェーンを名前で引く。
    /// リゾルバの対象外（テンプレート本体・実行時合成 AST・入れ子定義）か、
    /// 解決を諦めた（シャドウの可能性がある）名前。
    #[default]
    Unresolved,
    /// 関数 base スコープ（実行時は `scopes[frame_floor]`）内の slot 索引（R1）。
    ///
    /// ローカル読み取りがスコープ遡り＋文字列ハッシュから配列 1 回に置き換わる。
    /// `Expr::Ident` の `name` はフォールバック（境界外時）と一致検証のために保持され続ける。
    Local(u32),
    /// プログラム最上位スコープで宣言された名前（R2-b）。
    ///
    /// `SlotCache` は `scopes[0]` 内の index を `(slot_epoch, index)` で焼く実行時キャッシュ。
    /// **解決結果を AST ノードに置く**ことが要点で、ツリーウォーク（従来はキャッシュ無し）と
    /// VM（従来は `Chunk` 側の別キャッシュ）が同じ問いを別々に解いていたのを同一ノードへ寄せる。
    ///
    /// `slot_epoch` による一括無効化をそのまま使うので、`freeze` による
    /// `SlotCell` → `Immutable` 降格でも安全（epoch が進みキャッシュが失効する）。
    /// `SlotCache::clone` が空を返すため、AST コピー（テンプレート実体化）では自動的に再解決される。
    Global(#[cfg_attr(feature = "native", serde(skip))] SlotCache),
}

/// 属性アクセスのインラインキャッシュ（Phase R / R3）。
///
/// `Expr::Attr`（`obj.attr`）が具象クラスのインスタンスフィールドに解決されたとき、
/// `(クラスの鍵, フィールド slot, アクセスレベル)` を焼き込む。次回同じクラスの
/// インスタンスなら、`field_index` の辞書引き・アクセスキーの走査・`format!` 確保を
/// すべて省いて slot を直接読める（[eval/attrs.rs] `eval_attr`）。
/// 多相な呼び出し点（毎回別クラス）ではクラスの鍵の不一致でミスし、その都度再解決＋更新する
/// （単相 IC）。
///
/// クラスの鍵は、クラスの型記述子のポインタを 64 で割ったもの（`ClassPtr::ic_key`・object_memory_plan.md 2-1）。
/// ⚠ このファイルは VS Code 拡張の wasm にも入るので、インタープリタの型（`ClassPtr`）を受けず、鍵（`u64`）を受ける。
///
/// パック形式: bit 23〜63 = クラスの鍵（[`Self::KEY_BITS`] bit・0 = 未解決）、bit 21〜22 = アクセスレベル
/// （0=Public / 1=Private / 2=Protected）、bit 0〜20 = slot インデックス（[`Self::IDX_BITS`] bit）。
/// 1 つの `u64` に詰めるのは、ネイティブの生成コードが DLL の中の `AtomicU64` に同じ形で持ち、スレッドから読むため
/// （16 バイトに分けると、別のクラスの鍵と slot を組み合わせて読みうる）。
/// ⚠ 鍵が 0 か [`Self::KEY_BITS`] bit に収まらない（型記述子のポインタが 2^47 以上）か、slot が収まらなければ**埋めない**（毎回低速パスで
///   正しく引く）。収まらない鍵は、詰めた値の鍵の部分（`KEY_BITS` bit）とどれも一致しないので、照合でも当たらない。
/// `Clone` は空キャッシュを返す（AST コピーごとに再解決）。
#[derive(Default)]
pub struct AttrCache(pub std::cell::Cell<u64>);

impl AttrCache {
    /// アクセスレベル定数。
    pub const PUBLIC: u8 = 0;
    /// クラスの鍵の bit 数（ポインタ 2^47 未満・64 バイト境界の型記述子なら収まる）。
    pub const KEY_BITS: u32 = 41;
    /// slot の bit 数。
    pub const IDX_BITS: u32 = 21;
    const ACCESS_SHIFT: u32 = Self::IDX_BITS;
    const KEY_SHIFT: u32 = Self::IDX_BITS + 2;

    /// (クラスの鍵, slot, access) を詰めた値。鍵が 0 か、鍵・slot が収まらなければ `None`（埋めない）。
    #[inline]
    pub fn pack(class_key: u64, idx: usize, access: u8) -> Option<u64> {
        if class_key == 0 || class_key >> Self::KEY_BITS != 0 || (idx as u64) >> Self::IDX_BITS != 0 {
            return None;
        }
        Some((class_key << Self::KEY_SHIFT) | (((access & 0x3) as u64) << Self::ACCESS_SHIFT) | idx as u64)
    }

    /// (クラスの鍵, slot, access) をパックして格納する（収まらなければ何もしない・[`Self::pack`]）。
    #[inline]
    pub fn fill(&self, class_key: u64, idx: usize, access: u8) {
        if let Some(packed) = Self::pack(class_key, idx, access) {
            self.0.set(packed);
        }
    }

    /// キャッシュがまだ一度も埋まっていないか（Phase R3 の計測用）。
    ///
    /// ミスを **cold**（空＝初回）と **polymorphic**（埋まっているがクラス違い＝
    /// 呼び出し点が多相）に分けるために要る。多相化で救えるのは後者だけなので、
    /// 分けずに「ミス率」だけ見ても規模の判断ができない。
    /// ⚠ 読み手は `--features prof` のときだけ（既定ビルドでは未使用になる）。
    #[cfg_attr(not(feature = "prof"), allow(dead_code))]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.get() == 0
    }

    /// クラスの鍵が一致すれば `(slot, access)` を返す。
    #[inline]
    pub fn get(&self, class_key: u64) -> Option<(usize, u8)> {
        Self::probe(self.0.get(), class_key)
    }

    /// 詰めた値（[`Self::fill`] の形）の照合。**唯一の実装**で、`get` と、`Cell` ではなく DLL 内の
    /// `AtomicU64` に IC を持つネイティブの生成コード（native_object_access_plan.md 2-1 / 2-2）が使う。
    /// ⚠ 鍵 0 のクラス（詰められない）は、埋めた値の鍵が 0 にならないので当たらない。
    #[inline(always)]
    pub fn probe(packed: u64, class_key: u64) -> Option<(usize, u8)> {
        if packed != 0 && packed >> Self::KEY_SHIFT == class_key {
            let access = ((packed >> Self::ACCESS_SHIFT) & 0x3) as u8;
            let idx = (packed & ((1 << Self::IDX_BITS) - 1)) as usize;
            Some((idx, access))
        } else {
            None
        }
    }
}

impl Clone for AttrCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for AttrCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AttrCache(..)")
    }
}
