// llvm_codegen/distinct_names.rs — 1 つの関数の中で別の変数を指す同じ名前を、別の名前に書き直す（full_compile_plan.md 5-6・D-13）。
//
//   if c:                               if c:
//       fn len(let xs: list[int]) ..        fn len$1(let xs: list[int]) ..
//       out.append(len(xs))        →        out.append(len$1(xs))
//   out.append(len(xs))                 out.append(len(xs))              # 組み込み
//
// 入れ子の関数の解析（`lift.rs`）と生成（`cells.rs`）は、変数を名前で引く。束縛はブロックスコープなので、ブロックを抜けた後の同じ名前は、別の宣言・最上位の
// 名前・組み込みを指しうる。書き直すのは、入れ子の関数・入れ子の関数が捕まえる変数・`static mut`・関数の中の `enum` の名前のうち、いちばん外の
// 関数（か最上位の文）の中でほかの束縛も指すものと、同じ関数の中で最上位の名前・組み込みとしても使う名前だけ。ほかの名前は 1 つのローカルを使い
// 回せる（`GenCtx::alloca_var`）。
//
// 付け足す `$番号` は利用者の名前に使えない。元の名前は [`shown_name`]（定義の行・枠の名前・`--compile` の理由に書く）。
//
// 同じ順に 2 度歩く（`ast_rewrite.rs`）: 1 度目は、名前が現れるごとに指す束縛を求める。2 度目は、書き直す束縛を指す所の名前を変える。

use super::*;
use crate::arc_format as code;

/// 書き直す前の名前。
pub(super) use crate::nested_decorators::shown_name;

/// `stmts`（`forms::lower` が書き直した後の、モジュールの最上位の文）の名前を書き直す。`sites` は `forms::lower` の結果。
pub(super) fn lower(stmts: &mut Vec<Stmt>, sites: &[forms::FormSite]) {
    let mut module = HashSet::new();
    for s in stmts.iter() {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| {
            module.insert(n.to_string());
        });
    }
    let mut find = Find { sites, uses: Vec::new(), bindings: Vec::new(), free: HashSet::new(), scopes: Vec::new(), frames: Vec::new(), next_frame: 0, next_type: false, defaults: false };
    crate::ast_rewrite::in_stmts(&mut find, stmts);
    let names = find.new_names(&module);
    if names.iter().any(Option::is_some) {
        let uses = find.uses;
        crate::ast_rewrite::in_stmts(&mut Apply { names, uses: uses.into_iter() }, stmts);
    }
}

/// 束縛 1 つ。
struct Binding {
    name: String,
    /// 宣言した関数（か最上位の文）の番号と、いちばん外の関数の番号
    frame: usize,
    root: usize,
    /// 入れ子の `fn` / `gen` か（同じブロックの同名の定義は 1 つの束縛・多重定義）
    def: bool,
    /// 名前で引くと取り違えうる束縛か（入れ子の関数・捕まえられる変数・`static mut`・`enum`）
    keyed: bool,
}

/// ブロック 1 つの中の名前。`None` は、束縛を持たない所（最上位とクラスの本体の直下）。
type Scope = Option<HashMap<String, usize>>;

/// 1 度目: 名前の現れるごとに指す束縛を求める。
struct Find<'s> {
    sites: &'s [forms::FormSite],
    /// 現れた順の、指す束縛（最上位の名前・組み込みなら `None`）
    uses: Vec<Option<usize>>,
    bindings: Vec<Binding>,
    /// いちばん外の関数の番号と、その中で束縛を指さずに使う名前
    free: HashSet<(usize, String)>,
    scopes: Vec<Scope>,
    /// 今いる関数の番号の並び（先頭は最上位の文）
    frames: Vec<usize>,
    next_frame: usize,
    /// 次に入るブロックがクラスの本体か
    next_type: bool,
    /// 仮引数の既定値の式の中か（読む名前は、定義する関数が捕まえる）
    defaults: bool,
}

