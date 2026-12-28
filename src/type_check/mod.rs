mod types;
mod errors;
mod diagnostics;
mod state;
mod registry;
mod members;
mod scope;
mod temp_writes;
mod stmt;
mod infer;
mod type_utils;
mod call_check;
mod binop;
mod binop_types;
mod type_subst;
pub(crate) mod builtin_method_types;
mod decorator;
// 同じブロックの同名の `fn` が実引数で見分けられるか（known_bugs.md #67）
mod overload_groups;
mod method_instances;
pub(crate) mod names;
pub(crate) mod builtin_members;
pub(crate) mod meta_bodies;
pub(crate) mod meta_members;
// 組み込みの値のメソッドのシグネチャの表（型検査と VS Code 拡張が読む・open_bugs.md #66）
pub mod builtin_method_sigs;
pub mod annotations;
pub mod builtins;
// 制限付き依存型の検査（dependent_types_plan.md）。
pub(crate) mod refine;
/// 型の文字列から値テンプレート `<|..|>` を除く。
pub(crate) use refine::ty::strip_values as without_values;

// 型チェッカの公開 API 面。`FnTypeParam` / `TypeErrorKind` / `TypeWarningKind` は
// bin からは未使用だが frontend_tests が使うため、narrowing しないこと。
#[allow(unused_imports)]
pub use types::{FnTypeParam, InferredType, MetaKind, PtrElem, VarAttr};
// 型注釈に書ける組み込みの型名（VS Code 拡張の補完・`arrow-frontend` の `ar_builtin_types`）
#[allow(unused_imports)]
pub use types::{BuiltinTypeName, BUILTIN_TYPE_NAMES};
#[allow(unused_imports)]
pub use annotations::{
    arg_is_disjoint, ArgAnnotation, AstAnnotations, BinOperandKind, CallInfo, Directive, TypeId,
};
#[allow(unused_imports)]
pub use errors::{
    AnnotationError, CallError, DefinitionError, MutabilityError, OperationError, StaticTypeError, StaticTypeWarning,
    TypeErrorKind, TypeWarningKind,
};
/// 静的な型から `list` / `dict` の要素の配列の種類（object_memory_plan.md D-16・実行時に外から届いた容器にも使う・2-8）
pub(crate) use infer::list_elem_kind;
// 実行時の型の照合（`Interpreter::value_matches_type_ann`・評価コアの `mustbe`）が使う
pub(crate) use types::split_top_level_commas;
use types::VarInfo;
use diagnostics::Diagnostics;
use state::CheckState;
use registry::TypeRegistry;

use std::collections::HashMap;
use crate::ast::Stmt;

/// 型スタブの関数に付いた「今の Arrow からは正しく使えない」フラグ（`FFI_UNSUPPORTED_MARK`）の理由
/// （ffi_value_exchange_plan.md 1-2・2-1）。
/// C/C++ のスタブは文字列のデコレータ（`parser/imports/cpp.rs`）、C# のスタブはメソッドの本体の先頭の文字列
/// （`cs_assembly::stub_gen::mark_unsupported`。C# のスタブはクラスとして実行され、デコレータが適用されるため）。
/// フラグを付ける外部言語の関数・メソッドを、エラーの文で何と呼ぶか（2-1・2-5）。
pub(crate) fn ffi_kind(lang: &str, method: bool) -> &'static str {
    match (lang, method) {
        ("cpp-dll" | "cpp-lib", _) => "C function",
        ("cs-dll" | "cs-proc", _) => "C# method",
        ("rs", false) => "Rust function",
        ("rs", true) => "Rust method",
        (_, false) => "external function",
        (_, true) => "external method",
    }
}

