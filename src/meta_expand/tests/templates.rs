// meta_expand/tests/templates.rs — テンプレートの単相化。

use super::modules::*;
use super::*;

/// 展開後の文の中から、名前が `name` のクラス・関数宣言を探す（単相化のテスト用）。
pub(super) fn find_decl<'a>(out: &'a [Stmt], name: &str) -> Option<(usize, &'a Stmt)> {
    out.iter().enumerate().find(|(_, s)| match s {
        Stmt::ClassDef { name: n, .. } | Stmt::FnDef { name: n, .. } | Stmt::GenDef { name: n, .. } => n == name,
        _ => false,
    })
}

/// ⚠⚠ **テンプレートの具体化に出会った時点で実体を作る**（インライン単相化・参考P・タスク 2-8）。
/// 名前は `Box[int]`、型変数は具体型に置換され、**使う文の直前**に置かれる。
#[test]
fn a_template_class_is_instantiated_before_its_first_use() {
    let out = expand(concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "    mut items: list[T]\n",
        "\n",
        "let b = Box[int](1, [2])\n",
        "let c = Box[int](3, [4])\n",
    ))
    .expect("expand");
    let (at, decl) = find_decl(&out, "Box[int]").expect("`Box[int]` が作られていない");
    let Stmt::ClassDef { body, template_params, .. } = decl else { panic!("ClassDef を期待") };
    assert!(template_params.is_empty(), "具体化は型パラメータを持たない");
    let fields: Vec<(String, String)> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::Field { name, type_ann, .. } => Some((name.clone(), type_ann.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        fields,
        vec![("v".to_string(), "int".to_string()), ("items".to_string(), "list[int]".to_string())],
        "合成型の中の `T` も置換されること"
    );
    let first_use = out.iter().position(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "b")).unwrap();
    assert!(at < first_use, "使う文より前に置かれること");
    let count = out.iter().filter(|s| matches!(s, Stmt::ClassDef { name, .. } if name == "Box[int]")).count();
    assert_eq!(count, 1, "同じ型引数の具体化は 1 回だけ（メモ化）");
}

/// ⚠ テンプレート関数も同じ（`ident[str]("s")` → `fn ident[str](a: str) -> str`）。
#[test]
fn a_template_function_is_instantiated() {
    let out = expand(concat!(
        "fn ident[T](let a: T) -> T:\n",
        "    return a\n",
        "\n",
        "print(ident[str](\"s\"))\n",
    ))
    .expect("expand");
    let (_, decl) = find_decl(&out, "ident[str]").expect("`ident[str]` が作られていない");
    let Stmt::FnDef { params, return_type, .. } = decl else { panic!("FnDef を期待") };
    assert_eq!(params[0].type_ann.as_deref(), Some("str"));
    assert_eq!(return_type.as_deref(), Some("str"));
}

/// ⚠⚠ **テンプレートの宣言より前**に書いた具体化（関数の本体の中など）も作る（タスク 2-14）。
/// 宣言に出会った時点で作り、**宣言の直後**に置く。関数の本体が呼ばれるのはもっと後なので、
/// 実行時の意味は変わらない。以前は作らなかったので、その具体化の検査が丸ごと抜けていた。
#[test]
fn an_instantiation_written_before_the_template_is_made_after_it() {
    let out = expand(concat!(
        "fn early() -> int:\n",
        "    return Box[int](1).v\n",
        "\n",
        "class Box[T]:\n",
        "    mut v: T\n",
        "\n",
        "print(early())\n",
    ))
    .expect("expand");
    let (tmpl, _) = find_decl(&out, "Box").expect("テンプレート");
    let (inst, _) = find_decl(&out, "Box[int]").expect("宣言より前の具体化も作られること");
    assert!(tmpl < inst, "テンプレートの宣言の後ろに置かれること");
}

const NAMED_SRC: &str = concat!(
    "trait Named:\n",
    "    fn label(self) -> str:\n",
    "        ...\n",
    "\n",
    "class Cat(Named):\n",
    "    mut n: int\n",
    "    fn label(self) -> str:\n",
    "        return \"cat\"\n",
    "\n",
    "class Holder[T: Named]:\n",
    "    mut v: T\n",
    "\n",
);

