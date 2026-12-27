// type_check/types/annotation.rs — 型の注釈の文字列から [`InferredType`] を作る。

use super::{FnTypeParam, InferredType, MetaKind, PtrElem};

/// 文字列 `s` を、括弧（`[..]` と `function{..}` の `{..}`）の外のカンマで分割する。
/// ⚠ 以前は型引数の分割だけ `{..}` を数えず、`Union[function{a: int, b: int}->int, None]` が仮引数のカンマで切れて型として読めなく
///   なり、値の型が検査されなかった（open_bugs.md の #26・2026-12-23）。
pub(crate) fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                result.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    result.push(&s[start..]);
    result
}

/// `ann` が `名前[中身]` の形なら中身。`prefix` は `[` まで（`"list["`）。
fn bracketed<'a>(ann: &'a str, prefix: &str) -> Option<&'a str> {
    ann.strip_prefix(prefix).and_then(|s| s.strip_suffix(']'))
}

/// カンマで並んだ型。読めないものは飛ばす。
fn parse_list(inner: &str) -> Vec<InferredType> {
    split_top_level_commas(inner).iter().filter_map(|t| parse(t.trim())).collect()
}

/// カンマで並んだ先頭の 2 つの型。どちらかが無い・読めなければ `None`。
fn parse_pair(inner: &str) -> Option<(Box<InferredType>, Box<InferredType>)> {
    let parts = split_top_level_commas(inner);
    let (a, b) = (parts.first()?, parts.get(1)?);
    Some((Box::new(parse(a.trim())?), Box::new(parse(b.trim())?)))
}

/// 英数と `_` の名前を `.` でつないだ形か（`Tag` / `tags.Tag`）。
fn is_dotted_name(s: &str) -> bool {
    s.split('.').all(|seg| {
        seg.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
            && seg.chars().all(|c| c.is_alphanumeric() || c == '_')
    })
}

/// 型の注釈の文字列を読む（[`InferredType::from_ann`]）。
pub(super) fn parse(ann: &str) -> Option<InferredType> {
    if let Some(rest) = ann.strip_prefix("protocol ") {
        return parse_shown_protocol(rest);
    }
    if let Some(done) = parse_combined(ann) {
        return done;
    }
    if let Some(ty) = parse_container(ann) {
        return Some(ty);
    }
    if let Some(rest) = crate::builtin_names::fn_type_rest(ann) {
        return parse_fn_type(rest);
    }
    // C ABI 型（int32 等）は基底型（int/float）の別名として扱う
    let ann = crate::ast::c_abi_base_type(ann).unwrap_or(ann);
    parse_plain_name(ann).or_else(|| parse_user_type(ann))
}

/// [`InferredType::Protocol`] の表示（`protocol Sized`・`protocol Iterable[int]`）の `protocol ` の後。ソースには書けない形で、生成コードが
/// 埋め込んだ宣言型を実行時に読み戻すときに来る（open_bugs.md の #203）。型引数が 1 つでも読めなければ `None`。
fn parse_shown_protocol(rest: &str) -> Option<InferredType> {
    let (name, args) = match rest.split_once('[') {
        Some((name, inner)) => {
            let inner = inner.strip_suffix(']')?;
            (name, split_top_level_commas(inner).iter().map(|t| parse(t.trim())).collect::<Option<Vec<_>>>()?)
        }
        None => (rest, Vec::new()),
    };
    is_dotted_name(name).then(|| InferredType::Protocol(name.to_string(), args))
}

/// 型を組み合わせる注釈（`Intersection[..]` / `Result[..]` / `Union[..]` / `Option[..]` / `type[..]`）。外側の `None` は、この形でない。
fn parse_combined(ann: &str) -> Option<Option<InferredType>> {
    use InferredType as T;
    let two_or_more = |inner| Some(parse_list(inner)).filter(|types| types.len() >= 2);
    if let Some(inner) = bracketed(ann, "Intersection[") {
        return Some(two_or_more(inner).map(T::Intersection));
    }
    if let Some(inner) = bracketed(ann, "Result[") {
        return Some(parse_pair(inner).map(|(ok, err)| T::Result(ok, err)));
    }
    if let Some(inner) = bracketed(ann, "Union[") {
        return Some(two_or_more(inner).map(T::Union));
    }
    if let Some(inner) = bracketed(ann, "Option[") {
        return Some(parse(inner.trim()).map(|t| T::Union(vec![t, T::None])));
    }
    if let Some(inner) = bracketed(ann, "type[") {
        return Some(parse_type_value(inner.trim()).map(|t| T::TypeValOf(Box::new(t))));
    }
    None
}

