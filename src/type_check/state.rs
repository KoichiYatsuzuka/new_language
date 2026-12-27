// type_check/state.rs — 型検査の進行に伴って変化するカーソル状態。
//
// Phase 5A で `TypeChecker` から切り出したサブ構造体のひとつ。
// 依存グラフ上は**葉**であり、`TypeRegistry` / `Diagnostics` を一切参照しない。
// この性質を保つため、ここで診断を報告してはならない（例: `declare` は重複宣言を
// 判定せず、ただ上書きする）。エラーを出すかどうかの判断は呼び出し側の責務。

use std::collections::HashMap;

use super::types::{FnSig, InferredType, VarInfo};

/// [`CheckState::swap_scopes`] が退避したスコープの積み。
pub(super) struct SavedScopes {
    scope_stack: Vec<HashMap<String, VarInfo>>,
    local_fn_sigs: Vec<HashMap<String, Vec<FnSig>>>,
    local_enums: Vec<LocalEnums>,
}

/// 1 つのスコープで宣言した `enum` の名前 → メンバーの型。
type LocalEnums = HashMap<String, HashMap<String, InferredType>>;

/// 検査中のスコープスタックと「今どこを検査しているか」を保持する。
pub(super) struct CheckState {
    /// 変数スコープのスタック。インデックス 0 がグローバルスコープ、末尾がローカルスコープ。
    scope_stack: Vec<HashMap<String, VarInfo>>,
    /// 現在型検査中の関数名。`None` はトップレベルまたはクラス本体を示す。
    current_fn_name: Option<String>,
    /// 現在型検査中の関数の**宣言された戻り値型**（0-3）。`return` の照合に使う。
    ///
    /// ⚠ **名前（`current_fn_name`）からレジストリを引いて代用してはいけない。**
    /// オーバーロード・メソッド・入れ子関数では名前だけでシグネチャが一意に定まらない。
    /// ⚠ `enter_fn` で**張り替える**（継承しない）。入れ子 `fn` の `return` が
    /// 外側の関数の戻り値型と照合されると嘘の判定になる。
    current_fn_return: Option<InferredType>,
    /// 現在型検査中のクラス名。`None` はクラス外を示す。
    current_class_name: Option<String>,
    /// trait の本体を検査中か。クラスの本体（trait の既定のメソッドの写しを含む）では `false`。
    pub(super) in_trait_body: bool,
    /// 検査中のクラスが別のモジュールの trait から継いだメソッドの写しの、元の宣言（`TypeChecker::home_copies`・open_bugs.md #38）。
    pub(super) home_copies: Vec<crate::ast::SrcRange>,
    /// その写しの本体を検査中か。写しは trait のモジュールの名前しか使わないので、このファイルの最上位の名前を隠してもよい。
    pub(super) in_home_copy: bool,
    /// **`gen` 本体の直下を検査中か**（bug_fix.md B13）。
    ///
    /// ⚠⚠ `yield` は**自分のフレームにしか現れてはいけない**。これが崩れると
    /// 「中断は `vm::run` を 1 回抜けるだけで済む」というコルーチン化の前提が成り立たない。
    /// ⇒ `fn` に入るとき **false に張り替える**（継承しない）のが要点で、
    ///   `gen` の中の入れ子 `fn` でも `yield` がエラーになる。
    /// ⚠ ブロック式・`if`・ループは**同じフレーム**なので張り替えない。
    in_gen_body: bool,
    /// `for`/`while` 式の入れ子深さ。1 以上のとき `block_return` は
    /// 型エラー `BlockReturnInLoopExpr` になる。
    block_return_forbidden_depth: usize,
    /// **`block_return` / `loop_yield` / `return` / `break` / `continue` の行き先になる構文**の入れ子（内側が末尾・open_bugs.md #34）。
    /// 関数の本体（`JumpFrame::Fn`）が仕切りで、その外は見ない。[`Self::jump_target`] で引く。
    jump_frames: Vec<JumpFrame>,
    /// **いちばん内側のブロック式の `->T` 注釈**（`block_return` / `loop_yield` の
    /// 照合先・タスク 5.2）。
    ///
    /// ⚠⚠ **1 本のスタックでなければならない。** `examples/.../block_return_typecheck.ar`
    /// （#35）が仕様として固定している「**内側の注釈が効く**」がこれ:
    ///
    /// ```arrow
    /// let f = for i in range(4) ->list[int]:
    ///     let _ = if i == 1 ->int:
    ///         loop_yield "not checked here"   # 内側の注釈は `int` で list[T] ではない
    ///         block_return 0                  # ⇒ loop_yield は検査されない
    ///     else:
    ///         0
    ///     loop_yield i                        # ここは外側の `list[int]` が効く
    /// ```
    ///
    /// ⇒ `block_return` と `loop_yield` で**別のスタックにしてはいけない**
    ///   （別にすると `loop_yield` が内側の `->int` を貫いて外側へ届いてしまい、
    ///   この例題が**偽エラー**になる。実際に一度そう実装して `scan_examples` が落ちた）。
    ///
    /// ⚠ **注釈が付いた式だけ**を積む。注釈なしの `block:` 文・`if` 文は積まないので
    /// 中の `block_return` は外側の注釈と照合される（例題 7・8 がこの形）。
    /// ⚠ **関数本体に入るときは `None` を積む**（継承しない）。入れ子 `fn` の
    /// `block_return` が外側のブロック式の注釈と照合されると嘘の判定になる。
    block_expr_expected: Vec<Option<InferredType>>,
    /// 内包表記の `loop_yield` の値の型（いちばん内側の内包表記の分と、それを積んだときの `block_expr_expected` の深さ）。
    /// 同じ深さの `loop_yield` だけが、その内包表記の要素（入れ子の `for` / `if` 文は透過する・要素の式の中の式は別の深さ）。
    comprehension_yields: Vec<(usize, Vec<InferredType>)>,
    /// **`freeze` 済みの名前**（タスク 7.2・検体 `Z7`）。
    ///
    /// ⚠⚠ **可変性フラグ（`VarInfo::mutable`）を落としてはいけない。** 実測すると
    /// `freeze` が禁じるのは**再束縛だけ**で、中身の変更は通る:
    ///
    /// | `freeze xs` の後 | 実行時 |
    /// |---|---|
    /// | `xs = [2]` | **`TypeError: cannot assign to immutable variable`** |
    /// | `xs.append(2)` | 通る（`[1, 2]`） |
    /// | `xs[0] = 2` | 通る（`[2]`） |
    ///
    /// `mutable: false` に降格すると後ろ 2 つまで弾いてしまい**偽陽性**になる。
    /// ⇒ 再束縛だけを見る独立した集合として持つ。
    ///
    /// ⚠ スコープ単位で積む（内側で `freeze` しても外側には効かない）。実行時は
    /// 外側にも効くので**取りこぼす**が、偽陽性を出すよりよい。
    /// **いま見えているテンプレート型変数**の名前（`fn f[T]` / `class C[T]` の `T`）。
    ///
    /// ⚠⚠ `InferredType::from_ann` は**大文字始まりの未知の識別子をクラス名として扱う**
    /// （`NamedInstance("T")`）。型変数と実在のクラスが区別できないため、これを持たないと
    /// `class Box[T]: mut v: T` の `self.v = 0` や `fn conv[T](…) -> T: return n` が
    /// **偽の型エラー**になる（実測）。
    ///
    /// クラス本体に入るときとテンプレート関数に入るときに積み、抜けるときに戻す
    /// （メソッドの中からは囲みクラスの型変数も見えるので**スタック**にしてある）。
    type_params: Vec<String>,
    /// **クラス・trait の本体のスコープの深さ**（name_scope_plan.md の 1-3）。
    ///
    /// クラスの本体の直下では、メンバー（フィールド・`const`・`static mut`・メソッド）を変数として
    /// **宣言しない**（[`Self::in_class_body`]）。実行時も参照実装も、メンバーは `self.x` / `C.K` でしか
    /// 読めない。以前は宣言していたので、メソッドの中の裸の `font` がフィールドの型の変数として引けた
    /// （§0 の A3）うえ、同じ名前のローカル（`let n = ..`）が再宣言のエラーになっていた。
    class_body_depths: Vec<usize>,
    /// **後で実行される本体**（`fn` / `gen` / メソッドの本体）の入れ子の深さ（name_scope_plan.md の 1-4）。
    /// 1 以上なら、まだ束縛していないモジュールの最上位の名前を読んでよい（前方参照・`check_name_defined`）。
    /// 入った本体ごとの、本体の直下のスコープの深さ（内側が末尾）。`static mut` が本体の直下か（[`Self::in_fn_body_top`]・open_bugs.md #59）。
    deferred_scopes: Vec<usize>,
    /// **入れ子の関数のシグネチャ**（`scope_stack` と同じ順序・name_scope_plan.md の 1-7）。
    /// 最上位の関数はレジストリの `fn_sigs` が持つ。入れ子の関数はここに、定義したスコープで積む。
    local_fn_sigs: Vec<HashMap<String, Vec<FnSig>>>,
    /// **関数・ブロックの中で宣言した `enum` のメンバー**（`scope_stack` と同じ順序・open_bugs.md #136）。
    /// レジストリの表は名前がキーで 1 つしか持てないので、別々のブロックの同じ名前の `enum` は、ここから内側のスコープ順に引く。
    local_enums: Vec<LocalEnums>,
    /// 絞り込みを外したスロットのスコープの深さ（外した順・open_bugs.md #33）。ループの本体の検査の間に、ループの外で絞り込んだ
    /// 変数の絞り込みが外れたかを見るのに使う（`TypeChecker::with_loop_recheck`）。
    widen_log: Vec<usize>,
}

