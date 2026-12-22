// vm/op.rs — バイトコード VM のオペコード定義（Phase V, V-A）。
//
// スタックマシン。命令は `Vec<Op>`（chunk.code）に線形に並び、`vm/run.rs` の
// ディスパッチループが `ip`（命令ポインタ）を進めながら実行する。
// ジャンプ先は絶対 index（code 配列内の位置）で持つ（コンパイル時にバックパッチ）。

use crate::ast::{BinOp, UnaryOp};
use crate::interpreter::{FastBuiltin, FastMethod};

/// メソッド呼び出し（`CallMethod` / `CallMethodLocal` / `CallMethodKw`）の `mut_mask` の bit 31:
/// レシーバが `let` の名前であること（`arg_is_mutable` が偽・native_object_access_plan.md 6-1・D-8）。
/// 立っていれば `let self` はレシーバを共有し、立っていなければ（`mut` の名前・名前でない式）複製する。
/// ⚠ 「立っていない＝複製」の向きにしてある（ビットを知らない作り手は保守的に複製になる）。
/// ⚠ 引数が 32 個以上の呼び出しでは立てず、読む側も見ない（[`recv_is_mut`]。以前 bit 31 が引数 31 のフラグだった名残・[`MUT_ARG_BITS`]）。
pub(crate) const MASK_RECV_LET: u32 = 1 << 31;

/// この呼び出しに「レシーバ・ほかの引数と重ならない引数」のフラグがある（型検査の注釈 `AstAnnotations::disjoint_args`・
/// copy_alloc_speed_plan.md 4-6）。立っていれば、実行時に呼び出しの `node_id` でフラグを引く（立っていない呼び出しは
/// 表を引かない）。⚠ 引数が 30 個以上の呼び出しでは立てない（以前 bit 30 が引数のフラグだった名残・[`MUT_ARG_BITS`]）。
/// 引数が [`DISJOINT_PACK_MAX`] 個以下の呼び出しは、フラグそのものを `mut_mask` のビット [`DISJOINT_SHIFT`] から上に詰めて運び、
/// 表を引かない（[`packed_disjoint`]・call_speed_plan.md 7-2）。
pub(crate) const MASK_DISJOINT_INFO: u32 = 1 << 30;

/// 重ならない引数のフラグを `mut_mask` に詰める位置（ビット 14〜27・call_speed_plan.md 7-2）。引数ごとの `mut` の値かのフラグ（ビット 0〜）は
/// 引数が [`DISJOINT_PACK_MAX`] 個以下なら 13 までしか使わず、フラグ（ビット 29〜31）とも重ならない。
pub(crate) const DISJOINT_SHIFT: u32 = 14;

/// 重ならない引数のフラグを `mut_mask` に詰める呼び出しの引数の数の上限（[`DISJOINT_SHIFT`]）。⚠ 引数の数は命令の数（焼き入れた既定値を含む）。
pub(crate) const DISJOINT_PACK_MAX: usize = 14;

/// `mut_mask` に詰めた重ならない引数のフラグ（[`MASK_DISJOINT_INFO`] が立ち、引数が [`DISJOINT_PACK_MAX`] 個以下の呼び出し）。
/// 詰めていない呼び出し（引数が多い）は `None` で、呼ぶ側が今までどおり `AstAnnotations::disjoint_args` を引く。
#[inline(always)]
pub(crate) fn packed_disjoint(mut_mask: u32, argc: usize) -> Option<u32> {
    (argc <= DISJOINT_PACK_MAX).then(|| (mut_mask >> DISJOINT_SHIFT) & ((1u32 << argc) - 1))
}

/// この呼び出しは束縛で何もしない（型検査の注釈 `AstAnnotations::trivial_binds`・call_speed_plan.md 5-4）: 呼び先が静的に決まり、
/// どの引数も数・真偽値・文字列で仮引数の型と同じ。立っていれば、段を積むとき引数の走査と仮引数ごとの束縛を飛ばす（debug ビルドは
/// 今までの確かめと突き合わせる）。⚠ 引数が 29 個以上の呼び出しでは立てない（以前 bit 29 が引数のフラグだった名残・[`MUT_ARG_BITS`]）。
pub(crate) const MASK_TRIVIAL_BIND: u32 = 1 << 29;

/// `mut_mask` に引数ごとの「`mut` の値か」のフラグを持てる引数の数（ビット 0〜28。ビット 29〜31 はフラグ）。これより後ろの引数
/// （30 個目から）はフラグを持たず、保守的に「`mut` の値」（`let` の仮引数へは写す・名前でない式の引数と同じ扱い）と読む
/// （open_bugs.md #64）。⚠ 以前は引数 29〜31 のフラグがフラグのビットに入り（`mut` の引数 29 が [`MASK_TRIVIAL_BIND`] に読めた）、
/// 引数 33 個以上の呼び出しは VM に載らなかった（`too-many-args`）。
pub(crate) const MUT_ARG_BITS: usize = 29;

/// 引数 `i` のフラグ（[`MUT_ARG_BITS`] より後ろは 0）。`mut_mask` を作る側（コンパイラ）が使う。
#[inline(always)]
pub(crate) const fn mut_arg_bit(i: usize) -> u32 {
    if i < MUT_ARG_BITS {
        1 << i
    } else {
        0
    }
}

/// 引数ごとのフラグだけ（フラグを除く）のビット。
pub(crate) const MUT_ARG_MASK: u32 = (1 << MUT_ARG_BITS) - 1;

/// 引数 `i` が `mut` の値か（[`MUT_ARG_BITS`] より後ろは保守的に真）。`mut_mask` を読む側が使う。
#[inline(always)]
pub(crate) fn arg_is_mut(mut_mask: u32, i: usize) -> bool {
    i >= MUT_ARG_BITS || (mut_mask >> i) & 1 == 1
}

/// メソッド呼び出しのレシーバが `mut` の値か（`let self` で複製が要るか）。[`MASK_RECV_LET`] を参照。
#[inline(always)]
pub(crate) fn recv_is_mut(mut_mask: u32, argc: usize) -> bool {
    argc >= 32 || mut_mask & MASK_RECV_LET == 0
}

/// 実行時型検査の高速判定用の種別（#43）。**アノテーション文字列から**コンパイル時に決める。
///
/// ⚠ 型推論の結果を使ってはいけない（注釈は最適化ヒントであって意味論の根拠ではない・#15e）。
/// ここが見ているのは「ソースに書かれた型注釈そのもの」なので、判定内容は
/// `value_matches_type_ann` と同一で、**文字列比較を列挙比較に置き換えているだけ**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeTag {
    /// `Any` — 常に真。⚠ この場合コンパイラは **op 自体を出さない**。
    Any,
    Int,
    UInt,
    Float,
    Str,
    Bool,
    /// 上記以外（`list[T]`・クラス名・`Union[...]` 等）。一般判定へ落とす。
    Other,
}

impl TypeTag {
    /// 型注釈の文字列から種別を決める（#43）。⚠ C ABI 別名（`int32` 等）は
    /// `value_matches_type_ann` と**同じ前処理**で基底型へ寄せる。
    pub fn of(ann: &str) -> TypeTag {
        let ann = crate::ast::c_abi_base_type(ann).unwrap_or(ann);
        match ann {
            "Any" => TypeTag::Any,
            "int" => TypeTag::Int,
            "uint" => TypeTag::UInt,
            "float" => TypeTag::Float,
            "str" => TypeTag::Str,
            "bool" => TypeTag::Bool,
            _ => TypeTag::Other,
        }
    }

