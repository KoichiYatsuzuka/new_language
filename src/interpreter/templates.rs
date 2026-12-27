// templates.rs — テンプレートの具体化の呼び出し
// (check_template_constraints / type_satisfies_trait / instantiate_template / register_mono_instance)
//
// ⚠⚠ **具体化は展開時に作る**（D36・タスク 2-16）。展開器（`meta_expand::monomorph`）が
// 具体化を普通の宣言（`Box[int]`）として置き、それが定義された時点で `(テンプレート, 型引数)` の
// 組で登録される（`register_mono_instance`）。ここは呼び出しのたびに制約を確かめ、登録済みの
// 具体化を呼ぶだけで、型変数の置換（`crate::template_subst`）はしない。


use crate::ast::{CallArg, TemplateParam};

use super::{DictData, Interpreter, ModuleState, Value};
use crate::interpreter::value::TemplateId;

/// [`TemplateInstances::found`] の表。
type FoundInstances = std::collections::HashMap<(TemplateId, u32), Vec<(Vec<String>, Value)>>;

/// 具体化の登録: テンプレートの番号ごとの、展開時に作って定義し終えた具体化。
#[derive(Default)]
pub(super) struct TemplateInstances {
    /// 定義した具体化（定義した大域の添字・型引数の綴り・値）。
    made: std::collections::HashMap<TemplateId, Vec<(u32, Vec<String>, Value)>>,
    /// 引き終えた綴り: `(テンプレート, 綴りを書いた大域)` → 型引数の綴りごとの具体化。数は少ないので順に照らす（呼び出しのたびに
    /// 鍵の文字列を作らない）。
    ///
    /// ⚠ 大域も鍵に入れる: 同じ綴り `Tag` が、ファイルごとに別のクラスを指す（open_bugs.md の #45）。
    found: std::cell::RefCell<FoundInstances>,
}

impl ModuleState {
    /// 読み込み済みの外部言語のスタブ（C# / JS / C++ / Rust）が宣言する、名前 `name` のクラス。`module` は、型の綴りでのスタブの名前
    /// （C / C++ はヘッダの名前・[`crate::module_path::type_module_name`]）。`import[cs-proc] cs_probe as cp` だけのファイルでも、スタブの
    /// クラスは素の名前（`Person`）で書けるので、`None` なら全部のスタブから探す（2 つにあって決まらなければ `None`）。
    pub(crate) fn stub_class(interp: &Interpreter, module: Option<&str>, name: &str) -> Option<Value> {
        let named = |path: &std::path::Path, want: &str| {
            crate::module_path::type_module_name(&[path.to_string_lossy().into_owned()]) == want
        };
        let mut found = interp.module_cache.iter().filter_map(|((lang, path), state)| match state {
            _ if crate::module_path::is_arrow_source_lang(lang) || lang == "py" => None,
            ModuleState::Loaded(ns) if module.is_none_or(|want| named(path, want)) => {
                interp.namespace_member(ns, name).filter(|v| matches!(v, Value::Class(_)))
            }
            _ => None,
        });
        found.next().filter(|_| found.next().is_none())
    }

    /// `class` が、外部言語のスタブ（C# / JS / C++ / Rust）が宣言したクラスか。その型の値は `Value::Instance` とは限らない（C# のオブジェクトは
    /// `Value::CsObject`）。
    pub(crate) fn is_stub_class(interp: &Interpreter, class: &crate::interpreter::ClassValue) -> bool {
        interp.module_cache.iter().any(|((lang, _), state)| match state {
            _ if crate::module_path::is_arrow_source_lang(lang) || lang == "py" => false,
            ModuleState::Loaded(ns) => {
                matches!(interp.namespace_member(ns, &class.name), Some(Value::Class(c)) if c.desc == class.desc)
            }
            _ => false,
        })
    }
}

impl TemplateInstances {
    /// 引き終えた綴りを忘れる（対話 REPL で、名前が別のクラスを指すようになりうるとき）。
    pub(super) fn forget_found(&mut self) {
        self.found.get_mut().clear();
    }
}

/// テンプレート実体化に渡す呼び出し引数（#27-c）。
///
/// ツリーウォークは AST のまま、VM はスタックから取った評価済み値を渡す。**評価の時点を
/// ずらさない**ために、`instantiate_template_args` は最後まで未評価のまま持ち回り、
/// 呼び先へ渡す直前に `into_evaled` する。
pub(crate) enum TemplateArgs<'a> {
    Ast(&'a [CallArg]),
    /// 評価済みの引数と、型を照らすか（展開した引数・`functions/arg_types.rs`）
    Evaled(Vec<(Option<String>, Value, bool)>, bool),
}