impl CheckState {
    /// グローバルスコープの初期内容を与えて生成する。
    pub(super) fn new(global: HashMap<String, VarInfo>) -> Self {
        Self {
            scope_stack: vec![global],
            current_fn_name: None,
            current_fn_return: None,
            current_class_name: None,
            in_trait_body: false,
            home_copies: Vec::new(),
            in_home_copy: false,
            in_gen_body: false,
            block_return_forbidden_depth: 0,
            jump_frames: Vec::new(),
            block_expr_expected: Vec::new(),
            comprehension_yields: Vec::new(),
            type_params: Vec::new(),
            class_body_depths: Vec::new(),
            deferred_scopes: Vec::new(),
            local_fn_sigs: vec![HashMap::new()],
            local_enums: vec![HashMap::new()],
            widen_log: Vec::new(),
        }
    }

    // ── スコープ ──────────────────────────────────────────────────────────────

    /// 新しいスコープをスタックに積む。
    pub(super) fn push_scope(&mut self) {
        self.scope_stack.push(HashMap::new());
        self.local_fn_sigs.push(HashMap::new());
        self.local_enums.push(HashMap::new());
    }

    /// 現在のスコープをスタックから取り除く。グローバルスコープは取り除かない。
    pub(super) fn pop_scope(&mut self) {
        if self.scope_stack.len() > 1 {
            self.scope_stack.pop();
            self.local_fn_sigs.pop();
            self.local_enums.pop();
        }
    }

