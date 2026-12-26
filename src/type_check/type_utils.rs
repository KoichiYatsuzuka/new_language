use std::collections::{HashMap, HashSet};

use super::types::{FnSig, InferredType};
use super::TypeChecker;

/// 整合性検査を行う**地点**（タスク 3.3 で導入・4.3 で拡張）。
///
/// ⚠ 以前は `param_mutable: bool` を引き回していたが、`true`/`false` が呼び出し側で
/// 何を意味するか読めなかった。地点ごとに**何が許されるか**が変わるので名前を付ける。
///
/// # 地点によって何が変わるか
///
/// | 地点 | 自明キャスト | ユーザー定義キャスト（`__cast__`） |
/// |---|---|---|
/// | `LetParam` | 許す | **許す**（実行時が実際に変換する） |
/// | `MutParam` | 許さない（書き戻し） | 許さない（実行時も変換しない） |
/// | `Other` | 許す | **許さない**（実行時が変換しない） |
///
/// ⚠⚠ **`__cast__` の受理は `let` 仮引数だけが正しい。** 実測（タスク 4.3）:
///
/// | 地点 | 実行時の挙動 |
/// |---|---|
/// | `let` 仮引数 | **変換する**（`double(w)` → `42`） |
/// | 変数束縛 | 変換しない（`<W object>` がそのまま入る） |
/// | フィールド代入 | A-3 の検査が弾く（`value does not match declared type`） |
/// | 戻り値 | 変換しない |
///
/// 実装側のコメントも「`mut` パラメータは自動キャストしない」と明記している
/// （`interpreter/functions/execution.rs`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Site {
    /// `let` 仮引数への束縛。実行時が `__cast__` を挿入するので受理してよい。
    LetParam,
    /// `mut` 仮引数への束縛。**書き戻しあり**なので記憶域の型を詐称できない。
    MutParam,
    /// それ以外（変数束縛・フィールド代入・戻り値・要素型 …）。
    Other,
}

impl Site {
    /// この地点で**自明キャスト**（`int` → `float` 等）を許すか。
    /// ⚠ タスク 4.2 で暗黙 `int → float` を廃止したので現状は効果が無いが、
    /// 将来 `fixed_list → list` を入れるときの置き場所として残す（D-7）。
    fn allows_trivial_cast(self) -> bool {
        !matches!(self, Site::MutParam)
    }
    /// この地点で**ユーザー定義キャスト**（`__cast__`）を許すか。
    fn allows_user_cast(self) -> bool {
        matches!(self, Site::LetParam)
    }
}

impl TypeChecker {
    /// `Result[T, E]` 型で T == E の場合に静的エラーを記録する。
    pub(super) fn validate_result_type(
        &mut self,
        ok_ty: &InferredType,
        err_ty: &InferredType,
        span: Option<crate::token::Span>,
    ) {
        if ok_ty == err_ty {
            self.report_error(super::errors::StaticTypeError {
                kind: super::errors::TypeErrorKind::Annotation(super::errors::AnnotationError::ResultSameTypes {
                    ok_type: ok_ty.clone(),
                    err_type: err_ty.clone(),
                }),
                span,
            });
        }
    }

    /// 型から **クラス名と「型変数 → 具体型」の置換表**を取り出す。
    ///
    /// - `NamedInstance("C")`            → `(C, 空の表)`（テンプレート名そのものなら型変数 → `Unresolved`）
    /// - `GenericInstance{Box, [int]}`   → `(Box[int], 空の表)`（展開器が単相化した具体クラス）
    /// - `GenericInstance{Box, [T]}`     → `(Box, {T: Unresolved})`（テンプレートの本体の中）
    /// - `GenericInstance{Holder, [int]}`（trait のテンプレート）→ `(Holder, {T: int})`
    ///
    /// ⚠⚠ 置換表で型引数を埋めて読むのは **trait のテンプレートだけ**（タスク 10-4）。クラスの
    /// テンプレートの具体化は展開器が普通のクラスとして置く（式の中も型注釈の中も）ので、置換は要らない。
    /// 以前（A-2）はクラスのテンプレートもここで置換して読んでいた（単相化と同じことの二重実装）。
    ///
    /// ⚠ 型引数の個数が宣言と合わないときは `None`（＝検査を見送る）。合っていない表で
    /// 置換すると別の型変数に別の型を当てる嘘の対応付けになる。
    ///
    /// 表にはいつも `Self`（＝ `ty`）も入る。メンバーの型の中の `Self` はレシーバの型として読む（open_bugs.md の #96）。
    pub(super) fn class_and_subst(
        &self,
        ty: &InferredType,
    ) -> Option<(String, std::collections::HashMap<String, InferredType>)> {
        self.class_and_type_args(ty).map(|(class, mut map)| {
            map.insert("Self".to_string(), ty.clone());
            (class, map)
        })
    }

    /// [`Self::class_and_subst`] の、型変数だけの表。
    fn class_and_type_args(
        &self,
        ty: &InferredType,
    ) -> Option<(String, std::collections::HashMap<String, InferredType>)> {
        match ty {
            InferredType::NamedInstance(c) => {
                // ⚠⚠ **型引数を伴わないテンプレート名**（`mut x: Box` / クラス本体の `self`）。
                //    置換表が作れないが、**解決そのものを諦めてはいけない** — 諦めると
                //    同じクラスの**具体型フィールド**（`Mixed[T]` の `count: int`）の検査まで
                //    消える（`template_type_param_error.ar` の検出が落ちて実測で気づいた）。
                //    ⇒ **型変数だけを `Unresolved` へ写す**表を作る。具体型のメンバーは
                //      そのまま検査され、型変数のメンバーは各検査の
                //      `matches!(expected, Unresolved | Any)` ガードで見送られる。
                let map = self
                    .registry
                    .template_params(c.as_str())
                    .map(|ps| {
                        ps.iter()
                            .cloned()
                            .map(|p| (p, InferredType::Unresolved))
                            .collect()
                    })
                    .unwrap_or_default();
                Some((c.clone(), map))
            }
            // protocol の型の値（`let z: P = p`）はクラスではない。protocol の名前と型引数の表を返す（メンバーの有無は
            // `member_exists` が protocol の表で見る）。⚠ 以前は `None` で、宣言した変数から protocol に無い属性を読み書きできた
            // （仮引数は `NamedInstance("P")` のままなので止まっていた・open_bugs.md の #52）。
            InferredType::Protocol(name, args) => Some((name.clone(), self.protocol_subst(name, args).unwrap_or_default())),
            InferredType::GenericInstance { name, args } => {
                // 総称の protocol（`Holder[int]`・6-5）も同じ
                if self.registry.is_protocol(name) {
                    return Some((name.clone(), self.protocol_subst(name, args).unwrap_or_default()));
                }
                // ⚠⚠ **展開器が単相化したクラスがあれば、それを普通のクラスとして引く**
                //   （タスク 2-8 段階 2）。置換は済んでいるので置換表は空。
                //   ⇒ メンバーの型・メソッドの引数と戻り値が具体型で入っている。
                if let Some(cls) = self.registry.instance_class(&ty.to_string()) {
                    return Some((cls.clone(), std::collections::HashMap::new()));
                }
                let tparams = self.registry.template_params(name)?;
                if tparams.len() != args.len() {
                    return None;
                }
                // ⚠⚠ **置換して読むのは trait のテンプレート（`trait Holder[T]`）だけ**（タスク 10-4）。
                //   trait は単相化しないので、宣言を型引数で置き換えて読むしかない。
                //   クラスのテンプレートは、具体的な型引数の具体化を展開器が**必ず**作る（式の中も
                //   型注釈の中も・10-4 で注釈を足した）ので上で引ける。ここへ来るのはテンプレートの
                //   本体の中（`Box[T]`・型変数のまま）だけで、型変数は何でも受ける（`Unresolved`）として
                //   読む（具体化した本体は別に検査される・2-13）。以前はここで型引数を置き換えて
                //   クラスのテンプレートも読んでおり、単相化と同じことを型検査だけで別にやっていた。
                let map = if self.registry.is_known_trait(name) {
                    tparams.iter().cloned().zip(args.iter().cloned()).collect()
                } else {
                    debug_assert!(
                        self.mentions_type_param(ty) || self.registry_incomplete,
                        "a concrete instantiation '{ty}' has no monomorphized class \
                         (the expander makes one for every instantiation, task 10-4)"
                    );
                    tparams.iter().cloned().map(|p| (p, InferredType::Unresolved)).collect()
                };
                Some((name.clone(), map))
            }
            _ => None,
        }
    }

