// llvm_codegen/num.rs — 静的な型が `int` / `float` と分かる値を、ボックスに入れずに計算する（speed_plan.md 2-10）。
//
// 生成コードの値は「ネイティブの数（`Ty::Int` / `Ty::Float`）」か「ハンドル（`Ty::Handle`・アリーナのスロット）」で、以前は
// `xs[i]`（`list[float]`）・関数の値の呼び出し・`for` の変数などがハンドルのまま流れ、`acc += xs[i]` のために `acc` をボックスに
// 入れて `ar_binop` を呼び、結果を `ar_to_float` で取り出していた（1 操作 20〜65%）。
//
// ここの規則:
// - 型の根拠は型検査の注釈（`AstAnnotations`）。ただし**実行時の値がその型だと言える出どころだけ**を使う（[`GenCtx::sound_num`]）。
//   注釈は最適化のヒントで、組み込み関数の中には宣言の型と違う値を返すものがある（`2 ** -1` は `int` と推論されて `0.5`・
//   known_bugs.md #44）。出どころを絞らないと、今まで動いていた式がエラーになる
// - 取り出すとき（`CB_EXPECT_NUM` / `CB_SUBSCRIPT_NUM` / `CB_ITER_BEGIN_NUM`）に実行時の型を確かめ、違えば `TypeError`
//   （黙って変換しない・7-5 の利用者の決定 2026-11-17 と同じ）。違いうるのは `mustbe list[float]`（要素を確かめない・警告が出る）
//   のように静的な型が外れている値だけで、そのとき VM は実際の型のまま続ける
// - ハンドルのまま使う側（引数・`print`・リストへの追加）のためには何もしない。取り出すのは数として使う所だけ

use super::*;
use crate::arc_format as code;
use crate::ast::{BinOp, CallArg, ConstLit, Expr, MatchPattern, Stmt};
use crate::type_check::InferredType;

/// `match` の対象（[`GenCtx::begin_match`]）。数と分かっているなら生の値、ほかはハンドルの領域。
pub(super) struct MatchSubject {
    num: Option<(String, Ty)>,
    handle_al: Option<String>,
    /// 対象が、クラスの静的に決まる仮引数ならそのクラス（`is T` のアームを畳む・[`GenCtx::static_is_type`]）。
    class: Option<String>,
    /// 対象の文字列の中身（ポインタ・長さ）: アームが全部文字列のリテラルか `_` のとき（3-24 の ⅹⅹⅰ・`text_cmp.rs`）
    text: Option<(String, String)>,
}

/// 注釈の型が数なら、その型区分。
pub(super) fn num_ty(t: &InferredType) -> Option<Ty> {
    match t {
        InferredType::Int => Some(Ty::Int),
        InferredType::Float => Some(Ty::Float),
        _ => None,
    }
}

/// 宣言の注釈（`let x: T = ..`）が、数の型 `t` の値を数のまま持つことを妨げないか（注釈なし・同じ型）。
/// 共用体や `Any` の注釈の変数は後で数でない値を持ちうるので、今までどおりハンドルで持つ。
fn decl_allows(ann: &Option<String>, t: Ty) -> bool {
    match ann.as_deref().map(str::trim) {
        None => true,
        Some("int") => t == Ty::Int,
        Some("float") => t == Ty::Float,
        Some(_) => false,
    }
}

/// `mut x: T = <数>` の変数を数の領域にしてよい注釈か（注釈なし・`int` / `float`・C ABI の数の型）。共用体・`Any` などの
/// 変数は後で数でない値（`None` など）を代入されうる。
/// ⚠ 以前は初期値が数なら注釈を見ずに数の領域にしていて、`mut y: Union[float, None] = 1.0` の後の `y = None` が
///   `TypeError` になっていた（VM は通る）。
pub(super) fn decl_keeps_native(ann: &Option<String>) -> bool {
    match ann.as_deref().map(str::trim) {
        None | Some("int" | "float" | "bool") => true,
        Some(a) => crate::ast::c_abi_base_type(a).is_some(),
    }
}

/// 種類の番号（コールバックへ渡す・0 = `int`・1 = `float`）。
pub(super) fn kind_of(t: Ty) -> i32 {
    i32::from(t == Ty::Float)
}

/// 数どうしの演算 `op` を `specialize_binop` がネイティブの命令に落とせるか（型区分は `a` と `b`）。
/// `**` は型区分だけでは結果の型が決まらない（`int ** int` は指数の符号で変わる）・`in` などは数の演算ではないので従来の経路。
fn lowers_natively(op: &BinOp, a: Ty, b: Ty) -> bool {
    use BinOp::*;
    match op {
        Add | Sub | Mul | Div | FloorDiv | Mod | Eq | NotEq | Lt | LtEq | Gt | GtEq => true,
        BitAnd | BitOr | BitXor | LShift | RShift => a == Ty::Int && b == Ty::Int,
        _ => false,
    }
}

/// 文の配列が必ず `block_return`（か `return` / `raise`）で終わるか。終わらない経路があると、式の値は `None` になる
/// （静的なエラーではない）ので、結果を数の領域に持てない。
fn always_yields(body: &[Stmt]) -> bool {
    match body.last() {
        Some(Stmt::BlockReturn(..) | Stmt::Return(..) | Stmt::Raise { .. }) => true,
        Some(Stmt::Block(b)) => always_yields(b),
        Some(Stmt::If { branches, else_body, .. }) => {
            branches.iter().all(|(_, b)| always_yields(b)) && else_body.as_ref().is_some_and(|b| always_yields(b))
        }
        Some(Stmt::Match { arms, .. }) => {
            arms.iter().all(|a| always_yields(&a.body))
                && arms.last().is_some_and(|a| matches!(&a.pattern, MatchPattern::Case(e) if ident_name(e) == Some("_")))
        }
        _ => false,
    }
}

impl<'a> GenCtx<'a> {
    /// 型検査が式に付けた静的な型。
    pub(super) fn static_type(&self, e: &Expr) -> Option<&InferredType> {
        let nid = annotatable_node_id(e).filter(|n| *n != 0)?;
        self.annotations.resolved_type(nid)
    }

