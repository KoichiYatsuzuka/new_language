// ops/hash.rs — すべての `Value` に対する既定のハッシュ: default_hash。
//
// ⚠⚠ **設計規則はただ 1 つ**: [`Interpreter::values_eq`] と 1:1 に対応させること。
//    `values_eq(a, b) == true` ⇒ `default_hash(a) == default_hash(b)` が破れた瞬間に
//    辞書は壊れる（入れたのに引けない）。`equality.rs` のアームを足したら**必ずここも足す**。
//
// ## なぜ Python の mod (2^61 - 1) 準同型が要らないのか
//
// CPython の数値ハッシュは有理数から `Z/P`（P = 2^61-1）への環準同型で、
// `hash(1) == hash(1.0) == hash(True) == hash(Fraction(1,1))` を成立させるためだけに
// あの複雑さがある。Python は `1 == 1.0 == True` が真なので、そうしないと辞書が壊れる。
//
// Arrow は B2-b で**値の同一性を型厳密**にした（`Int(1)` と `Float(1.0)` は等値でない。
// 昇格は「式としての `==`」だけの規則で [`Interpreter::values_eq_expr`] が担う）。
// ⇒ 型が違えば等値にならないので、**判別子 + ビットパターン**で十分。
//
// ## 打ち切ってよい／よくないの非対称性
//
// ⚠ **ハッシュは深さで打ち切ってよい**。衝突は正しさを壊さないし、打ち切りが決定的なら
//   等値な 2 値は同じところで打ち切られて同じハッシュになる。
// ⚠ **`values_eq` は打ち切ってはいけない**（`false` を返すとサイレントな誤答）。
//   ⇒ あちらは深さ上限で `RecursionError`、こちらは黙って浅く畳む。この差は意図的。

// ## 段階（B1-b: 実装、B1-c: 配線）
//
// ⚠ **B1-b では辞書に載せない。** ここは「`values_eq` と 1:1 のハッシュを定義する」段で、
//   実行時の挙動は 1 バイトも変わらない（消費者はテストだけ）。辞書のコンテナ差し替えは
//   B1-c で行う。⇒ それまで未使用の項目が出るので、モジュール単位で dead_code を許す
//   （`type_check::annotations::Directive` と同じ段階分けの書き方）。
#![allow(dead_code)]

use {
    super::key_hash::{self, KeyHasher},
    std::hash::Hasher,
    crate::interpreter::{DictData, Interpreter, KeyRef, Value},
};

/// ハッシュの再帰の深さ上限。超えたら**降下をやめる**（エラーにはしない。上の doc を参照）。
const HASH_MAX_DEPTH: u32 = 64;

/// バリアント判別子。**型が違えば必ず違う値**を混ぜるために使う。
///
/// ⚠ 値そのものが同じでも型が違えば等値にならない（型厳密）ので、
/// 判別子を混ぜないと `Int(1)` と `Bool(true)`、`[1,2]` と `(1,2)` のような
/// 「等値でないのに同じハッシュ」を無駄に量産する（正しさは壊れないが衝突が増える）。
#[repr(u8)]
enum Tag {
    Int = 1,
    UInt,
    Float,
    Complex,
    Str,
    Bytes,
    Bool,
    None,
    Undefined,
    Instance,
    EnumItem,
    Type,
    Trait,
    Protocol,
    Class,
    Tuple,
    List,
    FrozenList,
    Set,
    FrozenSet,
    Dict,
    AsyncStatus,
    Result,
    Slice,
    JsProcFn,
    CsObject,
    Pointer,
    /// CPython の `hash()` を混ぜたフラグ（known_bugs.md の #17）。
    Python,
    /// `__hash__` が返した値を混ぜたフラグ。
    DunderHash,
    /// 深さ上限に達して降下をやめたフラグ。
    Truncated,
    /// `Slice` の `None` 要素など「無い」ことのフラグ。
    Absent,
}

/// `__hash__` の呼び出し口。
///
/// ⚠ 純粋な経路（`Value::deep_clone` / `extern "C"` コールバック）は常に
/// [`HashError::NeedsDispatch`] を返す実装を渡す。インタプリタを持つ経路は
/// `__hash__` を実際に呼ぶ実装を渡す（[`Interpreter::hash_value`]）。
type HashDispatch<'a> = &'a mut dyn FnMut(&Value) -> Result<u64, HashError>;