    /// スコープの積みを `global` だけにした積みと取り替え、元の積みを返す（[`Self::restore_scopes`] へ渡す）。
    ///
    /// import 先のモジュールの本体を、取り込む側の名前が見えない大域で検査するため（known_bugs.md の #21 ②）。
    /// import は最上位にしか書けないので、ほかの位置の状態（今の関数・クラスの本体の深さ…）は最上位のまま。
    pub(super) fn swap_scopes(&mut self, global: HashMap<String, VarInfo>) -> SavedScopes {
        SavedScopes {
            scope_stack: std::mem::replace(&mut self.scope_stack, vec![global]),
            local_fn_sigs: std::mem::replace(&mut self.local_fn_sigs, vec![HashMap::new()]),
            local_enums: std::mem::replace(&mut self.local_enums, vec![HashMap::new()]),
        }
    }

    /// [`Self::swap_scopes`] が返した積みに戻す。
    pub(super) fn restore_scopes(&mut self, saved: SavedScopes) {
        self.scope_stack = saved.scope_stack;
        self.local_fn_sigs = saved.local_fn_sigs;
        self.local_enums = saved.local_enums;
    }

    /// 関数かブロックの中か（最上位でない）。
    pub(super) fn in_local_scope(&self) -> bool {
        self.local_enums.len() > 1
    }

    /// 関数・ブロックの中の `enum` のメンバーを今のスコープに積む。最上位の `enum` はレジストリが持つので何もしない。
    pub(super) fn declare_local_enum(&mut self, name: &str, members: HashMap<String, InferredType>) {
        if self.in_local_scope() {
            if let Some(top) = self.local_enums.last_mut() {
                top.insert(name.to_string(), members);
            }
        }
    }

    /// 今見えている、関数・ブロックの中の `enum` のメンバー（内側のスコープから引く）。
    pub(super) fn local_enum(&self, name: &str) -> Option<&HashMap<String, InferredType>> {
        self.local_enums.iter().rev().find_map(|s| s.get(name))
    }

