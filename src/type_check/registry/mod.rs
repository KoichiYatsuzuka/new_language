// type_check/registry/mod.rs — 宣言（クラス/trait/protocol/関数）の索引。
//
// Phase 5A で `TypeChecker` から切り出したサブ構造体のひとつ。
// 依存グラフ上は**葉**であり、`CheckState` / `Diagnostics` を一切参照しない。
//
// **不変条件: このレジストリは収集パスで一度組み立てたら、以降は読み取り専用。**
// 構築は `builder::TypeRegistryBuilder` だけが行い、`build()` を通ってここに来た後は
// フィールドを書き換える手段が存在しない（`&self` のゲッターしか公開しない）。
// この不変条件のおかげで、検査中に「まだ登録されていないクラス」を参照して
// 結果が実行順に依存する、といった事故が型レベルで起きない。
//
// ここに検査ロジック（エラーを出す判断）を置いてはならない。索引を引くだけ。

pub(super) mod builder;

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use crate::ast::{Accessibility, FieldKind};

use super::types::{FnSig, InferredType, ProtocolInfo};

/// クラス・trait・protocol・関数の宣言情報。収集パス後は不変。
pub(super) struct TypeRegistry {
    /// トップレベルおよびネストした関数のシグネチャ。キー: 関数名 → オーバーロード候補。
    fn_sigs: HashMap<String, Vec<FnSig>>,
    /// クラスメソッドのシグネチャ。キー: クラス名 → (メソッド名 → 候補)。
    class_method_sigs: HashMap<String, HashMap<String, Vec<FnSig>>>,
    /// 今の Arrow から正しく呼べない外部言語のメソッド（C# のスタブ・ffi_value_exchange_plan.md 2-1）。
    /// キー: クラス名 → (メソッド名 → (何のメソッドか・理由))。型スタブのフラグ（`ffi_unsupported_reason`）から集める。
    class_method_ffi_unsupported: HashMap<String, HashMap<String, (&'static str, String)>>,
    /// トレイトメソッドのシグネチャ（Intersection 適合チェックで使用）。
    trait_method_sigs: HashMap<String, HashMap<String, Vec<FnSig>>>,
    /// トレイトフィールドの詳細（Intersection 適合チェックで使用）。
    trait_field_details: HashMap<String, HashMap<String, (FieldKind, InferredType)>>,
    /// パース済みクラス・new_type 名の集合。`NamedInstance` の解決に使用する。
    known_class_names: HashSet<String>,
    /// **テンプレートの具体化 → 展開器が単相化したクラス名**（タスク 2-8 段階 2）。
    ///
    /// キーは型の表示形（`GenericInstance` の `to_string()`・例 `"Box[int]"`）。値は AST 上の
    /// クラス名。ふつうは同じ文字列だが、型引数の書き方の揺れ（`dict[str,int]` と
    /// `dict[str, int]`）を吸収するために、キーは型として読み直した表示形にしてある。
    instance_classes: HashMap<String, String>,
    /// 単相化で作った宣言の名前（クラス・関数・`gen`。`Box[int]` / `ident[str]`）。
    /// 同じエラーの重複報告をまとめるのに使う（`TypeChecker::merge_instance_errors`）。
    instance_names: HashSet<String>,
    /// 未展開の `!装飾子` を本体に残しているクラス（タスク 2-4）。
    ///
    /// ⚠ 装飾子が何を足すか分からないので、このクラスの**メンバーの顔ぶれは未確定**。
    /// Arrow のクラスは、通常ビルドでは展開器が型検査の前に走る（2-2）ので載らない。
    /// ⚠ デコレータ（`@deco`）付きの Python のクラスも載せる（フェーズ10 10-16）。デコレータは
    ///   実行時にクラスを差し替えられる（メンバーを足した派生クラスを返す）。
    classes_with_unexpanded_decorators: HashSet<String>,
    /// `new_type Name: Original` の元の型名。キー: 新しい型名 → 元の型名。
    new_type_originals: HashMap<String, String>,
    /// クラスの基底クラス・トレイト名。継承チェック・protected アクセス検査に使用。
    class_bases: HashMap<String, Vec<String>>,
    /// **基底 trait ごとの具体型引数**（タスク 9.9）。キー: クラス名 → 基底名 → 型引数。
    ///
    /// ⚠⚠ これが無いと `trait Holder[T]` を継承したクラスのフィールド型が
    /// **`T` のまま**になる（置換表が作れない）。以前はパーサが同じ情報を持ちながら
    /// AST へ載せずに捨てていた。
    class_base_args: HashMap<String, HashMap<String, Vec<String>>>,
    /// クラスフィールドの可変フラグ。キー: クラス名 → (フィールド名 → 可変か)。
    class_fields: HashMap<String, HashMap<String, bool>>,
    /// クラスフィールドの詳細（種別・型）。Protocol 適合チェックで使用する。
    class_field_details: HashMap<String, HashMap<String, (FieldKind, InferredType)>>,
    /// **enum のメンバー**（`Color.BLUE`）。キー: enum 名 → (メンバー名 → 型)。
    ///
    /// ⚠⚠ メンバーは**型の値（`Color`）からだけ**引ける。`Color` 型の値（インスタンス）から引ける
    ///   のは `value` だけで、それは `class_field_details` にある（タスク 2-1・
    ///   `implementation_plans/enum_member_type_plan.md`）。以前は両方を `class_field_details` に
    ///   入れていたので、`m.BLUE`（`m: Color`）と `Color.value` が型検査を通り、実行時に
    ///   `AttributeError` になっていた（実行時もメンバーは `Color` クラスの、`value` は
    ///   メンバーのクラスの持ち物で、別々）。
    enum_members: HashMap<String, HashMap<String, InferredType>>,
    /// クラスメンバーのアクセス可能性。`Public` 以外のみ格納。
    class_member_access: HashMap<String, HashMap<String, Accessibility>>,
    /// trait の**フィールド**のアクセス可能性（`Public` 以外のみ）。trait のメソッドは実装したクラスの本体へ写されて
    /// `class_member_access` に入るが、フィールドはクラスが宣言し直さないので、ここから引く（open_bugs.md の #48）。
    trait_field_access: HashMap<String, HashMap<String, Accessibility>>,
    /// `static fn` で定義されたスタティックメソッド名。
    class_static_methods: HashMap<String, HashSet<String>>,
    /// インスタンスが **CPython のオブジェクト**（実行時の `Value::PyObject`）になるクラス。`import[py]` のモジュール
    /// （CPython で実行する）で宣言したもの。Python のオブジェクトは `mut` で受ける（pandas_import_plan.md の D-3・1-2）。
    cpython_class_names: HashSet<String>,
    /// プロトコル定義。プロトコル名 → `ProtocolInfo`。
    known_protocols: HashMap<String, ProtocolInfo>,
    /// Python のクラスの家（宣言したモジュールで修飾した名前・登録した名前 → 家・pandas_import_plan.md の 6-12）。
    /// よそのモジュールから写したクラスはフラグ（`PY_HOME_MARK`）の家、そのモジュールが宣言したクラスは自分の名前。
    py_class_home: HashMap<String, String>,
    /// 同じ家のクラスの代表（登録した名前・家 → 代表の名前・6-12）。`build` が作り、[`Self::resolve`] が最後に引く。代表は家の名前で
    /// 登録したもの（その家のモジュールをプログラムが import した）、無ければ最初に登録した写し。
    py_class_rep: HashMap<String, String>,
    /// `builtins.ars` の組み込みの protocol の名前（`Iterable` …・6-7）。利用者が同じ名前の型を宣言したら外す
    /// （`TypeRegistryBuilder::shadow_builtin_protocol`）。
    builtin_protocols: HashSet<String>,
    /// **Arrow ソースで `class` 宣言された**クラス名（#27-a）。
    ///
    /// `known_class_names` との違いが要点: あちらは**外部言語のスタブ由来クラスも含む**
    /// （`import[cs-dll]` 等はパース時に `Stmt::ClassDef` へ変換されるため）。
    /// スタブ由来クラスの実行時表現は `Value::CsObject` などで **`Value::Instance` ではない**ので、
    /// 「このインスタンスは Arrow のクラスだ」と断定してよいのはこちらの集合だけ。
    ///
    /// 用途: VM コンパイラがメソッド呼び出し・属性代入のレシーバを
    /// `Value::Instance` 前提の op へ落としてよいかの判定（#26/#27-a）。
    arrow_class_names: HashSet<String>,
    /// テンプレート宣言の**型変数名**（宣言順）。キー: クラス名 / 関数名。
    ///
    /// ⚠ これが無いと `Box[int]("s")` のような**実体化呼び出しの引数型を検査できない**。
    /// 呼び出し点で `T` → `int` の置換表を作るのに、型変数の**名前と順序**が要る。
    /// 以前は型変数名がレジストリに無く、`Expr::TemplateInstantiate` の呼び出しは
    /// `func_name` が `None` になって検査経路に入らないまま素通りしていた。
    template_params: HashMap<String, Vec<String>>,
    /// **名前の解決の文脈**（フェーズ10 10-8）。0 がメインのプログラム、1 から先がモジュールごと。
    ///
    /// ⚠⚠ モジュール（Arrow のソース・`import[py]` で変換した Python のソース）で宣言したクラス・関数などは
    ///   `tags.Tag` の名前で登録する（どの `lang` が対象かは `builder::names_types_by_module`）
    ///   （収集パスが本体を書き換えたコピーを読む・`builder::qualify_module_body`）。以前は素の名前で
    ///   登録していたので、メインと同名のクラスがあると混ざった（`t.Tag(1).who()` がメインの `Tag` の
    ///   `who` の型を返していた・実測）。
    ///   素の名前・別名から修飾名へは、今の文脈の表で引き直す（[`Self::resolve`]）:
    ///   - モジュールの中の素の `Tag` → `tags.Tag`（自分の宣言）
    ///   - `from tags import Tag` した `Tag` → `tags.Tag`
    ///   - `import tags as t` した `t.Tag` → `tags.Tag`
    name_scopes: Vec<NameScope>,
    /// モジュールの修飾名（tags / `a.b`）→ `name_scopes` の添字。
    module_scope_index: HashMap<String, usize>,
    /// 今の文脈。型検査がモジュールの本体を検査する間だけ切り替える（`enter_module_scope`）。
    current_scope: Cell<usize>,
    /// メインのプログラムの最上位で宣言した `fn` / `gen` の名前（素の名前で `fn_sigs` に載る・open_bugs.md #10）。
    ///
    /// ⚠ モジュールの本体からは見えない（実行時もモジュールの大域は組み込みとそのモジュールの名前だけ）。
    ///   以前は `fn_sigs` を名前だけで引いたので、メインで `fn len(xs: list[int])` を宣言すると、import した
    ///   モジュールの `len(names)` までそのシグネチャで検査され、偽のエラーが出ていた（実測）。
    main_fn_names: HashSet<String>,
}

/// 1 つの文脈（メイン・モジュール）の名前の表（フェーズ10 10-8）。
#[derive(Default, Clone)]
pub(super) struct NameScope {
    /// 素の名前 → 修飾名（自分の宣言・`from m import x` した名前）。
    pub(super) names: HashMap<String, String>,
    /// モジュールの別名 → モジュールの修飾名（`import tags as t` の t → tags）。
    pub(super) modules: HashMap<String, String>,
    /// 外部言語のモジュールの別名 → そのスタブが宣言するクラスの素の名前（`import[cs-proc] cs_probe as cp` の
    /// cp → {Probe, Person}・ffi_value_exchange_plan.md 7-6）。外部言語のクラスは素の名前で登録したまま（10-8）なので、
    /// 型の位置の `cp.Person` は `Person` へ引き直す。⚠ 以前は `x is cp.Person` / `let p: cp.Person` が「知らない型」だった
    pub(super) foreign: HashMap<String, HashSet<String>>,
}

impl TypeRegistry {
    // ── 名前の解決（フェーズ10 10-8）───────────────────────────────────────────

