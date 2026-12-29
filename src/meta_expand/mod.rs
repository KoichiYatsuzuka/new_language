// meta_expand/mod.rs — コンパイル時メタ関数の展開器（設計書 §1.7 / タスク 2-0）。
//
// ## 何をするか
//
// パース済みの文の列を**ファイル先頭から逐次に**歩き、
//
//   * `exprconst fn` / `exprconst !fn` の定義を**登録して AST から消す**
//   * 配置メタ関数の呼び出し文を、`quote` した `Code` の中身で**置き換える**
//   * `!装飾子` 付きの宣言を、装飾子が返した `Code` の中身で**置き換える**
//
// を行う。⚠ **繰り返し（不動点）はしない**（§1.7）。⇒ メタ関数・装飾子は
// **自分より前に宣言されたものだけ**を見られる。
//
// ## なぜ「置き換えてから続きを歩く」のか
//
// 置いたコードがさらにメタ関数を呼ぶことはある。これは**反復ではなく、同じ前向きの
// 走査を続けているだけ**なので §1.7 の「前方のみ参照」は壊れない。
// ⚠ ただし自分自身を置き続けるメタ関数は止まらないので、暫定の歩数上限を置いてある
// （ちゃんとした診断は 2-6）。
//
// ## メタ関数本体の実行
//
// **通常のインタプリタ（VM 経由）をそのまま使う。** メタ関数を `Stmt::FnDef` に写して
// 定義し、普通の関数として呼ぶ。
// ⚠ この方式が成立するのは 0-4 / 0-5 で評価コアを切り出してあるから。
// ⚠ `code:` は `Op::MakeCode` / `Op::Const`、`quote` は `Op::Return` に落ちる
//   （`src/vm/compiler/`）。⇒ 展開器のためだけの評価器は要らない。


mod apply;
mod merge;
mod body_check;
mod code;
mod modules;
mod local_templates;
mod method_templates;
mod monomorph;
mod trait_statics;
mod type_names;
mod split;
mod walk;
// REPL が使う
pub use method_templates::{add_late, drop_unused, share as share_methods, LateMethod};
// ⚠ エディタ（wasm）用。CLI は展開器の中で単相化するので、ルート crate では使わない。
#[allow(unused_imports)]
pub use monomorph::monomorphize;
#[allow(unused_imports)] // `check_bodies_for_editor` は拡張の解析器だけが使う
pub use body_check::{builtins_for_editor, check_bodies, check_bodies_for_editor};
mod ordinary;
mod signature;
// 単独で動くプログラム（`--standalone` のビルドと実行）だけが使う。
#[cfg_attr(feature = "editor", allow(dead_code))]
pub mod shared_instances;

pub use code::{code_concat, code_lines_as_values, code_method, fill_splices, splice_count, Context};
pub(crate) use code::{canonical_type, exprs_of};
use apply::{decorator_label, CHECKED};
use walk::expand_stmts;

use crate::ast::{CodeLine, CodePiece, Stmt};
use crate::interpreter::{value::{FnValue, ShRc}, Interpreter, Value};
use crate::parser::{Parser, TraitInfo};
use crate::token::{Span, Token, REFLECT};

/// 展開器が最初に読み込む前口上（設計書 タスク 3-1）。
///
/// ## なぜ要るのか
///
/// メタ関数を**2 回以上呼ぶ**と、置いたコードの局所名がぶつかる。
///
/// ```ar
/// exprconst !fn twice() -> None:
///     quote code:
///         let tmp = 1
/// twice()
/// twice()      # ← `tmp` が二重宣言になる
/// ```
///
/// ⇒ 名前を**毎回作る**手段が要る。`gensym("tmp")` は接頭辞に連番を付けた名前を返す。
/// スプライスと組み合わせて `let <! gensym("tmp") !> = 1` と書く。
///
/// ## なぜ Rust の組み込みではなく Arrow で書くのか
///
/// `static mut` という**既にある道具**でそのまま書けるから。組み込みを足すと
/// 「展開中だけ生えている名前」を字句・型検査・補完のどこまで見せるかを決める話になり、
/// 得られるものに対して手数が多い。
///
/// ⚠ **展開用インタプリタにしか入らない。** 実行時に `gensym` を呼んでも未定義。
/// 展開時にしか意味の無い道具なのでそれでよい。
/// ⚠ 利用者が `gensym` という名前のメタ関数を書くと二重宣言で弾かれる（黙って負けない）。
/// ⚠ 返す名前は**普通の識別子**なので、利用者が同じ綴りを自分で書いていればぶつかる。
///    そのときは二重宣言エラーになる（黙って壊れない）。
const PRELUDE: &str = "\
class MetaAbort(Error):
    pass

fn compile_error(message: str) -> None:
    raise MetaAbort(message)

fn gensym(prefix: str) -> str:
    static mut gensym_counter = 0
    gensym_counter = gensym_counter + 1
    return prefix + \"__\" + str(gensym_counter)

class MetaLiteral:
    let text: str

exprconst fn literal(text: str) -> Code:
    let one = code:
        <! MetaLiteral(text) !>
    return one

