// vm/compiler/slots.rs — **局所変数のスロットの表**（[`SlotTable`]）。
//
// ⚠⚠ **採番はリゾルバと同順・同数**: パラメータ → 本体の直下の宣言 → 入れ子のブロックの宣言 → 不変のキャプチャ。リゾルバが番号を
//   振る宣言は、名前を登録しなくても必ず 1 スロット消費する（[`SlotTable::add_hole`]）。ずれると `LoadLocal` が別の変数か
//   範囲外を読む。

use std::collections::HashMap;

/// 名前 → スロットと、スロットごとの可変性・型注釈。
#[derive(Default)]
pub(super) struct SlotTable {
    /// 名前 → slot（base スコープ: パラメータ + トップレベル let/mut/const、宣言順）。
    /// リゾルバの base slot 採番と同順（パラメータ→宣言）なので `Resolution::Local` と一致する。
    by_name: HashMap<String, u16>,
    /// slot → 可変フラグ（`let x = <mut ソース>` の freeze 判定に使う）。
    mutable: Vec<bool>,
    /// slot → 型注釈（型特化の判定に使う）。
    type_ann: Vec<Option<String>>,
    /// 振ったスロットの数（次の番号）。
    count: u16,
}

impl SlotTable {
    #[inline]
    pub(super) fn get(&self, name: &str) -> Option<u16> {
        self.by_name.get(name).copied()
    }

    #[inline]
    pub(super) fn contains(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// 名前とスロット（順は決まっていない）。
    pub(super) fn iter(&self) -> impl Iterator<Item = (&String, u16)> {
        self.by_name.iter().map(|(name, &slot)| (name, slot))
    }

    pub(super) fn count(&self) -> u16 {
        self.count
    }

    /// スロットの宣言の可変性。temp のスロットは表に無いので `None`。
    pub(super) fn is_mutable(&self, slot: u16) -> Option<bool> {
        self.mutable.get(slot as usize).copied()
    }

    /// 局所 slot のプリミティブ型名（型注釈が int/float のときのみ）。
    pub(super) fn prim(&self, slot: u16) -> Option<&'static str> {
        match self.type_ann.get(slot as usize)?.as_deref()? {
            "int" => Some("int"),
            "float" => Some("float"),
            _ => None,
        }
    }

    /// 名前を付けずに 1 スロット消費する。スロットが溢れたら `None`。
    pub(super) fn add_hole(&mut self, ty: Option<String>, mutable: bool) -> Option<u16> {
        let slot = self.count;
        self.mutable.push(mutable);
        self.type_ann.push(ty);
        self.count = self.count.checked_add(1)?;
        Some(slot)
    }

    /// `name` に新しいスロットを振る（同じ名前があれば、名前は新しい方を指す）。
    pub(super) fn add(&mut self, name: &str, ty: Option<String>, mutable: bool) -> Option<u16> {
        self.by_name.insert(name.to_string(), self.count);
        self.add_hole(ty, mutable)
    }

    /// 宣言 1 つを足す（`_` は何もしない・既出の名前は同じスロット）。
    ///
    /// ⚠ `ty` は `Option<&String>`（#59）。[`crate::decl_names::each_declared_name`] が
    /// この形で型注釈を渡すので、変換を挟まずそのまま流せるようにしてある。
    pub(super) fn declare(&mut self, name: &str, ty: Option<&String>, mutable: bool) -> Option<()> {
        if name == "_" {
            return Some(());
        }
        match self.by_name.get(name) {
            // 同じ名前の 2 つ目の宣言（兄弟のブロックの `let a` と `mut a`）は同じ slot。どれかが `mut` なら可変とみなす
            // （known_bugs.md #58）。⚠ 以前は先の宣言だけを見ていたので、`let a` の後の兄弟のブロックの `mut a` から
            // `let b = a` が写さずに共有し、`a` を書き換えると `b` も変わった。
            Some(&s) => {
                if let Some(m) = self.mutable.get_mut(s as usize) {
                    *m |= mutable;
                }
            }
            None => {
                self.add(name, ty.cloned(), mutable)?;
            }
        }
        Some(())
    }

    /// クロージャの不変キャプチャに slot を採番し、（名前, slot）を返す（#27-d）。
    ///
    /// **必ず最後**に採番する。`Resolution::Local` が付いた本体（＝リゾルバが解決した
    /// トップレベル関数）は「パラメータ → 本体直下の宣言」の順序を前提に番号が焼かれているので、
    /// 途中に差し込むとずれる。末尾に足すぶんには既存の番号を動かさない。
    /// （実際にはクロージャ本体はリゾルバが降りないので全て `Unresolved` だが、
    ///   この不変条件を崩さないでおく方が安全。）
    ///
    /// ⚠ **既に slot がある名前とぶつかったら諦める**。`capture_env` は
    /// 「パラメータでも本体の宣言でもない自由変数」だけを捕まえるので本来ぶつからないが、
    /// ぶつかるということは `collect_declared_names`（キャプチャ側）と `slots`（コンパイラ側）の
    /// 木の歩き方がずれているということ。**黙って上書きすると閉包変数が消える**ので
    /// 計測できる形で落とす。（非同期タスクの本体では、本体が同名を宣言していると宣言より前は捕捉値が見えるので、宣言に
    /// slot を取られると未初期化の slot を読む。同じく諦める。）
    pub(super) fn add_captures(&mut self, names: &[String]) -> Option<Vec<(String, u16)>> {
        // 採番順を安定させる（`captured_env` は HashMap なので反復順が実行ごとに変わる）。
        let mut names: Vec<&String> = names.iter().collect();
        names.sort();
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            if self.contains(name) {
                super::diag::bail("capture-slot-conflict", None);
                return None;
            }
            // 不変キャプチャ（`CapturedVar::Immutable`）だけを載せる
            out.push((name.clone(), self.add(name, None, false)?));
        }
        Some(out)
    }

    /// `name` を `slot` に置き、前に置いていた slot を返す（スロットは増やさない）。
    pub(super) fn place(&mut self, name: &str, slot: u16) -> Option<u16> {
        self.by_name.insert(name.to_string(), slot)
    }

    /// `name` を表から外す（番号は穴のまま残す）。
    pub(super) fn forget(&mut self, name: &str) {
        self.by_name.remove(name);
    }

    /// slot → 変数名の表（デバッガの表示用・V-E）。名前の無い slot は空文字列。
    pub(super) fn local_names(&self) -> Vec<String> {
        let mut out = vec![String::new(); self.count as usize];
        for (name, &slot) in &self.by_name {
            if let Some(entry) = out.get_mut(slot as usize) {
                *entry = name.clone();
            }
        }
        out
    }

    /// 名前ごとの可変性。
    pub(super) fn into_mutability(self) -> HashMap<String, bool> {
        let mutable = self.mutable;
        self.by_name.into_iter().filter_map(|(name, s)| mutable.get(s as usize).map(|&m| (name, m))).collect()
    }
}
