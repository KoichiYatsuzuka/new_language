// type_check_tests/annotations.rs — AST 型解決層（タスク #16・段階(a)）のパイプライン検証。
// パース→node-id 採番→型検査で注釈充填→取り出し、が end-to-end で動くことを確認する。

use crate::ast::{Expr, Stmt};
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::type_check::{Directive, InferredType, TypeChecker};

/// `let` の値式が `MustBe` のとき、その node_id を返す（テスト用の限定的ウォーカ）。
fn find_mustbe_node_id(stmts: &[Stmt]) -> Option<u32> {
    for s in stmts {
        if let Stmt::Let(_, _, Expr::MustBe { node_id, .. }, _) = s {
            return Some(*node_id);
        }
    }
    None
}

#[test]
fn mustbe_node_id_is_assigned_by_parser() {
    let src = "let x: Any = 5\nlet y = x mustbe int\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = find_mustbe_node_id(&stmts).expect("MustBe node not found");
    // パーサが per-module で 1 始まり採番する。0（未採番）でないこと。
    assert_ne!(node_id, 0, "parser must assign a non-zero node_id to MustBe");
}

#[test]
fn mustbe_annotation_recorded_resolved_and_directive() {
    let src = "let x: Any = 5\nlet y = x mustbe int\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = find_mustbe_node_id(&stmts).expect("MustBe node not found");

    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);

    // ① 解決型テーブル: mustbe は確定後の型（int）を焼く。
    let tid = ann
        .resolved(node_id)
        .expect("resolved type must be recorded for the MustBe node");
    assert_eq!(
        ann.type_of(tid),
        Some(&InferredType::Int),
        "MustBe should resolve to int"
    );

    // 型インターン表に少なくとも int が登録されている。
    assert!(ann.intern_len() >= 1, "type intern table should contain int");

    // ② 検査指示テーブル: mustbe は実行時に対象型で動的検査 → CheckBefore(int)。
    match ann.directive(node_id) {
        Directive::CheckBefore(t) => {
            assert_eq!(
                ann.type_of(t),
                Some(&InferredType::Int),
                "CheckBefore should carry the int type id"
            );
        }
        other => panic!("expected CheckBefore directive, got {other:?}"),
    }
}

/// `let` の値式が `BinOp` のとき、その node_id を返す。
fn find_binop_node_id(stmts: &[Stmt]) -> Option<u32> {
    for s in stmts {
        if let Stmt::Let(_, _, Expr::BinOp { node_id, .. }, _) = s {
            return Some(*node_id);
        }
    }
    None
}