    /// 入れ子の関数のシグネチャを今のスコープに積む（同じスコープの同じ名前は多重定義として並ぶ・1-7）。
    pub(super) fn declare_local_fn(&mut self, name: String, sig: FnSig) {
        if let Some(top) = self.local_fn_sigs.last_mut() {
            top.entry(name).or_default().push(sig);
        }
    }

    /// 入れ子のテンプレートの `fn` / `gen` を今のスコープに積む（シグネチャは型引数が決まるまで無い・open_bugs.md #36）。
    pub(super) fn declare_local_template(&mut self, name: &str) {
        if let Some(top) = self.local_fn_sigs.last_mut() {
            top.insert(name.to_string(), Vec::new());
        }
    }

    /// 名前 `name` が、今見えている入れ子のテンプレートの `fn` / `gen` か。
    pub(super) fn is_local_template(&self, name: &str) -> bool {
        self.lookup_local_fn(name).is_some_and(Vec::is_empty)
    }

    /// 今見えている入れ子の関数のシグネチャ（内側のスコープから引く）。
    ///
    /// ⚠ 同じ名前の変数が**より内側**で宣言されていれば、その変数が関数を隠すので `None`。
    pub(super) fn lookup_local_fn(&self, name: &str) -> Option<&Vec<FnSig>> {
        let fn_depth = self.local_fn_sigs.iter().rposition(|m| m.contains_key(name))?;
        if self.lookup_depth(name).is_some_and(|d| d > fn_depth) {
            return None;
        }
        self.local_fn_sigs[fn_depth].get(name)
    }

    /// 現在スコープに変数を宣言する。同名の変数があれば上書きする。
    pub(super) fn declare(&mut self, name: String, ty: InferredType, mutable: bool) {
        self.declare_with_contents(name, ty, mutable, mutable);
    }

    /// 付け替えの可否と中身の書き換えの可否を別々に指定して宣言する（`from m import X`）。
    pub(super) fn declare_with_contents(
        &mut self,
        name: String,
        ty: InferredType,
        mutable: bool,
        contents_mutable: bool,
    ) {
        self.scope_stack
            .last_mut()
            .unwrap()
            .insert(name, VarInfo { ty, mutable, contents_mutable, binding: None, konst: None, result_inner: None, narrowed_from: None, may_be_new_type: false, origins: Vec::new() });
    }

    /// 今のスコープの変数 `name` に `const` の値を付ける（[`VarInfo::konst`]）。
    pub(super) fn set_konst(&mut self, name: &str, lit: crate::ast::ConstLit) {
        if let Some(v) = self.scope_stack.last_mut().and_then(|s| s.get_mut(name)) {
            v.konst = Some(lit);
        }
    }

    /// 変数 `name` の値を作った式を足す（[`VarInfo::origins`]）。
    pub(super) fn add_origins(&mut self, name: &str, origins: Vec<std::rc::Rc<super::temp_writes::Origin>>) {
        if let Some(v) = self.scope_stack.iter_mut().rev().find_map(|s| s.get_mut(name)) {
            v.origins.extend(origins);
        }
    }

    /// 今のスコープの変数 `name` を、`Result` の中の値に絞り込んだ変数にする（[`VarInfo::result_inner`]・open_bugs.md #31）。
    pub(super) fn set_result_inner(&mut self, name: &str, ok: bool) {
        if let Some(v) = self.scope_stack.last_mut().and_then(|s| s.get_mut(name)) {
            v.result_inner = Some(ok);
        }
    }

    /// 今のスコープの変数 `name` を、型ガードで `from`（絞り込む前の型）から絞り込んだ変数にする（[`VarInfo::narrowed_from`]）。
    pub(super) fn set_narrowed_from(&mut self, name: &str, from: InferredType) {
        if let Some(v) = self.scope_stack.last_mut().and_then(|s| s.get_mut(name)) {
            v.narrowed_from = Some(from);
        }
    }

    /// 今のスコープの変数 `name` の値が、その型から作った `new_type` かもしれない（[`VarInfo::may_be_new_type`]）。
    pub(super) fn set_may_be_new_type(&mut self, name: &str) {
        if let Some(v) = self.scope_stack.last_mut().and_then(|s| s.get_mut(name)) {
            v.may_be_new_type = true;
        }
    }