    /// 式の値の型: 型検査の型。型検査が型を付けない組み込みのメソッドの結果（`s.upper()` / `xs.pop()` など）と文字列のリテラル・
    /// 文字列を作る組み込みの呼び出しは、ここで補う（speed_plan.md 2-4）。
    pub(super) fn value_ty(&self, e: &Expr) -> Option<InferredType> {
        use InferredType as T;
        if let Some(t) = self.static_type(e) {
            if !matches!(t, T::Unresolved | T::Any) {
                return Some(t.clone());
            }
        }
        let list_of_str = || T::ListOf(Box::new(T::Str));
        match e {
            Expr::Str(_) => Some(T::Str),
            Expr::Call { func, args, .. } => match func.as_ref() {
                Expr::Attr { object, attr, .. } => match (self.value_ty(object)?, attr.as_str()) {
                    (
                        T::Str,
                        "upper" | "lower" | "strip" | "lstrip" | "rstrip" | "replace" | "join" | "title" | "capitalize" | "swapcase"
                        | "removeprefix" | "removesuffix" | "ljust" | "rjust" | "center" | "zfill",
                    ) => Some(T::Str),
                    (T::Str, "split" | "rsplit" | "splitlines") => Some(list_of_str()),
                    (T::Str, "startswith" | "endswith") => Some(T::Bool),
                    (T::Str, "find" | "rfind" | "index" | "rindex" | "count") => Some(T::Int),
                    (T::ListOf(t), "pop") if args.is_empty() => Some(*t),
                    _ => None,
                },
                f if args.len() == 1 && ["str", "repr", "chr"].iter().any(|n| self.plain_builtin(f, n)) => Some(T::Str),
                f if self.plain_builtin(f, "format") => Some(T::Str),
                _ => None,
            },
            Expr::BinOp { op: BinOp::Add, left, right, .. } => {
                let both = self.value_ty(left)? == T::Str && self.value_ty(right)? == T::Str;
                both.then_some(T::Str)
            }
            _ => None,
        }
    }

    /// 式の実行時の値が必ず `int` / `float` と言える出どころなら、その型区分（モジュールの doc）。
    pub(super) fn sound_num(&self, e: &Expr) -> Option<Ty> {
        match e {
            Expr::Subscript { .. } | Expr::Call { .. } => {
                let t = num_ty(&self.value_ty(e)?)?;
                self.sound_source(e).then_some(t)
            }
            e => self.sound_locals.get(ident_name(e)?).copied(),
        }
    }

    /// 式（添字・呼び出し）の実行時の値が、静的な型どおりと言える出どころか。
    fn sound_source(&self, e: &Expr) -> bool {
        match e {
            // 要素の型を持つコンテナの添字。CPython のオブジェクト（`py_list` など）は読むたびに照合・変換する決まりなので対象外
            Expr::Subscript { object, node_id, .. } => {
                if self.annotations.py_read(*node_id).is_some() {
                    return false;
                }
                match self.static_type(object) {
                    Some(
                        InferredType::ListOf(_)
                        | InferredType::FixedListOf(_)
                        | InferredType::ListLikeOf(_)
                        | InferredType::DictOf(..)
                        | InferredType::Tuple(_)
                        | InferredType::Str
                        | InferredType::Bytes,
                    ) => true,
                    Some(InferredType::NamedInstance(n)) => self.annotations.is_arrow_class(n),
                    _ => false,
                }
            }
            Expr::Call { func, args, .. } => match func.as_ref() {
                // 書き直した形（`forms.rs`）: 結果が必ず静的な型どおりの数のもの（`mustbe` は数を求めた型に変えて返す・open_bugs.md #138）。
                // ⚠ `x => int` は利用者の `__cast__` の値をそのまま返すので、数と言えない
                f if forms::site_index(f).is_some() => forms::site_index(f).is_some_and(|k| match self.forms[k].code {
                    code::FORM_UINT_TO_INT | code::FORM_MUSTBE => true,
                    _ => false,
                }),
                // import したモジュールの関数（`extern_fns.rs`）: このモジュールの関数と同じく、宣言した型の値を返す
                f if extern_fns::row_index(f).is_some() => extern_fns::row_index(f).is_some_and(|k| self.externs[k].returns_num()),
                // 組み込みの型・関数の呼び出し（同名の束縛が無いとき）
                f if matches!(ident_name(f), Some("int" | "float" | "str" | "repr" | "chr" | "len" | "ord" | "format")) => {
                    let name = ident_name(f).unwrap_or_default();
                    self.plain_builtin(f, name) && (args.len() == 1 || name == "format")
                }
                // 関数の値（`function[..]->float` の変数・仮引数）と、このモジュールの関数
                f @ Expr::Ident { name, .. } => {
                    let is_fn_value = matches!(self.static_type(f), Some(InferredType::Function { .. }));
                    is_fn_value && (self.is_local(name) || self.fn_sigs.contains_key(name))
                }
                // Arrow のクラス・trait のメソッド、組み込みのコンテナ・文字列のメソッド（外部言語のレシーバは対象外）
                Expr::Attr { object, .. } => self.builtin_receiver(object) || self.arrow_receiver(object),
                _ => false,
            },
            _ => false,
        }
    }

    /// レシーバが組み込みのコンテナ・文字列か（メソッドはインタープリタが実行し、結果を新しいスロットに積んで返す）。
    pub(super) fn builtin_receiver(&self, object: &Expr) -> bool {
        matches!(
            self.value_ty(object),
            Some(InferredType::ListOf(_) | InferredType::DictOf(..) | InferredType::SetOf(_) | InferredType::Str | InferredType::Bytes)
        )
    }

    /// レシーバが Arrow のクラス・trait のインスタンスか。
    fn arrow_receiver(&self, object: &Expr) -> bool {
        match self.static_type(object) {
            Some(InferredType::NamedInstance(n)) => self.annotations.is_arrow_class(n),
            _ => ident_name(object) == Some("self") && self.current_class.is_some(),
        }
    }

    /// 式の値が必ず複製もフリーズも要らない値（文字列・真偽値・`None`・バイト列・数）か（speed_plan.md 2-1）。束縛の
    /// コールバック（`CB_BIND_VALUE`: 写しても同じ値・フリーズは何もしない）を呼ばずに、ハンドルをそのまま持ってよい。
    pub(super) fn sound_plain(&self, e: &Expr) -> bool {
        let is_plain = |t: &InferredType| {
            matches!(t, InferredType::Str | InferredType::Bool | InferredType::Bytes | InferredType::None | InferredType::Int | InferredType::Float)
        };
        match e {
            Expr::Str(_) | Expr::Bool(_) | Expr::None | Expr::Int(_) | Expr::Float(_) => true,
            // 連結・繰り返し・書式。結果が `str` の演算は、組み込みか、`str` を返すと宣言した演算子のメソッド
            Expr::BinOp { .. } => matches!(self.value_ty(e), Some(InferredType::Str)),
            Expr::Subscript { .. } | Expr::Call { .. } => self.value_ty(e).as_ref().is_some_and(is_plain) && self.sound_source(e),
            Expr::Attr { object, .. } => self.static_type(e).is_some_and(is_plain) && self.arrow_receiver(object),
            e => ident_name(e).is_some_and(|n| self.is_local(n)) && matches!(self.static_type(e), Some(InferredType::Str)),
        }
    }

