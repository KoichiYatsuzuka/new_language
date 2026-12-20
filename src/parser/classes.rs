// classes.rs — class and trait definition parsing for the tl parser.

use super::Parser;
use crate::ast::{Accessibility, Expr, FieldKind, Param, Stmt, Resolution};
use crate::token::{Span, Token};
use std::collections::HashMap;

impl Parser {
    /// `trait` 定義をパースして `Stmt::TraitDef` を返す。
    ///
    /// パース完了後に trait 名・テンプレートパラメータ・フィールド情報・
    /// 仮想メソッド名を `known_traits` に登録する。
    /// これにより、クラス定義時に継承チェックと auto-init 生成が行える。
    ///
    /// トレイトは他のトレイトを継承できない（`trait Foo(Bar):` はエラー）。
    /// 全てのメソッド（仮想・非仮想を問わず）に型アノテーションが必要。
    ///
    /// # 戻り値
    /// `Stmt::TraitDef { name, template_params, body }`
    ///
    /// # エラー
    /// トレイトが基底型を持つ場合、メソッドの型アノテーションが欠如している場合、
    /// または本体のパースに失敗した場合
    pub(super) fn parse_trait_def(&mut self) -> Result<Stmt, String> {
        self.advance(); // `trait` を消費
        let name = self.expect_ident()?;
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Trait);
        // テンプレートパラメータをパース（`[T: Trait, ...]` 形式）
        let template_params = self.parse_template_params()?;
        // トレイトは継承不可
        if *self.current() == Token::LParen {
            return Err(format!(
                "StaticTypeError: trait `{name}` cannot inherit from another type"
            ));
        }
        self.eat(&Token::Colon)?;
        self.note_signature(decl_h, &name);
        // Self 型が有効なスコープに入る
        self.class_or_trait_depth += 1;
        let body_scope = self.next_editor_scope_id();
        self.set_editor_container(&name);
        let body = self.parse_class_body(true)?;
        self.clear_editor_container();
        self.note_body_scope(decl_h, body_scope);
        if let Some(doc) = crate::parser::editor_hooks::docstring_of(&body) {
            self.note_doc(decl_h, doc);
        }
        self.class_or_trait_depth -= 1;

        // 非仮想・仮想メソッドどちらも型アノテーションを必須とする
        check_trait_method_annotations(&body)?;
        // 後続のクラス定義が参照できるよう known_traits に登録。⚠ 本体に展開で増えるメンバーがあれば、展開器が展開の後に
        //   作り直す（open_bugs.md #60）
        let deferred = body_has_expansions(&body);
        self.known_traits.insert(name.clone(), trait_info_from_body(&template_params, &body, deferred));

        Ok(Stmt::TraitDef { src: None,
            name,
            template_params,
            body,
        })
    }

    /// `class` 定義をパースして `Stmt::ClassDef` を返す。
    ///
    /// テンプレートパラメータ・基底トレイトリスト・クラス本体を順番にパースする。
    /// 基底クラスには他のクラスを指定できず、`known_traits` に登録済みのトレイトのみ許可される。
    ///
    /// パース後:
    /// 1. `collect_trait_fields_and_check_virtuals()` で仮想メソッドのオーバーライドを検証し、
    ///    トレイトの必須フィールドを収集する
    /// 2. `generate_auto_init_if_needed()` で必要に応じて `__init__` を自動生成する
    ///
    /// # 戻り値
    /// `Stmt::ClassDef { name, template_params, bases, body }`
    ///
    /// # エラー
    /// 非トレイト型を基底に指定した場合、仮想メソッドを未オーバーライドの場合、
    /// または本体のパースに失敗した場合
    pub(super) fn parse_class_def(&mut self) -> Result<Stmt, String> {
        self.parse_class_def_decorated(vec![])
    }

    /// デコレータ付きクラス定義をパースして `Stmt::ClassDef` を返す。
    /// `parse_class_def` から呼ばれるほか、デコレータ構文のパス（`@decorator class ...`）でも使われる。
    pub(super) fn parse_class_def_decorated(
        &mut self,
        decorators: Vec<Expr>,
    ) -> Result<Stmt, String> {
        self.advance(); // `class` を消費
        let name = self.expect_ident()?;
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Class);
        // テンプレートパラメータをパース（`[T: Trait, ...]` 形式）
        let template_params = self.parse_template_params()?;
        // テンプレートクラスは alias RHS の `Base[Args]` をテンプレート具体化として解釈するため記録する。
        if !template_params.is_empty() {
            self.known_templates.insert(name.clone());
        }
        // 基底トレイトリストとそれぞれの型引数を収集する
        // bases_with_args: (トレイト名, 具体型引数リスト)
        let mut bases_with_args: Vec<(String, Vec<String>)> = Vec::new();
        let mut bases = Vec::new();
        if *self.current() == Token::LParen {
            self.advance();
            while *self.current() != Token::RParen && *self.current() != Token::Eof {
                let base_name = self.expect_ident()?;
                // テンプレートトレイトを具体化する型引数（例: `Container[int]`）
                let type_args = self.parse_type_args()?;
                bases_with_args.push((base_name.clone(), type_args));
                bases.push(base_name);
                if *self.current() == Token::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
            self.eat(&Token::RParen)?;
        }
        // 基底にトレイト以外（クラス等）を指定するとエラー
        for base in &bases {
            if !self.known_traits.contains_key(base.as_str()) {
                return Err(format!(
                    "ParseError: class `{name}` cannot inherit from `{base}` (only traits are allowed as bases)"
                ));
            }
        }
        self.eat(&Token::Colon)?;
        self.note_bases(decl_h, &bases);
        self.note_signature(decl_h, &name);
        // Self 型が有効なスコープに入る
        self.class_or_trait_depth += 1;
        let body_scope = self.next_editor_scope_id();
        self.set_editor_container(&name);
        let mut body = self.parse_class_body(false)?;
        self.clear_editor_container();
        self.note_body_scope(decl_h, body_scope);
        if let Some(doc) = crate::parser::editor_hooks::docstring_of(&body) {
            self.note_doc(decl_h, doc);
        }
        self.class_or_trait_depth -= 1;

        // ⚠⚠ **メンバーに装飾子が残っていたらここでは仕上げない**（タスク 2-4）。
        //   自動 `__init__` 生成も trait デフォルト実装の注入も**メンバーの顔ぶれ**から
        //   決まるので、展開で増える前に走らせると**展開で足したフィールド／メソッドが
        //   反映されない**（`Page(title, hits)` が作れない、という形で実測した）。
        //   ⇒ 展開器が本体を展開し終えてから `finalize_class_body` を呼ぶ。
        //   ⚠ 装飾子が無いクラスは**従来どおりここで仕上げる**（挙動は一切変わらない）。
        // ⚠ 配置メタ関数の呼び出し（`Stmt::Expr`・open_bugs.md #29）もメンバーを足すので同じく保留する。
        // ⚠ 展開で増えるメンバーを持つ trait（`TraitInfo::deferred`）を継ぐクラスも保留する（trait の顔ぶれが展開の後に決まる・#60）。
        if !class_finalize_deferred(&self.known_traits, &bases, &body) {
            finalize_class_body(&self.known_traits, &name, &bases_with_args, &mut body)?;
        }

        Ok(Stmt::ClassDef { src: None,
            name,
            template_params,
            // ⚠ `bases` と**同じ順序**で型引数を載せる（タスク 9.9）。以前はこの情報を
            //   自動 `__init__` の引数型に使うだけで捨てており、型検査へ届いていなかった。
            base_args: bases_with_args.iter().map(|(_, args)| args.clone()).collect(),
            bases,
            body,
            decorators,
        })
    }

}

