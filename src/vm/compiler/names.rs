// vm/compiler/names.rs — **名前の置き場所と見える範囲**（[`NameScopes`]）。
//
// 名前が局所変数のスロット・セル・`static mut`・大域のどれにあるか、今その名前が見えるかを答える。命令は出さない
// （`CodeBuilder` を知らない）。採番は `slots.rs`、宣言の走査は `decls.rs`。
//
// ## ブロックスコープの見え方（name_scope_plan.md の R-1）
//
// Arrow の束縛はブロックスコープ（`docs/grammar/02_variables.md`）。`if` / `while` / `for` / `match` /
// `block:` / `try` / `except` の本体で宣言した名前は、そのブロックを抜けると見えない。宣言より前からも見えない。
//
// ⚠⚠ 枠（slot）は関数全体で 1 つの平らな表で、本体の宣言を入れ子のブロックまで**先に全部**集めて振る
//   （`collect_nested_decls`）。枠の初期値は `Value::None` で、`LoadLocal` は書かれたかどうかを見ない。
//   以前はこのため、ブロックの後の読みが中の値を読み（`if True: let y = 1` の後の `y` が `1`）、一度も
//   実行されなかった `let` の読みが `None` になり、ループの本体で宣言より前の読みが**前の反復の値**を読んだ。
//   最上位の文はスコープを積んで実行するので `NameError` になっていた（関数の中だけ違った）。
//
// ⇒ コンパイル時に「今見えている名前」を持つ。宣言の文をコンパイルし終えたら見えるようにし、宣言のある
//   ブロックを抜けたら外す。本体が宣言する名前（`block_locals`）のうち見えていないものを読み書きしたら、
//   その場で `Op::Fail` を出して `NameError` にする（B4 の `for` 変数の解放と同じ形）。
//   宣言はブロックの頭から順に実行されるので、ソースの位置で決めた見え方が実行時の見え方と一致する
//   （`if False:` の中の宣言も、その後ろからは見えない）。**実行時の負担は無い**（正しいプログラムの
//   バイトコードは変わらない。`Op::Fail` が出るのは誤った読み書きだけ）。
//
// ⚠ VM がコンパイルするのは Arrow のコードだけ（`import[py]` の Python のコードは CPython で動く・
//   pandas_import_plan.md の 3-2）。以前は Python を変換して VM で動かしていたので、Python の関数には当てない
//   フラグ（削除済みの `is_python`）があった（Python は関数単位のスコープ）。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{Expr, Param, Resolution, Stmt};
use crate::token::Span;

use super::decls::nested_fn_free_names;
use super::slots::SlotTable;

