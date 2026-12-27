// type_check/annotations.rs — AST 型解決層の注釈（タスク #16, 段階(a)）。
//
// 型検査器が `infer` で計算する型を、node-id 索引の 2 直交テーブル＋型インターン表へ**永続化**する。
// これを VM（plan A: 検査省略）・ツリーウォーク・ネイティブ codegen（#13）が共通に消費して、
// 「型が確定しているか？どの経路か？」等の実行時条件分岐を AST 段階で解消する（挙動統一）。
//
// - node-id: パーサが annotatable な Expr へ per-module で採番する（`Expr::*.node_id`）。0 = 未採番。
// - 型は `InferredType` をインライン展開せず**型インターン表への index（`TypeId`）**で持つ
//   （AST 軽量・比較高速・ネイティブの型記述子テーブル生成と直結）。

use super::types::InferredType;
use std::collections::HashMap;

/// 型インターン表への index（#16）。`AstAnnotations::intern` の位置を指す。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeId(pub u32);

/// 二項演算のオペランド種別（#16 段階(b)/plan A）。両オペランドが同一プリミティブと静的に確定した
/// ときのみ記録し、VM が型特化 op（タグ検査・op ディスパッチ省略）を emit する判断に使う。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOperandKind {
    /// 両オペランドが `int`。
    Int,
    /// 両オペランドが `float`。
    Float,
}

impl BinOperandKind {
    /// 二項演算のオペランド型の組から特化種別を決める（同一プリミティブのときのみ `Some`）。
    ///
    /// `Expr::BinOp`（[infer.rs]）と `Stmt::CompoundAssign`（[stmt/check.rs]）は
    /// **同じ判断**をするので、判断はここ 1 箇所に置いて両者から呼ぶ。
    /// `x <op>= e` は `x <op> e` と同じ演算であり、片方だけ基準がずれると
    /// 「同じ演算なのに書き方で特化されたりされなかったりする」ことになる。
    pub fn of(lt: &InferredType, rt: &InferredType) -> Option<Self> {
        match (lt, rt) {
            (InferredType::Int, InferredType::Int) => Some(Self::Int),
            (InferredType::Float, InferredType::Float) => Some(Self::Float),
            _ => None,
        }
    }
}

/// 実行時型検査の指示（#16・検査指示テーブルの値）。
// 段階(a): 現状は生成＋テストで消費。ランタイム/codegen での消費は段階(b)/(c)。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub enum Directive {
    /// 検査不要（静的に型が確定している）。テーブルに載せない場合の既定でもある。
    None,
    /// 使用/呼び出しの前に対象型で**動的検査**する（`mustbe` / cast / FFI・非コンパイル境界 /
    /// `Any`・`Protocol` 消費点）。ネイティブでは呼び出し前にインライン検査を生成する。
    CheckBefore(TypeId),
}

/// 呼び出し1引数ぶんの注釈（#16・CallInfo の要素）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub struct ArgAnnotation {
    /// 引数式の解決型（型インターン表 index）。
    pub ty: TypeId,
    /// この引数を呼び出し前に動的検査するか（境界検査。現段階は既定 `None`・パラメータ型比較は次段）。
    pub directive: Directive,
}

/// 呼び出し(Call)の構造化注釈（#16）。`{ 呼び先シンボル参照, 各引数=(型, 検査指示) }`。
/// 「解決済み CALL 注釈が引数検査指示を持つ」設計に対応（点4 の境界検査をここに畳む）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub struct CallInfo {
    /// 呼び先のシンボル参照。直接 `Ident` 呼び先／メソッド名。動的・複雑式の呼び先は `None`。
    /// **生ポインタは持たない**（各バックエンドが R4/シンボルで自前解決する）。
    pub callee: Option<String>,
    /// 引数ごとの (型, 検査指示)。
    pub args: Vec<ArgAnnotation>,
}

/// 依存型の条件まで照らした、protocol の表（`refine` が作り、実行時の `x is P` が引く・dependent_types_plan.md 9-4）。
/// 実行時に見えるのはメンバーの名前だけなので、条件が関わる組は、静的に照らした結果で決める。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Default)]
pub(crate) struct Conforming {
    /// 結果の約束（型の `<| |>`・タグ）を持つ protocol（修飾名）
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    pub(crate) promising: std::collections::HashSet<String>,
    /// 条件が関わる組のうち、満たすもの（クラスの修飾名 → protocol の修飾名）
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    pub(crate) kept: HashMap<String, std::collections::BTreeSet<String>>,
}

