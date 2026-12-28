/// `.ars` stub file generator.
///
/// Walks the top-level AST and emits type-only declarations with `...` bodies.
/// The output is valid `.ar` syntax and is used by the type checker and VS Code
/// extension to inspect a compiled module without its implementation.
use crate::ast::{Accessibility, DepSig, FieldKind, Param, Stmt, TemplateParam};
use crate::dep_syntax;

/// Generate a `.ars` stub string from a parsed program's top-level statements.
pub fn generate_stub(stmts: &[Stmt]) -> String {
    let mut out = String::new();
    let mut first = true;
    for stmt in stmts {
        if let Some(s) = top_level_stub(stmt) {
            if !first {
                out.push('\n');
            }
            out.push_str(&s);
            first = false;
        }
    }
    // 別のモジュールの trait から写したメソッドの型は、隠れた別名を通して書いてある（`trait_home.rs`）
    crate::module_path::shown_type(&out).into_owned()
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// 指定インデントレベルに対応するスペース文字列を返す（4スペース単位）。
fn ind(level: usize) -> String {
    "    ".repeat(level)
}

/// テンプレートパラメータリストを `[T, U: Constraint]` 形式の文字列に変換する。空の場合は空文字列。
fn template_params_str(params: &[TemplateParam]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = params
        .iter()
        .map(|p| {
            if p.constraints.is_empty() {
                p.name.clone()
            } else {
                format!("{}: {}", p.name, p.constraints.join(" and "))
            }
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// パラメータリストをカンマ区切りの文字列に変換する。型アノテーションとデフォルト値 (`= ...`) を含む。
fn params_str(params: &[Param]) -> String {
    params
        .iter()
        .map(|p| {
            let mut s = if p.mutable {
                "mut ".to_string()
            } else {
                String::new()
            };
            s.push_str(&p.name);
            if let Some(t) = &p.type_ann {
                s.push_str(": ");
                s.push_str(t);
            }
            if p.default.is_some() {
                s.push_str(" = ...");
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ── top-level dispatch ────────────────────────────────────────────────────────

/// トップレベル文からスタブ文字列を生成する。対象外の文（変数宣言など）には `None` を返す。
fn top_level_stub(stmt: &Stmt) -> Option<String> {
    match stmt {
        // 既定値・trait の `class_method` を出した関数（利用者の名前ではない）
        Stmt::FnDef { name, .. } if crate::default_fns::is_hoisted(name) || crate::trait_class_fns::method_of(name).is_some() => None,
        Stmt::FnDef {
            name,
            template_params,
            params,
            return_type,
            dep,
            ..
        } => Some(fn_stub(
            name,
            template_params,
            params,
            return_type.as_deref(),
            0,
            dep.as_deref(),
            "", // トップレベル関数に static / class_method は無い
        )),

        Stmt::GenDef {
            name,
            template_params,
            params,
            yield_type,
            ..
        } => Some(gen_stub(
            name,
            template_params,
            params,
            yield_type.as_deref(),
            0,
        )),

        Stmt::ClassDef {
            name,
            template_params,
            bases,
            base_args,
            body,
            dep,
            ..
        } => Some(type_stub("class", name, template_params, dep.as_deref(), &bases_text(bases, base_args, dep.as_deref()), body)),

        Stmt::TagDef { name, by, span: _ } => Some(format!("tag {name} by {by}\n")),

        Stmt::TraitDef { src: _,
            name,
            template_params,
            body,
            dep,
        } => Some(type_stub("trait", name, template_params, dep.as_deref(), "", body)),

        Stmt::NewTypeDef { name, original, .. } => Some(format!("new_type {name}: {original}\n")),

        Stmt::EnumDef { src: _, name, variants, .. } => Some(enum_stub(name, variants)),

        _ => None,
    }
}

// ── function / generator stubs ───────────────────────────────────────────────

/// 関数定義のスタブ文字列（`fn name(...) -> T:\n    ...`）を生成する。
fn fn_stub(
    name: &str,
    template_params: &[TemplateParam],
    params: &[Param],
    return_type: Option<&str>,
    indent_level: usize,
    dep: Option<&DepSig>,
    kind: &str,
) -> String {
    let i = ind(indent_level);
    let tparams = template_params_str(template_params) + &dep.map(dep_syntax::params_text).unwrap_or_default();
    // 前提条件（`{0 <= i}`）は `)` の後
    let cond = dep.and_then(|d| d.cond.as_ref()).and_then(dep_syntax::text).map(|c| format!(" {{{c}}}")).unwrap_or_default();
    let pstr = params_str(params);
    let ret = return_type.map(|r| format!(" -> {r}")).unwrap_or_default();
    let body_i = ind(indent_level + 1);
    format!("{i}{kind}fn {name}{tparams}({pstr}){cond}{ret}:\n{body_i}...\n")
}

/// ジェネレータ定義のスタブ文字列（`gen name(...) -> T:\n    ...`）を生成する。
fn gen_stub(
    name: &str,
    template_params: &[TemplateParam],
    params: &[Param],
    yield_type: Option<&str>,
    indent_level: usize,
) -> String {
    let i = ind(indent_level);
    let tparams = template_params_str(template_params);
    let pstr = params_str(params);
    let ret = yield_type.map(|t| format!(" -> {t}")).unwrap_or_default();
    let body_i = ind(indent_level + 1);
    format!("{i}gen {name}{tparams}({pstr}){ret}:\n{body_i}...\n")
}

// ── class stub ────────────────────────────────────────────────────────────────

/// クラスの基底 `(Named, Quantity[float]<|"m"|>)`。無ければ空。
fn bases_text(bases: &[String], base_args: &[Vec<String>], dep: Option<&DepSig>) -> String {
    if bases.is_empty() {
        return String::new();
    }
    let one = |(i, b): (usize, &String)| {
        let types = base_args.get(i).filter(|a| !a.is_empty()).map(|a| format!("[{}]", a.join(", "))).unwrap_or_default();
        let values = dep.and_then(|d| d.bases.get(i)).filter(|v| !v.is_empty()).and_then(|v| dep_syntax::values_text(v, false));
        format!("{b}{types}{}", values.map(|v| format!("<|{v}|>")).unwrap_or_default())
    };
    format!("({})", bases.iter().enumerate().map(one).collect::<Vec<_>>().join(", "))
}

/// クラス（`keyword` が `class`）か trait の定義のスタブ文字列を生成する。
fn type_stub(
    keyword: &str,
    name: &str,
    template_params: &[TemplateParam],
    dep: Option<&DepSig>,
    bases_str: &str,
    body: &[Stmt],
) -> String {
    let tparams = template_params_str(template_params) + &dep.map(dep_syntax::params_text).unwrap_or_default();
    // ⚠⚠ かつてここは `class Name(...)->Name:` と書いていた。`->Name` は
    //    **旧・正規表現版の VS Code 拡張**向けにコンストラクタの戻り値型を
    //    伝えるフラグで、Arrow の構文ではない。現行の拡張は `.ars` を**本物のパーサ**
    //    で読むので、この形だと "expected :, got ->" で構文エラーになり、
    //    **生成した `.ars` を読み返せない**（`import[js-proc]` の `.ars` 経路も同じ罠）。
    //    現行拡張にこのフラグを見る箇所は 1 つも無いので落とした。
    let mut out = format!("{keyword} {name}{tparams}{bases_str}:\n");

    let body_text = class_or_trait_body_stubs(body, 1);
    if body_text.is_empty() {
        out.push_str("    ...\n");
    } else {
        out.push_str(&body_text);
    }
    out.push('\n');
    out
}

/// Renders class/trait body items grouped by accessibility section.
///
/// Emits `public:` / `private:` / `protected:` section headers only when the
/// access level changes and at least one item exists in that section.
fn class_or_trait_body_stubs(body: &[Stmt], indent_level: usize) -> String {
    let mut out = String::new();

    // Split items into (access, stub_text) pairs
    let items: Vec<(Accessibility, String)> = body
        .iter()
        .filter_map(|s| class_body_item_stub(s, indent_level))
        .collect();

    if items.is_empty() {
        return out;
    }

    // Check whether any non-public items exist; if all public, suppress headers
    let all_public = items.iter().all(|(acc, _)| *acc == Accessibility::Public);

    let mut current_access: Option<&Accessibility> = None;
    let sec_indent = ind(indent_level.saturating_sub(1));

    for (acc, text) in &items {
        if !all_public {
            let changed = current_access != Some(acc);
            if changed {
                let header = match acc {
                    Accessibility::Public => format!("{sec_indent}public:\n"),
                    Accessibility::Private => format!("{sec_indent}private:\n"),
                    Accessibility::Protected => format!("{sec_indent}protected:\n"),
                };
                out.push_str(&header);
                current_access = Some(acc);
            }
        }
        out.push_str(text);
    }

    out
}

/// Returns `(access, stub_text)` for a class body statement, or `None` to skip it.
fn class_body_item_stub(stmt: &Stmt, indent_level: usize) -> Option<(Accessibility, String)> {
    match stmt {
        // テンプレートのメソッドの具体化（`conv[int]`）は書かない。宣言（`fn conv[T]`）が別にある（open_bugs.md #36）
        st if crate::nested_templates::method_instance_name(st).is_some() => None,
        Stmt::Field { src: _,
            name,
            kind,
            type_ann,
            default,
            access,
        } => {
            let i = ind(indent_level);
            let kw = match kind {
                FieldKind::Mut => "mut",
                FieldKind::Let => "let",
                FieldKind::Const => "const",
                FieldKind::StaticMut => "static mut",
            };
            let default_str = if default.is_some() { " = ..." } else { "" };
            Some((
                access.clone(),
                format!("{i}{kw} {name}: {type_ann}{default_str}\n"),
            ))
        }

        Stmt::FnDef {
            name,
            template_params,
            params,
            return_type,
            dep,
            is_static,
            is_class_method,
            access,
            ..
        } => {
            // trait の既定の実装を `Trait::name` の名前で入れたメソッド（open_bugs.md #40）は書かない（`fn A::m` はスタブとして
            // 読めない。実行時はコンパイル済みのモジュールのクラスが持つ）
            if name.contains("::") {
                return None;
            }
            // ⚠⚠ **`static` を落とさないこと。** 落とすと `self` を取らないメソッドが
            //    インスタンスメソッドとして読み直され、先頭の仮引数が `self` の席に
            //    吸収されて**引数の数が 1 つずれる**。C# の static メソッドで実測した症状は
            //    `'WpfApp.show' takes 0 argument(s) but 1 were given` — スタブを置いたせいで
            //    **エディタだけが偽のエラーを出す**形になる。
            // `class_method` も同じ（`cls` が `self` の席に入る。以前は落としていた・open_bugs.md の #70・2026-12-23）
            let kind = match (is_static, is_class_method) {
                (true, _) => "static ",
                (_, true) => "class_method ",
                _ => "",
            };
            let text = fn_stub(
                name,
                template_params,
                params,
                return_type.as_deref(),
                indent_level,
                dep.as_deref(),
                kind,
            );
            Some((access.clone(), text))
        }

        Stmt::GenDef {
            name,
            template_params,
            params,
            yield_type,
            access,
            ..
        } => {
            let text = gen_stub(
                name,
                template_params,
                params,
                yield_type.as_deref(),
                indent_level,
            );
            Some((access.clone(), text))
        }

        _ => None,
    }
}

// ── enum stub ─────────────────────────────────────────────────────────────────

/// enum 定義のスタブ文字列を生成する。
fn enum_stub(name: &str, variants: &[(String, Option<crate::ast::Expr>)]) -> String {
    let mut out = format!("enum {name}:\n");
    for (variant, value) in variants {
        match value {
            Some(crate::ast::Expr::Int(n)) => {
                out.push_str(&format!("    {variant} = {n}\n"));
            }
            Some(_) => {
                out.push_str(&format!("    {variant} = ...\n"));
            }
            None => {
                out.push_str(&format!("    {variant}\n"));
            }
        }
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    /// `static` / `class_method` はスタブにも書く（落とすと `cls` や先頭の仮引数が `self` の席に入り、読み直したときに引数の数が 1 つ
    /// ずれる・open_bugs.md の #70）。
    #[test]
    fn stubs_keep_the_kind_of_class_functions() {
        let src = "\
class C:
    let v: int

    static fn one(let x: int) -> int:
        return x

    class_method fn make(let cls: type[Self], let x: int) -> Self:
        return cls(x)

    fn get(let self) -> int:
        return self.v
";
        let stmts = crate::parser::Parser::new(crate::lexer::Lexer::new(src, "").tokenize(), None).parse_program().expect("parse error");
        let stub = super::generate_stub(&stmts);
        for line in ["    static fn one(x: int) -> int:", "    class_method fn make(cls: type[Self], x: int) -> Self:", "    fn get(self) -> int:"] {
            assert!(stub.lines().any(|l| l == line), "{line}\n{stub}");
        }
        crate::parser::Parser::new(crate::lexer::Lexer::new(&stub, "").tokenize(), None).parse_program().expect("the stub parses");
    }

    /// テンプレートのメソッドは、書いた宣言だけを載せる。具体化（`conv[int]`）は載せない（open_bugs.md #36）。
    #[test]
    fn stubs_show_template_methods_as_written() {
        let src = "\
class C:
    fn conv[T](self, let x: T) -> T:
        return x
C().conv[int](1)
";
        let (_, _, written) = crate::partial_compiler::standalone::analyze(src, "", None, None, None).expect("no error");
        let stub = super::generate_stub(&written.expect("a template method is dropped after the check"));
        assert!(stub.contains("    fn conv[T](self, x: T) -> T:\n"), "{stub}");
        assert_eq!(stub.matches("conv").count(), 1, "{stub}");
        crate::parser::Parser::new(crate::lexer::Lexer::new(&stub, "").tokenize(), None).parse_program().expect("the stub parses");
    }
}
