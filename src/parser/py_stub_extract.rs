// parser/py_stub_extract.rs — Python ソース（`.py` / `.pyi`）から型スタブを**行ベース**で抽出する。
//
// # なぜ独立したモジュールなのか
//
// 元は `parser/imports/mod.rs` の中にあったが、そこは `editor` feature では
// 拡張用の構文だけを読む実装（`imports_editor.rs`・削除済み）に差し替えられて**丸ごと消える**
// モジュールだった。そのため VS Code 拡張（wasm）からも使えるようにここへ出した。
// （今は拡張も `parser/imports/` を使う・editor_import_resolution_plan.md 3-2。）
//
// ⚠ ここは 1 行ずつ見るだけの近似抽出で、本物の Python パーサは使わない。以前は rustpython で Python のソースを
//    Arrow の文へ変換する変換器があり、ここはその取りこぼしを補う側だった（変換器は
//    pandas_import_plan.md の 3-3 で消した。Python のコードは CPython が走らせる）。
//
// ⚠ CLI もエディタも Python のモジュールの型は**この抽出器だけ**で取る（`py_modules.rs`）ので、取れる型は同じ
//    （`compare_wasm_frontend.ps1` が守る不変条件）。

mod classes;
mod type_text;

use classes::{py_class_stub, py_find_class, py_numeric_class};
use type_text::{next_type_word, py_bracket_end, py_class_like_name, py_replace_type_word, py_type_to_arrow, union_of};
use super::types::split_top_level;
pub(crate) use type_text::{py_expand_aliases, py_type_aliases, PyTypeAlias};

/// Python ソースから型スタブを直接抽出する。
///
/// 規則（ffi_value_exchange_plan.md 7-27・利用者の決定）: **型を付けるのは注釈・スタブファイル（`.pyi`）があるものと、
/// クラスのコンストラクタ（`__init__`）の戻り値だけ**。それ以外は `Any`（Arrow では明示のダウンキャストを求める）。
///
/// - トップレベルの `def` / `async def` → 関数の宣言（`Stmt::FnDef`・`py_function`）。引数と戻り値は注釈どおり、注釈の
///   無いものは `Any`、既定値のある引数は省略できる。`*args` / `**kwargs` を持つ関数は引数を検査しない（7-30）
///   ⚠ 以前は `Stmt::Let(名前, "function->戻り値")` で仮引数を持たず、引数の数も型も検査されなかった。また注釈の無い
///     関数の `return` のリテラルから戻り値を推し量っていた（`return 1` → `int`。注釈でもスタブでもないので 7-27 で `Any` に）
/// - トップレベルの `class` → クラスの宣言（`Stmt::ClassDef`・`py_class_stub`）。コンストラクタで作った値はこのクラスの型
///   （`pc.Box`）で、メソッドの引数・戻り値と属性は注釈どおり、注釈の無いものは `Any`
///   ⚠ 以前は `function->Any`（作った値が `Any` で、属性もメソッドも使えなかった）。タスク 7.8 で「クラス名を戻り値の型に
///     すると、メンバーの表が無いので嘘の型になる」として `Any` にした経緯がある。今はメンバーの表（メソッドと属性）を
///     スタブに書くので、名前だけの型にはならない
///
/// ⚠⚠ **`Unresolved` にしてはいけない。** `type_check/stmt/check.rs` の `Stmt::Import` に
/// 先人の実測記録がある: `editor` ビルドで未知メンバを `Any` にすると
/// `OperationOnAny` の偽陽性が出る。2 つの「判らない」を混同しないこと:
/// **解決を試みていない**（editor・未読込）は `Unresolved`、
/// **解決を試みたが外部言語なので判らない**は `Any`。ここは後者。
/// - 複数行シグネチャ（ブラケット深さを追跡）に対応
/// - `_` で始まるプライベート関数は除外
///
/// ⚠ テストだけが使う（1 つのファイルだけの型）。`import[py]` の型スタブは、たどって宣言を足してから `Any` にする
///   （[`extract_py_type_stubs_raw`]・`py_modules.rs` の `link_py_types`・pandas_import_plan.md の 1-3）。
#[cfg(test)]
pub(crate) fn extract_py_type_stubs(source: &str) -> Vec<crate::ast::Stmt> {
    let mut stmts = extract_py_type_stubs_raw(source);
    py_unknown_types_to_any(&mut stmts, &py_type_aliases(source));
    stmts
}