impl Find<'_> {
    fn declare(&mut self, name: &str, def: bool, keyed: bool) {
        let (Some(&frame), Some(&root)) = (self.frames.last(), self.frames.first()) else { return };
        let Some(Some(scope)) = self.scopes.last_mut() else { return };
        if def && scope.get(name).is_some_and(|&b| self.bindings[b].def) {
            return;
        }
        scope.insert(name.to_string(), self.bindings.len());
        self.bindings.push(Binding { name: name.to_string(), frame, root, def, keyed });
    }

    /// `name` が現れた所を記録する。
    fn used(&mut self, name: &str) {
        let found = self.scopes.iter().rev().flatten().find_map(|s| s.get(name)).copied();
        match (found, self.frames.last(), self.frames.first()) {
            (Some(b), Some(&frame), _) => self.bindings[b].keyed |= self.defaults || self.bindings[b].frame != frame,
            (None, _, Some(&root)) => {
                self.free.insert((root, name.to_string()));
            }
            _ => {}
        }
        self.uses.push(found);
    }

    fn enter_frame(&mut self) {
        self.frames.push(self.next_frame);
        self.next_frame += 1;
    }

    /// 束縛ごとの新しい名前。`module` は最上位の名前。
    fn new_names(&self, module: &HashSet<String>) -> Vec<Option<String>> {
        let mut groups: HashMap<(usize, &str), Vec<usize>> = HashMap::new();
        for (i, b) in self.bindings.iter().enumerate() {
            groups.entry((b.root, &b.name)).or_default().push(i);
        }
        let mut names = vec![None; self.bindings.len()];
        for ((root, name), group) in groups {
            // 同じ関数の中で、外側の名前（最上位の変数・組み込み）としても使うか。ブロックの中の `mut late` の後の `late = 50` は、後で宣言する
            // 最上位の `late` への代入（open_bugs.md #124・以前はブロックの中の変数に書いた）
            let used_outside = self.free.contains(&(root, name.to_string()));
            if name == "self" || !(used_outside || group.iter().any(|&b| self.bindings[b].keyed)) {
                continue;
            }
            // 外側の名前も指すなら全部、そうでなければ 2 つ目からを書き直す
            let outer = module.contains(name) || used_outside;
            for (k, &b) in group.iter().enumerate().skip(usize::from(!outer)) {
                names[b] = Some(format!("{name}${}", k + 1));
            }
        }
        names
    }
}

impl crate::ast_rewrite::Rewriter for Find<'_> {
    fn block_in(&mut self) {
        let named = !std::mem::take(&mut self.next_type) && !self.scopes.is_empty();
        self.scopes.push(named.then(HashMap::new));
    }

    fn block_out(&mut self) {
        self.scopes.pop();
    }

    fn bind(&mut self, name: &mut String) {
        self.declare(name, false, false);
        self.used(name);
    }

    fn before_stmt(&mut self, rest: &[Stmt]) {
        // 最上位の文とクラスのメソッドは、1 つずつ別に見る
        if matches!(self.scopes.last(), Some(None)) {
            self.frames.clear();
            self.enter_frame();
        }
        // 続けて定義した組のメンバーは、互いの本体から見える（装飾子つき・テンプレートは組にならないが、自分は見える）
        for s in &rest[..crate::decl_names::fn_group_len(rest).max(1)] {
            if let Some(n) = crate::nested_defs::def_name(s) {
                self.declare(n, true, true);
            }
        }
    }

    fn defaults(&mut self, inside: bool) {
        self.defaults = inside;
    }

    fn enter_fn(&mut self, params: &mut [Param], _body: &[Stmt]) {
        self.enter_frame();
        self.block_in();
        for p in params {
            self.bind(&mut p.name);
        }
    }

    fn leave_fn(&mut self) {
        self.block_out();
        self.frames.pop();
    }

    fn enter_task(&mut self, _body: &[Stmt]) {
        self.enter_frame();
    }

    fn leave_task(&mut self) {
        self.frames.pop();
    }

    fn enter_type(&mut self, _def: &Stmt) {
        self.next_type = true;
    }

    fn stmt(&mut self, s: &mut Stmt) {
        let is_enum = matches!(s, Stmt::Let(_, _, Expr::Call { func, .. }, _)
            if forms::site_index(func).is_some_and(|k| self.sites[k].code == code::FORM_ENUM));
        let keyed = is_enum || matches!(s, Stmt::Static(..));
        if crate::nested_defs::def_name(s).is_none() {
            crate::decl_names::each_declared_name(s, &mut |n, _, _| self.declare(n, false, keyed));
        }
        each_name(s, &mut |n| self.used(n));
    }

    fn expr(&mut self, e: &mut Expr) {
        if let Expr::Ident { name, .. } = e {
            self.used(name);
        }
    }
}