pub(crate) fn ffi_unsupported_reason(st: &Stmt) -> Option<String> {
    use crate::ast::Expr;
    let Stmt::FnDef { decorators, body, .. } = st else { return None };
    let marked = |e: &Expr| match e {
        Expr::Str(s) => s.strip_prefix(crate::cpp_header::FFI_UNSUPPORTED_MARK).map(str::to_string),
        _ => None,
    };
    decorators.iter().find_map(marked).or_else(|| match body.first() {
        Some(Stmt::Expr(e, ..)) => marked(e),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// TypeChecker
// ---------------------------------------------------------------------------

/// 静的型検査器。AST を走査してすべての型エラーを収集し報告する。
pub struct TypeChecker {
    /// 検査の進行に伴って変化するカーソル状態（スコープスタック・現在の関数/クラス・
    /// `block_return` 禁止深さ）。操作は scope.rs の委譲メソッド経由で行う。
    state: CheckState,
    /// **組み込みの名前だけの大域スコープ**（検査を始めたときの `state` の大域・known_bugs.md の #21 ②）。
    ///
    /// import 先のモジュールの本体はこれを大域にして検査する（`annotate_module_body`）。取り込む側の大域の上で
    /// 検査すると、取り込む側の名前（`let MAIN_G = 1`）がモジュールから見えてしまう（実行時はモジュールの大域が
    /// 別なので `NameError`）。
    builtin_globals: HashMap<String, VarInfo>,
    /// クラス・trait・protocol・関数の宣言索引。収集パス（registry/builder.rs）で
    /// 組み立て済みで、検査中は**読み取り専用**。
    registry: TypeRegistry,
    /// 収集された静的型エラー・警告。`check()` が返す前にここへ蓄積される。
    /// 追加は `report_error` / `report_warning`（scope.rs）経由で行う。
    diags: Diagnostics,
    /// 検査したデコレータつきの `fn` の位置と、全部を掛けた後の型（分かるものだけ・[`Self::check_overload_groups`] が読む）。
    decorated_types: Vec<(crate::token::Span, InferredType)>,
    /// trait の既定のメソッドの本体で報告済みの診断（[`Self::with_trait_body_dedup`]・open_bugs.md #33）。
    trait_body_reported: diagnostics::TraitBodyReported,
    /// テンプレートのメソッドの具体化についての記録（open_bugs.md #36）。
    method_instances: method_instances::MethodInstances,
    /// [`method_instances::drop_unused`] が消すもの。
    unused_methods: method_instances::Unused,
    /// AST 型解決層の注釈（タスク #16・段階(a)）。検査走査中に `infer`/`check` が node-id 索引で
    /// 型・検査指示を焼く。`check_program` が取り出す（`check` は注釈を捨てる）。
    annotations: annotations::AstAnnotations,
    /// **レジストリが不完全か**（タスク 8.5）。
    ///
    /// ⚠⚠ VS Code 拡張の wasm フロントエンドは **import 先を読み込まない**（fs に触れない）
    /// ので、import 文の body が空になり、その先で定義された型が
    /// レジストリに載らない。この状態で「注釈の型名が実在するか」を検査すると、
    /// **import した型を全部「存在しない」と言ってしまう**
    /// （実測: `compare_wasm_frontend` が INVENTED 6 件を検出した）。
    /// ⇒ ここが `true` のときは [`Self::check_ann_names_exist`] を止める。
    ///
    /// ⚠ **`cfg!(feature = "editor")` で直接分岐しないこと。** 「編集中だから」ではなく
    /// 「レジストリが不完全だから」止める、という理由で書いておかないと、
    /// 将来 import を解決する編集環境が出たときに誤って止め続ける。
    registry_incomplete: bool,
    /// **照合中の（型, protocol）の組**（`satisfies_protocol` の再帰・pandas_import_plan.md の 6-5）。自分を参照する
    /// protocol（`__getitem__ -> T | Nested[T]`）の照合は、照合中の組に戻ってきたら「満たす」と仮定して止める
    /// （共帰納的な部分型の判定と同じ）。`&self` の述語から積むので `RefCell`。
    protocol_assumptions: std::cell::RefCell<Vec<String>>,
    /// 依存型の条件を後で照らす、protocol の適合の判定
    promises: std::cell::RefCell<stmt::protocol::Promises>,
    /// 注釈採取済みの import モジュール `(lang, モジュールパス)`（#16 段階 F）。
    /// 同じモジュールが複数箇所から import される・入れ子 import で再訪する場合の重複走査を防ぐ。
    annotated_modules: std::collections::HashSet<(String, Vec<String>)>,
    /// 検査済みのテンプレートの具体化 `(lang, モジュールパス, 名前)`（`annotate_module_body`・タスク 2-16）。
    annotated_instances: std::collections::HashSet<(String, Vec<String>, String)>,
    /// import したモジュールのメンバーの型（モジュールの名前 `a.b` → 名前 → 型）。
    /// `Stmt::Import` / `Stmt::FromImport` を検査するたびに入れる（CPython 準拠・2026-10-02）。
    /// パッケージの名前空間の型（`namespace_type`）を組み立てるのに使う。
    module_member_cache: HashMap<String, HashMap<String, InferredType>>,
    /// Python のモジュールの関数の `@overload` の形（`モジュール.関数` → 書いた順の形・pandas_import_plan.md の 1-3）。
    /// `m.f(..)` の呼び出しで、CPython の型の検査器と同じく最初に当てはまる形を選ぶ（`select_py_overload`）。
    py_overloads: HashMap<String, Vec<PyOverload>>,
    /// `import[py] m as alias` の別名 → モジュールの名前（`py_overloads` を引くため）。
    py_aliases: HashMap<String, String>,
    /// import したモジュールの**グローバル変数の型と属性**（モジュールの名前 `a.b` → 名前 → (型, 属性)）。
    /// モジュールの本体を検査したときのスコープから取る（`annotate_module_body`）ので、注釈の無い変数も
    /// 推論した型が付く。`module_member_types` が名前空間の型と属性に使う。
    module_globals: HashMap<String, HashMap<String, (InferredType, types::VarAttr)>>,
    /// import したモジュールの**メンバーの属性**（モジュールの名前 → 名前 → 属性）。グローバル変数と、
    /// 本体で import が束縛した名前（再エクスポート）。名前空間の型（`namespace_type`）の 3 つ目に載る。
    module_attr_cache: HashMap<String, HashMap<String, types::VarAttr>>,
    /// **サブモジュールの表**（親パッケージの名前 → 子の名前）。プログラムのどこかで import される
    /// モジュール（`a.b`）を、その親（`a`）の子として集めたもの（[`names::collect_module_children`]）。
    ///
    /// ⚠ CPython では `a.b` をどこかで読み込めば、`a` の属性として `b` が見える（`sys.modules`）。
    ///   `import a` だけのファイルでも `a.b` が読めることがあるので、型検査は**プログラム全体**の
    ///   子を名前空間のメンバーに含める（含めないと実行時に通る `a.b` をエラーと言ってしまう）。
    module_children: HashMap<String, std::collections::BTreeSet<String>>,
    /// 次に推論する属性式（`x.m`）が**呼び出しの呼び先**か（フェーズ10 10-14）。
    ///
    /// ⚠ 組み込みのレシーバ（`str` / `list` …）のメソッド呼び出し `s.upper()` は、呼び出しの検査が
    ///   呼び先 `s.upper` を**普通の属性の読みとして**推論する（`call_check` の `self.infer(func)`）。
    ///   組み込みの値は読める属性を持たないので、読みとして検査すると正しい呼び出しまで弾いてしまう。
    ///   ⇒ 呼び出しの検査がここを立て、`infer_attr` が**入口で取り去る**（内側の `a.b` は読みのまま）。
    attr_is_callee: bool,
    /// 囲んでいる `for` のループ変数ごとに、**反復対象が不変と証明できた経路か**（内側のループが後ろ・
    /// copy_alloc_speed_plan.md 3-1）。ループ変数は反復対象が一時値でも「書き換えられない」束縛になるが
    /// （`path_is_mutable(iter).unwrap_or(false)`）、一時値は関数が `mut` の値をそのまま返したものでありうるので、
    /// 「誰からも書き換わらない」とは言えない。その区別をここで持つ（`proven_immutable_path`）。
    for_var_proof: Vec<HashMap<String, bool>>,
    /// 次に推論する属性式（`o.x`）が**代入の左辺**か（`o.x = v`・known_bugs.md の #10）。`attr_is_callee` と同じく
    /// `check_attr_assign` が立て、`infer_attr` が入口で取り去る。`__setattr__` を上書きした Python のクラスへの代入は
    /// 上書きが受けるので、宣言していない名前も書ける（読みは今までどおり宣言した名前だけ）。
    attr_is_assign_target: bool,
    /// 次に推論する添字式（`g[i]`）が**代入の左辺**か（`g[i] = v`）。`check_attr_assign` が立て、`Expr::Subscript` の推論が
    /// 入口で取り去る。左辺は読みではない（実行時は `__setitem__`）ので、利用者のクラスの `__getitem__` で照らさない
    /// （open_bugs.md の #65）。
    subscript_is_assign_target: bool,
    /// `Result` の中の値に絞り込んだ変数を、元の `Result` の値として読む（`r.is_OK()` / `r.is_ERR()` のレシーバ・open_bugs.md #33）。
    /// 立っている間の読みは中の値を取り出すフラグを付けず、型も絞り込む前の `Result`。
    keep_result_read: bool,
    /// 検査中のモジュールの**最上位の束縛**（`names::collect_toplevel_bindings`・name_scope_plan.md の 1-3 / 1-4）。
    /// 末尾が今のモジュール（入口のファイルで始まり、`annotate_module_body` が import 先の分を積む）。
    module_toplevel: Vec<std::collections::HashSet<String>>,
    /// 今の Arrow から正しく呼べない C/C++ の関数（ffi_value_exchange_plan.md 1-2）の束縛の綴り。
    /// キー: fp.fp_greet（`import[cpp-dll] h as fp`）/ fp_greet（from h import[cpp-dll] fp_greet）。
    /// 値: (束縛のスコープの深さ, 表示名, 理由)。使った箇所をエラーにする。
    ffi_unsupported: HashMap<String, (usize, String, String, &'static str)>,
    /// 今検査している文の位置（フェーズ10 10-17・`check_stmt` が張り替える）。位置を持たないエラーに付ける
    /// （[`Self::expr_anchor`] が無いとき）。
    stmt_pos: Option<crate::token::Span>,
    /// 今推論している式のうち一番内側で**錨**（[`crate::ast::Expr::anchor_span`]）を持つものの錨
    /// （diagnostic_position_plan.md の 2-1）。`infer` が張り替えて戻し、`check_stmt` が空にして戻す
    /// （式の中の文 ― `if` 式の本体など ― が外側の式を指さないように）。位置を持たないエラーは
    /// これ → `stmt_pos` の順で位置を得る（`report_error`）。
    expr_anchor: Option<crate::token::Span>,

    /// 変数を束縛した記録（[`BindingRecord`]）。`None` のあいだは記録しない
    /// （使うのは VS Code 拡張だけ・[`Self::check_program_for_editor`]）。
    bindings: Option<Vec<BindingRecord>>,
    /// 束縛の記録に付ける**文の位置**（`check_stmt` が張り替える・記録するときだけ）。
    ///
    /// ⚠⚠ `stmt_pos` と違い **`Stmt::position` だけ**から取る（式文を `own_span` で代えない）。
    ///   エディタ索引（`parser::editor_index` の `bind_anchors`）が同じ規則で鍵を作るので、
    ///   片方にだけ規則を足すと突き合わせが外れる。
    bind_pos: Option<crate::token::Span>,
    /// 直前の [`BindingRecord`]（名前・添字）。次の `declare` が同じ名前を宣言したら、その変数に結び付ける
    /// （`VarInfo::binding`・name_scope_plan.md の 2-2）。
    pending_binding: Option<(String, usize)>,
    /// 組の名前として先に宣言した `fn` / `gen`（`predeclare_fn_group`・name_scope_plan.md の 3-2）。
    /// 各定義の検査が自分の名前を 1 つ取り除き、宣言を飛ばす。
    group_predeclared: Vec<String>,
    /// **網羅した `match`**（アームのどれかに必ず入る）の対象の式のポインタ（`check_match_arms` が対象の型を見て記録する・
    /// open_bugs.md #35）。本体の終わりに届くかの判定（`fallthrough.rs`）が引く。網羅とみなすのは `_` のアーム・enum の全部の値・
    /// `True` と `False`。⚠ 検査のあいだ AST は動かないので、ポインタで引いてよい。
    exhaustive_matches: std::collections::HashSet<usize>,
    /// 組み込みの型に絞り込んだ変数の読みのうち、`new_type` の値の部分にするフラグ（`maybe_base`）を付けた式の番号
    /// （[`Self::with_loop_recheck`] が、絞り込みを外したときに消す・open_bugs.md の #91）
    new_type_reads: Vec<u32>,
    /// 識別子を使っている位置ごとの結び付き（[`NameUse`]・記録するときだけ）。
    uses: Option<Vec<NameUse>>,
    /// メタ関数の本体を検査しているときの、展開のときの見え方（`meta_bodies`）。
    meta: Option<Box<meta_bodies::MetaScope>>,
}

/// 識別子を**使っている位置**（`Expr::Ident` の node-id）が、どの束縛を指すか（VS Code 拡張の hover /
/// 定義へ移動・name_scope_plan.md の 2-2・D-2 = (b)）。
///
/// - `binding: Some(i)`: [`BindingRecord`] の `i` 番目の束縛（変数）を指す。
/// - `binding: None`: **ここから見えない名前**（`UndefinedName` / `BareClassMember` のエラーになった）。拡張は
///   同じ名前の別の宣言に結び付けず、hover も定義へ移動も出さない。
///
/// 記録の無い位置（引数・関数・クラスの名前・組み込み・前方参照）は、拡張が従来どおりスコープ木から引く。
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "editor"), allow(dead_code))]
pub struct NameUse {
    pub node_id: u32,
    pub binding: Option<usize>,
}

/// エディタ用の記録（[`TypeChecker::check_program_for_editor`] が返す）。
#[derive(Debug, Clone, Default)]
#[cfg_attr(not(feature = "editor"), allow(dead_code))]
pub struct EditorRecords {
    /// 変数を束縛した記録（宣言の hover / inlay の型）。
    pub bindings: Vec<BindingRecord>,
    /// 識別子を使っている位置ごとの結び付き。
    pub uses: Vec<NameUse>,
}

/// 変数を**束縛した瞬間**の型の記録（VS Code 拡張の hover / inlay hint 用）。
///
/// # なぜ初期化式の型ではないのか
///
/// 以前のエディタは初期化式の node-id で注釈表を引いていたので、node-id を持たない式
/// （リテラル・`if` 式・`for` 式…）と、初期化式を持たない束縛（ループ変数・`except as`・
/// 分割代入）で型が出なかった。束縛の側で記録すれば、式の種類に関係なく**変数の型そのもの**
/// （注釈や既定の補正を通した後の型）が取れる。
///
/// # 鍵
///
/// 「束縛を含む文の位置（`Stmt::position`）＋名前」。同じ鍵の中は束縛した順に並ぶ。
/// エディタ索引は同じ規則で鍵を作り、順番どおりに突き合わせる（`crates/arrow-frontend` の `analyze.rs`）。
/// ⚠ import 先の本体も検査の途中で束縛するが、その位置は別のファイル（`<stub>` など）を指すので、
///   突き合わせる側がファイル名で除く。
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "editor"), allow(dead_code))]
pub struct BindingRecord {
    /// 束縛を含む文の位置。位置を持つ文の外（トップレベルの式文の中など）では `None`。
    pub pos: Option<crate::token::Span>,
    /// 束縛した名前。
    pub name: String,
    /// 束縛した型。
    pub ty: InferredType,
}

