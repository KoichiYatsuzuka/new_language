// interpreter/meta_state.rs — メタ関数の展開のための状態（見えている宣言・展開しているファイル・命令数の上限）と、`reflect(名前)` の検索。
//
// 展開器（`meta_expand`）が、最上位の文ごとに宣言を足しながら呼ぶ。

use super::*;

impl Interpreter {
    /// 展開器専用: このインタプリタが**コンパイル時展開の最中**だとフラグを付ける（タスク 3-4）。
    ///
    /// ⚠ これを立てると `print` が stderr へ出る。詳しい理由は `meta_expanding` の doc。
    /// このインタプリタが展開の最中か（タスク 3-4）。
    ///
    /// ⚠ 真なら `print` は stderr へ出る。外側から「このインタプリタは出力先を
    /// 切り替えている」と確かめられるようにしてある。
    /// 展開器専用: 展開時に見える宣言を 1 つ登録する（タスク 4-0）。
    ///
    /// ⚠ **前から順に呼ぶこと。** 後ろの宣言を先に入れると、§1.7 の
    /// 「自分より前だけ見られる」が崩れる。
    pub(crate) fn add_meta_decl(&mut self, name: String, decl: crate::interpreter::value::MetaDecl) {
        self.meta_decls.insert(name, decl);
    }

    /// `reflect(名前)` を引く（タスク 4-0）。
    ///
    /// ⚠ 見つからないときのエラーは**呼び出し側で作る**（「まだ宣言されていない」のか
    /// 「メタ情報を取れない種類」なのかで文面を変えたいため）。
    pub(crate) fn meta_lookup(&self, name: &str) -> Option<Value> {
        // ⚠ `reflect(x)` の `x` は**もう前の文に入っている**（前方のみ参照・§1.7）。
        //   ⇒ 推論の前提に自分の宣言を足さない（足すと再宣言になる）。
        if let Some(crate::interpreter::value::MetaDecl::Decl(decl)) = self.meta_decls.get(name) {
            return self.make_meta_value(name, Rc::clone(decl), false, None, None);
        }
        let (decl, home) = crate::meta_home::Here { file: &self.meta_file, before: &self.meta_prefix }.imported(name)?;
        // 名前は、使う側での綴り（`p.Engine`・別名）でなく宣言のもの
        let args = name.find('[').map_or("", |i| &name[i..]);
        let shown = crate::interpreter::value::MetaValue::name_of(&decl)? + args;
        self.make_meta_value(&shown, Rc::new(decl), false, None, Some(Rc::new(home)))
    }

    /// 展開器専用: 展開するファイルを差し替え、元のものを返す。
    pub(crate) fn meta_swap_file(&mut self, file: Rc<crate::meta_home::MetaFile>) -> Rc<crate::meta_home::MetaFile> {
        std::mem::replace(&mut self.meta_file, file)
    }

    /// 展開器専用: 展開しているファイル。
    pub(crate) fn meta_file(&self) -> &crate::meta_home::MetaFile {
        &self.meta_file
    }

    /// 関数の条件を読むための、今までに展開した文（`owner`: メソッドならそのクラス・`home`: `import` した宣言なら、それを書いたファイル）。
    pub(crate) fn meta_scene<R>(
        &self,
        owner: Option<&crate::ast::Stmt>,
        home: Option<&crate::meta_home::DeclHome>,
        read: impl FnOnce(crate::type_check::refine::checked::Scene) -> R,
    ) -> R {
        use crate::type_check::refine::checked::Scene;
        match home {
            Some(home) => read(Scene { before: home.body(), owner, tags: &home.tags() }),
            None => read(Scene { before: &self.meta_prefix.borrow(), owner, tags: &self.meta_file.tags }),
        }
    }

    /// 展開器専用: 展開済みの最上位の文を共有する（タスク 4-4）。
    pub(crate) fn meta_prefix_handle(&self) -> Rc<RefCell<Vec<crate::ast::Stmt>>> {
        Rc::clone(&self.meta_prefix)
    }

