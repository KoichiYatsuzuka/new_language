"use strict";
/**
 * extension.ts — VS Code extension entry point for the Arrow language.
 *
 * Responsibilities:
 * - Initialize the extension on activation (`activate`)
 * - Load the Arrow frontend (wasm) and register all language-feature providers
 *   defined in `wasm_providers.ts`
 * - Implement the "Send to REPL" command and REPL terminal management
 * - Schedule debounced diagnostics on document open/change events
 * - Watch files that can be import targets and make the frontend re-read them
 */
Object.defineProperty(exports, "__esModule", { value: true });
exports.deactivate = exports.activate = void 0;
const vscode = require("vscode");
const fs = require("fs");
const path = require("path");
const wasm_providers_1 = require("./wasm_providers");
const frontend_1 = require("./frontend");
const arrow_program_1 = require("./arrow_program");
const wasm_host_1 = require("./wasm_host");
// ===== REPL terminal =====
const REPL_SENTINEL = '##REPL_EXEC##';
let replTerminal;
/** The user's `arrow`: the setting `arrow.executablePath`, or `arrow` on PATH. */
function arrowProgram() {
    var _a;
    return (0, arrow_program_1.findArrow)((_a = vscode.workspace.getConfiguration('arrow').get('executablePath')) !== null && _a !== void 0 ? _a : '');
}
/**
 * The running REPL terminal, or a new one: the source tree's own `arrow` for a file of the Arrow repository,
 * the installed `arrow` for any other file. `undefined` (and an error message) when there is no `arrow`.
 */
function getReplTerminal(fileDir) {
    if (replTerminal && vscode.window.terminals.includes(replTerminal))
        return replTerminal;
    const repository = findArrowRepository(fileDir);
    if (repository) {
        replTerminal = vscode.window.createTerminal({ name: 'Arrow REPL', cwd: repository });
        replTerminal.sendText('cargo run -- --repl');
        return replTerminal;
    }
    const arrow = arrowProgram();
    if (!arrow) {
        vscode.window.showErrorMessage("Arrow REPL: 'arrow' was not found. Add its folder to PATH and restart VS Code, " +
            'or write its path in the setting "arrow.executablePath".');
        return undefined;
    }
    // The program itself is the terminal's process: no shell has to be started or to quote the path.
    replTerminal = vscode.window.createTerminal({
        name: 'Arrow REPL', cwd: fileDir, shellPath: arrow, shellArgs: ['--repl'],
    });
    return replTerminal;
}
/** The root of the Arrow repository that contains `dir` (its `Cargo.toml` defines the package `arrow`), if any. */
function findArrowRepository(dir) {
    for (let current = dir;; current = path.dirname(current)) {
        try {
            const manifest = fs.readFileSync(path.join(current, 'Cargo.toml'), 'utf8');
            if (/^name = "arrow"\r?$/m.test(manifest))
                return current;
        }
        catch {
            // No manifest here.
        }
        if (current === path.dirname(current))
            return undefined;
    }
}
// ===== Cell helpers =====
const CELL_MARKER = /^#%%/;
/**
 * Return the text of the `#%%`-delimited cell that contains the cursor line.
 * If no `#%%` marker surrounds the cursor, the entire document is treated as one cell.
 *
 * A marker is a `#%%` comment as the lexer sees it (`cellMarkerLines`), so a `#%%` line inside a
 * `"""…"""` string is not one (VSIX_update_plan.md 5-6).
 */