impl TemplateArgs<'_> {
    fn into_evaled(
        self,
        it: &mut Interpreter,
    ) -> Result<Vec<(Option<String>, Value, bool)>, String> {
        match self {
            TemplateArgs::Ast(args) => it.eval_call_args(args),
            TemplateArgs::Evaled(v, _) => Ok(v),
        }
    }
}

impl Interpreter {
    /// 各具体型引数がテンプレートパラメータの trait 制約を満たすか検証する。
    ///
    /// - `template_params`: テンプレートパラメータリスト（型変数名と制約）
    /// - `type_args`: 呼び出し時に渡された具体型名のリスト
    ///
    /// 戻り値: `Ok(())` — すべての制約を満たす。`Err(message)` — 型引数数不一致または制約違反
    pub(super) fn check_template_constraints(
        &self,
        template_params: &[TemplateParam],
        type_args: &[String],
    ) -> Result<(), String> {
        if template_params.len() != type_args.len() {
            return Err(format!(
                "TemplateError: expected {} type argument(s), got {}",
                template_params.len(),
                type_args.len()
            ));
        }
        // 各型変数とその具体型を対応付けて制約を検証する
        for (param, type_name) in template_params.iter().zip(type_args.iter()) {
            for constraint in &param.constraints {
                if !self.type_satisfies_trait(type_name, constraint)? {
                    return Err(format!(
                        "TemplateError: type `{type_name}` does not satisfy trait `{constraint}` \
                         (required for template parameter `{}`)",
                        param.name
                    ));
                }
            }
        }
        Ok(())
    }

    /// 指定した型名が trait を実装しているか（`bases` に含まれているか）を返す。
    ///
    /// 組み込み型（`int`, `str` 等）は trait を実装していないため常に `false` を返す。
    ///
    /// - `type_name`: 検査する型の名前（スコープから検索される）
    /// - `trait_name`: 実装されているか確認する trait 名
    ///
    /// 戻り値: `Ok(true)` — 実装あり、`Ok(false)` — 実装なし、`Err` — 型が未定義
    pub(super) fn type_satisfies_trait(
        &self,
        type_name: &str,
        trait_name: &str,
    ) -> Result<bool, String> {
        match self.type_target(type_name) {
            // ⚠ trait の名前はテンプレートのモジュールのもの。どの trait かは展開のときに確かめてあり（`TypeNames::implements`）、
            //   ここは名前だけを見る
            Some(Value::Class(cls)) => {
                let bare = |n: &str| crate::trait_home::bare_name(n) == crate::trait_home::bare_name(trait_name);
                Ok(cls.bases.iter().any(|b| bare(b)))
            }
            Some(_) => Ok(false), // クラスでない値は trait を実装していない
            None if self.get_val(type_name).is_some() || type_name.contains('[') => Ok(false), // 組み込みの型
            None => Err(format!("NameError: type `{type_name}` is not defined")),
        }
    }

    /// テンプレート関数・クラス・ジェネレータの具体化を呼ぶ（具体化そのものは展開時に作ってある）。
    ///
    /// ディスパッチ先:
    /// - `TemplateFn`: 登録済みの具体化（普通の関数）を実行
    /// - `TemplateClass`: 登録済みの具体化（普通のクラス）をインスタンス化
    /// - `TemplateGenFn`: 登録済みの具体化をジェネレータ関数として実行
    /// - `Type("dict")`: `dict[K, V](...)` の組み込み辞書コンストラクタとして処理
    ///
    /// - `tmpl_val`: 実体化するテンプレート値
    /// - `type_args`: 具体型名のリスト（テンプレートパラメータと同数）
    /// - `call_args`: 実体化後の関数/コンストラクタ呼び出し引数（AST または評価済み）
    ///
    /// 戻り値: `Ok(Value)` — 実行結果またはインスタンス。`Err(message)` — 制約違反・型エラー等
    ///
    /// ⚠ 引数は `TemplateArgs` のまま持ち回り、**各分岐が呼び先へ渡す直前**に評価する。
    /// 先に評価してしまうと、制約検証（`check_template_constraints`）より前に引数の
    /// 副作用が起きてツリーウォークと順序がずれる（#27-c）。
    pub(super) fn instantiate_template(
        &mut self,
        tmpl_val: Value,
        type_args: &[String],
        call_args: &[CallArg],
    ) -> Result<Value, String> {
        self.instantiate_template_args(tmpl_val, type_args, TemplateArgs::Ast(call_args))
    }

