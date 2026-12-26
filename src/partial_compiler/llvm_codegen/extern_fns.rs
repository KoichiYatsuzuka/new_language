// llvm_codegen/extern_fns.rs — import した Arrow のモジュールの関数の呼び出しを、名前で引かずに呼ぶ（full_compile_plan.md 5-8・D-16）。
//
//   import lib as l             l.add(1, b=2)   →   $x0(1, 2)
//   from lib import norm as n   n(p)            →   $x1(p)
//
// 呼び先は [`ExternFns`] が import 先の AST から決める（最上位の、装飾子・多重定義・テンプレートでない `fn`）。関数は束縛し直せないので、名前が指す
// ものはプログラムの間ずっと同じ。`forms::lower` が呼び出しを内部の名前 `$x番号` の呼び出しに書き直し、[`GenCtx::gen_extern_call`] が出す:
// - 仮引数が全部 `let` の数で、戻り値も数の関数 … 呼び先の typed の入口（`{f}_typed`）をポインタで呼ぶ。ポインタは関数ごとの行に 1 度だけ覚える
//   （`CB_EXTERN_TYPED`）。取れなければ下と同じ
// - ほかの関数 … `CB_CALL_EXTERN` に行を渡す。呼び先の値はインタープリターが行ごとに覚える
//
// 引数の並びと既定値は、コンパイルしたときの宣言で決まる。import 先だけを後で直すと食い違うので、使った関数の宣言を DLL の表 `ar_externs` に書き、
// 読み込む側が今の宣言と照らす（[`stale_extern`]。違えばその機械語は使わない）。

use super::*;
use crate::ast::{CallArg, Expr, Param, Stmt};

/// 内部の名前の頭（`$x番号`）。
const NAME_HEAD: &str = "$x";
/// 使った関数の宣言の表（文字列は `呼ぶ側での道 PART 宣言`）。
pub(super) const TABLE: &str = "ar_externs";
const PART: char = '\x1f';

/// import した関数 1 つ。
#[derive(Debug, Clone)]
pub(super) struct ExternFn<'a> {
    params: &'a [Param],
    ret: Option<&'a str>,
}

/// このモジュールの最上位の import から直接呼べる関数（呼ぶ側での道 `l.add` / `n` → 関数）。
#[derive(Debug, Default)]
pub(super) struct ExternFns<'a> {
    by_path: HashMap<String, ExternFn<'a>>,
}