    /// 名前を今の文脈で**修飾名へ引き直す**。表に無ければそのまま。
    ///
    /// `Box[Tag]` のような型の綴りは、中の名前を 1 つずつ引き直す（`tags.Box[tags.Tag]`）。
    pub(super) fn resolve<'a>(&'a self, name: &'a str) -> Cow<'a, str> {
        let r = if name.contains('[') { Cow::Owned(self.resolve_spelling(name)) } else { self.resolve_word(name) };
        // 同じ家の Python のクラスは代表の名前へ（6-12）
        match self.py_class_rep.get(r.as_ref()) {
            Some(rep) => Cow::Borrowed(rep.as_str()),
            None => r,
        }
    }

    /// 同じ家の Python のクラスの代表を決める（`TypeRegistryBuilder::build` が呼ぶ・6-12）。
    pub(super) fn link_py_class_homes(&mut self) {
        let mut groups: HashMap<String, Vec<String>> = HashMap::new();
        let mut names: Vec<(&String, &String)> = self.py_class_home.iter().collect();
        names.sort();
        for (name, home) in names {
            groups.entry(home.clone()).or_default().push(name.clone());
        }
        for (home, members) in groups {
            let rep = if members.contains(&home) { home.clone() } else { members[0].clone() };
            for m in members.iter().chain(std::iter::once(&home)) {
                if *m != rep {
                    self.py_class_rep.insert(m.clone(), rep.clone());
                }
            }
        }
    }