fn __enter_placing(name: str) -> None:
    if not __placing_armed:
        compile_error(\"placing metafunction '\" + name + \"' can only run as a statement of the program \
or as a `!` decorator; here it was called from inside a metafunction or as part of an expression, \
where there is nowhere to place its code (to reuse its code, make it a pure metafunction that \
returns `Code`)\")
    __placing_armed = False
";

/// 前口上（[`PRELUDE`]）が宣言する名前。
const PRELUDE_NAMES: [&str; 6] = [ABORT_CLASS, LITERAL_CLASS, "compile_error", "gensym", "literal", "__enter_placing"];

/// 前口上の `literal` が、文字列リテラルとして差し込む文字列に付ける印のクラス（metafn_env_plan.md 3-1）。`str` のままでは識別子になる
/// （`code::splice_tokens`）。利用者には見えない。
const LITERAL_CLASS: &str = "MetaLiteral";

/// `compile_error` が投げる例外の名前（タスク 3-2）。
///
/// ⚠ 整形済みの報告からこの名前を探して、**利用者の書いた文面だけ**を出す。
/// traceback ごと出すと「展開器の内部が漏れている」ようにしか見えない。
const ABORT_CLASS: &str = "MetaAbort";

/// 「いま展開器が配置メタ関数を呼ぼうとしている」フラグ（設計書 §1.1 の呼び出し可能性・タスク 3-8）。
///
/// ⚠⚠ **配置メタ関数を呼んでよいのは展開器だけ**（§1.1 の表: `exprconst fn` からも
/// `exprconst !fn` からも**不可**）。メタ関数の本体から呼ぶと `quote` の結果は
/// ただの返り値になって**黙って捨てられた**（実測）—— 置いたつもりのコードが消える。
/// ⇒ 展開器は呼ぶ直前にこのフラグを立て、配置メタ関数の入口（`__enter_placing`）がフラグを
/// **倒しながら**確かめる。フラグが立っていない呼び出しは展開器以外からのもの。
/// ⚠ フラグは入口で倒すので、本体の中からさらに配置メタ関数を呼ぶと必ず捕まる。
const PLACING_ARMED: &str = "__placing_armed";

/// 展開時にだけ型の値として束縛する型の構築子（D23・タスク 4-2）。`list[t]` などで型を合成する。
///
/// ⚠ `int` / `str` / `float` / `bool` / `dict` / `set` / `function` は組み込みの大域に最初から
///   型の値としてあるので、ここには入れない（入れると二重に宣言される）。
const TYPE_CONSTRUCTORS: [&str; 6] = ["list", "tuple", "fixed_list", "list_like", "Option", "Result"];

/// 展開器側で起きた失敗の段（診断の言い回しを選ぶ・タスク 3-8）。
///
/// ⚠ **どこで起きたかを言い分ける。** 実引数の評価で `compile_error` したのに
/// 「メタ関数 'bind' が止めた」と言うと、`bind` の本体を探しに行ってしまう。
#[derive(Clone, Copy)]
enum Stage<'a> {
    /// メタ関数の本体を走らせている。
    Body(&'a str),
    /// メタ関数呼び出しの実引数を評価している。
    Args(&'a str),
    /// `!装飾子` の式を評価している（`!repeat(3)` の `repeat(3)`）。
    Decorator(&'a str),
}

impl Stage<'_> {
    /// `compile_error` の文面に添える「どこで止めたか」。
    fn raised_by(self) -> String {
        match self {
            Stage::Body(n) => format!("raised by metafunction '{n}'"),
            Stage::Args(n) => format!("raised while evaluating the arguments of '{n}'"),
            Stage::Decorator(n) => format!("raised while evaluating decorator '!{n}'"),
        }
    }

    /// それ以外の失敗の前置き。
    fn during(self) -> String {
        match self {
            Stage::Body(n) => format!("while expanding '{n}'"),
            Stage::Args(n) => format!("while evaluating the arguments of '{n}'"),
            Stage::Decorator(n) => format!("while evaluating decorator '!{n}'"),
        }
    }
}

/// 1 回の展開で歩ける文の数の上限（設計書 タスク 2-6）。
///
/// ⚠⚠ **自分自身を置き続けるメタ関数は止まらない。** 展開は前向き走査だが、置いたコードは
/// その場から歩き直す（§1.7 の「反復しない」は**前方参照の話**で、置いた分を歩くのは反復ではない）
/// ので、`quote code:` が自分の呼び出しを置けば無限に伸びる。⇒ 歩数で切る。
///
/// ⚠ **再帰深さは別の柵が受け持つ。** メタ関数がメタ関数を呼ぶのは展開器から見れば
/// 1 回の呼び出しの中の出来事で、インタプリタの `RecursionError`（上限 1000）が止める。
/// ⇒ ここで二重に数えない。代わりに、その例外が**読める形で外へ出る**ようにしてある
/// （`describe_failure` の `RAISE_SENTINEL` の扱い）。
///
/// ⚠ 10 万文は「人が書いた展開では絶対に届かないが、暴走は数秒で止まる」あたり。
const STEP_BUDGET: usize = 100_000;

/// 出所の列に積む上限（タスク 3-3）。
///
/// ⚠⚠ **上限が無いと暴走したメタ関数で二次時間になる。** 自分の呼び出しを置き続ける
/// メタ関数は歩数予算（10 万）まで走るが、その 1 歩ごとに列が 1 段伸びる。列は
/// 積むたびに複製するので、上限なしだと 10 万 × 10 万 の複製になる
/// （実測: `cargo test` が 1 秒から **614 秒**になった）。
///
/// ⚠ 溢れたら**外側を残す**。利用者が実際に書いた呼び出しは一番外側にあり、
/// 内側は同じ枠の繰り返しなので、そちらを捨てる方が読める。
const MAX_TRAIL: usize = 16;

/// 「この文はどのメタ関数がどこから置いたか」の 1 段（タスク 3-3）。
#[derive(Clone)]
struct Frame {
    /// 展開したメタ関数の名前。
    name: String,
    /// **呼び出し位置**。置いたコードの中の呼び出しなら、2-3 のおかげで
    /// `code:` のその行を指す。
    span: Span,
}

/// 出所の列を人が読む形にする（タスク 3-3）。
///
/// ⚠⚠ **これが無いと「どのメタ関数の中で起きたか」しか分からない。** 置いたコードが
/// さらにメタ関数を呼ぶ形（`outer` が `inner()` を置く）では、失敗した地点だけ見ても
/// **なぜそこに `inner()` があるのか**が追えない。
fn render_trail(trail: &[Frame]) -> String {
    let mut out = String::new();
    if trail.len() >= MAX_TRAIL {
        out.push_str(&format!(
            "\n  ... (the expansion trail is deeper than {MAX_TRAIL}; only the outermost frames are kept)"
        ));
    }
    // 内側（直近）から外側へ。traceback と同じ順序にする。
    for f in trail.iter().rev() {
        out.push('\n');
        if f.span.line == 0 {
            out.push_str(&format!("  while expanding '{}'", f.name));
        } else {
            out.push_str(&format!("  while expanding '{}' at {}", f.name, f.span));
        }
    }
    out
}

// ── 展開器本体 ───────────────────────────────────────────────────────────────

/// 展開器の状態。メタ関数の登録簿と、それを実行するインタプリタを持つ。
struct Expander {
    /// メタ関数名 → 配置メタ関数（`exprconst !fn`）かどうか。
    ///
    /// ⚠ 実体（呼べる関数値）は `interp` のグローバルスコープに入っている。
    /// ここが持つのは「メタ関数である」ことと種別だけ。
    metafns: std::collections::HashMap<String, bool>,
    /// メタ関数本体を走らせるインタプリタ。
    ///
    /// ⚠ **通常実行のインタプリタとは別物**。展開時に作った変数が実行時へ漏れない。
    interp: Interpreter,
    /// 歩数（`STEP_BUDGET` の判定用）。
    steps: usize,
    /// 直近に展開したメタ関数名（予算超過の診断に使う・タスク 2-6）。
    ///
    /// ⚠ 「予算を使い切った」だけでは**どれが暴走したのか分からない**。
    last_expanded: Option<String>,
    /// **実行時に宣言される**名前（設計書 §1.8 / タスク 3-0）。
    ///
    /// ⚠⚠ **診断のためだけに持っている。** 展開時に確定するのはリテラル・メタ関数の仮引数・
    /// メタ関数の返り値・展開済み `const` だけ（§1.8）なので、それ以外を読もうとすると
    /// 展開器の中では `NameError` になる。だが利用者から見れば**書いた覚えのある名前**なので、
    /// そのままでは「定義したのに無いと言われた」と読めてしまう。⇒ ここに載っていたら
    /// 「それは実行時の値だ」と言い直す。
    ///
    /// ⚠ **これは先行走査だが §1.7 は壊さない。** 展開の可否や結果には一切影響せず、
    /// エラー文面を選ぶだけ。展開そのものは前方のみを見る。
    runtime_names: std::collections::HashSet<String>,
    /// パース時に集めた trait の宣言情報（タスク 2-4）。
    ///
    /// ⚠ 装飾子でメンバーが増えたクラスは、**展開後に** `finalize_class_body` を
    /// 走らせないと自動 `__init__` に増えたフィールドが入らない。
    known_traits: std::collections::HashMap<String, TraitInfo>,
    /// このプログラムが**メタ関数を持つか**（最上位に `exprconst` があるか）。
    ///
    /// ⚠ 偽なら次の 2 つを**やらない**（どちらも全文の複製を伴う）:
    ///   - 展開済みの最上位の文を展開時型推論のために共有する（タスク 4-4）
    ///   - `^` のための宣言表を埋める（タスク 4-0。3-9 で省くようにした）
    ///   メタ関数が無ければ `^` は展開時に評価されず、推論も起きえない。
    has_metafns: bool,
    /// 置いたコードを採番する node-id カウンタ（設計書 §0.3 / タスク 2-1）。
    ///
    /// ⚠⚠ **本体をパースしたパーサと同じものを渡す。** 別のカウンタだと node-id が
    /// 衝突し、型検査の注釈が**別のノードのもの**になる（per-module 採番で実際に
    /// FFI 境界検査の誤検知が再現した — `Parser::node_counter` の doc）。
    node_counter: std::rc::Rc<std::cell::Cell<u32>>,
    /// 配置メタ関数の**実体**（タスク 3-8）。呼ぶ直前に [`PLACING_ARMED`] を立てるかの判定に使う。
    ///
    /// ⚠ **名前ではなく実体で見る。** `const my_deco = tagged` のように別名で呼ばれても、
    /// 装飾子ファクトリが返したクロージャ（配置メタ関数ではない）と取り違えないように。
    placing_fns: Vec<std::rc::Rc<FnValue>>,
    /// 今の枠で `import` したモジュール（束縛名 → 公開しているメタ関数）（タスク 2-12）。
    ///
    /// ⚠ `m.greet()` を配置呼び出しと見分けるのに使う。`metafns` と同じく**枠ごと**。
    modules: std::collections::HashMap<String, std::collections::HashMap<String, bool>>,
    /// 展開済みのモジュール（鍵は `(lang, モジュールパス)`・タスク 2-12）。
    ///
    /// ⚠ モジュールは**初めて読み込まれるとき**に 1 回だけ展開する（§1.7・2026-09-25 確定）。
    module_cache: std::collections::HashMap<String, std::rc::Rc<modules::ExpandedModule>>,
    /// 本体を展開しているクラス・trait（本体は書いたまま。展開するメンバーが無ければ空）。メンバーの装飾子が、値テンプレートと
    /// ほかのメンバー（`.owner`）を読む。
    owner: Option<std::rc::Rc<Stmt>>,
    /// 今の文（クラスか trait）が、展開でメンバーの変わったものだったか。立っていれば、展開した後の形で登録し直す。後ろの `^クラス` が、
    /// 足されたメンバーと、展開の後に作った `__init__` を読めるようにするため（open_bugs.md #4・2026-12-28）。
    reshaped: bool,
    /// 置いたコードが使う隠れた別名の `import` 文。今の最上位の文の前に足す。
    home_imports: std::cell::RefCell<Vec<Stmt>>,
    /// 今のファイルがどこかで宣言か `import` をしているメタ関数の、書くときの名前（`f`・`m.f`）と、同じ名前の実行時の宣言もあるか。
    /// まだ宣言していないものを使ったことを言い分けるのと、組み込みの [`CHECKED`] より優先するのに使う。
    declared: std::collections::HashMap<String, bool>,
    /// 展開時の単相化の状態（タスク 2-8）。テンプレートは**枠ごと**、具体化の数は全体で 1 つ。
    mono: monomorph::Mono,
}

impl Expander {
    fn new(
        node_counter: std::rc::Rc<std::cell::Cell<u32>>,
        known_traits: std::collections::HashMap<String, TraitInfo>,
    ) -> Self {
        let mono = monomorph::Mono::new(std::rc::Rc::clone(&node_counter));
        Self {
            metafns: std::collections::HashMap::new(),
            interp: Interpreter::new(),
            steps: 0,
            last_expanded: None,
            runtime_names: std::collections::HashSet::new(),
            has_metafns: false,
            known_traits,
            node_counter,
            placing_fns: Vec::new(),
            modules: std::collections::HashMap::new(),
            module_cache: std::collections::HashMap::new(),
            owner: None,
            reshaped: false,
            home_imports: Default::default(),
            declared: std::collections::HashMap::new(),
            mono,
        }
    }

    /// `compile_error("...")` で止めたときの文面を取り出す（タスク 3-2）。
    ///
    /// ⚠ **利用者が書いた文面だけを出す。** メタ関数の作者が「こう書いてはいけない」と
    /// 伝えるための道具なので、展開器の traceback を被せると肝心の一文が埋もれる。
    fn compile_error_message(report: &str) -> Option<String> {
        let head = format!("{ABORT_CLASS}: ");
        let i = report.rfind(&head)? + head.len();
        let rest = &report[i..];
        let end = rest.find('\n').unwrap_or(rest.len());
        Some(rest[..end].trim_end().to_string())
    }

    /// 展開時の `NameError` が**実行時の宣言**を指していたら、そう言い直す（設計書 §1.8）。
    ///
    /// ⚠ 例外の実体から名前を取り出す API が無いので、整形済みの報告から拾っている。
    /// 拾えなければ `None` を返して元の報告をそのまま出すだけなので、**外すと黙るのではなく
    /// 元に戻る**（誤検知で正しい診断を隠すことはない）。
    fn runtime_name_hint(&self, report: &str) -> Option<String> {
        const HEAD: &str = "NameError: '";
        const TAIL: &str = "' is not defined";
        let i = report.find(HEAD)? + HEAD.len();
        let j = report[i..].find(TAIL)? + i;
        let name = &report[i..j];
        if !self.runtime_names.contains(name) {
            return None;
        }
        Some(format!(
            "'{name}' is declared at run time, so it is not available while expanding. \
             A metafunction can only use values that are settled at expansion time: \
             literals, its own parameters, results of other metafunctions, and expanded `const`s"
        ))
    }

    /// 置き先の文脈に合わせて `Code` を文へ戻す（採番は本体と共有）。
    fn place(&self, code: &[CodeLine], ctx: Context) -> Result<Vec<Stmt>, String> {
        let mut names = code.iter().flat_map(|l| &l.pieces).filter_map(|p| if let CodePiece::Token(t) = p { Some(&t.token) } else { None });
        let has_info = names.clone().any(|t| *t == Token::Caret || t.is_name(REFLECT));
        let handle = self.interp.meta_prefix_handle();
        let before = handle.borrow();
        let mut modules = crate::module_names::ModuleNames::default();
        if has_info {
            before.iter().for_each(|st| modules.note(st));
        }
        let own_reflect = has_info && (self.interp.meta_file().names.contains(REFLECT) || self.runtime_names.contains(REFLECT));
        // `import` した宣言のメタ情報から来た型と `Code` は、元のモジュールを隠れた別名を通して読む（metafn_env_plan.md D-14）
        let mut imports = self.home_imports.borrow_mut();
        while let Some(alias) = names.by_ref().find_map(|t| if let Token::Ident(n) = t { Some(n).filter(|n| crate::module_path::is_home_alias(n)) } else { None }) {
            let binds = |st: &Stmt| matches!(st, Stmt::Import { bind: Some(b), .. } if b.name == *alias);
            if !before.iter().chain(imports.iter()).any(binds) {
                imports.extend(self.interp.meta_file().import_stmt(alias));
            }
        }
        drop(imports);
        let templates = &self.mono.templates;
        let visible = code::Visible {
            traits: &self.known_traits,
            imported: &templates.traits,
            templates: templates.spellings(),
            methods: &self.mono.method_names,
            modules,
            own_reflect,
            owner: self.owner.as_deref().filter(|_| ctx == Context::TypeBody),
        };
        code::code_to_stmts(code, ctx, Some(std::rc::Rc::clone(&self.node_counter)), Some(visible))
    }

    /// 前口上（`gensym` など）を展開用インタプリタへ読み込む（タスク 3-1）。
    ///
    /// ⚠ ここが失敗したら**展開そのものを止める**。前口上が入っていないのに展開を続けると、
    /// `gensym` を使ったメタ関数が「未定義の名前」という無関係な診断で落ちる。
    fn load_prelude(&mut self) -> Result<(), String> {
        // ⚠ 展開時の `print` は stderr へ（設計書 §4.1）。stdout に混ざると
        //   `compare_python_impl` / `compare_outputs` の差分比較が壊れる。
        self.interp.set_meta_expanding(true);
        // 展開中の VM は命令数を数える（D5）。前口上の実行にも上限を張る。
        self.interp.meta_reset_budget();
        // ⚠ フラグは Rust 側で宣言する。前口上に `mut` の最上位宣言を書いて `exec` へ渡すと、
        //   最上位の文は VM 経由で走る決まりなので `VmForceError` になる（3-6 で実測）。
        self.interp
            .meta_declare(PLACING_ARMED, true, Value::Bool(false))
            .map_err(|e| format!("MetaError: internal — {e}"))?;
        let stmts = parse_internal(PRELUDE, "<meta-prelude>", None)
            .map_err(|e| format!("MetaError: internal — the expander prelude does not parse: {e}"))?;
        for st in &stmts {
            // `code:` は `exprconst fn` の中にだけ書けるので、`literal` はその形で書いてある
            let as_fn = match st {
                Stmt::MetaFnDef { name, body, .. } => body_check::as_fn(st, name, body.clone()),
                _ => None,
            };
            self.interp
                .exec(as_fn.as_ref().unwrap_or(st))
                .map_err(|e| format!("MetaError: internal — the expander prelude failed: {e}"))?;
        }
        // ⚠⚠ **型の構築子を型の値として束縛する**（D23・タスク 4-2）。`list[t]` / `Option[t]` /
        //   `tuple[a, b]` が型の値を返す（`Interpreter::compose_type`）。`int` / `str` / `dict` / `set`
        //   などは組み込みの大域に既に型の値としてある。ここで足すのは実行時には値として無いものだけ。
        // ⚠ **展開用インタプリタにだけ**置く。実行時の大域に `list` を足すと、利用者が変数名に
        //   使った `list` が「既に宣言されている」になる。
        for ctor in TYPE_CONSTRUCTORS {
            self.interp
                .meta_declare(ctor, false, Value::Type(ctor.to_string()))
                .map_err(|e| format!("MetaError: internal — {e}"))?;
        }
        // ⚠ モジュールの展開の枠にも前口上を置く（枠ごとに大域が分かれている・名前空間の分離）。
        //   フラグ（[`PLACING_ARMED`]）は置かない —— フラグは 1 つでなければならない。
        self.interp.meta_set_prelude(&[&PRELUDE_NAMES[..], &TYPE_CONSTRUCTORS[..]].concat());
        Ok(())
    }

    /// メタ関数を「普通の関数」としてインタプリタに登録する。
    ///
    /// ⚠ `Stmt::MetaFnDef` のまま `exec` へ渡すと「展開されていない」エラーになるので、
    /// ここで [`Stmt::FnDef`] へ写す。本体はそのまま（`code:` / `quote` は VM が扱う）。
    fn define_metafn(&mut self, def: &Stmt) -> Result<(), String> {
        let Stmt::MetaFnDef { name, body, is_placing, .. } = def else {
            return Err("MetaError: internal — define_metafn on a non-metafunction".to_string());
        };
        self.metafns.insert(name.clone(), *is_placing);
        // ⚠⚠ 配置メタ関数の入口で「展開器から呼ばれたか」を確かめる（§1.1・タスク 3-8）。
        //   本体の先頭に `__enter_placing("名前")` を差し込む。展開器以外から呼ばれると
        //   `compile_error` で止まる（[`PLACING_ARMED`] の doc）。
        //   ⚠ 採番は本体と同じカウンタから（§0.3）。
        let mut body = body.clone();
        if *is_placing {
            let src = format!("__enter_placing(\"{name}\")\n");
            let mut prologue = parse_internal(&src, "<meta-prologue>", Some(&self.node_counter))
                .map_err(|e| format!("MetaError: internal — the placing prologue does not parse: {e}"))?;
            prologue.append(&mut body);
            body = prologue;
        }
        let as_fn = body_check::as_fn(def, name, body).expect("a metafunction");
        self.interp.exec(&as_fn)?;
        if *is_placing {
            if let Some(Value::Function(f)) = self.interp.vm_load_name(name) {
                self.placing_fns.push(f.rc().clone());
            }
        }
        Ok(())
    }

    /// 関数の値が配置メタ関数か。
    fn is_placing(&self, f: &std::rc::Rc<FnValue>) -> bool {
        self.placing_fns.iter().any(|p| std::rc::Rc::ptr_eq(p, f))
    }

    /// REPL のブロックが宣言する名前 `names` について、前のブロックのメタ関数とモジュールを忘れる。
    ///
    /// 同じ名前の関数は多重定義として合わさるので、忘れないと前の定義が残る（実行時は `Interpreter::forget_repl_fn`）。
    fn forget_redeclared(&mut self, names: std::collections::HashSet<String>) {
        for name in names.into_iter().filter(|n| !PRELUDE_NAMES.contains(&n.as_str())) {
            self.metafns.remove(&name);
            self.modules.remove(&name);
            self.runtime_names.remove(&name);
            self.interp.forget_repl_fn(&name);
        }
    }

    /// 展開用インタプリタで起きた失敗を、利用者に読める診断にする（タスク 3-0 / 3-2 / 3-8）。
    ///
    /// ⚠⚠ インタプリタは例外を**番兵文字列**で返し、実体は自分の中に置く。
    /// そのまま出すと `MetaError: while expanding 'go':  __raise__` という
    /// 何も分からない診断になる（実測）。⇒ 本体の入口（`src/lib.rs`）と
    /// 同じように取り出して整形する。`RecursionError` の traceback もこれで出る。
    /// ⚠ 本体だけでなく**実引数と装飾子式**もここを通す（タスク 3-8）。以前は実引数の中の
    /// `compile_error` が番兵のまま漏れ、装飾子式の失敗は握り潰されていた（どちらも実測）。
    fn describe_failure(&mut self, e: String, stage: Stage<'_>) -> String {
        if e == crate::interpreter::RAISE_SENTINEL {
            let detail = self
                .interp
                .take_current_exception()
                .map(|r| Interpreter::format_error_report(&r))
                .unwrap_or_else(|| "(no details available)".to_string());
            // ⚠ `compile_error` は**利用者が意図して止めた**フラグ。最優先で、文面だけ出す。
            if let Some(msg) = Self::compile_error_message(&detail) {
                return format!("MetaError: {msg} ({})", stage.raised_by());
            }
            if let Some(hint) = self.runtime_name_hint(&detail) {
                return format!("MetaError: {}: {hint}", stage.during());
            }
            return format!("MetaError: {}:{}{detail}", stage.during(), '\n');
        }
        if let Some(hint) = self.runtime_name_hint(&e) {
            return format!("MetaError: {}: {hint}", stage.during());
        }
        // ⚠ 下の層が `MetaError:` を付けていたら重ねない（二重の前置きは 3-3 で踏んだ）。
        let body = e.strip_prefix("MetaError: ").unwrap_or(&e);
        format!("MetaError: {}: {body}", stage.during())
    }

    /// 呼べる値を呼んで `Code` を得る（タスク 4-8）。`name` は診断用の呼び名。
    ///
    /// ⚠ 名前で引けない装飾子（`!repeat(3)` のファクトリが返したクロージャ・
    /// `const` に束縛したメタ関数）も**ここを通る**。診断の整形を 1 か所にするため。
    fn call_for_code(
        &mut self,
        callee: Value,
        name: &str,
        args: Vec<(Option<String>, Value)>,
    ) -> Result<ShRc<Vec<CodeLine>>, String> {
        let evaled: Vec<(Option<String>, Value, bool)> =
            args.into_iter().map(|(name, v)| (name, v, false)).collect();
        self.last_expanded = Some(name.to_string());
        // ⚠ 配置メタ関数を呼ぶときだけフラグを立てる（[`PLACING_ARMED`] の doc）。
        //   ⚠⚠ **呼んだ後は必ず下ろす。** 入口の手前で失敗すると（引数の数違いなど）フラグが
        //   立ったまま残り、次に式の中から呼ばれた配置メタ関数が素通りしてしまう。
        let armed = matches!(&callee, Value::Function(f) if self.is_placing(f.rc()));
        if armed {
            self.interp
                .meta_assign_main_global(PLACING_ARMED, Value::Bool(true))
                .map_err(|e| format!("MetaError: internal — {e}"))?;
        }
        // 引数の型は、書いてある呼び出しなら型検査が照らした（`body_check.rs`）。置いたコードの中の呼び出しはここで照らす（同じ規則）
        let result = match self.interp.check_arg_types(&callee, &evaled) {
            Ok(()) => self.interp.call_value_evaled(callee, evaled, name, None, 0),
            Err(e) => Err(e),
        };
        if armed {
            self.interp
                .meta_assign_main_global(PLACING_ARMED, Value::Bool(false))
                .map_err(|e| format!("MetaError: internal — {e}"))?;
        }
        let out = match result {
            Ok(v) => v,
            Err(e) => return Err(self.describe_failure(e, Stage::Body(name))),
        };
        match out {
            Value::Code(lines) => Ok(lines),
            // ⚠ `quote` に到達せず抜けた形（設計書 §1.1）。診断の本番は 3-5。
            Value::None => Err(format!(
                "MetaError: metafunction '{name}' returned without placing any `Code` \
                 (use `quote` — an empty `code:` block places nothing)"
            )),
            other => Err(format!(
                "MetaError: metafunction '{name}' must produce `Code`, got '{}'",
                self.interp.type_name(&other)
            )),
        }
    }
}

/// 展開器の中で作ったソース `src`（`name` は診断に出すファイルの名前）を読む。式の番号は `counter` から（無ければ切り離した番号）。
fn parse_internal(src: &str, name: &str, counter: Option<&std::rc::Rc<std::cell::Cell<u32>>>) -> Result<Vec<Stmt>, String> {
    let mut parser = Parser::new(crate::lexer::Lexer::new(src, name).tokenize(), None);
    match counter {
        Some(c) => parser.set_node_counter(std::rc::Rc::clone(c)),
        None => parser.use_detached_node_ids(),
    }
    parser.parse_program()
}

/// 実行時の `NameError` が**展開で消えたメタ関数**を指していたら、理由を書き添える（タスク 3-8）。
///
/// ⚠⚠ メタ関数は展開後の AST から消える。⇒ 通常コードから呼ぶ（§1.1 の表で「不可」）と、
/// 実行時に `NameError: 'greet' is not defined` とだけ出て「定義したのに無いと言われた」と
/// 読めてしまう（実測）。展開器が置き換えるのは**最上位とクラス本体の文位置の呼び出しだけ**
/// なので、関数本体の中から呼んだ場合もここへ来る。
///
/// ⚠ **静的には弾かない。** 同じ名前の局所変数がメタ関数を隠していることがあり、
/// その判定には型検査と同じスコープの追跡が要る。実行時に「本当に引けなかった」ときだけ
/// 書き添えるので誤検知は起きない。
pub fn explain_removed_metafn(
    msg: String,
    metafns: &std::collections::HashMap<String, bool>,
) -> String {
    for (name, placing) in metafns {
        if !msg.contains(&format!("NameError: '{name}' is not defined")) {
            continue;
        }
        let why = if *placing {
            format!(
                "note: '{name}' is a placing metafunction (`exprconst !fn`). The expander replaces a \
                 call to it only when the call is a statement at the top level or directly in a class \
                 body; a call inside a function body or a block, or one used as a value, is not \
                 expanded, and metafunctions no longer exist at run time"
            )
        } else {
            format!(
                "note: '{name}' is a pure metafunction (`exprconst fn`). It exists only while the \
                 compile-time expander runs, so ordinary code cannot call it; call it from another \
                 metafunction and `quote` the `Code` it returns"
            )
        };
        return format!("{msg}\n{why}");
    }
    msg
}

thread_local! {
    /// [`without_prints`] の中か。
    static PRINTS_HIDDEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f` の中の展開では、メタ関数の `print` を出さない。同じソースを 2 度展開する所の 2 度目が使う（`--standalone` は、プログラム全体を
/// 展開したあと、モジュールごとにもう一度展開してコンパイルする）。
#[allow(dead_code)] // エディタ用 wasm はコンパイルしない
pub(crate) fn without_prints<T>(f: impl FnOnce() -> T) -> T {
    let before = PRINTS_HIDDEN.replace(true);
    let out = f();
    PRINTS_HIDDEN.set(before);
    out
}

/// 展開中の `print` を出すか（[`without_prints`]）。
pub(crate) fn prints_shown() -> bool {
    !PRINTS_HIDDEN.get()
}

/// 文の列を展開し、**消したメタ関数の一覧**も返す（タスク 3-8）。入力を壊さず、新しい列を返す（設計書 §1.7）。
///
/// ⚠ 実行時の `NameError` に理由を書き添えるため（[`explain_removed_metafn`]）。
/// ⚠ エディタ用 wasm は展開しない（5-0）ので、そちらのクレートでは使われない。
#[allow(dead_code)]
pub(crate) fn expand_program_with_metafns(
    stmts: Vec<Stmt>,
    node_counter: std::rc::Rc<std::cell::Cell<u32>>,
    known_traits: std::collections::HashMap<String, TraitInfo>,
) -> Result<(Vec<Stmt>, std::collections::HashMap<String, bool>), String> {
    let mut ex = Expander::new(node_counter, known_traits);
    let out = expand_with(&mut ex, stmts)?;
    Ok((out, std::mem::take(&mut ex.metafns)))
}

/// 文の列を展開する（設計書 §1.7）。入力を壊さず、新しい列を返す。
///
/// ⚠⚠ **`resolve_and_annotate` より前に走らせること。** 展開で生えた宣言を
/// リゾルバ・型検査・VM が見られるようにするため。配線は 2-2。
#[allow(dead_code)] // `arrow.exe` は消したメタ関数の一覧も要る（上の関数）。拡張の解析器とテストが使う
pub fn expand_program(
    stmts: Vec<Stmt>,
    node_counter: std::rc::Rc<std::cell::Cell<u32>>,
    known_traits: std::collections::HashMap<String, TraitInfo>,
) -> Result<Vec<Stmt>, String> {
    let mut ex = Expander::new(node_counter, known_traits);
    expand_with(&mut ex, stmts)
}

/// プログラムがメタ関数の構文（`exprconst` / `code:` / `!装飾子` / `^` など）を含むか
/// （入れ子・`import` 先も見る・タスク 2-11 の `ordinary::mentions_meta`）。
///
/// ⚠ エディタは含まないプログラムでは展開器を起こさない（D5・タスク 5-0）。含まないなら
///   展開の結果は単相化（[`monomorphize`]）と同じで、展開用インタプリタを作る分だけ無駄になる。
#[allow(dead_code)] // CLI は常に展開器を通す（エディタ専用の入口）
pub fn mentions_meta(stmts: &[Stmt]) -> bool {
    ordinary::mentions_meta(stmts)
}

/// **ブロックを 1 つずつ**展開する（REPL・D36・タスク 2-16）。
///
/// 展開器の状態（メタ関数・テンプレート・作った具体化・展開用インタプリタ）をブロックをまたいで
/// 持ち続ける。⚠⚠ 実行時の具体化を廃止した（D36）ので、REPL もブロックを受け取ったときに
/// 展開して具体化を置き、実行時は具体化済みの AST を読む（前のブロックで宣言したテンプレートも使える）。
pub struct Session {
    ex: Expander,
    started: bool,
    /// 前のブロックまでのメタ関数の定義（展開で消えるので、本体の検査のために控える）
    metafns: Vec<Stmt>,
    /// 実行したブロックまでに求められた、テンプレートのメソッドの具体化の数（[`Self::keep_block`]）
    kept_requests: usize,
}

/// 展開したブロック（[`Session::expand_block`]）。
pub struct Block {
    pub stmts: Vec<Stmt>,
    /// 前のブロックで宣言したクラスに足す、テンプレートのメソッドの具体化
    pub late: Vec<LateMethod>,
}

impl Session {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            ex: Expander::new(
                std::rc::Rc::new(std::cell::Cell::new(0)),
                std::collections::HashMap::new(),
            ),
            started: false,
            metafns: Vec::new(),
            kept_requests: 0,
        }
    }

    /// 1 ブロックを展開する。`node_counter` / `known_traits` はそのブロックをパースしたパーサのもの。
    /// `previous` は前のブロックまでに実行し終えた最上位の文（宣言したテンプレートと作った具体化を引く）。
    ///
    /// ⚠ 置いたコードの node-id はブロックのパーサと同じカウンタから振る（§0.3）。
    #[allow(dead_code)] // エディタ用 wasm は REPL を持たない
    pub fn expand_block(
        &mut self,
        stmts: Vec<Stmt>,
        node_counter: std::rc::Rc<std::cell::Cell<u32>>,
        known_traits: std::collections::HashMap<String, TraitInfo>,
        previous: &[Stmt],
    ) -> Result<Block, String> {
        let errors = body_check::check_block(&stmts, previous, &self.metafns);
        if !errors.is_empty() {
            return Err(errors.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\n"));
        }
        let defined: Vec<Stmt> = stmts.iter().filter(|st| matches!(st, Stmt::MetaFnDef { .. })).cloned().collect();
        let ex = &mut self.ex;
        // 止まったブロックで求められた具体化は忘れる（そのブロックの型の名前を持つことがある）
        ex.mono.requests.truncate(self.kept_requests);
        ex.mono.old_requests = self.kept_requests;
        ex.mono.late_methods.clear();
        ex.mono.templates.continue_from(&ex.mono.names, previous, self.kept_requests);
        ex.node_counter = std::rc::Rc::clone(&node_counter);
        ex.mono.set_counter(node_counter);
        ex.known_traits.extend(known_traits);
        ex.steps = 0;
        if !self.started {
            ex.load_prelude()?;
            self.started = true;
        }
        let names = names_of(&stmts);
        self.metafns.retain(|def| names_of(std::slice::from_ref(def)).is_disjoint(&names));
        ex.forget_redeclared(names);
        // ⚠ 前のブロックでメタ関数・テンプレートに出会っていれば、この先も有効のまま。
        ex.has_metafns = ex.has_metafns || ordinary::mentions_meta(&stmts);
        let was_enabled = ex.mono.enabled;
        ex.mono.look_for_templates(&stmts, ex.has_metafns);
        if ex.mono.enabled && !was_enabled {
            // テンプレートがまだ無かったブロックの型の名前（先に `import` した型を、後で取り込んだテンプレートへ渡せるように）
            ex.mono.scan_type_names(previous);
        }
        let stmts = expand_body(ex, stmts)?;
        self.metafns.extend(defined);
        Ok(Block { stmts, late: std::mem::take(&mut ex.mono.late_methods) })
    }

    /// 最後に展開したブロックを、型検査が通って実行することにした。
    #[allow(dead_code)]
    pub fn keep_block(&mut self) {
        self.kept_requests = self.ex.mono.requests.len();
    }
}

/// 文の列 `stmts` が最上位で宣言する名前。
fn names_of(stmts: &[Stmt]) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    stmts.iter().for_each(|st| crate::decl_names::each_declared_name(st, &mut |n, _, _| names.extend([n.to_string()])));
    names
}

fn expand_with(ex: &mut Expander, stmts: Vec<Stmt>) -> Result<Vec<Stmt>, String> {
    crate::run_report::note_front("expand", "");
    ex.load_prelude()?;
    // ⚠ 展開時型推論（タスク 4-4）の前提として、展開済みの最上位の文を共有する。
    //   ⚠ メタ関数が 1 つも無いプログラムでは推論が起きえないので**やらない**
    //     （全プログラムで AST を複製するのは割に合わない）。
    // ⚠ 最上位だけでなく入れ子・`import` 先まで見る（タスク 2-11。`ordinary::mentions_meta`）。
    ex.has_metafns = ordinary::mentions_meta(&stmts);
    // ⚠ メタ関数の構文があれば、テンプレートの宣言は展開で初めて現れうる（`quote` で置いたもの・`!装飾子` を付けたもの）ので、
    //   展開の前の文の列だけでは決められない。以前は宣言だけを見て、置いたテンプレートの具体化がどこにも作られず、実行時に
    //   `TemplateError: 'id[int]' is not instantiated` になった（open_bugs.md #18）。
    ex.mono.look_for_templates(&stmts, ex.has_metafns);
    expand_body(ex, stmts)
}

/// 前口上とフラグの準備が済んだ展開器で、最上位の文の列を展開する（プログラム全体・REPL のブロック共通）。
fn expand_body(ex: &mut Expander, stmts: Vec<Stmt>) -> Result<Vec<Stmt>, String> {
    prescan_runtime_names(ex, "", &stmts);
    ex.mono.scan_type_names(&stmts);
    let mut out = expand_stmts(ex, stmts, Context::TopLevel, std::rc::Rc::new(Vec::new()))?;
    monomorph::finish(&mut ex.mono, &mut out)?;
    trait_statics::canonical(&mut out);
    // ⚠⚠ 展開後の通常コードに残ったメタ関数への言及を弾く（§1.1・タスク 2-11）。
    //   関数の中の呼び出し・値としての使用・入れ子の定義・通常コードの `^`。
    if ex.has_metafns {
        ordinary::check(&out, &ordinary::MetaNames::of(ex))?;
        ex.mono.templates.traits.check(&out).map_err(|(_, e)| e)?;
    }
    Ok(out)
}

/// 診断専用の先行走査（設計書 §1.8 / タスク 3-0）。展開の可否や結果には影響しない。
///
/// ⚠ モジュールの枠でも同じものを作る（タスク 2-12）。枠ごとに入れ替える。
fn prescan_runtime_names(ex: &mut Expander, module: &str, stmts: &[Stmt]) {
    let tags = stmts.iter().filter_map(|st| match st {
        Stmt::TagDef { name, .. } => Some(name.clone()),
        _ => None,
    });
    ex.interp.meta_swap_file(std::rc::Rc::new(crate::meta_home::MetaFile::new(module.to_string(), tags.collect(), names_of(stmts))));
    ex.declared = body_check::metafns_in(&mut stmts.iter()).into_keys().map(|n| (n, false)).collect();
    for st in stmts {
        // ⚠ `const` は展開時に読めるはず（設計書 §1.7）なので**実行時の名前ではない**。
        if matches!(st, Stmt::Const(..)) {
            continue;
        }
        let metafns = body_check::metafns_in(&mut std::iter::once(st));
        crate::decl_names::each_declared_name(st, &mut |n, _, _| {
            ex.runtime_names.insert(n.to_string());
            if let Some(also) = ex.declared.get_mut(n).filter(|_| !metafns.contains_key(n)) {
                *also = true;
            }
        });
    }
}

#[cfg(test)]
mod tests;
