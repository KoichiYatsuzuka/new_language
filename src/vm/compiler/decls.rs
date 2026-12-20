// vm/compiler/decls.rs — **slot 採番**と、そのための AST 走査。
//
// ⚠⚠ **採番はリゾルバと同順・同数**（`push_base` される名前は `slots` に入れなくても
// 必ず 1 slot 消費する）。ずれると `LoadLocal` が範囲外を読む。
// ⚠ **`compile_stmt` に文種別を足したら必ず `collect_nested_decls` も見る**（#27-c で 2 回踏んだ）。


use std::collections::{HashMap, HashSet};

use crate::ast::{
    Expr, Stmt,
};


/// 本体の**入れ子 `fn` が自由変数として参照する名前**をすべて集める（#27-d 段階 2b）。
///
/// この中で「自分の**可変**ローカル」に当たるものは、ツリーウォークだと `capture_env` が
/// `Var::Mutable` → `Var::Cell` へ昇格して**外側と `Rc<RefCell<Value>>` を共有**する。
/// VM でも slot ではなくセルに置かないと、クロージャ内の書き込みが外側へ返らない。
///
/// ⚠ **入れ子の入れ子まで拾える**（`collect_referenced_names` が `Stmt::FnDef` の本体へ
/// 降りるので、内側の `fn` の自由変数も中間の `fn` の参照に含まれる）。
pub(super) fn nested_fn_free_names(body: &[Stmt]) -> HashSet<String> {
    pub(super) fn walk(stmts: &[Stmt], out: &mut HashSet<String>) {
        for s in stmts {
            // `gen` の既定値の式が読む名前（`GenBody` は仮引数を持たない・#14）
            if let Stmt::GenDef { params, .. } = s {
                out.extend(crate::interpreter::fn_free_names(params, &[]));
            }
            // 文の直下の構造は 1 箇所（#84）。⚠ **`_ => {}` を書かない** — `StmtPart` に
            // 種類が増えるとここが止まり、「この walker ではどう扱うか」を決めさせられる。
            crate::stmt_walk::each_subpart(s, &mut |part| {
                use crate::stmt_walk::StmtPart as P;
                match part {
                    // 入れ子 `fn` 本体へは**降りない**（その中の `fn` の自由変数は
                    // `collect_referenced_names` が `Stmt::FnDef` の本体へ降りるので
                    // 下の `referenced` に含まれる）。
                    P::FnBody { params, body } => {
                        // ⚠ 自由変数は [`crate::interpreter::fn_free_names`] 1 箇所（B7）。既定値の式が読む名前も（#14）
                        out.extend(crate::interpreter::fn_free_names(params, body));
                    }
                    // 制御フローの中に置かれた `fn` も拾う（同じフレーム）。
                    P::Control(b) => walk(b, out),
                    // 入れ子 `gen` も `fn` と**同じく拾う**（bug_fix.md B13 段階 E）。
                    // ⚠ 以前は「`decl-prepass:GenDef` で必ず bail するので到達しない」として
                    //   空にしてあり、「拾うなら `gen` の VM 対応と同時にやれ」と書いてあった。
                    //   その VM 対応を入れたのでここも埋める。埋めないと**可変キャプチャを持つ
                    //   入れ子 `gen` を含む関数が bail したまま**になる（実測）。
                    // ⚠ `GenBody` に params は無いので自前名は本体だけから拾う。
                    P::GenBody(body) => {
                        let own = crate::interpreter::fn_own_names(&[], body);
                        let mut referenced: HashSet<String> = HashSet::new();
                        crate::interpreter::collect_referenced_names(body, &mut referenced);
                        out.extend(referenced.into_iter().filter(|n| !own.contains(n)));
                    }
                    // 別スコープの定義集合。クロージャのキャプチャ対象ではない。
                    P::TypeBody(_) | P::ProtocolBody(_) => {}
                    // 別モジュールの本体。
                    P::ModuleBody(_) => {}
                    // async 本体は送出時にディープクローンされ別チャンクになる。
                    P::AsyncBody(_) => {}
                    // 式の中のブロック式（`for` / `while` / `if` / `match` / `block` の式）の本体に置かれた `fn` も拾う（同じフレーム・
                    // open_bugs.md #83）。⚠ 以前は拾わず、`let ys = for .. -> list[int]:` の本体の `mut c` を本体の `fn` が
                    //   捕まえると、セルにならずに `VmForceError` だった（文の `for` なら動いた）。セルが増えるのはこの形だけ
                    //   （ほかの関数の命令列は変わらない）。
                    P::Expr(e) => walk_expr(e, out),
                    // パターンの中のブロック式の宣言は枠を取らない（`collect_expr_decls` が降りない）ので、拾っても使われない。
                    P::MatchPattern(_) => {}
                    // 束縛。自由変数とは逆向きの問い。
                    P::ForTarget(_) | P::ExceptAlias(_) => {}
                    // 既存の名前への代入。宣言でも自由変数解析の入力でもない
                    // （参照側は `collect_referenced_names` が別に拾う）。
                    P::TargetName(_) => {}
                }
            });
        }
    }
    /// 式の中のブロック式の本体を [`walk`] で辿る（文の本体と同じフレーム）。
    fn walk_expr(e: &Expr, out: &mut HashSet<String>) {
        // ⚠ **`_ => {}` を書かない**（`SubPart` に種類が増えたらここで決める）。
        crate::expr_walk::each_subpart(e, &mut |part| {
            use crate::expr_walk::SubPart as P;
            match part {
                P::Plain(x) | P::Control(x) => walk_expr(x, out),
                P::Body(b) => walk(b, out),
                // 束縛（自由変数とは逆向きの問い）
                P::ForTarget(_) => {}
                // 上の `StmtPart::MatchPattern` と同じ理由で降りない
                P::MatchPattern(_) => {}
            }
        });
    }
    let mut out = HashSet::new();
    walk(body, &mut out);
    out
}

