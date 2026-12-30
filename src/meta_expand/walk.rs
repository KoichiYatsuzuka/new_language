// meta_expand/walk.rs — 文の列を前から順に歩き、メタ関数の定義・配置呼び出し・`@装飾子` を展開する。

use super::{apply, modules, monomorph, ordinary, render_trail, split, Context, Expander, Frame, Stage, Value, MAX_TRAIL, STEP_BUDGET};
use crate::ast::{CallArg, Expr, Stmt};
use crate::parser::classes;
use crate::token::Span;

/// クラス・trait の本体を展開した後に残った呼び出しの文（配置メタ関数でない呼び出し・`print(1)` など）をエラーにする
/// （open_bugs.md #29）。パーサはクラス本体の呼び出しの形を受けるだけで、メタ関数かはここで決まる。
///
/// ⚠ 先頭の文字列の文は docstring なのでエラーにしない（パーサの `parse_type_docstring` が本体の先頭にだけ置く・open_bugs.md #87）。
fn reject_leftover_body_calls(body: &[Stmt], type_name: &str) -> Result<(), String> {
    for (i, st) in body.iter().enumerate() {
        if i == 0 && matches!(st, Stmt::Expr(Expr::Str(..), ..)) {
            continue;
        }
        if let Stmt::Expr(e, ..) = st {
            let callee = match e {
                Expr::Call { func, .. } => match func.as_ref() {
                    Expr::Ident { name, .. } => name.clone(),
                    Expr::Attr { attr, .. } => attr.clone(),
                    _ => "..".to_string(),
                },
                _ => "..".to_string(),
            };
            return Err(format!(
                "MetaError: unexpected statement in the body of '{type_name}': `{callee}(..)` is not a placing metafunction \
                 (only a call to a metafunction declared with `meta` may be written as a statement in a class body)"
            ));
        }
    }
    Ok(())
}

/// 最上位の `const` を展開用インタプリタにも束縛する。値が展開時専用（メタ関数）で、AST から消すべきなら `true`。
fn bind_const(ex: &mut Expander, name: &str, init: &Expr) -> bool {
    // ⚠ `exec` には渡せない。最上位の文は VM 経由で走る決まりなので、
    //   `Stmt::Const` を `exec` へ渡すと `VmForceError` になる（実測）。
    //   ⇒ 初期化子だけ評価して、VM と同じ経路で束縛する。
    // ⚠⚠ **メタ関数に束縛した `const` は展開時専用**
    //   （タスク 4-8）。メタ関数は展開後の AST から消えるので、`const` を残すと
    //   実行時に**もう存在しない名前を読んで `NameError`** になる（実測）。
    //   ⇒ メタ関数の定義と同じく、実行時の AST から消す。
    //   ⚠ 展開時に関数値になるのはメタ関数由来だけ（D1: 普通の `fn` は展開用
    //     インタプリタに定義されない）なので、値の型で判定してよい。
    //   ⚠ `Code` に束縛した `const` は**消さない**。消すと実行時の失敗が `const` の
    //     名前の `NameError` になり、原因（純粋メタ関数を通常コードで呼んだ）が
    //     見えなくなる。残せば**メタ関数の名前で**落ち、3-8 の書き添えが付く。
    //     ⚠ 型検査（1-5）がこれを弾くのは展開しないエディタだけ。CLI では型検査より
    //     前にメタ関数が消えている（4-8 の時点の「型検査に弾かせる」はエラー・3-8 で訂正）。
    let mut expansion_only = false;
    match ex.interp.eval(init) {
        Ok(v) => {
            expansion_only = matches!(v, Value::Function(_) | Value::OverloadedFn(_));
            // ⚠ **今の枠に**束縛する（タスク 2-12）。モジュールの枠の中では、呼び出し側に
            //   同じ名前の `const` があっても隠して束縛する（各モジュールのメタ関数は
            //   自分のモジュールの値を読む）。
            ex.interp.meta_bind(name, v);
        }
        Err(e) => {
            // ⚠ 例外で失敗したときは実体がインタプリタに残っている。捨てておかないと、
            //   後の無関係な失敗の報告にこの例外が混ざる。
            if e == crate::interpreter::RAISE_SENTINEL {
                let _ = ex.interp.take_current_exception();
            }
            ex.runtime_names.insert(name.to_string());
        }
    }
    expansion_only
}