#[test]
fn binop_result_type_recorded() {
    // int + int → 結果型 int を解決型テーブルへ焼く。
    let src = "let a = 1\nlet b = 2\nlet c = a + b\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = find_binop_node_id(&stmts).expect("BinOp node not found");
    assert_ne!(node_id, 0);
    let (errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let tid = ann.resolved(node_id).expect("binop result type recorded");
    assert_eq!(ann.type_of(tid), Some(&InferredType::Int));
    // 二項演算に検査指示は付かない。
    assert_eq!(ann.directive(node_id), Directive::None);
}

#[test]
fn binop_float_result_type_recorded() {
    let src = "let a = 1.0\nlet b = 2\nlet c = a + b\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = find_binop_node_id(&stmts).expect("BinOp node not found");
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    let tid = ann.resolved(node_id).expect("binop result type recorded");
    // int + float → float（昇格）。
    assert_eq!(ann.type_of(tid), Some(&InferredType::Float));
}

/// `let`/`return` の値式が `Attr` の node_id を（関数本体へ再帰して）返す。
fn find_attr_node_id(stmts: &[Stmt]) -> Option<u32> {
    for s in stmts {
        match s {
            Stmt::Let(_, _, Expr::Attr { node_id, .. }, _)
            | Stmt::Return(Some(Expr::Attr { node_id, .. }), _) => return Some(*node_id),
            Stmt::FnDef { body, .. } => {
                if let Some(id) = find_attr_node_id(body) {
                    return Some(id);
                }
            }
            _ => {}
        }
    }
    None
}

#[test]
fn attr_field_type_recorded() {
    // p.x（int フィールド・p は NamedInstance("P")）→ 結果型 int を焼く。
    let src = concat!(
        "class P:\n",
        "    public:\n",
        "    mut x: int\n",
        "    fn __init__(mut self) -> None:\n",
        "        self.x = 5\n",
        "fn read(p: P) -> int:\n",
        "    let y = p.x\n",
        "    return y\n",
    );
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = find_attr_node_id(&stmts).expect("Attr node not found");
    assert_ne!(node_id, 0);
    let (errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let tid = ann.resolved(node_id).expect("attr field type recorded");
    assert_eq!(ann.type_of(tid), Some(&InferredType::Int));
}

#[test]
fn subscript_element_type_recorded() {
    let src = "let lst = [10, 20, 30]\nlet y = lst[0]\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = match &stmts[1] {
        Stmt::Let(_, _, Expr::Subscript { node_id, .. }, _) => *node_id,
        other => panic!("expected Subscript, got {other:?}"),
    };
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    let tid = ann.resolved(node_id).expect("subscript element type recorded");
    assert_eq!(ann.type_of(tid), Some(&InferredType::Int));
}

#[test]
fn istype_records_bool() {
    let src = "let x: Any = 5\nlet y = x is int\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = match &stmts[1] {
        Stmt::Let(_, _, Expr::IsType { node_id, .. }, _) => *node_id,
        other => panic!("expected IsType, got {other:?}"),
    };
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    let tid = ann.resolved(node_id).expect("istype bool recorded");
    assert_eq!(ann.type_of(tid), Some(&InferredType::Bool));
    // `is` 自体は検査なので CheckBefore は付かない。
    assert_eq!(ann.directive(node_id), Directive::None);
}

#[test]
fn cast_records_target_type_and_check_directive() {
    let src = "let x: Any = 5\nlet y = x => int\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = match &stmts[1] {
        Stmt::Let(_, _, Expr::Cast { node_id, .. }, _) => *node_id,
        other => panic!("expected Cast, got {other:?}"),
    };
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    let tid = ann.resolved(node_id).expect("cast target type recorded");
    assert_eq!(ann.type_of(tid), Some(&InferredType::Int));
    match ann.directive(node_id) {
        Directive::CheckBefore(t) => assert_eq!(ann.type_of(t), Some(&InferredType::Int)),
        other => panic!("expected CheckBefore, got {other:?}"),
    }
}