impl TypeChecker {
    /// 組み込み型・例外クラスを登録し、`stmts` の収集パスを済ませた [`TypeChecker`] を生成する。
    ///
    /// 収集パス（`TypeRegistryBuilder::collect`）はここで完了し、以降 `registry` は不変。
    fn new(stmts: &[Stmt]) -> Self {
        let mut global: HashMap<String, VarInfo> = HashMap::new();
        let builtins: &[(&str, InferredType)] = &[
            ("int", InferredType::Int),
            // `uint(x)` は `uint`（open_bugs.md #1）。以前は登録が無く `Unresolved` だった（`let s: str = uint(1)` が通った）
            ("uint", InferredType::UInt),
            ("float", InferredType::Float),
            ("str", InferredType::Str),
            ("bytes", InferredType::Bytes),
            ("bool", InferredType::Bool),
            ("Any", InferredType::Any),
            (
                "function",
                InferredType::Function {
                    params: None,
                    return_type: Box::new(InferredType::Any),
                    mutates_immutable: None,
                },
            ),
        ];
        for (name, inner) in builtins {
            global.insert(
                name.to_string(),
                VarInfo {
                    ty: InferredType::TypeValOf(Box::new(inner.clone())),
                    mutable: false,
                    contents_mutable: false,
                    binding: None,
                    konst: None,
                    result_inner: None,
                    narrowed_from: None, may_be_new_type: false, origins: Vec::new(),
                },
            );
        }
        // 組み込み**関数**の戻り値型（#16 段階 D）。
        //
        // これが無いと `range` は未知の識別子扱いで `range(n)` が `Unresolved` になり、
        // **`for i in range(n)` のループ変数が型無し**になる。最頻出のループ形なのに
        // 本体の演算が一切型特化されず、そこから `Unresolved` が式全体へ伝播していた。
        // シグネチャは `params: None`（引数の検査はしない）で戻り値型だけ与える。
        //
        // ⚠⚠ **`len` を外していた理由は誤りだった**（タスク 7.4 で実測して訂正）。
        //    以前ここには「`let len = ...` は今まで通っていた書き方なので新たなエラーを
        //    増やす」「例題が `len` を変数名に使っている（実測 3 箇所）」と書いてあったが:
        //      - `let len = 5` は**すでに実行時 `NameError: variable 'len' is already declared`**
        //      - 「例題 3 箇所」の実体は `print("len:", len(nums))` のような**文字列 `"len:"`**
        //        だった（テキスト grep の誤読）。変数名に使っている例題は **0 件**
        //    ⇒ `len` を登録しても新しく壊れるものは無い。
        //
        // ⚠ ここへ登録した名前はグローバルスコープを占める（`int`/`str` と同じ扱い）。
        //   占有してよいのは「実行時も既に占有している」名前だけ（`builtins::GLOBAL_FNS`）。
        //   他の組み込み関数（`open` / `repr` …）は占有せず、呼び出しの結果にだけ型を付ける
        //   （`call_check` の `builtin_fn_return`。同じ名前の利用者の宣言が勝つ）。
        //
        // ⚠ シグネチャ（仮引数・戻り値）は `src/built_in_stab/builtins.ars` から取る
        //   （組み込みの宣言はそこ 1 本・`builtins` モジュールの doc）。以前はここに手書きしていた。
        //
        // ⚠ `len` の引数は「大きさを持つ型」で、`InferredType` に対応する型が無い。
        //   ⇒ 宣言は `Any` にして個数だけ検査し、**明らかに大きさを持たない型**は
        //     `check_len_argument`（`call_check.rs`）で弾く。
        for name in builtins::GLOBAL_FNS {
            if let Some(ty) = builtins::fn_type(name) {
                global.insert(name.to_string(), VarInfo { ty, mutable: false, contents_mutable: false, binding: None, konst: None, result_inner: None, narrowed_from: None, may_be_new_type: false, origins: Vec::new() });
            }
        }
        for name in ["begin", "last"] {
            global.insert(
                name.to_string(),
                VarInfo {
                    ty: InferredType::NamedInstance("Index".to_string()),
                    mutable: false,
                    contents_mutable: false,
                    binding: None,
                    konst: None,
                    result_inner: None,
                    narrowed_from: None, may_be_new_type: false, origins: Vec::new(),
                },
            );
        }
        global.insert(
            "Error".to_string(),
            VarInfo {
                ty: InferredType::TypeValOf(Box::new(InferredType::NamedInstance(
                    "Error".to_string(),
                ))),
                mutable: false,
                contents_mutable: false,
                binding: None,
                konst: None,
                result_inner: None,
                narrowed_from: None, may_be_new_type: false, origins: Vec::new(),
            },
        );
        // 例外クラスの登録はレジストリ側（with_builtins）と対になっている。
        // ここではグローバルスコープの束縛のみを作る。
        for (class_name, _) in names::BUILTIN_EXCEPTIONS {
            global.insert(
                class_name.to_string(),
                VarInfo {
                    ty: InferredType::TypeValOf(Box::new(InferredType::NamedInstance(
                        class_name.to_string(),
                    ))),
                    mutable: false,
                    contents_mutable: false,
                    binding: None,
                    konst: None,
                    result_inner: None,
                    narrowed_from: None, may_be_new_type: false, origins: Vec::new(),
                },
            );
        }

        // 組み込みの型（`builtins.ars` の `enum` / `class`）。`enum` の名前は `Stmt::EnumDef` の
        // 検査（`check_stmt`）と同じく、型の値として大域に置く（メンバーの型も同じ enum 型）。
        let builtin_types = builtins::type_decls();
        for decl in &builtin_types {
            if let Stmt::EnumDef { name, .. } = decl {
                let ty = InferredType::TypeValOf(Box::new(InferredType::NamedInstance(name.clone())));
                global.insert(name.clone(), VarInfo { ty, mutable: false, contents_mutable: false, binding: None, konst: None, result_inner: None, narrowed_from: None, may_be_new_type: false, origins: Vec::new() });
            }
            // 組み込みの protocol（`Iterable` …・6-7）も型の値として置く（`isinstance(x, Sized)`）
            if let Stmt::ProtocolDef { name, .. } = decl {
                let ty = InferredType::TypeValOf(Box::new(InferredType::Protocol(name.clone(), Vec::new())));
                global.insert(name.clone(), VarInfo { ty, mutable: false, contents_mutable: false, binding: None, konst: None, result_inner: None, narrowed_from: None, may_be_new_type: false, origins: Vec::new() });
            }
        }

        let mut builder = registry::builder::TypeRegistryBuilder::with_builtins();
        builder.collect_builtin_types(&builtin_types);
        registry::entry_types::collect_entry(&mut builder, stmts);

        Self {
            builtin_globals: global.clone(),
            state: CheckState::new(global),
            registry: builder.build(),
            diags: Diagnostics::default(),
            decorated_types: Vec::new(),
            trait_body_reported: Default::default(),
            method_instances: Default::default(),
            unused_methods: Default::default(),
            annotations: annotations::AstAnnotations::default(),
            registry_incomplete: Self::has_unloaded_import(stmts),
            protocol_assumptions: std::cell::RefCell::new(Vec::new()),
            promises: Default::default(),
            annotated_modules: std::collections::HashSet::new(),
            annotated_instances: std::collections::HashSet::new(),
            module_member_cache: HashMap::new(),
            py_overloads: HashMap::new(),
            py_aliases: HashMap::new(),
            module_globals: HashMap::new(),
            module_attr_cache: HashMap::new(),
            module_children: {
                let mut map = HashMap::new();
                names::collect_module_children(stmts, &mut map);
                map
            },
            attr_is_callee: false,
            for_var_proof: Vec::new(),
            attr_is_assign_target: false,
            subscript_is_assign_target: false,
            keep_result_read: false,
            module_toplevel: vec![names::collect_toplevel_bindings(stmts)],
            ffi_unsupported: HashMap::new(),
            stmt_pos: None,
            expr_anchor: None,
            bindings: None,
            bind_pos: None,
            pending_binding: None,
            group_predeclared: Vec::new(),
            exhaustive_matches: std::collections::HashSet::new(),
            new_type_reads: Vec::new(),
            uses: None,
            meta: None,
        }
    }