/// [`extract_py_type_stubs`] の、このファイルが宣言していない型の名前を `Any` にする**前**の宣言（pandas_import_plan.md の 1-3）。
///
/// `import[py]` の型スタブは、再エクスポートと注釈のよそのクラスをたどって宣言を足してから `Any` にする
/// （`py_modules.rs` の `link_py_types`）。先に `Any` にすると、よそのモジュールのクラスの名前が消える。
pub(crate) fn extract_py_type_stubs_raw(source: &str) -> Vec<crate::ast::Stmt> {
    let lines: Vec<&str> = source.lines().collect();
    let mut stmts: Vec<crate::ast::Stmt> = Vec::new();
    let mut i = 0usize;
    // 直前にトップレベルのデコレータ（`@dataclass` など）があったか
    let mut decorated = false;
    // 直前のデコレータに `@overload` があったか（pandas_import_plan.md の 1-3）。
    // ⚠ `@overload` の宣言は型の検査器向けの別の形で、実行時に呼ばれるのは本体（`@overload` の無い同じ名前の `def`）だけ。
    //   各形は、その名前の本体の宣言の**本体の中**に入れ子で持たせる（[`PY_OVERLOAD_MARK`]）。型検査は `m.f(..)` の
    //   呼び出しで、CPython の型の検査器と同じく最初に当てはまる形を選ぶ（`read_csv(path)` は `DataFrame`）。
    //   モジュールの宣言として並べないのは、同じ名前の関数を増やすと Arrow の多重定義の解決（直接の呼び出し）に乗るため。
    let mut overloaded = false;
    // 本体を待っている `@overload` の各形（名前ごと・書いた順）
    let mut variants: Vec<(String, Vec<crate::ast::Stmt>)> = Vec::new();

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let trimmed = trimmed.trim_end();

        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }

        let line_indent = py_line_indent(line);
        if line_indent > 0 {
            // トップレベルの宣言の中身（`py_class_stub` / `py_block_end` が読み飛ばす）か、トップレベルの文の続き
            i += 1;
            continue;
        }
        if trimmed.starts_with('@') {
            decorated = true;
            let deco = trimmed[1..].split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or("");
            if deco == "overload" || deco.ends_with(".overload") {
                overloaded = true;
            }
            i += 1;
            continue;
        }

        // トップレベルの class 定義（7-27）
        // ⚠ スタブ（`.ars`）を読んだ C# / JS のクラスは**通常の Arrow 宣言**として別経路で登録されるので、ここを通らない。
        if py_parse_class_name(trimmed).is_some() {
            let (decls, next) = py_class_stub(&lines, i, decorated);
            stmts.extend(decls);
            decorated = false;
            overloaded = false;
            i = next;
            continue;
        }

        // 関数定義（トップレベルのみ対象）
        if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
            decorated = false;
            let is_variant = std::mem::replace(&mut overloaded, false);
            if let Some((name, ret_ann, params_text, body_line, func_indent)) =
                py_parse_func_def(&lines, i)
            {
                if !name.starts_with('_') {
                    // 注釈の無い戻り値・引数は `Any`（7-27・7-30・注釈かスタブファイルがあるものだけに型を付ける）
                    let arrow_ret = match ret_ann {
                        Some(ann) => py_type_to_arrow(py_unquote(&ann)),
                        None => "Any".to_string(),
                    };
                    let params = py_params(&params_text, false).unwrap_or_else(py_open_params);
                    let mut f = py_function(&name, params, arrow_ret);
                    if is_variant {
                        // `@overload` の形: フラグと、`Literal[..]` の引数の値を付けて、本体を待つ
                        py_mark_overload(&mut f, &params_text);
                        match variants.iter_mut().find(|(n, _)| *n == name) {
                            Some((_, vs)) => vs.push(f),
                            None => variants.push((name.clone(), vec![f])),
                        }
                    } else {
                        // 本体: 待っていた形を本体の中に入れる
                        if let Some(k) = variants.iter().position(|(n, _)| *n == name) {
                            let (_, vs) = variants.remove(k);
                            if let crate::ast::Stmt::FnDef { body, .. } = &mut f {
                                *body = vs;
                            }
                        }
                        stmts.push(f);
                    }
                }
                i = py_block_end(&lines, body_line, func_indent);
                continue;
            }
        }

        // 注釈のあるモジュールの大域変数（`version: str` / `maxsize: int = ...`・pandas_import_plan.md の 1-4）。
        // ⚠ 注釈の無い `x = ..` は拾わない（型が分からない。名前の無いメンバーと同じく `Any`）
        if let Some((name, ty)) = py_module_global(py_strip_comment(trimmed).trim()) {
            stmts.push(crate::ast::Stmt::Let(name, Some(ty), crate::ast::Expr::None, crate::token::Span::unknown()));
        }

        decorated = false;
        overloaded = false;
        i += 1;
    }

    // 本体の無い `@overload`（`.pyi` は形だけを書く）: 最後の形を本体の代わりにし、戻り値はすべての形の戻り値を合わせたもの
    for (_, vs) in variants {
        let Some(crate::ast::Stmt::FnDef { name, params, .. }) = vs.last().cloned() else { continue };
        let rets: Vec<String> = vs
            .iter()
            .filter_map(|v| if let crate::ast::Stmt::FnDef { return_type, .. } = v { return_type.clone() } else { None })
            .collect();
        let mut f = py_function(&name, params, union_of(rets));
        if let crate::ast::Stmt::FnDef { body, .. } = &mut f {
            *body = vs;
        }
        stmts.push(f);
    }

    stmts
}

