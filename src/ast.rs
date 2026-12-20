use {crate::shared_text::SharedText, crate::token::Span};

/// テンプレート型パラメータ（型変数とそのトレイト制約）。
///
/// 関数・クラス・trait の定義時に宣言する型変数を表す。
/// 構文: `T: Trait1 and Trait2`
///
/// # フィールド
/// - `name`        : 型変数の名前（例: `T`, `T1`）。
/// - `constraints` : この型変数が満たすべきトレイト名のリスト（`and` で結合された複数制約）。
#[derive(Debug, Clone)]
pub struct TemplateParam {
    /// 型変数の名前（例: `T`, `T1`）。
    pub name: String,
    /// 型変数が満たすべきトレイト名のリスト（`and` で複数結合可能）。
    pub constraints: Vec<String>,
}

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

/// C ABI 準拠のプリミティブ型注釈を Arrow の基底型名に解決する。
///
/// C ABI 型は独立した実行時値型ではなく **storage 型**（クラスフィールドの格納幅・
/// 外部言語境界での変換幅を規定する注釈）。Arrow 内部の実行時値は常に
/// `int`(i64) / `float`(f64) のままで、型検査・codegen 上は基底型の別名として扱う。
/// 詳細は .claude/skills/c-abi-interop/SKILL.md を参照。
///
/// 戻り値: 基底型名（`"int"` / `"float"`）。C ABI 型でなければ `None`。
///
/// ⚠ 実行時の注釈検査が束縛のたびに呼ぶので `match` のまま（表の線形探索にしない）。
///   名前を足したら [`C_ABI_TYPES`] にも足すこと（一致はテスト `c_abi_types_match_base_type` が確かめる）。
pub fn c_abi_base_type(ann: &str) -> Option<&'static str> {
    match ann {
        "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16" | "uint32" | "uint64" => {
            Some("int")
        }
        "float32" | "float64" => Some("float"),
        _ => None,
    }
}

/// `for` / `while` 式の本体 `stmts` に、その式へ積む `loop_yield` があるか（open_bugs.md #32）。あれば式の値は積んだリスト
/// （要素が無ければ `[]`）、無ければ値は `block_return` の値か（届かなければ）値なし。`loop_yield` は文の `if` / `match` /
/// `block:` / `try`、**入れ子の `for` / `while` 文**と、文の中の `if` / `match` / `block` **式**を透過して一番内側の `for` / `while`
/// **式**へ積まれる（内包表記の 2 つ目の節は本体の中の `for` 文になる）。入れ子の `for` / `while` 式（内包表記も）・関数・非同期の
/// タスクの中は数えない。
/// ⚠ VM（`compile_for_expr_inner` / `compile_while_expr_inner`）と生成コード（`llvm_codegen` の `Expr::ForExpr`）と型検査が同じ
/// 判定を使う。以前の生成コードの判定は入れ子の `for` 文と `match` に降りず、`[x for xs in xss for x in xs]` が `None` になった。
/// 式（`let _ = if c ->int: loop_yield i ..`）にも降りないと、要素が無いときの値が `[]` でなく `None` になる（open_bugs.md #34 で発見）。
pub fn body_has_loop_yield(stmts: &[Stmt]) -> bool {
    use crate::stmt_walk::StmtPart;
    stmts.iter().any(|s| {
        if matches!(s, Stmt::LoopYield(..)) {
            return true;
        }
        let mut found = false;
        crate::stmt_walk::each_subpart(s, &mut |part| {
            found = found
                || match part {
                    StmtPart::Expr(e) | StmtPart::MatchPattern(e) => expr_has_loop_yield(e),
                    StmtPart::Control(b) => body_has_loop_yield(b),
                    // 別のフレーム・別のモジュール・別のスレッドのタスクの `loop_yield` は、このループの式のものではない
                    StmtPart::FnBody { .. }
                    | StmtPart::GenBody(_)
                    | StmtPart::TypeBody(_)
                    | StmtPart::ProtocolBody(_)
                    | StmtPart::ModuleBody(_)
                    | StmtPart::AsyncBody(_) => false,
                    StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => false,
                };
        });
        found
    })
}

/// 式 `e` の中に、外の `for` / `while` 式へ積む `loop_yield` があるか（[`body_has_loop_yield`] の式の側）。入れ子の `for` / `while`
/// 式の `loop_yield` はその式のもの。
fn expr_has_loop_yield(e: &Expr) -> bool {
    use crate::expr_walk::SubPart;
    if matches!(e, Expr::ForExpr { .. } | Expr::WhileExpr { .. }) {
        return false;
    }
    let mut found = false;
    crate::expr_walk::each_subpart(e, &mut |part| {
        found = found
            || match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => expr_has_loop_yield(x),
                SubPart::Body(b) => body_has_loop_yield(b),
                SubPart::ForTarget(_) => false,
            };
    });
    found
}

/// C ABI 型の名前と基底型名の表（[`c_abi_base_type`] と同じ中身）。
/// VS Code 拡張の補完がこの表を受け取る（`type_check::types::BUILTIN_TYPE_NAMES` と並べて `ar_builtin_types`）。
// ルートの bin は使わない（使うのは `arrow-frontend` の `ar_builtin_types` とテスト）
#[allow(dead_code)]
pub const C_ABI_TYPES: &[(&str, &str)] = &[
    ("int8", "int"),
    ("int16", "int"),
    ("int32", "int"),
    ("int64", "int"),
    ("uint8", "int"),
    ("uint16", "int"),
    ("uint32", "int"),
    ("uint64", "int"),
    ("float32", "float"),
    ("float64", "float"),
];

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

/// モジュールの最上位の `const` に書いた数・真偽値（speed_plan.md 2-14）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConstLit {
    Int(i64),
    Float(f64),
    Bool(bool),
}

/// 名前つき引数の呼び出しを位置引数に並べ直したときの、仮引数 1 つに渡すもの（`AstAnnotations::arg_order`・call_speed_plan.md 7-1）。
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
#[derive(Debug, Default, Clone)]
pub struct ConstCell(std::cell::Cell<Option<IdentMark>>);

/// [`ConstCell`] に書くフラグ。`const` の値と `Result` の中の値の読みは同じ名前に重ならない（`const` のフラグは数・真偽値だけ）。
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

impl Clone for SlotCache {
    fn clone(&self) -> Self {
        Self::default()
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
    Global(SlotCache),
}

impl std::fmt::Debug for SlotCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SlotCache(..)")
    }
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

/// 関数呼び出しの1引数。位置引数・キーワード引数・可変長引数のいずれかを表す。
///
/// # バリアント
/// - `Positional(Expr)`                     : 位置引数。式の値をそのまま渡す。
/// - `Keyword { name: String, value: Expr }`: キーワード引数。`name=value` の形式で渡す。
/// - `Variadic(Vec<Expr>)`                  : 可変長引数。`... = A, B, C` の形式で渡す。
#[derive(Debug, Clone)]
pub enum CallArg {
    /// 位置引数: `f(expr)` の `expr` 部分。
    Positional(Expr),
    /// キーワード引数: `f(name=expr)` の形式。
    Keyword { name: String, value: Expr },
    /// 可変長引数: `f(... = A, B, C)` の形式。呼び出し引数の最後にのみ使用可能。
    Variadic(Vec<Expr>),
    /// 位置引数の展開: `f(*xs)`。`xs` の各要素を**その位置に**位置引数として並べる。
    ///
    /// ⚠ 展開後の個数は実行時に決まるので、静的な引数個数検査は**降りる**
    /// （`check_fn_type_call` / `check_call_args`）。
    Spread(Expr),
    /// キーワード引数の展開: `f(**d)`。`d` の各エントリを**その位置に**キーワード引数として並べる。
    ///
    /// ⚠ キーは `str` でなければ実行時エラー。
    KwSpread(Expr),
}

impl CallArg {
    /// 引数の種類を問わず、内包する式への参照を返す。
    /// `Variadic` の場合は最初の要素への参照を返す（要素が1つ以上あることを前提とする）。
    pub fn expr(&self) -> &Expr {
        match self {
            Self::Positional(e)
            | Self::Keyword { value: e, .. }
            | Self::Spread(e)
            | Self::KwSpread(e) => e,
            Self::Variadic(exprs) => exprs.first().expect("variadic must have at least one expression"),
        }
    }
}

/// 宣言が**元のソースのどのトークン列から作られたか**（設計書 §1.5 / タスク 4-7）。
///
/// `^x.code()` と `^x.declared_at` はここから引く。
///
/// ⚠⚠ **トークン列そのものは `Rc` で 1 ファイル 1 本を共有する。** 宣言ごとに写すと、
/// クラスとそのメソッドで同じトークンを二重に抱えることになる。
/// ⚠ ファイルごとに別の `Rc` なので、import 先の宣言が本体のトークンを指すことはない
/// （本体の位置で import 先を切り出すと**黙って別のコードが出る**）。
/// ⚠ パーサが作った宣言にだけ付く。合成された宣言（自動 `__init__`・外部言語スタブ・
/// Python 変換の出力など）は `None` で、`.code()` はそう言ってエラーにする。
#[derive(Clone)]
pub struct SrcRange {
    /// そのファイル全体のトークン列。
    ///
    /// ⚠ `Arc`（ffi_value_exchange_plan.md 7-21）。宣言を含む AST は非同期タスクへ送られる（関数の本体・タスクの本体）。
    ///   以前は `Rc` で、ワーカーがコピーを捨てるときに別のスレッドから同じ参照カウントを減らしていた。中身は読むだけ
    ///   （`Spanned` は `Rc` を持たない）なので共有してよい。
    pub tokens: std::sync::Arc<Vec<crate::token::Spanned>>,
    /// 宣言の先頭トークンの位置（含む）。
    pub start: usize,
    /// 宣言の直後の位置（含まない）。
    pub end: usize,
}

impl std::fmt::Debug for SrcRange {
    /// ⚠ **範囲だけを出す。** 既定の `Debug` だとファイル全体のトークン列を
    /// 宣言ごとに吐き、AST のダンプが読めない大きさになる。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SrcRange({}..{})", self.start, self.end)
    }
}