    /// **本体を読み込めていない import があるか**（タスク 8.5）。
    ///
    /// そのとき import 先で定義された型はレジストリに載らないので、
    /// 「レジストリに無い＝存在しない」と断定できない。
    ///
    /// - 拡張（`editor`）で読めなかった import（`ImportOrigin::unresolved`・エラーは拡張が診断として出す）
    /// - 外部言語で body が空のもの
    ///
    /// ⚠ 拡張も CLI と同じ規則（3-3）。以前は拡張だけ import 先を読まなかったので「import が 1 つでもあれば
    ///   不完全」と答え、未定義名などの検査が拡張だけ止まっていた。
    fn has_unloaded_import(stmts: &[Stmt]) -> bool {
        stmts.iter().any(|s| match s {
            // ⚠ Arrow / py（変換）のモジュールは読めなければ構文解析のエラー（拡張では `unresolved`）。
            //   本体が空なのは `__init__` の無い**名前空間パッケージ**（CPython 準拠・2026-10-02）か、
            //   本当に空のファイルなので、「読めなかった」とは数えない。数えると `import a.b`
            //   （`a` が名前空間パッケージ）だけで未定義名などの検査が全部止まる（実測）。
            Stmt::Import { body, lang, origin, .. } | Stmt::FromImport { body, lang, origin, .. } => {
                origin.unresolved
                    || (body.is_empty() && !crate::module_path::is_arrow_source_lang(lang) && lang != "py")
            }
            // ⚠ import は最上位にしか書けないが、`if` の中などへ移ったときに
            //   静かに見落とさないよう、定義の本体だけは覗いておく。
            Stmt::FnDef { body, .. }
            | Stmt::ClassDef { body, .. }
            | Stmt::TraitDef { body, .. } => Self::has_unloaded_import(body),
            _ => false,
        })
    }

