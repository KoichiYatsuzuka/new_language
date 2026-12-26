// type_check/errors/mutability.rs — 可変性: 変えられない束縛・フィールド・`const` への書き込み。

use super::{hl_bt, hl_q};

/// 可変性: 変えられない束縛・フィールド・`const` への書き込み。[`super::TypeErrorKind::Mutability`] の中身。
#[derive(Debug, Clone)]
pub enum MutabilityError {
    /// `let` の値に対して**中身を書き換えるメソッド**を呼んだ（bug_fix.md B8）。
    ///
    /// ⚠ 添字代入（`a[0] = 9`）は元から [`Self::AssignToImmutable`] で
    /// 弾いていたのに、**メソッド経由（`a.append(9)`）だけ素通り**していた。
    MutatingMethodOnImmutable {
        /// 呼ばれたメソッド名（`append` など）。
        method: String,
        /// レシーバのパスの**根**になっている変数名（`a.xs[0].append()` なら `a`）。
        root_name: String,
    },
    /// 不変変数（`let` / `const`）への代入。
    AssignToImmutable {
        name: String,
    },
    /// Python のオブジェクト（CPython のオブジェクト）を不変の束縛（`let` / `const` / `freeze` / `mut` でない引数）で受けた
    /// （pandas_import_plan.md の D-3・1-2）。CPython のオブジェクトはほかの参照から書き換えられるので、`let` の「変わらない」が
    /// 成り立たない。⇒ `mut` で受ける。
    ImmutablePythonObject {
        /// 束縛の名前。
        name: String,
        /// 束縛の種類（`let` / `const` / `freeze` / `parameter` / 合成した `__init__` の `field` / 値テンプレートの `value template`）。
        binding: &'static str,
    },
    /// 不変フィールド（`let` フィールド）への代入（`__init__` 外）。
    AssignToImmutableField {
        field_name: String,
        class_name: String,
    },
    /// **`const` なメンバー**への代入（`__init__` の中も含む）。
    ///
    /// `const` なメンバーは 2 種類で、どちらも同じ規則で弾く:
    /// - クラスの `const`（`Counter.LIMIT = ..` / `c.LIMIT = ..` / `self.LIMIT = ..`）
    /// - enum のメンバー（`Color.BLUE = ..`）。メンバーは値で、**暗黙に `const`**
    ///
    /// `owner` はクラス名・enum 名、`member` はメンバー名。
    AssignToConst {
        owner: String,
        member: String,
    },
    /// **`const` の中身**の書き換え（`C.L[0] = ..` / `C.O.x = ..` / `C.L.append(..)` /
    /// `m.L[0] = ..` / メソッドの中の `self.L.append(..)`）。
    ///
    /// `const` は値ごと不変で、その要素・フィールドも書き換えられない（規則 1「要素・フィールドは
    /// 根の属性を継ぐ」を、経路の途中の `const` にも広げたもの）。`owner.member` がその `const`。
    ModifyConst {
        owner: String,
        member: String,
    },
    /// **`let` フィールドの中身**の書き換え（`p.a.x = ..` / `p.items[0] = ..` / `p.items.append(..)` / `p.a.bump()`〔`mut self`〕・
    /// `mut` の仮引数に渡すのは `CallMutParamWithImmutableArg`）。`let` フィールドは付け替えだけでなく中身も不変
    /// （利用者の決定 2026-12-03・embedded_let_plan.md D-1。`__init__` の中でも、最初の代入の後は書き換えられない）。
    ModifyLetField {
        class_name: String,
        field_name: String,
    },
    /// 関数の結果など、変数で受けていない値の書き換え（`ident(ns).append(9)`・`touch(ident(ns))`）で、その値が `let` の値
    /// `source`（かその中身）と同じものでありうる（利用者の決定 2026-12-26・open_bugs.md #104）。変数で受ければ写す。
    WriteToSharedLet {
        /// 書き換え方（文面）
        what: String,
        source: String,
    },
}

impl MutabilityError {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::MutatingMethodOnImmutable { .. } => "MutatingMethodOnImmutable",
            Self::AssignToImmutable { .. } => "AssignToImmutable",
            Self::ImmutablePythonObject { .. } => "ImmutablePythonObject",
            Self::AssignToImmutableField { .. } => "AssignToImmutableField",
            Self::AssignToConst { .. } => "AssignToConst",
            Self::ModifyConst { .. } => "ModifyConst",
            Self::ModifyLetField { .. } => "ModifyLetField",
            Self::WriteToSharedLet { .. } => "WriteToSharedLet",
        }
    }

    /// 詳細メッセージ（ANSI の装飾つき）。
    pub(super) fn detail(&self) -> String {
        match self {
            Self::MutatingMethodOnImmutable { method, root_name } => format!(
                "cannot call {} on {} — it is immutable",
                hl_q(method), hl_q(root_name)
            ),
            Self::AssignToImmutable { name } => format!(
                "cannot assign to immutable variable {}", hl_q(name)
            ),
            Self::ImmutablePythonObject { name, binding } if *binding == "parameter" => format!(
                "parameter {} receives a Python object, so it must be declared {} — Python code can change it \
                 through other references",
                hl_q(name), hl_bt("mut")
            ),
            // 合成した `__init__` の仮引数（`let` のフィールド・open_bugs.md #70）
            Self::ImmutablePythonObject { name, binding } if *binding == "field" => format!(
                "field {} holds a Python object, so it must be declared {} — Python code can change it through other \
                 references",
                hl_q(name), hl_bt("mut")
            ),
            // 暗黙の束縛（D-11・2-10）
            Self::ImmutablePythonObject { name, binding } if *binding == "for" => format!(
                "loop variable {} receives a Python object, so it must be declared {} — Python code can change it \
                 through other references",
                hl_q(name), hl_bt(&format!("for mut {name} in ..."))
            ),
            Self::ImmutablePythonObject { name, binding } if *binding == "except" => format!(
                "{} receives a Python exception (a Python object), so it must be bound with {} — Python code can \
                 change it through other references",
                hl_q(name), hl_bt(&format!("as mut {name}"))
            ),
            // 値テンプレートは `mut` にできない（値が変わっても型は残る）
            Self::ImmutablePythonObject { name, binding } if *binding == "value template" => format!(
                "value template {} cannot be a Python object — Python code can change it, but a type must stay the same",
                hl_q(name)
            ),
            Self::ImmutablePythonObject { name, binding } => format!(
                "{} holds a Python object, which cannot be bound with {} — Python code can change it through other \
                 references; bind it with {}",
                hl_q(name), hl_bt(binding), hl_bt("mut")
            ),
            Self::AssignToImmutableField { field_name, class_name } => format!(
                "cannot assign to immutable field {} of class {}", hl_q(field_name), hl_q(class_name)
            ),
            Self::AssignToConst { owner, member } => format!(
                "cannot assign to const {}",
                hl_q(&format!("{owner}.{member}"))
            ),
            Self::ModifyConst { owner, member } => format!(
                "cannot modify the contents of const {}",
                hl_q(&format!("{owner}.{member}"))
            ),
            Self::ModifyLetField { class_name, field_name } => format!(
                "cannot modify the contents of immutable field {} of class {}", hl_q(field_name), hl_q(class_name)
            ),
            Self::WriteToSharedLet { what, source } => format!(
                "this value may be the same object as the immutable {}, and {what} would change it; bind a copy first ({})",
                hl_q(source), hl_bt("mut x = ...")
            ),
        }
    }
}