/// slot テーブルへ1つ宣言を追加する（既出名・`_` はスキップ）。
///
/// ⚠ `ty` は `Option<&String>`（#59）。[`crate::decl_names::each_declared_name`] が
/// この形で型注釈を渡すので、変換を挟まずそのまま流せるようにしてある。
pub(super) fn add_decl(
    name: &str,
    ty: Option<&String>,
    mutable: bool,
    slots: &mut HashMap<String, u16>,
    slot_mut: &mut Vec<bool>,
    slot_type: &mut Vec<Option<String>>,
    n: &mut u16,
) -> Option<()> {
    if name == "_" {
        return Some(());
    }
    match slots.get(name) {
        // 同じ名前の 2 つ目の宣言（兄弟のブロックの `let a` と `mut a`）は同じ slot。どれかが `mut` なら可変とみなす
        // （known_bugs.md #58）。⚠ 以前は先の宣言だけを見ていたので、`let a` の後の兄弟のブロックの `mut a` から
        // `let b = a` が写さずに共有し、`a` を書き換えると `b` も変わった。
        Some(&s) => {
            if let Some(m) = slot_mut.get_mut(s as usize) {
                *m |= mutable;
            }
        }
        None => {
            slots.insert(name.to_string(), *n);
            slot_mut.push(mutable);
            slot_type.push(ty.cloned());
            *n = n.checked_add(1)?;
        }
    }
    Some(())
}

/// `let x = e` で値をどう束縛するか（[`let_bind`] の答え・native_object_access_plan.md 1-6）。
///
/// 実行時の複製は `Interpreter::bind_copy`（`CopyFreeze*` は `BindCopy::CopyFreeze`）。
pub(crate) enum LetBind<'e> {
    /// そのまま（`let` の名前・リテラル）。VM は `StoreLocal` / `LetPlain`
    Share,
    /// `mut` の名前から: 複製してフリーズ。VM は `StoreLocalCopyFreeze`
    CopyFreezeName,
    /// 識別子以外の式から: 複製してフリーズ（L2）。VM は `StoreLocalFreezeInstance` / `LetFreezeInstance`
    /// （実行時は `CopyFreezeName` と同じ。命令を分けたままなのはバイトコードを変えないため）
    CopyFreezeExpr,
    /// 可変性がコンパイル時に分からない名前（グローバル等）: 実行時にソースの可変性を引いて決める
    /// （`vm_let_value_from_ident`）。VM は `StoreLocalFromIdent` / `LetFromIdent`
    FromName(&'e str),
}