    /// 評価済み引数でテンプレートを実体化する（VM の `Op::CallTemplate` 用・#27-c）。
    /// `instantiate_template` と**同一の本体**を通る。
    pub(crate) fn instantiate_template_evaled(
        &mut self,
        tmpl_val: Value,
        type_args: &[String],
        evaled: Vec<(Option<String>, Value, bool)>,
        check_types: bool,
    ) -> Result<Value, String> {
        self.instantiate_template_args(tmpl_val, type_args, TemplateArgs::Evaled(evaled, check_types))
    }

    fn instantiate_template_args(
        &mut self,
        tmpl_val: Value,
        type_args: &[String],
        call_args: TemplateArgs<'_>,
    ) -> Result<Value, String> {
        match tmpl_val {
            Value::TemplateFn(tmpl) => {
                // テンプレート関数: 制約を検証し、展開時に作った具体化（普通の関数）を実行する。
                // 制約検証は毎回行う（安価・エラー意味論を保つ）。
                self.check_template_constraints(&tmpl.template_params, type_args)?;
                // ⚠⚠ **具体化は展開時に作る**（D36・タスク 2-16）。展開器が置いた宣言は、定義された
                //   時点で登録される（`register_mono_instance`）。実行時には作らない。
                let Some(Value::Function(fn_val)) = self.find_instance(tmpl.id, type_args) else {
                    return Err(Self::not_instantiated(&tmpl.name, type_args));
                };
                let check_types = matches!(call_args, TemplateArgs::Evaled(_, true));
                let mut evaled = call_args.into_evaled(self)?;
                let callee = Value::Function(fn_val);
                self.check_let_args(&callee, &evaled)?;
                if check_types {
                    self.check_arg_types(&callee, &evaled)?;
                }
                let Value::Function(fn_val) = callee else { unreachable!("built above") };
                self.exec_fn_evaled(fn_val.rc().clone(), &mut evaled, None, None)
            }
            Value::TemplateClass(tmpl) => {
                // テンプレートクラス: 制約を検証し、展開時に作った具体化（普通のクラス）をインスタンス化する。
                //
                // ⚠ 制約検証は**キャッシュ引きの前に毎回**行う（関数側と同じ・エラー意味論を保つ）。
                // ⚠ 同じ型引数の具体化は**同じクラス**（展開時に 1 回だけ作る）。`Value::Class` の等値
                //    （クラスの型記述子の比較）も R3 の属性 IC もこれを前提にしている（D3）。
                self.check_template_constraints(&tmpl.template_params, type_args)?;
                // ⚠⚠ **具体化は展開時に作る**（D36・タスク 2-16）。展開器が置いたクラスは、定義された
                //   時点で登録される（`register_mono_instance`）。実行時には作らない。
                //   クラス変数の初期化もその定義で済んでいる。
                let Some(Value::Class(cls)) = self.find_instance(tmpl.id, type_args) else {
                    return Err(Self::not_instantiated(&tmpl.name, type_args));
                };
                // ⚠ 引数の評価は**クラスが決まった後**（既存の順序を保つ。先に評価すると
                //   制約検証より前に副作用が起きる）。
                let evaled = call_args.into_evaled(self)?;
                self.instantiate_evaled(cls.rc().clone(), evaled)
            }
            Value::TemplateGenFn(tmpl) => {
                // テンプレートジェネレータ関数: 展開時に作った具体化をジェネレータとして実行する。
                self.check_template_constraints(&tmpl.template_params, type_args)?;
                // ⚠⚠ **具体化は展開時に作る**（D36・タスク 2-16・関数と同じ）。
                let Some(Value::GeneratorFn(gen_fn)) = self.find_instance(tmpl.id, type_args) else {
                    return Err(Self::not_instantiated(&tmpl.name, type_args));
                };
                let evaled = call_args.into_evaled(self)?;
                self.exec_generator_evaled(gen_fn.rc().clone(), evaled, None, true)
            }
            // Signal[T]() — 型付きシグナルを生成する（型引数は型チェックの注釈としてのみ使用）
            Value::Type(ref t) if t == "Signal" => {
                Ok(Value::Signal(crate::interpreter::value::SharedColl::from_data(
                    super::event_loop::SignalData::new(),
                )))
            }
            // 組み込み辞書型コンストラクタ: `dict[KeyType, ItemType](...)`
            Value::Type(ref t) if t == "dict" => {
                if type_args.len() != 2 {
                    return Err(format!(
                        "TypeError: dict requires exactly 2 type arguments [key_type, item_type], got {}",
                        type_args.len()
                    ));
                }
                let key_type = type_args[0].clone();
                let item_type = type_args[1].clone();

                let call_args = call_args.into_evaled(self)?;
                if call_args.is_empty() {
                    // `dict[K, V]()` — 空の型付き辞書を生成する
                    Ok(Value::Dict(crate::interpreter::DictRef::new(DictData::new(
                        key_type, item_type,
                    ))))
                } else if call_args.len() == 1 {
                    // `dict[K, V]({key: val, ...})` — 辞書リテラルから型付き辞書を生成する
                    let arg_val = call_args[0].1.clone();
                    match arg_val {
                        Value::Dict(src_rc) => {
                            let src = src_rc.borrow();
                            let src_keys = src.all_keys();
                            let src_vals = src.all_items();
                            // 各キーと値が宣言された型と一致するか検査する
                            for k in &src_keys {
                                if !Self::value_matches_type(k, &key_type) {
                                    return Err(format!(
                                        "StaticTypeError: dict key type mismatch: \
                                         expected '{}', got '{}'",
                                        key_type,
                                        self.type_name(k)
                                    ));
                                }
                            }
                            for v in &src_vals {
                                if !Self::value_matches_type(v, &item_type) {
                                    return Err(format!(
                                        "StaticTypeError: dict item type mismatch: \
                                         expected '{}', got '{}'",
                                        item_type,
                                        self.type_name(v)
                                    ));
                                }
                            }
                            // 型チェック通過後にソースデータをコピーして新しい型付き辞書を構築する
                            let made = crate::interpreter::DictRef::new(DictData::new(key_type, item_type));
                            for (k, v) in src_keys.into_iter().zip(src_vals) {
                                self.dict_set(&made, k, v)?;
                            }
                            Ok(Value::Dict(made))
                        }
                        _ => Err(
                            "TypeError: dict constructor argument must be a dict literal `{...}`"
                                .to_string(),
                        ),
                    }
                } else {
                    Err("TypeError: dict constructor takes 0 or 1 argument".to_string())
                }
            }
            _ => Err("TemplateError: expression is not a template".to_string()),
        }
    }