/// 2 度目: 名前を変える。
struct Apply {
    names: Vec<Option<String>>,
    uses: std::vec::IntoIter<Option<usize>>,
}

impl Apply {
    /// 次に現れた名前を直す。変えたら真。
    fn next(&mut self, name: &mut String) -> bool {
        let binding = self.uses.next().expect("the second walk meets the same names");
        let Some(new) = binding.and_then(|b| self.names[b].as_ref()) else { return false };
        debug_assert_eq!(shown_name(new), shown_name(name), "the second walk meets the names in the same order");
        name.clone_from(new);
        true
    }
}

impl crate::ast_rewrite::Rewriter for Apply {
    fn bind(&mut self, name: &mut String) {
        self.next(name);
    }

    fn enter_fn(&mut self, params: &mut [Param], _body: &[Stmt]) {
        for p in params {
            self.next(&mut p.name);
        }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        each_name(s, &mut |n| {
            self.next(n);
        });
    }

    fn expr(&mut self, e: &mut Expr) {
        if let Expr::Ident { name, res, .. } = e {
            if self.next(name) {
                // 枠の番号は元の名前のもの（同じ番号を使うほかの束縛と取り違える）
                *res = Resolution::Unresolved;
            }
        }
    }
}

/// 文 `s` が直接持つ変数の名前（宣言する名前と代入先）を順に渡す。
fn each_name(s: &mut Stmt, f: &mut dyn FnMut(&mut String)) {
    match s {
        Stmt::Let(n, ..)
        | Stmt::Mut(n, ..)
        | Stmt::Const(n, ..)
        | Stmt::Static(n, ..)
        | Stmt::Assign { name: n, .. }
        | Stmt::CompoundAssign { name: n, .. }
        | Stmt::Freeze(n, _)
        | Stmt::AsyncAssign { target: n, .. }
        | Stmt::FnDef { name: n, .. }
        | Stmt::GenDef { name: n, .. } => f(n),
        Stmt::LetTuple { targets, .. } => {
            for t in targets {
                if let TupleTarget::Let(n) | TupleTarget::Mut(n) | TupleTarget::Bare(n) = t {
                    f(n);
                }
            }
        }
        // 変数の名前を持たない文と、関数の中に書けない（か、書き直して無くなった）定義
        Stmt::Expr(..)
        | Stmt::AttrAssign { .. }
        | Stmt::AttrCompoundAssign { .. }
        | Stmt::If { .. }
        | Stmt::While { .. }
        | Stmt::For { .. }
        | Stmt::Match { .. }
        | Stmt::Block(_)
        | Stmt::Try { .. }
        | Stmt::Return(..)
        | Stmt::Yield(..)
        | Stmt::BlockReturn(..)
        | Stmt::LoopYield(..)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Pass
        | Stmt::Raise { .. }
        | Stmt::EventSubscribe { .. }
        | Stmt::EventUnsubscribe { .. }
        | Stmt::BreakPoint { .. }
        | Stmt::DebugLet(..)
        | Stmt::ClassDef { .. }
        | Stmt::TraitDef { .. }
        | Stmt::ProtocolDef { .. }
        | Stmt::EnumDef { .. }
        | Stmt::NewTypeDef { .. }
        | Stmt::Field { .. }
        | Stmt::Import { .. }
        | Stmt::FromImport { .. }
        | Stmt::MetaFnDef { .. }
        | Stmt::Quote(..)
        | Stmt::MetaDecorated { .. }
        | Stmt::TagDef { .. } => {}
    }
}
