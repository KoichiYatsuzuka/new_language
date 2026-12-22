// parser/py_stub_extract/classes.rs — Python の `class` の宣言（メンバー・基底・プロトコル）を Arrow のスタブにする。

use super::type_text::{py_type_to_arrow, union_of};
use crate::parser::types::split_top_level;
use super::{
    py_attr_decl, py_block_end, py_header_after_type_params, py_header_type_params, py_line_indent, py_mark_overload, py_method, py_open_params,
    py_params, py_parse_class_name, py_parse_func_def, py_strip_comment, py_unquote,
};

/// Python のクラスに付けるフラグ（クラスの宣言のデコレータ）: メンバーの顔ぶれが分からない（`members_unresolved`）。
/// 型検査は外部言語のクラスにデコレータがあるとメンバー存在検査を黙らせる（`TypeRegistryBuilder` の `foreign_depth`）。
const PY_OPEN_MEMBERS_MARK: &str = "py-open-members: ";

/// トップレベルの `class` を型スタブのクラスの宣言にする（ffi_value_exchange_plan.md 7-27）。`start` は `class` の行。
/// 戻り値は（宣言, 次に見る行）。
///
/// - コンストラクタ: `__init__` の引数（`self` を除く）。作った値の型はこのクラス（利用者の決定: 型を付けるのは `__init__` の
///   戻り値だけ）。`__init__` が無いクラスは引数なし（`object.__init__`）、基底が分からないクラスは引数を問わない
/// - メソッド: 引数と戻り値は注釈どおり、注釈の無いものは `Any`。`@staticmethod` / `@classmethod` は `self` / `cls` を持たない
/// - 属性: クラス本体の `name: T` / `name = …` と、メソッドの中の `self.name: T = …` / `self.name = …`。注釈の無いものは `Any`。
///   `@property` も属性（戻り値の注釈の型）
/// - 基底（`object` 以外）が同じファイルのクラスならそのメンバーも持つ。ほかのファイル・ライブラリのクラスを継承する
///   クラスと、デコレータ（`@dataclass` など）の付いたクラスは、メンバーの顔ぶれが分からないので開いておく
///   （書いたメンバーは型が付き、ほかの名前は検査しない）
///
/// 戻り値の宣言は、入れ子のクラス（`Tree.Node` の名前・Python の `__qualname__`）を先に、このクラスを最後に並べる。
pub(super) fn py_class_stub(lines: &[&str], start: usize, decorated: bool) -> (Vec<crate::ast::Stmt>, usize) {
    let name = py_parse_class_name(py_strip_comment(lines[start]).trim()).unwrap_or_default();
    let (mut decls, next) = py_class_stub_named(lines, start, decorated, name, &std::collections::HashMap::new());
    if let Some(params) = py_protocol_params(py_strip_comment(lines[start]).trim()) {
        if let Some(last) = decls.pop() {
            decls.push(py_class_to_protocol(last, params));
        }
    }
    (decls, next)
}

/// `class` の行が `typing.Protocol` を基底に書いていれば、その型変数（`Protocol[_T_co]` の `_T_co`・無ければ `Generic[..]` の型変数）。
/// protocol でなければ `None`（pandas_import_plan.md の 6-9）。
fn py_protocol_params(header: &str) -> Option<Vec<String>> {
    let bases = py_header_bases(header);
    let head = |b: &str| b.split('[').next().unwrap_or(b).trim().rsplit('.').next().unwrap_or("").to_string();
    let args = |b: &str| -> Vec<String> {
        b.split_once('[')
            .and_then(|(_, r)| r.strip_suffix(']'))
            .map(|inner| split_top_level(inner, ',').into_iter().map(|t| t.trim().to_string()).collect())
            .unwrap_or_default()
    };
    let protocol = bases.iter().find(|b| head(b) == "Protocol")?;
    let mut params = args(protocol);
    if params.is_empty() {
        if let Some(generic) = bases.iter().find(|b| head(b) == "Generic") {
            params = args(generic);
        }
    }
    // PEP 695 の protocol（`class SupportsX[T](Protocol):`）は型引数をクラス名の後ろに書く
    if params.is_empty() {
        params = py_header_type_params(header);
    }
    Some(params)
}

