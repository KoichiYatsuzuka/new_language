// stmt/protocol.rs — プロトコル適合性検査: check_protocol_conformance とクラスのフィールド/メソッドシグネチャ収集・照合。

use {
    crate::token::Span,
    crate::type_check::errors::{DefinitionError, StaticTypeError, TypeErrorKind},
    crate::type_check::types::{FnSig, InferredType},
    crate::type_check::TypeChecker,
};

/// protocol の要求を満たさない理由 1 つ（[`TypeChecker::check_protocol_conformance`] の報告と
/// [`TypeChecker::satisfies_protocol`] の判定が共有する・pandas_import_plan.md の 6-5）。
pub(crate) struct ProtocolMiss {
    /// エラーに出す型の名前（クラスならクラスの名前）。`None` は照合の文脈（`argument to `f`` など）。
    type_name: Option<String>,
    reason: String,
}

/// 依存型の条件を持つプログラムで、型だけを見て「満たす」とした組と、条件まで照らして「満たさない」と分かった組。
///
/// 条件を照らすのは、型検査の後の `refine`（`refine/calls/implements.rs`）。満たさない組が見つかったら、それを `broken` に足して
/// 型検査をやり直す（`Union[A, P]` のどれに入るかなど、ほかの判定も変わるので・`TypeChecker::check_program_inner`）。
#[derive(Default)]
pub(crate) struct Promises {
    pub(crate) made: Vec<Promise>,
    keys: std::collections::HashSet<String>,
    /// 満たさない組と、その理由
    pub(crate) broken: std::collections::HashMap<String, String>,
}

/// 型 `ty` が protocol `name`（型引数 `args`）を満たすとした、1 つの判定。
pub(crate) struct Promise {
    pub(crate) key: String,
    pub(crate) ty: InferredType,
    pub(crate) name: String,
    pub(crate) args: Vec<InferredType>,
}

/// 照合の相手が持つメンバー（[`TypeChecker::conformer_of`]）。
enum Conformer {
    /// フィールドとメソッド。`owner` はエラーに出す型の名前（クラスの名前・protocol なら `None`）。
    Members {
        owner: Option<String>,
        fields: std::collections::HashMap<String, (crate::ast::FieldKind, InferredType)>,
        methods: std::collections::HashMap<String, Vec<FnSig>>,
    },
    /// 判定材料が無い（`Any` / `Unresolved` / 単相化されないテンプレートの具体化など）。満たすとみなす。
    Opaque,
    /// 照合できない種類の型（理由）。
    Mismatch(String),
}