    fn resolve_word<'a>(&'a self, name: &'a str) -> Cow<'a, str> {
        let Some(scope) = self.name_scopes.get(self.current_scope.get()) else {
            return Cow::Borrowed(name);
        };
        if let Some(q) = scope.names.get(name) {
            return self.chase_reexport(Cow::Borrowed(q.as_str()));
        }
        if let Some((head, rest)) = name.split_once('.') {
            if let Some(m) = scope.modules.get(head) {
                return self.chase_reexport(Cow::Owned(format!("{m}.{rest}")));
            }
            // 外部言語のスタブのクラス（`cp.Person` → `Person`・7-6）
            if scope.foreign.get(head).is_some_and(|classes| classes.contains(rest)) {
                return Cow::Owned(rest.to_string());
            }
        }
        Cow::Borrowed(name)
    }

    /// 修飾名 `m.x` の `x` がモジュール `m` の**再エクスポート**（`m` が `from core import x` した名前）なら、
    /// 元の宣言の修飾名（`core.x`）までたどる（CPython 準拠・2026-10-02）。
    ///
    /// ⚠ たどらないと `from wrapper import Item`（wrapper が core から取り込んだ `Item`）が
    ///   存在しないクラス `wrapper.Item` になり、`core.Item` を返す関数の結果と食い違う（実測）。
    /// ⚠ モジュール自身の宣言は自分の表で自分を指す（`m.x` → `m.x`）ので、そこで止まる。
    ///   循環（あり得ないが）に備えて段数を限る。
    fn chase_reexport<'a>(&'a self, q: Cow<'a, str>) -> Cow<'a, str> {
        let mut cur = q;
        for _ in 0..16 {
            let Some((m, x)) = cur.rsplit_once('.') else { break };
            let Some(scope) = self.module_scope_index.get(m).and_then(|&i| self.name_scopes.get(i)) else {
                break;
            };
            // ⚠ `m` が `import other` で束縛した名前空間を通る綴り（`m.other.X`）は下で扱う。
            match scope.names.get(x).map(String::as_str) {
                Some(n) if n != cur.as_ref() => cur = Cow::Owned(n.to_string()),
                _ => break,
            }
        }
        // `m.alias.X`（`m` が `import other as alias` した名前空間を通る綴り）: 頭の 2 つを引き直す。
        if !self.knows_type(&cur) {
            if let Some((m, rest)) = Self::split_module_prefix(&cur, &self.module_scope_index) {
                if let Some(scope) = self.module_scope_index.get(m).and_then(|&i| self.name_scopes.get(i)) {
                    if let Some((head, tail)) = rest.split_once('.') {
                        if let Some(target) = scope.modules.get(head) {
                            let next = format!("{target}.{tail}");
                            if next != cur.as_ref() {
                                return self.chase_reexport(Cow::Owned(next));
                            }
                        }
                    }
                }
            }
        }
        cur
    }

