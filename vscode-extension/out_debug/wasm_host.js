"use strict";
/**
 * wasm_host.ts — wasm（`crates/arrow-frontend`）が import 先を読むためのホスト関数。
 *
 * import の処理（探索の規則・読み込み・構文解析・型）はすべて Rust 側（`src/parser/imports/`）にあり、
 * CLI と**同じコード**が wasm の中で動く。wasm はファイルも環境変数も持たないので、外界に触る所だけを
 * ここに頼む（Rust 側の窓口は `src/import_fs.rs` の wasm 版）。ここは「読む」「在るか見る」だけを受け持ち、
 * **判断をしない**（どこを探すか・何を読むかを TypeScript で決めると、拡張だけ解釈がずれる）。
 *
 * # 受け渡しの手順
 *
 * 値を返す関数（`host_read` など）は結果を**保留**に置いて長さを返す（無ければ負）。wasm はその長さの
 * 領域を確保してから `host_take(ptr)` で写させる。wasm の関数をホストから呼び返さずに済む
 * （import の中から export を呼ぶと、確保でメモリが伸びたときの扱いが込み入る）。
 *
 * # パスの形
 *
 * wasm の `std::path` は Unix の規則（区切りは `/`・`/` で始まれば絶対パス）。Windows のパス
 * `D:\a\b.ar` はそのままでは親も絶対かどうかも取れないので、境界では `/D:/a/b.ar` の形にする
 * （VS Code の URI と同じ形）。ホストでファイルに触るときに元へ戻す。
 * ⚠ wasm に渡すパスは**すべて** `toWasmPath` を通すこと（解析するドキュメントのパス・`realpath`・
 *   カレントディレクトリ・環境変数のパス）。1 つでも漏れると、そこから先の探索が黙って外れる。
 *
 * ⚠ `vscode` に依存しないこと。`crates/arrow-frontend/dump_diags.js`（`compare_wasm_frontend.ps1`）が
 *   拡張の外から読み込み、**拡張と同じホスト**で wasm を動かして CLI と突き合わせる。
 */
Object.defineProperty(exports, "__esModule", { value: true });
exports.hostImports = exports.setStdLibHome = exports.setHostArrowDir = exports.setHostCwd = exports.displayPaths = exports.toHostPath = exports.toWasmPath = void 0;
const child_process = require("child_process");
const fs = require("fs");
const path = require("path");
const isWindows = process.platform === 'win32';
/** ホストのパス → wasm に渡すパス（Windows では `D:\a\b` → `/D:/a/b`）。 */
function toWasmPath(p) {
    if (!isWindows)
        return p;
    const s = p.replace(/\\/g, '/');
    return /^[A-Za-z]:(\/|$)/.test(s) ? '/' + s : s;
}
exports.toWasmPath = toWasmPath;
/**
 * wasm から来たパス → ホストのパス（`/D:/a/b` → `D:/a/b`・`/D:` → `D:/`。Node は `/` 区切りも受ける）。
 *
 * ⚠ Windows では、ドライブの無い `/...` は wasm にしか無い場所（ドライブ `/D:` の上の `/`）なので
 *   `null`（無い）を返す。親をたどって設定ファイルを探すループがそこを覗いても、何も見つからない
 *   （CLI はドライブのルートで止まる）。`//server/share`（UNC）はそのまま。
 */