impl TypeChecker {
    /// 型 `ty` がプロトコル `proto_name`（型引数 `args`・総称でなければ空）を満たすか検査する。
    /// 満たさない場合は StaticTypeError を記録する。
    pub(crate) fn check_protocol_conformance(
        &mut self,
        ty: &InferredType,
        proto_name: &str,
        args: &[InferredType],
        span: Option<Span>,
        context: &str,
    ) {
        let Some(misses) = self.protocol_misses(ty, proto_name, args) else {
            return;
        };
        let protocol_name = if args.is_empty() {
            proto_name.to_string()
        } else {
            let parts: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            format!("{proto_name}[{}]", parts.join(", "))
        };
        for m in misses {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Definition(DefinitionError::ProtocolConformanceFailed {
                    type_name: m.type_name.unwrap_or_else(|| context.to_string()),
                    protocol_name: protocol_name.clone(),
                    reason: m.reason,
                }),
                span: span.clone(),
            });
        }
    }

    /// `ty` が protocol `proto_name`（型引数 `args`）を**構造的に満たすか**（純粋な判定・タスク 1.3）。
    ///
    /// ⚠⚠ **`type_matches_exact` から呼ぶための述語版。** あちらは `&self` なので
    /// 診断を出す [`Self::check_protocol_conformance`]（`&mut self`）を呼べない。
    ///
    /// ⚠⚠ **これが無いと容器の内側の protocol が経路によって 2 通りに壊れる**（実測）:
    /// - `type_matches_exact` の `Protocol` アームは **任意の `NamedInstance` を受理**していた
    ///   ので、`fn f() -> Option[Pr]: return No(1)` とフィールド `list[Pr]` への代入が
    ///   **非適合クラスを通していた**（偽陰性）
    /// - 一方 `let xs: list[HasN] = [Dog(2)]` は `Pr` が `NamedInstance` のまま**名前**で
    ///   比較されるので、**構造的に満たしているのに弾かれていた**（偽陽性）
    ///
    /// ⚠ 判定は [`Self::protocol_misses`] の 1 つだけ（報告する版と同じ規則・6-5 で畳んだ）。
    pub(crate) fn satisfies_protocol(&self, ty: &InferredType, proto_name: &str, args: &[InferredType]) -> bool {
        self.protocol_misses(ty, proto_name, args).is_none_or(|m| m.is_empty())
    }

    /// `ty` が protocol を満たさない理由の一覧（満たせば空）。`None` は判定材料が無い（未知の protocol・型引数の個数が
    /// 宣言と合わない）＝満たすとみなす（個数のエラーは注釈の検査 `check_ann_protocol_args` が報告する）。
    ///
    /// ⚠ 自分を参照する protocol（numpy の `_NestedSequence[T]` の `__getitem__ -> T | _NestedSequence[T]`）は、照合中の組に
    ///   戻ってきたら満たすと仮定して止める（共帰納的な判定・[`TypeChecker::protocol_assumptions`]）。
    fn protocol_misses(&self, ty: &InferredType, proto_name: &str, args: &[InferredType]) -> Option<Vec<ProtocolMiss>> {
        let proto = self.registry.protocol(proto_name)?.clone();
        // `typing` / `collections.abc` の抽象クラスを基底に書いた Python のクラス（`class Bag(Sequence[int])`）は名目で満たす
        // （抽象クラスが足すメソッドは型スタブに現れない・pandas_import_plan.md の 6-8）
        if let InferredType::NamedInstance(cls) = ty {
            if self.registry.is_cpython_class(cls) && self.class_inherits(cls, proto_name, 0) {
                return Some(Vec::new());
            }
        }
        let subst = self.protocol_subst(proto_name, args)?;
        let key = format!("{ty} <: {proto_name}{args:?}");
        if self.protocol_assumptions.borrow().contains(&key) {
            return Some(Vec::new());
        }
        self.protocol_assumptions.borrow_mut().push(key.clone());
        let misses = self.protocol_misses_of(ty, (proto_name, &proto), &subst);
        self.protocol_assumptions.borrow_mut().pop();
        // 型だけなら満たす。依存型の条件は、型検査の後で照らす
        if crate::dep_syntax::seen() && misses.as_ref().is_some_and(Vec::is_empty) {
            return Some(self.promise(key, ty, proto_name, args).into_iter().collect());
        }
        misses
    }

    /// 型だけなら満たす組を控える。もう、条件まで照らして満たさないと分かっていれば、その理由。
    fn promise(&self, key: String, ty: &InferredType, name: &str, args: &[InferredType]) -> Option<ProtocolMiss> {
        let mut p = self.promises.borrow_mut();
        if let Some(reason) = p.broken.get(&key) {
            return Some(ProtocolMiss { type_name: Some(ty.to_string()), reason: reason.clone() });
        }
        // テンプレートの本体（型変数のまま）では決まらない。具体化した本体で照らす
        let open = self.mentions_type_param(ty) || args.iter().any(|a| self.mentions_type_param(a));
        if !open && p.keys.insert(key.clone()) {
            p.made.push(Promise { key, ty: ty.clone(), name: name.to_string(), args: args.to_vec() });
        }
        None
    }

    /// クラス `cls` が基底に `base` を（基底の基底もたどって）書いたか。
    fn class_inherits(&self, cls: &str, base: &str, depth: u32) -> bool {
        // ⚠ 深さの上限は循環（壊れたスタブ）の保険
        depth < 20
            && self
                .registry
                .class_bases(cls)
                .is_some_and(|bs| bs.iter().any(|b| b == base || self.class_inherits(b, base, depth + 1)))
    }

    /// 型引数の置き換えの表（protocol の型変数 → 型引数）。型引数を書かない総称の protocol（型テストの `is Holder`）は
    /// 型変数を何でも受ける（`Unresolved`）として読む。個数が宣言と合わなければ `None`。
    pub(crate) fn protocol_subst(
        &self,
        proto_name: &str,
        args: &[InferredType],
    ) -> Option<std::collections::HashMap<String, InferredType>> {
        let params = self.registry.template_params(proto_name).map(<[String]>::to_vec).unwrap_or_default();
        if args.is_empty() {
            return Some(params.into_iter().map(|p| (p, InferredType::Unresolved)).collect());
        }
        if params.len() != args.len() {
            return None;
        }
        Some(params.into_iter().zip(args.iter().cloned()).collect())
    }

    /// protocol のメンバーを型引数で読んだもの（フィールド: 名前 → (種類, 型)・メソッド: 名前 → シグネチャ）。
    /// 値の型が protocol のときのメンバーの型（`members.rs`）と、protocol どうしの照合が使う。
    pub(crate) fn protocol_members(
        &self,
        proto_name: &str,
        args: &[InferredType],
    ) -> Option<(
        std::collections::HashMap<String, (crate::ast::FieldKind, InferredType)>,
        std::collections::HashMap<String, Vec<FnSig>>,
    )> {
        let proto = self.registry.protocol(proto_name)?;
        let subst = self.protocol_subst(proto_name, args)?;
        let sub = |t: &InferredType| crate::type_check::type_subst::subst_type_params(t, &subst);
        let fields = proto.fields.iter().map(|f| (f.name.clone(), (f.kind.clone(), sub(&f.ty)))).collect();
        let methods = proto
            .methods
            .iter()
            .map(|m| {
                let sig = FnSig {
                    // 既定値の値は持たない（呼ぶ側に焼き入れない・call_speed_plan.md 5-1）
                    literal_defaults: Vec::new(),
                    param_mutable: m.params.iter().map(|(_, pmut, _)| *pmut).collect(),
                    params: m.params.iter().map(|(pname, _, pty)| (pname.clone(), Some(sub(pty)))).collect(),
                    required_count: m.params.len(),
                    return_type: Some(sub(&m.return_type)),
                    variadic_type: None,
                    variadic_keyword_only: false,
                    mut_receiver: m.mut_receiver,
                    decorated: false,
                };
                (m.name.clone(), vec![sig])
            })
            .collect();
        Some((fields, methods))
    }

    /// 照合の相手（`ty`）のメンバー。
    fn conformer_of(&self, ty: &InferredType) -> Conformer {
        // 宣言の中の `Self` は、そのクラス（open_bugs.md の #96）
        let class = |cls: &str| {
            let map = crate::type_check::type_subst::self_subst(Self::instance_type_of(cls));
            let sub = |t: InferredType| crate::type_check::type_subst::subst_type_params(&t, &map);
            let mut fields = self.inherited_trait_fields(cls);
            fields.extend(self.collect_class_field_details(cls));
            let methods = self.collect_class_method_sigs(cls);
            Conformer::Members {
                owner: Some(cls.to_string()),
                fields: fields.into_iter().map(|(n, (kind, t))| (n, (kind, sub(t)))).collect(),
                methods: methods.into_iter().map(|(n, sigs)| (n, sigs.iter().map(|s| s.subst(&map)).collect())).collect(),
            }
        };
        // 仮引数の型は、protocol の名前のまま（`NamedInstance`）届く
        match &self.registry.resolve_protocol_ann(ty.clone()) {
            // Any は全プロトコルを満たす。`Unresolved` / `Never` は判定材料が無い。
            InferredType::Any | InferredType::Unresolved | InferredType::Never => Conformer::Opaque,
            // メンバーの顔ぶれが分からないクラス（よそのファイルを継承する・デコレータの付いた Python のクラス、未展開の
            // `!装飾子`）は判定材料が無い（メンバーの有無の検査を黙らせるのと同じ・6-9）
            InferredType::NamedInstance(cls) if self.registry.members_unresolved(cls) => Conformer::Opaque,
            // trait 型の値は、trait 自身が宣言したメンバーで照らす。どの実装クラスも持つので健全。⚠ 以前はクラスの表だけを
            // 見たので、trait のメソッドで満たせる protocol を満たさないと言った（open_bugs.md の #8）
            InferredType::NamedInstance(cls) if self.registry.is_known_trait(cls) => {
                let (fields, methods) = self.collect_trait_members(cls);
                Conformer::Members { owner: Some(cls.to_string()), fields, methods }
            }
            InferredType::NamedInstance(cls) => class(cls),
            // ⚠⚠ **テンプレートの具体化（`Box[int]`）も普通のクラスとして適合を見る**
            //   （タスク 2-14）。以前は「クラスのインスタンスではない」と**誤って弾いていた**
            //   （`let s: Sized = Box[int](1)`・実測）。単相化した具体クラスがあればそれを使う。
            //   無ければ（単相化されない具体化）判定材料が無いので見送る。
            InferredType::GenericInstance { .. } => match self.registry.instance_class(&ty.to_string()) {
                Some(cls) => class(cls),
                None => Conformer::Opaque,
            },
            // 別プロトコル型 — そのプロトコルのメンバー（型引数で読んだもの）が要求を満たすか
            InferredType::Protocol(p, pargs) => match self.protocol_members(p, pargs) {
                Some((fields, methods)) => Conformer::Members { owner: None, fields, methods },
                None => Conformer::Opaque,
            },
            // 組み込みの値は、組み込みの表のメンバーで照合する（`list[int]` は `__len__` を持つ・6-6）。
            // ⚠ 以前は「クラスのインスタンスではない」と弾いていた（どの protocol も満たさなかった）。
            ty => match crate::type_check::builtin_members::shape_of(ty) {
                Some(shape) => Conformer::Members {
                    owner: Some(ty.to_string()),
                    fields: std::collections::HashMap::new(),
                    methods: crate::type_check::builtin_members::members_of(shape.kind)
                        .iter()
                        .map(|m| (m.name().to_string(), m.sigs(&shape)))
                        .collect(),
                },
                None => Conformer::Mismatch(format!("expected a class instance, got `{ty}`")),
            },
        }
    }

    /// `ty` が protocol `proto`（型変数の表 `subst`）を満たさない理由。
    fn protocol_misses_of(
        &self,
        ty: &InferredType,
        (proto_name, proto): (&str, &crate::type_check::types::ProtocolInfo),
        subst: &std::collections::HashMap<String, InferredType>,
    ) -> Option<Vec<ProtocolMiss>> {
        let (owner, fields, methods) = match self.conformer_of(ty) {
            Conformer::Opaque => return None,
            Conformer::Mismatch(reason) => return Some(vec![ProtocolMiss { type_name: None, reason }]),
            Conformer::Members { owner, fields, methods } => (owner, fields, methods),
        };
        let miss = |reason: String| ProtocolMiss { type_name: owner.clone(), reason };
        let mut misses = Vec::new();
        for req in &proto.fields {
            let req_ty = crate::type_check::type_subst::subst_type_params(&req.ty, subst);
            match fields.get(&req.name) {
                None => misses.push(miss(format!(
                    "missing field `{}` (expected {:?}: {})",
                    req.name, req.kind, req_ty
                ))),
                Some((actual_kind, _)) if *actual_kind != req.kind => misses.push(miss(format!(
                    "field `{}` is `{:?}` but protocol requires `{:?}`",
                    req.name, actual_kind, req.kind
                ))),
                // フィールドは読みも書きもできるので、型は同じでなければならない（両向きに入る）
                Some((_, actual_ty))
                    if req_ty != InferredType::Unresolved
                        && !(self.type_matches_exact(actual_ty, &req_ty) && self.type_matches_exact(&req_ty, actual_ty)) =>
                {
                    misses.push(miss(format!(
                        "field `{}` has type `{}` but protocol requires `{}`",
                        req.name, actual_ty, req_ty
                    )))
                }
                Some(_) => {}
            }
        }
        // 型に `<| |>` を持つ `mut` のフィールドへの書き込みは、protocol を通すと照らせない（dependent_types_plan.md の 3-4）。メソッドの
        // 条件は [`Self::promise`]
        let checked = |n: &str| crate::dep_syntax::seen() && methods.contains_key(&format!("{}{n}", crate::dep_syntax::CHECKED_SET));
        for req in &proto.fields {
            if req.kind == crate::ast::FieldKind::Mut && checked(&req.name) {
                misses.push(miss(format!("the value templates in the type of field `{}` would not be checked through the protocol", req.name)));
            }
        }
        // テンプレートのメソッドは宣言どうしを照らす。具体化は、型引数の合うクラスには必ずある（open_bugs.md #36）
        for req in proto.methods.iter().filter(|m| !m.name.ends_with(']')) {
            let req_sig = crate::type_check::types::ProtocolMethod {
                name: req.name.clone(),
                params: req
                    .params
                    .iter()
                    .map(|(n, m, t)| (n.clone(), *m, crate::type_check::type_subst::subst_type_params(t, subst)))
                    .collect(),
                mut_receiver: req.mut_receiver,
                return_type: crate::type_check::type_subst::subst_type_params(&req.return_type, subst),
            };
            let Some(sigs) = methods.get(&req.name) else {
                misses.push(miss(format!("missing method `{}`", req.name)));
                continue;
            };
            let class = match ty {
                InferredType::Protocol(p, _) => Some(p.as_str()),
                _ => owner.as_deref(),
            };
            let renamed = match self.same_type_params(class.unwrap_or_default(), proto_name, &req.name, "protocol") {
                Ok(renamed) => renamed,
                Err(reason) => {
                    misses.push(miss(reason));
                    continue;
                }
            };
            let sigs: &Vec<FnSig> = &if renamed.is_empty() { sigs.clone() } else { sigs.iter().map(|s| s.subst(&renamed)).collect() };
            // オーバーロードは 1 つでも一致すればよい
            let fits: Vec<&FnSig> = sigs.iter().filter(|sig| self.method_sig_matches_protocol(sig, &req_sig)).collect();
            if fits.is_empty() {
                misses.push(miss(format!("method `{}` signature does not match protocol requirement", req.name)));
                continue;
            }
            // 要求が `let` と言う引数・レシーバを `mut` で受けるメソッドは満たさない（open_bugs.md の #48）
            let req_mut: Vec<bool> = req_sig.params.iter().map(|(_, m, _)| *m).collect();
            if let Some(what) = fits.iter().find_map(|sig| mut_breach(sig, req_sig.mut_receiver, &req_mut)) {
                misses.push(miss(format!("method `{}` {what} the protocol declares", req.name)));
            }
        }
        Some(misses)
    }

    /// trait が宣言したフィールドとメソッド。⚠ trait はほかの型を継承できない（構文のエラー）ので、基底はたどらない。
    #[allow(clippy::type_complexity)]
    fn collect_trait_members(
        &self,
        name: &str,
    ) -> (
        std::collections::HashMap<String, (crate::ast::FieldKind, InferredType)>,
        std::collections::HashMap<String, Vec<FnSig>>,
    ) {
        let fields = self.registry.trait_field_details(name).cloned().unwrap_or_default();
        let methods = self.registry.trait_methods(name).cloned().unwrap_or_default();
        (fields, methods)
    }

    /// クラス `cls` が基底の trait から受け継ぐフィールド（型引数はクラスが渡したもので読む）。クラスの表（[`Self::collect_class_field_details`]）
    /// には無い。⚠ 以前は照合がこれを見ず、trait のフィールドで満たせる protocol を満たさないと言った（open_bugs.md の #99）。
    /// ⚠ 2 つの trait が同じ名前のフィールドを持てば、無修飾では読めない（`AmbiguousTraitField`）ので、持たないとみなす。
    fn inherited_trait_fields(&self, cls: &str) -> std::collections::HashMap<String, (crate::ast::FieldKind, InferredType)> {
        let bases = self.registry.class_bases(cls).unwrap_or(&[]);
        bases
            .iter()
            .filter_map(|b| self.registry.trait_field_details(b))
            .flatten()
            .filter(|(name, _)| self.ambiguous_trait_field(cls, name).is_none())
            .filter_map(|(name, (kind, _))| Some((name.clone(), (kind.clone(), self.declared_field_type_pub(cls, name)?))))
            .collect()
    }

    /// クラスのフィールド詳細を継承チェーンを辿って収集する。
    pub(crate) fn collect_class_field_details(
        &self,
        class_name: &str,
    ) -> std::collections::HashMap<String, (crate::ast::FieldKind, InferredType)> {
        let mut result = std::collections::HashMap::new();
        // 基底クラスのフィールドを先に収集（上書きされる）
        if let Some(bases) = self.registry.class_bases(class_name) {
            for base in bases {
                let base_fields = self.collect_class_field_details(base);
                result.extend(base_fields);
            }
        }
        // 自クラスのフィールドで上書き
        if let Some(details) = self.registry.class_field_details(class_name) {
            result.extend(details.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        result
    }

    /// クラスのメソッドシグネチャを継承チェーンを辿って収集する。
    pub(crate) fn collect_class_method_sigs(
        &self,
        class_name: &str,
    ) -> std::collections::HashMap<String, Vec<crate::type_check::types::FnSig>> {
        let mut result = std::collections::HashMap::new();
        if let Some(bases) = self.registry.class_bases(class_name) {
            for base in bases {
                let base_methods = self.collect_class_method_sigs(base);
                result.extend(base_methods);
            }
        }
        if let Some(methods) = self.registry.class_methods(class_name) {
            result.extend(methods.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        result
    }

    /// メソッドシグネチャがプロトコルのメソッド要件を満たすか判定する。
    ///
    /// 引数は広くてよく（protocol の型の値を受けられる）、戻り値は狭くてよい（protocol の型として使える）。
    /// ⚠ 以前は型が完全に同じでなければならなかった（6-5 で部分型にした）。総称の protocol の要求（`-> T | Nested[T]`）を
    ///   具体的な型（`-> int`）で満たすのに要る。
    pub(crate) fn method_sig_matches_protocol(
        &self,
        sig: &crate::type_check::types::FnSig,
        req: &crate::type_check::types::ProtocolMethod,
    ) -> bool {
        use crate::type_check::type_utils::Site;
        // self を除くパラメータ
        let has_self = sig.params.first().is_some_and(|(name, _)| name == "self");
        let non_self_params: Vec<_> = sig.params.iter()
            .filter(|(name, _)| name != "self")
            .collect();
        // 要求より多い引数は、省略できるものならよい（`list.index(x, start, stop)` は `index(x)` を満たす・6-6）
        let required = sig.required_count.saturating_sub(usize::from(has_self));
        if non_self_params.len() < req.params.len() || required > req.params.len() {
            return false;
        }
        // 位置だけで渡す引数（名前が空・組み込みの値のメソッド）と特殊メソッド（演算子が呼ぶので名前で渡さない）は名前を見ない
        let dunder = req.name.starts_with("__") && req.name.ends_with("__");
        for ((p_name, p_ty), (r_name, _r_mut, r_ty)) in non_self_params.iter().zip(req.params.iter()) {
            if !dunder && !p_name.is_empty() && !r_name.is_empty() && p_name != r_name {
                return false;
            }
            if let Some(pty) = p_ty {
                if *pty != InferredType::Unresolved
                    && *r_ty != InferredType::Unresolved
                    && !self.types_compatible(r_ty, pty, Site::Other)
                {
                    return false;
                }
            }
        }
        // 戻り値型チェック
        if req.return_type != InferredType::Unresolved {
            if let Some(ret) = &sig.return_type {
                if *ret != InferredType::Unresolved && !self.types_compatible(ret, &req.return_type, Site::Other) {
                    return false;
                }
            }
        }
        true
    }
}

impl TypeChecker {
    /// クラスが宣言した**基底 trait の要求を満たすか**を検査する。
    ///
    /// # protocol との違い
    ///
    /// protocol は構造的適合なので「その型が要求を満たすか」を**使用箇所**で見る。
    /// trait は基底に書く名目的な継承なので、見るべきは**クラス宣言そのもの**。
    /// 「実装し忘れ」はパーサが既に検出している
    /// （`class C must override virtual method m from trait T`）ので、
    /// ここが埋めるのは **同名で宣言はあるが中身が食い違う**場合:
    ///
    /// - trait のフィールドをクラスが**別の型で再宣言**した
    /// - trait のメソッドをクラスが**別のシグネチャで実装**した
    ///
    /// ⚠ どちらも以前は**静的にも実行時にも素通り**していた（実測）。
    /// `mut hp: int` の trait に対しクラスが `mut hp: str` と書けたし、
    /// `fn speak(self, n: int) -> str` を `-> int` で実装できた。
    ///
    /// ⚠ クラスが再宣言していないフィールド・実装していないデフォルトメソッドは
    /// trait のものをそのまま継承するので**検査対象外**。
    pub(crate) fn check_trait_conformance(&mut self, class_name: &str) {
        let Some(bases) = self.registry.class_bases(class_name).map(|b| b.to_vec()) else {
            return;
        };
        for base in bases {
            self.check_one_trait(class_name, &base);
        }
    }

    fn check_one_trait(&mut self, class_name: &str, trait_name: &str) {
        // ⚠⚠ **trait 自身の型変数を積む。** `trait Holder[T]: fn get(self) -> T` に対し
        //    `class IntBox(Holder[int])` は `-> int` で実装するのが正しいが、積まずに
        //    照合すると `int != NamedInstance("T")` で**偽陽性**になる（実測）。
        //    ⚠ 具体型引数（`Holder[int]` の `int`）は `class_bases` が名前しか持たないため
        //      置換できない。⇒ 型変数を含む要求は**照合を見送る**（判らないものを通す）。
        let tparams = self
            .registry
            .template_params(trait_name)
            .map(|p| p.to_vec())
            .unwrap_or_default();
        let saved_tp = self.state.push_type_params(tparams.into_iter());

        // ── フィールド: クラスが再宣言しているものだけ突き合わせる ──
        let req_fields = self
            .registry
            .trait_field_details(trait_name)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>())
            .unwrap_or_default();
        let own_fields = self
            .registry
            .class_field_details(class_name)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>())
            .unwrap_or_default();
        for (fname, (req_kind, req_ty)) in &req_fields {
            let Some((_, (own_kind, own_ty))) = own_fields.iter().find(|(n, _)| n == fname) else {
                continue; // 再宣言していない ＝ trait のものを継承する
            };
            // ⚠ 型変数を含む要求は照合しない（テンプレート trait の実体化前）。
            if self.mentions_type_param(req_ty) || self.mentions_type_param(own_ty) {
                continue;
            }
            if matches!(req_ty, InferredType::Unresolved) {
                continue;
            }
            if own_ty != req_ty {
                let reason = format!(
                    "field `{fname}` is declared `{own_ty}` but trait requires `{req_ty}`"
                );
                self.report_trait_error(class_name, trait_name, reason);
            } else if own_kind != req_kind {
                let reason = format!(
                    "field `{fname}` is declared `{own_kind:?}` but trait requires `{req_kind:?}`"
                );
                self.report_trait_error(class_name, trait_name, reason);
            }
        }

        // ── メソッド: クラスが実装しているものだけ突き合わせる ──
        let req_methods = self
            .registry
            .trait_methods(trait_name)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>())
            .unwrap_or_default();
        let own_methods = self
            .registry
            .class_methods(class_name)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>())
            .unwrap_or_default();
        for (mname, req_sigs) in req_methods.iter().filter(|(n, _)| !n.ends_with(']')) {
            let Some((_, own_sigs)) = own_methods.iter().find(|(n, _)| n == mname) else {
                continue; // 実装していない ＝ trait のデフォルト実装を使う（不足はパーサが検出済み）
            };
            let renamed = match self.same_type_params(class_name, trait_name, mname, "trait") {
                Ok(renamed) => renamed,
                Err(reason) => {
                    self.report_trait_error(class_name, trait_name, reason);
                    continue;
                }
            };
            let own_sigs: &Vec<FnSig> = &if renamed.is_empty() { own_sigs.clone() } else { own_sigs.iter().map(|s| s.subst(&renamed)).collect() };
            // trait 側・クラス側ともオーバーロードを持ちうる。
            // **どちらか 1 組でも噛み合えば適合**とする（`method_sig_matches_protocol` と同じ寛容さ）。
            let ok = req_sigs.iter().any(|req| {
                own_sigs.iter().any(|own| self.trait_sig_matches(own, req))
            });
            if !ok {
                let reason =
                    format!("method `{mname}` signature does not match the trait declaration");
                self.report_trait_error(class_name, trait_name, reason);
                continue;
            }
            // trait の宣言の呼び出しを受けうる定義が、`let` の引数・`self` を `mut` で受けるなら、宣言し直しになっていない
            // （`let` / `mut` だけが違う定義はオーバーロードにもならない・open_bugs.md の #48・利用者の決定 2026-12-25）。
            // ⚠ 上の照合と違い、trait の宣言と定義の組を全部見る（1 組が合っても、別の組が `let` の値を書き換えうる）
            let breach = req_sigs.iter().find_map(|req| {
                let req_mut = &req.param_mutable[req_skip(req)..];
                own_sigs
                    .iter()
                    .filter(|own| self.may_take_calls_of(own, req))
                    .find_map(|own| mut_breach(own, req.takes_mut_self(), req_mut))
            });
            if let Some(what) = breach {
                self.report_trait_error(class_name, trait_name, format!("method `{mname}` {what} the trait declares"));
            }
        }
        self.state.pop_type_params(saved_tp);
    }

    /// trait の宣言 `req` に合う呼び出しを、クラスの定義 `own` が受けうるか（名前は見ない。型変数を含む型はどの型とも合いうる）。
    fn may_take_calls_of(&self, own: &FnSig, req: &FnSig) -> bool {
        let (o, r) = (&own.params[req_skip(own)..], &req.params[req_skip(req)..]);
        let unknown = |t: &Option<InferredType>| t.as_ref().is_none_or(|t| self.mentions_type_param(t));
        own.required_count.saturating_sub(req_skip(own)) <= r.len()
            && o.len() >= r.len()
            && o.iter().zip(r).all(|((_, ot), (_, rt))| unknown(ot) || unknown(rt) || self.param_types_overlap(ot.as_ref(), rt.as_ref()))
    }

    fn report_trait_error(&mut self, class_name: &str, trait_name: &str, reason: String) {
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Definition(DefinitionError::TraitConformanceFailed {
                class_name: class_name.to_string(),
                trait_name: trait_name.to_string(),
                reason,
            }),
            span: None,
        });
    }

    /// クラス側の実装 `own` が trait の宣言 `req` を満たすか。
    ///
    /// ⚠ 引数と `self` の `let` / `mut` はここでは見ない（[`mut_breach`] が別に見て、違いを名指しする）。
    /// ⚠ 型が取れない側（注釈が解釈できない・型変数）は**照合を見送る**。
    ///   厳しくするより、判らないものを通す方が偽陽性を生まない。
    fn trait_sig_matches(&self, own: &FnSig, req: &FnSig) -> bool {
        let strip = |s: &FnSig| -> Vec<(String, Option<InferredType>)> {
            s.params
                .iter()
                .filter(|(n, _)| n != "self")
                .cloned()
                .collect()
        };
        // 同じ型を、trait とクラスで違う綴り（`Tag` と `t.Tag`）で書いてもよい
        let same = |a: &InferredType, b: &InferredType| a == b || self.canon_type(a) == self.canon_type(b);
        let (o, r) = (strip(own), strip(req));
        if o.len() != r.len() {
            return false;
        }
        for ((on, ot), (rn, rt)) in o.iter().zip(r.iter()) {
            // ⚠ 引数名も一致させる。Arrow はキーワード引数を持つので、名前が変わると
            //    trait 越しの呼び出し（`obj.speak(n = 1)`）が壊れる。
            if on != rn {
                return false;
            }
            if let (Some(ot), Some(rt)) = (ot, rt) {
                if self.mentions_type_param(ot) || self.mentions_type_param(rt) {
                    continue;
                }
                if !same(ot, rt) {
                    return false;
                }
            }
        }
        match (&own.return_type, &req.return_type) {
            (Some(o), Some(r)) => {
                if self.mentions_type_param(o) || self.mentions_type_param(r) {
                    true
                } else {
                    same(o, r)
                }
            }
            _ => true, // どちらかに注釈が無ければ見送る
        }
    }
}

/// `self` の仮引数の数（0 か 1）。
fn req_skip(sig: &FnSig) -> usize {
    usize::from(sig.params.first().is_some_and(|(n, _)| n == "self"))
}

/// 定義 `own` が、宣言が `let` とする引数・レシーバを `mut` で受けるなら、その違いの説明（後ろに `the trait declares` などが続く）。
/// `req_mut` は宣言の引数（`self` を除く）が `mut` か。逆の、`mut` と宣言した所を `let` で受ける定義は値を書き換えないので合う。
///
/// 例: 宣言 `fn read(self, let xs: list[int])` に対する `fn read(self, mut xs: list[int])`
fn mut_breach(own: &FnSig, req_mut_self: bool, req_mut: &[bool]) -> Option<String> {
    if own.takes_mut_self() && !req_mut_self {
        return Some("takes `mut self`, not `self` as".to_string());
    }
    let skip = req_skip(own);
    let taken = own.params.iter().zip(&own.param_mutable).skip(skip);
    taken.zip(req_mut).find(|((_, own_mut), req_mut)| **own_mut && !**req_mut).map(|(((name, _), _), _)| {
        format!("takes `{name}` as `mut`, not as `let` as")
    })
}