    /// 型の中の `NamedInstance(n)` のうち **`n` が protocol 名のものを `Protocol(n)` へ寄せる**。
    ///
    /// # なぜ検査時に寄せるのか
    ///
    /// 収集パスの `resolve_protocol_ann`（[registry/builder.rs] が呼ぶ）は
    /// **`known_protocols` が育っている途中**に走るので、protocol より前に宣言された
    /// クラス・関数では変換が効かない。しかも適用されているのは `fn_sigs`（自由関数）だけで、
    /// `class_method_sigs`（メソッド・自動生成 `__init__`）・戻り値注釈・フィールド型は
    /// **`NamedInstance("Pr")` のまま**だった。
    ///
    /// ⚠⚠ そのままだと `type_matches` が**継承関係として**照合し（`class_implements_trait`）、
    /// protocol は構造的適合なので基底に現れず **必ず false** になる。
    /// ⇒ **適合しているクラスまで弾く偽陽性**が出る（`fn make() -> Pr: return Good(1)` が
    /// `'make' is declared to return 'Pr' but returns 'Good'` になっていた・実測）。
    ///
    /// 検査時点ではレジストリが完成しているので、ここで寄せれば宣言順に依存しない。
    pub(super) fn resolve_protocols(&self, ty: &InferredType) -> InferredType {
        use InferredType as T;
        let rec = |t: &T| Box::new(self.resolve_protocols(t));
        match ty {
            // ⚠ クラスの名前は今の文脈で**修飾名へ引き直してから**比べる（フェーズ10 10-8）。
            //   モジュールの中の素の `Tag`・`from tags import Tag` した `Tag`・`t.Tag` は、どれも
            //   `tags.Tag` と同じ型。メインの `Tag` とは別の型。
            T::NamedInstance(n) => {
                let r = self.registry.resolve(n);
                if self.registry.is_protocol(&r) {
                    T::Protocol(r.into_owned(), Vec::new())
                } else {
                    T::NamedInstance(r.into_owned())
                }
            }
            T::Protocol(n, args) => T::Protocol(
                self.registry.resolve(n).into_owned(),
                args.iter().map(|a| self.resolve_protocols(a)).collect(),
            ),
            T::TypeValOf(t) => T::TypeValOf(rec(t)),
            // 総称の protocol（`Holder[int]`・6-5）は `from_ann` がテンプレートの具体化と同じ形で読むので、ここで寄せる。
            T::GenericInstance { name, args } => {
                let name = self.registry.resolve(name).into_owned();
                let args = args.iter().map(|a| self.resolve_protocols(a)).collect();
                if self.registry.is_protocol(&name) {
                    T::Protocol(name, args)
                } else {
                    T::GenericInstance { name, args }
                }
            }
            T::ListOf(t) => T::ListOf(rec(t)),
            T::FixedListOf(t) => T::FixedListOf(rec(t)),
            T::ListLikeOf(t) => T::ListLikeOf(rec(t)),
            T::SetOf(t) => T::SetOf(rec(t)),
            T::FrozenSetOf(t) => T::FrozenSetOf(rec(t)),
            // `generator[Pr]` の要素も構造的に比べる（10-7 で注釈に書けるようにした）。
            T::IteratorOf(t) => T::IteratorOf(rec(t)),
            T::DictOf(k, v) => T::DictOf(rec(k), rec(v)),
            T::PyList(t) => T::PyList(rec(t)),
            T::PySet(t) => T::PySet(rec(t)),
            T::PyDict(k, v) => T::PyDict(rec(k), rec(v)),
            T::Result(a, b) => T::Result(rec(a), rec(b)),
            T::Union(ts) => T::Union(ts.iter().map(|t| self.resolve_protocols(t)).collect()),
            T::Tuple(ts) => T::Tuple(ts.iter().map(|t| self.resolve_protocols(t)).collect()),
            T::Intersection(ts) => T::Intersection(ts.iter().map(|t| self.resolve_protocols(t)).collect()),
            // 関数型の仮引数と戻り値も寄せる。⚠ 以前は降りなかったので、`fn peek(let v: m.Vault)`（`import va as m`）を
            //   モジュールの `function[Vault]->int`（`va.Vault`）へ渡すと、名前の綴りだけで `CallArgTypeMismatch` だった
            //   （open_bugs.md の #13）
            T::Function { params, return_type, mutates_immutable } => T::Function {
                mutates_immutable: mutates_immutable.clone(),
                params: params.as_ref().map(|ps| {
                    ps.iter()
                        .map(|p| super::types::FnTypeParam { ty: self.resolve_protocols(&p.ty), ..p.clone() })
                        .collect()
                }),
                return_type: rec(return_type),
            },
            _ => ty.clone(),
        }
    }