impl<'a> ExternFns<'a> {
    pub(super) fn new(stmts: &'a [Stmt]) -> Self {
        let arrow = |lang: &str| matches!(lang, "ar-auto" | "tl-auto" | "ar" | "tl" | "arc" | "tlc");
        // import のほかの束縛と同じ名前・2 度以上 import する名前は、文によって別のものを指しうる
        let mut unsure = vm_only::rebound_imports(stmts);
        let mut bodies: HashMap<&[String], &'a [Stmt]> = HashMap::new();
        for s in stmts {
            crate::decl_names::each_declared_name(s, &mut |n, origin, _| {
                use crate::decl_names::DeclOrigin as O;
                if !matches!(origin, O::Import | O::FromImport) {
                    unsure.insert(n.to_string());
                }
            });
            // ⚠ パッケージを読み込むために置いた文（`is_package_import`）の関数は入れない。その文があるかは読み込む順で変わり、無ければ、
            // 読み込む側が宣言を照らせない（`import a.b` だけで `a.f()` と書いた呼び出しは、名前で引く。open_bugs.md #195）
            if let Stmt::Import { lang, module, body, bind: Some(_), .. } = s {
                if arrow(lang) {
                    bodies.insert(module, body);
                }
            }
        }
        let mut by_path = HashMap::new();
        let mut add = |root: &str, prefix: &str, body: &'a [Stmt]| {
            if unsure.contains(root) {
                return;
            }
            for (name, f) in plain_fns_of(body) {
                by_path.insert(format!("{prefix}.{name}"), f);
            }
        };
        for s in stmts {
            if let Stmt::Import { lang, module, bind: Some(bind), .. } = s {
                // `import a.b.c` は `a` を束縛する: `a` … `a.b.c` のうち、自分で import したモジュールの関数を道で呼べる
                if !arrow(lang) || !module.starts_with(&bind.module) {
                    continue;
                }
                let mut prefix = bind.name.clone();
                for n in bind.module.len()..=module.len() {
                    if n > bind.module.len() {
                        prefix = format!("{prefix}.{}", module[n - 1]);
                    }
                    if let Some(body) = bodies.get(&module[..n]) {
                        add(&bind.name, &prefix, body);
                    }
                }
            }
        }
        for s in stmts {
            if let Stmt::FromImport { lang, names, body, .. } = s {
                if !arrow(lang) {
                    continue;
                }
                let fns = plain_fns_of(body);
                for (orig, alias) in names {
                    let name = alias.as_ref().unwrap_or(orig);
                    if let (false, Some(f)) = (unsure.contains(name), fns.get(orig.as_str())) {
                        by_path.insert(name.clone(), f.clone());
                    }
                }
            }
        }
        ExternFns { by_path }
    }

    /// `func(args)` がこの表の関数の呼び出しなら、その道と、宣言の順にそろえた引数。`is_own` は、名前が囲んでいる関数のものか。
    /// そろえられない呼び出し（数でも文字列でもない既定値を省いた・展開・可変長）は `None`。
    pub(super) fn resolve(&self, func: &Expr, args: &[CallArg], is_own: impl Fn(&str) -> bool) -> Option<(String, Vec<CallArg>)> {
        if self.by_path.is_empty() {
            return None;
        }
        let path = dotted_path(func)?;
        if is_own(path.split('.').next().unwrap_or(&path)) {
            return None;
        }
        let f = self.by_path.get(&path)?;
        let complete = !f.params.iter().any(|p| p.variadic)
            && args.len() == f.params.len()
            && args.iter().all(|a| matches!(a, CallArg::Positional(_)));
        let args = if complete { args.to_vec() } else { call_args::positional_args_with(f.params, args, |d| literal_text(d).is_some())? };
        Some((path, args))
    }

    /// 道 `path` の関数の宣言。
    ///
    /// 例: `fn scale(mut v: list[int], let k: int = 2) -> int` は `"mut v:list[int],k:int=2->int"`
    fn declaration(&self, path: &str) -> Option<String> {
        let f = self.by_path.get(path)?;
        let params: Vec<String> = f
            .params
            .iter()
            .map(|p| {
                let default = match &p.default {
                    // 式の既定値は呼ばれた側が求めるので、あることだけを書く
                    Some(d) => format!("={}", literal_text(d).unwrap_or_else(|| "..".to_string())),
                    None => String::new(),
                };
                format!("{}{}:{}{default}", if p.mutable { "mut " } else { "" }, p.name, p.type_ann.as_deref().unwrap_or(""))
            })
            .collect();
        Some(format!("{}->{}", params.join(","), f.ret.unwrap_or("")))
    }
}

/// `body` の最上位の、名前で 1 つに決まる関数。
fn plain_fns_of(body: &[Stmt]) -> HashMap<String, ExternFn<'_>> {
    let plain = call_args::plain_functions(body);
    body.iter()
        .filter_map(|s| match s {
            Stmt::FnDef { name, return_type, .. } => {
                Some((name.clone(), ExternFn { params: plain.get(name)?, ret: return_type.as_deref() }))
            }
            _ => None,
        })
        .collect()
}

/// `a.b.f` を `"a.b.f"` に。名前と属性だけの式でなければ `None`。
fn dotted_path(e: &Expr) -> Option<String> {
    match e {
        Expr::Ident { name, .. } => Some(name.clone()),
        Expr::Attr { object, attr, .. } => Some(format!("{}.{attr}", dotted_path(object)?)),
        _ => None,
    }
}

/// 呼び出しの箇所へ写せる既定値（リテラル）の綴り。ほかの式は `None`。
/// ⚠ `const` の名前は入れない（値は import 先のもので、宣言の綴りからは変わったことが分からない）。
fn literal_text(e: &Expr) -> Option<String> {
    Some(match e {
        Expr::Int(v) => v.to_string(),
        Expr::Float(v) => format!("{v:?}"),
        Expr::Bool(v) => v.to_string(),
        Expr::Str(s) => format!("{s:?}"),
        Expr::None => "None".to_string(),
        Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } if matches!(**operand, Expr::Int(_) | Expr::Float(_)) => {
            format!("-{}", literal_text(operand)?)
        }
        _ => return None,
    })
}

