// program_image/runtime_tree.rs — 写しに入れる構文木から、走らせるときに誰も読まない部分を取り除く（full_compile_plan.md 6-6・D-22）。
//
// 単独で動くプログラムの式と文を走らせるのは機械語で、構文木は「何を定義するか」を知るためだけに読む。関数の本体・最上位の文の中身・
// 右辺の式を残すと、写しから元のソースを組み立て直せるので取り除く。残すのは、走らせるときに読むものだけ:
//
// | 残すもの | 読む所 |
// |---|---|
// | 定義の名前・仮引数・型・アクセス・基の型・フィールド | `exec/definitions.rs`・import 先の宣言を照らす `extern_fns` |
// | 仮引数の既定値の式 | 引数を省いた呼び出しで評価する木の評価器（`Interpreter::eval`） |
// | 関数の本体の docstring | `f.__doc__`（`eval/attrs.rs`） |
// | 関数の中の `fn` / `gen` の定義（同じ順・同じ入れ子） | 関数の値を作る `callbacks/closures.rs`（番号で引く・`crate::nested_defs`） |
// | パーサが合成した `__init__` の本体 | 直接格納の計画（`ast::synthesized_init`） |
// | 手で書いた `__init__` の、引数を入れるフィールドの名前（`init_moves::outline`） | 引数を写さずに入れてよいか（`ClassSlots::init_moves`） |
// | `Self` を読む `static fn` の、`Self` の読み 1 つ（`self_mark`） | `C.m` を値として読むとき、クラスを束縛するか（`ClassSlots::self_static_names`） |
// | 最上位の文の種類・位置・束縛する名前、`let x = y` の `y` | 初期化関数との照らし合わせ（`crate::toplevel_code`）・束縛（`declare_toplevel`） |
// | import 文と、Arrow の import 先の本体（同じ形にしたもの） | `exec/modules.rs` |
//
// 取り除いた式の跡には、数と順を変えないための仮の式を置く。機械語が値を計算するので、仮の式は評価しない（入口が無ければ走らせる側がエラーに
// する・`exec/native_body.rs`）。
// ⚠ 走らせるときに構文木の新しい部分を読むようにしたら、ここでも残す。

use crate::ast::synthesized_init;
use crate::ast::{Expr, FieldKind, Param, Stmt};
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};
use crate::vm::compiler::{let_bind, LetBind};
use std::collections::HashSet;

/// 最上位の文 `stmts` の、走らせるときに要る部分と、残した式の番号（型の注釈を残すもの）。
pub(super) fn runtime_tree(stmts: &[Stmt]) -> (Vec<Stmt>, HashSet<u32>) {
    let mut trim = Trim::default();
    let stmts = trim.module(stmts);
    (stmts, trim.nodes)
}

#[derive(Default)]
struct Trim {
    nodes: HashSet<u32>,
}

impl Trim {
    fn module(&mut self, stmts: &[Stmt]) -> Vec<Stmt> {
        stmts.iter().map(|s| self.toplevel(s)).collect()
    }

