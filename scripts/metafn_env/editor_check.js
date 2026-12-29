// editor_check.js — メタ関数の作成環境の試験のうち、VS Code 拡張の側（metafn_env_plan.md の 1-1・目標 1・5・6）。
//
//   ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe" editor_check.js <out_debug> <arrow_frontend.wasm> <vscode-extension> <arrow のフォルダ>
//
// scripts/metafn_env.ps1 が、専用の置き場にビルドした拡張（out_debug）と wasm を渡して呼ぶ。1 件ごとに
//   CASE<TAB><目標の番号><TAB>ok|NG<TAB><名前><TAB><外れた理由>
// を出し、最後の行は `DONE <件数>`（途中で落ちたときに「全部走った」と読まないため）。
//
// 文書の中の `@@` がカーソル（`@@@` なら、装飾子の `@` の後）。`|` は値テンプレートの `<|` と重なるので使わない。
'use strict';
const Module = require('module');
const fs = require('fs');
const path = require('path');

const [outDebug, wasm, extDir, arrowDir] = process.argv.slice(2);
const mock = path.join(outDebug, 'vscode_mock');
const origLoad = Module._load.bind(Module);
Module._load = (req, parent, isMain) => (req === 'vscode' ? require(mock) : origLoad(req, parent, isMain));
const vscode = require(mock);
const { loadFrontend, frontendLoadError, invalidateModules } = require(path.join(outDebug, 'frontend'));
const { setHostArrowDir } = require(path.join(outDebug, 'wasm_host'));
const P = require(path.join(outDebug, 'wasm_providers'));

if (!loadFrontend(extDir, wasm)) {
    console.log(`frontend not loaded: ${frontendLoadError()}`);
    process.exit(2);
}
P.loadPrelude();

/** この間に作る文書は `folder` にあるファイルとして解析する（相対の import を読ませる）。null は保存していない文書。 */
let folder = null;

/** メモリ上の文書（保存も実行もしていない文書として解析する）。 */
class Doc {
    constructor(text) {
        this._lines = text.split('\n');
        Doc.count = (Doc.count || 0) + 1;
        this.version = 1;
        this.languageId = 'arrow';
        const file = `metafn_env_${Doc.count}.ar`;
        const name = folder === null ? `untitled:${file}` : path.join(folder, file);
        this.fileName = name;
        this.uri = { scheme: folder === null ? 'untitled' : 'file', fsPath: name, toString: () => name };
        this.lineCount = this._lines.length;
    }
    lineAt(l) { return { text: this._lines[l] ?? '', range: null }; }
    getText(r) {
        if (!r) return this._lines.join('\n');
        if (r.start.line === r.end.line) return (this._lines[r.start.line] ?? '').slice(r.start.character, r.end.character);
        const parts = [this._lines[r.start.line].slice(r.start.character)];
        for (let i = r.start.line + 1; i < r.end.line; i++) parts.push(this._lines[i]);
        parts.push((this._lines[r.end.line] ?? '').slice(0, r.end.character));
        return parts.join('\n');
    }
    getWordRangeAtPosition() { return undefined; }
}

/** `@@` を取り除いた文書と、その位置。 */
function at(src) {
    const lines = src.split('\n');
    const li = lines.findIndex(l => l.includes('@@'));
    if (li < 0) throw new Error('no @@ in the case');
    const col = lines[li].lastIndexOf('@@');
    lines[li] = lines[li].slice(0, col) + lines[li].slice(col + 2);
    return { doc: new Doc(lines.join('\n')), pos: new vscode.Position(li, col) };
}

const textOf = v => (v == null ? '' : typeof v === 'string' ? v : Array.isArray(v) ? v.map(textOf).join('\n') : textOf(v.value ?? v.label ?? ''));

/** `+name -name` の書き方の期待を、名前の集まりと照らす。 */
function judge(expect, has) {
    return expect.split(' ').filter(Boolean).filter(e => (e[0] === '+') !== has(e.slice(1)));
}