#[test]
fn call_result_type_recorded() {
    let src = "fn f(x: int) -> int:\n    return x\nlet y = f(5)\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    // stmts[1] = let y = f(5)
    let node_id = match &stmts[1] {
        Stmt::Let(_, _, Expr::Call { node_id, .. }, _) => *node_id,
        other => panic!("expected Call, got {other:?}"),
    };
    assert_ne!(node_id, 0);
    let (errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let tid = ann.resolved(node_id).expect("call result type recorded");
    assert_eq!(ann.type_of(tid), Some(&InferredType::Int));
}

#[test]
fn call_info_records_callee_and_arg_types() {
    let src = "fn f(a: int, b: int) -> int:\n    return a + b\nlet y = f(3, 4)\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = match &stmts[1] {
        Stmt::Let(_, _, Expr::Call { node_id, .. }, _) => *node_id,
        other => panic!("expected Call, got {other:?}"),
    };
    let (errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let info = ann.call_info(node_id).expect("CallInfo recorded");
    // 呼び先シンボル参照 = "f"
    assert_eq!(info.callee.as_deref(), Some("f"));
    // 引数 2つ・ともに int
    assert_eq!(info.args.len(), 2);
    for a in &info.args {
        assert_eq!(ann.type_of(a.ty), Some(&InferredType::Int));
        assert_eq!(a.directive, Directive::None);
    }
}

/// 関数本体へ再帰して最初の `let ... = Call(...)` の node_id を返す。
fn find_call_node_id(stmts: &[Stmt]) -> Option<u32> {
    for s in stmts {
        match s {
            Stmt::Let(_, _, Expr::Call { node_id, .. }, _)
            | Stmt::Return(Some(Expr::Call { node_id, .. }), _) => return Some(*node_id),
            Stmt::FnDef { body, .. } => {
                if let Some(id) = find_call_node_id(body) {
                    return Some(id);
                }
            }
            _ => {}
        }
    }
    None
}

#[test]
fn call_arg_dynamic_gets_check_before_directive() {
    // f(a: int) を Any 引数 x で呼ぶ → 引数0に CheckBefore(int)（境界検査）。
    let src = concat!(
        "fn f(a: int) -> int:\n",
        "    return a\n",
        "fn g(x: Any) -> int:\n",
        "    let y = f(x)\n",
        "    return y\n",
    );
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = find_call_node_id(&stmts).expect("Call node not found");
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    let info = ann.call_info(node_id).expect("CallInfo recorded");
    assert_eq!(info.callee.as_deref(), Some("f"));
    assert_eq!(info.args.len(), 1);
    match &info.args[0].directive {
        Directive::CheckBefore(t) => {
            assert_eq!(ann.type_of(*t), Some(&InferredType::Int));
        }
        other => panic!("expected CheckBefore(int), got {other:?}"),
    }
}

#[test]
fn method_call_arg_dynamic_gets_check_directive() {
    // c.m(x): m(self, a: int) を Any 引数で呼ぶ → 引数0（self を除いた対応）に CheckBefore(int)。
    let src = concat!(
        "class C:\n",
        "    public:\n",
        "    fn m(self, a: int) -> int:\n",
        "        return a\n",
        "fn g(c: C, x: Any) -> int:\n",
        "    let y = c.m(x)\n",
        "    return y\n",
    );
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = find_call_node_id(&stmts).expect("Call node not found");
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    let info = ann.call_info(node_id).expect("CallInfo recorded");
    assert_eq!(info.callee.as_deref(), Some("m"));
    assert_eq!(info.args.len(), 1);
    match &info.args[0].directive {
        Directive::CheckBefore(t) => assert_eq!(ann.type_of(*t), Some(&InferredType::Int)),
        other => panic!("expected CheckBefore(int) for method arg, got {other:?}"),
    }
}

#[test]
fn call_arg_static_has_no_check_directive() {
    // 静的に int を渡す → 検査不要（None）。
    let src = "fn f(a: int) -> int:\n    return a\nlet y = f(5)\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let node_id = match &stmts[1] {
        Stmt::Let(_, _, Expr::Call { node_id, .. }, _) => *node_id,
        other => panic!("expected Call, got {other:?}"),
    };
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    let info = ann.call_info(node_id).expect("CallInfo recorded");
    assert_eq!(info.args[0].directive, Directive::None);
}

#[test]
fn unannotated_node_has_no_directive() {
    // node_id 0（未採番）や注釈のない node は None 相当。
    let src = "let x: Any = 5\nlet y = x mustbe int\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    // 存在しない node_id は None ディレクティブ。
    assert_eq!(ann.directive(9_999_999), Directive::None);
    assert!(ann.resolved(9_999_999).is_none());
}

/// `py_list` / `py_dict` の添字と、それを回す `for` の式には、読んだ要素を照合する型が載る（pandas_import_plan.md の 2-12）。
/// Arrow の list には載せない（実行時の照合も無い・バイトコードを変えない）。
#[test]
fn python_reads_are_annotated_only_for_python_collections() {
    fn last_two(stmts: &[Stmt]) -> (u32, u32) {
        // 最後から 2 つの文: `let v = <添字>` と `for x in <式>:`
        let n = stmts.len();
        let (Stmt::Let(_, _, Expr::Subscript { node_id: sub, .. }, _) | Stmt::Mut(_, _, Expr::Subscript { node_id: sub, .. }, _)) =
            &stmts[n - 2]
        else {
            panic!("no subscript")
        };
        let Stmt::For { iter, .. } = &stmts[n - 1] else { panic!("no for") };
        (*sub, iter.node_id().expect("the iterable has a node id"))
    }
    let check = |src: &str| {
        let tokens = Lexer::new(src, "").tokenize();
        let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
        let (sub, it) = last_two(&stmts);
        let (_errors, _warnings, ann) = TypeChecker::check_program(&stmts);
        (ann.py_read(sub).cloned(), ann.py_iter(it).cloned())
    };
    let (read, iter) = check("mut xs = [1] => py_list[py_list[int]]\nmut v = xs[0]\nfor x in xs:\n    pass\n");
    // 中の `py_list` は外側の種類だけ見る（要素は読むときに照合する）
    assert_eq!(read.map(|t| t.to_string()).as_deref(), Some("py_list"));
    assert_eq!(iter.map(|t| t.to_string()).as_deref(), Some("py_list"));
    let (read, iter) = check("mut d = {\"a\": 1} => py_dict[str, int]\nlet v = d[\"a\"]\nfor k in d:\n    pass\n");
    assert_eq!(read, Some(InferredType::Int));
    assert_eq!(iter, Some(InferredType::Str));
    let (read, iter) = check("let xs = [1, 2]\nlet v = xs[0]\nfor x in xs:\n    pass\n");
    assert_eq!((read, iter), (None, None));
}