        /// 文のスライスを静的型検査して、収集されたすべての [`StaticTypeError`] を返す。
    // バイナリの実行経路は `check_program` を使うため（#88 で入口を 1 本化した）、
    // 現在この最小版はテストからのみ呼ばれる。
    #[allow(dead_code)]
    pub fn check(stmts: &[Stmt]) -> Vec<StaticTypeError> {
        if refine::lower::lowered(stmts).is_some() {
            return Self::check_program(stmts).0;
        }
        let mut tc = Self::new(stmts);
        tc.check_stmts(stmts);
        tc.settle_method_instances();
        let shared = tc.shared_writes(stmts);
        let mut errors = tc.diags.into_parts().0;
        temp_writes::add_shared(&mut errors, shared);
        errors
    }


    /// 展開時型推論（設計書 D15 / タスク 4-4）: `prefix` を型検査し終えた時点で
    /// 最上位の名前 `name` に付いている型。
    ///
    /// ⚠⚠ **新しい推論器を書かない。** 型検査器は既に右辺から推論できる（D15 の実測）ので、
    /// 展開時には「ここまでの文」をそのまま検査にかけ、束縛に付いた型を読むだけにする。
    /// 推論規則が 2 本になると、展開時と実行前で型が食い違う。
    ///
    /// ⚠ 逐次展開（§1.7）なので `prefix` は**その束縛より前の文だけ**でよい。不動点は要らない。
    /// ⚠ 推論できなかった（`Unresolved`）ときは `None` を返す。**`unknown` という文字列を
    /// 型として返さない** —— 型名として差し込まれると壊れた型注釈が黙って通る。
    pub fn binding_type_after(prefix: &[Stmt], name: &str) -> Option<InferredType> {
        // 依存型は消してから推論する（`<| |>` は型の値に入らない・dependent_types_plan.md の 2 節）
        let lowered = refine::lower::lowered(prefix);
        let prefix = lowered.as_ref().map_or(prefix, |l| &l.core);
        let mut tc = Self::new(prefix);
        tc.check_stmts(prefix);
        let ty = tc.lookup(name)?.ty.clone();
        if ty == InferredType::Unresolved {
            return None;
        }
        Some(ty)
    }