let count = 0;
function run(goal, name, body) {
    let why;
    try { why = body(); } catch (e) { why = `threw: ${e && e.message}`; }
    count++;
    console.log(['CASE', goal, why ? 'NG' : 'ok', name, why || ''].join('\t').replace(/[\r\n]+/g, ' / '));
}

/** 補完の候補: `+x` は出る・`-x` は出ない。 */
function completion(goal, name, src, expect) {
    run(goal, name, () => {
        const { doc, pos } = at(src);
        const items = P.provideCompletionItems(doc, pos);
        const names = new Set(items.map(i => (typeof i.label === 'string' ? i.label : i.label.label)));
        const bad = judge(expect, n => names.has(n));
        return bad.length ? `${bad.join(' ')} (${items.length} items)` : '';
    });
}

/** ホバーの文面に `part` が全部含まれる。 */
function hover(goal, name, src, ...part) {
    run(goal, name, () => {
        const { doc, pos } = at(src);
        const h = P.provideHover(doc, pos);
        const text = h ? textOf(h.contents) : '';
        const missing = part.filter(p => !text.includes(p));
        return missing.length ? `no ${missing.map(m => JSON.stringify(m)).join(', ')} in ${JSON.stringify(text)}` : '';
    });
}

/** 引数の表示の文面に `part` が全部含まれる。 */
function signature(goal, name, src, ...part) {
    run(goal, name, () => {
        const { doc, pos } = at(src);
        const s = P.provideSignatureHelp(doc, pos);
        const text = s ? s.signatures.map(x => x.label).join('\n') : '';
        const missing = part.filter(p => !text.includes(p));
        return missing.length ? `no ${missing.map(m => JSON.stringify(m)).join(', ')} in ${JSON.stringify(text)}` : '';
    });
}

/** `@@` の行に波線が出て（文面に `part` を含む）、ほかの行には出ない。`part` が null なら、どこにも出ない。 */
function diagnostics(goal, name, src, part) {
    run(goal, name, () => {
        const { doc, pos } = part === null ? { doc: new Doc(src), pos: null } : at(src);
        const ds = P.provideDiagnostics(doc).map(d => ({ line: d.range.start.line, message: d.message }));
        const show = ds.map(d => `${d.line + 1}: ${d.message}`).join('; ') || 'none';
        if (part === null) return ds.length ? `unexpected: ${show}` : '';
        if (!ds.some(d => d.line === pos.line && d.message.includes(part))) return `missing at line ${pos.line + 1}: ${JSON.stringify(part)} (got ${show})`;
        return ds.some(d => d.line !== pos.line) ? `unexpected: ${show}` : '';
    });
}

const CLASS = 'class Pt:\n    let x: int\n    fn area(self) -> int:\n        return self.x\n';
const DECO = 'meta deco(m: meta_class) -> None:\n';
const FUNC = 'meta fdeco(m: meta_function) -> None:\n';
const MAKE = 'meta make(name: str, n: int) -> None:\n    quote code:\n        let <! name !> = <! n !>\n';
const PURE = 'pre text_of(m: meta_class) -> Code:\n    return m.code()\n';
const RUNTIME = 'fn logged(f: function) -> function:\n    return f\n';

// ── 目標 1: 書きながら解析できる（どれも呼んでいないメタ関数）───────────────────────────────
diagnostics(1, 'type error in a body that is never called', DECO + '    let n: int = "abc"@@\n    quote m.code()\n', "'n'");
diagnostics(1, 'undefined name in a body', DECO + '    let n = nowhere@@\n    quote m.code()\n', 'nowhere');
diagnostics(1, 'unknown projection', DECO + '    let n = m.no_such@@\n    quote m.code()\n', 'no_such');
diagnostics(1, 'broken `code:` fragment', DECO + '    quote code:\n        let = 3@@\n', '');
diagnostics(1, 'unclosed bracket in `code:`', DECO + '    quote code:\n        foo(1@@\nprint("next")\n', '(');
diagnostics(1, 'wrong target of a decorator', FUNC + '    quote m.code()\n@fdeco@@\n' + CLASS, 'meta_function');
diagnostics(1, 'a correct metafunction has no diagnostics', DECO + '    let n: int = len(m.fields)\n    quote m.code()\n@deco\n' + CLASS, null);
hover(1, 'inferred type of a local (`str`)', DECO + '    let na@@me2 = m.name\n    quote m.code()\n', 'str');
hover(1, 'inferred type of a local (`int`)', DECO + '    let co@@unt = len(m.fields)\n    quote m.code()\n', 'int');
hover(1, 'type of a loop variable', DECO + '    for @@f in m.fields:\n        print(f.name)\n    quote m.code()\n', 'meta_member');
hover(1, 'types stay when the expansion fails',
    DECO + '    let co@@unt = len(m.fields)\n    compile_error("stop")\n    quote m.code()\n@deco\n' + CLASS, 'int');