/// よそのモジュールから写したクラスに付けるフラグ（クラスの宣言のデコレータ・`py-home: numpy.ndarray`）。宣言したモジュールで修飾した
/// 名前（家）を持つ。型検査は同じ家のクラスを 1 つの型にする（`TypeRegistry::py_class_rep`・pandas_import_plan.md の 6-12）。
/// ⚠ メンバーの顔ぶれを開くフラグではない（デコレータとして数えない・`is_py_marker_decorator`）。
pub(crate) const PY_HOME_MARK: &str = "py-home: ";

/// クラスのデコレータのフラグ（[`PY_HOME_MARK`]）なら、その家の名前。
pub(crate) fn py_home_of(decorators: &[crate::ast::Expr]) -> Option<&str> {
    decorators.iter().find_map(|d| match d {
        crate::ast::Expr::Str(s) => s.strip_prefix(PY_HOME_MARK),
        _ => None,
    })
}

/// デコレータが型スタブのフラグ（[`PY_HOME_MARK`]）で、本物のデコレータではないか。
pub(crate) fn is_py_marker_decorator(d: &crate::ast::Expr) -> bool {
    matches!(d, crate::ast::Expr::Str(s) if s.starts_with(PY_HOME_MARK))
}

/// `@overload` の形に付けるフラグ（本体の宣言の本体の中の入れ子の宣言のデコレータ）。型検査が呼び出しで形を選ぶ（1-3）。
pub(crate) const PY_OVERLOAD_MARK: &str = "py-overload";

/// `@overload` の形（関数・メソッドの本体の中に入れ子で持つ）か。
pub(crate) fn is_py_overload_variant(st: &crate::ast::Stmt) -> bool {
    matches!(st, crate::ast::Stmt::FnDef { decorators, .. }
        if decorators.iter().any(|d| matches!(d, crate::ast::Expr::Str(s) if &**s == PY_OVERLOAD_MARK)))
}

/// 宣言 `f` に `@overload` の形のフラグと、`Literal[..]` の引数の値を付ける（`params_text` は引数の配列の字句）。
fn py_mark_overload(f: &mut crate::ast::Stmt, params_text: &str) {
    if let crate::ast::Stmt::FnDef { decorators, .. } = f {
        decorators.push(crate::ast::Expr::Str(PY_OVERLOAD_MARK.into()));
        for (pname, value) in py_literal_params(params_text) {
            decorators.push(crate::ast::Expr::Str(format!("{PY_LITERAL_MARK}{pname}={value}").into()));
        }
    }
}

/// `@overload` の形の `Literal[..]` の引数のフラグ（`py-literal:iterator=True`）。値の 1 つだけの `Literal` だけを書く。
pub(crate) const PY_LITERAL_MARK: &str = "py-literal:";

/// 引数の配列（`def f(` と `)` の間）から、`Literal[X]`（値が 1 つ）と注釈した引数の（名前, 値の綴り）。
fn py_literal_params(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in split_top_level(text, ',') {
        let decl = split_top_level(part.trim(), '=').first().map(|d| d.trim().to_string()).unwrap_or_default();
        let Some((name, ann)) = decl.split_once(':') else { continue };
        let ann = ann.trim();
        let inner = ann
            .strip_prefix("Literal[")
            .or_else(|| ann.strip_prefix("typing.Literal["))
            .and_then(|r| r.strip_suffix(']'));
        if let Some(inner) = inner {
            let values = split_top_level(inner, ',');
            if values.len() == 1 {
                out.push((name.trim().to_string(), values[0].trim().to_string()));
            }
        }
    }
    out
}

/// トップレベルのクラスのうち、**このファイルに無い基底**を持つものの、その基底の名前（書いた綴り・`indexing.IndexingMixin` など）。
/// `py_class_stub` はこの基底のメンバーを知らないので、クラスを開いておく（メンバーを検査しない）。`import[py]` の型スタブは
/// これをたどって基底のメンバーを写す（`py_modules.rs` の `link_py_types`・pandas_import_plan.md の 1-3）。
pub(crate) fn py_class_outside_bases(source: &str) -> std::collections::HashMap<String, Vec<String>> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = std::collections::HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        if py_line_indent(line) != 0 {
            continue;
        }
        let header = py_strip_comment(line).trim();
        let Some(name) = py_parse_class_name(header) else { continue };
        let bases: Vec<String> = match (header.find('('), header.rfind(')')) {
            (Some(o), Some(c)) if o < c => split_top_level(&header[o + 1..c], ',')
                .into_iter()
                .filter(|b| !b.is_empty() && *b != "object" && !b.contains('='))
                .filter(|b| !matches!(py_find_class(&lines, b), Some(j) if j != i))
                .map(|b| b.to_string())
                .collect(),
            _ => Vec::new(),
        };
        if !bases.is_empty() {
            out.insert(name, bases);
        }
    }
    out
}