    /// `name` が型として登録されている（クラス・trait・protocol）か（再エクスポートの追跡用）。
    fn knows_type(&self, name: &str) -> bool {
        self.known_class_names.contains(name)
            || self.trait_method_sigs.contains_key(name)
            || self.known_protocols.contains_key(name)
            || self.fn_sigs.contains_key(name)
    }

    /// `a.b.c.X` を、いちばん長いモジュールの接頭辞（`a.b`）と残り（`c.X`）に分ける。
    fn split_module_prefix<'n>(
        name: &'n str,
        modules: &HashMap<String, usize>,
    ) -> Option<(&'n str, &'n str)> {
        name.match_indices('.')
            .map(|(i, _)| (&name[..i], &name[i + 1..]))
            .filter(|(p, _)| modules.contains_key(*p))
            .last()
    }

    /// 型の綴り（`Box[Tag, list[Other]]`）の中の名前をすべて引き直す。
    fn resolve_spelling(&self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut word = String::new();
        for c in s.chars() {
            if c.is_alphanumeric() || c == '_' || c == '.' {
                word.push(c);
            } else {
                if !word.is_empty() {
                    out.push_str(&self.resolve_word(&word));
                    word.clear();
                }
                out.push(c);
            }
        }
        if !word.is_empty() {
            out.push_str(&self.resolve_word(&word));
        }
        out
    }

