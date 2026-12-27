// value/class_ptr.rs — クラスの型記述子 `ClassDesc` と、それを指す `ClassPtr`（object_memory_plan.md 2-1・D-4・D-12・D-13）。
//
// クラスの同一性（`is` / `isinstance` / `except` の照合・IC のセル・`.arc` のガード）は、以前は通し番号 `class_id` で見ていた。
// この計画で番号をやめ、**型記述子へのポインタ**で見る。インスタンスの先頭のブロックのバイト 8〜15 にこのポインタを置き（`instance::block`）、
// 生成コードはポインタを比べるだけでクラスを確かめる。
//
// ⚠ ポインタの先は `ClassValue`（`Rc` の中身）ではなく、別に作る `ClassDesc`。`ClassValue` は非同期タスクへ送るときに深い
//   コピーを作る（`ClassValue::deep_clone`・中に `Rc` / `Cell` を持つのでスレッドをまたいで共有できない）が、コピーも元と同じ
//   クラスでなければならない（以前はコピーが同じ `class_id` を持っていた）。`ClassDesc` は作った後は変えない（`Sync`）ので、
//   コピーは同じ `ClassPtr` を持つ。
// ⚠ `ClassDesc` は**解放しない**（D-12）: 作るときに `Box::leak` する。IC のセルはクラスを生かさずにポインタを覚えるので、解放した
//   ポインタを別のクラスが使い回すと、セルが誤って当たる。増えるのはクラスの数だけ（REPL の定義し直し・テンプレートの具体化）。
// ⚠ 組み込みのクラス（`ValueError`・`Path` …）は大域を作るたびに `ClassValue` を作り直すので、鍵（名前）ごとに 1 つの型記述子を
//   使い回す（known_bugs.md #30・[`ClassPtr::builtin`]）。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// クラスの型記述子（作った後は変えない・解放しない）。C のレイアウト（object_memory_plan.md D-19・3-19 の ⅰ）: インタープリターなしで
/// インスタンスを作り・捨てるのに要る並びの情報を持つ（後の段で `.arc` の DLL も同じレイアウトの型記述子を持つ）。
///
/// メンバー:
/// - `name_ptr` / `name_len`: 作ったときのクラスの名前（UTF-8・表示とデバッグ用。同一性には使わない・[`ClassDesc::name`]）
/// - `flags`: `DESC_*` のフラグ（組み込みか・並びを持つか・既定値の無いクラスか）
/// - `inst_flags`: インスタンスの flags（`INST_*` の u32・`InstanceData::new_empty` がブロックのバイト 16〜23 へ書く値の元）
/// - `words` / `slots` / `ext`: ブロックの8 バイト単位の数・スロットの数（raw レイアウトのクラスは 0）・プレフィックスの前のビット列の 8 バイト単位の数
/// - `slot_descs`: スロットのレイアウト（`slots` 個の [`super::SlotDesc`]・空なら null）
/// - `ancestors` / `n_ancestors`: 先祖（基の trait・protocol・組み込みの例外の階層・`object`）の並び（`n_ancestors` 個の u64・空なら
///   null・[`ancestor_entry`] の形・object_memory_plan.md 3-20 の ⅳ・D-22）。`except E` は「E の型記述子か、先祖に E が載るか」で照らす
/// - `builtin_index`: 組み込みの型記述子の表（[`builtin_desc_names`]）の番号 + 1（表に無ければ 0）
///
/// レイアウトのスロット（`inst_flags` から後）は `flags` に [`DESC_LAYOUT`] があるときだけ意味を持つ（`class` の定義で作った型記述子・
/// [`ClassPtr::new_class`]）。ほかの型記述子（組み込み・enum・`new_type` の包み・Python のクラスの包みなど）はレイアウトを持たず、
/// インスタンスはクラスから並びを求める。
///
/// ⚠ 64 バイト境界に置く（下位 6 bit が 0）。IC のセルはポインタを詰めて覚える（[`ClassPtr::ic_key`]・型の判定の覚え）。
/// ⚠ レイアウト（スロットの順と大きさ）を変えたら、`.arc` の生成コードが出す型記述子も合わせ（`llvm_codegen::class_descs`・3-19 の ⅲ）、
///   `arc_format::OBJECT_LAYOUT` を上げる（古い DLL の型記述子を新しいレイアウトで読まない）。
#[repr(C, align(64))]
#[derive(Debug)]
pub struct ClassDesc {
    pub name_ptr: *const u8,
    pub name_len: u64,
    pub flags: u64,
    pub inst_flags: u64,
    pub words: u64,
    pub slots: u64,
    pub ext: u64,
    pub slot_descs: *const super::SlotDesc,
    pub ancestors: *const u64,
    pub n_ancestors: u64,
    pub builtin_index: u64,
}

