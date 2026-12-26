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
mod builtin_entries;
mod collect_import;
mod declarations;
pub(super) mod entry_types;
mod scopes;
mod signature;
mod value_types;
pub(super) use value_types::enum_member_types;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::ast::{Accessibility, FieldKind, TemplateParam};

use super::types::{FnSig, InferredType, ProtocolInfo};
use scopes::ModuleScopes;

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
    /// 具体化の、登録した名前（`Box[labels.Label]`）→ 書いた綴り（`Box[Label]`）（[`Self::instance_class`]）。
    instance_spelling: HashMap<String, String>,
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
    /// `class_method fn` で定義されたメソッド名（クラスから呼ぶ・`static` と同じくインスタンスからは使えない）。
    class_class_methods: HashMap<String, HashSet<String>>,
    /// trait → 本体の無い（`...`）メソッドの名前
    trait_abstract_methods: HashMap<String, HashSet<String>>,
    /// インスタンスが **CPython のオブジェクト**（実行時の `Value::PyObject`）になるクラス。`import[py]` のモジュール
    /// （CPython で実行する）で宣言したもの。Python のオブジェクトは `mut` で受ける（pandas_import_plan.md の D-3・1-2）。
    cpython_class_names: HashSet<String>,
    /// プロトコル定義。プロトコル名 → `ProtocolInfo`。
    known_protocols: HashMap<String, ProtocolInfo>,
    /// 関数・ブロックの中だけで宣言した `enum` の名前（同じ名前の最上位の型が無いもの）。
    nested_enum_names: HashSet<String>,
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
    /// クラス・trait・protocol → テンプレートのメソッド → 型引数の宣言（open_bugs.md #36）。外部言語のスタブのものは載せない: 総称の
    /// メソッドは、型引数を書かずに呼ぶ（型引数はその言語が決める）。
    template_methods: HashMap<String, HashMap<String, Vec<TemplateParam>>>,
    /// 名前の解決の文脈（メインとモジュールごと・フェーズ10 10-8）。
    pub(super) scopes: ModuleScopes,
    /// 同じ名前の型を宣言したモジュールのテンプレートへ渡した組み込みの例外 → 登録した名前（`KeyError` → `__builtins__.KeyError`・
    /// open_bugs.md の #160）。どの文脈でも、同じ名前の宣言が無ければこの名前になる。
    passed_builtins: HashMap<String, String>,
    /// メインのプログラムの最上位で宣言した `fn` / `gen` の名前（素の名前で `fn_sigs` に載る・open_bugs.md #10）。
    ///
    /// ⚠ モジュールの本体からは見えない（実行時もモジュールの大域は組み込みとそのモジュールの名前だけ）。
    ///   以前は `fn_sigs` を名前だけで引いたので、メインで `fn len(xs: list[int])` を宣言すると、import した
    ///   モジュールの `len(names)` までそのシグネチャで検査され、偽のエラーが出ていた（実測）。
    main_fn_names: HashSet<String>,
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
        // 具体化の型引数の、どのモジュールからも同じ型を指す綴り（open_bugs.md の #45）
        if name.starts_with(crate::module_path::ABSOLUTE_PREFIX) {
            return crate::module_path::strip_absolute(name);
        }
        let Some(scope) = self.scopes.current() else {
            return self.passed_builtin(name);
        };
        if let Some(q) = scope.names.get(name) {
            return self.chase_reexport(Cow::Borrowed(q.as_str()));
        }
        if let Some((head, rest)) = name.split_once('.') {
            if let Some(m) = self.scopes.module_named(scope, head) {
                return self.chase_reexport(Cow::Owned(format!("{m}.{rest}")));
            }
            // 外部言語のスタブのクラス（`cp.Person` → `Person`・7-6）
            if scope.foreign.get(head).is_some_and(|classes| classes.contains(rest)) {
                return Cow::Owned(rest.to_string());
            }
            // 修飾名（モジュールのシグネチャの `wrapper.Label`）も、元の宣言の名前（`labels.Label`）へ（open_bugs.md の #103）
            return self.chase_reexport(Cow::Borrowed(name));
        }
        self.passed_builtin(name)
    }

    /// 今の文脈の宣言でない素の名前 `name` の、登録した名前（[`Self::passed_builtins`]）。
    fn passed_builtin<'a>(&'a self, name: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(self.builtin_exception_name(name))
    }

    /// 組み込みの例外 `name` を登録した名前（ふつうは `name`・[`Self::passed_builtins`]）。
    pub(super) fn builtin_exception_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.passed_builtins.get(name).map_or(name, String::as_str)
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
            let Some(scope) = self.scopes.of_module(m) else { break };
            // ⚠ `m` が `import other` で束縛した名前空間を通る綴り（`m.other.X`）は下で扱う。
            match scope.names.get(x).map(String::as_str) {
                Some(n) if n != cur.as_ref() => cur = Cow::Owned(n.to_string()),
                _ => break,
            }
        }
        // `m.alias.X`（`m` が `import other as alias` した名前空間を通る綴り）: 頭の 2 つを引き直す。
        if !self.knows_type(&cur) {
            if let Some((m, rest)) = self.scopes.split_module_prefix(&cur) {
                if let Some(scope) = self.scopes.of_module(m) {
                    if let Some((head, tail)) = rest.split_once('.') {
                        if let Some(target) = self.scopes.module_named(scope, head) {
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

    /// モジュールの名前から書いた綴り（`wrapper.Box`）を、元の宣言の名前（`core.Box`）にする（[`Self::chase_reexport`]）。
    pub(super) fn declared_name(&self, qualified: &str) -> String {
        self.chase_reexport(Cow::Borrowed(qualified)).into_owned()
    }

    /// `name` が型として登録されている（クラス・trait・protocol）か（再エクスポートの追跡用）。
    fn knows_type(&self, name: &str) -> bool {
        self.known_class_names.contains(name)
            || self.trait_method_sigs.contains_key(name)
            || self.known_protocols.contains_key(name)
            || self.fn_sigs.contains_key(name)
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

    // ── 関数 ──────────────────────────────────────────────────────────────────

    /// 関数名のオーバーロード候補（最上位の関数とモジュールの関数・テンプレート）。
    ///
    /// ⚠ 入れ子の関数は載らない（name_scope_plan.md の 1-7）。検査器からは `TypeChecker::visible_fn_sigs`
    ///   （そのスコープで見える入れ子の関数を先に引く）を使うこと。
    pub(super) fn fn_sigs(&self, name: &str) -> Option<&Vec<FnSig>> {
        let resolved = self.resolve(name);
        // モジュールの本体で、引き直せなかった素の名前がメインの関数を指すなら見せない（`main_fn_names` の doc）。
        if !self.scopes.in_main() && resolved.as_ref() == name && self.main_fn_names.contains(name) {
            return None;
        }
        self.fn_sigs.get(&*resolved)
    }

    /// 仮引数と結果の型からシグネチャを作る（ビルダーと同じ規則・入れ子の関数用・1-7）。
    /// 検査器が本体を読む関数なので Arrow のソース（可変長は `... =` でしか受けない）。
    pub(super) fn sig_of(&self, params: &[crate::ast::Param], ret: Option<InferredType>) -> FnSig {
        signature::sig_from(params, ret, &|t| self.resolve_protocol_ann(t), true)
    }

    /// 注釈の型を protocol の型へ読み替える。⚠ 収集パス（ビルダー）も使う。そのときは、そこまでに登録した protocol だけが当たる。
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

    /// インスタンスが CPython のオブジェクトになるクラスの名前（注釈へ移す分）。
    pub(super) fn cpython_class_names(&self) -> &HashSet<String> {
        &self.cpython_class_names
    }

    /// テンプレート宣言の型変数名（宣言順）。非テンプレートは `None`。
    pub(super) fn template_params(&self, name: &str) -> Option<&[String]> {
        self.template_params.get(&*self.resolve(name)).map(|v| v.as_slice())
    }

    /// クラス・trait・protocol `class` が宣言したテンプレートのメソッド `name` の型引数。
    pub(super) fn template_method(&self, class: &str, name: &str) -> Option<&[TemplateParam]> {
        self.template_methods.get(&*self.resolve(class))?.get(name).map(Vec::as_slice)
    }

    /// テンプレートの具体化（`Box[int]` の表示形）に対応する**単相化したクラス名**（タスク 2-8 段階 2）。
    ///
    /// ⚠⚠ これがあれば、そのクラスは**普通のクラスとして**検査できる（メソッド引数・戻り値・
    /// メンバー・アクセス制御がすべて普通の経路を通る）。無いとき（宣言より前の具体化・
    /// 制約付きテンプレート・展開しないエディタ）は従来どおりテンプレートと置換表で扱う。
    ///
    /// ⚠ 入口のファイルでは書いた綴り（`Box[Label]`）を返す（エラーの文面に出る。引くときはどちらの綴りでもよい）。モジュールの
    ///   文脈では、入口のファイルの名前を引けないので登録した名前のまま。
    pub(super) fn instance_class(&self, display: &str) -> Option<&String> {
        let name = self.instance_classes.get(&*self.resolve(display))?;
        let written = if self.scopes.in_main() { self.instance_spelling.get(name) } else { None };
        Some(written.unwrap_or(name))
    }

    /// 単相化で作った宣言の名前（タスク 2-8 段階 2）。
    pub(super) fn instance_names(&self) -> &HashSet<String> {
        &self.instance_names
    }

    /// クラス・enum・new_type として登録済みの名前か。
    pub(super) fn is_known_class(&self, name: &str) -> bool {
        self.known_class_names.contains(&*self.resolve(name))
    }

    /// 最上位で宣言した（か取り込んだ）型の名前か。関数・ブロックの中だけの `enum` は含まない。組み込みの型は含む。
    pub(super) fn is_global_type(&self, name: &str) -> bool {
        self.is_known_class(name) && !self.nested_enum_names.contains(name) || self.is_known_trait(name) || self.is_protocol(name)
    }

    /// クラスのメソッド表（メソッド名 → オーバーロード候補）。
    pub(super) fn class_methods(&self, class: &str) -> Option<&HashMap<String, Vec<FnSig>>> {
        self.class_method_sigs.get(&*self.resolve(class))
    }

    /// `__cast__[T]` を持つクラスの名前。import したクラスは、今の文脈での綴り（`from m import W` の `W`・`import m as t` の `t.W`）も入れる。
    /// 式の型は書いた綴りのままのことがある（⚠ 以前は修飾名だけで、`W` の値の変換を生成コードが見落とした・open_bugs.md #144）。
    pub(super) fn cast_class_names(&self) -> std::collections::HashSet<String> {
        let casts = |m: &HashMap<String, Vec<FnSig>>| m.keys().any(|k| k.starts_with("__cast__["));
        self.with_spellings(self.class_method_sigs.iter().filter(|(_, m)| casts(m)).map(|(c, _)| c.clone()).collect())
    }

    /// 利用者の `new_type` の名前（綴りは [`Self::cast_class_names`] と同じ）。
    pub(super) fn new_type_names(&self) -> std::collections::HashSet<String> {
        self.with_spellings(self.user_new_types().into_iter().map(str::to_string).collect())
    }

    /// クラスの名前 `out` に、今の文脈での綴り（`from m import W` の `W`・`import m as t` の `t.W`）を足す。
    fn with_spellings(&self, mut out: HashSet<String>) -> HashSet<String> {
        let Some(scope) = self.scopes.current() else { return out };
        let imported = scope.names.keys().filter(|n| out.contains(&*self.resolve(n))).cloned();
        let through_alias = scope.modules.iter().flat_map(|(alias, m)| {
            out.iter().filter_map(move |c| Some(format!("{alias}.{}", c.strip_prefix(m.as_str())?.strip_prefix('.')?)))
        });
        let spelled: Vec<String> = imported.chain(through_alias).collect();
        out.extend(spelled);
        out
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

    /// `class.method` が `class_method fn` として定義されているか。
    pub(super) fn is_class_method(&self, class: &str, method: &str) -> bool {
        self.class_class_methods.get(&*self.resolve(class)).is_some_and(|s| s.contains(method))
    }

    /// trait `name` の `method` が、本体の無い（`...`）宣言か。
    pub(super) fn is_abstract_trait_method(&self, name: &str, method: &str) -> bool {
        self.trait_abstract_methods.get(&*self.resolve(name)).is_some_and(|s| s.contains(method))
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

    /// 利用者が書いた `new_type` の名前（名前の順）。組み込みのもの（`Path` / `Index` / `Size` / `pointer`）は除く。
    pub(super) fn user_new_types(&self) -> Vec<&str> {
        let mut names: Vec<&str> =
            self.new_type_originals.keys().map(String::as_str).filter(|n| !crate::builtin_names::is_builtin_new_type(n)).collect();
        names.sort_unstable();
        names
    }

    /// クラスを元にした `new_type` があるか。
    pub(super) fn has_class_new_types(&self) -> bool {
        self.new_type_originals.iter().any(|(n, o)| n != o && self.known_class_names.contains(o) && !self.new_type_originals.contains_key(o))
    }
}