/// `let x = e` の束縛の**唯一の判断**。消費者は VM の `compile_let`・最上位の `let`（`DeclKind`）と
/// ネイティブ codegen（どのコールバックを挟むか）。ツリーウォークの `exec_let` は同じことを実行時の
/// `get_var` で行う（`vm_let_value_from_ident`）。
///
/// `local_mut` は識別子のソースがコンパイル時に分かるローカルならその可変性、分からなければ `None`。
/// ⚠ 以前は VM の 2 箇所とツリーウォークが各自で分岐しており、ネイティブは複製しなかった（§0.3 ⑥）。
pub(crate) fn let_bind<'e>(e: &'e Expr, local_mut: impl FnOnce(&'e Expr) -> Option<bool>) -> LetBind<'e> {
    match e {
        // 最上位の `const` の数・真偽値の読みはリテラルと同じ（speed_plan.md 2-14）
        Expr::Ident { konst, .. } if konst.get().is_some() => LetBind::Share,
        Expr::Ident { name, .. } => match local_mut(e) {
            Some(true) => LetBind::CopyFreezeName,
            Some(false) => LetBind::Share,
            None => LetBind::FromName(name),
        },
        // リテラル（プリミティブ）は複製しても同じなので共有する。
        Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_) | Expr::None => LetBind::Share,
        // 識別子・リテラル以外の式は全部「式」（`xs[0]` / `o.f` / `f()` / `[p]` …）。
        // 引き継ぐべき属性が無いので常に複製する（L2）。新しい式の種類もこちらに入るのが正しい。
        _ => LetBind::CopyFreezeExpr,
    }
}

/// 関数の仮引数と本体の宣言から、**名前ごとの可変性**（`let` = false / `mut`・`for` の対象 = true）を返す。
///
/// VM の `arg_is_mutable`（引数・レシーバが `mut` の値か）が slot の可変性として引くのと同じ表で、宣言の
/// 収集も同じ `collect_nested_decls`（同名は最初の宣言が勝つ）。ネイティブ codegen が値渡しの複製の要否を
/// VM と同じ規則で決めるために使う（native_object_access_plan.md 1-5・D-8）。
/// ⚠ 表に無い名前（グローバル・`static mut`・slot の溢れで打ち切った後の名前）は呼ぶ側が `mut` とみなす
///   （VM の `unwrap_or(true)` と同じ。複製が多すぎるだけで結果は変わらない）。
pub(crate) fn binding_mutability(params: &[crate::ast::Param], body: &[Stmt]) -> HashMap<String, bool> {
    let mut slots: HashMap<String, u16> = HashMap::new();
    let mut slot_mut: Vec<bool> = Vec::new();
    let mut slot_type: Vec<Option<String>> = Vec::new();
    let mut n: u16 = 0;
    for p in params {
        // 可変長は VM と同じく `local::args` の名前で 1 つ（`compile_fn_inner`）
        let name = if p.variadic { "local::args" } else { p.name.as_str() };
        if add_decl(name, p.type_ann.as_ref(), p.mutable, &mut slots, &mut slot_mut, &mut slot_type, &mut n).is_none() {
            break;
        }
    }
    // 溢れたら（`None`）そこまでの表を返す（残りの名前は呼ぶ側が `mut` とみなす）
    let _ = collect_nested_decls(body, &mut slots, &mut slot_mut, &mut slot_type, &mut n);
    slots
        .into_iter()
        .filter_map(|(name, s)| slot_mut.get(s as usize).map(|&m| (name, m)))
        .collect()
}

