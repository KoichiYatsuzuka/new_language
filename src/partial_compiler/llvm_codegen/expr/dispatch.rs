// llvm_codegen/expr/dispatch.rs — trait 型の受け手のメソッドと、クラスの演算子のメソッドの直接呼び出し（speed_plan.md 2-16）。
//
// どちらも今までは、名前によるコールバック（`ar_call_method_ic`）・演算のコールバック（`ar_binop` → 演算子のメソッドを名前で引く）を
// 通っていた。呼び先の候補がこのモジュールの中に分かるときは、受け手のクラスを確かめて（`CB_METHOD_GUARD`）`_impl` を直接呼ぶ。
// 確かめが外れたら今までのコールバックなので、意味は変わらない（静的な型はヒント）。

use super::*;

/// モジュールのクラスから作る表。
#[derive(Default)]
pub(in crate::partial_compiler::llvm_codegen) struct DispatchTables {
    /// このモジュールの trait → それを実装するこのモジュールのクラス（宣言の順）。
    impls: HashMap<String, Vec<String>>,
    /// このモジュールの trait のメソッドの戻り値の種類（`int` / `float` / ほか）。多重定義は入れない。
    trait_rets: HashMap<(String, String), Ty>,
    /// クラスの本体に書いたメソッドの記号（種類を問わない）。
    declared: HashSet<String>,
    /// 最上位で 1 回だけ宣言した enum → メンバーの名前。
    enums: HashMap<String, HashSet<String>>,
    /// 演算子から直接呼んでよいメソッドの記号 → 戻り値の注釈。
    operators: HashMap<String, String>,
    /// 最上位で 1 回だけ宣言した型引数なしのクラス → 基底（trait）の名前（3-4 の ⅲ・`is T` を畳む）。
    classes: HashMap<String, Vec<String>>,
    /// 最上位で 1 回だけ宣言した型引数なしの trait（3-4 の ⅲ）。
    once_traits: HashSet<String>,
}

impl DispatchTables {
    pub(in crate::partial_compiler::llvm_codegen) fn new(stmts: &[Stmt]) -> Self {
        let mut t = DispatchTables::default();
        let mut count: HashMap<String, usize> = HashMap::new();
        for s in stmts {
            crate::decl_names::each_declared_name(s, &mut |n, _, _| *count.entry(n.to_string()).or_default() += 1);
        }
        for s in stmts {
            if let Stmt::EnumDef { name, variants, .. } = s {
                if count.get(name) == Some(&1) {
                    t.enums.insert(name.clone(), variants.iter().map(|(v, _)| v.clone()).collect());
                }
            }
        }
        for s in stmts {
            match s {
                Stmt::ClassDef { name, bases, template_params, .. } if template_params.is_empty() && count.get(name) == Some(&1) => {
                    t.classes.insert(name.clone(), bases.clone());
                }
                Stmt::TraitDef { name, template_params, .. } if template_params.is_empty() && count.get(name) == Some(&1) => {
                    t.once_traits.insert(name.clone());
                }
                _ => {}
            }
        }
        let mut traits: HashSet<&str> = HashSet::new();
        for s in stmts {
            let Stmt::TraitDef { name, template_params, body, .. } = s else { continue };
            if !template_params.is_empty() {
                continue;
            }
            traits.insert(name);
            let overloads = overloaded_names(body);
            for m in body {
                if let Stmt::FnDef { name: method, return_type, template_params, .. } = m {
                    if template_params.is_empty() && !overloads.contains(method.as_str()) {
                        t.trait_rets.insert((name.clone(), method.clone()), ann_ty(return_type.as_deref()));
                    }
                }
            }
        }
        // `__copy__` があると、演算子の引数の写し（VM はいつも写す）で利用者のコードが走る回数が変わる
        let mut copies = false;
        for s in stmts {
            let Stmt::ClassDef { name: class, bases, body, template_params, .. } = s else { continue };
            if !template_params.is_empty() {
                continue;
            }
            for b in bases {
                if traits.contains(b.as_str()) {
                    t.impls.entry(b.clone()).or_default().push(class.clone());
                }
            }
            let overloads = overloaded_names(body);
            for m in body {
                match m {
                    Stmt::FnDef { name, params, return_type, template_params, is_abstract, is_static, is_class_method, decorators, body, .. } => {
                        copies |= name == "__copy__";
                        let sym = method_symbol(class, name);
                        t.declared.insert(sym.clone());
                        let plain = template_params.is_empty()
                            && !is_abstract
                            && !is_static
                            && !is_class_method
                            && decorators.is_empty()
                            && !overloads.contains(name.as_str());
                        let shape = matches!(params.as_slice(), [this, other]
                            if this.name == "self" && !this.mutable && !other.mutable && !other.variadic && other.default.is_none());
                        // `NotImplemented` を返すと右の値のメソッドを試す決まり。⚠ 本体の表示で見る（式の歩き残しが無い）
                        let declines = || format!("{body:?}").contains("\"NotImplemented\"");
                        if let (true, true, Some(ret)) = (plain, shape, return_type) {
                            if plain_type_name(ret) && !declines() {
                                t.operators.insert(sym, ret.clone());
                            }
                        }
                    }
                    Stmt::GenDef { name, .. } => {
                        t.declared.insert(method_symbol(class, name));
                    }
                    _ => {}
                }
            }
        }
        if copies {
            t.operators.clear();
        }
        t
    }
}