    /// 展開時に作られていない具体化を実行しようとしたときの文面（D36・タスク 2-16）。
    ///
    /// ⚠ ふつうは起きない（展開器が書かれた具体化をすべて作る）。起きるのは、デバッガで新しい
    ///   具体化を書いたとき・関数の中の `import` のように展開器が降りない場所のテンプレートだけ。
    fn not_instantiated(name: &str, type_args: &[String]) -> String {
        format!(
            "TemplateError: '{}' is not instantiated — template instantiations are made before the \
             program runs (in the REPL, when a block is run), and this one was not made there; the \
             debugger cannot make new instantiations",
            crate::template_subst::instance_name(name, type_args)
        )
    }

    /// 具体化を引き終えた綴りを忘れる（REPL のブロックの始め: 名前が別のクラスを指すようになりうる）。
    pub fn forget_instance_lookups(&mut self) {
        self.template_instances.forget_found();
    }

    /// 名前 `name`（`Box[int]`）が、今の大域で見えるテンプレートの作り済みの具体化なら、その値。
    ///
    /// 具体化は**テンプレートを宣言したモジュール**の大域に `Box[int]` という名前で入る。`from m import Box` した側と、`Box` を
    /// 再エクスポートしたモジュールの大域には無いので、名前の探索の最後（[`Self::builtin_value`]）と名前空間の読み
    /// （[`Self::namespace_member`]）がここで引く（open_bugs.md の #81）。
    /// ⚠ 自分の大域に覚えない: `from m2 import Box` で `Box` を束縛し直したとき（REPL）に、前の具体化を返さないため。
    pub(crate) fn imported_instance(&self, name: &str) -> Option<Value> {
        let (base, args) = crate::template_subst::split_instance_name(name)?;
        self.template_instance(&self.get_val(base)?, args)
    }

    /// テンプレートの値 `template` の、型引数 `args` の作り済みの具体化（無ければ `None`）。
    pub(crate) fn template_instance(&self, template: &Value, args: Vec<String>) -> Option<Value> {
        let id = match template {
            Value::TemplateClass(t) => t.id,
            Value::TemplateFn(t) => t.id,
            Value::TemplateGenFn(t) => t.id,
            _ => return None,
        };
        self.find_instance(id, &args)
    }

