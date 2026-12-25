// type_check/refine/sigs/names.rs — モジュールごとの、最上位の名前の引き方（書いた名前 → 修飾名）。

use std::collections::HashMap;

/// 1 つのモジュールの、最上位の名前の引き方。
///
/// 型レジストリの `NameScope` と同じことを、型検査の前の構文木だけから引く（依存型を消す処理は、型レジストリを作る前に走る）。
#[derive(Default)]
pub(super) struct Scope {
    /// 宣言した名前・`from m import x` した名前 → 修飾名
    pub(super) names: HashMap<String, String>,
    /// モジュールの別名 → モジュールの名前
    pub(super) modules: HashMap<String, String>,
}

/// モジュールの名前 → その最上位の名前の引き方。
#[derive(Default)]
pub(super) struct NameTable(pub(super) HashMap<String, Scope>);

/// 修飾名（`module` が空ならメインのプログラム）。具体化の名前は [`NameTable::declared_name`]。
pub(crate) fn qualify(module: &str, name: &str) -> String {
    let name = crate::module_path::shown_type(name);
    if module.is_empty() { name.to_string() } else { format!("{module}.{name}") }
}

/// `Mat[m.Tag]` を、`Mat` と `[m.Tag]` に分ける（型引数が無ければ後ろは空）。
fn split_args(name: &str) -> (&str, &str) {
    name.split_at(name.find('[').unwrap_or(name.len()))
}

/// 型の綴り `written` の中の名前（`.` でつないだものは 1 つ）を `f` の答えに置き換える。
fn map_words(written: &str, f: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(written.len());
    let mut rest = written;
    while !rest.is_empty() {
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).unwrap_or(rest.len());
        if end > 0 {
            out.push_str(&f(&rest[..end]));
        }
        let next = rest[end..].chars().next().map_or(0, char::len_utf8);
        out.push_str(&rest[end..end + next]);
        rest = &rest[end + next..];
    }
    out
}

impl NameTable {
    /// モジュール `module` の中で `written`（`Mat`・`m.Mat`・`Mat[m.Tag]`）と書いた名前の修飾名。型引数は、宣言した名前だけを修飾名にする
    /// （`m.Mat[m.Tag]`・`m.Mat[int]`）。
    pub(super) fn resolve_in(&self, module: &str, written: &str) -> String {
        let (base, args) = split_args(written);
        map_words(base, |w| self.resolve_word(module, w)) + &self.resolve_args(module, args)
    }

    /// モジュール `module` が最上位で宣言した `name` の修飾名。具体化の型引数は [`Self::resolve_in`] と同じ綴りにするので、`m` が自分の
    /// `Tag` で作った `Mat[Tag]`（`m.Mat[m.Tag]`）と、入口の `Tag` で作った `Mat[__mod__.__entry__.Tag]`（`m.Mat[Tag]`）は別の名前になる。
    pub(super) fn declared_name(&self, module: &str, name: &str) -> String {
        let (base, args) = split_args(name);
        qualify(module, base) + &self.resolve_args(module, args)
    }

    fn resolve_args(&self, module: &str, args: &str) -> String {
        let known = |w: &str| w.starts_with(crate::module_path::ABSOLUTE_PREFIX) || self.declares(module, w);
        map_words(args, |w| if known(w) { self.resolve_word(module, w) } else { w.to_string() })
    }

    /// `word`（`Tag`・`m.Tag`）の頭が、モジュール `module` の宣言した名前か、取り込んだ名前か。
    fn declares(&self, module: &str, word: &str) -> bool {
        let head = word.split('.').next().unwrap_or(word);
        self.0.get(module).is_some_and(|s| s.names.contains_key(head) || s.modules.contains_key(head))
    }

    fn resolve_word(&self, module: &str, word: &str) -> String {
        if word.starts_with(crate::module_path::ABSOLUTE_PREFIX) {
            return crate::module_path::shown_type(word).into_owned();
        }
        let (mut module, mut word) = (module.to_string(), word.to_string());
        // 再エクスポート（`from core import x` した名前を、さらに取り込む）をたどる
        for _ in 0..16 {
            let Some(scope) = self.0.get(&module) else { break };
            let (head, tail) = word.split_once('.').map_or((word.as_str(), None), |(h, t)| (h, Some(t)));
            let next = match (scope.names.get(head), scope.modules.get(head), tail) {
                (Some(q), _, None) => q.clone(),
                (_, Some(m), Some(t)) => format!("{m}.{t}"),
                // `from pkg import sub` した `sub.x`
                (Some(q), None, Some(t)) => format!("{q}.{t}"),
                _ => return qualify(&module, &word),
            };
            // いちばん長いモジュールの名前で、続きを引く
            let split = next.match_indices('.').map(|(i, _)| i).filter(|i| self.0.contains_key(&next[..*i])).next_back();
            let Some(i) = split else { return next };
            let (m, w) = (next[..i].to_string(), next[i + 1..].to_string());
            if m == module && w == word {
                return next;
            }
            (module, word) = (m, w);
        }
        qualify(&module, &word)
    }

    /// 修飾名 `q` のものを、モジュール `module` の中で指す名前（`from m import is_sorted as ok` なら `ok`）。
    pub(super) fn name_for(&self, module: &str, q: &str) -> Option<String> {
        let scope = self.0.get(module)?;
        scope.names.keys().filter(|n| self.resolve_in(module, n) == q).min().cloned()
    }

    /// 型 `ann` の中の名前のうち、モジュール `from` と `to` で違うものを指すもの。
    pub(super) fn other_type_names(&self, ann: &str, from: &str, to: &str) -> Option<String> {
        let words = ann.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).filter(|w| !w.is_empty());
        words
            .filter(|_| from != to)
            .filter(|w| self.declares(from, w) || self.declares(to, w))
            .find(|w| self.resolve_in(from, w) != self.resolve_in(to, w))
            .map(str::to_string)
    }
}
