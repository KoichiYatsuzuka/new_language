// llvm_codegen/forms.rs — 生成コードに専用の経路が無い式と文を、内部の呼び出し `$番号(部分の式..)` に書き直す（full_compile_plan.md 5-6・D-13）。
//
//   x mustbe int        →  $0(x)            f(a, k=1)   →  $3(f, a, 1)
//   [*xs, 1]            →  $2($1([], xs)..)  o.m(k=1)    →  $4(o, 1)
//
// `$番号` は利用者の名前に使えないので、以降の解析は「中身の分からない関数の呼び出し」として扱う（渡した値は外へ出て、結果は何でもありうる）。
// 番号は [`FormSite`] の並びの位置で、種類（`arc_format` の `FORM_*`）と付け足しの情報を持つ。生成するのは [`GenCtx::gen_form`]（コールバック
// `CB_VALUE_FORM` / `CB_CALL_FORM`）、走らせるのは exe の `callbacks/forms.rs`（VM の命令と同じ関数を呼ぶ）。
//
// 可変長の仮引数 `let ...: T` は、VM の枠と同じ名前 `local::args` の普通の仮引数にする（値は `list` か `None`。`T` は要素の型なので注釈は外す）。
//
// C の関数（`import[cpp-dll]` / `import[cpp-lib]`）は、書き込みポインタの仮引数で受けた `mut` の変数を書き換える。呼び出しは結果と書いた値の組を返す
// 形にして、変数への代入を後に置く: `vm.norm(v, m)` → `block: let $wb = $5(vm, v, m); if $wb[1]: m = $wb[2]; block_return $wb[0]`
//
// 引数の順は VM が評価する順と同じ。書き直すのは生成コードへ渡す写しだけ（`ast_rewrite.rs`）。

use super::*;
use crate::arc_format as code;
use crate::ast::{DictEntry, SeqEntry};
use crate::token::Span;
use crate::type_check::InferredType;

/// 書き直した所 1 つ。
#[derive(Debug, Default)]
pub(super) struct FormSite {
    /// 種類（`arc_format` の `FORM_*`）
    pub(super) code: i32,
    /// 種類ごとの数（`callbacks/forms.rs` の表）
    aux: i32,
    /// 種類ごとの文字列（同）
    text: String,
    /// 渡す値がどれでも `mut` とみなす引数の印（bit i+1 = 引数 i・可変長の引数。展開した要素は展開元と同じ・`expand_spread_into`）
    force_mut: u32,
    /// この所を持つ関数を VM に残す理由
    pub(super) vm: Option<String>,
}

/// `func` が [`lower`] の作った内部の呼び出しの名前なら、その番号。
pub(super) fn site_index(func: &Expr) -> Option<usize> {
    ident_name(func)?.strip_prefix('$')?.parse().ok()
}

/// `stmts`（モジュールの最上位の文 `original` の写し）の、生成コードに無い形を全部書き直す。
/// import したモジュールの関数の呼び出しは、内部の名前 `$x番号` の呼び出しにする（full_compile_plan.md 5-8・`extern_fns.rs`）。2 つ目の結果はその行。
pub(super) fn lower(stmts: &mut Vec<Stmt>, original: &[Stmt], annotations: &AstAnnotations) -> (Vec<FormSite>, Vec<extern_fns::ExternRow>) {
    let mut declared = HashSet::new();
    for s in original {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| {
            declared.insert(n.to_string());
        });
    }
    let mut c_names = HashSet::new();
    for s in original.iter().filter(|s| imports_c(s)) {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| {
            c_names.insert(n.to_string());
        });
    }
    let mut f = Forms {
        annotations,
        plain_fns: call_args::plain_functions(original),
        class_fns: class_fns::plain_class_fns(original),
        declared,
        arrow_fns: owned_locals::arrow_fn_names(&[], original),
        c_names,
        mutability: crate::vm::compiler::binding_mutability(&[], original),
        fns: Vec::new(),
        types: Vec::new(),
        blocks: 0,
        sites: Vec::new(),
        externs: extern_fns::ExternFns::new(original),
        extern_rows: Vec::new(),
        late: late_defs::LateDefs::new(original),
        at: 0,
    };
    let mut out = Vec::with_capacity(stmts.len());
    for (i, s) in stmts.drain(..).enumerate() {
        f.at = i;
        let mut one = vec![s];
        crate::ast_rewrite::in_stmts(&mut f, &mut one);
        out.append(&mut one);
    }
    *stmts = out;
    (f.sites, f.extern_rows)
}