/// 出所の列 `here` に、`name` の呼び出し（位置 `span`）を積んだ列。
pub(super) fn push_frame(here: &std::rc::Rc<Vec<Frame>>, name: &str, span: &Span) -> std::rc::Rc<Vec<Frame>> {
    if here.len() >= MAX_TRAIL {
        // ⚠ 上限に達したら**伸ばさない**（そのまま使い回す）。複製が二次になるのを防ぐ。
        return std::rc::Rc::clone(here);
    }
    let mut frames = (**here).clone();
    frames.push(Frame { name: name.to_string(), span: span.clone() });
    std::rc::Rc::new(frames)
}

/// 配置メタ関数を呼び、`quote` した中身を文の列にして返す。
fn expand_placing_call(
    ex: &mut Expander,
    func: &Expr,
    args: &[CallArg],
    name: &str,
    ctx: Context,
) -> Result<Vec<Stmt>, String> {
    let vals = eval_args(ex, args, name)?;
    // ⚠ 呼び先は**式として評価する**。`greet` なら名前を引き、`m.greet`（タスク 2-12）
    //   なら名前空間から引く。同じ経路で両方が引ける。
    let callee = match ex.interp.eval(func) {
        Ok(v) => v,
        Err(e) => return Err(ex.describe_failure(e, Stage::Body(name))),
    };
    let code = ex.call_for_code(callee, name, vals)?;
    ex.place(&code, ctx)
}

/// クラスの本体を展開し、パーサが保留した仕上げ（自動 `__init__`・trait の既定の実装）を行う。`out`: クラスの前に置いた文。
fn expand_class_body(
    ex: &mut Expander,
    name: &str,
    bases: &[String],
    base_args: &[Vec<String>],
    body: Vec<Stmt>,
    here: &std::rc::Rc<Vec<Frame>>,
    out: &mut Vec<Stmt>,
) -> Result<Vec<Stmt>, String> {
    // ⚠⚠ 装飾子があったクラスは**パース時に仕上げを保留してある**
    //    （タスク 2-4。`parse_class_def` を参照）。展開でメンバーが確定した
    //    ここで自動 `__init__` 生成と trait デフォルト実装の注入を行う。
    //    保留していなければ二重に走らせない（顔ぶれは変わっていない）。
    // ⚠ 本体に書いた配置メタ関数の呼び出し（`Stmt::Expr`・open_bugs.md #29）もメンバーを足すので、パーサは
    //   仕上げを保留している（`parse_class_def`）。
    // ⚠ 展開で増えるメンバーを持つ trait を継ぐクラスも保留してある（open_bugs.md #60）。判定はパーサと同じ関数
    let deferred = classes::class_finalize_deferred(&ex.known_traits, bases, &body);
    let mut body = expand_stmts(ex, body, Context::TypeBody, std::rc::Rc::clone(here))?;
    reject_leftover_body_calls(&body, name)?;
    if deferred {
        ex.mono.templates.traits.refresh(bases, &mut ex.known_traits)?;
        let bases_with_args: Vec<(String, Vec<String>)> = bases
            .iter()
            .cloned()
            .zip(base_args.iter().cloned())
            .collect();
        classes::finalize_class_body(
            &ex.known_traits,
            name,
            &bases_with_args,
            &mut body,
            &ex.node_counter,
        )
        .map_err(|e| format!("MetaError: while finishing class '{name}': {e}"))?;
        out.extend(ex.mono.templates.traits.finished(name, 0, bases));
    }
    ex.reshaped = deferred && ex.has_metafns;
    Ok(body)
}