/// 2-4 の ②: 型検査が、作る `list` の配列の種類をリテラル・内包のノードに書くこと（`ElemKindCell`）。
/// 最上位の `let` / `mut` の右辺のリテラルの種類を順に返す（内包は `ForExpr` の種類）。
fn list_kinds(src: &str) -> Vec<crate::ast::ListElemKind> {
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _warnings, _ann) = TypeChecker::check_program(&stmts);
    assert!(errors.is_empty(), "{errors:?}");
    stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) => Some(e),
            _ => None,
        })
        .filter_map(|e| match e {
            Expr::List(_, k) | Expr::Dict(_, k) => Some(k.get()),
            Expr::ForExpr { elem_kind, .. } => Some(elem_kind.get()),
            _ => None,
        })
        .collect()
}

#[test]
fn list_literal_kinds_follow_the_static_element_type() {
    use crate::ast::ListElemKind::{F64, I64, Val};
    let src = "let a = [1.0, 2.0]\nlet b = [1, 2]\nlet c = [1, 2.0]\nlet d = [\"s\"]\nlet e = [True]\n";
    assert_eq!(list_kinds(src), vec![F64, I64, Val, Val, Val]);
}

#[test]
fn empty_list_kind_comes_from_the_declared_type() {
    use crate::ast::ListElemKind::{F64, I64, Val};
    let src = "mut a: list[float] = []\nmut b: list[int] = []\nmut c: list[str] = []\nmut d = []\n";
    assert_eq!(list_kinds(src), vec![F64, I64, Val, Val]);
}

#[test]
fn declared_type_overrides_the_literal_kind() {
    use crate::ast::ListElemKind::{F64, Val};
    // `list[Any]` / Union の宣言は `Value` の配列（D-16）・内包は要素の式の型
    let src = "let a: list[Any] = [1.0]\nlet b: list[Union[float, None]] = [1.0]\nlet xs: list[float] = [1.0]\nlet c = [x * 2.0 for x in xs]\n";
    assert_eq!(list_kinds(src), vec![Val, Val, F64, F64]);
}

#[test]
fn class_element_lists_hold_addresses() {
    use crate::ast::ListElemKind::{Obj, Val};
    // 3-1 の ⅲ: 要素の型がクラス（trait も）の `list` と `dict` の値はポインタの配列。`list[Any]` は `Value` の配列
    let src = "class P:\n    let x: int\nlet a = [P(1)]\nmut b: list[P] = []\nlet c: list[Any] = [P(2)]\nlet d = {\"k\": P(3)}\n";
    assert_eq!(list_kinds(src), vec![Obj, Obj, Val, Obj]);
}