    /// 型の中のクラスの名前を、今の文脈で**修飾名へ引き直す**（フェーズ10 10-8）。
    ///
    /// モジュールの本体から読んだ型（`fn make() -> Tag`）を外へ出すとき、`Tag` を `tags.Tag` にする
    /// （`Stmt::Import` / `Stmt::FromImport` の検査がモジュールの文脈で呼ぶ）。
    pub(super) fn canon_type(&self, ty: &InferredType) -> InferredType {
        use InferredType as T;
        let rec = |t: &T| Box::new(self.canon_type(t));
        match ty {
            T::NamedInstance(n) => T::NamedInstance(self.registry.resolve(n).into_owned()),
            T::Protocol(n, args) => T::Protocol(
                self.registry.resolve(n).into_owned(),
                args.iter().map(|a| self.canon_type(a)).collect(),
            ),
            T::GenericInstance { name, args } => T::GenericInstance {
                name: self.registry.resolve(name).into_owned(),
                args: args.iter().map(|a| self.canon_type(a)).collect(),
            },
            T::ListOf(t) => T::ListOf(rec(t)),
            T::FixedListOf(t) => T::FixedListOf(rec(t)),
            T::ListLikeOf(t) => T::ListLikeOf(rec(t)),
            T::SetOf(t) => T::SetOf(rec(t)),
            T::FrozenSetOf(t) => T::FrozenSetOf(rec(t)),
            T::IteratorOf(t) => T::IteratorOf(rec(t)),
            T::TypeValOf(t) => T::TypeValOf(rec(t)),
            T::DictOf(k, v) => T::DictOf(rec(k), rec(v)),
            T::PyList(t) => T::PyList(rec(t)),
            T::PySet(t) => T::PySet(rec(t)),
            T::PyDict(k, v) => T::PyDict(rec(k), rec(v)),
            T::Result(a, b) => T::Result(rec(a), rec(b)),
            T::Union(ts) => T::Union(ts.iter().map(|t| self.canon_type(t)).collect()),
            T::Intersection(ts) => T::Intersection(ts.iter().map(|t| self.canon_type(t)).collect()),
            T::Tuple(ts) => T::Tuple(ts.iter().map(|t| self.canon_type(t)).collect()),
            T::Function { params, return_type, mutates_immutable } => T::Function {
                mutates_immutable: mutates_immutable.clone(),
                params: params.as_ref().map(|ps| {
                    ps.iter()
                        .map(|p| super::types::FnTypeParam { ty: self.canon_type(&p.ty), ..p.clone() })
                        .collect()
                }),
                return_type: rec(return_type),
            },
            _ => ty.clone(),
        }
    }

    /// `got` を `expected` の位置へ渡してよいか。**protocol なら適合検査へ回す。**
    ///
    /// 戻り値が `false` のときだけ呼び出し側がエラーを報告する。
    /// ⚠ protocol の不適合は `check_protocol_conformance` が**自分で報告する**ので
    /// `true` を返す（呼び出し側が重ねて報告しないため）。
    ///
    /// ⚠⚠ `type_matches` は `Protocol` を期待型にすると**任意の `NamedInstance` を通す**。
    /// 適合の判定はそちらに無く、`check_protocol_conformance` が別に呼ばれる前提の作りなので、
    /// この関数を通さずに `type_matches` だけで判定すると**不適合が素通りする**。
    pub(super) fn check_expected(
        &mut self,
        got: &InferredType,
        expected: &InferredType,
        param_mutable: bool,
        context: &str,
    ) -> bool {
        // ⚠ `check_expected` は**仮引数以外の地点からも**呼ばれる（フィールド既定値・
        //    再代入・戻り値など）。`param_mutable` が false でも `LetParam` とは限らないので
        //    `Other` に倒す。仮引数の検査は `param_type_matches` / [`Self::check_expected_param`] が `Site::LetParam` を渡す。
        let site = if param_mutable { Site::MutParam } else { Site::Other };
        self.check_expected_at(got, expected, site, context)
    }

    /// 仮引数（メソッド・テンプレートの具体化）へ渡す値の [`Self::check_expected`]。`let` 仮引数は `Site::LetParam`
    /// （`__cast__[T]` を持つクラスのインスタンスを `T` の仮引数へ渡せる・実行時は `exec_fn_bound` が束縛のときに
    /// キャストする）。自由な関数（`param_type_matches`）・関数の値の呼び出しと同じ規則（open_bugs.md #15）。
    pub(super) fn check_expected_param(
        &mut self,
        got: &InferredType,
        expected: &InferredType,
        param_mutable: bool,
        context: &str,
    ) -> bool {
        let site = if param_mutable { Site::MutParam } else { Site::LetParam };
        self.check_expected_at(got, expected, site, context)
    }

    fn check_expected_at(
        &mut self,
        got: &InferredType,
        expected: &InferredType,
        site: Site,
        context: &str,
    ) -> bool {
        // ⚠ テンプレートの型変数は突き合わせない（`types_compatible` の同じ判定の doc）。
        //    protocol の適合検査へ回すより前に止める（`T` は「クラスのインスタンスではない」と言われる）。
        if self.mentions_type_param(got) || self.mentions_type_param(expected) {
            return true;
        }
        let expected = self.resolve_protocols(expected);
        // ⚠⚠ **`got` 側も寄せる。** protocol 名で注釈された仮引数は `declare_param_in` が
        //    `NamedInstance("Pr")` として束縛する（`from_ann` は protocol とクラスを
        //    区別しない）。寄せずに適合検査へ渡すと「`Pr` という名のクラス」を探しに行き、
        //    メンバーが 1 つも無いので **`type 'Pr' does not satisfy protocol 'Pr'`** という
        //    自分自身に不適合という嘘のエラーになる（自動生成 `__init__` の
        //    `self.p = p` で実際に出た）。
        let got = self.resolve_protocols(got);
        if let InferredType::Protocol(proto, args) = &expected {
            self.check_protocol_conformance(&got, proto, args, None, context);
            return true;
        }
        // ⚠ 判定本体は `types_compatible` に一本化してある（タスク 3.3）。
        //    `resolve_protocols` は上で済ませたので二重には効かない（冪等）。
        self.types_compatible(&got, &expected, site)
    }

