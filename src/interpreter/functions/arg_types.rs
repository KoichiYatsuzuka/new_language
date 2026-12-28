// functions/arg_types.rs — 呼び先が実行時に決まる呼び出しの引数を、仮引数の型の注釈と照らす（open_bugs.md の #200）。
//
// 引数の型は、呼び先が静的に分かれば型検査が照らす。ここは、分からない形のための検査:
// - 型が `function` / `Any` / `type` だけの値の呼び出し（型検査が `AstAnnotations::untyped_calls` に載せる）
// - `f(*xs)` / `f(**d)`（展開した引数の数も型も、実行するまで決まらない）
// - 組み込みが要素を渡す関数（`map(g, xs)`・`filter`・`sorted` / `min` / `max` / `xs.sort` の `key=`・open_bugs.md の #202。関数と要素の型が
//   分かれば、型検査も照らす: `type_check/call_check/let_elements.rs`）
//
// 例: `fn half(let x: float) -> float` を `let g: function = half` と受けた `g("a")` は `TypeError`。以前は `"a"` がそのまま入った。
//
// - 規則は型検査と同じ: `float` の仮引数へ `int` は渡せない。`new_type` の値は親の型の仮引数へ渡せ、`__cast__` のある値も通す（どちらも束縛が
//   値を変える・`Interpreter::cast_for_param`）。
// - 容器は外側の種類だけを見る（要素の型は値に無い・`mustbe` と同じ）。
// - 多重定義は、呼び出しの選択（`overload.rs`）が型を見るので対象外。Python から呼ぶときの照合は `eval/boundary.rs` の `check_python_args`。

use std::rc::Rc;

use crate::ast::Param;
use crate::interpreter::value::{BoundTarget, ClassValue};
use crate::interpreter::{FnValue, Interpreter, Value};

use super::let_args::without_self;

/// 評価済みの引数（名前・値・`mut` の値か）。
type Evaled = (Option<String>, Value, bool);

/// 引数の列に、展開（`*xs` / `**d`）の印があるか（`Interpreter::expand_spread_args` で広げる前に見る）。
pub(crate) fn has_spread_key(evaled: &[Evaled]) -> bool {
    use crate::ast::{KW_SPREAD_ARG_KEY, SPREAD_ARG_KEY, VARIADIC_SPREAD_ARG_KEY};
    evaled.iter().any(|(k, ..)| matches!(k.as_deref(), Some(SPREAD_ARG_KEY | KW_SPREAD_ARG_KEY | VARIADIC_SPREAD_ARG_KEY)))
}

/// 注釈を読むまでもなく合うと分かる値か（よくある型）。
fn plainly_fits(ann: &str, v: &Value) -> bool {
    matches!(
        (ann, v),
        ("int", Value::Int(_)) | ("float", Value::Float(_)) | ("str", Value::Str(_)) | ("bool", Value::Bool(_)) | ("Any" | "object", _)
    )
}

impl Interpreter {
    /// 値 `callee` の呼び出しの引数を照らす。合わなければ `TypeError`。
    #[inline(never)]
    pub(crate) fn check_arg_types(&mut self, callee: &Value, evaled: &[Evaled]) -> Result<(), String> {
        match callee {
            Value::Function(f) => {
                // 束縛メソッドの包みの仮引数は、`self`（`cls`）を除いた最初の定義のもの（`FnValue::bind`）
                match f.bound.as_deref().map(|b| &b.target) {
                    Some(BoundTarget::Methods(fs) | BoundTarget::Class(fs)) if fs.len() > 1 => Ok(()),
                    _ => self.check_args_against(&f.name, &f.params, f.globals, evaled),
                }
            }
            Value::GeneratorFn(g) => self.check_args_against(&g.name, &g.params, g.globals, evaled),
            Value::Class(c) => self.check_method_args_against(&c.rc().clone(), "__init__", &c.name, evaled),
            Value::Instance(inst) => {
                let class = inst.borrow().class().clone();
                self.check_method_args_against(&class, "__call__", "__call__", evaled)
            }
            // Rust / C / C++ の関数は、渡すときにその言語の型へ変えられなければエラーになる
            Value::NativeFunction(f) if f.from_rust => Ok(()),
            Value::NativeFunction(f) => match self.compiled_decl(f) {
                Some(decl) => self.check_args_against(&decl.name, &decl.params, decl.globals, evaled),
                None => Ok(()),
            },
            // 多重定義は選ぶときに型を見る。組み込みの型・Python / JS / C# の関数は、受け取る側が確かめる。ほかは呼べない値で、呼び出しがエラーにする
            _ => Ok(()),
        }
    }