/// ⚠⚠ 制約付きのテンプレートは、制約を満たすときに作る（タスク 2-14）。判定は実行時と同じ
/// （型引数がクラスで、基底にその trait がある）。
#[test]
fn a_constrained_template_is_instantiated_when_the_constraint_holds() {
    let out = expand(&format!("{NAMED_SRC}let ok = Holder[Cat](Cat(1))\n")).expect("expand");
    assert!(find_decl(&out, "Holder[Cat]").is_some(), "制約を満たす具体化は作る");
}

/// ⚠⚠ 制約違反・型引数の数違いは**展開時のエラー**（D36・タスク 2-16）。実行時の具体化を
/// 廃止したので、以前のように作らずに実行時の `TemplateError` へ任せる経路はもう無い。文面は実行時と同じ。
#[test]
fn a_constraint_violation_and_a_wrong_arity_are_expansion_errors() {
    let err = expand(&format!("{NAMED_SRC}let bad = Holder[int](1)\n")).expect_err("弾かれること");
    assert!(
        err.contains("TemplateError: type `int` does not satisfy trait `Named` (required for template parameter `T`)"),
        "実際のエラー: {err}"
    );
    let err = expand(&format!("{NAMED_SRC}let bad = Holder[Cat, int](1)\n")).expect_err("弾かれること");
    assert!(err.contains("TemplateError: expected 1 type argument(s), got 2"), "実際のエラー: {err}");
}

/// ⚠ まだ宣言されていないクラスを型引数にした制約付きの具体化（関数の本体の中など）は、
/// そのクラスの宣言に出会った時点で作る（タスク 2-16）。関数が呼ばれるのはもっと後。
#[test]
fn a_constrained_instantiation_waits_for_its_class() {
    let out = expand(concat!(
        "trait Named:\n",
        "    fn label(self) -> str:\n",
        "        ...\n",
        "\n",
        "class Holder[T: Named]:\n",
        "    mut v: T\n",
        "\n",
        "fn make() -> str:\n",
        "    return Holder[Dog](Dog(1)).v.label()\n",
        "\n",
        "class Dog(Named):\n",
        "    mut n: int\n",
        "    fn label(self) -> str:\n",
        "        return \"dog\"\n",
        "\n",
        "print(make())\n",
    ))
    .expect("expand");
    let (dog, _) = find_decl(&out, "Dog").expect("Dog");
    let (inst, _) = find_decl(&out, "Holder[Dog]").expect("クラスの宣言に出会ったら作る");
    assert!(dog < inst, "クラスの宣言の後ろに置く");
}

/// ⚠⚠ `reflect(Box[int])` で具体化のメタ情報を引ける（タスク 2-8）。フィールドの型は置換後のもの。
/// ⚠ 呼び出しの付かない `reflect(Box[int])` は以前、添字（`Box` の `int` 番目）として読まれていた。
#[test]
fn reflect_on_a_template_instantiation_sees_the_concrete_declaration() {
    let out = expand(concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "\n",
        "meta field_type_of(m) -> None:\n",
        "    let t = m.fields[0].type\n",
        "    quote code:\n",
        "        let copy: <! t !> = 0\n",
        "\n",
        "field_type_of(reflect(Box[int]))\n",
    ))
    .expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, Some(t), _, _) if n == "copy" && t == "int")),
        "`reflect(Box[int]).fields[0].type` が `int` になっていない"
    );
}

/// ⚠ 置換は**識別子単位**。`Tag` の中の `T` のような部分一致はしない。
#[test]
fn subst_type_replaces_whole_identifiers_inside_composite_types() {
    let m: std::collections::HashMap<String, String> =
        [("T".to_string(), "int".to_string()), ("K".to_string(), "str".to_string())].into_iter().collect();
    use crate::template_subst::subst_type;
    assert_eq!(subst_type("T", &m), "int");
    assert_eq!(subst_type("list[T]", &m), "list[int]");
    assert_eq!(subst_type("dict[K, T]", &m), "dict[str, int]");
    assert_eq!(subst_type("Option[Box[T]]", &m), "Option[Box[int]]");
    assert_eq!(subst_type("Tag", &m), "Tag");
    assert_eq!(subst_type("function[T]->T", &m), "function[int]->int");
}

