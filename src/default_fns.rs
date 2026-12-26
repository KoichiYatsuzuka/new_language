// default_fns.rs — 仮引数の既定値のうち制御構文を含む式（内包表記）を、引数の無い関数に出す（full_compile_plan.md 6-4）。
//
//   fn f(let xs: list[int] = [i * 2 for i in range(3)]) -> int: ..
//     →
//   fn f$default0() -> list[int]: return [i * 2 for i in range(3)]
//   fn f(let xs: list[int] = f$default0()) -> int: ..
//
// 既定値は、引数を省いた呼び出しのたびに木の評価器（`Interpreter::eval`）で評価する。木の評価器は制御構文を走らせないので、内包表記の既定値は
// 引数を省くと `VmForceError` だった。関数の呼び出しにすれば、VM でも機械語でも、ほかの関数と同じ経路で走る。
//
// - 型検査の後・名前の解決の前に 1 回だけ書き直す（`interpreter::resolver::resolve_program`）。import したモジュールの本体も、`.arc` を作るときの
//   同じモジュールと同じ順・同じ名前で書き直す（番号はモジュールごとに 0 から）。
// - 関数は、それを使う `fn` / `gen` のすぐ前に置く（間に文を挟まないので、続けて書いた定義の組は変わらない）。メソッドのものはクラスのすぐ前に置く。
//   既定値の式が読む外側のローカルは、置いた関数が捕まえる（元の既定値と同じ見え方）。
// - 具体化していないテンプレートの定義は走らないので、そのままにする。

use crate::ast::{Accessibility, Expr, Param, Resolution, Stmt};
use crate::ast_rewrite::{self, Rewriter};
use crate::expr_walk::SubPart;

/// `stmts`（モジュールの最上位の文）の中の、制御構文を含む既定値を全部書き直す。
pub(crate) fn hoist(stmts: &mut Vec<Stmt>) {
    ast_rewrite::in_stmts(&mut Hoist::default(), stmts);
}

/// 既定値を出した関数の名前か。`$` は利用者の名前に使えない。
pub(crate) fn is_hoisted(name: &str) -> bool {
    name.contains("$default")
}

#[derive(Default)]
struct Hoist {
    /// 歩いているブロックごとの、次に文の前へ置く関数
    pending: Vec<Vec<Stmt>>,
    /// 歩いている型の定義: 名前と、具体化していないテンプレートか
    types: Vec<(String, bool)>,
    /// 次の番号
    next: usize,
    /// クラスの本体のテンプレートのメソッドの具体化（`conv[int]`）か、そのために置いた関数の中なら、その中での次の番号
    instance: Option<usize>,
}

impl Rewriter for Hoist {
    fn block_in(&mut self) {
        self.pending.push(Vec::new());
    }

    /// クラスの本体には文を置けないので、残りは外のブロックに渡す（クラスの前に置く）。
    fn block_out(&mut self) {
        let left = self.pending.pop().expect("paired with block_in");
        if let Some(outer) = self.pending.last_mut() {
            outer.extend(left);
        }
    }

    fn before_stmt(&mut self, rest: &[Stmt]) {
        // 最上位の文（深さ 1）と、クラスの本体の直下（深さ 2）。クラスは最上位にしか無い
        use crate::nested_templates::{is_instance_helper, method_instance_name};
        let instance = match (self.types.len(), self.pending.len()) {
            (0, 1) => is_instance_helper(&rest[0]),
            (1, 2) => method_instance_name(&rest[0]).is_some(),
            _ => return,
        };
        self.instance = instance.then_some(0);
    }

    fn enter_type(&mut self, def: &Stmt) {
        let entry = match def {
            Stmt::ClassDef { name, template_params, .. } | Stmt::TraitDef { name, template_params, .. } => (name.clone(), !template_params.is_empty()),
            // protocol のメソッドは宣言だけで、走らない
            _ => (String::new(), true),
        };
        self.types.push(entry);
    }

    fn leave_type(&mut self) {
        self.types.pop();
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        match stmt {
            Stmt::FnDef { name, template_params, params, .. } | Stmt::GenDef { name, template_params, params, .. }
                if template_params.is_empty() && self.types.iter().all(|(_, template)| !template) =>
            {
                for p in params.iter_mut() {
                    self.param(name, p);
                }
            }
            Stmt::Import { lang, body, .. } | Stmt::FromImport { lang, body, .. } if crate::module_path::is_arrow_source_lang(lang) => hoist(body),
            _ => {}
        }
    }

    fn before(&mut self) -> Vec<Stmt> {
        self.pending.last_mut().map(std::mem::take).unwrap_or_default()
    }
}

