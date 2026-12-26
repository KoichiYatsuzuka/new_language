/// 生成 IR（実行時の表のエントリを引く行は通し番号の `%ArCallbacks` の行に読み替える・[`super::flat_cb_ir`]・3-18）。
fn generate_llvm_module(
    stmts: &[crate::ast::Stmt],
    annotations: &AstAnnotations,
) -> Option<(String, Vec<super::FnExport>)> {
    super::generate_llvm_module(stmts, annotations).map(|(ir, e)| (super::flat_cb_ir(&ir), e))
}
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::type_check::AstAnnotations;

/// テストのクラスをポインタから読み書きしないクラス（型記述子の表を持たない・object_memory_plan.md 3-1 の ⅰ）にする詰め物:
/// [`crate::interpreter::value::DIRECT_SLOT_FIELDS_MAX`] 個の `int` のフィールド（クラスの本体の `{PAD}` に入れる）。
/// コールバックの経路を確かめるテストが使う。⚠ 3-25 の ⅰ の前は private のフィールド 1 つでそうなった（今は private でもポインタから読む）。
fn unslotted_pad() -> String {
    (0..crate::interpreter::value::DIRECT_SLOT_FIELDS_MAX).map(|i| format!("    mut pad{i}: int\n")).collect()
}

/// オーバーロード（明示の `__init__` と自動生成の `__init__`・同名のメソッド・同名の最上位関数）はコンパイルせず、
/// ほかの関数は今までどおりコンパイルする（native_object_access_plan.md 1-8・§0.3 ⑨）。
/// ⚠ 以前は同じ `define` が 2 つでき、clang が落ちてモジュール全体がネイティブにならなかった。
#[test]
fn overloads_are_left_to_the_interpreter() {
    let src = "\
class Box:
    mut w: int
    mut h: int

    fn __init__(mut self, let side: int) -> None:
        self.w = side
        self.h = side

    fn area(let self) -> int:
        return self.w * self.h

    fn scale(mut self, let k: int) -> None:
        self.w = self.w * k

    fn scale(mut self, let kw: int, let kh: int) -> None:
        self.w = self.w * kw
        self.h = self.h * kh

fn twice(let x: int) -> int:
    return x * 2

fn twice(let x: float) -> float:
    return x * 2.0

fn plain(let x: int) -> int:
    return x + 1
";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, exports) = generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");

    let mut defined = std::collections::HashSet::new();
    for line in ir.lines().filter(|l| l.starts_with("define ")) {
        let sym = line.split('@').nth(1).and_then(|s| s.split('(').next()).expect("symbol");
        assert!(defined.insert(sym.to_string()), "duplicate definition of {sym}");
    }
    assert!(defined.contains("plain_impl") && defined.contains("Box__area_impl"), "{defined:?}");
    for overloaded in ["twice_impl", "Box____init___impl", "Box__scale_impl"] {
        assert!(!defined.contains(overloaded), "{overloaded} must not be compiled: {defined:?}");
    }
    let names: Vec<&str> = exports.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"plain") && names.contains(&"area"), "{names:?}");
    assert!(!names.contains(&"twice") && !names.contains(&"__init__") && !names.contains(&"scale"), "{names:?}");
}

/// モジュールの `mut` の変数へ代入・複合代入する関数とメソッドはコンパイルする（full_compile_plan.md 5-2。仮引数・ブロックや `for` の
/// 中で宣言したローカルへの代入も）。モジュールの変数でもローカルでもない名前への代入は、コンパイルしない。
/// ⚠ 以前は大域への `=` を黙って出さず、`+=` は未定義の値（`%_UNDEF`）を読む IR になり（known_bugs.md #23）、その後 5-2 までは
/// 大域へ代入する関数をどれもインタープリターに残していた。
#[test]
fn functions_assigning_module_variables_are_compiled() {
    let src = "\
mut counter = 0
let fixed = 1

fn set_unknown(let v: int) -> None:
    unknown = v

fn set_fixed(let v: int) -> None:
    fixed = v

fn set_c(let v: int) -> None:
    counter = v

fn bump() -> None:
    counter += 1

fn in_block(let v: int) -> None:
    if v > 0:
        counter = v

class Acc:
    mut n: int

    fn record(mut self) -> None:
        counter += 1
        self.n += 1

    fn local(mut self, let k: int) -> int:
        mut s = k
        s += self.n
        return s

fn locals(mut p: int, let n: int) -> int:
    p += 1
    mut acc = 0
    for i in range(n):
        mut sq = i * i
        sq += 1
        acc += sq
    if n > 0:
        mut t = 1
        t = t + acc
        acc = t
    return acc + p

fn read_only() -> int:
    return counter
";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, exports) = generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");
    assert!(!ir.contains("%_UNDEF"), "undefined value in the IR");
    let names: Vec<&str> = exports.iter().map(|e| e.name.as_str()).collect();
    for compiled in ["locals", "read_only", "local", "set_c", "bump", "in_block", "record"] {
        assert!(names.contains(&compiled), "{compiled} must be compiled: {names:?}");
    }
    for left in ["set_unknown", "set_fixed"] {
        assert!(!names.contains(&left), "{left} must not be compiled: {names:?}");
    }
}

/// モジュールの最上位の変数は、DLL が出す表 `ar_globals` の並びのセルを直接読み書きする（full_compile_plan.md 5-2・D-9）。並びは宣言の順で、
/// 関数・クラス・import した名前は入れない。置き場の先頭は関数で 1 回だけ受け取り、数の代入は型の分かる式ならコールバックに渡さない経路を
/// 持つ。同じ名前のローカルはセルに触れない。
#[test]
fn module_variables_live_in_the_cells_of_the_module() {
    let src = "\
mut n: int = 0
let name = \"a\"
mut text = \"\"
mut xs = [1]

class C:
    mut v: int

fn numbers(let k: int) -> int:
    n = k
    n += 2
    return n

fn strings() -> int:
    text += name
    text = \"x\" + name
    return len(text)

fn lists(let k: int) -> None:
    xs = [k]

fn frozen() -> None:
    freeze xs

fn local(let k: int) -> str:
    mut later = \"\"
    for i in range(k):
        later += \"a\"
        later += str(i)
    return later

mut later: int = 0
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let table = ir.lines().find(|l| l.starts_with("@ar_globals = ")).unwrap_or_else(|| panic!("the table is defined:\n{ir}"));
    assert!(table.contains("{ i64 5, [5 x { ptr, i64 }]"), "5 variables: {table}");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |b: &str, n: usize| b.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    // 数: 代入 2 回と読み 2 回。書けないとき（束縛がまだ無い）だけ `CB_STORE_GLOBAL`
    let b = body("numbers");
    assert_eq!((calls(&b, super::CB_STORE_GLOBAL), calls(&b, super::CB_GET_GLOBAL_NUM)), (2, 2), "{b}");
    assert!(b.contains("store i64 ") && b.contains("%_globals = alloca ptr"), "{b}");
    // 文字列: 書き足しと連結は、セルの中身へその場で書く経路を持つ
    let b = body("strings");
    assert_eq!(calls(&b, super::CB_STORE_GLOBAL), 2, "{b}");
    assert_eq!(calls(&body("lists"), super::CB_STORE_GLOBAL), 1);
    assert_eq!(calls(&body("frozen"), super::CB_FREEZE_GLOBAL), 1);
    // 後で宣言する最上位の変数と同じ名前のローカル（ポインタで持つ `str`・`locals` には入らない）
    assert_eq!(calls(&body("local"), super::CB_GLOBALS_BLOCK), 0);
}

/// 値を積まない関数（`pushing_fns` に無い）を `int` / ハンドルを返す直接呼び出しで呼ぶときは、被演算子を複製して
/// いなければ巻き戻さない（copy_alloc_speed_plan.md 7-12・`float` の 9-2 と同じ）。`let` で受ける `mut` の値を
/// 渡す呼び出しは、保存点を複製しうる経路でだけ取り、取ったときだけ巻き戻す（`CallSave::Lazy`）。積む関数は今までどおり
/// 必ず巻き戻す。⚠ 以前は `int` / ハンドルを返す呼び出しと、`let` で受ける `mut` の値を渡す呼び出しが、毎回
/// `ar_arena_save` / `ar_arena_compact` を払っていた。
#[test]
fn calls_of_functions_that_push_nothing_skip_the_arena_rewind() {
    let src = "\
class V:
    mut x: float
    mut tag: str

    fn reset(mut self) -> None:
        self.x = 0.0

fn twice(let n: int) -> int:
    return n * 2

fn same(mut v: V) -> V:
    return v

fn label(let n: int) -> int:
    return len(str(n))

fn peek(let v: V) -> float:
    return v.x

fn grab(let v: V) -> str:
    return v.tag

fn drive(mut v: V, let n: int) -> int:
    mut acc = 0
    mut i = 0
    while i < n:
        acc += twice(i)
        v.reset()
        mut w = same(v)
        acc += label(i)
        i += 1
    return acc

fn copies(mut v: V) -> str:
    let x = peek(v)
    return grab(v)
";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, _) = generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");
    // 呼ぶ側の `_impl` の本体だけを見る（`_tl` の包みも `_impl` を呼ぶが、境界なので巻き戻さない）
    let mut lines: Vec<&str> = Vec::new();
    let mut inside = false;
    for l in ir.lines() {
        if l.starts_with("define ") {
            // ブロックも受け取る仮引数を持つ関数は本体が `_pre`（object_memory_plan.md 3-24 の ⅲ）
            inside = ["@drive_impl(", "@drive_pre(", "@copies_impl(", "@copies_pre("].iter().any(|f| l.contains(f));
        }
        // 呼び出しの状態と中身の取り出し（object_memory_plan.md 4-1 の ⅰ）は数えない
        let status = ["= extractvalue { i64, i64 } ", "= extractvalue { i64, double } ", "= extractvalue { i64, { ptr"].iter().any(|p| l.contains(p));
        if inside && !status {
            lines.push(l);
        }
    }
    let compact_field = format!("i32 0, i32 {}", super::CB_ARENA_COMPACT);
    let is_compact = |l: &str| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&compact_field);
    #[derive(Debug, PartialEq)]
    enum Rewind { None, Always, IfSaved }
    // 呼び出しの直後に巻き戻しがあるか: コールバックを引く 2 行の中なら必ず、保存点の場所が -1 でないかを
    // 比べて分かれた先（8 行の中）なら取ったときだけ
    let rewinds_after = |callee: &str| -> Vec<Rewind> {
        // メソッドはレシーバのブロックを受け取る変種（`_pre`）を呼ぶ（object_memory_plan.md 3-1 の ⅱ）
        let (call, call_pre) = (format!("@{callee}_impl("), format!("@{callee}_pre("));
        lines.iter().enumerate()
            .filter(|(_, l)| (l.contains(&call) || l.contains(&call_pre)) && l.contains(" call "))
            .map(|(i, _)| {
                let near = &lines[i + 1..(i + 3).min(lines.len())];
                let after = &lines[i + 1..(i + 9).min(lines.len())];
                if near.iter().any(|l| is_compact(l)) {
                    Rewind::Always
                } else if after.iter().any(|l| l.contains("icmp ne i64") && l.ends_with(", -1"))
                    && after.iter().any(|l| is_compact(l))
                {
                    Rewind::IfSaved
                } else {
                    Rewind::None
                }
            })
            .collect()
    };
    for (callee, want) in [
        ("twice", Rewind::None),
        ("V__reset", Rewind::None),
        ("same", Rewind::None),
        // `int` を返す関数でも、どの経路でも積む本体（`len(str(n))`）は自分で巻き戻さず、呼ぶ側が囲む（object_memory_plan.md 3-14 の ⅱ）
        ("label", Rewind::Always),
        ("grab", Rewind::Always),
        ("peek", Rewind::IfSaved),
    ] {
        let r = rewinds_after(callee);
        assert!(!r.is_empty(), "{callee}_impl is called directly");
        assert!(r.iter().all(|x| *x == want), "a call of {callee} must rewind {want:?}: {r:?}");
    }
    // `label` の本体には領域が残らない（自分で巻き戻すのをやめて、領域の行を消した）
    let label = ir.split("define internal { i64, i64 } @label_impl(").nth(1).and_then(|b| b.split("\n}\n").next()).expect("label_impl");
    assert!(!label.contains("%_fsr") && !label.contains("@_ar_lazy_"), "{label}");
}

/// このモジュールの `fn` は、仮引数が `mut` の値でも直接呼ぶ。⚠ C の関数が書いた値を変数へ戻す書き直し（`forms.rs` の `written_vars`・
/// open_bugs.md #135）の対象にすると、コールバックの呼び出しになって遅くなる（結果は同じなので `gate/` では分からない）。
#[test]
fn own_functions_with_mut_parameters_are_called_directly() {
    let src = "\
fn bump(mut n: int) -> int:
    n += 1
    return n

fn drive(let k: int) -> int:
    mut i = 0
    while i < k:
        i = bump(i)
    return i

fn through(f: function[mut int]->int, let k: int) -> int:
    mut i = k
    f(i)
    return i
";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, _) = generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");
    let body = |f: &str| ir.split(&format!("define internal {{ i64, i64 }} @{f}_impl(")).nth(1).and_then(|b| b.split("\n}\n").next()).unwrap_or_default().to_string();
    assert!(body("drive").contains(" call { i64, i64 } @bump_impl("), "{}", body("drive"));
    let forms = format!("i32 0, i32 {}\n", super::CB_CALL_FORM);
    assert!(body("through").contains(&forms) && !body("drive").contains(&forms), "{}", body("through"));
}

/// 覚えたポインタ（8-5）は、ポインタを取るコールバックと LLVM の組み込みのほかの `call` を分けて数える。変数の値のブロック（`%_ip_x`）は呼び出しの後も
/// 捨てないが、エラーを積みうる呼び出しの直後にエラーのフラグを見て、積まれていれば空にする（known_bugs.md #26・object_memory_plan.md 3-1 の
/// ⅱ と ⅵ の ②。ⅵ の ② の前は読むたびにフラグを見ていた）。読む所は領域が空のときだけ取り直す。
/// ⚠ 以前は変数へ書いたときだけ捨てていたので、エラーを積んだコールバックの後の書き込みが、ポインタを取り直す
/// コールバック（先に積まれたエラーがあれば空を返す）を通らずにポインタへ書いた。
#[test]
fn remembered_blocks_are_checked_for_errors_after_other_calls() {
    use super::context::{cb_field_of_call, CallKind};
    let mut regs = std::collections::HashMap::new();
    let gep = |n: usize, r: &str| format!("%g{r} = getelementptr inbounds %ArCallbacks, ptr %cb, i32 0, i32 {n}");
    let load = |r: &str| format!("%f{r} = load ptr, ptr %g{r}");
    for (n, r) in [(super::CB_INST_BLOCK, "a"), (super::CB_ATTR_BLOCK, "b"), (14, "c"), (super::CB_NUM_FIELD_PTR, "d"), (super::CB_NUM_FIELD_READ_PTR, "e")] {
        assert_eq!(cb_field_of_call(&gep(n, r), &mut regs), None);
        assert_eq!(cb_field_of_call(&load(r), &mut regs), None);
    }
    let classify = |line: &str, regs: &mut std::collections::HashMap<String, usize>| cb_field_of_call(line, regs);
    assert_eq!(classify("%p = call ptr (i64, ptr, ptr) %fa(i64 %h, ptr @_dcd0, ptr @_ic1)", &mut regs), Some(CallKind::KeepsBlocks));
    assert_eq!(classify("%p = call ptr (i64, ptr, i32, ptr, ptr, ptr) %fb(i64 %h, ptr @_s1)", &mut regs), Some(CallKind::KeepsBlocks));
    for r in ["d", "e"] {
        let line = format!("%p = call ptr (i64, ptr, i32, ptr, i32) %f{r}(i64 %h, ptr @_s1)");
        assert_eq!(classify(&line, &mut regs), Some(CallKind::KeepsBlocks));
    }
    assert_eq!(classify("%v = call i64 (i64, i64) %fc(i64 %h, i64 %i)", &mut regs), Some(CallKind::Other));
    // 実行時の表のエントリ（`%ArRuntime`）も番号で引く。型記述子だけで作る `CB_ALLOC_INSTANCE_DESC`（3-19 の ⅳ）は覚えた子のブロックを捨てる側
    // （作った値をスロットへ書くインラインの格納が、この呼び出しの後で子のブロックの領域が空になることに頼る・`CallKind` の ⚠）
    assert_eq!(cb_field_of_call(&format!("%gz = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 {}", super::CB_ALLOC_INSTANCE_DESC - super::RT_BASE), &mut regs), None);
    assert_eq!(cb_field_of_call("%fz = load ptr, ptr %gz", &mut regs), None);
    assert_eq!(classify("%p = call ptr (ptr, ptr, i64) %fz(ptr @_cd0, ptr @_ic1, i64 0)", &mut regs), Some(CallKind::Other));
    assert_eq!(classify("%v = call double @llvm.sqrt.f64(double %x)", &mut regs), Some(CallKind::KeepsBlocks));
    assert_eq!(classify("%v = call { i64, i64 } @step_impl(i64 %h)", &mut regs), Some(CallKind::Other));
    assert_eq!(classify("call void %unknown(i64 %h)", &mut regs), Some(CallKind::Other));
    assert_eq!(classify("store ptr null, ptr %_ip_p", &mut regs), None);

    let src = "\
class P:
    mut x: float
    mut y: float

fn after(mut p: P, let xs: list[int]) -> P:
    p.y = 1.0
    let k = xs[5]
    p.y = 3.0
    return p
";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, _) = generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");
    let start = body_start(&ir, "after").expect("after is defined");
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let mut regs = std::collections::HashMap::new();
    let (mut kept, mut others) = (0, 0);
    for (i, line) in body.iter().enumerate() {
        let next = body.get(i + 1).copied().unwrap_or("");
        match cb_field_of_call(line.trim_start(), &mut regs) {
            Some(CallKind::KeepsBlocks) => kept += 1,
            // 変数の値のブロックは呼び出しの後も捨てない（object_memory_plan.md 3-1 の ⅱ）。失敗したらブロックを使う前に抜ける（4-3 の ⅰ）:
            // 直後に戻り値を失敗の値と比べて分かれる
            Some(CallKind::Other) => {
                assert!(!next.contains("store ptr null, ptr %_ip_p"), "kept after {line}");
                // 失敗しうるもの（ハンドルを返す添字）だけ確かめる（値 0 の巻き戻しは失敗しない）
                if line.contains("= call i64 (") && !line.contains("(i64 0, ") {
                    let after = body[i + 1..(i + 6).min(body.len())].join("\n");
                    assert!(after.contains("= icmp eq i64 ") && after.contains(", -2") && after.contains("br i1 "), "checked after {line}:\n{after}");
                    others += 1;
                }
            }
            None => {}
        }
    }
    assert!(kept >= 1, "the block of p is taken by CB_INST_BLOCK:\n{}", body.join("\n"));
    assert!(others >= 1, "the subscript is another call:\n{}", body.join("\n"));
    // 覚えたポインタを読む所は、領域が空なら取り直す
    // 取り直して領域へ書く所（`store ptr %_rN, ptr %_ip_p`）ごとに、その前で領域が空かを見ている
    let refetches: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim_start().starts_with("store ptr %_r") && l.ends_with(", ptr %_ip_p"))
        .map(|(i, _)| i)
        .collect();
    assert!(refetches.len() >= 2, "both writes use the remembered block:\n{}", body.join("\n"));
    for i in &refetches {
        let window = body[i.saturating_sub(10)..*i].join("\n");
        assert!(window.contains("= load ptr, ptr %_ip_p") && window.contains("= icmp eq ptr "), "checked for an empty slot:\n{window}");
    }
    // スレッドのエラーのフラグはどこでも読まない
    assert!(!body.iter().any(|l| l.contains("load atomic i32")), "{}", body.join("\n"));
}