    /// 反復の要素が必ず `int` / `float` と言える反復対象なら、その型区分（`for` の変数・[`Self::sound_num`]）。
    pub(super) fn sound_iter_num(&self, iter: &Expr) -> Option<Ty> {
        let nid = annotatable_node_id(iter).filter(|n| *n != 0)?;
        if self.annotations.py_iter(nid).is_some() {
            return None;
        }
        match self.static_type(iter)? {
            InferredType::ListOf(t)
            | InferredType::FixedListOf(t)
            | InferredType::ListLikeOf(t)
            | InferredType::SetOf(t)
            | InferredType::FrozenSetOf(t)
            | InferredType::IteratorOf(t)
            | InferredType::DictOf(t, _) => num_ty(t),
            _ => None,
        }
    }

    /// 反復対象が `list[int]` / `list[float]` なら要素の型区分（数の配列をまとめて読む `for`・[`Self::emit_num_for_begin`]）。
    pub(super) fn num_list_iter(&self, iter: &Expr) -> Option<Ty> {
        if self.typed_mode || self.blk_mode {
            return None;
        }
        match self.static_type(iter)? {
            InferredType::ListOf(t) => num_ty(t),
            _ => None,
        }
    }

    /// 生成した式の値がハンドルで、数と言える出どころなら覚える（[`Self::unbox_num`] が使う）。
    pub(super) fn note_known_num(&mut self, e: &Expr, v: &str, vt: Ty) {
        if vt != Ty::Handle || self.typed_mode || self.blk_mode || !v.starts_with('%') {
            return;
        }
        if let Some(t) = self.sound_num(e) {
            self.known_num.insert(v.to_string(), t);
        }
    }

    /// 値を数として使えるなら、その型区分（ネイティブの数か、数と言えるハンドル）。
    fn usable_num(&self, v: &str, vt: Ty) -> Option<Ty> {
        match vt {
            Ty::Int | Ty::Float => Some(vt),
            Ty::Handle => self.known_num.get(v).copied(),
            Ty::Bool => None,
        }
    }

    /// 数と言えるハンドルを取り出す（実行時の型が違えば `TypeError`）。ネイティブの値はそのまま。
    pub(super) fn unbox_num(&mut self, v: &str, vt: Ty) -> (String, Ty) {
        if vt != Ty::Handle {
            return (v.to_string(), vt);
        }
        let Some(t) = self.known_num.get(v).copied() else {
            return (v.to_string(), vt);
        };
        let bits = self.call_cb(CB_EXPECT_NUM, &[format!("i64 {v}"), format!("i32 {}", kind_of(t))]);
        self.num_from_bits(&bits, t)
    }

    /// `i64` で受けた数（`float` はビットのまま）を、その型区分の値にする。
    pub(super) fn num_from_bits(&mut self, bits: &str, t: Ty) -> (String, Ty) {
        if t != Ty::Float {
            return (bits.to_string(), t);
        }
        let f = self.fresh_reg();
        self.ec(&format!("{f} = bitcast i64 {bits} to double"));
        (f, Ty::Float)
    }

    /// 二項演算の被演算子の少なくとも片方がハンドルのとき: 両方とも数として使え、演算をネイティブに落とせるなら取り出す。
    /// 落とせなければ `None`（何も出していない・今までの汎用の演算）。
    pub(super) fn unbox_operands(&mut self, op: &BinOp, l: &str, lt: Ty, r: &str, rt: Ty) -> Option<[(String, Ty); 2]> {
        if self.typed_mode || self.blk_mode {
            return None;
        }
        let (a, b) = (self.usable_num(l, lt)?, self.usable_num(r, rt)?);
        if !lowers_natively(op, a, b) {
            return None;
        }
        let l = self.unbox_num(l, lt);
        let r = self.unbox_num(r, rt);
        Some([l, r])
    }

    /// 宣言（`let` / `mut` / `const`）の値: 数と言えるハンドルなら取り出し、変数を数の領域にする（束縛のコールバックと、
    /// 反復の終わりに残す値が無くなる）。注釈が数の型でなければそのまま。
    pub(super) fn unbox_decl(&mut self, v: String, vt: Ty, ann: &Option<String>) -> (String, Ty) {
        match self.usable_num(&v, vt) {
            Some(t) if vt == Ty::Handle && decl_allows(ann, t) => self.unbox_num(&v, vt),
            _ => (v, vt),
        }
    }

    /// `obj[index]` の要素が数と言えるなら、ボックスを作らずに 1 回のコールバックで読む（`CB_SUBSCRIPT_NUM`）。
    /// 範囲外・キーなしなどのエラーは今までの添字（`eval_subscript`）と同じ。
    pub(super) fn emit_subscript_num(&mut self, e: &Expr) -> Option<(String, Ty)> {
        if self.typed_mode || self.blk_mode {
            return None;
        }
        let Expr::Subscript { object, index, .. } = e else { return None };
        let t = self.sound_num(e)?;
        let (obj, ot) = self.gen_expr(object);
        // 定数の文字列のキーは、文字列を作らずに渡す（2-15）
        if let Expr::Str(s) = &**index {
            let h = self.to_handle(&obj, ot);
            let lit = |me: &mut Self| {
                let ptr = me.str_const(s.as_bytes());
                me.call_cb(CB_SUBSCRIPT_LIT_NUM, &[
                    format!("i64 {h}"), ptr, format!("i32 {}", s.len()), format!("i32 {}", kind_of(t)),
                ])
            };
            // ブロックのポインタを持つ `dict`（3-3 の ⅳ）
            if let Some(raw) = self.dict_addrs_any().then(|| self.raw_key(index, None)).flatten() {
                if let Some(r) = self.gen_dict_get_num(object, &raw, t, lit) {
                    return Some(r);
                }
            }
            let ptr = self.str_const(s.as_bytes());
            let bits = self.call_cb(CB_SUBSCRIPT_LIT_NUM, &[
                format!("i64 {h}"), ptr, format!("i32 {}", s.len()), format!("i32 {}", kind_of(t)),
            ]);
            return Some(self.num_from_bits(&bits, t));
        }
        let (idx, it) = self.gen_expr(index);
        let h = self.to_handle(&obj, ot);
        // ブロックのポインタを持つ `dict` の整数のキー（3-3 の ⅳ）
        if it == Ty::Int && self.dict_addrs_any() {
            let raw = ["i32 0".to_string(), format!("i64 {idx}"), "i64 0".to_string()];
            let (h2, idx2) = (h.clone(), idx.clone());
            let slow = move |me: &mut Self| {
                me.call_cb(CB_SUBSCRIPT_NUM, &[
                    format!("i64 {h2}"), format!("i64 {idx2}"), "i32 0".to_string(), format!("i32 {}", kind_of(t)),
                ])
            };
            if let Some(r) = self.gen_dict_get_num(object, &raw, t, slow) {
                return Some(r);
            }
        }
        let (key, key_kind) = match it {
            Ty::Int => (idx, 0),
            _ => (self.to_handle(&idx, it), 1),
        };
        let bits = self.call_cb(CB_SUBSCRIPT_NUM, &[
            format!("i64 {h}"), format!("i64 {key}"), format!("i32 {key_kind}"), format!("i32 {}", kind_of(t)),
        ]);
        Some(self.num_from_bits(&bits, t))
    }