/// 先祖の配列の 1 つ（[`ClassDesc::ancestors`]）: 組み込みの型記述子は `(表の番号 << 1) | 1`（[`ANCESTOR_BUILTIN`]・DLL はコンパイル時に
/// 組み込みの型記述子のポインタを知らないので番号で指す・D-23）、ほかは型記述子のポインタ（64 バイト境界なので下位 bit は 0）。
/// 例: `ancestor_entry(ClassPtr::builtin("Exception"))` は `(番号 << 1) | 1`、`ancestor_entry(trait の型記述子)` はポインタ。
pub fn ancestor_entry(p: ClassPtr) -> u64 {
    match p.0.builtin_index {
        0 => p.addr() as u64,
        i => ((i - 1) << 1) | ANCESTOR_BUILTIN,
    }
}

/// [`ancestor_entry`] の、組み込みの型記述子の番号のフラグ。
pub const ANCESTOR_BUILTIN: u64 = 1;

/// 組み込みの型記述子の表の名前の配列（番号は位置・3-20 の ⅳ・D-23）: `object`・`Error` trait・組み込みの例外
/// （`type_check::names::BUILTIN_EXCEPTIONS` の順）・`builtins.ars` の protocol（宣言の順）。
/// ⚠ 生成コード（`.arc` の DLL の先祖の配列）がこの番号を持つ。レイアウトを変えたら `arc_format::OBJECT_LAYOUT` を上げること。
pub fn builtin_desc_names() -> &'static [&'static str] {
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut v: Vec<&'static str> = vec!["object", "Error"];
        v.extend(crate::type_check::names::BUILTIN_EXCEPTIONS.iter().map(|(n, _)| *n));
        for d in crate::type_check::builtins::type_decls() {
            if let crate::ast::Stmt::ProtocolDef { name, .. } = d {
                v.push(Box::leak(name.clone().into_boxed_str()));
            }
        }
        v
    })
}

/// 組み込みの型記述子の表での `name` の番号（[`builtin_desc_names`]）。
pub fn builtin_desc_index(name: &str) -> Option<usize> {
    builtin_desc_names().iter().position(|n| *n == name)
}

/// [`ClassDesc::flags`]: 組み込みのクラス（[`ClassPtr::builtin`] が作った）。
pub const DESC_BUILTIN: u64 = 1;
/// [`ClassDesc::flags`]: レイアウトのスロット（`inst_flags` から後）を持つ（[`ClassPtr::new_class`]）。
pub const DESC_LAYOUT: u64 = 2;
/// [`ClassDesc::flags`]: フィールドの既定値を持たない（空のインスタンスに格納する値が無い・3-19 の ⅳ で型記述子だけから作れる条件の 1 つ）。
pub const DESC_NO_DEFAULTS: u64 = 4;
/// [`ClassDesc::flags`]: trait の型記述子（`Value::Trait`・インスタンスは無い・object_memory_plan.md 3-20 の ⅲ・D-22）。
pub const DESC_TRAIT: u64 = 8;
/// [`ClassDesc::flags`]: protocol の型記述子（`Value::Protocol`・インスタンスは無い・3-20 の ⅲ）。
pub const DESC_PROTOCOL: u64 = 16;

// SAFETY: 型記述子は作った後に書かない。ポインタの先（名前・スロットのレイアウト）も作った後に書かず、解放しない（`Box::leak` か DLL の定数）
unsafe impl Sync for ClassDesc {}
unsafe impl Send for ClassDesc {}