/// 入れ子のレシーバ `h.v` のポインタは（変数, 属性）ごとに 1 つの領域に覚え、領域が空のときだけ `CB_ATTR_BLOCK` を呼ぶ
/// （copy_alloc_speed_plan.md 7-13）。親 `H` はフィールドが多い（`unslotted_pad`・表を持たず、子を親のスロットから読む経路
/// （object_memory_plan.md 3-1 の ⅰ・`slot_classes_take_the_direct_paths`）に入らない）。親の変数へ書いたときと、ポインタを取るコールバックのほかの呼び出しの後で捨てる。
/// ⚠ 以前は `h.v.x` を読むたびに `CB_ATTR_BLOCK` を呼んでいた（`Body.bounce` は 1 回の呼び出しで 6 回）。
#[test]
fn nested_receiver_blocks_are_remembered_per_variable_and_field() {
    use super::context::{cb_field_of_call, CallKind};
    let src = "\
class V:
    mut x: float
    mut y: float

class H:
    mut v: V
    mut w: V
    mut tag: str
{PAD}
fn reads(let h: H) -> float:
    return h.v.x + h.v.y + h.v.x + h.w.x

fn rebinds(mut h: H, mut k: H) -> float:
    let a = h.v.x
    h = k
    return a + h.v.x
";
    let src = src.replace("{PAD}", &unslotted_pad());
    let tokens = Lexer::new(&src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    // 入れ子のレシーバの直接の経路は、`h.v.x` が `float` だという型検査の注釈を要る（`--compile` と同じ入口）
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> Vec<String> {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").map(str::to_string).collect()
    };
    // `CB_ATTR_BLOCK` の呼び出しごとに、結果を書いた領域（`store ptr %r, ptr %_apN`）
    let attr_block_slots = |body: &[String]| -> Vec<String> {
        let mut regs = std::collections::HashMap::new();
        let mut slots = Vec::new();
        for (i, line) in body.iter().enumerate() {
            let l = line.trim_start();
            if cb_field_of_call(l, &mut regs) == Some(CallKind::KeepsBlocks) && l.contains(" = call ptr (i64, ptr, i32,") {
                let dst = l.split(" = ").next().unwrap();
                let next = body[i + 1].trim_start();
                let slot = next
                    .strip_prefix(&format!("store ptr {dst}, ptr "))
                    .unwrap_or_else(|| panic!("the block of {l} is remembered: {next}"));
                slots.push(slot.to_string());
            }
        }
        slots
    };
    let reads = body_of("reads");
    let slots = attr_block_slots(&reads);
    assert_eq!(slots.len(), 4, "one fetch per read site:\n{}", reads.join("\n"));
    let distinct: std::collections::BTreeSet<&String> = slots.iter().collect();
    assert_eq!(distinct.len(), 2, "h.v and h.w each have one slot: {slots:?}");
    assert!(slots.iter().all(|s| s.starts_with("%_ap")), "{slots:?}");
    // 読み出しの前は領域を見て、空のときだけ呼ぶ
    let v_slot = &slots[0];
    let loads = reads.iter().filter(|l| l.trim_start().contains(&format!("= load ptr, ptr {v_slot}"))).count();
    assert!(loads >= 3 * 2, "every read of h.v loads the slot (before and after the fetch): {loads}");

    let rebinds = body_of("rebinds");
    let slots = attr_block_slots(&rebinds);
    assert!(!slots.is_empty(), "h.v is remembered:\n{}", rebinds.join("\n"));
    let slot = &slots[0];
    let store_h = rebinds
        .iter()
        .position(|l| l.trim_start().starts_with("store i64 ") && l.ends_with(", ptr %_al_h"))
        .and_then(|first| {
            rebinds.iter().enumerate().skip(first + 1).find(|(_, l)| {
                l.trim_start().starts_with("store i64 ") && l.ends_with(", ptr %_al_h")
            })
        })
        .map(|(i, _)| i)
        .expect("h = k stores into h");
    assert_eq!(rebinds[store_h + 1].trim_start(), format!("store ptr null, ptr {slot}"), "h = k drops h.v");
}

/// 数でないフィールドを混ぜたクラス（スロットのレイアウトのクラス）も、数のフィールドをポインタから読み書きする
/// （object_memory_plan.md 3-1 の ⅰ）。クラスの型記述子の表を出し、先に定義したクラスのフィールド（`h.v`）の子は親のスロットから
/// 読んで子のバイト 8〜15 を照合のセルと比べる。後に定義したクラスのフィールド（`h.later`・Val のスロット）は従来の経路。
/// ⚠ 以前は全フィールドが数のクラス（raw レイアウト）だけが表を持ち、`h.m` は名前で引くコールバックを通っていた。
#[test]
fn slot_classes_take_the_direct_paths() {
    let src = "\
class V:
    mut x: float
    mut y: float

    fn add(mut self, let o: V) -> None:
        self.x = self.x + o.x

class H:
    mut tag: str
    mut v: V
    mut u: V
    mut m: float
    mut n: int
    mut later: L

class L:
    mut w: float

fn reads(mut h: H) -> float:
    return h.m + float(h.n) + h.v.x

fn writes(mut h: H, let a: float) -> None:
    h.m = a
    h.n += 1
    h.v.y = a

fn via_later(mut h: H) -> float:
    return h.later.w

fn adds(mut h: H) -> None:
    h.v.add(h.u)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> Vec<String> {
        // ポインタで受け取る仮引数を持つ関数（object_memory_plan.md 3-10 の ⅶ）は本体が `_pre`（`_impl` は包み）
        let def = |v: &str| ir.lines().position(|l| l.starts_with("define") && l.contains(&format!("@{f}_{v}(")));
        let line = def("pre").or_else(|| def("impl")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        let start = ir.lines().take(line).map(|l| l.len() + 1).sum::<usize>();
        ir[start..].lines().take_while(|l| *l != "}").map(str::to_string).collect()
    };
    assert!(
        ir.lines().any(|l| l.starts_with("@_dcd") && l.contains("i64 1, i64 6, [6 x")),
        "H (6 fields) has a class description table:\n{ir}"
    );
    let reads = body_of("reads");
    assert!(
        reads.iter().any(|l| l.contains("load atomic i64, ptr @_ic")),
        "h.v is read from the slot of h and checked against the cell:\n{}",
        reads.join("\n")
    );
    // 子を親のスロットから読むレシーバは、同じ親から 2 つ取ってもまとめずに 1 つずつ読む（`CB_ATTR_BLOCKS` を使わない）
    let adds = body_of("adds");
    let gep = |n: usize| format!(", i32 0, i32 {n}");
    assert!(!adds.iter().any(|l| l.ends_with(&gep(super::CB_ATTR_BLOCKS))), "{}", adds.join("\n"));
    assert!(adds.iter().filter(|l| l.contains("load atomic i64, ptr @_ic")).count() >= 2, "{}", adds.join("\n"));
    let writes = body_of("writes");
    let direct_stores = writes
        .iter()
        .filter(|l| {
            let t = l.trim_start();
            (t.starts_with("store double %") || t.starts_with("store i64 %")) && t.contains(", ptr %_r") && t.ends_with("align 8")
        })
        .count();
    assert!(direct_stores >= 3 * 2, "h.m, h.n and h.v.y are written at their addresses (value + flags):\n{}", writes.join("\n"));
    let later = body_of("via_later");
    assert!(
        !later.iter().any(|l| l.contains("load atomic i64, ptr @_ic")),
        "a field of a class defined later is not read from the slot:\n{}",
        later.join("\n")
    );
}

/// int のあふれ・0 での割り算のエラーを積みうるメソッドもポインタで呼ぶ変種を持つ（object_memory_plan.md 3-1 の ⅵ の ④ の ②）。本体は
/// エラーを積むコールバック（`CB_INT_OVERFLOW` / `CB_ZERO_DIV`）だけを呼んですぐフラグを返し、呼ぶ側（本体の中の呼び出しも）は戻り値の
/// フラグ（`-2`）を見てからエラーのフラグを見る。ほかのコールバックを使うメソッドには今までどおり作らない。
/// ⚠ 以前は `n += 1` のあふれの確かめ（コールバック）だけで変種を捨て、k1 の `bounce` / `step` が毎回今までの呼び出しだった。
#[test]
fn methods_that_may_overflow_get_a_block_variant() {
    let src = "class C:
    mut name: str
    mut n: int

    fn bump(mut self, let d: int) -> int:
        self.n += d
        return self.n

    fn twice(mut self, let d: int) -> int:
        let a = self.bump(d)
        return a + self.bump(d)

    fn ratio(let self, let d: int) -> int:
        return self.n // d

    fn loud(let self) -> int:
        print(\"x\")
        return self.n

fn drive(mut c: C) -> int:
    return c.twice(1) + c.ratio(2)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |head: &str| -> Option<String> {
        let start = ir.find(head)?;
        Some(ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("
"))
    };
    let bump = body_of("define internal { i64, i64 } @C__bump_blk(ptr %_bp_self, i64 %_fph1)").expect("bump has a block variant");
    assert!(bump.contains(&format!("i32 0, i32 {}
", super::CB_INT_OVERFLOW)), "bump raises through the overflow callback:
{bump}");
    let twice = body_of("define internal { i64, i64 } @C__twice_blk(ptr %_bp_self, i64 %_fph1)").expect("twice has a block variant");
    let at = twice.find("= call { i64, i64 } @C__bump_blk(").unwrap_or_else(|| panic!("{twice}"));
    assert!(twice[at..].lines().take(5).any(|l| l.contains("= icmp ne i64 ") && l.ends_with(", 0")), "twice checks the status after bump:
{twice}");
    assert!(ir.contains("define internal { i64, i64 } @C__ratio_blk("), "the floor division helper is allowed");
    assert!(!ir.contains("@C__loud_blk"), "print is still a callback that drops the variant");
    // `c` はポインタで呼ぶ変種のレシーバにだけ使う `mut` 仮引数なので、本体は `_pre`（object_memory_plan.md 3-10 の ⅷ）
    let drive = body_of("@drive_pre(").or_else(|| body_of("@drive_impl(")).expect("drive is compiled");
    let at = drive.find("= call { i64, i64 } @C__twice_blk(").unwrap_or_else(|| panic!("{drive}"));
    assert!(drive[at..].lines().take(5).any(|l| l.contains("= icmp ne i64 ") && l.ends_with(", 0")), "drive checks the status after twice:
{drive}");
    assert!(drive.contains("call { i64, i64 } @C__ratio_blk("), "{drive}");
}

/// スロットを持つクラス（文字列のスロットがあり raw レイアウトでない）のメソッドもポインタで呼ぶ変種を持つ（object_memory_plan.md 3-1 の ⅵ の ④）。
/// `let self` はブロックのポインタで受け、`self.v`（子のインスタンスのスロット）はスロットから子のポインタを読み、本体の中の呼び出しもポインタで呼ぶ変種を
/// 呼ぶ。`self` のメソッドを呼ぶメソッドは、呼ぶ先がたどる子も確かめるオブジェクトに含める。呼ぶ側は子のバイト 8〜15 をセルと比べ、子の初期化のフラグ
/// （書くなら不変のフラグも）を確かめる。レシーバが属性で子をたどるメソッドはポインタで呼ばない。
/// ⚠ 以前は raw レイアウトのクラスのメソッドだけが候補で、本体の中の呼び出しがあると変種を作らなかった。
#[test]
fn methods_of_slot_classes_get_a_block_variant() {
    use crate::interpreter::value::block;
    let src = "class V:
    mut x: float
    mut y: float

    fn dot(let self, let o: V) -> float:
        return self.x * o.x + self.y * o.y

class B:
    mut name: str
    mut v: V
    mut m: float

    fn energy(let self) -> float:
        return 0.5 * self.m * self.v.dot(self.v)

    fn twice(let self) -> float:
        return self.energy() * 2.0

    fn push(mut self, let d: float) -> None:
        self.v.x += d

class Holder:
    mut tag: str
    mut b: B

fn drive(mut b: B, mut h: Holder) -> float:
    b.push(1.0)
    return b.twice() + h.b.energy()
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |head: &str| -> Option<Vec<String>> {
        let start = ir.find(head)?;
        Some(ir[start..].lines().take_while(|l| *l != "}").map(str::to_string).collect())
    };
    // 呼ばれる側: `let self` もポインタで受け、本体はほかのポインタで呼ぶ変種だけを呼ぶ
    let energy = body_of("define internal { i64, double } @B__energy_blk(ptr %_bp_self)").expect("energy has a block variant").join("
");
    assert!(energy.contains("call { i64, double } @V__dot_blk(double "), "{energy}");
    let twice = body_of("define internal { i64, double } @B__twice_blk(ptr %_bp_self)").expect("twice has a block variant").join("
");
    assert!(twice.contains("call { i64, double } @B__energy_blk(ptr %_bp_self)"), "{twice}");
    let push = body_of("define internal { i64, i64 } @B__push_blk(ptr %_bp_self, double %_fph1)").expect("push has a block variant").join("
");
    for b in [&energy, &twice, &push] {
        assert!(b.lines().filter(|l| l.contains(" call ")).all(|l| l.contains("_blk(")), "only block variants are called:
{b}");
    }
    // 呼ぶ側: 子のバイト 8〜15 をセルと比べ、子の初期化のフラグ（`push` は不変のフラグも）を見てから呼ぶ
    // レシーバはポインタで呼ぶ変種のレシーバにだけ使う `mut` 仮引数なので、本体は `_pre`（object_memory_plan.md 3-10 の ⅷ）
    let drive = body_of("@drive_pre(").or_else(|| body_of("@drive_impl(")).expect("drive is compiled").join("
");
    assert!(drive.contains("call { i64, i64 } @B__push_blk(ptr "), "{drive}");
    assert!(drive.contains("call { i64, double } @B__twice_blk(ptr "), "{drive}");
    let child_init = (block::init_bit(0) | block::init_bit(1)) as i64;
    let child_imm = (block::init_bit(0) | block::init_bit(1) | block::IMMUTABLE) as i64;
    assert!(drive.contains(&format!(", {child_imm}
")), "push checks the child's immutable flag:
{drive}");
    assert!(drive.contains(&format!(", {child_init}
")), "twice checks the child's init bits:
{drive}");
    // レシーバが属性（`h.b`）で子をたどるメソッドはポインタで呼ばない
    assert_eq!(drive.matches("@B__energy_blk(").count(), 0, "h.b.energy() keeps the old call:
{drive}");
}

/// raw レイアウトのクラスのメソッドは、ポインタで呼ぶ変種（`@X_blk`）を持つ（copy_alloc_speed_plan.md 7-14）。`mut self` は
/// ポインタ、`let self` と `let` のクラスの仮引数は数値のフィールドの生値で受け、本体は何も呼ばない。コールバックを使う
/// メソッドには作らない。呼ぶ側は、ポインタが空でない・全フィールドの初期化のフラグ・`mut self` なら不変のフラグ・ガード付きの
/// レシーバならクラスの型記述子（ブロックのバイト 8〜15）を確かめてから呼び、外れたら今までの呼び出し（`_impl`）。
/// ⚠ 以前は `h.v.bump(1.0)` が `h.v` をアリーナに積み、ガード・文脈の切り替え・呼ばれた側のポインタの取得を通っていた。
#[test]
fn methods_of_raw_classes_get_a_block_variant() {
    use crate::interpreter::value::block;
    let src = "\
class V:
    mut x: float
    mut y: float

    fn bump(mut self, let k: float) -> None:
        self.x = self.x + k

    fn dot(let self, let o: V) -> float:
        return self.x * o.x + self.y * o.y

    fn loud(let self) -> float:
        print(\"x\")
        return self.x

class H:
    mut v: V
    mut w: V
    mut name: str

fn drive(mut h: H) -> float:
    h.v.bump(1.0)
    let a = h.v.dot(h.w)
    let b = h.v.loud()
    return a + b
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |head: &str| -> Option<Vec<String>> {
        let start = ir.find(head)?;
        Some(ir[start..].lines().take_while(|l| *l != "}").map(str::to_string).collect())
    };
    // 呼ばれる側: 並びのとおりの変種があり、本体は何も呼ばない
    let bump = body_of("define internal { i64, i64 } @V__bump_blk(ptr %_bp_self, double %_fph1)").expect("bump has a block variant");
    let dot = body_of("define internal { i64, double } @V__dot_blk(double %_fp_self__x, double %_fp_self__y, double %_fp_o__x, double %_fp_o__y)")
        .expect("dot has a block variant");
    for b in [&bump, &dot] {
        assert!(!b.iter().any(|l| l.contains(" call ")), "a block variant calls nothing:\n{}", b.join("\n"));
    }
    // `self.x = ..` はポインタの `x` の位置（先頭の 8 バイトの後）へそのまま書く
    let x_at = format!("getelementptr inbounds i8, ptr %_bp_self, i64 {}", block::FIELDS_OFFSET);
    assert!(bump.iter().any(|l| l.contains(&x_at)), "bump writes x at the block:\n{}", bump.join("\n"));
    assert!(bump.iter().any(|l| l.trim_start().starts_with("store double")), "{}", bump.join("\n"));
    assert!(!ir.contains("@V__loud_blk"), "loud uses a callback, so it has no block variant");

    // 呼ぶ側: 高速パスで `_blk` を呼び、低速パスに今までの `_impl` を残す
    // `v` はブロックも受け取る仮引数なので本体は `_pre`（object_memory_plan.md 3-24 の ⅲ）
    let drive = body_of("@drive_pre(").expect("drive is compiled").join("\n");
    assert!(drive.contains("call { i64, i64 } @V__bump_blk(ptr "), "{drive}");
    assert!(drive.contains("call { i64, double } @V__dot_blk(double "), "{drive}");
    assert!(drive.contains("@V__bump_pre(") && drive.contains("@V__dot_pre("), "the slow paths remain:\n{drive}");
    // 検査: 全フィールドの初期化のフラグ（2 つ）・`mut self` は不変のフラグも（flags の 8 バイト）・ガード付きのレシーバのクラスの型記述子（バイト 8〜15）
    let init = (block::init_bit(0) | block::init_bit(1)) as i64;
    let with_imm = (block::init_bit(0) | block::init_bit(1) | block::IMMUTABLE) as i64;
    assert!(drive.contains(&format!(", {with_imm}\n")), "bump checks the immutable flag:\n{drive}");
    assert!(drive.contains(&format!(", {init}\n")), "dot checks the init bits:\n{drive}");
    assert!(
        drive.contains(&format!(", i64 {}\n", block::FLAGS_OFFSET)),
        "the flags word is read at its offset:\n{drive}"
    );
    assert!(
        drive.contains(&format!(", i64 {}\n", block::CLASS_OFFSET)),
        "the guarded receiver's class (word 1) is compared:\n{drive}"
    );
}

/// `for` の反復の終わりに残す値が無いループは、アリーナの巻き戻しを次の反復の頭の取り出し（`CB_ITER_NEXT_AT`）にまとめる
/// （copy_alloc_speed_plan.md 7-15）: ループに入る所で見出しの場所を -1 にしてから保存点を書き、戻り口では何も呼ばない。
/// 残す値（ハンドルのローカル）があるループは、今までどおり戻り口で `CB_COMPACT_MANY`（領域は -1 のまま）。
/// ⚠ 以前は 1 回に `CB_ITER_NEXT` と `CB_COMPACT_MANY` の 2 回のコールバックを呼んでいた。
#[test]
fn for_loops_rewind_at_the_next_element_when_nothing_is_kept() {
    let src = "\
class C:
    mut n: int
    mut tag: str

fn total(let cs: list[C]) -> int:
    mut s = 0
    for c in cs:
        s += len(c.tag.upper())
    return s

fn keep(let cs: list[C]) -> list[str]:
    mut seen = \"\"
    for c in cs:
        seen = c.tag
    return [seen]

fn keep_slot(let cs: list[C]) -> str:
    mut seen = \"\"
    for c in cs:
        seen = c.tag + \"!\"
    return seen
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let field = |n: usize| format!("i32 0, i32 {n}\n");
    let slot_of = |body: &str| -> String {
        let at = body.find("store i64 -1, ptr %_itsave").expect("the header's slot is reset before the loop");
        let rest = &body[at + "store i64 -1, ptr ".len()..];
        rest.split(|c: char| c == '\n').next().unwrap().to_string()
    };
    let stores_into = |body: &str, slot: &str| body.lines().filter(|l| l.trim_start().starts_with("store i64 ") && l.ends_with(&format!(", ptr {slot}"))).count();

    let total = body_of("total");
    assert!(total.contains(&field(super::CB_ITER_NEXT_AT)), "{total}");
    assert!(!total.contains(&field(super::CB_COMPACT_MANY)), "nothing is kept, so no rewind at the latch:\n{total}");
    let slot = slot_of(&total);
    assert_eq!(stores_into(&total, &slot), 2, "-1, then the save point taken when the loop starts:\n{total}");

    let keep = body_of("keep");
    assert!(keep.contains(&field(super::CB_ITER_NEXT_AT)), "{keep}");
    assert!(keep.contains(&field(super::CB_COMPACT_MANY)), "`seen` is kept at the latch:\n{keep}");
    let slot = slot_of(&keep);
    assert_eq!(stores_into(&keep, &slot), 1, "the header's slot stays -1:\n{keep}");

    // 連結を束縛する `str` のローカルはポインタで持ち（object_memory_plan.md 3-13 の ⅰ）、領域へ書くので、反復の終わりに残す値が無い
    let keep_slot = body_of("keep_slot");
    assert!(keep_slot.contains("call void @_ar_concat_into("), "{keep_slot}");
    assert!(!keep_slot.contains(&field(super::CB_COMPACT_MANY)), "nothing is kept at the latch:\n{keep_slot}");
}

/// `for` はループに入るときに `CB_ITER_BEGIN` で要素のハンドルの配列（ポインタと個数）を受け取り、反復ごとにレイアウトを読む
/// （copy_alloc_speed_plan.md 7-20）。1 つずつ取る `CB_ITER_NEXT_AT` は個数が -1（集合・ジェネレータなど）の経路だけ。
/// 本体が値を積み、反復の終わりに残す値が無いループは、並びの経路の見出しで保存点まで巻き戻す（`CB_ARENA_COMPACT(0, ..)`）。
/// 文の `for` も式の `for` も同じ。⚠ 以前は入口が `CB_ITER_FROM` で、1 反復ごとに `CB_ITER_NEXT_AT` を呼んでいた。
#[test]
fn for_loops_read_the_handle_run_without_a_callback_per_round() {
    let src = "\
class C:
    mut n: int
    mut tag: str

fn count(let cs: list[C]) -> int:
    mut k = 0
    for c in cs:
        k += 1
    return k

fn total(let cs: list[C]) -> int:
    mut s = 0
    for c in cs:
        s += len(c.tag.upper())
    return s

fn doubled(let xs: list[str]) -> list[str]:
    return for x in xs ->list[str]:
        loop_yield x
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let field = |n: usize| format!("i32 0, i32 {n}\n");
    for f in ["count", "total", "doubled"] {
        let body = body_of(f);
        // 要素がこのモジュールのクラス（`C`）で、本体がループ変数を属性にしか使わないなら、要素を積まない入口（object_memory_plan.md
        // 3-1 の ⅱ の ⑤・領域は 32 バイト）
        // `list[C]` の仮引数はポインタで受け取るので、スロットのポインタで入る経路（`iter_begin_pinned_at`・object_memory_plan.md 3-11 の ⅹ）
        let (begin, words) = if f == "doubled" { (super::CB_ITER_BEGIN, 2) } else { (super::CB_ITER_BEGIN_PINNED_AT, 4) };
        assert_eq!(body.matches(&field(begin)).count(), 1, "{f}:\n{body}");
        assert_eq!(body.matches(&field(super::CB_ITER_NEXT_AT)).count(), 1, "only the one-at-a-time path:\n{body}");
        assert!(body.contains("= getelementptr inbounds i64, ptr "), "the round reads the run:\n{body}");
        assert!(body.contains(&format!("= alloca [{words} x i64]")), "the run's address and count come back through memory:\n{body}");
    }
    // 本体が積まない: 並びの経路の巻き戻しは出すが、領域は -1 のまま（LLVM が畳む）
    let count = body_of("count");
    let slot = count.split("store i64 -1, ptr ").nth(1).and_then(|r| r.lines().next()).expect("the header's slot").to_string();
    let stores = count.lines().filter(|l| l.trim_start().starts_with("store i64 ") && l.ends_with(&format!(", ptr {slot}"))).count();
    assert_eq!(stores, 1, "{count}");
    // 本体が積み、残す値が無い: 保存点を場所へ書き、並びの経路の見出しで巻き戻す
    let total = body_of("total");
    let slot = total.split("store i64 -1, ptr ").nth(1).and_then(|r| r.lines().next()).expect("the header's slot").to_string();
    let stores = total.lines().filter(|l| l.trim_start().starts_with("store i64 ") && l.ends_with(&format!(", ptr {slot}"))).count();
    assert_eq!(stores, 2, "-1, then the save point:\n{total}");
    assert!(total.contains(&field(super::CB_ARENA_COMPACT)) && total.contains("(i64 0, i64 %"), "{total}");
}

/// 文字列の連結の連なりは 1 回のコールバック（speed_plan.md 2-2）: リテラル・数を積まず、途中の文字列を作らない。`s += ..` も。
/// 文字列と言えない `+` は従来の経路。
#[test]
fn concatenations_are_one_call() {
    let src = "\
fn chain(let a: str, let n: int, let x: float) -> str:
    return a + \"#\" + str(n) + (\":\" + str(x)) + f\"{a}/{n}\"

fn loops(let words: list[str]) -> str:
    mut s = \"\"
    for w in words:
        s += w + \",\"
    return s

fn other(let a: list[int], let b: list[int], let x: Any) -> Any:
    let t = \"v:\" + str(x)
    return [a + b, t]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    let body = body_of("chain");
    // 連結と、その失敗の経路がエラースタックへ足す枠
    assert_eq!(body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks")).count(), 2, "{body}");
    assert_eq!(uses(&body, super::CB_PUSH_FRAME), 1, "{body}");
    // `chain` は `-> str` で最後が値の `return` なので、呼ぶ側の領域 `%_rs` へ書く（3-13 の ⅲ・部分に `a` のハンドルがあるので 150）
    assert_eq!(uses(&body, super::CB_STR_CONCAT_INTO_H), 1, "{body}");
    assert!(body.contains("alloca [8 x { i64, i64, i64 }]"), "eight parts:\n{body}");
    // `s` はポインタで持つ `str` のローカル（object_memory_plan.md 3-13 の ⅰ）: `s += ..` は領域へ書く 1 回。`w` は借りた `str` の領域
    // （3-21 の ⅳ）なので部分にハンドルが無く 149（もう 1 つは呼ぶ側の領域への `return s`。`mut s = ""` はリテラルのボックスを置く・3-21 の ⅹ）
    let body = body_of("loops");
    assert_eq!(
        (body.matches("call void @_ar_concat_into(").count(), uses(&body, super::CB_STR_CONCAT_INTO_H), uses(&body, super::CB_STR_CONCAT), uses(&body, super::CB_BINOP)),
        (2, 0, 0, 0),
        "{body}"
    );
    assert_eq!(body.matches("call void @_ar_str_lit_into(").count(), 1, "{body}");
    let body = body_of("other");
    assert_eq!((uses(&body, super::CB_STR_CONCAT), uses(&body, super::CB_CALL_FAST_BUILTIN)), (1, 1), "{body}");
    assert_eq!(uses(&body, super::CB_BINOP), 1, "the lists:\n{body}");
}

/// 組み込みの値のメソッドは番号で呼ぶ（speed_plan.md 2-4）。リストへの数の追加はボックスを作らず、何も積まないので、ループの反復の終わりに
/// 巻き戻しも要らない。レシーバの型が分からない・クラスの呼び出しは従来の経路。
#[test]
fn builtin_methods_are_called_by_number() {
    let src = "\
class Bag:
    mut n: int
    fn touch(let self) -> int:
        return 1

fn nums(let n: int) -> list[float]:
    mut xs: list[float] = []
    mut i = 0
    while i < n:
        xs.append(float(i))
        i += 1
    return xs

fn values(let s: str, mut b: Bag) -> list[Any]:
    mut xs: list[Any] = []
    xs.append(s)
    xs.append(s == \"a\")
    xs.append(b)
    xs.pop()
    return xs

fn texts(let s: str) -> str:
    return \"-\".join(s.upper().split(\",\")).replace(\"a\", \"b\")

fn other(let x: Any, let s: str, mut d: dict[str, int]) -> Any:
    return [s.title(), d.setdefault(\"k\", 1)]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    // `xs` はポインタで持つ数の `list`（object_memory_plan.md 3-11 の ⅰ）: 追加はスロットのポインタの経路（インラインの書き込み・外れたら `list_push_num_at`）
    let body = body_of("nums");
    assert_eq!((uses(&body, super::CB_LIST_PUSH_NUM_AT), uses(&body, super::CB_MAKE_FLOAT)), (1, 0), "{body}");
    assert_eq!(uses(&body, super::CB_ARENA_COMPACT), 0, "nothing to rewind:\n{body}");
    let body = body_of("values");
    assert_eq!((uses(&body, super::CB_LIST_PUSH), uses(&body, super::CB_CALL_METHOD_FAST)), (3, 1), "{body}");
    let body = body_of("texts");
    assert_eq!(uses(&body, super::CB_CALL_METHOD_FAST), 2, "{body}");
    // 文字列のリテラルの引数（`split(",")`・`replace("a", "b")`）は作らずにポインタで渡す。作るのはレシーバの `"-"` だけ（2-29）
    assert_eq!((uses(&body, super::CB_CALL_METHOD_FAST_LIT), uses(&body, super::CB_MAKE_STR_IC)), (2, 1), "{body}");
    assert!(ir.contains("= internal global { i64, ptr, i64 } { i64 0, ptr @"), "the literal sites:\n{ir}");
    for f in ["nums", "values", "texts"] {
        assert_eq!(uses(&body_of(f), super::CB_CALL_METHOD_IC), 0, "{f}");
    }
    assert_eq!(uses(&body_of("other"), super::CB_CALL_METHOD_IC), 2, "methods without a number");
}

/// モジュールの `const`・大域・単項の演算（speed_plan.md 2-14）: 前に宣言した `const` の数は定数、数の大域はボックスなしで、ほかの大域は
/// 箇所のセルで読む。`-x` / `~n` は命令 1 つ。
#[test]
fn constants_and_globals() {
    let src = "\
fn early() -> int:
    return LATE
const K = 3
const H: float = 0.5
const ON = True
mut level: float = 1.0
mut count: int = 1
let names = [\"a\"]
const LATE = 9

fn consts(let n: int) -> float:
    mut t = 0.0
    mut i = 0
    while i < K:
        t += H * float(n)
        i += 1
    return -t + float(~n) + float(-K)

fn globals(let i: int) -> float:
    if ON:
        return level + float(count)
    return 0.0

fn others(let i: int) -> str:
    let f = repr
    return names[i] + f(min(count, 2))

fn hidden(let K: int) -> int:
    return -K
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    // 定数と単項の演算だけ: コールバックを呼ばない（typed 変種も作れる）。int のあふれの外れ側（`OverflowError`・open_bugs.md の #22）
    // だけは呼ぶ
    let body = body_of("consts");
    let other_callbacks = |body: &str| {
        body.lines()
            .filter(|l| {
                l.contains("getelementptr inbounds %ArCallbacks")
                    && !l.ends_with(&format!(", i32 {}", super::CB_INT_OVERFLOW))
                    // エラースタックへ枠を足す（あふれの外れ側の経路・object_memory_plan.md 4-2 の ⅰ）
                    && !l.ends_with(&format!(", i32 {}", super::CB_PUSH_FRAME))
            })
            .count()
    };
    assert_eq!(other_callbacks(&body), 0, "{body}");
    assert!(body.contains("fneg double") && body.contains("xor i64"), "{body}");
    assert!(ir.contains("@consts_typed(") || ir.contains("@consts_fast("), "a typed entry");
    let body = body_of("hidden");
    assert!(body.contains("@llvm.ssub.with.overflow.i64(i64 0, i64 %"), "the parameter, not the constant:\n{body}");
    // 数の大域はボックスなし。後で宣言する名前は型が付かないので、セルで読む（定数にもしない）
    let body = body_of("globals");
    assert_eq!((uses(&body, super::CB_GET_GLOBAL_NUM), uses(&body, super::CB_GET_GLOBAL_IC)), (2, 0), "{body}");
    let body = body_of("early");
    assert_eq!((uses(&body, super::CB_GET_GLOBAL_NUM), uses(&body, super::CB_GET_GLOBAL_IC)), (0, 1), "{body}");
    // ほかの大域・組み込みの値はセルで
    let body = body_of("others");
    assert_eq!((uses(&body, super::CB_GET_GLOBAL_NUM), uses(&body, super::CB_GET_GLOBAL_IC)), (1, 2), "{body}");
}

/// 数の変換・`len` などは名前で引かない（speed_plan.md 2-13）: 数どうしは命令 1 つ、ほかは番号で呼ぶ。モジュールの最上位か局所に
/// 同じ名前があれば、従来の経路。
#[test]
fn builtins_are_called_by_number() {
    let src = "\
fn numbers(let i: int, let x: float) -> float:
    let n = int(x) + int(i > 1) + int(i)
    if bool(x):
        return float(n)
    return float(i) + float(x > 2.0)

fn texts(let s: str, let x: float, let i: int) -> str:
    let n = int(s) + ord(s)
    let f = float(s)
    let t = [str(x), str(i), str(n == 1), format(s)]
    return t[0]

fn any_values(let a: Any, let b: Any) -> list[Any]:
    return [abs(a), min(a, b), len(a), str(a), chr(3), sqrt(b)]

fn other(let a: Any) -> Any:
    return repr(a)

fn max(let a: int, let b: int) -> int:
    return a

fn shadowed(let int: float, let a: int) -> float:
    return int + float(max(a, 2))

fn local(let s: Any) -> Any:
    return bool(s)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    // 数どうし: コールバックを 1 つも呼ばない（int のあふれの外れ側〔open_bugs.md の #22〕だけ）
    let body = body_of("numbers");
    assert!(body.contains("@llvm.fptosi.sat.i64.f64"), "{body}");
    let other_callbacks = body
        .lines()
        .filter(|l| {
                l.contains("getelementptr inbounds %ArCallbacks")
                    && !l.ends_with(&format!(", i32 {}", super::CB_INT_OVERFLOW))
                    // エラースタックへ枠を足す（あふれの外れ側の経路・object_memory_plan.md 4-2 の ⅰ）
                    && !l.ends_with(&format!(", i32 {}", super::CB_PUSH_FRAME))
            })
        .count();
    assert_eq!(other_callbacks, 0, "{body}");
    // 文字列: 数を返す版と、番号
    let body = body_of("texts");
    assert_eq!(uses(&body, super::CB_NUM_OF), 3, "{body}");
    assert_eq!((uses(&body, super::CB_STR_OF_FLOAT), uses(&body, super::CB_STR_OF_INT)), (1, 1), "{body}");
    assert_eq!(uses(&body, super::CB_CALL_FAST_BUILTIN), 2, "str(bool) and format(str):\n{body}");
    // 型の分からない値: `len` は `CB_LEN`、ほかは番号
    let body = body_of("any_values");
    assert_eq!((uses(&body, super::CB_CALL_FAST_BUILTIN), uses(&body, super::CB_LEN)), (5, 1), "{body}");
    for f in ["numbers", "texts", "any_values"] {
        let body = body_of(f);
        for cb in [super::CB_CALL_BUILTIN, super::CB_GET_GLOBAL_IC, super::CB_CALL_FN, super::CB_CALL_FN_CHECKED] {
            assert_eq!(uses(&body, cb), 0, "{f} uses callback {cb}:\n{body}");
        }
    }
    // 番号を持たない名前は名前の入口
    assert_eq!(uses(&body_of("other"), super::CB_CALL_BUILTIN), 1);
    // 隠した名前は番号で呼ばない（`max` はこのモジュールの関数・`int` は仮引数）。`max` は定義する前の呼び出しが組み込みになるので、
    // 直接は呼ばず、呼ぶたびに大域の値を引く（full_compile_plan.md 2-2）
    let body = body_of("shadowed");
    assert_eq!((uses(&body, super::CB_CALL_FAST_BUILTIN), uses(&body, super::CB_CALL_FN_CHECKED), body.contains("@max_impl")), (0, 1, false), "{body}");
    assert_eq!(uses(&body_of("local"), super::CB_IS_TRUTHY), 1);
}

/// 比較・`in`・`is T`・`match` の真偽はボックスで受けない（speed_plan.md 2-11）: `CB_COND_BINOP` / `CB_IS_TYPE_IC` の 1 回で、
/// `CB_BINOP` / `CB_IS_TRUTHY` / `CB_IS_TYPE` を呼ばない。結果が真偽値と言えない形（戻り値を `Any` と宣言した `==`）は
/// 今までどおり（`-> int` なら条件に書けない・open_bugs.md の #8・2026-12-23）。
#[test]
fn truth_values_are_not_boxed() {
    let src = "\
class C:
    mut n: int

class D:
    mut n: int
    fn __eq__(self, let o: D) -> Any:
        return 5

fn texts(let a: str, let b: str) -> int:
    if a == b or a in b:
        return 1
    let e = a < b
    if not e:
        return 2
    return 3

fn kinds(let x: Any, let s: str) -> int:
    if x is C:
        return 1
    match s:
        case \"a\":
            return 2
        case _:
            return 3

fn odd(let a: D, let b: D) -> str:
    let e = a == b
    if a == b:
        return \"\"
    return str(e)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    // 文字列どうしの比べ（`texts`）は中身で行う（3-24 の ⅹⅹ・`text_cmp.rs`）
    for (f, cond, is_type) in [("texts", 0, 0), ("kinds", 1, 1)] {
        let body = body_of(f);
        assert_eq!(uses(&body, super::CB_COND_BINOP), cond, "{body}");
        assert_eq!(uses(&body, super::CB_IS_TYPE_IC), is_type, "{body}");
        // `CB_IS_TRUTHY` は、`bool` の変数が真偽値でなかったときの低速パスだけ（`texts` の `not e`）
        assert_eq!(uses(&body, super::CB_IS_TRUTHY), usize::from(f == "texts"), "{body}");
        assert_eq!(uses(&body, super::CB_BINOP), 0, "{f}:\n{body}");
    }
    let odd = body_of("odd");
    assert_eq!((uses(&odd, super::CB_BINOP), uses(&odd, super::CB_COND_BINOP)), (1, 1), "the value and the condition:\n{odd}");
}

/// ループの本体で宣言した変数は反復の終わりに残さず（`CB_COMPACT_MANY` の残す値が 0）、文字列などの束縛は
/// `CB_BIND_VALUE` を呼ばない（speed_plan.md 2-1）。ループの外で宣言した変数に本体が書いたハンドルは今までどおり残す。
/// 複製の要る値（リスト・インスタンス・出どころの分からない値）の束縛は今までどおり。
#[test]
fn variables_declared_in_a_loop_body_are_not_kept_at_the_latch() {
    let src = "\
class B:
    mut xs: list[int]
    mut tag: str

fn texts(let n: int) -> int:
    mut k = 0
    mut i = 0
    while i < n:
        let s = str(i)
        mut t = s + \"!\"
        t += s
        k += len(t)
        i += 1
    return k

fn carried(let n: int) -> str:
    mut prev = \"\"
    mut i = 0
    while i < n:
        let cur = prev + str(i)
        prev = cur
        i += 1
    return prev

fn copied(let n: int, mut b: B) -> int:
    mut k = 0
    mut i = 0
    while i < n:
        let xs = b.xs
        let tag = b.tag
        k += len(xs) + len(tag)
        i += 1
    return k
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    // 残す値の数は `CB_COMPACT_MANY` の 2 つ目の引数
    let kept = |body: &str| -> Vec<String> {
        body.lines()
            .filter(|l| l.contains("call void (ptr, i32, i64, ptr)"))
            .map(|l| l.split("i32 ").nth(1).and_then(|r| r.split(',').next()).unwrap_or("?").to_string())
            .collect()
    };
    let texts = body_of("texts");
    assert_eq!(uses(&texts, super::CB_BIND_VALUE), 0, "{texts}");
    assert_eq!(kept(&texts), ["0"], "{texts}");
    let carried = body_of("carried");
    assert_eq!(uses(&carried, super::CB_BIND_VALUE), 0, "{carried}");
    // `prev = cur` はポインタで持つ `str` のローカルどうしの写しなので、`prev` も領域で持つ（object_memory_plan.md 3-13 の ⅲ。ⅰ では
    // ハンドルのままで 1 つ残していた）。反復の終わりに残す値は無い
    assert_eq!(kept(&carried), [] as [&str; 0], "nothing is kept:\n{carried}");
    // `b.xs` は写す（`let` はフリーズする）。`b.tag` は写さない
    let copied = body_of("copied");
    assert_eq!(uses(&copied, super::CB_BIND_VALUE), 1, "{copied}");
    assert_eq!(kept(&copied), ["0"], "{copied}");
}

/// 反復ごとに巻き戻すループは、積んだ反復だけ巻き戻す（object_memory_plan.md 3-14 の ⅳ）: 反復で積んだかのフラグ `%_ldN` をループに入る直前に
/// 0 にし、積む箇所の前で 1 にし（入れ子なら外のループのフラグも）、戻り口はフラグが立っていれば 0 に戻して `CB_COMPACT_MANY` を呼ぶ。
#[test]
fn loops_rewind_only_after_rounds_that_pushed() {
    let src = "\
fn nested(let n: int) -> int:
    mut t = (0, 0)
    mut total = 0
    for i in range(n):
        for j in range(3):
            if (i + j) % 4 == 0:
                t = (i, j)
            total += t[0] + t[1]
    return total
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "nested").expect("nested_impl is defined");
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").map(str::trim).collect();
    let marks: Vec<&str> = body.iter().filter(|l| l.ends_with("= alloca i8, align 1") && l.starts_with("%_ld")).copied().collect();
    assert_eq!(marks.len(), 2, "one mark per loop:\n{}", body.join("\n"));
    let compact = format!(", i32 {}", super::CB_COMPACT_MANY);
    for m in &marks {
        let slot = m.split(' ').next().expect("name");
        // 積む箇所（タプルを作る）の前で、内と外のどちらのフラグも立てる（行末はループのフラグの行の目印 ` ; lmN`）
        assert!(body.iter().any(|l| l.starts_with(&format!("store i8 1, ptr {slot} ; lm"))), "{slot} is set:\n{}", body.join("\n"));
        // 戻り口: フラグを読んで分かれ、巻き戻す経路で 0 に戻してから `CB_COMPACT_MANY`
        let load = body.iter().position(|l| l.ends_with(&format!("= load i8, ptr {slot}"))).unwrap_or_else(|| panic!("{slot} is read"));
        let reset = body[load..].iter().position(|l| *l == format!("store i8 0, ptr {slot}")).expect("reset") + load;
        assert!(body[load + 1].contains("icmp ne i8") && body[load + 2].starts_with("br i1"), "{}", body[load..load + 3].join("\n"));
        let block: Vec<&str> = body[reset..].iter().take_while(|l| !l.starts_with("br ")).copied().collect();
        assert!(block.iter().any(|l| l.ends_with(&compact)), "the rewind follows the reset:\n{}", block.join("\n"));
    }
}

/// 静的な型が `int` / `float` と分かる値は、ボックスに入れずに計算する（speed_plan.md 2-10）: 添字は `CB_SUBSCRIPT_NUM`、
/// `list[float]` の `for` は数の配列、`if` / `match` 式と `min` / `max` の結果は数のまま。汎用の演算（`CB_BINOP`）もボックス化
/// （`CB_MAKE_FLOAT`）も、反復ごとの巻き戻し（`CB_COMPACT_MANY`）も出ない。
/// 数でない出どころ（組み込み関数の一部・共用体の変数）は今までどおりボックスで計算する。
#[test]
fn numbers_of_known_types_are_computed_without_boxes() {
    let src = "\
fn by_index(let xs: list[float], let n: int) -> float:
    mut s = 0.0
    mut i = 0
    while i < n:
        s += xs[i]
        i += 1
    return s

fn by_for(let xs: list[float]) -> float:
    mut s = 0.0
    for x in xs:
        s += x
    return s

fn picked(let xs: list[int], let k: int) -> float:
    let v = match xs[0] ->float:
        case 1:
            block_return 1.5
        case _:
            block_return 2.5
    let w = if k > 0 ->float:
        block_return v
    else:
        block_return 0.5
    return min(v, w, 3.0)

fn open_ended(let k: int) -> str:
    let w = if k > 0 ->Option[float]:
        block_return 1.5
    return str(w)

fn unknown(let x: Any, let y: int) -> int:
    if x is int:
        return x + y
    return y
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    // 配列の GEP と取り違えないように、表の GEP の行だけを見る
    let uses = |body: &str, n: usize| {
        body.lines().any(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}")))
    };
    for f in ["by_index", "by_for", "picked"] {
        let body = body_of(f);
        for cb in [super::CB_BINOP, super::CB_MAKE_FLOAT, super::CB_COMPACT_MANY, super::CB_BIND_VALUE, super::CB_SUBSCRIPT] {
            assert!(!uses(&body, cb), "{f} uses callback {cb}:\n{body}");
        }
    }
    assert!(uses(&body_of("by_index"), super::CB_SUBSCRIPT_NUM));
    // `list[float]` の仮引数はポインタで受け取るので、外れたときの経路はスロットのポインタで入る `CB_ITER_BEGIN_NUM_AT`（object_memory_plan.md 3-11 の ⅱ）
    let by_for = body_of("by_for");
    assert!(uses(&by_for, super::CB_ITER_BEGIN_NUM_AT) && !uses(&by_for, super::CB_ITER_BEGIN), "{by_for}");
    let picked = body_of("picked");
    assert!(picked.contains("icmp eq ") && picked.contains("select i1") && picked.contains("= alloca double"), "{picked}");
    // `else` の無い `if` 式は `None` になりうるので、結果はハンドル
    assert!(uses(&body_of("open_ended"), super::CB_MAKE_FLOAT), "{}", body_of("open_ended"));
    // 型を絞った `Any` の変数は、数と言える出どころではない
    assert!(uses(&body_of("unknown"), super::CB_BINOP), "{}", body_of("unknown"));
}

/// ポインタから読み書きしないクラス（raw レイアウトでも、スロットのレイアウトでもない・object_memory_plan.md 3-1 の ⅰ）
/// の数値のフィールドの複合代入は、値のポインタを返すコールバック（`CB_NUM_FIELD_PTR`）の 1 回で
/// 読んで演算して書く（copy_alloc_speed_plan.md 7-16）。外れたときの経路に今までの読み出しと書き込みを残す。レシーバが名前で
/// ないとき・raw レイアウトのクラス（ポインタから直接読み書きする経路）には出さない。`C` はフィールドが多い（`unslotted_pad`）。
/// ⚠ 以前は `self.hits += k` が `CB_GET_INT_FIELD_IC` と `CB_ASSIGN_INT_FIELD_IC` の 2 回だった。
#[test]
fn compound_assignments_of_numeric_fields_take_one_callback() {
    let src = "\
class C:
    mut name: str
    mut hits: int
    mut mass: float

    fn tick(mut self, let k: int) -> None:
        self.hits += k
        self.mass += 0.5

{PAD}
class R:
    mut n: int

fn on_local(mut c: C) -> None:
    c.hits *= 2

fn on_raw(mut r: R) -> None:
    r.n += 1

fn on_element(mut cs: list[C]) -> None:
    cs[0].hits += 1
";
    let src = src.replace("{PAD}", &unslotted_pad());
    let tokens = Lexer::new(&src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let field = |n: usize| format!("i32 0, i32 {n}\n");
    let count = |body: &str, n: usize| body.matches(&field(n)).count();

    let tick = body_of("C__tick");
    assert_eq!(count(&tick, super::CB_NUM_FIELD_PTR), 2, "one callback for each compound assignment:\n{tick}");
    assert!(tick.contains("store i64 ") && tick.contains("store double "), "the fast paths write through the address:\n{tick}");
    // 外れたときの経路: 今までの読み出しと書き込み
    assert_eq!(count(&tick, super::CB_GET_INT_FIELD_IC), 1, "{tick}");
    assert_eq!(count(&tick, super::CB_ASSIGN_INT_FIELD_IC), 1, "{tick}");
    assert_eq!(count(&tick, super::CB_GET_FLOAT_FIELD_IC), 1, "{tick}");
    assert_eq!(count(&tick, super::CB_ASSIGN_FLOAT_FIELD_IC), 1, "{tick}");
    assert_eq!(count(&body_of("on_local"), super::CB_NUM_FIELD_PTR), 1, "a local receiver too");
    assert_eq!(count(&body_of("on_raw"), super::CB_NUM_FIELD_PTR), 0, "a raw-layout class reads and writes its block");
    assert_eq!(count(&body_of("on_element"), super::CB_NUM_FIELD_PTR), 0, "the receiver is not a name");
}

/// 値を積む箇所が低速パスだけにある関数は「値を積まない関数」になり、呼ぶ側が保存点と巻き戻しで囲まない
/// （copy_alloc_speed_plan.md 7-17）。①低速パス（入れ子のレシーバの読み出しの外れ・ポインタで呼ぶ変種の外れ・ガードが外れた
/// 名前による呼び出しで結果を使わないもの）は、経路の中で保存点を取って巻き戻す。②`a.b.x = <数の式>` で式が確かめられる
/// ポインタだけを読むなら、書き込み先と読み出し先のポインタを先に確かめて検査なしで読み書きする（`a.b` を積まない）。
/// 結果のハンドルを返す関数・確かめられない式を書く関数は、今までどおり値を積む。
/// ⚠ 以前は `self.vel.x = 0.0 - self.vel.x`（`Body.bounce`）が `self.vel` を積み、`step` → `bounce` と `step_all` → `step` の
///   呼び出しが毎回保存点と巻き戻しで囲まれた。
#[test]
fn slow_paths_rewind_so_their_functions_do_not_push() {
    use crate::interpreter::value::block;
    let src = "\
class V:
    mut x: float
    mut y: float

    fn dot(let self, let o: V) -> float:
        return self.x * o.x + self.y * o.y

class K:
    mut n: int
    mut tag: str

    fn bump(mut self) -> None:
        self.n += 1

    fn label(let self) -> str:
        return self.tag

class H:
    mut v: V
    mut w: V
    mut k: K
    mut name: str

    fn flip_self(mut self) -> None:
        self.v.x = 0.0 - self.v.x
        self.v.y = self.w.x * 2.0 + self.v.y

fn reads(mut h: H) -> float:
    return h.v.x * 2.0

fn dots(mut h: H) -> float:
    return h.v.dot(h.w)

fn bumps(mut k: K) -> None:
    k.bump()

fn flips(mut h: H) -> None:
    h.v.x = 0.0 - h.v.x
    h.v.y = h.w.x * 2.0 + h.v.y

fn flips_named(mut h: H) -> None:
    h.v.x = 0.0 - h.v.x + float(len(h.name))

fn labels(mut k: K) -> str:
    let s = k.label()
    return s

fn call_reads(mut h: H) -> float:
    return reads(h)

fn call_dots(mut h: H) -> float:
    return dots(h)

fn call_bumps(mut k: K) -> None:
    bumps(k)

fn call_flips(mut h: H) -> None:
    flips(h)

fn call_flips_named(mut h: H) -> None:
    flips_named(h)

fn call_labels(mut k: K) -> int:
    return len(labels(k))
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        // ポインタで受け取る仮引数を持つ関数（object_memory_plan.md 3-10 の ⅶ）は本体が `_pre`（`_impl` は包み）
        let def = |v: &str| ir.lines().position(|l| l.starts_with("define") && l.contains(&format!("@{f}_{v}(")));
        let line = def("pre").or_else(|| def("impl")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        let start = ir.lines().take(line).map(|l| l.len() + 1).sum::<usize>();
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let field = |n: usize| format!("i32 0, i32 {n}\n");
    let saves = |f: &str| body_of(f).matches(&field(super::CB_ARENA_SAVE)).count();

    // 低速パスだけが積む関数: 呼ぶ側は囲まない
    for f in ["reads", "dots", "flips"] {
        assert_eq!(saves(&format!("call_{f}")), 0, "{f} does not push:\n{}", body_of(&format!("call_{f}")));
        assert!(saves(f) > 0, "{f} rewinds inside its slow paths:\n{}", body_of(f));
    }
    // 型を宣言した仮引数のレシーバはガードなしで直接呼ぶ（低速パスが無い）: 積まないまま
    assert_eq!(saves("call_bumps"), 0, "{}", body_of("call_bumps"));
    // 結果のハンドルを返す: `len(labels(k))` は `int` を返す `$len` の変種を呼ぶ。変種はどの経路でも積む（`k.label()` の結果）ので
    // 自分で巻き戻さず、今までどおり呼ぶ側が囲む（object_memory_plan.md 3-14 の ⅱ）
    assert_eq!(saves("call_labels"), 1, "labels$len pushes on every path:\n{}", body_of("call_labels"));
    assert!(!body_of("labels$len").contains("%_fsr"), "{}", body_of("labels$len"));
    // 確かめられない式を書く（失敗しなければどの経路でも `h.v` を積む）: 積む前に失敗して戻る経路がある（4-3 の ⅰ）ので、自分で巻き戻す
    assert_eq!(saves("call_flips_named"), 0, "flips_named rewinds itself:\n{}", body_of("call_flips_named"));
    assert!(body_of("flips_named").contains("%_fsr"), "{}", body_of("flips_named"));
    // 低速パスだけが積む `reads` などは自分で巻き戻す
    assert!(body_of("reads").contains("call void @_ar_lazy_rewind(ptr %_fsr)\n  %_stw"), "{}", body_of("reads"));

    // ② 高速パス: 書き込み先（不変のフラグ・読む x の初期化のフラグ）と読み出し先（y の初期化のフラグは書き込み先と同じポインタ）を確かめる。
    // ポインタで受け取る `mut` 仮引数（`flips` の `h`・object_memory_plan.md 3-10 の ⅶ）は別の経路なので、同じ文を `self` で書いたメソッドで見る
    let flips = body_of("H__flip_self");
    let x_mask = (block::IMMUTABLE | block::init_bit(0)) as i64;
    let xy_mask = (block::IMMUTABLE | block::init_bit(1)) as i64;
    assert!(flips.contains(&format!(", {x_mask}\n")), "h.v.x = 0.0 - h.v.x checks x's init bit and the flag:\n{flips}");
    assert!(flips.contains(&format!(", {xy_mask}\n")), "h.v.y = .. + h.v.y checks y's init bit and the flag:\n{flips}");
    assert!(flips.contains(&format!(", {}\n", block::init_bit(0) as i64)), "h.w.x is checked for x's init bit:\n{flips}");
    assert!(flips.contains("fsub double 0.0, ") && flips.contains("store double "), "{flips}");
}

/// 同じ親の変数の入れ子のレシーバを 2 つ以上取る箇所（ポインタで呼ぶ変種のレシーバと引数・確かめてから書く代入）は、
/// `CB_ATTR_BLOCKS` の 1 回でポインタをまとめて取る（copy_alloc_speed_plan.md 7-18）。件ごとの表は DLL の定数。
/// 同じ属性を 2 度使う・親が違うときはまとめない。親 `H` はフィールドが多い（`unslotted_pad`・子を親のスロットから読む
/// クラスの子はまとめずに 1 つずつ読む・object_memory_plan.md 3-1 の ⅰ）。
/// ⚠ 以前は `self.pos.add_scaled(self.vel, dt)` が `CB_ATTR_BLOCK` を 2 回呼んでいた（親を 2 回たどる）。
#[test]
fn nested_receivers_of_one_parent_are_fetched_together() {
    let src = "\
class V:
    mut x: float
    mut y: float

    fn add(mut self, let o: V) -> None:
        self.x = self.x + o.x
        self.y = self.y + o.y

class H:
    mut v: V
    mut w: V
    mut u: V
    mut name: str
{PAD}
fn adds(mut h: H) -> None:
    h.v.add(h.w)

fn adds_itself(mut h: H) -> None:
    h.v.add(h.v)

fn adds_other(mut a: H, mut b: H) -> None:
    a.v.add(b.w)

fn sums(mut h: H) -> None:
    h.v.x = h.w.x + h.u.y
";
    let src = src.replace("{PAD}", &unslotted_pad());
    let tokens = Lexer::new(&src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let field = |n: usize| format!("i32 0, i32 {n}\n");
    let count = |f: &str, n: usize| body_of(f).matches(&field(n)).count();

    assert_eq!(count("adds", super::CB_ATTR_BLOCKS), 1, "{}", body_of("adds"));
    assert_eq!(count("adds", super::CB_ATTR_BLOCK), 0, "h.v and h.w come from one call:\n{}", body_of("adds"));
    assert!(body_of("adds").contains("call void (i64, i32, ptr, ptr) ") && body_of("adds").contains(", i32 2, ptr @_ab"));
    assert_eq!(count("sums", super::CB_ATTR_BLOCKS), 1, "{}", body_of("sums"));
    assert!(body_of("sums").contains(", i32 3, ptr @_ab"), "h.v, h.w and h.u together:\n{}", body_of("sums"));
    // 件ごとの表: (名前, 長さ, IC のセル, クラスの表, クラスのセル)
    assert!(ir.lines().any(|l| l.starts_with("@_ab") && l.contains("= private constant [3 x { ptr, i64, ptr, ptr, ptr }]")));
    // 同じ属性を 2 度・親が違う: まとめない
    assert_eq!(count("adds_itself", super::CB_ATTR_BLOCKS), 0, "{}", body_of("adds_itself"));
    assert_eq!(count("adds_other", super::CB_ATTR_BLOCKS), 0, "{}", body_of("adds_other"));
    assert_eq!(count("adds_other", super::CB_ATTR_BLOCK), 2, "{}", body_of("adds_other"));
}

/// 入れ子のレシーバの数のフィールドの複合代入 `a.b.x op= v` は、`a.b` をハンドルにせず、親のブロックのスロットから子のポインタを読み（覚えた領域
/// `%_ap..` を読みと書きで使い回す）、ポインタで読み書きする（object_memory_plan.md 3-24 の ⅴ）。`CB_INST_BLOCK` は親のブロックを取る 1 箇所だけで、
/// 子のハンドルからブロックを取り直さない（以前は `a.b` を `CB_GET_ATTR_IC` で読み、読みと書きで `CB_INST_BLOCK` を 1 回ずつ呼んでいた）。
#[test]
fn nested_compound_assignments_use_the_parent_block() {
    let src = "\
class Inner:
    mut v: int
    mut f: float

class Outer:
    mut inner: Inner

fn f(mut o: Outer, let k: int) -> None:
    o.inner.v += k
    o.inner.f *= 0.5
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("define internal { i64, i64 } @f_pre(").or_else(|| ir.find("define internal { i64, i64 } @f_impl(")).unwrap_or_else(|| panic!("{ir}"));
    let body: String = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let sites = |cb: usize| body.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    assert_eq!(sites(super::CB_INST_BLOCK), 1, "only the parent's block is fetched from a handle:\n{body}");
    // 子のポインタは覚えた領域から読み、書きもそれを使う
    let ap_loads = body.lines().filter(|l| l.contains("= load ptr, ptr %_ap")).count();
    assert!(ap_loads >= 4, "the child block is reused for the reads and writes:\n{body}");
    assert!(body.contains("fmul double"), "{body}");
}

/// 束縛のときに分かっているブロックのポインタを変数のブロックの領域へ入れる（object_memory_plan.md 3-24 の ⅵ）: 生成コードが作った値で束縛した `let` は、
/// 束縛が同じスロットを返したら作ったときのブロックを（`select`）、`except C as e` の `e` は例外のインスタンスのブロックをクラスの 8 バイトで確かめて入れる。
/// `let` で `__freeze__` を持ちうるクラスは入れない。親が変数でない入れ子の複合代入は、親のブロックを 1 回だけ取る。
#[test]
fn bindings_seed_the_block_cache() {
    let src = "\
class Leaf:
    mut v: int
    mut name: str

class Hooked:
    mut v: int

    fn __freeze__(mut self) -> None:
        self.v = self.v + 1000

class Boom(Error):
    mut num: int

class Outer:
    mut inner: Leaf

fn lets(let n: int) -> int:
    mut total = 0
    for i in range(n):
        let l = Leaf(i, \"x\")
        total += l.v + len(l.name)
    return total

fn hooked(let n: int) -> int:
    mut total = 0
    for i in range(n):
        let h = Hooked(i)
        total += h.v
    return total

fn catches(let n: int) -> int:
    mut total = 0
    for i in range(n):
        try:
            raise Boom(\"m\", i)
        except Boom as e:
            total += e.num
    return total

fn elems(mut xs: list[Outer], let n: int) -> None:
    for i in range(n):
        xs[0].inner.v += 2
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |name: &str| -> String {
        let start = ir
            .find(&format!("define internal {{ i64, i64 }} @{name}_pre("))
            .or_else(|| ir.find(&format!("define internal {{ i64, i64 }} @{name}_impl(")))
            .unwrap_or_else(|| panic!("no {name}:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    // 領域へ書いた後に、ポインタをブロックの領域へ入れる（`CB_INST_BLOCK` の結果をそのまま入れる取り直しと分ける）
    let seeded_after = |body: &str, var: &str| -> bool {
        let lines: Vec<&str> = body.lines().collect();
        let fetched: Vec<&str> =
            lines.iter().filter_map(|l| l.trim_start().split_once(" = call ptr (i64, ptr, ptr) ").map(|(r, _)| r)).collect();
        lines.iter().enumerate().any(|(i, l)| {
            l.trim_start().starts_with("store i64 ")
                && l.ends_with(&format!(", ptr %_al_{var}"))
                && lines[i + 1..].iter().take(40).any(|n| {
                    n.trim_start()
                        .strip_prefix("store ptr ")
                        .and_then(|r| r.strip_suffix(&format!(", ptr %_ip_{var}")))
                        .is_some_and(|r| r != "null" && !fetched.contains(&r))
                })
        })
    };
    let lets = body_of("lets");
    assert!(seeded_after(&lets, "l"), "the built block seeds l:\n{lets}");
    assert!(lets.contains("= icmp eq i64 %_r"), "seeded only when the binding kept the slot:\n{lets}");
    let hooked = body_of("hooked");
    assert!(!seeded_after(&hooked, "h"), "a let of a class with __freeze__ is not seeded:\n{hooked}");
    let catches = body_of("catches");
    assert!(seeded_after(&catches, "e"), "the handled exception seeds e:\n{catches}");
    let class_word = format!("i64 {}", crate::interpreter::value::block::CLASS_OFFSET);
    assert!(catches.contains(&class_word), "the class word is checked:\n{catches}");
    let elems = body_of("elems");
    let sites = |cb: usize| elems.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    assert_eq!(sites(super::CB_INST_BLOCK), 1, "the parent's block is fetched once:\n{elems}");
}

/// 数の仮引数を持つメソッドは、VM が数を数のまま渡す入口 `@X_tlv` と、どの仮引数が数かのフラグ `@X_tlk` を持つ（object_memory_plan.md
/// 3-24 の ⅳ）。`_tlv` は `int` を読んだ 8 バイトのまま、`float` をその bit のまま使い、`CB_TO_INT` / `CB_TO_FLOAT` を呼ばない。レシーバのブロックを
/// 受け取るメソッドの `_tlv` は `_tlb` と同じにブロックを確かめ、スロットを持たないクラスのメソッドの `_tlv` は `_impl` を呼ぶ。数の仮引数の無い
/// メソッドと自由関数は持たない。ポインタで受け取る `str` の仮引数（3-24 の ⅸ）はフラグが `RAW_ARG_STR` で、`_tlv` はハンドル 0 と、引数の配列の
/// その 8 バイトのポインタを領域のポインタとして `_pre` へ渡す（本体はスロットへボックスのポインタを置く）。ハンドルで読む `str` の仮引数（`return s`）はフラグが 0。
#[test]
fn numeric_parameters_get_a_raw_entry() {
    use super::{RAW_ARG_FLOAT, RAW_ARG_INT, RAW_ARG_STR};
    let src = "\
class A:
    mut n: int
    mut w: float
    mut tag: str

    fn __init__(mut self, let n: int, let w: float, let s: str) -> None:
        self.n = n
        self.w = w
        self.tag = s

    fn add(mut self, let k: int) -> int:
        self.n += k
        return self.n

    fn name(let self, let s: str) -> str:
        return s

class P:
    fn half(let self, let a: float) -> float:
        return a / 2.0

fn plain(x: int) -> int:
    return x + 1
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let def = |head: &str| -> String {
        let start = ir.find(head).unwrap_or_else(|| panic!("{head} is defined:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let mark = |name: &str| -> u64 {
        let head = format!("@{name}_tlk = ");
        let line = ir.lines().find(|l| l.starts_with(&head)).unwrap_or_else(|| panic!("{head} in\n{ir}"));
        let v = line.split("constant i64 ").nth(1).and_then(|r| r.split(',').next()).unwrap_or_else(|| panic!("{line}"));
        v.parse().unwrap_or_else(|_| panic!("{line}"))
    };
    let to_num = |body: &str| {
        body.lines()
            .filter(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_TO_INT)) || l.ends_with(&format!("i32 0, i32 {}", super::CB_TO_FLOAT)))
            .count()
    };
    // 仮引数ごとに 2 bit（レシーバは 0・ポインタで受け取る str は `RAW_ARG_STR`）
    assert_eq!(mark("A____init__"), (RAW_ARG_INT << 2) | (RAW_ARG_FLOAT << 4) | (RAW_ARG_STR << 6));
    assert_eq!(mark("A__add"), RAW_ARG_INT << 2);
    assert_eq!(mark("P__half"), RAW_ARG_FLOAT << 2);
    let init = def("i32 @A____init___tlv(ptr %args, i32 %_n, ptr %bps, ptr %out)");
    assert_eq!(to_num(&init), 0, "{init}");
    assert!(init.contains("%_u2 = bitcast i64 %_v2 to double"), "{init}");
    assert!(init.contains("%_blk = phi ptr [ %bps, %chk ]"), "the receiver's block is checked as in _tlb:\n{init}");
    assert!(init.contains("(i64 %_v0, i64 %_v1, double %_u2, i64 0, ptr %_blk"), "{init}");
    assert!(init.ends_with("ptr %_a3)") || init.contains("ptr %_a3)\n"), "the str argument's word is the slot:\n{init}");
    // 本体は領域のボックスをスロットへ置く（`str_fields.rs` の `gen_str_slot_field_store`）。外れたときの経路だけが領域のハンドル（`str_slot_handle`）と書き込みの IC
    let pre = def("@A____init___pre(");
    let slot_handle = pre.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_STR_SLOT_HANDLE))).count();
    assert_eq!(slot_handle, 1, "the store from the slot has one fallback:\n{pre}");
    // ハンドルで受け取る入口は今までどおり
    let init_tl = def("i32 @A____init___tl(ptr %args, i32 %_n, ptr %out)");
    assert_eq!(to_num(&init_tl), 2, "{init_tl}");
    // スロットを持たないクラス: レシーバのブロックを読まずに `_impl`
    let half = def("i32 @P__half_tlv(ptr %args, i32 %_n, ptr %bps, ptr %out)");
    assert!(half.contains("call { i64, double } @P__half_impl(i64 %_v0, double %_u1)") && !half.lines().skip(1).any(|l| l.contains("%bps,")), "{half}");
    // 数の仮引数の無いメソッド・自由関数は持たない
    assert!(!ir.contains("@A__name_tlv") && !ir.contains("@A__name_tlk"), "{ir}");
    assert!(!ir.contains("@plain_tlv") && !ir.contains("@plain_tlk"), "{ir}");
}

/// ポインタで持つ `str` の名前をスロットへ書く・リストへ足す（object_memory_plan.md 3-24 の ⅸ・`str_fields.rs` の `gen_str_slot_field_store`）:
/// - `str` のスロット・`Any` / `str` を含む Union のタグ付きのスロットへ、領域のボックスを参照を足して置く（タグ付きのスロットはタグ `STR` とボックスのポインタ・前の値は
///   `@_ar_tagged_drop`）。外れたときの経路だけが領域のハンドル（`str_slot_handle`）と書き込みの IC
/// - `xs.append(s)`（`list[str]`）は領域のボックスを一時領域へ写して `CB_PUSH_TEXT` で足す（`s` をハンドルにしない・`STR_SLOT_HANDLE` は
///   上の外れたときの経路の分だけ）
#[test]
fn str_names_are_stored_into_fields_by_address() {
    let src = "\
class H:
    mut label: str
    mut any: Any
    mut either: Union[int, str, None]

fn fill(mut h: H, let n: int) -> list[str]:
    mut names: list[str] = []
    for i in range(n):
        let s = \"t\" + str(i)
        h.label = s
        h.any = s
        names.append(s)
        h.either = s
    return names
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "fill").unwrap_or_else(|| panic!("fill is compiled:\n{ir}"));
    let body = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let calls = |n: usize| body.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {n}"))).count();
    // 3 つの書き込みの外れたときの経路だけ
    assert_eq!((calls(super::CB_STR_SLOT_HANDLE), calls(super::CB_ASSIGN_ATTR_IC)), (3, 3), "{body}");
    assert_eq!((calls(super::CB_PUSH_TEXT), calls(super::CB_STR_CONCAT)), (1, 0), "{body}");
    // タグ付きのスロットの 2 つの書き込みはタグ `STR` を置き、前の値を捨てうる
    let tag = crate::interpreter::value::tagged_tag::STR;
    assert_eq!(body.lines().filter(|l| l.contains(&format!("store i64 {tag}, ptr "))).count(), 2, "{body}");
    assert_eq!(body.matches("call void @_ar_tagged_drop(").count(), 2, "{body}");
}

/// trait で宣言したフィールドへの修飾した書き込み `x::T.f = v`（object_memory_plan.md 3-24 の ⅹ）は、修飾しない `x.f = v` と同じポインタの経路で
/// 書く: 数はスロットへ直接、ポインタで持つ `str` の名前はボックスを置く。`CB_ASSIGN_TRAIT_ATTR` は外れたときの経路だけで、修飾しない名前の書き込みの IC は
/// 出さない（外れたときの経路のエラーの文面を保つ）。例外のクラスの合成した `__init__` の `self::Error.message = message` も同じ。
/// 2 つの trait が同じ名前のフィールドを持つクラス（スロットのレイアウトを持たない）は今までどおり `CB_ASSIGN_TRAIT_ATTR` だけ。
#[test]
fn trait_fields_are_written_by_address() {
    let src = "\
trait HasN:
    mut n: int
    mut label: str

trait AlsoN:
    mut n: int

class C(HasN):
    mut own: int

    fn set(mut self, let k: int, let s: str) -> None:
        self::HasN.n = k
        self::HasN.label = s

class Both(HasN, AlsoN):
    mut own: int

    fn __init__(mut self, let a: int) -> None:
        self::HasN.n = a
        self::AlsoN.n = a
        self::HasN.label = \"x\"
        self.own = 0

    fn set(mut self, let k: int) -> None:
        self::HasN.n = k
        self::AlsoN.n = k

class Oops(Error):
    mut num: int

fn boom(let i: int) -> int:
    raise Oops(\"m\", i)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {n}"))).count();
    let set = body_of("C__set");
    // 2 つの書き込みの外れたときの経路だけ。修飾しない名前の IC（数・ハンドル）は出さない
    assert_eq!(calls(&set, super::CB_ASSIGN_TRAIT_ATTR), 2, "{set}");
    let unqualified = [super::CB_ASSIGN_INT_FIELD_IC, super::CB_ASSIGN_ATTR_IC, super::CB_ASSIGN_ATTR_FRESH];
    assert_eq!(unqualified.iter().map(|&n| calls(&set, n)).sum::<usize>(), 0, "{set}");
    // どちらもブロックのポインタを取ってスロットへ書く（数は値を・`str` はボックスの参照を足して置く）
    assert_eq!(calls(&set, super::CB_INST_BLOCK), 2, "{set}");
    // 2 つの trait が同じ名前を持つクラスは従来の経路だけ
    let both = body_of("Both__set");
    assert_eq!(calls(&both, super::CB_ASSIGN_TRAIT_ATTR), 2, "{both}");
    assert_eq!(calls(&both, super::CB_INST_BLOCK), 0, "{both}");
    // 例外のクラスの合成した `__init__`: `message` は外れたときの経路だけ
    let init = body_of("Oops____init__");
    assert_eq!(calls(&init, super::CB_ASSIGN_TRAIT_ATTR), 1, "{init}");
    assert!(calls(&init, super::CB_INST_BLOCK) >= 1, "{init}");
}

/// 入れ子のレシーバの格納（object_memory_plan.md 3-24 の ⅺ）: `o.inner.s = "hi"`（`mut` の `str` のスロット）と `o.inner.tag = t`（子のインスタンスのスロット・
/// `t` は `let` のローカルでもよい）は、`o.inner` を積まず、親のスロットから読んだ子のブロックへポインタで書く（リテラルは `@_ar_str_lit_into`・値は
/// `CB_COPY_FOR_STORE` のコピーを移す）。`CB_ASSIGN_PATH_IC` は出さず、今までの書き込みは外れたときの経路だけ。
#[test]
fn nested_literals_and_children_are_stored_by_address() {
    let src = "\
class Tag:
    mut k: int

class Inner:
    mut s: str
    let fixed: str
    mut tag: Tag

class Outer:
    mut inner: Inner

fn put(mut o: Outer, let n: int) -> None:
    let t = Tag(n)
    o.inner.s = \"hi\"
    o.inner.tag = t
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let put = body_of("put");
    assert_eq!(calls(&put, super::CB_ASSIGN_PATH_IC), 0, "{put}");
    assert_eq!(calls(&put, super::CB_COPY_FOR_STORE), 1, "{put}");
    assert_eq!(put.matches("call void @_ar_str_lit_into(").count(), 1, "{put}");
    // 外れたときの経路: リテラルのハンドルと書き込みの IC・コピーのハンドルの格納か値の格納
    assert_eq!((calls(&put, super::CB_MAKE_STR_IC), calls(&put, super::CB_ASSIGN_ATTR_IC), calls(&put, super::CB_ASSIGN_ATTR_FRESH)), (1, 2, 1), "{put}");
}

/// 連結をたどる `mut` のローカル（カーソル・object_memory_plan.md 3-24 の ⅻ・`cursor_locals.rs`）: `mut cur: Option[Node] = head` はブロックを
/// `CB_COPY_FOR_STORE` で写して持ち、`cur is not None` と `cur = cur.next` はブロックのポインタで行う。コールバックは外れたときの経路にだけ残る
/// （`None` でありうるハンドルの判定 1 つ・今のブロックをアリーナへ移す 1 つ・今までの再代入の読みと照合）。値として読む `cur`（`return cur`）が
/// あれば候補にしない（今までどおり `CB_BIND_VALUE`）。
#[test]
fn cursor_locals_walk_by_address() {
    let src = "\
class Node:
    mut val: int
    mut next: Option[Node]

fn walk(mut head: Node) -> int:
    mut total = 0
    mut cur: Option[Node] = head
    while cur is not None:
        total += cur.val
        cur.val = 0
        cur = cur.next
    return total

fn second(mut head: Node) -> Option[Node]:
    mut cur: Option[Node] = head
    if cur is not None:
        cur = cur.next
    return cur
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let walk = body_of("walk");
    assert_eq!(calls(&walk, super::CB_COPY_FOR_STORE), 1, "{walk}");
    // 外れたときの経路だけ: 宣言の束縛・`None` の判定・今のブロックをアリーナへ・再代入の読みと照合
    assert_eq!(calls(&walk, super::CB_BIND_VALUE), 1, "{walk}");
    assert_eq!(calls(&walk, super::CB_IS_TYPE_IC), 1, "{walk}");
    assert_eq!(calls(&walk, super::CB_OBJ_GIVE_HANDLE), 1, "{walk}");
    assert_eq!((calls(&walk, super::CB_GET_ATTR_IC), calls(&walk, super::CB_REASSIGN_VALUE)), (1, 1), "{walk}");
    // 高速パス: タグ（バイト 0〜7）を読み、子のクラスの 8 バイトを覚えた値と照らす
    assert!(walk.contains("= alloca i64") && walk.contains("%_cw"), "{walk}");
    let second = body_of("second");
    assert_eq!(calls(&second, super::CB_COPY_FOR_STORE), 0, "{second}");
    assert_eq!(calls(&second, super::CB_BIND_VALUE), 1, "{second}");
}

/// ポインタで持つ値とタグ付きのスロットの `x is T`（object_memory_plan.md 3-27 の ⅱ・`type_tests.rs`）: タグ付きのスロット `h.s` のインスタンスは
/// 型記述子を箇所ごとの IC（`@_istN`）で照らし、`None` などのタグと名前だけで決まる答えは定数。`CB_IS_TYPE_IC` は外れたときの経路にだけ残る。
/// ポインタで持つローカルの `c is object` は IC も使わない（ポインタが空のときの経路だけ）。
#[test]
fn type_tests_by_descriptor_ic() {
    let src = "\
class Circle:
    mut r: float

class Holder:
    mut s: Any

fn kind(let h: Holder) -> int:
    if h.s is Circle:
        return 1
    if h.s is None:
        return 2
    return 0

fn local(let r: float) -> bool:
    let c = Circle(r)
    return c is object
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let code = body_of("kind");
    // `h.s is Circle` だけが IC を使う（4 組の読み・外れたときの 3 つのずらしと先頭への書き込み）
    let ics: std::collections::HashSet<&str> = code.match_indices("@_ist").map(|(i, _)| &code[i..i + code[i..].find(',').unwrap()]).collect();
    assert_eq!(ics.len(), 1, "{code}");
    assert_eq!(calls(&code, super::CB_IS_TYPE_IC), 2, "{code}");
    let local = body_of("local");
    assert!(!local.contains("@_ist"), "{local}");
    assert_eq!(calls(&local, super::CB_IS_TYPE_IC), 1, "{local}");
}

/// タグ付きのスロットの値を束縛した `let` のローカル（object_memory_plan.md 3-27 の ⅲ・`tagged_views.rs`）: `let s = h.shape`（`shape` は `Any`）は
/// タグと中身を 16 バイトの領域へ写して持ち（束縛の `CB_BIND_VALUE` は外れたときの経路にだけ残る）、`s is C` はタグと型記述子の IC で、絞り込んだ後の
/// `s.r` は中身のブロックから読む。
#[test]
fn tagged_views_hold_slot_values() {
    let src = "\
class Circle:
    mut r: float

class Holder:
    mut shape: Any

fn area(let h: Holder) -> float:
    let s = h.shape
    if s is Circle:
        return s.r * 2.0
    return 0.0
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "area").unwrap_or_else(|| panic!("area is compiled:\n{ir}"));
    let area = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let calls = |n: usize| area.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    assert!(area.contains("alloca [2 x i64]") && area.contains("@_ist"), "{area}");
    assert_eq!(calls(super::CB_BIND_VALUE), 1, "{area}");
    assert_eq!(calls(super::CB_IS_TYPE_IC), 1, "{area}");
}

/// `for x in <list[Any]>`（object_memory_plan.md 3-27 の ⅳ・`tagged_views.rs`）: 入口が要素をタグ付きの 16 バイトで並べ（`CB_ITER_BEGIN_NUM` の種類
/// `ITER_KIND_TAGGED`）、反復ごとに 16 バイトを領域へ写す。要素を 1 つずつ取るコールバック（`CB_ITER_NEXT`）もアリーナへ積む入口（`CB_ITER_BEGIN`）も呼ばない。
#[test]
fn tagged_loop_variables_by_run() {
    let src = "\
class Circle:
    mut r: float

fn total(let xs: list[Any]) -> float:
    mut t = 0.0
    for x in xs:
        if x is Circle:
            t += x.r
    return t
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "total").unwrap_or_else(|| panic!("total is compiled:\n{ir}"));
    let total = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let calls = |n: usize| total.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    assert!(total.contains("alloca [2 x i64]") && total.contains("@_ist"), "{total}");
    assert_eq!(calls(super::CB_ITER_BEGIN_NUM), 1, "{total}");
    assert!(total.contains(&format!("i32 {}, ptr", crate::interpreter::value::ITER_KIND_TAGGED)), "{total}");
    assert_eq!(calls(super::CB_ITER_BEGIN), 0, "{total}");
}

/// `dict` / `set` のローカル（object_memory_plan.md 3-27 の ⅴ・`owned_dicts.rs`）: 実行時の表の `CB_ALLOC_COLL` が作ったブロックの持っているポインタで持ち、
/// 足す・引く・書く・`in`・`len`・`add` はブロックと実行時の表で行う。辞書を作るコールバック（`CB_MAKE_DICT_OF`）・ハンドルからポインタを取るコールバック
/// （`CB_HANDLE_OBJ`）・汎用の格納（`CB_SET_ITEM`）は呼ばない。ハンドルを作るのは外れたときの経路（無いキー・`len` が読めない）と `return d` だけ。
/// 名前を引数に渡す `dict` は候補にしない（今までの経路）。
#[test]
fn owned_dicts_are_held_by_pointer() {
    let src = "\
fn counts(let words: list[str], let n: int) -> int:
    mut d: dict[str, int] = {\"start\": 1}
    for w in words:
        if w in d:
            d[w] += 1
        else:
            d[w] = 1
    mut s: set[int] = set()
    for i in range(n):
        s.add(i % 7)
    return d[\"start\"] + len(d) + len(s)

fn keep(let n: int) -> dict[int, float]:
    mut d: dict[int, float] = {}
    d[n] = 1.5
    return d

fn passed(let n: int) -> int:
    mut d: dict[int, int] = {}
    d[n] = 1
    return len(str(d))
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |b: &str, n: usize| b.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let counts = body("counts");
    assert_eq!(calls(&counts, super::CB_ALLOC_COLL), 2, "{counts}");
    assert_eq!(
        (calls(&counts, super::CB_MAKE_DICT_OF), calls(&counts, super::CB_HANDLE_OBJ), calls(&counts, super::CB_SET_ITEM)),
        (0, 0, 0),
        "{counts}"
    );
    assert_eq!(calls(&counts, super::CB_SET_ADD_AT), 1, "{counts}");
    assert!(counts.contains("@_ar_dict_find("), "{counts}");
    // `return d` だけがハンドルを作る
    let keep = body("keep");
    assert_eq!((calls(&keep, super::CB_ALLOC_COLL), calls(&keep, super::CB_OBJ_TO_HANDLE)), (1, 1), "{keep}");
    // 名前を引数に渡す `dict` は今までの経路
    let passed = body("passed");
    assert_eq!(calls(&passed, super::CB_ALLOC_COLL), 0, "{passed}");
}


/// 数の `tuple` を要素ごとの変数で持ち、`bytes` の中身をポインタで読む（object_memory_plan.md 3-27 の ⅵ・`tuple_locals.rs` / `bytes_views.rs`）:
/// リテラルの組は組を作らず（`CB_MAKE_SEQ` も `CB_SUBSCRIPT_NUM` も呼ばない）、呼び出しの結果と仮引数の組は 1 回だけ分解する（`CB_UNPACK`）。
/// `bytes` の仮引数は入口で 1 回だけブロックを借りて（`CB_HANDLE_OBJ`）、中身のポインタ（バイト 16）と長さ（バイト 24）を読む。`CB_SUBSCRIPT_NUM` は
/// 範囲の外の経路にだけ残る。名前をほかへ渡す組は候補にしない（今までの経路）。
#[test]
fn tuple_locals_and_bytes_views() {
    let src = "\
fn lit(let n: int) -> float:
    mut acc = 0.0
    for i in range(n):
        let t = (i, 0.5)
        let a, let b = t
        acc += t[0] + t[-1] * len(t) + a + b
    return acc

fn mk(let i: int) -> tuple[int, int]:
    return (i, i + 1)

fn from_call(let n: int) -> int:
    mut acc = 0
    for i in range(n):
        let t = mk(i)
        acc += t[0] * t[1]
    return acc

fn param(let p: tuple[int, int], let n: int) -> int:
    mut acc = 0
    for i in range(n):
        acc += p[0] * i + p[1]
    return acc

fn take(let t: tuple[int, int]) -> int:
    return 1

fn passed(let n: int) -> int:
    let t = (n, 1)
    return take(t) + t[0]

fn byte_sum(let b: bytes) -> int:
    mut acc = 0
    for i in range(len(b)):
        acc += b[i]
    return acc
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |b: &str, n: usize| b.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let lit = body("lit");
    assert_eq!(
        (calls(&lit, super::CB_MAKE_SEQ), calls(&lit, super::CB_SUBSCRIPT_NUM), calls(&lit, super::CB_UNPACK), calls(&lit, super::CB_LEN)),
        (0, 0, 0, 0),
        "{lit}"
    );
    let from_call = body("from_call");
    assert_eq!((calls(&from_call, super::CB_UNPACK), calls(&from_call, super::CB_SUBSCRIPT_NUM), calls(&from_call, super::CB_BIND_VALUE)), (1, 0, 0), "{from_call}");
    let param = body("param");
    assert_eq!((calls(&param, super::CB_UNPACK), calls(&param, super::CB_SUBSCRIPT_NUM)), (1, 0), "{param}");
    // 名前をほかへ渡す組は今までの経路（組を作って束縛する）
    let passed = body("passed");
    assert_eq!((calls(&passed, super::CB_MAKE_SEQ), calls(&passed, super::CB_UNPACK)), (1, 0), "{passed}");
    let byte_sum = body("byte_sum");
    assert_eq!((calls(&byte_sum, super::CB_HANDLE_OBJ), calls(&byte_sum, super::CB_SUBSCRIPT_NUM)), (1, 1), "{byte_sum}");
    assert!(byte_sum.contains("i64 16") && byte_sum.contains("i64 24") && byte_sum.contains("load i8"), "{byte_sum}");
}


/// 関数・クラス・バインドメソッドの値の `let` を呼び先へ直接呼ぶ（object_memory_plan.md 3-27 の ⅶ・`fn_aliases.rs`）: `let f = sq` の `f(i)` は
/// `@sq_impl` の直接の呼び出しで、名前を読む（`CB_GET_GLOBAL_IC` / `CB_LET_FROM_NAME`）ことも typed 変種のポインタを取る（`CB_FN_TYPED_PTR`）ことも
/// しない。`let m = c.bump` の `m(i)` はバインドメソッドを作らず（`CB_GET_ATTR_IC` / `CB_CALL_FN` を呼ばない）メソッドを呼ぶ。呼び出しの結果を
/// 束縛した本体の直下の `let` は、typed 変種のポインタを 1 回だけ取って覚える。値として渡す名前は今までの経路。
#[test]
fn fn_aliases_call_targets_directly() {
    let src = "\
class Counter:
    mut n: int
    fn bump(mut self, let k: int) -> int:
        self.n += k
        return self.n

fn sq(let x: int) -> int:
    return x * x

fn sum_sq(let n: int) -> int:
    let f = sq
    mut acc = 0
    for i in range(n):
        acc += f(i)
    return acc

fn bumps(let n: int) -> int:
    mut c = Counter(0)
    let inc = c.bump
    for i in range(n):
        inc(i)
    return c.n

fn pick(let k: int) -> function[int]->int:
    return sq

fn via_value(let n: int) -> int:
    let g = pick(n)
    mut acc = 0
    for i in range(n):
        acc += g(i)
    return acc

fn apply(let f: function[int]->int, let x: int) -> int:
    return f(x)

fn passed(let x: int) -> int:
    let f = sq
    return apply(f, x)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |b: &str, n: usize| b.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let sum_sq = body("sum_sq");
    assert_eq!(
        [super::CB_FN_TYPED_PTR, super::CB_GET_GLOBAL_IC, super::CB_LET_FROM_NAME, super::CB_CALL_FN, super::CB_CALL_FN_CHECKED].map(|cb| calls(&sum_sq, cb)),
        [0; 5],
        "{sum_sq}"
    );
    assert!(sum_sq.contains("@sq_"), "{sum_sq}");
    let bumps = body("bumps");
    assert_eq!([super::CB_GET_ATTR_IC, super::CB_CALL_FN, super::CB_CALL_FN_CHECKED].map(|cb| calls(&bumps, cb)), [0; 3], "{bumps}");
    let via = body("via_value");
    assert_eq!(calls(&via, super::CB_FN_TYPED_PTR), 1, "{via}");
    assert!(via.contains("%_ftk"), "the typed pointer is kept: {via}");
    // 値として渡す名前は束縛する
    let passed = body("passed");
    assert_eq!(calls(&passed, super::CB_GET_GLOBAL_IC) + calls(&passed, super::CB_LET_FROM_NAME), 2, "{passed}");
}


/// 呼ぶ側でタグを分ける（object_memory_plan.md 3-27 の ⅸ・`tag_dispatch.rs`）: 引数の静的な型が Union の呼び出しは、要素の `int` / `float` /
/// クラスの変種を直接呼び、ほかのタグは元の関数を呼ぶ。`for` の変数（タグ付きのローカル）はスロットのタグを読み（`CB_HANDLE_TAGGED` を呼ばない）、
/// ハンドルの引数は `CB_HANDLE_TAGGED` でタグを取る（クラスの変種へはそのブロックも渡す）。静的な型が要素に決まった呼び出しは今までどおり変種だけ（分けない）。
#[test]
fn union_args_dispatch_by_tag() {
    let src = "\
class Pt:
    mut x: int
    mut y: int

fn inc(let v: Union[int, None]) -> int:
    if v is None:
        return 0
    return v + 1

fn area(let s: Union[Pt, None]) -> int:
    if s is Pt:
        return s.x * s.y
    return 0

fn sum_loop(let xs: list[Union[int, None]]) -> int:
    mut acc = 0
    for x in xs:
        acc += inc(x)
    return acc

fn areas(let ps: list[Union[Pt, None]]) -> int:
    mut acc = 0
    for i in range(len(ps)):
        acc += area(ps[i])
    return acc

fn known(let n: int) -> int:
    return inc(n)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |b: &str, n: usize| b.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let sum_loop = body("sum_loop");
    assert!(sum_loop.contains("@inc$as.int_impl(") && sum_loop.contains("@inc_impl("), "{sum_loop}");
    assert_eq!(calls(&sum_loop, super::CB_HANDLE_TAGGED), 0, "the loop variable's slot holds the tag: {sum_loop}");
    let areas = body("areas");
    // クラスの変種へは、型記述子で確かめたブロックも渡す（`_pre`）
    assert!(areas.contains("@area$as.Pt_pre(") && areas.contains("@area_impl("), "{areas}");
    assert_eq!(calls(&areas, super::CB_HANDLE_TAGGED), 1, "{areas}");
    let known = body("known");
    assert!(known.contains("@inc$as.int_impl(") && !known.contains("@inc_impl("), "{known}");
}

/// 数の `tuple` を返す関数（object_memory_plan.md 3-27 の ⅹ・`tup_returns.rs`）: 本体は `@f_tup` で、呼ぶ側の領域へ要素を書く。`let a, let b = f(..)` と
/// 要素ごとの変数で持つ `let t = f(..)` は `@f_tup` を呼んで領域から読み、組を作らない（`CB_MAKE_SEQ`）・分解しない（`CB_UNPACK`）。`@f_impl` は
/// 領域の並びで組を作る包み。`return` がリテラルの組でない関数は今までどおり。
#[test]
fn tuple_returns_write_caller_buffer() {
    let src = "\
fn qr(let a: int, let b: int) -> tuple[int, int]:
    return (a // b, a % b)

fn mixed(let n: int) -> tuple[int, float]:
    if n < 0:
        raise ValueError(\"neg\")
    return (n * 3, float(n) / 4.0)

fn other(let n: int) -> tuple[int, int]:
    let t = (n, n)
    return t

fn sum_qr(let n: int) -> int:
    mut acc = 0
    for i in range(1, n):
        let q, let r = qr(i, 7)
        acc += q + r
    return acc

fn sum_mixed(let n: int) -> float:
    mut acc = 0.0
    for i in range(n):
        let t = mixed(i)
        acc += float(t[0]) + t[1]
    return acc
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |b: &str, n: usize| b.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    assert!(ir.contains("define internal { i64, i64 } @qr_tup(i64 %_h0, i64 %_h1, ptr %_rt)"), "{ir}");
    assert!(ir.contains("define internal { i64, i64 } @mixed_tup(i64 %_h0, ptr %_rt)"), "{ir}");
    assert!(!ir.contains("@other_tup("), "a return that is not a literal keeps the usual body: {ir}");
    for f in ["sum_qr", "sum_mixed"] {
        let b = body(f);
        assert!(b.contains("_tup("), "{b}");
        assert_eq!((calls(&b, super::CB_MAKE_SEQ), calls(&b, super::CB_UNPACK)), (0, 1), "only the unwritten path unpacks: {b}");
    }
}

/// フィールドの値を束縛した `let` のローカル（object_memory_plan.md 3-24 の ⅹⅲ・`field_views.rs`）: `let nx = b.next`（`b` は `let`）は
/// `b` のブロックのスロットから子を読んで持ち、`nx is Node` / `nx.value` はポインタで行う。`let lb = b.label` はボックスを領域に持ち、`lb is str` / `len(lb)` は
/// 領域で行う。コールバックは外れたときの経路にだけ残る（読み・`None` でありうるハンドルの判定・長さ・子のクラスの照合）。根が `mut` の束縛と、
/// 値として読む束縛（`return nx`）は候補にしない。生成の引数に渡すポインタで持つ `str` の名前は、ボックスを一時領域へ写してスロットへ移す
/// （ハンドルを作らない）。
#[test]
fn field_views_are_held_by_address() {
    let src = "\
class Node:
    let value: int
    mut next: Union[Node, None]
    let label: Union[str, None]

class Box:
    let name: str
    mut tag: Union[str, None]

fn views(let n: int) -> int:
    mut total = 0
    for i in range(n):
        let b = Node(i, None, \"x\")
        let nx = b.next
        if nx is Node:
            total += nx.value
        let lb = b.label
        if lb is str:
            total += len(lb)
    return total

fn mutroot(let n: int) -> int:
    mut b = Node(n, None, None)
    let nx = b.next
    if nx is Node:
        return nx.value
    return 0

fn as_value(let b: Node) -> Union[Node, None]:
    let nx = b.next
    return nx

fn boxes(let n: int) -> list[str]:
    mut out: list[str] = []
    for i in range(n):
        let s = \"s\" + str(i)
        let b = Box(s, s)
        out.append(s)
    return out
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let views = body_of("views");
    // 外れたときの経路だけ: 2 つの束縛の読み・判定、`str` の長さ、子のクラスの照合
    assert_eq!(calls(&views, super::CB_GET_ATTR_IC), 2, "{views}");
    assert_eq!(calls(&views, super::CB_IS_TYPE_IC), 2, "{views}");
    assert_eq!(calls(&views, super::CB_LEN), 1, "{views}");
    assert_eq!(calls(&views, super::CB_ATTR_BLOCK), 1, "{views}");
    // 根が `mut`・値として読む束縛は従来の経路（子のクラスの照合は無い）
    for f in ["mutroot", "as_value"] {
        let b = body_of(f);
        assert_eq!(calls(&b, super::CB_ATTR_BLOCK), 0, "{b}");
        assert_eq!(calls(&b, super::CB_GET_ATTR_IC), 1, "{b}");
    }
    let boxes = body_of("boxes");
    assert_eq!(calls(&boxes, super::CB_STR_SLOT_HANDLE), 0, "{boxes}");
    assert_eq!(calls(&boxes, super::CB_INIT_SLOTS) + calls(&boxes, super::CB_INIT_SLOTS_AT), 0, "{boxes}");
}

/// `mut xs: list[str] = [..]` のローカルはポインタで持ち（object_memory_plan.md 3-24 の ⅹⅳ）、領域へ書ける文字列の `append` は実行時の表の
/// `CB_LIST_PUSH_TEXT`（今までの `CB_PUSH_TEXT` は外れたときの経路だけ）、`len(xs)` は `CB_LIST_LEN`（今までの `CB_LEN` は外れたときの経路だけ）。
/// 作るのは `CB_ALLOC_LIST` で、並びを作るハンドルの経路（`CB_MAKE_SEQ`）は無い。ほかの値の `append` は `list_push_at`。添字で読む並びは従来の経路。
#[test]
fn text_lists_are_held_by_address() {
    let src = "\
fn texts(let n: int) -> list[str]:
    mut xs: list[str] = [\"a\"]
    for i in range(n):
        let s = \"s\" + str(i)
        xs.append(s)
        xs.append(str(i) + \"/\" + str(len(xs)))
    return xs

fn picks(let ws: list[str], let n: int) -> list[str]:
    mut out: list[str] = []
    for i in range(n):
        out.append(ws[i % 2])
    return out

fn indexed(let n: int) -> str:
    mut xs: list[str] = [\"a\", \"b\"]
    xs.append(str(n))
    return xs[0]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let texts = body_of("texts");
    // リテラル 1 つと `append` 2 つ（外れたときの経路の `CB_PUSH_TEXT` も同じ数）・`len` 1 つ
    assert_eq!(calls(&texts, super::CB_LIST_PUSH_TEXT), 3, "{texts}");
    assert_eq!(calls(&texts, super::CB_PUSH_TEXT), 3, "{texts}");
    assert_eq!(calls(&texts, super::CB_LIST_LEN), 1, "{texts}");
    assert_eq!(calls(&texts, super::CB_LEN), 1, "{texts}");
    assert_eq!(calls(&texts, super::CB_ALLOC_LIST), 1, "{texts}");
    assert_eq!(calls(&texts, super::CB_MAKE_SEQ), 0, "{texts}");
    // 配列の要素（ハンドルの値）は `list_push_at` で足す
    let picks = body_of("picks");
    assert_eq!(calls(&picks, super::CB_LIST_PUSH_AT), 1, "{picks}");
    assert_eq!(calls(&picks, super::CB_ALLOC_LIST), 1, "{picks}");
    // 添字で読む並びは従来の経路
    let indexed = body_of("indexed");
    assert_eq!(calls(&indexed, super::CB_LIST_PUSH_TEXT), 0, "{indexed}");
    assert_eq!(calls(&indexed, super::CB_ALLOC_LIST), 0, "{indexed}");
}

/// `set[int]` / `set[str]` の名前の `s.add(v)` は、名前のブロックの借りたポインタ（`dict_inline.rs` の `%_dpN`）を実行時の表の `CB_SET_ADD_NUM_AT` /
/// `CB_SET_ADD_TEXT_AT` へ渡して足す（object_memory_plan.md 3-24 の ⅹⅴ）。今までの `CB_SET_ADD_NUM` / `CB_PUSH_TEXT` は外れたときの経路だけ。
/// ブロックは入口で `CB_HANDLE_OBJ` 1 回で取る。`set` のローカルはポインタで持つ（3-27 の ⅴ）ので、実行時の表の `CB_SET_ADD_AT` で足す（借りる
/// コールバックも外れたときの経路も無い・連結は領域へ書いて読む）。リテラルの `add` も同じ（`CB_CALL_METHOD_FAST_LIT` を使わない）。
#[test]
fn set_adds_use_the_borrowed_block() {
    let src = "\
fn ints(let n: int) -> int:
    mut s: set[int] = {0}
    for i in range(n):
        s.add(i * 3)
    return 1

fn words(let n: int) -> int:
    mut s: set[str] = {\"a\"}
    for i in range(n):
        s.add(\"w\" + str(i))
        s.add(\"lit\")
    return 1

fn fill(mut s: set[int], let k: int) -> None:
    for i in range(k):
        s.add(i)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.lines().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, f)| f == Some(n))).count();
    let fill = body_of("fill");
    assert_eq!((calls(&fill, super::CB_SET_ADD_NUM_AT), calls(&fill, super::CB_SET_ADD_NUM), calls(&fill, super::CB_HANDLE_OBJ)), (1, 1, 1), "{fill}");
    let ints = body_of("ints");
    assert_eq!((calls(&ints, super::CB_SET_ADD_AT), calls(&ints, super::CB_SET_ADD_NUM), calls(&ints, super::CB_HANDLE_OBJ)), (2, 0, 0), "{ints}");
    let words = body_of("words");
    assert_eq!((calls(&words, super::CB_SET_ADD_AT), calls(&words, super::CB_PUSH_TEXT), calls(&words, super::CB_STR_CONCAT)), (3, 0, 0), "{words}");
    assert_eq!(calls(&words, super::CB_CALL_METHOD_FAST_LIT), 0, "{words}");
}

/// `self` の入れ子のレシーバのポインタを覚える `mut self` のメソッドは、ポインタを受け取る変種（`@X_pre(.., ptr ..)`）を持ち、
/// 領域をそのポインタで始める（copy_alloc_speed_plan.md 7-19）。`_impl` は空のポインタで `_pre` を呼ぶだけ。同じクラスの
/// `self.m(..)` は覚えているポインタを渡して `_pre` を呼び、レシーバが `self` でない呼び出しは `_impl`。`let self` のメソッドには
/// 作らない。ポインタで呼ぶ変種（`_blk`）の呼び出しの後は覚えたポインタを捨てない。
/// ⚠ 以前は `step` が `self.pos` / `self.vel` のポインタを持っていても、`Body.bounce` が入口で空にして取り直していた。
#[test]
fn methods_called_on_self_receive_the_remembered_blocks() {
    let src = "\
class V:
    mut x: float
    mut y: float

    fn bump(mut self, let k: float) -> None:
        self.x = self.x + k

class K:
    mut v: V
    mut w: V
    mut name: str

    fn flip(mut self) -> None:
        self.v.x = 0.0 - self.v.x
        self.w.y = self.w.y + self.v.x

    fn look(let self) -> float:
        return self.v.x

    fn step(mut self) -> None:
        self.v.y = self.v.y + self.w.x
        self.v.bump(1.0)
        self.flip()

    fn other(mut self, mut o: K) -> None:
        self.v.y = self.v.y + 1.0
        o.flip()
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let def = |head: &str| -> String {
        let start = ir.find(head).unwrap_or_else(|| panic!("{head} is defined:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    // 先頭の `ptr %_bps` はレシーバそのもののブロック（3-1 の ⅱ）、続く 2 つが覚えた子のブロック
    let flip = def("define internal { i64, i64 } @K__flip_pre(i64 %_h0, ptr %_bps, ptr %_pb0, ptr %_pb1)");
    assert!(flip.contains("store ptr %_pb0, ptr %_ap") && flip.contains("store ptr %_pb1, ptr %_ap"), "{flip}");
    assert!(flip.contains("store ptr %_bps, ptr %_ip_self"), "the receiver's block starts the self slot:\n{flip}");
    let flip_impl = def("define internal { i64, i64 } @K__flip_impl(i64 %_h0)");
    assert!(flip_impl.contains("call { i64, i64 } @K__flip_pre(i64 %_h0, ptr null, ptr null, ptr null)"), "{flip_impl}");
    // VM・コールバックとの境界の入口 `_tlb` は、exe が渡したレシーバのブロックを、クラスの型記述子がセルと同じなら `_pre` へ渡す（違えば
    // `CB_INST_BLOCK` で取り直す・object_memory_plan.md 3-24 の ⅰ）。子のブロックは空
    let flip_tlb = def("i32 @K__flip_tlb(ptr %args, i32 %_n, ptr %bps, ptr %out)");
    assert!(flip_tlb.contains(&format!("%_cwp = getelementptr inbounds i8, ptr %bps, i64 {}", crate::interpreter::value::block::CLASS_OFFSET)), "{flip_tlb}");
    let inst_blocks = flip_tlb.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_INST_BLOCK))).count();
    assert_eq!(inst_blocks, 1, "only the slow path takes the block from the handle:\n{flip_tlb}");
    assert!(flip_tlb.contains("%_raw_p = call { i64, i64 } @K__flip_pre(i64 %_v0, ptr %_blk, ptr null, ptr null)"), "{flip_tlb}");
    // `let self` のメソッドもレシーバのブロックだけは受け取る（子のブロックは受け取らない）
    def("define internal { i64, double } @K__look_pre(i64 %_h0, ptr %_bps)");
    let step = def("define internal { i64, i64 } @K__step_pre(");
    let call = step.lines().find(|l| l.contains("call { i64, i64 } @K__flip_pre(")).unwrap_or_else(|| panic!("{step}"));
    assert!(!call.contains("ptr null"), "step hands over its remembered blocks: {call}");
    // `self.v.bump(..)`（ポインタで呼ぶ変種）の後も、覚えたポインタはそのまま（空にしない）
    let blk_at = step.lines().position(|l| l.contains("call { i64, i64 } @V__bump_blk(")).unwrap_or_else(|| panic!("{step}"));
    let next = step.lines().nth(blk_at + 1).unwrap_or("");
    assert!(!next.contains("store ptr null"), "the blocks survive a `_blk` call:\n{step}");
    let other = def("define internal { i64, i64 } @K__other_pre(");
    // `o` はポインタで呼ぶ変種のレシーバにだけ使う `mut` 仮引数なのでポインタでも受け取り（object_memory_plan.md 3-10 の ⅷ）、高速パスは `o` のブロックを
    // `@K__flip_blk` へそのまま渡す（以前は `@K__flip_pre` に `o` のブロックを渡していた）
    assert!(other.contains("ptr %_bpa1)"), "o is received by address:
{other}");
    assert!(other.contains("call { i64, i64 } @K__flip_blk(ptr "), "o's block goes to the block variant:
{other}");
}

/// 例外を出しうる関数（`raise` を持つ関数）を直接呼んだ後だけ、呼び出しの状態（object_memory_plan.md 4-1 の ⅰ）を見て、0 でなければすぐ
/// 戻る（known_bugs.md #28）。コールバックを呼ばない数値だけの関数の呼び出しには何も足さない（不動点で決める・呼ぶ側を呼ばれる側より先に
/// 生成しても同じ）。`float` を返す関数の `raise` は `{ i64, double }` の状態 1 で戻る（#27・以前は `ret i64 -2` で clang が落ちた）。
/// ⚠ 4-1 の ⅰ より前は、状態の代わりにスレッドのエラーのフラグを読んでいた。
#[test]
fn direct_calls_check_pending_exceptions_only_after_failing_callees() {
    let src = "\
fn caller_pure(let n: float) -> float:
    return sq(n) + 1.0

fn caller_fail(let n: int) -> int:
    let k = fail_i(n)
    return k + 1

fn deep(let n: int) -> int:
    return caller_fail(n) + 1

fn sq(let x: float) -> float:
    return x * x

fn fail_i(let n: int) -> int:
    if n > 0:
        raise ValueError(\"boom\")
    return 0

fn fail_f(let n: int) -> float:
    if n > 0:
        raise ValueError(\"boom\")
    return 0.5
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    // フラグはもう読まない（状態を見る）
    let pending = "load atomic i32";
    // 数値だけの関数の呼び出しには足さない（float だけ。int の加減乗はあふれてエラーになりうる・open_bugs.md の #22）
    let pure = body_of("caller_pure");
    assert!(pure.contains("@sq_impl("), "{pure}");
    assert_eq!(status_checks(&pure), 0, "{pure}");
    assert!(!pure.contains("{ i64 1,"), "{pure}");
    // raise する関数の呼び出しの後で状態を見て、0 でなければすぐ戻る（呼ぶ側も例外を出しうるので、その呼ぶ側も見る）
    for f in ["caller_fail", "deep"] {
        let body = body_of(f);
        assert_eq!(status_checks(&body), 1, "{f}:\n{body}");
        assert!(!body.contains(pending), "{f}:\n{body}");
        assert!(body.contains("{ i64 1, i64 undef }, i64 -2, 1"), "{f} returns at once:\n{body}");
    }
    // float を返す関数の raise は `{ i64, double }` の状態 1 で戻る
    let ff = body_of("fail_f");
    assert!(ff.contains("{ i64 1, double undef }, double 0.0, 1"), "{ff}");
    assert!(!ff.contains("ret i64"), "{ff}");
}

/// 直接呼び出しの後の状態の確かめ（`check_exc_after_call`・4-1 の ⅰ）の数: 状態（`call` の組の 0 番目）を 0 と比べる行。
fn status_checks(body: &str) -> usize {
    let lines: Vec<&str> = body.lines().collect();
    let statuses: Vec<String> = lines
        .iter()
        .filter(|l| l.contains("= extractvalue { i64, ") && l.ends_with(", 0") && l.contains("%_r"))
        .filter_map(|l| l.trim().split(' ').next().map(str::to_string))
        .collect();
    lines.iter().filter(|l| l.contains("= icmp ne i64 ") && statuses.iter().any(|s| l.ends_with(&format!(" {s}, 0")))).count()
}

/// 例外がコンパイル済みのフレームを伝わるとき、エラースタックへそのフレームの位置の枠を足す（object_memory_plan.md 4-2 の ⅰ・open_bugs.md #10）:
/// 呼んだ関数の失敗は呼び出しの位置、演算のエラーは文の位置（VM の枠と同じ）。`raise` は送出の箇所が枠を持つので足さない。同じ箇所の
/// 定数は 1 つ。
#[test]
fn failing_paths_push_a_frame_of_their_site() {
    let src = "\
fn h(x: int, s: str) -> int:
    if x > 2:
        raise ValueError(s)
    return x

fn g(x: int, s: str) -> int:
    let y = 3 + h(x, s)
    return 10 // y
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let pushes = |body: &str| body.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_PUSH_FRAME))).count();
    let h = body_of("h");
    // `raise` の分は無い。1 つは例外の値の生成 `ValueError(s)` が失敗して抜ける経路（4-3 の ⅰ）
    assert_eq!(pushes(&h), 1, "a raise carries its own frame:\n{h}");
    let g = body_of("g");
    // 失敗した呼び出し・`3 + ..` のあふれ・`10 // y` のあふれと 0
    assert_eq!(pushes(&g), 4, "{g}");
    let sites: Vec<&str> = ir.lines().filter(|l| l.starts_with("@_fs")).collect();
    // `g` の 3 つと、`h` の `ValueError(s)` の生成
    assert_eq!(sites.len(), 4, "one constant per site: {sites:?}");
    // `{ ファイル名, 長さ, 行, 列, 関数の名前, 長さ }`: 呼び出しは `h(` の位置（7 行・列は `Expr::Call` の位置）、演算のエラーは文の位置（7 行 5 列・8 行 5 列）
    assert!(sites.iter().any(|l| l.contains(", i64 7, i64 ") && !l.contains(", i64 7, i64 5, ")), "{sites:?}");
    assert!(sites.iter().any(|l| l.contains(", i64 7, i64 5, ")), "{sites:?}");
    assert!(sites.iter().any(|l| l.contains(", i64 8, i64 5, ")), "{sites:?}");
    assert!(ir.contains("c\"<compiled:>\\00\""), "the file name is the embedded source's name");
}

/// int のあふれでだけエラーになる関数（`overflow_fns`・speed_plan.md 3-15）を直接呼んだ後も、`raise` する関数と同じく呼び出しの状態で確かめる
/// （object_memory_plan.md 4-1 の ⅰ）。⚠ 4-1 の ⅰ より前は、戻り値がエラーのフラグ（`-2` / `0.0`）のときだけスレッドのエラーのフラグを読んでいた。
#[test]
fn overflow_only_callees_are_checked_by_the_status() {
    let src = "\
fn add1(let n: int) -> int:
    return n + 1

fn scaled(let x: float, let n: int) -> float:
    let m = n * 2
    return x / 2.0 + float(m)

fn use_int(let n: int) -> int:
    return add1(n) + add1(n + 1)

fn use_float(let n: int) -> float:
    return scaled(1.0, n)

fn use_twice(let n: int) -> int:
    return use_int(n)

fn mixed(let n: int) -> int:
    if n > 5:
        raise ValueError(\"big\")
    return n + 1

fn use_mixed(let n: int) -> int:
    return mixed(n)

fn in_try(let n: int) -> int:
    try:
        return add1(n)
    except OverflowError:
        return 0
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let pending = "load atomic i32";
    let int_marks = |body: &str| body.lines().filter(|l| l.contains("= icmp eq i64 %") && l.ends_with(", -2")).count();
    // 呼び出しごとに状態の確かめが 1 つ。フラグも戻り値のフラグも見ない
    for f in ["use_int", "use_twice"] {
        let body = body_of(f);
        let calls = body.matches("call { i64, i64 } @").count();
        assert!(calls >= 1, "{f}:\n{body}");
        assert_eq!(status_checks(&body), calls, "{f}:\n{body}");
        assert_eq!(int_marks(&body), 0, "{f}:\n{body}");
        assert!(!body.contains(pending), "{f}:\n{body}");
        assert!(body.contains("{ i64 1, i64 undef }, i64 -2, 1"), "{f} returns at once:\n{body}");
    }
    let uf = body_of("use_float");
    assert!(!uf.contains("= fcmp oeq double %"), "{uf}");
    assert_eq!(status_checks(&uf), 1, "{uf}");
    let um = body_of("use_mixed");
    assert_eq!(status_checks(&um), 1, "{um}");
    assert!(!um.contains(pending), "{um}");
    // `try` の中の呼び出しも状態で確かめる（コールバックがエラーを積みうる関数ではないので、フラグは読まない）
    let it = body_of("in_try");
    assert_eq!(status_checks(&it), 1, "{it}");
    assert_eq!(int_marks(&it), 0, "{it}");
}

/// 名前つき引数・既定値を省いた呼び出しは、宣言の順の位置引数にそろえて直接呼ぶ（speed_plan.md 2-12）。そろえられない形（大域を読む
/// 既定値・並べ替えると評価の順が変わる引数・可変長・多重定義）はそろえない。
#[test]
fn keyword_and_default_arguments_are_positional() {
    let src = "\
mut base: int = 1
const TWO = 2

fn add(let a: int, let b: int = TWO, let c: int = -1) -> int:
    return a * 100 + b * 10 + c

fn lazy(let a: int, let b: int = base) -> int:
    return a + b

fn over(let a: int, let b: int = 1) -> int:
    return a + b

fn over(let a: str, let b: int = 1) -> int:
    return b

fn many(let ...: int) -> int:
    return 1

class C:
    mut n: int

    fn bump(mut self, let by: int = 5) -> int:
        self.n += by
        return self.n

fn defaults(let n: int) -> int:
    return add(n) + add(n, c=n) + add(n, b=7, c=n)

fn swapped(let n: int) -> int:
    return add(c=n, a=1, b=2)

fn method(mut c: C) -> int:
    return c.bump()

fn lazy_default(let n: int) -> int:
    return lazy(n)

fn overloaded(let n: int) -> int:
    return over(n)

fn order(let xs: list[int]) -> int:
    return add(c=len(xs), a=xs[0])

fn lazy_named(let n: int) -> int:
    return lazy(a=n)

fn variadic(let n: int) -> int:
    return many(... = n, n)

fn local_name(let add: function[let int]->int, let n: int) -> int:
    return add(n)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, callee: &str| -> Vec<String> {
        body.lines().filter(|l| l.contains("call") && l.contains(&format!("@{callee}("))).map(|l| l.trim().to_string()).collect()
    };
    // 既定値は定数として渡り、呼び出しは直接（コールバックで呼ばない）
    for f in ["defaults", "swapped", "method"] {
        let body = body_of(f);
        for cb in [super::CB_CALL_FN, super::CB_CALL_FN_CHECKED] {
            assert!(!body.contains(&format!(", i32 {cb}\n")), "{f}:\n{body}");
        }
    }
    let body = body_of("defaults");
    let direct = calls(&body, "add_impl");
    assert_eq!(direct.len(), 3, "{body}");
    assert!(direct[0].contains("i64 2, i64 -1)") || direct[0].contains("i64 2, i64 %"), "the defaults are constants:\n{}", direct[0]);
    assert!(direct[2].contains("i64 7, i64 %"), "{}", direct[2]);
    assert_eq!(calls(&body_of("swapped"), "add_impl").len(), 1);
    // そろえない形: 呼び出しごとに評価する既定値・多重定義は今までの束縛
    assert!(calls(&body_of("lazy_default"), "lazy_impl").is_empty());
    for f in ["overloaded"] {
        assert!(calls(&body_of(f), "over_impl").is_empty(), "{}", body_of(f));
    }
    // 位置引数にそろえられない呼び出しは、名前を添えて実行時の束縛に任せる（full_compile_plan.md 5-6・`forms.rs`）
    for f in ["order", "lazy_named", "variadic"] {
        let body = body_of(f);
        assert_eq!(body.matches(&format!(", i32 {}\n", super::CB_CALL_FORM)).count(), 1, "{f}:\n{body}");
        assert!(calls(&body, "add_impl").is_empty() && calls(&body, "many_impl").is_empty(), "{body}");
    }
    // 仮引数が最上位の関数と同じ名前なら、呼ぶのは仮引数の値（既定値を足さず、最上位の関数を直接呼ばない・open_bugs.md の #84）
    let body = body_of("local_name");
    assert!(!body.contains("@add_"), "{body}");
}

/// 数を受けて数を返す関数の値は、typed 変種のポインタで呼ぶ（speed_plan.md 2-12）。ほかの型の関数の値は従来の経路。
#[test]
fn function_values_are_called_through_their_typed_variant() {
    let src = "\
fn floats(let f: function[let float]->float, let x: float) -> float:
    return f(x) + f(2.0)

fn mixed(let f: function[let float, let int]->int, let x: float) -> int:
    return f(x, 3)

fn texts(let f: function[let int]->str, let n: int) -> str:
    return f(n)

fn strings(let f: function[let str]->int, let s: str) -> int:
    return f(s)

fn bare(let f: function, let n: int) -> Any:
    return f(n)

fn anything(let f: function[let int]->int, let xs: list[Any]) -> int:
    return f(xs[0] mustbe int)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let typed = |body: &str| {
        body.lines()
            .filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {}", super::CB_FN_TYPED_PTR)))
            .count()
    };
    let body = body_of("floats");
    assert_eq!(typed(&body), 2, "{body}");
    assert_eq!(body.matches("= alloca { ptr, i64, ptr, i64, i64, i64, [16 x ptr] }").count(), 1, "one error slot:\n{body}");
    assert!(body.contains(", i64 10)"), "shape float -> float:\n{body}");
    // 例外ならすぐ戻る（後ろの計算・ループを続けない）
    let lines: Vec<&str> = body.lines().collect();
    let is_error = |l: &str| l.ends_with(&format!(", i32 {}", super::CB_TYPED_ERROR));
    let errors: Vec<usize> = (0..lines.len()).filter(|&i| is_error(lines[i])).collect();
    assert_eq!(errors.len(), 2, "{body}");
    for i in errors {
        // エラースタックへ枠を足す呼び出し（4 行・4-2 の ⅰ）の後に戻る
        assert!(lines[i..].iter().take(10).any(|l| l.trim_start().starts_with("ret ")), "returns at once:\n{body}");
    }
    let body = body_of("mixed");
    assert!(body.contains(&format!(", i64 {})", 1 | 2 << 2 | 1 << 4)), "shape (float, int) -> int:\n{body}");
    for f in ["texts", "strings", "bare"] {
        assert_eq!(typed(&body_of(f)), 0, "{f}");
    }
}

/// `let` の関数の仮引数の typed 変種のポインタは、初めの呼び出しで取って領域に覚える（形ごとに 1 つ）。`mut` の仮引数は呼ぶたびに取る。
/// 先読みしたフィールドは数のまま渡す（object_memory_plan.md 3-21 の ⅱ）。
#[test]
fn typed_pointers_of_let_function_params_are_remembered() {
    let src = "\
class C:
    mut k: int

fn loop_let(let f: function[let int]->int, let n: int) -> int:
    mut t = 0
    mut i = 0
    while i < n:
        t += f(i) + f(n)
        i += 1
    return t

fn loop_mut(mut f: function[let int]->int, let n: int) -> int:
    mut t = 0
    mut i = 0
    while i < n:
        t += f(i)
        i += 1
    return t

fn fields(let f: function[let int]->int, let cs: fixed_list[C]) -> int:
    mut t = 0
    for c in cs:
        t += f(c.k)
    return t
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let typed = |body: &str| {
        body.lines()
            .filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {}", super::CB_FN_TYPED_PTR)))
            .count()
    };
    let cached = |body: &str| body.lines().filter(|l| l.contains("%_ftk") && l.contains("= alloca i8")).count();
    // 2 つの呼び出し箇所が 1 つの領域を共有する（同じ形）
    let body = body_of("loop_let");
    assert_eq!((typed(&body), cached(&body)), (2, 1), "{body}");
    let body = body_of("loop_mut");
    assert_eq!((typed(&body), cached(&body)), (1, 0), "{body}");
    // 先読みした `c.k` は数なので typed 変種の経路（以前はボックスに入れて関数を呼ぶ汎用の経路）
    let body = body_of("fields");
    assert_eq!((typed(&body), cached(&body)), (1, 1), "{body}");
}

/// 添字と `in` のキーが定数の文字列・生の整数なら、ボックスを作らない（speed_plan.md 2-15）。
#[test]
fn keys_are_passed_without_boxes() {
    let src = "\
fn num_lit(let d: dict[str, float]) -> float:
    return d[\"a\"] + d[\"a\"]

fn text_lit(let d: dict[str, str], let xs: list[str], let i: int) -> str:
    return d[\"a\"] + xs[i + 1]

fn boxed(let d: dict[str, str], let k: str) -> str:
    return d[k]

fn conds(let d: dict[str, int], let xs: list[int], let k: int) -> int:
    mut n = 0
    if \"a\" in d:
        n += 1
    if k + 1 not in xs:
        n += 2
    return n

fn name_in(let d: dict[str, int], let k: str) -> int:
    if k in d:
        return 1
    return 0
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let uses = |f: &str| -> Vec<usize> {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..]
            .lines()
            .take_while(|l| *l != "}")
            .filter(|l| l.contains("getelementptr inbounds %ArCallbacks"))
            .map(|l| l.rsplit(' ').next().unwrap().parse().unwrap())
            // int のあふれの外れ側（open_bugs.md の #22）と、失敗の経路でエラースタックへ枠を足すもの（4-2 の ⅰ）・失敗の値と同じ値を確かめる
            // もの（4-3 の ⅰ）は数えない
            .filter(|n: &usize| ![super::CB_INT_OVERFLOW, super::CB_PUSH_FRAME, super::CB_EXC_PENDING].contains(n))
            .collect()
    };
    // ブロックのポインタを持つ `dict`（object_memory_plan.md 3-3 の ⅳ）: 入口でポインタを取り、表を引く。コールバックは外れたときの経路だけ
    assert_eq!(uses("num_lit"), [super::CB_HANDLE_OBJ, super::CB_SUBSCRIPT_LIT_NUM, super::CB_SUBSCRIPT_LIT_NUM]);
    let nl = body_start(&ir, "num_lit").expect("num_lit_impl");
    assert_eq!(ir[nl..].lines().take_while(|l| *l != "}").filter(|l| l.contains("call i64 @_ar_dict_find(")).count(), 2);
    // `-> str` の `return` は呼ぶ側の領域へ書く（object_memory_plan.md 3-13 の ⅲ・部分にハンドルがあるので 150）
    assert_eq!(uses("text_lit"), [super::CB_SUBSCRIPT_KEY, super::CB_SUBSCRIPT_KEY, super::CB_STR_CONCAT_INTO_H]);
    assert_eq!(uses("boxed"), [super::CB_SUBSCRIPT]);
    assert_eq!(uses("conds"), [super::CB_HANDLE_OBJ, super::CB_CONTAINS_KEY, super::CB_CONTAINS_KEY]);
    assert_eq!(uses("name_in"), [super::CB_COND_BINOP]);
    let start = ir.find("@conds_impl(").unwrap();
    let body: String = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    assert!(body.contains("icmp ne i32") && body.contains("icmp eq i32"), "`in` and `not in`:\n{body}");
}

/// trait 型のレシーバ・クラスの演算子のメソッド・enum のメンバー（speed_plan.md 2-16）: このモジュールの実装を確かめて直接呼び、外れたら
/// 今までのコールバック。`NotImplemented` を返しうる・`__copy__` のあるモジュールは今までの演算。
#[test]
fn trait_receivers_operators_and_enums_are_direct() {
    let src = "\
trait Shape:
    fn area(let self) -> float:
        ...
    fn name(let self) -> str:
        ...

class A(Shape):
    mut w: float
    fn area(let self) -> float:
        return self.w
    fn name(let self) -> str:
        return \"a\"

class B(Shape):
    mut w: float
    fn area(let self) -> float:
        return self.w * 2.0
    fn name(let self) -> str:
        return \"b\"

class V:
    mut x: float
    fn __add__(let self, let o: V) -> V:
        return V(self.x + o.x)
    fn __mul__(let self, let k: float) -> float:
        return self.x * k
    fn __eq__(let self, let o: V) -> bool:
        return self.x == o.x
    fn __sub__(let self, let o: V) -> Any:
        return NotImplemented

enum Color:
    RED = 1
    BLUE = 2

fn total(let s: Shape) -> float:
    return s.area() + s.area()

fn named(let s: Shape) -> str:
    return s.name()

fn add(let a: V, let b: V) -> V:
    return a + b

fn add_elems(let vs: list[V]) -> V:
    return vs[0] + vs[1]

fn scale(let a: V) -> float:
    return a * 2.0

fn same(let a: V, let b: V) -> int:
    if a == b:
        return 1
    if a != b:
        return 2
    return 3

fn declines(let a: V, let b: V) -> Any:
    return a - b

fn unknown(let a: V, let b: Any) -> Any:
    return a + (b mustbe V)

fn colors(let c: Color) -> int:
    if c == Color.RED:
        return 1
    match c:
        case Color.BLUE:
            return 2
        case _:
            return 3

fn member() -> Color:
    return Color.RED
";
    let uses_of = |src: &str| {
        let tokens = Lexer::new(src, "").tokenize();
        let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
        let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
        assert!(errors.is_empty(), "{errors:?}");
        let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
        move |f: &str, callee: &str| -> (Vec<usize>, usize) {
            let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
            let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
            let fields = body
                .iter()
                .filter(|l| l.contains("getelementptr inbounds %ArCallbacks"))
                .map(|l| l.rsplit(' ').next().unwrap().parse().unwrap())
                .collect();
            (fields, body.iter().filter(|l| l.contains("call ") && l.contains(&format!("@{callee}_"))).count())
        }
    };
    let uses = uses_of(src);
    let count = |fields: &[usize], n: usize| fields.iter().filter(|f| **f == n).count();
    let (f, direct) = uses("total", "A__area");
    assert_eq!((count(&f, super::CB_METHOD_GUARD), count(&f, super::CB_CALL_METHOD_IC), count(&f, super::CB_BINOP)), (4, 2, 0));
    assert_eq!((direct, uses("total", "B__area").1), (2, 2));
    let (f, direct) = uses("named", "B__name");
    assert_eq!((count(&f, super::CB_METHOD_GUARD), count(&f, super::CB_CALL_METHOD_IC), direct), (2, 1, 1));
    // 型注釈の付いた仮引数のレシーバは確かめない（メソッドの呼び出しと同じ・3-24 の ⅹⅸ）。注釈で決めたレシーバ（`vs[0]`）は確かめる
    for (name, callee) in [("add", "V____add__"), ("scale", "V____mul__")] {
        let (f, direct) = uses(name, callee);
        assert_eq!((count(&f, super::CB_METHOD_GUARD), count(&f, super::CB_BINOP), direct), (0, 0, 1), "{name}");
    }
    let (f, direct) = uses("add_elems", "V____add__");
    assert_eq!((count(&f, super::CB_METHOD_GUARD), count(&f, super::CB_BINOP), direct), (1, 1, 1), "a receiver from the annotations");
    let (f, direct) = uses("same", "V____eq__");
    assert_eq!((count(&f, super::CB_METHOD_GUARD), count(&f, super::CB_BINOP), direct), (0, 0, 2), "`!=` is the opposite of `__eq__`");
    let (f, direct) = uses("declines", "V____sub__");
    assert_eq!((count(&f, super::CB_METHOD_GUARD), count(&f, super::CB_BINOP), direct), (0, 1, 0));
    let (f, _) = uses("colors", "x");
    assert_eq!((count(&f, super::CB_EQ_ENUM_MEMBER), count(&f, super::CB_COND_BINOP), count(&f, super::CB_GET_ATTR_IC)), (2, 0, 0));
    assert_eq!(count(&uses("member", "x").0, super::CB_ENUM_MEMBER_IC), 1);
    // `__copy__` のあるモジュール
    let with_copy = src.replace("    fn __sub__", "    fn __copy__(let self) -> V:\n        mut v = V(self.x)\n        return v\n    fn __sub__");
    let (f, direct) = uses_of(&with_copy)("add", "V____add__");
    assert_eq!((count(&f, super::CB_METHOD_GUARD), count(&f, super::CB_BINOP), direct), (0, 1, 0));
}

/// raw レイアウトでないクラスの public の `int` / `float` のフィールドは、スロットのポインタを（変数, フィールド, 読みか書きか）ごとに覚えて使い回す
/// （speed_plan.md 2-5）。ポインタはほかの呼び出しの後と変数への書き込みの後で捨てる。`__init__` の `self`・private・幅のある型・
/// 変数でないレシーバ・種類の違う値は今までのコールバック。
#[test]
fn slots_of_numeric_fields_are_remembered() {
    let src = "\
class B:
    mut name: str
    mut x: float
    mut n: int
    let k: int
    mut w: int32
{PAD}    private:
    mut p: float
    public:
    fn __init__(mut self, let x: float) -> None:
        self.name = \"b\"
        self.x = x
        self.n = 1
        self.k = 2
        self.w = 3
        self.p = 0.0
{PAD_INIT}
    fn secret(mut self) -> float:
        self.p = self.p + 1.0
        return self.p

class A:
    mut name: str
    mut x: float

fn reads(mut b: B, let m: int) -> float:
    mut t = 0.0
    mut i = 0
    while i < m:
        t += b.x + b.x
        t += float(b.n)
        i += 1
    return t

fn writes(mut b: B, let m: int) -> None:
    mut i = 0
    while i < m:
        b.x = 1.5
        b.n += i
        b.n = b.n - 1
        i += 1

fn rebinds(mut b: B, mut c: B) -> float:
    mut x = b
    let a = x.x
    x = c
    return a + x.x

fn others(mut b: B, mut bs: list[B]) -> float:
    b.w = 5
    let q = b.w + b.k
    return bs[0].x + float(q)
";
    // `__init__` は詰め物のフィールドにも代入する（open_bugs.md の #21・2026-12-23）
    let pad_init: String =
        (0..crate::interpreter::value::DIRECT_SLOT_FIELDS_MAX).map(|i| format!("        self.pad{i} = 0\n")).collect();
    let src = src.replace("{PAD}", &unslotted_pad()).replace("{PAD_INIT}", &pad_init);
    let tokens = Lexer::new(&src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let count = |f: &str, n: usize| body_of(f).matches(&format!("i32 0, i32 {n}\n")).count();
    let slots = |f: &str| body_of(f).lines().filter(|l| l.contains("%_fp") && l.contains(" = alloca ptr")).count();
    // 読み: フィールドごとに 1 つの領域（箇所は 3 つ）
    assert_eq!((slots("reads"), count("reads", super::CB_NUM_FIELD_READ_PTR), count("reads", super::CB_NUM_FIELD_PTR)), (2, 3, 0));
    // 書き: `x`・`n`（複合代入と代入が同じ領域）と、`b.n` の読み
    assert_eq!((slots("writes"), count("writes", super::CB_NUM_FIELD_PTR), count("writes", super::CB_NUM_FIELD_READ_PTR)), (3, 3, 1));
    // 変数へ書いたら捨てる（入口の 1 回・`x = b` と `x = c`・コールバックの後）
    let body = body_of("rebinds");
    let drops = body.lines().filter(|l| l.starts_with("  store ptr null, ptr %_fp")).count();
    assert!(drops >= 3, "{body}");
    let lines: Vec<&str> = body.lines().collect();
    let stores: Vec<usize> =
        (0..lines.len()).filter(|&i| lines[i].starts_with("  store i64 ") && lines[i].ends_with(", ptr %_al_x")).collect();
    assert_eq!(stores.len(), 2, "{body}");
    assert!(stores.iter().all(|&i| lines[i + 1].starts_with("  store ptr null, ptr %_fp")), "{body}");
    assert_eq!((slots("others"), slots("B__secret"), slots("A____init__")), (1, 0, 0), "only `b.k`");
    assert_eq!(count("others", super::CB_NUM_FIELD_PTR) + count("A____init__", super::CB_NUM_FIELD_PTR), 0);
}

/// 生成は数をボックスに入れずに渡し、作りたての値の格納は取り出す変種を呼び、結果が必ず作りたての値の関数の呼び出しには作りたてのフラグが
/// 付く（speed_plan.md 2-6）。受けた値を返しうる関数の結果には付かない。
#[test]
fn new_objects_are_made_and_stored_without_boxes() {
    let src = "\
class V:
    mut x: float
    mut n: int

class B:
    mut name: str
    mut pos: V
    mut mass: float
    mut live: bool

    fn __init_marker(let self) -> int:
        return 1

class P:
    mut name: str
    mut mass: float
    fn __add__(let self, let o: P) -> P:
        return P(self.name, self.mass + o.mass)
    fn __sub__(let self, let o: P) -> P:
        return self

fn make(let name: str, let i: int) -> B:
    return B(name, V(1.0, i), float(i), i > 1)

fn both(let i: int) -> B:
    if i > 0:
        return make(\"a\", i)
    return make(\"b\", i)

fn either(let i: int, let b: B) -> B:
    if i > 0:
        return make(\"a\", i)
    return b

fn store(mut b: B, let v: V) -> None:
    b.pos = V(2.0, 1)
    b.pos = v
    b.pos = both(1).pos

fn bind(let i: int, let b: B) -> float:
    mut p = both(i)
    mut q = either(i, b)
    return p.mass + q.mass

fn add(let a: P, let b: P) -> float:
    mut c = a + b
    mut d = a - b
    return c.mass + d.mass
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        // 本体（戻り値を持っているポインタで返す関数は `@f_own`・3-10 の ⅳ。`_impl` はその包み）
        let start = ir
            .find(&format!("define internal {{ i64, {{ ptr, i64 }} }} @{f}_own("))
            .or_else(|| body_start(&ir, f))
            .unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    // `B(..)`: 引数 4 つ（文字列・作りたての `V`・`float`・真偽値のボックス）。数は種類 2 と、ビットのまま
    // （`V(..)` は raw レイアウトの直接の生成で、外れたときの経路だけがボックスに入れる）
    // 引数 1 は生成の結果なのでフラグつきの生成（3-1 の ⅳ の ①・`CB_CONSTRUCT_ARGS_BUILT`）
    assert_eq!(
        (count("make", super::CB_CONSTRUCT_ARGS_BUILT), count("make", super::CB_CONSTRUCT_ARGS), count("make", super::CB_CONSTRUCT_IC)),
        (1, 0, 1)
    );
    // `B` はスロットを持つクラスなので、生成コードが `V(..)` と `float` をポインタへ書き、文字列と真偽値を `CB_INIT_SLOTS` へ渡す（3-1 の ⅳ の ②）。
    // 引数の配列は `CB_INIT_SLOTS` の前と、外れたときの経路の 2 回作る。スロットへ移す `V(..)` はアリーナに積まずに作る（3-10 の ⅰ）。`make` は
    // `return` が生成だけなので本体は `@make_own` で、`B(..)` もアリーナに積まずに作り、残りのスロットはポインタの版で格納する（3-10 の ⅳ）
    assert_eq!(
        (
            count("make", super::CB_NEW_INSTANCE),
            count("make", super::CB_ALLOC_INSTANCE),
            count("make", super::CB_INIT_SLOTS),
            count("make", super::CB_INIT_SLOTS_AT)
        ),
        (0, 2, 0, 1)
    );
    let kinds: Vec<&str> = body("make").into_iter().filter(|l| ["  store i64 0, ptr", "  store i64 1, ptr", "  store i64 2, ptr"].iter().any(|k| l.starts_with(k))).collect();
    assert_eq!(kinds.iter().filter(|l| l.starts_with("  store i64 2,")).count(), 2, "{kinds:?}");
    assert!(body("make").iter().any(|l| l.contains("bitcast double") && l.ends_with("to i64")));
    // 作りたてのフラグ: 引数 1 の `V(..)`（bit 2）・生成の結果のフラグも引数 1（bit 1）。真偽値のボックスは決まったスロット
    let call = body("make").into_iter().rfind(|l| l.contains("(ptr") && l.contains("i32 4, i32 ")).expect("the call").to_string();
    assert!(call.ends_with("i32 4, i32 2)"), "{call}");
    // 格納: 作りたての `V(..)` だけ
    assert_eq!((count("store", super::CB_ASSIGN_ATTR_FRESH), count("store", super::CB_ASSIGN_ATTR_IC)), (1, 2));
    // 束縛: `both(..)` の結果は作りたて、`either(..)` は違う
    let binds = |f: &str| -> Vec<bool> {
        let fresh = crate::interpreter::BindCopy::FRESH_BIT;
        body(f)
            .iter()
            .enumerate()
            .filter(|(_, l)| l.contains("%ArCallbacks") && l.ends_with(&format!("i32 {}", super::CB_BIND_VALUE)))
            .map(|(i, _)| {
                let call = body(f)[i..].iter().find(|l| l.contains("call i64") && l.contains("(i32 ")).expect("a call").to_string();
                let mode: i32 = call.split("(i32 ").nth(1).unwrap().split(',').next().unwrap().parse().unwrap();
                mode & fresh != 0
            })
            .collect()
    };
    // `both(..)` は `return` が持っているポインタで返す関数の呼び出しだけなので、それも持っているポインタで返し（3-10 の ⅹ）、`mut p = both(i)` は
    // ポインタで持つローカル（束縛のコールバックを通らない）。`either(..)` の結果は作りたてでない
    assert_eq!(binds("bind"), [false]);
    assert!(body("bind").iter().any(|l| l.contains("call { i64, { ptr, i64 } } @both_own(")), "{:?}", body("bind"));
    // `mut c = a + b` は `__add__` が作りたての `P` を返すのでポインタで持つローカル（3-24 の ⅹⅹⅳ・以前は作りたてのフラグの束縛）。`a - b` は
    // `self` を返すので作りたてでない
    assert_eq!(binds("add"), [false]);
    assert!(body("add").iter().any(|l| l.contains("call { i64, { ptr, i64 } } @P____add___own(")), "{:?}", body("add"));
}

/// エラーを積みうるコールバックと、エラーになりうる関数の直接呼び出しの直後だけで確かめて抜ける（object_memory_plan.md 4-3 の ⅰ）。ループの反復の
/// 終わりと再帰の入口には何も足さない（#53 の確かめは、エラーの後も続きを走っていたときのもの）。数だけのループ・関数にも何も足さない。
#[test]
fn errors_are_checked_right_after_the_call_that_raised() {
    let src = "fn scan(let xs: list[int]) -> int:
    mut i = 0
    while xs[i] == 0:
        i += 1
    return i

fn numbers(let n: int) -> int:
    mut t = 0
    for i in range(n):
        t += i * i
    mut k = 0
    while k < t:
        k += 3
    return k

fn read(let xs: list[int], let i: int) -> int:
    return xs[i]

fn calls(let xs: list[int], let n: int) -> int:
    mut t = 0
    for i in range(n):
        t += read(xs, i)
    return t

fn calls_numbers(let n: int) -> int:
    mut t = 0
    for i in range(n):
        t += numbers(i)
    return t

fn down(let xs: list[int], let i: int) -> int:
    if i < 0:
        return 0
    return read(xs, i) + down(xs, i - 1)

fn ping(let xs: list[int], let i: int) -> int:
    if xs[i] == 1:
        return i
    return pong(xs, i + 1)

fn pong(let xs: list[int], let i: int) -> int:
    return ping(xs, i + 1)

fn fact(let n: int) -> int:
    if n < 2:
        return 1
    return n * fact(n - 1)

fn outer(let xs: list[int]) -> int:
    return down(xs, 1)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}_impl(")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("
")
    };
    // (コールバックの戻り値の確かめ, 直接呼び出しの状態の確かめ)
    let failed_marks = |f: &str| body(f).lines().filter(|l| l.contains("= icmp eq i64 %") && l.ends_with(", -2")).count();
    let got: Vec<(&str, usize, usize)> = ["scan", "numbers", "read", "calls", "calls_numbers", "down", "ping", "pong", "fact", "outer"]
        .into_iter()
        .map(|f| (f, failed_marks(f), status_checks(&body(f))))
        .collect();
    assert_eq!(
        got,
        [
            ("scan", 1, 0),
            ("numbers", 0, 0),
            ("read", 1, 0),
            // ⚠ ここから下は int の加減乗を持つ関数を呼ぶ: あふれて `OverflowError` で戻りうる（open_bugs.md の #22）ので、呼んだ後に確かめる
            ("calls", 0, 1),
            ("calls_numbers", 0, 1),
            ("down", 0, 2),
            ("ping", 1, 1),
            ("pong", 0, 1),
            ("fact", 0, 1),
            ("outer", 0, 1),
        ]
    );
    assert!(!ir.contains("load atomic i32, ptr %_pf"), "no pending flag is read");
}

/// 添字への代入と複合代入（speed_plan.md 2-7）: 数の要素はポインタへ書き、ほかは `CB_SET_ITEM`。容器とキーの評価が何も起こさない複合代入は
/// 1 回だけ評価し、呼び出しのあるものは VM と同じく 2 回。
#[test]
fn items_are_assigned_in_native_code() {
    let src = "\
class B:
    mut name: str
    mut xs: list[float]

fn nums(mut xs: list[float], mut d: dict[str, int], let i: int) -> None:
    xs[i] = 1.5
    d[\"k\"] = i

fn mixed(mut xs: list[str], mut vs: list[list[int]], let s: str) -> None:
    xs[0] = s
    vs[1] = [1, 2]

fn fused(mut xs: list[int], mut b: B, let i: int) -> None:
    xs[i] += 2
    xs[i + 1] *= i
    xs[0] //= 2
    b.xs[i] -= 1.0

fn slow(mut xs: list[int], mut b: B, let i: int) -> None:
    xs[i] <<= 1
    xs[i] **= 2

fn twice(mut xs: list[int], let i: int) -> None:
    xs[pick(i)] += 1

fn pick(let i: int) -> int:
    return i

fn text(mut xs: list[str], let i: int, let s: str) -> None:
    xs[i] += s

";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    // `mut` の数の `list` の仮引数を持つ関数は、本体が `_pre`（呼ぶ側がポインタで渡しうる・object_memory_plan.md 3-11 の ⅲ）
    let body = |f: &str| -> Vec<&str> {
        let def = |v: &str| ir.lines().position(|l| l.starts_with("define") && l.contains(&format!("@{f}_{v}(")));
        let start = def("pre").or_else(|| def("impl")).unwrap_or_else(|| panic!("{f} is defined"));
        ir.lines().skip(start).take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    let all = |f: &str| (count(f, super::CB_ELEM_NUM_PTR), count(f, super::CB_SET_ITEM), count(f, super::CB_SUBSCRIPT_NUM));
    // ポインタ 1 つにつき、外れの経路の `CB_SET_ITEM` 1 つ。数の `list` の仮引数（`nums` の `xs`・`fused` / `slow` / `twice` の `xs`）はポインタで受け取り、
    // `@_ar_list_get_num` / `@_ar_list_set_num` の外れたときの経路が `CB_SUBSCRIPT_NUM` / `CB_SET_ITEM`（object_memory_plan.md 3-11 の ⅱ）
    assert_eq!(all("nums"), (1, 2, 0));
    assert_eq!(count("nums", super::CB_MAKE_FLOAT) + count("nums", super::CB_MAKE_STR_IC), 0);
    assert_eq!(all("mixed"), (0, 2, 0));
    // 作りたてのリストは取り出す（値の種類 3）
    assert!(body("mixed").iter().any(|l| l.contains("call i32") && l.contains(", i32 3, i64 ")));
    // `b.xs[i] -= 1.0` はスロットのポインタで読んで書く（外れたときの経路が `CB_SUBSCRIPT_NUM` / `CB_SET_ITEM`・object_memory_plan.md 3-11 の ⅳ）
    assert_eq!(all("fused"), (0, 4, 4));
    assert_eq!(count("fused", super::CB_GET_ATTR_IC), 1, "`b.xs` is read once (only when the slot is empty)");
    let (ptr, set, _) = all("slow");
    assert_eq!((ptr, set), (0, 2));
    // `pick` は 1 回だけ呼ぶ（容器とキーは 1 回だけ評価する・known_bugs.md #71）
    assert_eq!((all("twice").0, body("twice").iter().filter(|l| l.contains("@pick_impl(")).count()), (0, 1));
    assert_eq!((count("text", super::CB_STR_CONCAT), count("text", super::CB_BINOP)), (1, 0));
}

/// 組の分解と多ターゲットの `for`（speed_plan.md 2-20）: 組のリテラルで要素が数・文字列なら組を作らず、`enumerate(リスト)` と `d.items()` は
/// 組を作らずに回す。ほかは分解のコールバック。要素が Python のオブジェクトでありうる `for` だけ、反復ごとに確かめる（known_bugs.md #60）。
#[test]
fn tuples_are_unpacked_in_native_code() {
    let src = "\
class V:
    mut x: float

fn literal(let n: int, let s: str) -> int:
    let a, mut b = (n, s)
    b += \"!\"
    let c, let d = (n * 0.5, True)
    return a

fn boxed(let v: V) -> float:
    let a, let b = (v, 1)
    return a.x

fn value(let t: tuple[int, float, str]) -> float:
    let i, mut f, let s = t
    return float(i) + f

fn rest(let t: tuple[int, float, str]) -> int:
    let i, _ = t
    return i

fn enumerated(let xs: list[int], let ws: list[str], let n: int) -> int:
    mut t = 0
    for i, x in enumerate(xs):
        t += i * x
    for i, w in enumerate(ws, n):
        t += i
    return t

fn items(let d: dict[str, float]) -> float:
    mut t = 0.0
    for k, v in d.items():
        t += v
    return t

fn pairs(let ps: list[tuple[int, str]]) -> int:
    mut t = 0
    for n, s in ps:
        t += n
    return t

fn untyped(let xs: list[Any], let d: dict[str, Any], let ps: list[Any]) -> int:
    mut n = 0
    for x in xs:
        n += 1
    for k, v in d.items():
        n += 1
    for i, x in enumerate(xs):
        n += 1
    for a, b in ps:
        n += 1
    return n

fn typed(let vs: list[V], let s: str) -> int:
    mut n = 0
    for v in vs:
        n += 1
    for c in s:
        n += 1
    return n

fn comprehension(let ps: list[tuple[int, int]]) -> list[int]:
    return [a + b for a, b in ps]

fn copies(let vs: list[V]) -> list[float]:
    return [v.x for mut v in vs]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    // (組を作る・分解・要素を 1 つずつ取る `for` の入口・items の入口)
    let all = |f: &str| (count(f, super::CB_MAKE_SEQ), count(f, super::CB_UNPACK), count(f, super::CB_ITER_BEGIN), count(f, super::CB_ITER_BEGIN_ITEMS));
    assert_eq!(all("literal"), (0, 0, 0, 0));
    assert_eq!(all("boxed"), (1, 1, 0, 0));
    assert_eq!(all("value"), (0, 1, 0, 0));
    assert_eq!(count("value", super::CB_TO_FLOAT) + count("value", super::CB_EXPECT_NUM), 0, "numbers are received unboxed");
    assert_eq!(all("rest"), (0, 1, 0, 0));
    // `enumerate(ws, n)`（`list[str]`）も要素の文字列のボックスのポインタを並べる入口（3-21 の ⅳ・`CB_ITER_BEGIN_NUM` の種類 `ITER_KIND_STR`）
    assert_eq!((all("enumerated"), count("enumerated", super::CB_ITER_BEGIN_NUM)), ((0, 0, 0, 0), 2));
    assert_eq!(all("items"), (0, 0, 0, 1));
    assert_eq!(all("pairs"), (0, 1, 1, 0));
    // `d.items()` と `enumerate(xs)` と組の分解（どれも `CB_UNPACK`）。`for x in xs`（`list[Any]`）はタグと中身の組を並べる入口
    // （`CB_ITER_BEGIN_NUM` の種類 `ITER_KIND_TAGGED`・object_memory_plan.md 3-27 の ⅳ）。ボックスのタグの要素だけ `CB_UNPACK` で照らす
    assert_eq!((all("untyped"), count("untyped", super::CB_ITER_BEGIN_NUM)), ((0, 4, 3, 0), 1));
    // `for v in vs`（`list[V]`・`v` を使わない）は要素を積まない入口（3-1 の ⅱ の ⑤）。`list[V]` の仮引数はポインタで受け取るのでスロットのポインタで入る
    // （object_memory_plan.md 3-11 の ⅹ）。`for c in s`（`str`）は中身のバイトを読んで回るので入口のコールバックが無い（3-13 の ⅳ）
    assert_eq!((all("typed"), count("typed", super::CB_ITER_BEGIN_PINNED_AT)), ((0, 0, 0, 0), 1));
    assert_eq!(all("comprehension"), (0, 1, 1, 0));
    // `for mut` は要素を写して束縛する（full_compile_plan.md 5-5）
    assert_eq!(count("copies", super::CB_BIND_VALUE), 1, "{:?}", body("copies"));
}

/// スライス（speed_plan.md 2-21）: 読みと代入はスライスの値を作らないコールバック 1 回で、境界の整数はボックスに入れない。添字の直下でない
/// スライス（`a[1:, 0]`）・スライスへの複合代入は対象外。
#[test]
fn slices_are_compiled() {
    let src = "\
fn read(let xs: list[int], let s: str, let i: int) -> str:
    let a = xs[i:i + 2]
    let b = xs[:]
    return s[1:-1]

fn bound(let xs: list[int], let lo: Option[int]) -> list[int]:
    return xs[lo:]

fn write(mut xs: list[int], let i: int) -> None:
    xs[i:i + 1] = [1, 2]

fn compound(mut xs: list[int]) -> None:
    xs[0:1] += [1]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    assert_eq!((count("read", super::CB_SUBSCRIPT_SLICE), count("read", super::CB_MAKE_INT)), (3, 0));
    // 種類: i:i+2 = 生・生・省略（1 | 1 << 2 = 5）、[:] = 0、[1:-1] = 5
    let kinds: Vec<&str> = body("read")
        .into_iter()
        .filter(|l| l.contains("call i64 (i64, i32, i64, i64, i64)"))
        .map(|l| l.split(", i32 ").nth(1).unwrap().split(',').next().unwrap())
        .collect();
    assert_eq!(kinds, ["5", "0", "5"]);
    // 束縛: リストは作りたてのフラグ、文字列は束縛しない
    assert_eq!(count("read", super::CB_BIND_VALUE), 2);
    assert!(body("bound").iter().any(|l| l.contains("call i64 (i64, i32, i64, i64, i64)") && l.contains(", i32 2, ")));
    assert_eq!(count("write", super::CB_SET_SLICE), 1);
    assert!(!ir.contains("@compound_impl("));
}

/// 列のリテラル（speed_plan.md 2-26・2-22）: 数はボックスに入れず、全部数のリテラルなら並びは定数。数・文字列だけのリスト・タプルは束縛の
/// コールバックを呼ばない。
#[test]
fn sequence_literals_build_no_boxes() {
    let src = "\
class V:
    mut x: float

fn constants() -> int:
    let xs = [1, 2, 3]
    mut fs = [0.5, 1.5]
    let t = (1, 2)
    return xs[0]

fn values(let n: int, let s: str) -> int:
    let xs = [n, n + 1]
    let m = [s, s + \"!\"]
    let t = (n, s, True)
    return xs[0]

fn objects(mut v: V) -> float:
    let xs = [v, V(1.0)]
    return xs[0].x

fn sets(let n: int) -> bool:
    let s = {1, 2, n}
    return n in s
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    // 型の付いたリストは配列の種類つきの `make_seq_of`（3-1 の ⅲ の ②）。どちらも同じ作り方
    let seqs = |f: &str| count(f, super::CB_MAKE_SEQ) + count(f, super::CB_MAKE_SEQ_OF);
    let all = |f: &str| (seqs(f), count(f, super::CB_BIND_VALUE), count(f, super::CB_MAKE_INT) + count(f, super::CB_MAKE_FLOAT));
    // 数だけの組 `let t = (1, 2)` は要素ごとの変数で持つので作らない（object_memory_plan.md 3-27 の ⅵ・`tuple_locals.rs`）
    assert_eq!(all("constants"), (2, 0, 0));
    assert!(!body("constants").iter().any(|l| l.contains("%_cargs")), "the elements are a constant");
    assert!(ir.contains("= private unnamed_addr constant [3 x { i64, i64 }]"));
    assert_eq!(all("values"), (3, 0, 0));
    // オブジェクトを含むリストは束縛（写すか・フリーズ）を今までどおり
    // （`V(..)` は raw レイアウトの直接の生成で、外れたときの経路だけがボックスに入れる）
    assert_eq!((all("objects").0, all("objects").1), (1, 1));
    assert_eq!((all("sets").0, all("sets").1), (1, 1));
}

/// `try`（speed_plan.md 2-23）: エラーを積みうるものが無い本体には何も足さず、あるものは直後に 1 回だけフラグを読む。`finally` は抜け方ごとに
/// 複製する。例外の経路が積むハンドルはその場で巻き戻し、反復ごとの巻き戻しを要らなくする。
#[test]
fn try_checks_only_what_can_fail() {
    let src = "\
class MyErr(Error):
    mut n: int

fn numbers(let n: int) -> int:
    mut acc = 0
    mut i = 0
    while i < n:
        try:
            acc += i
        except ValueError:
            acc += 1
        i += 1
    return acc

fn lookups(let xs: list[str], let n: int) -> str:
    mut s = \"\"
    try:
        s = xs[n]
    except IndexError as e:
        return str(e)
    return s

fn leaves(let n: int) -> int:
    for i in range(n):
        try:
            if i == 1:
                continue
            if i == 2:
                break
            if i == 3:
                return i
        finally:
            abs_count(i)
    return 0

fn abs_count(let n: int) -> int:
    return abs(n)

fn again(let n: int) -> int:
    try:
        raise MyErr(\"m\", n)
    except ValueError:
        return 1
    except MyErr as mut e:
        raise

fn loop_in_try(let xs: list[int]) -> int:
    mut t = 0
    try:
        for x in xs:
            t += xs[x]
    except IndexError:
        t = -1
    return t

fn escapes(let n: int) -> int:
    mut acc = 0
    for i in range(n):
        try:
            acc += 10 // i
        except ZeroDivisionError:
            continue
    return acc

fn nested(let n: int) -> int:
    try:
        return n
    finally:
        try:
            abs_count(1)
        finally:
            try:
                abs_count(2)
            finally:
                try:
                    abs_count(3)
                finally:
                    try:
                        abs_count(4)
                    finally:
                        abs_count(5)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}_impl(")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    let flags = |f: &str| body(f).iter().filter(|l| l.contains("load atomic i32")).count();
    // 本体にエラーを積みうるものは無いので、確かめを何も足さない（スレッドのフラグはどこでも読まない・4-3 の ⅰ）。反復ごとの巻き戻しも無い
    assert_eq!((flags("numbers"), count("numbers", super::CB_EXC_PENDING)), (0, 0));
    // 例外の処理を終えるのは、`except` の終わり・送出し直す前と、`except` の中の `acc += 1` があふれて戻る経路（open_bugs.md の #22）
    assert_eq!((count("numbers", super::CB_CATCH_EXCEPTION), count("numbers", super::CB_EXC_MATCH), count("numbers", super::CB_END_HANDLING)), (1, 1, 3));
    // `except` の入口はまず実行時の表の `catch_pending` で処理に入り、インタープリターの経路のエラーだけを `catch_exception` へ回す（3-20 の ⅸ）。
    // `except ValueError` は型記述子で照らし（実行時の表の `handled_is`）、決まらなければポインタからハンドルを作って（実行時の表の `handled_addr`・`obj_to_handle`）名前で照らす
    assert_eq!(
        (count("numbers", super::CB_CATCH_PENDING), count("numbers", super::CB_HANDLED_IS), count("numbers", super::CB_HANDLED_ADDR)),
        (1, 1, 1)
    );
    // 保存点は例外の経路に 1 つ（ループの保存点は積む箇所の前で遅らせて取る・3-14 の ⅶ）、巻き戻しは `except` の終わりと送出し直す前
    assert_eq!((count("numbers", super::CB_ARENA_SAVE), count("numbers", super::CB_ARENA_COMPACT)), (1, 2));
    assert!(body("numbers").iter().any(|l| l.contains("call void @_ar_lazy_save(ptr %_ls")), "the loop takes its save point lazily");
    // 読み出しの後に確かめる。`s` はポインタで持つ `str` のローカル（3-13 の ⅰ）で、領域へ書く `str_concat_into_h` もエラーを積みうるので、その後にも
    // 確かめる。`str(e)` の後と、`as e` の束縛のエラーも（束縛のエラーでも処理を終える: 照合・束縛のエラー・`return`・送出し直し）
    assert_eq!(flags("lookups"), 0);
    assert_eq!(body("lookups").iter().filter(|l| l.contains("= icmp slt i32 ") || l.ends_with(", -2")).count(), 4);
    assert_eq!(count("lookups", super::CB_END_HANDLING), 4);
    // `finally` の複製: 正常・continue・break・return・例外の経路
    let finals = body("leaves").iter().filter(|l| l.contains("@abs_count_")).count();
    assert_eq!(finals, 5);
    // `raise` はコンパイルの対象で、今処理している例外を送出し直す（どの `except` にも合わないときも）
    // `raise MyErr(..)` は実行時の表の `raise_at`（インスタンスの借りたポインタと、関数の名前を持つ送出の箇所の定数・3-20 の ⅷ）。インスタンスで
    // なければ `raise_value` へ回る経路も 1 つある。送出し直すのは実行時の表の `reraise`（`except MyErr` の本体と、どれにも合わないとき・3-20 の ⅸ）
    assert_eq!((count("again", super::CB_RAISE_VALUE), count("again", super::CB_RERAISE)), (1, 2));
    assert!(ir.contains("{ ptr, i64, i64, i64, ptr, i64 }"), "the raise site is a constant");
    assert!(ir.contains(r#"c"again\00""#), "the raise site holds the function name");
    // `try` の中の `for` から例外の経路へ飛ぶときも反復を捨てる（ループの出口と、確かめの後の経路）
    assert!(count("loop_in_try", super::CB_ITER_DROP) >= 2, "{}", count("loop_in_try", super::CB_ITER_DROP));
    // `except` から `continue` で抜けると例外の経路の巻き戻しが通らないので、反復ごとの巻き戻しが残る（保存点は例外の経路。ループの保存点は
    // 遅らせて取り、例外の経路の保存点が場所を埋める・3-14 の ⅶ）
    assert_eq!(count("escapes", super::CB_ARENA_SAVE), 1);
    assert!(body("escapes").iter().any(|l| l.contains("store volatile i64 -1, ptr %_ls")), "the loop takes its save point lazily");
    // `finally` の入れ子は 4 段まで（VM と同じ）
    assert!(!ir.contains("@nested_impl("));
}

/// 入れ子の `fn` の持ち上げ（speed_plan.md 2-24）: 外の書き換えられない値だけを捕まえ、直接呼ぶだけの `fn` は、捕まえた値を引数に足した
/// 内部関数になり、外の関数から直接呼ばれる。公開の表には載らない。ほかの形（5-5）は
/// `nested_functions_use_cells_and_values_only_when_needed`。
#[test]
fn nested_fns_are_lifted() {
    let src = "\
fn add(let a: int, let b: int) -> int:
    return a + b

fn outer(let n: int) -> float:
    let k = 2.0
    fn addk(let x: float) -> float:
        return x + k
    return addk(1.0) + float(n)

fn shadow(let a: int) -> int:
    let d = 1000
    fn add(let x: int, let y: int) -> int:
        return x + y + d
    return add(a, 1)

fn rec(let n: int) -> int:
    let base = 1
    fn go(let m: int) -> int:
        if m <= 1:
            return base
        return m * go(m - 1)
    return go(n)

fn as_value(let n: int) -> int:
    fn inc(let x: int) -> int:
        return x + n
    let f = inc
    return f(1)

fn mut_capture(let n: int) -> int:
    mut total = 0
    fn bump(let v: int) -> None:
        total += v
    bump(n)
    return total
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, exports) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    // 捕まえた値（`k`）は数のまま足した仮引数で渡る
    assert!(ir.contains("define internal { i64, double } @outer$addk_impl(double %_h0, double %_h1)"), "{ir}");
    assert!(ir.contains("call { i64, double } @outer$addk_impl(double 1.0, double"), "{ir}");
    // モジュールの同じ名前の関数でなく、入れ子の方を呼ぶ（どの変種でも）
    let shadow: Vec<&str> = ir.lines().skip_while(|l| !l.starts_with("define internal { i64, i64 } @shadow_impl(")).take_while(|l| *l != "}").collect();
    assert!(shadow.iter().any(|l| l.contains("@shadow$add$1_")) && !shadow.iter().any(|l| l.contains("@add_impl(")), "{shadow:?}");
    if let Some(i) = ir.find("@shadow_typed(") {
        let typed: Vec<&str> = ir[i..].lines().take_while(|l| *l != "}").collect();
        assert!(!typed.iter().any(|l| l.contains("@add_typed(")), "{typed:?}");
    }
    // 再帰は捕まえた値を渡し続ける
    assert!(ir.contains("define internal { i64, i64 } @rec$go_impl(i64 %_h0, i64 %_h1)"));
    // 値として使う・`mut` を捕まえる形も機械語になる
    assert!(ir.contains("@as_value$inc_impl(") && ir.contains("@mut_capture$bump_impl("));
    // 持ち上げた関数は公開の表に載らない
    let names: Vec<&str> = exports.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["add", "outer", "shadow", "rec", "as_value", "mut_capture"]);
}

/// `loop_yield`（speed_plan.md 2-17）: 数はボックスに入れずに足し、足すことで反復ごとの巻き戻しが要るループにしない。
#[test]
fn accumulation_pushes_nothing() {
    let src = "\
fn counts(let n: int) -> list[int]:
    mut i = 0
    let out = while i < n ->list[int]:
        loop_yield i
        i += 1
    return out

fn doubled(let xs: list[int]) -> list[int]:
    let out = for x in xs ->list[int]:
        loop_yield x * 2
    return out

fn same(let s: str, let n: int) -> list[str]:
    let out = for i in range(n) ->list[str]:
        loop_yield s
    return out
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}_impl(")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    for f in ["counts", "doubled"] {
        assert_eq!(count(f, super::CB_LIST_PUSH_NUM), 1, "{f}");
        assert_eq!((count(f, super::CB_MAKE_INT), count(f, super::CB_LIST_APPEND)), (0, 0), "{f}");
        // 反復の終わりに残す値の巻き戻し（`compact_many`）が無い（`for` の見出しの、低速パスを通ったときだけの巻き戻しは別）
        assert_eq!(count(f, super::CB_COMPACT_MANY), 0, "{f}: no per-round rewind");
    }
    // 何も積まない溜め方（引数をそのまま）は、反復ごとの巻き戻しが要らない
    assert_eq!(count("same", super::CB_COMPACT_MANY), 0);
}

/// `gen` はコルーチンになり、`yield` のたびに 1 つの値を渡して止まる（full_compile_plan.md 5-7・D-15）。値を溜めない。
#[test]
fn a_generator_is_a_coroutine() {
    let src = "\
gen counts(let n: int) -> int:
    mut i = 0
    while i < n:
        yield i
        i += 1

fn total(let n: int) -> int:
    let k = n
    gen up() -> int:
        yield k
    mut t = 0
    for v in counts(n):
        t += v
    for v in up():
        t += v
    return t
";
    let (ir, report) = module_ir_and_report(src);
    let ir = ir.expect("eligible functions");
    assert!(report.iter().all(|(_, o)| matches!(o, super::FnOutcome::Native | super::FnOutcome::NestedNative)), "{report:?}");
    let start = ir.find("void @counts_gen(ptr %args, i32 %_n, ptr %_gs) presplitcoroutine {").expect("the generator entry");
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    // 止まるのは `yield` だけ（入口は最初の `yield` まで進む）
    assert_eq!(body.iter().filter(|l| l.contains("@llvm.coro.suspend(")).count(), 1);
    assert!(!body.iter().any(|l| l.contains(&format!("i32 {}", super::CB_LIST_PUSH_NUM)) && l.contains("%ArCallbacks")), "nothing is collected");
    // 溜めて返す入口は無い
    assert!(!ir.contains("@counts_tl(") && !ir.contains("@counts_impl("));

    // clang 21 までは `llvm.coro.end` が `i1` を返す
    let old = super::gens::with_old_coro_end(&ir).expect("a coroutine");
    assert!(old.contains("declare i1 @llvm.coro.end(") && old.contains("%_gce = call i1 @llvm.coro.end("));
    assert!(!old.contains("void @llvm.coro.end("));
    assert!(super::gens::with_old_coro_end("define void @f() {\nret void\n}").is_none());
}

/// 非同期タスクの本体は、使う外の変数を仮引数に取る内部の関数になり、行（`@_ar_task`）で送る（full_compile_plan.md 5-7・D-15）。
#[test]
fn an_async_body_is_a_function_with_a_row() {
    let src = "\
mut g: int = 1

fn run(let n: int, mut xs: list[int]) -> Any:
    mut mng = AsyncManager(1)
    let unused = 5
    mng <- async->int:
        xs.append(n)
        block_return n + g
    mng.wait_for_finish()
    return mng.results
";
    let (ir, report) = module_ir_and_report(src);
    let ir = ir.expect("eligible functions");
    assert!(report.iter().all(|(_, o)| !matches!(o, super::FnOutcome::Interpreted(_) | super::FnOutcome::TopInterpreted(_))), "{report:?}");
    let row = ir.lines().find(|l| l.starts_with("@_ar_task0 =")).expect("the row of the task");
    assert!(row.contains("run$async.0_tl"), "{row}");
    // 使う名前だけを渡す
    for name in ["n", "xs", "g"] {
        assert!(ir.contains(&format!("c\"{name}\"")) || ir.contains(&format!("c\"{name}\\00\"")), "{name}");
    }
    assert!(!row.contains("unused") && !ir.contains("c\"unused"), "a name the task does not use");
}

/// ガード付きのメソッド呼び出し（object_memory_plan.md 3-1 の ⅱ）: レシーバの変数のブロックが取れていれば、バイト 8〜15（クラスの型記述子）を
/// ガードのセルと比べ（`mut self` なら不変のフラグも見て）、合えば `CB_METHOD_GUARD` を呼ばずに直接呼ぶ。直接呼ぶ変種には
/// 確かめたブロックを渡す（`ptr %_bps`）。合わなければ今までのコールバックのガードへ回る。
/// ⚠ `push` は `raise`（コールバック）を持つのでポインタで呼ぶ変種を作らない（あふれだけなら作る・3-1 の ⅵ の ④ の ②。作ると呼び出しが
///   その変種の高速パスになり、ここで見るガードの経路を通らない）。
#[test]
fn guarded_method_calls_check_the_receiver_block_inline() {
    use crate::interpreter::value::block;
    let src = "\
class P:
    mut x: float
    mut n: int

    fn push(mut self, let k: float) -> None:
        self.x = self.x + k
        self.n += 1
        if self.n < 0:
            raise ValueError(\"negative\")

fn run(mut ps: list[P]) -> float:
    mut acc = 0.0
    for p in ps:
        p.push(1.0)
        acc += p.x
    return acc
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "run").expect("run is compiled");
    let run: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let text = run.join("\n");
    let guard_field = format!("i32 0, i32 {}", super::CB_METHOD_GUARD);
    let guard_at = run.iter().position(|l| l.ends_with(&guard_field)).unwrap_or_else(|| panic!("the callback guard remains:\n{text}"));
    // コールバックのガードより前に、ブロックのバイト 8〜15 とガードのセル（`@_icN`）を比べ、バイト 16〜23 の不変のフラグを見る
    let before = &run[..guard_at];
    let class_word = format!("i64 {}", block::CLASS_OFFSET);
    let flags_word = format!("i64 {}", block::FLAGS_OFFSET);
    assert!(before.iter().any(|l| l.contains("getelementptr inbounds i8, ptr ") && l.ends_with(&class_word)), "{text}");
    assert!(before.iter().any(|l| l.contains("load atomic i64, ptr @_ic") && l.contains("monotonic")), "{text}");
    assert!(before.iter().any(|l| l.contains("getelementptr inbounds i8, ptr ") && l.ends_with(&flags_word)), "{text}");
    assert!(before.iter().any(|l| l.ends_with(&format!(", {}", block::IMMUTABLE))), "mut self checks the immutable flag:\n{text}");
    // 直接呼ぶ変種へ確かめたブロックを渡す（空ではない）
    let call = run.iter().find(|l| l.contains("call { i64, i64 } @P__push_pre(")).unwrap_or_else(|| panic!("{text}"));
    assert!(!call.ends_with("ptr null)"), "the checked block is handed over: {call}");
}


/// `for x in <list[クラス]>` で本体がループ変数を属性の読み書きとレシーバにしか使わないループは、要素を積まない入口
/// （`CB_ITER_BEGIN_PINNED`・object_memory_plan.md 3-1 の ⅱ の ⑤）で入り、反復ごとにピン留めのスロットの値を要素に替えて、ループ変数をスロットの
/// ハンドルにする。ループ変数のブロックの領域は要素のブロックで始める。値として使う・`self` を返すコンパイル済みのメソッドのレシーバにする
/// ループは今までの入口（`CB_ITER_BEGIN`）。コンパイルしないメソッド（VM がレシーバを写す）のレシーバはピン留めの経路でよい。
#[test]
fn pinned_loops_walk_the_snapshot_without_pushing() {
    let src = "\
class P:
    mut x: float
    mut n: int

    fn push(mut self, let k: float) -> None:
        self.x = self.x + k
        self.n += 1

    fn twice(mut self) -> None:
        self.push(1.0)
        self.push(1.0)

    fn me(let self) -> P:
        return self

    fn me_again(let self) -> P:
        return self.me()

    fn me_vm(let self) -> P:
        break_point
        return self

fn walk(mut ps: list[P]) -> float:
    mut acc = 0.0
    for p in ps:
        p.push(1.0)
        p.twice()
        p.x += 0.5
        acc += p.x + float(p.n)
    return acc

fn as_value(mut ps: list[P]) -> int:
    mut keep: list[P] = []
    for p in ps:
        keep.append(p)
    return len(keep)

fn via_me(mut ps: list[P]) -> float:
    mut acc = 0.0
    for p in ps:
        acc += p.me_again().x
    return acc

fn via_vm(mut ps: list[P]) -> float:
    mut acc = 0.0
    for p in ps:
        acc += p.me_vm().x
    return acc
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let field = |n: usize| format!("i32 0, i32 {n}\n");
    // ピン留めの入口（`list[C]` の仮引数はポインタで受け取るのでスロットのポインタで入る `iter_begin_pinned_at`・object_memory_plan.md 3-11 の ⅹ）
    let pinned = |f: &str| {
        let b = body_of(f);
        b.matches(&field(super::CB_ITER_BEGIN_PINNED)).count() + b.matches(&field(super::CB_ITER_BEGIN_PINNED_AT)).count()
    };
    let plain = |f: &str| {
        let b = body_of(f);
        b.matches(&field(super::CB_ITER_BEGIN)).count() + b.matches(&field(super::CB_ITER_BEGIN_AT)).count()
    };
    assert_eq!((pinned("walk"), plain("walk")), (1, 0));
    assert_eq!((pinned("as_value"), plain("as_value")), (0, 1), "the loop variable is used as a value");
    assert_eq!((pinned("via_me"), plain("via_me")), (0, 1), "`me_again` returns `self` through `me`");
    assert_eq!((pinned("via_vm"), plain("via_vm")), (1, 0), "`me_vm` is not compiled (the VM copies the receiver)");
    assert!(!ir.contains("@P__me_vm_impl("));
    // 入口の領域は 32 バイト。反復ごとに、ピン留めの経路なら並びの値（ブロックのポインタ）をスロットの値の `InstRef` のスロットへ書き、変数はスロットのハンドル。
    // 変数のブロックの領域は、変数への `store` の後に空にしてから要素のブロックで始める
    let walk = body_of("walk");
    let lines: Vec<&str> = walk.lines().collect();
    assert!(walk.contains("= alloca [4 x i64]"), "{walk}");
    let to_ptr = lines.iter().position(|l| l.contains(" = inttoptr i64 ") && l.ends_with(" to ptr")).unwrap_or_else(|| panic!("{walk}"));
    let bp = lines[to_ptr].trim_start().split(' ').next().unwrap();
    assert!(lines[to_ptr + 1].trim_start().starts_with(&format!("store ptr {bp}, ptr %_r")), "the slot's value points at the element:\n{walk}");
    let var_store = lines[to_ptr..].iter().position(|l| l.trim_start().starts_with("store i64 ") && l.ends_with(", ptr %_al_p")).unwrap() + to_ptr;
    assert_eq!(lines[var_store + 1].trim(), "store ptr null, ptr %_ip_p", "{walk}");
    // 反復ごとにブロックのバイト 8〜15（クラスの型記述子）を照合のセルと比べ、バイト 0〜7 の借用の bit を見て、合えばブロック・外れたら空で始める（3-1 の ⅲ の ④）
    assert!(lines[var_store + 2].ends_with(&format!(" = getelementptr inbounds i64, ptr {bp}, i64 1")), "{walk}");
    let sel = lines[var_store..].iter().position(|l| l.contains("select i1 ") && l.ends_with(&format!("ptr {bp}, ptr null"))).unwrap() + var_store;
    let chk = lines[sel].trim_start().split(' ').next().unwrap();
    assert_eq!(lines[sel + 1].trim(), format!("store ptr {chk}, ptr %_ip_p"), "{walk}");
    assert!(lines[var_store..sel].iter().any(|l| l.contains("= icmp sge i64 ") && l.ends_with(", 0")), "the borrow bit is checked:
{walk}");
    // ピン留めの経路に入れなかったループ（領域が空）は並びのハンドルを変数へ
    assert!(lines.iter().filter(|l| l.trim_start().starts_with("store i64 %_r") && l.ends_with(", ptr %_al_p")).count() >= 2, "{walk}");
    assert!(!ir.contains(super::stmt::FOR_BLOCK_MARK), "no marker is left");
}

/// 3-1 の ⅲ の ②: 型の付いた `list` のリテラル・空の `[]`・内包は、型検査が書いた配列の種類を `make_seq_of` へ渡して作る。
/// `Value` の配列のリスト・タプルは今までの `make_seq` / `make_list`。
#[test]
fn typed_list_literals_pass_their_kind() {
    let src = "\
class P:
    mut x: float

fn typed(let n: int) -> float:
    mut ps: list[P] = []
    mut fs: list[float] = []
    let lit = [P(1.0)]
    let sq = [p.x for p in ps]
    return float(len(ps) + len(fs) + len(lit) + len(sq))

fn plain(let n: int) -> int:
    let names = [\"a\", \"b\"]
    let pair = (1, 2.0)
    let ss = [s + \"!\" for s in names]
    return len(names) + len(ss)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |f: &str, n: usize| body_of(f).matches(&format!("i32 0, i32 {n}\n")).count();
    // 空の `list[P]`・リテラル・内包の蓄積先の 3 つ。空の `list[float]` はポインタで持つ数の `list`（3-11 の ⅰ）なので `CB_ALLOC_LIST` に種類を渡す
    assert_eq!(calls("typed", super::CB_MAKE_SEQ_OF), 3, "{}", body_of("typed"));
    let typed = body_of("typed");
    assert!(typed.contains(&format!("i32 {})", crate::ast::ListElemKind::Obj as u8)), "{typed}");
    // 数の配列は生成コードの `@_ar_list_new` が作る（3-23 の ⅴ）
    assert!(typed.contains(&format!("@_ar_list_new(i64 {}, i64 4)", crate::ast::ListElemKind::F64 as u8)), "{typed}");
    assert_eq!(calls("plain", super::CB_MAKE_SEQ_OF), 0, "{}", body_of("plain"));
}

/// 3-1 の ⅳ の ①: 生成の結果（`C(..)`）を `append` するときは `CB_LIST_PUSH` に 2 を渡し、生成の引数に生成の結果があれば
/// `CB_CONSTRUCT_ARGS_BUILT` でフラグを渡す。変数の値だけなら今までどおり（`CB_CONSTRUCT_ARGS`・`CB_LIST_PUSH` に 0 / 1）。
/// ⚠ `list` は値として読む仮引数にする（空の `list[H]` のローカル・`list[H]` の仮引数はポインタで持たれ、追加がスロットのポインタの経路になる・
/// object_memory_plan.md 3-11 の ⅶ・ⅹ。`let k = hs` で外す）。
#[test]
fn built_values_are_marked_for_stores() {
    let src = "\
class V:
    mut x: float

class H:
    mut name: str
    mut v: V

fn f(mut hs: list[H]) -> int:
    let k = hs
    hs.append(H(\"a\", V(1.0)))
    mut w = V(2.0)
    hs.append(H(\"b\", w))
    mut h = H(\"c\", w)
    hs.append(h)
    return len(hs)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("@f_impl(").unwrap_or_else(|| panic!("f is compiled:\n{ir}"));
    let body = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    assert_eq!((calls(super::CB_CONSTRUCT_ARGS_BUILT), calls(super::CB_CONSTRUCT_ARGS)), (1, 2), "{body}");
    let pushes: Vec<&str> = body.lines().filter(|l| l.contains("call i32 (i64, i64, i32)")).collect();
    assert_eq!(pushes.len(), 3, "{body}");
    // 生成の結果を 2 回・変数を 1 回
    assert_eq!(pushes.iter().filter(|l| l.ends_with("i32 2)")).count(), 2, "{pushes:?}");
    assert_eq!(pushes.iter().filter(|l| l.ends_with("i32 0)")).count(), 1, "{pushes:?}");
}

/// 3-1 の ⅳ の ②: スロットを持つクラスの生成は、数と作ったばかりの子を生成コードがポインタへ書き（子は参照カウントを 1 足す）、残りの引数だけを
/// `CB_INIT_SLOTS` へ渡す。どの生成も、外れたときの従来の経路（`CB_CONSTRUCT_ARGS(_BUILT)`）を持つ。
#[test]
fn slot_classes_are_built_in_generated_code() {
    let src = "\
class V:
    mut x: float

class H:
    mut name: str
    mut v: V
    mut n: int

class O:
    mut h: H
    mut s: float

fn f(let k: int) -> int:
    mut w = V(2.0)
    let a = H(\"a\", V(1.0), k)
    let b = H(\"b\", w, k)
    let c = O(H(\"c\", V(1.0), k), 1.5)
    return a.n + b.n + c.h.n + len([a, b])
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("@f_impl(").unwrap_or_else(|| panic!("f is compiled:\n{ir}"));
    let body = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    // `a` / `b` は値として使う（`len([a, b])`）ので、ポインタで持つローカル（3-10 の ⅱ）にならずハンドルで持つ。`c` は子の数のフィールド
    // `c.h.n` だけに使うのでポインタで持つ（3-10 の ⅵ）。
    // `V(..)` 3 つ・`H(..)` 3 つ・`O(..)` 1 つは、どれもポインタへ書いて作る。スロットへ移す子（`a` と `c` の `V(..)`・`c` の `H(..)`）と `c` の
    // `O(..)` はアリーナに積まずに作る（3-10 の ⅰ・`CB_ALLOC_INSTANCE`）
    assert_eq!((calls(super::CB_NEW_INSTANCE), calls(super::CB_ALLOC_INSTANCE)), (3, 4), "{body}");
    // 残りの引数（変数の `V`）があるのは `b` の `H(..)` だけ（リテラルの名前は箇所ごとのボックスをスロットへ置く・3-21 の ⅺ）。`O(..)` は子を移して
    // 数を書くだけ
    assert_eq!((calls(super::CB_INIT_SLOTS), calls(super::CB_INIT_SLOTS_AT)), (1, 0), "{body}");
    assert_eq!(body.matches("call void @_ar_str_lit_into(").count(), 3, "{body}");
    // 外れたときの経路: 作ったばかりの子を引数に持つもの（`H(.., V(..), ..)` 2 つ・`O(H(..), ..)`）はフラグつき
    assert_eq!((calls(super::CB_CONSTRUCT_ARGS_BUILT), calls(super::CB_CONSTRUCT_ARGS)), (3, 1), "{body}");
    // 子をスロットへ移しても参照カウントは足さない: どの子もアリーナに積まずに作った持っているポインタで、その参照をスロットへ移す（3-10 の ⅰ。以前は
    // アリーナのスロットも持っていたので `H` へ `V` を 2 回・`O` へ `H` を 1 回足していた）
    let incs = body.lines().filter(|l| l.contains(" = add i64 %") && l.ends_with(", 1")).count();
    assert_eq!(incs, 0, "{body}");
}

/// スロットを持つクラスの `list` / `str` のスロットをポインタで受け渡す（object_memory_plan.md 3-1 の ⅴ の ①）: `x.f.append(..)`・数の配列の `for`・
/// 連結の部分は、スロットのポインタを新しいコールバックへ渡し、外れたときだけ今までの読み出し（`CB_GET_ATTR_IC`）。連結の後ろに利用者のコードを
/// 動かしうる部分（メソッドの呼び出し）があれば、今までどおり先に読む。
#[test]
fn slot_ref_fields_are_passed_by_address() {
    let src = "\
class R:
    mut name: str
    mut xs: list[float]
    mut tags: list[str]
    mut n: int

    fn other(let self) -> str:
        return \"o\"

fn f(mut r: R, let v: float) -> float:
    r.xs.append(v)
    r.tags.append(\"t\")
    mut s = 0.0
    for e in r.xs:
        s += e
    return s

fn g(let r: R) -> str:
    return r.name + \"#\" + str(r.n)

fn h(let r: R) -> str:
    return r.name + r.other()
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |name: &str| {
        let start = body_start(&ir, name).unwrap_or_else(|| panic!("{name} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    let f = body_of("f");
    // 数・値の append と数の配列の入口はスロットのポインタで。読み出しのコールバックは外れたときの経路（3 か所）だけ
    assert_eq!(
        (calls(&f, super::CB_LIST_PUSH_NUM_AT), calls(&f, super::CB_LIST_PUSH_AT), calls(&f, super::CB_ITER_BEGIN_NUM_AT)),
        (1, 1, 1),
        "{f}"
    );
    assert_eq!((calls(&f, super::CB_LIST_PUSH_NUM), calls(&f, super::CB_LIST_PUSH), calls(&f, super::CB_ITER_BEGIN_NUM)), (0, 0, 0), "{f}");
    assert_eq!(calls(&f, super::CB_GET_ATTR_IC), 3, "{f}");
    // スロットの初期化のフラグを見てからポインタを作る
    assert!(f.contains("phi ptr ["), "{f}");
    // `g` は呼ぶ側の領域へ書く（object_memory_plan.md 3-13 の ⅲ）: スロットのポインタの部分（4）を領域へ書く `str_concat_into` も読む
    let g = body_of("g");
    assert_eq!(
        (calls(&g, super::CB_STR_CONCAT_AT), calls(&g, super::CB_STR_CONCAT), g.matches("call void @_ar_concat_into(").count()),
        (0, 0, 1),
        "{g}"
    );
    assert!(g.contains("select i1 ") && g.contains(", i64 0, i64 4"), "{g}");
    // 後ろにメソッドの呼び出しがある連結は、スロットの値を一時領域へ写して渡す（object_memory_plan.md 3-24 の ⅶ）
    let h = body_of("h");
    assert_eq!(
        (calls(&h, super::CB_STR_CONCAT_AT), calls(&h, super::CB_STR_CONCAT), calls(&h, super::CB_STR_CONCAT_INTO_H)),
        (0, 0, 1),
        "{h}"
    );
    assert!(h.lines().any(|l| l.trim_start().starts_with("store ptr %_r") && l.contains(", ptr %_os")), "{h}");
}

/// スロットを持つクラスの `__init__` の最初の数の書き込みをポインタで（object_memory_plan.md 3-24 の ⅷ）: スロットが初期化されていなければ、プレフィックスの前の
/// 可変のフラグの 8 バイト（`prefix_layout::mut_word_offset`）に宣言のとおりのフラグを書く（`mut` は立てる・`let` は倒す）。`let` のスロットは初期化のフラグがクリアされて
/// いるときだけ書く（高速パスの条件に初期化の bit が入る）。
#[test]
fn first_numeric_writes_set_the_mutability_bits() {
    use crate::interpreter::value::{block, prefix_layout};
    let src = "\
class K:
    let a: int
    mut b: float
    mut tag: str

    fn __init__(mut self, let a: int, let b: float, let tag: str) -> None:
        self.a = a
        self.b = b
        self.tag = tag
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "K____init__").unwrap_or_else(|| panic!("__init__ is compiled:\n{ir}"));
    let body = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let off = prefix_layout::mut_word_offset(3, 0);
    // 数のスロット 2 つと、`str` のスロット（ポインタで受け取る仮引数から・3-24 の ⅸ）
    assert_eq!(body.lines().filter(|l| l.ends_with(&format!(", i64 {off}"))).count(), 3, "the word is reached three times:\n{body}");
    assert!(body.lines().any(|l| l.contains(" = or i64 %_r") && l.ends_with(", 4")), "`mut tag` (slot 2) is set:\n{body}");
    // `let a`（スロット 0）は倒し、`mut b`（スロット 1）は立てる
    assert!(body.lines().any(|l| l.contains(" = and i64 %_r") && l.ends_with(", -2")), "{body}");
    assert!(body.lines().any(|l| l.contains(" = or i64 %_r") && l.ends_with(", 2")), "{body}");
    // `let a` の高速パスは初期化のフラグも見る（不変のフラグとスロット 0 の初期化の bit）
    let mask = (block::IMMUTABLE | block::init_bit(0)) as i64;
    assert!(body.lines().any(|l| l.ends_with(&format!(", {mask}"))), "{body}");
}

/// 数でないフィールドをスロットからポインタで読む（object_memory_plan.md 3-24 の ⅶ）:
/// - 連結の後ろの葉が利用者のコードを動かすなら、`str` のスロットのボックスを一時領域へコピー（参照カウントを足す）、領域を部分の種類 4 で渡して、
///   連結の後で手放す（`@_ar_text_drop`）
/// - `x.f == "lit"` はスロットのボックスの中身を `@_ar_bytes_eq` で比べる（どちらの順でも・入れ子のレシーバも）
/// - レシーバ `x.c`（子のインスタンスのスロット）のスロットもポインタで読み、外れたときの経路は `x.c` を `CB_ATTR_BLOCK` と同じ IC のセルで読む（違うセルだと
///   `CB_ATTR_BLOCK` のセルが埋まらず、毎回外れる）
#[test]
fn non_numeric_fields_are_read_by_address() {
    let src = "\
class Leaf:
    mut name: str
    mut xs: list[int]

class Node:
    mut leaf: Leaf
    mut label: str

    fn relabel(mut self) -> str:
        self.label = \"z\"
        return \"#\"

fn snap(mut n: Node) -> str:
    return n.label + n.relabel()

fn eqs(let n: Node) -> int:
    mut k = 0
    if n.label == \"a\":
        k += 1
    if \"b\" != n.leaf.name:
        k += 2
    return k

fn nested(mut n: Node) -> int:
    n.leaf.xs.append(1)
    return len(n.leaf.name) + len(n.leaf.xs)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |name: &str| {
        let start = body_start(&ir, name).unwrap_or_else(|| panic!("{name} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    let snap = body_of("snap");
    assert!(snap.lines().any(|l| l.trim_start().starts_with("store ptr %_r") && l.contains(", ptr %_os")), "{snap}");
    assert!(snap.contains("call void @_ar_text_drop("), "the copied value is released:\n{snap}");
    let eqs = body_of("eqs");
    assert_eq!(eqs.matches("call i1 @_ar_bytes_eq(").count(), 2, "{eqs}");
    let nested = body_of("nested");
    assert!(nested.contains("call i64 @_ar_text_len(") && nested.contains("@_ar_list_len_num("), "{nested}");
    // `CB_ATTR_BLOCK` の IC のセル（4 つ目の引数）は、外れたときの経路の `CB_GET_ATTR_IC` も使う
    let cells: Vec<&str> = nested
        .lines()
        .filter_map(|l| l.split_once("call ptr (i64, ptr, i32, ptr, ptr, ptr) ").map(|(_, r)| r))
        .filter_map(|r| r.split(", ").nth(3))
        .collect();
    assert!(!cells.is_empty() && calls(&nested, super::CB_ATTR_BLOCK) >= 1, "{nested}");
    for cell in cells {
        assert!(
            nested.lines().any(|l| l.contains("call i64 (i64, ptr, i32, ptr) ") && l.ends_with(&format!("{cell})"))),
            "the slow path reads the child with {cell}:\n{nested}"
        );
    }
}

/// スロットを持つクラスの `list` のスロットを反復する `for` はスロットのポインタで入る（object_memory_plan.md 3-1 の ⅴ の ②）: `list[クラス]` でループ変数を
/// ピン留めのスロットで持てるなら `CB_ITER_BEGIN_PINNED_AT`、ほかの `list` は `CB_ITER_BEGIN_AT`。外れたときは今までの読み出しのハンドル。
#[test]
fn for_loops_over_slot_lists_enter_by_address() {
    let src = "\
class I:
    mut v: float

class B:
    mut items: list[I]
    mut names: list[str]

fn total(let b: B) -> float:
    mut s = 0.0
    for it in b.items:
        s += it.v
    return s

fn joined(let b: B) -> str:
    mut out = \"\"
    for n in b.names:
        out += n
    return out
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |name: &str| {
        let start = body_start(&ir, name).unwrap_or_else(|| panic!("{name} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    let entries = |body: &str| {
        [super::CB_ITER_BEGIN_PINNED_AT, super::CB_ITER_BEGIN_AT, super::CB_ITER_BEGIN_PINNED, super::CB_ITER_BEGIN]
            .map(|n| calls(body, n))
    };
    let t = body_of("total");
    assert_eq!(entries(&t), [1, 0, 0, 0], "{t}");
    // `list[str]` のスロットは要素の文字列のボックスのポインタを並べる入口（`iter_begin_num_at` の種類 `ITER_KIND_STR`・3-21 の ⅳ）
    let j = body_of("joined");
    assert_eq!((entries(&j), calls(&j, super::CB_ITER_BEGIN_NUM_AT)), ([0, 0, 0, 0], 1), "{j}");
    // 読み出しのコールバックは外れたときの経路だけ（それぞれ 1 か所）
    assert_eq!((calls(&t, super::CB_GET_ATTR_IC), calls(&j, super::CB_GET_ATTR_IC)), (1, 1));
}

/// 反復ごとに巻き戻すループの本体では、値を積む関数の直接呼び出し（ハンドルを返すもの）の後に巻き戻さず、ループに任せる
/// （object_memory_plan.md 3-1 の ⅴ の ③）。`mut` のループ変数を `let self` で受けるメソッドへ渡すコピーも保存点を取らない。
/// ループの外の呼び出し・`int` を返す呼び出しは今までどおり前後で巻き戻す。
#[test]
fn calls_inside_rewinding_loops_leave_the_rewind_to_the_loop() {
    let src = "\
class T:
    mut name: str

    fn label(let self) -> str:
        return self.name + \"!\"

    fn size(let self) -> int:
        return len(self.name + \"?\")

fn loop_labels(mut ts: list[T]) -> int:
    mut n = 0
    for t in ts:
        let s = t.label()
        n += len(s)
    return n

fn loop_sizes(mut ts: list[T]) -> int:
    mut n = 0
    for t in ts:
        n += t.size()
    return n

fn single(let t: T) -> str:
    return t.label()
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |name: &str| {
        let start = body_start(&ir, name).unwrap_or_else(|| panic!("{name} is compiled:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let calls = |body: &str, n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    // ループの保存点（ループに入る前の 1 つ）と、次の反復の頭の巻き戻し（残す値 0）だけ。呼び出しの前後の組は無い
    let l = body_of("loop_labels");
    assert!(l.contains("@T__label_"), "{l}");
    assert_eq!(calls(&l, super::CB_ARENA_SAVE), 1, "{l}");
    // `CB_ARENA_COMPACT` は次の反復の頭の 1 つ（残す値 0）だけ
    let lines: Vec<&str> = l.lines().collect();
    let compacts: Vec<&str> = lines
        .windows(3)
        .filter(|w| w[0].ends_with(&format!("i32 0, i32 {}", super::CB_ARENA_COMPACT)))
        .map(|w| w[2])
        .collect();
    assert_eq!(compacts.len(), 1, "{l}");
    assert!(compacts[0].contains("(i64 0, "), "a rewind that keeps a call result:\n{l}");
    // `int` を返す呼び出しは今までどおり前後で巻き戻す（ループに任せるとこの関数が積む関数に変わる）
    let s = body_of("loop_sizes");
    assert!(calls(&s, super::CB_ARENA_SAVE) >= 1 && calls(&s, super::CB_ARENA_COMPACT) >= 1, "{s}");
    assert_eq!(calls(&s, super::CB_COMPACT_MANY), 0, "{s}");
    // ループの外は今までどおり結果を残して巻き戻す
    let o = body_of("single");
    assert_eq!(calls(&o, super::CB_ARENA_SAVE), 1, "{o}");
    assert_eq!(calls(&o, super::CB_ARENA_COMPACT), 1, "{o}");
}

/// `let self` のメソッドへ `mut` のレシーバを渡すとき、呼ぶ側が確かめたブロックを、実行時に写さなかった（ハンドルが同じ）ときだけ渡す
/// （object_memory_plan.md 3-1 の ⅴ の ④）。写しうるレシーバにも空でないブロックを `select` で渡し、写さないレシーバ（`mut self`）には
/// そのまま渡す。セルが「写す」と覚えていれば、レシーバをポインタのまま写して（`CB_COPY_LET_SELF`）アリーナへ移し（`CB_OBJ_GIVE_HANDLE`）、
/// コピーのブロックを渡す（3-24 の ⅱ）: 渡すブロックは 3 つの経路（写さない・ポインタで写した・コールバック）の `phi`。
#[test]
fn let_self_receivers_pass_their_block_when_not_copied() {
    let src = "\
class T:
    mut name: str

    fn label(let self) -> str:
        return self.name + \"!\"

    fn rename(mut self, let s: str) -> None:
        self.name = s

fn loop_labels(mut ts: list[T]) -> int:
    mut n = 0
    for t in ts:
        t.rename(\"x\")
        n += len(t.label())
    return n
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "loop_labels").unwrap_or_else(|| panic!("loop_labels is compiled:\n{ir}"));
    let body = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let call_of = |m: &str| {
        body.lines()
            .find(|l| l.contains(&format!("@T__{m}_pre(")))
            .unwrap_or_else(|| panic!("{m} is called through _pre:\n{body}"))
            .to_string()
    };
    // `let self`: 3 つの経路のブロックの `phi` を渡す（`len(t.label())` は `$len` の変種・3-1 の ⅴ の ⑤）
    let label = call_of("label$len");
    assert!(!label.contains("ptr null"), "{label}\n{body}");
    let arg = label.rsplit("ptr ").next().unwrap().trim_end_matches(')').to_string();
    let phi = body
        .lines()
        .find(|l| l.trim_start().starts_with(&format!("{arg} = phi ptr ")))
        .unwrap_or_else(|| panic!("{arg} is a phi:\n{body}"));
    assert_eq!(phi.matches("%_bb").count(), 3, "{phi}");
    // コールバックの経路は、写したかを確かめる `select` の結果
    let sel = phi.split("[ ").nth(3).and_then(|e| e.split(',').next()).unwrap().trim().to_string();
    assert!(body.contains(&format!("{sel} = select i1 ")), "{sel} is a select:\n{body}");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    assert_eq!(calls(super::CB_COPY_LET_SELF), 1, "{body}");
    // 3-24 の ⅹⅵ: `label$len` は `self` を属性の読みにしか使わないので、コピーをアリーナへ移さずにハンドル 0 で渡し、一時領域で持つ
    assert_eq!(calls(super::CB_OBJ_GIVE_HANDLE), 0, "{body}");
    let recv = label.split("_pre(i64 ").nth(1).and_then(|r| r.split(',').next()).unwrap().to_string();
    let hphi = body
        .lines()
        .find(|l| l.trim_start().starts_with(&format!("{recv} = phi i64 ")))
        .unwrap_or_else(|| panic!("{recv} is a phi:\n{body}"));
    assert!(hphi.contains("[ 0, %_bb"), "the copy passes handle 0: {hphi}");
    let copy = phi.split("[ ").nth(2).and_then(|e| e.split(',').next()).unwrap().trim().to_string();
    assert!(body.lines().any(|l| l.trim_start().starts_with(&format!("store ptr {copy}, ptr %_ow"))), "the copy is held: {body}");
    // `BORROW_OR_COPY` は `let self` のレシーバと `rename` の `let s` の 2 箇所（後者はポインタの経路を持たない）
    assert_eq!(calls(super::CB_BORROW_OR_COPY), 2, "{body}");
    // `mut self`: 写さないのでブロックをそのまま（`_pre` の追加の仮引数の先頭。後ろの `let s` の領域のポインタは、リテラルの引数なので空・3-24 の ⅸ）
    let rename = call_of("rename");
    assert!(!rename.split("ptr ").nth(1).unwrap_or("null").starts_with("null"), "{rename}\n{body}");
}

/// レシーバ以外のインスタンスの引数も、呼ぶ側のブロックを渡す（object_memory_plan.md 3-24 の ⅲ）: 本体が仮引数のブロックの領域を持つなら `_pre` は
/// `ptr %_bpb{i}` も受け取り、領域をそれで始める（エラーが積まれていれば空）。呼ぶ側は変数の覚えたブロックを渡し、`let` の仮引数へ写しうる
/// 引数には、同じハンドルだった（写さなかった）ときだけ渡す（`select`）。`_impl` は空を渡す。
#[test]
fn instance_arguments_pass_their_blocks() {
    let src = "\
class A:
    mut n: int
    mut items: list[int]

    fn absorb(mut self, mut other: A) -> int:
        self.n += other.n
        other.items.append(1)
        return self.n

fn add_twice(mut dst: A, let src: A) -> int:
    dst.n += src.n + len(src.items)
    dst.n += src.n
    dst.items.append(1)
    return dst.n

fn run(mut a: A, mut b: A, let k: int) -> int:
    mut t = 0
    for i in range(k):
        t += a.absorb(b)
        t += add_twice(a, a)
    return t
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    assert!(ir.contains("define internal { i64, i64 } @A__absorb_pre(i64 %_h0, i64 %_h1, ptr %_bps, ptr %_bpb1)"), "{ir}");
    assert!(ir.contains("define internal { i64, i64 } @add_twice_pre(i64 %_h0, i64 %_h1, ptr %_bpb0, ptr %_bpb1)"), "{ir}");
    // 呼ばれる側: 領域を受け取ったブロックで始める
    assert!(ir.contains("  store ptr %_bpb1, ptr %_ip_other"), "{ir}");
    // `_impl` は空を渡す
    assert!(ir.contains("call { i64, i64 } @add_twice_pre(i64 %_h0, i64 %_h1, ptr null, ptr null)"), "{ir}");
    let start = body_start(&ir, "run").unwrap_or_else(|| panic!("run is compiled:\n{ir}"));
    let body = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let call = |f: &str| {
        body.lines().find(|l| l.contains(&format!("@{f}_pre("))).unwrap_or_else(|| panic!("{f} through _pre:\n{body}")).to_string()
    };
    // `a.absorb(b)`: `other` へ `b` のブロック（領域から読んだもの）
    let absorb = call("A__absorb");
    let bpb = absorb.rsplit("ptr ").next().unwrap().trim_end_matches(')').to_string();
    assert!(body.contains(&format!("{bpb} = load ptr, ptr %_ip_b")), "{absorb}\n{body}");
    // `add_twice(a, a)`: `dst` は `a` のブロックそのもの、`src`（`let`・写しうる）は同じハンドルだったときだけ
    let twice = call("add_twice");
    let src_blk = twice.rsplit("ptr ").next().unwrap().trim_end_matches(')').to_string();
    assert!(body.contains(&format!("{src_blk} = select i1 ")), "{twice}\n{body}");
}

/// `len(..)` を文字列を作らずに数える（object_memory_plan.md 3-1 の ⅴ の ⑤）: `str` を返すメソッドを `len(x.m())` と呼ぶと `$len` の変種を
/// 呼び、変種と `len(連結)` は部分の文字数を足す（`@_ar_text_len` / `@_ar_int_len`）。連結のコールバックを呼ばず、ループは反復ごとに巻き戻さない。
/// 変種は `.arc` の公開の表にも VM との境界（`_tl`）にも出さない。数えられない部分（`float`）があれば今までどおり作って数える。
#[test]
fn len_counts_text_without_building_it() {
    let src = "class Tag:
    mut name: str
    mut n: int
    mut r: float

    fn label(let self) -> str:
        return self.name + \"#\" + str(self.n)

    fn label_float(let self) -> str:
        return self.name + str(self.r)

fn loop_lens(mut ts: list[Tag]) -> int:
    mut total = 0
    for t in ts:
        total += len(t.label())
    return total

fn direct(let t: Tag, let k: int) -> int:
    return len(t.name + \"-\" + str(k)) + len(t.name)

fn floats(let t: Tag) -> int:
    return len(t.label_float())
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, exports) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}(")).unwrap_or_else(|| panic!("{f} is defined:
{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("
")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    let concat = |body: &str| uses(body, super::CB_STR_CONCAT) + uses(body, super::CB_STR_CONCAT_AT);
    // 変種は部分の文字数を足す
    let label = body_of("Tag__label$len_pre");
    assert_eq!(concat(&label), 0, "{label}");
    assert!(label.contains("call i64 @_ar_text_len(") && label.contains("call i64 @_ar_int_len("), "{label}");
    // ループは変種を呼び、連結を出さない（`CB_LEN` はガードが外れたときの経路の名前による呼び出しの後だけ）
    // `list[Tag]` の仮引数をポインタで受け取るので本体は `_pre`（object_memory_plan.md 3-11 の ⅹ）
    let lp = body_of("loop_lens_pre");
    assert!(lp.contains("call { i64, i64 } @Tag__label$len_pre("), "{lp}");
    assert_eq!((concat(&lp), uses(&lp, super::CB_LEN), uses(&lp, super::CB_CALL_METHOD_IC)), (0, 1, 1), "{lp}");
    // `len(連結)` と `len(スロット)`: 連結を作らない（スロットが空のときだけ `CB_LEN`）
    let direct = body_of("direct_pre");
    assert_eq!((concat(&direct), uses(&direct, super::CB_LEN)), (0, 2), "{direct}");
    // `float` の部分は作って数える
    let fl = body_of("Tag__label_float$len_pre");
    assert_eq!((concat(&fl), uses(&fl, super::CB_LEN)), (1, 1), "{fl}");
    // 助けの関数は 1 つずつ・変種は境界にも公開の表にも無い
    assert_eq!((ir.matches("define internal i64 @_ar_text_len(").count(), ir.matches("define internal i64 @_ar_int_len(").count()), (1, 1));
    assert!(!ir.contains("$len_tl("), "{ir}");
    assert!(exports.iter().all(|e| !e.name.contains('$')), "exports: {:?}", exports.iter().map(|e| &e.name).collect::<Vec<_>>());
}

/// `x.f.append(v)` のスロットが空だった経路で読んだリストは、追加した後で巻き戻す（object_memory_plan.md 3-1 の ⅴ の ⑥）: 追加するだけのメソッドは
/// 値を積む関数にならず、呼ぶループは反復ごとに巻き戻さない（以前はスロットが空の経路の読みを積む箇所に数え、k3 の `record_all` が 1 要素ごとに
/// `CB_ARENA_COMPACT` を呼んでいた）。
#[test]
fn slot_appends_rewind_their_miss_reads() {
    let src = "\
class R:
    mut name: str
    mut xs: list[float]

    fn rec(mut self, let v: float) -> None:
        self.xs.append(v)

fn rec_all(mut rs: list[R]) -> None:
    for r in rs:
        r.rec(1.5)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}(")).unwrap_or_else(|| panic!("{f} is defined:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    // スロットが空の経路: 読む前の保存点と、追加した後の巻き戻し
    let rec = body_of("R__rec_pre");
    assert_eq!((uses(&rec, super::CB_ARENA_SAVE), uses(&rec, super::CB_ARENA_COMPACT)), (1, 1), "{rec}");
    // ループは反復の保存点を取らない（`rec` は積まない関数。保存点はガードが外れたときの経路の 1 つだけ）
    // `list[R]` の `mut` の仮引数をポインタで受け取るので本体は `_pre`（object_memory_plan.md 3-11 の ⅹ）
    let all = body_of("rec_all_pre");
    assert_eq!(uses(&all, super::CB_ARENA_SAVE), 1, "{all}");
    assert!(!all.contains(&format!("i32 0, i32 {}\n", super::CB_COMPACT_MANY)), "{all}");
}

/// スロットの数のリストへの `append` は、容量の内なら生成コードがその場で書き（`@_ar_list_push_num`）、書けなかった経路だけ
/// `CB_LIST_PUSH_NUM_AT` を呼ぶ（object_memory_plan.md 3-3 の ⅰ）。書く位置とタグは `value::list_block` の定数。
#[test]
fn slot_number_appends_write_in_place() {
    use crate::interpreter::value::{list_block, LIST_TAG_F64, LIST_TAG_I64};
    let src = "\
class R:
    mut xs: list[float]
    mut ns: list[int]

    fn rec(mut self, let v: float, let k: int) -> None:
        self.xs.append(v)
        self.ns.append(k)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("define internal { i64, i64 } @R__rec_pre(").unwrap_or_else(|| panic!("R.rec is defined:\n{ir}"));
    let rec = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let tries: Vec<&str> = rec.lines().filter(|l| l.contains("call i1 @_ar_list_push_num(")).collect();
    assert_eq!(tries.len(), 2, "{rec}");
    assert!(tries[0].contains(&format!("i64 {LIST_TAG_F64})")), "{rec}");
    assert!(tries[1].contains(&format!("i64 {LIST_TAG_I64})")), "{rec}");
    // 書けなかった経路のコールバックは追加ごとに 1 つ
    let cbs = rec.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {}", super::CB_LIST_PUSH_NUM_AT))).count();
    assert_eq!(cbs, 2, "{rec}");
    // 書く関数は 1 度だけ定義し、決めた位置を読む
    assert_eq!(ir.matches("define internal i1 @_ar_list_push_num(").count(), 1, "{ir}");
    for off in [list_block::TAG, list_block::LEN, list_block::CAP, list_block::PTR] {
        assert!(ir.contains(&format!("getelementptr inbounds i8, ptr %b, i64 {off}\n")), "{off}: {ir}");
    }
    assert!(ir.contains(&format!("icmp uge i64 %w, {}\n", list_block::BUSY_MIN)), "{ir}");
}

/// 本体が数のローカル変数しか書かない `for e in self.xs`（数のリストのスロット）は、リストを写さずに回る（`@_ar_list_view_num`・
/// object_memory_plan.md 3-3 の ⅱ）。写さずに回れなかった経路だけ `CB_ITER_BEGIN_NUM_AT` を呼び、捨てる所はイテレータを作ったとき
/// だけ `CB_ITER_DROP` を呼ぶ。本体が呼び出しを含めば今までどおり写して回る。
#[test]
fn inert_number_loops_read_slot_lists_in_place() {
    let src = "\
class R:
    mut xs: list[float]

    fn total(let self, let lim: float) -> float:
        mut s = 0.0
        for e in self.xs:
            if e > lim and e < 100.0:
                break
            s += e * 2.0
        return s

    fn grow(mut self) -> float:
        mut s = 0.0
        for e in self.xs:
            self.xs.append(e)
            s += e
        return s
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = ir.find(&format!("define internal {{ i64, double }} @{f}(")).unwrap_or_else(|| panic!("{f} is defined:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let uses = |body: &str, n: usize| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count()
    };
    let view_checks =
        |b: &str| b.lines().filter(|l| l.contains("= icmp eq i64 %_r") && l.ends_with(&format!(", {}", super::VIEW_ITER))).count();
    let total = body_of("R__total_pre");
    assert_eq!(total.matches("call i1 @_ar_list_view_num(").count(), 1, "{total}");
    assert_eq!(uses(&total, super::CB_ITER_BEGIN_NUM_AT), 1, "{total}");
    // 捨てる前に、写さずに回ったか（`VIEW_ITER`）を見る
    assert_eq!(view_checks(&total), 1, "{total}");
    let grow = body_of("R__grow_pre");
    assert!(!grow.contains("@_ar_list_view_num("), "{grow}");
    assert_eq!(view_checks(&grow), 0, "{grow}");
    assert_eq!(uses(&grow, super::CB_ITER_BEGIN_NUM_AT), 1, "{grow}");
    assert_eq!(ir.matches("define internal i1 @_ar_list_view_num(").count(), 1, "{ir}");
}

/// `mut` の変数をクラスの生成の引数に渡したら、コードの中でその後に読まなくても写す（利用者の決定 2026-12-06: 対話的な窓から変数を
/// 読みうる）: `CB_INIT_SLOTS` と外れたときの `CB_CONSTRUCT_ARGS` の作りたてのフラグ（bit i+1 = 引数 i）に、変数の引数の bit は立たない。
#[test]
fn mut_variable_args_are_never_marked_fresh() {
    let src = "\
class H:
    mut name: str
    mut items: list[float]
    mut n: int

fn moved() -> H:
    mut tr: list[float] = [1.0]
    return H(\"a\", tr, 1)

fn in_loop_body(let n: int) -> list[H]:
    mut out: list[H] = []
    mut i = 0
    while i < n:
        mut tr: list[float] = [1.0]
        out.append(H(\"a\", tr, i))
        i += 1
    return out

fn later() -> int:
    mut tr: list[float] = [1.0]
    let h = H(\"a\", tr, 1)
    tr.append(2.0)
    return len(tr)

fn aliased() -> int:
    mut a: list[float] = [1.0]
    mut b: list[float] = [2.0]
    b = a
    let h = H(\"b\", a, 1)
    return len(b)

fn target() -> int:
    mut a: list[float] = [1.0]
    mut b: list[float] = [2.0]
    a = b
    let h = H(\"t\", a, 1)
    return len(b)

fn outside(let n: int) -> list[H]:
    mut a: list[float] = [1.0]
    mut out: list[H] = []
    for i in range(n):
        out.append(H(\"o\", a, i))
    return out
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        // 本体（戻り値を持っているポインタで返す関数は `@f_own`・3-10 の ⅳ。`_impl` はその包み）
        let start = ir
            .find(&format!("define internal {{ i64, {{ ptr, i64 }} }} @{f}_own("))
            .or_else(|| body_start(&ir, f))
            .unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    // 生成の呼び出し（`CB_INIT_SLOTS`: (h, 並び, 数, mut, 作りたて, 生成の結果, ポインタへ書いた)・ポインタの版 `CB_INIT_SLOTS_AT`（ポインタで持つ
    // ローカル `h`・3-10 の ⅱ）: (p, 並び, ..)・`CB_CONSTRUCT_ARGS`: (セル, 名前, 長さ, 配列, 数, mut, 作りたて)）の作りたてのフラグ
    let fresh_masks = |f: &str| -> Vec<i64> {
        let b = body(f);
        b.lines()
            .filter_map(|l| {
                let args: Vec<&str> = l.rsplit_once('(')?.1.trim_end_matches(')').split(", ").collect();
                if l.contains("call i32 (i64, ptr, i32, i32, i32, i32, i32)") || l.contains("call i32 (ptr, ptr, i32, i32, i32, i32, i32)") {
                    args.get(4)?.strip_prefix("i32 ")?.parse().ok()
                } else if l.contains("call i64 (ptr, ptr, i32, ptr, i32, i32, i32)") {
                    args.get(6)?.strip_prefix("i32 ")?.parse().ok()
                } else {
                    None
                }
            })
            .collect()
    };
    // 引数 1（`tr` / `a`）は bit 2。ポインタで持つ数の `list` を写して入れる生成（`moved`）は、リテラルの名前もポインタで置くので
    // `CB_INIT_SLOTS` を呼ばず、外れたときの経路だけ（3-21 の ⅺ）
    for f in ["moved", "in_loop_body", "later", "aliased", "target", "outside"] {
        let m = fresh_masks(f);
        assert!((1..=2).contains(&m.len()) && m.iter().all(|x| x & 4 == 0), "{f}: {m:?}\n{}", body(f));
    }
}

/// 関数 `f` の本体の定義の位置: `_str` の変種（`str` を呼ぶ側の領域へ書く関数・3-13 の ⅲ）、`_pre` の変種（ポインタで受け取る仮引数を持つ関数は
/// 本体が `_pre`・object_memory_plan.md 3-10 / 3-11）があれば
/// その定義、なければ `_impl` の定義（無ければ最初に現れる `@{f}_impl(`）。
/// 値を使わない生成・持っているポインタで返す関数の呼び出し（式の文）は、アリーナに積まずに作って放す（object_memory_plan.md 3-21 の ⅰ）。
#[test]
fn discarded_constructions_are_built_by_address() {
    let src = "\
class P:
    mut x: int

class Q:
    mut p: P
    mut s: str

fn mk(let k: int) -> P:
    return P(k)

fn drop_all(let n: int) -> int:
    mut i = 0
    while i < n:
        P(i)
        Q(P(i), \"q\")
        mk(i)
        i += 1
    return i
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "drop_all").unwrap_or_else(|| panic!("drop_all is compiled:\n{ir}"));
    let body = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    assert_eq!(calls(super::CB_NEW_INSTANCE), 0, "{body}");
    assert!(body.contains("@mk_own("), "the owned variant of mk:\n{body}");
    // 作った値は文の終わりで放す（参照カウントを減らす・低速パスは `@_ar_inst_drop`・3-23 の ⅲ）
    assert!(body.matches("call void @_ar_inst_drop(").count() >= 3, "{body}");
}

/// `str` のスロットへの連結の代入と `+=` は、スロットそのものを領域として `CB_STR_CONCAT_INTO` が書く（外れたときの経路だけ今までの連結と書き込みの IC）。
/// リテラルだけの値・`let` のスロットは従来の経路（object_memory_plan.md 3-21 の ⅲ）。注釈で決めたレシーバも同じ（ⅴ）。
#[test]
fn str_fields_are_written_by_address() {
    let src = "\
class T:
    mut label: str
    let fixed: str
    mut n: int

fn grow(mut t: T, let k: int) -> None:
    t.label = t.label + \"ab\"
    t.label += str(k)

fn plain(mut t: T) -> None:
    t.label = \"x\"

class N:
    mut text: str

fn guarded(mut a: N) -> None:
    a.text += \"!\"
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let body = body_of("grow");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    // 高速パス 2 つ（スロットへ書く）と外れたときの経路 2 つ（連結のハンドルと書き込みの IC）
    assert_eq!(body.matches("call void @_ar_concat_into(").count(), 2, "{body}");
    assert_eq!(calls(super::CB_STR_CONCAT_AT) + calls(super::CB_STR_CONCAT), 2, "{body}");
    assert_eq!(calls(super::CB_ASSIGN_ATTR_IC) + calls(super::CB_ASSIGN_ATTR_FRESH), 2, "{body}");
    let body = body_of("plain");
    assert_eq!(body.matches("call void @_ar_concat_into(").count(), 0, "{body}");
    // 注釈で決めたレシーバ（数のスロットを持たないクラスの仮引数）もスロットへ書く（3-21 の ⅴ・ブロックを取るコールバックがクラスを確かめる）
    let body = body_of("guarded");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    assert_eq!((body.matches("call void @_ar_concat_into(").count(), calls(super::CB_INST_BLOCK)), (1, 1), "{body}");
}

/// `for x in <list[str]>` は、本体の `x` が `len(x)`・リテラルとの比べ・連結の葉だけなら、要素の文字列のボックスのポインタを並べる入口
/// （`CB_ITER_BEGIN_NUM` の種類 `ITER_KIND_STR`）で入り、`len(x)` は中身を数える（`CB_LEN` はボックスが空のときの経路の 1 か所だけ）。
/// 高々 1 回走る `return x` は安全網（`str_slot_handle`）で読んでよい。ほかの所で値として読むなら従来の経路（object_memory_plan.md 3-21 の ⅳ）。
#[test]
fn str_list_loops_read_the_element_boxes() {
    let src = "\
fn first_long(let xs: list[str], let k: int) -> str:
    for x in xs:
        if x == \"stop\":
            break
        if len(x) > k:
            return x
    return \"-\"

fn kept(let xs: list[str]) -> list[str]:
    mut out: list[str] = []
    for x in xs:
        out.append(x)
    return out
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body_of = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let body = body_of("first_long");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    assert_eq!((calls(super::CB_ITER_BEGIN_NUM), calls(super::CB_ITER_BEGIN)), (1, 0), "{body}");
    assert!(body.contains(&format!("i32 {}, ptr %_nrunout", crate::interpreter::value::ITER_KIND_STR)), "{body}");
    assert_eq!((calls(super::CB_LEN), calls(super::CB_STR_SLOT_HANDLE)), (1, 1), "{body}");
    assert!(body.contains("@_ar_bytes_eq("), "the comparison reads the contents:\n{body}");
    // 値として要素を積む本体は今までの入口
    let body = body_of("kept");
    let calls = |n: usize| body.matches(&format!("i32 0, i32 {n}\n")).count();
    assert_eq!((calls(super::CB_ITER_BEGIN_NUM), calls(super::CB_ITER_BEGIN)), (0, 1), "{body}");
}

/// レイアウトを読む `for` の見出し（数の配列・ハンドルの配列）は、積んだ反復だけ巻き戻す（object_memory_plan.md 3-14 の ⅵ）: 見出しの
/// `CB_ARENA_COMPACT` の前で領域と対のフラグ `%_itsaveNd` を読み、ループに入る所（保存点を領域へ書く所）でフラグを 0 にする。
#[test]
fn fused_loop_headers_rewind_only_after_a_push() {
    let src = "\
fn rare_text(let xs: list[int]) -> int:
    mut total = 0
    for v in xs:
        if v % 100 == 0:
            total += len(str(v))
        else:
            total += 1
    return total

fn rare_rows(let rows: list[list[int]]) -> int:
    mut total = 0
    for row in rows:
        if len(row) > 2:
            total += len(str(row[0]))
    return total
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    for f in ["rare_text", "rare_rows"] {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}_impl is defined"));
        let lines: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
        let compact = format!("i32 0, i32 {}", super::CB_ARENA_COMPACT);
        let at = lines.iter().position(|l| l.ends_with(&compact)).unwrap_or_else(|| panic!("{f}: the header rewinds"));
        // 巻き戻しのブロックはフラグを下ろしてから呼ぶ。その前のブロックがフラグを読む
        let mark = lines[..at].iter().rev().find(|l| l.contains("ptr %_itsave") && l.trim_start().starts_with("store i8 0"));
        assert!(mark.is_some(), "{f}: the mark is cleared before the rewind: {lines:?}");
        assert!(lines[..at].iter().any(|l| l.contains("= load i8, ptr %_itsave")), "{f}: the header reads the mark");
        // ループに入る所: 保存点を場所へ書き、フラグを 0 にする。見出しが積まない数の配列のループは、保存点を積む箇所の前で遅らせて取る
        // （3-14 の ⅶ）
        if f == "rare_text" {
            assert!(lines.iter().any(|l| l.trim_start().starts_with("call void @_ar_lazy_save(ptr %_itsave")), "{f}: {lines:?}");
            assert!(!lines.iter().any(|l| l.trim_start().starts_with("store i64 %_r") && l.contains(", ptr %_itsave")), "{f}");
        } else {
            let entry = lines.iter().position(|l| l.trim_start().starts_with("store i64 %_r") && l.contains(", ptr %_itsave"));
            let entry = entry.unwrap_or_else(|| panic!("{f}: the save point goes into the slot"));
            assert!(lines[entry + 1].trim_start().starts_with("store i8 0, ptr %_itsave"), "{f}: {:?}", &lines[entry..entry + 2]);
        }
        // 積む箇所（`str(..)`）はフラグを立てる
        assert!(lines.iter().any(|l| l.trim_start().starts_with("store i8 1, ptr %_itsave")), "{f}: a push sets the mark");
    }
}

fn body_start(ir: &str, f: &str) -> Option<usize> {
    let def = |v: &str| {
        let mut at = 0;
        for l in ir.split_inclusive('\n') {
            if l.starts_with("define") && l.contains(&format!("@{f}_{v}(")) {
                return Some(at);
            }
            at += l.len();
        }
        None
    };
    def("str").or_else(|| def("pre")).or_else(|| def("impl")).or_else(|| ir.find(&format!("@{f}_impl(")))
}

/// モジュールのクラスの型記述子（object_memory_plan.md 3-19 の ⅲ）: 並びを静的に決められるクラス（raw レイアウト・スロットのレイアウト）ごとに
/// `ClassDesc` と同じレイアウトの定数（64 バイト境界）を出し、そのポインタの配列を `ar_class_descs` として外へ出す。レイアウトを決められないクラス
/// （フィールドの無いクラス）とテンプレートは出さない。スロットのレイアウトは `{ i32 word, i8 kind, i8 elem }`。
#[test]
fn module_classes_get_descriptors_in_the_dll() {
    let src = "\
class P:
    mut x: float
    mut y: float

class Named:
    mut name: str
    mut n: int = 3
    mut p: P

class Empty:
    fn f(let self) -> int:
        return 1

fn area(let p: P) -> float:
    return p.x * p.y
";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, _) = generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");
    let table: Vec<&str> = ir.lines().filter(|l| l.starts_with("@ar_class_descs")).collect();
    assert_eq!(table.len(), 1, "{ir}");
    assert!(table[0].contains("{ i64 2, [2 x ptr] [ptr @_cd0, ptr @_cd1] }"), "{}", table[0]);
    if cfg!(target_os = "windows") {
        assert!(table[0].starts_with("@ar_class_descs = dllexport constant"), "{}", table[0]);
    }
    let line = |g: &str| ir.lines().find(|l| l.starts_with(&format!("{g} ="))).unwrap_or_else(|| panic!("{g} in {ir}")).to_string();
    // P: raw レイアウト（2 つの f64・ブロックは 24 + 16 バイト・スロットは無い）・既定値なし
    let p = line("@_cd0");
    assert!(p.contains(", i64 1, i64 6, i64 1073741824, i64 5, i64 0, i64 0, ptr null, ptr @_cda0, i64 1, i64 0 }, align 64"), "{p}");
    // 先祖は `object`（組み込みの型記述子の表の 0 番・`(0 << 1) | 1`・3-20 の ⅳ）
    assert!(line("@_cda0").contains("[1 x i64] [i64 1]"), "{ir}");
    // Named: スロットのレイアウト（str・int・ポインタ）・既定値あり（DESC_NO_DEFAULTS が無い）
    let named = line("@_cd1");
    assert!(named.contains(", i64 5, i64 2, i64 0, i64 6, i64 3, i64 1, ptr @_cds1, ptr @_cda1, i64 1, i64 0 }, align 64"), "{named}");
    let slots = line("@_cds1");
    assert!(
        slots.contains("[3 x { i32, i8, i8 }] [{ i32, i8, i8 } { i32 0, i8 4, i8 0 }, { i32, i8, i8 } { i32 1, i8 2, i8 0 }, { i32, i8, i8 } { i32 2, i8 7, i8 0 }]"),
        "{slots}"
    );
}

/// モジュールの trait と protocol の型記述子と、クラスの型記述子の先祖の配列（object_memory_plan.md 3-20 の ⅳ・D-22・D-23）: trait は DLL の型記述子の
/// ポインタで、組み込み（`Error`・利用者の例外の `Exception` / `BaseException`・`object`）は組み込みの型記述子の表の番号で指す。
#[test]
fn trait_descriptors_and_ancestors_in_the_dll() {
    use crate::interpreter::value::{builtin_desc_index, DESC_PROTOCOL, DESC_TRAIT};
    let src = "trait Retryable:
    fn limit(self) -> int:
        return 3

protocol HasX:
    fn x(self) -> int:
        ...

class Job(Retryable):
    mut num: int

fn num_of(let j: Job) -> int:
    return j.num
";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (ir, _) = generate_llvm_module(&stmts, &AstAnnotations::default()).expect("eligible functions");
    let line = |g: &str| ir.lines().find(|l| l.starts_with(&format!("{g} ="))).unwrap_or_else(|| panic!("{g} in {ir}")).to_string();
    let table = line("@ar_class_descs");
    // trait・protocol・Job（trait と protocol が先・宣言の順）。利用者の例外の先祖（`Error`・`Exception`・`BaseException`）は
    // gate/ffi/except_by_descriptor_native.ar が実行して確かめる
    assert!(table.contains("[3 x ptr] [ptr @_cd0, ptr @_cd1, ptr @_cd2]"), "{table}");
    assert!(line("@_cd0").contains(&format!(", i64 {DESC_TRAIT}, i64 0, i64 0, i64 0, i64 0, ptr null, ptr null, i64 0, i64 0 }}")), "{ir}");
    assert!(line("@_cd1").contains(&format!(", i64 {DESC_PROTOCOL}, ")), "{ir}");
    let b = |n: &str| (builtin_desc_index(n).unwrap() << 1) | 1;
    let want = format!("[2 x i64] [i64 ptrtoint (ptr @_cd0 to i64), i64 {}]", b("object"));
    assert!(line("@_cda2").contains(&want), "{}", line("@_cda2"));
    assert!(line("@_cd2").contains("ptr @_cda2, i64 2, i64 0 }"), "{ir}");
}

/// `except E` の `E` はコンパイル時に型記述子に決める（object_memory_plan.md 3-20 の ⅴ・D-23）: モジュールの trait は DLL の型記述子のポインタ、
/// 組み込みの例外は組み込みの型記述子の表の番号。モジュールの例外のクラスは、組み込みの名前を定義し直したもの（`LookupError`）も DLL の
/// 型記述子のポインタ（3-20 の ⅵ）。型記述子を出さないクラス（フィールドを持つ trait を一緒に実装する `Tagged`）は決めず、名前で照らす（`exc_match`）。
/// 決めた `except` も、照らすコールバックが「決めない」を返したときのために名前の経路を持つ。
#[test]
fn except_targets_are_fixed_at_compile_time() {
    use crate::interpreter::value::builtin_desc_index;
    let src = "trait Retryable:
    fn limit(self) -> int:
        return 3

class LookupError(Error):
    mut num: int

trait HasId:
    mut id: int

class Tagged(Error, HasId):
    mut n: int

fn pick(let k: int) -> int:
    try:
        return 10 // k
    except Retryable:
        return 1
    except KeyError:
        return 2
    except LookupError:
        return 3
    except Tagged:
        return 5
    except ZeroDivisionError as e:
        return 4
    return 0
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("define internal { i64, i64 } @pick_impl(").expect("pick_impl is defined");
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let fields = |n: usize| body.iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    // 決めた型記述子（照らす順・今処理している例外を照らす実行時の表の `handled_is`・3-20 の ⅸ）
    let entries: Vec<&str> = body
        .iter()
        .filter(|l| l.contains("call i32 (i64) "))
        .map(|l| l.rsplit_once("(i64 ").expect("one argument").1.strip_suffix(')').expect("a call"))
        .collect();
    let b = |n: &str| ((builtin_desc_index(n).unwrap() << 1) | 1).to_string();
    // `@_cd0` は Retryable、`@_cd1` は HasId（trait が先）、`@_cd2` は LookupError（Tagged は型記述子を出さない）
    let want = vec![
        "ptrtoint (ptr @_cd0 to i64)".to_string(),
        b("KeyError"),
        "ptrtoint (ptr @_cd2 to i64)".to_string(),
        b("ZeroDivisionError"),
    ];
    assert_eq!(entries, want, "{}", body.join("\n"));
    assert_eq!((fields(super::CB_HANDLED_IS), fields(super::CB_EXC_MATCH)), (4, 5));
    // LookupError の型記述子は照らすためだけ（`Error` の 5 つのスロットと自分のスロット・先祖は Error・Exception・BaseException・object の 4 つ）
    let line = |g: &str| ir.lines().find(|l| l.starts_with(&format!("{g} ="))).unwrap_or_else(|| panic!("{g} in {ir}")).to_string();
    assert!(line("@_cd2").contains("ptr @_cds2, ptr @_cda2, i64 4, i64 0 }"), "{}", line("@_cd2"));
    assert!(!ir.lines().any(|l| l.starts_with("@_cd3 =")), "Tagged has no descriptor");
}

/// 反復ごとに巻き戻さずに終わったループ（本体が積まない・コピーは呼び出しの後で巻き戻す）は、本体に出したフラグと遅らせた保存点の行を
/// 消す（object_memory_plan.md 3-14 の ⅶ の直し）。⚠ 以前は残り、-1 にしていない領域を `@_ar_lazy_save` が読んでいた。
/// 遅らせて取る領域を読むなら、その関数の中で必ず -1 にしている。
#[test]
fn loops_without_rewinds_drop_their_marks() {
    let src = "\
class Box:
    mut items: list[int]

    fn count_after(let self, mut other: Box) -> int:
        other.items.append(1)
        return len(self.items)

fn first_after(let xs: list[int], mut ys: list[int]) -> int:
    ys.append(7)
    return len(xs)

fn copies(mut b: Box, let n: int) -> int:
    mut acc = 0
    mut i = 0
    while i < n:
        acc += b.count_after(b)
        i += 1
    return acc

fn params(mut xs: list[int], let n: int) -> int:
    mut acc = 0
    for i in range(n):
        acc += first_after(xs, xs)
    return acc

fn texts(let n: int) -> int:
    mut total = 0
    for i in range(n):
        for j in range(i):
            if j % 2 == 1:
                total += len(str(i * 100 + j))
    return total
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}_impl(")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    // 写すだけのループは巻き戻さないので、領域とフラグに触る行は無い（宣言だけ）
    for f in ["copies", "params"] {
        let uses: Vec<&str> = body(f).into_iter().filter(|l| (l.contains("%_ls") || l.contains("%_ld")) && !l.contains("alloca")).collect();
        assert!(uses.is_empty(), "{f}: {uses:?}");
    }
    // 積むループは遅らせて取る領域を -1 にしてから使う
    let t = body("texts");
    assert!(t.iter().any(|l| l.contains("call void @_ar_lazy_save(ptr %_ls")), "texts takes its save point lazily");
    assert!(t.iter().any(|l| l.contains("store volatile i64 -1, ptr %_ls")), "texts resets its slot");
    // どの関数でも、読む領域は -1 にしている
    for def in ir.split("\ndefine ").skip(1) {
        let lines: Vec<&str> = def.lines().take_while(|l| *l != "}").collect();
        for l in lines.iter().filter(|l| l.contains("@_ar_lazy_save(ptr %_ls")) {
            let slot = l.split("ptr ").nth(1).and_then(|s| s.split(')').next()).expect("slot");
            let reset = format!("store volatile i64 -1, ptr {slot},");
            assert!(lines.iter().any(|x| x.contains(&reset)), "{slot} is read without being reset in {}", lines[0]);
        }
    }
}

/// 積む関数のループの中の `let` 仮引数のコピーは、呼び出しの前後で保存点を取って巻き戻さず、反復の戻り口の巻き戻しに任せる
/// （object_memory_plan.md 3-14 の ⅷ・`loop_takes_copies`）。ループのフラグは写したとき（結果が渡した値と違うとき）だけ立てる。
/// 積まない関数（数を返す・自分で巻き戻す）のループは今までどおり（写したときだけ保存点を取って巻き戻す）。
#[test]
fn let_copies_in_pushing_loops_are_left_to_the_loop() {
    let src = "\
fn first_after(let xs: list[int], mut ys: list[int]) -> int:
    ys.append(7)
    return len(xs)

fn kept(mut xs: list[int], let n: int) -> list[int]:
    mut acc = 0
    mut i = 0
    while i < n:
        acc += first_after(xs, xs)
        i += 1
    return [acc]

fn counted(mut xs: list[int], let n: int) -> int:
    mut acc = 0
    mut i = 0
    while i < n:
        acc += first_after(xs, xs)
        i += 1
    return acc
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}_impl(")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    // `kept` は `list` をハンドルで返す（積む関数）: 積まない `first_after` へのコピーは前後で巻き戻さない
    assert_eq!((count("kept", super::CB_ARENA_SAVE), count("kept", super::CB_ARENA_COMPACT)), (0, 0));
    assert_eq!(count("kept", super::CB_COMPACT_MANY), 1);
    // 写したかをフラグに `or` する（読むだけと分かれば写さず、その反復は巻き戻さない）
    let k = body("kept");
    let copied = k.iter().filter(|l| l.contains(" = icmp ne i64 ") && !l.contains(", -1")).count();
    assert!(copied >= 1, "each copy marks the loop only when it copied:\n{}", k.join("\n"));
    assert!(k.iter().any(|l| l.contains(" = or i8 ") && l.contains(" ; lm")), "the mark is or-ed:\n{}", k.join("\n"));
    // `counted` は数を返す（自分で巻き戻す）: 写したときだけ保存点を取り、呼び出しの後で巻き戻す
    assert_eq!(count("counted", super::CB_COMPACT_MANY), 0);
    assert_eq!((count("counted", super::CB_ARENA_SAVE), count("counted", super::CB_ARENA_COMPACT)), (1, 1));
}

/// `set[int]` へ整数を足す `s.add(n)` は数をボックスに入れず何も積まない（object_memory_plan.md 3-14 の ⅸ）。ループの反復ごとの巻き戻しも要らない。
/// ポインタで持つ `set` のローカル（3-27 の ⅴ）は実行時の表の `CB_SET_ADD_AT` で足す（`CB_SET_ADD_NUM` は使わない）。要素の型が `int` でない
/// `set` は今までどおり番号で呼ぶ（`CB_CALL_METHOD_FAST`）。
#[test]
fn set_adds_of_ints_push_nothing() {
    let src = "\
fn ints(let n: int) -> int:
    mut s: set[int] = {0}
    for i in range(n):
        s.add(i * 3)
    return len(s)

fn floats(let n: int) -> int:
    mut s: set[float] = {0.5}
    for i in range(n):
        s.add(float(i))
    return len(s)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}_impl(")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    let rt = |f: &str, n: usize| body(f).iter().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, x)| x == Some(n))).count();
    assert_eq!(
        (rt("ints", super::CB_SET_ADD_AT), count("ints", super::CB_SET_ADD_NUM), count("ints", super::CB_MAKE_INT), count("ints", super::CB_CALL_METHOD_FAST), count("ints", super::CB_COMPACT_MANY)),
        (2, 0, 0, 0, 0)
    );
    assert_eq!((count("floats", super::CB_SET_ADD_NUM), count("floats", super::CB_CALL_METHOD_FAST)), (0, 1));
}

/// `set[str]` / `list[str]` のローカルへ連結・数の `str(..)` を足す形は、引数を一時の `str` の領域へ書き、`CB_PUSH_TEXT` が領域から
/// 取り出して足す（文字列をアリーナに積まない・object_memory_plan.md 3-14 の ⅹ）。足すだけのループは反復ごとに巻き戻さない。
/// リテラルの引数・ほかの型のレシーバ・名前でないレシーバは今までどおり。
#[test]
fn texts_are_pushed_without_handles() {
    let src = "\
class Bag:
    mut items: list[str]

fn words(let n: int) -> int:
    mut s: set[str] = {\"a\"}
    for i in range(n):
        s.add(\"w\" + str(i))
    return len(s)

fn texts(let n: int) -> int:
    mut xs: list[str] = []
    for i in range(n):
        xs.append(str(i))
        xs.append(\"lit\")
    return len(xs)

fn fields(mut b: Bag, let n: int) -> int:
    for i in range(n):
        b.items.append(\"f\" + str(i))
    return len(b.items)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<&str> {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{f}_impl(")).unwrap_or_else(|| panic!("{f}_impl is defined"));
        ir[start..].lines().take_while(|l| *l != "}").collect()
    };
    let count = |f: &str, n: usize| body(f).iter().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!("i32 {n}"))).count();
    // `set[str]` のローカルはポインタで持つ（3-27 の ⅴ）: 連結は領域へ書いて実行時の表の `CB_SET_ADD_AT` で足す
    assert_eq!(
        (count("words", super::CB_PUSH_TEXT), count("words", super::CB_STR_CONCAT), count("words", super::CB_CALL_METHOD_FAST), count("words", super::CB_COMPACT_MANY)),
        (0, 0, 0, 0)
    );
    // `list[str]` のローカルはポインタで持つ（3-24 の ⅹⅳ）: `str(i)` もリテラルも領域へ書いて実行時の表で足す（`CB_PUSH_TEXT` は外れたときの経路だけ）
    assert_eq!((count("texts", super::CB_PUSH_TEXT), count("texts", super::CB_LIST_PUSH)), (2, 0));
    let rt = |f: &str, n: usize| body(f).iter().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, x)| x == Some(n))).count();
    assert_eq!(rt("texts", super::CB_LIST_PUSH_TEXT), 2);
    // スロットの `list` はスロットの経路のまま
    assert_eq!(count("fields", super::CB_PUSH_TEXT), 0);
}

/// 別のクラスのメソッドを直接呼ぶとき、メソッドのクラスの文脈を切り替えない: 呼ぶコールバックは、レシーバのガードとその従来の経路だけ
/// （object_memory_plan.md 3-26・D-26。文脈を切り替えるエントリは 4-3 の ⅱ で表から除いた）。
#[test]
fn direct_method_calls_do_not_switch_the_class_context() {
    let src = "\
class Box:
    mut xs: list[int]

    fn add(mut self, v: int) -> None:
        self.xs.append(v)

fn fill(mut b: Box) -> None:
    b.add(1)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    // `b.add(1)` は `Box.add` の本体を直接呼ぶ（包まない）
    let start = ir.find("define internal { i64, i64 } @fill_pre(").expect("fill_pre is defined");
    let fill: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    assert!(fill.iter().any(|l| l.contains("call { i64, i64 } @Box__add_pre(")), "{ir}");
    let called: Vec<&str> = fill.iter().filter_map(|l| super::cb_field_of_gep(l)?.1).map(|n| super::cb_census::cb_name_kind(n).expect("a listed callback").0).collect();
    // 引数のブロックを借りる・レシーバのクラスのガードと、外れたときの名前による呼び出しだけ（後始末とエラーの伝播のほか）
    let rest: Vec<&str> = called.into_iter().filter(|n| !["PUSH_FRAME", "OBJ_RC_SLOW", "EXC_PENDING"].contains(n)).collect();
    assert_eq!(rest, ["INST_BLOCK", "METHOD_GUARD", "ARENA_SAVE", "MAKE_INT", "CALL_METHOD_IC", "ARENA_COMPACT"], "{ir}");
}

/// `len(x)` は、`x` のクラスがコンパイルした `let self` の `__len__` を直接呼び、`CB_LEN` を呼ばない。`mut self` の `__len__` は
/// 今までどおり `CB_LEN`（object_memory_plan.md 3-21 の ⅶ）。
/// 単項演算子（`-v` / `~v`）・複合代入（`v += w`）・反対側のメソッド（`2 * v`・`3 < v`）も、クラスの演算子のメソッドを直接呼ぶ
/// （object_memory_plan.md 3-24 の ⅹⅸ）。注釈で決めたレシーバだけ確かめ、演算のコールバック（`CB_UNOP` / `CB_BINOP`）は確かめが外れたときの経路の 1 箇所。
#[test]
fn unary_compound_and_reflected_operators_call_the_methods_directly() {
    let src = "\
class V:
    mut x: int

    fn __add__(let self, let o: V) -> V:
        return V(self.x + o.x)

    fn __neg__(let self) -> V:
        return V(0 - self.x)

    fn __invert__(let self) -> int:
        return -1 - self.x

    fn __rmul__(let self, let k: int) -> V:
        return V(self.x * k)

    fn __gt__(let self, let k: int) -> bool:
        return self.x > k

fn neg(let v: V) -> V:
    return -v

fn inv(let v: V) -> int:
    return ~v

fn acc(let n: int) -> int:
    mut a = V(0)
    for i in range(n):
        a += V(i)
    return a.x

fn scaled(let v: V) -> V:
    return 3 * v

fn above(let v: V) -> bool:
    return 3 < v

fn neg_first(let vs: list[V]) -> V:
    return -vs[0]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> Vec<String> {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is defined:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").map(str::to_string).collect()
    };
    let count = |b: &[String], cb: usize| b.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    let calls = |b: &[String], callee: &str| b.iter().filter(|l| l.contains("call ") && l.contains(&format!("@{callee}_"))).count();
    // レシーバが型注釈の付いた仮引数なら確かめない（確かめも外れたときの経路も無い）。注釈で決めたレシーバ（ローカル・`vs[0]`）は確かめる
    for (f, callee, cb, guarded) in [
        ("neg", "V____neg__", super::CB_UNOP, false),
        ("inv", "V____invert__", super::CB_UNOP, false),
        ("neg_first", "V____neg__", super::CB_UNOP, true),
        ("acc", "V____add__", super::CB_BINOP, true),
        ("scaled", "V____rmul__", super::CB_BINOP, false),
        ("above", "V____gt__", super::CB_BINOP, false),
    ] {
        let b = body(f);
        let text = b.join("\n");
        let n = usize::from(guarded);
        assert_eq!((calls(&b, callee), count(&b, super::CB_METHOD_GUARD), count(&b, cb)), (1, n, n), "{f}:\n{text}");
    }
}

/// 文字列どうしの比べ・`in` は中身で行い、`CB_COND_BINOP` を呼ばない（object_memory_plan.md 3-24 の ⅹⅹ・`text_cmp.rs`）: 仮引数・
/// `list[str]` の要素・文字・リテラルの辺を `@_ar_bytes_eq` / `@_ar_bytes_cmp` / `@_ar_bytes_find` で。ループの外で 1 回だけ比べる仮引数と、
/// 容器の `in` のキーにしか使わない仮引数は、領域にしても呼ぶ回数が減らないので今までどおり（ハンドルで比べる）。文字列のリテラルのアーム
/// だけの `match` も中身で比べる（3-24 の ⅹⅹⅰ）。
#[test]
fn text_comparisons_read_the_contents() {
    let src = "\
fn ops(let a: str, let b: str) -> list[bool]:
    return [a == b, a < b, a >= b, a in b, a not in b]

fn pairs(let xs: list[str]) -> int:
    mut c = 0
    for x in xs:
        for y in xs:
            if x < y:
                c += 1
    return c

fn chars(let s: str, let ch: str) -> int:
    mut n = 0
    for c in s:
        if c == ch or c in \"aeiou\":
            n += 1
    return n

fn single(let a: str, let b: str) -> bool:
    return a == b

fn keys(let k: str, let d: dict[str, int]) -> bool:
    return k in d

fn tag(let s: str) -> int:
    match s:
        case \"a\":
            return 1
        case \"b\":
            return 2
        case _:
            return 3
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is defined:\n{ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let count = |b: &str, cb: usize| b.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    let calls = |b: &str, helper: &str| b.matches(&format!("@{helper}(")).count();
    // (関数, `CB_COND_BINOP`, `CB_STR_BORROW`, (eq, cmp, find))
    for (f, cond, borrow, helpers) in [
        ("ops", 0, 2, (1, 2, 2)),
        ("pairs", 0, 0, (0, 1, 0)),
        ("chars", 0, 2, (1, 0, 1)),
        ("single", 1, 0, (0, 0, 0)),
        ("keys", 1, 0, (0, 0, 0)),
        // 文字列のリテラルのアームだけの `match`（3-24 の ⅹⅹⅰ）: 対象を 1 回借りてアームごとに中身で比べる
        ("tag", 0, 1, (2, 0, 0)),
    ] {
        let b = body(f);
        let got = (
            count(&b, super::CB_COND_BINOP) + count(&b, super::CB_CONTAINS_KEY),
            count(&b, super::CB_STR_BORROW),
            (calls(&b, "_ar_bytes_eq"), calls(&b, "_ar_bytes_cmp"), calls(&b, "_ar_bytes_find")),
        );
        assert_eq!(got, (cond, borrow, helpers), "{f}:\n{b}");
    }
    for helper in ["_ar_bytes_cmp", "_ar_bytes_find", "_ar_bytes_eq"] {
        assert!(ir.contains(&format!("define internal {} @{helper}(", if helper == "_ar_bytes_cmp" { "i64" } else { "i1" })), "{helper}");
    }
}

/// 連結の葉の `str * int` / `int * str` は、結果を一時領域へ書き（`@_ar_str_repeat_into`）、連結へ領域のポインタで渡す
/// （object_memory_plan.md 3-24 の ⅹⅹⅱ・`text_repeat.rs`）。連結はハンドルの部分を持たないので `@_ar_concat_into`。汎用の演算（`CB_BINOP`）と
/// ハンドルを領域へ書くコールバック（`CB_STR_CONCAT_INTO_H`）は、結果が大きすぎるときの経路の 1 箇所ずつ。
#[test]
fn text_repeats_in_concatenations_write_into_temp_slots() {
    let src = "\
fn bar(let k: int) -> str:
    return \"x\" * k + str(k)

fn framed(let s: str, let k: int) -> str:
    return \"[\" + k * s + \"]\"
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    assert!(ir.contains("define internal i1 @_ar_str_repeat_into("), "{ir}");
    for f in ["bar", "framed"] {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f} is defined:\n{ir}"));
        let b = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
        let count = |cb: usize| b.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
        let got = (
            b.matches("call i1 @_ar_str_repeat_into(").count(),
            b.matches("call void @_ar_concat_into(").count(),
            count(super::CB_BINOP),
            count(super::CB_STR_CONCAT_INTO_H),
            count(super::CB_STR_CONCAT),
        );
        assert_eq!(got, (1, 1, 1, 1, 0), "{f}:\n{b}");
    }
}

/// 値として使う `k in 容器`（`k` は生の整数）は、条件の中と同じくキーをボックスに入れずに `CB_CONTAINS_KEY` へ渡す（object_memory_plan.md 3-24 の
/// ⅹⅹⅲ）。`CB_MAKE_INT` も `CB_COND_BINOP` も呼ばない。
#[test]
fn integer_keys_in_values_are_not_boxed() {
    let src = "\
fn has(let k: int, let xs: list[int], let s: set[Any]) -> list[bool]:
    return [k in xs, k not in s]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "has").unwrap_or_else(|| panic!("{ir}"));
    let b = ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n");
    let count = |cb: usize| b.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {cb}"))).count();
    assert_eq!((count(super::CB_CONTAINS_KEY), count(super::CB_COND_BINOP), count(super::CB_MAKE_INT)), (2, 0, 0), "{b}");
}

#[test]
fn len_calls_the_compiled_dunder_len_directly() {
    let src = "\
class Bag:
    mut n: int

    fn __len__(let self) -> int:
        return self.n

class Counter:
    mut calls: int

    fn __len__(mut self) -> int:
        self.calls += 1
        return self.calls

fn size_of(let b: Bag) -> int:
    return len(b) + 1

fn count(mut c: Counter) -> int:
    return len(c)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |name: &str| -> String {
        let start = ir.find(&format!("define internal {{ i64, i64 }} @{name}(")).unwrap_or_else(|| panic!("{name}: {ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let len_gep = format!("i32 0, i32 {}", super::CB_LEN);
    // `b` はブロックも受け取る仮引数なので本体は `_pre`（object_memory_plan.md 3-24 の ⅲ）
    let size_of = body("size_of_pre");
    assert!(size_of.contains("@Bag____len___"), "{size_of}");
    assert!(!size_of.lines().any(|l| l.ends_with(&len_gep)), "{size_of}");
    let count = body("count_impl");
    assert!(!count.contains("@Counter____len___"), "{count}");
    assert!(count.lines().any(|l| l.ends_with(&len_gep)), "{count}");
}

/// タグ付きのスロット（`Any`・Union のフィールド）へ数・真偽値・`None` を書くと、ブロックのスロットへタグと中身を書き、前の値がポインタかボックスなら
/// `@_ar_tagged_drop` で捨てる（object_memory_plan.md 3-21 の ⅷ・3-22 の ⅳ）。5 つの書き込みがどれもポインタの経路を持つ。
/// `@_ar_tagged_drop` は `str` とインスタンスを機械語で手放し、ほかのタグだけ実行時の表の `CB_DROP_TAGGED` へ回る。
#[test]
fn numbers_are_written_into_tagged_fields_by_address() {
    let src = "\
class Slot:
    mut best: Union[int, None]
    mut any: Any
    mut name: Union[str, None]

fn put(mut s: Slot, let k: int) -> None:
    s.best = k
    s.best = None
    s.any = 1.5
    s.any = True
    s.name = None
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "put").unwrap_or_else(|| panic!("{ir}"));
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let drop_gep = format!("i32 0, i32 {}", super::CB_DROP_TAGGED);
    let drops = body.iter().filter(|l| l.trim_start().starts_with("call void @_ar_tagged_drop(i64 ")).count();
    assert_eq!(drops, 5, "{}", body.join("\n"));
    assert!(!body.iter().any(|l| l.ends_with(&drop_gep)), "{}", body.join("\n"));
    // 手放す関数: `str` はボックス、インスタンスはブロックの参照を手放し、ほかは表（関数の中で 1 箇所）
    let hs = ir.find("define internal void @_ar_tagged_drop(i64 %t, i64 %b)").unwrap_or_else(|| panic!("{ir}"));
    let helper: Vec<&str> = ir[hs..].lines().take_while(|l| *l != "}").collect();
    let ht = helper.join("\n");
    assert!(ht.contains(&format!("i64 {}, label %str", crate::interpreter::value::tagged_tag::STR)), "{ht}");
    assert!(ht.contains("call void @_ar_text_release(ptr %sp)") && ht.contains("call void @_ar_inst_release(ptr %ip)"), "{ht}");
    assert_eq!(helper.iter().filter(|l| l.ends_with(&drop_gep)).count(), 1, "{ht}");
    for f in ["@_ar_text_release(ptr %b)", "@_ar_inst_release(ptr %c)", "@_ar_text_drop(", "@_ar_inst_drop(ptr %blk)"] {
        assert!(ir.contains(&format!("define internal void {f}")), "{f}: {ir}");
    }
    use crate::interpreter::value::tagged_tag as tag;
    for t in [tag::INT, tag::NONE, tag::FLOAT, tag::BOOL] {
        assert!(body.iter().any(|l| l.trim_start().starts_with(&format!("store i64 {t}, ptr"))), "tag {t}: {}", body.join("\n"));
    }
}

/// タグ付きのスロットへ作りたてのインスタンスと連結の `str` をポインタのまま移す（object_memory_plan.md 3-21 の ⅸ・`tagged_stores.rs`）: 生成は
/// アリーナに積まず（`@_ar_inst_new`・もとは `CB_ALLOC_INSTANCE_DESC`）、連結は一時領域へ（`CB_STR_CONCAT_INTO`）。タグ `INST` と `STR` を書き、前の値は
/// `@_ar_tagged_drop` で捨て（3-22 の ⅳ）、今までの格納（`CB_ASSIGN_ATTR_FRESH`）は外れたときの経路だけ（各 1 箇所）。
#[test]
fn objects_are_moved_into_tagged_fields_by_address() {
    let src = "\
class Node:
    mut v: int
    mut next: Union[Node, None]
    mut label: Union[str, None]

fn link(mut n: Node, let k: int) -> None:
    n.next = Node(k, None, None)
    n.label = \"n\" + str(k)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "link").unwrap_or_else(|| panic!("{ir}"));
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let calls = |cb: usize| body.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    let text = body.join("\n");
    assert_eq!(text.matches("call void @_ar_tagged_drop(i64 ").count(), 2, "{text}");
    assert_eq!(calls(super::CB_DROP_TAGGED), 0, "{text}");
    assert_eq!(calls(super::CB_ASSIGN_ATTR_FRESH), 2, "{text}");
    assert_eq!(text.matches("call void @_ar_concat_into(").count(), 1, "{text}");
    // 生成はポインタで（`@_ar_inst_new`・3-23 の ⅱ）。`CB_CONSTRUCT_ARGS` はポインタで作れなかったときの生成の経路だけ
    assert_eq!((text.matches("call ptr @_ar_inst_new(").count(), calls(super::CB_CONSTRUCT_ARGS)), (1, 1), "{text}");
    assert_eq!(calls(super::CB_ALLOC_INSTANCE_DESC), 0, "{text}");
    assert_eq!((calls(super::CB_NEW_INSTANCE), calls(super::CB_STR_CONCAT)), (0, 0), "{text}");
    use crate::interpreter::value::tagged_tag as tag;
    for t in [tag::INST, tag::STR] {
        assert!(body.iter().any(|l| l.trim_start().starts_with(&format!("store i64 {t}, ptr"))), "tag {t}: {text}");
    }
}

/// 文字列のリテラルを `str` の領域・`str` のスロット・タグ付きのスロットへ、`@_ar_str_lit_into` で書く（object_memory_plan.md 3-21 の ⅹ・3-22 の ⅴ:
/// exe の確保の関数でボックスを作って中身を写し、前の値を手放す。確保の関数が空なら実行時の表の `CB_STR_LIT_INTO`）:
/// 高速パスはリテラルのハンドル（`CB_MAKE_STR_IC`）も連結（`CB_STR_CONCAT_INTO`）も作らない。`CB_MAKE_STR_IC` は `str` のスロットの外れたときの経路だけ（タグ付きのスロットの外れたときの経路は領域をアリーナへ移す）。
#[test]
fn string_literals_are_written_into_slots_and_fields_by_address() {
    let src = "\
class Machine:
    mut state: str
    mut note: Union[str, None]

fn put(mut m: Machine) -> str:
    m.state = \"idle\"
    m.note = \"seen\"
    mut s = \"ab\"
    s += \"c\"
    return s
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    // 本体は `str` を呼ぶ側の領域へ書く変種（3-13 の ⅲ・`@put_str`）
    let start = ir.find("@put_str(i64").and_then(|i| ir[..i].rfind("define ")).unwrap_or_else(|| panic!("{ir}"));
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let calls = |cb: usize| body.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    let text = body.join("\n");
    assert_eq!(text.matches("call void @_ar_str_lit_into(").count(), 3, "{text}");
    assert_eq!(calls(super::CB_MAKE_STR_IC), 1, "{text}");
    // `s += "c"` の連結と、`return s` で呼ぶ側の領域へ写す所だけ
    assert_eq!(text.matches("call void @_ar_concat_into(").count(), 2, "{text}");
    // 書く関数: 確保して頭と中身を書き、前の値を手放す。表を引くのは確保の関数が空か確保できなかったときの 1 箇所
    let hs = ir.find("define internal void @_ar_str_lit_into(").unwrap_or_else(|| panic!("{ir}"));
    let helper: Vec<&str> = ir[hs..].lines().take_while(|l| *l != "}").collect();
    let ht = helper.join("\n");
    assert!(ht.contains("load ptr, ptr @_rt_malloc") && ht.contains("call void @llvm.memcpy.p0.p0.i64("), "{ht}");
    assert!(ht.contains("call void @_ar_text_release(ptr %old)"), "{ht}");
    assert_eq!(helper.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_STR_LIT_INTO))).count(), 1, "{ht}");
    // 連結の関数も `@llvm.memcpy` を使う: 宣言は 1 度だけ
    assert_eq!(ir.matches("declare void @llvm.memcpy.p0.p0.i64(").count(), 1, "{ir}");
}

/// 連結の部分にある、領域へ書く `str` の関数の呼び出しは、一時領域へ書かせてスロットのポインタ（部分の種類 4）として渡す（object_memory_plan.md
/// 3-24 の ⅹⅷ）: 高速パスは `@word_str` と `@_ar_concat_into` だけで、結果をアリーナへ移す包み（`@word_impl` の `CB_STR_SLOT_GIVE`）を呼ばない。
/// 連結のコールバック（`CB_STR_CONCAT_INTO_H`）は書かなかったとき（エラーで抜けた）の経路の 1 箇所だけ。
#[test]
fn str_returning_calls_in_concatenations_write_into_temp_slots() {
    let src = "\
fn word(let i: int) -> str:
    return \"w\" + str(i)

fn bang_all(let n: int) -> str:
    mut s = \"\"
    for i in range(n):
        s = word(i) + \"!\"
    return s
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("@bang_all_str(i64").and_then(|i| ir[..i].rfind("define ")).unwrap_or_else(|| panic!("{ir}"));
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let calls = |cb: usize| body.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    let text = body.join("\n");
    assert_eq!(text.matches("call { i64, i64 } @word_str(").count(), 1, "{text}");
    assert!(!text.contains("@word_impl("), "{text}");
    assert_eq!(calls(super::CB_STR_CONCAT_INTO_H), 1, "{text}");
    assert_eq!(calls(super::CB_STR_SLOT_GIVE), 0, "{text}");
    // 部分の種類 4（領域が空なら 0）
    assert!(text.contains("i64 0, i64 4"), "{text}");
}

/// 生成の初期化で、タグ付きのスロットへ数・真偽値（比較の結果の `i1` を含む）・`None`・連結の `str`・作りたての子を、`str` のスロットへリテラルを
/// ポインタで書く（object_memory_plan.md 3-21 の ⅺ）。どの引数も `CB_INIT_SLOTS(_AT)` へ回さず、リテラルはハンドルを作らない。
#[test]
fn constructions_write_tagged_slots_by_address() {
    let src = "\
class Node:
    let value: int
    mut next: Union[Node, None]
    let label: Union[str, None]
    mut extra: Any

class Item:
    let name: str
    let count: int

fn make(let i: int) -> int:
    let a = Node(i, Node(i + 1, None, None, i == 0), \"x\" + str(i), 1.5)
    let it = Item(\"apple\", i)
    return a.value + it.count
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("@make_impl(").and_then(|i| ir[..i].rfind("define ")).unwrap_or_else(|| panic!("{ir}"));
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let calls = |cb: usize| body.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    let text = body.join("\n");
    assert_eq!(calls(super::CB_INIT_SLOTS) + calls(super::CB_INIT_SLOTS_AT), 0, "{text}");
    assert_eq!(calls(super::CB_MAKE_STR_IC), 0, "{text}");
    assert_eq!(text.matches("call void @_ar_str_lit_into(").count(), 1, "{text}");
    // 比較の結果（`i1`）をタグ `BOOL` の中身へ
    assert!(text.contains("zext i1"), "{text}");
}

/// タグ付きのエントリへ、数・真偽値・`None`・リテラルの `str` だけの `list` / タプル / `dict` のリテラルを、実行時の表の `CB_TAGGED_OF` で作って
/// ポインタで置く（object_memory_plan.md 3-21 の ⅻ）。リテラルの `str` は `CB_STR_LIT_INTO` で一時領域へ置いて渡す。宣言の型が受けない
/// スロット（`Union[list[int], None]` へ `list[float]`）と、部分にほかの値を持つ容器は従来の経路。
#[test]
fn container_literals_are_put_into_tagged_slots_by_runtime() {
    let src = "\
class Bag:
    mut a: Any
    mut u: Union[list[int], None]
    mut t: tuple[int, str]

fn put(mut b: Bag, let i: int, let s: str) -> None:
    b.a = [i, i + 1]
    b.a = {\"k\": i}
    b.a = (i, \"p\", True, None)
    b.u = [i]
    b.t = (i, \"t\")
    b.u = None
    b.a = [s]
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = body_start(&ir, "put").unwrap_or_else(|| panic!("{ir}"));
    let body: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let calls = |cb: usize| body.iter().filter(|l| l.ends_with(&format!("i32 0, i32 {cb}"))).count();
    let text = body.join("\n");
    // 容器のリテラル 5 つ（`[s]` は部分が名前の `str` なので外す）。数だけの `list[int]` の 2 つは生成コードの `@_ar_list_new` で作って
    // 要素を書き（3-23 の ⅴ）、ほかの 3 つは表
    assert_eq!(calls(super::CB_TAGGED_OF), 3, "{text}");
    assert_eq!(text.matches("call ptr @_ar_list_new(i64 2, i64 ").count(), 2, "{text}");
    assert!(text.contains(&format!("store i64 {}, ptr %_tpo", crate::interpreter::value::tagged_tag::LIST)), "{text}");
    // `"k"`・`"p"`・`"t"` は領域へ。外れたときの経路のハンドルの `str` は `CB_MAKE_STR_IC`
    assert_eq!(text.matches("call void @_ar_str_lit_into(").count(), 3, "{text}");
    // 外れたときの経路の今までの格納（5 つ）と `[s]` の格納
    assert_eq!(calls(super::CB_ASSIGN_ATTR_FRESH), 6, "{text}");
}

/// 部分にハンドルの無い連結（`s += "#" + str(i)`）は、モジュールの中の `@_ar_concat_into` が自分で長さを数えて書く（object_memory_plan.md
/// 3-22 の ⅰ）。その関数が引く実行時の表のエントリは、確保（`CB_TEXT_ALLOC`）・参照カウントの低速パス・タスクの数と、扱わない形の連結
/// （`CB_STR_CONCAT_INTO`）だけ。連結の無いモジュールは関数を持たない。
#[test]
fn concatenations_into_slots_are_machine_code() {
    let ir_of = |src: &str| {
        let tokens = Lexer::new(src, "").tokenize();
        let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
        let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
        assert!(errors.is_empty(), "{errors:?}");
        generate_llvm_module(&stmts, &annotations).expect("eligible functions").0
    };
    let ir = ir_of("\
fn build(let n: int) -> str:
    mut s = \"\"
    mut i = 0
    while i < n:
        s += \"#\" + str(i)
        i += 1
    return s
");
    let start = ir.find("define internal void @_ar_concat_into(").unwrap_or_else(|| panic!("{ir}"));
    let helper: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let mut fields: Vec<usize> = helper.iter().filter_map(|l| super::cb_field_of_gep(l).and_then(|(_, n)| n)).collect();
    fields.sort_unstable();
    // タスクの数は `ar_init_runtime` が写したポインタから読む（3-22 の ⅱ）。ボックスの確保と最後の参照の解放は `@_ar_text_new` /
    // `@_ar_text_drop`（3-23 の ⅰ）
    let mut want = vec![super::CB_OBJ_RC_SLOW, super::CB_STR_CONCAT_INTO];
    want.sort_unstable();
    assert_eq!(fields, want, "{}", helper.join("\n"));
    assert!(helper.iter().any(|l| l.contains("call ptr @_ar_text_new(")), "{}", helper.join("\n"));
    assert!(helper.iter().any(|l| l.contains("call void @_ar_text_drop(")), "{}", helper.join("\n"));
    assert!(ir.contains("define internal i64 @_ar_int_len(") && ir.contains("define internal i64 @_ar_int_write("), "{ir}");
    let body = &ir[ir.find("@build_str(").and_then(|i| ir[..i].rfind("define ")).unwrap_or_else(|| panic!("{ir}"))..];
    let body: Vec<&str> = body.lines().take_while(|l| *l != "}").collect();
    assert_eq!(body.iter().filter(|l| l.contains("call void @_ar_concat_into(")).count(), 2, "{}", body.join("\n"));
    assert!(!body.iter().any(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_STR_CONCAT_INTO))), "{}", body.join("\n"));

    let plain = ir_of("fn twice(let n: int) -> int:\n    return n * 2\n");
    assert!(!plain.contains("@_ar_concat_into") && !plain.contains("@llvm.memcpy"), "{plain}");
}

/// `str` のボックスは、生成コードが `ar_init_runtime` の写した exe の確保・解放の関数（`@_rt_malloc` / `@_rt_free`）を直接呼んで作り・放す。
/// 関数が空のビルドか、最後の参照でない（共有中など）ときだけ実行時の表（`CB_TEXT_ALLOC` / `CB_OBJ_RC_SLOW`）（object_memory_plan.md
/// D-25・3-23 の ⅰ）。
#[test]
fn text_boxes_use_the_exe_allocator() {
    let src = "\
fn tag(let n: int) -> int:
    mut s = \"a\"
    s = s + str(n)
    s = \"b\" + str(n)
    return len(s)
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let helper = |name: &str| -> Vec<String> {
        let mut lines = ir.lines().skip_while(|l| !(l.starts_with("define ") && l.contains(&format!("@{name}("))));
        let first = lines.next().unwrap_or_else(|| panic!("{name}:\n{ir}"));
        std::iter::once(first).chain(lines.take_while(|l| *l != "}")).map(str::to_string).collect()
    };
    let new = helper("_ar_text_new");
    assert!(new.iter().any(|l| l.contains("load ptr, ptr @_rt_malloc")), "{new:?}");
    let fields: Vec<usize> = new.iter().filter_map(|l| super::cb_field_of_gep(l).and_then(|(_, n)| n)).collect();
    assert_eq!(fields, vec![super::CB_TEXT_ALLOC], "{new:?}");
    let drop = helper("_ar_text_drop");
    assert!(drop.iter().any(|l| l.contains("load ptr, ptr @_rt_free")), "{drop:?}");
    let fields: Vec<usize> = drop.iter().filter_map(|l| super::cb_field_of_gep(l).and_then(|(_, n)| n)).collect();
    assert_eq!(fields, vec![super::CB_OBJ_RC_SLOW], "{drop:?}");
    // 本体は `str` のボックスを手放す低速パスで表を引かない
    let body = helper("tag_impl");
    let rc_rows = body.iter().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, n)| n == Some(super::CB_OBJ_RC_SLOW))).count();
    assert_eq!(rc_rows, 0, "{}", body.join("\n"));
    assert!(body.iter().any(|l| l.contains("call void @_ar_text_drop(")), "{}", body.join("\n"));
}

/// 既定値の無いクラスの生成は、生成コードの `@_ar_inst_new` が exe の確保の関数（`@_rt_malloc`）を直接呼んで型記述子だけから作る
/// （`InstanceData::new_from_desc` と同じブロック・プレフィックスは `prefix_layout` の位置）。実行時の表の `alloc_instance_desc` は関数が空か確保できないときだけ
/// （object_memory_plan.md D-25・3-23 の ⅱ）。
#[test]
fn instances_from_descriptors_use_the_exe_allocator() {
    use crate::interpreter::value::{block, prefix_layout};
    let src = "\
class P:
    mut x: float
    let name: str

fn make(let k: int) -> float:
    let p = P(1.5, \"a\" + str(k))
    return p.x
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let site = ir.lines().find(|l| l.contains("call ptr @_ar_inst_new(")).unwrap_or_else(|| panic!("{ir}"));
    // 型記述子・照合のセル・可変のフラグ（スロット 0 の `mut x`）・8 バイト単位の数・スロットの数・ビット列・flags・スロットのレイアウト
    let words = block::HEAD_WORDS + 2;
    assert!(site.contains(&format!("i64 1, i64 {words}, i64 2, i64 1, i64 0, ptr @_cds")), "{site}");
    let mut lines = ir.lines().skip_while(|l| !l.starts_with("define internal ptr @_ar_inst_new("));
    let helper: Vec<&str> = std::iter::once(lines.next().unwrap_or_else(|| panic!("{ir}"))).chain(lines.take_while(|l| *l != "}")).collect();
    let text = helper.join("\n");
    assert!(text.contains("load ptr, ptr @_rt_malloc"), "{text}");
    let fields: Vec<usize> = helper.iter().filter_map(|l| super::cb_field_of_gep(l).and_then(|(_, n)| n)).collect();
    assert_eq!(fields, vec![super::CB_ALLOC_INSTANCE_DESC], "{text}");
    for off in [prefix_layout::CLASS, prefix_layout::BLOCK, prefix_layout::SIZES, prefix_layout::DESCS] {
        assert!(text.contains(&format!("ptr %pre, i64 {off}")), "prefix offset {off}: {text}");
    }
    assert!(text.contains(&format!("ptr %pre, i64 {}", prefix_layout::BYTES)), "{text}");
}

/// インスタンスの最後の参照は、生成コードの `@_ar_inst_drop` がスロットの子（`str`・インスタンス・タグ付きのスロット）を手放してから exe の解放の関数
/// （`@_rt_free`）で放す。放せない形（プレフィックスのクラスを持つ・`list` のエントリなど）だけ実行時の表の `CB_OBJ_RC_SLOW`（object_memory_plan.md
/// D-25・3-23 の ⅲ）。子を手放す `@_ar_inst_release` / `@_ar_text_release` と `@_ar_text_drop`、`list` / `dict` の子を手放す
/// `@_ar_list_release` / `@_ar_dict_release` と `@_ar_list_drop`（3-23 の ⅳ）も定義する。
#[test]
fn instances_are_freed_by_the_exe_allocator() {
    let src = "\
class Leaf:
    mut v: int
    let name: str

class Loose:
    mut a: Union[str, None]
    mut b: Union[Leaf, None]

fn churn(let n: int) -> int:
    mut i = 0
    while i < n:
        Loose(\"s\" + str(i), Leaf(i, \"x\"))
        i += 1
    return i
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let helper = |name: &str| -> Vec<String> {
        let mut lines = ir.lines().skip_while(|l| !(l.starts_with("define ") && l.contains(&format!("@{name}("))));
        let first = lines.next().unwrap_or_else(|| panic!("{name}:\n{ir}"));
        std::iter::once(first).chain(lines.take_while(|l| *l != "}")).map(str::to_string).collect()
    };
    let body = helper("churn_impl");
    assert!(body.iter().any(|l| l.contains("call void @_ar_inst_drop(")), "{}", body.join("\n"));
    let rc_rows = body.iter().filter(|l| super::cb_field_of_gep(l).is_some_and(|(_, n)| n == Some(super::CB_OBJ_RC_SLOW))).count();
    assert_eq!(rc_rows, 0, "{}", body.join("\n"));
    let drop = helper("_ar_inst_drop");
    let text = drop.join("\n");
    assert!(text.contains("load ptr, ptr @_rt_free") && text.contains("call void %f(ptr %base)"), "{text}");
    // 表を引くのは、親を放せないとき（`CB_OBJ_RC_SLOW`）とボックスのタグの子（`CB_DROP_TAGGED`・3-23 の ⅳ）だけ
    let fields: Vec<usize> = drop.iter().filter_map(|l| super::cb_field_of_gep(l).and_then(|(_, n)| n)).collect();
    assert_eq!(fields, vec![super::CB_DROP_TAGGED, super::CB_OBJ_RC_SLOW], "{text}");
    assert!(text.contains("call void @_ar_list_release(ptr %r_l)") && text.contains("call void @_ar_dict_release(ptr %r_d)"), "{text}");
    for name in ["_ar_inst_release", "_ar_text_release", "_ar_text_drop", "_ar_list_release", "_ar_dict_release"] {
        helper(name);
    }
    // `list` を手放す関数: 最後の参照で数の配列なら、領域（容量が 0 でなければ）とブロックを放す。ほかは表
    let list_rows = helper("_ar_list_drop");
    let list = list_rows.join("\n");
    assert!(list.contains("call void %f(ptr %buf)") && list.contains("call void %f(ptr %blk)"), "{list}");
    let list_fields: Vec<usize> = list_rows.iter().filter_map(|l| super::cb_field_of_gep(l).and_then(|(_, n)| n)).collect();
    assert_eq!(list_fields, vec![super::CB_OBJ_RC_SLOW], "{list}");
}

/// 実行時の表のデータのエントリ（タスクの数・`__copy__` のフラグなど・`RT_DATA_GLOBALS`）は、`ar_init_runtime` が 1 度だけ表から大域へ写し、
/// 本体はその大域から読む（object_memory_plan.md 3-22 の ⅱ）。写す行のスロットの番号は `RT_DATA_GLOBALS` と同じ。
#[test]
fn data_fields_are_copied_at_init() {
    let header = super::module_header("");
    let init = &header[header.find("void @ar_init_runtime(").expect("ar_init_runtime")..];
    let init: Vec<&str> = init.lines().take_while(|l| *l != "}").collect();
    for (field, global) in super::RT_DATA_GLOBALS {
        let at = init
            .iter()
            .position(|l| l.ends_with(&format!("getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 {}", field - super::RT_BASE)))
            .unwrap_or_else(|| panic!("field {field} is copied: {init:?}"));
        assert!(init[at + 2].trim().starts_with("store ptr ") && init[at + 2].contains(&format!("ptr {global},")), "{init:?}");
        assert!(header.contains(&format!("{global} = internal global ptr null")), "{global}");
    }
    let src = "\
class V:
    mut x: float

    fn __copy__(let self) -> V:
        return V(self.x)

class H:
    mut v: V

    fn put(mut self, let v: V) -> None:
        self.v = v
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    for (field, _) in super::RT_DATA_GLOBALS {
        let body_reads = ir
            .split("\ndefine ")
            .filter(|f| !f.lines().next().is_some_and(|l| l.contains("@ar_init_runtime(")))
            .flat_map(|f| f.lines())
            .filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {field}")))
            .count();
        assert_eq!(body_reads, 0, "field {field}:\n{ir}");
    }
}

/// `int(<str の見るだけの値>)` はモジュールの中の `@_ar_int_of_text` が読み、読めないときだけ実行時の表の `CB_INT_OF_TEXT` がエラーにする
/// （object_memory_plan.md 3-22 の ⅲ）。
#[test]
fn int_of_text_is_machine_code() {
    let src = "\
fn total(let s: str) -> int:
    mut t = 0
    for c in s:
        t += int(c)
    return t
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let start = ir.find("define internal i64 @_ar_int_of_text(").unwrap_or_else(|| panic!("{ir}"));
    let helper: Vec<&str> = ir[start..].lines().take_while(|l| *l != "}").collect();
    let fields: Vec<usize> = helper.iter().filter_map(|l| super::cb_field_of_gep(l).and_then(|(_, n)| n)).collect();
    assert_eq!(fields, [super::CB_INT_OF_TEXT], "{}", helper.join("\n"));
    let uses = ir.matches("call i64 @_ar_int_of_text(").count();
    let direct = ir.lines().filter(|l| l.ends_with(&format!("i32 0, i32 {}", super::CB_INT_OF_TEXT))).count();
    assert_eq!((uses, direct), (1, 1), "{ir}");
}

/// 引用符なしで書けない記号名（具体化したテンプレート・ASCII でない名前）は、書けない文字のバイトを `.` と 16 進に変えた名前にする
/// （`dll_symbol`・object_memory_plan.md 3-25 の ⅲ）。書ける名前はそのまま、変え方は文字ごとなので、つないでから変えても同じ。
/// 生成 IR には変えた名前だけが現れる（clang が通る）。⚠ 以前はこれらの関数を対象外にして VM で動かしていた（open_bugs.md の #11）。
#[test]
fn odd_symbols_are_mangled_into_plain_llvm_names() {
    use super::dll_symbol;
    assert_eq!(dll_symbol("plain_name$as.C"), "plain_name$as.C");
    assert_eq!(dll_symbol("Box[int]__get"), "Box.5bint.5d__get");
    assert_eq!(dll_symbol("twice[int, str]"), "twice.5bint.2c.20str.5d");
    assert_eq!(dll_symbol("三倍"), ".e4.b8.89.e5.80.8d");
    assert_eq!(format!("{}__get", dll_symbol("Box[int]")), dll_symbol("Box[int]__get"));
    let src = "\
class Box[T]:
    mut v: T

    fn get(let self) -> T:
        return self.v

fn 三倍(let n: int) -> int:
    return n * 3

fn use_box(let n: int) -> int:
    let b = Box[int](n)
    return b.get() + 三倍(n)
";
    let tokens = Lexer::new(src, "").tokenize();
    let parsed = Parser::new(tokens, None).parse_program().expect("parse error");
    // 具体化したクラス（`Box[int]`）は単相化が作る（`--compile` では展開器の中で）
    let (mut stmts, err) = crate::meta_expand::monomorphize(parsed, Default::default());
    assert!(err.is_none(), "{err:?}");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let export = if cfg!(windows) { "define dllexport" } else { "define" };
    assert!(ir.contains(&format!("{export} i32 @Box.5bint.5d__get_tl(")), "{ir}");
    assert!(ir.contains(&format!("{export} i32 @.e4.b8.89.e5.80.8d_tl(")), "{ir}");
    assert!(!ir.contains("@Box[int]") && !ir.contains("@三倍"), "{ir}");
}

#[test]
fn operator_results_are_held_by_address() {
    // `let n = -v` / `let c = a + b`（レシーバのクラスが確かな演算）はメソッドの `_own` を呼び、結果をポインタで持つ（3-24 の ⅹⅹⅳ）。
    // 束縛（`CB_BIND_VALUE`）を出さず、フィールドはポインタから読む（`CB_GET_ATTR_IC` を出さない。ブロックを読めないときの経路は残る）
    let src = "\
class V:
    mut x: int

    fn __neg__(let self) -> V:
        return V(0 - self.x)

    fn __add__(let self, let o: V) -> V:
        return V(self.x + o.x)

fn neg(let v: V) -> int:
    let n = -v
    return n.x

fn plus(let a: V, let b: V) -> int:
    let c = a + b
    return c.x

fn listed(let vs: list[V]) -> int:
    let n = -vs[0]
    return n.x
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, _) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    let body = |f: &str| -> String {
        let start = body_start(&ir, f).unwrap_or_else(|| panic!("{f}: {ir}"));
        ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
    };
    let count = |b: &str, cb: usize| {
        b.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {cb}"))).count()
    };
    for (f, m) in [("neg", "V____neg__"), ("plus", "V____add__")] {
        let b = body(f);
        assert!(b.contains(&format!("@{m}_own(")), "{f}: {b}");
        let cbs = [super::CB_BIND_VALUE, super::CB_GET_ATTR_IC].map(|cb| count(&b, cb));
        assert_eq!(cbs, [0, 0], "{f}: {b}");
    }
    // レシーバのクラスが確かでない（リストの要素）演算は今までどおり
    let b = body("listed");
    assert!(!b.contains("_own("), "{b}");
}

/// 関数ごとの結果（full_compile_plan.md 5-1）: 数える関数は全部 1 行ずつ、機械語にならなければ理由つき。テンプレートの定義と trait の本体を
/// 持つメソッドも載り、抽象メソッドは載らない。理由は `--compile` が出し、`scripts/native_coverage.ps1` が数える。
#[test]
fn every_function_gets_an_outcome() {
    use super::{FnOutcome, FnStatus};
    let src = "\
mut counter: int = 0

fn ok(let a: int) -> int:
    return a + 1

fn bump() -> None:
    counter += 1

fn nested(let n: int) -> int:
    mut k = n
    fn add(let x: int) -> int:
        return x + k
    gen up() -> int:
        yield k
    return add(next(up()))

fn lifted(let n: int) -> int:
    fn add(let x: int) -> int:
        return x + n
    return add(1)

fn twice[T](let x: T) -> T:
    return x

fn dup(let x: int) -> int:
    return x

fn dup(let x: str) -> str:
    return x

class P:
    mut x: int
    fn pr(let self) -> None:
        for mut v in [1, 2]:
            print(v)

fn stops() -> None:
    break_point

trait Named:
    fn name(let self) -> str:
        ...
    fn hello(let self) -> str:
        return \"hi\"
";
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let mut report: Vec<FnStatus> = Vec::new();
    super::generate_llvm_module_of_file(&stmts, &annotations, "", super::Target::HOST, &mut report).expect("eligible functions");
    let got: Vec<(String, FnOutcome)> = report.into_iter().map(|s| (s.name, s.outcome)).collect();
    let why = |w: &str| FnOutcome::Interpreted(w.to_string());
    let want = vec![
        ("ok".to_string(), FnOutcome::Native),
        ("bump".to_string(), FnOutcome::Native),
        ("nested".to_string(), FnOutcome::Native),
        ("nested.<locals>.add".to_string(), FnOutcome::NestedNative),
        ("nested.<locals>.up".to_string(), FnOutcome::NestedNative),
        ("lifted".to_string(), FnOutcome::Native),
        ("lifted.<locals>.add".to_string(), FnOutcome::NestedNative),
        ("twice".to_string(), FnOutcome::Template),
        // 多重定義（5-6）: 関数の値から呼ぶ
        ("dup".to_string(), FnOutcome::Native),
        ("dup".to_string(), FnOutcome::Native),
        ("P.pr".to_string(), FnOutcome::Native),
        ("P.__init__".to_string(), FnOutcome::Native),
        ("stops".to_string(), why("a debugger statement (`break_point` / `dbg::`)")),
        // trait の本体は、継承したクラスに写したものをコンパイルする
        ("Named.hello".to_string(), FnOutcome::Template),
        // 最上位の文（5-4）
        ("mut counter".to_string(), FnOutcome::TopNative),
    ];
    assert_eq!(got, want);
}

/// ソース `src` の生成 IR（無ければ `None`）と、関数・式ごとの結果。
pub(super) fn module_ir_and_report(src: &str) -> (Option<String>, Vec<(String, super::FnOutcome)>) {
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let mut report: Vec<super::FnStatus> = Vec::new();
    let ir = super::generate_llvm_module_of_file(&stmts, &annotations, "", super::Target::HOST, &mut report).map(|(ir, _)| ir);
    (ir, report.into_iter().map(|s| (s.name, s.outcome)).collect())
}

/// モジュールの初期化関数は、最上位の文を順に `module_stmt` で進め、文の部分の入口の並びを渡す（full_compile_plan.md 5-3・5-4）。
#[test]
fn the_module_body_runs_the_statements_in_order() {
    use super::FnOutcome;
    let src = "\
let base = 3

fn wrap(let k: int) -> function[function{let x: int}->int]->function{let x: int}->int:
    fn inner(f: function{let x: int}->int) -> function{let x: int}->int:
        return f
    return inner

@wrap(base)
fn dec(let x: int) -> int:
    return x

class C:
    const N: int = base * 2
    static mut seen: list[int] = [i for i in range(base)]

enum E:
    A = base
    B
";
    let (ir, report) = module_ir_and_report(src);
    let ir = ir.expect("definitions");
    let start = ir.find("i32 @ar_module_body(ptr %run)").expect("the initialisation function");
    let body = &ir[start..start + ir[start..].find("\n}").unwrap()];
    // 名前の長さ・部分の並びの始まりと数（`let base` / `fn wrap` / `fn dec` / `class C` / `enum E`）
    for want in [
        "i32 8, ptr @_ar_tops, i32 1)",
        "i32 7, ptr null, i32 0)",
        "i32 6, ptr getelementptr inbounds (ptr, ptr @_ar_tops, i64 1), i32 1)",
        "i32 7, ptr getelementptr inbounds (ptr, ptr @_ar_tops, i64 2), i32 2)",
        "i32 6, ptr getelementptr inbounds (ptr, ptr @_ar_tops, i64 4), i32 1)",
    ] {
        assert!(body.contains(want), "{want}\n{body}");
    }
    assert_eq!(body.matches("call i32 (").count() + body.matches("call i32 %f(").count(), 5, "{body}");
    assert!(ir.contains("@_ar_tops = private constant [5 x ptr] [ptr @$top0_tl, ptr @$top1_tl, ptr @$top2_tl, ptr @$top3_tl, ptr @$top4_tl]"), "{ir}");
    // 部分の関数は外へ公開しない
    assert!(ir.contains("define internal i32 @$top0_tl("), "{ir}");
    let defs: Vec<&str> = report.iter().filter(|(_, o)| *o == FnOutcome::DefNative).map(|(n, _)| n.as_str()).collect();
    assert_eq!(defs, ["fn dec", "class C", "class C", "enum E"]);
    assert!(report.contains(&("let base".to_string(), FnOutcome::TopNative)), "{report:?}");
}

/// 関数の値の呼び出しは、型検査が戻り値の型を付けていれば、外部言語の関数のときに照合する情報（表示名・宣言型・位置）を渡す（5-4）。
#[test]
fn calls_of_function_values_carry_the_declared_type() {
    let (ir, _) = module_ir_and_report("\
fn run(f: function[]->str, g: function[]->Any) -> str:
    g()
    return f()
");
    let ir = ir.expect("a function");
    let calls = |cb: usize| ir.lines().filter(|l| l.ends_with(&format!(", i32 {cb}")) && l.contains("%ArCallbacks")).count();
    assert_eq!((calls(super::CB_CALL_FN_CHECKED), calls(super::CB_CALL_FN)), (1, 1), "{ir}");
    assert!(ir.contains("f\\1Fstr\\1F"), "{ir}");
}

/// Python のオブジェクトを渡す呼び出しは、読んだスロットから取り出させる（`CB_SET_FRESH`・CPython の参照カウント・5-4）。ローカルの変数は
/// スロットが変数そのものなので、フラグを出さない。
#[test]
fn python_objects_are_taken_from_their_slots() {
    let (ir, _) = module_ir_and_report("\
import[py] string as m
mut g = m.Template(\"a\")
fn local() -> None:
    mut p = m.Template(\"a\")
    p.substitute()
fn read() -> None:
    g.substitute()
    m.Template(\"a\").substitute()
    g.template = \"b\"
");
    let ir = ir.expect("functions");
    // 関数 `name` の本体の、レシーバのフラグだけを渡す呼び出しの数
    let count = |name: &str| {
        let from = ir.lines().skip_while(|l| !(l.starts_with("define") && l.contains(&format!("@{name}_impl("))));
        let body: Vec<&str> = from.take_while(|l| *l != "}").collect();
        assert!(!body.is_empty(), "no {name}");
        body.iter().filter(|l| l.contains("call void") && l.ends_with("(i32 1)")).count()
    };
    assert_eq!((count("local"), count("read")), (0, 3), "{ir}");
}

/// 最上位の文（5-4・D-11）: 宣言は右辺だけ、ほかの文は全体が 1 つの関数になる。機械語にならない文は入口が空で、理由が載る。
#[test]
fn toplevel_statements_become_functions() {
    use super::FnOutcome;
    let src = "\
mut n: int = 0
let a, mut b = divmod(17, 5)
n = a + b
if n > 3:
    for i in range(4):
        n += i
for mut v in [1, 2]:
    print(v)
break_point
";
    let (ir, report) = module_ir_and_report(src);
    let ir = ir.expect("statements");
    assert!(ir.contains("@_ar_tops = private constant [6 x ptr] [ptr @$top0_tl, ptr @$top1_tl, ptr @$top2_tl, ptr @$top3_tl, ptr @$top4_tl, ptr null]"), "{ir}");
    let native = |n: &str| (n.to_string(), FnOutcome::TopNative);
    let want = [
        native("mut n"),
        native("let a, mut b"),
        native("statement at line 3"),
        native("statement at line 4"),
        native("statement at line 7"),
        ("statement at line 9".to_string(), FnOutcome::TopInterpreted("a debugger statement (`break_point` / `dbg::`)".to_string())),
    ];
    assert_eq!(report, want);
}

/// 入れ子の関数（5-5・D-12）: 直接呼ぶだけで変わらない値だけを捕まえる関数は、値もセルも作らない（捕まえた値は引数）。`mut` の変数はセルに置き、
/// 直接呼ぶだけなら関数の値は作らない。値として使えば `make_fn` で作り、DLL の表 `ar_closures` に本体の入口が載る。
#[test]
fn nested_functions_use_cells_and_values_only_when_needed() {
    let counts = |body: &str| {
        let src = format!("fn outer(let n: int) -> int:\n{body}");
        let (ir, report) = module_ir_and_report(&src);
        assert!(report.iter().all(|(_, o)| matches!(o, super::FnOutcome::Native | super::FnOutcome::NestedNative)), "{report:?}");
        let ir = ir.expect("a function");
        let calls = |cb: usize| ir.lines().filter(|l| l.ends_with(&format!(", i32 {cb}")) && l.contains("%ArCallbacks")).count();
        (calls(super::CB_CELL_NEW), calls(super::CB_MAKE_FN), ir.contains("@outer$f_tl to"), ir)
    };
    let (cells, fns, _, ir) = counts("    fn f() -> int:\n        return n + 1\n    return f()\n");
    assert_eq!((cells, fns), (0, 0), "{ir}");
    assert!(!ir.contains("@ar_closures"), "{ir}");
    let (cells, fns, _, ir) = counts("    mut k = n\n    fn f() -> int:\n        k += 1\n        return k\n    return f() + k\n");
    assert_eq!((cells, fns), (1, 0), "{ir}");
    let (cells, fns, _, ir) = counts("    mut k = n\n    fn f() -> int:\n        k += 1\n        return k\n    let g = f\n    return g() + k\n");
    assert_eq!((cells, fns), (1, 1), "{ir}");
    let table = ir.lines().find(|l| l.starts_with("@ar_closures")).expect("the table of definitions");
    assert!(table.contains("i64 1"), "{table}");
}

/// 可変長の仮引数を持つ関数（5-6）: 値は列か `None`（注釈は要素の型なので使わない）。生成コードからは直接呼ばず、公開の入口も `$d番号` の
/// 記号で出す。
/// ⚠ 以前は `let ...: int` を数の仮引数として受け、列を渡すと `TypeError` になった（5-5 で見つけた）
#[test]
fn variadic_parameters_are_lists_or_none() {
    let (ir, report) = module_ir_and_report("fn total(let a: int, let ...: int) -> int:\n    mut t = a\n    let rest = local::args\n    if rest is not None:\n        for x in rest:\n            t += x\n    return t\n\nfn use(let n: int) -> int:\n    return total(n, ... = 1, 2)\n");
    assert!(report.iter().all(|(_, o)| *o == super::FnOutcome::Native), "{report:?}");
    let ir = ir.expect("two functions");
    assert!(ir.contains("@total$d0_impl(i64 %_h0, i64 %_h1)"), "{ir}");
    assert!(!ir.contains("@total_impl") && !ir.contains("call i64 @total$d0"), "{ir}");
}

/// 名前では決まらない定義（多重定義・装飾子つき）は `$d番号`（同じ本体の同名の `fn` の何番目か）の記号で出し、名前の記号は出さない（5-6）。
#[test]
fn definitions_that_share_a_name_get_numbered_symbols() {
    let src = "\
fn deco(let f: function) -> function:
    return f

@deco
fn wrapped(let a: int) -> int:
    return a

fn dup(let x: int) -> int:
    return x

fn dup(let x: str) -> str:
    return x

class C:
    fn area(let self, let x: int) -> int:
        return x
    fn area(let self, let x: str) -> str:
        return x
    fn plain(let self) -> int:
        return self.area(1)
";
    let (ir, report) = module_ir_and_report(src);
    assert!(report.iter().all(|(_, o)| !matches!(o, super::FnOutcome::Interpreted(_))), "{report:?}");
    let ir = ir.expect("functions");
    for sym in ["wrapped$d0", "dup$d0", "dup$d1", "C__area$d0", "C__area$d1", "C__plain", "deco"] {
        assert!(ir.contains(&format!("@{sym}_tl(")), "{sym}: {ir}");
    }
    for sym in ["wrapped", "dup", "C__area"] {
        assert!(!ir.contains(&format!("@{sym}_tl(")), "{sym}: {ir}");
    }
}

/// 専用の経路の無い形（5-6・D-13）は、部分の式を評価してコールバック 1 つで走らせる。
#[test]
fn forms_without_their_own_path_use_one_callback() {
    let forms = |body: &str| {
        let (ir, report) = module_ir_and_report(&format!("fn f(let x: Any, let xs: list[int]) -> Any:\n    return {body}\n"));
        assert_eq!(report, [("f".to_string(), super::FnOutcome::Native)], "{body}");
        let ir = ir.expect("a function");
        let codes: Vec<i32> = ir
            .lines()
            .filter(|l| l.contains(" = call i64 (i32, i32, ptr, i32, ptr, i32, i32, i32)"))
            .map(|l| l.split("(i32 ").nth(1).and_then(|r| r.split(',').next()).expect("the first argument").parse().expect("a form number"))
            .collect();
        codes
    };
    use crate::arc_format as a;
    assert_eq!(forms("x mustbe int"), [a::FORM_MUSTBE]);
    assert_eq!(forms("x => Path"), [a::FORM_CAST]);
    assert_eq!(forms("2.0j"), [a::FORM_IMAGINARY]);
    assert_eq!(forms("[*xs, 1]"), [a::FORM_SEQ_EXTEND, a::FORM_SEQ_EXTEND, a::FORM_SEQ_FINISH]);
    assert_eq!(forms("sorted(xs, reverse=True)"), [a::FORM_BUILTIN]);
    assert_eq!(forms("x(k=1)"), [a::FORM_CALL]);
    assert_eq!(forms("\"a,b\".split(sep=\",\")"), [a::FORM_METHOD]);
}

/// 関数の中で別の変数を指す同じ名前（5-6・`distinct_names.rs`）: ブロックの中の `fn len` を抜けた後の `len` は組み込み。最上位と同じ名前の捕まえた
/// 変数・関数の中の `enum` も、最上位の名前と別のもの。
#[test]
fn names_of_different_variables_are_told_apart() {
    let src = "\
fn blocks(let xs: list[int], let c: bool) -> int:
    mut t = 0
    if c:
        fn len(let ys: list[int]) -> int:
            return 100
        t += len(xs)
    for f in [1]:
        t += f
    fn f() -> int:
        return t
    return t + len(xs) + f()

fn shares() -> int:
    mut total = 1
    fn add() -> None:
        total += 1
    add()
    return total

fn shade() -> int:
    enum Shade:
        Dark = 3
    return Shade.Dark.value

enum Tint:
    Dark = 30

mut total = 0
";
    let (ir, report) = module_ir_and_report(src);
    assert!(!report.iter().any(|(_, o)| matches!(o, super::FnOutcome::Interpreted(_))), "{report:?}");
    // 名前は元のまま出す
    let names: Vec<&str> = report.iter().map(|(n, _)| n.as_str()).filter(|n| n.contains("<locals>")).collect();
    assert_eq!(names, ["blocks.<locals>.len", "blocks.<locals>.f", "shares.<locals>.add"]);
    let ir = ir.expect("functions");
    assert!(ir.contains("@blocks$len$1_impl(") && ir.contains("@blocks$f$2_impl("), "{ir}");
    let form = format!("(i32 {}, i32 0, ", crate::arc_format::FORM_ENUM);
    assert_eq!(ir.matches(&form).count(), 1, "the enum is defined by its form: {ir}");
}

/// 英数字でない名前の変数・仮引数・フィールドも機械語になる（open_bugs.md #132）。
#[test]
fn names_outside_ascii_become_plain_registers() {
    let src = "class 点:\n    let 横: float\n    fn 倍(let self, let 数: float) -> float:\n        let 積 = self.横 * 数\n        return 積\n\nfn 足す(let 甲: int) -> int:\n    mut 計 = 甲\n    for 項 in range(3):\n        計 += 項\n    return 計\n";
    let (ir, report) = module_ir_and_report(src);
    assert!(report.iter().all(|(_, o)| *o == super::FnOutcome::Native), "{report:?}");
    let ir = ir.expect("functions");
    let bad: Vec<&str> = ir.lines().filter(|l| !l.trim_start().starts_with(';') && !l.is_ascii()).collect();
    assert!(bad.is_empty(), "{bad:?}");
}

/// 関数の無いモジュールも、最上位の文があれば DLL を作る。空のモジュールは作らない。
#[test]
fn a_module_without_functions_gets_a_dll() {
    let (ir, _) = module_ir_and_report("enum E:\n    A\n    B = 4\n");
    assert!(ir.expect("a definition").contains("[1 x ptr] [ptr @$top0_tl]"));
    let (ir, _) = module_ir_and_report("trait T:\n    fn f(let self) -> int:\n        ...\n");
    let ir = ir.expect("a definition without values");
    assert!(!ir.contains("@_ar_tops") && ir.contains("@ar_module_body("), "{ir}");
    let (ir, _) = module_ir_and_report("let a = 1\n");
    assert!(ir.expect("a declaration").contains("[1 x ptr] [ptr @$top0_tl]"));
    let (ir, _) = module_ir_and_report("# nothing\n");
    assert!(ir.is_none());
}