/// 書き直した呼び出しの名前。
pub(super) fn call_name(row: usize) -> String {
    format!("{NAME_HEAD}{row}")
}

/// `func` が [`call_name`] の名前なら、その番号。
pub(super) fn row_index(func: &Expr) -> Option<usize> {
    ident_name(func)?.strip_prefix(NAME_HEAD)?.parse().ok()
}

/// 使った関数 1 つ（番号は並びの位置）。
#[derive(Debug, Clone)]
pub(super) struct ExternRow {
    path: String,
    /// 戻り値の宣言が `int` / `float` か
    returns_num: bool,
    /// typed の入口で呼べる関数の、仮引数と戻り値の型区分
    nums: Option<(Vec<Ty>, Ty)>,
    declaration: String,
}

impl ExternRow {
    pub(super) fn new(fns: &ExternFns, path: &str) -> Self {
        let f = &fns.by_path[path];
        let num = |t: Option<&str>| Some(ann_ty(t)).filter(|t| matches!(t, Ty::Int | Ty::Float));
        let params: Option<Vec<Ty>> =
            f.params.iter().map(|p| num(p.type_ann.as_deref()).filter(|_| !p.mutable && !p.variadic)).collect();
        ExternRow {
            path: path.to_string(),
            returns_num: num(f.ret).is_some(),
            // 形は 1 つに 2 ビット（[`GenCtx::typed_shape`]）。関数の値の呼び出しと同じ 8 個まで
            nums: params.filter(|p| p.len() <= 8).zip(num(f.ret)),
            declaration: fns.declaration(path).expect("the row names a function of the table"),
        }
    }

    pub(super) fn path(&self) -> &str {
        &self.path
    }

    pub(super) fn returns_num(&self) -> bool {
        self.returns_num
    }
}

/// 行の IR: 行 `@_ar_ext番号`（`{ typed の入口〔0 = まだ引いていない・1 = 無い〕, 道, 道の長さ }`・`callbacks/extern_calls.rs` の `ExternFnRow`）と、
/// 宣言の表 [`TABLE`]。
pub(super) fn rows_ir(rows: &[ExternRow], mut str_const: impl FnMut(&str) -> String, windows: bool) -> String {
    let mut out = String::new();
    for (k, r) in rows.iter().enumerate() {
        let path = str_const(&r.path);
        out.push_str(&format!("@_ar_ext{k} = internal global {{ i64, ptr, i64 }} {{ i64 0, {path}, i64 {} }}, align 8\n", r.path.len()));
    }
    let names: Vec<(String, usize)> = rows
        .iter()
        .map(|r| {
            let text = format!("{}{PART}{}", r.path, r.declaration);
            (str_const(&text), text.len())
        })
        .collect();
    out + &src_names::name_table_ir(TABLE, &names, windows)
}

/// 表 [`TABLE`] の行 `rows` のうち、`stmts`（同じモジュールの今の最上位の文）の import 先の宣言と違うものの道（全部同じなら `None`）。
pub(crate) fn stale_extern(rows: &[String], stmts: &[Stmt]) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let now = ExternFns::new(stmts);
    rows.iter().find_map(|r| {
        let (path, declaration) = r.split_once(PART)?;
        (now.declaration(path).as_deref() != Some(declaration)).then(|| path.to_string())
    })
}