/// AST 型解決層の注釈（#16）。node-id 索引の 2 直交テーブル ＋ 型インターン表 ＋ Call 構造化表。
/// 型検査の走査中に充填し、検査後は**読み取り専用**として各バックエンドが消費する。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Default)]
pub struct AstAnnotations {
    /// 型インターン表: index → `InferredType`（重複排除・per-module）。
    intern: Vec<InferredType>,
    /// 解決型テーブル: node_id → `TypeId`。値の型が `Any`/`Protocol`/`Unresolved` なら「動的」を意味する。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    resolved: HashMap<u32, TypeId>,
    /// 検査指示テーブル: node_id → `Directive`。載っていない node は `Directive::None` 相当。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    directives: HashMap<u32, Directive>,
    /// Call 構造化表: node_id → `CallInfo`（呼び先シンボル参照＋引数注釈）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    calls: HashMap<u32, CallInfo>,
    /// 二項演算のオペランド種別表: node_id → `BinOperandKind`（両オペランド同一プリミティブのときのみ）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    binop_kind: HashMap<u32, BinOperandKind>,
    /// 型特化できなかった二項演算の内訳（診断用・#16 段階 D）。
    #[cfg_attr(feature = "native", serde(skip))]
    binop_miss: BinopMissStats,
    /// `Unresolved` オペランドを生んだ式の種類別件数（診断用・#16 段階 D）。
    #[cfg_attr(feature = "native", serde(skip))]
    unresolved_sources: HashMap<&'static str, usize>,
    /// **Arrow ソースで `class` 宣言された**クラス名（#27-a）。
    ///
    /// 実行時表現が `Value::Instance` だと断定してよい型名の集合。外部言語スタブ由来の
    /// クラス（`import[cs-dll]` 等）は**含まない** — それらは `Value::CsObject` などになる。
    /// `InferredType::NamedInstance(名前)` は両方を同じ形で表すので、
    /// **`NamedInstance` だけを根拠に `Value::Instance` 前提の最適化へ落としてはいけない**
    /// （#15e の「注釈は最適化ヒントであって意味論の根拠ではない」の具体例）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    arrow_classes: std::collections::HashSet<String>,
    /// インスタンスが CPython のオブジェクトになるクラスの名前（`import[py]` のモジュールのクラス・full_compile_plan.md 5-4）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    cpython_classes: std::collections::HashSet<String>,
    /// 条件まで照らした protocol の表。依存型を使わないプログラムでは空
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::shared"))]
    pub(crate) conforming: std::sync::Arc<Conforming>,
    /// **CPython のオブジェクトから読む値の宣言の型**（pandas_import_plan.md の 2-12）: node_id → 型。`py_list` / `py_dict` の添字
    /// （`pl[i]` の node）と、`py_list` などを回す `for` / 内包の反復する式（`for x in pl` の `pl` の node）に、読んだ要素の型を
    /// 載せる。実行時は読むたびに照合する（Python が後で別の型の要素を入れうる・共有されるので）。
    /// ⚠ 検査指示（`directives`）とは別の表: 1 つの node が「自分の値」（添字）と「回したときの要素」（反復する式）の両方を
    ///   持ちうる（`for x in grid[0]`）。⚠ 載っていない node は照合しない（合成 AST・注釈の無い経路は今までどおり）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    py_reads: HashMap<u32, TypeId>,
    /// `py_reads` の反復の側（`for x in pl` の `pl` の node → 要素の型）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    py_iters: HashMap<u32, TypeId>,
    /// **不変と証明できた経路**の式（呼び出しのレシーバ・引数・copy_alloc_speed_plan.md 3-1・D-4 / D-10）。
    /// `let` が根の名前・属性・添字の経路で、全部の段を Arrow のクラスのフィールドか組み込みのコンテナの要素と
    /// 解決できたもの。VM のコンパイラと生成コードは、ここに載っている式を `let self` / `let` 仮引数へ渡すとき
    /// 複製しない（`let` の値は誰からも書き換わらないので、共有しても観測できない）。
    /// ⚠ **載っていない式は今までどおり複製する**（合成した AST・未採番は遅いが正しい側へ倒れる）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    immutable_paths: std::collections::HashSet<u32>,
    /// フィールドかクラスの属性に入れた関数の値を呼ぶ `h.f(..)` の `h.f`（Attr の node_id）。メソッドの呼び出しは載らない。入れた関数が C の
    /// 関数なら、書き込みポインタの引数の値を変数へ戻す（`llvm_codegen/forms.rs`・open_bugs.md の #169）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    held_calls: std::collections::HashSet<u32>,
    /// 呼び先の型が `function` / `Any` / `type` とだけ分かる呼び出し（Call の node_id）。引数の型は、呼ぶときに照らす
    /// （`interpreter/functions/arg_types.rs`・open_bugs.md の #200）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    untyped_calls: std::collections::HashSet<u32>,
    /// 呼び出しごとの「**レシーバ・ほかの引数と重ならない引数**」のフラグ（Call の node_id → bit i = 位置引数 i・
    /// copy_alloc_speed_plan.md 4-6）。同じ変数を根にした属性だけの経路で、途中で別のフィールドへ分かれるもの
    /// （`self.pos.mix(self.vel)` の `self.vel`）。呼ばれた関数が自分の `mut` 仮引数だけを書き換えるなら、
    /// こういう引数は `let` 仮引数で受けても複製しなくてよい。⚠ 載っていない呼び出しは今までどおり複製する。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    disjoint_args: HashMap<u32, u32>,
    /// 呼び出しで省いた仮引数の既定値を、呼ぶ側に焼き入れる値（Call の node_id → 省いた仮引数の順の値・call_speed_plan.md 5-1）。
    /// 呼び先が 1 つに決まる最上位の `fn`（多重定義・テンプレートでない）で、引数が位置引数だけで、省いた仮引数の既定値が全部
    /// 数・真偽値の文字どおりの値のときだけ載る。⚠ 呼ぶたびに既定値を評価しても値は同じなので、結果は省いたときと同じ。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    baked_defaults: HashMap<u32, Vec<crate::ast::ConstLit>>,
    /// 束縛で何もしない呼び出し（Call の node_id・call_speed_plan.md 5-4）: 呼び先が静的に決まり、どの引数も数・真偽値・文字列で、
    /// 仮引数の型と同じ（`float` の仮引数への `int` の昇格も無い）。コピー（`let` / `mut`）・キャスト・Python のオブジェクトの確かめが要らない。
    /// ⚠ 実行時はこれを信じて引数の走査と束縛のループを飛ばす（debug ビルドは今までの確かめと突き合わせる・利用者の決定 2026-11-29）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    trivial_binds: std::collections::HashSet<u32>,
    /// **`new_type` の値を基の型の値として入れる式**（object_memory_plan.md D-17・2-9）: 基の型（か、連鎖の途中の祖先）を期待する所
    /// （変数・仮引数・戻り値・フィールド・容器の要素）に書いた、利用者の `new_type`（`Meter`）の式 → 祖先までの段数。
    /// `new_type` は値の部分の配列が基の型と同じサブクラスなので、そこには値の部分を入れ、親の型の値として読む。
    /// 段数 `0` は根の組み込みの型（`float` / `int` / `str` / `list[int]` …）の値（包みの `value` を取り出す）、`n` > 0 は
    /// `n` 段上のクラス（連鎖の途中の `new_type` か、根のクラス）のインスタンスとして入れる（同じフィールドで作り直す）。
    /// ⚠ フラグは入れる所の静的な型で付ける（配列の種類では決めない: `list[Any]` へ写した直後の `list` も数の配列のことがあり、
    /// そこへ入れる `Meter` は `Meter` のまま残す）。VM は `Op::NewTypeValue`、ツリーウォークは評価の後で
    /// [`crate::interpreter::Interpreter::new_type_value`] を呼ぶ。生成コードは
    /// 同じ処理を値の形のコールバックで呼ぶ（`llvm_codegen/forms.rs`）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    as_base: HashMap<u32, u8>,
    /// **型が静的に分からず、実行時に `new_type` の値かもしれない式**（open_bugs.md #44・2026-12-26 の利用者の決定「元の型の変数に代入した
    /// 場合、自動でアップキャストする」）: 親の型を期待する所に置いた式 → そこへ入れると親の型の値に替わる `new_type` の一覧
    /// （[`base_steps_text`]）。`as_base` と違い、値が一覧の `new_type` でなければそのまま通す。
    /// VM は `Op::NewTypeAsBase`、ツリーウォークと生成コード（`FORM_MAYBE_BASE`）は
    /// [`crate::interpreter::Interpreter::new_type_as_base`] を呼ぶ。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    maybe_base: HashMap<u32, String>,
    /// **`uint` の値を `int` にしてから使う式**（open_bugs.md #1・2026-12-13 の利用者の決定「uint は暗黙に int へキャストでき、
    /// キャストを AST に焼き入れる」）: `int` を期待する所（変数・仮引数・戻り値・フィールド・容器の要素）に置いた `uint` の式と、
    /// 算術・順序比較・`in` の `uint` の被演算子。実行時は評価した後で `Value::UInt` を `Value::Int` にする（`i64` に収まらなければ
    /// `OverflowError`・[`crate::interpreter::Interpreter::uint_to_int`]）。VM は `Op::UIntToInt`、生成コードは値の形の
    /// コールバック（`llvm_codegen/forms.rs`）。⚠ `==` / `!=` の被演算子には付けない（実行時の昇格ラティスが `uint` と `int` を数として比べる）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    uint_to_int: std::collections::HashSet<u32>,
    /// `__cast__[T]` を持つクラスの名前（基の trait のものを含む）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    cast_classes: std::collections::HashSet<String>,
    /// 利用者の `new_type` の名前（[`Self::may_be_new_type`]・open_bugs.md #44）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    new_types: std::collections::HashSet<String>,
    /// **`__cast__[T]` で変えてから渡す引数の式**（open_bugs.md #65 / #66・2026-12-23）: `T` の `let` 仮引数へ渡す、`T` でなく `__cast__[T]` を
    /// 持つクラスのインスタンスの式 → 呼ぶメソッドの名前（`__cast__[int]`・クラスの宣言に書いた綴り）。評価した後でそのメソッドを呼ぶので、
    /// 呼び先が受けるのはもう `T` の値（オーバーロードの選択・コンパイル済みの関数の束縛も普通の引数と同じ）。生成コードは、この式を
    /// メソッドの呼び出しに書き換える（`llvm_codegen/forms.rs` の `marks`）。
    /// ⚠ 型検査が型を決められない引数（`Any`）は載らない。実行時の束縛が見る（`Interpreter::exec_fn_bound`・`bind_native_args`）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    arg_casts: HashMap<u32, String>,
    /// **具体化した組み込み関数を呼ぶ名前**（Ident の node_id → 具体化の名前・open_bugs.md の #201）: 結果の型が `float` の `sum` は `sum[float]`。
    /// 型検査の後で名前を書き直す（`crate::builtin_instances`）。
    #[cfg_attr(feature = "native", serde(skip))]
    builtin_instances: HashMap<u32, &'static str>,
    /// 名前つき引数の呼び出しの、仮引数の順の配列（Call の node_id → 仮引数ごとに渡すもの・call_speed_plan.md 7-1）と、
    /// レイアウトを決めたときの仮引数の名前（debug ビルドの突き合わせ用）。呼び先が静的に 1 つに決まり（[`Self::baked_defaults`] と同じ
    /// 条件）、名前つき引数が 1 つ以上あり、省いた仮引数の既定値が全部文字どおりの値で、並べ直しても引数の式を評価する順が
    /// 変わらない（動かしてよいのは文字どおりの値と、名前の読みどうしだけ）ときに載る。
    /// ⚠ VM のコンパイラはこれを信じて位置引数の呼び出しを出す（利用者の決定 2026-12-04・5-4 と同じ扱い）。debug ビルドは、
    ///   実際に呼んだ関数の仮引数の名前と突き合わせて止まる（`Interpreter::vm_enter_fn_owned`）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
    arg_orders: HashMap<u32, (Vec<crate::ast::ArgSource>, Vec<String>)>,
    /// 絞り込んだ `Result` の読み（Ident の node_id → `Ok` の側か）。依存型の検査は型検査とは別の構文木を歩くので、ノードのフラグ
    /// （[`crate::ast::Expr::result_inner`]）の代わりにここを見る。依存型を使うプログラムのときだけ `Some`。
    #[cfg_attr(feature = "native", serde(skip))]
    result_reads: Option<HashMap<u32, bool>>,
}