hover(1, 'types stay while another line is being typed', DECO + '    let co@@unt = len(m.fields)\n    let y = \n    quote m.code()\n', 'int');

// ── 目標 5: 補完・ホバー・引数の表示 ────────────────────────────────────────────────────────
completion(5, 'projections of a class', DECO + '    let a = m.@@\n    quote m.code()\n', '+name +kind +fields +methods +bases +code +has_field -params -return_type');
completion(5, 'projections of a function', FUNC + '    let a = m.@@\n    quote m.code()\n', '+name +params +return_type +conditions +code -fields -variants');
completion(5, 'projections of a field', DECO + '    for f in m.fields:\n        print(f.@@)\n    quote m.code()\n', '+name +type +mutable +access -params');
completion(5, 'attributes of a parameter', FUNC + '    for p in m.params:\n        print(p.@@)\n    quote m.code()\n', '+name +type +mutable +has_default +variadic -fields');
completion(5, 'methods of `Code`', DECO + '    let c = m.code()\n    quote c.@@\n', '+indent +dedent -append');
completion(5, 'statement start inside a metafunction', DECO + '    @@\n    quote m.code()\n', '+quote +let +compile_error -meta -pre');
completion(5, 'expression inside a metafunction', DECO + '    let a = @@\n    quote m.code()\n', '+code +reflect +gensym +literal +m -meta');
completion(5, 'inside `<! !>`', DECO + '    let size = 1\n    quote code:\n        let a = <! @@ !>\n', '+size +m +literal');
completion(5, 'statement start outside a metafunction', 'let x = 1\n@@\n', '+meta +pre +let -reflect -exprconst -quote -gensym -compile_error');
completion(5, 'statement start in a block outside a metafunction', 'fn f() -> None:\n    @@\n    pass\n', '+let -meta -pre -quote');
completion(5, 'expression outside a metafunction', 'let x = 1\nlet y = @@\n', '+x -reflect -code -gensym -meta');
completion(5, 'an argument of a call outside a metafunction', DECO + '    quote m.code()\n' + CLASS + 'deco(@@)\n', '+reflect +Pt -code -gensym');
completion(5, 'decorators after `@`', MAKE + PURE + RUNTIME + DECO + '    quote m.code()\n' + CLASS + '@@@\nclass Q:\n    let y: int\n', '+deco +checked +logged -text_of -print -Pt -let');
completion(5, 'decorators of a member', RUNTIME + DECO + '    quote m.code()\nclass Q:\n    @@@\n    let y: int\n', '+deco +checked -logged -let');
completion(5, 'declarations after `reflect(`', MAKE + DECO + '    quote m.code()\n' + CLASS + 'deco(reflect(@@))\n', '+Pt -make -let');
completion(5, 'members of `reflect(..)`', DECO + '    quote m.code()\n' + CLASS + 'print(reflect(Pt).@@)\n', '+fields +name -area');
completion(5, 'members of `reflect(..)` of a function', DECO + '    quote m.code()\nfn half(x: float) -> float:\n    return x\nprint(reflect(half).@@)\n', '+params +name -fields');
completion(5, 'members of a call that is not `reflect(..)`', CLASS + 'fn make() -> Pt:\n    return Pt(1, 2)\nprint(make().@@)\n', '-fields -print');
hover(5, 'a member of `reflect(..)`', DECO + '    quote m.code()\n' + CLASS + 'print(reflect(Pt).fi@@elds)\n', 'fields');
completion(5, 'the own `reflect` of the file', 'fn reflect(x: int) -> int:\n    return x\nlet k = 1\nprint(reflect(@@))\n', '+k +print');
completion(5, 'members of a type value', DECO + '    let t = m.fields[0].type\n    let n = t.@@\n    quote m.code()\n', '+name +without_values +class_info -fields');
completion(5, 'members of a type value (through a projection)', DECO + '    for f in m.fields:\n        print(f.type.@@)\n    quote m.code()\n', '+name +class_info');
completion(5, 'members of a type value outside a metafunction', 'let t = int\nlet n = t.@@\n', '-class_info -without_values');
completion(5, 'decorators inside `@[ ]`', MAKE + RUNTIME + DECO + '    quote m.code()\n' + CLASS + '@[make("a", 1), @@]\nclass Q:\n    let y: int\n', '+deco +checked -logged -Pt -let');
completion(5, 'an operand after `^`', 'let x = 1\nlet y = x ^ @@\n', '+x +int');
completion(5, 'a line after the metafunction', DECO + '    quote m.code()\n\n@@\nlet x = 1\n', '+meta +let -quote -gensym');
completion(5, 'a new line inside the metafunction', DECO + '    let a = 1\n    @@\nlet x = 1\n', '+quote +gensym +a');
hover(5, 'keyword `quote`', DECO + '    quo@@te m.code()\n', 'quote', 'Code');
hover(5, 'keyword `code`', DECO + '    quote co@@de:\n        pass\n', 'code', 'Code');
hover(5, '`meta` of a definition', 'me@@ta deco(m: meta_class) -> None:\n    quote m.code()\n', 'meta', 'quote');
hover(5, '`pre` of a definition', 'p@@re two() -> int:\n    return 2\n', 'pre', 'return');
hover(5, '`reflect`', DECO + '    quote m.code()\n' + CLASS + 'deco(refl@@ect(Pt))\n', 'reflect(宣言)');
hover(5, 'a variable named `meta`', 'let meta = 1\nprint(me@@ta)\n', 'meta: int');
hover(5, 'the own `reflect` of the file', 'fn reflect(x: int) -> int:\n    return x\nprint(refl@@ect(1))\n', 'fn reflect(let x: int) -> int');
hover(5, 'a class inside `reflect(..)`', DECO + '    quote m.code()\n' + CLASS + 'deco(reflect(P@@t))\n', 'class Pt');
hover(5, '`gensym`', DECO + '    let n = gen@@sym("a")\n    quote m.code()\n', 'gensym', '-> str');
hover(5, '`compile_error`', DECO + '    compile_@@error("a")\n    quote m.code()\n', 'compile_error', 'str');
hover(5, 'a projection', DECO + '    let n = m.fie@@lds\n    quote m.code()\n', 'fields', 'meta_member');
hover(5, 'signature of a metafunction', MAKE + 'ma@@ke("a", 1)\n', 'meta make', 'name: str', 'n: int');
hover(5, 'a decorator at its use', DECO + '    quote m.code()\n@de@@co\n' + CLASS, 'meta deco', 'meta_class');
signature(5, 'call of a metafunction', MAKE + 'make("a", @@)\n', 'name: str', 'n: int');
signature(5, '`gensym(`', DECO + '    let n = gensym(@@)\n    quote m.code()\n', 'gensym', 'str');
signature(5, '`m.has_field(`', DECO + '    let n = m.has_field(@@)\n    quote m.code()\n', 'has_field', 'str');