/// `type[X]` の `X`。型として読めない名前もクラスの名前として読む。
fn parse_type_value(inner: &str) -> Option<InferredType> {
    parse(inner).or_else(|| {
        let starts_like_name = inner.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_');
        (starts_like_name && inner.chars().all(|c| c.is_alphanumeric() || c == '_'))
            .then(|| InferredType::NamedInstance(inner.to_string()))
    })
}

/// 要素の型を書いた容器（`list[..]` など）。
fn parse_container(ann: &str) -> Option<InferredType> {
    use InferredType as T;
    // ⚠⚠⚠ **以下の容器の「内側が解決できなかったときのフォールバック」を
    //    『到達しない死枝』として消さないこと**（タスク 8.4 の棚卸し結果）。
    //
    //    実測: Arrow のソースからは**どの形でも到達しない**。`parse_type_expr`
    //    （`parser/types.rs`）が先に弾くため:
    //      list[a.b] / set[a.b]        → ParseError: expected `]`, got `.`
    //      dict[str] / list[Result[int]] → ParseError: expected type name, got `]`
    //      Union[int] / Intersection[A]  → ParseError: requires at least 2 type arguments
    //    未知の名前は 8.2 以降 `NamedInstance` になるので、ここへは落ちてこない。
    //
    //    ⚠ **`from_ann` の入力は Arrow のソースだけではない。** `.pyi` スタブ・
    //    `--compile-cs` の `.ars`・py 相互運用の型名変換（`py_type_to_arrow`）は
    //    **パーサを通らない文字列**を渡してくる。スタブによる型検査（タスク 7 の ⑥A）が
    //    入る余地を残すために、この経路は**形を保ったまま残してある**。
    //
    //    ⚠ そのとき「素の容器へ落とす」＝**万能受容体にする**ことの是非は
    //    改めて決めること（8.2 で潰したのと同じ性質の穴になる）。ここを触るなら
    //    実装計画書 §10 の 8.4 と 8.5 を読むこと。
    let open = ann.find('[')?;
    let inner = ann[open + 1..].strip_suffix(']')?;
    let elem = || parse(inner.trim()).map(Box::new);
    Some(match &ann[..open] {
        "list" => elem().map_or(T::List, T::ListOf),
        // `Ptr[T]`（3-3）。要素の C の幅を保つ（`PtrElem` の doc）
        "Ptr" => T::Ptr(Box::new(PtrElem::from_ann(inner.trim()))),
        // `generator[T]`（`IteratorOf` の表示形・フェーズ10 10-7）。`gen` の呼び出しの結果に
        // 要素型が付いたので、それを受ける関数の戻り値・仮引数にも書けるようにした。
        "generator" => elem().map_or_else(|| T::NamedInstance("generator".to_string()), T::IteratorOf),
        "fixed_list" => elem().map_or(T::FixedList, T::FixedListOf),
        "list_like" => elem().map_or(T::ListLike, T::ListLikeOf),
        "set" => elem().map_or(T::Set, T::SetOf),
        "frozenset" => elem().map_or(T::FrozenSet, T::FrozenSetOf),
        // 中身が CPython のオブジェクトのコレクション（D-12・2-7）。内側が読めなければ素の `py_list` など（`list[..]` と同じ）。
        "py_list" => T::PyList(elem().unwrap_or(Box::new(T::Unresolved))),
        "py_set" => T::PySet(elem().unwrap_or(Box::new(T::Unresolved))),
        // `dict` と違い、型引数はちょうど 2 つ
        "py_dict" => match parse_pair(inner).filter(|_| split_top_level_commas(inner).len() == 2) {
            Some((k, v)) => T::PyDict(k, v),
            None => T::PyDict(Box::new(T::Unresolved), Box::new(T::Unresolved)),
        },
        "dict" => parse_pair(inner).map_or(T::Dict, |(k, v)| T::DictOf(k, v)),
        "tuple" => T::Tuple(parse_list(inner)),
        _ => return None,
    })
}