/// trait の本体を展開し、増えたメンバーを継ぐクラスの仕上げへ届ける。
fn expand_trait_body(
    ex: &mut Expander,
    name: &str,
    template_params: &[crate::ast::TemplateParam],
    dep: &Option<Box<crate::ast::DepSig>>,
    body: Vec<Stmt>,
    here: &std::rc::Rc<Vec<Frame>>,
) -> Result<Vec<Stmt>, String> {
    let deferred = classes::body_has_expansions(&body);
    let owner = ex.has_metafns.then(|| {
        let (name, template_params) = (name.to_string(), template_params.to_vec());
        std::rc::Rc::new(Stmt::TraitDef { src: None, name, template_params, body: as_written(&body), dep: dep.clone() })
    });
    let outer = std::mem::replace(&mut ex.owner, owner);
    let body = expand_stmts(ex, body, Context::TypeBody, std::rc::Rc::clone(here));
    ex.owner = outer;
    let body = body?;
    reject_leftover_body_calls(&body, name)?;
    // 展開で増えたメンバー（置いたメソッド・フィールド）を、この trait を継ぐクラスの仕上げへ届ける（open_bugs.md #60）。
    // パーサが本体から作った情報（`TraitInfo`）は展開の前の顔ぶれなので作り直す。継ぐクラスは仕上げを保留してあり、この後ろで
    // 展開するときに仕上げる（`class_finalize_deferred`）。⚠ 置いたメソッドの型注釈もパーサと同じ規則で確かめる
    // ⚠ モジュールの trait は、パーサの情報がここまで届かない（モジュールごとの別のパーサが読む）ので、いつも作る
    if deferred {
        classes::check_trait_method_annotations(&body)
            .map_err(|e| format!("MetaError: while finishing trait '{name}': {e}"))?;
        let absolute = crate::module_path::absolute_type(&ex.mono.templates.module, name);
        ex.mono.templates.traits.note_deferred(absolute);
    }
    if ex.has_metafns && (deferred || !ex.known_traits.contains_key(name)) {
        let info = classes::trait_info_from_body(template_params, &body, deferred);
        ex.known_traits.insert(name.to_string(), info);
    }
    ex.reshaped = deferred && ex.has_metafns;
    Ok(body)
}

