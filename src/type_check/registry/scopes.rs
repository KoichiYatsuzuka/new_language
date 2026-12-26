// type_check/registry/scopes.rs — 名前の解決の文脈（メインとモジュールごとの名前の表・フェーズ10 10-8）。

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

/// 1 つの文脈（メイン・モジュール）の名前の表（フェーズ10 10-8）。
#[derive(Default, Clone)]
pub(super) struct NameScope {
    /// 素の名前 → 修飾名（自分の宣言・`from m import x` した名前）。
    pub(super) names: HashMap<String, String>,
    /// モジュールの別名 → モジュールの修飾名（`import tags as t` の t → tags）。
    pub(super) modules: HashMap<String, String>,
    /// 外部言語のモジュールの別名 → そのスタブが宣言するクラスの素の名前（`import[cs-proc] cs_probe as cp` の
    /// cp → {Probe, Person}・ffi_value_exchange_plan.md 7-6）。外部言語のクラスは素の名前で登録したまま（10-8）なので、
    /// 型の位置の `cp.Person` は `Person` へ引き直す。⚠ 以前は `x is cp.Person` / `let p: cp.Person` が「知らない型」だった
    pub(super) foreign: HashMap<String, HashSet<String>>,
}

impl NameScope {
    /// テンプレートの具体化の名前（`Box[l.Label]`）の中を修飾名（`m.Box[labels.Label]`）へ置き換える表。モジュールの別名も
    /// 置き換える（open_bugs.md の #103）。
    pub(super) fn instance_map(&self) -> HashMap<String, String> {
        let mut map = self.modules.clone();
        map.extend(self.names.iter().map(|(k, v)| (k.clone(), v.clone())));
        map
    }
}

/// 全部の文脈の名前の表と、今の文脈。
pub(in crate::type_check) struct ModuleScopes {
    /// 文脈ごとの名前の表。0 がメインのプログラム、1 から先がモジュールごと。
    ///
    /// ⚠⚠ モジュール（Arrow のソース・`import[py]` で変換した Python のソース）で宣言したクラス・関数などは
    ///   `tags.Tag` の名前で登録する（どの `lang` が対象かは `builder::names_types_by_module`）
    ///   （収集パスが本体を書き換えたコピーを読む・`builder::qualify_module_body`）。以前は素の名前で
    ///   登録していたので、メインと同名のクラスがあると混ざった（`t.Tag(1).who()` がメインの `Tag` の
    ///   `who` の型を返していた・実測）。
    ///   素の名前・別名から修飾名へは、今の文脈の表で引き直す（`TypeRegistry::resolve`）:
    ///   - モジュールの中の素の `Tag` → `tags.Tag`（自分の宣言）
    ///   - `from tags import Tag` した `Tag` → `tags.Tag`
    ///   - `import tags as t` した `t.Tag` → `tags.Tag`
    tables: Vec<NameScope>,
    /// モジュールの修飾名（tags / `a.b`）→ `tables` の添字。
    index: HashMap<String, usize>,
    /// 今の文脈。型検査がモジュールの本体を検査する間だけ切り替える（[`Self::enter`]）。
    current: Cell<usize>,
}

impl Default for ModuleScopes {
    /// メインのプログラムの空の表だけがある状態。
    fn default() -> Self {
        Self { tables: vec![NameScope::default()], index: HashMap::new(), current: Cell::new(0) }
    }
}

impl ModuleScopes {
    /// 今の文脈の表。
    pub(super) fn current(&self) -> Option<&NameScope> {
        self.tables.get(self.current.get())
    }

    /// 今の文脈がメインのプログラムか。
    pub(super) fn in_main(&self) -> bool {
        self.current.get() == 0
    }

    /// モジュール `module` の表（知らないモジュールなら `None`）。
    pub(super) fn of_module(&self, module: &str) -> Option<&NameScope> {
        self.tables.get(self.index_of(module)?)
    }

    /// モジュール `module` の表の添字。
    pub(super) fn index_of(&self, module: &str) -> Option<usize> {
        self.index.get(module).copied()
    }

    /// 添字 `idx` の表を書き換える（収集パスだけが呼ぶ）。
    pub(super) fn table_mut(&mut self, idx: usize) -> &mut NameScope {
        &mut self.tables[idx]
    }

    /// モジュール `module` の表を足し、その添字を返す（収集パスだけが呼ぶ）。
    pub(super) fn add_module(&mut self, module: String, table: NameScope) -> usize {
        let idx = self.tables.len();
        self.tables.push(table);
        self.index.insert(module, idx);
        idx
    }

    /// 文脈 `scope` で名前 `alias` が指す Arrow のモジュール（修飾名）。
    ///
    /// `import` の別名（`NameScope::modules`）のほか、`from pkg import sub` で取り込んだモジュールも指す: `sub` が `pkg` の
    /// サブモジュールか、`pkg` が `import` で束縛した名前空間のとき（実行時と同じ順: `pkg` の宣言が先）。以前は別名だけを引いて
    /// いたので、`from pkg import sub` の `sub.Tag` が「知らない型」になっていた（open_bugs.md の #86・2026-12-23）。
    pub(super) fn module_named<'s>(&'s self, scope: &'s NameScope, alias: &str) -> Option<&'s str> {
        if let Some(m) = scope.modules.get(alias) {
            return Some(m);
        }
        let mut qualified = scope.names.get(alias)?;
        // 再エクスポートの連鎖（循環はあり得ないが、段数を限る）
        for _ in 0..16 {
            let (module, name) = qualified.rsplit_once('.')?;
            let owner = self.of_module(module)?;
            if let Some(m) = owner.modules.get(name) {
                return Some(m);
            }
            match owner.names.get(name) {
                Some(next) if next != qualified => qualified = next,
                Some(_) => return None, // `module` が宣言した型・関数
                None => return self.is_module(qualified).then_some(qualified.as_str()),
            }
        }
        None
    }