/// 本体に展開で増えるメンバー（`!装飾子` の付いたメンバー・配置メタ関数の呼び出し）があるか。
pub(crate) fn body_has_expansions(body: &[Stmt]) -> bool {
    body.iter().any(|s| matches!(s, Stmt::MetaDecorated { .. } | Stmt::Expr(_, ..)))
}

/// クラスの仕上げ（[`finalize_class_body`]）を展開の後へ回すか: 本体に展開で増えるメンバーがあるか、基底の trait の顔ぶれが
/// 展開の後に決まる（[`crate::parser::TraitInfo::deferred`]・open_bugs.md #60）。パーサ（`parse_class_def`）と展開器が同じ判定を使う。
pub(crate) fn class_finalize_deferred(
    known_traits: &HashMap<String, crate::parser::TraitInfo>,
    bases: &[String],
    body: &[Stmt],
) -> bool {
    body_has_expansions(body) || bases.iter().any(|b| known_traits.get(b).is_some_and(|t| t.deferred))
}

/// trait のメソッドに型注釈が揃っているか（仮想メソッドも本体を持つメソッドも、戻り値と `self` 以外の仮引数）。展開で置いた
/// メソッドも同じ規則（展開器が展開の後に呼ぶ・open_bugs.md #60）。
pub(crate) fn check_trait_method_annotations(body: &[Stmt]) -> Result<(), String> {
    for stmt in body {
        if let Stmt::FnDef { name: mname, params, return_type, is_abstract, .. } = stmt {
            let what = if *is_abstract { "virtual method" } else { "trait method" };
            if return_type.is_none() {
                return Err(format!("StaticTypeError: {what} `{mname}` is missing a return type annotation"));
            }
            for p in params {
                if p.name != "self" && p.type_ann.is_none() {
                    return Err(format!(
                        "StaticTypeError: parameter `{}` of {what} `{mname}` is missing a type annotation",
                        p.name
                    ));
                }
            }
        }
    }
    Ok(())
}

/// trait の本体から、クラスの仕上げが使う情報（フィールド・仮想メソッド・本体を持つメソッド）を集める。
///
/// **本体を持つメソッド（デフォルト実装）**は、クラスが同名を定義していなければクラス本体へ注入する（`inject_trait_default_methods`）。
/// ⚠ `exec_trait_def` は trait のメソッド本体を保持しないので、実行時に引き継ぐ先が無い。
///   これが無いと「trait にデフォルト実装を書けるが呼べない」状態になる（実バグ）。
pub(crate) fn trait_info_from_body(
    template_params: &[crate::ast::TemplateParam],
    body: &[Stmt],
    deferred: bool,
) -> crate::parser::TraitInfo {
    // フィールド情報（名前・種別・型・デフォルト有無）
    let fields: Vec<(String, FieldKind, String, bool)> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::Field { name, kind, type_ann, default, .. } => {
                Some((name.clone(), kind.clone(), type_ann.clone(), default.is_some()))
            }
            _ => None,
        })
        .collect();
    // 仮想メソッド（is_abstract: true）の名前
    let virtual_methods: Vec<String> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::FnDef { name, is_abstract: true, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let default_methods: Vec<Stmt> =
        body.iter().filter(|s| matches!(s, Stmt::FnDef { is_abstract: false, .. })).cloned().collect();
    crate::parser::TraitInfo { template_params: template_params.to_vec(), fields, virtual_methods, default_methods, deferred }
}

/// クラス本体の**仕上げ**（タスク 2-4）。次の 3 つを正しい順で行う:
///
/// 1. トレイト必須フィールドの収集と仮想メソッドのオーバーライド検証
/// 2. 基底 trait のデフォルト実装の注入
/// 3. 必要なら `__init__` の自動生成
///
/// ⚠⚠ **メンバーの顔ぶれが確定してから呼ぶこと。** 3 つとも「本体に何があるか」から
/// 決まるので、装飾子で増える前に走らせると展開で足したフィールド／メソッドが
/// 反映されない。⇒ 装飾子を含むクラスは**展開器が展開後に**ここを呼ぶ。
///
/// ⚠ 2 の注入は 3 より**前**。trait が `__init__` のデフォルト実装を持つ場合、
/// 注入後の body を見て自動生成を抑止させたい。
pub(crate) fn finalize_class_body(
    known_traits: &std::collections::HashMap<String, crate::parser::TraitInfo>,
    class_name: &str,
    bases_with_args: &[(String, Vec<String>)],
    body: &mut Vec<Stmt>,
) -> Result<(), String> {
    let trait_required =
        collect_trait_fields_and_check_virtuals(known_traits, class_name, bases_with_args, body)?;
    inject_trait_default_methods(known_traits, class_name, bases_with_args, body)?;
    // クラス自身のデフォルトなし mut/let フィールドを収集
    let class_required: Vec<(String, String, bool)> = body
        .iter()
        .filter_map(|s| {
            if let Stmt::Field {
                name: fname,
                kind: kind @ (FieldKind::Mut | FieldKind::Let),
                type_ann,
                default: None,
                ..
            } = s
            {
                Some((fname.clone(), type_ann.clone(), *kind == FieldKind::Mut))
            } else {
                None
            }
        })
        .collect();
    // 既定の値の無い同じ名前のフィールドを 2 つの trait から継ぐと、合成する `__init__` の仮引数の名前がぶつかる（#43）。
    // そのときは合成しない。クラスが `__init__` を書いていなければ、作れないクラスになるのでエラーにする
    let mut seen: HashMap<&str, &str> = HashMap::new();
    for (tname, fname, _, _) in &trait_required {
        if let Some(prev) = seen.insert(fname.as_str(), tname.as_str()) {
            if body.iter().any(|s| matches!(s, Stmt::FnDef { name, .. } if name == "__init__")) {
                return Ok(());
            }
            return Err(format!(
                "StaticTypeError: class `{class_name}` inherits field `{fname}` without a default from both \
                 `{prev}` and `{tname}`, so the generated `__init__` cannot take both — define `__init__` and \
                 set them as `self::{prev}.{fname}` and `self::{tname}.{fname}`"
            ));
        }
    }
    generate_auto_init_if_needed(&trait_required, &class_required, body);
    Ok(())
}