/// 1 つの文の列を前から順に展開する。
pub(super) fn expand_stmts(
    ex: &mut Expander,
    stmts: Vec<Stmt>,
    ctx: Context,
    trail: std::rc::Rc<Vec<Frame>>,
) -> Result<Vec<Stmt>, String> {
    // ⚠ 置換で文が増えるので、**残りを持ち回る**形にする（`for` では書けない）。
    // ⚠ 文ごとに**出所**（どのメタ関数が置いたか）を連れて回る（タスク 3-3）。
    //   `Rc` なので、同じ出所を持つ文が何本増えても複製は起きない。
    let mut pending: std::collections::VecDeque<(Stmt, std::rc::Rc<Vec<Frame>>)> =
        stmts.into_iter().map(|s| (s, std::rc::Rc::clone(&trail))).collect();
    let mut out: Vec<Stmt> = Vec::new();
    let mut added = apply::AddedMembers::of(ex.owner.as_deref());

    while let Some((mut stmt, here)) = pending.pop_front() {
        ex.steps += 1;
        // ⚠ メタ関数が実行してよい命令数は**文ごと**に張り直す（D5・`META_OPS_BUDGET`）。
        ex.interp.meta_reset_budget();
        if ex.steps > STEP_BUDGET {
            let culprit = match &ex.last_expanded {
                Some(n) => format!("the last metafunction expanded was '{n}'"),
                None => "no metafunction was expanded, so the program itself is enormous".to_string(),
            };
            return Err(format!(
                "MetaError: expansion did not finish within {STEP_BUDGET} steps — \
                 a metafunction is probably placing a call to itself ({culprit})"
            ));
        }

        // `fn` と `class` の `@` を、メタ関数のものと実行時のものに分ける
        if ex.has_metafns {
            stmt = split::split(ex, stmt).map_err(|e| e + &render_trail(&here))?;
        }

        // ⚠⚠ **分岐の前に登録する。** `reflect(..)` はここから引く（タスク 4-0）。
        //   前から順に入れるので、メタ関数は自分より前の宣言しか見られない（§1.7）。
        //   ⚠ **自分自身は含めない**ようにここで入れる —— 登録してから展開すると、
        //     その宣言を装飾している最中の装飾子が「展開前の自分」を見てしまう。
        // ⚠⚠ **メタ関数の無いプログラムでは登録しない。** `reflect(..)` を評価する場面が無いのに、
        //   以前は全プログラムで最上位の宣言を**全部複製して**いた（4-0 で入った無駄・3-9）。
        let out_len_before = out.len();

        // ⚠⚠ **テンプレートの具体化はこの文より前に置く**（インライン単相化・タスク 2-8）。
        //   `reflect(Box[int])` や `Box[int](..)` を含む配置呼び出しは、展開の途中で具体化を参照する
        //   ので、文を処理する**前**に作っておく。置いたコードの中の具体化も、その文が
        //   ここへ来たときに拾われる（反復は要らない）。
        if ctx == Context::TopLevel {
            // ⚠ 具体化が終わらないとき（再帰的な具体化）は展開時エラー（タスク 2-9）。
            let before_inst = out.len();
            monomorph::prepare(&mut ex.mono, &mut stmt, &mut out)
                .map_err(|e| e + &render_trail(&here))?;
            // 置いた具体化も `reflect(Box[int])` で引けるようにする。
            if ex.has_metafns {
                for i in before_inst..out.len() {
                    register_decl(ex, &out[i]);
                }
            }
        }

        if ex.has_metafns {
            register_decl(ex, &stmt);
        }

        let (stmt, section) = apply::out_of_section(stmt);
        match stmt {
            // 定義は登録して AST から消す。
            Stmt::MetaFnDef { .. } => ex.define_metafn(&stmt)?,

            // `const` は**展開時にも値が確定している**（設計書 §1.7）。
            // ⇒ 展開器のインタプリタにも束縛して、メタ関数から読めるようにする。
            // ⚠ **AST からは消さない。** 実行時にも要る。
            // ⚠ 初期化子が実行時の値に依存していると評価できない（`const x = f()` など）。
            //   そのときは**黙って諦める**——その `const` が展開時に使えないだけで、
            //   プログラムとしては正しい。⇒ 読まれたときに 3-0 の診断が出るよう名前を控える。
            Stmt::Const(ref name, _, ref init, _) => {
                if !bind_const(ex, name, init) {
                    out.push(stmt);
                }
            }

            // 配置メタ関数の呼び出し文 → `quote` した中身で置き換える。
            Stmt::Expr(Expr::Call { ref func, ref args, ref span, .. }, ..)
                if placing_call_name(ex, func).is_some() =>
            {
                let name = placing_call_name(ex, func).expect("checked by the guard");
                // ⚠ 出所を積んでから呼ぶ。失敗の報告にこの列を添える（タスク 3-3）。
                let frames = push_frame(&here, &name, span);
                let mut placed =
                    expand_placing_call(ex, func, args, &name, ctx).map_err(|e| e + &render_trail(&frames))?;
                apply::into_section(&mut placed, section.as_ref());
                // ⚠ **置いたものを先に歩く**。置いたコードがさらにメタ関数を呼ぶことはある。
                for s in placed.into_iter().rev() {
                    pending.push_front((s, std::rc::Rc::clone(&frames)));
                }
            }

            // `@装飾子` 付きの宣言 → 装飾子が返した中身で置き換える。
            Stmt::MetaDecorated { decorators, spans, target, section: _ } => {
                let placed = if ctx == Context::TypeBody {
                    added.decorated(ex, decorators, spans, *target, &here)?
                } else {
                    // ⚠ 位置は `@` のもの（`Expr::Ident` は `Span` を持たないので AST 側に控えてある・3-9）。
                    apply::apply_decorators(ex, decorators, spans, *target, ctx, &here)?
                };
                for s in placed.into_iter().rev() {
                    pending.push_front((s, std::rc::Rc::clone(&here)));
                }
            }

            // `import` した `.ar` モジュール（タスク 2-12）。初めてなら展開し、結果を束縛する。
            // ⚠ メタ関数の構文を含まないモジュール（Python の翻訳など）は触らない。
            Stmt::Import { lang, module, source_module, alias, body, origin, bind }
                if ex.has_metafns && ordinary::mentions_meta(&body) =>
            {
                let m = modules::expand_module(ex, &lang, &module, body)?;
                // ⚠ 束縛名は AST の `bind`（CPython 準拠・`import a.b` は `a`）。束縛されるのが
                //   このモジュールそのもののときだけ、メタ関数の名前空間を束縛する
                //   （パッケージ `a` の束縛は、そのパッケージを読み込んだ文が担う）。
                if let Some(b) = bind.as_ref().filter(|b| b.module == module) {
                    modules::bind_import(ex, &b.name, &module, &m);
                }
                out.push(Stmt::Import { lang, module, source_module, alias, body: m.body.clone(), origin, bind });
            }
            Stmt::FromImport { lang, module, source_module, names, body, origin }
                if ex.has_metafns && ordinary::mentions_meta(&body) =>
            {
                let m = modules::expand_module(ex, &lang, &module, body)?;
                modules::bind_from_import(ex, &names, &m);
                // ⚠⚠ **メタ関数の名前は実行時の import から外す**（`const` の別名と同じ・4-8）。
                //   メタ関数は展開後のモジュールに無いので、残すと実行時に
                //   `ImportError: cannot import name 'greet'` になる（実測）。
                //   ⚠ 全部外れて空になっても文は残す —— モジュールの本体を走らせる入口として要る。
                let names: Vec<(String, Option<String>)> =
                    names.into_iter().filter(|(orig, _)| !m.metafns.contains_key(orig)).collect();
                out.push(Stmt::FromImport { lang, module, source_module, names, body: m.body.clone(), origin });
            }

            // クラス／トレイト本体もその場で展開する（メンバーの装飾子がここで消える）。
            class @ Stmt::ClassDef { .. } => {
                let class = expand_class(ex, class, &here, &mut out)?;
                out.push(class);
            }
            Stmt::TraitDef { src, name, template_params, body, dep } => {
                let body = expand_trait_body(ex, &name, &template_params, &dep, body, &here)?;
                out.push(Stmt::TraitDef { src: src.clone(), name, template_params, body, dep });
            }

            // それ以外はそのまま。
            // ⚠⚠ **関数本体・ブロックの中へは降りない**（§1.1・2026-09-25 確定）。
            //   メタ関数でない関数の中ではメタ関数を呼べない。残っていたら展開の最後に
            //   `ordinary::check` が弾く（タスク 2-11）。
            other => out.push(other),
        }
        register_reshaped(ex, &out, ctx);

        if ctx == Context::TopLevel {
            out.splice(out_len_before..out_len_before, ex.home_imports.take());
        }

        // テンプレートとクラスの宣言を覚える。テンプレートの宣言より前に書かれていた具体化は
        // ここで作り、宣言の後ろに置く（タスク 2-14）。
        if ctx == Context::TopLevel {
            let before_pending = out.len();
            monomorph::note_decls(&mut ex.mono, &mut out, out_len_before)
                .map_err(|e| e + &render_trail(&here))?;
            if ex.has_metafns {
                for i in before_pending..out.len() {
                    register_decl(ex, &out[i]);
                }
            }
        }

        // ⚠ 展開時型推論の前提（タスク 4-4）。**最上位で出した文だけ**を足す。
        //   クラス本体の中の文はそのクラスの文に含まれて届くので二重に足さない。
        if ex.has_metafns && ctx == Context::TopLevel && trail.is_empty() {
            let handle = ex.interp.meta_prefix_handle();
            let mut prefix = handle.borrow_mut();
            for st in &out[out_len_before..] {
                prefix.push(st.clone());
            }
        }
    }
    Ok(out)
}