/// ⚠⚠ **再帰的な具体化は終わらない**ので、深さの上限で止めて連鎖を見せる（タスク 2-9）。
/// `f[T]` が `f[Box[T]]` を呼ぶと型引数が伸び続ける。展開時の単相化は書かれた具体化を
/// すべて先に作るので、実行時の再帰が途中で止まる書き方でも終わらない。
/// 以前（2-8）は上限まで黙って作り続けて 2 秒以上かかった（実測）。
#[test]
fn a_recursive_template_instantiation_is_reported() {
    let err = expand(concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "\n",
        "fn depth[T](let x: T, let n: int) -> int:\n",
        "    if n == 0:\n",
        "        return 0\n",
        "    return 1 + depth[Box[T]](Box[T](x), n - 1)\n",
        "\n",
        "print(depth[int](1, 3))\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("template instantiation does not end")
            && err.contains("'depth[int]' → 'depth[Box[int]]' → 'depth[Box[Box[int]]]'"),
        "実際のエラー: {err}"
    );
}

/// ⚠ 自分自身を**同じ型引数で**使うテンプレート（型レベルの再帰）は止まる。
/// メモ化のフラグを置換の前に付けているので、`Node[int]` の中の `Node[int]` で潜り直さない。
#[test]
fn a_template_that_uses_itself_with_the_same_arguments_terminates() {
    let out = expand(concat!(
        "class Node[T]:\n",
        "    mut v: T\n",
        "    mut next: Option[Node[T]]\n",
        "\n",
        "    fn prepend(self, let x: T) -> Node[T]:\n",
        "        return Node[T](x, None)\n",
        "\n",
        "let n = Node[int](1, None)\n",
    ))
    .expect("expand");
    let count = out.iter().filter(|s| matches!(s, Stmt::ClassDef { name, .. } if name == "Node[int]")).count();
    assert_eq!(count, 1);
}

/// 展開してから型検査にかけ、エラーの文面（色付けを外したもの）を返す（タスク 2-8 段階 2）。
fn expand_and_check(src: &str) -> Vec<String> {
    let out = expand(src).expect("expand");
    let (errors, _, _) = crate::type_check::TypeChecker::check_program(&out);
    errors
        .iter()
        .map(|e| {
            let s = e.to_string();
            let mut m = String::new();
            let mut esc = false;
            for c in s.chars() {
                if esc {
                    esc = c != 'm';
                } else if c == '\x1b' {
                    esc = true;
                } else {
                    m.push(c);
                }
            }
            m
        })
        .collect()
}

/// ⚠⚠ **具体化した本体を型検査にかける**（2026-09-26 決定・タスク 2-8 段階 2）。
/// `Box[str]` の `self.v = 0` は誤り。以前は「`T` とは突き合わせない」として通していた。
#[test]
fn a_concrete_type_error_in_an_instantiated_body_is_reported() {
    let errs = expand_and_check(concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "    fn reset(mut self) -> None:\n",
        "        self.v = 0\n",
        "let a = Box[int](1)\n",
        "let b = Box[str](\"x\")\n",
    ));
    assert!(errs.iter().any(|m| m.contains("field 'v' of class 'Box[str]' is declared 'str' but got 'int'")), "出ていない: {errs:?}");
    assert!(!errs.iter().any(|m| m.contains("class 'Box[int]'")), "出てはいけない: {errs:?}");
}

/// ⚠ 同じ本体でも、型が合う具体化（`Box[int]`）だけなら通る。
#[test]
fn an_instantiation_where_the_body_fits_is_accepted() {
    let errs = expand_and_check(concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "    fn reset(mut self) -> None:\n",
        "        self.v = 0\n",
        "let a = Box[int](1)\n",
    ));
    assert!(errs.is_empty(), "偽陽性: {errs:?}");
}

/// ⚠⚠ **テンプレートクラスのメソッド呼び出しが丸ごと検査されていなかった**（フェーズ10 の発端）。
/// レシーバのクラスを引く所が `GenericInstance` を見ておらず、検査が飛ばされていた。
#[test]
fn method_calls_on_a_template_instance_are_checked() {
    let errs = expand_and_check(concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "    fn get(self) -> T:\n",
        "        return self.v\n",
        "    fn set(mut self, let x: T) -> None:\n",
        "        self.v = x\n",
        "    fn tag(mut self, let n: int) -> None:\n",
        "        print(n)\n",
        "mut b = Box[int](1)\n",
        "b.tag(\"wrong\")\n",
        "b.set(\"wrong\")\n",
        "let s: str = b.get()\n",
    ));
    assert!(errs.iter().any(|m| m.contains("argument 0 of 'Box[int].tag' expects 'int' but got 'str'")), "出ていない: {errs:?}");
    assert!(errs.iter().any(|m| m.contains("argument 0 of 'Box[int].set' expects 'int' but got 'str'")), "出ていない: {errs:?}");
    assert!(errs.iter().any(|m| m.contains("'s' is declared 'str' but initialized with 'int'")), "出ていない: {errs:?}");
}