// ── `std_lib`（D-11）: 拡張が、利用者の `arrow` のフォルダの標準ライブラリを読む ────────────────────
const USE_LIB = 'from std_lib.class_tools import delegate\nclass Engine:\n    let rpm: int\n    fn speed(self) -> int:\n        return self.rpm\n';
// 保存していない文書はカレントディレクトリ（リポジトリの直下）の `std_lib` を読むので、`std_lib` の無いフォルダのファイルとして解析する
folder = path.join(__dirname, 'stdlib');
// 場所が決まっていないときの答えを持ち続けない（拡張は `arrow` を探す前に組み込みの宣言を解析し、設定も途中で変わる）
diagnostics('lib', 'no `arrow`: `std_lib` is not found', USE_LIB.replace('delegate\n', 'delegate@@\n'), 'std_lib');
setHostArrowDir(arrowDir);
invalidateModules();
diagnostics('lib', 'a decorator of `std_lib`', USE_LIB + 'class Car:\n    @delegate\n    let engine: Engine\nlet n: int = Car(Engine(1)).speed()\n', null);
hover('lib', 'the signature of `delegate`', USE_LIB + 'class Car:\n    @dele@@gate\n    let engine: Engine\n', 'delegate', 'meta_member');
completion('lib', 'an imported decorator after `@`', USE_LIB + 'class Car:\n    @@@\n    let engine: Engine\n', '+delegate +checked -Engine');
completion('lib', 'an imported metafunction is not offered after `reflect(`', USE_LIB + 'deco(reflect(@@))\n', '+Engine -delegate');

