// llvm_codegen/class_fns.rs — クラスの名前で呼ぶ `static fn` / `class_method fn` を、名前で引かずに直接呼ぶ（open_bugs.md の #159）。
//
// `C.one(i)` の本体は、ほかのメソッドと同じく記号 `C__one` の関数になっている（`class_method` の `cls` も、ふつうの仮引数）。呼び出しを
// `C__one(i)`・`C__make(C, i)` に読み替えれば、最上位の関数の直接呼び出しと同じ経路（内部 ABI・ポインタで受け取る仮引数・持っているポインタで
// 返す戻り値）で呼べる。以前は毎回 `C` を読んで `one` を名前で引き、引数と戻り値をボックスに入れていた（1 回約 400 ns）。
//
// 読み替えるのは、呼ぶ本体が静的に 1 つに決まるときだけ:
// - `C` がこのモジュールの最上位で 1 度だけ宣言したクラスで、デコレータが無く、呼ぶ所で別の束縛に隠れていない。`new_type D: C` の `D.one(..)` は
//   `cls` と `Self` が `D` なので対象外
// - `C` の本体に、その名前の定義が 1 つだけあり、可変長の仮引数が無い
// - 本体が `Self` を読まない（`static fn` の `Self` は、名前による呼び出しが作るクラスの文脈から引く・`self_class.rs`）

use super::*;
use crate::ast::{CallArg, Expr, Param, Stmt};

/// 直接呼べるクラスの関数 1 つ。
pub(super) struct ClassFn {
    /// `cls` を除いた仮引数
    pub(super) params: Vec<Param>,
    /// `class_method` か（最初の引数にクラスを渡す）
    takes_class: bool,
}

/// 記号（[`method_symbol`]）→ 直接呼べるクラスの関数。`stmts` は最上位の文（`forms.rs` の書き直しの前でも後でも、同じ並びになる）。
pub(super) fn plain_class_fns(stmts: &[Stmt]) -> HashMap<String, ClassFn> {
    let mut count: HashMap<String, usize> = HashMap::new();
    for s in stmts {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| *count.entry(n.to_string()).or_default() += 1);
    }
    let mut out = HashMap::new();
    for s in stmts {
        let Stmt::ClassDef { name: class, body, template_params, decorators, .. } = s else { continue };
        if !template_params.is_empty() || !decorators.is_empty() || count.get(class) != Some(&1) {
            continue;
        }
        let overloads = overloaded_names(body);
        for m in body {
            let Stmt::FnDef { name, template_params, params, body, is_abstract, is_static, is_class_method, decorators, .. } = m else { continue };
            let params = match params.as_slice() {
                [cls, rest @ ..] if *is_class_method && !cls.variadic && cls.default.is_none() => rest,
                all if *is_static => all,
                _ => continue,
            };
            let plain = template_params.is_empty() && !is_abstract && decorators.is_empty() && !overloads.contains(name.as_str());
            if plain && !params.iter().any(|p| p.variadic) && !(*is_static && self_class::uses_self(body)) {
                out.insert(method_symbol(class, name), ClassFn { params: params.to_vec(), takes_class: *is_class_method });
            }
        }
    }
    out
}

/// `func` が `C.m` で、`C` が直接呼べる関数 `m` を持つクラスの名前（`hidden` が偽 = 別の束縛に隠れていない）なら、その記号と関数。
pub(super) fn class_fn<'t>(fns: &'t HashMap<String, ClassFn>, func: &Expr, hidden: impl Fn(&str) -> bool) -> Option<(String, &'t ClassFn)> {
    let Expr::Attr { object, attr, .. } = func else { return None };
    let instance = template_instance_expr(object);
    let class = ident_name(instance.as_ref().unwrap_or(object)).filter(|c| !hidden(c))?;
    let symbol = method_symbol(class, attr);
    let f = fns.get(&symbol)?;
    Some((symbol, f))
}