impl ClassDesc {
    /// 名前だけを持つ型記述子（レイアウトを持たない）。名前は解放しない（型記述子と同じ）。
    fn named(name: &str, flags: u64) -> ClassDesc {
        let name: &'static str = Box::leak(name.into());
        ClassDesc {
            name_ptr: name.as_ptr(),
            name_len: name.len() as u64,
            flags,
            inst_flags: 0,
            words: 0,
            slots: 0,
            ext: 0,
            slot_descs: std::ptr::null(),
            ancestors: std::ptr::null(),
            n_ancestors: 0,
            builtin_index: 0,
        }
    }

    /// 先祖の配列（[`ancestor_entry`] の形・null なら空）。
    pub fn ancestor_list(&self) -> &[u64] {
        if self.ancestors.is_null() {
            return &[];
        }
        // SAFETY: null でない `ancestors` は `n_ancestors` 個の配列で、作った後に書かず解放しない（`Box::leak` か DLL の定数）
        unsafe { std::slice::from_raw_parts(self.ancestors, self.n_ancestors as usize) }
    }

    /// 作ったときのクラスの名前。
    pub fn name(&self) -> &str {
        // SAFETY: 名前は作った後に書かず、解放しない UTF-8（`named` が `&str` から作る・DLL の型記述子は生成コードが UTF-8 で出す）
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.name_ptr, self.name_len as usize)) }
    }

    /// スロットのレイアウト（`slot_descs` の `slots` 個・null なら空）。
    pub fn slot_list(&self) -> &[super::SlotDesc] {
        if self.slot_descs.is_null() {
            return &[];
        }
        // SAFETY: null でない `slot_descs` は `slots` 個のレイアウトで、作った後に書かず解放しない（`new_class` の `Box::leak` か DLL の定数）
        unsafe { std::slice::from_raw_parts(self.slot_descs, self.slots as usize) }
    }

    /// `class` の定義（名前 `name`・型記述子のほかを埋め終えたクラス）が作る型記述子と、フラグとレイアウトが同じか（[`ClassPtr::new_class`] と
    /// 同じ値を持つか）。DLL の型記述子を `class` の定義に使ってよいかを決める（3-19 の ⅲ）。
    pub fn agrees_with(&self, name: &str, class: &super::ClassValue, ancestors: &[u64]) -> bool {
        let (flags, shape) = class_layout(class);
        self.name() == name
            && self.ancestor_list() == ancestors
            && self.flags == flags
            && self.inst_flags == u64::from(shape.inst_flags)
            && self.words == shape.words as u64
            && self.slots == shape.slots as u64
            && self.ext == shape.ext as u64
            && self.slot_list() == &class.slot_descs[..]
    }
}

/// `class` の定義の型記述子のフラグとレイアウト（[`ClassPtr::new_class`] と [`ClassDesc::agrees_with`] の 1 つの定義）。
fn class_layout(class: &super::ClassValue) -> (u64, super::InstanceShape) {
    let flags = DESC_LAYOUT | if class.field_defaults.is_empty() { DESC_NO_DEFAULTS } else { 0 };
    (flags, super::instance_shape(class))
}

thread_local! {
    /// 読み込み中の `.arc` の DLL が出したクラスの型記述子（モジュールの大域の番号 → クラスの名前 → 型記述子のポインタ）。モジュールの本体を
    /// 走らせる間だけ積む（[`push_module_descs`]・import の中の import のために積み重ねる）。
    static MODULE_DESCS: RefCell<Vec<(u32, HashMap<String, usize>)>> = const { RefCell::new(Vec::new()) };
}

/// DLL の型記述子のうち、`class` の定義が既に使ったもの（同じ型記述子を 2 つの定義が使えば同じクラスになってしまう）。
static CLAIMED: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();

/// [`push_module_descs`] が積んだ型記述子の表。落とすと降ろす。
#[must_use]
pub(crate) struct ModuleDescs(bool);

impl Drop for ModuleDescs {
    fn drop(&mut self) {
        if self.0 {
            MODULE_DESCS.with(|m| m.borrow_mut().pop());
        }
    }
}