impl Hoist {
    /// 関数 `owner` の仮引数 `p` の既定値が制御構文を含めば、関数に出して、その呼び出しに置き換える。
    fn param(&mut self, owner: &str, p: &mut Param) {
        let Some(default) = &mut p.default else { return };
        if !has_control_flow(default) {
            return;
        }
        // 具体化の名前（`Box[int]`）の `[` などは、機械語の記号に使えない
        let plain = |s: &str| s.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect::<String>();
        let class = self.types.last().map_or(String::new(), |(name, _)| format!("{}$", plain(name)));
        // 具体化は取り込む側も足すので、ほかの既定値の番号を変えないように別に数え、見分けられる名前にする
        // （`nested_templates::is_instance_helper`）
        let name = match &mut self.instance {
            Some(n) => {
                *n += 1;
                format!("{class}$default{}${owner}", *n - 1)
            }
            None => {
                self.next += 1;
                format!("{class}{}$default{}", plain(owner), self.next - 1)
            }
        };
        let span = crate::toplevel_code::leading_span(default).unwrap_or_else(crate::token::Span::unknown);
        let call = Expr::Call {
            func: Box::new(Expr::Ident { name: name.clone(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: span.clone() }),
            args: Vec::new(),
            span: span.clone(),
            cache: Default::default(),
            node_id: 0, // 型検査の後に作った式（注釈の対象外）
        };
        let value = std::mem::replace(default, call);
        let def = Stmt::FnDef {
            name,
            template_params: Vec::new(),
            params: Vec::new(),
            return_type: Some(return_type(p.type_ann.as_deref())),
            body: vec![Stmt::Return(Some(value), span)],
            is_abstract: false,
            is_static: false,
            is_class_method: false,
            decorators: Vec::new(),
            access: Accessibility::default(),
            src: None,
            dep: None,
        };
        self.pending.last_mut().expect("a definition is in a block").push(def);
    }
}

/// 仮引数の型の注釈 `ann` に合う戻り値の型。`Self` はクラスの外で書けないので `Any`（値は仮引数に入れるときに今までどおり確かめる）。
fn return_type(ann: Option<&str>) -> String {
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    match ann {
        Some(a) if !a.split(|c| !is_name(c)).any(|word| word == "Self") => a.to_string(),
        _ => "Any".to_string(),
    }
}

/// 式 `e` のどこかに制御構文の式（内包表記・`if` 式など）があるか。
pub(crate) fn has_control_flow(e: &Expr) -> bool {
    if matches!(e, Expr::Block { .. } | Expr::IfExpr { .. } | Expr::ForExpr { .. } | Expr::WhileExpr { .. } | Expr::MatchExpr { .. }) {
        return true;
    }
    let mut found = false;
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => found |= has_control_flow(x),
        // 制御構文の式だけが持つ（上で真になっている）
        SubPart::Body(_) | SubPart::ForTarget(_) => {}
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hoisted(source: &str) -> Vec<Stmt> {
        let tokens = crate::lexer::Lexer::new(source, "t.ar").tokenize();
        let mut stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse");
        hoist(&mut stmts);
        stmts
    }

    fn names(stmts: &[Stmt]) -> Vec<&str> {
        stmts
            .iter()
            .filter_map(|s| match s {
                Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } | Stmt::ClassDef { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_comprehension_default_becomes_a_function_before_its_user() {
        let source = "\
fn a(let n: int = 1, let xs: list[int] = [i for i in range(3)]) -> int:
    fn inner(let ys: list[int] = [n for i in range(2)]) -> int:
        return len(ys)
    return inner()
class C:
    let k: int
    fn m(let self, let ys: list[int] = [i for i in range(3)]) -> int:
        return len(ys)
gen g(let xs: list[int] = [1]) -> int:
    yield 1
";
        let stmts = hoisted(source);
        assert_eq!(names(&stmts), ["a$default1", "a", "C$m$default2", "C", "g"]);
        let Stmt::FnDef { body, params, .. } = &stmts[1] else { panic!("fn a") };
        assert_eq!(names(body), ["inner$default0", "inner"]);
        assert!(matches!(params[0].default, Some(Expr::Int(1))));
        assert!(matches!(params[1].default, Some(Expr::Call { .. })));
    }

    /// テンプレートのメソッドの具体化は取り込む側も足すので、具体化の数でほかの関数の番号が変わってはならない（open_bugs.md #36）。
    #[test]
    #[cfg(feature = "native")]
    fn method_instances_do_not_change_other_numbers() {
        let class = "\
class C:
    let k: int
    fn conv[T](self, let x: T, let xs: list[int] = [i for i in range(3)]) -> int:
        return len(xs)
    fn after(self, let xs: list[int] = [i for i in range(4)]) -> int:
        fn inner(let ys: list[int] = [i for i in range(5)]) -> int:
            return len(ys)
        return inner()
fn last(let xs: list[int] = [i for i in range(6)]) -> int:
    return len(xs)
";
        let all = |uses: &str| {
            let source = format!("{class}{uses}");
            let (stmts, ..) = crate::partial_compiler::standalone::analyze(&source, "t.ar", None, None, None).expect("no error");
            names(&stmts).into_iter().map(str::to_string).collect::<Vec<_>>()
        };
        let bare = all("");
        let with = all("let c = C(1)\nc.conv[int](1)\nc.conv[str](\"a\")\n");
        let (mut instances, others): (Vec<String>, Vec<String>) = with.into_iter().partition(|n| n.ends_with(']'));
        instances.sort();
        assert_eq!(others, bare);
        assert_eq!(instances, ["C$$default0$conv[int]", "C$$default0$conv[str]"]);
    }

    #[test]
    fn templates_are_left_alone() {
        let source = "\
fn a[T](let x: T, let xs: list[int] = [i for i in range(3)]) -> int:
    return len(xs)
";
        assert_eq!(names(&hoisted(source)), ["a"]);
    }

    #[test]
    fn the_return_type_follows_the_annotation() {
        assert_eq!(return_type(Some("list[int]")), "list[int]");
        assert_eq!(return_type(Some("list[Self]")), "Any");
        assert_eq!(return_type(Some("SelfMade")), "SelfMade");
        assert_eq!(return_type(None), "Any");
    }
}