    /// 整合性検査（**Kind 1 / Kind 2**）の**唯一の述語**（タスク 3.3）。報告はしない。
    ///
    /// # 3 分類のどこに当たるか
    ///
    /// | Kind | 期待型 | この関数の中での担当 |
    /// |---|---|---|
    /// | **1**（同一 or 自明キャスト） | プリミティブ・コレクション・クラス・`new_type`・`enum`・テンプレート実体・`function` | [`Self::type_matches`] / [`Self::type_matches_exact`] |
    /// | **2**（アップキャスト） | `trait` / `protocol` / `Intersection` | `type_matches_exact` 内の `satisfies_protocol` / `class_implements_trait` / `Intersection` アーム |
    ///
    /// ⚠ **Kind は「検査地点」ではなく「期待型の種類」で決まる。** 地点は期待型を渡すだけで、
    /// どちらの Kind になるかはこの関数が判断する。だから入口は 1 つで足りる。
    /// ⚠ **Kind 3**（演算子）は被演算子が 2 つで結果型も返すため別系統
    /// （[`Self::check_binop`] / `infer_binop_result`）。
    ///
    /// # なぜ一本化したか
    ///
    /// ⚠⚠ 以前は **`mut` 引数なら自明キャストを許さない**という規則が
    /// `check_expected` と `param_type_matches` の **2 箇所に別々に書かれていた**。
    /// 同じ問いに 2 つの実装がある状態で、片方だけ直すとずれる。
    /// ⚠⚠ さらに `resolve_protocols` を呼ぶ経路と呼ばない経路が混在していたため、
    /// **容器の内側の protocol が経路によって 2 通りに壊れていた**（タスク 1.3 で実測）。
    /// ⇒ 両方をこの関数に閉じ込めた。新しい検査地点はこれを呼ぶだけでよい。
    pub(super) fn types_compatible(
        &self,
        got: &InferredType,
        expected: &InferredType,
        site: Site,
    ) -> bool {
        // ⚠⚠ **テンプレートの本体の中の型変数（`T`）は、どちら側にあっても突き合わせない**
        //    （2026-09-26・タスク 2-15）。`T` の正しさは具体化ごとに決まり、具体化した本体は
        //    型変数を具体型に置換してから別に検査される（タスク 2-13）。ここで `T` を「`T` という
        //    名のクラス」として比べると、`g[int]` しか使っていない `fn g[T](let x: T) -> int:
        //    return x` や、`Box[str]` しか使っていない `self.set("x")` が**偽のエラー**になる（実測）。
        //    以前は期待型の側だけ個別に除外していた（フィールドの代入・二項演算など）ので、
        //    値の側に `T` がある形（`let y: int = x`・`h(x)`・`return x`）が漏れていた。
        //    ⚠ 本体の中にしか型変数は見えない（`mentions_type_param` の doc）ので、外側の検査は変わらない。
        if self.mentions_type_param(got) || self.mentions_type_param(expected) {
            return true;
        }
        // ⚠ protocol 名を `Protocol` へ寄せる。**両側**に掛けること（`got` 側を忘れると
        //    「`Pr` という名のクラス」を探しに行って自分自身に不適合という嘘が出る）。
        let expected = self.resolve_protocols(expected);
        let got = self.resolve_protocols(got);
        // ⚠⚠ `mut` 仮引数へ渡す容器は、要素の型が**同じ**でなければならない（不変・object_memory_plan.md D-16・2026-12-04）。
        //    `mut` 仮引数は呼び出し元と同じ容器を共有するので、`list[float]` を `mut ys: list[Any]` へ渡すと、呼ばれた側が
        //    `ys.append("s")` で呼び出し元の `list[float]` に `str` を入れられた（実測: `[1.0, 's']`）。`dict` も同じ。
        //    要素の型ごとに詰める配列（D-16）では、これが記憶域の型詐称になる。`let` 仮引数・束縛は写すので共変のまま。
        if site == Site::MutParam && !self.container_elems_invariant(&got, &expected) {
            return false;
        }
        // ⚠ `let` 仮引数だけは `__cast__` による受理を許す（タスク 4.3）。
        if site.allows_user_cast() && self.user_cast_available(&got, &expected) {
            return true;
        }
        if site.allows_trivial_cast() {
            self.type_matches(&got, &expected)
        } else {
            // ⚠ `mut` 引数（write-back）は自明キャストを許さない。C ABI の `double*` の
            //    ように呼び先が呼び元の記憶域へ書き戻す引数では、拡大は「値の変換」ではなく
            //    **記憶域の型詐称**になる（`cpp_prim_ptr_int_arg_type_mismatch` が検出した）。
            self.type_matches_exact(&got, &expected)
        }
    }

    /// `mut` 仮引数（共有する）へ渡す容器の要素の型が、期待と同じか（[`Self::types_compatible`] の不変の規則・D-16）。
    /// 容器どうしでなければ `true`（ほかの規則に任せる）。要素の型は両向きに互換なら同じとみなす（protocol の名前の解決・
    /// 入れ子の容器も同じ規則）。空のリテラルの要素（`Never`）と、型の決まらない要素（`Unresolved`）は通す。
    ///
    /// 例: `list[float]` → `list[Any]` は `false`、`list[float]` → `list[float]` は `true`。
    fn container_elems_invariant(&self, got: &InferredType, expected: &InferredType) -> bool {
        use InferredType as T;
        let same = |a: &T, e: &T| {
            matches!(a, T::Never | T::Unresolved) || (self.type_matches_exact(a, e) && self.type_matches_exact(e, a))
        };
        match (got, expected) {
            (T::ListOf(a), T::ListOf(e)) | (T::FixedListOf(a), T::FixedListOf(e)) | (T::SetOf(a), T::SetOf(e)) => same(a, e),
            (T::DictOf(ak, av), T::DictOf(ek, ev)) => same(ak, ek) && same(av, ev),
            // 組は書き換えられないが、中の容器は共有する（`tuple[list[int]]` → `mut t: tuple[list[Any]]`）
            (T::Tuple(a), T::Tuple(e)) => a.len() == e.len() && a.iter().zip(e).all(|(a, e)| same(a, e)),
            _ => true,
        }
    }

    /// `got` のクラスが `expected` への**ユーザー定義キャスト**（`__cast__[T]`）を持つか。
    ///
    /// ⚠⚠ **受理してよいのは実行時が実際に変換する地点だけ**（`Site::LetParam`）。
    /// 以前は `type_matches_exact` の中で**地点を問わず**受理していたため、
    /// `let x: int = Conv(5)` が通って `int` 変数に `Conv` が居座っていた
    /// （「受理したなら変換地点がある」＝ D-7 の原則を破る唯一の箇所だった）。
    fn user_cast_available(&self, got: &InferredType, expected: &InferredType) -> bool {
        self.user_cast_method(got, expected).is_some()
    }

    /// `got` のクラスが持つ、`expected` への**ユーザー定義キャスト**のメソッドの名前（`__cast__[int]`・クラスの宣言に書いた綴り）。
    ///
    /// ⚠ 名前の中の型は、宣言したモジュールで書いた綴り（`__cast__[Point]`）で、`expected` はモジュールで修飾した名前（`cm.Point`）なので、
    ///   綴りが違えば宣言の戻り値の型（修飾済み）で比べる。以前は綴りだけで引いたので、import したモジュールのクラスへの自動キャストが
    ///   静的なエラーだった（open_bugs.md の #65・2026-12-23）。
    pub(super) fn user_cast_method(&self, got: &InferredType, expected: &InferredType) -> Option<String> {
        let InferredType::NamedInstance(class_name) = got else { return None };
        self.cast_among(self.registry.class_methods(class_name.as_str())?, expected)
    }