/// `maybe_base` の一覧の、`new_type` ごとの区切り。
const BASE_SEP: char = '\u{1f}';

/// `new_type` の名前（`geo.Km` のように型検査が使う名前）と、祖先までの段数（`None` は `mut` 仮引数: 呼び出し元と共有する値を替えられない
/// ので実行時のエラー）の組を、1 つの文字列にする。例: `[("Meter", Some(0)), ("Km", None)]` は `Meter=0` と `Km=!` をつないだもの。
pub fn base_steps_text(steps: &[(&str, Option<u8>)]) -> String {
    let item = |(name, s): &(&str, Option<u8>)| s.map_or_else(|| format!("{name}=!"), |s| format!("{name}={s}"));
    steps.iter().map(item).collect::<Vec<_>>().join(&BASE_SEP.to_string())
}

/// [`base_steps_text`] の一覧に、名前が `is_it` に合う `new_type` があれば、その段数（内側の `None` は `mut` 仮引数）。
pub fn base_steps_in(text: &str, is_it: impl Fn(&str) -> bool) -> Option<Option<u8>> {
    let steps = text.split(BASE_SEP).find_map(|item| item.rsplit_once('=').filter(|(n, _)| is_it(n)))?.1;
    Some(steps.parse().ok())
}

/// `binop_kind` が付かなかった二項演算の理由別件数（診断用）。
/// 「型検査の解像度が律速」という仮説を数字で確かめ、どこを直すと効くかを決めるために使う。
#[derive(Debug, Default, Clone, Copy)]
pub struct BinopMissStats {
    /// 両オペランドとも `Unresolved`（推論そのものが届いていない）。
    pub both_unresolved: usize,
    /// 片方だけ `Unresolved`。
    pub one_unresolved: usize,
    /// どちらも解決済みだが同一プリミティブではない（int×float 混在・str 連結など）。
    pub resolved_but_mixed: usize,
}