/// クラスの宣言 `class` に、ほかのファイルの基底 `base` のメンバーを写す（派生に同じ名前があれば派生が勝つ・`py_class_stub` が
/// 同じファイルの基底にしているのと同じ規則）。⚠ `__init__` は写さない（派生は必ず `__init__` を持つ。書いていなければ
/// `py_class_stub` が引数を問わないものを置いている）。
pub(crate) fn py_merge_base_members(class: &mut crate::ast::Stmt, base: &crate::ast::Stmt) {
    use crate::ast::Stmt;
    let (Stmt::ClassDef { body, .. }, Stmt::ClassDef { body: base_body, .. }) = (class, base) else { return };
    let member = |s: &Stmt| match s {
        Stmt::FnDef { name, .. } | Stmt::Field { name, .. } => Some(name.clone()),
        _ => None,
    };
    let have: std::collections::HashSet<String> = body.iter().filter_map(member).collect();
    let inherited: Vec<Stmt> = base_body
        .iter()
        .filter(|s| member(s).is_some_and(|n| n != "__init__" && !have.contains(&n)))
        .cloned()
        .collect();
    body.splice(0..0, inherited);
}

/// 型スタブの型の中で、**このファイルがクラスとして宣言していない大文字始まりの名前**を `Any` にする（7-30）。
/// Python の注釈は型の別名（`numpy.typing.ArrayLike`）やほかのモジュールのクラスを名前で書けるが、スタブはその中身を
/// 知らないので、Arrow の型としては検査できない（利用者の決定: 型を付けるのは注釈・スタブで型が分かるものだけ）。
/// ⚠ 以前は大文字始まりの名前をそのままクラスの型にしていたので、引数に型を付けた 7-30 で `plt.pie([..])` が
///   `expects 'ArrayLike' but got 'list'` の偽の静的エラーになった。
/// `.py` の抽出（`extract_py_type_stubs`）と `.pyi` の変換（`build_py_type_body`）の両方の結果に使う。
pub(crate) fn py_unknown_types_to_any(
    stmts: &mut [crate::ast::Stmt],
    aliases: &std::collections::HashMap<String, PyTypeAlias>,
) {
    use crate::ast::Stmt;
    // このモジュール（とたどって足した宣言）のクラスと protocol（6-9）
    let known: std::collections::HashSet<String> = stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, .. } | Stmt::ProtocolDef { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let protocols: std::collections::HashSet<String> = stmts
        .iter()
        .filter_map(|s| if let Stmt::ProtocolDef { name, .. } = s { Some(name.clone()) } else { None })
        .collect();
    // 境界で Arrow の数になるクラス（numpy の符号つき整数のクラスは `int`・浮動小数点数のクラスは `Any`・6-11）
    let numeric: std::collections::HashMap<String, &'static str> = stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, body, .. } => py_numeric_class(body).map(|t| (name.clone(), t)),
            _ => None,
        })
        .collect();
    // 型の別名は先に展開する（6-10）
    let fix =
        |t: &mut String| *t = py_type_names_to_any(&py_expand_aliases(t, aliases, 0), &known, &protocols, &numeric);
    /// 関数の注釈に `fix` を当てる。⚠ 本体の中の `@overload` の各形も同じ（以前は本体の宣言だけで、`np.argmax(a)` が形の
    /// `a: ArrayLike` と照合されて偽のエラーになった・pandas_import_plan.md の 6-2）。
    fn fix_fn(st: &mut Stmt, fix: &dyn Fn(&mut String)) {
        let Stmt::FnDef { params, return_type, body, .. } = st else { return };
        for p in params.iter_mut() {
            if let Some(t) = p.type_ann.as_mut() {
                fix(t);
                // 別名（`Point = tuple[float, float]`）を展開した後で広げる
                *t = type_text::py_param_type(t);
            }
        }
        if let Some(t) = return_type.as_mut() {
            fix(t);
        }
        for v in body.iter_mut() {
            fix_fn(v, fix);
        }
    }
    for st in stmts.iter_mut() {
        match st {
            Stmt::FnDef { .. } => fix_fn(st, &fix),
            // protocol の本体の中では、その型変数（`Protocol[_T_co]` の `_T_co`）も型の名前（6-9）
            Stmt::ProtocolDef { template_params, body, .. } => {
                let mut scope = known.clone();
                scope.extend(template_params.iter().map(|p| p.name.clone()));
                let fix_p = |t: &mut String| {
                    *t = py_type_names_to_any(&py_expand_aliases(t, aliases, 0), &scope, &protocols, &numeric)
                };
                for m in body.iter_mut() {
                    match m {
                        Stmt::FnDef { .. } => fix_fn(m, &fix_p),
                        Stmt::Field { type_ann, .. } => fix_p(type_ann),
                        _ => {}
                    }
                }
            }
            Stmt::ClassDef { name, body, .. } => {
                // `typing.Self` はこのクラス（基底から写したメンバーなら写した先・PEP 673）。⚠ 以前は `Self` のまま残り、
                //   `df.head()` の型が中身の無い `Self` になっていた（pandas_import_plan.md の 1-3）。
                let this = name.clone();
                let self_to_class = |t: &mut String| *t = py_replace_type_word(t, "Self", &this);
                for m in body.iter_mut() {
                    match m {
                        Stmt::FnDef { .. } => fix_fn(m, &|t: &mut String| {
                            self_to_class(t);
                            fix(t);
                        }),
                        Stmt::Field { type_ann, .. } => {
                            self_to_class(type_ann);
                            fix(type_ann)
                        }
                        _ => {}
                    }
                }
            }
            Stmt::Let(_, Some(t), _, _) => fix(t),
            _ => {}
        }
    }
}