    /// 値がこの種別に合うか（`Other` は呼び出し側が一般判定へ落とす）。
    ///
    /// ⚠⚠ **`primitive_ann_matches` と同じ答えを返さなければならない**（タスク 6.1）。
    /// こちらは VM のホットパスなので表を引かず `match` で直書きしてあるが、
    /// **規則が 2 つあるという意味ではない**。ずれていないことは
    /// `tag_agrees_with_runtime_table` が全組み合わせで検証する。
    ///
    /// ⚠ `Int` / `UInt` は**整数族として相互に許容する**。`Value::UInt` が生まれるのは
    /// ハンドル値と `uint()` 変換だけで、`let x: uint = 5` も `f(v: uint)` も
    /// `Value::Int` を束縛するため（A-3 が `store_field` で先に踏んだ規則）。
    #[inline(always)]
    pub fn matches(self, v: &crate::interpreter::Value) -> bool {
        use crate::interpreter::Value;
        match self {
            TypeTag::Any => true,
            TypeTag::Int | TypeTag::UInt => matches!(v, Value::Int(_) | Value::UInt(_)),
            TypeTag::Float => matches!(v, Value::Float(_)),
            TypeTag::Str => matches!(v, Value::Str(_)),
            TypeTag::Bool => matches!(v, Value::Bool(_)),
            TypeTag::Other => false,
        }
    }
}

/// 命令が値を読む場所（[`Op::Test`] / [`Op::IsType`] / [`Op::CallBuiltin1`]・speed_plan.md 3-14）。なるべく**写さずに借りて**読む。
/// ⚠ `Member` は読むのに失敗しうる・利用者のコードを呼びうる（名前空間の属性など）ので、書いた順に読めるところにだけ置く（右の
///   値。左に置くのは、右が `Stack` でないときだけ）。
/// ⚠ `Stack` の値は命令が捨てる。局所変数・定数は積まないので、積み場の深さは `Stack` の数だけ変わる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operand {
    /// 積み場の値（2 つとも `Stack` なら、左が下・右が頂上）
    Stack,
    /// `locals[slot]`
    Local(u16),
    /// `consts[idx]`
    Const(u16),
    /// `大域の名前.属性`（`Color.GREEN` など・`Chunk::global_members` の番号）。`LoadGlobal` + `GetAttr` と同じ値
    Member(u16),
}

impl Operand {
    /// 局所変数のスロットの番号（ほかの場所なら `None`）。debug ビルドのスロットの検査（`storage_operands`）が使う。
    #[cfg(debug_assertions)]
    pub fn slot(self) -> Option<u16> {
        match self {
            Operand::Local(s) => Some(s),
            Operand::Stack | Operand::Const(_) | Operand::Member(_) => None,
        }
    }

    /// 積み場から読むか。
    pub fn on_stack(self) -> bool {
        self == Operand::Stack
    }
}

/// `"list[T]"` から要素型 `"T"` を取り出す（#43）。`"list"` や他の型は `None`。
/// ⚠ `Interpreter::check_loop_yield_type` が実行時にしている抽出と**同じ規則**。
/// こちらはコンパイル時に 1 回だけ行う。
pub fn elem_type_of_list_ann(ann: &str) -> Option<&str> {
    Some(ann.strip_prefix("list[")?.strip_suffix(']')?.trim())
}