    /// 変数 `name` の型ガードの絞り込みを外す（代入で絞り込んだ型と違う値が入ったとき・open_bugs.md #33）。内側のスコープから、
    /// 絞り込んだスロットを全部（外側で絞り込み、内側でまた絞り込んだものも）絞り込む前の型へ戻し、宣言のスロットで止まる。
    /// ⚠ `Result` の中の値に絞り込んだスロット（`result_inner`）は付け替えられないので触らずに先へ進む。
    pub(super) fn widen_narrowed(&mut self, name: &str) {
        for depth in (0..self.scope_stack.len()).rev() {
            let Some(v) = self.scope_stack[depth].get_mut(name) else { continue };
            if v.result_inner.is_some() {
                continue;
            }
            let Some(from) = v.narrowed_from.take() else { break };
            v.ty = from;
            v.may_be_new_type = false;
            self.widen_log.push(depth);
        }
    }

    /// 絞り込みを外した記録の今の長さ（[`Self::widened_at_or_below`] へ渡す）。
    pub(super) fn widen_mark(&self) -> usize {
        self.widen_log.len()
    }

    /// `mark` の後に、深さ `depth` 以下（外側）のスロットの絞り込みを外したか。
    pub(super) fn widened_at_or_below(&self, mark: usize, depth: usize) -> bool {
        self.widen_log[mark..].iter().any(|&d| d <= depth)
    }

    /// 今のスコープの変数 `name` を束縛の記録 `idx` に結び付ける（`VarInfo::binding`・エディタだけ・2-2）。
    pub(super) fn set_binding(&mut self, name: &str, idx: usize) {
        if let Some(v) = self.scope_stack.last_mut().and_then(|s| s.get_mut(name)) {
            v.binding = Some(idx);
        }
    }

    /// スコープスタックを内側から外側へ走査して変数情報を返す。見つからない場合は `None`。
    pub(super) fn lookup(&self, name: &str) -> Option<&VarInfo> {
        self.scope_stack.iter().rev().find_map(|s| s.get(name))
    }