    /// エラー・警告・**AST 型解決層の注釈**をまとめて返す（**型検査の唯一の入口**）。
    /// `check` と同じ検査に**警告と注釈生成**を加えたもの（同一走査・追加コストは注釈の充填のみ）。
    ///
    /// ⚠ #88 まで警告を落としただけの**逐語コピー**が併存し、
    /// 入口によってどちらを呼ぶかが分かれていた。⇒ **こちらへ 1 本化**し、
    /// 警告を捨てるかどうかは呼び出し側が決める（配線は
    /// [`resolver::resolve_and_annotate`](crate::interpreter::resolver::resolve_and_annotate)）。
    pub fn check_program(
        stmts: &[Stmt],
    ) -> (
        Vec<StaticTypeError>,
        Vec<StaticTypeWarning>,
        annotations::AstAnnotations,
    ) {
        let (errors, warnings, annotations, _) = Self::check_either(stmts, false);
        (errors, warnings, annotations)
    }

    /// [`Self::check_program`] と同じ検査をし、`stmts` を**依存型の構文を消した形**に書き換える（実行・コンパイルする入口が使う。
    /// 消す前の構文木は VM・ネイティブコンパイルが読めない）。依存型を使わないプログラムは何も書き換えない。
    pub(crate) fn check_and_lower(
        stmts: &mut [Stmt],
    ) -> (
        Vec<StaticTypeError>,
        Vec<StaticTypeWarning>,
        annotations::AstAnnotations,
    ) {
        let ((errors, warnings, annotations, _), unused) = match refine::lower::lowered(stmts) {
            None => Self::check_program_inner(stmts, None, false),
            Some(mut l) => {
                // `stmts` を消した形に、`l.core` を元の形に入れ替える
                l.core.iter_mut().zip(stmts.iter_mut()).for_each(|(c, s)| std::mem::swap(c, s));
                let original = std::mem::take(&mut l.core);
                let (_, surface) = l.split(&original);
                Self::check_program_inner(stmts, Some(surface), false)
            }
        };
        method_instances::drop_unused(stmts, &unused);
        crate::builtin_instances::rename(stmts, annotations.builtin_instances());
        (errors, warnings, annotations)
    }

    /// 依存型を使うプログラムなら、消した写しを型検査して、元の構文木で依存型を検査する。
    fn check_either(
        stmts: &[Stmt],
        record_bindings: bool,
    ) -> (
        Vec<StaticTypeError>,
        Vec<StaticTypeWarning>,
        annotations::AstAnnotations,
        EditorRecords,
    ) {
        match refine::lower::lowered(stmts) {
            None => Self::check_program_inner(stmts, None, record_bindings).0,
            Some(l) => {
                let (core, surface) = l.split(stmts);
                Self::check_program_inner(&core, Some(surface), record_bindings).0
            }
        }
    }