/// `default_hash` が失敗する理由。
#[derive(Debug)]
pub(crate) enum HashError {
    /// `__hash__` を定義したクラスのインスタンスに当たった。
    ///
    /// ⚠ ここでインタプリタを回すことはできない（`default_hash` は
    /// `Value::deep_clone` や `extern "C"` コールバックからも呼ばれる**純粋な経路**）。
    /// ⇒ 呼び出し側がインタプリタを持っているなら `__hash__` をディスパッチし、
    /// 持っていないならエラーとして扱う。実際のディスパッチは B1-c で配線する。
    NeedsDispatch,
    /// CPython の `hash()` が例外を投げた（ハッシュにできない `py_list` など・CPython の文言・known_bugs.md の #17）。
    Raised(String),
}

impl HashError {
    /// エラーの文（インタプリタを持たない経路で `__hash__` に当たったときは、呼べないことを言う）。
    pub(crate) fn message(self) -> String {
        match self {
            HashError::NeedsDispatch => "TypeError: __hash__ cannot be called from this context".to_string(),
            HashError::Raised(m) => m,
        }
    }
}

/// ポインタを 4bit 右回転して混ぜる。
/// アラインメントで下位ビットが常に 0 になるのを散らす（CPython の `_Py_HashPointer` と同じ手）。
fn ptr_hash<H: Hasher>(h: &mut H, p: *const ()) {
    let y = p as usize as u64;
    h.write_u8(Tag::Pointer as u8);
    h.write_u64(y.rotate_right(4));
}

/// タスクの状態の、ハッシュに混ぜる番号（`AsyncStatus` は `Copy` ではないので数値へ写す）。`values_eq` が `==` で比べるのと
/// 同じ区別になっていればよい。
fn async_status_code(s: &crate::interpreter::async_mgr::AsyncStatus) -> u8 {
    use crate::interpreter::async_mgr::AsyncStatus;
    match s {
        AsyncStatus::Waiting => 0,
        AsyncStatus::Running => 1,
        AsyncStatus::Done => 2,
    }
}

impl Interpreter {
    /// すべての `Value` に対する既定のハッシュ。
    ///
    /// ⚠ [`Interpreter::values_eq`]（**型厳密**な値の同一性）と 1:1 に対応する。
    /// 式としての比較（[`Interpreter::values_eq_expr`]）の数値昇格は**反映しない** —
    /// 昇格は比較の場所の規則であって、値の同一性ではないため。
    ///
    /// - `v`: ハッシュする値
    ///
    /// 戻り値: `Ok(u64)`、または `__hash__` を持つインスタンスに当たったら
    /// [`HashError::NeedsDispatch`]。
    pub(crate) fn default_hash(v: &Value) -> Result<u64, HashError> {
        if let Some(h) = Self::simple_hash(v) {
            return Ok(h);
        }
        let mut h = KeyHasher::new();
        // 純粋な経路では `__hash__` を呼べないので、当たったら諦める。
        Self::hash_into(v, &mut h, 0, &mut |_| Err(HashError::NeedsDispatch))?;
        Ok(h.finish())
    }

    /// 整数・文字列そのもののハッシュ（キーのほとんど・speed_plan.md 2-15）。ほかの値は `None`。
    /// ⚠ [`Self::default_hash`] / [`Self::hash_value`] / [`sub_hash`] は**必ず先にここを見る**（片方だけだと、同じ値のハッシュが
    ///   割れる）。`DictData::find_simple` も同じ関数を使う。
    #[inline]
    pub(crate) fn simple_hash(v: &Value) -> Option<u64> {
        match v {
            Value::Int(n) => Some(key_hash::hash_int(*n)),
            Value::Str(s) => Some(key_hash::hash_str(s)),
            _ => None,
        }
    }