/// 型引数の無い組み込みの型の名前。
fn parse_plain_name(ann: &str) -> Option<InferredType> {
    match ann {
        // ⚠⚠ **`uint` は `int` と別の型**（open_bugs.md #1・2026-12-13）。タスク 6.1 では `Int` に寄せていたが、
        //    それでは `id(x).value`（実行時は `Value::UInt`）と `int` の演算が静的に通って実行時に `TypeError` になった。
        //    `int` は `uint` の所へ入り（実行時は `int` の値のまま・相互許容は `primitive_ann_matches`）、`uint` は
        //    `int` の所へ入れる式に `int` へのキャストのフラグが付く（`uint_into_int` / `uint_operand`）。
        //    ⚠ C ABI の `uint8` 〜 `uint64` は上の `c_abi_base_type` で `int` のまま。
        "int" => Some(InferredType::Int),
        "uint" => Some(InferredType::UInt),
        "float" => Some(InferredType::Float),
        "complex" => Some(InferredType::Complex),
        "str" => Some(InferredType::Str),
        "bytes" => Some(InferredType::Bytes),
        "bool" => Some(InferredType::Bool),
        "None" => Some(InferredType::None),
        "Undefined" => Some(InferredType::Undefined),
        // 要素型を書かない `Ptr`（型テストの `x is Ptr` だけ。注釈では素の容器と同じく弾く）
        "Ptr" => Some(InferredType::Ptr(Box::new(PtrElem::Unknown))),
        // メタプログラミングの型（設計書 §1.2 / §1.5）。
        "Code" => Some(InferredType::Code),
        "meta_instance" => Some(InferredType::Meta(MetaKind::Instance)),
        "meta_function" => Some(InferredType::Meta(MetaKind::Function)),
        "meta_class" => Some(InferredType::Meta(MetaKind::Class)),
        "meta_member" => Some(InferredType::Meta(MetaKind::Member)),
        // ⚠⚠⚠ **ここが「素の容器型」を生む唯一の到達可能な地点**（タスク 8.1・案 A）。
        //
        //    ⚠⚠ **純 Arrow コードからは、この結果が注釈として採用されることはない。**
        //    型検査側の注釈入口（`TypeChecker::check_ann_not_bare`）が
        //    `list` / `dict` / `set` / `fixed_list` / `list_like` / `tuple` を
        //    **注釈位置で弾く**ので、`let xs: list = [1]` のような
        //    「要素型を知らない容器」は **Arrow のソースからは作れない**。
        //
        //    ⚠⚠⚠ **それでもこの表を消さないこと。Python 翻訳のために残してある。**
        //    Python の `list` / `dict` / `set` には要素型が無く、翻訳時には
        //    「要素型を知らない容器」を素直に表す型が要る。`from_ann` の入力は
        //    Arrow のソースだけではなく、`.pyi` スタブ・`--compile-cs` の `.ars`・
        //    `py_type_to_arrow` という**パーサを通らない文字列**も来る
        //    （タスク 8.4 の棚卸し ② と同じ経路）。
        //    ⇒ **生成経路は純 Arrow の経路から隔離してある。** Python 翻訳機能を
        //      実装するとき、その経路からここへ繋ぐこと。
        //
        //    ⚠ 型テスト位置（`x is list` / `x mustbe list` / `case list:`）は
        //    **注釈ではない**ので従来どおり通る。そこでの素の容器名は
        //    「list かどうか」を問う正しい用法
        //    （`examples/typing/runtime_type_predicates.ar`）。
        "list" => Some(InferredType::List),
        "fixed_list" => Some(InferredType::FixedList),
        "list_like" => Some(InferredType::ListLike),
        "dict" => Some(InferredType::Dict),
        "set" => Some(InferredType::Set),
        "frozenset" => Some(InferredType::FrozenSet),
        // 型引数を書かない `py_list` など（型テストの `x is py_list` だけ・D-12）
        "py_list" => Some(InferredType::PyList(Box::new(InferredType::Unresolved))),
        "py_set" => Some(InferredType::PySet(Box::new(InferredType::Unresolved))),
        "py_dict" => Some(InferredType::PyDict(Box::new(InferredType::Unresolved), Box::new(InferredType::Unresolved))),
        // ⚠⚠ **`tuple` は静的側の表に無かった**（タスク 8.3）。`from_ann` が `None` を
        //    返すため注釈が `Unresolved`（＝万能受容体）に化け、
        //      let t: tuple = 1          # 通っていた
        //      let b: tuple = [1, 2]     # list でも通っていた
        //    のように**注釈が完全に無視**されていた（実測）。
        //    ⚠ 8.2 で未知の小文字名を `NamedInstance` 扱いにした結果、この行が無いと
        //      `tuple` が `NamedInstance("tuple")` に化けて**正しい tuple まで弾く**。
        //      ⇒ 8.2 と 8.3 は**同時でなければならない**。
        "tuple" => Some(InferredType::TupleAny),
        "type" => Some(InferredType::TypeVal),
        // ⚠⚠ **実行時の型名なのに静的側の表に無かった**（フェーズ 8 で実測）。
        //    `fn counter_from(let n: int) -> generator:` のように**例題が実際に
        //    注釈として使っている**（9 箇所）のに `from_ann` が `None` を返し、
        //    注釈が `Unresolved`（＝万能受容体）に化けていた。
        //    ⚠ `InferredType` に専用の変種は作らず、実行時の型名
        //      （`runtime_type_name` の `Value::Generator(_) => "generator"`）に合わせて
        //      クラス名として扱う。メンバー情報を持たないので存在検査は素通しになる
        //      （タスク 7.5 の `member_set_is_closed`）。
        "generator" => Some(InferredType::NamedInstance("generator".to_string())),
        "Self" => Some(InferredType::SelfType),
        "Any" => Some(InferredType::Any),
        // `object`（すべての値の基底・タスク 6-10）は静的には `Any` と同じ: 何でも受け、使う前に型を確かめる
        // （CPython の型検査でも `object` の値には `object` のメソッドしか呼べない）。実行時の検査は
        // `primitive_ann_matches` の `"object"`（全部の値で真）。
        "object" => Some(InferredType::Any),
        _ => None,
    }
}

