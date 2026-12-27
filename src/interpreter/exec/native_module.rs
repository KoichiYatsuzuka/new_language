// exec/native_module.rs — `.arc` / `import[rs]` の DLL の関数とクラスを、モジュールの本体が定義したときに結び付ける。
//
// モジュールの DLL を開いたら（[`Interpreter::open_module_dll`]）、本体を走らせる間だけ `Interpreter::native_defs` に積む。本体の `fn` / `class`
// の定義はここから自分の入口を引く:
// - `fn`  … 関数の値の `FnValue::native`（[`Interpreter::native_fn_cell`]）。VM の呼び出しの汎用の経路（`call_value_evaled`）と、
//   コンパイル済みコードの呼び出し（`ar_call_fn`）が使う。VM の速い経路はバイトコードに変換済みの関数だけを扱うので、ここへは来ない
// - `class` … メソッドの表（[`Interpreter::bind_native_methods`]）
// - どちらも、関数の値の `FnValue::closure`（[`Interpreter::native_top_body`]・[`Interpreter::native_method_body`]）。上の 2 つを通らない
//   呼び出し（多重定義の振り分け・装飾した関数・`sorted(key=)` など）が、束縛の後で VM の本体の代わりに走らせる
//
// ⚠ 以前は本体を走らせ終えてから、名前空間のメンバーを名前だけで DLL の関数に置き換えていた。そのため、装飾子のついた関数が
//   装飾の無い関数に戻り、本体の最上位の文が呼ぶ関数は VM で走っていた（full_compile_plan.md 2-2）。
// `gen` の定義は、値の `GeneratorFnValue::closure` に入口（`_gen`）を入れるだけ（どの呼び出しも値を通る・`native_api::gen_frames`）。入口の `.arc`
// （[`Interpreter::begin_entry_native`]）も同じ仕組みを使う。

use crate::ast::{Param, Stmt};
use crate::interpreter::{Interpreter, NativeFnRef};
use std::sync::Arc;

/// 関数の値が持つ、コンパイル済みの入口の置き場（`FnValue::native`）。
type NativeCell = std::cell::OnceCell<Arc<NativeFnRef>>;

#[cfg(feature = "native")]
mod bound {
    use super::*;
    use crate::interpreter::native_api::{ErrSlot, TlBlockEntry, TlEntry};
    use crate::interpreter::value::{push_module_descs, ModuleDescs};
    use crate::interpreter::{NativeLibWrapper, PtrParam, Value};
    use crate::partial_compiler::llvm_codegen::{
        detached_symbol, dll_symbol, extern_fns::stale_extern, method_symbol, public_names::symbol_head,
    };
    use crate::partial_compiler::{ModuleNative, NativePayload};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::AtomicUsize;

    /// 開いて初期化したモジュールの DLL。
    pub(crate) struct ModuleDll {
        lib: Arc<NativeLibWrapper>,
        path: PathBuf,
        /// `import[rs]` の中継か（`NativeFnRef::from_rust`）
        from_rust: bool,
    }

    /// 本体を走らせている間の、モジュールの DLL とその大域の番号（`Interpreter::native_defs`）。
    pub(crate) struct NativeDefs {
        dll: ModuleDll,
        globals: u32,
        /// 本体が今までに定義した最上位の `fn` / `gen` の数（名前 → 数・[`Interpreter::native_top_body`]）
        defined: std::cell::RefCell<HashMap<String, usize>>,
    }

    impl NativeDefs {
        /// DLL の記号 `name` のポインタ（無ければ 0）。
        ///
        /// # Safety
        /// `T` は記号の実際の型（関数ポインタ）であること。
        unsafe fn symbol<T: Copy>(&self, name: &str) -> Option<T> {
            self.dll.lib.symbol::<T>(name).ok()
        }

        /// 記号 `symbol` の定義のうち、同じ名前で `nth` 番目に書いたものの機械語の本体。名前で 1 つに決まる定義は `symbol` そのもの、ほか
        /// （多重定義・装飾子つきなど）は `detached_symbol` の記号を持つ。コンパイルの対象外なら `None`。
        fn body_of(&self, symbol: &str, nth: usize, is_gen: bool) -> Option<Rc<crate::interpreter::NativeClosure>> {
            let suffix = if is_gen { "gen" } else { "tl" };
            [dll_symbol(&detached_symbol(symbol, nth)), dll_symbol(symbol)].iter().find_map(|name| {
                // SAFETY: どちらの入口もポインタとして覚えるだけ（呼ぶ側が `fn` か `gen` かで型を決める）
                let entry = unsafe { self.symbol::<TlEntry>(&format!("{name}_{suffix}")) }?;
                Some(Rc::new(crate::interpreter::NativeClosure::machine(entry as usize, Vec::new())))
            })
        }

