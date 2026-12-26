// parser/classes/finalize.rs — クラスの本体の仕上げ: trait のフィールドと仮想メソッドの検査・既定の実装の注入・`__init__` の合成。

use std::collections::HashMap;

use super::annotations::ann_indistinguishable;
use crate::ast::{Accessibility, Expr, FieldKind, Param, Resolution, Stmt};
use crate::token::Span;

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
    // `gen` のメソッドはいつも本体を持つ（open_bugs.md の #37。以前は `fn` だけを集め、`gen` の既定のメソッドはクラスに入らなかった）
    let default_methods: Vec<Stmt> = body
        .iter()
        .filter(|s| matches!(s, Stmt::FnDef { is_abstract: false, .. } | Stmt::GenDef { .. }))
        .cloned()
        .collect();
    crate::parser::TraitInfo { template_params: template_params.to_vec(), fields, virtual_methods, default_methods, deferred }
}

/// trait の型変数 → クラスが基底に書いた型引数（`class I(H[int])` なら `T` → `int`）。個数が違えばエラー（以前は、足りない型変数は
/// そのまま残り、余りは捨てていた・open_bugs.md #35）。
/// ⚠ 型引数を書かない `class C(H)` は照合せず、何も置き換えない（`gate/lang/classes/trait_template_args.ar`・型検査の
///   `subst_trait_params` も同じ）。
///
/// 例: `trait_type_map(&info, "I", "H", &["int".to_string()])`
fn trait_type_map(
    info: &crate::parser::TraitInfo,
    class_name: &str,
    base: &str,
    args: &[String],
) -> Result<HashMap<String, String>, String> {
    let params = &info.template_params;
    if !args.is_empty() && params.len() != args.len() {
        return Err(format!(
            "StaticTypeError: class `{class_name}` gives {} type argument(s) to trait `{base}`, which takes {}{}",
            args.len(),
            params.len(),
            if params.is_empty() {
                String::new()
            } else {
                format!(" (`{base}[{}]`)", params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))
            }
        ));
    }
    Ok(params.iter().map(|p| p.name.clone()).zip(args.iter().cloned()).collect())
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
    node_counter: &std::rc::Rc<std::cell::Cell<u32>>,
) -> Result<(), String> {
    let trait_required =
        collect_trait_fields_and_check_virtuals(known_traits, class_name, bases_with_args, body)?;
    inject_trait_default_methods(known_traits, class_name, bases_with_args, body, node_counter)?;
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
            let type_map = trait_type_map(&info, class_name, base, concrete_args)?;
            let (trait_fields, virtual_methods) = (info.fields, info.virtual_methods);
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
                    // ⚠ `list[T]` のような合成型の中の型変数も置き換える（以前は注釈が型変数そのもののときだけで、`mut xs: list[T]` の
                    //   引数が `'T' is not a known type` になっていた・open_bugs.md #35）
                    let resolved = crate::template_subst::subst_type(ftype, &type_map);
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
/// ⚠ 注入するのは AST の複製で、**型引数で置き換え、ノードに新しい番号を振る**（`subst_stmt_renumbered`・open_bugs.md #35）。
///   `class I(H[int])` に入れる本体の `T` は `int`。型検査の注釈は番号で引くので、番号を共有すると、後に検査したクラスの
///   型が前のクラスの本体にも効く（単相化のコピーと同じ・タスク 2-13）。
/// 基底 trait のデフォルト実装を、クラスが定義していないものだけ注入する（自由関数版・タスク 2-4）。
pub(crate) fn inject_trait_default_methods(
    known_traits: &std::collections::HashMap<String, crate::parser::TraitInfo>,
    class_name: &str,
    bases_with_args: &[(String, Vec<String>)],
    body: &mut Vec<Stmt>,
    node_counter: &std::rc::Rc<std::cell::Cell<u32>>,
) -> Result<(), String> {
    // クラス自身が定義しているメソッド名（これらは override なので注入しない）。
    let own_methods: Vec<String> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    // メソッド名 → 供給元の trait 名（複数 trait からの衝突検出）。
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut to_add: Vec<Stmt> = Vec::new();
    for (base, args) in bases_with_args {
        let Some(info) = known_traits.get(base).cloned() else {
            continue;
        };
        let type_map = trait_type_map(&info, class_name, base, args)?;
        for m in &info.default_methods {
            let (Stmt::FnDef { name: mname, .. } | Stmt::GenDef { name: mname, .. }) = m else {
                continue;
            };
            // 総称の trait の `static mut` は、型引数ごとに別の変数（総称でない trait なら、継ぐクラスの全部で 1 つ・open_bugs.md #75）
            // ⚠ 型引数の綴りは trait と同じファイルのもの（別のモジュールの trait は継げない・open_bugs.md #38）
            let copy = || {
                let mut copy = crate::template_subst::subst_stmt_renumbered(m, &type_map, node_counter);
                crate::template_subst::mark_statics(&mut copy, args);
                copy
            };
            // trait の既定の実装は、上書きしても同名が 2 つの trait にあっても `Trait::name` の名前でも入れる（`obj::Trait.name()`
            // で呼ぶ・open_bugs.md #40・2026-12-13 の利用者の決定「①」）。trait のフィールドの `Trait::name` の鍵と同じ綴りで、
            // 生成コードの `obj::Trait.m()` も `Trait::m` のメソッドを呼ぶ。⚠ 名前に `::` を含むので、ソースから `obj.name` では引けない
            let mut qualified = copy();
            if let Stmt::FnDef { name: q, .. } | Stmt::GenDef { name: q, .. } = &mut qualified {
                *q = format!("{base}::{mname}");
            }
            to_add.push(qualified);
            if own_methods.contains(mname) {
                continue; // クラス側の定義が勝つ
            }
            // 同じ trait の中の同じ名前は多重定義（以前は「`Named` と `Named` の両方から継ぐ」エラーだった・open_bugs.md #183）
            if let Some(prev) = seen.get(mname).filter(|prev| *prev != base) {
                return Err(format!(
                    "StaticTypeError: class `{class_name}` inherits a default \
                     implementation of `{mname}` from both `{prev}` and `{base}`; \
                     override it in `{class_name}` to resolve the ambiguity"
                ));
            }
            seen.insert(mname.clone(), base.clone());
            to_add.push(copy());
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
            n == "__init__" && init_sig_matches(&all_required, params)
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
        dep: None,
    });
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