/// ⚠⚠ `gen take[T]` の `T` がスコープに入らず誤って弾かれていた（フェーズ10 10-1・8.5 の退行）。
#[test]
fn a_template_gen_sees_its_type_parameters() {
    let errs = expand_and_check(concat!(
        "gen take[T](let xs: list[T], let n: int) -> T:\n",
        "    mut i = 0\n",
        "    while i < n:\n",
        "        yield xs[i]\n",
        "        i += 1\n",
        "for x in take[int]([1, 2], 2):\n",
        "    print(x)\n",
    ));
    assert!(errs.is_empty(), "偽陽性: {errs:?}");
}

/// ⚠ `mut items: list[T]` の自動 `__init__` が「`list[unknown]` に `list[T]`」と誤って弾かれていた。
/// 具体化では要素の型違いがちゃんと捕まる。
#[test]
fn a_list_field_of_a_type_parameter_is_accepted_and_checked() {
    let errs = expand_and_check(concat!(
        "class Tagged[T]:\n",
        "    mut v: T\n",
        "    mut items: list[T]\n",
        "let good = Tagged[int](1, [2])\n",
        "let bad = Tagged[int](1, [\"x\"])\n",
    ));
    assert!(errs.iter().any(|m| m.contains("expects 'list[int]' but got 'list[str]'")), "出ていない: {errs:?}");
    assert!(!errs.iter().any(|m| m.contains("list[unknown]")), "出てはいけない: {errs:?}");
}

/// ⚠ 型変数に関係しないエラーは、テンプレートの本体と各具体化の**全部で**見つかる。
/// 同じエラーを具体化の数＋1 回出さないよう、1 件にまとめる（タスク 2-8 段階 2）。
#[test]
fn the_same_error_is_not_repeated_for_every_instantiation() {
    let errs = expand_and_check(concat!(
        "class Labeled[T]:\n",
        "    mut v: T\n",
        "    fn label(self) -> str:\n",
        "        return 1\n",
        "let a = Labeled[int](1)\n",
        "let b = Labeled[str](\"x\")\n",
    ));
    let n = errs.iter().filter(|m| m.contains("declared to return 'str' but returns 'int'")).count();
    assert_eq!(n, 1, "重複している: {errs:?}");
}

/// ⚠⚠ 適合しているテンプレートの具体化を protocol 型に入れると「クラスのインスタンスではない」と
/// **誤って弾いていた**（タスク 2-14）。単相化した具体クラスで適合を見る。適合しないものは理由つきで弾く。
#[test]
fn a_template_instance_is_checked_against_a_protocol_structurally() {
    let src = |ret: &str| {
        format!(
            "protocol Sized:\n    fn size(self) -> int:\n        ...\n\nclass Box[T]:\n    mut v: T\n    fn size(self) -> {ret}:\n        return 1\n\nlet s: Sized = Box[int](1)\n"
        )
    };
    let ok = expand_and_check(&src("int"));
    assert!(ok.is_empty(), "偽陽性: {ok:?}");
    let bad = expand_and_check(&src("str"));
    assert!(
        bad.iter().any(|m| m.contains("type 'Box[int]' does not satisfy protocol 'Sized'")),
        "出ていない: {bad:?}"
    );
}

/// ⚠⚠ テンプレートの本体で `T` の値を具体型の枠へ入れる形（`let y: int = x`・`h(x)`・`return x`・
/// `self.set("x")`）は、`g[int]` / `Box[str]` しか使っていなければ正しい（タスク 2-15）。
/// 以前は期待型の側の `T` しか除外しておらず、値の側の `T` で偽のエラーになっていた。
/// 型引数が合わない具体化は、具体化の本体で捕まる。
#[test]
fn a_type_parameter_on_either_side_is_left_to_the_instantiations() {
    let src = |targ: &str, arg: &str| {
        format!(
            "fn h(let n: int) -> int:\n    return n\n\nfn g[T](let x: T) -> int:\n    let y: int = x\n    print(h(x))\n    return x\n\nclass Box[T]:\n    mut v: T\n    fn set(mut self, let x: T) -> None:\n        self.v = x\n    fn fill(mut self) -> None:\n        self.set(\"x\")\n\nprint(g[{targ}]({arg}))\nmut b = Box[{targ}]({arg})\nb.fill()\n"
        )
    };
    let ok = expand_and_check(&src("int", "1").replace("Box[int](1)", "Box[str](\"a\")"));
    assert!(ok.is_empty(), "偽陽性: {ok:?}");
    let bad = expand_and_check(&src("str", "\"a\"").replace("Box[str](\"a\")", "Box[int](1)"));
    assert!(bad.iter().any(|m| m.contains("'y' is declared 'int' but initialized with 'str'")), "{bad:?}");
    assert!(bad.iter().any(|m| m.contains("'g[str]' is declared to return 'int' but returns 'str'")), "{bad:?}");
    assert!(bad.iter().any(|m| m.contains("argument 0 of 'Box[int].set' expects 'int' but got 'str'")), "{bad:?}");
}