        /// 関数 `name` の入口。DLL が持たない（コンパイルの対象外）か、名前で 1 つに決まらない（[`Self::body_of`] が引く）なら `None`。
        fn fn_ref(&self, name: &str, params: &[Param], return_type: Option<&str>) -> Option<Arc<NativeFnRef>> {
            let symbol = dll_symbol(name);
            // SAFETY: `_tl` は今の exe が書いた生成コード・中継の入口（`TlEntry`）
            let entry = unsafe { self.symbol::<TlEntry>(&format!("{symbol}_tl")) }?;
            // typed の入口（`{name}_typed`）はシグネチャが全部プリミティブのときだけ探す
            let typed = Interpreter::build_typed_sig(params, return_type).and_then(|sig| {
                type Typed = unsafe extern "C-unwind" fn(*const u64, *mut u64, *mut ErrSlot) -> u32;
                // SAFETY: 上と同じ（統一 typed ABI の入口）
                unsafe { self.symbol::<Typed>(&format!("{symbol}_typed")) }.map(|f| (f as usize, sig))
            });
            let (typed_ptr, typed_sig) = typed.map_or((0, None), |(p, sig)| (p, Some(sig)));
            Some(Arc::new(NativeFnRef {
                lib_path: self.dll.path.clone(),
                fn_name: name.to_string(),
                n_params: params.len(),
                min_params: params.len(),
                param_defaults: Vec::new(),
                param_mutabilities: params.iter().map(|p| p.mutable).collect(),
                ptr_params: vec![PtrParam::None; params.len()],
                cached_fn_ptr: AtomicUsize::new(entry as usize),
                typed_fn_ptr: AtomicUsize::new(typed_ptr),
                typed_sig,
                unavailable: None,
                globals: Some(self.globals),
                from_rust: self.dll.from_rust,
            }))
        }
    }

    impl Interpreter {
        /// `.arc` に埋め込んだ DLL を開いて初期化する。`stem` は DLL の名前の頭、`what` はエラーに出すモジュールの名前。`from_memory` は
        /// メモリから読み込むか（[`Self::load_module_dll`]）。
        ///
        /// 開けなければ、理由を標準エラーに出して `Ok(None)`（本体は VM で走る）。単独で動くプログラム（`native_required`）では
        /// `Err`: 機械語で動くはずのモジュールが黙って VM で動かないようにする（full_compile_plan.md 2-4）。
        fn open_module_dll(
            &mut self,
            stem: &str,
            what: &str,
            native: ModuleNative,
            from_memory: bool,
            body: &[Stmt],
        ) -> Result<Option<ModuleDll>, String> {
            match self.load_module_dll(stem, native, from_memory, body) {
                Ok(dll) => Ok(Some(dll)),
                Err(e) if self.native_required => {
                    Err(format!("NativeLoadError: cannot load the compiled code of '{what}': {e}"))
                }
                Err(e) => {
                    eprintln!("NativeLoad(DLL): '{what}': {e}");
                    Ok(None)
                }
            }
        }

