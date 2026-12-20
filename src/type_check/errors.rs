use super::types::InferredType;
use crate::token::Span;

// ---------------------------------------------------------------------------
// Error kind
// ---------------------------------------------------------------------------

/// 静的型エラーの種別を表す列挙型。各バリアントに診断に必要な情報を保持する。
#[derive(Debug, Clone)]
pub enum TypeErrorKind {
    /// 互換性のない型同士の比較演算（例: `int == str`）。
    IncompatibleComparison {
        lhs: InferredType,
        rhs: InferredType,
        op: &'static str,
    },
    /// 不変変数（`let` / `const`）への代入。
    /// `let` の値に対して**中身を書き換えるメソッド**を呼んだ（bug_fix.md B8）。
    ///
    /// ⚠ 添字代入（`a[0] = 9`）は元から [`TypeErrorKind::AssignToImmutable`] で
    /// 弾いていたのに、**メソッド経由（`a.append(9)`）だけ素通り**していた。
    MutatingMethodOnImmutable {
        /// 呼ばれたメソッド名（`append` など）。
        method: String,
        /// レシーバのパスの**根**になっている変数名（`a.xs[0].append()` なら `a`）。
        root_name: String,
    },
    AssignToImmutable {
        name: String,
    },
    /// Python のオブジェクト（CPython のオブジェクト）を不変の束縛（`let` / `const` / `freeze` / `mut` でない引数）で受けた
    /// （pandas_import_plan.md の D-3・1-2）。CPython のオブジェクトはほかの参照から書き換えられるので、`let` の「変わらない」が
    /// 成り立たない。⇒ `mut` で受ける。
    ImmutablePythonObject {
        /// 束縛の名前。
        name: String,
        /// 束縛の種類（`let` / `const` / `freeze` / `parameter` / 合成した `__init__` の `field`）。
        binding: &'static str,
    },
    /// 関数呼び出しの引数数が宣言と一致しない（少なすぎる / 多すぎる）。
    CallArgCountMismatch {
        func_name: String,
        /// 最小必須引数数（デフォルト引数を除いた引数数）。
        expected_min: usize,
        /// 最大許容引数数（全引数数）。
        expected_max: usize,
        /// 実際に渡された引数数。
        got: usize,
        /// 関数が可変長（`let ...: T`）を持ち、値は `... = a, b` で渡す決まりか（文面で書き方を案内する・open_bugs.md の #36）。
        keyword_variadic: bool,
    },
    /// 関数呼び出しの特定位置の引数型が宣言の型と不一致。
    CallArgTypeMismatch {
        func_name: String,
        /// 0始まりの引数インデックス。
        param_index: usize,
        expected: InferredType,
        got: InferredType,
    },
    /// 関数パラメータに型アノテーションがない。
    MissingParamTypeAnn {
        func_name: String,
        param_name: String,
    },
    /// 関数定義に戻り値型アノテーションがない。
    MissingReturnTypeAnn {
        func_name: String,
    },
    /// 戻り値の型（`None` を許さない）を宣言した関数の本体が、`return` に届かずに終わりうる（open_bugs.md #35・mypy の
    /// `Missing return statement`）。終わりに届くと `None` を返し、宣言した型と食い違う。
    MissingReturn {
        func_name: String,
        expected: InferredType,
    },
    /// 関数に存在しないキーワード引数が渡された。
    UnknownKeywordArg {
        func_name: String,
        arg_name: String,
    },
    /// オーバーロード関数でどのオーバーロードにも引数数が一致しない。
    NoMatchingOverload {
        func_name: String,
        /// 実際に渡された引数数。
        got: usize,
        /// 各オーバーロードが受け付ける引数数のリスト。
        available: Vec<usize>,
    },
    /// メソッドの `self` / `cls` パラメータの型注釈がクラス名と不一致。
    SelfTypeMismatch {
        method: String,
        param_name: String,
        expected_class: String,
        got_class: String,
    },
    /// `Any` 型の値に対して演算子を適用した（明示的ダウンキャストが必要）。
    /// 呼び出しの `*xs` / `**d` に展開できない型を渡した。
    ///
    /// ⚠ 実行時（`expand_spread_into`）と**同じ意味**の検査を静的に行う。
    SpreadArgNotIterable {
        /// 実際に渡された型。
        got: String,
        /// `**`（キーワード展開）なら `true`、`*`（位置展開）なら `false`。
        kw: bool,
    },
    /// 辞書リテラルの `**src` に辞書以外を渡した。
    ///
    /// ⚠ 実行時（`DictEntry::Spread` / `Op::DictMerge`）と**同じ意味**の検査を静的に行う。
    DictSpreadNotADict {
        /// 実際に渡された型。
        got: String,
    },
    OperationOnAny {
        op: String,
    },
    /// `Union` 型の値に対して演算子を適用した（明示的ダウンキャストが必要）。
    OperationOnUnion {
        union_type: String,
        op: String,
    },
    /// `is not` 型ガードを非 Union 型に適用した（Union/Optional 型にのみ有効）。
    IsNotOnNonUnion {
        var_name: String,
        var_type: InferredType,
    },
    /// `mut` パラメータに不変変数（`let`/`const`）を渡した。
    CallMutParamWithImmutableArg {
        func_name: String,
        param_name: String,
    },
    /// デコレータの型シグネチャが無効（引数型や戻り値型が不一致など）。
    InvalidDecorator {
        reason: String,
    },
    /// タプルアンパック宣言の変数に `let` / `mut` 修飾子がない。
    TupleUnpackMissingQualifier {
        name: String,
    },
    /// タプルアンパックのターゲット数と右辺タプルの要素数が一致しない。
    TupleUnpackArityMismatch {
        /// 右辺タプルの要素数。
        tuple_len: usize,
        /// タプルアンパックで宣言されたターゲット数（ワイルドカードを除く）。
        target_count: usize,
        /// ワイルドカード `_` が含まれているかどうか。
        has_wildcard: bool,
    },
    /// 不変フィールド（`let` フィールド）への代入（`__init__` 外）。
    AssignToImmutableField {
        field_name: String,
        class_name: String,
    },
    /// **`const` なメンバー**への代入（`__init__` の中も含む）。
    ///
    /// `const` なメンバーは 2 種類で、どちらも同じ規則で弾く:
    /// - クラスの `const`（`Counter.LIMIT = ..` / `c.LIMIT = ..` / `self.LIMIT = ..`）
    /// - enum のメンバー（`Color.BLUE = ..`）。メンバーは値で、**暗黙に `const`**
    ///
    /// `owner` はクラス名・enum 名、`member` はメンバー名。
    AssignToConst {
        owner: String,
        member: String,
    },
    /// **`const` の中身**の書き換え（`C.L[0] = ..` / `C.O.x = ..` / `C.L.append(..)` /
    /// `m.L[0] = ..` / メソッドの中の `self.L.append(..)`）。
    ///
    /// `const` は値ごと不変で、その要素・フィールドも書き換えられない（規則 1「要素・フィールドは
    /// 根の属性を継ぐ」を、経路の途中の `const` にも広げたもの）。`owner.member` がその `const`。
    ModifyConst {
        owner: String,
        member: String,
    },
    /// **`let` フィールドの中身**の書き換え（`p.a.x = ..` / `p.items[0] = ..` / `p.items.append(..)` / `p.a.bump()`〔`mut self`〕・
    /// `mut` の仮引数に渡すのは `CallMutParamWithImmutableArg`）。`let` フィールドは付け替えだけでなく中身も不変
    /// （利用者の決定 2026-12-03・embedded_let_plan.md D-1。`__init__` の中でも、最初の代入の後は書き換えられない）。
    ModifyLetField {
        class_name: String,
        field_name: String,
    },
    /// `let`/`mut`/`const` の型注釈と初期化子の型が食い違う（0-1）。
    VarTypeMismatch {
        name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// `return` の値の型が宣言された戻り値型と食い違う（0-3）。
    ReturnTypeMismatch {
        func_name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// フィールドの宣言型と代入値の型が食い違う（`o.f = v` / `self.f = v`）。
    ///
    /// ⚠ 以前は**静的にはまったく検査されず**、実行時に捕まるかどうかは
    /// クラスが raw レイアウトを持つか（＝全フィールドが int/float 系プリミティブか）
    /// という**メモリレイアウトの都合**で決まっていた。`str` フィールドが 1 つ混ざるか
    /// trait を 1 つ実装するだけで検査が消えていた。
    FieldTypeMismatch {
        field_name: String,
        class_name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// `private` メンバーにクラス外からアクセスした。
    PrivateAccessError {
        member_name: String,
        class_name: String,
    },
    /// `protected` メンバーに継承クラス外からアクセスした。
    ProtectedAccessError {
        member_name: String,
        class_name: String,
    },
    /// `static` メソッドをインスタンス経由で呼び出した（クラス名経由でのみ呼び出せる）。
    StaticMethodOnInstance {
        method_name: String,
        class_name: String,
    },
    /// `for`/`while` 式の直下に `block_return` が使われた（`loop_yield` か内側のブロック式に移す必要がある）。
    BlockReturnInLoopExpr,
    /// `->T` を付けた制御構文の式（`block` / `if` / `match` / `loop_yield` の無い `for` / `while`）が、値を渡さずに終わりうる
    /// （`else` の無い `if`・網羅しない `match`・`block_return` に届かない経路・要素の無い反復）のに、`T` が `None` を受けない
    /// （open_bugs.md #32・2026-12-13 の利用者の決定「②」）。終わると式の値は `None` になる。
    ExprMayEndWithoutValue {
        keyword: String,
        expected: InferredType,
    },
    /// `block_return` / `loop_yield` / `return` / `break` / `continue` を置けない場所に書いた（open_bugs.md #34・2026-12-13 の
    /// 利用者の決定「静的なエラー」）。`place` は置ける場所の説明。以前は実行時の `VmForceError` / `SyntaxError` か、黙って
    /// 捨てる・無視する（ループの式の無いブロック式の `loop_yield`・最上位の `return`）だった。
    MisplacedJump {
        keyword: &'static str,
        place: &'static str,
    },
    /// `uint` を負の定数で初期化した（`uint(-1)`・`let u: uint = -2`・`uint` の仮引数へ `-3`・open_bugs.md #62・2026-12-14 の
    /// 利用者の決定「0 未満の数での初期化を静的なエラーに」）。以前は `uint(-1)` が黙って `18446744073709551615` に折り返し、
    /// `let u: uint = -2` は負の `int` のまま入った。定数でない負の値は `uint()` が実行時の `OverflowError`。
    NegativeUInt {
        value: i64,
    },
    /// `raise` の対象が例外インスタンスでない。
    InvalidRaiseType {
        got: InferredType,
    },
    /// `mut` / `let` フィールドにデフォルト値が指定された（`const` フィールドのみデフォルト値を持てる）。
    FieldDefaultNotAllowed {
        field_name: String,
        /// フィールドの種別文字列（`"mut"` または `"let"`）。
        kind: String,
    },
    /// `__freeze__` メソッドを直接呼び出した（`freeze` キーワード経由でのみ使用可能）。
    DirectFreezeCall,
    /// プロトコルをインスタンス化しようとした（`MyProtocol()` はエラー）。
    ProtocolInstantiation {
        protocol_name: String,
    },
    /// 型がプロトコルを満たさない（フィールドまたはメソッドが存在しない・型が不一致）。
    ProtocolConformanceFailed {
        type_name: String,
        protocol_name: String,
        reason: String,
    },
    /// 仮引数の**既定値**の型が、その仮引数の宣言型と食い違う（0-12）。
    ///
    /// ⚠⚠ 既定値の式は**推論すらされていなかった**。`check_fn_def` は
    /// 注釈の有無しか見ず `param.default` に触れず、`declare_param` も無視していたため、
    /// `fn f(let n: int = "wrong")` が静的にも実行時にも通っていた（実測）。
    ParamDefaultTypeMismatch {
        func_name: String,
        param_name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// テンプレート（クラス／関数）を**型引数なしで**呼んだ。
    ///
    /// ⚠ Arrow に暗黙実体化は無い（`add_all(3, 4)` は通らない）。実行時は
    /// `TemplateError: template must be called with explicit type arguments` になるが、
    /// 静的エラーが先に出るとそちらに到達しないので、**同じことを静的に言う**。
    /// ⚠ これが無いと、シグネチャの型変数が具体型と突き合わされて
    /// `argument 0 of 'Box.__init__' expects 'T' but got 'int'` という
    /// **型変数を漏らした読めないメッセージ**になっていた（実測）。
    TemplateMissingTypeArgs {
        name: String,
    },
    /// クラス本体に**仮想メソッド**（本体が `...`）を書いた。
    ///
    /// ⚠ 仮想メソッドは **trait 専用の機能**。クラスに置くと「実装を強制する相手」が
    /// 居ないので、以前は**黙って `None` を返す no-op** になっていた（`-> int` と
    /// 宣言しているのに `None` が返る）。
    ///
    /// ⚠⚠ 外部言語のスタブクラス（`import[cs-dll]` 等）は `...` 本体のメソッドを持つが、
    /// あれは「本体が向こう側にある」宣言であって仮想メソッドではない。
    /// ⇒ 検査対象は **Arrow ソースで宣言されたクラス**だけ（`arrow_class_names`・#27-a）。
    VirtualMethodInClass {
        class_name: String,
        method_name: String,
    },
    /// クラスのフィールドが**値として自分自身のクラス**を持っている。
    ///
    /// ⚠ 無限階層構造になるので禁止する（C の `struct S { S s; }` が禁止なのと同じ）。
    /// **`Option[C]` / `list[C]` は許可**（インスタンスは実行時ポインタなので無限にならず、
    /// 連結リストや木が書ける）。メタ関数設計書の D37 / タスク 0-6。
    SelfReferentialField {
        class_name: String,
        field_name: String,
    },
    /// `Code` 値をメタ関数の外へ持ち出そうとしている（設計書 §1.2 / タスク 1-5）。
    ///
    /// ⚠⚠ `Code` は**展開時にしか存在しない値**。通常の変数に束縛できてしまうと、
    /// 実行時に評価できない値が普通の型検査をすり抜けて実行まで届く。
    /// ⇒ **束縛点で弾く**（`code:` を書けるのはメタ関数の中だけなので、
    /// 型検査がここで `Code` を見たということは、それ自体が持ち出しである）。
    CodeEscapesMetafunction {
        name: String,
    },
    /// 型／トレイト本体のメンバーに `!装飾子` が付いたまま残っている（タスク 1-4）。
    ///
    /// ⚠⚠ **黙って無視してはいけない。** 本体の文は実行時に 1 文ずつ `exec` を通らないので、
    /// 見逃すと「装飾子を書いたのに何も起きない」という最悪の失敗形になる。
    /// ⚠ 型検査は展開器より**後**に走る設計（§1.7）なので、ここへ来たのは展開が走っていない証拠。
    UnexpandedMemberDecorator {
        type_name: String,
        decorator: String,
    },
    /// 今の Arrow から正しく呼べない C/C++ の関数を使った（ffi_value_exchange_plan.md 1-2）。
    ///
    /// C の文字列・ポインタを返す、`void*` / 関数ポインタ / 出力バッファ（`char*`）/ `wchar_t*` を受け取る、
    /// レイアウトの分からない構造体を受け渡す、など（`CFnSig::unsupported_reason`）。以前はこうした関数も
    /// 呼べてしまい、戻り値が黙って `None` になる・ハンドル番号をポインタとして渡して落ちる・書き込みが
    /// 失われる、といった形で壊れていた。型スタブの関数に付いたフラグ（`FFI_UNSUPPORTED_MARK`）から引く。
    FfiUnsupported {
        /// 何の関数か（`C function` / `C# method`）。
        what: String,
        function: String,
        reason: String,
    },
    /// Arrow のソースで `object()` を呼んだ（python_builtins_plan.md のタスク 6-10）。
    ///
    /// ⚠ `object()` は Arrow のコードからは呼べない（決定・Python のコードの `object()` は CPython が作る）。型としての
    ///   `object`（`x is object`・注釈）は使える。実行時もクラスの値を呼ぶとエラー（`instantiate_evaled`）。
    ObjectCallInArrow,
    /// 基底 trait の要求（フィールド型・メソッドシグネチャ）をクラスが満たさない。
    ///
    /// ⚠ protocol（構造的適合）と違い trait は**基底に書く**ので「実装し忘れ」は
    /// パーサが検出する（`must override virtual method`）。ここが見るのは
    /// **同名で宣言はあるが中身が食い違う**場合。
    TraitConformanceFailed {
        class_name: String,
        trait_name: String,
        reason: String,
    },
    /// プロトコルを継承しようとした（`class Foo(MyProtocol):` はエラー）。
    // TODO(reserved): 未発火の診断（Protocol 継承チェック未配線）。実装時に allow を外す。
    #[allow(dead_code)]
    ProtocolInheritance {
        class_name: String,
        protocol_name: String,
    },
    /// `Undefined` リテラルを変数に代入しようとした。
    /// 条件判定・型アノテーション・引数としての使用は許可される。
    AssignUndefined,
    /// `gen` 本体の直下以外で `yield` を書いた（bug_fix.md B13）。
    ///
    /// ⚠⚠ 体裁の問題ではなく、**コルーチン化の前提**。`yield` が自分のフレーム以外に
    /// 現れうると、中断が「`vm::run` を 1 回抜けるだけ」で済まなくなる。
    /// ⚠ 以前はどちらも素通りしていた —— 非 `gen` の `fn` の `yield` は値を捨てて
    ///   `None` を返し、`gen` の中の入れ子 `fn` は呼ばれなければ露見しなかった（実測）。
    YieldOutsideGenerator,
    /// 既にアクセス可能なスコープに同名の変数が存在する状態で再宣言しようとした。
    VariableRedeclaration {
        name: String,
    },
    /// `Result[T, E]` の Ok 型と Err 型が同一または相互に is 判定が成立する。
    ResultSameTypes {
        ok_type: InferredType,
        err_type: InferredType,
    },
    /// 交差型の構成型間で同名のフィールドまたはメソッドが競合している（型・アクセス属性が不一致など）。
    IntersectionMemberConflict {
        member_name: String,
        type_a: String,
        type_b: String,
        reason: String,
    },
    /// 交差型の型ガード節で指定した型が、交差型の構成型制約を満たさない。
    IntersectionGuardTypeFails {
        guard_type: String,
        intersection_type: String,
        reason: String,
    },
    // ── 妥当性検査（タスク 3.4）──────────────────────────────────────────────
    //
    // ⚠ 整合性検査（3 分類）とは**別系統**。「2 つの型が適合するか」ではなく
    //   「名前が在るか・個数が合うか・定義自身が成り立つか」を見る。
    /// 算術・ビット演算の被演算子の型が演算できない組み合わせ（Kind 3・タスク 4.4）。
    ///
    /// ⚠ 以前は順序比較（`<` `>` `<=` `>=`）だけを検査しており、`1 + "s"` のような
    /// **最も頻出の型エラー**が実行時まで判らなかった。
    IncompatibleBinOp {
        op: String,
        left: InferredType,
        right: InferredType,
    },
    /// 複合代入 `x <op>= v` の**演算結果**が左辺の宣言型へ代入できない（D-8・タスク 5.1）。
    ///
    /// ⚠⚠ 右辺 `v` を左辺型と直接照合してはいけない。格納されるのは `v` ではなく
    /// `x <op> v` の**結果**なので、両方向にずれる:
    ///   - `mut s: str = "a"; s += "b"` は右辺も `str` で通るが、
    ///     `mut t: str = "a"; t *= 3` は右辺が `int` でも**正しい**（`str * int` は `str`）
    ///   - 逆に `__add__` が左辺と違う型を返すクラスは、右辺が正しくても**結果が壊れる**
    /// ⇒ 検査 1（Kind 3: `x <op> v` が可能か）→ 結果型 `R` → 検査 2（`R` → `typeof(x)`）。
    CompoundAssignResultMismatch {
        target: String,
        op: String,
        result: InferredType,
        expected: InferredType,
    },
    /// `block_return` / `loop_yield` / `yield` の値が囲み構文の宣言型と合わない
    /// （タスク 5.2）。
    ///
    /// ⚠ `keyword` はどの構文かを文言に出すため（3 つとも同じ検査を通る）。
    BlockExprValueMismatch {
        keyword: String,
        expected: InferredType,
        got: InferredType,
    },
    /// 添字まわりの型不一致（タスク 5.2b）。添字の型・スライス境界・添字代入の値を
    /// **1 つの種類**で表す。
    ///
    /// ⚠ `context` に「どこの型か」を入れる（index of ... ／ begin of slice ／
    /// element of ...）。地点ごとに種類を分けると、文言だけ違う枝が 3 本できて
    /// 片方だけ直す形になる。
    SubscriptTypeMismatch {
        context: String,
        expected: InferredType,
        got: InferredType,
    },
    /// 添字アクセスできない型への `obj[i]`（タスク 5.2b）。
    ///
    /// ⚠ 実測: `set` は `'set' object is not subscriptable` で**必ず**実行時エラーになる。
    /// 型検査側は `SetOf(T)` の添字に `T` を返していたので、**嘘の型**が下流へ流れていた。
    NotSubscriptable { container: InferredType },
    /// `match` の `case` パターンが subject と**決して一致しない**型（タスク 5.4）。
    ///
    /// ⚠⚠ これは「型が違う」ではなく「**アームが永久に死ぬ**」という妥当性の指摘。
    /// `UnknownGuardType` と同じ系統で、`==` の異型比較（`False` を返すのが**仕様**）とは
    /// 別物: 比較は「偽」という意味のある答えを返すが、`case` は**到達不能な分岐**になる。
    ///
    /// ⚠ 判定は `==` と同じ昇格ラティス（`uint → int → float`・`bool` は対象外）に従う。
    /// 実測: `match (a: int): case 1.0:` は**一致する**、`case True:` は一致しない。
    CasePatternNeverMatches {
        subject: InferredType,
        pattern: InferredType,
    },
    /// `if` / `while` の条件が `bool` でない（決定 D-12・タスク 5.5）。
    ///
    /// ⚠⚠ Arrow は**真偽性を使わない**。`if 0:` / `if xs:` / `if some_func:` はすべて
    /// 静的エラーで、`if n != 0:` / `if len(xs) > 0:` / `if some_func():` と書く。
    /// 実利は「**常に真になる条件の書き間違い**」（`()` を忘れた `if some_func:` など）を
    /// 静的に捕まえられること。
    ///
    /// ⚠ 実行時の `is_truthy` は**撤去していない**。`not` / `and` / `or` の評価と、
    /// ネイティブ ABI の関数表 export（C ABI なので削除・改名すると FFI が壊れる）で要る。
    ConditionNotBool { keyword: String, got: InferredType },
    /// オーバーロードのどれも**実引数の型**を受け付けない（タスク 5.7）。
    ///
    /// ⚠⚠ [`TypeErrorKind::NoMatchingOverload`] は**個数**だけを見る。個数が合う候補が
    /// 2 つ以上あると、以前はそこで検査を**丸ごと諦めて**いた（`count_matching.len() != 1`
    /// で `return`）。⇒ 個数さえ合えばどんな型でも通る穴になっていた（検体 `C12`）。
    NoOverloadForArgTypes {
        func_name: String,
        got: Vec<InferredType>,
    },
    /// 同じブロックの同名の `fn`（オーバーロードの組）で、ある実引数の配列が前の候補（`other_line` 行）とこの候補の両方に
    /// 合いうる（known_bugs.md #67・`TypeChecker::check_overload_groups`）。呼び出しは書いた順で先の候補を選ぶので、この候補は
    /// その実引数では選ばれない。仮引数の型・名前・`let` / `mut`・戻り値の型だけが違う組、既定値で個数が重なる組、型が部分型で
    /// 重なる組（`Sized` と `list[int]`・2026-11-27 の利用者の決定）、要素の型だけが違う容器（空の容器が両方に合い、実行時の照合は
    /// 外側しか見ない）は、どれもこのエラー。`other_line` が 0 なら、比べた相手はフィールドから合成した `__init__`。
    OverloadNotDistinguishable {
        func_name: String,
        other_line: usize,
    },
    /// 単項演算子の被演算子が演算できない型（タスク 7.1・検体 `O6`）。
    ///
    /// ⚠ 実測: `-` は `int` / `float` / `complex` のみ（**`bool` も不可**）、
    /// `~` は `int` のみ。`not` は何にでも使える（`eval_truthy` を通る）。
    IncompatibleUnaryOp { op: String, operand: InferredType },
    /// 呼び出せない型の呼び出し（タスク 7.1・検体 `C13`）。
    ///
    /// ⚠ クラスは `__call__` を定義できるので素通しする。
    NotCallable { ty: InferredType },
    /// 反復できない型の `for`（タスク 7.1・検体 `K3`）。
    ///
    /// ⚠ 静的に出すのは、確実に反復できない型（`int` / `float` / `complex` / `bool` / `None` と、`__iter__` も
    /// `__getitem__` も要求しない protocol）だけ。`dict` は反復できる（キーが出る・Python と同じ）。
    /// 規則の表は `TypeChecker::check_iterable`（`infer/containers.rs`）。
    NotIterable { ty: InferredType },
    /// `except` の型が例外クラスでない（タスク 7.1・検体 `E2`）。
    ///
    /// ⚠ 「アームが永久に死ぬ」系統（3.4 の `UnknownGuardType` と同じ）。
    ExceptNotError { type_name: String, reason: &'static str },
    /// `except Error`（フェーズ10 10-19）。`Error` は例外が実装する trait で、`except` には書かない。
    /// すべての例外を捕まえるのは `except Exception`（`Exception` はすべての例外の基底）。
    ExceptOnErrorTrait,
    /// `=>` キャストが**成功しうる組み合わせを 1 つも持たない**（タスク 7.3・検体 `T1`）。
    CastCanNeverSucceed { from: InferredType, to: String, reason: String },
    /// `mustbe` が**成功しうる値を 1 つも持たない**（タスク 7.3・検体 `T2`）。
    MustBeCanNeverSucceed { from: InferredType, to: InferredType },
    /// `len()` の引数が大きさを持たない型（タスク 7.4）。
    ///
    /// ⚠ 「大きさを持つ型」は `InferredType` に無いので、専用の文言にする
    /// （`expects 'str'` のような**嘘の期待型**を出さないため）。
    NotSized { ty: InferredType },
    /// 存在しないメンバーへのアクセス（タスク 7.5・検体 `M1` / `M2`）。
    ///
    /// ⚠⚠ Arrow は「**すべてのフィールドはクラス本体で宣言しなければならない**」
    /// （実行時の文言）ので、クラスのメンバー集合は**静的に確定する**。
    /// ⚠ メンバー情報を 1 つも持たないクラス（組み込みの `slice`・関数内で宣言した `enum`・
    /// テンプレート型変数）は「開いている」とみなして素通しする。
    NoSuchMember { class_name: String, member: String },
    /// 2 つ以上の trait から継いだ同じ名前のフィールドを、無修飾（`obj.hp`）で読み書きした（open_bugs.md #43・2026-12-15 の
    /// 利用者の決定「①」）。フィールドは trait ごとに別々のスロットで、`obj::Creature.hp` / `obj::Item.hp` で書き分ける。
    AmbiguousTraitField { class_name: String, field: String, traits: Vec<String> },
    /// 異型の等値比較（`==` / `!=` / `in`）（決定 D-15・タスク 7.6）。
    ///
    /// ⚠⚠ **タスク 4.4 では「仕様だから」と撤回した検査。** 7.6 で実測し直したところ、
    /// その仕様を主張しているのは**例題 1 ファイル**（`equality_numeric_promotion.ar`）だけで、
    /// 全比較地点 237 のうち移行が要るのは **10 箇所（4.2%）**だと判った。
    /// ⇒ コスト見積もりが過大だったので決定を覆した。
    ///
    /// ⚠ 数値族（`int`/`float`/`complex`）は相互に許す（実行時が昇格ラティスで比べるため）。
    /// ⚠ クラスは `__eq__` の**宣言された引数型**で判定する（変種 C）。
    CrossTypeEquality { op: String, left: InferredType, right: InferredType },
    /// 型ガード（`is T` / `match ... is T`）の型名が存在しない。
    ///
    /// ⚠⚠ これを検査しないと**アームが永久に死ぬ**うえ、アームの中では対象がその
    /// 存在しないクラスへ絞り込まれるので**メンバーアクセスが全て無検査**になる（検体 X6）。
    UnknownGuardType { type_name: String },
    /// **どこにも無い名前**を読んでいる（フェーズ10 10-12）。以前は静的に通り、実行時の `NameError` だった。
    ///
    /// ⚠ 判定は保守的（`type_check::names` の doc）。プログラムのどこかで束縛される名前・組み込みの名前・
    ///   クラスや関数の名前は通す。
    UndefinedName { name: String },
    /// クラスのメンバー（フィールド・`const`・`static mut`・メソッド）を**裸の名前で**読んでいる
    /// （name_scope_plan.md の 1-3）。実行時は `NameError`。メンバーは `self.x` / `C.K` で読む。
    BareClassMember {
        name: String,
        class_name: String,
        /// 書くべき形（`self.font` / `C.K`）。
        spelled: String,
    },
    /// 関数の外（モジュールの最上位・最上位のブロックの中）の `static mut`（open_bugs.md #49）。以前は静的に通り、実行時の
    /// `VmForceError` だった。最上位の変数はもともと 1 つしかないので `static` の意味が無い（`mut` と書く）。
    /// ⚠ 関数・メソッドの本体（呼び出しをまたいで共有する変数）とクラスの本体（クラスの変数）では書ける。
    StaticOutsideFunction { name: String },
    /// 関数・`gen`・メソッドの本体の**入れ子のブロック**（`if` / `for` / `while` / `match` / `block:` / `try` の本体・制御構文の式の
    /// 本体）の `static mut`（open_bugs.md #59・利用者の決定 2026-12-14「本体の直下にしか書けない」）。以前は静的に通り、関数を
    /// 呼ぶと `VmForceError` だった（VM は本体の直下の `static` だけを前もって控える）。
    StaticInNestedBlock { name: String },
    /// 型ガード（`is T`）で**判定できない型**（フェーズ10 10-10）。
    ///
    /// 実行時の `is` は値の外側の種類（とクラス名）しか見ないので、`x is list[int]` は「`list` か」しか
    /// 確かめられない。それなのにアームの中では `list[int]` へ絞り込まれる（要素が `str` でも通る）ので弾く。
    /// ⚠ テンプレートの具体化（`is Stack[int]`）は単相化した具体クラスそのものなので判定できる（こちらは通す）。
    GuardTypeNotTestable {
        /// 書かれた型（`list[int]` など）。
        type_name: String,
        /// 代わりに書ける外側の型（`list` など）。無ければ `None`。
        outer: Option<String>,
    },
    /// **型引数を取らない型に `[...]` が付いている**（タスク 9.7）。
    ///
    /// ```arrow
    /// let x: str[int] = "s"       // ⛔ str はテンプレートではない
    /// ```
    ///
    /// ⚠⚠ **以前は `parse_type_expr` が `[...]` を読み飛ばして捨てていた**ので、
    /// `str[int]` が `str` になって黙って通っていた。9.7 でパーサが弾くようにしたが、
    /// パーサは import 先のテンプレートを知らないため
    /// `let b: Box[int]`（`Box` は別モジュール）まで**パースエラー**にしてしまった。
    /// ⇒ 判定をここへ移した。レジストリは import 本体も収集しているので正しく決まる。
    /// 総称の protocol の型引数の個数が宣言と違う（素の名前 `Holder` も・pandas_import_plan.md の 6-5）。
    ProtocolTypeArgCount {
        name: String,
        expected: usize,
        got: usize,
        ann: String,
        what: String,
    },
    TypeTakesNoTypeArgs {
        /// 型引数を付けられた名前（`str` など）。
        name: String,
        /// それを含む注釈全体（`str[int]` など）。
        ann: String,
        /// どこの注釈か。
        what: String,
    },
    /// **注釈に書かれた型名が存在しない**（タスク 8.5）。
    ///
    /// ```arrow
    /// let xs: list[Foo] = []      // ⛔ Foo というクラスはどこにも無い
    /// ```
    ///
    /// ⚠⚠ 右辺と食い違ったときにしか露見しなかった。空リテラル（`list[Never]`）は
    /// 任意の `list[T]` へ上位互換なので、この形では**注釈が丸ごと嘘のまま通っていた**。
    ///
    /// ⚠ 起票時は「妥当性検査（タスク 3.4）が弾く」と書いていたが、**そのような検査は
    /// 無かった**。3.4 が作った `UnknownGuardType` は `is` / `except` / `match` の
    /// **ガード位置**専用で、注釈位置は対象外だった。
    UnknownTypeName {
        /// 見つからなかった名前。
        name: String,
        /// それを含む注釈全体（`list[Foo]` など）。
        ann: String,
        /// どこの注釈か。
        what: String,
    },
    /// **Arrow のモジュールに無いメンバー**の属性（`deep.nothing`・2026-10-02）。実行時は `AttributeError`。
    ///
    /// ⚠ メンバーは宣言・import の束縛（再エクスポート・CPython 準拠）・どこかで import される
    ///   サブモジュール。そのどれでもない名前だけがエラー。
    /// ⚠ 外部言語のスタブ・エディタ（import 先を読めていない）では出さない
    ///   （`InferredType::Namespace` の 2 つ目が `None`）。
    ModuleHasNoMember {
        /// モジュールの名前（`lib.deep`）。
        module: String,
        /// 見つからなかったメンバー。
        member: String,
    },
    /// **import していないモジュールの型名**（`let t: util.Tag`・2026-10-02）。
    ///
    /// ⚠ 型はプログラム全体の表に修飾名で載るので、以前は「import したモジュールが import した」
    ///   モジュールの型まで、このファイルが import していなくても書けた。
    /// ⚠ 注釈・型テスト（`is` / `mustbe` / `case` / `except`）で出す。値としての `util.Tag(1)` は
    ///   もともと `name 'util' is not defined`。
    UnimportedModuleType {
        /// 書いた型名（`util.Tag`）。
        name: String,
        /// その型のモジュール（`util`）。
        module: String,
        /// このファイルがそのモジュールを別の名前で import していれば、その名前（`t`）。
        alias: Option<String>,
    },
    /// **Arrow のモジュールに無い名前**の `from … import`（2026-10-02）。
    /// [`TypeErrorKind::ModuleHasNoMember`] の `from` 版。実行時は `ImportError`。
    CannotImportName {
        /// モジュールの名前（`lib.deep`）。
        module: String,
        /// 見つからなかった名前（モジュールの名前にも、サブモジュールにも無い）。
        name: String,
    },
    /// **注釈位置に素の容器型**（`list` / `dict` / `set` / `fixed_list` /
    /// `list_like` / `tuple`）が書かれている（タスク 8.1・案 A）。
    ///
    /// ⚠⚠ 素の容器型は要素型が `Unresolved`（＝**万能受容体**）になるため、
    /// `append` の引数・`for` の要素・添字の結果の検査が**すべて消える**。
    /// 根本原因①の最後の入口で、**利用者が自分の意思で型検査を無効化できる唯一の綴り**
    /// だった。
    ///
    /// ⚠ **型テスト位置（`is` / `mustbe` / `case`）では出さない。** そこでの
    /// `x is list` は「list かどうか」を問う正しい用法。
    BareContainerAnnotation {
        /// 書かれていた綴り（`list` など）。
        ann: String,
        /// どこの注釈か（`variable 'xs'` / `parameter 'v' of function 'f'` など）。
        what: String,
    },
    /// `Ptr[T]` の要素に C の型でも構造体でもない型を書いた（`Ptr[int]` / `Ptr[str]`・ffi_value_exchange_plan.md 3-3）。
    /// ⚠ Arrow の `int` / `float` は C の幅を持たないので、指す先を読めない。
    PtrElemNotCType {
        /// 書かれていた要素の型。
        elem: InferredType,
        /// どこの注釈か。
        what: String,
    },
    /// `py_list` / `py_dict` / `py_set` の要素に Arrow の list / dict / set を書いた（`py_list[list[int]]`・pandas_import_plan.md の
    /// D-12・2-7）。中身は CPython のオブジェクトなので、Arrow のコレクションを置けない。`py_list[py_list[int]]` と書く。
    ArrowCollectionInPython {
        /// 書かれていた要素の型（`list[int]`）。
        elem: InferredType,
        /// どこの注釈か。
        what: String,
    },
    /// Arrow の list / dict / set（とそれを持つ tuple）をキャストせずに Python へ渡した（pandas_import_plan.md の D-12・2-11）。
    /// コピーになるので Python の書き換えが戻らない。`=> py_list[int]` などで写す（リテラルも同じ）。
    ArrowCollectionToPython {
        /// 渡した値の型（`list[int]`）。
        got: InferredType,
        /// 写す先の型（`py_list[int]`）。
        convert_to: InferredType,
        /// どこへ渡したか（`argument 1 of np.array` など）。
        context: String,
    },
    /// `Ptr` に無いメソッド、またはその要素型ではできない操作（`Ptr[void].to_list()` / `Ptr[int32].to_bytes()`・3-3）。
    /// ⚠ アドレスを取り出す手段は無い（D-3）。
    PtrMethodUnavailable {
        /// レシーバの型（`Ptr[int32]`）。
        ptr_ty: InferredType,
        method: String,
        /// できない理由と、代わりに書けるもの。
        reason: String,
    },
    /// `enum` のバリアント値が `int` でない。
    ///
    /// ⚠ 実行時の `build_enum_classes` も同じ検査をするが、**定義が実行されない経路**
    /// （呼ばれない関数の中の `enum`）では見逃していた（検体 N2）。
    EnumVariantNotInt {
        enum_name: String,
        variant: String,
        got: String,
    },
}

// ---------------------------------------------------------------------------
// StaticTypeWarning
// ---------------------------------------------------------------------------

/// 静的型検査で収集される警告の種別。
#[derive(Debug, Clone)]
pub enum TypeWarningKind {
    /// 関数の戻り値型にプロトコルを使用した（使い勝手が悪いため推奨しない）。
    ProtocolReturnType {
        func_name: String,
        protocol_name: String,
    },
    /// Protocol 型変数を含む関数が部分コンパイル対象になったが、スキップされた。
    // TODO(reserved): 未発火の診断（部分コンパイルスキップ警告未配線）。実装時に allow を外す。
    #[allow(dead_code)]
    ProtocolSkippedCompile {
        func_name: String,
        protocol_name: String,
    },
    /// 交差型の構成型間に同名の同一メンバーが存在する（重複）。
    IntersectionMemberDuplicate {
        member_name: String,
        type_a: String,
        type_b: String,
    },
    /// 交差型を含む関数が部分コンパイル対象になったが、スキップされた。
    IntersectionSkippedCompile {
        func_name: String,
    },
    /// `mustbe コレクション[T]` の要素型は実行時にチェックされない。
    MustBeElemTypeUnchecked {
        guard_type: String,
        outer_type: String,
    },
    /// `mustbe function[...]->R` のシグネチャは実行時にチェックされない。
    MustBeFunctionSignatureUnchecked {
        guard_type: String,
    },
}

/// 静的型検査で収集される警告情報。
#[derive(Debug, Clone)]
pub struct StaticTypeWarning {
    pub kind: TypeWarningKind,
    pub span: Option<Span>,
}

impl StaticTypeWarning {
    pub fn detail_str(&self) -> String {
        match &self.kind {
            TypeWarningKind::ProtocolReturnType { func_name, protocol_name } => format!(
                "function {} returns protocol type {}; consider returning a concrete type instead",
                hl_q(func_name), hl_q(protocol_name)
            ),
            TypeWarningKind::ProtocolSkippedCompile { func_name, protocol_name } => format!(
                "function {} uses protocol type {} and cannot be compiled to native code",
                hl_q(func_name), hl_q(protocol_name)
            ),
            TypeWarningKind::IntersectionMemberDuplicate { member_name, type_a, type_b } => format!(
                "intersection has duplicate member {} defined in both {} and {}; only one will be used",
                hl_q(member_name), hl_q(type_a), hl_q(type_b)
            ),
            TypeWarningKind::IntersectionSkippedCompile { func_name } => format!(
                "function {} uses Intersection type and cannot be compiled to native code",
                hl_q(func_name)
            ),
            TypeWarningKind::MustBeElemTypeUnchecked { guard_type, outer_type } => format!(
                "`mustbe {}` only checks that the value is a `{}` at runtime; element type is not verified",
                hl_q(guard_type), hl_q(outer_type)
            ),
            TypeWarningKind::MustBeFunctionSignatureUnchecked { guard_type } => format!(
                "`mustbe {}` only checks that the value is callable at runtime; signature is not verified",
                hl_q(guard_type)
            ),
        }
    }
}

impl std::fmt::Display for StaticTypeWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const Y: &str = "\x1b[33m";
        const X: &str = "\x1b[0m";
        let loc = match &self.span {
            Some(span) => format!("{span}"),
            None => "\x1b[33m<unknown>\x1b[0m".to_string(),
        };
        write!(f, "{loc}: {Y}Warning{X}: {}", self.detail_str())
    }
}

// ---------------------------------------------------------------------------
// StaticTypeError
// ---------------------------------------------------------------------------

/// 静的型検査で収集されるエラー情報。エラー種別とソース位置を保持する。
#[derive(Debug, Clone)]
pub struct StaticTypeError {
    pub kind: TypeErrorKind,
    pub span: Option<Span>,
}

impl StaticTypeError {
    /// 互換性のない型同士の比較エラーを生成するファクトリ関数。
    pub(super) fn incompatible_cmp(
        lhs: InferredType,
        rhs: InferredType,
        op: &'static str,
        span: Span,
    ) -> Self {
        Self {
            kind: TypeErrorKind::IncompatibleComparison { lhs, rhs, op },
            span: Some(span),
        }
    }

    /// イミュータブル変数への代入エラーを生成するファクトリ関数。
    pub(super) fn assign_immutable(name: &str, span: Span) -> Self {
        Self {
            kind: TypeErrorKind::AssignToImmutable {
                name: name.to_string(),
            },
            span: Some(span),
        }
    }

    /// エラーが発生したファイル名を返す。スパン情報がない場合は `"<unknown>"` を返す。
    pub fn file_str(&self) -> String {
        match &self.span {
            Some(span) if span.line != 0 && !span.file.is_empty() => span.file.to_string(),
            _ => "<unknown>".to_string(),
        }
    }

    /// エラー発生位置の行番号と列番号を `"行:列"` 形式で返す。不明な場合は `"-"` を返す。
    pub fn line_col_str(&self) -> String {
        match &self.span {
            Some(span) if span.line != 0 => format!("{}:{}", span.line, span.col),
            _ => "-".to_string(),
        }
    }

    /// エラー種別の固定文字列 `"StaticTypeError"` を返す。
    pub fn error_type_str(&self) -> &'static str {
        "StaticTypeError"
    }

    /// エラーの詳細メッセージ文字列を ANSI エスケープシーケンス付きで返す。
    pub fn detail_str(&self) -> String {
        match &self.kind {
            TypeErrorKind::IncompatibleComparison { lhs, rhs, op } => format!(
                "cannot compare {} and {} with {}", hl_q(lhs), hl_q(rhs), hl_bt(op)
            ),
            TypeErrorKind::MutatingMethodOnImmutable { method, root_name } => format!(
                "cannot call {} on {} — it is immutable",
                hl_q(method), hl_q(root_name)
            ),
            TypeErrorKind::AssignToImmutable { name } => format!(
                "cannot assign to immutable variable {}", hl_q(name)
            ),
            TypeErrorKind::ImmutablePythonObject { name, binding } if *binding == "parameter" => format!(
                "parameter {} receives a Python object, so it must be declared {} — Python code can change it \
                 through other references",
                hl_q(name), hl_bt("mut")
            ),
            // 合成した `__init__` の仮引数（`let` のフィールド・open_bugs.md #70）
            TypeErrorKind::ImmutablePythonObject { name, binding } if *binding == "field" => format!(
                "field {} holds a Python object, so it must be declared {} — Python code can change it through other \
                 references",
                hl_q(name), hl_bt("mut")
            ),
            // 暗黙の束縛（D-11・2-10）
            TypeErrorKind::ImmutablePythonObject { name, binding } if *binding == "for" => format!(
                "loop variable {} receives a Python object, so it must be declared {} — Python code can change it \
                 through other references",
                hl_q(name), hl_bt(&format!("for mut {name} in ..."))
            ),
            TypeErrorKind::ImmutablePythonObject { name, binding } if *binding == "except" => format!(
                "{} receives a Python exception (a Python object), so it must be bound with {} — Python code can \
                 change it through other references",
                hl_q(name), hl_bt(&format!("as mut {name}"))
            ),
            TypeErrorKind::ImmutablePythonObject { name, binding } => format!(
                "{} holds a Python object, which cannot be bound with {} — Python code can change it through other \
                 references; bind it with {}",
                hl_q(name), hl_bt(binding), hl_bt("mut")
            ),
            TypeErrorKind::CallArgCountMismatch { func_name, expected_min, expected_max, got, keyword_variadic } => {
                let base = if expected_min == expected_max {
                    format!("{} takes {expected_min} argument(s) but {got} were given", hl_q(func_name))
                } else {
                    format!("{} takes {expected_min} to {expected_max} argument(s) but {got} were given", hl_q(func_name))
                };
                if *keyword_variadic {
                    format!("{base}; pass the variadic values as {}", hl_bt("... = a, b"))
                } else {
                    base
                }
            }
            TypeErrorKind::CallArgTypeMismatch { func_name, param_index, expected, got } => {
                // ⚠ `param_index == usize::MAX` は**可変長引数**を表す番兵（`check_call_args`）。
                //    そのまま出すと `argument 18446744073709551615 of ...` になる
                //    （タスク 5.2c で可変長の検査が効くようになって初めて表に出た）。
                let which = if *param_index == usize::MAX {
                    "the variadic argument".to_string()
                } else {
                    format!("argument {param_index}")
                };
                // `str` を `bytes` の引数（C の `const char*` など）へ渡したら、文字コードを書かせる（D-13・4-3）。
                // 黙って UTF-8 にすると、Shift-JIS などのライブラリで文字化けが黙って起きるため。
                let mentions_bytes = |t: &InferredType| match t {
                    InferredType::Bytes => true,
                    InferredType::Union(ts) => ts.contains(&InferredType::Bytes),
                    _ => false,
                };
                let hint = if *got == InferredType::Str && mentions_bytes(expected) {
                    "; encode the str with the encoding the library expects (e.g. s.encode(\"utf-8\") or s.encode(\"cp932\"))"
                } else {
                    ""
                };
                format!(
                    "{which} of {} expects {} but got {}{hint}",
                    hl_q(func_name), hl_q(expected), hl_q(got)
                )
            }
            TypeErrorKind::MissingParamTypeAnn { func_name, param_name } => format!(
                "parameter {} of function {} is missing a type annotation",
                hl_q(param_name), hl_q(func_name)
            ),
            TypeErrorKind::MissingReturnTypeAnn { func_name } => format!(
                "function {} is missing a return type annotation", hl_q(func_name)
            ),
            TypeErrorKind::MissingReturn { func_name, expected } => format!(
                "missing return statement: {} is declared to return {} but can reach the end of its body, where it would return None",
                hl_q(func_name),
                hl_q(&expected.to_string())
            ),
            TypeErrorKind::UnknownKeywordArg { func_name, arg_name } => format!(
                "{} has no parameter named {}", hl_q(func_name), hl_q(arg_name)
            ),
            TypeErrorKind::NoMatchingOverload { func_name, got, available } => {
                let avail = available.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ");
                format!("no overload of {} takes {got} argument(s) (overloads take: {avail})", hl_q(func_name))
            }
            TypeErrorKind::SelfTypeMismatch { method, param_name, expected_class, got_class } => format!(
                "parameter {} of {} expects {} = {} but got {}",
                hl_q(param_name), hl_q(method), hl_q("Self"), hl_q(expected_class), hl_q(got_class)
            ),
            TypeErrorKind::SpreadArgNotIterable { got, kw } => {
                if *kw {
                    format!(
                        "`**` in a call expects a {}, not {}",
                        hl_bt("dict"),
                        hl_q(got)
                    )
                } else {
                    // ⚠ 呼び出し引数と列リテラル（`[*a]` / `(*a,)` / `{*a}`）で共有する
                    //   文言なので、どちらでも通じる言い方にする。
                    format!("`*` expects an iterable, not {}", hl_q(got))
                }
            }
            TypeErrorKind::DictSpreadNotADict { got } => format!(
                "`**` in a dict literal expects a {}, not {}",
                hl_bt("dict"),
                hl_q(got)
            ),
            TypeErrorKind::OperationOnAny { op } => format!(
                "cannot apply {} to {} — explicit downcast required", hl_bt(op), hl_q("Any")
            ),
            TypeErrorKind::OperationOnUnion { union_type, op } => format!(
                "cannot apply {} to {} — explicit downcast required", hl_bt(op), hl_q(union_type)
            ),
            TypeErrorKind::IsNotOnNonUnion { var_name, var_type } => format!(
                "{} type guard on {} requires a Union or Optional type, but got {}",
                hl_q("is not"), hl_q(var_name), hl_q(var_type)
            ),
            TypeErrorKind::CallMutParamWithImmutableArg { func_name, param_name } => format!(
                "parameter {} of {} expects a mutable argument, but got an immutable value",
                hl_q(param_name), hl_q(func_name)
            ),
            TypeErrorKind::InvalidDecorator { reason } => format!(
                "invalid decorator: \x1b[1;35m{reason}\x1b[0m"
            ),
            TypeErrorKind::TupleUnpackMissingQualifier { name } => format!(
                "variable {} in tuple unpack requires {} or {} qualifier",
                hl_q(name), hl_bt("let"), hl_bt("mut")
            ),
            TypeErrorKind::TupleUnpackArityMismatch { tuple_len, target_count, has_wildcard } => {
                if *has_wildcard {
                    format!("tuple unpack has \x1b[1;35m{target_count}\x1b[0m variable(s) but tuple has only \x1b[1;35m{tuple_len}\x1b[0m element(s)")
                } else {
                    format!("tuple unpack expects \x1b[1;35m{target_count}\x1b[0m element(s) but tuple has \x1b[1;35m{tuple_len}\x1b[0m")
                }
            }
            TypeErrorKind::AssignToImmutableField { field_name, class_name } => format!(
                "cannot assign to immutable field {} of class {}", hl_q(field_name), hl_q(class_name)
            ),
            TypeErrorKind::AssignToConst { owner, member } => format!(
                "cannot assign to const {}",
                hl_q(&format!("{owner}.{member}"))
            ),
            TypeErrorKind::ModifyConst { owner, member } => format!(
                "cannot modify the contents of const {}",
                hl_q(&format!("{owner}.{member}"))
            ),
            TypeErrorKind::ModifyLetField { class_name, field_name } => format!(
                "cannot modify the contents of immutable field {} of class {}", hl_q(field_name), hl_q(class_name)
            ),
            TypeErrorKind::VarTypeMismatch { name, expected, got } => format!(
                "{} is declared {} but initialized with {}",
                hl_q(name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            TypeErrorKind::ReturnTypeMismatch { func_name, expected, got } => format!(
                "{} is declared to return {} but returns {}",
                hl_q(func_name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            TypeErrorKind::FieldTypeMismatch { field_name, class_name, expected, got } => format!(
                "field {} of class {} is declared {} but got {}",
                hl_q(field_name),
                hl_q(class_name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            TypeErrorKind::PrivateAccessError { member_name, class_name } => format!(
                "{} is private and cannot be accessed outside {}", hl_q(member_name), hl_q(class_name)
            ),
            TypeErrorKind::ProtectedAccessError { member_name, class_name } => format!(
                "{} is protected and cannot be accessed outside {} or its subclasses",
                hl_q(member_name), hl_q(class_name)
            ),
            TypeErrorKind::StaticMethodOnInstance { method_name, class_name } => format!(
                "static method {} must be called on {}, not an instance",
                hl_q(method_name), hl_bt(class_name)
            ),
            TypeErrorKind::ExprMayEndWithoutValue { keyword, expected } => format!(
                "the {} expression is declared {} but can end without a value (where it would be None): give every path a {} \
                 (and an {} / a {} arm for {} / {}), or declare {}",
                hl_bt(keyword),
                hl_q(&format!("->{expected}")),
                hl_bt("block_return"),
                hl_bt("else"),
                hl_bt("case _"),
                hl_bt("if"),
                hl_bt("match"),
                hl_q(&format!("->Option[{expected}]"))
            ),
            TypeErrorKind::NegativeUInt { value } => format!(
                "a {} cannot hold a negative value ({value})",
                hl_bt("uint")
            ),
            TypeErrorKind::MisplacedJump { keyword, place } => {
                format!("{} cannot be used here: {}", hl_bt(keyword), place)
            }
            TypeErrorKind::BlockReturnInLoopExpr => format!(
                "{} cannot be used directly in a {} or {} expression body; use {} to accumulate values or nest inside an {} / {} / {} expression",
                hl_bt("block_return"), hl_bt("for"), hl_bt("while"),
                hl_bt("loop_yield"), hl_bt("if"), hl_bt("match"), hl_bt("block:")
            ),
            TypeErrorKind::InvalidRaiseType { got } => format!(
                "{} expects an instance implementing trait {}, but got {}",
                hl_bt("raise"), hl_q("Error"), hl_q(got)
            ),
            TypeErrorKind::FieldDefaultNotAllowed { field_name, kind } => format!(
                "{} field {} cannot have a default value in the class declaration; only {} or {} fields may have defaults",
                hl_bt(kind), hl_q(field_name), hl_bt("const"), hl_bt("static mut")
            ),
            TypeErrorKind::DirectFreezeCall => format!(
                "{} cannot be called directly; use the {} keyword instead",
                hl_bt("__freeze__"), hl_bt("freeze")
            ),
            TypeErrorKind::ProtocolInstantiation { protocol_name } => format!(
                "cannot instantiate protocol {}; protocols are for type-checking only",
                hl_q(protocol_name)
            ),
            TypeErrorKind::ProtocolConformanceFailed { type_name, protocol_name, reason } => format!(
                "type {} does not satisfy protocol {}: {}",
                hl_q(type_name), hl_q(protocol_name), reason
            ),
            TypeErrorKind::ParamDefaultTypeMismatch { func_name, param_name, expected, got } => format!(
                "default value of parameter {} of {} is declared {} but got {}",
                hl_q(param_name),
                hl_q(func_name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            TypeErrorKind::TemplateMissingTypeArgs { name } => format!(
                "template {} must be called with explicit type arguments (e.g. {})",
                hl_q(name),
                hl_q(&format!("{name}[T](...)"))
            ),
            TypeErrorKind::SelfReferentialField { class_name, field_name } => format!(
                "field {} of class {} cannot hold {} by value (the structure would be infinitely nested);                  wrap it — {} or {} — so the nesting can terminate",
                hl_q(field_name), hl_q(class_name), hl_q(class_name),
                hl_q(&format!("Option[{class_name}]")), hl_q(&format!("list[{class_name}]"))
            ),
            TypeErrorKind::CodeEscapesMetafunction { name } => format!(
                "{} cannot hold a {} value — `code:` fragments exist only while the compile-time expander runs, so they cannot be bound outside a metafunction",
                hl_q(name), hl_q("Code")
            ),
            TypeErrorKind::FfiUnsupported { what, function, reason } => format!(
                "{what} {} cannot be used from Arrow yet: {reason}",
                hl_q(function)
            ),
            TypeErrorKind::ObjectCallInArrow => format!(
                "{} cannot be called from Arrow code — it is available only in Python modules ({}); {} can still be used as a type ({})",
                hl_q("object()"), hl_q("import[py]"), hl_q("object"), hl_q("x is object")
            ),
            TypeErrorKind::UnexpandedMemberDecorator { type_name, decorator } => format!(
                "decorator {} on a member of {} was not expanded (the compile-time expander does not run in the REPL or the debugger, and a module that uses metafunctions must be imported at the top level)",
                hl_q(decorator), hl_q(type_name)
            ),
            TypeErrorKind::VirtualMethodInClass { class_name, method_name } => format!(
                "class {} cannot declare virtual method {} (a `...` body);                  virtual methods belong to traits — give it a real body,                  or move the declaration into a trait that {} implements",
                hl_q(class_name), hl_q(method_name), hl_q(class_name)
            ),
            TypeErrorKind::TraitConformanceFailed { class_name, trait_name, reason } => format!(
                "class {} does not satisfy trait {}: {}",
                hl_q(class_name), hl_q(trait_name), reason
            ),
            TypeErrorKind::ProtocolInheritance { class_name, protocol_name } => format!(
                "class {} cannot inherit from protocol {}; use protocol type annotations instead",
                hl_q(class_name), hl_q(protocol_name)
            ),
            TypeErrorKind::YieldOutsideGenerator => format!(
                "{} is only allowed directly inside a {} function",
                hl_bt("yield"), hl_bt("gen")
            ),
            TypeErrorKind::AssignUndefined => format!(
                "cannot assign {} to a variable; {} can only be used in conditions and type annotations",
                hl_bt("Undefined"), hl_bt("Undefined")
            ),
            TypeErrorKind::VariableRedeclaration { name } => format!(
                "variable {} is already declared in an accessible scope",
                hl_q(name)
            ),
            TypeErrorKind::ResultSameTypes { ok_type, err_type } => format!(
                "Result[{}, {}]: Ok type and Err type must be different",
                hl_q(ok_type), hl_q(err_type)
            ),
            TypeErrorKind::IntersectionMemberConflict { member_name, type_a, type_b, reason } => format!(
                "intersection member {} from {} and {} conflict: {}",
                hl_q(member_name), hl_q(type_a), hl_q(type_b), reason
            ),
            TypeErrorKind::IntersectionGuardTypeFails { guard_type, intersection_type, reason } => format!(
                "type {} used in type guard does not satisfy {}: {}",
                hl_q(guard_type), hl_q(intersection_type), reason
            ),
            TypeErrorKind::IncompatibleBinOp { op, left, right } => format!(
                "unsupported operand types for {}: {} and {}",
                hl_q(op), hl_q(&left.to_string()), hl_q(&right.to_string())
            ),
            TypeErrorKind::CompoundAssignResultMismatch { target, op, result, expected } => format!(
                "{} on {} produces {} but {} is declared {}",
                hl_q(op), hl_q(target), hl_q(&result.to_string()),
                hl_q(target), hl_q(&expected.to_string())
            ),
            TypeErrorKind::BlockExprValueMismatch { keyword, expected, got } => format!(
                "{} expects {} but got {}",
                hl_q(keyword), hl_q(&expected.to_string()), hl_q(&got.to_string())
            ),
            TypeErrorKind::SubscriptTypeMismatch { context, expected, got } => format!(
                "{} expects {} but got {}",
                context, hl_q(&expected.to_string()), hl_q(&got.to_string())
            ),
            TypeErrorKind::NotSubscriptable { container } => format!(
                "{} is not subscriptable",
                hl_q(&container.to_string())
            ),
            TypeErrorKind::CasePatternNeverMatches { subject, pattern } => format!(
                "case pattern of type {} can never match a subject of type {}; the branch is dead",
                hl_q(&pattern.to_string()), hl_q(&subject.to_string())
            ),
            TypeErrorKind::ConditionNotBool { keyword, got } => format!(
                "the condition of {} must be {}, got {}",
                hl_q(keyword), hl_q("bool"), hl_q(&got.to_string())
            ),
            TypeErrorKind::NoOverloadForArgTypes { func_name, got } => {
                let list = got.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ");
                format!(
                    "no overload of {} accepts argument types ({})",
                    hl_q(func_name), hl_q(&list)
                )
            }
            TypeErrorKind::OverloadNotDistinguishable { func_name, other_line } => {
                let other = if *other_line == 0 {
                    format!("the {} generated from the fields", hl_q("__init__"))
                } else {
                    format!("the one at line {other_line}")
                };
                format!(
                    "this overload of {} cannot be told apart from {other}: some arguments match both, and the earlier one is \
                     always chosen (overloads must differ in the number of arguments or in argument types that no value has in \
                     common)",
                    hl_q(func_name)
                )
            }
            TypeErrorKind::IncompatibleUnaryOp { op, operand } => format!(
                "bad operand type for unary {}: {}",
                hl_q(op), hl_q(&operand.to_string())
            ),
            TypeErrorKind::NotCallable { ty } => {
                format!("{} is not callable", hl_q(&ty.to_string()))
            }
            TypeErrorKind::NotIterable { ty } => {
                format!("{} is not iterable", hl_q(&ty.to_string()))
            }
            TypeErrorKind::ExceptOnErrorTrait => format!(
                "{} in {} is the trait that exceptions implement, not an exception class; write {} to catch every exception",
                hl_q("Error"), hl_bt("except"), hl_bt("except Exception")
            ),
            TypeErrorKind::ExceptNotError { type_name, reason } => format!(
                "{} in {} is {}; the handler can never match",
                hl_q(type_name), hl_bt("except"), reason
            ),
            TypeErrorKind::CastCanNeverSucceed { from, to, reason } => format!(
                "cannot cast {} to {}: {}",
                hl_q(&from.to_string()), hl_q(to), reason
            ),
            TypeErrorKind::MustBeCanNeverSucceed { from, to } => format!(
                "{} can never be {}; the assertion always fails",
                hl_q(&from.to_string()), hl_q(&to.to_string())
            ),
            TypeErrorKind::NotSized { ty } => format!(
                "object of type {} has no {}",
                hl_q(&ty.to_string()), hl_bt("len()")
            ),
            TypeErrorKind::NoSuchMember { class_name, member } => format!(
                "{} has no member {}",
                hl_q(class_name), hl_q(member)
            ),
            TypeErrorKind::AmbiguousTraitField { class_name, field, traits } => format!(
                "unqualified access to field {} of {} is ambiguous: it is inherited from {}; write {}",
                hl_q(field),
                hl_q(class_name),
                traits.iter().map(|t| hl_bt(t)).collect::<Vec<_>>().join(" and "),
                traits.iter().map(|t| hl_bt(&format!("obj::{t}.{field}"))).collect::<Vec<_>>().join(" or ")
            ),
            TypeErrorKind::CrossTypeEquality { op, left, right } => format!(
                "{} between {} and {} can never be true",
                hl_q(op), hl_q(&left.to_string()), hl_q(&right.to_string())
            ),
            // ── 妥当性検査（タスク 3.4）────────────────────────────────────────
            TypeErrorKind::UnknownGuardType { type_name } => format!(
                "unknown type {} in type guard; the branch can never match",
                hl_q(type_name)
            ),
            // `local::` の名前空間にあるのは可変長パラメータの `local::args` だけ（known_bugs.md #22）
            TypeErrorKind::UndefinedName { name } if name.starts_with("local::") => format!(
                "name {} is not defined (`local::` holds only the variadic parameter `local::args`, inside a function \
                 with a `...` parameter)",
                hl_q(name)
            ),
            TypeErrorKind::UndefinedName { name } => format!("name {} is not defined", hl_q(name)),
            TypeErrorKind::BareClassMember { name, class_name, spelled } => format!(
                "name {} is not defined ({} is a member of {}; write `{}`)",
                hl_q(name),
                hl_q(name),
                hl_q(class_name),
                spelled
            ),
            TypeErrorKind::StaticOutsideFunction { name } => format!(
                "`static mut` can only be written in a function or a class body; at the top level of a module write `mut {}`",
                name
            ),
            TypeErrorKind::StaticInNestedBlock { name } => format!(
                "`static mut {}` must be written directly in the function body, not inside a nested block; move it to the top of the body",
                name
            ),
            TypeErrorKind::GuardTypeNotTestable { type_name, outer } => match outer {
                Some(o) => format!(
                    "type guard cannot test {} at runtime (element types are not checked); write `is {}`",
                    hl_q(type_name),
                    o
                ),
                None => format!("type guard cannot test {} at runtime", hl_q(type_name)),
            },
            TypeErrorKind::ProtocolTypeArgCount { name, expected, got: 0, ann, what } => format!(
                "{what} is annotated {} but protocol {} takes {expected} type argument(s); write {} (e.g. {})",
                hl_q(ann),
                hl_q(name),
                hl_q(&format!("{name}[...]")),
                hl_q(&format!("{name}[{}]", vec!["Any"; *expected].join(", ")))
            ),
            TypeErrorKind::ProtocolTypeArgCount { name, expected, got, ann, what } => format!(
                "{what} is annotated {} but protocol {} takes {expected} type argument(s), not {got}",
                hl_q(ann),
                hl_q(name)
            ),
            TypeErrorKind::TypeTakesNoTypeArgs { name, ann, what } => format!(
                "{what} is annotated {} but {} does not take type arguments",
                hl_q(ann), hl_q(name)
            ),
            TypeErrorKind::ModuleHasNoMember { module, member } => {
                format!("module {} has no member {}", hl_q(module), hl_q(member))
            }
            TypeErrorKind::UnimportedModuleType { name, module, alias } => match alias {
                Some(a) => {
                    let member = name.strip_prefix(&format!("{module}.")).unwrap_or(name);
                    format!(
                        "type {} is not reachable here: module {} is imported as {}; write {}",
                        hl_q(name), hl_q(module), hl_q(a), hl_q(&format!("{a}.{member}"))
                    )
                }
                None => format!(
                    "type {} belongs to module {}, which is not imported here; import it to use its types",
                    hl_q(name), hl_q(module)
                ),
            },
            TypeErrorKind::CannotImportName { module, name } => {
                format!("cannot import {} from {}", hl_q(name), hl_q(module))
            }
            TypeErrorKind::UnknownTypeName { name, ann, what } => {
                // ⚠ 注釈がその名前そのものなら繰り返さない（`let x: Foo` のとき）。
                if name == ann {
                    format!("{what} is annotated {}, which is not a known type", hl_q(name))
                } else {
                    format!(
                        "{what} is annotated {} but {} is not a known type",
                        hl_q(ann), hl_q(name)
                    )
                }
            }
            TypeErrorKind::BareContainerAnnotation { ann, what } => {
                // ⚠ 容器の**形に合った例**を出す。`dict[int]` は書けないので
                //   一律に `{ann}[int]` とすると**通らない助言**になる。
                let example = match ann.as_str() {
                    "dict" => "dict[str, int]".to_string(),
                    "tuple" => "tuple[int, str]".to_string(),
                    // `Ptr` の要素は C の幅つきの型（3-3）
                    "Ptr" => "Ptr[int32]".to_string(),
                    other => format!("{other}[int]"),
                };
                format!(
                    "{what} is annotated {} without an element type; \
                     write the element type (e.g. {}) — a bare container makes every \
                     element check disappear",
                    hl_q(ann),
                    hl_q(&example),
                )
            }
            TypeErrorKind::PtrElemNotCType { elem, what } => format!(
                "{what}: {} cannot be the element of a Ptr; write a C type with its width                  (int8 … int64, uint8 … uint64, float32, float64), a struct, or void",
                hl_q(&elem.to_string()),
            ),
            TypeErrorKind::ArrowCollectionInPython { elem, what } => format!(
                "{what}: an Arrow {} cannot be an element of py_list / py_dict / py_set (their contents are Python objects); \
                 write the Python collection type instead (e.g. py_list[py_list[int]])",
                hl_q(&elem.to_string()),
            ),
            TypeErrorKind::ArrowCollectionToPython { got, convert_to, context } => format!(
                "{context}: an Arrow {} cannot be passed to Python as is; convert it with `=> {convert_to}` (Python works on a Python collection; changes to a copy would not come back)",
                hl_q(&got.to_string()),
            ),
            TypeErrorKind::PtrMethodUnavailable { ptr_ty, method, reason } => format!(
                "{} has no usable method {}: {reason}",
                hl_q(&ptr_ty.to_string()),
                hl_q(method),
            ),
            TypeErrorKind::EnumVariantNotInt { enum_name, variant, got } => format!(
                "enum variant {} of {} must be int, got {}",
                hl_q(variant), hl_q(enum_name), hl_q(got)
            ),
        }
    }
}

/// 値をシングルクォートで囲み、マゼンタ太字の ANSI 装飾を付けた文字列を返す。
fn hl_q(s: impl std::fmt::Display) -> String {
    format!("'\x1b[1;35m{s}\x1b[0m'")
}

/// 値をバッククォートで囲み、マゼンタ太字の ANSI 装飾を付けた文字列を返す。
fn hl_bt(s: impl std::fmt::Display) -> String {
    format!("`\x1b[1;35m{s}\x1b[0m`")
}

// ---------------------------------------------------------------------------
// 種類の名前（機械向けの診断 `AR_DIAG_OUT`・gate_speed_plan.md 3-1）
// ---------------------------------------------------------------------------

impl TypeErrorKind {
    /// 種類の名前（列挙子の名前そのもの）。`gate/` のテストの期待（`# expect: static <名前>`）と照らす。
    /// ⚠ 網羅の `match`（`_ =>` を書かない）: 種類を足すとここでコンパイルが止まり、名前の付け忘れが起きない。
    pub fn name(&self) -> &'static str {
        match self {
            Self::IncompatibleComparison { .. } => "IncompatibleComparison",
            Self::MutatingMethodOnImmutable { .. } => "MutatingMethodOnImmutable",
            Self::AssignToImmutable { .. } => "AssignToImmutable",
            Self::ImmutablePythonObject { .. } => "ImmutablePythonObject",
            Self::CallArgCountMismatch { .. } => "CallArgCountMismatch",
            Self::CallArgTypeMismatch { .. } => "CallArgTypeMismatch",
            Self::MissingParamTypeAnn { .. } => "MissingParamTypeAnn",
            Self::MissingReturnTypeAnn { .. } => "MissingReturnTypeAnn",
            Self::MissingReturn { .. } => "MissingReturn",
            Self::UnknownKeywordArg { .. } => "UnknownKeywordArg",
            Self::NoMatchingOverload { .. } => "NoMatchingOverload",
            Self::SelfTypeMismatch { .. } => "SelfTypeMismatch",
            Self::SpreadArgNotIterable { .. } => "SpreadArgNotIterable",
            Self::DictSpreadNotADict { .. } => "DictSpreadNotADict",
            Self::OperationOnAny { .. } => "OperationOnAny",
            Self::OperationOnUnion { .. } => "OperationOnUnion",
            Self::IsNotOnNonUnion { .. } => "IsNotOnNonUnion",
            Self::CallMutParamWithImmutableArg { .. } => "CallMutParamWithImmutableArg",
            Self::InvalidDecorator { .. } => "InvalidDecorator",
            Self::TupleUnpackMissingQualifier { .. } => "TupleUnpackMissingQualifier",
            Self::TupleUnpackArityMismatch { .. } => "TupleUnpackArityMismatch",
            Self::AssignToImmutableField { .. } => "AssignToImmutableField",
            Self::AssignToConst { .. } => "AssignToConst",
            Self::ModifyConst { .. } => "ModifyConst",
            Self::ModifyLetField { .. } => "ModifyLetField",
            Self::VarTypeMismatch { .. } => "VarTypeMismatch",
            Self::ReturnTypeMismatch { .. } => "ReturnTypeMismatch",
            Self::FieldTypeMismatch { .. } => "FieldTypeMismatch",
            Self::PrivateAccessError { .. } => "PrivateAccessError",
            Self::ProtectedAccessError { .. } => "ProtectedAccessError",
            Self::StaticMethodOnInstance { .. } => "StaticMethodOnInstance",
            Self::BlockReturnInLoopExpr { .. } => "BlockReturnInLoopExpr",
            Self::ExprMayEndWithoutValue { .. } => "ExprMayEndWithoutValue",
            Self::MisplacedJump { .. } => "MisplacedJump",
            Self::NegativeUInt { .. } => "NegativeUInt",
            Self::InvalidRaiseType { .. } => "InvalidRaiseType",
            Self::FieldDefaultNotAllowed { .. } => "FieldDefaultNotAllowed",
            Self::DirectFreezeCall { .. } => "DirectFreezeCall",
            Self::ProtocolInstantiation { .. } => "ProtocolInstantiation",
            Self::ProtocolConformanceFailed { .. } => "ProtocolConformanceFailed",
            Self::ParamDefaultTypeMismatch { .. } => "ParamDefaultTypeMismatch",
            Self::TemplateMissingTypeArgs { .. } => "TemplateMissingTypeArgs",
            Self::VirtualMethodInClass { .. } => "VirtualMethodInClass",
            Self::SelfReferentialField { .. } => "SelfReferentialField",
            Self::CodeEscapesMetafunction { .. } => "CodeEscapesMetafunction",
            Self::UnexpandedMemberDecorator { .. } => "UnexpandedMemberDecorator",
            Self::FfiUnsupported { .. } => "FfiUnsupported",
            Self::ObjectCallInArrow { .. } => "ObjectCallInArrow",
            Self::TraitConformanceFailed { .. } => "TraitConformanceFailed",
            Self::ProtocolInheritance { .. } => "ProtocolInheritance",
            Self::AssignUndefined { .. } => "AssignUndefined",
            Self::YieldOutsideGenerator { .. } => "YieldOutsideGenerator",
            Self::VariableRedeclaration { .. } => "VariableRedeclaration",
            Self::ResultSameTypes { .. } => "ResultSameTypes",
            Self::IntersectionMemberConflict { .. } => "IntersectionMemberConflict",
            Self::IntersectionGuardTypeFails { .. } => "IntersectionGuardTypeFails",
            Self::IncompatibleBinOp { .. } => "IncompatibleBinOp",
            Self::CompoundAssignResultMismatch { .. } => "CompoundAssignResultMismatch",
            Self::BlockExprValueMismatch { .. } => "BlockExprValueMismatch",
            Self::SubscriptTypeMismatch { .. } => "SubscriptTypeMismatch",
            Self::NotSubscriptable { .. } => "NotSubscriptable",
            Self::CasePatternNeverMatches { .. } => "CasePatternNeverMatches",
            Self::ConditionNotBool { .. } => "ConditionNotBool",
            Self::NoOverloadForArgTypes { .. } => "NoOverloadForArgTypes",
            Self::OverloadNotDistinguishable { .. } => "OverloadNotDistinguishable",
            Self::IncompatibleUnaryOp { .. } => "IncompatibleUnaryOp",
            Self::NotCallable { .. } => "NotCallable",
            Self::NotIterable { .. } => "NotIterable",
            Self::ExceptNotError { .. } => "ExceptNotError",
            Self::ExceptOnErrorTrait { .. } => "ExceptOnErrorTrait",
            Self::CastCanNeverSucceed { .. } => "CastCanNeverSucceed",
            Self::MustBeCanNeverSucceed { .. } => "MustBeCanNeverSucceed",
            Self::NotSized { .. } => "NotSized",
            Self::NoSuchMember { .. } => "NoSuchMember",
            Self::AmbiguousTraitField { .. } => "AmbiguousTraitField",
            Self::CrossTypeEquality { .. } => "CrossTypeEquality",
            Self::UnknownGuardType { .. } => "UnknownGuardType",
            Self::UndefinedName { .. } => "UndefinedName",
            Self::BareClassMember { .. } => "BareClassMember",
            Self::StaticOutsideFunction { .. } => "StaticOutsideFunction",
            Self::StaticInNestedBlock { .. } => "StaticInNestedBlock",
            Self::GuardTypeNotTestable { .. } => "GuardTypeNotTestable",
            Self::ProtocolTypeArgCount { .. } => "ProtocolTypeArgCount",
            Self::TypeTakesNoTypeArgs { .. } => "TypeTakesNoTypeArgs",
            Self::UnknownTypeName { .. } => "UnknownTypeName",
            Self::ModuleHasNoMember { .. } => "ModuleHasNoMember",
            Self::UnimportedModuleType { .. } => "UnimportedModuleType",
            Self::CannotImportName { .. } => "CannotImportName",
            Self::BareContainerAnnotation { .. } => "BareContainerAnnotation",
            Self::PtrElemNotCType { .. } => "PtrElemNotCType",
            Self::ArrowCollectionInPython { .. } => "ArrowCollectionInPython",
            Self::ArrowCollectionToPython { .. } => "ArrowCollectionToPython",
            Self::PtrMethodUnavailable { .. } => "PtrMethodUnavailable",
            Self::EnumVariantNotInt { .. } => "EnumVariantNotInt",
        }
    }
}

impl TypeWarningKind {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub fn name(&self) -> &'static str {
        match self {
            Self::ProtocolReturnType { .. } => "ProtocolReturnType",
            Self::ProtocolSkippedCompile { .. } => "ProtocolSkippedCompile",
            Self::IntersectionMemberDuplicate { .. } => "IntersectionMemberDuplicate",
            Self::IntersectionSkippedCompile { .. } => "IntersectionSkippedCompile",
            Self::MustBeElemTypeUnchecked { .. } => "MustBeElemTypeUnchecked",
            Self::MustBeFunctionSignatureUnchecked { .. } => "MustBeFunctionSignatureUnchecked",
        }
    }
}

impl std::fmt::Display for StaticTypeError {
    /// エラーを `"位置: StaticTypeError: 詳細"` 形式の ANSI 色付き文字列として出力する。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const R: &str = "\x1b[31m";
        const X: &str = "\x1b[0m";
        let loc = match &self.span {
            Some(span) => format!("{span}"),
            None => "\x1b[33m<unknown>\x1b[0m".to_string(),
        };
        write!(f, "{loc}: {R}StaticTypeError{X}: {}", self.detail_str())
    }
}