impl DispatchTables {
    /// `class` がこのモジュールで 1 回だけ宣言した型引数なしのクラスか。
    pub(in crate::partial_compiler::llvm_codegen) fn is_module_class(&self, class: &str) -> bool {
        self.classes.contains_key(class)
    }

    /// このモジュールのクラス `class` のインスタンスについての `x is t` の答えが名前だけで決まるなら（3-4 の ⅲ）。`t` がこのモジュールの
    /// クラスなら同じか、このモジュールの trait なら `class` が継承するか（trait は trait を継承しない）。ほかは `None`。
    pub(in crate::partial_compiler::llvm_codegen) fn static_is_type(&self, class: &str, t: &str) -> Option<bool> {
        let bases = self.classes.get(class)?;
        if self.classes.contains_key(t) {
            Some(t == class)
        } else if self.once_traits.contains(t) {
            Some(bases.iter().any(|b| b == t))
        } else {
            None
        }
    }
}

/// 1 つの型の名前（`int` / `Vec2`）。`Any`・`object`・合併型・型引数つきは入れない（`NotImplemented` を含みうる）。
fn plain_type_name(ann: &str) -> bool {
    !matches!(ann, "Any" | "object") && ann.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// 演算子から呼ぶメソッド。
struct OperatorCallee {
    class: String,
    /// メソッドの名前（`__add__`）と記号。
    key: &'static str,
    sym: String,
    /// `!=` を `__eq__` の反対で答える。
    negate: bool,
}

impl<'a> GenCtx<'a> {
    /// trait 型の受け手のメソッド `attr` の候補（このモジュールのクラスのうち、同じ戻り値の種類でコンパイルしてあるもの）。
    /// 多すぎる・1 つも無い・戻り値の種類が割れるなら空。
    fn trait_candidates(&self, object: &Expr, attr: &str, n_args: usize) -> Vec<(String, String)> {
        use crate::type_check::InferredType;
        const MAX: usize = 4;
        if self.typed_mode || self.blk_mode {
            return Vec::new();
        }
        let Some(InferredType::NamedInstance(t)) = self.static_type(object) else { return Vec::new() };
        let Some(classes) = self.dispatch.impls.get(t) else { return Vec::new() };
        // 実装の戻り値の型は trait の宣言と同じ（型検査が確かめる）。数で返すかは、宣言の種類で決める
        let Some(ret) = self.dispatch.trait_rets.get(&(t.clone(), attr.to_string())) else { return Vec::new() };
        let out: Vec<(String, String)> = classes
            .iter()
            .map(|c| (c.clone(), method_symbol(c, attr)))
            .filter(|(_, sym)| self.direct_callee(sym, n_args, true))
            .collect();
        if out.len() > MAX || out.iter().any(|(_, sym)| self.fn_sigs[sym].ret != *ret) {
            return Vec::new();
        }
        out
    }

    /// trait 型の受け手の `object.attr(args)`。候補のクラスを順に確かめて直接呼び、どれでもなければ名前で呼ぶ。候補が無ければ何も
    /// 出さずに `None`。受け手と引数は 1 回だけ評価する（順は今までの呼び出しと同じ: 引数 → 受け手）。
    pub(super) fn emit_trait_method_call(&mut self, func: &Expr, args: &[CallArg], site: CallSite<'_>) -> Option<(String, Ty)> {
        let Expr::Attr { object, attr, .. } = func else { return None };
        if args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return None;
        }
        let candidates = self.trait_candidates(object, attr, args.len());
        let ret = self.fn_sigs[&candidates.first()?.1].ret;
        let arg_exprs: Vec<(String, Ty)> = args.iter().map(|a| self.gen_expr(a.expr())).collect();
        let (ov, ot) = self.gen_expr(object);
        let oh = self.to_handle(&ov, ot);
        let t = llvm_ty(ret);
        let slot = format!("%_mres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca {t}, align 8"));
        let b_join = self.fresh_blk();
        for (class, sym) in &candidates {
            let need_mut = self.fn_sigs[sym].param_mutabilities.first().copied().unwrap_or(true);
            let b_next = self.emit_class_guard(&oh, class, need_mut);
            let (rd, rt) = self.emit_direct_method_call_typed(sym, class, object, &oh, ot, args, &arg_exprs, None);
            self.store_result(&slot, ret, &rd, rt);
            self.br(&b_join);
            self.start_block(&b_next);
        }
        let discarded = ret == Ty::Handle && self.call_value_discarded(func);
        let region = (ret != Ty::Handle || discarded).then(|| self.begin_fallback_region()).flatten();
        let rn = self.emit_method_call_by_name(attr, object, &oh, args, &arg_exprs, site);
        self.store_expected(&slot, ret, &rn, attr);
        self.end_fallback_region(region);
        self.br(&b_join);
        self.start_block(&b_join);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load {t}, ptr {slot}"));
        Some((r, ret))
    }

    /// クラスの値の二項演算 `left op right` を、左のクラスの演算子のメソッドの直接呼び出しにする。当てはまらなければ何も出さずに
    /// `None`（呼ぶ側が今までの演算を出す）。
    ///
    /// 当てはまるのは、左の静的な型がこのモジュールのクラスで、そのメソッドをコンパイルしてあり、`NotImplemented` を返さず
    /// （[`DispatchTables::new`]）、右の静的な型が数・文字列・真偽値・このモジュールのクラスと分かっているとき。左のクラスが
    /// 演算子のメソッドを持てば必ず左が先（Arrow のクラスは継承しないので、右の派生クラスが先に試されることは無い）。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_operator_call(&mut self, op: &BinOp, left: &Expr, right: &Expr) -> Option<(String, Ty)> {
        let callee = self.operator_callee(op, left, right)?;
        let OperatorCallee { class, key, sym, negate } = callee;
        let ret = self.fn_sigs[&sym].ret;
        let (lv, lt) = self.gen_expr(left);
        let lh = self.to_handle(&lv, lt);
        let (rv, rt) = self.gen_expr(right);
        let t = llvm_ty(ret);
        let slot = format!("%_opres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca {t}, align 8"));
        let b_join = self.fresh_blk();
        let b_slow = self.emit_class_guard(&lh, &class, false);
        let args = [CallArg::Positional(right.clone())];
        let (rd, rdt) = self.emit_direct_method_call_typed(&sym, &class, left, &lh, lt, &args, &[(rv.clone(), rt)], None);
        self.store_result(&slot, ret, &rd, rdt);
        self.br(&b_join);
        self.start_block(&b_slow);
        let region = (ret != Ty::Handle).then(|| self.begin_fallback_region()).flatten();
        let rh = self.to_handle(&rv, rt);
        let h = self.call_cb(CB_BINOP, &[format!("i32 {}", binop_code(op)), format!("i64 {lh}"), format!("i64 {rh}")]);
        if negate {
            // 合流の後で反対にするので、ここでは反対の真偽を置く
            let c = self.to_cond(&h, Ty::Handle);
            let n = self.fresh_reg();
            self.ec(&format!("{n} = select i1 {c}, i64 2, i64 1"));
            self.ec(&format!("store i64 {n}, ptr {slot}"));
        } else {
            self.store_expected(&slot, ret, &h, key);
        }
        self.end_fallback_region(region);
        self.br(&b_join);
        self.start_block(&b_join);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load {t}, ptr {slot}"));
        // どちらの道も作りたての値（`CB_BINOP` の結果は新しい欄）
        if ret == Ty::Handle && self.fresh_fns.contains(&sym) {
            self.fresh_regs.insert(r.clone());
        }
        if !negate {
            return Some((r, ret));
        }
        let c = self.emit_bool_handle_cond(&r);
        let n = self.fresh_reg();
        self.ec(&format!("{n} = xor i1 {c}, true"));
        Some((n, Ty::Bool))
    }

    /// `Color.GREEN`（このモジュールの最上位の enum のメンバー）。箇所ごとに覚えるコールバックで読む。ほかは何も出さずに `None`。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_enum_member(&mut self, object: &Expr, attr: &str) -> Option<String> {
        let args = self.enum_member_args(object, attr)?;
        Some(self.call_cb(CB_ENUM_MEMBER_IC, &args))
    }

    /// `CB_ENUM_MEMBER_IC` の引数（このモジュールの最上位の enum のメンバーでなければ何も出さずに `None`）。
    fn enum_member_args(&mut self, object: &Expr, attr: &str) -> Option<[String; 5]> {
        let name = ident_name(object)?;
        if self.typed_mode || self.blk_mode || self.locals.contains_key(name) || !self.dispatch.enums.get(name)?.contains(attr) {
            return None;
        }
        let cell = self.ic_cell();
        let (n, a) = (self.str_const(name.as_bytes()), self.str_const(attr.as_bytes()));
        Some([cell, n, format!("i32 {}", name.len()), a, format!("i32 {}", attr.len())])
    }

    /// `値 == Color.GREEN` / `!=`（右がこのモジュールの enum のメンバー）の真偽（`i1`）。ほかは何も出さずに `None`。
    /// `sound` なら、左の静的な型がその enum のとき（結果が必ず真偽値）だけ。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_enum_eq(&mut self, op: &BinOp, left: &Expr, right: &Expr, sound: bool) -> Option<String> {
        use crate::type_check::InferredType;
        let (BinOp::Eq | BinOp::NotEq, Expr::Attr { object, attr, .. }) = (op, right) else { return None };
        let name = ident_name(object)?;
        if sound && !matches!(self.static_type(left), Some(InferredType::NamedInstance(n)) if n == name) {
            return None;
        }
        // 左を評価する前に、右が当てはまるかを確かめる（`enum_member_args` は当てはまらなければ何も出さない）
        let args = self.enum_member_args(object, attr)?;
        let (l, lt) = self.gen_expr(left);
        let lh = self.to_handle(&l, lt);
        Some(self.emit_eq_enum_member(&lh, args, matches!(op, BinOp::NotEq)))
    }

    /// 評価済みの値 `h` と enum のメンバーの比較（`match` の腕）。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_handle_enum_eq(&mut self, h: &str, member: &Expr) -> Option<String> {
        let Expr::Attr { object, attr, .. } = member else { return None };
        let args = self.enum_member_args(object, attr)?;
        Some(self.emit_eq_enum_member(h, args, false))
    }

    fn emit_eq_enum_member(&mut self, h: &str, args: [String; 5], negate: bool) -> String {
        let all: Vec<String> = std::iter::once(format!("i64 {h}")).chain(args).collect();
        let r = self.call_cb(CB_EQ_ENUM_MEMBER, &all);
        let c = self.fresh_reg();
        self.ec(&format!("{c} = icmp {} i32 {r}, 0", if negate { "eq" } else { "ne" }));
        c
    }

    fn operator_callee(&self, op: &BinOp, left: &Expr, right: &Expr) -> Option<OperatorCallee> {
        use crate::type_check::InferredType as T;
        if self.typed_mode || self.blk_mode {
            return None;
        }
        let class = self.receiver_class(left)?.class;
        let (fwd, _) = crate::interpreter::ops::dunder_pair(op)?;
        let mut key = fwd;
        let mut sym = method_symbol(&class, key);
        let mut negate = false;
        if matches!(op, BinOp::NotEq) && !self.dispatch.declared.contains(&sym) {
            // `!=` は `__ne__` が無ければ `__eq__` の反対
            (key, negate) = ("__eq__", true);
            sym = method_symbol(&class, key);
        }
        let ret = self.dispatch.operators.get(&sym)?;
        // 比較は `bool` を返すメソッドだけ（型検査は `==` を常に `bool` と推論するので、ほかの型を返すものは今までの道で受ける）
        let compares = matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq);
        if !self.direct_callee(&sym, 1, true) || (compares && ret != "bool") {
            return None;
        }
        let known = match right {
            Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_) => true,
            e => match self.static_type(e) {
                Some(T::Int | T::Float | T::Bool | T::Str) => true,
                Some(T::NamedInstance(n)) => self.annotations.is_arrow_class(n) && self.plain_class(n),
                _ => ident_name(e) == Some("self") && self.current_class.is_some(),
            },
        };
        // 数で受ける仮引数へは、その種類の数と分かる値だけ（呼ぶ側での変換を起こさない）
        let want = self.fn_sigs[&sym].param_tys[1];
        let fits = want == Ty::Handle || self.num_expr_ty(right) == Some(want);
        (known && fits).then_some(OperatorCallee { class, key, sym, negate })
    }

    /// このモジュールのクラスか（本体にメソッドを書いた・合成した `__init__` を持つ）。
    fn plain_class(&self, name: &str) -> bool {
        self.dispatch.declared.contains(&method_symbol(name, "__init__"))
    }

    /// 受け手 `h` のクラスがこのモジュールの `class` かを確かめて分岐する。当たりの塊に入り、外れの塊の名前を返す。
    fn emit_class_guard(&mut self, h: &str, class: &str, need_mut: bool) -> String {
        let cell = self.ic_cell();
        let cptr = self.str_const(class.as_bytes());
        let ok = self.call_cb(CB_METHOD_GUARD, &[
            format!("i64 {h}"), cptr, format!("i32 {}", class.len()), cell, format!("i32 {}", i32::from(need_mut)),
        ]);
        let cond = self.fresh_reg();
        self.ec(&format!("{cond} = icmp ne i32 {ok}, 0"));
        let (b_hit, b_miss) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&cond, &b_hit, &b_miss);
        self.start_block(&b_hit);
        b_miss
    }

    /// 直接呼んだ結果を置き場へ。
    fn store_result(&mut self, slot: &str, ret: Ty, v: &str, vt: Ty) {
        if self.terminated {
            return;
        }
        let v = match ret {
            Ty::Float => self.to_f64(v, vt),
            Ty::Int => self.to_i64(v, vt),
            _ => self.to_handle(v, vt),
        };
        self.ec(&format!("store {} {v}, ptr {slot}", llvm_ty(ret)));
    }

    /// 名前・演算のコールバックの結果のハンドル `h` を置き場へ（`int` / `float` は宣言の型どおりに開け、違えば `TypeError`）。
    fn store_expected(&mut self, slot: &str, ret: Ty, h: &str, shown: &str) {
        if matches!(ret, Ty::Handle | Ty::Bool) {
            self.ec(&format!("store i64 {h}, ptr {slot}"));
            return;
        }
        let name = self.str_const(shown.as_bytes());
        let kind = i32::from(ret == Ty::Float);
        let bits = self.call_cb(CB_EXPECT_RET, &[format!("i64 {h}"), format!("i32 {kind}"), name, format!("i32 {}", shown.len())]);
        self.ec(&format!("store i64 {bits}, ptr {slot}"));
    }
}