/// 型の字句の中の、知らないクラスらしい名前（大文字・`_` で始まる・`a.B`）を `Any` にする（`py_unknown_types_to_any`）。Arrow の
/// 型の構成子（`Union` / `Option` / `Any` / `None` …）・組み込みの protocol・`known` の名前と、小文字の素の名前（`int` など
/// Arrow の型の名前）は残す。知らない名前の型引数つき（`Callable[..]` / `Literal[..]` / 写していないクラス `Box[int]`）は
/// **型引数ごと** `Any`（6-9）。`known` のクラス（protocol でない名前）の型引数は落とす（`Box[int]` は `Box`。Python の総称の
/// クラスは Arrow のテンプレートではない・6-11 で扱う）。`protocols` の型引数は残す。
///
/// `numeric` は境界で Arrow の数になるクラスの読み替え（[`py_numeric_class`]・6-11）。修飾した名前（`np.ndarray`）は、写した
/// クラスの名前（`ndarray`）で引く（よそのクラスは短い名前で写す・`link_py_types`）。
fn py_type_names_to_any(
    ty: &str,
    known: &std::collections::HashSet<String>,
    protocols: &std::collections::HashSet<String>,
    numeric: &std::collections::HashMap<String, &'static str>,
) -> String {
    const ARROW_TYPE_NAMES: &[&str] = &["Any", "None", "Union", "Option", "Intersection", "Result", "Self", "Undefined"];
    // 修飾した名前は、知らなければ最後の部分（写したクラスの名前）で引く
    let resolve = |word: &str| -> String {
        if word.contains('.') && !known.contains(word) {
            let last = word.rsplit('.').next().unwrap_or(word);
            if known.contains(last) {
                return last.to_string();
            }
        }
        word.to_string()
    };
    let keep = |word: &str| {
        !py_class_like_name(word)
            || ARROW_TYPE_NAMES.contains(&word)
            || known.contains(word)
            || crate::builtin_names::is_builtin_protocol(word)
    };
    let chars: Vec<char> = ty.chars().collect();
    let mut out = String::with_capacity(ty.len());
    let mut i = 0;
    while let Some(word) = next_type_word(&chars, &mut i, &mut out) {
        let word = resolve(&word);
        if keep(&word) {
            let is_class = known.contains(&word) && !protocols.contains(&word);
            out.push_str(numeric.get(&word).copied().unwrap_or(word.as_str()));
            if is_class {
                i = py_bracket_end(&chars, i);
            }
            continue;
        }
        out.push_str("Any");
        // 知らない名前の型引数（`[...]`）は読み飛ばす（`Any[int]` にしない）
        i = py_bracket_end(&chars, i);
    }
    out
}

/// `start` から読んで、インデントが `indent` 以下の（空でもコメントでもない）行の位置。ブロックの終わり。
fn py_block_end(lines: &[&str], start: usize, indent: usize) -> usize {
    let mut i = start;
    while i < lines.len() {
        let t = lines[i].trim();
        if !t.is_empty() && !t.starts_with('#') && py_line_indent(lines[i]) <= indent {
            break;
        }
        i += 1;
    }
    i
}

/// 組み込みの例外の名前（`ValueError` など・Arrow の `BUILTIN_EXCEPTIONS`）か。
pub(crate) fn is_builtin_exception_name(name: &str) -> bool {
    crate::builtin_names::is_builtin_exception(name)
}