    /// 最上位の文 1 つ。名前（`stmt_label`）と機械語にする部分の数（`toplevel_code`）は変えない。
    fn toplevel(&mut self, stmt: &Stmt) -> Stmt {
        match stmt {
            Stmt::FnDef { .. } | Stmt::GenDef { .. } | Stmt::ClassDef { .. } | Stmt::TraitDef { .. } | Stmt::ProtocolDef { .. } => {
                self.definition(stmt)
            }
            Stmt::EnumDef { name, variants, doc: _, src } => Stmt::EnumDef {
                name: name.clone(),
                variants: variants.iter().map(|(n, e)| (n.clone(), e.as_ref().map(|e| self.placeholder(e)))).collect(),
                doc: None,
                src: src.clone(),
            },
            Stmt::Let(name, ty, e, at) => Stmt::Let(name.clone(), ty.clone(), self.bound(e), at.clone()),
            Stmt::Mut(name, ty, e, at) => Stmt::Mut(name.clone(), ty.clone(), self.bound(e), at.clone()),
            Stmt::Const(name, ty, e, at) => Stmt::Const(name.clone(), ty.clone(), self.bound(e), at.clone()),
            Stmt::LetTuple { targets, value, span } => {
                Stmt::LetTuple { targets: targets.clone(), value: self.bound(value), span: span.clone() }
            }
            Stmt::Static(name, ty, e, at, of) => Stmt::Static(name.clone(), ty.clone(), self.placeholder(e), at.clone(), of.clone()),
            Stmt::Import { lang, module, source_module, alias, body, origin, bind } => Stmt::Import {
                lang: lang.clone(),
                module: module.clone(),
                source_module: source_module.clone(),
                alias: alias.clone(),
                body: self.imported(lang, body),
                origin: origin.clone(),
                bind: bind.clone(),
            },
            Stmt::FromImport { lang, module, source_module, names, body, origin } => Stmt::FromImport {
                lang: lang.clone(),
                module: module.clone(),
                source_module: source_module.clone(),
                names: names.clone(),
                body: self.imported(lang, body),
                origin: origin.clone(),
            },
            // 中身の無い定義。型検査した後のプログラムにメタ関数の文・タグの宣言と `Field` は無い（来たら、走らせる側がエラーにする）
            Stmt::NewTypeDef { .. }
            | Stmt::TagDef { .. }
            | Stmt::Field { .. }
            | Stmt::MetaFnDef { .. }
            | Stmt::Quote(..)
            | Stmt::MetaDecorated { .. } => stmt.clone(),
            // 全体が機械語になる文。位置（文を見分ける名前）と、中の `fn` / `gen` の定義だけを持つ文に替える
            Stmt::Expr(..)
            | Stmt::Assign { .. }
            | Stmt::CompoundAssign { .. }
            | Stmt::AttrAssign { .. }
            | Stmt::AttrCompoundAssign { .. }
            | Stmt::Freeze(..)
            | Stmt::If { .. }
            | Stmt::While { .. }
            | Stmt::For { .. }
            | Stmt::Match { .. }
            | Stmt::Try { .. }
            | Stmt::Raise { .. }
            | Stmt::Block(_)
            | Stmt::Pass
            | Stmt::Return(..)
            | Stmt::Break(_)
            | Stmt::Continue(_)
            | Stmt::BlockReturn(..)
            | Stmt::LoopYield(..)
            | Stmt::Yield(..)
            | Stmt::AsyncAssign { .. }
            | Stmt::EventSubscribe { .. }
            | Stmt::EventUnsubscribe { .. }
            | Stmt::BreakPoint { .. }
            | Stmt::DebugLet(..) => {
                let body = self.defs_in(std::slice::from_ref(stmt));
                match stmt.position() {
                    Some(at) => Stmt::While { cond: Expr::Bool(false), body, span: at.clone() },
                    None => Stmt::Block(body),
                }
            }
        }
    }

    /// import 先の本体。Python のモジュールは CPython が走らせ、型を読んだだけの本体は使わない。
    fn imported(&mut self, lang: &str, body: &[Stmt]) -> Vec<Stmt> {
        if crate::module_path::is_arrow_source_lang(lang) {
            self.module(body)
        } else {
            Vec::new()
        }
    }

    /// `fn` / `gen` / `class` / `trait` / `protocol` の定義。
    fn definition(&mut self, def: &Stmt) -> Stmt {
        match def {
            Stmt::FnDef {
                name,
                template_params,
                params,
                return_type,
                body,
                is_abstract,
                is_static,
                is_class_method,
                decorators,
                access,
                src,
                dep,
            } => Stmt::FnDef {
                name: name.clone(),
                template_params: template_params.clone(),
                params: self.params(params),
                return_type: return_type.clone(),
                body: {
                    let mut out = self.fn_body(name, params, body);
                    out.extend(is_static.then(|| self_mark(body)).flatten());
                    out
                },
                is_abstract: *is_abstract,
                is_static: *is_static,
                is_class_method: *is_class_method,
                // 装飾子の式の中の定義は数えない（`nested_defs`）
                decorators: vec![Expr::None; decorators.len()],
                access: access.clone(),
                src: src.clone(),
                // 型検査が消してある（以下も同じ）
                dep: dep.clone(),
            },
            Stmt::GenDef { name, template_params, params, yield_type, body, access, src } => Stmt::GenDef {
                name: name.clone(),
                template_params: template_params.clone(),
                params: self.params(params),
                yield_type: yield_type.clone(),
                body: self.fn_body(name, params, body),
                access: access.clone(),
                src: src.clone(),
            },
            Stmt::ClassDef { name, template_params, bases, base_args, decorators, body, src, dep } => Stmt::ClassDef {
                name: name.clone(),
                template_params: template_params.clone(),
                bases: bases.clone(),
                base_args: base_args.clone(),
                decorators: vec![Expr::None; decorators.len()],
                body: self.members(body),
                src: src.clone(),
                dep: dep.clone(),
            },
            Stmt::TraitDef { name, template_params, body, src, dep } => Stmt::TraitDef {
                name: name.clone(),
                template_params: template_params.clone(),
                body: self.members(body),
                src: src.clone(),
                dep: dep.clone(),
            },
            Stmt::ProtocolDef { name, template_params, body } => {
                Stmt::ProtocolDef { name: name.clone(), template_params: template_params.clone(), body: self.members(body) }
            }
            other => unreachable!("not a definition: {}", crate::toplevel_code::stmt_label(other)),
        }
    }