/// `stmt` が**直接束縛する名前**のうち、VM がフレーム slot を持たせるものだけ採番する（#59）。
///
/// 束縛の一覧は [`crate::decl_names::each_declared_name`] が持つ唯一の定義から取り、
/// ここが決めるのは「**その種類に slot を振るか**」だけ。
/// ⚠ `DeclOrigin` が増えるとこの `match` が壊れる — それが #59 の仕掛けなので
/// `_ => {}` を足して黙らせないこと（#68 の実バグはこの強制が無かったせい）。
///
/// ⚠ **`for` ターゲットと `except ... as` の別名はここでは振らない**。
/// `collect_nested_decls` の `Try` アームは「try 本体 → 別名 → handler 本体」の順に振るので、
/// ここで先に振ると **slot 番号がずれる**（`decl_names` のモジュール doc 参照）。
fn declare_stmt_slots(
    stmt: &Stmt,
    slots: &mut HashMap<String, u16>,
    slot_mut: &mut Vec<bool>,
    slot_type: &mut Vec<Option<String>>,
    n: &mut u16,
) -> Option<()> {
    // ⚠ クロージャからは `?` で抜けられないので、slot 数の溢れはフラグで持ち帰る。
    let mut overflow = false;
    crate::decl_names::each_declared_name(stmt, &mut |name, origin, ty| {
        use crate::decl_names::DeclOrigin as D;
        let mutable = match origin {
            D::Let | D::TupleLet => false,
            D::Mut | D::TupleMut => true,
            // 入れ子ブロック（`block:` 式・if/while の本体など）の `fn` / `enum`（#27-c / #68）。
            // 名前は**そのブロックのローカル**なので slot を振る（関数本体直下の定義を
            // base slot に採番するのと同じ扱い）。⚠ **本体には踏み込まない**（別フレーム）。
            // ⚠ `fn` が抜けていたため `alias.ar` の `block->function` が、`enum` が抜けていたため
            // `if:` の中の `enum` が、それぞれ「slot にもグローバルにも無い識別子」として
            // bail していた — **採番 walker と `compile_stmt` の walker がずれていた**典型例。
            // ⚠ `gen` も同じ（open_bugs.md #76）。以前は振らなかったので、ブロックの中の入れ子の `gen` が `decl-no-slot` で
            //   `VmForceError` になった（関数の本体の直下の `gen` は `compile_fn_inner` が振るので動いた）。
            D::Fn | D::Gen | D::Enum => false,
            // ⚠ **slot を振らないもの**（振っても使われない or 振ってはいけない）:
            // - `static mut` は記憶域が `Interpreter::static_cells`（span がキー）で slot を持たない
            // - `class`/`trait`/`protocol`/`new_type`/`import` は `compile_stmt` に
            //   アームが無く、到達すれば bail する（`class` 以下は関数の中ではパーサが弾く・10-16。以前は Python から
            //   変換した関数の `class` を slot に載せていた・pandas_import_plan.md の 3-3 で消した）
            D::Static
            | D::Class
            | D::Trait
            | D::Protocol
            | D::NewType
            | D::Import
            | D::FromImport => return,
        };
        if add_decl(name, ty, mutable, slots, slot_mut, slot_type, n).is_none() {
            overflow = true;
        }
    });
    if overflow {
        None
    } else {
        Some(())
    }
}