/// クラス本体の 1 行が属性の宣言なら（名前, 型）。`name: T = …` / `name: T` は T、`name = …` は `Any`。
fn py_attr_decl(t: &str) -> Option<(String, String)> {
    let ident_end = t.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(t.len());
    let name = &t[..ident_end];
    if name.is_empty() || !name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') {
        return None;
    }
    if matches!(name, "pass" | "return" | "if" | "for" | "while" | "with" | "try" | "import" | "from" | "del" | "assert" | "raise") {
        return None;
    }
    let rest = t[ident_end..].trim_start();
    if let Some(ann_rest) = rest.strip_prefix(':') {
        let ann = match split_top_level(ann_rest, '=').first() {
            Some(a) => a.trim().to_string(),
            None => return None,
        };
        if ann.is_empty() {
            return None;
        }
        return Some((name.to_string(), py_type_to_arrow(py_unquote(&ann))));
    }
    if rest.starts_with('=') && !rest.starts_with("==") {
        return Some((name.to_string(), "Any".to_string()));
    }
    None
}

/// トップレベルの 1 行が注釈のある大域変数（`name: T` / `name: T = …`）なら（名前, 型）。`_` で始まる名前は拾わない
/// （関数と同じ）。⚠ `else: x = 1` のような 1 行の複合文を大域変数と読まないよう、Python の予約語で始まる行は除く。
fn py_module_global(t: &str) -> Option<(String, String)> {
    const KEYWORDS: &[&str] = &[
        "else", "elif", "except", "finally", "try", "if", "for", "while", "with", "match", "case", "class", "def",
        "async", "lambda", "global", "nonlocal", "return", "yield", "await", "not", "pass", "del", "assert", "raise",
        "import", "from",
    ];
    let ident_end = t.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(t.len());
    let name = &t[..ident_end];
    if name.starts_with('_') || KEYWORDS.contains(&name) || !t[ident_end..].trim_start().starts_with(':') {
        return None;
    }
    py_attr_decl(t)
}

/// 注釈の文字列（前方参照の `"Box"`）の引用符を外す。
fn py_unquote(a: &str) -> &str {
    let a = a.trim();
    a.strip_prefix('"').and_then(|x| x.strip_suffix('"'))
        .or_else(|| a.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
        .unwrap_or(a)
}

/// 引数を問わないシグネチャ（`*args, **kwargs`）。
fn py_open_params() -> Vec<crate::ast::Param> {
    vec![
        crate::ast::Param {
            name: crate::ast::PY_KWARGS_PARAM.to_string(),
            mutable: false,
            type_ann: Some("dict[str, Any]".to_string()),
            default: None,
            variadic: false,
        },
        crate::ast::Param { name: "...".to_string(), mutable: false, type_ann: Some("list[Any]".to_string()), default: None, variadic: true },
    ]
}

/// Python の引数の配列（`(` と `)` の間）を Arrow の仮引数にする。`with_self` なら先頭（`self` / `cls`）を外す。
/// 注釈の無い引数は `Any`、既定値のある引数は省略できる。`*args` は可変長（末尾）、`**kwargs` は `PY_KWARGS_PARAM`。
/// 読めない形なら `None`（呼び出し側は引数を問わないシグネチャにする）。
fn py_params(text: &str, with_self: bool) -> Option<Vec<crate::ast::Param>> {
    use crate::ast::Param;
    let mut params: Vec<Param> = Vec::new();
    let mut kwargs: Option<Param> = None;
    let mut varargs: Option<Param> = None;
    let mut first = true;
    for part in split_top_level(text, ',') {
        let part = part.trim();
        if part.is_empty() || part == "/" || part == "*" {
            continue;
        }
        if first && with_self {
            first = false;
            continue;
        }
        first = false;
        if part.starts_with("**") {
            kwargs = Some(Param {
                name: crate::ast::PY_KWARGS_PARAM.to_string(),
                mutable: false,
                type_ann: Some("dict[str, Any]".to_string()),
                default: None,
                variadic: false,
            });
            continue;
        }
        if part.starts_with('*') {
            varargs = Some(Param { name: "...".to_string(), mutable: false, type_ann: Some("list[Any]".to_string()), default: None, variadic: true });
            continue;
        }
        let pieces = split_top_level(part, '=');
        let decl = pieces.first()?.trim();
        let has_default = pieces.len() > 1;
        let (pname, ann) = match decl.split_once(':') {
            Some((n, a)) => (n.trim(), Some(a.trim())),
            None => (decl, None),
        };
        if pname.is_empty() || !pname.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return None;
        }
        // ⚠ `*args` の後の引数はキーワード専用だが、Arrow の仮引数にはフラグが無く、位置引数が先に束縛される。`a.resize(5)`（`*new_shape,
        // refcheck: bool = ...`）の `5` を `bool` と照合して偽のエラーになったので、型を見ない（pandas_import_plan.md の 6-3）
        let ty = if varargs.is_some() {
            "Any".to_string()
        } else {
            ann.map(|a| py_type_to_arrow(py_unquote(a))).unwrap_or_else(|| "Any".to_string())
        };
        // 既定値の式は型スタブでは使わない（省略できることだけを表す）。型の合わない `None` を書くと型検査が既定値を
        // 疑うので、`Any` の値として `None` を置く（`Option` でない注釈なら型を `Any` に広げない）
        params.push(Param {
            name: pname.to_string(),
            mutable: false,
            type_ann: Some(ty),
            default: has_default.then_some(crate::ast::Expr::None),
            variadic: false,
        });
    }
    params.extend(kwargs);
    params.extend(varargs);
    Some(params)
}

