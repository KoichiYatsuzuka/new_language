// interpreter/py_interop/modules.rs — Python のモジュールの読み込み・組み込みの呼び出し・クラスの判定。

use super::*;

/// Python の組み込みの関数 `builtins.<name>(*args)` を呼ぶ（Arrow の `isinstance` / `issubclass` が CPython のクラスを受けたとき・
/// pandas_import_plan.md 3-1）。引数は Arrow → Python の変換（`ar_to_py`）、戻り値は Python → Arrow の変換。
pub fn call_py_builtin(name: &str, args: &[Value]) -> Result<Value, String> {
    with_py(|py| {
        let f = py.import_bound("builtins").and_then(|b| b.getattr(name)).map_err(python_raised)?;
        let mut objs = Vec::with_capacity(args.len());
        for a in args {
            objs.push(ar_to_py(py, a).map_err(arrow_side)?);
        }
        let r = f.call1(PyTuple::new_bound(py, objs)).map_err(python_raised)?;
        Ok(py_to_tl(py, &r))
    })
}

/// `isinstance(obj, cls)`。`cls` がクラスでなければ（`isinstance` が `TypeError`）`None`。
pub fn py_isinstance(obj: &PyObjHandle, cls: &PyObjHandle) -> Option<bool> {
    with_py(|py| {
        let cls = cls.bind(py);
        if !cls.is_instance_of::<pyo3::types::PyType>() {
            return None;
        }
        obj.bind(py).is_instance(&cls).ok()
    })
}

/// Python のオブジェクトのクラスと基底（MRO の順）の `(__module__, __name__)`（`is` / `mustbe` の判定・ffi_value_exchange_plan.md
/// 7-27）。読めない項目は飛ばす（`__module__` の無いクラスは空文字列）。
pub fn py_class_mro(h: &PyObjHandle) -> Vec<(String, String)> {
    with_py(|py| {
        let ty = h.bind(py).get_type();
        let Ok(mro) = ty.getattr("__mro__") else { return Vec::new() };
        let Ok(items) = mro.iter() else { return Vec::new() };
        items
            .filter_map(|c| c.ok())
            .filter_map(|c| {
                let name = c.getattr("__name__").ok()?.extract::<String>().ok()?;
                let module = c.getattr("__module__").ok().and_then(|m| m.extract::<String>().ok()).unwrap_or_default();
                Some((module, name))
            })
            .collect()
    })
}

// ---------------------------------------------------------------------------
// モジュールロード
// ---------------------------------------------------------------------------

/// 1 つの exe にまとめたプログラム（full_compile_plan.md 4-1）: exe の中の `.py`（`import_fs::mount` の表）を、一時ファイルを作らずに
/// CPython に import させる。表の下のパス（exe のフォルダの `modules` の下）を `sys.path` に足すと、`sys.path_hooks` の先頭に置いた
/// フックがその探索を受け持ち、表から読む（モジュールのファイル名は表のパス・トレースバックのソース行も表から）。表が無ければ何もしない。
/// プロセスで 1 回だけ置く。
/// ⚠ 拡張モジュール（`.pyd`）はメモリから読めない（`--standalone` も写さない）。
fn install_bundle_importer(py: Python<'_>) -> PyResult<()> {
    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if INSTALLED.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }
    let Some((root, files)) = crate::import_fs::mounted_python_files() else {
        INSTALLED.store(true, std::sync::atomic::Ordering::Relaxed);
        return Ok(());
    };
    let table = pyo3::types::PyDict::new_bound(py);
    for (path, bytes) in files {
        table.set_item(path.to_string_lossy().as_ref(), pyo3::types::PyBytes::new_bound(py, bytes))?;
    }
    const CODE: &str = r#"
import importlib.abc, importlib.machinery, importlib.util, os, sys