    /// 仮引数。既定値の式は、引数を省いた呼び出しで評価するので残す。
    fn params(&mut self, params: &[Param]) -> Vec<Param> {
        for default in params.iter().filter_map(|p| p.default.as_ref()) {
            self.keep(default);
        }
        params.to_vec()
    }

    /// 残した式 `e` の番号を覚える。
    fn keep(&mut self, e: &Expr) {
        self.nodes.extend(e.node_id());
        expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => self.keep(x),
            // 木の評価器は制御構文を走らせない（制御構文を含む既定値は、関数の呼び出しに書き直してある・`default_fns`）
            SubPart::Body(_) | SubPart::ForTarget(_) => {}
        });
    }

    /// 関数の本体: docstring と、中の定義。
    ///
    /// ⚠ 空にはしない: 仮引数の無い `__init__` の空の本体は、パーサが合成したものに見える（`synthesized_init`）。
    fn fn_body(&mut self, name: &str, params: &[Param], body: &[Stmt]) -> Vec<Stmt> {
        if synthesized_init(params, body).is_some() {
            return body.to_vec();
        }
        let mut out: Vec<Stmt> = body.first().filter(|s| matches!(s, Stmt::Expr(Expr::Str(_), _))).cloned().into_iter().collect();
        out.extend(self.defs_in(body));
        if name == "__init__" {
            out.extend(crate::init_moves::outline(params, body));
        }
        if out.is_empty() {
            out.push(Stmt::Pass);
        }
        out
    }

    /// クラス・trait・protocol の本体: フィールドの宣言とメソッド。
    fn members(&mut self, body: &[Stmt]) -> Vec<Stmt> {
        let mut out = Vec::new();
        for member in body {
            match member {
                Stmt::Field { name, kind, type_ann, default, access, src } => out.push(Stmt::Field {
                    name: name.clone(),
                    kind: kind.clone(),
                    type_ann: type_ann.clone(),
                    // `const G = fixed` は、`fixed` が `let` なら値を共有する（`class_var_init`）ので、名前は残す
                    default: default.as_ref().map(|e| match (kind, e) {
                        (FieldKind::Const, Expr::Ident { .. }) => e.clone(),
                        _ => self.placeholder(e),
                    }),
                    access: access.clone(),
                    src: src.clone(),
                }),
                other => out.extend(self.defs_in(std::slice::from_ref(other))),
            }
        }
        out
    }

    /// 変数の宣言の右辺。束縛の仕方（写すか共有するか）が右辺の形で決まるので、同じ答えになる式を残す（`let_bind`）。
    fn bound(&mut self, e: &Expr) -> Expr {
        match let_bind(e, |_| None) {
            LetBind::Share => Expr::None,
            LetBind::FromName(_) => e.clone(),
            LetBind::CopyFreezeName | LetBind::CopyFreezeExpr => self.placeholder(e),
        }
    }

    /// 機械語が値を計算する式 `e` の跡に置く式。中の `fn` / `gen` の定義だけを持つ。
    fn placeholder(&mut self, e: &Expr) -> Expr {
        let mut stmts = Vec::new();
        self.defs_in_expr(e, &mut stmts);
        Expr::Block { stmts, return_type: None }
    }

    /// `stmts` の中の定義を、`nested_defs` が数える順に並べたもの。制御構文の入れ子はほどく（定義の番号も `__qualname__` も、入れ子の
    /// 関数とクラスだけで決まる）。
    fn defs_in(&mut self, stmts: &[Stmt]) -> Vec<Stmt> {
        let mut out = Vec::new();
        for s in stmts {
            if matches!(s, Stmt::FnDef { .. } | Stmt::GenDef { .. } | Stmt::ClassDef { .. } | Stmt::TraitDef { .. }) {
                out.push(self.definition(s));
                continue;
            }
            stmt_walk::each_subpart(s, &mut |part| match part {
                StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.defs_in_expr(e, &mut out),
                StmtPart::Control(b)
                | StmtPart::FnBody { body: b, .. }
                | StmtPart::GenBody(b)
                | StmtPart::TypeBody(b)
                | StmtPart::ProtocolBody(b)
                | StmtPart::AsyncBody(b) => out.extend(self.defs_in(b)),
                StmtPart::ModuleBody(_) | StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
            });
        }
        out
    }

    fn defs_in_expr(&mut self, e: &Expr, out: &mut Vec<Stmt>) {
        expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => self.defs_in_expr(x, out),
            SubPart::Body(b) => out.extend(self.defs_in(b)),
            SubPart::ForTarget(_) => {}
        });
    }
}