/// C / C++ の関数を（import 先のモジュールの中のものも含めて）読み込む文か。
fn imports_c(s: &Stmt) -> bool {
    match s {
        Stmt::Import { lang, body, .. } | Stmt::FromImport { lang, body, .. } => lang.starts_with("cpp") || body.iter().any(imports_c),
        _ => false,
    }
}

/// 書き換えられない種類の値の型か（C の関数が書いた値を変数に入れ直す。リストとインスタンスは、C の側がその場で書き換える）。
/// 決まらない型はありうるとする。
fn replaced_by_writing(t: Option<&InferredType>) -> bool {
    use InferredType as T;
    match t {
        None | Some(T::Any | T::Unresolved | T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None | T::Ptr(_)) => true,
        Some(T::Union(ts)) => ts.iter().any(|t| replaced_by_writing(Some(t))),
        _ => false,
    }
}

struct Forms<'a> {
    annotations: &'a AstAnnotations,
    plain_fns: HashMap<String, &'a [Param]>,
    /// クラスの名前で直接呼べる `static fn` / `class_method fn`（`class_fns.rs`）
    class_fns: HashMap<String, class_fns::ClassFn>,
    /// モジュールの最上位の名前
    declared: HashSet<String>,
    /// 関数の外の名前のうち、デコレータの無い `fn` / `gen` の定義だけが束縛するもの（値が C の関数になることは無い）
    arrow_fns: HashSet<String>,
    /// C の関数か、それを持つモジュールを束縛する名前
    c_names: HashSet<String>,
    /// 関数の外で宣言した名前の可変性
    mutability: HashMap<String, bool>,
    /// 今いる関数と `async` の本体の並び（外側から）
    fns: Vec<FnScope>,
    /// 今いる型の定義の並び: その外の関数の数（`fns` の長さ）
    types: Vec<usize>,
    /// 最上位から見た、今いるブロックの深さ（`block_in` / `block_out`・open_bugs.md の #175）
    blocks: u32,
    sites: Vec<FormSite>,
    /// import したモジュールの関数と、そのうち呼んだもの
    externs: extern_fns::ExternFns<'a>,
    extern_rows: Vec<extern_fns::ExternRow>,
    /// 定義の文の位置（`late_defs.rs`）と、今いる最上位の文の番号
    late: late_defs::LateDefs,
    at: usize,
}

struct FnScope {
    /// 仮引数と本体で宣言する名前
    own: HashSet<String>,
    /// そのうち、デコレータの無い `fn` / `gen` の定義だけが束縛するもの
    arrow_fns: HashSet<String>,
    /// 宣言した名前の可変性（`vm::compiler::binding_mutability`）
    mutability: HashMap<String, bool>,
    /// 最初の仮引数が `self` か
    has_self: bool,
    /// `async` の本体か（宣言した名前は本体のもの。`self` は外の関数のものを読む）
    task: bool,
}

/// 種類ごとの文字列の、部分の区切り（名前の並び・FFI の情報・名前か型引数の並び）。
const PART: &str = "\x1e";
/// 並びの区切り。
const ITEM: &str = "\x1f";

fn positional(args: Vec<Expr>) -> Vec<CallArg> {
    args.into_iter().map(CallArg::Positional).collect()
}