/// Python の protocol のクラスの宣言を、Arrow の protocol の宣言にする（構造で照合する・6-9）。要求に入れるのはフィールドと
/// メソッド（`py_class_stub` が足した `__init__` は入れない。protocol は作り方を要求しない）。
fn py_class_to_protocol(class: crate::ast::Stmt, params: Vec<String>) -> crate::ast::Stmt {
    use crate::ast::{Stmt, TemplateParam};
    let Stmt::ClassDef { name, body, .. } = class else { return class };
    let body = body
        .into_iter()
        .filter(|m| match m {
            Stmt::FnDef { name, .. } => name != "__init__",
            Stmt::Field { .. } => true,
            _ => false,
        })
        .collect();
    Stmt::ProtocolDef {
        name,
        template_params: params.into_iter().map(|name| TemplateParam { name, constraints: vec![] }).collect(),
        body,
    }
}

/// 同じ本体の先に書いた入れ子のクラス（素の名前 → (`class` の行, `Outer.Inner`)）。Python のクラスの本体の中では、入れ子の
/// クラスを素の名前で引ける（`class Leaf(Node):` の `Node` は同じ本体の `Node`）。
type PySiblings = std::collections::HashMap<String, (usize, String)>;

/// [`py_class_stub`] の本体。`qualname` はこのクラスの名前（入れ子なら `Outer.Inner`）。
///
/// 入れ子のクラス（クラス本体の `class`・pandas_import_plan.md 3-1）は `Outer.Inner` の名前で外へ持ち上げ、外側のクラスには
/// その型の値の属性（`Inner: type[Outer.Inner]`）を置く（`m.Tree.Node(v)` / `t.Leaf(w)` が引ける・削除した変換器と同じ形）。
/// ⚠ 以前は入れ子のクラスを読み飛ばしていたので、`m.Tree.Node` が `has no member 'Node'` の静的なエラーだった。
fn py_class_stub_named(
    lines: &[&str],
    start: usize,
    decorated: bool,
    qualname: String,
    siblings: &PySiblings,
) -> (Vec<crate::ast::Stmt>, usize) {
    use crate::ast::{Accessibility, Expr, FieldKind, Stmt};
    let header = py_strip_comment(lines[start]).trim();
    let name = qualname;
    let end = py_block_end(lines, start + 1, py_line_indent(lines[start]));
    let bases = py_header_bases(header);
    // 自分と、同じファイルの基底（その基底も）のメンバー。派生で同じ名前があれば派生が勝つ
    let (PyClassMembers { mut fields, mut methods, nested, open_body }, base_open) =
        py_class_all_members(lines, start, 0, siblings);
    let open = decorated || base_open || open_body;
    // 入れ子のクラス: 先に持ち上げ、外側のクラスにはその型の値の属性を置く
    let mut hoisted: Vec<Stmt> = Vec::new();
    let mut inner_map: PySiblings = PySiblings::new();
    for (line, inner_decorated) in nested {
        let Some(inner) = py_parse_class_name(py_strip_comment(lines[line]).trim()) else { continue };
        let q = format!("{name}.{inner}");
        let (decls, _) = py_class_stub_named(lines, line, inner_decorated, q.clone(), &inner_map);
        hoisted.extend(decls);
        inner_map.insert(inner.clone(), (line, q.clone()));
        fields.retain(|(n, _)| *n != inner);
        fields.push((inner, format!("type[{q}]")));
    }
    if !methods.iter().any(|m| matches!(m, Stmt::FnDef { name, .. } if name == "__init__")) {
        // `__init__` が無い: 基底が分からなければ引数を問わない、そうでなければ引数なし
        let params = if open { py_open_params() } else { Vec::new() };
        methods.push(py_method("__init__", params, Some("None".to_string()), false));
    }
    let mut body: Vec<Stmt> = fields
        .into_iter()
        .map(|(fname, ty)| Stmt::Field {
            src: None,
            name: fname,
            kind: FieldKind::Mut,
            type_ann: ty,
            default: None,
            access: Accessibility::Public,
        })
        .collect();
    body.extend(methods);
    let decorators = if open {
        vec![Expr::Str(
            format!("{PY_OPEN_MEMBERS_MARK}the class is decorated or inherits from a class outside this file").into(),
        )]
    } else {
        Vec::new()
    };
    hoisted.push(Stmt::ClassDef { dep: None,
        src: None,
        name,
        template_params: vec![],
        // 例外のクラスは、継承をたどって行き着く組み込みの例外を基底に持たせる（`except m.Err:` の型検査・
        // pandas_import_plan.md の 2-1）。同じファイルの基底のクラスも書く（派生を基底の型の引数に渡せる・
        // `fn f(mut a: z.Animal)` に `z.Puppy()`・3-1。メンバーは上で写した）。ほかのファイルの基底は `link_py_types` が
        // 修飾名で足す（`py_merge_outside_bases`）
        bases: py_exception_base(lines, &bases, 0)
            .into_iter()
            .chain(py_same_file_bases(lines, start, &bases, siblings))
            .collect(),
        base_args: vec![],
        decorators,
        body,
    });
    (hoisted, end)
}