    /// `alias.member`（`import tags as t` の `t.Tag`）が **型を修飾するモジュールのメンバー**なら、その修飾名
    /// （`tags.Tag`）。今の文脈で `alias` がモジュールの別名でなければ `None`（外部言語のモジュールは
    /// 素の名前で登録したまま・10-8。`import[py]` は修飾する・`builder::names_types_by_module`）。
    pub(super) fn module_member(&self, alias: &str, member: &str) -> Option<String> {
        let scope = self.name_scopes.get(self.current_scope.get())?;
        scope.modules.get(alias).map(|m| format!("{m}.{member}"))
    }

    /// 今の文脈で `alias` が束縛している Arrow のモジュールの名前（`import a.b` の `a` → `a`）。
    pub(super) fn module_of_alias(&self, alias: &str) -> Option<&str> {
        let scope = self.name_scopes.get(self.current_scope.get())?;
        scope.modules.get(alias).map(String::as_str)
    }

    /// `path`（`a.b`）が型レジストリの知っている Arrow のモジュールか。
    pub(super) fn is_module(&self, path: &str) -> bool {
        self.module_scope_index.contains_key(path)
    }

    /// 書いた型名 `name`（`util.Tag`）が、**今の文脈から届かない**モジュールの型を指しているか
    /// （import していないモジュールの型・2026-10-02）。
    ///
    /// 届かないなら `Some((モジュールの名前, 今の文脈でのそのモジュールの別名))`。別名は、
    /// そのモジュールを別の名前で import していればその名前（`import tags as t` の `t`）。
    ///
    /// ⚠⚠ レジストリは型をプログラム全体の表に**修飾名**（`util.Tag`）で持つので、
    ///   [`Self::resolve`] で引き直せない綴りもそのまま表を引けてしまう。以前はそのせいで、
    ///   メインが import していない（import したモジュールがさらに import した）`util` の型を
    ///   `let t: util.Tag` と書けた。
    /// ⚠ 頭がモジュールの別名（`t.Tag`）・`from` で取り込んだ名前・自分の宣言は届く。
    /// ⚠ モジュールの名前の接頭辞を持たない綴り（Python の入れ子クラス `Outer.Inner` など）は
    ///   対象外（`None`）。ここが答えるのは「どのモジュールの型か」が綴りから判るものだけ。
    pub(super) fn unreachable_module_type(&self, name: &str) -> Option<(String, Option<String>)> {
        if !name.contains('.') {
            return None;
        }
        let scope = self.name_scopes.get(self.current_scope.get())?;
        if scope.names.contains_key(name) {
            return None;
        }
        if let Some((head, _)) = name.split_once('.') {
            if scope.modules.contains_key(head) {
                return None;
            }
        }
        // いちばん長いモジュールの接頭辞（`a.b.Tag` は `a.b`）。
        let module = name
            .match_indices('.')
            .map(|(i, _)| &name[..i])
            .filter(|p| self.module_scope_index.contains_key(*p))
            .last()?
            .to_string();
        let alias = scope
            .modules
            .iter()
            .filter(|(_, m)| **m == module)
            .map(|(a, _)| a.clone())
            .min();
        Some((module, alias))
    }