def install(root, table):
    norm = lambda p: os.path.normcase(os.path.normpath(os.path.abspath(p)))
    root = norm(root)
    files = {norm(k): v for k, v in table.items()}
    dirs = set()
    for k in files:
        d = os.path.dirname(k)
        while d.startswith(root) and d not in dirs:
            dirs.add(d)
            d = os.path.dirname(d)

    def under(p):
        p = norm(p)
        return p == root or p.startswith(root + os.sep)

    class Loader(importlib.abc.SourceLoader):
        def __init__(self, path):
            self.path = path
        def get_filename(self, fullname):
            return self.path
        def get_data(self, path):
            try:
                return files[norm(path)]
            except KeyError:
                raise OSError(f"'{path}' is not in the bundled files") from None

    class Finder:
        def __init__(self, path):
            self.path = path
        def find_spec(self, fullname, target=None):
            base = os.path.join(self.path, fullname.rpartition('.')[2])
            init = os.path.join(base, '__init__.py')
            if norm(init) in files:
                return importlib.util.spec_from_file_location(fullname, init, loader=Loader(init), submodule_search_locations=[base])
            if norm(base + '.py') in files:
                return importlib.util.spec_from_file_location(fullname, base + '.py', loader=Loader(base + '.py'))
            if norm(base) in dirs:
                spec = importlib.machinery.ModuleSpec(fullname, None)
                spec.submodule_search_locations = [base]
                return spec
            return None
        def invalidate_caches(self):
            pass

    def hook(path):
        if under(path):
            return Finder(path)
        raise ImportError('not in the bundled files')

    sys.path_hooks.insert(0, hook)
    sys.path_importer_cache.clear()
"#;
    let module = PyModule::from_code_bound(py, CODE, "<arrow bundle importer>", "_arrow_bundle_importer")?;
    module.getattr("install")?.call1((root.to_string_lossy().as_ref(), table))?;
    INSTALLED.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// Python モジュールを PyO3 でロードして `NamespaceData` を構築する。
///
/// - `module_path`: モジュール名パーツ（例: `["numpy"]`, `["os", "path"]`）
/// - `extra_search_dirs`: Python の `sys.path` 先頭に追加するディレクトリ
pub fn load_py_int_module(
    module_path: &[String],
    extra_search_dirs: &[PathBuf],
) -> Result<crate::interpreter::value::ShRc<crate::interpreter::value::NamespaceData>, String> {
    let module_name = module_path.join(".");
    super::require_python(&format!("import[py] {module_name}"))?;
    with_py(|py| -> PyResult<crate::interpreter::value::ShRc<crate::interpreter::value::NamespaceData>> {
        install_bundle_importer(py)?;
        // extra_search_dirs を sys.path の先頭に追加する
        let sys = py.import_bound("sys")?;
        let sys_path = sys.getattr("path")?;
        for dir in extra_search_dirs.iter().rev() {
            let dir_str = dir.to_string_lossy();
            sys_path.call_method1("insert", (0i32, dir_str.as_ref()))?;
        }

        let module = PyModule::import_bound(py, module_name.as_str())?;
        let mut members: HashMap<String, Value> = HashMap::new();

        let dir = module.dir()?;
        for name_obj in dir.iter() {
            let name: String = match name_obj.extract() {
                Ok(s) => s,
                Err(_) => continue,
            };
            if name.starts_with('_') {
                continue;
            }

            if let Ok(attr) = module.getattr(name.as_str()) {
                let val = Value::PyObject(PyObjHandle::from_owned(attr.unbind()));
                members.insert(name, val);
            }
        }

        Ok(crate::interpreter::value::ShRc::new(NamespaceData { id: Default::default(),
            name: module_name,
            members,
            // メンバーは読むたびにモジュールから引く（`NsLive::Python`）。`members` は `dir()` と呼び先の言語の判定用の写し
            live: Some(crate::interpreter::value::NsLive::Python(PyObjHandle::from_bound(module.as_any()))),
        }))
    })
    .map_err(|e| format!("ImportError: {e}"))
}