    /// `a.b.c.X` を、いちばん長いモジュールの接頭辞（`a.b`）と残り（`c.X`）に分ける。
    pub(in crate::type_check) fn split_module_prefix<'n>(&self, name: &'n str) -> Option<(&'n str, &'n str)> {
        name.match_indices('.')
            .map(|(i, _)| (&name[..i], &name[i + 1..]))
            .filter(|(p, _)| self.is_module(p))
            .last()
    }

    /// `alias.member`（`import tags as t` の `t.Tag`）が **型を修飾するモジュールのメンバー**なら、その修飾名
    /// （`tags.Tag`）。今の文脈で `alias` がモジュールの別名でなければ `None`（外部言語のモジュールは
    /// 素の名前で登録したまま・10-8。`import[py]` は修飾する・`builder::names_types_by_module`）。
    pub(in crate::type_check) fn module_member(&self, alias: &str, member: &str) -> Option<String> {
        let scope = self.current()?;
        self.module_named(scope, alias).map(|m| format!("{m}.{member}"))
    }

    /// 今の文脈で `alias` が束縛している Arrow のモジュールの名前（`import a.b` の `a` → `a`）。
    pub(in crate::type_check) fn module_of_alias(&self, alias: &str) -> Option<&str> {
        let scope = self.current()?;
        self.module_named(scope, alias)
    }

    /// `path`（`a.b`）が型レジストリの知っている Arrow のモジュールか。
    pub(in crate::type_check) fn is_module(&self, path: &str) -> bool {
        self.index.contains_key(path)
    }

    /// 書いた型名 `name`（`util.Tag`）が、**今の文脈から届かない**モジュールの型を指しているか
    /// （import していないモジュールの型・2026-10-02）。
    ///
    /// 届かないなら `Some((モジュールの名前, 今の文脈でのそのモジュールの別名))`。別名は、
    /// そのモジュールを別の名前で import していればその名前（`import tags as t` の `t`）。
    ///
    /// ⚠⚠ レジストリは型をプログラム全体の表に**修飾名**（`util.Tag`）で持つので、
    ///   `TypeRegistry::resolve` で引き直せない綴りもそのまま表を引けてしまう。以前はそのせいで、
    ///   メインが import していない（import したモジュールがさらに import した）`util` の型を
    ///   `let t: util.Tag` と書けた。
    /// ⚠ 頭がモジュールの別名（`t.Tag`）・`from` で取り込んだ名前・自分の宣言は届く。
    /// ⚠ モジュールの名前の接頭辞を持たない綴り（Python の入れ子クラス `Outer.Inner` など）は
    ///   対象外（`None`）。ここが答えるのは「どのモジュールの型か」が綴りから判るものだけ。
    pub(in crate::type_check) fn unreachable_module_type(&self, name: &str) -> Option<(String, Option<String>)> {
        if !name.contains('.') || name.starts_with(crate::module_path::ABSOLUTE_PREFIX) {
            return None;
        }
        let scope = self.current()?;
        if scope.names.contains_key(name) {
            return None;
        }
        if let Some((head, _)) = name.split_once('.') {
            if self.module_named(scope, head).is_some() {
                return None;
            }
        }
        // いちばん長いモジュールの接頭辞（`a.b.Tag` は `a.b`）。
        let module = self.split_module_prefix(name)?.0.to_string();
        let alias = scope
            .modules
            .iter()
            .filter(|(_, m)| **m == module)
            .map(|(a, _)| a.clone())
            .min();
        Some((module, alias))
    }

    /// モジュール `module` の本体を検査する間、名前をその文脈で引く。戻り値は元の文脈（[`Self::leave`] へ）。
    /// ⚠ 知らないモジュール（外部言語・読み込めていない）は文脈を変えない。
    pub(in crate::type_check) fn enter(&self, module: &str) -> usize {
        let prev = self.current.get();
        if let Some(&i) = self.index.get(module) {
            self.current.set(i);
        }
        prev
    }

    /// 添字 `idx` の表の文脈で名前を引く（収集パスだけが呼ぶ）。戻り値は元の文脈（[`Self::leave`] へ）。
    pub(super) fn enter_table(&self, idx: usize) -> usize {
        self.current.replace(idx)
    }

    /// 今の文脈のモジュールの修飾名（入口は空）。
    pub(in crate::type_check) fn current_module(&self) -> &str {
        let at = self.current.get();
        self.index.iter().find(|(_, i)| **i == at).map_or("", |(m, _)| m)
    }

    /// [`Self::enter`]・[`Self::enter_table`] と対で呼ぶ。
    pub(in crate::type_check) fn leave(&self, prev: usize) {
        self.current.set(prev);
    }
}