/// 名前の置き場所と見える範囲（`Compiler` の部品）。
#[derive(Default)]
pub(super) struct NameScopes {
    /// 名前 → 局所変数のスロット。
    pub(super) slots: SlotTable,
    /// `static mut` の名前 → 宣言位置（#27-d）。
    ///
    /// この名前は **slot を持たない**（記憶域は `Interpreter::static_cells`）ので、
    /// 読み書きは `LoadStatic`/`StoreStatic` に落とす。
    /// ⚠ **`slots` より先に引くこと**（`static` 名に slot は無いので順序で壊れはしないが、
    /// 将来 slot と同名が同居したときに黙って値が消えるのを防ぐ）。
    pub(super) statics: HashMap<String, Span>,
    /// **セル変数**の名前 → セル表の index（#27-d 段階 2b）。⚠ 大きさは `Chunk::n_cells`。
    ///
    /// `Rc<RefCell<Value>>` を外側フレームやクロージャと共有する名前。slot は持たない。
    /// ⚠ **`slots` より先に引くこと**（`statics` と同じ理由）。
    pub(super) cells: HashMap<String, u16>,
    /// **slot 番号 → セル index**（#27-d 段階 2b）。
    /// `Resolution::Local(slot)` が付いた読みをセルへ振り替えるために要る
    /// （セル化してもリゾルバの採番と合わせるため slot 番号は穴として残してある）。
    pub(super) cell_by_slot: HashMap<u16, u16>,
    /// 最上位モード（#10-b）で「`scopes[0]` の同名を確実に指す」と言える名前 → 可変性。
    /// 空 = 関数本体のコンパイル（従来どおり `slots` に無い書き込み先は bail）。
    ///
    /// ⚠ **使う前に必ず `slots` を引くこと**。この集合は「最上位で宣言された名前」であって
    /// 「今この文でシャドウされていない名前」ではない。順序を守れば健全（その文の束縛は
    /// すべて `slots` に入るため）。`resolver::toplevel_declared_globals`（**減算なし**）が入る
    /// — 減算版を渡すと別の文の `for i in ...` のせいで `while i < N` の `i` まで落ちる（#27-c）。
    pub(super) toplevel_globals: HashMap<String, bool>,
    /// ループを抜けて**解放済み**になった `for` ターゲットの名前（規則 2・B4）。
    ///
    /// ⚠⚠ `slots` から外すだけでは足りない。関数本体の未解決 `Ident` は
    /// `slots` を外れると `LoadGlobal` へ落ち、グローバルに無ければ**黙って `None`**
    /// になる（実測）—— 「全宣言が先に `slots` に入るので、`slots` を外れた名前は
    /// どの束縛にも当たらない」という識別子の読みの前提を、解放が破るため。
    /// ⚠⚠ ここに入った名前の読みは `Op::Fail` に落とし、最上位と**同じ `NameError`**にする。
    released_for_targets: HashSet<String>,
    /// 今開いている `for` の変数（要素を共有している。`let x = <for の変数>` は写す・known_bugs.md #59）と、`for mut` か。
    /// ⚠ 関数の枠のスロットの可変性はループ変数をいつも可変とみなす（`collect_nested_decls`）ので、入れ子の `fn` が捕まえるか
    ///   の判定（[`Self::nested_fn_captures`]）はこちらを見る（open_bugs.md #56）。
    pub(super) for_targets: HashMap<String, bool>,
    /// ループ変数に取った名前の、関数の枠の slot（`for` の後で同じ名前を宣言し直すときに戻す・known_bugs.md #57）。
    for_frame_slots: HashMap<String, u16>,
    /// ループの間だけ隠しているセル（ループ変数と同じ名前の、捕まえられた `mut`・known_bugs.md #57）。
    hidden_cells: HashMap<String, u16>,
    /// 今開いている `for mut` のループ変数のうち、このループ専用のセルを取ったもの（入れ子の関数が捕まえる・open_bugs.md #77・
    /// `Compiler::take_for_cells`）。
    for_cell_targets: HashSet<String>,
    /// 宣言で一度書いたセル（`Compiler::fresh_cell_for_decl`・open_bugs.md #83）。
    pub(super) declared_cells: HashSet<u16>,
    /// **ブロックスコープで見え方を管理する名前**（この Chunk の本体が宣言する名前・モジュールの doc）。
    ///
    /// ⚠⚠ `slots` に名前があることは「今その名前が見える」ことを意味しない。
    /// ⇒ ここに入っていて `visible_locals` に無い名前の読み書きは `Op::Fail` で `NameError` にする。
    /// 引数・キャプチャ・`static mut` は入れない（宣言の前から見える／枠が無い）。
    block_locals: HashSet<String>,
    /// `block_locals` のうち**今見えている**名前。宣言の文をコンパイルし終えたときに入り、
    /// その宣言のあるブロックを抜けるときに出る。
    visible_locals: HashSet<String>,
    /// 今開いているブロック。先頭はこの Chunk の本体そのもの（抜けない）。
    blocks: Vec<Block>,
    /// 文（`fn` / `gen` の定義）→（組のメンバーの名前・その中の位置）（[`Self::note_fn_groups`]・name_scope_plan.md の 3-3）。
    fn_groups: HashMap<*const Stmt, FnGroup>,
    /// 今コンパイルしている組の最初のメンバーの、`Chunk::fn_defs` の添字。
    pub(super) group_start: Option<u32>,
}