impl Forms<'_> {
    /// 書き直した式: `$番号(args..)`。値の形（`CB_VALUE_FORM`）は位置を持たない。
    fn site(&mut self, site: FormSite, args: Vec<Expr>, node_id: u32, span: Span) -> Expr {
        let name = format!("${}", self.sites.len());
        self.sites.push(site);
        let func = Expr::Ident { name, node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() };
        Expr::Call { func: Box::new(func), args: positional(args), span, cache: Default::default(), node_id }
    }

    fn value(&mut self, code: i32, aux: i32, text: String, args: Vec<Expr>, node_id: u32) -> Expr {
        self.site(FormSite { code, aux, text, ..Default::default() }, args, node_id, Span::unknown())
    }

    /// 型の名前 `t` を実行時に引く形（キャスト・`mustbe`）。
    ///
    /// `Self` を含む型はクラスの文脈で引く。直接の呼び出しで走る関数は文脈を作らないので、クラスを表す値を足して渡す（open_bugs.md #163）。
    fn typed(&mut self, code: i32, t: &str, text: String, arg: Expr, node_id: u32) -> Expr {
        let mut args = vec![arg];
        let mut vm = None;
        if crate::self_reads::names_self(t) {
            match self.self_source() {
                Some(of) => args.push(of),
                None => vm = Some("it uses `Self`".to_string()),
            }
        }
        self.site(FormSite { code, text, vm, ..Default::default() }, args, node_id, Span::unknown())
    }

    /// `Self` のクラスを表す値の式: メソッドの本体の直下なら `self`、ほかは頭で束縛したクラス（`self_class.rs`）。クラスの外なら `None`。
    fn self_source(&self) -> Option<Expr> {
        if self.in_method() {
            return Some(plain_ident("self"));
        }
        let outer = *self.types.last()?;
        self.fns[outer..].iter().any(|f| f.own.contains(self_class::LOCAL)).then(|| plain_ident(self_class::LOCAL))
    }

    /// 呼び先が静的に 1 つに決まるなら、その仮引数（`class_method` の `cls` を除く）。
    fn known_params(&self, func: &Expr) -> Option<&[Param]> {
        class_fns::known_params(&self.plain_fns, &self.class_fns, func, |n| self.is_own(n))
    }

    fn is_own(&self, name: &str) -> bool {
        self.fns.iter().any(|f| f.own.contains(name))
    }

    /// 名前 `name` の値が、必ずこのモジュールの `fn` / `gen` か（いちばん内側の束縛を見る）。
    fn is_arrow_fn(&self, name: &str) -> bool {
        let inner = self.fns.iter().rev().find(|f| f.own.contains(name));
        inner.map_or(&self.arrow_fns, |f| &f.arrow_fns).contains(name)
    }

    /// 今いるのがメソッドの本体の直下（その中の `async` の本体を含む）で `self` を持つか（入れ子の関数の中は違う）。
    fn in_method(&self) -> bool {
        let Some(&outer) = self.types.last() else { return false };
        let mut fns = self.fns[outer..].iter().filter(|f| !f.task);
        fns.next().is_some_and(|f| f.has_self) && fns.next().is_none()
    }

    /// 式の形による書き直し。
    fn shape(&mut self, e: &mut Expr) {
        let new = match e {
            Expr::Ident { name, node_id, .. } if name == "Self" => {
                let id = *node_id;
                if self.in_method() {
                    self.value(code::FORM_SELF_CLASS, 0, String::new(), vec![plain_ident("self")], id)
                } else {
                    let Some(of) = self.self_source() else { return };
                    of
                }
            }
            // 頭の束縛の右辺（`self_class.rs`）
            Expr::Ident { name, .. } if name == self_class::SOURCE => {
                let of = if self.in_method() { vec![plain_ident("self")] } else { Vec::new() };
                self.value(code::FORM_SELF_CLASS, 0, String::new(), of, 0)
            }
            Expr::IsType { expr, negated, type_name, node_id, .. } if crate::self_reads::names_self(type_name) => {
                let Some(of) = self.self_source() else { return };
                let text = type_name.trim().to_string();
                self.value(code::FORM_IS_SELF, i32::from(*negated), text, vec![take(expr), of], *node_id)
            }
            Expr::Cast { object, type_name, node_id, .. } => self.typed(code::FORM_CAST, type_name, type_name.clone(), take(object), *node_id),
            Expr::MustBe { expr, guard_type, span, node_id } => {
                let text = format!("{guard_type}{ITEM}{span}");
                self.typed(code::FORM_MUSTBE, guard_type, text, take(expr), *node_id)
            }
            Expr::LocalVar(name) => {
                let name = format!("local::{name}");
                Expr::Ident { name, node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() }
            }
            Expr::Undefined => self.value(code::FORM_UNDEFINED, 0, String::new(), Vec::new(), 0),
            Expr::ImaginaryLit(f) => {
                let f = Expr::Float(*f);
                self.value(code::FORM_IMAGINARY, 0, String::new(), vec![f], 0)
            }
            // 添字の直下のスライスは専用の経路がある。組の中のスライス（`a[1:, 0]`）は `slice` の値にする
            Expr::Subscript { index, .. } => {
                if let Expr::Tuple(items) = &mut **index {
                    for it in items {
                        let (SeqEntry::Item(x) | SeqEntry::Spread(x)) = it;
                        if let Expr::Slice { begin, end, step } = x {
                            let parts = [begin, end, step].map(|p| p.take().map_or(Expr::None, |p| *p));
                            *x = self.value(code::FORM_SLICE, 0, String::new(), parts.into(), 0);
                        }
                    }
                }
                return;
            }
            Expr::List(items, kind) if items.iter().any(SeqEntry::is_spread) => {
                let (items, kind) = (std::mem::take(items), kind.get() as i32);
                self.seq_spread(items, kind << 8)
            }
            Expr::Tuple(items) if items.iter().any(SeqEntry::is_spread) => {
                let items = std::mem::take(items);
                self.seq_spread(items, 1)
            }
            Expr::Set(items) if items.iter().any(SeqEntry::is_spread) => {
                let items = std::mem::take(items);
                self.seq_spread(items, 2)
            }
            Expr::Dict(entries, kind) if entries.iter().any(|e| matches!(e, DictEntry::Spread(_))) => {
                let (entries, kind) = (std::mem::take(entries), kind.get() as i32);
                self.dict_spread(entries, kind << 8 | 3)
            }
            // import したテンプレートの具体化を値として読む形: 展開が宣言した名前（VM と同じ）
            Expr::TemplateInstantiate { .. } => match template_instance_expr(e) {
                Some(inst) => inst,
                None => return,
            },
            Expr::Call { .. } => return self.call(e),
            _ => return,
        };
        *e = new;
    }

    /// `*` を含む列のリテラル: 空の `list` へ、続いた要素の `list` と展開元を順に足し、最後に `finish`（`FORM_SEQ_FINISH` の数）の容器にする。
    fn seq_spread(&mut self, items: Vec<SeqEntry>, finish: i32) -> Expr {
        let list = |items: Vec<Expr>| Expr::List(items.into_iter().map(SeqEntry::Item).collect(), Default::default());
        let mut acc = list(Vec::new());
        let mut run: Vec<Expr> = Vec::new();
        for it in items {
            match it {
                SeqEntry::Item(e) => run.push(e),
                SeqEntry::Spread(e) => {
                    if !run.is_empty() {
                        acc = self.value(code::FORM_SEQ_EXTEND, 0, String::new(), vec![acc, list(std::mem::take(&mut run))], 0);
                    }
                    acc = self.value(code::FORM_SEQ_EXTEND, 0, String::new(), vec![acc, e], 0);
                }
            }
        }
        if !run.is_empty() {
            acc = self.value(code::FORM_SEQ_EXTEND, 0, String::new(), vec![acc, list(run)], 0);
        }
        self.value(code::FORM_SEQ_FINISH, finish, String::new(), vec![acc], 0)
    }

    /// `**` を含む辞書のリテラル: 空の `dict` へ、続いた組の `dict` と展開元を順に足す（後のキーが勝つ）。
    fn dict_spread(&mut self, entries: Vec<DictEntry>, finish: i32) -> Expr {
        let dict = |pairs: Vec<DictEntry>| Expr::Dict(pairs, Default::default());
        let mut acc = dict(Vec::new());
        let mut run: Vec<DictEntry> = Vec::new();
        for it in entries {
            match it {
                DictEntry::Pair(..) => run.push(it),
                DictEntry::Spread(e) => {
                    if !run.is_empty() {
                        acc = self.value(code::FORM_DICT_MERGE, 0, String::new(), vec![acc, dict(std::mem::take(&mut run))], 0);
                    }
                    acc = self.value(code::FORM_DICT_MERGE, 0, String::new(), vec![acc, e], 0);
                }
            }
        }
        if !run.is_empty() {
            acc = self.value(code::FORM_DICT_MERGE, 0, String::new(), vec![acc, dict(run)], 0);
        }
        self.value(code::FORM_SEQ_FINISH, finish, String::new(), vec![acc], 0)
    }

    /// 呼び出し `e`: 名前つき・可変長・展開の引数、束縛で `__cast__` を呼びうる引数、このモジュールに無いテンプレートの具体化を、実行時の束縛に任せる形にする。
    fn call(&mut self, e: &mut Expr) {
        let Expr::Call { func, args, span, node_id, .. } = e else { unreachable!("the caller matched a call") };
        let template = match &**func {
            Expr::TemplateInstantiate { .. } => match template_instance_expr(func) {
                Some(Expr::Ident { name, .. }) => !self.declared.contains(&name),
                _ => true,
            },
            _ => false,
        };
        let named = !args.iter().all(|a| matches!(a, CallArg::Positional(_)));
        let cast = self.may_cast(func, args);
        // 定義の文より前に走りうる呼び出しは、束縛を確かめるために名前で引く（open_bugs.md #172）
        let late = root_name(func).is_some_and(|n| !self.is_own(n) && self.late.may_be_unbound(self.at, n));
        if !template && !cast && !late {
            // import した Arrow の関数（C の関数と違って、変数へ書き戻す値は無い）
            if let Some((path, given)) = self.externs.resolve(func, args, |n| self.is_own(n)) {
                let row = self.extern_rows.iter().position(|r| r.path() == path).unwrap_or_else(|| {
                    self.extern_rows.push(extern_fns::ExternRow::new(&self.externs, &path));
                    self.extern_rows.len() - 1
                });
                *args = given;
                **func = Expr::Ident {
                    name: extern_fns::call_name(row),
                    node_id: 0,
                    konst: Default::default(),
                    res: Resolution::Unresolved,
                    span: Span::unknown(),
                };
                return;
            }
        }
        let written = self.written_vars(func, args);
        if !template && !cast && !late && written.is_empty() {
            // 位置引数だけか、位置引数にそろえられる（`GenCtx::normalized_args`）
            let plain = self.known_params(func).is_some_and(|params| call_args::positional_args(params, args).is_some());
            if !named || plain {
                return;
            }
        }
        let builtin = match &**func {
            Expr::Ident { name, res: Resolution::Unresolved, .. }
                if crate::vm::compiler::VM_BUILTIN_NAMES.contains(&name.as_str()) && !self.is_own(name) =>
            {
                // 名前つき引数を受けない組み込みは、VM も載せない（展開の中の名前は実行時に見る）
                if !crate::vm::compiler::VM_BUILTIN_KW_NAMES.contains(&name.as_str()) && !crate::vm::compiler::has_spread(args) {
                    return;
                }
                Some(name.clone())
            }
            _ => None,
        };
        let foreign = !matches!(&**func, Expr::Ident { name, res, .. }
            if self.plain_fns.contains_key(name) || (matches!(res, Resolution::Unresolved) && !self.declared.contains(name)));
        let vm = (foreign && *node_id != 0)
            .then(|| self.annotations.resolved_type(*node_id).filter(|d| ffi_type_needs_check(d)).and_then(vm_only::unreadable_type))
            .flatten()
            .map(|why| why.to_string());
        let aux = written.iter().fold(0, |m, (i, _)| m | 1 << i);
        let mut site = FormSite { code: code::FORM_CALL, aux, vm, ..Default::default() };
        let mut extra = String::new();
        let mut info = None;
        // 呼ぶ相手（組み込みは名前で渡すので値は無い）
        let mut vals = Vec::with_capacity(args.len() + 1);
        if let Some(name) = builtin {
            site.code = code::FORM_BUILTIN;
            extra = name;
        } else {
            match &mut **func {
                Expr::Attr { object, attr, .. } => {
                    site.code = code::FORM_METHOD;
                    info = ffi_call_info(self.annotations, *node_id, span, object, attr);
                    extra = std::mem::take(attr);
                    vals.push(take(object));
                }
                Expr::TemplateInstantiate { base, type_args } if template => {
                    site.code = code::FORM_TEMPLATE;
                    extra = type_args.join(ITEM);
                    vals.push(take(base));
                }
                _ => {
                    info = ffi_value_call_info(self.annotations, *node_id, span, func);
                    vals.push(match template_instance_expr(func) {
                        Some(inst) => inst,
                        None => take(func),
                    });
                }
            }
        }
        let mut names: Vec<String> = Vec::with_capacity(args.len());
        for a in std::mem::take(args) {
            let spread = a.spread_key();
            let (name, value, force) = match a {
                CallArg::Positional(x) => (String::new(), x, false),
                CallArg::Keyword { name, value } => (name, value, false),
                CallArg::Spread(x) | CallArg::KwSpread(x) | CallArg::VariadicSpread(x) => (spread.unwrap_or_default().to_string(), x, false),
                CallArg::Variadic(xs) => {
                    ("...".to_string(), Expr::List(xs.into_iter().map(SeqEntry::Item).collect(), Default::default()), true)
                }
            };
            if force && vals.len() < 31 {
                site.force_mut |= 1 << (vals.len() + 1);
            }
            names.push(name);
            vals.push(value);
        }
        // 位置引数だけなら名前は書かない
        let names = if names.iter().all(String::is_empty) { String::new() } else { names.join(ITEM) };
        site.text = [names, info.unwrap_or_default(), extra].join(PART);
        let (id, span) = (*node_id, span.clone());
        if written.is_empty() {
            *e = self.site(site, vals, id, span);
            return;
        }
        let made = self.site(site, vals, 0, span.clone());
        *e = store_written(made, written, span);
    }

    /// `func(args)` が C の関数の呼び出しでありうるなら、書いた値を戻す引数の番号と変数（VM の `record_wb_targets` と同じく、名前で書いた `mut` の変数）。
    ///
    /// 関数の値（仮引数・変数・`fs[0]` など）は、ほかのモジュールから受け取った C の関数でありうる。C の関数が書く引数は関数型の `mut` の仮引数
    /// なので（`let` の仮引数の型へは渡せない・open_bugs.md #47）、型が `mut` と書いた引数だけを見る。例: `f: function[Any, mut float]->int` の
    /// `f(v, m)` は `m`・`f: function[float]->float` の `f(m)` は無し。
    /// ⚠ このモジュールの `fn` は、仮引数が `mut` でも対象にしない（C の関数ではなく、対象にすると直接の呼び出しができなくなる）。
    /// ⚠ 以前は、このモジュールが C の関数を読み込むときだけ見ていて、受け取った C の関数が書いた値が消えた（open_bugs.md #135）。
    fn written_vars(&self, func: &Expr, args: &[CallArg]) -> Vec<(usize, String)> {
        let may_be_c = match func {
            Expr::Ident { name, .. } if self.is_arrow_fn(name) => false,
            Expr::Ident { name, .. } => {
                self.is_own(name) || self.c_names.contains(name) || (self.declared.contains(name) && self.mutability.contains_key(name))
            }
            // 名前空間の関数か、フィールド・クラスの属性に入れた関数（open_bugs.md #169）
            Expr::Attr { object, node_id, .. } => {
                self.annotations.is_held_call(*node_id) || root_name(object).is_some_and(|n| self.c_names.contains(n) && !self.is_own(n))
            }
            Expr::TemplateInstantiate { .. } => false,
            _ => true,
        };
        let params = match self.annotations.resolved_type(func.node_id().unwrap_or(0)) {
            Some(InferredType::Function { params, .. }) => params.as_ref(),
            // クラスの値（`type[C]`・`Self(x)`）は C の関数ではない
            Some(InferredType::TypeValOf(_)) => return Vec::new(),
            _ => None,
        };
        // 型から分からなければ、書きうるとする
        let may_write = |i: usize| params.is_none_or(|ps| ps.get(i).is_none_or(|p| p.mutable));
        if !may_be_c || args.len() > 30 || !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
            return Vec::new();
        }
        let of_fn = |n: &str| self.fns.iter().rev().find(|f| f.own.contains(n)).map_or(&self.mutability, |f| &f.mutability);
        let is_mut = |n: &str| of_fn(n).get(n) == Some(&true);
        args.iter()
            .enumerate()
            .filter_map(|(i, a)| match a.expr() {
                Expr::Ident { name, node_id, .. } if may_write(i) && is_mut(name) && replaced_by_writing(self.annotations.resolved_type(*node_id)) => {
                    Some((i, name.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// `func(args)` の引数に、束縛のときに `__cast__[T]` を呼びうるもの（`__cast__` を持つクラスのインスタンス）があるか。
    /// 組み込みは変換しない。このモジュールの関数の、同じクラスで宣言した仮引数も変換しない（ほかは宣言を見ずに、ありうるとする）。
    fn may_cast(&self, func: &Expr, args: &[CallArg]) -> bool {
        let callee = ident_name(func);
        if callee.is_some_and(|n| crate::vm::compiler::VM_BUILTIN_NAMES.contains(&n) && !self.declared.contains(n)) {
            return false;
        }
        let params = self.known_params(func);
        let casts = |p: Option<&Param>, e: &Expr| match annotatable_node_id(e).and_then(|id| self.annotations.resolved_type(id)) {
            Some(InferredType::NamedInstance(c)) if self.annotations.has_cast_methods(c) => {
                !p.is_some_and(|p| p.mutable || p.type_ann.as_deref() == Some(c.as_str()))
            }
            _ => false,
        };
        args.iter().enumerate().any(|(i, a)| match a {
            CallArg::Positional(e) => casts(params.and_then(|ps| ps.get(i)), e),
            CallArg::Keyword { value: e, .. } | CallArg::Spread(e) | CallArg::KwSpread(e) | CallArg::VariadicSpread(e) => casts(None, e),
            CallArg::Variadic(es) => es.iter().any(|e| casts(None, e)),
        })
    }

    /// 型検査が式に付けたフラグ（`Result` の中の値・`new_type` の値の部分・`uint` を `int` に・引数の `__cast__`）を、値を通す形にする。
    /// フラグは式の番号で引くので、順は VM の `compile_expr` と同じ: `Result` の取り出しがいちばん内側。
    fn marks(&mut self, e: &mut Expr) {
        let Some(id) = e.node_id() else { return };
        if let (Some(ok), Expr::Ident { node_id, konst, .. }) = (e.result_inner(), &mut *e) {
            // 取り出した値の型は外の式の番号で引く。中の名前の値は `Result` のまま
            *node_id = 0;
            *konst = Default::default();
            let inner = std::mem::replace(e, Expr::None);
            *e = self.value(code::FORM_RESULT_INNER, i32::from(ok), String::new(), vec![inner], id);
        }
        let as_base = self.annotations.as_base_steps(id).map(|steps| (code::FORM_AS_BASE, i32::from(steps), String::new()));
        if let Some((form, n, text)) = as_base.or_else(|| Some((code::FORM_MAYBE_BASE, 0, self.annotations.maybe_base(id)?.to_string()))) {
            let inner = std::mem::replace(e, Expr::None);
            *e = self.value(form, n, text, vec![inner], 0);
        } else if self.annotations.is_uint_to_int(id) {
            let inner = std::mem::replace(e, Expr::None);
            *e = self.value(code::FORM_UINT_TO_INT, 0, String::new(), vec![inner], 0);
        } else if let Some(method) = self.annotations.arg_cast(id) {
            // `__cast__[T]` で変えてから渡す引数（open_bugs.md #66）: 書いたメソッドの呼び出し `v.__cast__[T]()` と同じ
            let object = Box::new(std::mem::replace(e, Expr::None));
            let (span, attr_span) = (Span::unknown(), Span::unknown());
            let func = Box::new(Expr::Attr { object, attr: method.to_string(), span, attr_span, cache: Default::default(), node_id: 0 });
            *e = Expr::Call { func, args: Vec::new(), span: Span::unknown(), cache: Default::default(), node_id: 0 };
        }
    }
}

/// 書いた値の組を返す呼び出し `call` を、変数へ入れ直してから戻り値を渡す式にする（ファイルの先頭）。
fn store_written(call: Expr, written: Vec<(usize, String)>, span: Span) -> Expr {
    let ident = |name: &str| Expr::Ident { name: name.to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() };
    let part = |k: usize| Expr::Subscript { object: Box::new(ident("$wb")), index: Box::new(Expr::Int(k as i64)), node_id: 0 };
    let mut stmts = vec![Stmt::Let("$wb".to_string(), None, call, span.clone())];
    for (k, (_, name)) in written.into_iter().enumerate() {
        let store = Stmt::Assign { name, value: part(2 * k + 2), span: span.clone(), slot: Default::default() };
        stmts.push(Stmt::If { branches: vec![(part(2 * k + 1), vec![store])], else_body: None, span: span.clone() });
    }
    stmts.push(Stmt::BlockReturn(part(0), span.clone()));
    Expr::Block { stmts, return_type: None }
}

/// `a.b.c` の `a`（名前から始まる読みでなければ `None`）。
fn root_name(e: &Expr) -> Option<&str> {
    match e {
        Expr::Attr { object, .. } => root_name(object),
        _ => ident_name(e),
    }
}

/// 名前の読み。
fn plain_ident(name: &str) -> Expr {
    Expr::Ident { name: name.to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() }
}

/// 部分の式を取り出す（後に残すのは `None` のリテラル。すぐに外側ごと置き換える）。
fn take(e: &mut Expr) -> Expr {
    std::mem::replace(e, Expr::None)
}

impl crate::ast_rewrite::Rewriter for Forms<'_> {
    fn enter_fn(&mut self, params: &mut [Param], body: &[Stmt]) {
        self.fns.push(FnScope {
            own: owned_locals::declared_names(params, body),
            arrow_fns: owned_locals::arrow_fn_names(params, body),
            mutability: crate::vm::compiler::binding_mutability(params, body),
            has_self: params.first().is_some_and(|p| p.name == "self"),
            task: false,
        });
    }

    fn leave_fn(&mut self) {
        self.fns.pop();
    }

    fn enter_task(&mut self, body: &[Stmt]) {
        self.fns.push(FnScope {
            own: owned_locals::declared_names(&[], body),
            arrow_fns: owned_locals::arrow_fn_names(&[], body),
            mutability: crate::vm::compiler::binding_mutability(&[], body),
            has_self: false,
            task: true,
        });
    }

    fn leave_task(&mut self) {
        self.fns.pop();
    }

    fn block_in(&mut self) {
        self.blocks += 1;
    }

    fn block_out(&mut self) {
        self.blocks -= 1;
    }

    fn enter_type(&mut self, _def: &Stmt) {
        self.types.push(self.fns.len());
    }

    fn leave_type(&mut self) {
        self.types.pop();
    }

    fn expr(&mut self, e: &mut Expr) {
        // 書き直した後も、式の番号は同じ所に残る（[`Self::marks`] が引く）
        self.shape(e);
        self.marks(e);
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::FnDef { params, .. } | Stmt::GenDef { params, .. } => {
                for p in params.iter_mut().filter(|p| p.variadic) {
                    p.name = "local::args".to_string();
                    p.type_ann = None;
                }
            }
            // `uint` の変数への複合代入: 読んだ値を `int` にしてから演算する。絞り込んだ変数の値が `new_type` かもしれないとき（#91）は、
            // 値の部分にしてから演算する
            Stmt::CompoundAssign { name, op, value, span, slot, node_id }
                if self.annotations.is_uint_to_int(*node_id) || self.annotations.maybe_base(*node_id).is_some() =>
            {
                let old = Expr::Ident { name: name.clone(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: span.clone() };
                let old = match self.annotations.maybe_base(*node_id).map(str::to_string) {
                    Some(list) => self.value(code::FORM_MAYBE_BASE, 0, list, vec![old], 0),
                    None => self.value(code::FORM_UINT_TO_INT, 0, String::new(), vec![old], 0),
                };
                let sum = Expr::BinOp { op: op.clone(), left: Box::new(old), right: Box::new(take(value)), span: span.clone(), node_id: 0 };
                *s = Stmt::Assign { name: std::mem::take(name), value: sum, span: span.clone(), slot: slot.clone() };
            }
            Stmt::EventSubscribe { source, handler, is_once, is_async, span } => {
                let aux = i32::from(*is_once) | i32::from(*is_async) << 1;
                let (args, span) = (vec![take(source), take(handler)], span.clone());
                *s = Stmt::Expr(self.value(code::FORM_SUBSCRIBE, aux, String::new(), args, 0), span);
            }
            // 関数か、最上位のブロックの中の `enum`（最上位に直に書いたものは定義の文のまま・full_compile_plan.md 5-3）: 値は `Name` クラス、
            // 束縛は `let`。⚠ 以前は最上位のブロックの中のものを書き直さず、その文を機械語にできなかった（open_bugs.md #175）
            Stmt::EnumDef { name, variants, .. } if !self.fns.is_empty() || (self.blocks > 1 && self.types.is_empty()) => {
                let mut text = name.clone();
                let mut args = Vec::new();
                for (variant, value) in variants {
                    text.push_str(ITEM);
                    text.push_str(variant);
                    if let Some(e) = value {
                        text.push('=');
                        args.push(take(e));
                    }
                }
                let name = std::mem::take(name);
                *s = Stmt::Let(name, None, self.value(code::FORM_ENUM, 0, text, args, 0), Span::unknown());
            }
            Stmt::EventUnsubscribe { source, handler, span } => {
                let (args, span) = (vec![take(source), take(handler)], span.clone());
                *s = Stmt::Expr(self.value(code::FORM_UNSUBSCRIBE, 0, String::new(), args, 0), span);
            }
            _ => {}
        }
    }
}

impl GenCtx<'_> {
    /// `func(args)` が書き直した形なら、部分の式を順に評価してコールバックで走らせ、結果のハンドルを返す。
    pub(super) fn gen_form(&mut self, func: &Expr, args: &[CallArg]) -> Option<String> {
        let k = site_index(func)?;
        if self.typed_mode {
            self.typed_failed = true;
            return Some("0".to_string());
        }
        let forms = self.forms.clone();
        let site = &forms[k];
        let mut vals: Vec<(String, Ty)> = args.iter().map(|a| self.gen_expr(a.expr())).collect();
        self.settle_owned_args(&mut vals);
        let mask = self.method_mut_mask_args(args) | site.force_mut;
        let (arr, fresh, _built) = self.spill_args(&vals);
        let text = self.str_const(site.text.as_bytes());
        // 失敗の枠: 関数の値とメソッドの呼び出しは呼び出しの箇所、ほか（組み込み・import したテンプレートを含む）は文（VM の命令が持つ位置と同じ）
        let cb = if matches!(site.code, code::FORM_CALL | code::FORM_METHOD) { CB_CALL_FORM } else { CB_VALUE_FORM };
        Some(self.call_cb(cb, &[
            format!("i32 {}", site.code),
            format!("i32 {}", site.aux),
            text,
            format!("i32 {}", site.text.len()),
            arr,
            format!("i32 {}", vals.len()),
            format!("i32 {}", mask as i32),
            format!("i32 {}", fresh as i32),
        ]))
    }
}
