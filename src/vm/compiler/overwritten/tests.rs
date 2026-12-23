use crate::ast::Stmt;
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::vm::chunk::{OverwrittenArgs, PlaceRoot};

const CLASSES: &str = "class Node:\n    mut v: int\n    mut next: Option[Node]\n\nclass Rev:\n    mut next: Option[Rev]\n    mut v: int\n\n\
                       class Line:\n    mut head: Option[Node]\n    mut other: Option[Node]\n\nclass Holder:\n    mut line: Line\n\n\
                       mut g: Option[Node] = None\nmut g_rev: Option[Rev] = None\nmut g_line = Line(None, None)\n\nfn note() -> int:\n    return 1\n\n";

/// 関数 `f`（仮引数 `params`・本体 `body`）の Chunk が控えた引数。
fn noted(params: &str, body: &str) -> Vec<OverwrittenArgs> {
    let body: String = body.lines().map(|l| format!("    {l}\n")).collect();
    let src = format!("{CLASSES}fn f({params}) -> None:\n{body}");
    let mut stmts = Parser::new(Lexer::new(&src, "").tokenize(), None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (params, body) = stmts
        .iter()
        .find_map(|s| match s {
            Stmt::FnDef { name, params, body, .. } if name == "f" => Some((params, body)),
            _ => None,
        })
        .expect("f is defined");
    let chunk = super::super::compile_fn(params, body, std::rc::Rc::new(annotations), &[], &[]).expect("f is compiled");
    chunk.overwritten_args.into_values().collect()
}

/// `(引数の bit, ほかのコードから届くか, フィールドの列)`。
fn marks(params: &str, body: &str) -> Vec<(u32, bool, Option<Vec<String>>)> {
    noted(params, body).into_iter().map(|o| (o.mask, o.reachable, o.field.map(|f| f.path))).collect()
}

#[test]
fn a_variable_is_noted() {
    assert_eq!(marks("n: int", "mut h: Option[Node] = None\nh = Node(n, h)"), [(0b10, false, None)]);
    // 大域の変数は、後ろの引数が名前とリテラルだけのとき（呼んだ関数が変数を書き換えうる）
    assert_eq!(marks("n: int", "g = Node(note(), g)"), [(0b10, true, None)]);
    assert_eq!(marks("n: int", "g_rev = Rev(g_rev, n)"), [(0b01, true, None)]);
    assert_eq!(marks("n: int", "g_rev = Rev(g_rev, note())"), []);
    // 別の変数へ
    assert_eq!(marks("n: int", "mut h: Option[Node] = None\nmut x: Option[Node] = None\nx = Node(n, h)"), []);
}

#[test]
fn a_field_is_noted_with_its_place() {
    let field = |mask: u32, path: &[&str]| vec![(mask, true, Some(path.iter().map(|s| s.to_string()).collect::<Vec<_>>()))];
    assert_eq!(marks("mut s: Line", "s.head = Node(1, s.head)"), field(0b10, &["head"]));
    assert_eq!(marks("mut h: Holder", "h.line.head = Node(1, h.line.head)"), field(0b10, &["line", "head"]));
    assert_eq!(marks("n: int", "g_line.head = Node(n, g_line.head)"), field(0b10, &["head"]));
    // 別のフィールド・別のレシーバ
    assert_eq!(marks("mut s: Line", "s.head = Node(1, s.other)"), []);
    assert_eq!(marks("mut s: Line, mut t: Line", "s.head = Node(1, t.head)"), []);
}

#[test]
fn the_root_of_a_field_is_where_the_variable_lives() {
    let root = |params: &str, body: &str| noted(params, body).pop().and_then(|o| o.field).expect("a field").root;
    assert!(matches!(root("mut s: Line", "s.head = Node(1, s.head)"), PlaceRoot::Local(0)));
    assert!(matches!(root("n: int", "g_line.head = Node(n, g_line.head)"), PlaceRoot::Global(n) if n == "g_line"));
    // 入れ子の関数が書く変数はセルにある
    let captured = "mut s = Line(None, None)\nfn put() -> None:\n    s.head = None\ns.head = Node(1, s.head)\nput()";
    assert!(matches!(root("n: int", captured), PlaceRoot::Cell(_)));
}