impl GenCtx<'_> {
    /// 書き直した呼び出し `$x番号(args)`（このファイルの先頭）。ほかの式なら何も出さずに `None`。typed の本体の中では呼ばないこと。
    pub(super) fn gen_extern_call(&mut self, func: &Expr, args: &[CallArg]) -> Option<(String, Ty)> {
        let k = row_index(func)?;
        let row = format!("ptr @_ar_ext{k}");
        // 引数が宣言と同じ種類の数と分かるときだけ
        let nums = self.externs[k].nums.clone().filter(|(tys, _)| {
            tys.len() == args.len() && args.iter().zip(tys).all(|(a, t)| self.num_expr_ty(a.expr()) == Some(*t))
        });
        if let Some((tys, ret)) = nums {
            let vals: Vec<String> = args
                .iter()
                .map(|a| {
                    let (v, vt) = self.gen_expr(a.expr());
                    self.unbox_num(&v, vt).0
                })
                .collect();
            let shape = Self::typed_shape(&tys, ret);
            let r = self.gen_typed_ptr_call(
                &vals,
                &tys,
                ret,
                |c| {
                    let entry = c.extern_entry(k, shape);
                    let has = c.fresh_reg();
                    c.ec(&format!("{has} = icmp ugt i64 {entry}, 1"));
                    let tp = c.fresh_reg();
                    c.ec(&format!("{tp} = inttoptr i64 {entry} to ptr"));
                    (tp, has)
                },
                |c, handles| {
                    let arr = c.handle_array_arg(handles);
                    c.call_cb(CB_CALL_EXTERN, &[row, arr, format!("i32 {}", handles.len()), "i32 -1".to_string()])
                },
            );
            return Some((r, ret));
        }
        let mut arg_exprs: Vec<(String, Ty)> = args.iter().map(|a| self.gen_expr(a.expr())).collect();
        self.settle_owned_args(&mut arg_exprs);
        let handles: Vec<String> = arg_exprs.iter().map(|(v, vt)| self.to_handle(v, *vt)).collect();
        let arr = self.handle_array_arg(&handles);
        // `mut` でない値は、`let` の仮引数へ写さずに渡せる
        let mask = self.method_mut_mask_args(args);
        let r = self.call_cb(CB_CALL_EXTERN, &[row, arr, format!("i32 {}", handles.len()), format!("i32 {}", mask as i32)]);
        Some((r, Ty::Handle))
    }

    /// 行 `k` の typed の入口（`i64`・無ければ 1 以下）。行に覚えてあればそれを読み、まだなら `CB_EXTERN_TYPED` が引いて覚える。
    /// ⚠ タスクのスレッドも同じ行を読み書きするので、不可分に読む（どのスレッドが引いても同じ入口）。
    fn extern_entry(&mut self, k: usize, shape: i64) -> String {
        let seen = self.fresh_reg();
        self.ec(&format!("{seen} = load atomic i64, ptr @_ar_ext{k} monotonic, align 8"));
        let first = self.fresh_reg();
        self.ec(&format!("{first} = icmp eq i64 {seen}, 0"));
        let from = self.cur_blk.clone();
        let (b_look, b_have) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&first, &b_look, &b_have);
        self.start_block(&b_look);
        let found = self.call_cb(CB_EXTERN_TYPED, &[format!("ptr @_ar_ext{k}"), format!("i64 {shape}")]);
        let look_end = self.cur_blk.clone();
        self.br(&b_have);
        self.start_block(&b_have);
        let entry = self.fresh_reg();
        self.ec(&format!("{entry} = phi i64 [ {seen}, %{from} ], [ {found}, %{look_end} ]"));
        entry
    }

    /// ハンドルの配列をスタックに置いた引数（無ければ `ptr null`）。
    fn handle_array_arg(&mut self, handles: &[String]) -> String {
        if handles.is_empty() {
            return "ptr null".to_string();
        }
        format!("ptr {}", self.spill_handle_array(handles, "extargs"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int_param(name: &str, default: Option<Expr>) -> Param {
        Param { name: name.to_string(), mutable: false, type_ann: Some("int".to_string()), default, variadic: false }
    }

    #[test]
    fn a_default_is_copied_to_the_call_only_when_it_is_a_literal() {
        assert_eq!(literal_text(&Expr::Str("a\"b".into())).as_deref(), Some("\"a\\\"b\""));
        assert_eq!(literal_text(&Expr::Float(2.0)).as_deref(), Some("2.0"));
        assert_eq!(literal_text(&Expr::Tuple(Vec::new())), None);
    }

    #[test]
    fn a_changed_declaration_is_noticed() {
        let now = [int_param("a", None), int_param("k", Some(Expr::Int(3)))];
        let fns = ExternFns { by_path: HashMap::from([("l.f".to_string(), ExternFn { params: &now, ret: Some("int") })]) };
        assert_eq!(fns.declaration("l.f").as_deref(), Some("a:int,k:int=3->int"));
        assert_eq!(fns.declaration("l.g"), None);
        let row = ExternRow::new(&fns, "l.f");
        assert_eq!(row.nums, Some((vec![Ty::Int, Ty::Int], Ty::Int)));
        // 今の import 先に無い関数
        assert_eq!(stale_extern(&[format!("l.f{PART}{}", row.declaration)], &[]).as_deref(), Some("l.f"));
        assert_eq!(stale_extern(&[], &[]), None);
    }
}