/// 大域 `globals` のモジュールの本体を走らせる間、DLL のクラスの型記述子 `descs`（名前 → ポインタ）を引けるようにする（3-19 の ⅲ）。
/// 戻り値を落とすまで有効（積んだ順の逆に落とすこと）。
///
/// 例: `let descs = push_module_descs(globals, dll_class_descs(..));`（`exec/native_module.rs`）
pub(crate) fn push_module_descs(globals: u32, descs: HashMap<String, usize>) -> ModuleDescs {
    if descs.is_empty() {
        return ModuleDescs(false);
    }
    MODULE_DESCS.with(|m| m.borrow_mut().push((globals, descs)));
    ModuleDescs(true)
}

/// 大域 `globals` で走る `class` の定義（名前 `name`・型記述子のほかを埋め終えたクラス）に、読み込み中の DLL の型記述子を使えるか。使えるのは、
/// DLL が同じ名前の型記述子を出し、フラグとレイアウトが同じで（[`ClassDesc::agrees_with`]）、まだどの定義も使っていないとき。
/// `ancestors` は `class` の先祖の配列（[`ClassPtr::new_class`] に渡すものと同じ・3-20 の ⅳ）。
pub(crate) fn module_desc_for(globals: u32, name: &str, class: &super::ClassValue, ancestors: &[u64]) -> Option<ClassPtr> {
    let p = module_desc_named(globals, name)?;
    if p.0.flags & (DESC_TRAIT | DESC_PROTOCOL) != 0 || !p.desc().agrees_with(name, class, ancestors) {
        return None;
    }
    claim(p)
}

/// 大域 `globals` で走る `trait`（`protocol` なら protocol）の定義 `name` に、読み込み中の DLL の trait の型記述子を使えるか（3-20 の ⅳ）。
/// 使えるのは、DLL が同じ名前の trait（protocol）の型記述子を出し、まだどの定義も使っていないとき。
pub(crate) fn module_trait_desc_for(globals: u32, name: &str, protocol: bool) -> Option<ClassPtr> {
    let p = module_desc_named(globals, name)?;
    let kind = if protocol { DESC_PROTOCOL } else { DESC_TRAIT };
    if p.0.flags != kind || p.0.n_ancestors != 0 {
        return None;
    }
    claim(p)
}

/// 読み込み中の DLL が大域 `globals` のモジュールに出した、名前 `name` の型記述子。
fn module_desc_named(globals: u32, name: &str) -> Option<ClassPtr> {
    let addr = MODULE_DESCS.with(|m| m.borrow().iter().rev().find(|(g, _)| *g == globals).and_then(|(_, d)| d.get(name).copied()))?;
    // SAFETY: ポインタは読み込んだ DLL の型記述子（`dll_class_descs` が DLL を解放しないようにした）
    unsafe { ClassPtr::from_addr(addr) }
}

/// DLL の型記述子 `p` を 1 つの定義が使う（2 つ目の定義には使わせない）。
fn claim(p: ClassPtr) -> Option<ClassPtr> {
    CLAIMED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).insert(p.addr()).then_some(p)
}

/// ポインタ `addr` の DLL の型記述子を、`class` / `trait` / `protocol` の定義が使ったか（[`claim`] 済みか）。使っていなければ、その名前の
/// クラスは実行時が作った別の型記述子を持つので、DLL の型記述子のポインタでは照らせない（生成コードの `except E`・3-20 の ⅴ）。
pub fn is_claimed(addr: usize) -> bool {
    CLAIMED.get().is_some_and(|c| c.lock().unwrap_or_else(|e| e.into_inner()).contains(&addr))
}