        /// モジュールの機械語を読み込んで初期化する。
        ///
        /// - `from_memory` なら（`.arc` の生成コード）、ファイルを残さずにメモリから読み込む（[`load_from_memory`]・full_compile_plan.md
        ///   4-3・7-4・D-8）。名前（`native_libs` の鍵・エラーの表示）は `<memory>\<stem>_tl_<中身のハッシュ>.dll`。`AR_NATIVE_FROM_FILE=1` なら
        ///   下と同じくファイルから読む
        /// - この exe に直接リンクしてあれば（6-7）、読み込むものは無い。名前は `<linked>\<モジュール>.obj`
        /// - そうでなければ（`import[rs]` の中継は TLS を使う）、一時ディレクトリに置いて OS のローダーで読む。同じ中身の DLL が置いてあれば
        ///   書き直さない（書き直すと読み込みのたびに検査を受ける・copy_alloc_speed_plan.md 7-8）
        ///
        /// 生成コードが直接呼ぶ import 先の関数の宣言が、モジュールの本体 `body` の今の import 先と違えばエラー（`llvm_codegen::extern_fns`・5-8）。
        fn load_module_dll(&mut self, stem: &str, native: ModuleNative, from_memory: bool, body: &[Stmt]) -> Result<ModuleDll, String> {
            let prefix = format!("{stem}_tl");
            let head = native.module.as_deref().map(symbol_head).unwrap_or_default();
            if let NativePayload::Dll(bytes) = &native.payload {
                crate::native_target::check(bytes)?;
            }
            let (lib, path) = match native.payload {
                NativePayload::Linked => {
                    let name = format!("{}.obj", native.module.as_deref().unwrap_or(stem));
                    (NativeLibWrapper::linked(head), Path::new("<linked>").join(name))
                }
                NativePayload::Dll(bytes) if from_memory && !crate::partial_compiler::native_from_file() => {
                    load_from_memory(&prefix, &bytes, head)?
                }
                NativePayload::Dll(bytes) => {
                    let path = crate::partial_compiler::materialize_native_lib(&prefix, &bytes)
                        .map_err(|e| format!("cannot write temp DLL: {e}"))?;
                    // SAFETY: 今の exe か、版の合う arrow が作った DLL（`.arc` の版は読み込みの前に照らした）
                    let lib = unsafe { libloading::Library::new(&path) }.map_err(|e| load_error(&e))?;
                    (NativeLibWrapper::from_file(lib, head), path)
                }
            };
            // 診断 `AR_CB_COUNT`（object_memory_plan.md 3-15）: 回数の表を覚える
            crate::cb_count::register(&path, &lib);
            Self::init_native_lib(&lib, &path)?;
            if let Some(path) = stale_extern(&dll_names(&lib, "ar_externs"), body) {
                return Err(format!(
                    "it was compiled against another version of the module it imports: the declaration of '{path}' has changed; \
                     recompile it with `arrow --compile`"
                ));
            }
            if let Some(file) = &native.file {
                register_src_names(&lib, file);
            }
            let lib = Arc::new(lib);
            self.native_libs.insert(path.clone(), lib.clone());
            // メモリから読まないのは `import[rs]` の中継だけ（[`Self::open_imported_dll`]）
            Ok(ModuleDll { lib, path, from_rust: !from_memory })
        }

        /// import したモジュール `module` の DLL（`.arc` に埋め込んだもの・`import[rs]` の中継）を開く。無ければ `Ok(None)`。
        /// 開けないときは [`Self::open_module_dll`]。
        ///
        /// `import[ar]` は `.ar` を読むので、普段は機械語が無い。`.ar` の無い所で入口の `.arc` を走らせるときだけ `.arc` を読み（`Parser::compiled_entry`）、
        /// 機械語がある（6-1。⚠ 以前は使わずに VM で走らせていた）。
        pub(in crate::interpreter::exec) fn open_imported_dll(
            &mut self,
            lang: &str,
            module: &[String],
            body: &[Stmt],
        ) -> Result<Option<ModuleDll>, String> {
            // "tl-auto" / "tl" / "tlc" は旧名の別名
            let lang = match lang {
                "ar-auto" | "tl-auto" => "ar-auto",
                "ar" | "tl" => "ar",
                "arc" | "tlc" => "arc",
                "rs" => "rs",
                _ => return Ok(None),
            };
            // `.arc` を構文解析したときに置いたもの。写しから走らせるプログラムは、ここで初めて `.arc` を読む（6-2）
            let name = module.join(".");
            let native = match crate::partial_compiler::take_native_bytes(lang, &name) {
                Some(n) => Some(n),
                None => crate::program_image::module_code(lang, &name)?,
            };
            let Some(native) = native else {
                // 単独で動くプログラムのモジュールは全部機械語を持つ（文が 1 つも無ければ何も走らない）。黙って VM で走らせない（6-1）
                if self.native_required && lang != "rs" && !body.is_empty() {
                    return Err(format!("NativeLoadError: the module '{}' has no compiled code", module.join(".")));
                }
                return Ok(None);
            };
            // `import[rs]` の中継は Rust の DLL（TLS を使う）なのでファイルから読む
            self.open_module_dll(module.last().map_or("", String::as_str), &module.join("."), native, lang != "rs", body)
        }

