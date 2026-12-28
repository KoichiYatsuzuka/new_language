"use strict";
/**
 * frontend.ts — Arrow の実装そのものを解析器として使うためのブリッジ。
 *
 * `crates/arrow-frontend` を wasm32 にビルドしたものを読み込む。中身は
 * `cargo run` が使うのと**同一のソース**（src/lexer, src/parser, src/type_check）で、
 * TypeScript 側には言語仕様の判断が一切無い。従来 analysis.ts / type_infer.ts が
 * 正規表現で近似していた部分を、本物のパーサと型検査器で置き換えるのが目的。
 *
 * 依存は wasm ファイル 1 個だけ。VSIX に同梱され、外部プロセスも Rust ツールチェーンも
 * 実行時には要らない。
 */
Object.defineProperty(exports, "__esModule", { value: true });
exports.builtinMethods = exports.metaBuiltins = exports.keywords = exports.builtinTypes = exports.builtinsSource = exports.invalidateModules = exports.analyze = exports.frontendLoadError = exports.isFrontendReady = exports.loadFrontend = void 0;
const fs = require("fs");
const path = require("path");
const wasm_host_1 = require("./wasm_host");
let exports_ = null;
let loadError = null;
/**
 * wasm を読み込む。1 度だけ実行され、以降はキャッシュされたインスタンスを使う。
 *
 * `WebAssembly.instantiate` ではなく同期版の `Module` + `Instance` を使う。
 * 425 KB のコンパイルは実測 1〜2 ms で、activate を非同期にする価値が無いため。
 *
 * wasm には import 先を読むためのホスト関数（`wasm_host.ts`）を渡す。付属の標準ライブラリ `std_lib/` は、拡張の中（VSIX に同じ版が
 * 入っている）か、開発中はリポジトリのものを読む（metafn_env_plan.md D-11）。
 *
 * @param extensionPath 拡張のルートディレクトリ（`context.extensionPath`）
 * @param wasmPath 読む wasm を直接指定する（`compare_wasm_frontend.ps1` が使う）。省略時は探す
 * @returns 読み込みに成功したか
 */
function loadFrontend(extensionPath, wasmPath) {
    var _a;
    if (exports_)
        return true;
    if (loadError)
        return false;
    (0, wasm_host_1.setStdLibHome)((_a = [extensionPath, path.join(extensionPath, '..')].find(d => fs.existsSync(path.join(d, 'std_lib')))) !== null && _a !== void 0 ? _a : null);
    const candidates = wasmPath ? [wasmPath] : [
        // 配布形態: VSIX に同梱されたもの。
        path.join(extensionPath, 'out', 'arrow_frontend.wasm'),
        // 開発時: リポジトリの cargo 出力を直接読む。これがあるおかげで、
        // VSIX を作り直さなくても run_debug.js で最新のフロントエンドを試せる。
        path.join(extensionPath, '..', 'crates', 'arrow-frontend', 'target', 'wasm32-unknown-unknown', 'release', 'arrow_frontend.wasm'),
    ];
    try {
        // ⚠ 両方あるときは**新しいほう**（開発中は `out/` に前回の VSIX 作成時などの古い wasm が残りうる。
        //   そちらを優先すると、Rust 側を直してビルドしても古い解析器が動く）。
        const found = candidates
            .filter(p => fs.existsSync(p))
            .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
        if (!found) {
            loadError = `arrow_frontend.wasm not found (looked in: ${candidates.join(', ')})`;
            return false;
        }
        const bytes = fs.readFileSync(found);
        const module = new WebAssembly.Module(bytes);
        // ⚠ ホスト関数はメモリを**呼ばれるたびに**取り直す（伸びると差し替わる）。
        const instance = new WebAssembly.Instance(module, {
            arrow_host: (0, wasm_host_1.hostImports)(() => exports_.memory),
        });
        exports_ = instance.exports;
        return true;
    }
    catch (e) {
        loadError = String(e);
        return false;
    }
}
exports.loadFrontend = loadFrontend;
/** wasm が使える状態か。false のときは `frontendLoadError()` に理由が入る。 */
function isFrontendReady() {
    return exports_ !== null;
}
exports.isFrontendReady = isFrontendReady;
/** 読み込みに失敗した理由（成功していれば null）。 */
function frontendLoadError() {
    return loadError;
}
exports.frontendLoadError = frontendLoadError;
/**
 * ソース 1 本を解析する。
 *
 * ⚠ `memory.buffer` は `ar_alloc` / `ar_analyze` がメモリを拡張すると
 *    **差し替わる**（古い ArrayBuffer は detached になる）。そのため
 *    TypedArray は wasm を呼ぶ**たびに作り直す**こと。使い回すと、大きめの
 *    ファイルで確保が伸びた瞬間に空の結果や例外になる。
 *
 * @param fsPath ドキュメントのファイルのパス（ホストの形）。import はここから CLI と同じ規則で
 *               探す。保存されていないドキュメントなどファイルが無いときは省略する
 * @returns 解析結果。wasm が使えない場合は null。
 */
