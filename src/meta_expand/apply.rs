// meta_expand/apply.rs — `!装飾子` の適用（docs/grammar/14_metafunctions.md 7 節）。
//
// 縦に並べた装飾子は**順次適用**: 内側（下）から 1 つずつ、前の結果に適用する。1 行の `![a, b]`（装飾子の式がリスト）は**同時適用**: 全部を同じ宣言に
// 適用し、結果を合わせる（`merge.rs`）。

use super::{merge, render_trail, signature, split, walk, Context, Expander, Frame, ShRc, Stage, Value, MAX_TRAIL};
use crate::ast::{member_access_mut, Accessibility, put_in_section, CodeLine, Expr, SeqEntry, Stmt};
use crate::interpreter::value::{meta_method, MetaValue};
use crate::token::Span;

/// `!装飾子` を適用して、置き換える文の列を返す（設計書 §1.6）。
///
/// ⚠ **内側から**適用する（§1.6）。宣言に一番近い装飾子＝リストの**末尾**が先。
pub(super) fn apply_decorators(
    ex: &mut Expander,
    decorators: Vec<Expr>,
    spans: Vec<Span>,
    mut target: Stmt,
    ctx: Context,
    trail: &std::rc::Rc<Vec<Frame>>,
) -> Result<Vec<Stmt>, String> {
    let name = MetaValue::name_of(&target);
    // クラスの本体なら、置いたメンバーは全部、元の宣言の区切り（`private:` など）に入る（open_bugs.md #3・2026-12-28。例外を設けないのは
    // 利用者の決定・metafn_env_plan.md D-6）。⚠ 置いたコードには区切りを書けないので、読み直したままだと public になる。
    let access = member_access_mut(&mut target).cloned();
    let mut current = vec![target];
    // ⚠ 位置が欠けていても装飾子は落とさない（`zip` だと短い方で黙って切れる）。
    let spans = spans.into_iter().map(Some).chain(std::iter::repeat(None));
    for (deco, span) in decorators.into_iter().zip(spans).collect::<Vec<_>>().into_iter().rev() {
        let label = decorator_label(&deco);
        // ⚠⚠ この装飾子の**出所**を先に積む（タスク 3-9）。以降の失敗はすべてこれを添える。
        //   以前は位置を持っておらず、装飾子の失敗が**どの宣言のものか分からなかった**（実測）。
        let mut frames = (**trail).clone();
        if frames.len() < MAX_TRAIL {
            frames.push(Frame { name: format!("!{label}"), span: span.unwrap_or_else(Span::unknown) });
        }
        let mut one = || -> Result<(), String> {
            let at = declaration_in(&current, name.as_deref())
                .map_err(|why| format!("MetaError: decorator '!{label}' cannot be applied — {why}"))?;
            // 内側の装飾子が置いたコードにも、メタ関数の装飾子が書いてあることがある
            current[at] = split::split(ex, current[at].clone())?;
            let mut placed = match &deco {
                Expr::List(items, _) => run_together(ex, items, &label, &current[at], ctx)?,
                _ => match run(ex, &deco, &label, &current[at])? {
                    Outcome::Code(code) => ex.place(&code, ctx)?,
                    Outcome::Added(st) => vec![current[at].clone(), *st],
                },
            };
            if let Some(why) = signature::cannot_stand_for(&current[at], &placed) {
                return Err(format!("MetaError: decorator '!{label}' changes the signature: {why}"));
            }
            if let Some(access) = &access {
                placed.iter_mut().for_each(|st| put_in_section(st, access));
            }
            current.splice(at..=at, placed);
            Ok(())
        };
        one().map_err(|e| e + &render_trail(&frames))?;
    }
    Ok(current)
}