/// `class` の行に書いた基底（`object` とキーワード引数 `metaclass=..` を除く・書いた綴り）。
fn py_header_bases(header: &str) -> Vec<String> {
    // PEP 695 の型引数（`class C[T: (int, str)](Base):`）は基底ではない。その中の括弧を基底の並びと取り違えない
    let header = py_header_after_type_params(header);
    match (header.find('('), header.rfind(')')) {
        (Some(o), Some(c)) if o < c => split_top_level(&header[o + 1..c], ',')
            .into_iter()
            .filter(|b| !b.is_empty() && *b != "object" && !b.contains('='))
            .map(|b| b.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

/// 基底の名前 `base` が指す同じファイルのクラスの `class` の行と、型の名前（入れ子の兄弟なら `Outer.Inner`・最上位なら素の名前）。
fn py_find_base(lines: &[&str], start: usize, base: &str, siblings: &PySiblings) -> Option<(usize, String)> {
    if let Some((line, q)) = siblings.get(base) {
        return Some((*line, q.clone()));
    }
    match py_find_class(lines, base) {
        Some(j) if j != start => Some((j, base.to_string())),
        _ => None,
    }
}

/// `class` の行 `start` のクラスのメンバーに、同じファイルの基底のメンバーを（基底の基底もたどって）足したもの。2 つ目は、
/// 同じファイルに無い基底（ライブラリのクラスなど）をどこかで継承しているか（メンバーの顔ぶれが分からない）。
///
/// 名前が重なれば派生が、基底どうしでは先に書いた基底が勝つ（CPython の MRO の近似）。`__init__` も受け継ぐ（Python と同じく、
/// 派生が `__init__` を書かなければ基底のものが使われる）。
/// ⚠ 以前は直接の基底のメンバーだけを写していたので、`class C(B)`・`class B(A)` の `C` に `A` のメソッドが無かった
///   （`c.show()` が `'C' has no member 'show'`・`Puppy(Dog(Animal))` の `__init__` が引数なし。pandas_import_plan.md 3-1）。
fn py_class_all_members(lines: &[&str], start: usize, depth: u32, siblings: &PySiblings) -> (PyClassMembers, bool) {
    use crate::ast::Stmt;
    let header = py_strip_comment(lines[start]).trim();
    let end = py_block_end(lines, start + 1, py_line_indent(lines[start]));
    let mut out = py_class_members(lines, start, end);
    let mut open = false;
    let bases = py_header_bases(header);
    for base in &bases {
        let bare = base.split('[').next().unwrap_or(base).trim();
        match py_find_base(lines, start, bare, siblings) {
            // ⚠ 深さの上限は循環（壊れたソース）の保険
            Some((b, _)) if depth < 20 => {
                // ⚠ 基底の基底は最上位のクラスから引く（基底が入れ子のクラスでも・近似）
                let (bm, base_open) = py_class_all_members(lines, b, depth + 1, &PySiblings::new());
                open |= base_open;
                for f in bm.fields {
                    py_add_field(&mut out.fields, f.0, f.1);
                }
                for m in bm.methods {
                    let Stmt::FnDef { name, .. } = &m else { continue };
                    if !out.methods.iter().any(|x| matches!(x, Stmt::FnDef { name: n, .. } if n == name)) {
                        out.methods.push(m);
                    }
                }
                open |= bm.open_body;
            }
            _ => open = true,
        }
    }
    (out, open)
}

/// 基底 `bases`（同じファイルのクラスはその基底もたどる）が行き着く組み込みの例外（`ValueError` など・Arrow の
/// `BUILTIN_EXCEPTIONS` にあるもの）。例外のクラスでなければ `None`。ほかのファイルの基底は `link_py_types` がたどる。
fn py_exception_base(lines: &[&str], bases: &[String], depth: u32) -> Option<String> {
    if depth > 20 {
        return None;
    }
    for b in bases {
        let bare = b.split('[').next().unwrap_or(b).trim();
        let last = bare.rsplit('.').next().unwrap_or(bare);
        if crate::builtin_names::is_builtin_exception(last) && (bare == last || bare == format!("builtins.{last}")) {
            return Some(last.to_string());
        }
        if let Some(j) = py_find_class(lines, bare) {
            let header = py_strip_comment(lines[j]).trim();
            let inner: Vec<String> = match (header.find('('), header.rfind(')')) {
                (Some(o), Some(c)) if o < c => split_top_level(&header[o + 1..c], ',')
                    .into_iter()
                    .filter(|x| !x.is_empty() && !x.contains('='))
                    .map(|x| x.to_string())
                    .collect(),
                _ => Vec::new(),
            };
            if let Some(found) = py_exception_base(lines, &inner, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

/// `bases`（`class` の行 `start` に書いた基底）のうち、同じファイルのクラス（型引数は外した名前）。
fn py_same_file_bases(lines: &[&str], start: usize, bases: &[String], siblings: &PySiblings) -> Vec<String> {
    bases
        .iter()
        .filter_map(|b| py_find_base(lines, start, b.split('[').next().unwrap_or(b).trim(), siblings).map(|(_, q)| q))
        .collect()
}

/// 同じファイルのトップレベルの `class name` の行。
pub(super) fn py_find_class(lines: &[&str], name: &str) -> Option<usize> {
    lines.iter().position(|l| py_line_indent(l) == 0 && py_parse_class_name(l.trim()).as_deref() == Some(name))
}

/// クラスの本体から集めたメンバー（`py_class_members`）。
struct PyClassMembers {
    /// （名前, 型）。注釈の無いものは `Any`
    fields: Vec<(String, String)>,
    methods: Vec<crate::ast::Stmt>,
    /// 入れ子のクラスの `class` の行と、デコレータが付いていたか（`py_class_stub_named` が持ち上げる）
    nested: Vec<(usize, bool)>,
    /// 本体に宣言でない文（`if` / `for` / `try` …）があるか。その中で定義した名前は読めないので、メンバーの顔ぶれが分からない
    open_body: bool,
}

/// 同じ名前の属性は、注釈のあるもの（`Any` でない型）を勝たせる。
fn py_add_field(fields: &mut Vec<(String, String)>, name: String, ty: String) {
    match fields.iter_mut().find(|(n, _)| *n == name) {
        Some(slot) => {
            if slot.1 == "Any" {
                slot.1 = ty;
            }
        }
        None => fields.push((name, ty)),
    }
}

/// `class` の行 `start` から `end` までの本体のメソッドと属性。
fn py_class_members(lines: &[&str], start: usize, end: usize) -> PyClassMembers {
    let mut out = PyClassMembers { fields: Vec::new(), methods: Vec::new(), nested: Vec::new(), open_body: false };
    let body_indent = lines[start + 1..end]
        .iter()
        .find(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .map(|l| py_line_indent(l))
        .unwrap_or(4);
    let mut decos: Vec<String> = Vec::new();
    // メソッドの（名前, 戻り値の注釈, 引数の配列）。`name = staticmethod(f)` の `f` を引く（下の `py_method_wrapper`）
    let mut defs: Vec<(String, Option<String>, String)> = Vec::new();
    // 本体を待っている `@overload` の各形（名前ごと・書いた順）
    let mut variants: Vec<(String, Vec<crate::ast::Stmt>)> = Vec::new();
    let mut i = start + 1;
    while i < end {
        let line = lines[i];
        let t = py_strip_comment(line).trim();
        if t.is_empty() || py_line_indent(line) != body_indent {
            i += 1;
            continue;
        }
        // `to_f = staticmethod(to_f)` / `parse = classmethod(parse)`（デコレータを使わない古い書き方）: 名前の付いたメソッドを
        // 静的メソッド・クラスメソッドとして足し直す。⚠ 以前は `to_f` が普通のメソッド（先頭の引数を `self` として外す）のままだった
        if let Some((alias, deco, target)) = py_method_wrapper(t) {
            if let Some((_, ret, params)) = defs.iter().find(|(n, _, _)| *n == target) {
                let ret_ty = Some(ret.as_deref().map(|r| py_type_to_arrow(py_unquote(r))).unwrap_or_else(|| "Any".to_string()));
                let params = py_params(params, deco == "classmethod").unwrap_or_else(py_open_params);
                out.methods.retain(|m| !matches!(m, crate::ast::Stmt::FnDef { name, .. } if *name == alias));
                out.fields.retain(|(n, _)| *n != alias);
                out.methods.push(py_method(&alias, params, ret_ty, true));
            }
            decos.clear();
            i += 1;
            continue;
        }
        if let Some(d) = t.strip_prefix('@') {
            decos.push(d.trim().to_string());
            i += 1;
            continue;
        }
        if t.starts_with("def ") || t.starts_with("async def ") {
            if let Some((mname, ret, params, body_line, _)) = py_parse_func_def(lines, i) {
                let body_end = py_block_end(lines, body_line, body_indent);
                for bl in &lines[body_line..body_end] {
                    for (n, ty) in py_self_attrs(py_strip_comment(bl).trim()) {
                        py_add_field(&mut out.fields, n, ty);
                    }
                }
                defs.push((mname.clone(), ret.clone(), params.clone()));
                let ret_ty = ret.as_deref().map(|r| py_type_to_arrow(py_unquote(r)));
                let is_static = decos.iter().any(|d| d == "staticmethod" || d == "classmethod");
                // `@classmethod` の先頭の引数（`cls`）は呼び出しで渡さない。`@staticmethod` は先頭も本物の引数。
                // ⚠ 以前は両方とも先頭を残していたので、`Box.of(v)` が `takes 2 argument(s)` の偽のエラーだった。
                let drops_first = !decos.iter().any(|d| d == "staticmethod");
                if decos.iter().any(|d| d == "property" || d == "functools.cached_property" || d == "cached_property") {
                    py_add_field(&mut out.fields, mname, ret_ty.unwrap_or_else(|| "Any".to_string()));
                } else if !decos.iter().any(|d| d.ends_with(".setter") || d.ends_with(".deleter")) {
                    let parsed = py_params(&params, drops_first).unwrap_or_else(py_open_params);
                    let ret_ty = if mname == "__init__" { Some("None".to_string()) } else { Some(ret_ty.unwrap_or_else(|| "Any".to_string())) };
                    let mut method = py_method(&mname, parsed, ret_ty, is_static);
                    if decos.iter().any(|d| d == "overload" || d.ends_with(".overload")) {
                        // `@overload` の形はモジュールの関数と同じく本体の中に入れ子で持つ（型検査が最初に当てはまる形を選ぶ・6-4）。
                        // ⚠ 以前は同じ名前の `def` を上書きしていたので、最後の形だけが残った
                        py_mark_overload(&mut method, &params);
                        match variants.iter_mut().find(|(n, _)| *n == mname) {
                            Some((_, vs)) => vs.push(method),
                            None => variants.push((mname.clone(), vec![method])),
                        }
                    } else {
                        if let Some(k) = variants.iter().position(|(n, _)| *n == mname) {
                            let (_, vs) = variants.remove(k);
                            if let crate::ast::Stmt::FnDef { body, .. } = &mut method {
                                *body = vs;
                            }
                        }
                        out.methods.retain(|m| !matches!(m, crate::ast::Stmt::FnDef { name, .. } if *name == mname));
                        out.methods.push(method);
                    }
                }
                decos.clear();
                i = body_end;
                continue;
            }
        }
        if t.starts_with("class ") {
            // 入れ子のクラス（`py_class_stub_named` が `Outer.Inner` として持ち上げる）
            out.nested.push((i, !decos.is_empty()));
            decos.clear();
            i = py_block_end(lines, i + 1, body_indent);
            continue;
        }
        // 宣言でない文（`if debug: level = 10`）: その中の名前は読まないので、クラスを開いておく（無い名前をエラーにしない）
        if ["if ", "for ", "while ", "try:", "with ", "match ", "async for ", "async with "].iter().any(|k| t.starts_with(k)) {
            out.open_body = true;
            decos.clear();
            i = py_block_end(lines, i + 1, body_indent);
            continue;
        }
        // クラス本体の属性: `name: T = …` / `name: T` / `name = …`
        if let Some((n, ty)) = py_attr_decl(t) {
            py_add_field(&mut out.fields, n, ty);
        }
        decos.clear();
        i += 1;
    }
    // 本体の無い `@overload`（`.pyi` は形だけを書く）: モジュールの関数と同じく、最後の形を本体の代わりにする
    for (mname, vs) in variants {
        let Some(mut method) = vs.last().cloned() else { continue };
        let rets: Vec<String> = vs
            .iter()
            .filter_map(|v| if let crate::ast::Stmt::FnDef { return_type, .. } = v { return_type.clone() } else { None })
            .collect();
        if let crate::ast::Stmt::FnDef { return_type, decorators, body, .. } = &mut method {
            *return_type = Some(union_of(rets));
            decorators.clear();
            *body = vs;
        }
        out.methods.retain(|m| !matches!(m, crate::ast::Stmt::FnDef { name, .. } if *name == mname));
        out.methods.push(method);
    }
    out
}

/// クラス本体の 1 行が `name = staticmethod(f)` / `name = classmethod(f)` なら（`name`, `staticmethod` か `classmethod`, `f`）。
fn py_method_wrapper(t: &str) -> Option<(String, &'static str, String)> {
    let (lhs, rhs) = t.split_once('=')?;
    let alias = lhs.trim();
    let rhs = rhs.trim();
    if rhs.starts_with('=') || alias.is_empty() || !alias.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let (deco, rest) = [("staticmethod", "staticmethod("), ("classmethod", "classmethod(")]
        .into_iter()
        .find_map(|(d, p)| rhs.strip_prefix(p).map(|r| (d, r)))?;
    let target = rest.strip_suffix(')')?.trim();
    (!target.is_empty() && target.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| (alias.to_string(), deco, target.to_string()))
}

/// メソッドの本体の 1 行の `self.name: T = …` / `self.name = …`（`self.a, self.b = …` も）の（名前, 型）。
fn py_self_attrs(t: &str) -> Vec<(String, String)> {
    if !t.starts_with("self.") {
        return Vec::new();
    }
    // 最初の `=`（`==` / `<=` / `>=` / `!=` / `+=` などではない）の前が代入の対象
    let bytes = t.as_bytes();
    let mut eq = None;
    let mut depth = 0i32;
    for (k, &b) in bytes.iter().enumerate() {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'=' if depth == 0 => {
                let prev = if k > 0 { bytes[k - 1] } else { b' ' };
                let next = bytes.get(k + 1).copied().unwrap_or(b' ');
                if next != b'=' && !b"=<>!+-*/%&|^@:".contains(&prev) {
                    eq = Some(k);
                    break;
                }
                if next == b'=' {
                    return Vec::new();
                }
            }
            _ => {}
        }
    }
    let Some(eq) = eq else { return Vec::new() };
    let target = t[..eq].trim();
    // `self.name: T`（注釈つきは 1 つだけ）
    if let Some((lhs, ann)) = target.split_once(':') {
        let n = lhs.trim().strip_prefix("self.").unwrap_or("");
        if !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return vec![(n.to_string(), py_type_to_arrow(py_unquote(ann.trim())))];
        }
        return Vec::new();
    }
    split_top_level(target, ',')
        .into_iter()
        .filter_map(|part| {
            let n = part.trim().strip_prefix("self.")?;
            (!n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_')).then(|| (n.to_string(), "Any".to_string()))
        })
        .collect()
}

/// 境界（`py_to_tl`）で Arrow の数になるクラスなら、型スタブで読み替える型（pandas_import_plan.md の 6-11）。`body` は基底の
/// メンバーを写したクラスの本体。
///
/// - 容器でない（`__len__` を持たない）クラスで `__index__` を持つもの（numpy の `int64` の型スタブのクラス）は `int`: 長さを持たず
///   `__index__` が成功するオブジェクトは必ず Arrow の `int` になる（`py_to_tl` と同じ規則。numpy の数は `__getitem__` を持つが `__len__` は
///   持たない）。
/// - そうでなく `__float__` / `__complex__` / `__int__` を持つもの（numpy の浮動小数点数・真偽のクラス）は `Any`: Python の `float` の派生
///   （`float64`）は Arrow の `float` になるが、ほか（`float32`）は Python のオブジェクトのまま届き、型スタブからは分からない。
/// - 容器（numpy の `ndarray`。0 次元の配列のために `__index__` も持つ）とそれ以外は読み替えない（クラスの型）。
pub(super) fn py_numeric_class(body: &[crate::ast::Stmt]) -> Option<&'static str> {
    let has = |n: &str| body.iter().any(|m| matches!(m, crate::ast::Stmt::FnDef { name, .. } if name == n));
    if has("__len__") {
        return None;
    }
    if has("__index__") {
        return Some("int");
    }
    (has("__float__") || has("__complex__") || has("__int__")).then_some("Any")
}