// ── import した宣言（D-14）────────────────────────────────────────────────────────────────────
folder = path.join(__dirname, 'imports');
const PARTS = 'from .part_mods.parts import Engine\nimport .part_mods.parts as p\n';
completion('imports', 'an imported class and a module after `reflect(`', PARTS + 'let k = 1\nprint(reflect(@@))\n', '+Engine +p +k -print -let');
completion('imports', 'the names of a module after `reflect(p.`', PARTS + 'print(reflect(p.@@))\n', '+Engine +Level +Meters');
diagnostics('imports', '`@delegate` of an imported class', 'from std_lib.class_tools import delegate\n' + PARTS + 'class Car:\n    @delegate\n    mut engine: p.Engine\nmut c = Car(Engine(1, p.Key(1)))\nc.rev()\nlet s: str = c.level()@@\n', "'s'");
hover('imports', 'an imported class inside `reflect(..)`', PARTS + 'let k = 1\nprint(reflect(Eng@@ine))\n', 'Engine');
completion('imports', 'members of `reflect(p.Engine)`', PARTS + 'print(reflect(p.Engine).@@)\n', '+fields +name -rev');
completion('imports', 'members of `reflect(p.Meters)`', PARTS + 'print(reflect(p.Meters).@@)\n', '+name -fields');
folder = null;

// ── 目標 6: `<! !>` の括弧 ─────────────────────────────────────────────────────────────────
const conf = JSON.parse(fs.readFileSync(path.join(extDir, 'language-configuration.json'), 'utf8').replace(/^\uFEFF/, ''));
const isPair = p => (Array.isArray(p) ? p[0] === '<!' && p[1] === '!>' : p.open === '<!' && p.close === '!>');
run(6, 'matching brackets (`brackets`)', () => ((conf.brackets || []).some(isPair) ? '' : 'no ["<!", "!>"]'));
run(6, 'bracket colours', () => {
    // `colorizedBracketPairs` を書かなければ `brackets` の対に色が付く
    const pairs = conf.colorizedBracketPairs || conf.brackets || [];
    return pairs.some(isPair) ? '' : 'no ["<!", "!>"]';
});
run(6, 'auto closing', () => ((conf.autoClosingPairs || []).some(isPair) ? '' : 'no { "open": "<!", "close": "!>" }'));
run(6, 'not a string or a comment in the grammar', () => {
    // VS Code は、文法が文字列・コメントとした範囲の括弧を対応付けない
    const text = fs.readFileSync(path.join(extDir, 'syntaxes', 'arrow.tmLanguage.json'), 'utf8').replace(/^\uFEFF/, '');
    const rules = [];
    (function walk(n) {
        if (n && typeof n === 'object') {
            if (typeof n.match === 'string' && n.match.includes('<!')) rules.push(n);
            Object.values(n).forEach(walk);
        }
    })(JSON.parse(text));
    if (!rules.length) return 'no rule for `<!`';
    const bad = rules.filter(r => /\b(string|comment)\b/.test(r.name || ''));
    return bad.length ? `scope ${bad.map(r => r.name).join(', ')}` : '';
});

console.log(`DONE\t${count}`);