// 段階(a): reader（type_of/resolved/directive/intern_len）はテストで消費。段階(b)/(c) で
// ランタイム/codegen が消費する。intern/set_* は型検査（infer_mustbe）で既に使用中。
#[allow(dead_code)]
impl AstAnnotations {
    /// 絞り込んだ `Result` の読みを控える（依存型の検査をするとき）。
    pub(super) fn track_result_reads(&mut self) {
        self.result_reads = Some(HashMap::new());
    }

    pub(super) fn note_result_read(&mut self, node_id: u32, ok: bool) {
        if let Some(m) = self.result_reads.as_mut().filter(|_| node_id != 0) {
            m.insert(node_id, ok);
        }
    }

    pub(super) fn result_read(&self, node_id: u32) -> Option<bool> {
        self.result_reads.as_ref()?.get(&node_id).copied()
    }

    /// 型を型インターン表へ登録して `TypeId` を返す（重複は既存 index を再利用）。
    pub fn intern(&mut self, ty: InferredType) -> TypeId {
        if let Some(i) = self.intern.iter().position(|t| *t == ty) {
            return TypeId(i as u32);
        }
        let id = self.intern.len() as u32;
        self.intern.push(ty);
        TypeId(id)
    }

    /// `nodes` にある式の注釈だけを残し、型の表も、残した注釈が指すものだけに詰める（単独で動くプログラムの写し・full_compile_plan.md 6-6）。
    /// 型の名前の集合（`arrow_classes` など）は変えない。
    #[cfg(feature = "native")]
    pub fn retain_nodes(&mut self, nodes: &std::collections::HashSet<u32>) {
        // ⚠ 全部の表を書き並べる（表を足したら、番号で引くものか・型を指すものかをここで決める）
        let AstAnnotations {
            intern,
            resolved,
            directives,
            calls,
            binop_kind,
            binop_miss: _,
            unresolved_sources: _,
            arrow_classes: _,
            cpython_classes: _,
            py_reads,
            py_iters,
            immutable_paths,
            held_calls,
            untyped_calls,
            disjoint_args,
            baked_defaults,
            trivial_binds,
            as_base,
            maybe_base,
            uint_to_int,
            cast_classes: _,
            new_types: _,
            arg_casts,
            builtin_instances,
            arg_orders,
            conforming: _,
            result_reads: _,
        } = self;
        resolved.retain(|id, _| nodes.contains(id));
        directives.retain(|id, _| nodes.contains(id));
        calls.retain(|id, _| nodes.contains(id));
        binop_kind.retain(|id, _| nodes.contains(id));
        py_reads.retain(|id, _| nodes.contains(id));
        py_iters.retain(|id, _| nodes.contains(id));
        immutable_paths.retain(|id| nodes.contains(id));
        held_calls.retain(|id| nodes.contains(id));
        untyped_calls.retain(|id| nodes.contains(id));
        disjoint_args.retain(|id, _| nodes.contains(id));
        baked_defaults.retain(|id, _| nodes.contains(id));
        trivial_binds.retain(|id| nodes.contains(id));
        as_base.retain(|id, _| nodes.contains(id));
        maybe_base.retain(|id, _| nodes.contains(id));
        uint_to_int.retain(|id| nodes.contains(id));
        arg_casts.retain(|id, _| nodes.contains(id));
        builtin_instances.retain(|id, _| nodes.contains(id));
        arg_orders.retain(|id, _| nodes.contains(id));

        let mut ids: Vec<&mut TypeId> = Vec::new();
        ids.extend(resolved.values_mut().chain(py_reads.values_mut()).chain(py_iters.values_mut()));
        let args = calls.values_mut().flat_map(|c| &mut c.args);
        let mut checks: Vec<&mut Directive> = directives.values_mut().collect();
        for arg in args {
            ids.push(&mut arg.ty);
            checks.push(&mut arg.directive);
        }
        ids.extend(checks.into_iter().filter_map(|d| match d {
            Directive::None => None,
            Directive::CheckBefore(t) => Some(t),
        }));
        // 番号の順は保つ（表を回す順はプロセスごとに違う。同じプログラムの写しは同じバイト列になる）
        let used: std::collections::BTreeSet<u32> = ids.iter().map(|t| t.0).collect();
        let place: HashMap<u32, u32> = used.iter().zip(0..).map(|(&old, new)| (old, new)).collect();
        *intern = used.iter().map(|&i| intern[i as usize].clone()).collect();
        for t in ids {
            t.0 = place[&t.0];
        }
    }