/// 呼び先が静的に 1 つに決まる関数 `func`（最上位の関数か [`class_fn`]）の仮引数。
pub(super) fn known_params<'t>(
    plain: &HashMap<String, &'t [Param]>,
    fns: &'t HashMap<String, ClassFn>,
    func: &Expr,
    hidden: impl Fn(&str) -> bool,
) -> Option<&'t [Param]> {
    match func {
        Expr::Ident { name, .. } if !hidden(name) => plain.get(name).copied(),
        _ => class_fn(fns, func, hidden).map(|(_, f)| f.params.as_slice()),
    }
}

impl GenCtx<'_> {
    /// 呼び出し `C.m(args)` を、記号の名前の直接呼び出しに読み替えた呼び先と引数。できなければ `None`（名前で引いて呼ぶ）。
    pub(super) fn class_fn_call(&self, func: &Expr, args: &[CallArg]) -> Option<(Expr, Vec<CallArg>)> {
        let (symbol, f) = class_fn(&self.globals.class_fns, func, |c| self.is_local(c))?;
        let Expr::Attr { object, span, .. } = func else { return None };
        let mut full: Vec<CallArg> = Vec::with_capacity(args.len() + 1);
        if f.takes_class {
            full.push(CallArg::Positional(template_instance_expr(object).unwrap_or_else(|| (**object).clone())));
        }
        full.extend(args.iter().cloned());
        if !full.iter().all(|a| matches!(a, CallArg::Positional(_))) || !self.direct_callee(&symbol, full.len(), false) {
            return None;
        }
        let callee = Expr::Ident {
            name: symbol,
            node_id: 0,
            konst: Default::default(),
            res: crate::ast::Resolution::Unresolved,
            span: span.clone(),
        };
        Some((callee, full))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::module_ir_and_report;

    /// クラスの名前で呼ぶ `static fn` / `class_method fn` は直接呼ぶ（open_bugs.md #159）。`Self` を読む `static fn` は文脈が要るので名前で呼ぶ。
    /// 定義の前に走りうる呼び出しも名前で引く（#172）。最上位の文から届かない関数（`not_early`）は直接呼ぶ。
    #[test]
    fn functions_of_a_class_are_called_directly_by_its_name() {
        let src = "\
class C:
    public:
    static fn one(let i: int) -> int:
        return i + 1
    class_method fn two(let cls: type[Self], let i: int, let k: int = 2) -> int:
        return i * k
    static fn own() -> str:
        return Self.__name__

fn drive(let k: int) -> int:
    return C.one(k) + C.two(k) + C.two(k=3, i=k)

fn by_name() -> str:
    return C.own()

fn early() -> int:
    return Later.one(1)

fn not_early() -> int:
    return Later.one(2)

fn deco(let f: function[]->int) -> function[]->int:
    f()
    return f

@deco
fn decorated() -> int:
    return Later.one(3)

trait Early:
    public:
    fn run(let self) -> int:
        return Later.one(4)

class Runs(Early):
    public:
    const V: int = 0

let x = [drive(1), early(), Runs().run()]

class Later:
    public:
    static fn one(let i: int) -> int:
        return i
";
        let (ir, report) = module_ir_and_report(src);
        let compiled = |n: &str| report.iter().any(|(m, o)| m == n && *o == super::super::FnOutcome::Native);
        assert!(["drive", "by_name", "early", "not_early", "Runs.run"].iter().all(|n| compiled(n)), "{report:?}");
        let ir = ir.expect("functions");
        let body = |f: &str| {
            let head = format!("@{f}_impl(");
            let def = ir.split("\ndefine ").find(|d| d.lines().next().is_some_and(|l| l.contains(&head)));
            def.and_then(|d| d.split("\n}\n").next()).unwrap_or_default().to_string()
        };
        assert_eq!(body("drive").matches("@C__two_impl(").count(), 2, "{}", body("drive"));
        assert_eq!(body("drive").matches("@C__one_impl(").count(), 1, "{}", body("drive"));
        assert!(!body("by_name").is_empty() && !body("by_name").contains("@C__own_impl("), "{}", body("by_name"));
        for f in ["early", "Runs__run"] {
            assert!(!body(f).is_empty() && !body(f).contains("@Later__one_impl("), "{f}: {}", body(f));
        }
        assert_eq!(body("not_early").matches("@Later__one_impl(").count(), 1, "{}", body("not_early"));
    }
}