    /// 展開器専用: `reflect(..)` の宣言表を差し替え、元の表を返す（タスク 2-12）。
    ///
    /// ⚠ モジュールは**それぞれ自分の宣言だけ**を見る。展開の枠を移るたびに入れ替える。
    pub(crate) fn meta_swap_decls(
        &mut self,
        decls: std::collections::HashMap<String, crate::interpreter::value::MetaDecl>,
    ) -> std::collections::HashMap<String, crate::interpreter::value::MetaDecl> {
        std::mem::replace(&mut self.meta_decls, decls)
    }

    /// 展開器専用: モジュールの展開の枠を開く（タスク 2-12）。
    ///
    /// ⚠ 実行時の `exec_module` と**同じ形**にする —— モジュールの本体は**そのモジュールの大域で**
    /// 走らせる（`enter_module_frame`・名前空間の分離）。この中で定義したメタ関数は大域の添字を
    /// 持つので、後で別のモジュールから呼ばれても**自分のモジュールの名前**を引く。
    pub(crate) fn meta_push_module_frame(&mut self) {
        // 展開時の枠はモジュールの名前を持たない（クラスの `module_name` は実行時の import だけが付ける）。
        let saved = self.enter_module_frame(&[]);
        self.meta_module_frames.push(saved);
        // ⚠ 前口上（`gensym` / `compile_error` / 配置メタ関数の入口 …）はどのモジュールからも使う。
        //   値（関数）だけを置く。関数はメインの大域で走るので、フラグや `gensym` の数え上げは共有される。
        for (name, value) in self.meta_prelude.clone() {
            self.scopes[0].insert(name, Var::new(value, false));
        }
    }

    /// 展開器専用: 前口上の名前を控える（`meta_push_module_frame` がモジュールの枠にも置く）。
    ///
    /// ⚠ 呼ぶのは前口上を読み込んだ直後（メインの大域が今の大域のとき）。
    pub(crate) fn meta_set_prelude(&mut self, names: &[&str]) {
        self.meta_prelude = names
            .iter()
            .filter_map(|n| self.get_val(n).map(|v| (n.to_string(), v)))
            .collect();
    }

    /// 展開器専用: **メインの大域の**変数に代入する（配置メタ関数の見張りのフラグ・タスク 3-8）。
    ///
    /// ⚠ フラグを読む前口上の関数はメインの大域で走る。モジュールの展開の枠の中から配置メタ関数を
    ///   呼ぶときも、フラグはメインの大域のものを上げ下げしなければならない。
    pub(crate) fn meta_assign_main_global(&mut self, name: &str, value: Value) -> Result<(), String> {
        let prev = self.switch_globals(0);
        let r = self.vm_assign_global(name, value);
        self.switch_globals(prev);
        r
    }

    /// 展開器専用: モジュールの展開の枠を閉じ、その枠で定義した名前と値を返す（タスク 2-12）。
    ///
    /// ⚠ 呼び出し側の大域へは**何も登録しない**（実行時の `exec_module` と同じ・名前空間の分離）。
    ///   以前は「まだ無い名前だけ」を大域へも登録して、後ろで定義した同じモジュールのメタ関数を
    ///   引かせていたが、それは呼び出し側の名前空間を侵す。今はメタ関数が自分の大域で名前を引く。
    /// ⚠ 組み込みと同じ名前を宣言し直したものは名前空間に出ない（展開時の値としては使わない）。
    pub(crate) fn meta_pop_module_frame(&mut self) -> std::collections::HashMap<String, Value> {
        let mut members = self.module_members(&std::collections::HashMap::new());
        for (name, _) in &self.meta_prelude {
            members.remove(name);
        }
        if let Some(saved) = self.meta_module_frames.pop() {
            self.leave_module_frame(saved);
        }
        members
    }