        /// 今の大域で走らせるモジュールの本体 `body` の定義を、`dll` に結び付け始める。戻り値は [`Self::end_native_defs`] に渡す。
        pub(in crate::interpreter::exec) fn begin_native_defs(&mut self, dll: ModuleDll, body: &[Stmt]) -> Result<ModuleDescs, String> {
            self.push_native_defs(dll, body)
        }

        fn push_native_defs(&mut self, dll: ModuleDll, body: &[Stmt]) -> Result<ModuleDescs, String> {
            let globals = self.cur_globals;
            // 値として持つ入れ子の関数の定義の表（full_compile_plan.md 5-5・無ければ何もしない）
            // SAFETY: `ar_closures` は `.arc` の生成コードが出す定数（`llvm_codegen::cells`・版は読み込みの前に照らした）
            if let Ok(table) = unsafe { dll.lib.symbol::<*const i64>("ar_closures") } {
                // SAFETY: 同上
                unsafe { crate::interpreter::native_api::callbacks::closures::register_rows(table, body) }
                    .map_err(|e| format!("NativeLoadError: {}: {e}", dll.path.display()))?;
            }
            // 最上位の変数の置き場（full_compile_plan.md 5-2）。本体の宣言が入れていく
            if let Some(layout) = dll_globals(&dll.lib) {
                self.scopes[0].attach_block(layout);
            }
            // DLL のクラスの型記述子（3-19 の ⅲ）: 本体の `class` の定義が、レイアウトの同じ型記述子をそのクラスの型記述子に使う
            let descs = push_module_descs(globals, dll_class_descs(&dll.lib, &dll.path));
            self.native_defs.push(Rc::new(NativeDefs { dll, globals, defined: Default::default() }));
            Ok(descs)
        }

        /// [`Self::begin_native_defs`] の終わり。結び付けた DLL を返す（[`Self::export_native_members`] に渡す）。
        pub(in crate::interpreter::exec) fn end_native_defs(&mut self, descs: ModuleDescs) -> Rc<NativeDefs> {
            drop(descs);
            self.native_defs.pop().expect("begin_native_defs pushed one")
        }

        /// 入口の `.arc` に埋め込んだ機械語を使い始める（full_compile_plan.md 2-2）。最上位の文 `stmts` を走らせる前に 1 回呼ぶ。
        /// 入口の大域はプログラムの終わりまで使うので、結び付けは終わらせない。DLL を開けないときは [`Self::open_module_dll`]。
        pub(crate) fn begin_entry_native(&mut self, stem: &str, native: ModuleNative, stmts: &[Stmt]) -> Result<(), String> {
            let what = native.file.clone().unwrap_or_else(|| stem.to_string());
            if let Some(dll) = self.open_module_dll(stem, &what, native, true, stmts)? {
                std::mem::forget(self.push_native_defs(dll, stmts)?);
            }
            Ok(())
        }

        /// 今走っている最上位の定義を結び付ける DLL。モジュールの最上位でなければ `None`。
        fn native_defs_here(&self) -> Option<Rc<NativeDefs>> {
            if self.native_defs.is_empty() || self.scopes.len() != 1 {
                return None;
            }
            self.native_defs.iter().rev().find(|d| d.globals == self.cur_globals).cloned()
        }

        /// 今のモジュールの DLL の初期化関数（`ar_module_body`・full_compile_plan.md 5-3）。DLL が無いか、5-3 より前の `.arc`・`import[rs]` の
        /// 中継（初期化関数が無い）なら `None`。
        pub(in crate::interpreter::exec) fn native_module_body(&self) -> Option<unsafe extern "C-unwind" fn(*mut std::ffi::c_void) -> i32> {
            // SAFETY: `ar_module_body` は `.arc` の生成コードが出す `i32 (ptr)`（`llvm_codegen::module_init`）
            unsafe { self.native_defs_here()?.symbol("ar_module_body") }
        }

        /// これから作る最上位の関数 `name` の `FnValue::native`。コンパイル済みなら入口を入れておく。
        pub(in crate::interpreter::exec) fn native_fn_cell(&self, name: &str, params: &[Param], return_type: Option<&str>) -> NativeCell {
            match self.native_defs_here().and_then(|d| d.fn_ref(name, params, return_type)) {
                Some(r) => NativeCell::from(r),
                None => NativeCell::new(),
            }
        }