    /// 見えるローカル変数のうち、中身を書き換えられないもの。
    pub(super) fn fixed_locals(&self) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        for (name, v) in self.scope_stack.iter().skip(1).flatten() {
            match v.contents_mutable {
                true => out.remove(name),
                // 関数の値そのものは書き換えられない
                false if matches!(v.ty, InferredType::Function { .. }) => continue,
                false => out.insert(name.clone()),
            };
        }
        out
    }

    /// 今のスコープの深さ（グローバルが 0）。
    pub(super) fn scope_depth(&self) -> usize {
        self.scope_stack.len() - 1
    }

    /// `name` を `lookup` が見つけるスコープの深さ（グローバルが 0）。
    pub(super) fn lookup_depth(&self, name: &str) -> Option<usize> {
        self.scope_stack.iter().rposition(|s| s.contains_key(name))
    }

    // ── 検査位置カーソル ──────────────────────────────────────────────────────

    /// 現在型検査中の関数名。
    pub(super) fn current_fn(&self) -> Option<&str> {
        self.current_fn_name.as_deref()
    }

    /// 現在型検査中のクラス名。
    pub(super) fn current_class(&self) -> Option<&str> {
        self.current_class_name.as_deref()
    }

    /// 関数本体の検査に入る。戻り値は退出時に `exit_fn` へ渡すこと。
    /// `gen` / `fn` 本体へ入るときに張る。戻り値を [`Self::exit_gen_body`] へ渡す。
    pub(super) fn enter_gen_body(&mut self, in_gen: bool) -> bool {
        std::mem::replace(&mut self.in_gen_body, in_gen)
    }

    /// [`Self::enter_gen_body`] が返した値を渡して元に戻す。
    pub(super) fn exit_gen_body(&mut self, prev: bool) {
        self.in_gen_body = prev;
    }

    /// `gen` 本体の直下か。
    pub(super) fn in_gen_body(&self) -> bool {
        self.in_gen_body
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn enter_fn(
        &mut self,
        name: String,
        return_type: Option<InferredType>,
    ) -> (Option<String>, Option<InferredType>) {
        (
            self.current_fn_name.replace(name),
            std::mem::replace(&mut self.current_fn_return, return_type),
        )
    }

    /// `enter_fn` が返した値を渡して関数本体の検査を抜ける。
    pub(super) fn exit_fn(&mut self, prev: (Option<String>, Option<InferredType>)) {
        self.current_fn_name = prev.0;
        self.current_fn_return = prev.1;
    }

    /// テンプレート型変数を積む。戻り値を `pop_type_params` へ渡すこと。
    pub(super) fn push_type_params(&mut self, names: impl Iterator<Item = String>) -> usize {
        let saved = self.type_params.len();
        self.type_params.extend(names);
        saved
    }

    /// `push_type_params` が返した長さまで戻す。
    pub(super) fn pop_type_params(&mut self, saved: usize) {
        self.type_params.truncate(saved);
    }

    /// `name` がいま見えているテンプレート型変数か。
    pub(super) fn is_type_param(&self, name: &str) -> bool {
        self.type_params.iter().any(|t| t == name)
    }

    /// 現在型検査中の関数の宣言された戻り値型（0-3）。
    pub(super) fn current_fn_return(&self) -> Option<&InferredType> {
        self.current_fn_return.as_ref()
    }

    /// クラス本体の検査に入る。戻り値は退出時に `exit_class` へ渡すこと。
    pub(super) fn enter_class(&mut self, name: String) -> Option<String> {
        self.current_class_name.replace(name)
    }

    /// 今のスコープ（`push_scope` 直後）をクラス・trait の本体としてフラグを付ける。抜けるときに
    /// [`Self::exit_class_body`] を呼ぶ。
    pub(super) fn enter_class_body(&mut self) {
        self.class_body_depths.push(self.scope_depth());
    }

    /// [`Self::enter_class_body`] のフラグを外す。
    pub(super) fn exit_class_body(&mut self) {
        self.class_body_depths.pop();
    }

    /// 後で実行される本体（`fn` / `gen` / メソッドの本体）の検査に入る。抜けるときに [`Self::exit_deferred_body`]。
    pub(super) fn enter_deferred_body(&mut self) {
        let depth = self.scope_depth();
        self.deferred_scopes.push(depth);
    }

    /// [`Self::enter_deferred_body`] を戻す。
    pub(super) fn exit_deferred_body(&mut self) {
        self.deferred_scopes.pop();
    }

    /// 後で実行される本体の中か。
    pub(super) fn in_deferred_body(&self) -> bool {
        !self.deferred_scopes.is_empty()
    }

    /// 今のスコープがいちばん内側の本体（`fn` / `gen` / メソッド）の直下か（入れ子のブロックの中は偽）。
    pub(super) fn in_fn_body_top(&self) -> bool {
        self.deferred_scopes.last() == Some(&self.scope_depth())
    }

    /// 今のスコープがクラス・trait の本体の直下か（メソッドの本体・入れ子の関数の中は偽）。
    pub(super) fn in_class_body(&self) -> bool {
        self.class_body_depths.last() == Some(&self.scope_depth())
    }

    /// `enter_class` が返した値を渡してクラス本体の検査を抜ける。
    pub(super) fn exit_class(&mut self, prev: Option<String>) {
        self.current_class_name = prev;
    }

    // ── block_return の可否 ───────────────────────────────────────────────────
    //
    // 2つの操作パターンしかない:
    //   バリアント A（障壁）: 関数本体・block/if/match 式に入ると深さは 0 にリセットされ、
    //                         抜けると復元される（内側の block_return は外側のループに属さない）
    //   バリアント B（ループ）: for/while 式に入ると +1、抜けると -1
    // 生の深さ値を外へ出さないことで、+1 と復元の取り違えを防ぐ。

    /// `block_return` が現在禁止されているか（`for`/`while` 式の直下にいるか）。
    pub(super) fn block_return_forbidden(&self) -> bool {
        self.block_return_forbidden_depth > 0
    }

    /// 深さの障壁に入る（深さを 0 にする）。戻り値は `exit_barrier` へ渡すこと。
    pub(super) fn enter_barrier(&mut self) -> usize {
        std::mem::replace(&mut self.block_return_forbidden_depth, 0)
    }

    /// `enter_barrier` が返した値を渡して障壁を抜ける。
    pub(super) fn exit_barrier(&mut self, saved: usize) {
        self.block_return_forbidden_depth = saved;
    }

    /// `freeze x` を **`mut` → `let` の降格**として反映する（タスク 9.2）。
    ///
    /// ⚠⚠ **別の集合を持たず、宣言スコープの可変フラグそのものを倒す。**
    /// こうすると `let` 束縛のために既にある検査
    /// （再束縛・`append` 等の変更メソッド・添字代入・属性代入）が**そのまま効く**。
    /// タスク 7.2 は `frozen: Vec<HashSet<String>>` という別の集合を持って
    /// **再束縛だけ**を弾いていたので、`freeze xs` のあとでも `xs.append(2)` と
    /// `xs[0] = 2` が通っていた（実測）。
    ///
    /// ⚠ **降格はスコープを抜けても戻さない。** 実行時の `make_var_immutable` が
    /// 変数そのものを書き換える（＝その変数の寿命の間ずっと不変）のに合わせる。
    /// ⇒ `if` の中で `freeze` したら、その後も不変。
    pub(super) fn freeze_var(&mut self, name: &str) {
        for scope in self.scope_stack.iter_mut().rev() {
            if let Some(info) = scope.get_mut(name) {
                // ⚠ 中身の書き換えも止める（`VarInfo::contents_mutable`）。
                info.mutable = false;
                info.contents_mutable = false;
                return;
            }
        }
    }

    // ── ブロック式の結果型（タスク 5.2）──────────────────────────────────────

    /// ブロック式の照合先を積む（注釈なしは `None`＝照合しない）。
    pub(super) fn push_block_expr_expected(&mut self, ty: Option<InferredType>) {
        self.block_expr_expected.push(ty);
    }

    /// ブロック式の照合先を降ろす。
    pub(super) fn pop_block_expr_expected(&mut self) {
        self.block_expr_expected.pop();
    }

    /// 内包表記の本体に入る（[`Self::push_block_expr_expected`] の後に呼ぶ）。
    pub(super) fn begin_comprehension(&mut self) {
        self.comprehension_yields.push((self.block_expr_expected.len(), Vec::new()));
    }

    /// 内包表記の本体を出て、`loop_yield` の値の型を返す。
    pub(super) fn end_comprehension(&mut self) -> Vec<InferredType> {
        self.comprehension_yields.pop().map(|(_, types)| types).unwrap_or_default()
    }

    /// `loop_yield` の値の型を、それが積まれる内包表記に控える（内包表記の中でなければ何もしない）。
    pub(super) fn note_loop_yield(&mut self, ty: &InferredType) {
        let depth = self.block_expr_expected.len();
        if let Some((d, types)) = self.comprehension_yields.last_mut() {
            if *d == depth {
                types.push(ty.clone());
            }
        }
    }

    /// いちばん内側のブロック式の `->T`。囲みが無ければ `None`。
    pub(super) fn block_expr_expected(&self) -> Option<&InferredType> {
        self.block_expr_expected.last().and_then(|t| t.as_ref())
    }

    /// 行き先になる構文 `frame` に入る（[`Self::pop_jump_frame`] と組にする）。
    pub(super) fn push_jump_frame(&mut self, frame: JumpFrame) {
        self.jump_frames.push(frame);
    }

    /// [`Self::push_jump_frame`] で入った構文を出る。
    pub(super) fn pop_jump_frame(&mut self) {
        self.jump_frames.pop();
    }

    /// 内側から見て、関数の本体の仕切りまでに `want` を満たす構文があるか（`stop` を満たす構文に先に当たれば無い）。
    /// 関数の中か（仕切りに当たったか）も返す。
    pub(super) fn jump_target(&self, want: impl Fn(JumpFrame) -> bool) -> (bool, bool) {
        for f in self.jump_frames.iter().rev() {
            if *f == JumpFrame::Fn {
                return (false, true);
            }
            if want(*f) {
                return (true, true);
            }
        }
        (false, false)
    }

    /// `for`/`while` 式の本体に入る。
    pub(super) fn enter_loop_expr(&mut self) {
        self.block_return_forbidden_depth += 1;
    }

    /// `for`/`while` 式の本体を抜ける。
    pub(super) fn exit_loop_expr(&mut self) {
        self.block_return_forbidden_depth -= 1;
    }
}

/// `block_return` / `loop_yield` / `return` / `break` / `continue` の行き先になる構文（`CheckState::jump_frames`・open_bugs.md #34）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JumpFrame {
    /// 関数・`gen` の本体・非同期のタスクの本体（仕切り: 外の構文へは跳べない）
    Fn,
    /// `for` / `while` 文
    Loop,
    /// `for` / `while` 式（内包表記も）
    LoopExpr,
    /// `if` / `match` / `block` の式
    BlockExpr,
    /// `block:` 文
    BlockStmt,
}