/// 開いているブロック 1 つ。
#[derive(Default)]
struct Block {
    /// このブロックで見えるようになった名前（抜けるときに `visible_locals` から外す）。
    shown: Vec<String>,
    /// このブロックで先に定義した入れ子の `fn` の名前。多重定義にまとめるのは同じブロックで先に書いた同名の `fn` だけ
    /// （`ChunkFnDef::merge`・known_bugs.md #42）。
    fns: HashSet<String>,
}

/// 続けて定義した入れ子の関数の組: メンバーの名前と、その中の位置。
pub(super) type FnGroup = (Rc<[String]>, usize);

/// 入れ子の関数が捕まえる外側の名前（[`NameScopes::nested_fn_captures`]）。
pub(super) struct Captures {
    /// 不変の局所変数（名前, slot）。slot の昇順。
    pub(super) slots: Vec<(String, u16)>,
    /// セル変数（名前, セル index）。index の昇順。
    pub(super) cells: Vec<(String, u16)>,
    /// `static mut`（名前, 宣言位置）。名前の昇順。
    pub(super) statics: Vec<(String, Span)>,
}

/// 書き込み先になる名前の置き場所（[`NameScopes::storage`]）。
pub(super) enum Storage {
    Cell(u16),
    Static(Span),
    Local(u16),
    /// この関数のローカルでもキャプチャでもない（大域）。
    Outside,
}

impl NameScopes {
    pub(super) fn new() -> Self {
        NameScopes { blocks: vec![Block::default()], ..Self::default() }
    }

    // ── 置き場所 ──

    /// 代入先の置き場所。今は見えていない名前（ブロックを抜けた後の、そのブロックの変数の名前）は、外側の束縛を指す（後で宣言する最上位の変数。
    /// 無ければ実行時に `NameError`・型検査が先に静的なエラーにする）。⚠ 以前は、見えていない名前への代入はいつも `NameError` だった（open_bugs.md
    /// #124）。宣言の置き先は [`Self::storage`]（見えるようになるのは宣言の後）。
    pub(super) fn assigned_storage(&self, name: &str) -> Storage {
        match self.is_unbound_local(name) {
            true => Storage::Outside,
            false => self.storage(name),
        }
    }

    /// 名前の置き場所。セルと `static mut` は slot を持たないので、**slot より先に見る**（#27-d）。
    pub(super) fn storage(&self, name: &str) -> Storage {
        if let Some(&i) = self.cells.get(name) {
            Storage::Cell(i)
        } else if let Some(span) = self.statics.get(name) {
            Storage::Static(span.clone())
        } else if let Some(slot) = self.slots.get(name) {
            Storage::Local(slot)
        } else {
            Storage::Outside
        }
    }

    /// セル変数か `static mut`（slot を持たない名前）か。
    pub(super) fn is_shared(&self, name: &str) -> bool {
        self.cells.contains_key(name) || self.statics.contains_key(name)
    }

    /// 名前を VM フレームの slot へ解決する（`static mut`／セル変数は slot を持たないので `None`）。
    ///
    /// ⚠ 引けなかった理由を**必ず計上する**（#27-c）。素の `slots.get(name)?` で諦めると
    /// 「未帰属」として計測から消え、`For/unattributed:For` のように出所が追えなくなる。
    pub(super) fn slot_of(&self, name: &str) -> Option<u16> {
        // ⚠ `static mut` / セル変数は slot を持たない（#27-d）。ここへ来る経路（for ターゲット・
        // `let a,b = t`・`except as`・入れ子 `fn` の格納先）は共有セルを扱えないので諦める。
        let why = match self.storage(name) {
            Storage::Local(s) => return Some(s),
            Storage::Cell(_) => "cell-as-slot",
            Storage::Static(_) => "static-as-slot",
            Storage::Outside => "decl-no-slot",
        };
        if crate::interpreter::tw_stats::enabled() {
            crate::interpreter::tw_stats::record_bail(why, name);
        }
        None
    }