    /// メソッド `methods` のうち、`expected` への変換（`__cast__[T]`）の名前（[`Self::user_cast_method`]）。
    pub(super) fn cast_among(&self, methods: &HashMap<String, Vec<FnSig>>, expected: &InferredType) -> Option<String> {
        let written = format!("__cast__[{expected}]");
        let InferredType::NamedInstance(_) = expected else { return methods.contains_key(&written).then_some(written) };
        methods
            .iter()
            .filter(|(name, _)| name.starts_with("__cast__["))
            .find(|(_, sigs)| {
                sigs.iter().any(|s| s.return_type.as_ref().is_some_and(|t| self.canon_type(t) == self.canon_type(expected)))
            })
            .map(|(name, _)| name.clone())
            // 戻り値の型でクラスが分からない変換（注釈の無い `fn __cast__[Dog](let self)`）は、綴りで決める
            .or_else(|| {
                let named = |s: &FnSig| matches!(s.return_type, Some(InferredType::NamedInstance(_)));
                methods.get(&written).is_some_and(|sigs| !sigs.iter().any(named)).then_some(written)
            })
    }

    /// `let` 仮引数（型 `expected`）へ渡す引数の式 `at`（型 `got`）が、`__cast__` でだけ入るなら、変えてから渡すフラグ
    /// （`AstAnnotations::set_arg_cast`）を付ける。引数の検査が通った後に呼ぶ。`mutable`（`mut` 仮引数・共有する）は変えない。
    ///
    /// 例: `fn f(let n: int)` と `fn __cast__[int]` を持つ `A` で、`f(a)` の `a` に `__cast__[int]` を付ける。
    pub(super) fn mark_arg_cast(&mut self, at: Option<&crate::ast::Expr>, got: &InferredType, expected: &InferredType, mutable: bool) {
        if let Some(e) = at {
            self.note_maybe_base(e, got, expected, mutable);
        }
        // ほとんどの引数はクラスのインスタンスでないか、そのまま入る
        let (false, InferredType::NamedInstance(_), Some(id)) = (mutable, got, at.and_then(|e| e.node_id())) else { return };
        if self.types_compatible(got, expected, Site::Other) {
            return;
        }
        if let Some(method) = self.user_cast_method(got, expected) {
            self.annotations.set_arg_cast(id, method);
        }
    }

    /// 引数型 `arg_ty` が期待型 `expected` と互換か。**最上位でのみ** `int` → `float` の
    /// 暗黙拡大を許す（案 B・2026-09-08）。
    ///
    /// # なぜ拡大を入れたか
    ///
    /// これを入れる前は `fn f(let x: float)` に `f(3)` が StaticTypeError だった（実測）。
    /// 一方で**フィールド書き込みだけは昇格していた** — `store_field` の raw レイアウト経路に
    /// `int → float フィールドの自動昇格` アームがあるため。つまり
    /// ```text
    /// let b: float = 3    → 3    （昇格しない）
    /// k.x = 7（x: float）  → 7.0  （昇格する）
    /// ```
    /// という非対称が実在した。受理側をフィールドに合わせて広げ、束縛時の昇格も揃える
    /// （[`crate::interpreter::exec::vars::coerce_binding`]）。
    ///
    /// # ⚠⚠ 拡大を**伝播させてはいけない** 2 つの場所
    ///
    /// 1. **要素型・メンバ型（再帰の内側）。** 実行時の昇格はスカラの `float` 注釈だけが
    ///    対象で、`list[float] = [1, 2]` の要素は `Int` のまま。ここで拡大を許すと
    ///    **静的には通るのに実行時は Int が入っている**状態になる。
    ///    ⇒ 内側は [`Self::type_matches_exact`] を使い、そこから拡大へは戻らない。
    /// 2. **`mut` パラメータ（write-back）。** C ABI の `double*` のように呼び先が
    ///    呼び元の記憶域へ書き戻す引数では、拡大は「値の変換」ではなく**記憶域の型詐称**に
    ///    なる（`int` 変数へ 8 バイトの double が書き戻される）。
    ///    ⇒ 呼び出し検査側が `param_mutable` を見て [`Self::type_matches_exact`] を使う。
    ///    ⚠ この 1 件は `cpp_prim_ptr_int_arg_type_mismatch` が実際に検出した。
    ///
    /// ⚠ 逆方向（`float` → `int`）は情報を落とすので許さない。
    pub(super) fn type_matches(&self, arg_ty: &InferredType, expected: &InferredType) -> bool {
        // ⚠⚠ **暗黙の `int` → `float` 拡大は廃止した**（決定 D-5・タスク 4.2）。
        //    代わりに組み込みの変換関数 `float(n)` を使う（`Site::MutParam` の例外も
        //    不要になった）。
        //
        // ## なぜ廃止したか（実測で比較した）
        //
        // | | 廃止 | 維持 |
        // |---|---|---|
        // | 移行コスト | **既存例題 1 件の 1 行**（`cpp_default_arg_native_call.ar`） | — |
        // | 維持コスト | **0** | 変換地点 **33 箇所** × 適合判定の独立実装 **4 本**を整合させ続ける |
        // | 許す関係を増やすたび | — | 上の積が増える |
        // | `mut` 引数（書き戻し）の例外 | 不要になる | 永久に残る |
        //
        // ⇒ 廃止により「**受理したなら変換地点がある**」（D-7 の原則）が自明に保たれる。
        //
        // ⚠ この関数は [`Self::type_matches_exact`] と**同じ判定になった**が、名前は残す。
        //    将来 `fixed_list → list` のような自明キャストを入れるときの置き場所で、
        //    そのときは**変換を挿入する地点を併せて定める**こと（D-7）。
        self.type_matches_exact(arg_ty, expected)
    }