/// VM オペコード（V-A の最小セット）。
#[derive(Debug, Clone)]
pub enum Op {
    /// consts[idx] を push する。
    Const(u32),
    /// `None` を push する。
    Nil,
    /// locals[slot] を push する（Resolution::Local / パラメータ / base ローカル読み）。
    LoadLocal(u16),
    /// locals[slot] の値を**取り出して** push する（スロットには `None` が残る・speed_plan.md 3-3）。ブロック式・内包の結果を入れた一時のスロットの、
    /// 最後の読みにだけ出す。`LoadLocal` だとスロットが参照を 1 つ持ち続け、束縛が「共有している」とみなして結果を丸ごと写した
    /// （`let ys = [f(x) for x in xs]` の 2 割）。
    TakeLocal(u16),
    /// グローバル変数/関数の読み出し（呼び先の解決・#11 索引化）。未定義なら NameError。フィールド (name_idx, cache_idx)。
    /// `chunk.global_caches[cache_idx]` に `(slot_epoch, scopes[0] index)` を焼き、以後は名前ハッシュ
    /// 引きを飛ばして `scopes[0].slot(idx)` へ直接アクセスする（`freeze` で epoch が進めば自動再解決）。
    LoadGlobal(u32, u32),
    /// pop して**既存のグローバル変数**へ代入する（#10-b: 最上位 Chunk の `x = e` / `x <op>= e`）。
    /// フィールド (name_idx, cache_idx)。
    ///
    /// ツリーウォークの `Stmt::Assign` と**同じ機構**を使う: 初回は `assign_var`（可変性検査・
    /// `Var::Cell`/`SlotCell` の扱い・`NameError`）を通し、`try_fill_slot` が対象を
    /// `Var::SlotCell` へ昇格して `global_slot_cells` の index を焼く。2 回目以降は
    /// そのセルへ直接書き込む（`freeze` が `slot_epoch` を進めれば自動失効）。
    ///
    /// ⚠ **`chunk.global_caches` の index 空間は op ごとに意味が違う**。`LoadGlobal` は
    /// `scopes[0]` の slot 番号を、`StoreGlobal` は `global_slot_cells` の index を焼く。
    /// 1 本のキャッシュ枠は必ず 1 つの op 実体だけが読み書きするので混ざらないが、
    /// **枠を共有・再利用する最適化を足すときはここで壊れる**。
    StoreGlobal(u32, u32),
    /// pop した値を **`names[idx]` の変数へ名前で代入**する（#42）。
    ///
    /// `assign_var` へ委譲する＝**スコープチェーンを内側から探す**（`scopes[frame_floor..]` →
    /// `scopes[0]`）ので、`StoreGlobal`（`scopes[0]` 限定）が使えない文脈で使う。
    /// 現在の発行元は **import モジュール本体**（`exec_module` が `push_scope` するため
    /// モジュール名は `scopes[0]` に無い）。⚠ ホットパスではない（モジュールは 1 回だけ走る）。
    StoreName(u32),
    /// pop して locals[slot] へそのまま書き込む（const / 代入 / let-from-immutable / リテラル let）。
    StoreLocal(u16),
    /// pop して deep_copy してから locals[slot] へ（`mut` 宣言: exec は常に deep_copy_value）。
    StoreLocalDeepCopy(u16),
    /// pop して deep_copy + freeze してから locals[slot] へ（`let` = mut ソースからの束縛）。
    StoreLocalCopyFreeze(u16),
    /// pop して deep_copy + freeze してから locals[slot] へ（`let` = 非識別子式からの束縛・L2）。
    /// ⚠ 名前は歴史的（以前は `Instance` のときだけ複製し、関数の中の `let it = ys[0]` が `ys[0]` と
    ///   共有された・native_object_access_plan.md 1-6）。実行時は `StoreLocalCopyFreeze` と同じ。
    StoreLocalFreezeInstance(u16),
    /// pop して `let x = <識別子>` のコピー意味論を**実行時に**決めてから locals[slot] へ。
    /// フィールド (slot, ソース名 name_idx)。
    ///
    /// `exec_let` はソース変数の可変性で 3 分岐する（mut→deep_copy+freeze / let→そのまま /
    /// 変数でない→copy+freeze）。ソースが**グローバル**のときその可変性は
    /// コンパイル時に分からないので、`DeclKind::LetFromIdent` と同じ判断を実行時に行う（#27-c）。
    ///
    /// ⚠ **ソースの可変性は `scopes[0]` だけを見る**。この op が出るのは
    /// 「コンパイラが `slots` を引いて外れた＝ローカルではないと確定した」名前に限るので、
    /// グローバルを見るのが正しい（`get_var` だと VM フレームで呼び出し元のローカルが見える）。
    StoreLocalFromIdent(u16, u32),
    /// pop して、Python のオブジェクトでなければ locals[slot] へそのまま書き込む（暗黙の束縛・pandas_import_plan.md の D-11・2-10）。
    /// フィールド (slot, 束縛の説明 name_idx: `for:x` / `except:e`)。
    ///
    /// `mut` と書かない暗黙の束縛（分解する `for k, v in ..` の各変数・`except E as e`）が Python のオブジェクトを受けたら `TypeError`
    /// （`let` の [`Op::StoreLocalCopyFreeze`] と対。こちらは写さない: ループ変数は要素をそのまま指す）。
    /// ⚠ 1 つの変数の `for x in ..` はこの op を出さず、[`Op::ForIter`] が同じ検査をする（普通のループに op を足さない）。
    StoreLocalImplicit(u16, u32),
    /// キーワード引数つきの組み込み呼び出し（#27-c）。フィールドは `chunk.kw_calls` の index。
    ///
    /// `CallBuiltin` は評価済みの値だけを渡すので `enumerate(xs, start=1)` のような形を表現できず、
    /// コンパイラが bail していた。ここでは `kw_calls[i].arg_names` を一緒に運び、
    /// `eval_builtin_evaled_named` がツリーウォークと同じ引数解釈を行う。
    ///
    /// ⚠ **発行できるのは `VM_BUILTIN_KW_NAMES` の組み込みだけ**。
    /// キーワードの解釈はツリーウォークの各アームごとに違う（無視する／エラーにする）ので、
    /// 一致を確認した名前以外は従来どおり bail してツリーウォークへ落とす。
    CallBuiltinKw(u32),
    /// キーワード／可変長引数つきのメソッド呼び出し（#27-c）。フィールドは `chunk.kw_calls` の index。
    ///
    /// `CallMethod` は引数名を持てないので `f.read_line(backward = True)` の形が bail していた。
    /// スタックは `CallMethod` と同じ `[recv, arg0..argN-1]`。引数名を添えて
    /// ツリーウォークと同じ dispatcher（`call_instance_method_evaled` / `vm_method_call_other`）へ渡す。
    /// ⚠ `kw_calls[i].span_idx` は**使わない**（メソッドは call_span=None でツリーウォークに揃える）。
    CallMethodKw(u32),
    /// `static mut x = e` の初期化ガード（#27-d）。フィールド (span_idx, 初期化子の直後の ip)。
    ///
    /// `static` の記憶域は**フレームではなく `Interpreter::static_cells`**（宣言位置＝span をキーに
    /// した `Rc<RefCell<Value>>`）。`exec_static_var` と同じく、**セルが既にあれば初期化子を
    /// 評価しない**ので、あるときは初期化子を飛び越えてジャンプする。
    StaticInit(u32, u32),
    /// `static` セルを**新規作成**して pop した値を入れる（`StaticInit` が素通りしたときだけ到達）。
    StaticStore(u32),
    /// `static` 変数の読み出し（セルの中身を clone して push）。フィールドは span_idx。
    LoadStatic(u32),
    /// `static` 変数への書き込み（pop してセルへ）。フィールドは span_idx。
    StoreStatic(u32),
    /// **セル変数**の読み出し（#27-d 段階 2b）。フィールドはフレームのセル表の index。
    ///
    /// セル変数＝`Rc<RefCell<Value>>` を**外側フレームやクロージャと共有する**ローカル。
    /// slot（`Value` 直値）では共有を表現できないので、slot と並行するセル表に置く。
    /// 該当するのは 2 つ:
    /// - クロージャが**可変キャプチャ**している名前（`CapturedVar::Mutable` の相手）
    /// - 入れ子 `fn` に可変キャプチャされる自分のローカル（生成時に `MakeFn` へ渡す）
    LoadCell(u16),
    /// セル変数への書き込み（pop してセルの中身を置き換える）。共有相手からも見える。
    StoreCell(u16),
    /// `mut x = e` でセル変数を初期化する（pop → deep_copy → セルへ）。
    /// ツリーウォークの `Stmt::Mut` が常に `deep_copy_value` するのに合わせる。
    StoreCellDeepCopy(u16),
    /// セル表の index のセルを**新しいセルに取り替える**（中身は `None`・open_bugs.md #77）。前のセルを捕まえた入れ子の関数は
    /// 前のセルを持ち続ける。入れ子の関数が捕まえる `for mut` のループ変数を反復ごとに新しい変数にする（Arrow のブロックのスコープ:
    /// ループ変数は反復ごとに新しい変数）。`FreshCell(i); <値>; StoreCell(i)` と並べて、反復の始めに束縛する。
    FreshCell(u16),
    /// スタックトップを1つ捨てる。
    Pop,
    /// 二項演算: pop b, pop a, push apply_binop_dyn(op, a, b)。
    Bin(BinOp),
    /// 超命令（タスク #2）: `local[a] <op> local[b]` を融合。`LoadLocal(a); LoadLocal(b); Bin(op)` と
    /// 同一意味論（apply_bin_fast 委譲）でディスパッチ2回分＋スタック push/pop を削減する。
    BinLocalLocal(u16, u16, BinOp),
    /// 超命令: `local[a] <op> consts[idx]` を融合。`LoadLocal(a); Const(idx); Bin(op)` と同一。
    BinLocalConst(u16, u32, BinOp),
    /// `左 <op> 右` の `==` / `!=` / `in` / `not in`（speed_plan.md 3-14・[`BinOp`] はこの 4 つだけ）: 左・右（[`Operand`]）を借りて
    /// 読み、結果の真偽値を push する。`左; 右; Bin(op)` と同じ結果で、局所変数・定数を写して積まない（`Rc` の増減と命令の振り分けが
    /// 消える）。借りたまま決まる形（`eq_fast` / `contains_fast`）だけを計算し、ほか（演算子のメソッド・CPython のオブジェクト・エラー）は値を
    /// 写して `apply_binop_dyn`（型検査の注釈は使わない）。
    /// ⚠ 左を積まない形は、右の評価が局所変数を束縛し直せないときだけ出す（`Compiler::may_rebind_locals`）。
    Test(BinOp, Operand, Operand),
    // ── 型特化二項演算（#16 段階(b)/plan A）──
    // 型検査が両オペランド int/float と確定した箇所で emit。オペランドを **clone せず参照で読み**、
    // op ディスパッチと汎用フォールバックを畳んだ直接算術を行う（意味論は apply_bin_fast と同一）。
    // 対応 op は種別ごとに違い、判定は compiler.rs の `gate_bin_kind` が一元管理する
    // （int は Int/Int アーム全部、float は `//`・`%`・ビット演算を除く）。
    // 想定外の実行時型・ゼロ除算は保守的に汎用へ委譲する。
    //
    // emit 元は `Expr::BinOp` と、同じ演算である `Stmt::CompoundAssign` / `Stmt::AttrCompoundAssign`（#2b）。
    /// `local[a] <op> local[b]`（両 int 確定）。
    IntBinLL(u16, u16, BinOp),
    /// `local[a] <op> consts[idx]`（両 int 確定）。
    IntBinLC(u16, u32, BinOp),
    /// **グローバル `<op>` グローバル** の int 特化融合（#70）。値は `Chunk::global_refs` の index。
    ///
    /// 最上位で宣言した変数は slot を持たないので `IntBinLL` に載らず、
    /// `LoadGlobal; LoadGlobal; IntBinSS` の **3 命令**に落ちていた（`while i < N:` の実測）。
    /// ⚠ `LoadGlobal` 2 回と**同じ順序で**読むこと（`a` → `b`）— 未定義名のエラー位置が変わる。
    IntBinGG(u32, u32, BinOp),
    /// **グローバル `<op>` 定数** の int 特化融合（#70）。`(global_refs index, consts index)`。
    ///
    /// `i += 1` が `LoadGlobal; Const; IntBinSS; StoreGlobal` の **4 命令**に落ちていたのを
    /// `IntBinGC; StoreGlobal` の 2 命令にする。
    IntBinGC(u32, u32, BinOp),
    /// `local[a] <op> local[b]`（両 float 確定）。
    FloatBinLL(u16, u16, BinOp),
    /// `local[a] <op> consts[idx]`（両 float 確定）。
    FloatBinLC(u16, u32, BinOp),
    /// スタック上の2値（両 int 確定）: pop b, pop a, push a <op> b。
    /// `LL`/`LC` と違いオペランドの形を問わないので、属性・添字・呼び出し結果など
    /// **局所変数以外を含む任意の式**に型特化が乗る（#16 段階(b)(iii)）。
    IntBinSS(BinOp),
    /// スタック上の2値（両 float 確定）。`IntBinSS` の float 版。
    FloatBinSS(BinOp),
    /// 単項演算: pop a, push apply_unary_dyn(op, a)。
    Un(UnaryOp),
    /// 属性（フィールド）読み: pop obj, push get_attr_val(obj, names[name_idx], attr_caches[cache_idx])。
    GetAttr(u32, u32),
    /// 属性（フィールド）書き: スタックは `[obj, value]`（コンパイラは値 → レシーバ → `Swap` の順に積む・known_bugs.md #70）。value・obj を pop し、
    /// `attr_assign_evaled(obj, names[name_idx], value)` で代入する（値は push しない）。
    /// obj が Instance であることはコンパイル時に保証済み（`self` または instance 型注釈）。
    SetAttr(u32, u32),
    /// 超命令（speed_plan.md 3-2）: `local[slot].attr = value` の書き。スタックは `[value]`。value を pop し、レシーバは frame から
    /// **参照で**読む（`Rc` の増減と `LoadLocal` の振り分けが消える）。`SetAttr` と同一意味論で、`(slot, name_idx)` の名前の番号が
    /// IC の番号も兼ねる。レシーバは値の**後に**読む（代入は値が先・known_bugs.md #70）。
    SetAttrLocal(u16, u32),
    /// スタックトップ2つを入れ替える（複合属性代入で rhs を先に評価しつつ演算順を保つため）。
    Swap,
    /// 超命令（#16 段階(b)(i)）: `local[slot].method(args)` を融合。
    /// `LoadLocal(slot); ...args...; CallMethod(..)` と同一意味論だが、レシーバをスタックへ
    /// 積まず frame から直接取るので op ディスパッチ 1 回と push/pop 1 組が消える。
    /// 引数は `(slot, name_idx, argc, mut_mask)`。
    ///
    /// **評価順について**: 融合前はレシーバ→引数の順に評価していたが、この op は引数評価後に
    /// frame を読む。VM がコンパイルするコードでは**式の評価中に自フレームの slot が再束縛されることはない**
    /// （再束縛は文＝`StoreLocal` でしか起きず、クロージャによる捕捉は VM 非対応で bail する）ため、
    /// 観測されるレシーバは同一。
    /// (slot, name_idx, argc, mut_mask, node_id)。`node_id` は FFI 境界検査のキー（#27-b）。
    /// `mut_mask` の bit 31 はレシーバの可変性（[`MASK_RECV_LET`]・6-1）。
    /// 最後のスロットは番号で呼ぶ組み込みの値のメソッド（[`FastMethod`]・speed_plan.md 2-4）: 番号があれば、名前の入口より先に試す。
    CallMethodLocal(u16, u32, u16, u32, u32, FastMethod),
    /// 超命令（#16 段階(b)(i)）: `local[slot].attr` を融合。`LoadLocal(slot); GetAttr(..)` と同一意味論。
    /// **レシーバをスタックへ clone せず frame から参照で読む**ので `Rc` の refcount 増減が消える。
    /// 引数は `(slot, name_idx, cache_idx)`。
    GetAttrLocal(u16, u32, u32),
    /// 超命令（speed_plan.md 3-2）: `local[slot].a.b` を融合。`GetAttrLocal(slot, a, a); GetAttr(b, b)` と同一意味論。引数は
    /// `(slot, a の名前の番号, b の名前の番号)`（名前の番号が IC の番号も兼ねる）。途中のインスタンス `local.a` を写してスタックへ積まず、
    /// 両方の IC が当たれば借用したまま `b` を読む。外れたら 2 命令と同じ手順（`get_attr_local_value` → `get_attr_value`）。
    GetAttrLocal2(u16, u32, u32),
    /// `x is T` / `x is not T`（`match` の `is T:` のアームも）: 値（[`Operand`]）を借りて判定し、真偽値を push する。`chunk.type_tests[idx]`
    /// が T の名前・否定・覚えた答えを持つ（speed_plan.md 3-14・`value_is_type` と同じ答え）。
    IsType(Operand, u32),
    // ── 動的型検査（#16 段階(b)(ii)・`CheckBefore` 指示の消費）──
    // 型検査が「使用前に動的検査が要る」とフラグを付けたノードに対応する op。
    // これらが無い間は `mustbe`/`=>` を含む関数が**丸ごとツリーウォークへ bail** していた。
    /// `expr mustbe T`: pop v。`names[type_idx]` の外側型に一致すれば push し直し、
    /// 不一致なら `spans[span_idx]` 付きの TypeError を送出（`eval` の MustBe と同一）。
    MustBe(u32, u32),
    /// `expr => T`: pop v, push eval_cast_evaled(v, names[type_idx])。
    Cast(u32),
    /// 純粋・共通な組み込み呼び出し（print/range/len）: argc 個の評価済み引数を pop し、
    /// `eval_builtin_evaled(names[name_idx], args)` で実行して結果を push する。
    /// 番号を持つ組み込み（[`FastBuiltin`]）なら、名前で引く前に `builtin_fast` で計算する（speed_plan.md 2-13）。
    /// フィールド: (name_idx, argc, 番号)。
    CallBuiltin(u32, u16, FastBuiltin),
    /// 番号を持つ組み込みの、引数が局所変数かリテラル 1 つの呼び出し（`len(xs)` など・speed_plan.md 3-3）: 値を積まずに借りて計算し、
    /// 結果を push する。決まらなければ（エラー・特殊メソッド・利用者の束縛）、値を積んで `CallBuiltin` と同じ。
    /// フィールド: (番号, 値の場所, name_idx)。
    CallBuiltin1(FastBuiltin, Operand, u32),
    /// 型の名前の 1 引数の呼び出し（`int(x)` / `float(x)` / `str(x)` / `bool(x)`・speed_plan.md 2-13）: pop v, push 変換した値。
    /// 以前は `LoadGlobal`（型の値の複製＝文字列の確保）＋ `Call` で、`call_type_constructor_evaled` が名前の配列を総当たりして
    /// いた。大域に同名の利用者の束縛があれば、それを `Call` と同じ形で呼ぶ。
    /// フィールド: (番号, name_idx, mut_mask, span_idx, node_id)（後ろの 4 つは `Call` と同じ意味・利用者の束縛を呼ぶときに使う）。
    CallType(FastBuiltin, u32, u32, u32, u32),
    /// イテレータ取得: pop iterable, push make_for_iterator(iterable)（`for` ループの入口）。
    GetIter,
    /// `GetIter` に、CPython のオブジェクトから取り出す要素の照合を付けたもの（`for x in pl`・`pl: py_list[int]`・pandas_import_plan.md の
    /// 2-12）。中身は回す式の node-id（型検査の注釈 `py_iters` を引く・`make_for_iterator_checked`）。
    /// ⚠ 型検査がその式に型を載せたときだけコンパイラが出す（ほかの `for` のバイトコードは変えない）。
    GetIterChecked(u32),
    /// イテレータ前進: `locals[iter_slot]` の `.next()` を呼ぶ。
    /// `EndOfIteration` なら `exit_ip` へジャンプ、要素があれば `locals[target_slot]` へ束縛して継続。
    /// フィールドは (iter_slot, target_slot, exit_ip)。
    ForIter(u16, u16, u32),
    /// `for a, b in ..` の 1 歩（speed_plan.md 3-7）: `locals[iter_slot]` の反復子を進めて 2 つの値を**順に push** し、尽きたら
    /// `exit_ip` へジャンプ（呼び出し側は `UnpackTuple` の後と同じく逆順に受ける）。`enumerate` / `zip` のように組を 1 つずつ作る
    /// 反復子（`GeneratorState::pairs`）なら、組を作らずに 2 つの値を受ける。ほかは `ForIter` ＋ `UnpackTuple` と同じ（要素を
    /// `locals[sink_slot]` に受けて分解する・エラーの文言も同じ）。フィールドは (iter_slot, sink_slot, exit_ip)。
    ForIterPair(u16, u16, u32),
    /// `for k, v in <式>.items()` の入口（speed_plan.md 3-7）: スタックの頂上（レシーバ）が辞書なら、キーと値の組を 1 つずつ作る
    /// 反復子に置き換えて、飛び先へジャンプ（飛び越えるのは `CallMethod` と `GetIter`）。辞書でなければ何もしない（レシーバを残す）。
    /// ⚠ `d.items()` はその時点のコピーのリストを返す。このリストはほかから見えないので、反復子に置き換えても同じ。
    DictItems(u32),
    /// `for t in range(..)` の入口（speed_plan.md 3-8・リストを作らない）: 引数 `argc` 個（1〜3）を pop し、組み込みの `range` で
    /// 引数が数なら `locals[slot] = start`・`locals[slot + 1] = stop`・`locals[slot + 2] = step`（どれも `Int`・規則は
    /// `range_bounds`）を書く。ほか（利用者が大域に `range` を束縛している・引数が数でない）は `CallBuiltin` + `GetIter` と同じく
    /// 呼んで反復子を作り（エラーの文言も同じ）、`locals[slot]` に反復子、`locals[slot + 1]` に `None` を書く（`ForRange` は
    /// `ForIter` と同じ経路で回す）。フィールドは (slot, argc)。
    ForRangePrep(u16, u16),
    /// `for t in range(..)` の 1 歩（`ForRangePrep` の後・3-8）: `locals[slot..slot + 3]` が数なら、並びの中にある間は
    /// `locals[target_slot]` へ今の数を束縛して `locals[slot]` を進め、尽きたら `exit_ip` へジャンプ。数でなければ `ForIter` と
    /// 同じ（`locals[slot]` の反復子を進める）。フィールドは (slot, target_slot, exit_ip)。
    ForRange(u16, u16, u32),
    /// 超命令（speed_plan.md 3-8）: `locals[slot][key]`。スタックは `[key]`（→ `[value]`）。`LoadLocal(slot); <key>; Subscript` と
    /// 同じ結果で、容器を写さずに frame から借りて読む。⚠ 容器は鍵の**後に**読むので、コンパイラは鍵の評価が局所変数を
    /// 束縛し直せない形（`Compiler::may_rebind_locals`）でだけ出す（そのとき容器は前後で同じ）。
    SubscriptLocal(u16),
    /// 超命令（speed_plan.md 3-8）: `locals[slot][key] = value`。スタックは `[value, key]`（→ `[]`）。`LoadLocal(slot); <key>; <value>;
    /// SetIndex` と同じ書き込みで、容器を写さずに frame から借りて書く。⚠ 容器は鍵の**後に**読むので、コンパイラは鍵の評価が
    /// 局所変数を束縛し直せない形（`Compiler::may_rebind_locals`）でだけ出す（値は今までどおり先に評価する）。
    SetIndexLocal(u16),
    /// 超命令（layout_plan.md 2-4）: `locals[slot][consts[k]]`（鍵が文字列の定数）。スタックは `[]`（→ `[value]`）。
    /// `Const(k); SubscriptLocal(slot)` と同じ結果で、鍵を積まずに定数から借りて引く（`d["k"]` の鍵の複製・積む・捨てるを省く）。
    /// 鍵が定数なので、容器を読む順の条件（`SubscriptLocal`）は要らない。フィールドは (slot, 定数の番号)。
    SubscriptLocalConst(u16, u32),
    /// 超命令（layout_plan.md 2-4）: `locals[slot].a.b = value`。スタックは `[value]`（→ `[]`）。`GetAttrLocal(slot, a, a); Swap;
    /// SetAttr(b, b)` と同じ手順（値 → 途中のレシーバ → 書き）で、途中のレシーバを積まない。フィールドは (slot, a の名前, b の名前)
    /// （名前の番号は IC の番号を兼ねる）。⚠ 途中の読みが CPython のオブジェクトの照合（`CheckPyRead`）を要るなら出さない。
    SetAttrLocal2(u16, u32, u32),
    /// 無条件ジャンプ（絶対 index）。
    Jump(u32),
    /// pop した値が偽ならジャンプ（if/while の条件分岐）。
    JumpIfFalse(u32),
    /// スタックトップが偽ならジャンプ（値を残す）、真なら pop して継続（`and` 短絡）。
    JumpIfFalseOrPop(u32),
    /// スタックトップが真ならジャンプ（値を残す）、偽なら pop して継続（`or` 短絡）。
    JumpIfTrueOrPop(u32),
    /// 関数呼び出し: スタックは `[callee, arg0, .., argN-1]`。args を argc 個・callee を pop し、
    /// `mut_mask`（bit i = arg i の is_mutable）付きでディスパッチして結果を push する。
    /// フィールド: (argc, mut_mask, name_idx, span_idx, node_id)。name_idx=呼び出し元名（トレースバック用・
    /// `names`）、span_idx=呼び出し位置（`spans`）、node_id=AST 型解決層の注釈キー（#22-b）。
    ///
    /// `node_id` は **FFI 境界検査（#16）が宣言型を引くために要る**。以前は運んでいなかったため、
    /// 値経由で py/js 関数を呼ぶと VM 経路だけ検査が素通りしていた（#22-a 発見 2）。0 = 未採番。
    Call(u16, u32, u32, u32, u32),
    /// インスタンスメソッド呼び出し: スタックは `[obj, arg0, .., argN-1]`。args を argc 個・obj を pop し、
    /// `names[name_idx]` のメソッドを `mut_mask` 付きでディスパッチして結果を push する。
    /// obj が Instance であることはコンパイル時の型注釈で保証済み。フィールド: (name_idx, argc, mut_mask)。
    /// メソッド呼び出しはツリーウォークが呼び出し位置 span を渡さない（フレームが degraded）ため、
    /// VM も call_span=None で一致させる（byte-identical）。
    /// (name_idx, argc, mut_mask, node_id)。`node_id` は FFI 境界検査のキー（#27-b）。
    /// これが無いと `mod.func()` 等の戻り値検査が **VM 経路だけ素通り**する（#22-a と同型の穴）。
    /// `mut_mask` の bit 31 はレシーバの可変性（[`MASK_RECV_LET`]・6-1）。
    CallMethod(u32, u16, u32, u32, FastMethod),
    /// スタックトップを関数戻り値として返す。
    Return,
    /// `None` を関数戻り値として返す（本体末尾のフォールオフ）。
    ReturnNil,
    // ── 例外処理（Phase V-C） ──
    /// `try` の本体の入口のオペランドの深さがコンパイルのときに分からないとき（`for` / `while` の式の本体の中）だけ、本体の入口で
    /// 積み場の長さを局所変数のスロット `slot` に書く（[`super::chunk::TryDepth::Slot`]・speed_plan.md 3-12）。
    /// ⚠ `try` の本体そのものは命令を持たない（例外の表 `Chunk::try_ranges`）。以前の `SetupTry` / `PopTry` は無くした。
    SaveStackLen(u16),
    /// 例外の処理（`except` の照合と本体・`finally` の例外の経路）を終える: ハンドラのスタックのフラグを 1 つ降ろし、外側で処理していた
    /// 例外を戻す（`handling::end_handling`・known_bugs.md #63）。
    EndHandling,
    /// `raise expr`: pop した例外値に `spans[idx]` を焼き、current_exception を設定して伝播する。
    Raise(u32),
    /// bare `raise`（再送出）／どの except にもマッチしなかったときの再伝播。
    /// current_exception を用いて伝播する（スタックには触れない）。
    Reraise,
    /// スタックトップを複製する（except 節の型照合で例外値を残すため）。
    Dup,
    /// pop した例外値が `names[name_idx]` 型にマッチするか（`exc_matches`）を Bool で push する。
    ExcMatch(u32),
    /// `block_return` の値をブロック式の `->T` アノテーションに対して検査する（#35/#43）。
    ///
    /// スタックトップを**消費せず**見て、合わなければ停止する。
    /// `tag` は**アノテーション文字列から**コンパイル時に決めた高速判定用の種別（#43）。
    /// ⚠ **型推論の結果ではない**（推論に頼ると #15e の「注釈は意味論の根拠ではない」を破る）。
    /// `TypeTag::Other` のときだけ `check_block_return_type` の一般判定へ落とす。
    /// 失敗時は必ず一般判定を通すので**エラー文言は 1 実装のまま**。
    CheckBlockReturn(u32, TypeTag),
    /// `loop_yield` の値を for/while 式の `->list[T]` アノテーションに対して検査する（#35/#43）。
    ///
    /// `names[idx]` は **`list[T]` そのもの**（エラー文言の `(from ->list[T])` に要る）。
    /// `tag` は**要素型**から決める。
    ///
    /// ⚠ **反復ごとに走る**ので、ここで文字列を触ってはいけない（#43 の計測で
    /// `loop_yield` 支配のベンチの **12.4%** がこの検査だった）。
    CheckLoopYield(u32, TypeTag),
    /// `names[idx]` を内部エラー文字列として返して停止する（ツリーウォークの `Err(msg)` と同じ経路・#34）。
    ///
    /// 用途は「**実行時に必ず失敗すると分かっている文**」を、コンパイル失敗（`VmForceError`）ではなく
    /// **ツリーウォークと同じメッセージ**で落とすこと。現在の発行元は囲むループの無い
    /// `break`/`continue` だけ。⚠ **飛び先索引を持たない**ので `peephole::code_target_mut` は不要。
    Fail(u32),
    // ── ブロック式（Phase V-C） ──
    /// 空の `Value::List` を push する（loop_yield の蓄積先の初期化）。
    BuildEmptyList,
    /// pop した値を `locals[slot]` のリスト（accumulator）へ追加する（`loop_yield`）。
    ListAppendLocal(u16),
    /// pop したリストが空なら `None`、非空ならそのリストを push する
    /// （for/while/block 式の値: 蓄積が空なら None）。
    ListOrNone,
    // ── デバッガ REPL（V-E。停止スコープの生変数へ名前でアクセス） ──
    /// 現在のスコープから `names[name_idx]` の値を名前引きで push する（`get_val`）。未定義なら NameError。
    LoadName(u32),
    /// pop した値を `let dbg::name` として現在のスコープへ宣言する（不変・`let` 意味論）。
    DeclareName(u32),
    /// 入れ子 `fn` 定義（#27）。`chunk.fn_defs[idx]` から関数値を作り slot へ格納する。
    ///
    /// ⚠ **キャプチャは不変な外側ローカルに限る**（コンパイラが保証）。可変キャプチャは
    /// 外側ローカルとのセル共有が要るが、VM のフラット slot は `Value` 直値なので表現できない。
    MakeFn(u32),
    /// 関数本体の `enum` 定義（#68）。`chunk.enum_defs[idx]` からクラス 2 つ（メンバーのクラスと
    /// `Name` クラス）を組み立て、`Name` クラス**だけを push** する
    /// （呼び出し側が `StoreLocal` で slot へ落とす）。メンバーのクラスは名前で宣言しない。
    ///
    /// ⚠ **定義文なのに op がある**のは、`Name` の記憶域が slot だから（#10-d の例外）。
    /// リゾルバの `collect_base_decls` が関数本体の `enum` に base slot を採番するので、
    /// `declare_var` に任せると読みの `LoadLocal` が**別の変数を読む**。
    /// 最上位・モジュール本体の `enum` は `is_toplevel_compile_target` が除外するので
    /// 従来どおりツリーウォーク（`exec_enum_def`）が実行する。
    EnumDef(u32),
    /// `for k, v in ...` のタプル分解（#27-c）。`locals[slot]` のタプルを検査して
    /// **要素を順に push** する（呼び出し側は `StoreLocal` を逆順に並べて受ける）。
    /// フィールドは (src_slot, 要素数)。
    ///
    /// タプルでなければ `TypeError`、要素数が合わなければ `ValueError`。
    /// ⚠ 文言は #33 まで `exec_for_stmt`（削除済み）と揃えていたもの。**今は唯一の実装**なので
    /// 勝手に変えると例題の期待出力が動く（基準は `compare_python_impl.ps1` の参照実装）。
    UnpackTuple(u16, u16),
    /// `let a, b = t`（#27-c）。pop した値を `tuple_decls[idx]` に従って分解束縛する。
    ///
    /// 束縛先が slot かグローバル宣言かは `TupleDecl::slots` が持つ。検査・エラー文言・
    /// `let` の freeze / `mut` の deep_copy はツリーウォークと同じ `let_tuple_values`。
    LetTuple(u32),
    /// `let a, b = (x, y)`（右辺が組の表示・speed_plan.md 3-7）: `BuildTuple(n); LetTuple(idx)` と同じ結果。値が全部、数・文字列・
    /// 真偽値・`None` なら、組を作らずに束縛先へ動かす（どれも写しても同じ値で、凍らせるオブジェクトも無い）。ほかは組を作って `LetTuple` と
    /// 同じ経路を通る。コンパイラは、束縛先が全部この関数の中で（`TupleDecl::exact`）、数が `n` と同じときだけ出す。
    /// フィールドは (tuple_decls の番号, n)。
    LetTupleParts(u32, u16),
    /// `freeze x`（#27-c）。フィールドは (name_idx, span_idx)。
    ///
    /// 値はスタックに載せない。`exec_freeze` をそのまま呼ぶ（`__freeze__` の呼び出しや
    /// クロージャセル検査を含む意味論はツリーウォークと同一の 1 実装）。
    FreezeVar(u32, u32),
    /// `src on/once handler`（#27-c）。スタックは `[source, handler]`。
    /// フィールドは (is_once, is_async)。
    EventSubscribe(bool, bool),
    /// `src off handler`（#27-c）。スタックは `[source, handler]`。
    EventUnsubscribe,
    /// キーワード/可変長引数つき呼び出し（#27-c）。スタックは `Op::Call` と同じ
    /// `[callee, arg0..argN-1]` で、引数名だけ `chunk.kw_calls[idx]` が持つ。
    ///
    /// 可変長 `f(... = A, B, C)` は**コンパイラが `BuildList` で 1 値に畳む**ので、
    /// スタック上の引数は常に 1 引数 1 値。`eval_call_args` が作る
    /// `(Some("..."), Value::List, true)` と同じ形になる。
    CallKw(u32),
    /// テンプレート呼び出し `Tmpl[T](args)`（#27-c）。スタックは `[tmpl, arg0..argN-1]`。
    /// フィールドは (type_arg_lists の index, 引数の数, mut マスク)。
    ///
    /// ツリーウォークの `eval_call` の `TemplateInstantiate` 分岐と同じく
    /// `instantiate_template` の本体（`instantiate_template_args`）を通る。
    /// **位置引数のみ**（キーワード引数はコンパイラが bail する。`Call` と同じ制限）。
    CallTemplate(u32, u16, u32),
    /// スライス式 `a[b:e:s]` の `b:e:s` 部分（#27-c）。スタックは `[begin, end, step]`。
    /// 3 つを pop して `Value::Slice` を push する。
    ///
    /// **省略された要素はコンパイラが `Op::Nil` を積む**ので、op にオペランドは要らない
    /// （`slice_from_values` が `Value::None` を「無し」に畳む）。検査もエラー文言も
    /// ツリーウォークと同じ 1 実装（`Interpreter::slice_from_values`）。
    BuildSlice,
    /// pop した値で**グローバルを新規宣言**する（#10-c: 最上位の `let`/`mut`/`const`）。
    /// フィールドは (name_idx, 宣言の種類)。
    ///
    /// コピー・フリーズ・可変性の扱いは `DeclKind` が担う。ツリーウォークの
    /// `exec_let` / `exec` の `Const`/`Mut` アームと**同じ判断を同じ順序で**行う
    /// （実体は `Interpreter::vm_declare_global`）。
    ///
    /// ⚠ **4 つの op に分けず種類はオペランドで持つ**。op を増やすと `Op` のサイズと
    /// ディスパッチの配置に効き、E2E ベンチが**どちら向きにも ±5% 揺れる**（#28 の実測）。
    /// 意味が同じものを別 op に分ける理由は無い。
    DeclareGlobal(u32, DeclKind),
    /// メソッド本体の `Self`（#27）: レシーバのクラスを `Value::Class` として push する。
    ///
    /// ツリーウォークは `exec_fn_evaled` が `Self` をスコープへ宣言するが、VM のフレームは
    /// フラットバッファでスコープを持たない。値の出どころは同じレシーバ
    /// （`Interpreter::class_context` がレシーバのクラスを返す）なので意味論は一致する。
    /// コンパイラは `self` パラメータを持つ本体でのみ emit する。
    LoadSelfClass,
    /// `obj::Trait.attr` の読み（#27）: pop obj, push `trait_access_evaled(obj, names[t], names[a])`。
    /// フィールドは (trait_name_idx, attr_idx)。
    GetTraitAttr(u32, u32),
    /// `obj::Trait.attr = v` の書き（#27）: スタックは `[obj, value]`。
    /// value・obj を pop して `trait_assign_evaled` で代入する（値は push しない）。
    /// フィールドは (trait_name_idx, attr_idx)。
    SetTraitAttr(u32, u32),
    /// `break_point`（#27）: `spans[idx]` でデバッガ REPL に入る（`exec_breakpoint` へ委譲）。
    ///
    /// ⚠ 実行後は **`Flow::NextAfterCall` を返す**こと。ここでデバッグセッションが始まるので、
    /// `Flow::Next` だと現フレームが停止判定を持たないまま走り抜ける（#1 で直した既存バグと同じ形）。
    BreakPoint(u32),
    // ── 添字・コレクションリテラル（タスク #5） ──
    /// 添字読み: pop key, pop obj, push `eval_subscript(obj, key)`（`obj[key]`）。
    Subscript,
    /// CPython のオブジェクトから読んだ値（`Subscript` の直後・`pl[i]` / `d[k]`）を、型検査が載せた宣言の型と照合する（pandas_import_plan.md
    /// の 2-12）。中身は添字の node-id（注釈 `py_reads` を引く）。pop v, push 照合した v（`float` へ寄せることがある）。
    CheckPyRead(u32),
    /// CPython のオブジェクトの属性の読み（`GetAttr` などの直後・`pm.v` / `obj.n`・Python のモジュールの変数・属性・property）を、型検査が
    /// 載せた宣言の型と照合する（open_bugs.md の #21）。フィールドは (宣言の型の番号〔`Chunk::py_attr_checks`〕, 属性の名前の
    /// name_idx〔エラーの文に出す〕)。pop v, push 照合した v（数・文字列・真偽値がそのまま合うなら積み場に触れない）。
    CheckPyAttr(u32, u32),
    /// 文字列の連結の連なり（`name + "#" + str(i)`・f 文字列・speed_plan.md 3-4）: 積み場の上の `n` 個（3 以上）を左からつないだ 1 つの
    /// 文字列にする。どれも文字列なら長さを先に足して 1 回の確保で作る（途中の文字列を作らない）。文字列でない値があれば、`+` を左から
    /// 順に行う（同じ値・同じエラー）。⚠ コンパイラは、部分がどれも静的に `str` の連なりにだけ出す。
    StrConcat(u16),
    /// `s += <右辺>` / `s = s + a + b ..`（`s` は局所変数のスロット `slot`・部分は静的に `str`・speed_plan.md 3-4・object_memory_plan.md 3-13 の ⅴ）:
    /// 積み場の上の `n` 個の部分をスロットの文字列の後ろへ足し、スロットの値を結果で置き換える（変数の値を積み場へ写さないので、ほかに持ち手が
    /// 無ければ参照カウントは 1 でボックスを伸ばす・`SharedText::push_replacing`）。どれかが文字列でなければ、スロットの値から `+` を左から順に（同じ値・同じエラー）。
    StrAppendLocal(u16, u16),
    /// 切り出し `obj[b:e:s]`（speed_plan.md 2-21）: スタックは `[obj, begin, end, step]`（省略は `Nil`）。4 つを pop して結果を push する。
    /// `BuildSlice; Subscript` と同じ結果で、組み込みの値ならスライスの値を作らない。
    SubscriptSlice,
    /// 添字書き: pop value, pop key, pop obj, `eval_setitem(obj, key, value)`（`obj[key] = value`）。
    SetIndex,
    /// `^名前` — メタ情報を引く（設計書 §1.5 / タスク 4-0）。
    ///
    /// 被演算子は**名前プール**の索引（飛び先ではない）。展開器が埋めた宣言表から引く。
    /// ⚠ 通常実行では表が空なので必ず失敗する。1-3 の位置制限で通常コードには書けないので、
    /// ここへ来るのは展開漏れだけ。
    MetaInfo(u32),
    /// `code:` ブロックの構築（設計書 §1.2 / §1.4・タスク 2-0）。
    ///
    /// 被演算子は**雛形**（`Value::Code`）の定数番号。雛形にはスプライス（`<! !>`）が
    /// 穴として残っている。スタック末尾にはその穴の数だけ値が**出現順に**積まれていて、
    /// pop して雛形へ差し込み、出来上がった `Value::Code` を push する。
    ///
    /// ⚠ スプライスが 1 つも無い `code:` は `Const` 1 命令で済む（コンパイラが分ける）。
    /// ⚠ 穴の数は雛形から数えるので被演算子は 1 つでよい。
    MakeCode(u32),
    /// リテラルリスト構築: 末尾 N 要素を pop して `Value::List` を push（`[a, b, ..]`）。
    BuildList(u16),
    /// 要素の種類の決まったリテラルリスト構築: 末尾 N 要素を pop して、種類 `u8`（`ast::ListElemKind` の数）の配列の `Value::List` を push
    /// （`[1, 2, 3]`・`BuildList(N)` ＋ `PackElems` と同じ結果・object_memory_plan.md 4-6・`ListData::take_top`）。
    /// フィールドは (要素の数, 種類)。
    BuildListOf(u16, u8),
    /// リテラルタプル構築: 末尾 N 要素を pop して `Value::Tuple`（要素型名収集）を push（`(a, b, ..)`）。
    BuildTuple(u16),
    /// リテラル集合構築: 末尾 N 要素を pop して `Value::Set`（`set_insert` で重複排除）を push（`{a, b, ..}`）。
    BuildSet(u16),
    /// リテラル辞書構築: 末尾 2N 要素（k0,v0,k1,v1,..）を pop して `Value::Dict` を push（`{k: v, ..}`）。
    BuildDict(u16),
    /// 辞書の合成: 末尾の辞書（展開元）を pop し、**その下の辞書へ全エントリを挿入**する。
    ///
    /// `{a: 1, **b, c: 2}` の `**b` 用。**後から来たキーが勝つ**（Python と同じ）。
    /// ⚠ 展開元が辞書でなければ実行時 `TypeError`（黙って捨てない）。
    DictMerge,
    /// 列の展開: 末尾の値（展開元）を pop し、**その下のリストへ全要素を追加**する。
    ///
    /// `[a, *b, c]` / `(*a, 9)` / `{*a, 1}` の `*b` 用。
    /// ⚠ 展開元は `drain_iterable` を通すので list / tuple / set / str / range /
    /// ジェネレータのどれでもよい（呼び出し引数の `*` と同じ広さ）。
    SeqExtend,
    /// 展開を含む列リテラルの仕上げ: 蓄積したリストを目的の容器へ変換する。
    ///
    /// `0` = list（そのまま）/ `1` = tuple / `2` = set（`set_insert` で重複排除）。
    /// ⚠ 展開が無い列リテラルは従来どおり `BuildList` / `BuildTuple` / `BuildSet` の
    /// 1 命令なので、**既存のバイトコードは変わらない**。
    SeqFinish(u8),
    /// 頂上の `list` の要素・`dict` の値を、型検査が書いた配列の種類（`ast::ListElemKind` の数・1 = `f64`・2 = `i64`）に詰め直す
    /// （`*` の展開を含むリテラル・辞書のリテラルを作った直後・object_memory_plan.md 2-4 の ② / ③）。入らなければ何もしない（`ListData::pack`）。
    PackElems(u8),
    /// 種類 `u8`（`ast::ListElemKind` の数）の並びの空の `list` を push する（型の付いた空の `[]`・内包の蓄積先・2-4 の ②）。
    /// `BuildList(0)` / `BuildEmptyList` ＋ `PackElems` の 1 命令版（空の `list` を作るたびに 2 命令を回さない）。
    BuildEmptyListOf(u8),
    /// 頂上の `new_type` の値を、`u8` 段上の親の型の値に替える（`0` は根の組み込みの型の値・型検査の `as_base` のフラグ・
    /// object_memory_plan.md D-17・2-9・`Interpreter::new_type_value`）。
    NewTypeValue(u8),
    /// 頂上の `Ok(..)`（`true`）/ `Err(..)`（`false`）を中の値に替える。`if r.is_OK():` / `if r.is_ERR():` で絞り込んだ変数の読み
    /// （識別子の `ConstCell::result_inner` のフラグ・open_bugs.md #31・`Interpreter::result_inner`）。違う側の値は `TypeError`。
    ResultInner(bool),
    /// 頂上の `uint` の値を `int` の値に替える（`i64` に収まらなければ `OverflowError`）。`int` を期待する所に置いた `uint` の式と
    /// 算術の `uint` の被演算子（型検査の `uint_to_int` のフラグ・open_bugs.md #1・`Interpreter::uint_to_int`）。
    UIntToInt,
    /// [.., 新しい値, 代入先の今の値] から古い値を降ろし、新しい値を再代入の規則で写す（`Interpreter::reassign_copy`・`mut x = e` と同じく
    /// 共有している値は写す・数・文字列はそのまま）。グローバル・モジュールの名前・`static mut` への再代入（`x = e` / `x <op>= e`）が
    /// `<値>; Load; CopyForAssign; Store` と並べて使う（open_bugs.md #75）。局所変数・セルは `StoreLocalDeepCopy` / `StoreCellDeepCopy`。
    CopyForAssign,
    // ── ジェネレータ（タスク #8） ──
    /// `yield expr`: pop した値を産出して**本体を中断する**（bug_fix.md B13）。以前は共有バッファへ積むだけで本体は最後まで走っていた（先行評価）。
    /// （eager 収集・ツリーウォークの `Stmt::Yield` と同一意味論。値は産出するだけで制御は継続）。
    Yield,
    // ── async（タスク #9） ──
    /// `target <- async->T: body`: pop した AsyncManager に `chunk.async_blocks[idx]` のタスクを投入する。
    /// 捕捉変数は frame から読み、`vm_async_submit`（capture_env 経由）で env を組む（ツリーウォーク一致）。
    AsyncSubmit(u32),
    /// スタックトップが `Int` なら `Float` へ昇格する（案 B・2026-09-08）。それ以外は素通し。
    ///
    /// 型注釈が `float`（C ABI 別名 `float32`/`float64` を含む）の `let`/`mut`/`const` 宣言で、
    /// 値をストアする**直前**に置く。ツリーウォークの
    /// [`crate::interpreter::exec::vars::coerce_binding`] と**同一の判断**。
    ///
    /// ⚠ 昇格は `int` → `float` の一方向のみ。逆は情報を落とすので行わない。
    /// ⚠ 対象はスカラの `float` 注釈だけ（`list[float]` の要素単位の昇格は行わない）。
    CoerceFloat,
    // ⚠⚠ **新しい op は必ずここ（末尾）へ足す。** `vm/op_prof.rs` が
    //    **宣言順のインデックス表**（`--features prof` 専用・自動生成）を持っており、
    //    途中へ挿すと以降の採番が全部ずれる。
    /// 超命令（call_speed_plan.md 3-1）: 局所変数の関数を呼ぶ。`LoadLocal(slot); ...args...; Call(..)` と同じ結果だが、関数の値を
    /// 積まずに frame から読む（関数の値の複製・捨てる手間と命令 1 つが消える）。スタックは `[arg0, .., argN-1]`（→ `[result]`）。
    /// フィールド: (slot, argc, name_idx, mut_mask, span_idx, node_id)。`name_idx` は `u16`（`Op` の大きさを 20 バイトに保つ。
    /// 入らなければコンパイラは `Call` を出す）。
    /// ⚠ 関数は引数の**後に**読むので、コンパイラは引数の評価が局所変数を束縛し直せない形（`Compiler::may_rebind_locals`）でだけ出す。
    CallLocal(u16, u16, u16, u32, u32, u32),
    /// 超命令（call_speed_plan.md 3-1）: 大域の関数を呼ぶ。`LoadGlobal(name_idx, cache_idx); ...args...; Call(..)` と同じ結果だが、
    /// 関数の値を積まずに大域から読む。スタックは `[arg0, .., argN-1]`（→ `[result]`）。
    /// フィールド: (argc, name_idx, cache_idx, mut_mask, span_idx, node_id)。`name_idx` / `cache_idx` は `u16`（`Op` を 20 バイトに保つ）。
    /// ⚠ 関数は引数の**後に**読む（`LoadGlobal` は先に読む）ので、コンパイラは引数が定数と局所変数の読み出しだけの呼び出しにだけ出す
    ///   （引数の評価が大域を書き換えない・エラーを出さないので、名前が無いときの `NameError` も同じ順で出る）。
    /// ⚠ 型検査が関数と見た名前にだけ出す（クラスの生成などは外れの経路が `LoadGlobal` + `Call` より遅い）。型は命令を選ぶ手がかり
    ///   だけで、どの値が来ても結果は同じ。
    CallGlobal(u16, u16, u16, u32, u32, u32),
    /// `StrAppendLocal` の最上位のグローバル版（`s += ..` / `s = s + ..`・object_memory_plan.md 3-13 の ⅴ）: (name プール index, 書きの
    /// キャッシュ枠 index〔`StoreGlobal` と同じ〕, 部分の数)。キャッシュが当たれば昇格済みのセルの値を結果で置き換える。外れれば
    /// `LoadGlobal` と同じ名前引きで読み、`+` を左から順に行い、`StoreGlobal` のミス経路で書く（キャッシュを焼く）。
    /// ⚠ 末尾に置く（宣言の途中に足すとほかの命令の番号がずれ、VM の空のループが 12.8 → 15.0 ns になった）。
    StrAppendGlobal(u32, u32, u16),
}