    /// ボックスを作らずに渡せるキー（`CB_SUBSCRIPT_KEY` / `CB_CONTAINS_KEY` の 3 引数）: 定数の文字列と、生の整数の式。評価の順を
    /// 変えないよう、容器より先・後のどちらでも同じ値になる形（定数の文字列）か、もう評価した整数 `v` だけ。
    pub(super) fn raw_key(&mut self, e: &Expr, v: Option<(&str, Ty)>) -> Option<[String; 3]> {
        match (e, v) {
            (Expr::Str(s), _) => {
                let ptr = self.str_const(s.as_bytes());
                let reg = self.fresh_reg();
                self.ec(&format!("{reg} = ptrtoint {ptr} to i64"));
                Some(["i32 2".to_string(), format!("i64 {reg}"), format!("i64 {}", s.len())])
            }
            (_, Some((v, Ty::Int))) => Some(["i32 0".to_string(), format!("i64 {v}"), "i64 0".to_string()]),
            _ => None,
        }
    }

    /// `if` / `block` / `match` 式の結果の領域の型区分: `->int` / `->float` で、どの経路も必ず `block_return` で終わるなら数。
    pub(super) fn block_result_ty(&self, return_type: Option<&str>, bodies: &[&[Stmt]], complete: bool) -> Ty {
        let t = match return_type.map(str::trim) {
            Some("int") => Ty::Int,
            Some("float") => Ty::Float,
            _ => return Ty::Handle,
        };
        if complete && bodies.iter().all(|b| always_yields(b)) {
            t
        } else {
            Ty::Handle
        }
    }

    /// 結果の領域を作る（`None` のハンドルか 0 で始める）。
    pub(super) fn alloca_block_result(&mut self, name: &str, ty: Ty) {
        self.ea(&format!("{name} = alloca {}, align 8", llvm_ty(ty)));
        let zero = if ty == Ty::Float { "0.0" } else { "0" };
        self.ec(&format!("store {} {zero}, ptr {name}", llvm_ty(ty)));
    }

    /// `block_return` の値を結果の領域へ書く。
    pub(super) fn store_block_result(&mut self, result_al: &str, ty: Ty, v: &str, vt: Ty) {
        let (v, vt) = if ty == Ty::Handle { (v.to_string(), vt) } else { self.unbox_num(v, vt) };
        let stored = match ty {
            Ty::Int => self.to_i64(&v, vt),
            Ty::Float => self.to_f64(&v, vt),
            _ => self.to_handle(&v, vt),
        };
        self.ec(&format!("store {} {stored}, ptr {result_al}", llvm_ty(ty)));
    }