/// 展開時に見える宣言として登録する（タスク 4-0）。
///
/// ⚠⚠ **メタ情報の対象にならない種類も入れる**（タスク 3-9）。`reflect(..)` が引けなかったときに
/// 「まだ宣言されていない」と「宣言はあるがメタ情報を持たない種類」を言い分けるため
/// （`Interpreter::meta_lookup_error`）。以前は対象の種類だけを入れていたので、
/// `reflect(メタ関数名)` が**「前に何も宣言されていない」と誤報された**（実測）。
/// 値を作るかどうかは `MetaValue::kind_of` が引くときに決める。
/// ⚠ `@装飾子` に包まれた宣言は**中身**を登録する（包みには名前が無い）。
fn register_decl(ex: &mut Expander, stmt: &Stmt) {
    use crate::interpreter::value::MetaDecl;
    let inner = match stmt {
        Stmt::MetaDecorated { target, .. } => &**target,
        other => other,
    };
    // ⚠ 名前を作らない文（式文・制御構文…）は何もしない。**複製の前に**確かめる。
    let mut names: Vec<String> = Vec::new();
    crate::decl_names::each_declared_name(inner, &mut |name, _, _| names.push(name.to_string()));
    if names.is_empty() {
        return;
    }
    let entry = if crate::interpreter::value::MetaValue::kind_of(inner).is_some() {
        MetaDecl::Decl(std::rc::Rc::new(inner.clone()))
    } else {
        // ⚠⚠ メタ情報を持たない種類は**複製しない**（`import` の本体はモジュール丸ごと）。
        MetaDecl::Opaque(non_meta_kind(inner))
    };
    for name in names {
        ex.interp.add_meta_decl(name, entry.clone());
    }
}