    /// 単独で動くプログラムのモジュール `stmts` を検査し、依存型の構文を消した形に書き換える。末尾に、プログラムのほかのモジュールが使う
    /// 具体化を足してある（`meta_expand::shared_instances`・full_compile_plan.md 6-1）。`users` は、具体化の型引数になるほかのモジュールの型を
    /// 読ませる `import` 文（モジュールのソースには無い・`partial_compiler::standalone` の `types_of_program`）。
    ///
    /// エラーは、具体化の本体のものと依存型のものを除いて返す: 入口の検査が、import した全部のモジュールの本体と具体化を検査し終えている。
    /// ここで単独に検査すると、`users` の側の型の名前（`lib.Item`）とモジュール自身の名前（`Item`）が違うので、正しい具体化にもエラーが出うる。
    pub fn check_module_with_instances(
        stmts: &mut [Stmt],
        users: Option<&Stmt>,
    ) -> (Vec<StaticTypeError>, annotations::AstAnnotations) {
        crate::module_path::with_entry_as_module(|| Self::check_module_with_instances_inner(stmts, users))
    }

    fn check_module_with_instances_inner(
        stmts: &mut [Stmt],
        users: Option<&Stmt>,
    ) -> (Vec<StaticTypeError>, annotations::AstAnnotations) {
        let all: Vec<Stmt> = users.into_iter().chain(stmts.iter()).cloned().collect();
        let (core, surface) = match refine::lower::lowered(&all) {
            None => (all, None),
            Some(l) => {
                let (core, surface) = l.split(stmts);
                (core, Some(surface))
            }
        };
        let (users, own) = core.split_at(users.is_some() as usize);
        let (tc, _) = Self::check_refined(&core, surface.as_ref(), |tc| {
            if !users.is_empty() {
                tc.check_stmts(users);
                // 別の構文木の注釈（番号がこのモジュールのものと重なる）と診断は捨てる
                tc.annotations = Default::default();
                if surface.is_some() {
                    tc.annotations.track_result_reads();
                }
                tc.diags = Default::default();
            }
            tc.check_stmts(own);
        });
        let (errors, _, annotations, _) = tc.into_results();
        let errors = errors.into_iter().filter(|(_, from_instance)| !from_instance).map(|(e, _)| e).collect();
        stmts.clone_from_slice(own);
        crate::builtin_instances::rename(stmts, annotations.builtin_instances());
        (errors, annotations)
    }

    /// [`Self::check_program`] に、変数を束縛した記録（[`BindingRecord`]）を足して返す。
    ///
    /// VS Code 拡張（`crates/arrow-frontend`）専用。記録は束縛のたびに型を複製するので、
    /// CLI の経路（[`Self::check_program`]）では取らない。
    #[cfg_attr(not(feature = "editor"), allow(dead_code))]
    pub fn check_program_for_editor(
        stmts: &[Stmt],
    ) -> (
        Vec<StaticTypeError>,
        Vec<StaticTypeWarning>,
        annotations::AstAnnotations,
        EditorRecords,
    ) {
        Self::check_either(stmts, true)
    }

    /// `surface`: 依存型の構文を消す前の構文木（依存型を使うときだけ。`stmts` は消した後）。戻り値の 2 つ目は、走らせる前に消す具体化。
    #[allow(clippy::type_complexity)]
    fn check_program_inner(
        stmts: &[Stmt],
        surface: Option<refine::Surface>,
        record_bindings: bool,
    ) -> (
        (Vec<StaticTypeError>, Vec<StaticTypeWarning>, annotations::AstAnnotations, EditorRecords),
        method_instances::Unused,
    ) {
        crate::run_report::note_front("check", "");
        let (tc, refined) = Self::check_refined(stmts, surface.as_ref(), |tc| {
            if record_bindings {
                tc.bindings = Some(Vec::new());
                tc.uses = Some(Vec::new());
            }
            tc.check_stmts(stmts);
        });
        let mut tc = tc;
        let unused = std::mem::take(&mut tc.unused_methods);
        let shared = tc.shared_writes(stmts);
        let instance_names = tc.registry.instance_names().clone();
        let (errors, warnings, annotations, records) = tc.into_results();
        let mut errors = Self::merge_instance_errors(errors, &instance_names);
        refine::add_problems(&mut errors, refined);
        temp_writes::add_shared(&mut errors, shared);
        ((errors, warnings, annotations, records), unused)
    }

    /// `stmts` の名前を集めた型検査で `check` を行い、続けて依存型の検査をする（`surface`: 依存型の構文を消す前の構文木。使うときだけ）。
    /// 戻り値は、検査し終えた型検査と、依存型の検査で見つけたエラー。
    fn check_refined(
        stmts: &[Stmt],
        surface: Option<&refine::Surface>,
        check: impl Fn(&mut TypeChecker),
    ) -> (TypeChecker, Vec<StaticTypeError>) {
        let mut broken = HashMap::new();
        loop {
            let mut tc = Self::new(stmts);
            if surface.is_some() {
                tc.annotations.track_result_reads();
            }
            tc.promises.get_mut().broken = std::mem::take(&mut broken);
            check(&mut tc);
            tc.unused_methods = tc.settle_method_instances();
            let Some(s) = surface else { return (tc, Vec::new()) };
            match refine::check(s, &tc) {
                Ok((problems, conforming)) => {
                    tc.annotations.conforming = std::sync::Arc::new(conforming);
                    return (tc, problems);
                }
                // 条件まで照らすと protocol を満たさない組がある（見つかるたびに増えるので、いつか終わる）
                Err(found) => {
                    broken = std::mem::take(&mut tc.promises.get_mut().broken);
                    broken.extend(found);
                }
            }
        }
    }