/// 本体 `body` が `Self` を読むなら、代わりに残す文（走らせない）。
fn self_mark(body: &[Stmt]) -> Option<Stmt> {
    let span = crate::token::Span::unknown;
    crate::self_reads::reads_self(body, false).then(|| {
        let read = Expr::Ident {
            name: "Self".to_string(),
            node_id: 0,
            konst: Default::default(),
            res: crate::ast::Resolution::Unresolved,
            span: span(),
        };
        Stmt::Expr(read, span())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::resolver::toplevel_declared_globals;
    use crate::nested_defs::{def_name, nested_defs};
    use crate::toplevel_code::{stmt_label, toplevel_code};

    const SOURCE: &str = r#"
enum Color:
    RED = block ->int:
        fn red_value() -> int:
            return 7
        block_return red_value()
    BLUE

trait Named:
    fn label(self) -> str:
        return "secret trait text"

class Plain:
    mut a: int
    let b: str

class Point(Named):
    """class text"""
    const K: int = 1234567
    static mut made: list[int] = [i * 2 for i in range(3)]
    mut x: float
    fn __init__(mut self) -> None:
        self.x = 1.5
    fn scale(self, by: float = 2.0 * 3.0) -> float:
        """scaled"""
        fn inner(v: float) -> float:
            fn deep() -> str:
                return "deep text"
            return v * by
        return inner(self.x)

fn pick[T](xs: list[T]) -> T:
    fn first() -> T:
        return xs[0]
    return first()

gen count(n: int) -> int:
    fn step(i: int) -> int:
        return i + 1
    for i in range(n):
        yield step(i)

let literal = 98765
let copied = literal
mut made = [1, 2, 3]
let named = made
let a, let b = (1, "tuple text")
let c, let d = [made, made]
static mut counter = 41
if literal > 3:
    fn in_if(x: int) -> int:
        return x + 13579
    print(in_if(literal))
for i in range(3):
    print("loop text", i)
pass
block:
    print("block text")
"#;

    fn parse(source: &str) -> Vec<Stmt> {
        crate::parser::Parser::new(crate::lexer::Lexer::new(source, "m.ar").tokenize(), None).parse_program().expect("the source parses")
    }

    /// 走らせる側が照らすもの（文の名前・部分の数・入れ子の定義の番号と名前・大域の名前・束縛の仕方）は、取り除いた後も同じ。
    #[test]
    fn what_the_runtime_checks_is_unchanged() {
        let before = parse(SOURCE);
        let (after, _) = runtime_tree(&before);
        let shape = |stmts: &[Stmt]| -> Vec<(String, usize)> {
            stmts.iter().map(|s| (stmt_label(s), toplevel_code(s).entries())).collect()
        };
        assert_eq!(shape(&after), shape(&before));
        let defs = |stmts: &[Stmt]| -> Vec<(Option<String>, Option<String>)> {
            nested_defs(stmts).iter().map(|d| (def_name(d.stmt).map(str::to_string), d.qualname.clone())).collect()
        };
        assert_eq!(defs(&after), defs(&before));
        assert!(defs(&after).contains(&(Some("deep".into()), Some("Point.scale.<locals>.inner.<locals>.deep".into()))));
        assert_eq!(toplevel_declared_globals(&after), toplevel_declared_globals(&before));
        let binds = |stmts: &[Stmt]| -> Vec<String> {
            let kind = |e: &Expr| match let_bind(e, |_| None) {
                LetBind::Share => "share".to_string(),
                LetBind::FromName(n) => format!("name {n}"),
                LetBind::CopyFreezeName => "copy a name".to_string(),
                LetBind::CopyFreezeExpr => "copy".to_string(),
            };
            stmts
                .iter()
                .filter_map(|s| match s {
                    Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) | Stmt::Const(_, _, e, _) => Some(kind(e)),
                    Stmt::LetTuple { value, .. } => Some(kind(value)),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(binds(&after), binds(&before));
        assert_eq!(binds(&after), ["share", "name literal", "copy", "name made", "copy", "copy"]);
        // もう一度取り除いても同じ
        assert_eq!(format!("{:?}", runtime_tree(&after).0), format!("{after:?}"));
    }

    /// 本体・右辺・最上位の文の中身は残らない。残るのは docstring・仮引数の既定値と、宣言。
    #[test]
    fn the_code_itself_is_gone() {
        let (after, nodes) = runtime_tree(&parse(SOURCE));
        let text = format!("{after:?}");
        for gone in ["secret trait text", "class text", "deep text", "tuple text", "loop text", "block text", "1234567", "98765", "13579", "print"] {
            assert!(!text.contains(gone), "`{gone}` is still in the tree");
        }
        for kept in ["scaled", "\"Point\"", "\"scale\"", "\"by\"", "\"made\""] {
            assert!(text.contains(kept), "`{kept}` is missing");
        }
        // 残した式は `2.0 * 3.0` だけ
        assert_eq!(nodes.len(), 1);
    }

    /// 合成した `__init__` はそのまま、利用者が書いた `__init__` は合成したものに見えない。
    #[test]
    fn a_written_init_never_looks_synthesized() {
        let (after, _) = runtime_tree(&parse(SOURCE));
        let init = |class: &str| {
            after
                .iter()
                .find_map(|s| match s {
                    Stmt::ClassDef { name, body, .. } if name == class => body.iter().find_map(|m| match m {
                        Stmt::FnDef { name, params, body, .. } if name == "__init__" => Some(
                            synthesized_init(params, body).map(|(f, _)| f.into_iter().map(str::to_string).collect::<Vec<_>>()),
                        ),
                        _ => None,
                    }),
                    _ => None,
                })
                .expect("the class has an `__init__`")
        };
        assert_eq!(init("Plain"), Some(vec!["a".to_string(), "b".to_string()]));
        assert_eq!(init("Point"), None);
    }

    /// `static fn` が `Self` を読むかの答えは、取り除いた後も同じ（`C.make` を値として読むとき、クラスを束縛するかが決まる）。
    #[test]
    fn a_static_function_that_reads_self_still_does() {
        let source = "\
class C:
    public:
    static fn make() -> Self:
        return Self()
    static fn nested() -> str:
        fn inner() -> str:
            return Self.__name__
        return inner()
    static fn plain() -> int:
        return 1
";
        let reads = |stmts: &[Stmt]| -> Vec<bool> {
            let Stmt::ClassDef { body, .. } = &stmts[0] else { panic!("a class") };
            body.iter().filter_map(|m| match m {
                Stmt::FnDef { body, is_static: true, .. } => Some(crate::self_reads::reads_self(body, false)),
                _ => None,
            }).collect()
        };
        let (after, _) = runtime_tree(&parse(source));
        assert_eq!(reads(&after), [true, true, false]);
        assert_eq!(reads(&runtime_tree(&after).0), [true, true, false]);
    }

    /// import 先の本体も同じ形になる。Python のモジュールの本体は空。
    #[test]
    fn imported_modules_are_trimmed_too() {
        let import = |lang: &str| Stmt::Import {
            lang: lang.to_string(),
            module: vec!["m".to_string()],
            source_module: None,
            alias: None,
            body: parse("fn f() -> int:\n    return 24680\n"),
            origin: Default::default(),
            bind: None,
        };
        let (after, _) = runtime_tree(&[import("ar-auto"), import("py")]);
        let body = |s: &Stmt| match s {
            Stmt::Import { body, .. } => format!("{body:?}"),
            other => panic!("{other:?}"),
        };
        assert!(body(&after[0]).contains("\"f\"") && !body(&after[0]).contains("24680"));
        assert_eq!(body(&after[1]), "[]");
    }
}