/// クラスの型記述子へのポインタ。クラスの同一性はこれで決まる（同じ型記述子を指せば同じクラス）。
///
/// メンバー:
/// - `0`（`&'static ClassDesc`・private）: 指す型記述子（解放しない）
///
/// 関数:
/// - [`Self::new_user`]: 利用者のクラス（定義ごとに新しい型記述子）
/// - [`Self::builtin`]: 組み込みのクラス（鍵ごとに 1 つ）
/// - [`Self::addr`]: ポインタ（ブロックのバイト 8〜15・ガードのセル・表の鍵）
/// - [`Self::ic_key`]: 属性の IC のセルに詰める鍵（ポインタを 64 で割ったもの）
/// - [`Self::is_builtin`] / [`Self::from_addr`]
///
/// 例:
/// ```ignore
/// let a = ClassPtr::new_user("Vec3");
/// let b = a;                         // コピーも同じクラス
/// assert_eq!(a, b);
/// assert_ne!(a, ClassPtr::new_user("Vec3"));   // 同じ名前でも定義が違えば別のクラス
/// assert_eq!(ClassPtr::builtin("ValueError"), ClassPtr::builtin("ValueError"));
/// ```
#[derive(Clone, Copy)]
pub struct ClassPtr(&'static ClassDesc);

impl ClassPtr {
    /// 利用者のクラス（`class` の定義・テンプレートの具体化・enum・`new_type`・Python のクラスの包みなど）の新しい型記述子を作る。
    /// 定義を実行するたびに呼ぶ（同じ名前でも別のクラス）。
    pub fn new_user(name: impl AsRef<str>) -> ClassPtr {
        ClassPtr(Box::leak(Box::new(ClassDesc::named(name.as_ref(), 0))))
    }

    /// `class` の定義で作るクラスの新しい型記述子（レイアウトを持つ・3-19 の ⅰ）。`class` は型記述子のほかを埋め終えたクラス（型記述子のスロットは見ない）。
    /// 並びは [`super::instance_shape`] で求める（インスタンスの生成が型記述子から読む値と、クラスから求める値は同じ 1 つの関数）。
    /// `ancestors` は先祖の配列（[`ancestor_entry`] の形・3-20 の ⅳ）。
    pub fn new_class(name: impl AsRef<str>, class: &super::ClassValue, ancestors: &[u64]) -> ClassPtr {
        let (flags, shape) = class_layout(class);
        let slot_descs: &'static [super::SlotDesc] = Box::leak(class.slot_descs.to_vec().into_boxed_slice());
        let mut d = ClassDesc::named(name.as_ref(), flags);
        if !ancestors.is_empty() {
            let a: &'static [u64] = Box::leak(ancestors.to_vec().into_boxed_slice());
            d.ancestors = a.as_ptr();
            d.n_ancestors = a.len() as u64;
        }
        d.inst_flags = u64::from(shape.inst_flags);
        d.words = shape.words as u64;
        d.slots = shape.slots as u64;
        d.ext = shape.ext as u64;
        d.slot_descs = if slot_descs.is_empty() { std::ptr::null() } else { slot_descs.as_ptr() };
        ClassPtr(Box::leak(Box::new(d)))
    }

    /// trait（`protocol` なら protocol）の定義の新しい型記述子（レイアウトを持たない）。定義を実行するたびに呼ぶ（同じ名前でも別の trait・
    /// 3-20 の ⅲ）。
    pub fn new_trait(name: impl AsRef<str>, protocol: bool) -> ClassPtr {
        let flags = if protocol { DESC_PROTOCOL } else { DESC_TRAIT };
        ClassPtr(Box::leak(Box::new(ClassDesc::named(name.as_ref(), flags))))
    }

    /// クラス `parent` から作った `new_type` のクラスの新しい型記述子（レイアウトを持たない）。`parent` の先祖の配列（実装した trait・例外の
    /// `Exception` と `BaseException`・`object`）を引き継ぐ。⚠ 以前は先祖が空で、例外のクラスの `new_type` は `except Exception` でも
    /// 捕まらなかった（open_bugs.md の #85・2026-12-23）。`parent` 自身は載せない（`x is 親` は `ClassValue::is_new_type_of` で照らす。
    /// 先祖の配列は、オーバーロードの選択など「変えずに渡せるか」の照合にも使う）。
    pub fn new_type_of(name: impl AsRef<str>, parent: ClassPtr) -> ClassPtr {
        let mut d = ClassDesc::named(name.as_ref(), 0);
        (d.ancestors, d.n_ancestors) = (parent.0.ancestors, parent.0.n_ancestors);
        ClassPtr(Box::leak(Box::new(d)))
    }

    /// 作りかけのクラスに置いておく型記述子（[`Self::new_class`] で置き換える前・どのクラスの型記述子でもない）。
    pub fn placeholder() -> ClassPtr {
        const NAME: &str = "<class being defined>";
        static PLACEHOLDER: ClassDesc = ClassDesc {
            name_ptr: NAME.as_ptr(),
            name_len: NAME.len() as u64,
            flags: 0,
            inst_flags: 0,
            words: 0,
            slots: 0,
            ext: 0,
            slot_descs: std::ptr::null(),
            ancestors: std::ptr::null(),
            n_ancestors: 0,
            builtin_index: 0,
        };
        ClassPtr(&PLACEHOLDER)
    }

    /// 型記述子（作った後は変えない・解放しない）。
    #[inline(always)]
    pub fn desc(self) -> &'static ClassDesc {
        self.0
    }

    /// 組み込みのクラスの型記述子。**鍵ごとにプロセスで 1 つ**（スレッドもモジュールも同じ型記述子）。
    ///
    /// 組み込みのクラスは大域を作るたびに作り直す（`builtin_global_scope`）ので、作るたびに新しい型記述子にすると、モジュールの中で
    /// 出した `ValueError` と本体の `ValueError` が別のクラスになる（known_bugs.md #30）。同じ鍵のクラスはどれも同じ関数が作る
    /// 同じ形なので、型記述子を共有してもフィールドのレイアウトは食い違わない。
    pub fn builtin(key: &str) -> ClassPtr {
        Self::builtin_with(key, DESC_BUILTIN)
    }

    /// 組み込みの trait（`Error`）か protocol（`builtins.ars` の `Iterable` …）の型記述子。[`Self::builtin`] と同じく鍵ごとにプロセスで 1 つ
    /// （3-20 の ⅲ）。
    pub fn builtin_trait(key: &str, protocol: bool) -> ClassPtr {
        Self::builtin_with(key, DESC_BUILTIN | if protocol { DESC_PROTOCOL } else { DESC_TRAIT })
    }

    /// 組み込みの型記述子の表（鍵 → 型記述子）を引き、無ければフラグ `flags` で作る。
    /// ⚠ 同じ鍵を違うフラグで引くのはエラー（組み込みのクラスと trait / protocol の名前は重ならない）。
    fn builtin_with(key: &str, flags: u64) -> ClassPtr {
        static TABLE: OnceLock<Mutex<HashMap<String, ClassPtr>>> = OnceLock::new();
        let mut table = TABLE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&p) = table.get(key) {
            debug_assert_eq!(p.0.flags, flags, "the built-in descriptor `{key}` was made with other flags");
            return p;
        }
        let mut d = ClassDesc::named(key, flags);
        d.builtin_index = builtin_desc_index(key).map_or(0, |i| i as u64 + 1);
        // 組み込みの例外は階層の先祖（`Error` trait と基の例外・`OSError` の別名）と `object`。番号で持つので、ほかの組み込みの
        // 型記述子を作らない（表の鍵を握ったまま作り直さない）
        if flags == DESC_BUILTIN && crate::type_check::names::BUILTIN_EXCEPTIONS.iter().any(|(n, _)| *n == key) {
            let mut a: Vec<u64> = crate::type_check::names::builtin_exception_bases(key, true)
                .iter()
                .chain(std::iter::once(&"object".to_string()))
                .map(|b| {
                    let i = builtin_desc_index(b).unwrap_or_else(|| panic!("the base `{b}` of `{key}` is a built-in descriptor"));
                    ((i as u64) << 1) | ANCESTOR_BUILTIN
                })
                .collect();
            a.dedup();
            let a: &'static [u64] = Box::leak(a.into_boxed_slice());
            d.ancestors = a.as_ptr();
            d.n_ancestors = a.len() as u64;
        }
        let p = ClassPtr(Box::leak(Box::new(d)));
        table.insert(key.to_string(), p);
        p
    }

    /// このクラスの型記述子が `target` か、先祖に `target` が載るか（`except target` の照合・3-20 の ⅳ・D-22）。
    pub fn is_or_descends(self, target: ClassPtr) -> bool {
        self.is_or_descends_entry(ancestor_entry(target))
    }

    /// [`Self::is_or_descends`] を、`target` の代わりにその先祖の配列の 1 つ（[`ancestor_entry`] の形）で照らす。生成コードの
    /// `except E` がコンパイル時に決めた `E`（DLL の型記述子のポインタか組み込みの番号）を渡す（3-20 の ⅴ・D-23）。
    pub fn is_or_descends_entry(self, entry: u64) -> bool {
        let own = match self.0.builtin_index {
            0 => self.addr() as u64,
            i => ((i - 1) << 1) | ANCESTOR_BUILTIN,
        };
        own == entry || self.0.ancestor_list().contains(&entry)
    }

    /// 組み込みの型記述子の表の `index` 番の型記述子（[`builtin_desc_names`]・trait / protocol / クラスのフラグは名前から決める）。
    pub fn builtin_by_index(index: usize) -> Option<ClassPtr> {
        let name = *builtin_desc_names().get(index)?;
        Some(match name {
            "Error" => Self::builtin_trait(name, false),
            n if crate::type_check::builtins::type_decls()
                .iter()
                .any(|d| matches!(d, crate::ast::Stmt::ProtocolDef { name, .. } if name == n)) =>
            {
                Self::builtin_trait(name, true)
            }
            n => Self::builtin(n),
        })
    }

    /// 作ったときの名前（[`ClassDesc::name`]・型記述子は解放しないので `'static`）。
    #[inline]
    pub fn name(self) -> &'static str {
        self.0.name()
    }

    /// ポインタ（0 にはならない）。インスタンスのブロックのバイト 8〜15・`.arc` のガードのセル・クラスごとの表の鍵に使う。
    #[inline(always)]
    pub fn addr(self) -> usize {
        self.0 as *const ClassDesc as usize
    }

    /// 属性の IC のセル（`ast::AttrCache`）に詰める鍵。ポインタを 64 で割ったもの（型記述子は 64 バイト境界なので、別のクラスは
    /// 別の鍵）。
    /// ⚠ [`crate::ast::AttrCache::KEY_BITS`] bit に収まらない鍵（ポインタが 2^47 以上）は、詰めるとき（`AttrCache::pack`）に
    ///   断る（そのクラスでは IC を埋めない・毎回低速パス）。照合（`AttrCache::probe`）は詰めた値の鍵の部分（`KEY_BITS` bit）と
    ///   比べるので、収まらない鍵はどのセルとも一致しない。⇒ ここでは範囲を確かめない（照合の高速パスに分岐を足さない）。
    ///
    /// 例: `cache.fill(cls.desc.ic_key(), idx, access)`
    #[inline(always)]
    pub fn ic_key(self) -> u64 {
        (self.addr() >> 6) as u64
    }

    /// 組み込みのクラス（[`Self::builtin`]）か。
    #[inline]
    pub fn is_builtin(self) -> bool {
        self.0.flags & DESC_BUILTIN != 0
    }

    /// ポインタ `addr` の型記述子（[`Self::addr`] が返した値・ブロックのバイト 8 から読んだ値）。0 は `None`。
    ///
    /// # Safety
    /// `addr` は 0 か、[`Self::addr`] が返した値であること（型記述子は解放しないので、一度返したポインタはずっと有効）。
    #[inline]
    pub unsafe fn from_addr(addr: usize) -> Option<ClassPtr> {
        // SAFETY: 関数の契約
        (addr != 0).then(|| ClassPtr(unsafe { &*(addr as *const ClassDesc) }))
    }
}

impl PartialEq for ClassPtr {
    #[inline(always)]
    fn eq(&self, other: &ClassPtr) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}
impl Eq for ClassPtr {}

impl std::hash::Hash for ClassPtr {
    /// ポインタを 64 で割った値を 8 バイトで書く（型記述子は 64 バイト境界なので下位 6 bit がいつも 0。そのまま書くと、FxHash
    /// （`interpreter::ClassMap`）の下位 bit が偏り、表の桶が 64 個に 1 個しか使われない）。
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        h.write_u64((self.addr() >> 6) as u64)
    }
}

impl std::fmt::Debug for ClassPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClassPtr({} @ {:#x})", self.0.name(), self.addr())
    }
}

#[cfg(test)]
#[path = "class_ptr/tests.rs"]
mod tests;