/// 組み込みでない名前（クラスなど）と、型引数つきの名前。
///
/// Unknown identifier that looks like a class name → treat as instance type.
/// This allows `a: Vec2D` parameters to have method calls type-checked correctly.
///
/// ⚠⚠ **大文字だけでなく小文字始まりの名前もここで受ける**（タスク 8.2）。
///    以前は小文字の未知名だけが `None`（→ 呼び出し側で `Unresolved` ＝
///    **万能受容体**）に落ちており、それが
///      `list[foo]` / `set[foo]` / `dict[str, foo]` / `tuple[int, foo]` /
///      `Union[int, foo]` / `Intersection[A, foo]`
///    の **8 箇所すべてで「要素型を黙って捨てる」原因**だった
///    （`list[foo]` が素の `list` になり、以降の要素検査が全部消える）。
///    大文字と同じくクラス名扱いにすれば、存在しない型は
///    **整合性検査が正直な診断で弾く**（`declared 'list[foo]' but … 'list[int]'`）。
///    ⇒ 脱落地点を 8 か所塗るのではなく、**非対称そのものを消す**。
/// ⚠⚠ **`.` で区切った名前もクラス名**（フェーズ10 10-8）。モジュールの型は `tags.Tag` の名前で
///    扱う（メインや別のモジュールの同名クラスと混ざらないように）。以前は `np.ndarray` のような
///    名前を `None`（→ `Unresolved`）にしていた。各部分は英数と `_` だけ。
fn parse_user_type(ann: &str) -> Option<InferredType> {
    if is_dotted_name(ann) {
        return Some(InferredType::NamedInstance(ann.to_string()));
    }
    parse_generic_name(ann)
}