    /// `Resolution::Local(slot)` を u16 slot へ落とす**唯一の入口**（#86）。
    ///
    /// ⚠⚠ **リゾルバとコンパイラは別々に採番している。** リゾルバは
    /// `collect_base_decls` の出現順（パラメータ → 本体直下の宣言）、コンパイラは
    /// `collect_nested_decls` の走査順。「**採番はリゾルバと同順・同数**」は本系列で
    /// 最も繰り返し壊れた不変条件で、崩れると `LoadLocal` が**別の変数を読む**か
    /// **範囲外を読む**（`static` を飛ばして実際に起きた）。**どちらも黙って間違う。**
    ///
    /// ⚠⚠ ここまで**注釈を検証せずに信用していた** — `res` に入っている番号をそのまま
    /// `Op::LoadLocal` へ流していた。ツリーウォーク側には同じ突き合わせが
    /// [`eval_local_ref`](crate::interpreter::Interpreter::eval_local_ref) にあるが、
    /// #33/#55 で**ツリーウォークは定義文しか実行しなくなった**ので**その網はもう働いていない**
    /// （#84 の調査で判明）。⇒ VM 側に置き直したのがこれ。
    ///
    /// ⚠ `slots` に名前が無い場合は**照合しない**。セル化された base slot（`cell_by_slot`）や
    /// 入れ子定義の捕捉名は `slots` に載らないまま `Resolution::Local` が付きうる。
    /// ⚠ **`debug_assert` なので release では消える**（`exec_op` 系のホットパスに
    /// 実行時コストを足さない・#10-b）。
    #[inline]
    pub(super) fn local_slot(&self, name: &str, slot: u32) -> Option<u16> {
        let s = u16::try_from(slot).ok()?;
        debug_assert!(
            !matches!(self.slots.get(name), Some(own) if own != s),
            "slot 採番がリゾルバとずれた: '{name}' をリゾルバは slot {s}、コンパイラは slot {:?} と採番した (プランの「採番はリゾルバと同順・同数」。`collect_base_decls` と `collect_nested_decls` の両方を見ること)",
            self.slots.get(name)
        );
        Some(s)
    }

    // ── 可変性 ──

    /// 識別子 `name`（リゾルバの注釈 `res`）の変数が `mut` か。分からなければ真（保守的に「可変」＝複製する）。
    pub(super) fn ident_is_mutable(&self, name: &str, res: &Resolution) -> bool {
        let slot = match res {
            // ⚠ 採番のずれをデバッグビルドで捕まえる（#86）。ここは可変性を引くだけだが、
            // **ずれた slot の可変性を読む**と `mut` 引数の判定が別の変数のものになる。
            Resolution::Local(slot) => self.local_slot(name, *slot),
            Resolution::Unresolved => self.slots.get(name),
            // ⚠ **ここが無かった**（C の修正）。`Resolution::Global` は `_ => true` に落ち、
            // プログラム最上位の `let` 変数が一律「可変」と判定されていた（実測）。
            Resolution::Global(_) => None,
        };
        slot.and_then(|s| self.slots.is_mutable(s)).or_else(|| self.toplevel_mut(name)).unwrap_or(true)
    }

    /// 最上位で宣言された名前の**可変性**。`toplevel_globals` は「名前 → 可変性」
    /// （`resolver::toplevel_declared_globals`）。判らなければ `None`。
    ///
    /// ⚠ **セル変数と `static` を先に引く**（[`Self::storage`] と同じ順序）。
    /// セル変数は入れ子 `fn` への**可変**キャプチャ、`static` は `static mut` なので
    /// どちらも常に可変。最上位に同名の `let` があっても、覆っているのはこちら。
    fn toplevel_mut(&self, name: &str) -> Option<bool> {
        if self.is_shared(name) {
            return Some(true);
        }
        self.toplevel_globals.get(name).copied()
    }