#[test]
fn dict_value_kinds_follow_the_static_value_type() {
    use crate::ast::ListElemKind::{F64, I64, Val};
    // 2-4 の ③: `dict` の値の配列（リテラルは自分の型・空の `{}` と広い宣言は受ける所の型）
    let src = "let a = {\"k\": 1.0}\nmut b: dict[str, int] = {}\nlet c: dict[str, Any] = {\"k\": 1.0}\nlet d = {\"k\": \"s\"}\n";
    assert_eq!(list_kinds(src), vec![F64, I64, Val, Val]);
}
/// 2-9: 親の型を期待する所へ入れる `new_type` の値の式に、祖先までの段数（`as_base_steps`）が付くこと。
/// 根の組み込みの型は 0、連鎖の途中の `new_type` と根のクラスは段数。最上位の `let` の右辺の段数を順に返す（フラグが無ければ `None`）。
fn as_base_steps_of(src: &str) -> Vec<Option<u8>> {
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    assert!(errors.is_empty(), "{errors:?}");
    stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::Let(_, _, e, _) => Some(e.node_id().and_then(|id| ann.as_base_steps(id))),
            _ => None,
        })
        .collect()
}

#[test]
fn new_type_value_steps_to_the_expected_parent() {
    let src = "new_type Meter: float\nnew_type Km: Meter\nclass V:\n    let x: float\nnew_type P: V\nnew_type Q: P\n\
               let m = Meter(1.0)\nlet k = Km(2.0)\nlet p = Q(1.0)\n\
               let a: float = m\nlet b: float = k\nlet c: Meter = k\nlet d: V = p\nlet e: P = p\nlet f = m\nlet g: Meter = m\n";
    assert_eq!(
        as_base_steps_of(src),
        vec![None, None, None, Some(0), Some(0), Some(1), Some(2), Some(1), None, None]
    );
}

#[test]
fn new_type_value_is_not_passed_to_a_mut_parameter() {
    let src = "new_type Meter: float\nfn grow(mut x: float) -> None:\n    x += 1.0\nmut m = Meter(1.0)\ngrow(m)\n";
    let tokens = Lexer::new(src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _warnings, ann) = TypeChecker::check_program(&stmts);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(!ann.has_as_base(), "a mut parameter must not receive the value part");
}

/// エラーの文面に、改行をまたいで書いた文字列の字下げが残らないこと（open_bugs.md の #29・2026-12-23）。
#[test]
fn messages_keep_no_indentation_of_the_source() {
    let sources = [
        "class Node:\n    let v: int\n    let next: Node\n",
        "class C:\n    mut n: int\n    fn f(self) -> int:\n        ...\n",
        "fn f(let p: Ptr[str]) -> None:\n    pass\n",
    ];
    let mut messages: Vec<String> = sources.iter().flat_map(|s| super::check(s)).map(|e| e.to_string()).collect();
    assert_eq!(messages.len(), sources.len(), "{messages:?}");
    let ambiguous = "trait A:\n    fn f(self) -> int:\n        return 1\ntrait B:\n    fn f(self) -> int:\n        return 2\nclass C(A, B):\n    mut n: int\n";
    messages.push(Parser::new(Lexer::new(ambiguous, "").tokenize(), None).parse_program().expect_err("ambiguous").to_string());
    for m in messages {
        assert!(!m.contains("  "), "{m:?}");
    }
}

/// 登録するときの名前（`__entry__.Tag`・open_bugs.md の #101）は、検査の後の表では書いた名前になる。
#[test]
fn entry_types_are_annotated_under_their_written_names() {
    use crate::type_check::annotations::{AstAnnotations, CallInfo};
    let mut a = AstAnnotations::default();
    let types = ["__entry__.Tag", "Option[__entry__.Tag]", "function[__entry__.Tag, int]->list[__entry__.Tag]", "dict[str, core.Box[__entry__.Tag]]"];
    for (i, t) in types.iter().enumerate() {
        a.set_resolved(i as u32 + 1, InferredType::from_ann(t).expect("a type"));
    }
    a.set_call(9, CallInfo { callee: Some("__entry__.Tag".to_string()), args: Vec::new() });
    let a = a.with_written_entry_names();
    for (i, t) in types.iter().enumerate() {
        let written = InferredType::from_ann(&t.replace("__entry__.", "")).expect("a type");
        assert_eq!(a.resolved_type(i as u32 + 1), Some(&written), "{t}");
    }
    assert_eq!(a.call_info(9).and_then(|c| c.callee.as_deref()), Some("Tag"));
}