    /// `match` の対象を評価する。数と言えるなら生の値のまま比べる（[`Self::emit_match_arm`]）。
    pub(super) fn begin_match(&mut self, subject: &Expr, arms: &[crate::ast::MatchArm]) -> MatchSubject {
        // 文字列のリテラルのアームだけ（3-24 の ⅹⅹⅰ・`text_cmp.rs`）: 対象の中身を 1 回読み、アームごとに中身で比べる
        if let Some(text) = self.match_text_subject(subject, arms) {
            return MatchSubject { num: None, handle_al: None, class: None, text: Some(text) };
        }
        let class = self.static_param_class(subject);
        let (v, vt) = self.gen_expr(subject);
        if self.usable_num(&v, vt).is_some() && !self.typed_mode {
            return MatchSubject { num: Some(self.unbox_num(&v, vt)), handle_al: None, class, text: None };
        }
        let h = self.to_handle(&v, vt);
        let al = format!("%_subj{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{al} = alloca i64, align 8"));
        self.ec(&format!("store i64 {h}, ptr {al}"));
        MatchSubject { num: None, handle_al: Some(al), class, text: None }
    }

    /// `match` の対象のハンドル。
    fn match_handle(&mut self, s: &MatchSubject) -> String {
        match (&s.num, &s.handle_al) {
            (Some((v, t)), _) => {
                let (v, t) = (v.clone(), *t);
                self.to_handle(&v, t)
            }
            (None, Some(al)) => {
                let r = self.fresh_reg();
                self.ec(&format!("{r} = load i64, ptr {al}"));
                r
            }
            (None, None) => unreachable!("begin_match sets one of them"),
        }
    }

    /// `match` のアームの条件を出し、合えば `body_blk`、合わなければ `next_blk` へ飛ぶ（文と式の `match` が共有）。
    pub(super) fn emit_match_arm(&mut self, s: &MatchSubject, pattern: &MatchPattern, body_blk: &str, next_blk: &str) {
        match pattern {
            MatchPattern::Case(e) if ident_name(e) == Some("_") => self.br(body_blk),
            MatchPattern::Case(Expr::Str(lit)) if s.text.is_some() => {
                let (p, l) = s.text.clone().expect("checked");
                let lp = self.str_const(lit.as_bytes());
                let eq = self.fresh_reg();
                self.ec(&format!("{eq} = call i1 @_ar_bytes_eq(ptr {p}, i64 {l}, {lp}, i64 {})", lit.len()));
                self.br_cond(&eq, body_blk, next_blk);
            }
            MatchPattern::Case(pat) => {
                if let Some((sv, st)) = &s.num {
                    let (sv, st) = (sv.clone(), *st);
                    let (pv, pt) = self.gen_expr(pat);
                    // 数どうしはネイティブの `==`（汎用の演算と同じ昇格）。ほかの型のアームはボックスに入れて今までの比較
                    let (cv, ct) = self.specialize_binop(&BinOp::Eq, &sv, st, &pv, pt);
                    let cond = self.to_cond(&cv, ct);
                    self.br_cond(&cond, body_blk, next_blk);
                    return;
                }
                let h = self.match_handle(s);
                if let Some(cond) = self.emit_handle_enum_eq(&h, pat) {
                    self.br_cond(&cond, body_blk, next_blk);
                    return;
                }
                let (pv, pt) = self.gen_expr(pat);
                let ph = self.to_handle(&pv, pt);
                let cond = self.emit_cond_binop(&BinOp::Eq, &h, &ph);
                self.br_cond(&cond, body_blk, next_blk);
            }
            MatchPattern::IsType(type_name) => {
                // 答えが静的に決まるなら比べない（3-4 の ⅲ）
                if let Some(b) = s.class.as_deref().and_then(|c| self.is_type_of_class(c, type_name)) {
                    let (then_lbl, else_lbl) = (body_blk.to_string(), next_blk.to_string());
                    self.br_cond(if b { "true" } else { "false" }, &then_lbl, &else_lbl);
                    return;
                }
                let h = self.match_handle(s);
                let cond = self.emit_is_type(&h, type_name);
                self.br_cond(&cond, body_blk, next_blk);
            }
        }
    }

    /// 演算 `expr`（`left op right`）の結果が必ず真偽値と言えるか（speed_plan.md 2-11）: 比較・`in` で、両辺が組み込みの値。`===` は常に。
    /// ⚠ 型検査は `==` を常に `bool` と推論するが、クラスの `__eq__` が `bool` でない値を返せばその値になる（numpy の配列の `==`
    ///   は配列）。値として使う所では従来の経路にし、条件の中（[`Self::gen_cond`]）でだけ真偽に畳む。
    pub(super) fn bool_result_is_sound(&self, expr: &Expr, op: &BinOp, left: &Expr, right: &Expr) -> bool {
        use BinOp::*;
        if self.typed_mode || self.blk_mode || !matches!(self.static_type(expr), Some(InferredType::Bool)) {
            return false;
        }
        match op {
            RefEq => true,
            Eq | NotEq | Lt | LtEq | Gt | GtEq => self.plain_operand(left) && self.plain_operand(right),
            // 右辺が組み込みのコンテナ・文字列（クラスの `__contains__` の戻り値は従来の経路で受ける）
            In | NotIn => {
                self.builtin_receiver(right) || matches!(right, Expr::Str(_) | Expr::List(..) | Expr::Dict(..) | Expr::Tuple(_))
            }
            _ => false,
        }
    }

    /// 値が組み込みの型と言える式か（[`Self::bool_result_is_sound`]）。
    fn plain_operand(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::None | Expr::Str(_) | Expr::List(..) | Expr::Dict(..) => true,
            e => matches!(
                self.static_type(e),
                Some(
                    InferredType::Int
                        | InferredType::Float
                        | InferredType::Bool
                        | InferredType::Str
                        | InferredType::Bytes
                        | InferredType::None
                        | InferredType::ListOf(_)
                        | InferredType::DictOf(..)
                        | InferredType::SetOf(_)
                        | InferredType::Tuple(_)
                )
            ),
        }
    }

    /// 条件（`if` / `while` / `elif` / `not` の中）として式を評価して `i1` を得る。比較・`in`・`===` は、真偽だけが要るので
    /// 両辺の型によらずボックスを作らない（クラスの `__eq__` が真偽値でない値を返しても、今までと同じ真偽の規則で判定する）。
    pub(super) fn gen_cond(&mut self, e: &Expr) -> String {
        use BinOp::*;
        match e {
            Expr::BinOp { op: op @ (Eq | NotEq | Lt | LtEq | Gt | GtEq | In | NotIn | RefEq), left, right, .. }
                if !self.typed_mode && !self.blk_mode =>
            {
                // ポインタで持つ `dict` / `set` の `k in d`（3-27 の ⅴ・`owned_dicts.rs`）
                if let Some(c) = self.gen_owned_dict_in(op, left, right) {
                    return c;
                }
                // 文字列の中身とリテラルの比べ（3-13 の ⅳ・`str_views.rs`）
                if let Some((c, _)) = self.gen_text_eq_lit(op, left, right) {
                    return c;
                }
                // 文字列どうしの比べ・`in`（3-24 の ⅹⅹ・`text_cmp.rs`）
                if let Some(c) = self.gen_text_binop(op, left, right) {
                    return c;
                }
                // クラスの演算子のメソッド（2-16）
                if let Some((v, vt)) = self.emit_operator_call(op, left, right, None) {
                    return match vt {
                        Ty::Handle => self.emit_bool_handle_cond(&v),
                        vt => self.to_cond(&v, vt),
                    };
                }
                if let Some(c) = self.emit_enum_eq(op, left, right, false) {
                    return c;
                }
                // `"name" in d`: 左辺の文字列を作らない（2-15）
                if let (In | NotIn, Expr::Str(_)) = (op, &**left) {
                    let (r, rt) = self.gen_expr(right);
                    let rh = self.to_handle(&r, rt);
                    let key = self.raw_key(left, None).expect("a literal string");
                    // ブロックのポインタを持つ `dict`（3-3 の ⅳ・外れたら今までの `CB_CONTAINS_KEY`）
                    let (rh2, key2) = (rh.clone(), key.clone());
                    if let Some(c) = self.gen_dict_contains(op, right, &key, move |s| s.emit_contains_key(op, &rh2, key2)) {
                        return c;
                    }
                    return self.emit_contains_key(op, &rh, key);
                }
                let (l, lt) = self.gen_expr(left);
                let (r, rt) = self.gen_expr(right);
                if let (In | NotIn, Ty::Int, Ty::Handle) = (op, lt, rt) {
                    let key = self.raw_key(left, Some((&l, lt))).expect("an integer");
                    let (r2, key2) = (r.clone(), key.clone());
                    if let Some(c) = self.gen_dict_contains(op, right, &key, move |s| s.emit_contains_key(op, &r2, key2)) {
                        return c;
                    }
                    return self.emit_contains_key(op, &r, key);
                }
                if lt != Ty::Handle && rt != Ty::Handle {
                    let (v, vt) = self.specialize_binop(op, &l, lt, &r, rt);
                    return self.to_cond(&v, vt);
                }
                if let Some([(l, lt), (r, rt)]) = self.unbox_operands(op, &l, lt, &r, rt) {
                    let (v, vt) = self.specialize_binop(op, &l, lt, &r, rt);
                    return self.to_cond(&v, vt);
                }
                let lh = self.to_handle(&l, lt);
                let rh = self.to_handle(&r, rt);
                self.emit_cond_binop(op, &lh, &rh)
            }
            Expr::UnaryOp { op: crate::ast::UnaryOp::Not, operand } => {
                let c = self.gen_cond(operand);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = xor i1 {c}, true"));
                r
            }
            e => {
                let is_bool = matches!(self.static_type(e), Some(InferredType::Bool));
                let (v, vt) = self.gen_expr(e);
                if vt == Ty::Handle && is_bool && !self.typed_mode && !self.blk_mode {
                    return self.emit_bool_handle_cond(&v);
                }
                self.to_cond(&v, vt)
            }
        }
    }

    /// 静的な型が `bool` のハンドルの真偽。`True` / `False` は決まったハンドル（1 / 2）なので、コールバックを呼ばずに見分ける。
    /// ほかのハンドル（静的な型が外れている値）は今までどおり `CB_IS_TRUTHY`。
    pub(super) fn emit_bool_handle_cond(&mut self, h: &str) -> String {
        let slot = format!("%_boolc{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca i1, align 1"));
        let (is_t, is_f, known) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{is_t} = icmp eq i64 {h}, 1"));
        self.ec(&format!("{is_f} = icmp eq i64 {h}, 2"));
        self.ec(&format!("{known} = or i1 {is_t}, {is_f}"));
        self.ec(&format!("store i1 {is_t}, ptr {slot}"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&known, &b_done, &b_slow);
        self.start_block(&b_slow);
        let c = self.to_cond(h, Ty::Handle);
        self.ec(&format!("store i1 {c}, ptr {slot}"));
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i1, ptr {slot}"));
        r
    }

    /// 比較・`in` などを評価して `i1` を得る（`CB_COND_BINOP`）。
    pub(super) fn emit_cond_binop(&mut self, op: &BinOp, lh: &str, rh: &str) -> String {
        let code = binop_code(op);
        let r = self.call_cb(CB_COND_BINOP, &[format!("i32 {code}"), format!("i64 {lh}"), format!("i64 {rh}")]);
        let c = self.fresh_reg();
        self.ec(&format!("{c} = icmp ne i32 {r}, 0"));
        c
    }

    /// `キー in 容器` / `not in` を評価して `i1` を得る（`CB_CONTAINS_KEY`・キーは [`Self::raw_key`]）。
    pub(super) fn emit_contains_key(&mut self, op: &BinOp, hay: &str, key: [String; 3]) -> String {
        let [kind, a, b] = key;
        let r = self.call_cb(CB_CONTAINS_KEY, &[format!("i64 {hay}"), kind, a, b]);
        let c = self.fresh_reg();
        let cmp = if matches!(op, BinOp::NotIn) { "eq" } else { "ne" };
        self.ec(&format!("{c} = icmp {cmp} i32 {r}, 0"));
        c
    }

    /// 仮引数の注釈と [`Self::static_param_class`] が見る表（`param_classes`・`param_scalars`）を、関数 `params` の入口で作る。
    pub(super) fn set_param_types(&mut self, params: &[crate::ast::Param]) {
        self.param_classes.clear();
        self.param_scalars.clear();
        for p in params {
            let Some(ann) = &p.type_ann else { continue };
            if self.class_fields.contains_key(ann.as_str()) {
                self.param_classes.insert(p.name.clone(), ann.clone());
            }
            match ann.trim() {
                "int" => drop(self.param_scalars.insert(p.name.clone(), "int")),
                "float" => drop(self.param_scalars.insert(p.name.clone(), "float")),
                _ => {}
            }
        }
    }

    /// 仮引数 `e` の型が静的に決まるなら、その型の名前（object_memory_plan.md 3-4 の ⅲ・ⅴ）: 注釈がこのモジュールのクラスの仮引数
    /// （`param_classes`・trait の仮引数を具体化した変種の仮引数を含む）はそのクラス、注釈が `int` / `float` の仮引数（Union の仮引数を
    /// 具体化した変種を含む）はその型。クラスは trait しか継承できず、`let` 仮引数へ入れる `new_type` の値は基の型の値に直してある（D-17）
    /// ので、実行時の値はちょうどそのクラスのインスタンス。数の仮引数は `int` と `float` を混ぜない（型検査が通さない）。
    pub(super) fn static_param_class(&self, e: &Expr) -> Option<String> {
        let name = ident_name(e)?;
        if let Some(t) = self.param_scalars.get(name) {
            return Some(t.to_string());
        }
        self.param_classes.get(name).filter(|c| self.dispatch.is_module_class(c)).cloned()
    }

    /// クラス `class` のインスタンスに `x is type_name` を問うた答えが、名前だけで決まるなら（3-4 の ⅲ）: `type_name` がこのモジュールの
    /// クラスなら同じクラスか、このモジュールの trait ならクラスがそれを継承するか。ほか（組み込みの型・protocol・ほかのモジュールの型・
    /// ローカルの名前）は `None`（実行時に確かめる）。
    ///
    /// 例: `class Square(Shape)` の `is_type_of_class("Square", "Shape")` は `Some(true)`、`("Square", "Circle")` は `Some(false)`
    pub(super) fn is_type_of_class(&self, class: &str, type_name: &str) -> Option<bool> {
        let t = type_name.trim();
        if self.is_local(t) {
            return None;
        }
        // 数の仮引数: 同じ名前なら真、ほかの組み込みの値の型なら偽（protocol・`object` などは実行時に確かめる）
        if matches!(class, "int" | "float") {
            return match t {
                t if t == class => Some(true),
                "int" | "float" | "str" | "bool" | "None" | "bytes" | "complex" => Some(false),
                _ => None,
            };
        }
        self.dispatch.static_is_type(class, t)
    }

    /// `e is type_name` の答えが静的に決まるなら（[`Self::static_param_class`]・[`Self::is_type_of_class`]）。`e` は名前なので評価しなくてよい。
    pub(super) fn static_is_type(&self, e: &Expr, type_name: &str) -> Option<bool> {
        let class = self.static_param_class(e)?;
        self.is_type_of_class(&class, type_name)
    }

    pub(super) fn emit_is_type(&mut self, h: &str, type_name: &str) -> String {
        // 2 度以上 import で束縛する名前は、文によって別のクラスを指しうるので、引いたクラスを箇所ごとに覚えない（known_bugs.md #30）
        let root = type_name.split(['.', '[']).next().unwrap_or(type_name).trim();
        let cell = if self.rebound.contains(root) { "ptr null".to_string() } else { self.ic_cell() };
        let ptr = self.str_const(type_name.as_bytes());
        let r = self.call_cb(CB_IS_TYPE_IC, &[cell, format!("i64 {h}"), ptr, format!("i32 {}", type_name.len())]);
        let c = self.fresh_reg();
        self.ec(&format!("{c} = icmp ne i32 {r}, 0"));
        c
    }

    /// `min(a, b, ..)` / `max(a, b, ..)`（2 つ以上の位置引数・組み込みそのもの）で、全部が同じ型の数のとき（speed_plan.md 2-10）。
    /// 規則は `py_min_max` と同じ: 先頭から順に、後の値が**真に**小さい（大きい）ときだけ取り替える（NaN は比較が偽なので
    /// 先に来た値が残る）。当てはまらなければ何も評価せずに `None`。
    pub(super) fn gen_min_max(&mut self, func: &Expr, args: &[CallArg]) -> Option<(String, Ty)> {
        let is_min = self.plain_builtin(func, "min");
        if !is_min && !self.plain_builtin(func, "max") {
            return None;
        }
        if args.len() < 2 || self.blk_mode || self.typed_mode {
            return None;
        }
        // 型が揃うと分かる式だけ（評価してから戻ると 2 度評価することになる）
        let mut tys = args.iter().map(|a| match a {
            CallArg::Positional(e) => self.num_expr_ty(e),
            _ => None,
        });
        let t = tys.next()??;
        if !tys.all(|x| x == Some(t)) {
            return None;
        }
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            let (v, vt) = self.gen_expr(a.expr());
            vals.push(self.unbox_num(&v, vt));
        }
        debug_assert!(vals.iter().all(|(_, vt)| *vt == t), "num_expr_ty must agree with gen_expr");
        let mut acc = vals[0].0.clone();
        for (v, _) in &vals[1..] {
            let c = self.fresh_reg();
            let cmp = match (t, is_min) {
                (Ty::Float, true) => "fcmp olt double",
                (Ty::Float, false) => "fcmp ogt double",
                (_, true) => "icmp slt i64",
                (_, false) => "icmp sgt i64",
            };
            self.ec(&format!("{c} = {cmp} {v}, {acc}"));
            let r = self.fresh_reg();
            self.ec(&format!("{r} = select i1 {c}, {0} {v}, {0} {acc}", llvm_ty(t)));
            acc = r;
        }
        Some((acc, t))
    }

    /// 式が（評価せずに）数と分かるなら型区分: リテラル・`const`・数の領域のローカル・数の大域・数と言える出どころ・先読みした数の
    /// フィールド（`preread_fields`・3-21 の ⅱ）。
    pub(super) fn num_expr_ty(&self, e: &Expr) -> Option<Ty> {
        if let Some(t) = self.preread_num_ty(e) {
            return Some(t);
        }
        match e {
            Expr::Int(_) => Some(Ty::Int),
            Expr::Float(_) => Some(Ty::Float),
            Expr::Ident { konst, .. } if konst.get().is_some() => match konst.get() {
                Some(ConstLit::Int(_)) => Some(Ty::Int),
                Some(ConstLit::Float(_)) => Some(Ty::Float),
                _ => None,
            },
            Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } => self.num_expr_ty(operand),
            e => {
                if let Some((_, t)) = ident_name(e).and_then(|n| self.locals.get(n)) {
                    if matches!(t, Ty::Int | Ty::Float) {
                        return Some(*t);
                    }
                }
                self.global_num_ty(e).or_else(|| self.sound_num(e))
            }
        }
    }

    /// `e`（`x.f` / `x.c.f`）を評価すると先読みした領域（`preread_fields`）の数を読むなら、その型区分（`gen_expr` の `Expr::Attr` が
    /// 先読みより前に見る経路 — CPython のオブジェクトの属性・ポインタで受けた `self` の読み — は除く）。
    fn preread_num_ty(&self, e: &Expr) -> Option<Ty> {
        let Expr::Attr { object, node_id, .. } = e else { return None };
        if self.annotations.py_read(*node_id).is_some() || (self.blk_self.is_some() && ident_name(object) == Some("self")) {
            return None;
        }
        if self.blk_self_child(object).is_some() {
            return None;
        }
        let (_, t) = self.preread_fields.get(&preread_path(e)?)?;
        matches!(t, Ty::Int | Ty::Float).then_some(*t)
    }

    /// モジュールの最上位の変数（`let` / `const` / `mut`）の読みで、静的な型が数なら型区分（speed_plan.md 2-14）。代入は自分の
    /// モジュールも取り込んだ側も型検査が照合する。違う型の値が入っていれば、読むときに `TypeError`（黙って変換しない）。
    pub(super) fn global_num_ty(&self, e: &Expr) -> Option<Ty> {
        let name = ident_name(e)?;
        // 捕まえた変数・`static mut` は宣言の型だけで決める（絞り込んだ型は、別の関数の代入で変わりうる）
        if let Some((_, t)) = self.cells.get(name) {
            return *t;
        }
        if self.locals.contains_key(name) || !self.top_vars.contains(name) || self.fast_flattened.contains(name) {
            return None;
        }
        num_ty(self.static_type(e)?)
    }

    /// `for x in <list[int] / list[float]>` の入口（speed_plan.md 2-10）: 要素の数を全部並べたポインタと個数を受け取る。
    /// 並びはイテレータの表が持つ（出口の `drop_iter_scope` まで）。反復の意味は今までと同じ（入ったときの要素を回る）。
    /// 要素の型が違えば `TypeError` を積んで 0 個。
    pub(super) fn emit_num_for_begin(&mut self, ih: &str, t: Ty) -> NumForLoop {
        self.emit_run_begin(CB_ITER_BEGIN_NUM, &[format!("i64 {ih}"), format!("i32 {}", kind_of(t))])
    }

    /// `for x in <list[str]>` の入口（object_memory_plan.md 3-21 の ⅳ・`str_views.rs` の `emit_str_elem_loop`）: `iter_begin_num`（スロットのポインタ `slot_addr` で
    /// 入るなら 136）の種類 [`ITER_KIND_STR`](crate::interpreter::value::ITER_KIND_STR) で、要素の文字列のボックスのポインタの配列と個数を受け取る。
    pub(super) fn emit_text_for_begin(&mut self, ih: &str, slot_addr: Option<&str>) -> NumForLoop {
        let kind = format!("i32 {}", crate::interpreter::value::ITER_KIND_STR);
        match slot_addr {
            Some(a) => self.emit_run_begin(CB_ITER_BEGIN_NUM_AT, &[format!("ptr {a}"), format!("i64 {ih}"), kind]),
            None => self.emit_run_begin(CB_ITER_BEGIN_NUM, &[format!("i64 {ih}"), kind]),
        }
    }

    /// [`Self::emit_num_for_begin`] の、スロットのポインタ `a`（空なら今までの読み出しのハンドル `ih`）で入る版（`CB_ITER_BEGIN_NUM_AT`・
    /// object_memory_plan.md 3-1 の ⅴ の ①）。
    pub(super) fn emit_num_for_begin_at(&mut self, a: &str, ih: &str, t: Ty) -> NumForLoop {
        self.emit_run_begin(CB_ITER_BEGIN_NUM_AT, &[format!("ptr {a}"), format!("i64 {ih}"), format!("i32 {}", kind_of(t))])
    }

    /// [`Self::emit_num_for_begin_at`] の、本体が何も動かさない（`GenCtx::inert_num_body`）ループの版（object_memory_plan.md 3-3 の ⅱ）:
    /// スロットのリストが書けて（借用・共有中のフラグが無い）タグが `t` の数の配列なら、その領域のポインタと長さをそのまま使い（写さない・イテレータを
    /// 作らず [`super::VIEW_ITER`] を置く）、ほかは `CB_ITER_BEGIN_NUM_AT`。本体がリストに触れないので、入ったときの要素を回る意味は同じ。
    pub(super) fn emit_num_for_view_at(&mut self, a: &str, ih: &str, t: Ty) -> NumForLoop {
        let args = [format!("ptr {a}"), format!("i64 {ih}"), format!("i32 {}", kind_of(t))];
        self.emit_run_begin_with(CB_ITER_BEGIN_NUM_AT, &args, Some((a, t == Ty::Float)))
    }

    /// `for k, v in d.items()` の入口（`CB_ITER_BEGIN_ITEMS`・speed_plan.md 2-20）。種類はキー・値の型区分。
    pub(super) fn emit_items_begin(&mut self, dh: &str, kinds: [Ty; 2]) -> NumForLoop {
        let code = |t: Ty| match t {
            Ty::Int => 1,
            Ty::Float => 2,
            Ty::Bool | Ty::Handle => 0,
        };
        self.emit_run_begin(CB_ITER_BEGIN_ITEMS, &[format!("i64 {dh}"), format!("i32 {}", code(kinds[0])), format!("i32 {}", code(kinds[1]))])
    }

    /// 並び（ポインタと個数）を返す入口のコールバックを呼び、領域を作る。
    pub(super) fn emit_run_begin(&mut self, cb: usize, args: &[String]) -> NumForLoop {
        self.emit_run_begin_with(cb, args, None)
    }

    /// [`Self::emit_run_begin`] の本体。`view` が `Some((スロットのポインタ, float か))` なら、先に `@_ar_list_view_num` で写さずに回れるかを見る。
    fn emit_run_begin_with(&mut self, cb: usize, args: &[String], view: Option<(&str, bool)>) -> NumForLoop {
        let n = self.reg;
        self.reg += 1;
        let out = format!("%_nrunout{n}");
        let fl = NumForLoop {
            iter_al: format!("%_iter{n}"),
            ptr_al: format!("%_nptr{n}"),
            len_al: format!("%_nlen{n}"),
            idx_al: format!("%_nidx{n}"),
        };
        self.ea(&format!("{out} = alloca [2 x i64], align 8"));
        self.ea(&format!("{} = alloca i64, align 8", fl.iter_al));
        self.ea(&format!("{} = alloca ptr, align 8", fl.ptr_al));
        self.ea(&format!("{} = alloca i64, align 8", fl.len_al));
        self.ea(&format!("{} = alloca i64, align 8", fl.idx_al));
        let args: Vec<String> = args.iter().cloned().chain([format!("ptr {out}")]).collect();
        let iter_h = match view {
            None => self.call_cb(cb, &args),
            Some((slot, float_kind)) => {
                let tag = if float_kind { crate::interpreter::value::LIST_TAG_F64 } else { crate::interpreter::value::LIST_TAG_I64 };
                let ok = self.fresh_reg();
                self.ec(&format!("{ok} = call i1 @_ar_list_view_num(ptr {slot}, i64 {tag}, ptr {out})"));
                let (b_slow, b_join) = (self.fresh_blk(), self.fresh_blk());
                let b_view = self.cur_blk.clone();
                self.br_cond(&ok, &b_join, &b_slow);
                self.start_block(&b_slow);
                let h = self.call_cb(cb, &args);
                let slow_end = self.cur_blk.clone();
                self.br(&b_join);
                self.start_block(&b_join);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = phi i64 [ {}, %{b_view} ], [ {h}, %{slow_end} ]", super::VIEW_ITER));
                self.view_iters.insert(fl.iter_al.clone());
                r
            }
        };
        self.ec(&format!("store i64 {iter_h}, ptr {}", fl.iter_al));
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {out}"));
        self.ec(&format!("store ptr {p}, ptr {}", fl.ptr_al));
        let lp = self.fresh_reg();
        let len = self.fresh_reg();
        self.ec(&format!("{lp} = getelementptr inbounds [2 x i64], ptr {out}, i32 0, i32 1"));
        self.ec(&format!("{len} = load i64, ptr {lp}"));
        self.ec(&format!("store i64 {len}, ptr {}", fl.len_al));
        self.ec(&format!("store i64 0, ptr {}", fl.idx_al));
        self.iter_scopes.push(fl.iter_al.clone());
        fl
    }

    /// 入口で作った並び `fl`（`text_runs.rs`・3-24 の ⅹⅶ）をもう一度回る領域: イテレータ・ポインタ・個数は同じで、番号の領域だけ新しく
    /// 作って 0 にする（表には積まない・抜けても捨てない）。
    pub(super) fn reuse_run(&mut self, fl: &NumForLoop) -> NumForLoop {
        let idx_al = format!("%_nidx{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{idx_al} = alloca i64, align 8"));
        self.ec(&format!("store i64 0, ptr {idx_al}"));
        NumForLoop { idx_al, ..fl.clone() }
    }

    /// `for` の見出し（[`Self::emit_num_for_begin`]）: 次の要素を数の領域 `tgt_al` へ書き、本体の最初のブロックで終わる。
    /// `fuse` は反復ごとの巻き戻しの保存点（`emit_for_next` と同じ・7-15 / 7-20）。
    pub(super) fn emit_num_for_next(&mut self, fl: &NumForLoop, fuse: &str, tgt_al: &str, t: Ty, exit: &str) {
        self.emit_run_next(fl, fuse, &[(tgt_al, t)], exit);
    }

    /// [`Self::emit_num_for_next`] の、1 回に `targets.len()` 個ずつ取る版。
    pub(super) fn emit_run_next(&mut self, fl: &NumForLoop, fuse: &str, targets: &[(&str, Ty)], exit: &str) {
        let (b_check, b_get) = (self.fresh_blk(), self.fresh_blk());
        self.emit_fused_rewind(fuse);
        self.br(&b_check);
        self.start_block(&b_check);
        let (i, n) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{i} = load i64, ptr {}", fl.idx_al));
        self.ec(&format!("{n} = load i64, ptr {}", fl.len_al));
        let done = self.fresh_reg();
        self.ec(&format!("{done} = icmp sge i64 {i}, {n}"));
        self.br_cond(&done, exit, &b_get);
        self.start_block(&b_get);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {}", fl.ptr_al));
        for (k, (tgt_al, t)) in targets.iter().enumerate() {
            let (at, ep, v) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{at} = add i64 {i}, {k}"));
            self.ec(&format!("{ep} = getelementptr inbounds i64, ptr {p}, i64 {at}"));
            self.ec(&format!("{v} = load {}, ptr {ep}, align 8", llvm_ty(*t)));
            self.ec(&format!("store {} {v}, ptr {tgt_al}", llvm_ty(*t)));
        }
        let i1 = self.fresh_reg();
        self.ec(&format!("{i1} = add i64 {i}, {}", targets.len()));
        self.ec(&format!("store i64 {i1}, ptr {}", fl.idx_al));
    }
}

/// `for x in <list[int] / list[float]>` の領域（[`GenCtx::emit_num_for_begin`]）。
#[derive(Clone)]
pub(super) struct NumForLoop {
    pub(super) iter_al: String,
    ptr_al: String,
    len_al: String,
    idx_al: String,
}