    /// モジュール `module` の本体を検査する間、名前をその文脈で引く。戻り値は元の文脈（`leave_module_scope` へ）。
    /// ⚠ 知らないモジュール（外部言語・読み込めていない）は文脈を変えない。
    pub(super) fn enter_module_scope(&self, module: &str) -> usize {
        let prev = self.current_scope.get();
        if let Some(&i) = self.module_scope_index.get(module) {
            self.current_scope.set(i);
        }
        prev
    }

    /// [`Self::enter_module_scope`] と対で呼ぶ。
    pub(super) fn leave_module_scope(&self, prev: usize) {
        self.current_scope.set(prev);
    }


    // ── 関数 ──────────────────────────────────────────────────────────────────

    /// 関数名のオーバーロード候補（最上位の関数とモジュールの関数・テンプレート）。
    ///
    /// ⚠ 入れ子の関数は載らない（name_scope_plan.md の 1-7）。検査器からは `TypeChecker::visible_fn_sigs`
    ///   （そのスコープで見える入れ子の関数を先に引く）を使うこと。
    pub(super) fn fn_sigs(&self, name: &str) -> Option<&Vec<FnSig>> {
        let resolved = self.resolve(name);
        // モジュールの本体で、引き直せなかった素の名前がメインの関数を指すなら見せない（`main_fn_names` の doc）。
        if self.current_scope.get() != 0 && resolved.as_ref() == name && self.main_fn_names.contains(name) {
            return None;
        }
        self.fn_sigs.get(&*resolved)
    }

    /// 仮引数と結果の型からシグネチャを作る（ビルダーと同じ規則・入れ子の関数用・1-7）。
    /// 検査器が本体を読む関数なので Arrow のソース（可変長は `... =` でしか受けない）。
    pub(super) fn sig_of(&self, params: &[crate::ast::Param], ret: Option<InferredType>) -> FnSig {
        builder::TypeRegistryBuilder::sig_from(params, ret, &|t| self.resolve_protocol_ann(t), true)
    }

    /// 注釈の型を protocol の型へ読み替える（ビルダーの `resolve_protocol_type` と同じ）。
    pub(super) fn resolve_protocol_ann(&self, t: InferredType) -> InferredType {
        match t {
            InferredType::NamedInstance(ref name) if self.known_protocols.contains_key(name.as_str()) => {
                InferredType::Protocol(name.clone(), Vec::new())
            }
            // 総称の protocol（`Holder[int]`・pandas_import_plan.md の 6-5）
            InferredType::GenericInstance { ref name, ref args } if self.known_protocols.contains_key(name.as_str()) => {
                InferredType::Protocol(name.clone(), args.clone())
            }
            t => t,
        }
    }

    // ── クラス ────────────────────────────────────────────────────────────────