/// 型スタブのトップレベルの関数の宣言（本体は空・7-30）。
fn py_function(name: &str, params: Vec<crate::ast::Param>, ret: String) -> crate::ast::Stmt {
    crate::ast::Stmt::FnDef { dep: None,
        src: None,
        name: name.to_string(),
        template_params: vec![],
        params,
        return_type: Some(ret),
        body: vec![],
        is_abstract: false,
        is_static: false,
        is_class_method: false,
        decorators: vec![],
        access: crate::ast::Accessibility::Public,
    }
}

/// 型スタブのメソッドの宣言（本体は空・`self` は不変）。
fn py_method(name: &str, params: Vec<crate::ast::Param>, ret: Option<String>, is_static: bool) -> crate::ast::Stmt {
    use crate::ast::{Accessibility, Param, Stmt};
    let mut all = Vec::new();
    if !is_static {
        all.push(Param { name: "self".to_string(), mutable: false, type_ann: None, default: None, variadic: false });
    }
    all.extend(params);
    Stmt::FnDef { dep: None,
        src: None,
        name: name.to_string(),
        template_params: vec![],
        params: all,
        return_type: ret,
        body: vec![],
        is_abstract: false,
        is_static,
        is_class_method: false,
        decorators: vec![],
        access: Accessibility::Public,
    }
}