/// ネストしたブロック内の `let`/`const`/`mut` 宣言に平坦 slot を割り当てる（再帰）。
/// コンパイラが本体をコンパイルできる構文（if/while/match/for/try）と、**ブロック式**
/// （式の中の `block:`/if/while/for/match 式の本体宣言）にも踏み込む。
/// 既出名（トップレベル decl・別ブロックの同名）はスキップ（slot 再利用）。
pub(super) fn collect_nested_decls(
    body: &[Stmt],
    slots: &mut HashMap<String, u16>,
    slot_mut: &mut Vec<bool>,
    slot_type: &mut Vec<Option<String>>,
    n: &mut u16,
) -> Option<()> {
    for stmt in body {
        // ① この 1 文が直接束縛する名前に slot を振る（判断は [`crate::decl_names`]・#59）。
        //
        // ⚠⚠ **②より先に呼ぶこと。** 従来の採番順は「その文の宣言 → 部分式 → 本体」で、
        // `each_declared_name` は宣言順に報告するので、この順序でのみ **slot 番号が一致する**
        // （ずれると `LoadLocal` が別の変数を読む — プランの「採番はリゾルバと同順・同数」）。
        declare_stmt_slots(stmt, slots, slot_mut, slot_type, n)?;

        // ② どこへ降りるか＋入れ子スコープの束縛（**この walker 固有**・#84）。
        //
        // ⚠⚠ **列挙の順序＝採番の順序**。`each_subpart` は `For` を
        // 「ターゲット → iter → 本体」、`Try` を「本体 → 別名 → handler 本体 → finally」の
        // 順に返す（#84 以前の手書きと同じ順序）。崩すと `LoadLocal` が別の変数を読む。
        //
        // ⚠ `add_decl` は slot が溢れると `None` を返して**打ち切る**。クロージャからは `?` で
        // 抜けられないので、`ok` が落ちたら以降は**何もしない**（`collect_expr_decls` と同じ）。
        let mut ok = Some(());
        crate::stmt_walk::each_subpart(stmt, &mut |part| {
            use crate::stmt_walk::StmtPart as P;
            if ok.is_none() {
                return;
            }
            ok = match part {
                // ⚠ 初期化式・条件・`raise` の例外式などの中にも**ブロック式**がありうる。
                // #84 以前は `Stmt::Static` のアームが無く、`static mut s = block ->T: …` の
                // 本体宣言が slot を取れずに `decl-no-slot` で bail していた（実バグ）。
                P::Expr(e) => collect_expr_decls(e, slots, slot_mut, slot_type, n),
                // 同じフレームの制御フロー本体。⚠ `block:` 文の中の `let` も slot を持つ（#27-c）。
                P::Control(b) => collect_nested_decls(b, slots, slot_mut, slot_type, n),
                // ループ変数は可変（tree-walk は `Var::new(item, true)`）。型注釈なし。
                // ⚠ 同じ名前の宣言の可変性には混ぜない（ループ変数は自分の temp に入り、この slot を使わない）。
                P::ForTarget(t) if slots.contains_key(t) => Some(()),
                P::ForTarget(t) => add_decl(t, None, true, slots, slot_mut, slot_type, n),
                // `except E as e:` の別名は不変束縛（tree-walk は `Var::new(exc, false)`）。
                P::ExceptAlias(a) => add_decl(a, None, false, slots, slot_mut, slot_type, n),
                // 別フレーム。ローカルも slot も独立なので採番しない
                // （`compile_stmt` が本体を別 Chunk としてコンパイルする）。
                P::FnBody { .. }
                | P::GenBody { .. }
                | P::TypeBody(_)
                | P::ProtocolBody(_)
                | P::ModuleBody(_)
                | P::AsyncBody(_) => Some(()),
                // ⚠⚠ パターンへは**降りない**。降りるとパターン内のブロック式が slot を取り、
                // **採番がずれる**（#81 と同じ判断）。
                P::MatchPattern(_) => Some(()),
                // 既存の名前への代入。slot は宣言側（①）が既に振っている。
                P::TargetName(_) => Some(()),
            };
        });
        ok?;
    }
    Some(())
}