    /// Arrow ソース由来クラス名の集合（注釈テーブルへ渡す・#27-a）。
    pub(super) fn arrow_class_names(&self) -> &HashSet<String> {
        &self.arrow_class_names
    }

    /// テンプレート宣言の型変数名（宣言順）。非テンプレートは `None`。
    pub(super) fn template_params(&self, name: &str) -> Option<&[String]> {
        self.template_params.get(&*self.resolve(name)).map(|v| v.as_slice())
    }

    /// テンプレートの具体化（`Box[int]` の表示形）に対応する**単相化したクラス名**（タスク 2-8 段階 2）。
    ///
    /// ⚠⚠ これがあれば、そのクラスは**普通のクラスとして**検査できる（メソッド引数・戻り値・
    /// メンバー・アクセス制御がすべて普通の経路を通る）。無いとき（宣言より前の具体化・
    /// 制約付きテンプレート・展開しないエディタ）は従来どおりテンプレートと置換表で扱う。
    pub(super) fn instance_class(&self, display: &str) -> Option<&String> {
        self.instance_classes.get(&*self.resolve(display))
    }

    /// 単相化で作った宣言の名前（タスク 2-8 段階 2）。
    pub(super) fn instance_names(&self) -> &HashSet<String> {
        &self.instance_names
    }

    /// クラス・enum・new_type として登録済みの名前か。
    pub(super) fn is_known_class(&self, name: &str) -> bool {
        self.known_class_names.contains(&*self.resolve(name))
    }

    /// クラスのメソッド表（メソッド名 → オーバーロード候補）。
    pub(super) fn class_methods(&self, class: &str) -> Option<&HashMap<String, Vec<FnSig>>> {
        self.class_method_sigs.get(&*self.resolve(class))
    }

    /// 今の Arrow から正しく呼べない外部言語のメソッドなら、その理由（2-1）。
    /// 戻り値は（`C# method` / `Rust method` …・理由）。
    pub(super) fn ffi_unsupported_method(&self, class: &str, method: &str) -> Option<(&'static str, &str)> {
        self.class_method_ffi_unsupported
            .get(&*self.resolve(class))
            .and_then(|m| m.get(method))
            .map(|(what, reason)| (*what, reason.as_str()))
    }