/// 行の先頭インデント幅（スペース/タブ数）を返す。
fn py_line_indent(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// `class` の行の、クラス名と PEP 695 の型引数（`class Box[T: int]`）の後ろ（基底の並びから）。型引数が無ければクラス名の後ろ。
fn py_header_after_type_params(header: &str) -> &str {
    let Some(rest) = header.strip_prefix("class ") else { return header };
    let rest = rest.trim_start();
    let name_end = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
    let after = &rest[name_end..];
    match py_type_param_list(after) {
        Some((_, next)) => &after[next..],
        None => after,
    }
}

/// `class` の行の PEP 695 の型引数の名前（`class Box[T: int, U]` の `T`・`U`）。無ければ空。
fn py_header_type_params(header: &str) -> Vec<String> {
    let Some(rest) = header.strip_prefix("class ") else { return Vec::new() };
    let rest = rest.trim_start();
    let name_end = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
    py_type_param_list(&rest[name_end..]).map(|(names, _)| names).unwrap_or_default()
}

/// `class Foo` や `class Foo(Base):` からクラス名を取り出す。
fn py_parse_class_name(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix("class ")?;
    let name_end = rest
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    if name.is_empty() { None } else { Some(name.to_string()) }
}

/// PEP 695 の型引数の並び（`[T: int, *Ts, **P]`）。`text` は `[` で始まる。型引数の名前と、対応する `]` の次の位置を返す。
///
/// ⚠ 制約の組（`[T: (int, str)]`）や既定値（PEP 696 の `[T = int]`）の中の括弧も数える。`[` で始まらない・閉じないなら `None`。
fn py_type_param_list(text: &str) -> Option<(Vec<String>, usize)> {
    if !text.starts_with('[') {
        return None;
    }
    let mut depth = 0i32;
    for (k, ch) in text.char_indices() {
        match ch {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => {
                depth -= 1;
                if depth == 0 {
                    let names = split_top_level(&text[1..k], ',')
                        .into_iter()
                        .filter_map(|p| {
                            let p = p.trim().trim_start_matches('*').trim_start();
                            let end = p.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(p.len());
                            (end > 0).then(|| p[..end].to_string())
                        })
                        .collect();
                    return Some((names, k + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// 注釈の綴りの中の型引数の名前（識別子として現れたもの・`x.T` の属性は除く）を `Any` にする（PEP 695 の関数の型引数）。
fn py_type_params_to_any(text: &str, names: &[String]) -> String {
    if names.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let mut prev: Option<char> = None;
    let flush = |word: &mut String, out: &mut String, before: Option<char>| {
        if !word.is_empty() {
            if before != Some('.') && names.iter().any(|n| n == word) {
                out.push_str("Any");
            } else {
                out.push_str(word);
            }
            word.clear();
        }
    };
    let mut word_before: Option<char> = None;
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            if word.is_empty() {
                word_before = prev;
            }
            word.push(ch);
        } else {
            flush(&mut word, &mut out, word_before);
            out.push(ch);
        }
        prev = Some(ch);
    }
    flush(&mut word, &mut out, word_before);
    out
}

/// `def` / `async def` をパースして `(名前, 戻り値アノテーション, 引数の配列, body_start_idx, func_indent)` を返す。
/// 複数行シグネチャはブラケット深さを追跡して結合する。
///
/// PEP 695 の型引数（`def __new__[ScalarT: generic](..)`）は名前に含めず、引数と戻り値の注釈の中の型引数は `Any` にする
/// （モジュールの `TypeVar` と同じく、型の検査器が呼び出しごとに決める型で、Arrow では検査しない）。
/// ⚠ 以前は `(` の手前までを名前にしていたので、名前が `__new__[ScalarT: generic]` になり、型検査がテンプレートの具体化と
///   みなして、スタブの作り方の都合のエラーを import の行に何千件も出していた（numpy 2.x・open_bugs.md #2）。
fn py_parse_func_def(
    lines: &[&str],
    start: usize,
) -> Option<(String, Option<String>, String, usize, usize)> {
    let start_line = lines[start];
    let func_indent = py_line_indent(start_line);
    let trimmed = start_line.trim_start();
    if !(trimmed.starts_with("def ") || trimmed.starts_with("async def ")) {
        return None;
    }

    // 複数行シグネチャを1行に結合（括弧が閉じるまで）
    // ⚠ 以前は 40 行で打ち切っていたので、引数の多い関数（pandas の `read_csv` は約 60 行）が閉じ括弧に届かず、宣言ごと
    //   落ちていた（`pd.read_csv` が `Any`・pandas_import_plan.md の 1-3）。上限は壊れたソースで最後まで読み続けないための保険。
    let mut depth = 0i32;
    let mut combined = String::new();
    let mut body_line = start + 1;
    for (j, &line) in lines[start..].iter().enumerate().take(1000) {
        let raw = py_strip_comment(line);
        if j > 0 { combined.push(' '); }
        combined.push_str(raw.trim());
        for ch in raw.chars() {
            match ch {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 {
            body_line = start + j + 1;
            break;
        }
    }

    // 関数名と PEP 695 の型引数（型引数の並びは複数行のことがある・numpy の `def reshape[`）
    let after_def = combined
        .strip_prefix("async def ")
        .or_else(|| combined.strip_prefix("def "))?
        .trim_start();
    let name_len = after_def.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(after_def.len());
    let name = after_def[..name_len].to_string();
    if name.is_empty() { return None; }
    let mut rest = after_def[name_len..].trim_start();
    let mut type_params: Vec<String> = Vec::new();
    if let Some((names, next)) = py_type_param_list(rest) {
        type_params = names;
        rest = rest[next..].trim_start();
    }
    if !rest.starts_with('(') { return None; }

    // 閉じ括弧の位置を探す
    let open = combined.len() - rest.len();
    let mut pd = 0i32;
    let mut close = None;
    for (k, ch) in combined[open..].char_indices() {
        match ch {
            '(' => pd += 1,
            ')' => {
                pd -= 1;
                if pd <= 0 { close = Some(open + k); break; }
            }
            _ => {}
        }
    }
    let close = close?;
    let params = py_type_params_to_any(&combined[open + 1..close], &type_params);
    let after = combined[close + 1..].trim();

    // `-> ReturnType:` の形式から戻り値アノテーションを取り出す。
    //
    // ⚠⚠ **シグネチャと同じ行に本体が続く形がある。** `.pyi` の標準形は
    //    `def sqrt(x: float) -> float: ...` で、以前は行末の `:` だけを
    //    `trim_end_matches(':')` で削っていたため、戻り値型が `"float: ..."` になり
    //    `py_type_to_arrow` の catch-all で **`Any` に落ちていた**
    //    （＝同梱スタブを整備しても型予測が効かない）。
    // ⇒ **深さ 0 の `:` まで**を型として切り出す。`-> dict[str, int]: ...` の
    //    ように型の中に `:` が入る形があるので、行末からではなく前から探す。
    let ret_ann = if let Some(s) = after.strip_prefix("->") {
        let s = s.trim();
        let mut depth = 0i32;
        let mut end = s.len();
        for (k, ch) in s.char_indices() {
            match ch {
                '[' | '(' | '{' => depth += 1,
                ']' | ')' | '}' => depth -= 1,
                ':' if depth <= 0 => {
                    end = k;
                    break;
                }
                _ => {}
            }
        }
        let s = s[..end].trim();
        if s.is_empty() { None } else { Some(py_type_params_to_any(s, &type_params)) }
    } else {
        None
    };

    Some((name, ret_ann, params, body_line, func_indent))
}

/// 行中のコメント（`#` 以降）を除去する簡易実装（文字列リテラル内の `#` は無視）。
fn py_strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut str_char = b' ';
    for (i, &b) in line.as_bytes().iter().enumerate() {
        if in_str {
            if b == str_char { in_str = false; }
        } else {
            if b == b'#' { return &line[..i]; }
            if b == b'"' || b == b'\'' { in_str = true; str_char = b; }
        }
    }
    line
}

#[cfg(test)]
mod tests;

