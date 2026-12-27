// type_check/call_check/operand_methods.rs — 演算子・添字・反復・組み込み関数が呼ぶメソッド（`__add__` / `__abs__` …）を、値のクラスが
// 持たないときの検査（open_bugs.md #184・#193）。

use super::*;

/// 組み込み関数 `name` が 1 つの引数に求めるメソッド（どれか 1 つがあればよい）。`None` は、この表で見ない関数。
fn needed_methods(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "abs" => &["__abs__"],
        "round" => &["__round__"],
        "float" => &["__float__", "__index__"],
        "complex" => &["__complex__", "__float__", "__index__"],
        "int" => &["__int__", "__index__"],
        "hex" | "oct" | "bin" => &["__index__"],
        "next" => &["__next__"],
        "reversed" => &["__reversed__"],
        _ => return None,
    })
}

impl TypeChecker {
    /// 型 `ty` の値が、メソッド `methods` のどれも持たないクラスのインスタンスと言えるか。見るのは Arrow のクラスと `new_type`（組み込みの
    /// `Index` / `Size` / `Path` / `pointer` は、演算のメソッドを 1 つも持たない）で、ほかの型・外部言語のクラス・組み込みのクラス
    /// （`FileObject` は反復できる）・型変数は偽。trait と protocol は、宣言していなければ真（宣言したメンバーだけを使える）。
    pub(in crate::type_check) fn instance_lacks(&self, ty: &InferredType, methods: &[&str]) -> bool {
        let ty = &self.resolve_protocols(ty);
        let of_protocol = match ty {
            InferredType::NamedInstance(n) if crate::builtin_names::is_builtin_new_type(n) && !self.registry.arrow_class_names().contains(n) => return true,
            InferredType::NamedInstance(_) | InferredType::GenericInstance { .. } => false,
            InferredType::Protocol(..) => true,
            _ => return false,
        };
        self.class_and_subst(ty).is_some_and(|(class, _)| {
            let own_trait = || self.registry.is_known_trait(&class) && !crate::type_check::names::is_runtime_global_name(&class);
            let arrow = || self.registry.arrow_class_names().contains(&class) || self.user_new_type_base(ty).is_some() || own_trait();
            // protocol の値は組み込みの列かもしれないので、`__getitem__` を要求していれば反復できる
            let indexed = || of_protocol && methods.contains(&"__iter__") && self.member_exists(&class, "__getitem__");
            (of_protocol || arrow()) && !methods.iter().any(|m| self.member_exists(&class, m)) && !indexed()
        })
    }

    /// 組み込み関数 `name` の引数が、関数の呼ぶメソッドを持つか（`abs(a)` の `__abs__`・`max(a, b)` の `__lt__`・`list(a)` の `__iter__`）。
    /// 持たなければ実行時に必ず `TypeError` になる。
    ///
    /// ⚠ 見るのはクラスのインスタンス（・`new_type` の値・protocol の値）だけ。組み込みの型の値は、宣言（`builtins.ars`）の仮引数と
    ///   それぞれの検査（`check_len_argument` など）が見る。
    pub(super) fn check_builtin_operand_methods(&mut self, name: &str, arg_data: &[(Option<String>, InferredType)], args: &[CallArg]) {
        let positional: Vec<(usize, InferredType)> =
            arg_data.iter().enumerate().filter(|(_, (k, _))| k.is_none()).map(|(i, (_, t))| (i, t.clone())).collect();
        // 回せない組み込みの型（`sum(5)`・`sorted(None)`）。展開があると、引数が 1 つだけか（`max(3, *xs)`）分からない
        let spread = Self::has_spread_arg(args);
        let scalar = |t: &InferredType| {
            use InferredType as T;
            !spread && matches!(t, T::Int | T::UInt | T::Float | T::Complex | T::Bool | T::None | T::Function { .. })
        };
        let has_kw = |n: &str| arg_data.iter().any(|(k, _)| k.as_deref() == Some(n));
        if let Some(methods) = needed_methods(name) {
            if let Some((i, ty)) = positional.first() {
                self.check_operand_method(name, ty, methods, Self::arg_expr(args, *i));
            }
            return;
        }
        // 反復する引数
        let iterated: &[(usize, InferredType)] = match (name, positional.len()) {
            ("list" | "tuple" | "set" | "frozenset" | "enumerate" | "sorted" | "all" | "any" | "sum", 1..) => &positional[..1],
            ("iter" | "min" | "max", 1) => &positional,
            ("zip", _) => &positional,
            ("map" | "filter", 2..) => &positional[1..],
            _ => &[],
        };
        for (i, ty) in iterated {
            if scalar(ty) || self.instance_lacks(ty, &["__iter__"]) {
                let kind = TypeErrorKind::Operation(OperationError::NotIterable { ty: ty.clone() });
                self.report_error_at_opt(Self::arg_expr(args, *i), StaticTypeError { kind, span: None });
                return;
            }
        }
        // 比べる値・足す値（引数の並びか、反復する引数の要素）
        let elements = |tc: &Self| positional.first().map(|(i, t)| (*i, tc.iter_element_type(t)));
        let (methods, values): (&[&str], Vec<(usize, InferredType)>) = match (name, positional.len()) {
            ("min" | "max", 2..) if !has_kw("key") => (&["__lt__", "__gt__"], positional.clone()),
            ("min" | "max" | "sorted", 1) if !has_kw("key") => (&["__lt__", "__gt__"], elements(self).into_iter().collect()),
            ("sum", 1) if !has_kw("start") => (&["__radd__"], elements(self).into_iter().collect()),
            _ => return,
        };
        for (i, ty) in values {
            if self.check_operand_method(name, &ty, methods, Self::arg_expr(args, i)) {
                return;
            }
        }
    }

    /// 値の型 `ty` が `methods` のどれも持たないなら `name()` に使えないとエラーにして `true` を返す。
    fn check_operand_method(&mut self, name: &str, ty: &InferredType, methods: &[&str], at: Option<&Expr>) -> bool {
        if !self.instance_lacks(ty, methods) {
            return false;
        }
        let op = format!("{name}()");
        let kind = match self.user_new_type_base(ty) {
            Some(base) => OperationError::NewTypeOperand { new_type: ty.clone(), op, base },
            None => OperationError::MissingOperatorMethod { ty: ty.clone(), op, method: methods[0].to_string() },
        };
        self.report_error_at_opt(at, StaticTypeError { kind: TypeErrorKind::Operation(kind), span: None });
        true
    }
}