/// **型引数つきの名前**（`Box[int]` / `Pair[int,str]` / `str[int]`）。
///
/// ⚠ 組み込みの括弧つき型（`list[...]`・`dict[...]` 等）は上で個別に処理済みなので、
///   ここへ来るのは「利用者が名前に `[...]` を付けたもの」だけ。
///
/// ⚠⚠ **テンプレートかどうかはここで判定しない**（9.7 の退行修正・2026-09-20）。
///    `parse_type_expr` が `known_templates` で絞っていた頃はここへ来るのが
///    テンプレートだけだったが、**パーサには判定材料が無い**（import 先の
///    テンプレートを知らない）ので絞り込みをやめた。
///    ⇒ `str[int]` のような「型引数を取らない型に付いた `[...]`」も
///      `GenericInstance` として**素直に作り**、レジストリを持つ型検査側
///      （`check_ann_takes_no_type_args`）が弾く。
///
/// ⚠ 大文字制限も外した（タスク 8.2 で素の識別子を対称にしたのと同じ理由）。
///   `str[int]` を `None` に倒すと `Unresolved`（万能受容体）になり、
///   **誤った注釈が黙って通る**（9.7 が塞ごうとした穴そのもの）。
fn parse_generic_name(ann: &str) -> Option<InferredType> {
    let inner_end = ann.strip_suffix(']')?;
    let (name, inner) = inner_end.split_once('[')?;
    // ⚠ モジュールのテンプレート（`tags.Box[int]`・フェーズ10 10-8）も読む。各部分は英数と `_`。
    if !is_dotted_name(name) {
        return None;
    }
    // ⚠ 引数が 1 つでも解釈できなければ**型全体を未解決にする**。
    //   一部だけ解決した型を作ると、置換で嘘の対応付けが生まれる。
    let args = split_top_level_commas(inner).iter().map(|part| parse(part.trim())).collect::<Option<Vec<_>>>()?;
    Some(InferredType::GenericInstance { name: name.to_string(), args })
}

/// `function[...]->R` または `function{...}->R` 形式の関数型アノテーションを解析する。
fn parse_fn_type(rest: &str) -> Option<InferredType> {
    // `[型, ..]` は名前を省ける（1 から順に番号を付けて名付ける）。`{名前: 型, ..}` は名前が要る
    let brackets = match rest.chars().next() {
        Some('[') => Some(('[', ']')),
        Some('{') => Some(('{', '}')),
        _ => None,
    };
    let (params, after_params) = match brackets {
        Some((open, close)) => {
            let end = find_closing_bracket(rest, open, close)?;
            let inner = &rest[1..end];
            let parts = if inner.trim().is_empty() { Vec::new() } else { split_top_level_commas(inner) };
            let mut out = Vec::new();
            for (i, part) in parts.iter().enumerate() {
                let p = part.trim();
                let (mutable, decl) = if let Some(t) = p.strip_prefix("mut ") {
                    (true, t.trim())
                } else if let Some(t) = p.strip_prefix("let ") {
                    (false, t.trim())
                } else {
                    (false, p)
                };
                let (name, ty_s) = match decl.split_once(':') {
                    Some((n, t)) => (n.trim().to_string(), t.trim()),
                    None if open == '[' => (format!("param{}", i + 1), decl),
                    None => return None,
                };
                let ty = parse(ty_s).unwrap_or(InferredType::Any);
                // 型注釈にデフォルト値は書けないので常に `has_default: false`。
                out.push(FnTypeParam { name, mutable, ty, has_default: false });
            }
            (Some(out), &rest[end + 1..])
        }
        None => (None, rest),
    };

    let return_type = if let Some(ret_s) = after_params.strip_prefix("->") {
        parse(ret_s.trim()).unwrap_or(InferredType::Any)
    } else {
        InferredType::Any
    };

    Some(InferredType::Function {
        params,
        return_type: Box::new(return_type),
        mutates_immutable: None,
    })
}

/// 対応する閉じブラケットの位置を返す。見つからない場合は `None` を返す。
fn find_closing_bracket(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成コードは宣言型を表示の形で埋め込み、実行時に読み戻す（open_bugs.md の #203）。
    #[test]
    fn a_shown_protocol_is_read_back() {
        let sized = InferredType::Protocol("Sized".to_string(), vec![]);
        let pairs = InferredType::Protocol("Mapping".to_string(), vec![InferredType::Str, InferredType::ListOf(Box::new(InferredType::Int))]);
        let named = InferredType::Protocol("shop.Named".to_string(), vec![]);
        for t in [&sized, &pairs, &named] {
            assert_eq!(parse(&t.to_string()).as_ref(), Some(t));
        }
        let nested = InferredType::Union(vec![InferredType::ListOf(Box::new(pairs.clone())), InferredType::None]);
        assert_eq!(parse(&nested.to_string()), Some(nested));
        for bad in ["protocol ", "protocol a b", "protocol P[", "protocol P[?]"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