        /// これから作る最上位の関数 `name`（`is_gen` なら `gen`）の機械語の本体（`FnValue::closure`・full_compile_plan.md 5-6）。同じ名前の何番目の定義かは、この
        /// モジュールの本体が今までに定義した数で決まる（最上位の定義は書いた順に 1 回ずつ走る）。
        pub(in crate::interpreter::exec) fn native_top_body(&self, name: &str, is_gen: bool) -> Option<Rc<crate::interpreter::NativeClosure>> {
            let defs = self.native_defs_here()?;
            let nth = {
                let mut defined = defs.defined.borrow_mut();
                let n = defined.entry(name.to_string()).or_default();
                *n += 1;
                *n - 1
            };
            defs.body_of(name, nth, is_gen)
        }

        /// これから作るクラス `class_name` のメソッド `method`（本体に同じ名前で `nth` 番目に書いたもの）の機械語の本体。
        pub(in crate::interpreter::exec) fn native_method_body(
            &self,
            class_name: &str,
            method: &str,
            nth: usize,
            is_gen: bool,
        ) -> Option<Rc<crate::interpreter::NativeClosure>> {
            self.native_defs_here()?.body_of(&method_symbol(class_name, method), nth, is_gen)
        }

        /// 定義し終えた最上位のクラス `class_name` の、コンパイル済みのメソッドを表に登録する。
        /// 表はクラスの型記述子で引く（同じ名前の別のクラスと混ざらない・11-4）。
        pub(in crate::interpreter::exec) fn bind_native_methods(&mut self, class_name: &str, body: &[Stmt]) {
            let Some(defs) = self.native_defs_here() else { return };
            // 装飾子がクラスでない値に置き換えたときは登録しない（メソッドはインタープリタで走る・値は同じ）
            let Some(Value::Class(cls)) = self.scopes[0].get(class_name).map(|v| v.get_value()) else { return };
            // 別のクラスに置き換えたときも（登録すると、そのクラスのメソッドとしてこのクラスの機械語が走る）
            if cls.instance_name.as_deref().unwrap_or(&cls.name) != class_name.replace(' ', "") {
                return;
            }
            for method in body {
                let Stmt::FnDef { name: mname, .. } = method else { continue };
                // DLL の記号は書けない文字を変えた名前（`Box[int]__get` → `Box.5bint.5d__get`・3-25 の ⅲ）
                let symbol = dll_symbol(&method_symbol(class_name, mname));
                // SAFETY: 今の exe が書いた生成コードの入口
                let Some(entry) = (unsafe { defs.symbol::<TlEntry>(&format!("{symbol}_tl")) }) else { continue };
                // レシーバのブロックも受け取る入口（レシーバのブロックを受け取るメソッドだけ・3-24 の ⅰ）
                // SAFETY: 同上
                let tlb = unsafe { defs.symbol::<TlBlockEntry>(&format!("{symbol}_tlb")) }.map_or(0, |f| f as usize);
                // 数の仮引数を数のまま受け取る入口とそのフラグ（数の仮引数を持つメソッドだけ・3-24 の ⅳ）
                // SAFETY: 同上。`_tlk` は `.arc` が出す `i64` の定数（`function.rs` の `raw_arg_kinds`）
                let raw = unsafe {
                    match (defs.symbol::<TlBlockEntry>(&format!("{symbol}_tlv")), defs.symbol::<*const i64>(&format!("{symbol}_tlk"))) {
                        (Some(f), Some(k)) => (f as usize, *k as u64),
                        _ => (0, 0),
                    }
                };
                crate::interpreter::native_api::register_native_method(cls.desc, mname, entry as usize, defs.globals, tlb, raw);
            }
        }