/// ⚠ 関数型の中の型変数も置換する（タスク 2-15）。`adder[int](1)` が `function[T]->T` のまま
/// 外へ出て、`f(2)` が「`T` を期待したのに `int`」という偽のエラーになっていた。
#[test]
fn a_function_type_returned_from_a_template_function_is_substituted() {
    let errs = expand_and_check(concat!(
        "fn adder[T](let base: T) -> function[T]->T:\n",
        "    fn add(let x: T) -> T:\n",
        "        return base + x\n",
        "    return add\n",
        "let f = adder[int](1)\n",
        "print(f(2))\n",
        "print(f(\"s\"))\n",
    ));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("argument 0 of 'f' expects 'int' but got 'str'"), "{errs:?}");
}

fn template_module_src() -> &'static str {
    concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "    fn set(mut self, let x: T) -> None:\n",
        "        self.v = x\n",
        "\n",
        "let inner = Box[str](\"own\")\n",
    )
}

pub(super) fn body_of<'a>(out: &'a [Stmt], i: usize) -> &'a [Stmt] {
    match &out[i] {
        Stmt::Import { body, .. } | Stmt::FromImport { body, .. } => body,
        _ => panic!("import を期待"),
    }
}

/// ⚠⚠ `import` したモジュールのテンプレートの具体化（`m.Box[int]` / `from m import Box`）は、
/// **その `import` 文の本体の末尾**に置く（タスク 2-15）。メインに置くと、クラスの本体が
/// モジュールの名前ではなくメインの名前を引いてしまう。以前は作らなかったので検査が丸ごと抜けていた。
#[test]
fn an_imported_template_is_instantiated_inside_the_module_body() {
    for (imp, main) in [
        (import_of(None), "let b = m.Box[int](1)\n"),
        (from_import_of(&["Box"]), "let b = Box[int](1)\n"),
    ] {
        let out = expand_with_module(template_module_src(), &[imp], main).expect("expand");
        assert!(find_decl(&out, "Box[int]").is_none(), "メインには置かない");
        let body = body_of(&out, 0);
        let (at, _) = find_decl(body, "Box[int]").expect("モジュールの本体に置く");
        assert_eq!(at, body.len() - 1, "本体の末尾に置く");
    }
}

/// ⚠ モジュール**自身の中の**具体化も、その本体の中で単相化する（タスク 2-15）。
/// 使う文より前に置く（メインのプログラムと同じ規則）。
#[test]
fn a_module_s_own_instantiation_is_placed_before_its_use() {
    let out = expand_with_module(template_module_src(), &[import_of(None)], "print(1)\n").expect("expand");
    let body = body_of(&out, 0);
    let (at, _) = find_decl(body, "Box[str]").expect("モジュールの中の具体化");
    let use_at = body.iter().position(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "inner")).unwrap();
    assert!(at < use_at, "使う文より前に置く");
}