    /// 表の型の、入口のファイルの型の登録名（`__entry__.Tag`・open_bugs.md の #101）を、書いた名前（`Tag`）にする。検査が全部終わってから
    /// 呼ぶ: 型を消費する側（VM・コンパイル）は、入口のファイルのクラスを書いた名前で引く。
    pub(crate) fn with_written_entry_names(mut self) -> Self {
        let shown = |name: &mut String| {
            if let std::borrow::Cow::Owned(written) = crate::module_path::shown_type(name) {
                *name = written;
            }
        };
        self.intern.iter_mut().for_each(|t| t.for_each_name_mut(&mut { shown }));
        self.calls.values_mut().filter_map(|c| c.callee.as_mut()).for_each(shown);
        for names in [&mut self.arrow_classes, &mut self.cpython_classes, &mut self.cast_classes] {
            *names = std::mem::take(names).into_iter().map(|mut n| { shown(&mut n); n }).collect();
        }
        self
    }

    /// `TypeId` から `InferredType` を引く。
    pub fn type_of(&self, id: TypeId) -> Option<&InferredType> {
        self.intern.get(id.0 as usize)
    }

    /// node の解決型を記録する（node_id==0＝未採番は無視）。
    pub fn set_resolved(&mut self, node_id: u32, ty: InferredType) {
        if node_id == 0 {
            return;
        }
        let tid = self.intern(ty);
        self.resolved.insert(node_id, tid);
    }

    /// node の検査指示を記録する（node_id==0 は無視）。
    pub fn set_directive(&mut self, node_id: u32, dir: Directive) {
        if node_id == 0 {
            return;
        }
        self.directives.insert(node_id, dir);
    }

    /// node の解決型（`TypeId`）を引く。
    pub fn resolved(&self, node_id: u32) -> Option<TypeId> {
        self.resolved.get(&node_id).copied()
    }

    /// node の解決型を `InferredType` で引く（`resolved`＋`type_of` の合成・消費側の利便用）。
    pub fn resolved_type(&self, node_id: u32) -> Option<&InferredType> {
        self.resolved(node_id).and_then(|tid| self.type_of(tid))
    }

    /// node の検査指示を引く（未登録は `Directive::None`）。
    pub fn directive(&self, node_id: u32) -> Directive {
        self.directives.get(&node_id).cloned().unwrap_or(Directive::None)
    }

    /// CPython のオブジェクトから読む値の宣言の型を記録する（`py_reads`・node_id==0 は無視・2-12）。
    pub fn set_py_read(&mut self, node_id: u32, ty: InferredType) {
        if node_id == 0 {
            return;
        }
        let tid = self.intern(ty);
        self.py_reads.insert(node_id, tid);
    }

    /// CPython のオブジェクトから読む値の宣言の型（`py_reads`）。
    pub fn py_read(&self, node_id: u32) -> Option<&InferredType> {
        self.py_reads.get(&node_id).and_then(|tid| self.type_of(*tid))
    }

    /// CPython のオブジェクトを回したときの要素の宣言の型を記録する（`py_iters`・node_id==0 は無視・2-12）。
    pub fn set_py_iter(&mut self, node_id: u32, ty: InferredType) {
        if node_id == 0 {
            return;
        }
        let tid = self.intern(ty);
        self.py_iters.insert(node_id, tid);
    }

    /// CPython のオブジェクトを回したときの要素の宣言の型（`py_iters`）。
    pub fn py_iter(&self, node_id: u32) -> Option<&InferredType> {
        self.py_iters.get(&node_id).and_then(|tid| self.type_of(*tid))
    }

    /// node の Call 構造化注釈を記録する（node_id==0 は無視）。
    pub fn set_call(&mut self, node_id: u32, info: CallInfo) {
        if node_id == 0 {
            return;
        }
        self.calls.insert(node_id, info);
    }

    /// node の Call 構造化注釈を引く。
    pub fn call_info(&self, node_id: u32) -> Option<&CallInfo> {
        self.calls.get(&node_id)
    }

    /// 呼び出しの「重ならない引数」のフラグを記録する（node_id==0・フラグが 0 なら載せない・4-6）。
    pub fn set_disjoint_args(&mut self, node_id: u32, mask: u32) {
        if node_id != 0 && mask != 0 {
            self.disjoint_args.insert(node_id, mask);
        }
    }