    /// `v` を `h` に混ぜ込む。`depth` が上限を超えたら降下をやめる。
    ///
    /// `disp` は `__hash__` を持つインスタンスに当たったときの呼び出し口。
    /// ⚠ **入れ子でも呼ばれる**ので、「トップレベルだけ対応」のような穴を作らない。
    fn hash_into<H: Hasher>(
        v: &Value,
        h: &mut H,
        depth: u32,
        disp: HashDispatch<'_>,
    ) -> Result<(), HashError> {
        if depth > HASH_MAX_DEPTH {
            h.write_u8(Tag::Truncated as u8);
            return Ok(());
        }
        let d = depth + 1;
        match v {
            // ── プリミティブ（型厳密。判別子で型を分ける）────────────────────
            Value::Int(n) => {
                h.write_u8(Tag::Int as u8);
                h.write_i64(*n);
            }
            Value::UInt(n) => {
                h.write_u8(Tag::UInt as u8);
                h.write_u64(*n);
            }
            Value::Float(f) => {
                h.write_u8(Tag::Float as u8);
                h.write_u64(canonical_f64_bits(*f));
            }
            Value::Complex(re, im) => {
                h.write_u8(Tag::Complex as u8);
                h.write_u64(canonical_f64_bits(*re));
                h.write_u64(canonical_f64_bits(*im));
            }
            Value::Str(s) => {
                h.write_u8(Tag::Str as u8);
                h.write(s.as_bytes());
            }
            // bytes（タスク 3-1）。`values_eq` は中身のバイトで比べる（`str` とは等値にならない）。
            Value::Bytes(b) => {
                h.write_u8(Tag::Bytes as u8);
                h.write(b);
            }
            Value::Bool(b) => {
                h.write_u8(Tag::Bool as u8);
                h.write_u8(u8::from(*b));
            }
            Value::None => h.write_u8(Tag::None as u8),
            Value::Undefined => h.write_u8(Tag::Undefined as u8),

            // ── インスタンス（構造ハッシュ）──────────────────────────────────
            // ⚠ **ポインタで済ませてはいけない**。`values_eq` は `Rc::ptr_eq` が外れても
            //   「同じクラス名 ＋ 全フィールドが等値」なら真を返す（構造的等値）ので、
            //   ポインタでハッシュすると等値なのにハッシュが違う組が生まれる。
            // ⚠ 構造ハッシュなので **`deep_clone` がハッシュを保存する**。これが
            //   「複製経路は保存済みハッシュをそのままコピーしてよい」根拠になる（B1-c）。
            Value::Instance(rc) => Self::hash_instance_into(v, rc, h, d, disp)?,

            // ── 型・トレイト・クラス ─────────────────────────────────────────
            Value::Type(s) => {
                h.write_u8(Tag::Type as u8);
                h.write(s.as_bytes());
            }
            // ⚠ trait / protocol は型記述子で比べる（`values_eq`・3-20 の ⅲ）ので、こちらも型記述子（以前はどちらも名前）
            Value::Trait(t) => {
                h.write_u8(Tag::Trait as u8);
                h.write_u64(t.addr() as u64);
            }
            Value::Protocol(p) => {
                h.write_u8(Tag::Protocol as u8);
                h.write_u64(p.addr() as u64);
            }
            // ⚠ `values_eq` がクラスの型記述子で比べる（`Rc::ptr_eq` は async の deep-clone で
            //   壊れる）ので、こちらも型記述子。`ClassValue` のポインタにすると規則がずれる。
            Value::Class(c) => {
                h.write_u8(Tag::Class as u8);
                h.write_u64(c.desc.addr() as u64);
            }

            // ── 順序ありの複合（位置依存）────────────────────────────────────
            Value::Tuple(t) => {
                h.write_u8(Tag::Tuple as u8);
                let vals = t.all_values();
                h.write_usize(vals.len());
                for x in vals {
                    Self::hash_into(x, h, d, disp)?;
                }
            }
            Value::List(rc) => {
                h.write_u8(Tag::List as u8);
                let items = rc.borrow();
                h.write_usize(items.len());
                for x in items.iter() {
                    Self::hash_into(&x, h, d, disp)?;
                }
            }
            Value::FrozenList { state, layout } => {
                h.write_u8(Tag::FrozenList as u8);
                h.write(layout.class_name.as_bytes());
                let st = state.borrow();
                h.write_usize(st.len);
                for i in 0..st.len {
                    Self::hash_into(&layout.reconstruct_item(&st.data, i), h, d, disp)?;
                }
            }

            // ── 順序なしの複合（可換に畳む）──────────────────────────────────
            // ⚠ `values_eq` が順序を見ないので、ハッシュも**順序に依存してはいけない**。
            //   ⇒ 要素ごとに撹拌してから XOR で畳む。素の XOR だと重複が打ち消し合って
            //   弱いので、Python の frozenset と同じく 1 段撹拌を挟む。
            Value::Set(rc) => {
                h.write_u8(Tag::Set as u8);
                Self::hash_unordered_into(&rc.borrow(), h, d, disp)?;
            }
            // frozenset（タスク 3-1）。`set` と同じく可換に畳む。判別子が違うのは `values_eq` が
            // `Set` と `FrozenSet` を等値にしない（型厳密）ため。`set` はそもそも辞書のキーにできない。
            Value::FrozenSet(items) => {
                h.write_u8(Tag::FrozenSet as u8);
                Self::hash_unordered_into(items, h, d, disp)?;
            }
            Value::Dict(rc) => {
                h.write_u8(Tag::Dict as u8);
                Self::hash_dict_into(&rc.borrow(), h, d, disp)?;
            }

            // ── 構造を持つその他の値 ─────────────────────────────────────────
            Value::AsyncStatusVal(s) => {
                h.write_u8(Tag::AsyncStatus as u8);
                h.write_u8(async_status_code(s));
            }
            Value::ResultVal { ok, inner } => {
                h.write_u8(Tag::Result as u8);
                h.write_u8(u8::from(*ok));
                Self::hash_into(inner, h, d, disp)?;
            }
            Value::Slice(s) => {
                h.write_u8(Tag::Slice as u8);
                for part in [&s.begin, &s.end, &s.step] {
                    match part {
                        Some(x) => Self::hash_into(x, h, d, disp)?,
                        None => h.write_u8(Tag::Absent as u8),
                    }
                }
            }
            Value::JsProcFn(f) => {
                h.write_u8(Tag::JsProcFn as u8);
                h.write(f.bridge_key.as_bytes());
                h.write(f.module_name.as_bytes());
                h.write(f.fn_name.as_bytes());
            }
            Value::CsObject(o) => {
                h.write_u8(Tag::CsObject as u8);
                h.write(o.class_name.as_bytes());
                h.write_i64(o.handle);
            }

            // ── 参照の同一性で比べる値 ───────────────────────────────────────
            // ⚠ `values_eq` がポインタで比べるものは、ハッシュもポインタで取る。
            //   `deep_clone` するとポインタが変わるが、そのとき `values_eq` も等値でなくなる
            //   ので**規則は一致したまま**（`Instance` / `Class` とはここが違う）。
            // ⚠ `Code` は**値としての等値を定義しない**（未パースのトークン列なので
            //   「同じ意味の断片」を判定しようがない）。⇒ 参照の同一性。
            //   `values_eq` 側も `Rc::ptr_eq` にしてあること（`hash_eq_identity` が見る）。
            Value::Code(rc) => ptr_hash(h, rc.addr() as *const ()),
            // ⚠ メタ情報も参照の同一性（`values_eq` 側と対。`hash_eq_identity` が見る）。
            Value::Meta(rc) => ptr_hash(h, rc.addr() as *const ()),
            // 束縛メソッドはメソッドの実体のポインタ（`values_eq` の `same_binding` と揃える・タスク 1-8）。
            Value::Function(rc) => ptr_hash(h, rc.identity_ptr()),
            Value::OverloadedFn(v) => {
                h.write_u8(Tag::Pointer as u8);
                h.write_usize(v.len());
                for f in v.iter() {
                    h.write_usize(std::rc::Rc::as_ptr(f) as *const () as usize);
                }
            }
            Value::GeneratorFn(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::Generator(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::TemplateFn(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::TemplateClass(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::TemplateGenFn(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::Namespace(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::FileObject(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::AsyncManager(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::Signal(rc) => ptr_hash(h, rc.addr() as *const ()),
            Value::EventLoop(rc) => ptr_hash(h, rc.addr() as *const ()),
            // CPython のオブジェクトは CPython の `hash()`（`__hash__`・定義しないクラスは同じオブジェクトかで・`values_eq` の `==` と対・
            // known_bugs.md の #17）。⚠ 以前は同じオブジェクトかでハッシュしたので、`__eq__` / `__hash__` で等しい別のオブジェクトが辞書で引けなかった
            Value::PyObject(a) => match crate::interpreter::py_interop::py_hash(a) {
                Ok(n) => {
                    h.write_u8(Tag::Python as u8);
                    h.write_i64(n);
                }
                Err(e) => return Err(HashError::Raised(e)),
            },
            Value::NativeFunction(a) => ptr_hash(h, std::sync::Arc::as_ptr(a) as *const ()),
            // ⚠ 同一性（同じ `PtrHandle` か・3-2）。`values_eq` 側も `Arc::ptr_eq`（`hash_eq_identity` が見る）
            Value::Ptr(a) => ptr_hash(h, std::sync::Arc::as_ptr(a) as *const ()),
        }
        Ok(())
    }

    /// インスタンスを `h` に混ぜ込む（[`Self::hash_into`] の `Value::Instance`。`v` は `rc` を包んだ値で、`__hash__` のレシーバ・`d` は中の値の深さ）。
    fn hash_instance_into<H: Hasher>(
        v: &Value,
        rc: &crate::interpreter::InstRef,
        h: &mut H,
        d: u32,
        disp: HashDispatch<'_>,
    ) -> Result<(), HashError> {
        // `object()` はアドレスでハッシュする（タスク 6-10）。`values_eq` が同一性で比べる（写さずに共有するので
        // 同じオブジェクトはいつも同じ `Rc`）のと対。⚠ スレッドへ送る複製は別のオブジェクトになる（`dict_copy_with` が取り直す）。
        match rc.borrow().class().builtin {
            crate::interpreter::BuiltinClass::Ordinary => {}
            crate::interpreter::BuiltinClass::Object => {
                ptr_hash(h, rc.addr() as *const ());
                return Ok(());
            }
            // 唯一の値（`Ellipsis` / `NotImplemented`・タスク 6-11 / 6-12）は種類でハッシュする
            // （`values_eq` が種類で比べるのと対）。
            crate::interpreter::BuiltinClass::Ellipsis => {
                h.write_u8(Tag::Instance as u8);
                h.write(b"\0Ellipsis");
                return Ok(());
            }
            crate::interpreter::BuiltinClass::NotImplemented => {
                h.write_u8(Tag::Instance as u8);
                h.write(b"\0NotImplemented");
                return Ok(());
            }
        }
        // ⚠⚠ `__hash__` の呼び出しはインタプリタを回すので、**借用を解いてから**渡す。
        //    握ったままだと、ハンドラが自分自身を読んだ瞬間に `RefCell` が壊れる。
        let has_dunder = rc.borrow().class().methods.contains_key("__hash__");
        if has_dunder {
            let hv = disp(v)?;
            h.write_u8(Tag::DunderHash as u8);
            h.write_u64(hv);
            return Ok(());
        }
        let inst = rc.borrow();
        if inst.class().enum_of.is_some() {
            // enum のメンバーは `values_eq` が `value` フィールドだけを見る。
            // ⚠ メンバーのクラス名は enum の名前から一意に決まるので、`enum_of` が等しい 2 値は
            //   書き込む名前も等しい（等値の判定とずれない）。
            h.write_u8(Tag::EnumItem as u8);
            h.write(inst.class().name.as_bytes());
            match inst.class().field_index.get("value").and_then(|&i| inst.field_value(i)) {
                Some(val) => Self::hash_into(&val, h, d, disp)?,
                None => h.write_u8(Tag::Absent as u8),
            }
        } else {
            h.write_u8(Tag::Instance as u8);
            h.write(inst.class().name.as_bytes());
            h.write_usize(inst.field_count());
            // ⚠ `values_eq` は未初期化スロット（`None`）も突き合わせるので、こちらも
            //   「無い」ことを混ぜる。片方だけ見ると等値な組でハッシュがずれる。
            for i in 0..inst.field_count() {
                match inst.field_value(i) {
                    Some(val) => Self::hash_into(&val, h, d, disp)?,
                    None => h.write_u8(Tag::Absent as u8),
                }
            }
        }
        Ok(())
    }

    /// 辞書の中身を可換に畳む（順序に依存しない・[`Self::hash_into`] のアーム）。
    fn hash_dict_into<H: Hasher>(
        dict: &crate::interpreter::DictData,
        h: &mut H,
        d: u32,
        disp: HashDispatch<'_>,
    ) -> Result<(), HashError> {
        let mut acc: u64 = 0;
        for (k, val) in dict.all_keys().into_iter().zip(dict.all_items()) {
            // キーと値をまとめて 1 要素として撹拌する（対応関係を保つため）。
            let mut pair = KeyHasher::new();
            Self::hash_into(&k, &mut pair, d, disp)?;
            Self::hash_into(&val, &mut pair, d, disp)?;
            acc ^= scramble(pair.finish());
        }
        h.write_usize(dict.len());
        h.write_u64(acc);
        Ok(())
    }

    /// 集合の要素を順序に依存しない形で `h` に混ぜ込む（`set` / `frozenset`）。
    fn hash_unordered_into<H: Hasher>(items: &[Value], h: &mut H, d: u32, disp: HashDispatch<'_>) -> Result<(), HashError> {
        let mut acc: u64 = 0;
        for x in items {
            acc ^= scramble(sub_hash(x, d, disp)?);
        }
        h.write_usize(items.len());
        h.write_u64(acc);
        Ok(())
    }
}

/// 部分ハッシュ（順序なしの畳み込みで、要素ごとに独立した値が要るとき）。
fn sub_hash(v: &Value, depth: u32, disp: HashDispatch<'_>) -> Result<u64, HashError> {
    if let Some(h) = Interpreter::simple_hash(v) {
        return Ok(h);
    }
    let mut h = KeyHasher::new();
    Interpreter::hash_into(v, &mut h, depth, disp)?;
    Ok(h.finish())
}

/// XOR で畳む前の撹拌（Python の frozenset と同じ形）。
/// 素の XOR は同じ値どうしが打ち消し合うので、1 段混ぜてから畳む。
fn scramble(x: u64) -> u64 {
    ((x ^ 89_869_747) ^ (x << 16)).wrapping_mul(3_644_798_167)
}

/// `f64` を「等値なら同じビット列」に正規化する。
///
/// ⚠ **`-0.0 == 0.0` は真**（IEEE-754）。ビットパターンをそのまま使うと
/// 等値なのにハッシュが違う組が生まれて辞書が壊れる。⇒ `-0.0` は `0.0` に潰す。
/// ⚠ `NaN` は自分自身と等値にならないので、ハッシュの一致を要求されない。
/// ここでは正規形の 1 つに畳む（辞書のキーとしては別途禁止されている）。
fn canonical_f64_bits(f: f64) -> u64 {
    if f == 0.0 {
        0.0f64.to_bits()
    } else if f.is_nan() {
        f64::NAN.to_bits()
    } else {
        f.to_bits()
    }
}

// ---------------------------------------------------------------------------
// 辞書アクセス（ハッシュ + 等値のペアで引く）
// ---------------------------------------------------------------------------

impl Interpreter {
    /// `__hash__` を尊重するハッシュ（[`Interpreter::default_hash`] の動的版）。
    ///
    /// ⚠ `__hash__` は `int` を返す約束。`u64` へはビットをそのまま写す
    /// （負値も一意に写る。ハッシュ値としての意味は変わらない）。
    pub(crate) fn hash_value(&mut self, v: &Value) -> Result<u64, String> {
        if let Some(h) = Self::simple_hash(v) {
            return Ok(h);
        }
        let mut h = KeyHasher::new();
        let mut err: Option<String> = None;
        {
            // ⚠ クロージャの中で `?` が使えないので、エラーを外へ持ち出す。
            let mut disp = |inst: &Value| -> Result<u64, HashError> {
                match self.eval_method_call_evaled(inst.clone(), "__hash__", vec![]) {
                    Ok(Value::Int(n)) => Ok(n as u64),
                    Ok(other) => {
                        if err.is_none() {
                            err = Some(format!(
                                "TypeError: __hash__ should return int, not '{}'",
                                crate::interpreter::ops::typecheck::runtime_type_name(&other)
                            ));
                        }
                        Err(HashError::NeedsDispatch)
                    }
                    Err(e) => {
                        if err.is_none() {
                            err = Some(e);
                        }
                        Err(HashError::NeedsDispatch)
                    }
                }
            };
            match Self::hash_into(v, &mut h, 0, &mut disp) {
                Err(HashError::Raised(m)) if err.is_none() => err = Some(m),
                Err(_) if err.is_none() => err = Some("TypeError: value is not hashable".to_string()),
                _ => {}
            }
        }
        match err {
            Some(e) => Err(e),
            None => Ok(h.finish()),
        }
    }

    /// 辞書から `key` に対応する値を引く。`__hash__` / `__eq__` を尊重する。
    ///
    /// ⚠ 借用は**共有借用のみ**。`__eq__` のハンドラが同じ辞書を読み返しても
    /// 共有どうしなので安全（可変借用を握ると `RefCell` がパニックする）。
    pub(crate) fn dict_get(
        &mut self,
        d: &crate::interpreter::DictRef,
        key: &Value,
    ) -> Result<Option<Value>, String> {
        if let Some(found) = Self::dict_find_simple(d, key) {
            return Ok(found.and_then(|i| d.borrow().value_at(i).map(|v| v.to_value())));
        }
        if let Some(why) = DictData::reject_key(key) {
            return Err(why);
        }
        let hash = self.hash_value(key)?;
        // ⚠ 借用しているのは `d` であって `self` ではないので、クロージャが
        //    `&mut Interpreter` を掴んでよい。これが `raw_entry` を使う理由そのもの。
        let borrowed = d.borrow();
        let me = &mut *self;
        borrowed.get_with(hash, |stored| me.values_eq_key(key, stored))
    }

    /// 整数・文字列のキーの位置（`DictData::find_simple`）。ほかのキーなら `None`。
    /// ⚠ 整数・文字列は `__eq__` / `__hash__` を持たず、キーにできない値（`None`・NaN・`__hash__` の無いクラス）でもない。
    #[inline]
    fn dict_find_simple(d: &crate::interpreter::DictRef, key: &Value) -> Option<Option<usize>> {
        d.borrow().find_simple(KeyRef::of(key))
    }

    /// 辞書の `key` のエントリの位置（`d.pop(k)`・python_builtins_plan.md のタスク 3-6）。`__hash__` / `__eq__` を尊重する。
    /// ⚠ 借用は共有借用のみ（[`Self::dict_get`] と同じ理由）。位置は辞書を書き換えるまで有効。
    pub(crate) fn dict_index(&mut self, d: &crate::interpreter::DictRef, key: &Value) -> Result<Option<usize>, String> {
        if let Some(found) = Self::dict_find_simple(d, key) {
            return Ok(found);
        }
        if let Some(why) = DictData::reject_key(key) {
            return Err(why);
        }
        let hash = self.hash_value(key)?;
        let borrowed = d.borrow();
        let me = &mut *self;
        borrowed.index_of_with(hash, |stored| me.values_eq_dyn(key, stored))
    }

    /// 辞書へ入れる前に、型つきの辞書（`dict[str, int]`）のキーと値の型を確かめてから [`Self::dict_set`]。
    /// `d[k] = v` / `d.update(..)` / `d.setdefault(k, v)` が同じ規則で入れる（タスク 3-6）。
    pub(crate) fn dict_store_checked(&mut self, d: &crate::interpreter::DictRef, key: Value, value: Value) -> Result<(), String> {
        self.check_dict_types(&d.borrow(), &key, &value)?;
        self.dict_set(d, key, value)
    }

    /// 型つきの辞書（`dict[str, int]`）のキーと値の型の検査。⚠ 以前は型名の文字列を 2 つ写してから比べていた。
    fn check_dict_types(&self, d: &DictData, key: &Value, value: &Value) -> Result<(), String> {
        if !Self::value_matches_type(key, &d.key_type) {
            return Err(format!(
                "TypeError: dict key type mismatch: expected '{}', got '{}'",
                crate::module_path::shown_type(&d.key_type),
                self.type_name(key)
            ));
        }
        if !Self::value_matches_type(value, &d.item_type) {
            return Err(format!(
                "TypeError: dict item type mismatch: expected '{}', got '{}'",
                crate::module_path::shown_type(&d.item_type),
                self.type_name(value)
            ));
        }
        Ok(())
    }

    /// 辞書に `key -> value` を入れる（既にあれば更新）。`__hash__` / `__eq__` を尊重する。
    ///
    /// ⚠⚠ **キーは複製して持つ**。呼び出し元の変数と参照を共有したままだと、
    /// あとで中身を書き換えられてハッシュと食い違い、「入れたのに引けない」辞書になる。
    /// Arrow は属性の境界で複製する規則なので、ここもその一適用。
    ///
    /// ⚠⚠ **「引く」と「書く」を借用ごと分ける**。`__eq__` のハンドラが同じ辞書に
    /// 触れる可能性があるので、可変借用を握ったまま等値判定を走らせてはいけない。
    pub(crate) fn dict_set(
        &mut self,
        d: &crate::interpreter::DictRef,
        key: Value,
        value: Value,
    ) -> Result<(), String> {
        self.dict_put(d, key, value, false)
    }

    /// [`Self::dict_set`] で、`keep` なら値を写さない（ほかに持ち主がいないと分かっている値）。
    pub(crate) fn dict_put(
        &mut self,
        d: &crate::interpreter::DictRef,
        key: Value,
        value: Value,
        keep: bool,
    ) -> Result<(), String> {
        let store = |value: Value| if keep { value } else { Self::store_copy(value) };
        if let Some(found) = Self::dict_find_simple(d, &key) {
            let value = store(value);
            let mut dict = d.borrow_mut();
            match found {
                Some(i) => dict.set_at(i, value),
                // 整数・文字列は複製しても同じ値
                None => {
                    let hash = Self::simple_hash(&key).expect("a simple key");
                    dict.push_prehashed(hash, key, value);
                }
            }
            return Ok(());
        }
        // フェーズ 1: 共有借用で位置を引く（ここで `__hash__` / `__eq__` が走りうる）。
        let (hash, idx) = self.dict_place(d, &key)?;
        // フェーズ 2: 可変借用で書く（クロージャを走らせないので再入しない）。
        // ⚠ **キーだけでなく値も複製する**（L4）。共有したままだと
        //    `let a = [1]; d["k"] = a` のあと `d["k"].append(9)` で `a` が変わる。
        let value = store(value);
        match idx {
            Some(i) => d.borrow_mut().set_at(i, value),
            None => d.borrow_mut().push_prehashed(hash, self.copy_for_store(key), value),
        }
        Ok(())
    }

    /// [`Self::dict_set`] と同じで、キーも値も写さない。生成コードの辞書のリテラルが、もう写した値（`mut` の名前は読むときに写す）を入れるのに
    /// 使う（full_compile_plan.md 6-4）。
    pub(crate) fn dict_put_owned(&mut self, d: &crate::interpreter::DictRef, key: Value, value: Value) -> Result<(), String> {
        let (hash, idx) = self.dict_place(d, &key)?;
        match idx {
            Some(i) => d.borrow_mut().set_at(i, value),
            None => d.borrow_mut().push_prehashed(hash, key, value),
        }
        Ok(())
    }

    /// キー `key` のハッシュと、辞書の中の位置（無ければ `None`）。利用者の `__hash__` / `__eq__` を呼ぶ。キーにできない値ならエラー。
    fn dict_place(&mut self, d: &crate::interpreter::DictRef, key: &Value) -> Result<(u64, Option<usize>), String> {
        if let Some(why) = DictData::reject_key(key) {
            return Err(why);
        }
        let hash = self.hash_value(key)?;
        let borrowed = d.borrow();
        let idx = borrowed.index_of_with(hash, |stored| self.values_eq_key(key, stored))?;
        Ok((hash, idx))
    }
}

impl Interpreter {
    /// インタプリタを持たない経路用の挿入（`__hash__` / `__eq__` は**効かない**）。
    ///
    /// 使うのは `py_to_tl` と native ABI コールバックだけ。どちらも Python 側／C 側から
    /// 来た値を積むところで、Arrow のユーザー定義メソッドは絡まない。
    pub(crate) fn dict_set_pure(
        d: &mut DictData,
        key: Value,
        value: Value,
    ) -> Result<(), String> {
        if let Some(why) = DictData::reject_key(&key) {
            return Err(why);
        }
        let hash = Self::default_hash(&key).map_err(HashError::message)?;
        let idx = d.index_of_with(hash, |stored| Self::values_eq_pure(&key, stored))?;
        match idx {
            Some(i) => d.set_at(i, value),
            None => d.push_prehashed(hash, key, value),
        }
        Ok(())
    }

    /// インタプリタを持たない経路用の検索（`__hash__` / `__eq__` は**効かない**）。
    pub(crate) fn dict_get_pure(d: &DictData, key: &Value) -> Result<Option<Value>, String> {
        if let Some(why) = DictData::reject_key(key) {
            return Err(why);
        }
        let hash = Self::default_hash(key).map_err(HashError::message)?;
        d.get_with(hash, |stored| Self::values_eq_pure(key, stored))
    }

    /// 既存の辞書を、キーに `key`・値に `item` を掛けながら複製する。
    ///
    /// ⚠⚠ **ハッシュは取り直す。** `Value::deep_clone` は関数・ジェネレータ等の `Rc` を
    /// 作り直すので、**ポインタでハッシュしている値はハッシュが変わる**。保存済みハッシュを
    /// そのまま持っていくと、複製後の辞書はそのキーで引けなくなる（黙って消えたのと同じ）。
    /// ⚠ `__hash__` を持つインスタンスがキーのときだけは取り直せない（純粋な経路では
    /// 呼べない）ので、保存済みハッシュを引き継ぐ。`__hash__` はフィールドから計算する
    /// ユーザーコードで、複製は構造を保つので実用上は同じ値になる。
    /// ⚠ キーのコピーは、中身まで作り終えてからハッシュを取る（深い値のコピーは中身を後で入れる・`copy_flat`）。
    pub(crate) fn dict_copy_with(src: &DictData, mut key: impl FnMut(&Value) -> Value, item: impl Fn(&Value) -> Value) -> DictData {
        // 値の配列の種類を保つ（2-4 の ③）
        let mut out = DictData::empty_like(src);
        for (hk, v) in src.iter() {
            let new_key = crate::thread_stack::finished(|| key(&hk.key));
            let hash = Self::default_hash(&new_key).unwrap_or(hk.hash);
            out.push_prehashed(hash, new_key, item(&v));
        }
        out
    }
}