    /// コンテナ・テンプレートの具体化・`Ptr` の組の照合（[`Self::type_matches_exact`] の一部）。ほかの組なら `None`。
    fn container_matches(&self, arg_ty: &InferredType, expected: &InferredType) -> Option<bool> {
        // list_like accepts both list and fixed_list
        let is_list_like = |t: &InferredType| matches!(
            t, InferredType::List | InferredType::ListOf(_)
              | InferredType::FixedList | InferredType::FixedListOf(_)
        );
        match (arg_ty, expected) {
            // ⚠ テンプレート実体 → 素のテンプレート名は**型引数を忘れる方向**なので
            //    アップキャストとして許す（タスク 2.1）。`list[int]` → `list` と同じ扱い。
            //    例: `mut bare: Box = Box[str]("x")`
            //    ⚠⚠ **逆は許さない**（`Box` → `Box[int]` は情報が増えるダウンキャスト）。
            //    素の容器の双方向特例（下の `(List, ListOf(_))` 等）は D-3 / タスク 4.1 で
            //    撤去する予定なので、ここを**双方向にしないこと**。
            (
                InferredType::GenericInstance { name: a, .. },
                InferredType::NamedInstance(e),
            ) if a == e => Some(true),
            // ── 素の容器と型引数つき容器は**一方向だけ**（D-3・タスク 4.1）──────
            //
            // ⚠⚠ **以前は双方向だった**（`(List, ListOf(_)) => true` も在った）。素の `list` が
            //    `list[任意]` と適合するため、要素型を捨てることが「**何でも通す**」になっていた
            //    （根本原因②の実装本体）。タスク 2.7 で推論側を直し、ここで規則を片方向にした。
            // ⚠ 許すのは「**型引数を忘れる**」方向だけ（`list[int]` → `list`）。
            //    逆（`list` → `list[int]`）は情報が増えるダウンキャストなので許さない。
            (InferredType::ListOf(_), InferredType::List) => Some(true),
            (InferredType::ListOf(a), InferredType::ListOf(e)) => Some(self.type_matches_exact(a, e)),
            // fixed_list compatibility
            (InferredType::FixedListOf(_), InferredType::FixedList) => Some(true),
            (InferredType::FixedListOf(a), InferredType::FixedListOf(e)) => Some(self.type_matches_exact(a, e)),
            // list_like accepts list or fixed_list (with or without inner type)
            (a, InferredType::ListLike) if is_list_like(a) => Some(true),
            (a, InferredType::ListLikeOf(e)) if is_list_like(a) => {
                let a_inner = match a {
                    InferredType::ListOf(i) | InferredType::FixedListOf(i) => Some(i.as_ref()),
                    _ => None,
                };
                // ⚠ 要素型を持たない側（素の `list` / `fixed_list`）から `list_like[T]` へは
                //    **情報が増えるダウンキャスト**なので許さない（D-3・タスク 4.1）。
                //    以前は `is_none_or` で通していた（上の 4 つの双方向特例と同じ形）。
                match a_inner {
                    Some(ai) => Some(self.type_matches_exact(ai, e)),
                    None => Some(false),
                }
            }
            // ⚠ `tuple[...]` → 素の `tuple` の一方向だけ（タスク 8.3）。上の
            //    `list` / `fixed_list` / `set` / `dict` と同じ規則（D-3）。
            (InferredType::Tuple(_), InferredType::TupleAny) => Some(true),
            // 要素ごとに比べる（open_bugs.md の #76。以前はこの組が無く、`tuple[int, str]` が `tuple[Option[int], str]` に入らなかった）
            (InferredType::Tuple(a), InferredType::Tuple(e)) => {
                Some(a.len() == e.len() && a.iter().zip(e).all(|(a, e)| self.type_matches_exact(a, e)))
            }
            (InferredType::SetOf(_), InferredType::Set) => Some(true),
            (InferredType::SetOf(a), InferredType::SetOf(e)) => Some(self.type_matches_exact(a, e)),
            // frozenset も同じ規則（タスク 3-1）。set と frozenset は互いに代入できない（別の型）。
            (InferredType::FrozenSetOf(_), InferredType::FrozenSet) => Some(true),
            (InferredType::FrozenSetOf(a), InferredType::FrozenSetOf(e)) => Some(self.type_matches_exact(a, e)),
            (InferredType::DictOf(_, _), InferredType::Dict) => Some(true),
            (InferredType::DictOf(ak, av), InferredType::DictOf(ek, ev)) => {
                Some(self.type_matches_exact(ak, ek) && self.type_matches_exact(av, ev))
            }
            // 中身が CPython のオブジェクトのコレクション（D-12・2-7）。Arrow の list などと同じく要素で比べ、型引数を書かない側
            // （`x is py_list` で絞った値）へは何でも入る。⚠ Arrow の list / dict / set とは互いに入らない（`=>` で写す）
            (InferredType::PyList(_), InferredType::PyList(e)) | (InferredType::PySet(_), InferredType::PySet(e))
                if **e == InferredType::Unresolved =>
            {
                Some(true)
            }
            (InferredType::PyDict(..), InferredType::PyDict(ek, _)) if **ek == InferredType::Unresolved => Some(true),
            (InferredType::PyList(a), InferredType::PyList(e)) | (InferredType::PySet(a), InferredType::PySet(e)) => {
                Some(self.type_matches_exact(a, e))
            }
            (InferredType::PyDict(ak, av), InferredType::PyDict(ek, ev)) => {
                Some(self.type_matches_exact(ak, ek) && self.type_matches_exact(av, ev))
            }
            // `Ptr[T]`（3-3）: 同じ要素型どうしと、どの `Ptr` から `Ptr[void]` へ（`void*` の引数）。
            // ⚠ 逆（`Ptr[void]` → `Ptr[T]`）は許さない。`mustbe Ptr[T]` で検査して変換する（D-3）
            (InferredType::Ptr(a), InferredType::Ptr(e)) => Some(e.accepts(a)),
            _ => None,
        }
    }