function toHostPath(p) {
    if (!isWindows)
        return p;
    if (/^\/[A-Za-z]:$/.test(p))
        return p.slice(1) + '/';
    if (/^\/[A-Za-z]:\//.test(p))
        return p.slice(1);
    if (p.startsWith('/') && !p.startsWith('//'))
        return null;
    return p;
}
exports.toHostPath = toHostPath;
/**
 * wasm が出した文面の中のパス（`/D:/a/b`・`/D:`）をホストの形（`D:/a/b`・`D:/`）に直す（表示用）。
 *
 * import のエラー（探した場所の一覧など）はパスを含む。wasm の形のまま見せると利用者には見慣れない。
 */
function displayPaths(text) {
    if (!isWindows)
        return text;
    return text.replace(/(^|[\s'"(])\/([A-Za-z]):(?:\/|(?=['"\s),]|$))/g, '$1$2:/');
}
exports.displayPaths = displayPaths;
/** ホストのパスが無い（wasm にしか無い場所）ときに投げる。 */
function hostPath(p) {
    const h = toHostPath(p);
    if (h === null)
        throw Object.assign(new Error(`no such path: ${p}`), { code: 'ENOENT' });
    return h;
}
/** `host_read` などが失敗したときの戻り値（wasm 側の `io::ErrorKind` に写す）。 */
const NOT_FOUND = -1;
const OTHER_ERROR = -2;
function errorCode(e) {
    const code = e === null || e === void 0 ? void 0 : e.code;
    return code === 'ENOENT' || code === 'ENOTDIR' ? NOT_FOUND : OTHER_ERROR;
}
/** 次の `host_take` で wasm へ写す値。 */
let pending = null;
/** カレントディレクトリとして wasm に見せるディレクトリ（ホストの形）。null なら `process.cwd()`。 */
let cwd = null;
/**
 * wasm に見せるカレントディレクトリを決める。
 *
 * CLI はカレントディレクトリでも設定ファイル（`ar_config.json`）を探す。拡張では
 * **利用者が `arrow` を走らせる場所**に当たるワークスペースのフォルダを渡す
 * （拡張のプロセスのカレントディレクトリは利用者のプロジェクトと無関係）。
 */
function setHostCwd(dir) {
    cwd = dir;
}
exports.setHostCwd = setHostCwd;
/** 利用者の `arrow` のフォルダ（ホストの形）。null なら無い。 */
let arrowDir = null;
/**
 * 利用者の `arrow` のフォルダを決める。CLI は、最後にそこの `ar_config.json` も見る（`src/ar_config.rs` の `arrow_config`）。
 * 拡張は `arrow_program.ts` が見つけたものを渡す。
 */
function setHostArrowDir(dir) {
    arrowDir = dir;
}
exports.setHostArrowDir = setHostArrowDir;
/** 付属の標準ライブラリ `std_lib/` のあるディレクトリ（ホストの形）。null なら無い。 */
let stdLibHome = null;
/**
 * 付属の標準ライブラリの場所を決める（`frontend.ts` の `loadFrontend`）。
 *
 * CLI は `arrow.exe` の隣を見る。拡張には exe の場所が無いので、wasm は環境変数 `AR_STD_LIB` として尋ねる
 * （`src/import_fs.rs`・metafn_env_plan.md D-11）。本当の環境変数があれば、そちらを使う。
 * ⚠ wasm は最初の答えを使い続けるので、解析より前に呼ぶこと。
 */
function setStdLibHome(dir) {
    stdLibHome = dir;
}
exports.setStdLibHome = setStdLibHome;
/** Python の標準ライブラリと site-packages の場所（1 度だけ調べる）。 */
let pythonDirs = null;
/**
 * Python に `sysconfig` を尋ねる。`version`（`3.12`）は `arrow` が実行に使う版で、その版の Python を選ぶ。どれも違うときだけ、はじめに
 * 答えたものを使う（空なら版を見ない）。以前は版を見なかったので、新しい版も入れた機械で `py` がそちらを答えると、実行に使う版にだけ
 * 入れた numpy などの型が見つからなかった（open_bugs.md の #177）。
 *
 * ⚠ CLI の `import_fs::python_lib_dirs`（`src/import_fs.rs`）と**同じ問い合わせ**（候補の実行ファイルの順・
 *   スクリプト）。片方だけ変えると、拡張と CLI で `import[py]` の探索先がずれる。
 */
function queryPythonDirs(version) {
    // ⚠ CLI の `import_fs::python_lib_dirs` と**同じ問い合わせ**（標準ライブラリ・ユーザーの site-packages・site-packages の順）。
    const script = "import os, site, sys, sysconfig; " +
        "print('%d.%d' % sys.version_info[:2]); " +
        "u = site.getusersitepackages(); " +
        "user = [u] if site.ENABLE_USER_SITE and os.path.isdir(u) else []; " +
        "site_dirs = [p for p in site.getsitepackages() if p.endswith('-packages') and os.path.isdir(p)]; " +
        "paths = [sysconfig.get_path('stdlib')] + user + [sysconfig.get_path('purelib')] + site_dirs; " +
        "print('\\n'.join(dict.fromkeys(p for p in paths if p)))";
    const names = isWindows ? ['py', 'python', 'python3'] : [...(version ? [`python${version}`] : []), 'python3', 'python'];
    const candidates = names.map(n => () => n);
    if (isWindows && version)
        candidates.push(() => registeredPython(version));
    let other = null;
    for (const candidate of candidates) {
        const exe = candidate();
        if (exe === null)
            continue;
        try {
            const out = child_process.execFileSync(exe, ['-c', script], {
                encoding: 'utf8',
                stdio: ['ignore', 'pipe', 'ignore'],
                timeout: 10000,
                windowsHide: true,
            });
            const [found, ...dirs] = out.split(/\r?\n/).map(l => l.trim()).filter(l => l.length > 0);
            if (dirs.length === 0)
                continue;
            if (version === '' || found === version)
                return dirs;
            other !== null && other !== void 0 ? other : (other = dirs);
        }
        catch {
            // 次の候補へ（見つからない・失敗した）。
        }
    }
    return other !== null && other !== void 0 ? other : [];
}
/** `version` の Python を登録した場所の `python.exe`（PEP 514・CLI の `import_fs::registered_python_dir` と同じキー）。無ければ null。 */
function registeredPython(version) {
    var _a;
    for (const root of ['HKCU', 'HKLM']) {
        try {
            const key = `${root}\\Software\\Python\\PythonCore\\${version}\\InstallPath`;
            const out = child_process.execFileSync('reg', ['query', key, '/ve'], {
                encoding: 'utf8',
                stdio: ['ignore', 'pipe', 'ignore'],
                timeout: 10000,
                windowsHide: true,
            });
            const dir = (_a = /REG_SZ\s+(.+)/.exec(out)) === null || _a === void 0 ? void 0 : _a[1].trim();
            if (dir)
                return path.join(dir, 'python.exe');
        }
        catch {
            // 登録が無い。
        }
    }
    return null;
}
/**
 * wasm の `arrow_host` モジュールとして渡す関数一式。
 *
 * @param memory wasm の線形メモリを返す関数。⚠ メモリは伸びると `buffer` が差し替わるので、
 *               使うたびに取り直す（保持しない）。
 */
function hostImports(memory) {
    const decoder = new TextDecoder();
    const encoder = new TextEncoder();
    const str = (ptr, len) => decoder.decode(new Uint8Array(memory().buffer, ptr, len));
    const put = (bytes) => {
        pending = bytes;
        return bytes.length;
    };
    const putText = (s) => put(encoder.encode(s));
    return {
        /** 0 = 無い・1 = ファイル・2 = ディレクトリ。 */
        host_stat(ptr, len) {
            try {
                return fs.statSync(hostPath(str(ptr, len))).isDirectory() ? 2 : 1;
            }
            catch {
                return 0;
            }
        },
        /** ファイルの中身（バイト列）。 */
        host_read(ptr, len) {
            try {
                return put(fs.readFileSync(hostPath(str(ptr, len))));
            }
            catch (e) {
                return errorCode(e);
            }
        },
        /** ディレクトリの中の項目の名前（`\n` 区切り）。 */
        host_read_dir(ptr, len) {
            try {
                return putText(fs.readdirSync(hostPath(str(ptr, len))).join('\n'));
            }
            catch (e) {
                return errorCode(e);
            }
        },
        /** テキストに書かれたパス（設定ファイルの値など）を wasm の形にする（`import_fs::path_from_text`）。 */
        host_path(ptr, len) {
            return putText(toWasmPath(str(ptr, len)));
        },
        /** 絶対パスにし、リンクを解いた形。 */
        host_realpath(ptr, len) {
            try {
                return putText(toWasmPath(fs.realpathSync.native(hostPath(str(ptr, len)))));
            }
            catch (e) {
                return errorCode(e);
            }
        },
        /**
         * 環境変数をパスとして読む（`list` が 0 以外ならパスの配列・`\n` 区切りで返す）。
         * 値が無ければ負。
         */
        host_env_path(ptr, len, list) {
            var _a;
            const name = str(ptr, len);
            const value = (_a = process.env[name]) !== null && _a !== void 0 ? _a : (name === 'AR_STD_LIB' ? stdLibHome !== null && stdLibHome !== void 0 ? stdLibHome : undefined : undefined);
            if (value === undefined)
                return NOT_FOUND;
            const items = list ? value.split(path.delimiter) : [value];
            return putText(items.map(toWasmPath).join('\n'));
        },
        /** カレントディレクトリ（`setHostCwd`）。 */
        host_cwd() {
            return putText(toWasmPath(cwd !== null && cwd !== void 0 ? cwd : process.cwd()));
        },
        /** `arrow` のフォルダ（`setHostArrowDir`）。無ければ負。 */
        host_arrow_dir() {
            return arrowDir === null ? NOT_FOUND : putText(toWasmPath(arrowDir));
        },
        /** Python の標準ライブラリと site-packages の場所（`\n` 区切り・無ければ空）。 */
        host_python_lib_dirs(ptr, len) {
            if (pythonDirs === null)
                pythonDirs = queryPythonDirs(str(ptr, len));
            return putText(pythonDirs.map(toWasmPath).join('\n'));
        },
        /** 動いている OS（`process.platform`・C の型の幅を決める・ffi_value_exchange_plan.md 7-32）。 */
        host_platform() {
            return putText(process.platform);
        },
        /** 保留中の値を wasm の `dst` へ写して捨てる。 */
        host_take(dst) {
            const bytes = pending;
            pending = null;
            if (!bytes || bytes.length === 0)
                return;
            new Uint8Array(memory().buffer, dst, bytes.length).set(bytes);
        },
    };
}
exports.hostImports = hostImports;
//# sourceMappingURL=wasm_host.js.map