        /// 名前空間のメンバーのうち、コンパイル済みの関数を DLL の関数の値にする（呼ぶ側はそのまま DLL を呼ぶ）。
        pub(in crate::interpreter::exec) fn export_native_members(body: &[Stmt], members: &mut HashMap<String, Value>) {
            for stmt in body {
                let fn_ref = match stmt {
                    // 定義した関数そのものを束縛しているときだけ（装飾子が別の値にしたら、その値のまま）
                    Stmt::FnDef { name, .. } => match members.get(name.as_str()) {
                        Some(Value::Function(f)) => f.native.get().cloned().map(|r| (name, r)),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some((name, r)) = fn_ref {
                    members.insert(name.clone(), Value::NativeFunction(r));
                }
            }
        }
    }

    /// DLL を開けなかった理由（OS のエラーまで）。`libloading` の表示は `LoadLibraryExW failed` だけで、OS のエラーは `source` にある。
    fn load_error(e: &libloading::Error) -> String {
        match std::error::Error::source(e) {
            Some(os) => format!("libloading: {e}: {os}"),
            None => format!("libloading: {e}"),
        }
    }

    /// `.arc` の DLL の送出の箇所のファイル名（`ar_src_names`・`llvm_codegen::src_names`）を、`file` として読み込んだモジュールの表示名に
    /// 結び付ける（full_compile_plan.md 2-3）。表を出していない DLL（箇所が無い・前の arrow が作った）は何もしない。
    fn register_src_names(lib: &NativeLibWrapper, file: &str) {
        // SAFETY: `ar_src_names` は生成コードが出す定数 `{ i64 数, [数 x { ptr, i64 }] }`（`.arc` の版は読み込みの前に照らした）
        let Ok(table) = (unsafe { lib.symbol::<*const i64>("ar_src_names") }) else { return };
        // SAFETY: 上と同じ。ポインタの先は書いてある長さの UTF-8 の定数
        unsafe {
            let names = table.add(1).cast::<*const u8>();
            for i in 0..table.read() as usize {
                let (ptr, len) = (names.add(i * 2).read(), names.add(i * 2 + 1).read() as usize);
                let baked = String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len));
                if let Some(shown) = crate::partial_compiler::llvm_codegen::src_names::shown_name(&baked, file) {
                    crate::interpreter::native_api::register_site_file(ptr as usize, shown);
                }
            }
        }
    }

    /// `.arc` の DLL が出した最上位の変数の並び（`ar_globals`・`llvm_codegen::module_globals`・full_compile_plan.md 5-2）。出していない DLL
    /// （変数が無い・前の arrow が作った・`import[rs]` の中継）は `None`。
    fn dll_globals(lib: &NativeLibWrapper) -> Option<Arc<crate::interpreter::global_block::GlobalLayout>> {
        // SAFETY: `ar_globals` は生成コードが出す表（[`dll_names`]）
        let table = unsafe { lib.symbol::<*const i64>("ar_globals") }.ok()?;
        Some(crate::interpreter::global_block::GlobalLayout::new(table as usize, dll_names(lib, "ar_globals").into_iter()))
    }

    /// 生成コードが出す文字列の表 `symbol`（`llvm_codegen::src_names::name_table_ir`）の中身。出していない DLL は空。
    fn dll_names(lib: &NativeLibWrapper, symbol: &str) -> Vec<String> {
        // SAFETY: 表は定数 `{ i64 数, [数 x { ptr, i64 }] }`（`.arc` の版は読み込みの前に照らした）
        let Ok(table) = (unsafe { lib.symbol::<*const i64>(symbol) }) else { return Vec::new() };
        // SAFETY: 上と同じ。ポインタの先は書いてある長さの UTF-8 の定数
        unsafe {
            let entries = table.add(1).cast::<*const u8>();
            (0..table.read() as usize)
                .map(|i| {
                    let (ptr, len) = (entries.add(i * 2).read(), entries.add(i * 2 + 1).read() as usize);
                    String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
                })
                .collect()
        }
    }