    /// 呼び出しで省いた既定値を焼き入れる値を記録する（node_id==0 は無視・call_speed_plan.md 5-1）。
    pub fn set_baked_defaults(&mut self, node_id: u32, values: Vec<crate::ast::ConstLit>) {
        if node_id != 0 && !values.is_empty() {
            self.baked_defaults.insert(node_id, values);
        }
    }

    /// 束縛で何もしない呼び出しを記録する（[`Self::is_trivial_bind`]・node_id==0 は無視）。
    pub fn set_trivial_bind(&mut self, node_id: u32) {
        if node_id != 0 {
            self.trivial_binds.insert(node_id);
        }
    }

    /// 束縛で何もしない呼び出しか（`trivial_binds`・call_speed_plan.md 5-4）。
    pub fn is_trivial_bind(&self, node_id: u32) -> bool {
        node_id != 0 && self.trivial_binds.contains(&node_id)
    }

    /// `new_type` の値を基の型の値として入れる式を記録する（[`Self::as_base_steps`]・node_id==0 は無視）。`steps` は祖先までの段数
    /// （`0` は根の組み込みの型の値）。
    pub fn set_as_base(&mut self, node_id: u32, steps: u8) {
        if node_id != 0 {
            self.as_base.insert(node_id, steps);
        }
    }

    /// `new_type` の値を基の型の値として入れる式か（`as_base`・2-9）。
    pub fn is_as_base(&self, node_id: u32) -> bool {
        node_id != 0 && !self.as_base.is_empty() && self.as_base.contains_key(&node_id)
    }

    /// `new_type` の値を基の型の値として入れる式の、祖先までの段数（`as_base`・2-9）。フラグが無ければ `None`。
    pub fn as_base_steps(&self, node_id: u32) -> Option<u8> {
        if node_id == 0 || self.as_base.is_empty() {
            return None;
        }
        self.as_base.get(&node_id).copied()
    }

    /// `new_type` の値を基の型の値として入れる式が 1 つでもあるか（無ければ引かずに済ませる）。
    pub fn has_as_base(&self) -> bool {
        !self.as_base.is_empty()
    }

    /// 実行時に `new_type` の値かもしれない式を記録する（[`Self::maybe_base`]・node_id==0 は無視）。`text` は [`base_steps_text`]。
    pub fn set_maybe_base(&mut self, node_id: u32, text: String) {
        if node_id != 0 {
            self.maybe_base.insert(node_id, text);
        }
    }

    /// [`Self::set_maybe_base`] の記録を消す（型テスト `x is T` の `x`・絞り込みを外してループの本体を検査し直すとき）。
    pub fn clear_maybe_base(&mut self, node_id: u32) {
        self.maybe_base.remove(&node_id);
    }

    /// 親の型を期待する所に置いた、実行時に `new_type` の値かもしれない式なら、替える `new_type` の一覧（`maybe_base`・open_bugs.md #44）。
    pub fn maybe_base(&self, node_id: u32) -> Option<&str> {
        if node_id == 0 || self.maybe_base.is_empty() {
            return None;
        }
        self.maybe_base.get(&node_id).map(String::as_str)
    }

    /// `__cast__[T]` を持つクラスの名前を記録する（[`Self::has_cast_methods`]）。
    pub fn set_cast_classes(&mut self, classes: std::collections::HashSet<String>) {
        self.cast_classes = classes;
    }

    /// 利用者の `new_type` の名前を記録する（[`Self::may_be_new_type`]）。
    pub fn set_new_types(&mut self, names: std::collections::HashSet<String>) {
        self.new_types = names;
    }

    /// 型検査の型が `t`（`None` は分からない）の値が、利用者の `new_type` の値でありうるか。仮引数の型が静的に分からない関数の値へ渡すと、
    /// 束縛が親の型の値に替えうる（`Interpreter::cast_for_param`）。`new_type` の無いプログラムではいつも偽。
    pub fn may_be_new_type(&self, t: Option<&InferredType>) -> bool {
        !self.new_types.is_empty()
            && match t {
                None | Some(InferredType::Any | InferredType::Unresolved) => true,
                Some(InferredType::NamedInstance(c)) => self.new_types.contains(c),
                Some(InferredType::Union(ts)) => ts.iter().any(|t| self.may_be_new_type(Some(t))),
                // ほかの型の値は `new_type` の値ではない
                Some(_) => false,
            }
    }

    /// クラス `class` が `__cast__[T]` を持つか。`let` の仮引数へ渡すと変換が起きうるので、生成コードの判定（`llvm_codegen/vm_only.rs`）が使う
    /// （full_compile_plan.md 2-2）。
    pub fn has_cast_methods(&self, class: &str) -> bool {
        self.cast_classes.contains(class)
    }

    /// `uint` の値を `int` にしてから使う式を記録する（[`Self::is_uint_to_int`]・node_id==0 は無視・open_bugs.md #1）。
    pub fn set_uint_to_int(&mut self, node_id: u32) {
        if node_id != 0 {
            self.uint_to_int.insert(node_id);
        }
    }

    /// `uint` の値を `int` にしてから使う式か（open_bugs.md #1）。
    pub fn is_uint_to_int(&self, node_id: u32) -> bool {
        node_id != 0 && !self.uint_to_int.is_empty() && self.uint_to_int.contains(&node_id)
    }

    /// 組み込み関数の名前 `node_id` が指す具体化を記録する（`None` は、具体化しない・node_id==0 は無視）。同じ式を何度も調べるときは後の答えが残る。
    pub fn set_builtin_instance(&mut self, node_id: u32, instance: Option<&'static str>) {
        match instance {
            Some(name) if node_id != 0 => {
                self.builtin_instances.insert(node_id, name);
            }
            _ => {
                self.builtin_instances.remove(&node_id);
            }
        }
    }