function analyze(source, fsPath) {
    const ex = exports_;
    if (!ex)
        return null;
    try {
        const run = (sp, sl) => {
            if (fsPath === undefined) {
                ex.ar_analyze(sp, sl);
            }
            else {
                withUtf8(ex, (0, wasm_host_1.toWasmPath)(fsPath), (pp, pl) => ex.ar_analyze_at(pp, pl, sp, sl));
            }
        };
        if (withUtf8(ex, source, (sp, sl) => { run(sp, sl); return true; }) === null)
            return null;
        // analyze 後に buffer を取り直す（解析中に確保が伸びている）。
        const out = new Uint8Array(ex.memory.buffer, ex.ar_result_ptr(), ex.ar_result_len());
        return JSON.parse(new TextDecoder().decode(out));
    }
    catch {
        return null;
    }
}
exports.analyze = analyze;
/**
 * wasm が保持している import 先のモジュールを捨てる（次の解析で読み直す）。
 *
 * wasm は一度読んだ import 先を保持し、打鍵ごとには読み直さない（editor_import_resolution_plan.md D-2）。
 * import 先になりうるファイルが変わったら呼ぶこと（`extension.ts` のファイルの見張り）。
 */
function invalidateModules() {
    exports_ === null || exports_ === void 0 ? void 0 : exports_.ar_invalidate_modules();
}
exports.invalidateModules = invalidateModules;
/**
 * 組み込み関数の宣言（`builtins.ars`）の本文。wasm が埋め込んでいるものを受け取る。
 *
 * 型検査器が使っているのと**同じ本文**なので、hover・補完に出る組み込みと型検査が食い違わない
 * （以前は拡張が自前のファイルを読んでいて、実行時に無い関数まで並んでいた）。
 *
 * @returns 本文。wasm が使えない場合は null。
 */
function builtinsSource() {
    const ex = exports_;
    if (!ex)
        return null;
    const len = ex.ar_builtins();
    // 呼んだ後に buffer を取り直す（`analyze` と同じ注意）。
    const out = new Uint8Array(ex.memory.buffer, ex.ar_result_ptr(), len);
    return new TextDecoder().decode(out);
}
exports.builtinsSource = builtinsSource;
/**
 * 型注釈に書ける組み込みの型名の一覧。型検査器の表（`BUILTIN_TYPE_NAMES` / `C_ABI_TYPES`）を wasm から受け取る。
 *
 * `int` / `str` / `float` … は `builtins.ars` では変換関数として宣言されているので、宣言表からは型として出せない。
 *
 * @returns 一覧。wasm が使えない・古い wasm なら空。
 */
function builtinTypes() {
    const ex = exports_;
    if (!ex || !ex.ar_builtin_types)
        return [];
    try {
        const len = ex.ar_builtin_types();
        const out = new Uint8Array(ex.memory.buffer, ex.ar_result_ptr(), len);
        return JSON.parse(new TextDecoder().decode(out));
    }
    catch {
        return [];
    }
}
exports.builtinTypes = builtinTypes;
/**
 * 補完に出す予約語の一覧。字句解析器の一覧（`lexer::KEYWORDS`）から構文が受け付けない語を除いたものを wasm から受け取る。
 *
 * @returns 一覧。wasm が使えない・古い wasm なら空。
 */
function keywords() {
    const ex = exports_;
    if (!ex || !ex.ar_keywords)
        return [];
    try {
        const len = ex.ar_keywords();
        const out = new Uint8Array(ex.memory.buffer, ex.ar_result_ptr(), len);
        return JSON.parse(new TextDecoder().decode(out));
    }
    catch {
        return [];
    }
}
exports.keywords = keywords;
/** メタ関数の中だけの組み込み。wasm が使えない・古い wasm なら null。 */
function metaBuiltins() {
    const ex = exports_;
    if (!ex || !ex.ar_meta_builtins)
        return null;
    try {
        const len = ex.ar_meta_builtins();
        const out = new Uint8Array(ex.memory.buffer, ex.ar_result_ptr(), len);
        return JSON.parse(new TextDecoder().decode(out));
    }
    catch {
        return null;
    }
}
exports.metaBuiltins = metaBuiltins;
/**
 * 組み込みの値（`str` / `list[T]` / `dict[K, V]` / `Result[T, E]` …）のメソッドの表。型検査器が戻り値の型を
 * 引く表（`src/type_check/builtin_method_sigs.rs`）を wasm から受け取る（open_bugs.md #66）。
 *
 * @returns 種類の名前からの表。wasm が使えない・古い wasm なら空。
 */
function builtinMethods() {
    const ex = exports_;
    if (!ex || !ex.ar_builtin_methods)
        return {};
    try {
        const len = ex.ar_builtin_methods();
        const out = new Uint8Array(ex.memory.buffer, ex.ar_result_ptr(), len);
        return JSON.parse(new TextDecoder().decode(out));
    }
    catch {
        return {};
    }
}
exports.builtinMethods = builtinMethods;
/**
 * wasm へ UTF-8 文字列を書き込み、`(ptr, len)` で `f` に渡す。
 *
 * ⚠ `memory.buffer` は `ar_alloc` がメモリを拡張すると差し替わるので、
 *    TypedArray は alloc の**後**に作ること（`analyze` と同じ注意）。
 */
function withUtf8(ex, s, f) {
    const bytes = new TextEncoder().encode(s);
    const ptr = ex.ar_alloc(bytes.length);
    if (ptr === 0 && bytes.length > 0)
        return null;
    try {
        new Uint8Array(ex.memory.buffer, ptr, bytes.length).set(bytes);
        return f(ptr, bytes.length);
    }
    finally {
        ex.ar_free(ptr, bytes.length);
    }
}
//# sourceMappingURL=frontend.js.map