/// 最上位宣言の種類（#10-c・`Op::DeclareGlobal` のオペランド）。
///
/// ツリーウォーク側の対応:
/// - `Const`            … `exec` の `Stmt::Const` アーム（コピーもフリーズもしない）
/// - `Mut`              … `exec` の `Stmt::Mut` アーム（**常に** `deep_copy_value`）
/// - `LetPlain`         … `exec_let` の「不変ソース／リテラル」分岐（そのまま束縛）
/// - `LetFreezeInstance`… `exec_let` の「非識別子式」分岐（常に copy+freeze・L2。名前は歴史的）
///
/// - `LetFromIdent`     … `exec_let` の「識別子ソース」分岐（#27-c）
///
/// ⚠ `LetFromIdent` だけ**コンパイル時に結論を出さない**。`exec_let` はソース変数の
/// 可変性を実行時の `get_var` で見て分岐するので、VM も同じ実行時判断を行う
/// （ソース名の index を持ち回るだけ）。予測して op を選ぶと再宣言や再束縛で
/// ずれる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclKind {
    /// `const x = e`
    Const,
    /// `mut x = e`
    Mut,
    /// `let x = e`（ソースが不変と分かっている／リテラル）
    LetPlain,
    /// `let x = e`（非識別子式。常に deep_copy + freeze・L2）
    LetFreezeInstance,
    /// `let x = <識別子>`（#27-c）。フィールドは**ソース名**の index。
    /// 実行時に `get_var(src)` を引き、可変なら copy+freeze・不変ならそのまま・
    /// 変数でなければ `LetFreezeInstance` と同じ扱い（＝`exec_let` と同一の分岐）。
    LetFromIdent(u32),
}

#[cfg(test)]
mod type_tag_tests;

#[cfg(test)]
mod size_tests;