    /// 検査し終えた型検査から、診断・注釈・記録を取り出す。エラーは「具体化の本体で見つかったか」のフラグつき。
    fn into_results(
        mut self,
    ) -> (
        Vec<(StaticTypeError, bool)>,
        Vec<StaticTypeWarning>,
        annotations::AstAnnotations,
        EditorRecords,
    ) {
        let tc = &mut self;
        // Arrow ソース由来のクラス名を注釈へ移す（#27-a）。VM コンパイラが
        // 「このレシーバは `Value::Instance` だ」と断定してよいかの唯一の根拠。
        tc.annotations
            .set_arrow_classes(tc.registry.arrow_class_names().clone());
        tc.annotations.set_cpython_classes(tc.registry.cpython_class_names().clone());
        tc.annotations.set_cast_classes(tc.registry.cast_class_names());
        tc.annotations.set_new_types(tc.registry.new_type_names());
        let annotations = std::mem::take(&mut tc.annotations).with_written_entry_names();
        let records = EditorRecords {
            bindings: tc.bindings.take().unwrap_or_default(),
            uses: tc.uses.take().unwrap_or_default(),
        };
        let (errors, warnings) = self.diags.into_parts_tagged();
        (errors, warnings, annotations, records)
    }

    /// **同じエラーの重複報告をまとめる**（タスク 2-8 段階 2）。
    ///
    /// テンプレートは本体（型変数のまま）と、単相化した具体化（`Box[int]` / `Box[str]` …）の
    /// 両方が検査される。型変数に関係しないエラー（`fn label(self) -> str: return 1`）は
    /// その**全部で**報告され、1 つのエラーが具体化の数＋1 回出てしまう。
    /// ⇒ 具体化の名前をテンプレートの名前に戻したとき**位置と文面が同じ**になる報告は、
    ///   最初の 1 件（ふつうはテンプレートの本体の分）だけ残す。
    /// ⚠ 具体化ごとに合否が違うエラー（`Box[str]` だけがエラー）は文面が具体化名を含むので残る。
    /// ⚠⚠ まとめる対象は**具体化の本体で見つかったエラーだけ**。テンプレートと関係の無い本物の
    /// 重複（別々の箇所の同じ文面・位置不明）まで消すと、箇所の数が分からなくなる（実測で踏んだ）。
    fn merge_instance_errors(
        errors: Vec<(StaticTypeError, bool)>,
        instance_names: &std::collections::HashSet<String>,
    ) -> Vec<StaticTypeError> {
        Self::dedup_instance_errors(errors, instance_names).into_iter().map(|(e, _)| e).collect()
    }

    /// [`Self::merge_instance_errors`] の本体。残したエラーを「具体化の本体で見つかったか」のフラグつきで返す
    /// （`import` 先の本体のエラーから具体化の分だけを拾うのにも使う・タスク 2-15）。
    pub(crate) fn dedup_instance_errors(
        errors: Vec<(StaticTypeError, bool)>,
        instance_names: &std::collections::HashSet<String>,
    ) -> Vec<(StaticTypeError, bool)> {
        if instance_names.is_empty() {
            return errors;
        }
        // ⚠ モジュールの具体化は `m.Box[str]` の名前で登録されるが、モジュールの本体を検査した文面は
        //   素の `Box[str]` を使う（フェーズ10 10-8）。どちらの綴りもそろえる。
        let bare: Vec<String> = instance_names
            .iter()
            .filter_map(|n| {
                let head = &n[..n.find('[').unwrap_or(n.len())];
                head.rfind('.').map(|i| n[i + 1..].to_string())
            })
            .collect();
        // ⚠ 長い名前から置き換える（`Box[Box[int]]` の中の `Box[int]` を先に崩さない）。
        let mut names: Vec<&String> = instance_names.iter().chain(bare.iter()).collect();
        names.sort_by_key(|n| std::cmp::Reverse(n.len()));
        let normalize = |msg: &str| -> String {
            // ⚠ 文面は名前を ANSI で色付けしている（引用符の直後に制御文字が入る）ので外してから比べる。
            let mut m = String::with_capacity(msg.len());
            let mut in_escape = false;
            for c in msg.chars() {
                if in_escape {
                    in_escape = c != 'm';
                } else if c == '\x1b' {
                    in_escape = true;
                } else {
                    m.push(c);
                }
            }
            for n in &names {
                // メソッドの名乗り（`Box[int].half`）はテンプレート側の `half` にそろえる。
                m = m.replace(&format!("{n}."), "");
                m = m.replace(n.as_str(), crate::template_subst::display_name(n));
            }
            m
        };
        let mut seen = std::collections::HashSet::new();
        errors
            .into_iter()
            .filter(|(e, from_instance)| {
                let fresh = seen.insert(normalize(&e.to_string()));
                fresh || !from_instance
            })
            .collect()
    }
}

/// Python の関数の `@overload` の形 1 つ（`TypeChecker::py_overloads`・1-3）。
#[derive(Debug, Clone)]
pub(crate) struct PyOverload {
    /// 仮引数（`**kwargs` / `*args` を除く・書いた順）: (名前, 既定値があるか)。
    pub(crate) params: Vec<(String, bool)>,
    /// `**kwargs` を持つ（知らない名前のキーワード引数を受ける）。
    pub(crate) kwargs: bool,
    /// `*args` を持つ（余った位置引数を受ける）。
    pub(crate) varargs: bool,
    /// `Literal[X]` の引数（名前, 値の綴り）。渡すなら同じ値のリテラルでなければ当てはまらない。
    pub(crate) literals: Vec<(String, String)>,
    /// `None` と注釈した引数。渡すなら `None` でなければ当てはまらない。
    pub(crate) none_params: Vec<String>,
    /// 引数の型の検査に使う関数型の仮引数（可変長を持つ形は `None`・`collect_module_types` と同じ規則）。
    pub(crate) fn_params: Option<Vec<types::FnTypeParam>>,
    /// 戻り値の型。
    pub(crate) ret: InferredType,
}