/// `code:` ブロックの 1 行を構成する要素（設計書 §1.2 / §1.4）。
///
/// ⚠⚠ **`code:` の中身はパースしない**ので、地の文は[`CodePiece::Token`]の列のまま持つ。
/// 例外が`<! ... !>`で、囲まれた中身は**展開時に評価される普通の式**なので、
/// ここだけは 1-2 でパースして[`CodePiece::Splice`]として持つ。
///
/// ⚠ スプライスを「ただのトークン列」として素通しすると、展開器が組み立て後の
/// 文字列を再走査して`<!`を探すことになる。**どこからどこまでが式か**は
/// パーサにしか正しく決められない（`!>`が文字列リテラルの中にも書ける）ので、
/// ここで切り出しておく。
#[derive(Debug, Clone)]
pub enum CodePiece {
    /// 地の文のトークン 1 個。**意味は見ていない**（未完の断片でよい）。
    Token(crate::token::Spanned),
    /// `<! 式 !>`。展開時に評価し、値をトークン列へ変換してこの位置へ差し込む。
    Splice(Expr),
}

/// `code:` ブロックの 1 行。
///
/// ⚠ **トークン列のまま持つ**（パースしない）。`code:` は未完の断片を許すので、
/// 行の時点では構文として成立していなくてよい。組み立て後に `quote` が一度だけパースする。
#[derive(Debug, Clone)]
pub struct CodeLine {
    /// その行の構成要素（`Newline` / `Indent` / `Dedent` は含めない）。
    pub pieces: Vec<CodePiece>,
    /// 断片先頭からの**相対**インデント段数（設計書 §1.2 の B-1）。
    pub indent: i32,
    /// この行が**元のソースのどこに書かれていたか**（タスク 2-3）。
    ///
    /// ⚠⚠ **展開で置いたコードの診断はここだけが頼り。** 地の文のトークンは自分の
    /// `Span` を持っているが、`code:` を文へ戻すときに作り直す `Indent` / `Dedent` /
    /// `Newline` と、スプライスで差し込むトークンには**元の位置が無い**。
    /// 位置不明のまま出すと「どこで間違えたのか分からない」診断になるので、
    /// 行の位置を代わりに使う。
    pub span: crate::token::Span,
}

/// 関数定義の仮引数（パラメータ）。
///
/// # フィールド
/// - `name`     : パラメータ名（例: `x`, `self`）。可変長パラメータは `"..."`。
/// - `mutable`  : `mut` 修飾子が付いているかどうか。`true` なら呼び出し先で変更可能。
/// - `type_ann` : 型アノテーション文字列（例: `"int"`, `"str"`）。`self` は省略可能。
/// - `default`  : デフォルト値の式。省略時は `None`（必須パラメータ）。
/// - `variadic` : `true` のとき可変長パラメータ（`let ...: T`）。`local::args` に格納される。
#[derive(Debug, Clone)]
pub struct Param {
    /// パラメータ名（例: `x`, `self`）。可変長パラメータは `"..."`。
    pub name: String,
    /// `mut` 修飾子の有無。可変パラメータなら `true`。
    pub mutable: bool,
    /// 型アノテーション文字列（`self` は `None` 可）。
    pub type_ann: Option<String>,
    /// デフォルト値の式。`None` は必須パラメータ。
    pub default: Option<Expr>,
    /// `true` のとき可変長パラメータ (`let ...: T`)。関数内で `local::args` として参照する。
    pub variadic: bool,
}

impl Param {
    /// 外部言語ブリッジ（`import[cpp-*]` / `import[cs-*]` / `import[rs]`）の
    /// 型検査スタブ用パラメータを構築する共通コンストラクタ。
    ///
    /// `writable_ref` は外部言語側の「書き込み可能参照」を表す:
    /// - C/C++ : 非 const ポインタ（`T*` / `VECTOR*`）
    /// - C#    : `ref` / `out`（ELEMENT_TYPE_BYREF）
    /// - Rust  : `&mut self`（`&mut T` 値引数は ABI 非対応で関数ごと除外される）
    ///
    /// `true` のとき Arrow の `mut` パラメータとして扱われ、型チェッカーの
    /// `CallMutParamWithImmutableArg` 検査（Arrow ネイティブ関数と同一規則）が
    /// 「不変（`let`）変数を書き込み参照へ渡す」エラーを全ブリッジで一様に
    /// 静的検出する（.claude/skills/c-abi-interop/SKILL.md P5 参照）。
    pub fn bridge(name: impl Into<String>, type_ann: Option<String>, writable_ref: bool) -> Param {
        Param {
            name: name.into(),
            mutable: writable_ref,
            type_ann,
            default: None,
            variadic: false,
        }
    }
}

/// 二項演算子の種別。
///
/// 算術・比較・論理・ビット演算の全演算子を網羅する。
/// 優先順位はパーサー側で制御される。
///
/// # バリアント
/// - `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, `Mod`, `Pow` : 算術演算子
/// - `Eq`, `NotEq`, `Lt`, `Gt`, `LtEq`, `GtEq`           : 比較演算子
/// - `And`, `Or`                                           : 論理演算子（短絡評価）
/// - `BitAnd`, `BitOr`, `BitXor`, `LShift`, `RShift`      : ビット演算子
#[derive(Debug, Clone, PartialEq)]
pub enum BinOp {
    /// 加算 `+`
    Add,
    /// 減算 `-`
    Sub,
    /// 乗算 `*`
    Mul,
    /// 除算 `/`（浮動小数点）
    Div,
    /// 整数除算 `//`
    FloorDiv,
    /// 剰余 `%`
    Mod,
    /// べき乗 `**`（右結合）
    Pow,
    /// 等値比較 `==`（値またはフィールドの構造的等値）
    Eq,
    /// 参照等値比較 `===`（参照先が同一のときのみ真）
    RefEq,
    /// 非等値比較 `!=`
    NotEq,
    /// 未満比較 `<`
    Lt,
    /// 超過比較 `>`
    Gt,
    /// 以下比較 `<=`
    LtEq,
    /// 以上比較 `>=`
    GtEq,
    /// 論理積 `and`（短絡評価）
    And,
    /// 論理和 `or`（短絡評価）
    Or,
    /// ビット積 `&`
    BitAnd,
    /// ビット和 `|`
    BitOr,
    /// ビット排他的論理和 `^`
    BitXor,
    /// 左シフト `<<`
    LShift,
    /// 右シフト `>>`
    RShift,
    /// 包含検査 `in`
    In,
    /// 非包含検査 `not in`
    NotIn,
}

impl BinOp {
    /// この演算子に対応するソースコード上の記号文字列を返す。
    ///
    /// エラーメッセージや型検査の診断メッセージ生成に使用する。
    ///
    /// # 戻り値
    /// 演算子の文字列表現（例: `"+"`, `"=="`, `"and"` など）。
    pub fn as_str(&self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::FloorDiv => "//",
            BinOp::Mod => "%",
            BinOp::Pow => "**",
            BinOp::Eq => "==",
            BinOp::RefEq => "===",
            BinOp::NotEq => "!=",
            BinOp::Lt => "<",
            BinOp::Gt => ">",
            BinOp::LtEq => "<=",
            BinOp::GtEq => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::LShift => "<<",
            BinOp::RShift => ">>",
            BinOp::In => "in",
            BinOp::NotIn => "not in",
        }
    }
}

/// 単項演算子の種別。
///
/// # バリアント
/// - `Neg`    : 算術符号反転 `-x`
/// - `Not`    : 論理否定 `not x`
/// - `BitNot` : ビット反転 `~x`
#[derive(Debug, Clone, PartialEq)]
pub enum UnaryOp {
    /// 算術符号反転 `-x`
    Neg,
    /// 論理否定 `not x`
    Not,
    /// ビット反転 `~x`
    BitNot,
}

/// 列リテラル（`list` / `set` / `tuple`）の 1 要素。
///
/// - `Item(e)`   … 普通の要素
/// - `Spread(e)` … `*other`（`other` の中身をその位置に展開する）
///
/// ⚠ `DictEntry` と同じ考え方。`*other` を**別の `Expr` 変種にしない**のは
/// 「同じ木を歩く walker が 2 つあると必ずずれる」ため（`language-dev-principles`）。
#[derive(Debug, Clone)]
pub enum SeqEntry {
    /// 普通の要素。
    Item(Expr),
    /// `*other` — 展開元の全要素をその位置に挿入する。
    Spread(Expr),
}

impl SeqEntry {
    /// 内包する式への参照（種類を問わない）。
    pub fn expr(&self) -> &Expr {
        match self {
            Self::Item(e) | Self::Spread(e) => e,
        }
    }
    /// 展開要素なら `true`。
    pub fn is_spread(&self) -> bool {
        matches!(self, Self::Spread(_))
    }
}

/// 辞書リテラルの 1 要素。
///
/// - `Pair(k, v)` … `key: value`
/// - `Spread(e)`  … `**other`（`other` の中身をその位置に展開する）
///
/// ⚠ **後から来たキーが勝つ**（Python と同じ）。`{**a, "x": 1}` で `a` が `"x"` を
/// 持っていても `1` になる。
#[derive(Debug, Clone)]
pub enum DictEntry {
    /// `key: value`
    Pair(Expr, Expr),
    /// `**other` — 展開元の全エントリをその位置に挿入する。
    Spread(Expr),
}