    /// 組み込み関数の具体化を指す名前（Ident の node_id → 具体化の名前）。
    pub(crate) fn builtin_instances(&self) -> &HashMap<u32, &'static str> {
        &self.builtin_instances
    }

    /// `__cast__[T]` で変えてから渡す引数の式と、呼ぶメソッドの名前を記録する（[`Self::arg_cast`]・node_id==0 は無視）。
    pub fn set_arg_cast(&mut self, node_id: u32, method: String) {
        if node_id != 0 {
            self.arg_casts.insert(node_id, method);
        }
    }

    /// `__cast__[T]` で変えてから渡す引数の式なら、呼ぶメソッドの名前（`arg_casts`・open_bugs.md #65 / #66）。
    pub fn arg_cast(&self, node_id: u32) -> Option<&str> {
        if node_id == 0 || self.arg_casts.is_empty() {
            return None;
        }
        self.arg_casts.get(&node_id).map(String::as_str)
    }

    /// 読んだ値をそのまま使わない式か（`new_type` の値の部分を取り出す `as_base`・`uint` を `int` にする `uint_to_int`・`__cast__` を呼ぶ
    /// `arg_casts`・`new_type` かもしれない値を見る `maybe_base`）。VM のコンパイラは、こういう式をスロットを直接読む近道に載せず `compile_expr` を通す。
    pub fn converts_value(&self, node_id: u32) -> bool {
        self.is_as_base(node_id) || self.is_uint_to_int(node_id) || self.arg_cast(node_id).is_some() || self.maybe_base(node_id).is_some()
    }

    /// 呼び出しで省いた既定値を焼き入れる値（[`Self::set_baked_defaults`]）。載っていなければ `None`。
    pub fn baked_defaults(&self, node_id: u32) -> Option<&[crate::ast::ConstLit]> {
        self.baked_defaults.get(&node_id).map(|v| v.as_slice())
    }

    /// 名前つき引数の呼び出しの、仮引数の順の配列を記録する（[`Self::arg_order`]・node_id==0 は無視・call_speed_plan.md 7-1）。
    pub fn set_arg_order(&mut self, node_id: u32, order: Vec<crate::ast::ArgSource>, param_names: Vec<String>) {
        if node_id != 0 && !order.is_empty() {
            self.arg_orders.insert(node_id, (order, param_names));
        }
    }

    /// 名前つき引数の呼び出しの、仮引数の順の配列（[`Self::set_arg_order`]）と、決めたときの仮引数の名前。載っていなければ `None`。
    pub fn arg_order(&self, node_id: u32) -> Option<(&[crate::ast::ArgSource], &[String])> {
        if node_id == 0 {
            return None;
        }
        self.arg_orders.get(&node_id).map(|(o, n)| (o.as_slice(), n.as_slice()))
    }

    /// 呼び出しの「重ならない引数」のフラグ（bit i = 位置引数 i）。載っていなければ 0（どれも重なりうる）。
    pub fn disjoint_args(&self, node_id: u32) -> u32 {
        if node_id == 0 {
            return 0;
        }
        self.disjoint_args.get(&node_id).copied().unwrap_or(0)
    }

    /// `h.f(..)` の `h.f` を、フィールド・クラスの属性に入れた関数の値の呼び出しとして記録する（node_id==0 は無視・open_bugs.md の #169）。
    pub fn set_held_call(&mut self, node_id: u32) {
        if node_id != 0 {
            self.held_calls.insert(node_id);
        }
    }

    /// フィールド・クラスの属性に入れた関数の値の呼び出しの、呼び先の式か。
    pub fn is_held_call(&self, node_id: u32) -> bool {
        node_id != 0 && self.held_calls.contains(&node_id)
    }

    /// 引数の型を呼ぶときに照らす呼び出しとして記録する（node_id==0 は無視・open_bugs.md の #200）。
    pub fn set_untyped_call(&mut self, node_id: u32) {
        if node_id != 0 {
            self.untyped_calls.insert(node_id);
        }
    }

    /// 引数の型を呼ぶときに照らす呼び出しか。
    pub fn is_untyped_call(&self, node_id: u32) -> bool {
        node_id != 0 && self.untyped_calls.contains(&node_id)
    }

    /// 式を「不変と証明できた経路」として記録する（node_id==0 は無視・3-1）。
    pub fn set_immutable_path(&mut self, node_id: u32) {
        if node_id != 0 {
            self.immutable_paths.insert(node_id);
        }
    }

    /// 式が「不変と証明できた経路」か（未採番・載っていない式は `false` ＝ 複製する側）。
    pub fn is_immutable_path(&self, node_id: u32) -> bool {
        node_id != 0 && self.immutable_paths.contains(&node_id)
    }

    /// 二項演算のオペランド種別を記録する（node_id==0 は無視）。
    pub fn set_binop_kind(&mut self, node_id: u32, kind: BinOperandKind) {
        if node_id == 0 {
            return;
        }
        self.binop_kind.insert(node_id, kind);
    }

    /// 二項演算のオペランド種別を引く（未登録＝両プリミティブ確定でない）。
    /// **Arrow ソース由来のクラス名か**（#27-a）。true のときだけ、その型の値は
    /// 実行時 `Value::Instance` だと仮定してよい。
    pub fn is_arrow_class(&self, name: &str) -> bool {
        self.arrow_classes.contains(name)
    }

    /// Arrow ソース由来クラス名の集合を設定する（型検査のレジストリから 1 回だけ渡す）。
    pub fn set_arrow_classes(&mut self, names: std::collections::HashSet<String>) {
        self.arrow_classes = names;
    }

    /// インスタンスが CPython のオブジェクトになるクラスの名前の集合を設定する（型検査のレジストリから 1 回だけ渡す）。
    pub fn set_cpython_classes(&mut self, names: std::collections::HashSet<String>) {
        self.cpython_classes = names;
    }

    /// 型 `ty` の値が必ず Python のオブジェクトか（`import[py]` のモジュール・クラス・インスタンス・`py_list` など）。
    pub fn is_python_type(&self, ty: &InferredType) -> bool {
        match ty {
            InferredType::PyNamespace(_) | InferredType::PyList(_) | InferredType::PyDict(..) | InferredType::PySet(_) => true,
            InferredType::NamedInstance(n) | InferredType::GenericInstance { name: n, .. } => self.cpython_classes.contains(n),
            InferredType::TypeValOf(inner) => self.is_python_type(inner),
            _ => false,
        }
    }

    pub fn binop_kind(&self, node_id: u32) -> Option<BinOperandKind> {
        self.binop_kind.get(&node_id).copied()
    }

    /// 型特化できなかった二項演算を理由別に数える（診断用・#16 段階 D）。
    pub fn note_binop_miss(&mut self, left_unresolved: bool, right_unresolved: bool) {
        match (left_unresolved, right_unresolved) {
            (true, true) => self.binop_miss.both_unresolved += 1,
            (true, false) | (false, true) => self.binop_miss.one_unresolved += 1,
            (false, false) => self.binop_miss.resolved_but_mixed += 1,
        }
    }

    /// 型特化できなかった二項演算の内訳（診断用）。
    pub fn binop_miss(&self) -> BinopMissStats {
        self.binop_miss
    }

    /// 型特化できた二項演算の件数（診断用）。
    ///
    /// ⚠ **`binop_miss` とは母集団が違う**。ここは `Expr::BinOp` に加えて
    /// `Stmt::CompoundAssign`（#2b）も数えるが、`binop_miss` は `Expr::BinOp` の失敗しか
    /// 数えない（複合代入は失敗理由を分類できる情報を持たない）。
    /// `specialized / (specialized + miss)` を成功率として読まないこと。
    pub fn binop_kind_len(&self) -> usize {
        self.binop_kind.len()
    }

    /// `Unresolved` オペランドを生んだ式の種類を数える（診断用・#16 段階 D）。
    pub fn note_unresolved_source(&mut self, kind: &'static str) {
        *self.unresolved_sources.entry(kind).or_insert(0) += 1;
    }

    /// `Unresolved` の発生源を件数の多い順に返す（診断用）。
    pub fn unresolved_sources(&self) -> Vec<(&'static str, usize)> {
        let mut v: Vec<(&'static str, usize)> =
            self.unresolved_sources.iter().map(|(k, n)| (*k, *n)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }

    /// 型インターン表の長さ（テスト・デバッグ用）。
    pub fn intern_len(&self) -> usize {
        self.intern.len()
    }

    /// 解決型テーブルの登録件数（テスト・デバッグ用）。
    pub fn resolved_len(&self) -> usize {
        self.resolved.len()
    }

    /// Call 注釈の総数と、そのうち引数に `CheckBefore` が付いた引数の総数（テスト・デバッグ用）。
    /// 「境界検査がどれだけ生成されているか」を測るために使う（#16 段階(b)(ii) の診断）。
    pub fn call_check_stats(&self) -> (usize, usize) {
        let calls = self.calls.len();
        let checked_args = self
            .calls
            .values()
            .flat_map(|c| c.args.iter())
            .filter(|a| matches!(a.directive, Directive::CheckBefore(_)))
            .count();
        (calls, checked_args)
    }
}

/// 名前を根にした属性だけの経路（`a.b.c` → (`a`, [`b`, `c`])）。添字・呼び出しを含めば `None`。
pub fn attr_path(e: &crate::ast::Expr) -> Option<(&str, Vec<&str>)> {
    use crate::ast::Expr;
    match e {
        Expr::Ident { name, .. } => Some((name.as_str(), Vec::new())),
        Expr::Attr { object, attr, .. } => {
            let (root, mut path) = attr_path(object)?;
            path.push(attr.as_str());
            Some((root, path))
        }
        _ => None,
    }
}

/// `arg` が、`others`（レシーバとほかの引数）のどれとも**重ならない**と言えるか（copy_alloc_speed_plan.md 4-6・
/// 型検査と生成コードが共有する**唯一の規則**）。言えるのは、`arg` と相手が同じ変数を根にした属性だけの経路で、
/// 途中で別のフィールドへ分かれるとき（`self.pos` と `self.vel`。格納のたびに複製するので、別のフィールドの中身は
/// 共有しない）。相手が書き換えられない値（`is_immutable`）なら見なくてよい。それ以外（別の変数・添字・呼び出しの
/// 結果・片方がもう片方の中）は「重なりうる」。⚠ 迷ったら `false`（複製する側）。
pub fn arg_is_disjoint(
    arg: &crate::ast::Expr,
    others: &[&crate::ast::Expr],
    is_immutable: &mut dyn FnMut(&crate::ast::Expr) -> bool,
) -> bool {
    let Some(a) = attr_path(arg) else { return false };
    others.iter().all(|o| {
        if is_immutable(o) {
            return true;
        }
        match attr_path(o) {
            Some(b) => a.0 == b.0 && a.1.iter().zip(b.1.iter()).any(|(x, y)| x != y),
            None => false,
        }
    })
}