    /// 展開用の大域に変数を宣言する（`mutable` なら `mut`、でなければ `let`）。展開器が VM の宣言の種類を知らずに済むための入口。
    pub(crate) fn meta_declare(&mut self, name: &str, mutable: bool, value: Value) -> Result<(), String> {
        let kind = if mutable { crate::vm::op::DeclKind::Mut } else { crate::vm::op::DeclKind::LetPlain };
        self.vm_declare_global(name, kind, &[], value)
    }

    /// 展開器専用: 今の枠に名前を束縛する（`const` の値・import したモジュール・タスク 2-12）。
    ///
    /// ⚠ 見るのは**今の枠だけ**。外側に同じ名前があっても隠して束縛する —— 別のモジュールに
    /// 同じ名前の `const` があっても、各モジュールのメタ関数は自分のモジュールの値を読む。
    /// ⚠ 同じ枠に既にあれば束縛しない（先に束縛した方が残る。再宣言は型検査が弾く）。`None` は、REPL が忘れた前の宣言。
    pub(crate) fn meta_bind(&mut self, name: &str, value: Value) {
        if let Some(scope) = self.scopes.last_mut() {
            if scope.get(name).is_none_or(|v| matches!(v.get_value(), Value::None)) {
                scope.insert(name.to_string(), Var::new(value, false));
            }
        }
    }

    /// メタ情報の値を作る（タスク 4-0 / 4-4）。**作り方はここ 1 か所**。
    ///
    /// `decl_not_in_prefix` は「その宣言がまだ展開済みの文に入っていない」か。
    /// 装飾子の第一引数（これから置き換えられる宣言）は入っていないので真にする。
    ///
    /// ⚠⚠ 注釈の無い変数束縛は**ここで**推論する（`binding_type`）。射影を引く時点まで
    /// 遅らせると、その間に展開が進んで前提の文が変わる。
    pub(crate) fn make_meta_value(
        &self,
        name: &str,
        decl: Rc<crate::ast::Stmt>,
        decl_not_in_prefix: bool,
        owner: Option<Rc<crate::ast::Stmt>>,
        home: Option<Rc<crate::meta_home::DeclHome>>,
    ) -> Option<Value> {
        use crate::ast::Stmt;
        let kind = crate::interpreter::value::MetaValue::kind_of(&decl)?;
        let needs_inference = matches!(
            &*decl,
            Stmt::Let(_, None, _, _) | Stmt::Mut(_, None, _, _) | Stmt::Const(_, None, _, _) | Stmt::Static(..)
        );
        let binding_type = if needs_inference {
            let prefix = self.meta_prefix.borrow();
            let ty = if let Some(home) = &home {
                crate::type_check::TypeChecker::binding_type_after(home.body(), name)
            } else if decl_not_in_prefix {
                let mut with_decl = prefix.clone();
                with_decl.push((*decl).clone());
                crate::type_check::TypeChecker::binding_type_after(&with_decl, name)
            } else {
                crate::type_check::TypeChecker::binding_type_after(&prefix, name)
            };
            ty.map(|t| t.to_string())
        } else {
            None
        };
        Some(Value::Meta(crate::interpreter::value::ShRc::new(crate::interpreter::value::MetaValue {
            kind,
            name: name.to_string(),
            decl,
            binding_type,
            owner,
            home,
        })))
    }