    /// `let x = <名前>` のソースの可変性（[`super::decls::let_bind`] に渡す）。コンパイル時に分からなければ `None`。
    pub(super) fn source_mutability(&self, e: &Expr) -> Option<bool> {
        let Expr::Ident { name, res, .. } = e else { return None };
        // `for` の変数は要素を共有している（書き換えられうる容器の要素）ので可変として写す（known_bugs.md #59 の ①。
        // ネイティブの `binding_mutability` も `for` の対象を可変とする）。⚠ 以前は一時の slot の可変性（表に無いので不変）を
        // 引いて共有し、`for v in xs: let b = v; v.x = 9.0` の `b.x` が 9.0 になった
        if self.for_targets.contains_key(name) {
            return Some(true);
        }
        // ⚠⚠ 採番のずれをデバッグビルドで捕まえる（#86）。**この直下が同じ判断を `slots` 経由でやっている**ので、
        // 2 つがずれたら `let` のコピー＆フリーズが**ソースによって変わる**（黙って違う挙動になる）。
        // ⚠ **`local_slot` の `None` では分岐しない**（slot が u16 に収まらない場合だけで、分岐すると挙動が変わる）。
        if let Resolution::Local(s) = res {
            let _ = self.local_slot(name, *s);
            return Some(u16::try_from(*s).ok().and_then(|s| self.slots.is_mutable(s)).unwrap_or(false));
        }
        // 捕まえられた `mut` のローカル（セル）は可変。⚠ 以前は大域の名前として実行時に引き、無いので共有していた（#58）
        if self.cells.contains_key(name) {
            return Some(true);
        }
        self.slots.get(name).map(|s| self.slots.is_mutable(s).unwrap_or(false))
    }

    // ── 見える範囲 ──

    /// 見え方を管理する名前（この Chunk の本体が宣言する名前）を登録する。
    ///
    /// 仮引数は先頭の `n_params` スロット。⚠ 宣言を集めた直後（キャプチャを足す前・[`Self::promote_captured`] の前）に呼ぶこと。
    ///   後でセルへ移す名前もここに含めたままにする。
    pub(super) fn track_block_locals(&mut self, n_params: u16) {
        self.block_locals = self.slots.iter().filter(|&(_, slot)| slot >= n_params).map(|(name, _)| name.clone()).collect();
    }

    /// 本体が宣言する名前で、今は見えていないか（読み書きすると `NameError`）。
    #[inline]
    pub(super) fn is_unbound_local(&self, name: &str) -> bool {
        self.block_locals.contains(name) && !self.visible_locals.contains(name)
    }

    /// `name` を今のブロックの終わりまで見えるようにする。
    pub(super) fn make_visible(&mut self, name: &str) {
        if self.block_locals.contains(name) && self.visible_locals.insert(name.to_string()) {
            if let Some(block) = self.blocks.last_mut() {
                block.shown.push(name.to_string());
            }
        }
    }

    /// 文 `stmt` が直接束縛する名前を見えるようにする（文をコンパイルし終えた後に呼ぶ）。
    ///
    /// ⚠ 束縛の列挙は [`crate::decl_names::each_declared_name`] 1 箇所（枠を振る `collect_nested_decls` と同じ）。
    ///   `for` の変数・`except` の別名は文が束縛するのではなく本体のブロックの中で見えるので、それぞれ
    ///   本体のブロックの頭で見えるようにする（`Compiler::compile_scope`）。
    pub(super) fn make_declared_visible(&mut self, stmt: &Stmt) {
        if self.block_locals.is_empty() {
            return;
        }
        crate::decl_names::each_declared_name(stmt, &mut |name, _, _| self.make_visible(name));
    }

    /// ブロックに入る。
    pub(super) fn enter_block(&mut self) {
        self.blocks.push(Block::default());
    }

    /// ブロックを抜ける。このブロックで見えるようになった名前を外す。
    pub(super) fn leave_block(&mut self) {
        // ⚠ 先頭（本体そのもの）は抜けない。`enter_block` と対にしか呼ばないので来ないはず。
        if self.blocks.len() > 1 {
            for n in self.blocks.pop().unwrap_or_default().shown {
                self.visible_locals.remove(&n);
            }
        }
    }

    // ── 入れ子の関数 ──

    /// 今のブロックで入れ子の `fn` `name` を定義する。同じブロックで先に同名の `fn` を定義していれば真（多重定義にまとめる）。
    ///
    /// ⚠ 枠は関数全体で 1 つの平らな表なので、枠の値を見るだけでは、前の反復・並んだ別のブロックの同名の関数が残っている
    ///   （known_bugs.md #42）。
    pub(super) fn redefines_fn(&mut self, name: &str) -> bool {
        self.blocks.last_mut().is_some_and(|b| !b.fns.insert(name.to_string()))
    }