/// 継承トレイトの仮想メソッドオーバーライドを検証し、必須フィールドを収集する。
///
/// 各基底トレイトについて:
/// 1. 仮想メソッドがクラス本体でオーバーライドされているか確認する
/// 2. デフォルト値なしのフィールドを `(トレイト名, フィールド名, 型名)` として収集する
///
/// テンプレートトレイトの型変数は `concrete_args` で置換する。
///
/// # 引数
/// - `class_name`: 検証対象のクラス名（エラーメッセージ用）
/// - `bases_with_args`: 基底トレイトと具体型引数のリスト
/// - `body`: クラス本体の文リスト
///
/// # 戻り値
/// `(トレイト名, フィールド名, 解決済み型名)` のタプルリスト
///
/// # エラー
/// 仮想メソッドがオーバーライドされていない場合
/// トレイト必須フィールドの収集と仮想メソッドのオーバーライド検証（自由関数版）。
///
/// ⚠ **`self.known_traits` にしか触っていなかったので切り出した**（タスク 2-4）。
/// 展開器も同じ処理を走らせる必要がある（展開で足したメンバーを見て判断したい）ので、
/// `Parser` を持たない場所から呼べる形にしてある。
pub(crate) fn collect_trait_fields_and_check_virtuals(
    known_traits: &std::collections::HashMap<String, crate::parser::TraitInfo>,
    class_name: &str,
    bases_with_args: &[(String, Vec<String>)],
    body: &[Stmt],
) -> Result<Vec<(String, String, String, bool)>, String> {
        let mut trait_required = Vec::new();
        // ⚠ 2 つの trait が同じ名前のフィールドを持ってよい（open_bugs.md #43・2026-12-15 の利用者の決定「①」）: 別々のスロット
        //   （`build_field_index`）として持ち、`obj::Creature.hp` / `obj::Item.hp` で書き分ける。無修飾の `obj.hp` だけが
        //   型検査の曖昧のエラー（`AmbiguousTraitField`）。以前はここで、書き分けていても定義そのものをエラーにしていた
        // クラス本体が自分で宣言したフィールド名（trait フィールドとの衝突検出に使う）。
        let own_field_names: Vec<&str> = body
            .iter()
            .filter_map(|s| match s {
                Stmt::Field { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        for (base, concrete_args) in bases_with_args {
            if let Some(info) = known_traits.get(base).cloned() {
                let (trait_tparams, trait_fields, virtual_methods) =
                    (info.template_params, info.fields, info.virtual_methods);
                // テンプレートパラメータ → 具体型 の変換マップを構築
                let type_map: HashMap<String, String> = trait_tparams
                    .iter()
                    .zip(concrete_args.iter())
                    .map(|(tp, arg)| (tp.name.clone(), arg.clone()))
                    .collect();
                // 各仮想メソッドがクラス本体でオーバーライドされているか確認
                for virt in &virtual_methods {
                    let overridden = body.iter().any(|s| {
                        matches!(s, Stmt::FnDef { name: n, is_abstract: false, .. } if n == virt)
                    });
                    if !overridden {
                        return Err(format!(
                            "StaticTypeError: class `{class_name}` must override virtual method \
                             `{virt}` from trait `{base}`"
                        ));
                    }
                }
                // デフォルト値なしのフィールドを必須フィールドとして収集
                // 型変数が含まれる場合は具体型に解決する
                for (fname, kind, ftype, has_default) in &trait_fields {
                    // ⚠⚠ **クラスが trait のフィールドを再宣言するのは禁止**（再宣言扱い）。
                    //
                    // trait のメンバーは `obj::Trait.field` で修飾アクセスできるので、同名を
                    // クラス側に置く必要がない。**オーバーライドはメソッド専用の機能**であり、
                    // フィールドに同名を許すと「どちらの宣言が効くのか」が二重になる。
                    //
                    // ⚠ 弾かないと**自動生成 `__init__` の引数が重複する**。
                    //   `build_field_index` は同名フィールドを**同一スロットへ畳む**のに
                    //   `generate_auto_init_if_needed` は trait 側と own 側を別々に数えるため、
                    //   `trait Creature: mut hp: int` を `class Bear(Creature): mut hp: int` が
                    //   再宣言すると `Bear(50, "Bruno")` が
                    //   `'Bear.__init__' takes 4 argument(s) but 2 were given` になっていた（実測）。
                    //   ⇒ 宣言そのものを禁止すれば、畳み方の不一致に**到達しない**。
                    if own_field_names.contains(&fname.as_str()) {
                        return Err(format!(
                            "StaticTypeError: class `{class_name}` redeclares field `{fname}` \
                             which is already declared in trait `{base}`; \
                             field redeclaration is not allowed — \
                             access the trait's field as `self::{base}.{fname}` \
                             (overriding applies to methods, not fields)"
                        ));
                    }
                    if !has_default {
                        let resolved = type_map
                            .get(ftype)
                            .cloned()
                            .unwrap_or_else(|| ftype.clone());
                        trait_required.push((base.clone(), fname.clone(), resolved, *kind == FieldKind::Mut));
                    }
                }
            }
        }
        Ok(trait_required)
    }

    /// 基底 trait の**デフォルト実装**（本体を持つメソッド）を、クラスが同名を定義して
    /// いないものだけクラス本体へ注入する。
    ///
    /// # なぜパース時に注入するのか
    ///
    /// `exec_trait_def`（[interpreter/exec/definitions.rs]）は trait の**フィールド順と
    /// アクセス修飾子しか保持せず、メソッド本体を捨てている**。`lookup_method_in_class` も
    /// `class.methods` を 1 段引くだけで基底を辿らない。
    /// ⇒ 実行時に引き継ぐ先が存在しないので、これが無いと
    /// 「trait にデフォルト実装を書けるが呼べない」（実行時 `AttributeError`）になる。
    ///
    /// 注入してしまえばクラスは**全メソッドを持つ普通のクラス**になるので、メソッド解決・
    /// VM コンパイル・属性 IC が既存のまま動く。自動 `__init__` 生成
    /// （`generate_auto_init_if_needed`）と同じ「パース時にクラス本体へ足す」方式。
    ///
    /// ⚠ クラスが同名メソッドを定義していれば**そちらが勝つ**（override）。
    /// ⚠ 複数の trait が同名のデフォルト実装を持つ場合は、どちらが効くか決められないので
    ///   静的エラーにする（フィールドの名前衝突と同じ方針）。
    /// ⚠ 注入するのは AST の複製なので `node_id` が trait と各実装クラスで共有される。
    ///   注釈は最適化ヒントであって意味論の根拠ではないので正しさには影響しない
    ///   （テンプレート実体化と同じ状況）。`SlotCache`/`AttrCache` は `Clone` が空を返すため
    ///   クラスごとに再解決される。
/// 基底 trait のデフォルト実装を、クラスが定義していないものだけ注入する（自由関数版・タスク 2-4）。
pub(crate) fn inject_trait_default_methods(
    known_traits: &std::collections::HashMap<String, crate::parser::TraitInfo>,
    class_name: &str,
    bases_with_args: &[(String, Vec<String>)],
    body: &mut Vec<Stmt>,
) -> Result<(), String> {
        // クラス自身が定義しているメソッド名（これらは override なので注入しない）。
        let own_methods: Vec<String> = body
            .iter()
            .filter_map(|s| match s {
                Stmt::FnDef { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect();
        // メソッド名 → 供給元の trait 名（複数 trait からの衝突検出）。
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut to_add: Vec<Stmt> = Vec::new();
        for (base, _args) in bases_with_args {
            let Some(info) = known_traits.get(base).cloned() else {
                continue;
            };
            for m in &info.default_methods {
                let Stmt::FnDef { name: mname, .. } = m else {
                    continue;
                };
                // trait の既定の実装は、上書きしても同名が 2 つの trait にあっても `Trait::name` の名前でも入れる（`obj::Trait.name()`
                // で呼ぶ・open_bugs.md #40・2026-12-13 の利用者の決定「①」）。trait のフィールドの `Trait::name` の鍵と同じ綴りで、
                // 生成コードの `obj::Trait.m()` も `Trait::m` のメソッドを呼ぶ。⚠ 名前に `::` を含むので、ソースから `obj.name` では引けない
                let mut qualified = m.clone();
                if let Stmt::FnDef { name: q, .. } = &mut qualified {
                    *q = format!("{base}::{mname}");
                }
                to_add.push(qualified);
                if own_methods.contains(mname) {
                    continue; // クラス側の定義が勝つ
                }
                if let Some(prev) = seen.get(mname) {
                    return Err(format!(
                        "StaticTypeError: class `{class_name}` inherits a default                          implementation of `{mname}` from both `{prev}` and `{base}`;                          override it in `{class_name}` to resolve the ambiguity"
                    ));
                }
                seen.insert(mname.clone(), base.clone());
                to_add.push(m.clone());
            }
        }
        body.extend(to_add);
        Ok(())
    }

    /// 必須フィールドが存在し、かつ完全一致する `__init__` が未定義の場合に
    /// デフォルトコンストラクタを自動生成して `body` に追加する。
    ///
    /// 生成される `__init__` のシグネチャ:
    /// `fn __init__(mut self, trait_field1: T1, ..., class_field1: T2, ...) -> None:`
    ///
    /// 既存の `__init__` が自動生成と同じ呼び出しを受ける（`init_sig_matches`: 個数と型が一致・残りは既定値）場合は生成しない
    /// （override）。異なる場合は既存定義と共存する（overload・重なれば型検査の `OverloadNotDistinguishable`・known_bugs.md #67）。
    ///
    /// # 引数
    /// - `trait_required`: トレイトから継承した必須フィールド（トレイト名, フィールド名, 型名）
    /// - `class_required`: クラス自身の必須フィールド（フィールド名, 型名）
    /// - `body`: クラス本体の文リスト。生成した `__init__` を末尾に追加する
/// 必要なら `__init__` を自動生成して `body` に追加する（自由関数版・タスク 2-4）。
pub(crate) fn generate_auto_init_if_needed(
    trait_required: &[(String, String, String, bool)],
    class_required: &[(String, String, bool)],
    body: &mut Vec<Stmt>,
) {
        // 必須フィールドが1つもなければ auto-init は不要
        if trait_required.is_empty() && class_required.is_empty() {
            return;
        }

        // トレイトとクラス双方の必須フィールドを統合したリストを作成
        let all_required: Vec<(String, String)> = trait_required
            .iter()
            .map(|(_, fname, ftype, _)| (fname.clone(), ftype.clone()))
            .chain(class_required.iter().map(|(fname, ftype, _)| (fname.clone(), ftype.clone())))
            .collect();

        // 完全一致する既存 __init__ がある場合は auto-init を生成しない（override）
        let has_exact_match = body.iter().any(|s| {
            if let Stmt::FnDef {
                name: n, params, ..
            } = s
            {
                n == "__init__" && Parser::init_sig_matches(&all_required, params)
            } else {
                false
            }
        });

        if has_exact_match {
            return;
        }

        // `mut self` に続いてトレイトフィールド、クラスフィールドの順でパラメータを構築
        let mut params = vec![Param {
            name: "self".to_string(),
            mutable: true,
            type_ann: None,
            default: None,
            variadic: false,
        }];
        // 仮引数の `let` / `mut` はフィールドに合わせる（open_bugs.md #70・利用者の決定 2026-12-14）: `mut` のフィールドは
        // `mut` の仮引数で受ける。Python のオブジェクトは `mut` でしか受けられない（pandas_import_plan.md D-3）ので、
        // `let` の仮引数では `mut` のフィールドにも渡せなかった。⚠ `mut` の仮引数は `let` の変数・`const` を受けない
        // （呼ぶ側が `mut` の変数か式を渡す）。受けた値は格納（`self.f = f`）で写すので、フィールドは呼ぶ側と共有しない。
        for (_, fname, ftype, field_mut) in trait_required {
            params.push(Param {
                name: fname.clone(),
                mutable: *field_mut,
                type_ann: Some(ftype.clone()),
                default: None,
                variadic: false,
            });
        }
        for (fname, ftype, field_mut) in class_required {
            params.push(Param {
                name: fname.clone(),
                mutable: *field_mut,
                type_ann: Some(ftype.clone()),
                default: None,
                variadic: false,
            });
        }

        // __init__ 本体を構築する
        // トレイトフィールドは TraitAccess、クラスフィールドは Attr で代入する
        let mut init_body: Vec<Stmt> = Vec::new();
        for (tname, fname, _, _) in trait_required {
            // `self::TraitName.field = field` の形式で代入
            init_body.push(Stmt::AttrAssign {
                target: Expr::TraitAccess {
                    object: Box::new(Expr::Ident { name: "self".to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() }),
                    trait_name: tname.clone(),
                    attr: fname.clone(),
                },
                value: Expr::Ident { name: fname.clone(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() },
                span: Span::unknown(), // 合成した `__init__`（位置を持たない）
            });
        }
        for (fname, _, _) in class_required {
            // `self.field = field` の形式で代入
            init_body.push(Stmt::AttrAssign {
                target: Expr::Attr {
                    object: Box::new(Expr::Ident { name: "self".to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() }),
                    attr: fname.clone(),
                    span: Span::unknown(),
                    attr_span: Span::unknown(),
                    cache: Default::default(),
                    node_id: 0, // #16: 合成 __init__ の代入先（注釈対象外）
                },
                value: Expr::Ident { name: fname.clone(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() },
                span: Span::unknown(), // 合成した `__init__`（位置を持たない）
            });
        }

        // 生成した __init__ を body の末尾に追加
        body.push(Stmt::FnDef { src: None,
            name: "__init__".to_string(),
            template_params: vec![],
            params,
            return_type: Some("None".to_string()),
            body: init_body,
            is_abstract: false,
            is_static: false,
            is_class_method: false,
            decorators: vec![],
            access: Accessibility::Public,
        });
}

impl Parser {
    /// クラス定義のインデントブロックをパースして文のリストを返す。
    ///
    /// `parse_block()` と同様に `NEWLINE INDENT stmt* DEDENT` を処理するが、
    /// 内部では `parse_class_stmt()` を呼ぶ点が異なる。
    /// フィールド宣言には型アノテーションが必須。
    ///
    /// # 戻り値
    /// クラス本体の文リスト
    ///
    /// # エラー
    /// `NEWLINE` / `INDENT` が欠如している場合、または `parse_class_stmt()` がエラーを返した場合
    /// 型の宣言（`class` / `trait` / `protocol` / `enum`）の本体の**先頭**にある docstring（文字列リテラルだけの行）を読む
    /// （open_bugs.md #87）。あれば `Stmt::Expr(Expr::Str(..))` を返す。関数の docstring と同じ形で本体の先頭に置くので、
    /// エディタの索引（`docstring_of`）と import 先の宣言（`editor_kinds`）がそのまま読む。
    ///
    /// ⚠ 先頭だけ。2 つ目以降の文字列の文は、これまでどおり本体のエラー（`unexpected statement in class body`）にする
    ///   （docstring でない式の文は型の本体に書けない）。f-string・bytes は docstring にならない（CPython と同じ）。
    /// ⚠ 本体の後段（型検査・実行・コンパイル）は、メンバーでない文として読み飛ばす（`Stmt::Pass` と同じ）。
    pub(crate) fn parse_type_docstring(&mut self) -> Option<Stmt> {
        while matches!(self.current(), Token::Newline | Token::Semicolon) {
            self.advance();
        }
        let Token::Str(s) = self.current().clone() else { return None };
        if !matches!(self.peek1(), Token::Newline | Token::Semicolon | Token::Dedent | Token::Eof) {
            return None;
        }
        let span = self.current_span();
        self.advance();
        Some(Stmt::Expr(crate::ast::Expr::Str(crate::shared_text::SharedText::from(s.as_str())), span))
    }

    fn parse_class_body(&mut self, is_trait: bool) -> Result<Vec<Stmt>, String> {
        self.eat(&Token::Newline)?;
        self.eat(&Token::Indent)?;
        // クラス本体はスコープ境界。フィールドとメソッドはここに属する。
        let _editor_scope = self.open_editor_scope();
        let mut stmts: Vec<Stmt> = self.parse_type_docstring().into_iter().collect();
        let mut current_access = Accessibility::Public;
        loop {
            while matches!(self.current(), Token::Newline | Token::Semicolon) {
                self.advance();
            }
            if matches!(self.current(), Token::Dedent | Token::Eof) {
                break;
            }
            // accessibility section header: `public:` / `private:` / `protected:`
            match self.current().clone() {
                Token::Public | Token::Private | Token::Protected => {
                    if *self.current() == Token::Protected && !is_trait {
                        return Err(
                            "ParseError: `protected:` sections are not allowed in class definitions; \
                             declare protected fields in a trait instead"
                                .to_string(),
                        );
                    }
                    current_access = match self.current() {
                        Token::Public => Accessibility::Public,
                        Token::Private => Accessibility::Private,
                        _ => Accessibility::Protected,
                    };
                    self.advance(); // consume public/private/protected
                    self.eat(&Token::Colon)?;
                    while matches!(self.current(), Token::Newline | Token::Semicolon) {
                        self.advance();
                    }
                    continue;
                }
                _ => {}
            }
            // エディタ索引はこの文が積んだ宣言を後から書き換えたいので、直前の件数を控える。
            let decls_before = self.editor_decl_count();
            let mut stmt = self.parse_class_stmt()?;
            // apply current accessibility to fields and method definitions
            // ⚠ `!装飾子` は対象の文を**包む**ので、ここで剥がしてから access を入れる。
            //   剥がさないと `private:` 節の中の装飾子付きフィールドが public のままになる。
            {
                let mut inner: &mut Stmt = &mut stmt;
                while let Stmt::MetaDecorated { target, .. } = inner {
                    inner = target;
                }
                match inner {
                    Stmt::Field { access, .. } => *access = current_access.clone(),
                    Stmt::FnDef { access, .. } => *access = current_access.clone(),
                    Stmt::GenDef { access, .. } => *access = current_access.clone(),
                    _ => {}
                }
            }
            // 同じ判断を索引側にも反映する（hover の "public mut x: int" 表示に使う）。
            self.note_access(decls_before, match current_access {
                Accessibility::Public => "public",
                Accessibility::Private => "private",
                Accessibility::Protected => "protected",
            });
            stmts.push(stmt);
        }
        if *self.current() == Token::Dedent {
            self.advance();
        }
        self.close_editor_scope();
        Ok(stmts)
    }

    /// クラス本体内の1文をパースする。
    ///
    /// 受け入れる文の種類:
    /// - `mut`/`let`/`const` + 識別子 + `: 型` + `[= デフォルト値]` → フィールド宣言
    /// - `fn` → メソッド定義
    /// - `gen` → ジェネレータメソッド定義
    /// - `pass` → 空文
    ///
    /// フィールド宣言では型アノテーション（`: 型`）が必須。
    /// `const` フィールドはデフォルト値が必須。
    ///
    /// # 戻り値
    /// `Stmt::Field` / `Stmt::FnDef` / `Stmt::GenDef` / `Stmt::Pass`
    ///
    /// # エラー
    /// 型アノテーション欠如・`const` のデフォルト値欠如・未対応トークン
    /// **クラス本体の断片**（トークン列全体）を文の列としてパースする（タスク 2-0）。
    ///
    /// ⚠ 展開器がクラス本体へ置く `Code` 用。最上位の `parse_program` で読むと
    /// `mut x: int` が「初期値の無い変数宣言」になって落ちるので、経路を分けている。
    /// ⚠ `Indent` / `Dedent` は展開器が組み立てた相対段差なので、
    /// ここでは**段差を無視して 1 文ずつ読む**（本体の入れ子は `parse_class_stmt` が見る）。
    pub(crate) fn parse_class_body_fragment(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        loop {
            while matches!(
                self.current(),
                Token::Newline | Token::Semicolon | Token::Indent | Token::Dedent
            ) {
                self.advance();
            }
            if *self.current() == Token::Eof {
                break;
            }
            out.push(self.parse_class_stmt()?);
        }
        Ok(out)
    }

    pub(crate) fn parse_class_stmt(&mut self) -> Result<Stmt, String> {
        // ⚠ クラスのメンバーにも元のソースの範囲を付ける（タスク 4-7）。
        let start = self.pos;
        // エディタ索引: メンバーも文として束縛の位置を決める（`parse_stmt` と同じ・`leave_editor_stmt`）。
        // ⚠ 無いと、フィールドの初期値の中の束縛（`for` 式のループ変数）がクラス定義の文に付き、
        //   型検査器（フィールドの文の位置で記録する）と鍵が食い違う。
        let mark = self.enter_editor_stmt(start);
        let mut stmt = match self.parse_class_stmt_inner() {
            Ok(stmt) => stmt,
            Err(e) => {
                self.leave_editor_stmt(mark, None);
                return Err(e);
            }
        };
        self.attach_src(&mut stmt, start);
        self.leave_editor_stmt(mark, Some(&stmt));
        Ok(stmt)
    }

    fn parse_class_stmt_inner(&mut self) -> Result<Stmt, String> {
        match self.current().clone() {
            // `!装飾子` — 対象はフィールド宣言・メソッド定義（設計書 §1.6 / タスク 1-4）。
            Token::Bang => self.parse_meta_decorated(true),
            // フィールド宣言: mut/let/const キーワードで始まる
            Token::Mut | Token::Let | Token::Const => {
                let kind = match self.current() {
                    Token::Mut => FieldKind::Mut,
                    Token::Let => FieldKind::Let,
                    _ => FieldKind::Const,
                };
                // エラーメッセージ用にキーワード文字列を保持
                let keyword = match &kind {
                    FieldKind::Mut => "mut",
                    FieldKind::Let => "let",
                    FieldKind::Const => "const",
                    FieldKind::StaticMut => "static mut",
                };
                self.advance();
                let fname = self.expect_ident()?;
                let field_h = self.note_field(&fname, keyword);
                // 型アノテーションは必須
                if *self.current() != Token::Colon {
                    return Err(format!(
                        "class field `{fname}` must have a type annotation (e.g., `{keyword} {fname}: int = 0`)"
                    ));
                }
                self.advance(); // `:` を消費
                let type_ann = self.parse_type_expr()?;
                self.note_type_ann(field_h, Some(&type_ann));
                // `= デフォルト値` がある場合はパース
                let default = if *self.current() == Token::Eq {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                // const フィールドはデフォルト値が必須
                if kind == FieldKind::Const && default.is_none() {
                    return Err(format!(
                        "class variable `{fname}` declared with `const` must have an initial value (e.g., `const {fname}: int = 0`)"
                    ));
                }
                Ok(Stmt::Field { src: None,
                    name: fname,
                    kind,
                    type_ann,
                    default,
                    access: Accessibility::Public,
                })
            }
            Token::Fn => {
                self.reject_attr_hook()?;
                self.parse_fn_def()
            }
            Token::Gen => self.parse_gen_def(),
            Token::Static => {
                self.advance(); // consume `static`
                match self.current().clone() {
                    Token::Fn => {
                        self.reject_attr_hook()?;
                        self.parse_fn_def_with_flags(vec![], true, false)
                    }
                    Token::Mut => {
                        self.advance(); // consume `mut`
                        let fname = self.expect_ident()?;
                        if *self.current() != Token::Colon {
                            return Err(format!(
                                "class static field `{fname}` must have a type annotation (e.g., `static mut {fname}: int = 0`)"
                            ));
                        }
                        self.advance(); // consume `:`
                        let type_ann = self.parse_type_expr()?;
                        let default = if *self.current() == Token::Eq {
                            self.advance();
                            Some(self.parse_expr()?)
                        } else {
                            None
                        };
                        Ok(Stmt::Field { src: None,
                            name: fname,
                            kind: FieldKind::StaticMut,
                            type_ann,
                            default,
                            access: Accessibility::Public,
                        })
                    }
                    tok => Err(format!(
                        "expected `fn` or `mut` after `static` in class body, got `{tok}`"
                    )),
                }
            }
            Token::ClassMethod => {
                self.advance(); // consume `class_method`
                if *self.current() != Token::Fn {
                    return Err(format!(
                        "expected `fn` after `class_method`, got `{}`",
                        self.current()
                    ));
                }
                self.reject_attr_hook()?;
                self.parse_fn_def_with_flags(vec![], false, true)
            }
            Token::Pass => {
                self.advance();
                Ok(Stmt::Pass)
            }
            // 配置メタ関数の呼び出し（名前か、モジュールの属性を呼ぶ式文・open_bugs.md #29）。展開器が置いたメンバーで
            // 置き換える。呼び出しの形だけをここで受け、メタ関数か（そうでなければエラー）は展開器が確かめる
            // （`meta_expand` の `Stmt::ClassDef` のアーム）。⚠ 以前はここで `unexpected statement in class body` だった。
            Token::Ident(ref name) => {
                let name = name.clone();
                let span = self.current_span();
                let e = self.parse_expr()?;
                if !matches!(e, crate::ast::Expr::Call { .. }) {
                    return Err(format!("unexpected statement in class body: `{name}`"));
                }
                Ok(Stmt::Expr(e, span))
            }
            tok => Err(format!("unexpected statement in class body: `{tok}`")),
        }
    }

    /// `fn __setattr__` / `fn __delattr__` / `fn __getattr__` / `fn __getattribute__`（属性の操作の上書き）は Python の
    /// モジュール（`import[py]`）のクラスだけが持てる（known_bugs.md の #10 / #11 / #12）。Arrow のクラスのフィールドは
    /// クラスの本体で決まり、代入はそのまま入り、無い名前の読みは静的なエラー。位置を `fn` に合わせるため、本体を読む前に
    /// 名前を見る（今の字句は `fn`）。
    /// ⚠ Python のクラスは CPython が走らせる（このパーサを通らない）。
    fn reject_attr_hook(&self) -> Result<(), String> {
        match self.peek1() {
            Token::Ident(name)
                if matches!(name.as_str(), "__setattr__" | "__delattr__" | "__getattr__" | "__getattribute__") =>
            {
                Err(format!(
                    "`{name}` can only be defined in a class of a Python module (import[py]); the members of an \
                     Arrow class are fixed by its class body"
                ))
            }
            _ => Ok(()),
        }
    }

    /// `protocol` 定義をパースして `Stmt::ProtocolDef` を返す。
    ///
    /// プロトコルはフィールド宣言と抽象メソッドシグネチャ（本体 `...`）のみを持つ。
    /// - 継承不可（基底クラス構文 `protocol Foo(Bar):` はエラー）
    /// - `private:` / `protected:` セクションはエラー
    /// - メソッド本体は必ず `...` でなければならない
    /// - 全メソッドとフィールドに型アノテーションが必須
    pub(super) fn parse_protocol_def(&mut self) -> Result<Stmt, String> {
        self.advance(); // `protocol` を消費
        let name = self.expect_ident()?;
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Protocol);
        // 型引数（`protocol Holder[T]:`・pandas_import_plan.md の 6-5）。適合は型引数を置き換えて構造で見る。
        // ⚠ 制約（`T: Trait`）は適合の照合で使わないので書けない（黙って捨てない）。
        let template_params = self.parse_template_params()?;
        if let Some(p) = template_params.iter().find(|p| !p.constraints.is_empty()) {
            return Err(format!(
                "ParseError: the type parameter `{}` of protocol `{name}` cannot have a constraint",
                p.name
            ));
        }
        // プロトコルは継承不可
        if *self.current() == Token::LParen {
            return Err(format!(
                "ParseError: protocol `{name}` cannot inherit from another type"
            ));
        }
        self.eat(&Token::Colon)?;
        self.note_signature(decl_h, &name);
        self.class_or_trait_depth += 1;
        let body_scope = self.next_editor_scope_id();
        self.set_editor_container(&name);
        let body = self.parse_protocol_body(&name)?;
        self.clear_editor_container();
        self.note_body_scope(decl_h, body_scope);
        if let Some(doc) = crate::parser::editor_hooks::docstring_of(&body) {
            self.note_doc(decl_h, doc);
        }
        self.class_or_trait_depth -= 1;
        // プロトコル名を登録してインスタンス化エラー検出に使用
        self.known_protocols.insert(name.clone());
        Ok(Stmt::ProtocolDef { name, template_params, body })
    }

    /// プロトコル本体をパースする。
    ///
    /// `private:` / `protected:` セクションはエラー。
    /// メソッドは全て抽象（本体 `...`）でなければならない。
    fn parse_protocol_body(&mut self, proto_name: &str) -> Result<Vec<Stmt>, String> {
        self.eat(&Token::Newline)?;
        self.eat(&Token::Indent)?;
        // プロトコル本体もスコープ境界。開かないとメソッドがトップレベルに見え、さらに
        // 抽象メソッドの仮引数が**次に開いたスコープ**（＝直後のクラス本体）へ流れ込む。
        // examples/classes/protocol.ar で実際に起きた。
        let _editor_scope = self.open_editor_scope();
        let mut stmts: Vec<Stmt> = self.parse_type_docstring().into_iter().collect();
        loop {
            while matches!(self.current(), Token::Newline | Token::Semicolon) {
                self.advance();
            }
            if matches!(self.current(), Token::Dedent | Token::Eof) {
                break;
            }
            match self.current().clone() {
                Token::Private | Token::Protected => {
                    return Err(format!(
                        "ParseError: `{}:` sections are not allowed in protocol `{proto_name}`; \
                         all protocol members are implicitly public",
                        self.current()
                    ));
                }
                Token::Public => {
                    self.advance();
                    self.eat(&Token::Colon)?;
                    while matches!(self.current(), Token::Newline | Token::Semicolon) {
                        self.advance();
                    }
                    continue;
                }
                _ => {}
            }
            let stmt = self.parse_class_stmt()?;
            // メソッドは抽象のみ許可、フィールドはデフォルト値不可
            match &stmt {
                Stmt::FnDef { name: mname, is_abstract, params, return_type, .. } => {
                    if !is_abstract {
                        return Err(format!(
                            "ParseError: protocol method `{mname}` must have an abstract body (`...`), not a concrete implementation"
                        ));
                    }
                    if return_type.is_none() {
                        return Err(format!(
                            "StaticTypeError: protocol method `{mname}` is missing a return type annotation"
                        ));
                    }
                    for p in params {
                        if p.name != "self" && p.type_ann.is_none() {
                            return Err(format!(
                                "StaticTypeError: parameter `{}` of protocol method `{mname}` is missing a type annotation",
                                p.name
                            ));
                        }
                    }
                }
                Stmt::Field { name: fname, default: Some(_), .. } => {
                    return Err(format!(
                        "ParseError: protocol field `{fname}` cannot have a default value"
                    ));
                }
                Stmt::Field { name: fname, .. } => {
                    let _ = fname; // valid
                }
                Stmt::Pass => {}
                other => {
                    return Err(format!(
                        "ParseError: unexpected statement in protocol body: `{other:?}`"
                    ));
                }
            }
            stmts.push(stmt);
        }
        if *self.current() == Token::Dedent {
            self.advance();
        }
        self.close_editor_scope();
        Ok(stmts)
    }

    /// - `required_fields`: 必須フィールドの `(フィールド名, 型名)` リスト
    /// - `params`: 既存 `__init__` のパラメータリスト
    ///
    /// 利用者の `__init__` が、フィールドから合成する `__init__`（フィールドの型を順に取る）と同じ呼び出しを受けるか: 必須の数 ≤
    /// フィールドの数 ≤ 仮引数の数で、先頭からフィールドの数だけの仮引数の型が、フィールドの型と見分けられない（[`ann_indistinguishable`]・
    /// 残りは既定値で省ける）。受けるなら合成しない（合成しても、同じ実引数で先に書いた利用者の定義が選ばれ、呼ばれない候補になる・
    /// known_bugs.md #67）。
    /// ⚠ 「見分けられない」は型が同じときに限らない（2026-12-03・利用者の指示）: 実行時のオーバーロードの選び方は容器の外側の種類しか
    ///   見ないので、`list[PeakSet]` と `list[list[float]]` も見分けられない。以前は型が同じときだけ合成を止めていたので、要素の型だけが
    ///   違う `__init__` を書くと合成したオブジェクトも並び、`OverloadNotDistinguishable` になった。
    /// ⚠ ここは型の表を持たない（クラス・trait の関係を知らない）ので、確かに見分けられない組だけを数える。数え漏らした組は合成され、
    ///   型検査の `OverloadNotDistinguishable` が今までどおり知らせる（黙って候補を消さない）。
    /// ⚠ 以前は個数と型が完全に一致するときだけだった（既定値つきの仮引数を足した `__init__` と合成したオブジェクトが並び、型検査の
    ///   `OverloadNotDistinguishable` になる）。
    /// ⚠ 型は綴りではなく型で比べる（[`canonical_ann`]: `Union` のレイアウト・`Option[X]` と `Union[X, None]`・空白）。以前は綴りで
    ///   比べていたので、`mut y: Union[int, str]` のクラスに `let y: Union[str, int]` の `__init__` を書くと合成したオブジェクトも並び、
    ///   `OverloadNotDistinguishable` になった。
    fn init_sig_matches(required_fields: &[(String, String)], params: &[Param]) -> bool {
        let non_self: Vec<_> = params.iter().filter(|p| p.name != "self" && !p.variadic).collect();
        let n = required_fields.len();
        let required = non_self.iter().filter(|p| p.default.is_none()).count();
        required <= n
            && n <= non_self.len()
            && non_self
                .iter()
                .zip(required_fields.iter())
                .all(|(p, (_, ftype))| ann_indistinguishable(p.type_ann.as_deref(), ftype))
    }
}

/// 仮引数の型 `param`（注釈が無ければ `None`）とフィールドの型 `field` が、オーバーロードの選び方で確かに見分けられないか
/// （型検査の `param_types_overlap` が必ず重なりと判定する組の一部）: 同じ型（[`canonical_ann`]）・注釈が無いか `Any`・
/// 容器の外側の種類が同じ（`list[A]` と `list[B]`。`list_like` は `list` / `fixed_list` と）・`Union` のどれかの型がそうなる。
/// 違うクラスどうし・trait / protocol は、型の表が無いと決められないので数えない（呼ぶ側の doc）。
fn ann_indistinguishable(param: Option<&str>, field: &str) -> bool {
    let Some(param) = param else { return true };
    certainly_overlap(&canonical_ann(param), &canonical_ann(field))
}

/// [`ann_indistinguishable`] の本体（[`canonical_ann`] で揃えた綴りどうし）。
fn certainly_overlap(a: &str, b: &str) -> bool {
    if a == b || a == "Any" || b == "Any" {
        return true;
    }
    if let Some(xs) = union_members(a) {
        return xs.iter().any(|x| certainly_overlap(x, b));
    }
    if let Some(ys) = union_members(b) {
        return ys.iter().any(|y| certainly_overlap(a, y));
    }
    match (container_kind(a), container_kind(b)) {
        (Some(ka), Some(kb)) => ka & kb != 0,
        _ => false,
    }
}

/// `Union[..]`（揃えた綴り）の型の並び。
fn union_members(s: &str) -> Option<Vec<&str>> {
    let inner = s.strip_prefix("Union[")?.strip_suffix(']')?;
    Some(split_top_level(inner))
}

/// 実行時のオーバーロードの選び方が外側の種類だけで見る容器の、種類の集まり（ビット・`type_check/overload_groups.rs` の
/// `runtime_kinds` の容器の部分と同じ）。容器でなければ `None`。
fn container_kind(s: &str) -> Option<u32> {
    const LIST: u32 = 1;
    const FIXED_LIST: u32 = 1 << 1;
    const DICT: u32 = 1 << 2;
    const SET: u32 = 1 << 3;
    const FROZENSET: u32 = 1 << 4;
    const TUPLE: u32 = 1 << 5;
    const PY_LIST: u32 = 1 << 6;
    const PY_DICT: u32 = 1 << 7;
    const PY_SET: u32 = 1 << 8;
    let head = s.split('[').next().unwrap_or(s);
    Some(match head {
        "list" => LIST,
        "fixed_list" => FIXED_LIST,
        "list_like" => LIST | FIXED_LIST,
        "dict" => DICT,
        "set" => SET,
        "frozenset" => FROZENSET,
        "tuple" => TUPLE,
        "py_list" => PY_LIST,
        "py_dict" => PY_DICT,
        "py_set" => PY_SET,
        _ => return None,
    })
}

/// 型の注釈を、同じ型なら同じ文字列になる形にする（[`Parser::init_sig_matches`] の比べ方）: 空白を除き、`Union` / `Intersection` の
/// 型の並びを並べ替えて重なりを除き、`Option[X]` を `Union[X, None]` にする（`InferredType::from_ann` と同じ読み方）。入れ子の型の
/// 引数（`list[Union[str, int]]`）にも同じことをする。ほかの綴り（関数型 `function[..]->T` など）は空白を除くだけ。
fn canonical_ann(ann: &str) -> String {
    let compact: String = ann.chars().filter(|c| !c.is_whitespace()).collect();
    canonical_compact(&compact)
}

/// [`canonical_ann`] の本体（空白を除いた綴り）。`名前[引数, ..]` の形で、最初の `[` と最後の `]` が対になるときだけ引数を見る。
fn canonical_compact(s: &str) -> String {
    let Some(open) = s.find('[') else { return s.to_string() };
    if !s.ends_with(']') || matching_bracket(s, open) != Some(s.len() - 1) {
        return s.to_string();
    }
    let head = &s[..open];
    let mut args: Vec<String> = split_top_level(&s[open + 1..s.len() - 1]).into_iter().map(canonical_compact).collect();
    let head = match head {
        "Option" => {
            args.push("None".to_string());
            "Union"
        }
        h => h,
    };
    if matches!(head, "Union" | "Intersection") {
        args.sort();
        args.dedup();
    }
    format!("{head}[{}]", args.join(","))
}

/// `s` の `open` の位置の `[` と対になる `]` の位置。
fn matching_bracket(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices().skip_while(|&(i, _)| i < open) {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// 括弧の外のカンマで分ける（`dict[str,list[int]]` の中身 → `str` と `list[int]`）。
fn split_top_level(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, c) in s.char_indices() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

#[cfg(test)]
mod init_sig_tests {
    use super::{ann_indistinguishable, canonical_ann};

    /// 見分けられない組（合成しない）と、見分けられる・ここでは決められない組（合成する）。
    #[test]
    fn indistinguishable_params_stop_the_default_constructor() {
        let stop = [
            (Some("list[PeakSet]"), "list[list[float]]"),
            (Some("dict[str, int]"), "dict[int, str]"),
            (Some("tuple[int]"), "tuple[str, str]"),
            (Some("list_like[int]"), "fixed_list[int]"),
            (Some("Union[int, list[V]]"), "list[W]"),
            (Some("Any"), "V"),
            (None, "int"),
            (Some("Union[str, int]"), "Union[int, str]"),
        ];
        for (p, f) in stop {
            assert!(ann_indistinguishable(p, f), "{p:?} / {f}");
        }
        let keep = [
            (Some("int"), "float"),
            (Some("list[int]"), "set[int]"),
            (Some("str"), "list[str]"),
            (Some("V"), "W"),
            (Some("py_list[int]"), "list[int]"),
        ];
        for (p, f) in keep {
            assert!(!ann_indistinguishable(p, f), "{p:?} / {f}");
        }
    }

    /// 同じ型の別の綴りは同じ形になり、違う型は違う形のまま。
    #[test]
    fn canonical_ann_compares_types_not_spellings() {
        let same = [
            ("Union[int, str]", "Union[str, int]"),
            ("Union[int, None]", "Option[int]"),
            ("Union[int, int, str]", "Union[str,int]"),
            ("list[Union[str, int]]", "list[ Union[int,str] ]"),
            ("dict[str, Union[V, None]]", "dict[str, Option[V]]"),
            ("Intersection[A, B]", "Intersection[B, A]"),
            ("function[let int] -> int", "function[let int]->int"),
        ];
        for (a, b) in same {
            assert_eq!(canonical_ann(a), canonical_ann(b), "{a} / {b}");
        }
        let different = [
            ("Union[int, str]", "Union[int, float]"),
            ("list[int]", "list[str]"),
            ("tuple[int, str]", "tuple[str, int]"),
            ("dict[str, int]", "dict[int, str]"),
            ("int", "float"),
        ];
        for (a, b) in different {
            assert_ne!(canonical_ann(a), canonical_ann(b), "{a} / {b}");
        }
    }
}