function getCellAtCursor(editor) {
    const doc = editor.document;
    const cursorLine = editor.selection.active.line;
    const lineCount = doc.lineCount;
    // ⚠ Falls back to the line regex only when the frontend (wasm) failed to load: then no analysis
    //   exists at all, and sending cells must still work. The only difference is the string case above.
    const markers = (0, wasm_providers_1.cellMarkerLines)(doc);
    const isMarker = (i) => (markers ? markers.has(i) : CELL_MARKER.test(doc.lineAt(i).text));
    let startLine = 0;
    for (let i = cursorLine; i >= 0; i--) {
        if (isMarker(i)) {
            startLine = i + 1; // skip the #%% marker line itself
            break;
        }
    }
    let endLine = lineCount - 1;
    for (let i = cursorLine + 1; i < lineCount; i++) {
        if (isMarker(i)) {
            endLine = i - 1;
            break;
        }
    }
    const range = new vscode.Range(startLine, 0, endLine, doc.lineAt(endLine).text.length);
    return doc.getText(range);
}
// ===== Language selectors =====
/**
 * `.ar` and `.ars` are registered as separate languages so the file explorer can
 * give them different icons; both get the full set of language features.
 * (`.arc` is a compiled binary module — icon only, no providers.)
 */
const ARROW_SELECTOR = [
    { language: 'arrow' },
    { language: 'arrow-stub' },
];
/** True for documents the language features apply to (`.ar` / `.ars`). */
function isArrowDocument(document) {
    return document.languageId === 'arrow' || document.languageId === 'arrow-stub';
}
// ===== Activation =====
function activate(context) {
    var _a;
    // 解析は wasm 版フロントエンド（= `cargo run` と同一のソース）が担う。
    // 読み込めない環境では言語機能を諦める。旧正規表現実装へは**戻さない**:
    // 二重実装を残すと「拡張だけ解釈がずれる」問題がそのまま生き延びるため。
    if (!(0, frontend_1.loadFrontend)(context.extensionPath)) {
        vscode.window.showErrorMessage(`Arrow: failed to load the language frontend — code intelligence is disabled. ` +
            `(${(_a = (0, frontend_1.frontendLoadError)()) !== null && _a !== void 0 ? _a : 'unknown error'})`);
        return;
    }
    // 組み込み関数（print / len / …）も同じフロントエンドで解析して取り込む。宣言の本文は
    // wasm が持っている（型検査器と同じ `builtins.ars`）。
    // 読めなくても言語機能は動く（組み込みが候補に出なくなるだけ）。
    (0, wasm_providers_1.loadPrelude)();
    const useArrowFolder = () => {
        const arrow = arrowProgram();
        (0, wasm_host_1.setHostArrowDir)(arrow ? path.dirname(arrow) : null);
    };
    useArrowFolder();
    context.subscriptions.push(vscode.window.onDidCloseTerminal(t => { if (t === replTerminal)
        replTerminal = undefined; }), vscode.languages.registerInlayHintsProvider(ARROW_SELECTOR, { provideInlayHints: wasm_providers_1.provideInlayHints }), vscode.languages.registerHoverProvider(ARROW_SELECTOR, { provideHover: wasm_providers_1.provideHover }), vscode.languages.registerDocumentSemanticTokensProvider(ARROW_SELECTOR, { provideDocumentSemanticTokens: wasm_providers_1.provideDocumentSemanticTokens }, wasm_providers_1.SEMANTIC_TOKENS_LEGEND), vscode.languages.registerCompletionItemProvider(ARROW_SELECTOR, { provideCompletionItems: wasm_providers_1.provideCompletionItems }, '.'), vscode.languages.registerDocumentSymbolProvider(ARROW_SELECTOR, { provideDocumentSymbols: wasm_providers_1.provideDocumentSymbols }), vscode.languages.registerSignatureHelpProvider(ARROW_SELECTOR, { provideSignatureHelp: wasm_providers_1.provideSignatureHelp }, '(', ','), vscode.languages.registerDefinitionProvider(ARROW_SELECTOR, { provideDefinition: wasm_providers_1.provideDefinition }));
    // ---- Send-to-REPL command ----
    context.subscriptions.push(vscode.commands.registerCommand('arrow.sendToRepl', () => {
        const editor = vscode.window.activeTextEditor;
        if (!editor || !isArrowDocument(editor.document)) {
            vscode.window.showWarningMessage('Arrow REPL: open a .ar file first.');
            return;
        }
        const fileDir = path.dirname(editor.document.uri.fsPath);
        const sel = editor.selection;
        let code;
        if (!sel.isEmpty) {
            code = editor.document.getText(sel);
        }
        else {
            code = getCellAtCursor(editor);
        }
        if (!code.trim())
            return;
        const terminal = getReplTerminal(fileDir);
        if (!terminal)
            return;
        terminal.show(true);
        terminal.sendText(code, false);
        terminal.sendText('\n' + REPL_SENTINEL);
    }));
    // ---- Diagnostics ----
    const diagCollection = vscode.languages.createDiagnosticCollection('arrow');
    const debounceMap = new Map();
    /** Debounce diagnostics so rapid edits don't trigger a rebuild on every keystroke. */
    function scheduleDiagnostics(document) {
        if (!isArrowDocument(document))
            return;
        const key = document.uri.toString();
        const existing = debounceMap.get(key);
        if (existing)
            clearTimeout(existing);
        debounceMap.set(key, setTimeout(() => {
            debounceMap.delete(key);
            // wasm 解析は 400 行のファイルで 1 ms 未満なので同期で足りる（import 先は初回だけ読み、
            // 以降は wasm が保持したものを使う）。
            try {
                diagCollection.set(document.uri, (0, wasm_providers_1.provideDiagnostics)(document));
            }
            catch { /* 解析に失敗しても拡張は生かす */ }
        }, 200));
    }
    context.subscriptions.push(diagCollection, vscode.workspace.onDidOpenTextDocument(doc => scheduleDiagnostics(doc)), vscode.workspace.onDidChangeTextDocument(e => scheduleDiagnostics(e.document)), vscode.workspace.onDidCloseTextDocument(doc => {
        diagCollection.delete(doc.uri);
        const key = doc.uri.toString();
        const t = debounceMap.get(key);
        if (t) {
            clearTimeout(t);
            debounceMap.delete(key);
        }
        (0, wasm_providers_1.forgetDocument)(doc);
    }));
    // ---- Imported files ----
    // 解析は import 先のモジュールを wasm の中に保持し、打鍵ごとには読み直さない（`invalidateModules`）。
    // import 先になりうるファイルが変わったら（保存・作成・削除）捨てて、開いているドキュメントを解析し直す。
    // ⚠ 拡張子は import の型の出所（`.ar` / `.arc` / `.ars` / `.py` / `.pyi` / `.h` / `.dll` / `.js` / `.rs`）と
    //   設定（`ar_config.json`）。ビルドなどで大量に変わるので、まとめて 1 回にする。
    const watcher = vscode.workspace.createFileSystemWatcher('**/*.{ar,arc,ars,py,pyi,h,hpp,dll,js,rs,json}');
    const reloadImports = () => {
        (0, frontend_1.invalidateModules)();
        (0, wasm_providers_1.clearAnalysisCache)();
        vscode.workspace.textDocuments.forEach(scheduleDiagnostics);
    };
    let reloadTimer;
    const onImportedFileChanged = () => {
        if (reloadTimer)
            clearTimeout(reloadTimer);
        reloadTimer = setTimeout(() => {
            reloadTimer = undefined;
            reloadImports();
        }, 300);
    };
    context.subscriptions.push(watcher, watcher.onDidChange(onImportedFileChanged), watcher.onDidCreate(onImportedFileChanged), watcher.onDidDelete(onImportedFileChanged), 
    // ワークスペースの外（Python の site-packages など）は見張らないので、手で読み直す口を残す。
    vscode.commands.registerCommand('arrow.reloadImports', reloadImports), vscode.workspace.onDidChangeConfiguration(e => {
        if (!e.affectsConfiguration('arrow.executablePath'))
            return;
        useArrowFolder();
        reloadImports();
    }));
    vscode.workspace.textDocuments.forEach(scheduleDiagnostics);
}
exports.activate = activate;
function deactivate() { }
exports.deactivate = deactivate;
//# sourceMappingURL=extension.js.map