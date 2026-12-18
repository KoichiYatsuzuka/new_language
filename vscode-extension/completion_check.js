// completion_check.js — 補完（provideCompletionItems）が、位置の種類ごとに出すべき候補を出すかを確かめる（open_bugs.md #86）。
//
//   cd vscode-extension && npm run compile:debug
//   ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe" completion_check.js     → 最後の行が COMPLETION: OK
//
// 見ているもの:
//   - 型の位置（`let x: |`・`-> |`・型引数の中 `list[|` / `dict[str, |`）は組み込みの型だけ（予約語・変数は出ない）
//   - 文の先頭は文の予約語（`let` / `if` / `return` …）、文の途中は式の予約語（`True` / `and` / `not` …）
//   - カーソルの直後からコメント・文字列が始まっても候補を出す。コメントの中・閉じていない文字列の中では出さない
// ⚠ 補完の提供元が候補を 1 件でも返すと、VS Code は単語の補完を出さない。以前は予約語の候補が無く、予約語は提供元が
//   空を返したときに文書の中に同じ単語があった場合だけ出ていた。
// ⚠ wasm は作らない（`crates/arrow-frontend` を先に作る）。
'use strict';
const Module = require('module');
const path = require('path');
const ext = __dirname;
const origLoad = Module._load.bind(Module);
Module._load = function (req, parent, isMain) {
    if (req === 'vscode') return require(path.join(ext, 'out_debug', 'vscode_mock'));
    return origLoad(req, parent, isMain);
};
const vscode = require(path.join(ext, 'out_debug', 'vscode_mock'));
const { loadFrontend, frontendLoadError } = require(path.join(ext, 'out_debug', 'frontend'));
const P = require(path.join(ext, 'out_debug', 'wasm_providers'));

/** メモリ上の文書（保存されていない文書として解析する）。 */
class Doc {
    constructor(text) {
        this._lines = text.split('\n');
        Doc.count = (Doc.count || 0) + 1;
        this.version = 1;
        this.languageId = 'arrow';
        const name = `untitled:completion_check_${Doc.count}.ar`;
        this.fileName = name;
        this.uri = { scheme: 'untitled', fsPath: name, toString: () => name };
        this.lineCount = this._lines.length;
    }
    lineAt(l) { return { text: this._lines[l] ?? '', range: null }; }
    getText(r) {
        if (!r) return this._lines.join('\n');
        if (r.start.line === r.end.line) return (this._lines[r.start.line] ?? '').slice(r.start.character, r.end.character);
        const parts = [];
        for (let i = r.start.line; i <= r.end.line; i++) {
            const ln = this._lines[i] ?? '';
            if (i === r.start.line) parts.push(ln.slice(r.start.character));
            else if (i === r.end.line) parts.push(ln.slice(0, r.end.character));
            else parts.push(ln);
        }
        return parts.join('\n');
    }
    getWordRangeAtPosition() { return undefined; }
}

if (!loadFrontend(ext)) {
    console.log(`frontend not loaded: ${frontendLoadError()}`);
    process.exit(1);
}
P.loadPrelude();

// [文書（| がカーソル）, 名前, 期待（+name は出る・-name は出ない）]
const CASES = [
    ['let x: |', 'annotation', '+int +Any +None +Self -let -if -x'],
    ['let x: in|', 'annotation, typing `in` (a keyword prefix)', '+int -let -if'],
    ['let x: list[|', 'type argument `list[`', '+int +str -if -let'],
    ['let n = 1\nlet x: dict[str, |', 'second type argument', '+int -n -if'],
    ['let n = 1\nlet x: Union[int, Option[|', 'nested type argument', '+int -n'],
    ['let n = 1\nlet x: dict[list[int], |', 'after a closed type argument', '+int -n'],
    ['fn f(let a: int) -> Option[|', 'return type argument', '+int -if'],
    ['let n = 1\nfn f(let a: int, |', 'next parameter (not a type)', '+mut +let -return'],
    ['let d = {1: 2}\nlet k = 1\nlet y = d[k, |', 'subscript comma (not a type)', '+k +True -return'],
    ['let n = 1\nlet y = foo(n, |', 'call comma', '+n +True +not -return -class'],
    ['let x: int = 1\n|', 'statement start', '+let +if +for +return +class +fn +match +True +x -and -in'],
    ['let x: int = 1\nfo|', 'statement start, typing `fo`', '+for +let'],
    ['let x: int = 1\nif x > 0:\n    re|', 'statement start in a block', '+return +raise'],
    ['let x: int = 1\nlet y = x a|', 'between operands', '+and +or +in +is +not -return -class -fn'],
    ['let x: int = 1\nlet y = |', 'right-hand side', '+True +None +not +if +x -return -class'],
    ['let xs = [1]\nfor mu|', 'for target', '+mut'],
    ['let x: |# note', 'a comment starts at the cursor', '+int'],
    ['let x = 1 # abc|', 'end of a comment', '-int -let'],
    ['let s = "abc|', 'unterminated string', '-int -let'],
    ['let s = "abc"|', 'after a closed string', '+and +not'],
    ['let s = "a\\"|', 'escaped quote, still open', '-int'],
    ['let s = r"a\\"|', 'raw string, closed', '+and'],
    ['let s = """ab"|', 'triple-quoted, still open', '-int'],
];

let failed = 0;
for (const [src, what, expect] of CASES) {
    const lines = src.split('\n');
    const li = lines.findIndex(l => l.includes('|'));
    const col = lines[li].indexOf('|');
    lines[li] = lines[li].replace('|', '');
    const items = P.provideCompletionItems(new Doc(lines.join('\n')), new vscode.Position(li, col));
    const names = new Set(items.map(i => (typeof i.label === 'string' ? i.label : i.label.label)));
    const bad = expect.split(' ').filter(Boolean).filter(e => (e[0] === '+') !== names.has(e.slice(1)));
    const keywords = items.filter(i => i.kind === vscode.CompletionItemKind.Keyword).length;
    if (bad.length) failed++;
    console.log(`${bad.length ? 'FAIL' : 'ok  '} ${what.padEnd(46)} items=${String(items.length).padStart(3)} keywords=${String(keywords).padStart(2)} ${bad.join(' ')}`);
}
console.log(failed ? `COMPLETION: FAILED ${failed} / ${CASES.length}` : `COMPLETION: OK (${CASES.length} cases)`);
process.exit(failed ? 1 : 0);