    /// クラスの基底クラス・トレイト名。
    /// `class` が基底 `base`（trait）へ渡した**具体型引数**（タスク 9.9）。
    ///
    /// ⚠ 型引数を書かなかった／trait がテンプレートでない場合は空スライス。
    /// 「引数が無い」と「そもそも基底でない」を区別したいときは `class_bases` を見ること。
    pub(super) fn class_base_args(&self, class: &str, base: &str) -> &[String] {
        self.class_base_args
            .get(&*self.resolve(class))
            .and_then(|m| m.get(&*self.resolve(base)))
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    pub(super) fn class_bases(&self, class: &str) -> Option<&[String]> {
        self.class_bases.get(&*self.resolve(class)).map(|v| v.as_slice())
    }

    /// クラスのフィールド詳細（種別・型）。
    /// **メンバーの顔ぶれが未確定なクラス**か（タスク 2-4）。
    ///
    /// ⚠⚠ クラス本体に未展開の `!装飾子` が残っていると、装飾子が何を足すか分からない。
    /// ⇒ そのクラスに対する**メンバー存在検査は答えを持たない**。
    /// 展開器が型検査の前に走る（2-2・エディタも D5 / タスク 5-0 から）のでふつうは空。効くのは
    /// エディタで展開に失敗したとき（展開前の AST をホバーなどの情報のために検査する。その診断は出さない）。
    /// ⚠ 「編集中だから」ではなく「**このクラスのメンバーが未確定だから**」で止める。
    pub(crate) fn members_unresolved(&self, class_name: &str) -> bool {
        self.classes_with_unexpanded_decorators.contains(&*self.resolve(class_name))
    }

    pub(super) fn class_field_details(
        &self,
        class: &str,
    ) -> Option<&HashMap<String, (FieldKind, InferredType)>> {
        self.class_field_details.get(&*self.resolve(class))
    }

    /// enum `name` のメンバー表（メンバー名 → 型）。enum でなければ `None`。
    pub(super) fn enum_members(&self, name: &str) -> Option<&HashMap<String, InferredType>> {
        self.enum_members.get(&*self.resolve(name))
    }

    /// `class.field` が `mut` 宣言か。フィールドが存在しなければ `None`。
    pub(super) fn field_is_mutable(&self, class: &str, field: &str) -> Option<bool> {
        self.class_fields.get(&*self.resolve(class))?.get(field).copied()
    }

    /// `class.member` のアクセス可能性。未登録のメンバーは `Public` 扱い。
    ///
    /// ⚠ trait のフィールドは trait の表（`trait_field_access`）から引く: `class` が trait そのもの（trait の既定の
    ///   メソッドの中の `self.x`）か、`class` が実装した trait（`class_bases`）が宣言したもの。以前はクラスの表だけを
    ///   引いたので、trait の `protected:` のフィールドをクラスの外から読み書きできた（open_bugs.md の #48）。
    pub(super) fn member_access(&self, class: &str, member: &str) -> Accessibility {
        let class = self.resolve(class);
        if let Some(a) = self.class_member_access.get(&*class).and_then(|m| m.get(member)) {
            return a.clone();
        }
        let trait_access = |t: &str| self.trait_field_access.get(&*self.resolve(t)).and_then(|m| m.get(member)).cloned();
        if let Some(a) = trait_access(&class) {
            return a;
        }
        self.class_bases
            .get(&*class)
            .into_iter()
            .flatten()
            .find_map(|b| trait_access(b))
            .unwrap_or(Accessibility::Public)
    }

    /// `class.method` が `static fn` として定義されているか。
    pub(super) fn is_static_method(&self, class: &str, method: &str) -> bool {
        self.class_static_methods
            .get(&*self.resolve(class))
            .is_some_and(|s| s.contains(method))
    }

    /// インスタンスが CPython のオブジェクトになるクラスか（[`Self::cpython_class_names`]）。
    pub(super) fn is_cpython_class(&self, class: &str) -> bool {
        self.cpython_class_names.contains(&*self.resolve(class))
    }

    // ── trait ─────────────────────────────────────────────────────────────────

    /// トレイトのメソッド表。
    pub(super) fn trait_methods(&self, name: &str) -> Option<&HashMap<String, Vec<FnSig>>> {
        self.trait_method_sigs.get(&*self.resolve(name))
    }

    /// トレイトのフィールド詳細。
    pub(super) fn trait_field_details(
        &self,
        name: &str,
    ) -> Option<&HashMap<String, (FieldKind, InferredType)>> {
        self.trait_field_details.get(&*self.resolve(name))
    }

    /// トレイトとして登録済みの名前か（タスク 3.4 の妥当性検査で使う）。
    ///
    /// ⚠ メンバーが 0 個の trait もあるので、**フィールド表とメソッド表のどちらかに
    /// エントリがあれば trait** と判定する。
    pub(super) fn is_known_trait(&self, name: &str) -> bool {
        let name = self.resolve(name);
        self.trait_field_details.contains_key(&*name) || self.trait_method_sigs.contains_key(&*name)
    }

    // ── protocol / new_type ───────────────────────────────────────────────────

    /// プロトコルとして登録済みの名前か。
    pub(super) fn is_protocol(&self, name: &str) -> bool {
        self.known_protocols.contains_key(&*self.resolve(name))
    }

    /// プロトコル定義。
    pub(super) fn protocol(&self, name: &str) -> Option<&ProtocolInfo> {
        self.known_protocols.get(&*self.resolve(name))
    }

    /// `new_type Name: Original` の元の型名。
    pub(super) fn new_type_original(&self, name: &str) -> Option<&str> {
        self.new_type_originals.get(&*self.resolve(name)).map(|s| s.as_str())
    }
}