    /// 文の配列 `stmts` の中の、続けて定義した入れ子の `fn` / `gen` の組を控える（name_scope_plan.md の 3-3）。
    ///
    /// 組は型検査と**同じ関数**（`decl_names::fn_group_len`）で決める。2 つ以上のときだけ控える（1 つなら自己再帰だけで、
    /// それは組のフラグが無くても `CapturedVar::SelfFn` になる）。
    /// ⚠ 本体の文を回すループ（`Compiler::compile_scope` と `compile_fn` の本体）は、回す前にこれを呼ぶこと。
    pub(super) fn note_fn_groups(&mut self, stmts: &[Stmt]) {
        let mut i = 0;
        while i < stmts.len() {
            let len = crate::decl_names::fn_group_len(&stmts[i..]);
            if len >= 2 {
                let names: Rc<[String]> = stmts[i..i + len]
                    .iter()
                    .filter_map(|s| match s {
                        Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .collect();
                for (k, s) in stmts[i..i + len].iter().enumerate() {
                    self.fn_groups.insert(s as *const Stmt, (names.clone(), k));
                }
            }
            i += len.max(1);
        }
    }

    /// 定義の文 `stmt` の属する組。
    pub(super) fn fn_group(&self, stmt: &Stmt) -> Option<FnGroup> {
        self.fn_groups.get(&(stmt as *const Stmt)).cloned()
    }

    /// 入れ子 `fn` がキャプチャする外側ローカルを求める（#27）。
    ///
    /// `capture_env` と**同じ自由変数の定義**（参照 − 自前の名前）を使い、現在の `slots`
    /// （＝外側関数のローカル）と交わるものを返す。交わらなければ空（キャプチャなし）。
    /// ⚠ **`capture_env` と定義がずれると閉包変数が黙って消える**。片方を変えたら両方見ること。
    ///
    /// **可変ローカルを 1 つでも掴むなら `None`**。ツリーウォークはそこで `Var::Cell` へ昇格して
    /// 外側と共有するが、VM のフラット slot（`Value` 直値）では共有セルを表現できない。
    ///
    /// 返す順序は決定的にする（`captured_env` は `HashMap` なので順序は挙動に影響しないが、
    /// Chunk が実行ごとに変わらないようにするため）。
    ///
    /// 定義の時点で見えていない名前（終わったブロックの変数）は捕まえない: 外側の束縛を指す（open_bugs.md #124・[`Self::assigned_storage`]）。
    /// ⚠ `own`（自分の名前と組の相手・name_scope_plan.md のフェーズ 3）は見えていなくても含める。値を写さず、呼び出すときに自分
    ///   （`CapturedVar::SelfFn`）・組から作った相手（`CapturedVar::Sibling`）を渡す（`run.rs` の `make_fn`）。
    pub(super) fn nested_fn_captures(&self, own: &[&str], params: &[Param], body: &[Stmt]) -> Option<Captures> {
        // ⚠ 自由変数は [`crate::interpreter::fn_free_names`] 1 箇所（B7）。既定値の式が読む名前も入る（#14）。
        let referenced = crate::interpreter::fn_free_names(params, body);
        let mut referenced: Vec<&String> = referenced.iter().collect();
        referenced.sort();
        let mut out = Captures { slots: Vec::new(), cells: Vec::new(), statics: Vec::new() };
        for n in referenced {
            let storage = match own.contains(&n.as_str()) {
                true => self.storage(n),
                false => self.assigned_storage(n),
            };
            match storage {
                // `static mut` のキャプチャ（#27-d 段階 2b）。セルは `Interpreter::static_cells` に
                // あるので、span を運んで実行時に共有する（値のコピーでは書き戻りが消える）。
                Storage::Static(span) => out.statics.push((n.clone(), span)),
                // 外側フレームのセル変数のキャプチャ（#27-d 段階 2b）。セル index をそのまま渡す。
                Storage::Cell(i) => out.cells.push((n.clone(), i)),
                Storage::Local(slot) => {
                    // ループ変数は、ループの間だけ temp のスロットに置く（`take_for_target`）。temp のスロットにも関数の枠のスロットにも
                    // 宣言の可変性は無い（枠のスロットはいつも可変）ので、ループに入ったときに控えた `for` / `for mut` を見る。⚠ 以前は temp の
                    // スロットを「可変」とみなして諦め、ループ変数を捕まえる入れ子の `fn` が `VmForceError` になった（open_bugs.md #56）。
                    // `let` と同じく、定義した時の値を写して捕まえる
                    let mutable = match self.for_targets.get(n) {
                        Some(&m) => m,
                        None => self.slots.is_mutable(slot).unwrap_or(true),
                    };
                    if mutable {
                        // 可変ローカルのキャプチャ。セル化は `nested_fn_free_names` の
                        // 事前解析が担うので、ここへ来るのは解析漏れ（保守的に諦める）。
                        return None;
                    }
                    out.slots.push((n.clone(), slot));
                }
                Storage::Outside => {} // 外側ローカルでない（グローバル等）＝キャプチャ対象外
            }
        }
        out.slots.sort_by_key(|(_, s)| *s);
        out.cells.sort_by_key(|(_, i)| *i);
        Some(out)
    }

    /// 可変のキャプチャ `names` にセル index を振り、（名前, index）を返す（#27-d 段階 2b）。
    ///
    /// slot ではなくセルなのは、ツリーウォークが `CapturedVar::Mutable(cell)` として
    /// **外側と同じ `Rc<RefCell<Value>>` を共有**するから。slot（`Value` 直値）へ値を
    /// コピーすると、クロージャ内の書き込みが外側へ返らない。
    /// 実行時は `build_cells` が `captured_env` のセルを**そのまま**この index へ入れる。
    ///
    /// 不変キャプチャ（[`SlotTable::add_captures`]）と同じ理由で、slot と衝突したら諦める。
    pub(super) fn add_cell_captures(&mut self, names: &[String]) -> Option<Vec<(String, u16)>> {
        let mut names: Vec<&String> = names.iter().collect();
        names.sort(); // 採番順を安定させる（HashMap 由来）
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            if self.slots.contains(name) || self.cells.contains_key(name) {
                super::diag::bail("capture-slot-conflict", None);
                return None;
            }
            let idx = u16::try_from(self.cells.len()).ok()?;
            self.cells.insert(name.clone(), idx);
            out.push((name.clone(), idx));
        }
        Some(out)
    }

    /// `body` の**入れ子 `fn` に可変キャプチャされる自分のローカル**をセルへ移す（#27-d 段階 2b）。
    ///
    /// ⚠ **slot は解放しない**（穴のまま残す）。`Resolution::Local(k)` はリゾルバの採番で
    /// 焼かれているので、詰め直すと別の変数を指す（`static` で実際に踏んだ）。
    /// 読み書きは `cells` を先に引くことで slot 側へ行かないようにする。
    ///
    /// 関数の本体・最上位の 1 文・非同期タスクの本体のどれもここを通す。⚠ 以前は最上位の文（open_bugs.md #83）と非同期タスクの
    /// 本体（ffi_value_exchange_plan.md 7-22）がセルを持たず、可変に捕まえる入れ子の `fn` を書くと `VmForceError` だった。
    pub(super) fn promote_captured(&mut self, body: &[Stmt]) -> Option<()> {
        let mut free_in_nested: Vec<String> = nested_fn_free_names(body).into_iter().collect();
        free_in_nested.sort(); // 採番順を安定させる
        for name in free_in_nested {
            let Some(slot) = self.slots.get(&name) else { continue };
            if !self.slots.is_mutable(slot).unwrap_or(false) {
                continue; // 不変ローカルのキャプチャは値の複製で足りる（従来どおり slot）
            }
            let idx = u16::try_from(self.cells.len()).ok()?;
            self.slots.forget(&name); // slot 番号は残したまま名前だけ外す
            self.cells.insert(name, idx);
            self.cell_by_slot.insert(slot, idx);
        }
        Some(())
    }

    // ── `for` の変数 ──

    /// ループ変数 `name` を、本体の間だけ `fresh` に置く。関数の枠の slot は [`Self::reclaim_for_targets`] のために覚える。
    pub(super) fn take_for_target(&mut self, name: &str, fresh: u16, mutable: bool) {
        self.for_targets.insert(name.to_string(), mutable);
        if let Some(i) = self.cells.remove(name) {
            self.hidden_cells.insert(name.to_string(), i);
        }
        if let Some(frame) = self.slots.place(name, fresh) {
            self.for_frame_slots.entry(name.to_string()).or_insert(frame);
        }
    }

    /// ループ変数 `name` に、このループ専用のセル `cell` を持たせる（`Compiler::take_for_cells`）。
    pub(super) fn take_for_cell(&mut self, name: &str, cell: u16) {
        self.cells.insert(name.to_string(), cell);
        self.for_cell_targets.insert(name.to_string());
    }

    /// ループを抜けた後の [`Self::take_for_target`] の後始末。
    ///
    /// ⚠⚠ **無条件に外す**。`slots` には for ターゲットのフレーム slot が**事前に入っている**（`collect_nested_decls` が先に
    ///   全宣言を入れる）ので、「外側に同名の束縛がある」とは**言えない**（実測: 戻す判断をすると一度も解放されなかった）。
    ///   真に外側を覆う形は静的エラーなので、戻すべき外側の束縛はそもそも存在しない（規則 1）。
    /// ⚠ `slots` から外すだけだと読みが `LoadGlobal` へ落ちて**黙って `None`** になるので、
    ///   `released_for_targets` にも登録して明示的に失敗させる（規則 2・B4）。
    pub(super) fn release_for_target(&mut self, name: &str) {
        self.for_targets.remove(name);
        // このループ専用のセル（`take_for_cell`）は名前から外す。下で隠したセルがあれば戻す
        if self.for_cell_targets.remove(name) {
            self.cells.remove(name);
        }
        self.slots.forget(name);
        match self.hidden_cells.remove(name) {
            Some(i) => {
                self.cells.insert(name.to_string(), i);
            }
            None => {
                self.released_for_targets.insert(name.to_string());
            }
        }
    }

    /// ループを抜けて外した名前で、今どの slot にも居ないか（読むと `NameError`）。
    ///
    /// ⚠ slot の確かめは必須。同じ名前の**後続の** `for` の本体内では temp slot が入っているので、普通に読まなければならない。
    pub(super) fn is_released(&self, name: &str) -> bool {
        self.released_for_targets.contains(name) && !self.slots.contains(name)
    }

    /// `for` の後で、ループ変数と同じ名前を宣言する文（`for a in ..` の後の `let a = ..`）: 外した枠の slot を戻す（known_bugs.md
    /// #57）。ブロックスコープなので、ループの後の同じ名前は新しい変数。⚠ 以前は外したままで、宣言の置き先が無く `VmForceError`
    /// だった。
    pub(super) fn reclaim_for_targets(&mut self, stmt: &Stmt) {
        if self.released_for_targets.is_empty() {
            return;
        }
        crate::decl_names::each_declared_name(stmt, &mut |name, _, _| self.reclaim_for_target(name));
    }

    /// [`Self::reclaim_for_targets`] の 1 つの名前の分: `name` がループを抜けて外した名前なら、外した枠の slot を戻す。
    /// 文の宣言する名前に入らない束縛（`except .. as x`）は、束縛の前にここを呼ぶ（open_bugs.md の #18。以前は戻らず、
    /// `for x in ..` や内包の後の `except .. as x` が束縛先を見つけられずに `VmForceError` だった）。
    pub(super) fn reclaim_for_target(&mut self, name: &str) {
        if !self.is_released(name) {
            return;
        }
        if let Some(&frame) = self.for_frame_slots.get(name) {
            self.slots.place(name, frame);
            self.released_for_targets.remove(name);
        }
    }
}