/// ⚠⚠ `import` 先の具体化の型のエラーも出る（タスク 2-15）。具体化の本体で見つかったエラー（型引数を選んだ側の
/// エラー）と、テンプレートの本体のエラー（モジュール自身のエラー・known_bugs.md の #21 で import 側にも出す）の
/// 両方が出る。テンプレートの本体でも出るエラーは、具体化の分を落として 1 回だけ出す。
#[test]
fn a_type_error_in_an_imported_instantiation_is_reported() {
    let out = expand_with_module(
        concat!(
            "class Box[T]:\n",
            "    mut v: T\n",
            "    fn reset(mut self) -> None:\n",
            "        self.v = 0\n",
            "    fn label(self) -> str:\n",
            "        return 1\n",
        ),
        &[import_of(None)],
        "mut b = m.Box[str](\"x\")\nb.reset()\n",
    )
    .expect("expand");
    let (errors, _, _) = crate::type_check::TypeChecker::check_program(&out);
    let msgs: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
    assert!(msgs.iter().any(|m| m.contains("Box[str]") && m.contains("declared")), "出ていない: {msgs:?}");
    // テンプレートの本体のエラー（`label`）はモジュール自身のエラーとして 1 回だけ出す（具体化の同じエラーは落とす）。
    assert_eq!(msgs.iter().filter(|m| m.contains("label")).count(), 1, "1 回だけ出す: {msgs:?}");
}

/// ⚠⚠ **import したモジュールの本体のエラーは import した側のエラーとしても出る**（known_bugs.md の #21 ①）。
/// 何か所から import しても 1 回だけ。以前は捨てていたので、`str` の変数に `1` が入ったまま動いた。
#[test]
fn a_module_s_own_errors_are_reported_to_the_importer() {
    let out = expand_with_module(
        concat!(
            "let s: str = 1\n",
            "fn never_called() -> None:\n",
            "    print(missing_in_module)\n",
        ),
        &[import_of(None), from_import_of(&["s"])],
        "print(m.s)\n",
    )
    .expect("expand");
    let (errors, _, _) = crate::type_check::TypeChecker::check_program(&out);
    let msgs: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
    // 文面は名前を ANSI で色付けしている（`'s'` の引用符の間に制御文字が入る）ので、文言の部分で数える。
    assert_eq!(msgs.iter().filter(|m| m.contains("is declared")).count(), 1, "{msgs:?}");
    assert_eq!(msgs.iter().filter(|m| m.contains("missing_in_module")).count(), 1, "{msgs:?}");
}

/// ⚠⚠ **モジュールの本体から import した側の大域は見えない**（known_bugs.md の #21 ②）。以前は import した側の
/// 大域の上で検査していたので型検査は通り、実行時に `NameError` になっていた（モジュールの大域は別）。
/// 組み込みの名前（`len`）は見える。
#[test]
fn a_module_body_does_not_see_the_importer_s_globals() {
    let out = expand_with_module_after(
        "let MAIN_G = 1\n",
        concat!(
            "fn read_main() -> int:\n",
            "    return MAIN_G + len(\"ab\")\n",
        ),
        &[import_of(None)],
        "print(m.read_main())\n",
    )
    .expect("expand");
    let (errors, _, _) = crate::type_check::TypeChecker::check_program(&out);
    let msgs: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(msgs[0].contains("MAIN_G") && msgs[0].contains("not defined"), "{msgs:?}");
}

#[test]
fn split_instance_name_is_the_inverse_of_instance_name() {
    use crate::template_subst::{instance_name, split_instance_name};
    for args in [vec!["int"], vec!["Pair[int, str]", "int"], vec!["function[int, str]->int"]] {
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        let name = instance_name("Box", &args);
        assert_eq!(split_instance_name(&name), Some(("Box", args.clone())));
    }
    assert_eq!(split_instance_name("Box"), None);
}

/// ⚠⚠ **具体化どうしで node-id を共有しない**（設計書 §0.3・タスク 2-13）。
/// 型検査の注釈は node-id で引かれるので、共有すると後に検査した具体化の型が全部に効く
/// （`add_all[int]` の `a + b` が float の加算 `FBIN` にコンパイルされた・実測）。
#[test]
fn instantiations_get_their_own_node_ids() {
    let out = expand(concat!(
        "fn add_all[T](let a: T, let b: T) -> T:\n",
        "    return a + b\n",
        "\n",
        "print(add_all[int](1, 2))\n",
        "print(add_all[float](1.5, 2.5))\n",
    ))
    .expect("expand");
    let add_id = |name: &str| -> u32 {
        let (_, decl) = find_decl(&out, name).expect("宣言が無い");
        let Stmt::FnDef { body, .. } = decl else { panic!("FnDef を期待") };
        let Stmt::Return(Some(Expr::BinOp { node_id, .. }), _) = &body[0] else { panic!("return a + b を期待") };
        *node_id
    };
    let (t, i, f) = (add_id("add_all"), add_id("add_all[int]"), add_id("add_all[float]"));
    assert!(t != i && t != f && i != f, "node-id が衝突している: {t} {i} {f}");
}