    /// テンプレート `id` の、今の大域で `args` と書いた型引数の具体化。
    ///
    /// ⚠⚠ 型引数は**指すクラス**で照らす。綴りは書いたファイルの名前なので、同じクラスが `l.Tag` と `Tag` になり、同じ `Tag` が別のクラスを
    ///   指す。以前は綴りで引いたので、入口のファイルのクラス `Tag` を渡した `c.is_it[Tag]` が、テンプレートのモジュールの `Tag` の
    ///   具体化を呼んでいた（open_bugs.md の #45）。
    fn find_instance(&self, id: TemplateId, args: &[String]) -> Option<Value> {
        let key = (id, self.cur_globals);
        if let Some((_, v)) = self.template_instances.found.borrow().get(&key).and_then(|f| f.iter().find(|(a, _)| a == args)) {
            return Some(v.clone());
        }
        let identify = |globals: u32, args: &[String]| args.iter().map(|a| self.type_identity(globals, a)).collect::<Vec<_>>();
        let wanted = identify(self.cur_globals, args);
        let made = self.template_instances.made.get(&id)?;
        let (_, _, value) = made.iter().rev().find(|(globals, args, _)| identify(*globals, args) == wanted)?;
        self.template_instances.found.borrow_mut().entry(key).or_default().push((args.to_vec(), value.clone()));
        Some(value.clone())
    }

    /// 大域 `globals` で書いた型引数 `arg` の、名前を指すものの番号に替えた綴り（`list[l.Tag]` → `list[#1234]`）。
    fn type_identity(&self, globals: u32, arg: &str) -> String {
        let mut out = String::with_capacity(arg.len());
        let mut word = String::new();
        let flush = |word: &mut String, out: &mut String| {
            let target = if word.is_empty() { None } else { self.type_value_in(globals, word).or_else(|| ModuleState::stub_class(self, None, word)) };
            match target {
                Some(Value::Class(c)) => out.push_str(&format!("#{}", c.desc.addr())),
                Some(Value::Trait(t) | Value::Protocol(t)) => out.push_str(&format!("#{}", t.addr())),
                Some(Value::TemplateClass(t)) => out.push_str(&format!("#{:?}", t.id)),
                Some(Value::PyObject(h)) => out.push_str(&format!("#{:p}", h.identity())),
                _ => out.push_str(word),
            }
            word.clear();
        };
        crate::dep_syntax::each_char(arg, &mut |_, c, quoted| {
            if !quoted && (c.is_alphanumeric() || matches!(c, '_' | '.')) {
                word.push(c);
            } else {
                flush(&mut word, &mut out);
                if !c.is_whitespace() || quoted {
                    out.push(c);
                }
            }
        });
        flush(&mut word, &mut out);
        out
    }

    /// 単相化した宣言（`Box[int]`）を定義したときに、**定義したスコープで見えるテンプレート**の
    /// 具体化としてキャッシュへ登録する（タスク 2-15）。
    ///
    /// ⚠⚠ 以前（2-8）は具体化の式のたびに**呼び出し側の名前** `Box[int]` を引いていた。メインと
    ///   `import` したモジュールが同じ名前のテンプレートを持つと、`m.Box[int](..)` が**メインの**
    ///   `Box[int]` を使っていた（実測）。テンプレートの値（の同一性）で結び付ければ取り違えない。
    ///   定義はテンプレートと同じ本体の最上位にあるので、ここで引く `Box` はそのテンプレート。
    pub(crate) fn register_mono_instance(&mut self, name: &str, value: &Value) {
        let Some((base, args)) = crate::template_subst::split_instance_name(name) else {
            return;
        };
        let tmpl = self
            .scopes
            .last()
            .and_then(|s| s.get(base))
            .map(|v| v.get_value())
            .or_else(|| self.vm_load_name(base));
        let id = match (tmpl, value) {
            (Some(Value::TemplateClass(t)), Value::Class(_)) => t.id,
            (Some(Value::TemplateFn(t)), Value::Function(_)) => t.id,
            (Some(Value::TemplateGenFn(t)), Value::GeneratorFn(_)) => t.id,
            _ => return,
        };
        let globals = self.cur_globals;
        let made = self.template_instances.made.entry(id).or_default();
        made.retain(|(g, a, _)| !(*g == globals && *a == args));
        made.push((globals, args, value.clone()));
        self.template_instances.forget_found();
    }


}