    /// `reflect(名前)` が引けなかったときの文面（タスク 4-0）。
    ///
    /// ⚠ 「まだ宣言されていない」と「メタ情報を取れない種類」を**言い分ける**。
    /// 同じ文面にすると、前方参照の間違いと対象違いの間違いが区別できない。
    pub(crate) fn meta_lookup_error(&self, name: &str) -> String {
        // ⚠⚠ **実行時に評価されたら「宣言されていない」ではない**（タスク 3-9）。
        //   `reflect(..)` はパース時に「メタ関数の中か、呼び出しの実引数の中」まで絞ってある（1-3）が、
        //   呼び先がメタ関数かはパース時に分からないので、`print(reflect(T))` は通る。展開器は
        //   それを評価しないので実行時にここへ来る —— 以前は宣言表が空なので
        //   「前に何も宣言されていない」と**誤報した**（実測）。
        if !self.meta_expanding {
            return format!(
                "MetaError: `reflect({name})` can only be evaluated while the compile-time expander runs \
                 — inside a metafunction, or as an argument to a metafunction call (here it is \
                 part of ordinary code, which runs at run time)"
            );
        }
        match self.meta_decls.get(name) {
            None if name.contains('.') => format!(
                "MetaError: `reflect({name})` names nothing that has meta information — it exists only for the classes, traits, enums, new_types, \
                 functions and variables that the module declares or re-exports"
            ),
            Some(crate::interpreter::value::MetaDecl::Opaque(what)) => format!(
                "MetaError: `reflect({name})` is not available — '{name}' is {what}, and meta information \
                 exists only for classes, traits, enums, functions, fields and variable bindings"
            ),
            // ⚠ 引けたのに値が作れなかった（種類の判定と値の作り方がずれた）。ここへは来ないはず。
            Some(crate::interpreter::value::MetaDecl::Decl(_)) => format!(
                "MetaError: internal — `reflect({name})` names a declaration whose meta information \
                 could not be built"
            ),
            None => format!(
                "MetaError: `reflect({name})` refers to nothing declared before this point \
                 (expansion only sees declarations above it)"
            ),
        }
    }

    /// 展開時に禁じるビルトインか（設計書 D26 / 参考N・タスク 3-7）。禁じるなら文面を返す。
    ///
    /// ⚠⚠ **判定基準は「決定的か」**（D26）。非決定的なもの（`id` はアドレス・`getenv` は環境）と
    /// I/O は禁じる。`--compile` の `.arc` キャッシュが不健全になるうえ、エディタが展開を
    /// 走らせるようになると（D5）**打鍵のたびにファイルを触る**ことになる。
    /// ⚠ 一覧は参考N の禁止表と**過不足なく一致**させてある（名前で振り分けられている
    /// ビルトインを全部洗って確かめた）。ビルトインを足したら、どちらかへ分類すること。
    pub(crate) fn meta_forbidden_builtin(&self, name: &str) -> Option<String> {
        const FORBIDDEN: &[&str] = &[
            "id",
            "getenv",
            "open",
            "close",
            "parse_ar",
            "create_flat_int_list",
            "flat_get_int",
            "flat_set_int",
        ];
        if !self.meta_expanding || !FORBIDDEN.contains(&name) {
            return None;
        }
        Some(format!(
            "`{name}` cannot be called while expanding — metafunctions may only use \
             deterministic, side-effect-free builtins (no I/O, no addresses, no environment)"
        ))
    }

    /// 展開時に禁じるレシーバか（D26 / 参考N のメソッド表・タスク 3-7）。禁じるなら文面を返す。
    ///
    /// ⚠ ファイル・非同期・イベントループ・シグナルは**レシーバの型で**止める。メソッド名で
    /// 並べると、後から足したメソッドが素通りする。`EventLoop` は大域の単一値なので、
    /// 生成を止めるだけでは足りない。
    pub(crate) fn meta_forbidden_receiver(&self, obj: &Value) -> Option<String> {
        if !self.meta_expanding {
            return None;
        }
        let what = match obj {
            Value::FileObject(_) => "files",
            Value::AsyncManager(_) => "async tasks",
            Value::EventLoop(_) => "the event loop",
            Value::Signal(_) => "signals",
            _ => return None,
        };
        Some(format!(
            "{what} cannot be used while expanding — metafunctions may only use \
             deterministic, side-effect-free operations"
        ))
    }

    pub(crate) fn is_meta_expanding(&self) -> bool {
        self.meta_expanding
    }

    pub(crate) fn set_meta_expanding(&mut self, on: bool) {
        self.meta_expanding = on;
    }

    /// 展開中の命令数の上限を張り直す（`meta_ops_left` の doc）。
    pub(crate) fn meta_reset_budget(&mut self) {
        self.meta_ops_left = META_OPS_BUDGET;
    }
}