/// 式（Expression）の AST ノード。
///
/// インタープリタが評価すると `Value` を返す構文要素を表す。
///
/// # バリアント
/// - `Int(i64)`       : 整数リテラル。
/// - `Float(f64)`     : 浮動小数点リテラル。
/// - `Str(SharedText)`: 文字列リテラル。
/// - `Bool(bool)`     : 真偽値リテラル (`True` / `False`)。
/// - `None`           : `None` リテラル。
/// - `Ident(String)`  : 変数名・識別子。スコープから値をルックアップする。
/// - `List(Vec<Expr>)`: リストリテラル `[a, b, c]`。
/// - `Attr`           : 属性アクセス `obj.attr`。
/// - `TraitAccess`    : トレイト修飾アクセス `obj::Trait.attr`。
/// - `BinOp`          : 二項演算 `left op right`。位置情報 `span` を含む。
/// - `UnaryOp`        : 単項演算 `op operand`。
/// - `Call`           : 関数呼び出し `func(args)`。
/// - `TemplateInstantiate` : テンプレート型引数適用 `expr[T1, T2]`。`Call` の `func` として使用する。
/// - `Subscript`      : 添字アクセス `expr[index]`。辞書のキールックアップなどに使用する。
/// - `Dict`           : 辞書リテラル `{key: value, ...}`。評価結果は `dict[Any, Any]` 型。
/// - `Tuple`          : タプルリテラル `(val, val, ...)`。評価結果は `tuple[T1, T2, ...]` 型。
#[derive(Debug, Clone)]
pub enum Expr {
    /// 整数リテラル（10進・16進・8進・2進対応）。
    Int(i64),
    /// 浮動小数点リテラル。
    Float(f64),
    /// 虚数リテラル（例: `2j` → 係数 `2.0`）。評価結果は `Value::Complex(0.0, coeff)`。
    ImaginaryLit(f64),
    /// 文字列リテラル（シングル・ダブル・トリプルクォート対応）。
    ///
    /// `SharedText` なのは、ツリーウォークが評価のたびに `Value::Str(s.clone())` で
    /// ヒープ確保するのを避けるため（#15 / §7.4-1）。リテラルのバッファは AST に 1 本だけ持ち、
    /// 評価は参照カウント加算で済む。
    Str(SharedText),
    /// 真偽値リテラル (`True` / `False`)。
    Bool(bool),
    /// `None` リテラル。
    None,
    /// `Undefined` リテラル。外部ライブラリのメンバが未定義の場合に用いる特殊型。
    /// 変数への代入は静的型エラー。条件判定・型アノテーション・引数としてのみ使用可能。
    Undefined,
    /// 変数参照。スコープチェーンからこの名前の値をルックアップする。
    ///
    /// `node_id` は AST 型解決層のキー（タスク #15b）。パーサが per-program 採番し、
    /// **0 = 未採番**（実行時に合成した AST・テンプレート置換由来）を意味する。
    /// 型検査は参照サイトごとの型をここへ焼く。参照サイト単位なのが要点で、
    /// 型ガード絞り込み（`if x is int:` は分岐スコープで再 `declare` する実装）により
    /// **同じ変数でも参照位置で型が変わる**ため、変数単位の表では表現できない。
    /// `res` は Phase R のリゾルバが書き込む**記憶域の解決結果**（[`Resolution`]）。
    /// 以前は `Ident` / `LocalRef` / `GlobalRef` の 3 変種に分かれていたが、
    /// 「1 つの概念（識別子参照）に 3 変種」は各パスに同じ 3 アームを書かせるだけだったので
    /// 1 変種＋解決フィールドへ統合した。
    /// `span` は**名前のトークンの位置**（diagnostic_position_plan.md の 1-1）。型検査のエラーが原因の名前を
    /// 指すために持つ。合成した識別子（`self` の補完・テンプレート置換・Python からの変換…）は元になった
    /// 位置か、無ければ `Span::unknown()`（行 0 ＝位置なし）。
    /// `konst` は、この名前がモジュールの最上位の `const` の数・真偽値を指すときの値（型検査が書く・[`ConstCell`]）。
    Ident { name: String, node_id: u32, konst: ConstCell, res: Resolution, span: Span },
    /// `code:` ブロック — 中身を **AST リテラル**として保持する `Code` 値。
    ///
    /// ⚠ **中身はパースしない。** 未完の断片（`if cond:` だけ等）を許すため、
    /// 字句だけして行に切って持つ。パースは `quote` の 1 回だけ
    /// （設計書 §1.2）。⇒ 各行は「トークン列 + 断片先頭からの相対インデント」。
    ///
    /// ⚠ 入れ子は禁止（`code:` の中に `code:` は書けない）。
    CodeBlock(Vec<CodeLine>),
    /// メタ情報演算子 `^対象`（設計書 §1.5 / タスク 1-3）。
    ///
    /// 対象のメタ情報（`meta_instance` / `meta_function` / `meta_class` / `meta_member`）を返す。
    /// **返る型は対象によって変わる**。
    ///
    /// ⚠ **`.` より強く束縛する。** `^T.fields` は `(^T).fields`、つまり
    /// 「メタ情報オブジェクトへの射影」であって「フィールド `T.fields` のメタ情報」ではない
    /// （設計書 参考B の射影一覧がこの形で書かれている）。
    /// ⇒ 対象に取り込むのは primary と `[...]` まで（`^Box[int].fields` が書けるように）。
    ///
    /// ⚠ **`^^` は廃止**（D10）。記号の個数で意味を分けるのをやめ、射影で辿る。
    MetaInfo(Box<Expr>),
    /// リストリテラル `[a, b, c]`。要素の式を順に評価して `Value::List` を生成する。
    /// 2 つ目は作る `list` の配列の種類（型検査が書く・[`ElemKindCell`]・object_memory_plan.md 2-4 の ②）。
    List(Vec<SeqEntry>, ElemKindCell),
    /// 属性アクセス `object.attr`。インスタンスフィールドやクラス変数の読み取りに使用する。
    /// `cache` はインスタンスフィールド解決のインラインキャッシュ（R3・初回解決時に焼き込み）。
    Attr {
        object: Box<Expr>,
        attr: String,
        /// `.` の位置。実行時のエラーの表示はこちらを使う。
        span: Span,
        /// **属性名**のトークンの位置（diagnostic_position_plan.md の 1-3）。型検査のエラーの錨
        /// （[`Expr::anchor_span`]）に使う。合成した属性参照は `Span::unknown()`。
        attr_span: Span,
        cache: AttrCache,
        /// AST 型解決層の node-id（タスク #16）。パーサが per-module 採番。0 = 未採番。
        node_id: u32,
    },
    /// トレイト修飾アクセス `object::Trait.attr`。特定のトレイト実装のメソッドを明示的に呼び出す。
    TraitAccess {
        object: Box<Expr>,
        trait_name: String,
        attr: String,
    },
    /// 二項演算 `left op right`。`span` はエラー報告に使用する位置情報。
    BinOp {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。パーサが per-module 採番。0 = 未採番。
        node_id: u32,
    },
    /// 単項演算 `op operand`（例: `-x`, `not x`, `~x`）。
    UnaryOp { op: UnaryOp, operand: Box<Expr> },
    /// 関数呼び出し `func(args)`。`func` が `TemplateInstantiate` の場合はテンプレート呼び出しになる。
    /// `cache` は typed ネイティブ呼び出しのインラインキャッシュ（初回解決時に焼き込み）。
    Call {
        func: Box<Expr>,
        args: Vec<CallArg>,
        span: Span,
        cache: NativeCallCache,
        /// AST 型解決層の node-id（タスク #16）。0 = 未採番。
        node_id: u32,
    },
    /// テンプレート型引数適用: `expr[T1, T2]` — テンプレート値に具体的な型引数を与える。
    /// `Call` 式の `func` として使用する。単独の値としては無効。
    TemplateInstantiate {
        base: Box<Expr>,
        type_args: Vec<String>,
    },
    /// 添字アクセス: `expr[index]` — 辞書やリストなどのインデックスルックアップ。
    Subscript { object: Box<Expr>, index: Box<Expr>, node_id: u32 },
    /// スライス式: `begin:end` または `begin:end:step`。
    /// 添字 `expr[begin:end:step]` の中でのみ生成される。
    /// begin/end は Optional[Index]、step は Optional[int]。
    Slice {
        begin: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
    /// 辞書リテラル: `{key: value, **other, ...}`。
    ///
    /// ⚠ 要素は `DictEntry`（ペア or 展開）。`**other` を**別の `Expr` 変種**にせず
    /// ここに畳んだのは、「同じ木を歩く walker が 2 つあると必ずずれる」ため
    /// （`language-dev-principles`）。網羅 `match` が全消費者を止める。
    /// 2 つ目は作る `dict` の値の配列の種類（型検査が書く・[`ElemKindCell`]・object_memory_plan.md 2-4 の ③）。
    Dict(Vec<DictEntry>, ElemKindCell),
    /// タプルリテラル: `(val, val, ...)` — 評価結果は `tuple[T1, T2, ...]` 型の値になる。
    /// 空タプル `()` や単要素タプル `(val,)` も含む。`(expr)` はタプルではなくグループ式。
    Tuple(Vec<SeqEntry>),
    /// セットリテラル: `{val, val, ...}` — 評価結果は `set` 型の値になる。
    /// 空セットは `set()` コンストラクタで生成する（`{}` は空辞書）。
    Set(Vec<SeqEntry>),
    /// ブロック式: `block [->Type]: body`。
    ///
    /// `block_return value` で即座に終了してその値を返す。
    /// `block_yield value` は値を積みながら実行を継続し、ブロック終了時にリストを返す。
    /// どちらも使わない場合は `None` を返す。
    /// `return_type` が `Some` の場合は静的型検査で `block_return`/`loop_yield` の型を照合する。
    Block {
        stmts: Vec<Stmt>,
        return_type: Option<String>,
    },
    /// if 式: `if cond [->Type]: body [elif cond: body]* [else: body]`。
    ///
    /// `->Type` アノテーション付きで式として使用する。各分岐の `block_return` が値を返す。
    IfExpr {
        branches: Vec<(Expr, Vec<Stmt>)>,
        else_body: Option<Vec<Stmt>>,
        return_type: Option<String>,
    },
    /// for 式: `for target in iter [->Type]: body`。
    ///
    /// `->list[T]` アノテーションと `loop_yield` でリストを構築する。
    /// `->T` アノテーションと `block_return` で単一値を返す。
    ForExpr {
        /// ループ変数名のリスト。単一変数なら `vec!["x"]`、タプルアンパックなら
        /// `vec!["k", "v"]`（`Stmt::For.targets` と同じ形）。
        ///
        /// ⚠ 以前は単一 `String` だったため、内包表記の**先頭の節**だけが
        /// `for k, v in d.items()` を書けなかった（2 つ目以降は `Stmt::For` に
        /// なるので通っていた）という非対称があった。
        targets: Vec<String>,
        /// `for mut x in ..`（[`Stmt::For`] の `mut_targets` と同じ・D-11）。
        mut_targets: bool,
        iter: Box<Expr>,
        body: Vec<Stmt>,
        return_type: Option<String>,
        /// 内包表記を脱糖したもの（[`build_list_comprehension`]）か。型検査は `loop_yield` の値の型から要素の型を出す
        /// （`[v * 2 for v in xs]` は `list[int]`）。⚠ `return_type` は `list[Any]` のまま（`->list[T]` を付けると実行時に
        /// 要素を照合してしまう）。以前は型も `list[Any]` で、`let ys: list[int] = [v for v in xs]` がエラーだった
        /// （known_bugs.md の #15）。
        comprehension: bool,
        /// 作る `list` の配列の種類（型検査が書く・[`ElemKindCell`]・2-4 の ②）。
        elem_kind: ElemKindCell,
    },
    /// while 式: `while cond [->Type]: body`。
    ///
    /// ForExpr と同様に `loop_yield` または `block_return` で値を返す。
    WhileExpr {
        cond: Box<Expr>,
        body: Vec<Stmt>,
        return_type: Option<String>,
    },
    /// match 式: `match subject [->Type]: arms`。
    ///
    /// 各アームの `block_return` が値を返す。
    MatchExpr {
        subject: Box<Expr>,
        arms: Vec<MatchArm>,
        return_type: Option<String>,
    },
    /// キャスト式: `expr => TypeName`。
    ///
    /// インスタンスが `__cast__[TypeName]` 特殊メソッドを持つ場合に呼び出す。
    /// `new_type` へのキャストはコンストラクタ呼び出しに自動変換される。
    /// `let` パラメータへの代入時に型が合わない場合も自動的に適用される。
    Cast {
        /// キャスト対象の式。
        object: Box<Expr>,
        /// キャスト先の型名文字列（例: `"int"`, `"dict[str, int]"`）。
        type_name: String,
        /// エラー報告に使用する位置情報。
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。0 = 未採番。
        node_id: u32,
    },
    /// 型ガード式: `expr is TypeName` または `expr is not TypeName`。
    /// ランタイムでは `Bool` を返す。型検査器は直後の `if` 分岐内でオペランドの型を絞り込む。
    /// - `negated: false` → `is`  （真なら型が一致）
    /// - `negated: true`  → `is not`（真なら型が不一致）
    IsType {
        /// 型を検査する対象の式（通常は変数名 `Ident`）。
        expr: Box<Expr>,
        /// `true` なら `is not`、`false` なら `is`。
        negated: bool,
        /// 比較先の型名（`"int"`, `"MyClass"` など）。
        type_name: String,
        /// エラー報告に使用する位置情報。
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。0 = 未採番。
        node_id: u32,
    },
    /// 動的型アサーション: `expr mustbe Type`。
    /// 実行時に型チェックを行い、一致しなければ `TypeError` を raise する。
    /// 静的型検査では式の型を `Type` として確定する。
    MustBe {
        /// アサーション対象の式。実行時に一度だけ評価される。
        expr: Box<Expr>,
        /// ガード型の完全な文字列（例: `"int"`, `"list[int]"`, `"function[int]->str"`）。
        guard_type: String,
        /// エラー報告に使用する位置情報。
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。パーサが per-module 採番。0 = 未採番。
        /// 型検査が `annotations` へ型・検査指示を焼く際のキー。
        node_id: u32,
    },
    /// デバッガ名前空間アクセス: `dbg::name`。デバッガ REPL 内でのみ有効。
    DebugVar(String),
    /// ローカル名前空間アクセス: `local::name`。可変長引数を持つ関数内で `local::args` として有効。
    LocalVar(String),
}

/// `match` 文の1アームのパターン部分。
///
/// `case` と `is` の2種類があり、1つの `match` 文内での混在はパースエラー。
#[derive(Debug, Clone)]
pub enum MatchPattern {
    /// `case <expr>:` — 値比較パターン。`Expr::Ident("_")` はワイルドカード（常にマッチ）。
    Case(Expr),
    /// `is <TypeName>:` — 型チェックパターン（instanceof 検査）。
    IsType(String),
}

/// `match` 文の1アーム（パターン + ボディ）。
#[derive(Debug, Clone)]
pub struct MatchArm {
    /// パターン部分（`case <expr>` または `is <TypeName>`）。
    pub pattern: MatchPattern,
    /// このアームが選択されたときに実行される文リスト。
    pub body: Vec<Stmt>,
}

/// 文（Statement）の AST ノード。
///
/// インタープリタが実行する構文要素を表す。式文・宣言・制御構文・定義などすべての文種を含む。
///
/// # バリアント（主要なもの）
/// - `Expr(Expr, Span)`       : 式文。副作用のために式を評価する（例: 関数呼び出し単体）。
/// - `Let` / `Const` / `Mut` : 変数宣言（それぞれ不変・不変定数・可変）。
/// - `Assign`                 : 変数への代入 `x = expr`。
/// - `AttrAssign`             : 属性への代入 `obj.attr = expr`。
/// - `AttrCompoundAssign`     : 属性への複合代入 `obj.attr += expr` など。
/// - `CompoundAssign`         : 変数への複合代入 `x += expr` など。
/// - `If`                     : `if` / `elif` / `else` 条件分岐。
/// - `While`                  : `while` ループ。
/// - `For`                    : `for target in iter:` イテレータループ。
/// - `Block`                  : `block:` 無名スコープ。
/// - `Return`                 : `return [expr]` 関数からの返却。
/// - `Break` / `Continue` / `Pass` : ループ制御・空文。
/// - `BlockReturn`            : `block_return expr` — `block:` スコープからの値返却。
/// - `LoopYield`              : `loop_yield expr` — `for`/`while` 式内での値産出（リスト蓄積）。
/// - `Yield`                  : `yield expr` — ジェネレータ関数内での値産出。
/// - `Freeze`                 : `freeze x` — `mut` 変数を `let`（不変）に降格する。
///   ⚠⚠ **降格であって「再束縛の禁止」ではない**（タスク 9.2 で仕様確定）。
///   以降 `x = ..` / `x.append(..)` / `x[0] = ..` / `x.f = ..` がすべて静的エラーになる。
///   静的側は `CheckState::freeze_var` が**宣言スコープの可変フラグを倒す**ことで
///   `let` 束縛用の既存の検査をそのまま効かせている（別の集合を持たない）。
///   ⚠ 降格はスコープを抜けても戻らない。実行時の `make_var_immutable` が変数そのものを
///   書き換えるのに合わせてある。
/// - `FnDef`                  : `fn` 関数定義。テンプレート対応。
/// - `GenDef`                 : `gen` ジェネレータ関数定義。
/// - `ClassDef`               : `class` クラス定義。テンプレート対応。
/// - `TraitDef`               : `trait` トレイト定義。
/// - `Field`                  : クラス本体内のフィールド宣言 `[mut|let|const] name: Type`。
/// - `NewTypeDef`             : `new_type NewName: OriginalType` — 新しい型エイリアスの定義。
/// - `Try`                    : `try` / `except` / `finally` 例外処理。
/// - `Raise`                  : `raise [expr]` 例外の送出（または再送出）。

/// タプルアンパック宣言 (`let x, mut y, _ = expr`) における1バインディングスロット。
///
/// パーサーが生成し、型検査器が各スロットの可変性を検証する。
/// `Wildcard` は末尾にのみ配置できる（残余要素をすべて破棄する）。
#[derive(Debug, Clone)]
pub enum TupleTarget {
    /// `let name` — immutable binding
    Let(String),
    /// `mut name` — mutable binding
    Mut(String),
    /// `_` — discard all remaining elements (must be last)
    Wildcard,
    /// `name` with no qualifier — accepted by the parser, rejected by the type checker
    Bare(String),
}

/// 文（Statement）の AST ノード。
///
/// import 文の**探索の起点**（相対 import・2026-10-02）。
///
/// 規則は [`crate::module_path`] が唯一の定義。パーサ（CLI）が埋め、実行時の探索
/// （`import[py]` の `sys.path`・C# のブリッジ・js-proc の設定）もこれを使う。
/// ⚠ 実行時がエントリのディレクトリで探すと、サブディレクトリのファイルが書いた
///   import だけ別の場所を探すことになる（以前の不具合）。
#[derive(Debug, Clone)]
pub struct ImportOrigin {
    /// 先頭のドットの数（`import ..a` なら 2）。0 は相対指定なし。
    /// ⚠ 読むのは実行時の外部言語の探索（`import_search_dirs` / js-proc・`native` 限定）だけ。評価コアでは使わない
    ///   （以前は Python のモジュールの中の import を構文解析が読んでいた・pandas_import_plan.md 3-2 で消した）。
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub level: u32,
    /// 探索の起点ディレクトリ（`level` を適用済み）。
    /// `None` はファイルから読まれていない文（エディタの解析・合成した文）。
    pub base_dir: Option<std::path::PathBuf>,
    /// import 文の位置（`Stmt::position`・10-17）。パーサが `parse_stmt` の入口で埋める。
    ///
    /// ⚠ 以前は import 文が位置を持たず、`from m import x` のエラー（`CannotImportName`）が
    ///   位置なし（`<unknown>`）で出ていた。
    pub span: Span,
    /// **拡張（`editor`）で読めなかった** import（`Parser::try_import`・editor_import_resolution_plan.md 3-3）。
    ///
    /// エラーは拡張が診断として出している。型検査はこの文の束縛を `Unresolved`（型は分からないがエラーでもない）
    /// にして、そのモジュールの使い方のエラーを重ねない。⚠ 空の body で見分けない（名前空間パッケージなど、
    /// 読めたうえで空のモジュールと区別がつかない）。CLI では常に `false`（読めなければ構文解析が止まる）。
    pub unresolved: bool,
}

/// import 文が束縛する名前と、そこへ入るモジュール（CPython 準拠・2026-10-02）。
///
/// - `import a.b.c`       → `a` に**パッケージ `a`**（`a.b.c` は属性でたどる）
/// - `import a.b.c as m`  → `m` に `a.b.c`
/// - 外部言語（cpp / cs / js / rs）は従来どおり別名か末尾（cpp はヘッダの stem）
#[derive(Debug, Clone)]
pub struct ImportBind {
    /// 束縛する名前。
    pub name: String,
    /// そこへ入るモジュールの名前（`Stmt::Import::module` と同じく、パーサが付けたファイルごとの名前）。
    pub module: Vec<String>,
}

impl Default for ImportOrigin {
    fn default() -> Self {
        ImportOrigin { level: 0, base_dir: None, span: Span::unknown(), unresolved: false }
    }
}

/// インタープリタが実行するすべての構文要素を表す。式文・変数宣言・制御構文・
/// 関数/クラス/トレイト定義・インポート・非同期タスクなどすべての文種を含む。
#[derive(Debug, Clone)]
pub enum Stmt {
    /// 式文: 副作用のために式を評価する（例: `print(x)`）。
    /// 2 つ目は**文の位置**（先頭のトークン・[`Stmt::position`]）。合成した式文は行 0（`Span::unknown`）。
    /// ⚠ 以前は位置を持たず、式文で起きた実行時のエラーの列が 1 になっていた（open_bugs.md #78）。
    Expr(Expr, Span),
    /// 不変変数宣言: `let x [: Type] = expr`。宣言後の再代入はエラー。型アノテーションは省略可能。
    /// 4 つ目は**文の位置**（先頭のトークン・フェーズ10 10-17・[`Stmt::position`]）。
    Let(String, Option<String>, Expr, Span),
    /// 不変定数宣言: `const X [: Type] = expr`。`let` と同様に不変だが定数であることを明示する。
    /// 4 つ目は文の位置（`Let` と同じ）。
    Const(String, Option<String>, Expr, Span),
    /// 可変変数宣言: `mut x [: Type] = expr`。宣言後に再代入可能。
    /// 4 つ目は文の位置（`Let` と同じ）。
    Mut(String, Option<String>, Expr, Span),
    /// タプルアンパック宣言: `let x, mut y, _ = expr`。
    /// `_` は末尾に置いて残余要素をすべて破棄する。
    LetTuple {
        targets: Vec<TupleTarget>,
        value: Expr,
        span: Span,
    },
    /// 静的可変変数宣言: `static mut x = expr`。外側関数の全呼び出しでセルを共有する。
    /// `span` はセルの一意キー（初回評価判定）として使用する。
    Static(String, Expr, Span),
    /// 変数への代入: `x = expr`。`span` は型検査・エラー報告に使用する位置情報。
    /// `slot` はグローバル可変変数への直接アクセス用スロットキャッシュ（初回解決時に焼き込み）。
    Assign {
        name: String,
        value: Expr,
        span: Span,
        slot: SlotCache,
    },
    /// 属性（フィールド）への代入: `obj.attr = expr`。`span` は文の位置（フェーズ10 10-17）。
    AttrAssign { target: Expr, value: Expr, span: Span },
    /// 属性への複合代入: `obj.attr += expr` など。`op` は複合代入の演算子。`span` は文の位置（10-17）。
    AttrCompoundAssign {
        target: Expr,
        op: BinOp,
        value: Expr,
        span: Span,
    },
    /// 変数への複合代入: `x += expr` など。`span` は型検査・エラー報告に使用する位置情報。
    /// `slot` はグローバル可変変数への直接アクセス用スロットキャッシュ（初回解決時に焼き込み）。
    /// `node_id` は AST 型解決層（#16）の注釈キー。`x <op>= e` は `x <op> e` と同じ二項演算なので、
    /// 型検査が `Expr::BinOp` と同様に `binop_kind`（両オペランドの種別）を焼き、VM が型特化 op を
    /// 選ぶのに使う（#2b）。0 = 未採番（合成 AST など）。
    CompoundAssign {
        name: String,
        op: BinOp,
        value: Expr,
        span: Span,
        slot: SlotCache,
        node_id: u32,
    },
    /// `if` / `elif` / `else` 条件分岐。
    ///
    /// # フィールド
    /// - `branches`  : `(条件式, ボディ)` のペアのリスト（`if` + 0個以上の `elif`）。
    /// - `else_body` : `else` 節のボディ。`else` がなければ `None`。
    If {
        /// `if` および `elif` の各節。`(条件式, ボディ文リスト)` の順に格納される。
        branches: Vec<(Expr, Vec<Stmt>)>,
        /// `else` 節のボディ文リスト。`else` がない場合は `None`。
        else_body: Option<Vec<Stmt>>,
        /// 文の位置（`if` のトークン・フェーズ10 10-17）。
        span: Span,
    },
    /// `match (expr):` パターンマッチ文。
    ///
    /// `case` アームは `==` で値を比較し、`is` アームは型を検査する。
    /// `case _:` はワイルドカード（常にマッチ）として扱われる。
    /// 1つの `match` 文内で `case` と `is` を混在させるとパースエラー。
    ///
    /// # フィールド
    /// - `subject` : 検査対象の式。
    /// - `arms`    : マッチアームのリスト。
    /// - `span`    : エラー報告に使用する位置情報。
    Match {
        /// 検査対象の式（`match (x):` の `x`）。
        subject: Expr,
        /// マッチアームのリスト（`case` または `is` のいずれか一種類のみ）。
        arms: Vec<MatchArm>,
        /// エラー報告に使用する位置情報。
        span: Span,
    },
    /// `while cond:` ループ。`break` / `continue` をサポートする。
    ///
    /// # フィールド
    /// - `cond` : ループ継続条件式。
    /// - `body` : ループ本体の文リスト。
    While {
        /// ループ継続条件式。偽になるとループを終了する。
        cond: Expr,
        /// ループ本体の文リスト。
        body: Vec<Stmt>,
        /// 文の位置（フェーズ10 10-17）。
        span: Span,
    },
    /// `for target in iter:` イテレータループ。
    ///
    /// `iter` 式を評価してイテレータを取得し、`target` に各要素を束縛しながらループする。
    /// `break` / `continue` をサポートする。
    ///
    /// # フィールド
    /// - `target` : ループ変数名（各イテレーション要素が束縛される）。
    /// - `iter`   : イテラブルな値を返す式（リスト・ジェネレータ・カスタムイテラブルなど）。
    /// - `body`   : ループ本体の文リスト。
    For {
        /// ループ変数名のリスト。単一変数なら `vec!["x"]`、タプルアンパックなら `vec!["x", "y"]`。
        targets: Vec<String>,
        /// `for mut x in ..`（`for mut k, v in ..` はすべての変数）: ループ変数を可変の束縛にする
        /// （pandas_import_plan.md の D-11・2-10）。要素は `mut` の宣言と同じく写す（Arrow の値）。Python のオブジェクトを受けるループ変数は
        /// これが要る（無ければ型で分かれば静的なエラー、分からなければ実行時の `TypeError`）。
        mut_targets: bool,
        /// イテラブルを返す式（リスト・ジェネレータなど）。
        iter: Expr,
        /// ループ本体の文リスト。
        body: Vec<Stmt>,
        /// 文の位置（フェーズ10 10-17）。
        span: Span,
    },
    /// `block:` 無名スコープ。ブロック内の変数はブロック外に漏れない。
    Block(Vec<Stmt>),
    /// `return [expr]` — 関数からの返却。`None` の場合は `return None` と等価。
    /// 2 つ目は文の位置（フェーズ10 10-17）。
    Return(Option<Expr>, Span),
    /// `break` — 最も内側のループを脱出する。スロットは文の位置（静的なエラーが指す・open_bugs.md #63）。
    Break(Span),
    /// `continue` — 最も内側のループの次のイテレーションへ進む。スロットは文の位置（#63）。
    Continue(Span),
    /// `pass` — 何もしない空文。構文上ボディが必要な箇所に使用する。
    Pass,
    /// `block_return expr` — `block:` スコープから値を返却して即座に抜ける。
    BlockReturn(Expr, Span),
    /// `loop_yield expr` — `for`/`while` 式内から値を産出してリストに蓄積する。for/while 式の外では実行時エラー。
    /// 2 つ目は文の位置（フェーズ10 10-17）。
    LoopYield(Expr, Span),
    /// `yield expr` — ジェネレータ関数内での値産出。
    /// ジェネレータ関数（`gen` キーワードで定義）の本体内でのみ有効。
    /// 2 つ目は文の位置（フェーズ10 10-17）。
    Yield(Expr, Span),
    /// `freeze x` — `mut` 変数を `let`（不変）に降格する。
    /// 値に `__freeze__` メソッドがあれば、降格前に呼び出す。
    Freeze(String, Span),
    /// `fn` 関数定義。
    ///
    /// # フィールド
    /// - `name`            : 関数名。
    /// - `template_params` : テンプレート型パラメータのリスト（非テンプレートは空）。
    /// - `params`          : 仮引数リスト。
    /// - `return_type`     : 戻り値の型アノテーション文字列。省略可能（`None` は型検査エラー）。
    /// - `body`            : 関数本体の文リスト。
    /// - `is_abstract`     : trait 内の抽象メソッドかどうか（本体が空/`pass` のみのもの）。
    FnDef {
        /// 関数名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレート関数は空リスト）。
        template_params: Vec<TemplateParam>,
        /// 仮引数リスト（`self` を含む場合はリストの先頭に位置する）。
        params: Vec<Param>,
        /// 戻り値の型アノテーション文字列（`None` の場合は型検査で `MissingReturnTypeAnn` エラー）。
        return_type: Option<String>,
        /// 関数本体の文リスト。
        body: Vec<Stmt>,
        /// `true` の場合、trait 内の抽象メソッド宣言（本体が `pass` のみ）。
        is_abstract: bool,
        /// `true` の場合、`static` キーワードで修飾されたスタティックメソッド。`self` を受け取らない。
        is_static: bool,
        /// `true` の場合、`class_method` キーワードで修飾されたクラスメソッド。第1引数は `cls: type[Self]`。
        is_class_method: bool,
        /// `@decorator` 構文で付与されたデコレータ式のリスト（上から順、適用は逆順）。
        decorators: Vec<Expr>,
        /// クラス本体内でのアクセス可能性（デフォルトは `Public`）。クラス外の関数定義では無視される。
        access: Accessibility,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// ジェネレータ関数定義: `gen name[T: Trait](params) -> YieldType:`。
    ///
    /// `yield` 文を含む関数を定義する。呼び出し時に `Value::Generator` を返す。
    ///
    /// # フィールド
    /// - `name`            : ジェネレータ関数名。
    /// - `template_params` : テンプレート型パラメータのリスト。
    /// - `params`          : 仮引数リスト。
    /// - `yield_type`      : 各 `yield` で産出される値の型（`Generator[T]` の `T`）。
    /// - `body`            : ジェネレータ本体の文リスト。
    GenDef {
        /// ジェネレータ関数名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレートは空リスト）。
        template_params: Vec<TemplateParam>,
        /// 仮引数リスト。
        params: Vec<Param>,
        /// 各 `yield` で産出される値の型（`Generator[T]` の `T`）。省略可能。
        yield_type: Option<String>,
        /// ジェネレータ本体の文リスト。
        body: Vec<Stmt>,
        /// クラス本体内でのアクセス可能性（デフォルトは `Public`）。
        access: Accessibility,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `class` クラス定義。
    ///
    /// # フィールド
    /// - `name`            : クラス名。
    /// - `template_params` : テンプレート型パラメータのリスト（非テンプレートは空）。
    /// - `bases`           : 継承する基底クラス・トレイト名のリスト。
    /// - `body`            : クラス本体の文リスト（フィールド宣言・メソッド定義を含む）。
    ClassDef {
        /// クラス名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレートクラスは空リスト）。
        template_params: Vec<TemplateParam>,
        /// 継承する基底クラス・トレイト名のリスト。
        bases: Vec<String>,
        /// 基底トレイトごとの**具体型引数**（`class C(Holder[int])` なら `[["int"]]`）。
        ///
        /// ⚠⚠ **`bases` と同じ順序・同じ長さ**で入る。`bases` は名前だけの射影で、
        /// 継承関係の判定・実行時のフィールド索引はそちらを見る。
        ///
        /// ⚠ ここを捨てると `trait Holder[T]` の `T` を具体型へ置換できず、
        /// クラスが継承したフィールドの型が **`T` のまま**になる（タスク 9.9）。
        /// パーサは以前からこの情報を持っていた（自動 `__init__` の引数型に使っていた）
        /// が、AST へ載せずに捨てていたので型検査へ届いていなかった。
        base_args: Vec<Vec<String>>,
        /// `@decorator` 構文で付与されたデコレータ式のリスト（上から順、適用は逆順）。
        decorators: Vec<Expr>,
        /// クラス本体の文リスト（`Field` / `FnDef` / `GenDef` などを含む）。
        body: Vec<Stmt>,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `trait` トレイト定義。
    ///
    /// # フィールド
    /// - `name`            : トレイト名。
    /// - `template_params` : テンプレート型パラメータのリスト。
    /// - `body`            : トレイト本体の文リスト（抽象メソッド宣言・デフォルト実装を含む）。
    TraitDef {
        /// トレイト名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレートは空リスト）。
        template_params: Vec<TemplateParam>,
        /// トレイト本体の文リスト（抽象メソッドやデフォルト実装を含む）。
        body: Vec<Stmt>,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `protocol` プロトコル定義。静的型検査のみに使用され、インスタンス化・継承は不可。
    ///
    /// フィールドとメソッドシグネチャ（`...` 本体）のみを宣言する。
    /// 型がプロトコルを満たすかは構造的型付けで検査される。
    ///
    /// # フィールド
    /// - `name` : プロトコル名。
    /// - `template_params` : 型引数（`protocol Box[T]:`・pandas_import_plan.md の 6-5）。総称でなければ空。
    /// - `body` : プロトコル本体（`Field` と抽象 `FnDef` のみ）。
    ProtocolDef {
        /// プロトコル名。
        name: String,
        /// 型引数（`protocol Holder[T]:` の `T`・6-5）。制約（`T: Trait`）は書けない。
        template_params: Vec<TemplateParam>,
        /// プロトコル本体（フィールド宣言と抽象メソッドシグネチャ）。
        body: Vec<Stmt>,
    },
    /// クラス本体内の型付きフィールド宣言。
    ///
    /// 構文: `[mut|let|const|static mut] name: Type [= default]`
    ///
    /// `= default` は `const` / `static mut` のみ許可。`mut` / `let` への初期値指定は静的型エラー。
    ///
    /// # フィールド
    /// - `name`     : フィールド名。
    /// - `kind`     : フィールドの種別（`mut` / `let` / `const` / `static mut`）。
    /// - `type_ann` : 型アノテーション文字列（必須）。
    /// - `default`  : デフォルト値の式。`const` は必須、`static mut` は任意、`mut` / `let` は不可（静的型エラー）。
    /// - `access`   : アクセス可能性（`public` / `private` / `protected`、デフォルトは `public`）。
    Field {
        /// フィールド名。
        name: String,
        /// フィールドの種別（可変インスタンス変数・不変インスタンス変数・クラス変数）。
        kind: FieldKind,
        /// 型アノテーション文字列（例: `"int"`, `"str"`）。クラスフィールドでは必須。
        type_ann: String,
        /// デフォルト値の式。`const` フィールドは必須、`mut` / `let` は `None` のみ許可（値があれば静的型エラー）。
        default: Option<Expr>,
        /// アクセス可能性（デフォルトは `Public`）。
        access: Accessibility,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `new_type NewName: OriginalType` — 既存の型と構造的に同一だが名前が異なる新しい型を定義する。
    ///
    /// バインドは常に `const`（再代入はパースエラー）。
    /// 元の型がクラスの場合はクラス定義をコピー、プリミティブの場合はラッパークラスを自動生成する。
    ///
    /// # フィールド
    /// - `name`     : 新しい型の名前。
    /// - `original` : 元の型の名前（クラス名・プリミティブ型名・または別の `new_type` 名）。
    NewTypeDef {
        /// 新しい型の名前。
        name: String,
        /// 元の型の名前（クラス名またはプリミティブ型名）。
        original: String,
    },
    /// `exprconst fn` / `exprconst !fn` — **メタ関数**の定義（コンパイル時に展開される）。
    ///
    /// 設計は implementation_logs/comptime_metafn_design.md §1.1。
    /// ⚠ `Stmt::FnDef` と**別の variant にしてある**。同じ variant にフラグを足すと
    /// 36 箇所の構築・照合を書き換えることになるうえ、「メタ関数をどう扱うか」を
    /// 各 walker に決めさせる強制（`language-dev-principles` §2）が働かない。
    ///
    /// # フィールド
    /// - `name`        : メタ関数名。
    /// - `params`      : 仮引数リスト。
    /// - `return_type` : 戻り値型。純粋メタ関数は `Code`、配置メタ関数（`!fn`）は `None`。
    /// - `body`        : 本体（展開時に実行される）。
    /// - `is_placing`  : `!fn` かどうか。`true` なら `quote` で配置し `return` は使えない。
    MetaFnDef {
        /// メタ関数名。
        name: String,
        /// 仮引数リスト。
        params: Vec<Param>,
        /// 戻り値型（`exprconst fn` は `Code`、`exprconst !fn` は `None`）。
        return_type: Option<String>,
        /// 本体の文リスト。展開時に実行される。
        body: Vec<Stmt>,
        /// `true` なら配置メタ関数（`exprconst !fn`）。`quote` で配置し `return` を使えない。
        is_placing: bool,
    },
    /// `quote <Code 型の式>` — `Code` を AST に変換して**呼び出し位置へ配置**する。
    ///
    /// ⚠ **`quote` は関数を抜ける**（設計書 §1.3）。以降の文は到達不能。
    /// メタ関数（`exprconst !fn`）の中でのみ書ける。
    Quote(Expr),
    /// `!装飾子名` / `!装飾子名(引数...)` を宣言の直前行に置いた形（設計書 §1.6 / タスク 1-4）。
    ///
    /// 対象は**クラス宣言・関数宣言・クラスフィールド宣言・変数束縛**。
    /// 展開時に装飾子（メタ関数またはメタ関数を束縛したクロージャ）が呼ばれ、
    /// **対象が第一引数として渡る**。
    ///
    /// ⚠⚠ **対象の文を包む形にしてある**（各文に装飾子用のスロットを足す案は採らなかった）。
    /// 対象が 8 種類以上あるのでスロットを足すと構築箇所が一斉に増えるうえ、
    /// 「装飾子付きの宣言をどう扱うか」を各 walker に決めさせる強制
    /// （`language-dev-principles` §2）が働かなくなる。
    ///
    /// ⚠ `@`（[`Stmt::FnDef`] の `decorators`）とは**別物**。あちらは実行時クロージャ装飾子で、
    /// 据え置きと決まっている（設計書 §1.6）。
    MetaDecorated {
        /// 上から順に並んだ装飾子式。識別子・属性アクセス・呼び出しが書ける。
        decorators: Vec<Expr>,
        /// 各装飾子の `!` の位置（`decorators` と**同じ長さ・同じ順**・タスク 3-9）。
        ///
        /// ⚠ 展開時の診断の「どこで」に使う。`Expr::Ident` は位置を持たないので、
        /// これが無いと装飾子の失敗が**どの宣言のものか分からない**（実測）。
        /// ⚠ 組み立てるのはパーサの 1 か所だけ（`parse_meta_decorated`）。
        spans: Vec<crate::token::Span>,
        /// 装飾される宣言。
        target: Box<Stmt>,
    },
    /// `enum Name: variant [= expr] ...` — 整数値に対応する名前付き定数の列挙型定義。
    ///
    /// 各バリアントは**型 `Name` の値**（`value: int` を 1 つ持つインスタンス）として
    /// クラス `Name` の const メンバーに格納される。値は 0 から始まる自動採番、または明示的に指定可能。
    ///
    /// # フィールド
    /// - `name`     : 列挙型の名前（クラス名としても登録される）。
    /// - `variants` : `(バリアント名, Option<値式>)` のリスト。`None` は自動採番。
    EnumDef {
        /// 列挙型の名前。
        name: String,
        /// バリアントのリスト（名前と省略可能な値式のペア）。
        variants: Vec<(String, Option<Expr>)>,
        /// 本体の先頭の docstring（open_bugs.md #87 / #89）。エディタだけが読む（import 先の enum のホバー・`editor_kinds`）。
        /// ⚠ クラス・trait・protocol は本体の先頭の文として持つが、enum は本体の文の列を持たないのでここに置く。
        doc: Option<String>,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `try: ... except Type as name: ... finally: ...` 例外処理構文。
    ///
    /// # フィールド
    /// - `body`         : `try` 節の本体文リスト。
    /// - `handlers`     : `except` 節のリスト（複数の `except` 節を持てる）。
    /// - `finally_body` : `finally` 節の本体文リスト。省略可能。
    Try {
        /// `try` 節の本体文リスト。例外が発生するとハンドラに制御が移る。
        body: Vec<Stmt>,
        /// `except` 節のリスト。順に評価され、最初にマッチしたハンドラが実行される。
        handlers: Vec<ExceptHandler>,
        /// `finally` 節の本体文リスト。例外の有無に関わらず常に実行される。
        finally_body: Option<Vec<Stmt>>,
        /// 文の位置（フェーズ10 10-17）。
        span: Span,
    },
    /// `raise [expr]` — 例外の送出または再送出。
    ///
    /// # フィールド
    /// - `exc`  : 送出する例外式。`None` の場合は現在の例外を再送出する（bare `raise`）。
    /// - `span` : エラー報告に使用する位置情報。
    Raise {
        /// 送出する例外式。`None` の場合は bare `raise`（現在の例外を再送出）。
        exc: Option<Expr>,
        /// エラー報告・スタックトレースに使用する位置情報。
        span: Span,
    },
    /// `import[lang] module.submod as alias` — 外部モジュールのインポート。
    ///
    /// パース時に対象ファイルを読み込み変換した tl AST を `body` に格納する。
    /// 型検査器と実行エンジンはどちらも `body` を参照する。
    ///
    /// # フィールド
    /// - `lang`   : 言語識別子（`"py"` など）
    /// - `module` : モジュールパスの各セグメント（`["os", "path"]` for `os.path`）。
    ///   ⚠ Arrow / py のモジュールでは**パーサがファイルごとに一意な名前へ書き換える**
    ///   （[`crate::module_path`]）。実行時のキャッシュ・型レジストリはこれで区別する。
    /// - `alias`  : `as alias` で与えたバインド名。`None` の場合は最後のセグメント名を使用
    /// - `body`   : パース済みの tl AST（モジュールの内容）
    Import {
        lang: String,
        module: Vec<String>,
        /// **ソースに書かれたモジュール表記**（`import[cpp-dll] A.B` の `"A.B"`）。
        ///
        /// ⚠ cpp 系では `module` が**解決済みヘッダパス**（`{source_dir}/A/B.h`）になる。
        /// 実行時にヘッダを読み直すのがそのパスなので変えられないが、その代わり
        /// 「利用者が何と書いたか」が AST から消える（実行時の cpp の読み込みが使う）。
        /// ⇒ `module` が原文と違うときだけ埋める。cpp 系（解決済みヘッダパス）と、
        /// パーサがモジュール名を書き換えた Arrow / py（相対 import の `..util`、
        /// サブディレクトリのファイルが書いた `util` → `pkg.util`・[`crate::module_path`]）。
        source_module: Option<String>,
        alias: Option<String>,
        body: Vec<Stmt>,
        /// 探索の起点（相対 import・[`ImportOrigin`]）。
        origin: ImportOrigin,
        /// この文が**束縛する名前と、そこへ入るモジュール**（[`ImportBind`]）。`None` は束縛しない
        /// （パッケージの連鎖を読み込むためにパーサが足した文）。
        ///
        /// ⚠ 束縛名は**ここでだけ決める**（実行時・型検査・型レジストリ・展開器が読む）。
        ///   以前は各所が「`alias` か `module` の末尾」を自分で計算していた。
        bind: Option<ImportBind>,
    },
    /// `from module import[lang] Name1, Name2 as N2` — 名前を直接スコープに導入するインポート。
    ///
    /// モジュール全体の `body` を保持する点は `Import` と同じ（型検査・キャッシュのため）。
    ///
    /// # フィールド
    /// - `lang`   : 言語識別子（`"py"` など）
    /// - `module` : モジュールパスの各セグメント
    /// - `names`  : `(元の名前, as エイリアス)` のリスト。エイリアスなしは `None`
    /// - `body`   : パース済みの tl AST（モジュールの内容）
    FromImport {
        lang: String,
        module: Vec<String>,
        /// **ソースに書かれたモジュール表記**（`import[cpp-dll] A.B` の `"A.B"`）。
        ///
        /// ⚠ cpp 系では `module` が**解決済みヘッダパス**（`{source_dir}/A/B.h`）になる。
        /// 実行時にヘッダを読み直すのがそのパスなので変えられないが、その代わり
        /// 「利用者が何と書いたか」が AST から消える（実行時の cpp の読み込みが使う）。
        /// ⇒ `module` が原文と違うときだけ埋める。cpp 系（解決済みヘッダパス）と、
        /// パーサがモジュール名を書き換えた Arrow / py（相対 import の `..util`、
        /// サブディレクトリのファイルが書いた `util` → `pkg.util`・[`crate::module_path`]）。
        source_module: Option<String>,
        names: Vec<(String, Option<String>)>,
        body: Vec<Stmt>,
        /// 探索の起点（相対 import・[`ImportOrigin`]）。
        origin: ImportOrigin,
    },
    /// `target <- async [->Type]: body` — 非同期タスクを AsyncManager に追加する。
    ///
    /// `target` は `AsyncManager` インスタンスを保持する変数名。
    /// `body` はスレッド上で実行されるブロック本体（`block_return` で値を返す）。
    /// 呼び出し時点でのスコープ変数をディープコピーしてスレッドに渡す。
    AsyncAssign {
        /// AsyncManager を保持する変数名。
        target: String,
        /// 戻り値の型アノテーション（省略可能）。
        return_type: Option<String>,
        /// スレッドで実行される文リスト。
        stmts: Vec<Stmt>,
    },
    /// `break_point` — 実行を一時停止してデバッガ REPL を起動する。
    BreakPoint { span: Span },
    /// `let dbg::name = expr` — デバッガ REPL 内限定の一時変数宣言。再開時に削除される。
    DebugLet(String, Expr),
    /// `source on handler` または `source once handler` — イベントハンドラを購読する。
    ///
    /// - `source`   : `Signal[T]`・`EventSource[T]`・`GoChannel[T]` を返す式。
    /// - `handler`  : ハンドラ関数式（`fn(x): body` または変数名）。
    /// - `is_once`  : `true` の場合 `once` 演算子。呼び出し後に自動解除される。
    /// - `is_async` : `true` の場合、EventLoop 内で別スレッドで実行される非同期ハンドラ。
    /// - `span`     : エラー報告に使用する位置情報。
    EventSubscribe {
        source: Expr,
        handler: Expr,
        is_once: bool,
        is_async: bool,
        span: Span,
    },
    /// `source off handler` — イベントハンドラの購読を解除する。
    ///
    /// - `source`  : `Signal[T]`・`EventSource[T]`・`GoChannel[T]` を返す式。
    /// - `handler` : 解除するハンドラ関数値（`fn(x): ...` の変数名または式）。
    /// - `span`    : エラー報告に使用する位置情報。
    EventUnsubscribe {
        source: Expr,
        handler: Expr,
        span: Span,
    },
}

/// `try` 文内の単一の `except` 節を表す。
///
/// # フィールド
impl Expr {
    /// 式の node-id（AST 型解決層の注釈を引くキー）。持たない式は `None`、0 は未採番（合成 AST）。
    /// 絞り込んだ `Result` の変数の読み（[`ConstCell::result_inner`]・open_bugs.md #31）なら、取り出す側（`true` は `Ok`）。
    pub fn result_inner(&self) -> Option<bool> {
        match self {
            Expr::Ident { konst, .. } => konst.result_inner(),
            _ => None,
        }
    }

    pub fn node_id(&self) -> Option<u32> {
        match self {
            Expr::Ident { node_id, .. }
            | Expr::Attr { node_id, .. }
            | Expr::BinOp { node_id, .. }
            | Expr::Call { node_id, .. }
            | Expr::Subscript { node_id, .. }
            | Expr::Cast { node_id, .. }
            | Expr::IsType { node_id, .. }
            | Expr::MustBe { node_id, .. } => Some(*node_id),
            _ => None,
        }
    }

    /// この式についてのエラーを**どのトークンで示すか**（錨・diagnostic_position_plan.md の 1-3・§2.1）。
    ///
    /// 型検査が位置を持たないエラーを報告するとき、推論中の一番内側の式の錨を使う（エディタは錨のトークン
    /// 1 個に波線を引く）。[`Self::own_span`] は式が持つ位置そのもので、呼び出しなら `(`、属性なら `.` を
    /// 指す。それでは波線が 1 文字になるので、錨は「エラーの主語」を選ぶ:
    ///
    /// | 式 | 錨 |
    /// |---|---|
    /// | 識別子 | 名前 |
    /// | 属性 `o.a` | 属性名 `a` |
    /// | 呼び出し `f(..)` | 呼ばれる側の錨（`f` / `o.m(..)` の `m`）。無ければ `(` |
    /// | 添字 `xs[i]` / 型引数 `Box[int]` | 対象の錨 |
    /// | 二項演算・`=>`・`is`・`mustbe` | 演算子・キーワード（`own_span`） |
    /// | それ以外（リテラル・単項演算・コンテナ・制御構文の式…） | なし（外側の錨を使う） |
    ///
    /// ⚠ 行 0（`Span::unknown()`・合成した式）は位置なしとして扱う。合成した識別子を呼ぶ式は
    ///   呼び出し自身の位置に戻る。
    pub fn anchor_span(&self) -> Option<&Span> {
        fn known(s: &Span) -> Option<&Span> {
            (s.line != 0).then_some(s)
        }
        match self {
            Expr::Ident { span, .. } => known(span),
            Expr::Attr { span, attr_span, .. } => known(attr_span).or_else(|| known(span)),
            Expr::Call { func, span, .. } => func.anchor_span().or_else(|| known(span)),
            Expr::Subscript { object, .. } => object.anchor_span(),
            Expr::TemplateInstantiate { base, .. } => base.anchor_span(),
            _ => self.own_span(),
        }
    }

    /// 式そのものが持つ位置（呼び出し・属性・二項演算・`as` / `is` / `mustbe`）。無ければ `None`（フェーズ10 10-17）。
    ///
    /// ⚠ 呼び出しの位置は `(` のトークン（文の先頭ではない）。式文の位置の代わりに使う
    ///   （型検査の `check_stmt`。式文は文の位置を持たない）。
    pub fn own_span(&self) -> Option<&Span> {
        let span = match self {
            Expr::Call { span, .. }
            | Expr::Attr { span, .. }
            | Expr::BinOp { span, .. }
            | Expr::Cast { span, .. }
            | Expr::IsType { span, .. }
            | Expr::MustBe { span, .. } => span,
            _ => return None,
        };
        (span.line != 0).then_some(span)
    }
}

impl Stmt {
    /// **文の位置**（先頭のトークン・フェーズ10 10-17）。位置を持たない文・合成した文（行 0）は `None`。
    ///
    /// 使い道は 3 つ: 型検査のエラーの位置（式が位置を持たないときの代わり）・VM の行テーブル
    /// （traceback の最も内側のフレーム）・デバッガの停止位置の表示。
    ///
    /// ⚠ 文の位置を持たせたのは、以前は**位置が 1 つも無い文があった**から（`let z: str = s` は
    ///   右辺の識別子もリテラルも位置を持たない）。パーサは `parse_stmt` の入口で埋める
    ///   （`Parser::attach_position`）。
    /// ⚠ 位置を持たない種類: `pass` / `block:` など。式文は位置を持つ（open_bugs.md #78）が、型検査は式の側の位置を先に使う。
    ///   定義文（`fn` / `class` …）は `src`（元のソースの範囲）の先頭のトークンの位置。
    pub fn position(&self) -> Option<&Span> {
        let span = match self {
            Stmt::Expr(_, span)
            | Stmt::Let(.., span)
            | Stmt::Const(.., span)
            | Stmt::Mut(.., span)
            | Stmt::Return(_, span)
            | Stmt::Break(span)
            | Stmt::Continue(span)
            | Stmt::LoopYield(_, span)
            | Stmt::Yield(_, span)
            | Stmt::BlockReturn(_, span)
            | Stmt::Freeze(_, span)
            | Stmt::Static(_, _, span)
            | Stmt::LetTuple { span, .. }
            | Stmt::Assign { span, .. }
            | Stmt::CompoundAssign { span, .. }
            | Stmt::AttrAssign { span, .. }
            | Stmt::AttrCompoundAssign { span, .. }
            | Stmt::If { span, .. }
            | Stmt::While { span, .. }
            | Stmt::For { span, .. }
            | Stmt::Match { span, .. }
            | Stmt::Try { span, .. }
            | Stmt::Raise { span, .. }
            | Stmt::BreakPoint { span }
            | Stmt::EventSubscribe { span, .. }
            | Stmt::EventUnsubscribe { span, .. } => span,
            Stmt::Import { origin, .. } | Stmt::FromImport { origin, .. } => &origin.span,
            Stmt::FnDef { src: Some(src), .. }
            | Stmt::GenDef { src: Some(src), .. }
            | Stmt::ClassDef { src: Some(src), .. }
            | Stmt::TraitDef { src: Some(src), .. }
            | Stmt::EnumDef { src: Some(src), .. }
            | Stmt::Field { src: Some(src), .. } => &src.tokens.get(src.start)?.span,
            _ => return None,
        };
        (span.line != 0).then_some(span)
    }

    /// 位置のスロットがまだ空（行 0）なら `span` で埋める（パーサの `parse_stmt` の入口・10-17）。
    ///
    /// ⚠ 既に位置を持つ文（`x = ..` の `Assign` など、パーサが個別に付けたもの）は変えない。
    pub(crate) fn fill_position(&mut self, span: &Span) {
        let slot = match self {
            Stmt::Expr(_, s)
            | Stmt::Let(.., s)
            | Stmt::Const(.., s)
            | Stmt::Mut(.., s)
            | Stmt::Return(_, s)
            | Stmt::Break(s)
            | Stmt::Continue(s)
            | Stmt::LoopYield(_, s)
            | Stmt::Yield(_, s)
            | Stmt::AttrAssign { span: s, .. }
            | Stmt::AttrCompoundAssign { span: s, .. }
            | Stmt::If { span: s, .. }
            | Stmt::While { span: s, .. }
            | Stmt::For { span: s, .. }
            | Stmt::Try { span: s, .. } => s,
            Stmt::Import { origin, .. } | Stmt::FromImport { origin, .. } => &mut origin.span,
            _ => return,
        };
        if slot.line == 0 {
            *slot = span.clone();
        }
    }
}

/// - `exc_type` : キャッチする例外型の名前（例: `"ValueError"`）。`None` は bare `except:`（全捕捉）。
/// - `name`     : 捕捉した例外を束縛する変数名（`as e` の `e`）。省略可能。
/// - `body`     : このハンドラの本体文リスト。
#[derive(Debug, Clone)]
pub struct ExceptHandler {
    /// キャッチする例外型名（例: `"ValueError"`）。`None` は bare `except:`（すべての例外を捕捉）。
    pub exc_type: Option<String>,
    /// 捕捉した例外を束縛する変数名（`as e` の `e`）。省略した場合は `None`。
    pub name: Option<String>,
    /// `except E as mut e`: 可変の束縛にする（D-11・2-10）。Python で定義した例外（CPython のオブジェクト）を受けるならこれが要る。
    pub name_mut: bool,
    /// このハンドラの本体文リスト。
    pub body: Vec<Stmt>,
}

/// クラス・トレイトメンバーのアクセス可能性。
///
/// クラス本体内で `public:` / `private:` / `protected:` セクションで指定する。
/// 指定がない場合のデフォルトは `Public`。
///
/// # バリアント
/// - `Public`    : どこからでもアクセス可能（デフォルト）。
/// - `Private`   : 同じクラスのメソッド内からのみアクセス可能。
/// - `Protected` : 同じクラスまたは継承クラス（トレイト）のメソッド内からアクセス可能。
#[derive(Debug, Clone, PartialEq)]
pub enum Accessibility {
    /// どこからでもアクセス可能（デフォルト）。
    Public,
    /// 同じクラスのメソッド内からのみアクセス可能。
    Private,
    /// 同じクラスまたは継承クラスのメソッド内からアクセス可能。
    Protected,
}

impl Default for Accessibility {
    /// デフォルト値として `Public` を返す。
    ///
    /// クラス/トレイト本体でアクセス修飾子が指定されていない場合に使用される。
    fn default() -> Self {
        Self::Public
    }
}

/// クラスフィールド宣言の種別。
///
/// クラス本体での変数宣言は `mut` / `let` / `const` / `static mut` の4種類。
/// `mut` / `let` は初期値不可（静的型エラー）。`const` は初期値必須。`static mut` は初期値任意。
///
/// # バリアント
/// - `Mut`       : 可変インスタンス変数 (`mut name: Type`)。コンストラクタで初期化必須。
/// - `Let`       : 不変インスタンス変数 (`let name: Type`)。`__init__` 内の初回代入のみ許可。
/// - `Const`     : クラス変数 (`const name: Type = default`)。全インスタンスで共有。代入不可。
/// - `StaticMut` : 共有可変クラス変数 (`static mut name: Type [= default]`)。全インスタンスで共有。
#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    /// 可変インスタンス変数 (`mut name: Type`)。初期値は持てない（静的型エラー）。
    /// コンストラクタ（`__init__`）で必ず初期化する。以降も `self.name = value` で再代入可能。
    Mut,
    /// 不変インスタンス変数 (`let name: Type`)。初期値は持てない（静的型エラー）。
    /// `__init__` 内での初回代入のみ許可。それ以降の代入は実行時 `TypeError`。
    Let,
    /// クラス変数 (`const name: Type = default`)。必ず初期値が必要。
    /// すべてのインスタンスで共有される。インスタンス経由・クラス名経由どちらでもアクセス可能。
    /// 代入は実行時 `TypeError`。
    Const,
    /// 静的可変クラス変数 (`static mut name: Type [= default]`)。
    /// すべてのインスタンスで共有される可変セル。インスタンス経由・クラス名経由どちらでもアクセス・代入可能。
    StaticMut,
}

/// `**kwargs` を表す**番兵パラメータ名**（Python の関数の型スタブだけが生成する）。
///
/// Arrow に `**kwargs` 相当の構文は無い。Python の関数の型スタブ（`py_stub_extract`）は「任意のキーワード引数を受ける」
/// フラグとしてこの名前のパラメータを 1 つ置き、型検査は引数の名前を検査しない（実行時の束縛は CPython が行う）。
///
/// ⚠ Arrow の識別子に `*` は使えないので、**実ユーザのパラメータ名と衝突しない**。
/// Arrow の可変長パラメータが `"..."` という番兵名を使うのと同じ考え方。
/// ⚠ ここ（`ast.rs`）に置くのは、スタブを作る `src/parser` と**型検査器の両方から参照する**ため。
pub const PY_KWARGS_PARAM: &str = "**kwargs";

/// `f(*xs)` を VM が「名前付き引数」として運ぶときの番兵キー。
///
/// ⚠ Arrow の識別子にできない名前なので、利用者のキーワード名と衝突しない
/// （可変長が `"..."` を使うのと同じ考え方）。`Interpreter::expand_spread_args` が
/// 束縛の**直前に**位置引数列へ展開して消す。
pub const SPREAD_ARG_KEY: &str = "*";
/// `f(**d)` を VM が「名前付き引数」として運ぶときの番兵キー。
pub const KW_SPREAD_ARG_KEY: &str = "**";

// ---------------------------------------------------------------------------
// 内包表記（comprehension）の脱糖
// ---------------------------------------------------------------------------

/// 内包表記の 1 節（`for <target> in <iter> [if <cond>]...`）。
///
/// Arrow の構文（`src/parser/exprs.rs`）がこの形に落としてから [`build_list_comprehension`] を呼ぶ。
/// ⚠ 以前は Python からの変換器（pandas_import_plan.md の 3-3 で削除）も同じ関数を通し、生成される AST を揃えていた。
#[derive(Debug, Clone)]
pub struct ComprehensionClause {
    /// ループ変数名のリスト（`for k, v in d.items()` は 2 要素）。
    pub targets: Vec<String>,
    /// `for mut x in ..`（[`Stmt::For`] の `mut_targets` と同じ・D-11）。
    pub mut_targets: bool,
    /// 反復対象の式。
    pub iter: Expr,
    /// この節に付くフィルタ条件（`if` は複数書ける。すべて満たすときだけ産出する）。
    pub ifs: Vec<Expr>,
}

/// 内包表記を **`for` 式 + `loop_yield`** に脱糖する。
///
/// `[elt for a in xs if c1 for b in ys if c2]` は次の形になる:
///
/// ```text
/// ForExpr { target: "a", iter: xs, return_type: Some("list[Any]"), body: [
///     If c1: [
///         For b in ys: [
///             If c2: [ LoopYield(elt) ]
///         ]
///     ]
/// ]}
/// ```
///
/// - **先頭の節だけが `Expr::ForExpr`**（＝値を返す式）。2 つ目以降は本体の中の
///   ふつうの `Stmt::For` になる。
/// - `loop_yield` は入れ子の `for` 文 / `if` 文を**透過して最外の `for` 式へ積まれる**ので、
///   多重ループでも結果は 1 本の平坦なリストになる（実機確認済み）。
/// - 要素型は付けない（`list[Any]`）。Python の内包表記に型注釈は無く、
///   `->list[T]` を付けると `loop_yield` の実行時型検査（#35）が走ってしまうため。
///
/// ⚠ `clauses` は**空であってはならない**（内包表記は最低 1 つの `for` を持つ）。
///   空で呼ぶと `None` を返す。
pub fn build_list_comprehension(elt: Expr, clauses: Vec<ComprehensionClause>) -> Option<Expr> {
    if clauses.is_empty() {
        return None;
    }
    // 最深部は `loop_yield <elt>`。そこから節を**逆順**に包んでいく。
    let mut body: Vec<Stmt> = vec![Stmt::LoopYield(elt, crate::token::Span::unknown())];
    let mut clauses = clauses;
    while let Some(clause) = clauses.pop() {
        // フィルタは書かれた順に外→内で効くので、包むときは逆順。
        for cond in clause.ifs.into_iter().rev() {
            body = vec![Stmt::If {
                branches: vec![(cond, body)],
                else_body: None,
                span: crate::token::Span::unknown(),
            }];
        }
        if clauses.is_empty() {
            // 先頭の節だけが値を返す `for` 式になる。
            return Some(Expr::ForExpr {
                targets: clause.targets,
                mut_targets: clause.mut_targets,
                iter: Box::new(clause.iter),
                body,
                return_type: Some("list[Any]".to_string()),
                comprehension: true,
                elem_kind: ElemKindCell::default(),
            });
        }
        body = vec![Stmt::For {
            targets: clause.targets,
            mut_targets: clause.mut_targets,
            iter: clause.iter,
            body,
            span: crate::token::Span::unknown(),
        }];
    }
    unreachable!("clauses was non-empty, so the loop returns from the `clauses.is_empty()` arm")
}