/// 今出した文が、展開でメンバーの変わったクラスか trait なら、展開した後の形で登録し直す（[`Expander::reshaped`]）。
fn register_reshaped(ex: &mut Expander, out: &[Stmt], ctx: Context) {
    if !std::mem::take(&mut ex.reshaped) || ctx != Context::TopLevel {
        return;
    }
    if let Some(decl) = out.last() {
        register_decl(ex, decl);
    }
}

/// `reflect(..)` を当てられない宣言の呼び名（タスク 3-9）。
///
/// ⚠ **何を取り違えたのかまで言う。** 「使えません」だけだと、名前を間違えたのか
/// 対象の種類を間違えたのかが分からない。
/// ⚠ 末尾の `_` は呼び名を持たない残りを受ける（メタ情報を持つ種類はここへ来ない）。
///   ここは walker ではなく**文面を選ぶだけ**なので、網羅を強制する意味が無い。
fn non_meta_kind(decl: &Stmt) -> &'static str {
    match decl {
        Stmt::MetaFnDef { is_placing: true, .. } => "a placing metafunction",
        Stmt::MetaFnDef { is_placing: false, .. } => "a pure metafunction",
        Stmt::ProtocolDef { .. } => "a protocol",
        Stmt::Import { .. } | Stmt::FromImport { .. } => "an imported name",
        Stmt::LetTuple { .. } => "a name bound by tuple unpacking",
        _ => "a declaration of a kind that has no meta information",
    }
}

/// 呼び出し式が「登録済みの**配置**メタ関数」ならその名前を返す。
///
/// ⚠ `m.greet()`（`import` したモジュールのメタ関数・タスク 2-12）も配置呼び出し。
///   返す名前は `"m.greet"`（診断用の呼び名）。
pub(super) fn placing_call_name(ex: &Expander, func: &Expr) -> Option<String> {
    match func {
        Expr::Ident { name, .. } => match ex.metafns.get(name) {
            Some(true) => Some(name.clone()),
            _ => None,
        },
        Expr::Attr { object, attr, .. } => match &**object {
            Expr::Ident { name: m, .. } => match ex.modules.get(m).and_then(|f| f.get(attr)) {
                Some(true) => Some(format!("{m}.{attr}")),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// クラスの宣言 1 つを、本体ごと展開する。`out` は前に出した文（具体化をここへ足す）。
fn expand_class(ex: &mut Expander, class: Stmt, here: &std::rc::Rc<Vec<Frame>>, out: &mut Vec<Stmt>) -> Result<Stmt, String> {
    let Stmt::ClassDef { src, name, template_params, bases, base_args, body, decorators, dep } = class else {
        return Ok(class);
    };
    let owner = ex.has_metafns.then(|| {
        std::rc::Rc::new(Stmt::ClassDef {
            src: None,
            name: name.clone(),
            template_params: template_params.clone(),
            bases: bases.clone(),
            base_args: base_args.clone(),
            body: as_written(&body),
            decorators: Vec::new(),
            dep: dep.clone(),
        })
    });
    let outer = std::mem::replace(&mut ex.owner, owner);
    let body = expand_class_body(ex, &name, &bases, &base_args, body, here, out);
    ex.owner = outer;
    Ok(Stmt::ClassDef { src, name, template_params, bases, base_args, body: body?, decorators, dep })
}

/// 本体を展開する宣言の、`Expander::owner` に置く本体。展開するメンバーが無ければ、読まれないので空にする。
fn as_written(body: &[Stmt]) -> Vec<Stmt> {
    if classes::body_has_expansions(body) { body.to_vec() } else { Vec::new() }
}

/// 実引数（位置と `名前=値`）を展開時に評価する。`callee`: 診断に出す呼び先の名前。
///
/// ⚠ 展開時に確定しないもの（実行時の変数など）はここで失敗する。
/// 「何が確定するか」の診断は 3-0（§1.8）。
pub(super) fn eval_args(
    ex: &mut Expander,
    args: &[CallArg],
    callee: &str,
) -> Result<Vec<(Option<String>, Value)>, String> {
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        let (name, e) = match a {
            CallArg::Positional(e) => (None, e),
            CallArg::Keyword { name, value } => (Some(name.clone()), value),
            _ => return Err("MetaError: metafunction calls take positional and named arguments only (no `*` / `**` / `...`)".to_string()),
        };
        match ex.interp.eval(e) {
            Ok(v) => out.push((name, v)),
            Err(err) => return Err(ex.describe_failure(err, Stage::Args(callee))),
        }
    }
    Ok(out)
}