    /// `int` → `float` の拡大を**許さない**互換判定。
    ///
    /// 要素型の再帰と `mut` パラメータはこちらを使う（理由は [`Self::type_matches`] の doc）。
    /// ⚠ この関数の内部再帰は**必ず自分自身**を呼ぶこと。`type_matches` へ戻すと
    /// 拡大が要素型へ漏れる。
    pub(super) fn type_matches_exact(
        &self,
        arg_ty: &InferredType,
        expected: &InferredType,
    ) -> bool {
        if *arg_ty == InferredType::Unresolved {
            return true;
        }
        // ⚠ `Never`（⊥）はあらゆる型へアップキャストできる（D-11・タスク 4.1）。
        //    空コレクションリテラルの要素型にしか現れない。
        if *arg_ty == InferredType::Never {
            return true;
        }
        if *expected == InferredType::Any {
            return true;
        }
        if arg_ty == expected {
            return true;
        }
        // `int` は `uint` の所へ入る（open_bugs.md #1）。実行時は `int` の値のまま束縛し、`uint` と `int` を相互に許す
        // （`primitive_ann_matches`）。⚠ 逆（`uint` → `int`）はここでは通さない: 入れる式に `int` へのキャストのフラグを付ける
        // `uint_into_int` を通す（フラグの無い `uint` が `int` の所へ入ると、`int` との演算が実行時に `TypeError` になる）。
        if *arg_ty == InferredType::Int && *expected == InferredType::UInt {
            return true;
        }
        // ── protocol は**構造的に**判定する（タスク 1.3）─────────────────────
        //
        // ⚠⚠ **以前は「任意の `NamedInstance` を受理」していた**（「適合チェックは別途
        //    実施するため」というコメント付き）。その「別途」は `check_expected` が
        //    **期待型が最上位 `Protocol` のときだけ**行うので、**容器の内側では誰も
        //    検査していなかった**。実測で漏れていた形:
        //      fn f() -> Option[Pr]: return No(1)        # 非適合クラスが通る
        //      h.items = [No(1)]   （items: list[Pr]）    # 同じ
        // ⚠ 逆に `let xs: list[HasN] = [Dog(2)]` は `resolve_protocols` を通らない経路で
        //    `HasN` が `NamedInstance` のまま**名前**比較され、**構造的に満たしているのに
        //    弾かれていた**（偽陽性）。経路によって 2 通りに壊れていた。
        if let InferredType::Protocol(proto_name, args) = expected {
            return self.satisfies_protocol(arg_ty, proto_name.as_str(), args);
        }
        if *expected == InferredType::TypeVal {
            return matches!(arg_ty, InferredType::TypeValOf(_) | InferredType::TypeVal);
        }
        if let InferredType::TypeValOf(expected_inner) = expected {
            return match arg_ty {
                InferredType::TypeVal => true,
                InferredType::TypeValOf(arg_inner) => {
                    self.type_val_compatible(arg_inner, expected_inner)
                }
                _ => false,
            };
        }
        // ジェネレータ（フェーズ10 10-7）。⚠ 要素型を書かない `generator` 注釈は、どの
        // `generator[T]` も受ける（`fn f() -> generator: return each(xs)`・例題が 9 箇所で使う）。
        // `generator[T]` どうしは要素型で比べる（取り出すだけなので共変でよい）。
        match (arg_ty, expected) {
            (InferredType::IteratorOf(_), InferredType::NamedInstance(n)) if n == "generator" => {
                return true;
            }
            (InferredType::IteratorOf(a), InferredType::IteratorOf(e)) => {
                return self.type_matches_exact(a, e);
            }
            // `Result` は成功の型・エラーの型をそれぞれ比べる（`Ok(x)` のエラーの側は `⊥` で、何へでも上がる・open_bugs.md の #44）。
            // 決まっていない側（注釈の無い `mut r = Ok(1)` のエラーの側・`open_never_to_any`）は何でも受ける（後から `r = Err("e")`）
            (InferredType::Result(ao, ae), InferredType::Result(eo, ee)) => {
                let side = |a: &InferredType, e: &InferredType| *e == InferredType::Unresolved || self.type_matches_exact(a, e);
                return side(ao, eo) && side(ae, ee);
            }
            _ => {}
        }
        // ── 関数型の比較（D-13・タスク 2.2）─────────────────────────────────
        //
        // ⚠⚠ **引数名は比較に使わない。** `FnTypeParam` は `PartialEq` を derive しており
        //    `name` も含むため、素の `arg_ty == expected` では
        //    `function{let param1:int}->int`（注釈由来）と
        //    `function{let y:int}->int`（実体由来）が**名前違いだけで不一致**になる
        //    （実測で 5 例題が落ちた）。
        // ⚠ **引数は反変・戻り値は共変**（D-13）。引数を共変にすると
        //    `let f: function[Any]->int = narrow`（narrow は int を受ける）が通り、
        //    `f("s")` で int 宣言の引数へ str が渡る（不健全）。
        if let InferredType::Function { params: e_params, return_type: e_ret, .. } = expected {
            if let InferredType::Function { params: a_params, return_type: a_ret, .. } = arg_ty {
                // 戻り値は共変（`Any` が期待なら何でも通る）
                if !self.type_matches_exact(a_ret, e_ret) {
                    return false;
                }
                return match (a_params, e_params) {
                    // 期待が素の `function`（シグネチャ未指定）なら引数は問わない
                    (_, None) => true,
                    // 実引数側のシグネチャが不明なら判定材料が無いので通す（保守的側）
                    (None, Some(_)) => true,
                    (Some(a), Some(e)) => {
                        if a.len() != e.len() {
                            return false;
                        }
                        // 引数は**反変**なので `expected → arg` の向きで照合する
                        // ⚠ `mut` の仮引数を取る関数は、`let` の仮引数の関数の型へ入れない（呼ぶ側は `let` の値を渡せるので、
                        //   渡した値が書き換わる）。逆の `let` の関数を `mut` の型へ入れるのは安全（open_bugs.md の #47・利用者の決定 2026-12-25）
                        a.iter()
                            .zip(e.iter())
                            .all(|(ap, ep)| (!ap.mutable || ep.mutable) && self.type_matches_exact(&ep.ty, &ap.ty))
                    }
                };
            }
        }
        if let Some(fits) = self.container_matches(arg_ty, expected) {
            return fits;
        }
        // ── `Union` の実引数は**どの構成型も**期待に合えばよい（7-15）──────────────
        //
        // ⚠⚠ 以前は下のアームで「期待の構成型の**どれか 1 つ**が実引数の Union **全体**を受けるか」だけを見ていたので、
        //    より広い Union へ渡せなかった（`Option[int]` → `Union[int, str, None]`、C の関数が返した
        //    `Option[Ptr[Db]]` → `void*` の引数 `Option[Ptr[void]]`）。どの構成型も受かるなら、実行時に
        //    どれが来ても期待に合うので健全。
        if let InferredType::Union(arg_types) = arg_ty {
            return arg_types.iter().all(|at| self.type_matches_exact(at, expected));
        }
        if let InferredType::Union(union_types) = expected {
            return union_types.iter().any(|ut| self.type_matches_exact(arg_ty, ut));
        }
        // Intersection型: arg_ty がすべての構成型にマッチする必要がある
        if let InferredType::Intersection(isect_types) = expected {
            return isect_types.iter().all(|it| self.type_matches_exact(arg_ty, it));
        }
        // arg_ty が Intersection の場合: arg_ty のいずれかの構成型が expected にマッチすれば可
        if let InferredType::Intersection(isect_types) = arg_ty {
            return isect_types.iter().any(|it| self.type_matches_exact(it, expected));
        }
        // テンプレートの具体化（`G[int]`）は、展開器が置いた普通のクラスとして基底の trait を見る
        // （`instances_may_coincide` と同じ）。⚠ 以前は下の `NamedInstance` のアームにしか当たらず、`class G[T](Shape)` の
        //   `G[int](1)` を `Shape` の変数・仮引数へ渡せなかった（open_bugs.md の #7）。
        if let InferredType::GenericInstance { .. } = arg_ty {
            if matches!(expected, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. }) {
                if let Some(cls) = self.registry.instance_class(&arg_ty.to_string()) {
                    let named = InferredType::NamedInstance(cls.clone());
                    if named != *arg_ty && self.type_matches_exact(&named, expected) {
                        return true;
                    }
                }
            }
        }
        if let InferredType::NamedInstance(class_name) = arg_ty {
            let expected_name = expected.to_string();
            // ⚠⚠ **`__cast__[T]` を持つクラスの受理はここから消えた**（決定 D-7・タスク 4.3）。
            //    この述語は**地点を知らない**ので、受理すると**変換が挿入されない地点でも**
            //    通ってしまっていた:
            //      class Conv:
            //          mut n: int
            //          fn __cast__[int](self) -> int:
            //              return self.n
            //      let x: int = Conv(5)
            //      print(x)        # <Conv object at 0x...>   ← int 変数に Conv が居座る
            //      print(x + 1)    # TypeError: unsupported operand types for `Add`
            //    容器経由でも漏れていた（`list[int]` に `Conv` が入った）。
            //    **「受理したなら変換地点がある」（D-7 の原則）を破る唯一の箇所**だった。
            // ⇒ 受理は [`Site::LetParam`] の判定に移した（[`TypeChecker::user_cast_available`]）。
            //    実行時が実際に変換するのは `let` 仮引数への束縛だけだと実測した。
            //    他の地点（変数束縛・戻り値・フィールド・`mut` 引数）では明示キャスト
            //    `c => int` を書く。そちらは `eval_cast_evaled` が `__cast__` へ
            //    ディスパッチして**実際に変換する**。
            // Check class/trait inheritance: Duck(Flyable, Swimmable) satisfies Flyable
            if let InferredType::NamedInstance(_) = expected {
                if self.class_implements_trait(class_name, &expected_name) {
                    return true;
                }
                // ⚠ import 先を読めていない環境（エディタ・`registry_incomplete`）では、レジストリに無いクラスの
                //   基底が分からないので「合わない」と言えない（`import[py]` の `z.Dog` を `z.Animal` の仮引数へ
                //   渡す形で、エディタだけが偽のエラーを出した・`compare_wasm_frontend` で実測）。エラーを作らない側へ倒す。
                if self.registry_incomplete
                    && (!self.type_name_exists(class_name) || !self.type_name_exists(&expected_name))
                {
                    return true;
                }
            }
            // ⚠⚠ **テンプレート trait を注釈に書いた形**（タスク 9.9）。
            //    `let h: Holder[int] = IntBox(3)` の期待型は `GenericInstance`
            //    なので、上の `NamedInstance` のアームには**当たらない**。
            //    以前は注釈の `[int]` がパーサで捨てられて `Holder` になっていたため
            //    上のアームで通っていた（タスク 9.7 で捨てるのをやめて露見した）。
            // ⚠ **型引数まで見る。** 実装していても引数が違えば別の型
            //    （`IntBox(Holder[int])` は `Holder[str]` を満たさない）。
            if let InferredType::GenericInstance { name, args } = expected {
                if self.class_implements_trait(class_name, name) {
                    return self.base_args_match(class_name, name, args);
                }
            }
        }
        false
    }

    /// `class_name` が基底 `trait_name` へ渡した型引数が `expected_args` と一致するか（9.9）。
    ///
    /// ⚠ 引数を書いていない（`class C(Holder)`）場合は**照合しない**で通す。
    /// 「書かなかった」を不一致に倒すと、型引数を省いた既存のコードを一律に弾く。
    /// ⇒ 取りこぼす代わりに誤検出を出さない（`ffi_boundary` と同じ保守的側）。
    fn base_args_match(
        &self,
        class_name: &str,
        trait_name: &str,
        expected_args: &[InferredType],
    ) -> bool {
        let actual = self.registry.class_base_args(class_name, trait_name);
        if actual.is_empty() {
            return true;
        }
        if actual.len() != expected_args.len() {
            return false;
        }
        actual.iter().zip(expected_args).all(|(a, e)| {
            match InferredType::from_ann(a) {
                Some(t) => self.type_matches_exact(&t, e),
                // 解釈できない綴りは判定材料が無いので通す（保守的側）。
                None => true,
            }
        })
    }

    /// `arg_inner` が `expected_inner` と互換性のある型値かを判定する。
    pub(super) fn type_val_compatible(
        &self,
        arg_inner: &InferredType,
        expected_inner: &InferredType,
    ) -> bool {
        if arg_inner == expected_inner {
            return true;
        }

        let InferredType::NamedInstance(arg_name) = arg_inner else {
            return false;
        };

        let expected_name = expected_inner.to_string();

        let mut current = arg_name.clone();
        let mut seen = std::collections::HashSet::new();
        while let Some(orig_name) = self.registry.new_type_original(&current).map(str::to_string) {
            if !seen.insert(orig_name.clone()) {
                break;
            }
            if orig_name == expected_name {
                return true;
            }
            current = orig_name;
        }

        if let Some(bases) = self.registry.class_bases(arg_name.as_str()) {
            return bases.contains(&expected_name);
        }

        false
    }

    /// `raise` できる型かを判定する。
    ///
    /// ⚠ `Error` 型（trait そのもの・`let e: Error` / `Result[int, Error]` の `Err` の中）の値も受ける。中身は
    ///   必ず `Error` を実装したクラスのインスタンス（open_bugs.md の #67）。基底の表をたどる
    ///   `class_implements_trait` は `Error` 自身を「`Error` を実装している」とは答えない。
    pub(super) fn is_error_instance_type(&self, ty: &InferredType) -> bool {
        match ty {
            InferredType::NamedInstance(class_name) => {
                class_name == "Error" || self.class_implements_trait(class_name, "Error")
            }
            InferredType::Union(types) => types.iter().all(|t| self.is_error_instance_type(t)),
            _ => false,
        }
    }

    /// クラスが指定 trait を実装しているかを基底リストから確認する。
    ///
    /// ⚠⚠ **`Exception` はすべての例外の基底**（フェーズ10 10-19・実行時の `ClassValue::is_a` と同じ）。
    ///   `Error` を実装したクラス（組み込みの例外・`class MyErr(Error)`）は `Exception` の派生として扱う
    ///   （`let e: Exception = ValueError("x")` / `fn f(let e: Exception)` に `MyErr(..)` を渡す）。
    ///   ⚠ レジストリの基底の表には足さない（`Error` → `Exception` → `Error` の循環になり、基底を
    ///   たどる他の walker が止まらなくなる）。
    /// ⚠ 組み込みの例外は CPython の階層を基底に持つ（タスク 4-1）。`BaseException` を祖先に持つクラスは
    ///   基底の表だけで答える（`GeneratorExit` は `Exception` の派生でない・実行時の `ClassValue::is_a` と同じ）。
    pub(super) fn class_implements_trait(&self, class_name: &str, trait_name: &str) -> bool {
        if self.bases_reach(class_name, trait_name) {
            return true;
        }
        // ほかのモジュールへ渡した組み込みの例外は、登録した名前が違う（`__builtins__.Exception`・open_bugs.md の #160）
        let shown = crate::module_path::shown_type(trait_name);
        matches!(&*shown, "Exception" | "BaseException")
            && crate::module_path::shown_type(class_name) != "BaseException"
            && !self.bases_reach(class_name, self.registry.builtin_exception_name("BaseException"))
            && self.bases_reach(class_name, "Error")
    }

    /// 基底の表を推移的にたどって `target` に届くか。
    fn bases_reach(&self, class_name: &str, target: &str) -> bool {
        let trait_name = target;
        let mut stack = vec![class_name.to_string()];
        let mut seen = HashSet::new();
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            let Some(bases) = self.registry.class_bases(cur.as_str()) else {
                continue;
            };
            if bases.iter().any(|base| base == trait_name) {
                return true;
            }
            stack.extend(bases.iter().cloned());
        }
        false
    }
}
