// lexer/chars.rs — ソースの文字の列と、今の読み取り位置（[`Cursor`]）。

/// ソーステキストの各文字インデックスに対応する `(行番号, 列番号)` を事前計算する。
///
/// 字句解析中に位置情報を高速に参照できるよう、解析開始前に全文字を走査して
/// テーブルを構築する。改行文字で行カウンタをインクリメントする。
///
/// # 引数
/// - `chars` — ソーステキストを文字単位に分割した配列
///
/// # 戻り値
/// `chars[i]` に対応する `(line, col)` を格納した `Vec`。
/// 最後の要素は EOF 位置（`chars.len()` 番目）を表す。
fn compute_positions(chars: &[char]) -> Vec<(usize, usize)> {
    let mut positions = Vec::with_capacity(chars.len() + 1);
    let mut line = 1usize;
    let mut col = 1usize;

    // 各文字の位置を記録し、改行で行・列カウンタを更新する
    for &ch in chars {
        positions.push((line, col));
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }

    // EOF 位置を末尾に追加する
    positions.push((line, col));
    positions
}

/// ソースの文字の列と、今の読み取り位置。行の構造（インデント・括弧の深さ）は持たない（[`super::Lexer`] が持つ）。
pub(super) struct Cursor {
    /// ソーステキストを文字単位に展開した配列。
    pub(super) chars: Vec<char>,
    /// 現在の読み取り位置（`chars` のインデックス）。
    pub(super) pos: usize,
    /// 各文字インデックスに対応する `(line, col)` テーブル。
    positions: Vec<(usize, usize)>,
}

impl Cursor {
    pub(super) fn new(source: &str) -> Self {
        let chars: Vec<char> = source.chars().collect();
        let positions = compute_positions(&chars);
        Self { chars, pos: 0, positions }
    }

    /// 現在位置の文字を返す（消費しない）。
    ///
    /// # 戻り値
    /// `Some(char)` または入力終端の場合 `None`
    pub(super) fn ch(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    /// 現在位置の 1 つ先の文字を返す（消費しない）。
    ///
    /// # 戻り値
    /// `Some(char)` または範囲外の場合 `None`
    pub(super) fn ch1(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    /// 現在位置の 2 つ先の文字を返す（消費しない）。
    ///
    /// トリプルクォート終端の判定などで使用する。
    ///
    /// # 戻り値
    /// `Some(char)` または範囲外の場合 `None`
    pub(super) fn ch2(&self) -> Option<char> {
        self.chars.get(self.pos + 2).copied()
    }

    /// 現在位置の文字を返しつつ `pos` を 1 進める。
    ///
    /// # 戻り値
    /// `Some(char)` または入力終端の場合 `None`（`pos` は変化しない）
    pub(super) fn bump(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied();
        if ch.is_some() {
            self.pos += 1;
        }
        ch
    }

    /// 現在位置の文字が `c` なら消費して `true`。
    pub(super) fn eat(&mut self, c: char) -> bool {
        let hit = self.ch() == Some(c);
        if hit {
            self.pos += 1;
        }
        hit
    }

    /// `chars` のインデックスに対応する 1 始まりの (行, 列)（不正なエスケープのエラーの文面が使う・open_bugs.md の #26）。
    pub(super) fn line_col(&self, char_pos: usize) -> (usize, usize) {
        self.positions.get(char_pos).copied().unwrap_or((1, 1))
    }
}