/// 式の中の**ブロック式**（`block:`/if/while/for/match 式）の本体宣言に slot を割り当てる（再帰）。
/// ブロック式でない部分式も辿り、入れ子のブロック式を漏れなく採番する。
pub(super) fn collect_expr_decls(
    e: &Expr,
    slots: &mut HashMap<String, u16>,
    slot_mut: &mut Vec<bool>,
    slot_type: &mut Vec<Option<String>>,
    n: &mut u16,
) -> Option<()> {
    // 部分式の構造は 1 箇所（#81）。⚠ **`_ => {}` を書かない**。
    //
    // ⚠⚠ **列挙の順序＝採番の順序**。`each_subpart` は `ForExpr` を
    // `target` → `iter` → `body` の順に返す（#81 以前の手書きと同じ順序）。
    // ここを崩すと `LoadLocal` が別の変数を読む（プランの「採番はリゾルバと同順・同数」）。
    //
    // ⚠ `add_decl` は slot が溢れると `None` を返して**打ち切る**。クロージャからは `?` で
    // 抜けられないので、`ok` が落ちたら以降は**何もしない**（＝ 以後 slot を増やさない）。
    // #81 以前の `?` による早期 return と同じ効果。
    let mut ok = Some(());
    crate::expr_walk::each_subpart(e, &mut |part| {
        use crate::expr_walk::SubPart as P;
        if ok.is_none() {
            return;
        }
        ok = match part {
            P::Plain(x) | P::Control(x) => collect_expr_decls(x, slots, slot_mut, slot_type, n),
            P::Body(b) => collect_nested_decls(b, slots, slot_mut, slot_type, n),
            // `for` ターゲットはこの式が宣言する名前（この walker 固有の判断）。
            P::ForTarget(t) if slots.contains_key(t) => Some(()),
            P::ForTarget(t) => add_decl(t, None, true, slots, slot_mut, slot_type, n),
            // ⚠⚠ パターンへは**降りない**。降りるとパターン内のブロック式が slot を取り、
            // **採番がずれる**（#81 以前も見ていない。挙動不変を優先）。
            P::MatchPattern(_) => Some(()),
        };
    });
    ok
}

/// `finally` 本体の複製がネストできる上限（#40）。経路ごとに複製されるので、
/// これを超えるとコード量が指数的に膨らむ。超えたら bail する（＝`VmForceError` で停止・#33）。
///
/// ⚠ #51 まで、ここには**削除済みの `has_escape` の doc**（`include_return` 引数の説明）が
/// 前置されたまま残っていた。関数を消すときは doc も一緒に消すこと。
pub(crate) const MAX_FINALLY_NEST: usize = 4;

/// ブロック式の本体が VM コンパイル不能な脱出を含むかを判定する。
/// `return` は常に不可（ブロック式内 return は構文エラー）。
/// `block_return`/`loop_yield` は当該ブロック式が扱うので許容。
///
/// ⚠ **`break`/`continue` はここでは見ない**（#34）。跳び先も、跳ぶ前に捨てるオペランド数も
/// `Stmt::Break` のコンパイル時に `loops` / `stmt_base` から確定するので、
/// **同じ木を歩く 2 つ目の walker を持たない**（ずれの温床になる）。
pub(super) fn block_body_bails(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| {
        if matches!(s, Stmt::Return(_, _)) {
            return true;
        }
        // 文の直下の構造は 1 箇所（#84）。⚠ **`_ => {}` を書かない**。
        let mut bails = false;
        crate::stmt_walk::each_subpart(s, &mut |part| {
            use crate::stmt_walk::StmtPart as P;
            match part {
                // 同じフレームなので、中の `return` もこのブロック式を跨いで抜ける。
                P::Control(b) => bails |= block_body_bails(b),
                // 別フレーム／別チャンクの本体。中の `return` は**そちらの関数**から抜ける。
                P::FnBody { .. }
                | P::GenBody { .. }
                | P::TypeBody(_)
                | P::ProtocolBody(_)
                | P::ModuleBody(_)
                | P::AsyncBody(_) => {}
                // 式の中のブロック式は**自分で** `block_return` を処理する（従来どおり）。
                P::Expr(_) | P::MatchPattern(_) => {}
                // 束縛・既存名の指定。どちらも脱出とは無関係。
                P::ForTarget(_) | P::ExceptAlias(_) | P::TargetName(_) => {}
            }
        });
        bails
    })
}