    /// `obj.name(..)` の引数を照らす。`held` なら、フィールド・クラスの属性に入れた関数だけを見る（メソッドの引数は型検査が照らした）。
    #[inline(never)]
    pub(crate) fn check_method_arg_types(&mut self, obj: &Value, name: &str, evaled: &[Evaled], held: bool) -> Result<(), String> {
        let (class, value) = match obj {
            Value::Instance(inst) => {
                let class = inst.borrow().class().clone();
                let field = class.field_index.get(name).and_then(|&i| inst.borrow().field_value(i));
                let value = field.or_else(|| class.class_vars.get(name).cloned());
                (class, value)
            }
            Value::Class(class) => (class.rc().clone(), class.class_vars.get(name).cloned()),
            // Python のモジュールの関数の引数は、Python が確かめる
            Value::Namespace(ns) if !matches!(ns.live, Some(crate::interpreter::value::NsLive::Python(_))) => {
                return match self.namespace_member(ns, name) {
                    Some(f) => self.check_arg_types(&f, evaled),
                    None => Ok(()),
                };
            }
            // 組み込みの値のメソッドは、引数を自分で確かめる
            _ => return Ok(()),
        };
        if class.methods.contains_key(name) || class.gen_methods.contains_key(name) {
            // `C.m(obj, *xs)` の先頭の引数はレシーバ（`self` の無い `static fn` / `class_method fn` はそのまま）
            let on_class = matches!(obj, Value::Class(_));
            let takes_self = |ps: &[Param]| ps.first().is_some_and(|p| p.name == "self");
            let has_receiver = class.methods.get(name).is_some_and(|fs| fs.iter().any(|f| takes_self(&f.params)));
            let args = evaled.get(usize::from(on_class && has_receiver)..).unwrap_or_default();
            return if held { Ok(()) } else { self.check_method_args_against(&class, name, name, args) };
        }
        match value {
            Some(f) => self.check_arg_types(&f, evaled),
            None => Ok(()),
        }
    }

    /// クラスのメソッド `method`（表示する名前は `shown`）の引数を照らす。定義が 1 つでなければ見ない。
    fn check_method_args_against(&mut self, class: &Rc<ClassValue>, method: &str, shown: &str, evaled: &[Evaled]) -> Result<(), String> {
        if let Some([m]) = class.methods.get(method).map(Vec::as_slice) {
            let m = Rc::clone(m);
            return self.check_args_against(shown, receiver_removed(&m.params), m.globals, evaled);
        }
        if let Some(g) = class.gen_methods.get(method).cloned() {
            return self.check_args_against(shown, receiver_removed(&g.params), g.globals, evaled);
        }
        Ok(())
    }

    /// 引数を仮引数 `params`（レシーバを除く）の注釈と照らす。注釈の中の名前は、関数を定義したモジュールの大域 `globals` で引く。
    /// 個数と名前が合わない引数は、束縛がエラーにする。
    fn check_args_against(&mut self, callee: &str, params: &[Param], globals: u32, evaled: &[Evaled]) -> Result<(), String> {
        let mut positional = params.iter().filter(|p| !p.variadic);
        for (key, v, _) in evaled {
            let param = match key.as_deref() {
                None => positional.next(),
                Some("...") => params.iter().find(|p| p.variadic),
                Some(name) => params.iter().find(|p| p.name == name),
            };
            let Some((p, ann)) = param.and_then(|p| Some((p, p.type_ann.as_deref()?))) else { continue };
            if p.variadic {
                // 可変長の引数は 1 つの `list` に畳んである。注釈は要素の型
                let items = if let Value::List(l) = v { l.borrow().to_vec() } else { Vec::new() };
                items.iter().try_for_each(|x| self.check_one_arg(callee, p, ann, globals, x))?;
            } else {
                self.check_one_arg(callee, p, ann, globals, v)?;
            }
        }
        Ok(())
    }

    #[inline]
    fn check_one_arg(&mut self, callee: &str, p: &Param, ann: &str, globals: u32, v: &Value) -> Result<(), String> {
        if plainly_fits(ann, v) {
            return Ok(());
        }
        let prev = self.switch_globals(globals);
        let fits = self.overload_param_matches(v, ann)
            || match v {
                Value::Instance(inst) => {
                    let class = inst.borrow().class().clone();
                    // `mut` の仮引数へ渡る `new_type` の値は、束縛がエラーにする
                    self.new_type_steps_into(inst, ann).is_some() || !p.mutable && self.cast_method(&class, ann, globals).is_some()
                }
                _ => false,
            };
        self.switch_globals(prev);
        if fits {
            return Ok(());
        }
        let got = self.type_name_of(v);
        // 型検査のエラーと同じ綴り（注釈は空白を除いて持っている）
        let want = crate::type_check::InferredType::from_ann(ann).map_or_else(|| ann.to_string(), |t| t.to_string());
        Err(format!("TypeError: parameter '{}' of '{callee}' expects '{}', but got '{got}'", p.name, crate::module_path::shown_type(&want)))
    }

    /// コンパイル済みの関数 `f` の宣言（仮引数の名前と注釈を持つ）。C / C++ の関数なら `None`。
    pub(super) fn compiled_decl(&self, f: &crate::interpreter::value::NativeFnRef) -> Option<Rc<FnValue>> {
        match f.globals.and_then(|g| self.global_value_in(g, &f.fn_name)) {
            Some(Value::Function(d)) if d.bound.is_none() && d.name == f.fn_name && d.params.len() == f.n_params => Some(d.rc().clone()),
            _ => None,
        }
    }
}

/// `self` / `cls` を除いた仮引数。
fn receiver_removed(params: &[Param]) -> &[Param] {
    match params.split_first() {
        Some((p, rest)) if p.name == "cls" => rest,
        _ => without_self(params),
    }
}