/// 同時適用: 装飾子 `decorators` を全部、同じ宣言 `target` に適用し、結果を合わせた文の列。
fn run_together(ex: &mut Expander, decorators: &[SeqEntry], shown: &str, target: &Stmt, ctx: Context) -> Result<Vec<Stmt>, String> {
    let refused = |why: String| format!("MetaError: '!{shown}' cannot be applied together: {why}; write them on separate lines to apply one after another");
    let (mut codes, mut builtin) = (Vec::new(), Vec::new());
    let labels: Vec<String> = decorators.iter().map(|d| decorator_label(d.expr())).collect();
    for (i, deco) in decorators.iter().map(SeqEntry::expr).enumerate() {
        let label = labels[i].clone();
        // 同じ呼び名のものが 2 つあれば、何番目かも言う
        let twice = labels.iter().filter(|l| **l == label).count() > 1;
        let shown = if twice { format!("`!{label}` (item {})", i + 1) } else { format!("`!{label}`") };
        match run(ex, deco, &label, target)? {
            Outcome::Code(code) => {
                let read = |chunk| Ok(ex.place(chunk, ctx)?.iter().filter_map(declared).collect());
                let names = merge::split(&code, 0).into_iter().map(read).collect::<Result<_, String>>();
                let names = names.map_err(|e| format!("{e} (in the code of '!{label}')"))?;
                codes.push(merge::Placed { label: shown, code: code.to_vec(), names });
            }
            Outcome::Added(st) => builtin.push((shown, *st)),
        }
    }
    // 変数の束縛は元のコードを持たない。同じ名前の束縛は全部「変えたもの」になる
    let base = match target {
        Stmt::Let(..) | Stmt::Mut(..) | Stmt::Const(..) | Stmt::Static(..) => Vec::new(),
        _ => match meta_value_for(ex, target) {
            Some(Value::Meta(m)) => match meta_method(&m, "code", &[]) {
                Some(Ok(Value::Code(lines))) => lines.to_vec(),
                Some(Err(why)) => return Err(refused(why)),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        },
    };
    let name = declared(target).unwrap_or_default();
    let mut placed = match codes.is_empty() {
        true => vec![target.clone()],
        false => ex.place(&merge::merge(&base, &name, &codes).map_err(refused)?, ctx)?,
    };
    for (label, st) in builtin {
        if let Some(n) = declared(&st).filter(|n| placed.iter().any(|p| declared(p).as_ref() == Some(n))) {
            return Err(refused(format!("{label} adds '{n}', and another decorator adds it too")));
        }
        placed.push(st);
    }
    Ok(placed)
}

/// 文が宣言する名前（`!装飾子` の付いたものは中を見る）。
fn declared(st: &Stmt) -> Option<String> {
    match st {
        Stmt::MetaDecorated { target, .. } => declared(target),
        _ => MetaValue::name_of(st),
    }
}

/// 内側の装飾子が置いた文の列 `placed` のうち、外側の装飾子を適用する宣言の位置（metafn_env_plan.md 5-2）。文が 1 つならそれ（改名した宣言でもよい）、
/// 2 つ以上なら元と同じ名前 `name` の宣言。決まらなければその理由。
fn declaration_in(placed: &[Stmt], name: Option<&str>) -> Result<usize, String> {
    if placed.len() == 1 {
        return Ok(0);
    }
    let shown = name.unwrap_or("?");
    let mut same = (0..placed.len()).filter(|&i| MetaValue::name_of(&placed[i]).as_deref() == name);
    match (same.next(), same.count()) {
        (Some(at), 0) => Ok(at),
        (None, _) if placed.is_empty() => Err("the inner decorator placed nothing, so there is no declaration to decorate".to_string()),
        (None, _) => Err(format!("the inner decorator placed {} statements, and none of them declares '{shown}'", placed.len())),
        (Some(_), more) => Err(format!("the inner decorator placed {} declarations of '{shown}', and a decorator takes one", more + 1)),
    }
}

/// 区切り（`private:` など）の中に書いた配置メタ関数の呼び出しを、包み（`Stmt::MetaDecorated` の `section`）から出す。
pub(super) fn out_of_section(stmt: Stmt) -> (Stmt, Option<Accessibility>) {
    match stmt {
        Stmt::MetaDecorated { target, section: Some(access), .. } => (*target, Some(access)),
        other => (other, None),
    }
}

/// 呼び出しが足したメンバーを、呼び出しを書いた区切りに入れる（open_bugs.md #6・2026-12-29）。
pub(super) fn into_section(placed: &mut [Stmt], section: Option<&Accessibility>) {
    if let Some(access) = section {
        placed.iter_mut().for_each(|st| put_in_section(st, access));
    }
}

/// クラス・trait の本体 1 つで、メンバーの `!装飾子` が足したメンバーの名前。
///
/// メンバーごとの装飾子は、どれも書いたままのクラスに足す（`![a, b]` と同じ）。違うメンバーの装飾子が同じ名前を足せばエラーにする: 黙って通すと、
/// 引数の型だけで呼び先が分かれる多重定義になる（metafn_env_plan.md D-4・D-13）。
pub(super) struct AddedMembers {
    owner: String,
    /// 名前と、足したもの（`` `!delegate` on 'engine' ``）
    names: Vec<(String, String)>,
}

impl AddedMembers {
    pub(super) fn of(owner: Option<&Stmt>) -> Self {
        AddedMembers { owner: owner.and_then(MetaValue::name_of).unwrap_or_default(), names: Vec::new() }
    }

    /// 装飾子付きのメンバー `target` を展開し、足した名前を確かめる。
    pub(super) fn decorated(
        &mut self,
        ex: &mut Expander,
        decorators: Vec<Expr>,
        spans: Vec<Span>,
        target: Stmt,
        trail: &std::rc::Rc<Vec<Frame>>,
    ) -> Result<Vec<Stmt>, String> {
        let member = MetaValue::name_of(&target).unwrap_or_default();
        let label = decorators.iter().map(|d| format!("`!{}`", decorator_label(d))).collect::<Vec<_>>().join(" / ");
        // ⚠ 位置は `!` のもの（`Expr::Ident` は `Span` を持たないので AST 側に控えてある・3-9）。
        let at = spans.first().cloned().unwrap_or_else(Span::unknown);
        let placed = apply_decorators(ex, decorators, spans, target, Context::TypeBody, trail)?;
        self.note(&placed, &member, &label).map_err(|e| {
            e + &render_trail(&walk::push_frame(trail, &format!("{} on {member}", label.replace('`', "")), &at))
        })?;
        Ok(placed)
    }

    /// メンバー `member` の装飾子 `label` が置いた文を控える。
    fn note(&mut self, placed: &[Stmt], member: &str, label: &str) -> Result<(), String> {
        let by = format!("{label} on '{member}'");
        for name in placed.iter().filter_map(declared).filter(|n| n != member) {
            if let Some((_, other)) = self.names.iter().find(|(n, other)| *n == name && *other != by) {
                return Err(format!("MetaError: {other} and {by} both add '{name}' to '{}'", self.owner));
            }
            self.names.push((name, by.clone()));
        }
        Ok(())
    }
}

/// 装飾子 1 つを適用した結果。
enum Outcome {
    /// `quote` した中身。元の宣言と置き換わる
    Code(ShRc<Vec<CodeLine>>),
    /// 組み込みの装飾子（[`CHECKED`]）: 元の宣言は変えず、この文を後に足す
    Added(Box<Stmt>),
}

/// 装飾子 `deco` を宣言 `target` に適用する。
///
/// ⚠⚠ 装飾子は**式**（設計書 §1.6「装飾子にはクロージャも書ける」・タスク 4-8）。
///   - `!name`          … 名前で登録されたメタ関数
///   - `!alias`         … `const` に束縛したメタ関数（3-6 で展開時に評価される）
///   - `!deco(x=1)`     … `deco` が配置メタ関数（か、それに束縛した `const`）なら、対象を 1 つ目の引数に、書いた引数をその後に渡す
///   - `!repeat(3)`     … **装飾子ファクトリ**（配置メタ関数でないもの）。`repeat(3)` を評価して返ってきたクロージャを対象に適用する（Python の `@deco(args)` と同じ形）
///
///   ⚠ ファクトリが返したクロージャの中の `quote` は**そのクロージャを抜ける**。ファクトリは既に返っているので、それ以外の意味は取りようがない。
///     §1.3 の未決（外側のメタ関数の実行中に呼ばれた補助クロージャの `quote`）とは別の場合。
fn run(ex: &mut Expander, deco: &Expr, label: &str, target: &Stmt) -> Result<Outcome, String> {
    let (deco, given) = match deco {
        Expr::Call { func, args, .. } if !matches!(**func, Expr::Call { .. }) && split::role_of(ex, func) == split::Role::Meta => {
            (&**func, Some(walk::eval_args(ex, args, label)?))
        }
        _ => (deco, None),
    };
    let callee = match deco {
        Expr::Ident { name: n, .. } if ex.metafns.contains_key(n) => ex.interp.vm_load_name(n),
        // ⚠ 名前が引けないのは「前に宣言されていない」（§1.7）。下で言う。
        Expr::Ident { .. } => ex.interp.eval(deco).ok(),
        // ⚠⚠ 式（`!repeat(3)` など）の評価の失敗は**握り潰さない**（タスク 3-8）。
        //   以前は `.ok()` で捨てていたので、ファクトリの実引数の `1 // 0` が
        //   「前に宣言されていない」という無関係な診断になった（実測）。
        _ => match ex.interp.eval(deco) {
            Ok(v) => Some(v),
            Err(e) => return Err(ex.describe_failure(e, Stage::Decorator(label))),
        },
    };
    let builtin = matches!(deco, Expr::Ident { name, .. } if name == CHECKED) && callee.is_none() && !ex.declared.contains_key(CHECKED);
    if builtin && given.is_some() {
        return Err(format!("MetaError: the built-in decorator '!{CHECKED}' takes no arguments"));
    }
    if builtin {
        let added = checked_version(ex, target).map_err(|why| format!("MetaError: decorator '!{label}' cannot be applied: {why}"))?;
        return Ok(Outcome::Added(Box::new(added)));
    }
    let Some(callee) = callee else {
        return Err(format!("MetaError: decorator '!{label}' is not a metafunction declared before this point"));
    };
    if !is_callable(&callee) {
        return Err(format!(
            "MetaError: decorator '!{label}' did not produce something callable \
             (got '{}'); a decorator must be a metafunction, or an expression that \
             returns one",
            ex.interp.type_name(&callee)
        ));
    }
    // ⚠ 装飾子には**メタ情報**を渡す（タスク 4-0）。`parse_ar` の `Namespace` 木ではない。
    //   名前が無い宣言（`pass` など）は対象外なので、そこは弾かれている。
    let arg = meta_value_for(ex, target).ok_or_else(|| {
        format!(
            "MetaError: decorator '!{label}' cannot be applied to this declaration \
             (meta information exists for classes, traits, enums, functions, fields \
             and variable bindings)"
        )
    })?;
    let args = std::iter::once((None, arg)).chain(given.into_iter().flatten()).collect();
    ex.call_for_code(callee, label, args).map(Outcome::Code)
}

/// 宣言そのものからメタ情報の値を作る（タスク 4-0）。
///
/// ⚠ 装飾子の第一引数に使う。`^名前` と違って**表を引かない**（対象はもう手元にある）。
fn meta_value_for(ex: &Expander, decl: &Stmt) -> Option<Value> {
    // ⚠ `decl_names` ではなく `name_of`。フィールドは `decl_names` が報告しない
    //   （スコープの名前ではないため）ので、混ぜると名前が空になる。
    let name = MetaValue::name_of(decl)?;
    // ⚠ 装飾される宣言は**まだ展開済みの文に入っていない**（これから置き換える）。
    //   ⇒ 推論の前提に足して推論させる（タスク 4-4）。
    ex.interp.make_meta_value(&name, std::rc::Rc::new(decl.clone()), true, ex.owner.clone(), None)
}

/// 組み込みの装飾子 `!checked`（dependent_types_plan.md の D-14）。条件を実行時に確かめる版 `<名前>_checked` を、元の関数の後に足す。
///
/// ⚠ Arrow の前口上（[`PRELUDE`]）ではなくここで作る。既定値や型引数まで写すので、元の宣言の構文木が要る。
pub(super) const CHECKED: &str = "checked";

/// `!checked` が足す関数。作れないなら、その理由。
fn checked_version(ex: &Expander, decl: &Stmt) -> Result<Stmt, String> {
    let made = ex.interp.meta_scene(ex.owner.as_deref(), None, |scene| crate::type_check::refine::checked::checked_fn(scene, decl))?;
    // 写した既定値が元の式と番号を分け合わないように、ファイルの番号を振り直す（設計書 §0.3）
    Ok(crate::template_subst::subst_stmt_renumbered(&made, &std::collections::HashMap::new(), &ex.node_counter))
}

/// 装飾子式の呼び名（診断用・タスク 4-8）。`!repeat(3)` なら `repeat(...)`。
pub(super) fn decorator_label(deco: &Expr) -> String {
    match deco {
        Expr::List(items, _) => format!("[{}]", items.iter().map(|e| decorator_label(e.expr())).collect::<Vec<_>>().join(", ")),
        Expr::Ident { name, .. } => name.clone(),
        Expr::Call { func, .. } => format!("{}(...)", decorator_label(func)),
        Expr::Attr { object, attr, .. } => format!("{}.{attr}", decorator_label(object)),
        _ => "<expression>".to_string(),
    }
}

/// 呼べる値か（装飾子として適用できるか）。
///
/// ⚠ メタ関数も、ファクトリが返したクロージャも、展開用インタプリタの中では
/// ただの関数値（`Value::Function`）。
fn is_callable(v: &Value) -> bool {
    matches!(v, Value::Function(_) | Value::OverloadedFn(_))
}