    /// `.arc` の DLL が出したクラスの型記述子（`ar_class_descs`: 数と型記述子のポインタの配列・`llvm_codegen::class_descs`・3-19 の ⅲ）を、
    /// クラスの名前 → ポインタにする。型記述子を出した DLL は**解放しない**（型記述子は解放しない・D-12）: 読み込みの数を 1 つ増やしたまま忘れる。
    /// 出していない DLL（型記述子を出す前の arrow が作った `.arc`）は空。
    fn dll_class_descs(lib: &NativeLibWrapper, lib_path: &Path) -> HashMap<String, usize> {
        let mut out = HashMap::new();
        // SAFETY: `ar_class_descs` は生成コードが出す定数 `{ i64 数, [数 x ptr] }`（`.arc` の版は読み込みの前に照らした）
        let Ok(table) = (unsafe { lib.symbol::<*const i64>("ar_class_descs") }) else { return out };
        // SAFETY: 上と同じ。ポインタの先は `ClassDesc` と同じレイアウトの定数（64 バイト境界）
        unsafe {
            let n = table.read() as usize;
            let addrs = table.add(1).cast::<*const crate::interpreter::value::ClassDesc>();
            for i in 0..n {
                let d = addrs.add(i).read();
                out.insert((*d).name().to_string(), d as usize);
            }
        }
        // SAFETY: `lib_path` は `lib` を読み込んだファイル（メモリの DLL は元から解放しない）
        if !out.is_empty() && unsafe { lib.pin(lib_path) }.is_err() {
            return HashMap::new();
        }
        out
    }

    /// `.arc` の DLL の中身 `bytes` をメモリから読み込む（Windows・`crate::mem_dll`）。名前は `<memory>\{prefix}_<中身のハッシュ>.dll`
    /// （1 つのプロセスで同じ名前を 2 回使わない・`partial_compiler::memory_native_lib_name`）。
    #[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn load_from_memory(prefix: &str, bytes: &[u8], head: String) -> Result<(NativeLibWrapper, PathBuf), String> {
        // SAFETY: 今の exe か、版の合う arrow が作った DLL（`.arc` の版は読み込みの前に照らした）
        let dll = unsafe { crate::mem_dll::MemoryDll::load(bytes) }.map_err(|e| format!("cannot load from memory: {e}"))?;
        Ok((NativeLibWrapper::from_memory(dll, head), crate::partial_compiler::memory_native_lib_name(prefix, bytes)))
    }

    /// Windows 以外は、名前の無いファイルを通して OS のローダーに読ませる（`crate::mem_so`・full_compile_plan.md 7-4）。名前の付け方は同じ。
    #[cfg(unix)]
    fn load_from_memory(prefix: &str, bytes: &[u8], head: String) -> Result<(NativeLibWrapper, PathBuf), String> {
        let name = crate::partial_compiler::memory_native_lib_name(prefix, bytes);
        // SAFETY: 今の exe か、版の合う arrow が作った DLL（`.arc` の版は読み込みの前に照らした）
        let lib = unsafe { crate::mem_so::load(prefix, bytes) }.map_err(|e| format!("cannot load from memory: {e}"))?;
        Ok((NativeLibWrapper::from_unnamed(lib, head), name))
    }

    /// 自前のローダー（`crate::mem_dll`）が無い CPU の Windows はファイルから読む。
    #[cfg(not(any(unix, all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))))]
    fn load_from_memory(prefix: &str, bytes: &[u8], head: String) -> Result<(NativeLibWrapper, PathBuf), String> {
        let path = crate::partial_compiler::materialize_native_lib(prefix, bytes).map_err(|e| format!("cannot write temp DLL: {e}"))?;
        // SAFETY: 今の exe か、版の合う arrow が作った DLL（`.arc` の版は読み込みの前に照らした）
        let lib = unsafe { libloading::Library::new(&path) }.map_err(|e| load_error(&e))?;
        Ok((NativeLibWrapper::from_file(lib, head), path))
    }
}

#[cfg(feature = "native")]
pub(crate) use bound::NativeDefs;

/// 評価コア（`native` なし）は DLL を読まないので、どの定義も結び付けない。
#[cfg(not(feature = "native"))]
impl Interpreter {
    pub(in crate::interpreter::exec) fn native_fn_cell(&self, _name: &str, _params: &[Param], _return_type: Option<&str>) -> NativeCell {
        NativeCell::new()
    }

    pub(in crate::interpreter::exec) fn native_top_body(&self, _name: &str, _is_gen: bool) -> Option<std::rc::Rc<crate::interpreter::NativeClosure>> {
        None
    }

    pub(in crate::interpreter::exec) fn native_method_body(
        &self,
        _class_name: &str,
        _method: &str,
        _nth: usize,
        _is_gen: bool,
    ) -> Option<std::rc::Rc<crate::interpreter::NativeClosure>> {
        None
    }

    pub(in crate::interpreter::exec) fn bind_native_methods(&mut self, _class_name: &str, _body: &[Stmt]) {}
}
