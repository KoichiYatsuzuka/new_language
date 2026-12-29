"use strict";
/**
 * analysis_store.ts — ドキュメントの解析結果（wasm が返す JSON）の型・キャッシュ・組み込みの宣言と、そこからの検索。
 *
 * 言語機能（`wasm_providers.ts`）はここから解析結果を引く。言語仕様の判断は持たない（wasm の答えを引くだけ）。
 */
Object.defineProperty(exports, "__esModule", { value: true });
exports.membersOf = exports.knownType = exports.lookup = exports.declarationAt = exports.isKeywordArgLabel = exports.wordAt = exports.tokenRange = exports.tokenIndexBefore = exports.tokenAt = exports.tokenIndexAt = exports.visibleSymbols = exports.inMetaFn = exports.freshParseFailed = exports.clearAnalysisCache = exports.forgetDocument = exports.getAnalysis = exports.analyzeDocument = exports.loadPrelude = exports.builtinDecorators = exports.metaPrelude = exports.preludeKeywords = exports.preludeTypes = exports.prelude = exports.cache = exports.useIndexOf = exports.typeRefsOf = void 0;
const path = require("path");
const vscode = require("vscode");
const frontend_1 = require("./frontend");
const wasm_host_1 = require("./wasm_host");
/**
 * `line:col` → その位置に書かれた型名。`analysis.typeRefs` の逆引き。
 *
 * 解析結果はバージョン単位でキャッシュされるので、索引も同じ寿命で持てる。
 */
const typeRefIndexCache = new WeakMap();
function typeRefsOf(analysis) {
    var _a;
    let index = typeRefIndexCache.get(analysis);
    if (!index) {
        index = new Map();
        // 旧い wasm（`typeRefs` を出さない版）と組み合わさっても落ちないようにする。
        for (const ref of (_a = analysis.typeRefs) !== null && _a !== void 0 ? _a : []) {
            index.set(`${ref.at.line}:${ref.at.col}`, ref.name);
        }
        typeRefIndexCache.set(analysis, index);
    }
    return index;
}
exports.typeRefsOf = typeRefsOf;
/** `line:col`（使っている位置）→ 宣言の位置（`null` は見えない名前）。`analysis.uses` の逆引き。 */
const useIndexCache = new WeakMap();
function useIndexOf(analysis) {
    var _a;
    let index = useIndexCache.get(analysis);
    if (!index) {
        index = new Map();
        for (const u of (_a = analysis.uses) !== null && _a !== void 0 ? _a : []) {
            index.set(`${u.at.line}:${u.at.col}`, u.decl);
        }
        useIndexCache.set(analysis, index);
    }
    return index;
}
exports.useIndexOf = useIndexOf;
exports.cache = new Map();
// ===== 組み込み関数のプレリュード =====
/**
 * 組み込み関数の宣言（`src/built_in_stab/builtins.ars`）を解析した結果。
 *
 * 組み込みも**同じフロントエンドで**解析する。TypeScript 側に組み込みの表を持たせると、
 * Rust 側に組み込みが増えたときに手で追随することになり、いま直している問題が
 * 小さい形で戻ってくる。
 *
 * ⚠ 本文は wasm から受け取る（`builtinsSource`）。型検査器が埋め込んでいるのと同じ本文なので、
 *   hover に出る組み込みと型検査が別々の宣言を見ることはない。以前は拡張が自前の
 *   `builtins.ars` を読んでいて、実行時に無い関数が並び、`code` が予約語になってからは
 *   丸ごと読めなくなっていた（読めないことに誰も気づかなかった）。
 */
exports.prelude = [];
let preludeMembers = {};
/**
 * 型注釈に書ける組み込みの型名（`int` / `list` / `Option` / `int32` …）。型検査器の表を wasm から受け取る。
 *
 * ⚠ `int` / `str` / `float` … は `builtins.ars` では変換関数（`fn int(..)`）なので、`prelude` には関数として載る。
 *   補完ではこちらを優先し、**型として**出す（型の位置で関数を外すと型名が 1 つも出なかった）。
 */
exports.preludeTypes = [];
/**
 * 組み込みの値（`str` / `list[T]` / `Result[T, E]` …）のメソッドの表（open_bugs.md #66）。型検査器が戻り値の型を引く表と
 * 同じもの（`src/type_check/builtin_method_sigs.rs`）を wasm から受け取る。レシーバの型ごとの表は `builtinValueMembers`。
 */
let builtinMethodTables = {};
/**
 * 補完に出す予約語（字句解析器の一覧・`lexer::KEYWORDS`）。wasm から受け取る（open_bugs.md #86）。
 *
 * ⚠ 補完の提供元が候補を 1 件でも返すと、VS Code は単語の補完（文書の中の単語）を出さない。以前はここに予約語が無く、
 *   予約語は提供元が空を返したときに文書の中に同じ単語があった場合だけ出ていた。
 */
exports.preludeKeywords = [];
/** メタ関数の中だけで見える組み込みの関数（`gensym` / `compile_error` / `literal`）。wasm から受け取る（metafn_env_plan.md 7-2）。 */
exports.metaPrelude = [];
/** `@` の後に書ける組み込みの装飾子（`checked`）。 */
exports.builtinDecorators = [];
/** 拡張の activate から 1 度だけ呼ぶ。失敗しても致命的ではない（組み込みが出ないだけ）。 */
function loadPrelude() {
    var _a;
    try {
        // 型名と予約語は組み込みの宣言が読めなくても出す（wasm の表から直接受け取る）。
        exports.preludeTypes = (0, frontend_1.builtinTypes)();
        exports.preludeKeywords = (0, frontend_1.keywords)();
        const meta = (0, frontend_1.metaBuiltins)();
        if (meta) {
            exports.builtinDecorators = meta.decorators;
            const declared = (0, frontend_1.analyze)(meta.source);
            exports.metaPrelude = ((_a = declared === null || declared === void 0 ? void 0 : declared.symbols) !== null && _a !== void 0 ? _a : []).filter(s => s.scope === 0);
        }
        const source = (0, frontend_1.builtinsSource)();
        if (source === null)
            return false;
        const result = (0, frontend_1.analyze)(source);
        if (!(result === null || result === void 0 ? void 0 : result.ok))
            return false;
        // トップレベル（スコープ 0）の宣言だけを組み込みとして扱う。
        // ⚠ 列挙の要素（`FileOpenMode.read` の `read`）は除く。宣言表ではスコープ 0 に載るが、
        //   名前だけで見える大域の名前ではない（`FileOpenMode.` の後の補完は `preludeMembers` が出す）。
        //   入れると `f.read()` の `read` の hover が `FileOpenMode.read` になり、素の補完にも
        //   `read` / `write` / `top` / `end` … が並ぶ。
        exports.prelude = result.symbols.filter(s => s.scope === 0 && s.kind !== 'enum_member');
        preludeMembers = result.members;
        builtinMethodTables = (0, frontend_1.builtinMethods)();
        builtinValueMemberCache.clear();
        return true;
    }
    catch {
        return false;
    }
}
exports.loadPrelude = loadPrelude;
/**
 * ドキュメント 1 つを wasm で解析する（キャッシュしない）。
 *
 * ファイルに保存されたドキュメントは**そのパスを渡す**。import は CLI と同じ規則でそこから探す
 * （`src/module_path.rs`）。カレントディレクトリ（CLI が `ar_config.json` を探す場所の 1 つ）には、
 * 利用者が `arrow` を走らせる場所に当たるワークスペースのフォルダを見せる（無ければファイルのディレクトリ）。
 */
function analyzeDocument(document) {
    var _a, _b;
    if (document.uri.scheme !== 'file') {
        return (0, frontend_1.analyze)(document.getText());
    }
    // ⚠ 絶対パスにそろえる（VS Code の `fsPath` は常に絶対だが、デバッグランナーは引数のまま渡す）。
    //   相対のままだと import の探索の起点とカレントディレクトリがずれる。
    const fsPath = path.resolve(document.uri.fsPath);
    const folder = (_b = (_a = vscode.workspace).getWorkspaceFolder) === null || _b === void 0 ? void 0 : _b.call(_a, document.uri);
    (0, wasm_host_1.setHostCwd)(folder ? folder.uri.fsPath : path.dirname(fsPath));
    return (0, frontend_1.analyze)(document.getText(), fsPath);
}
exports.analyzeDocument = analyzeDocument;
/**
 * ドキュメントを解析する（同一バージョンならキャッシュを返す）。
 *
 * 構文エラーのときは **`lastGood` を返す**。エディタのバッファは入力中ほぼ常に
 * 構文不正なので、そこで情報を捨てると「打っている最中だけ hover も補完も死ぬ」
 * という、直そうとしている問題より悪い状態になる。
 */
function getAnalysis(document) {
    var _a, _b, _c;
    const key = document.uri.toString();
    const entry = exports.cache.get(key);
    if (entry && entry.version === document.version) {
        return entry.view;
    }
    const result = analyzeDocument(document);
    const lastGood = (_a = entry === null || entry === void 0 ? void 0 : entry.lastGood) !== null && _a !== void 0 ? _a : null;
    if (!result) {
        // wasm 自体が使えない。旧実装へのフォールバックはしない（二重実装を残さないため）。
        exports.cache.set(key, { fresh: null, lastGood, view: lastGood, version: document.version });
        return lastGood;
    }
    if (!result.ok && result.recovered) {
        // 構文エラーだが、wasm がエラーの文を差し替えて読み直せた（open_bugs.md #68）。宣言・型は今のテキストのものなので
        // そのまま使い、次に読み直せなかったときの穴埋め（`lastGood`）にもする。`fresh` は null のまま（診断は構文エラー 1 件）。
        if (!result.tokens)
            result.tokens = [];
        result.sourceLines = document.getText().replace(/\r\n/g, '\n').split('\n');
        exports.cache.set(key, { fresh: null, lastGood: result, view: result, version: document.version });
        return result;
    }
    if (!result.ok) {
        // 構文エラー。宣言・スコープ・型は `lastGood`（**古いテキスト**）で埋めるしかないが、
        // `tokens` だけは今のテキストのものが来ている（`Lexer::tokenize()` は失敗しない）。
        // 差し替えないと、打っている最中ずっと**別の場所**に色が付く。
        const view = lastGood ? { ...lastGood, tokens: (_b = result.tokens) !== null && _b !== void 0 ? _b : [], metaFns: (_c = result.metaFns) !== null && _c !== void 0 ? _c : [], stale: true } : null;
        exports.cache.set(key, { fresh: null, lastGood, view, version: document.version });
        return view;
    }
    // `tokens` が無い wasm（このキーを出す前のビルド）と組み合わさっても落ちないようにする。
    // 色が出なくなるだけで、拡張全体は動く。
    if (!result.tokens)
        result.tokens = [];
    result.sourceLines = document.getText().replace(/\r\n/g, '\n').split('\n');
    exports.cache.set(key, { fresh: result, lastGood: result, view: result, version: document.version });
    return result;
}
exports.getAnalysis = getAnalysis;
/** ドキュメントが閉じられたらキャッシュを捨てる。 */
function forgetDocument(document) {
    exports.cache.delete(document.uri.toString());
}
exports.forgetDocument = forgetDocument;
/**
 * 解析キャッシュを全部捨てる。
 *
 * ⚠ **import 先が変わったら必ず呼ぶこと**（`invalidateModules` と対で・`extension.ts`）。キャッシュの鍵は
 *    `document.version` だけなので、テキストが変わらない限り古い解析結果（古い import 先の型）を返し続ける。
 */
function clearAnalysisCache() {
    exports.cache.clear();
}
exports.clearAnalysisCache = clearAnalysisCache;
/** この版の解析が構文エラーだったか（診断の出し分けに使う）。 */
function freshParseFailed(document) {
    const e = exports.cache.get(document.uri.toString());
    return !!e && e.version === document.version && e.fresh === null;
}
exports.freshParseFailed = freshParseFailed;
// ===== スコープ・シンボル探索 =====
/** `line` を含むスコープ id を、内側から外側へ並べて返す。 */
function scopeChainAt(analysis, line) {
    var _a, _b;
    // 行を含む最も内側のスコープを選ぶ（同じ行を含むものが複数あれば後ろ＝より内側）。
    let innermost = 0;
    analysis.scopes.forEach((s, id) => {
        const end = s.endLine < 0 ? Number.MAX_SAFE_INTEGER : s.endLine;
        if (line >= s.startLine && line <= end)
            innermost = id;
    });
    const chain = [];
    let cur = innermost;
    const guard = analysis.scopes.length + 1; // 壊れた親リンクで無限ループしない保険
    for (let i = 0; i < guard && cur >= 0; i++) {
        chain.push(cur);
        const parent = (_b = (_a = analysis.scopes[cur]) === null || _a === void 0 ? void 0 : _a.parent) !== null && _b !== void 0 ? _b : -1;
        cur = parent;
    }
    return chain;
}
/**
 * 位置がメタ関数の定義の中か。
 *
 * 範囲の後ろの空行は、`meta` / `pre` より右にカーソルがあるときだけ中とみなす（字下げして続きを書いている）。`character` を省けば行だけを見る。
 */
function inMetaFn(analysis, line, character = Number.MAX_SAFE_INTEGER) {
    var _a;
    return ((_a = analysis.metaFns) !== null && _a !== void 0 ? _a : []).some(m => line >= m.start.line && (m.endLine < 0 || line <= m.endLine) && character > m.start.col);
}
exports.inMetaFn = inMetaFn;
/**
 * `line` の位置から見える宣言を返す（内側のスコープが外側を隠す）。
 *
 * これがスコープ無視の名前列挙（旧実装はファイル内の全シンボルを 128 件返していた）を
 * 直している中核。可視性の判断はパーサが作ったスコープ木がそのまま根拠になる。
 */
function visibleSymbols(analysis, line, character) {
    const chain = scopeChainAt(analysis, line);
    const seen = new Set();
    const out = [];
    for (const scopeId of chain) {
        for (const s of analysis.symbols) {
            if (s.scope !== scopeId)
                continue;
            if (seen.has(s.name))
                continue;
            seen.add(s.name);
            out.push(s);
        }
    }
    // 組み込みは最も外側。ユーザーが同名を宣言していればそちらが勝つ。
    for (const s of inMetaFn(analysis, line, character) ? [...exports.metaPrelude, ...exports.prelude] : exports.prelude) {
        if (seen.has(s.name))
            continue;
        seen.add(s.name);
        out.push(s);
    }
    return out;
}
exports.visibleSymbols = visibleSymbols;
// ===== トークン列（自前の字句解析を置き換える土台） =====
/**
 * `analysis.tokens` の中で `pos` を覆うトークンの添字。無ければ -1。
 *
 * トークンは位置順に並んでいるので二分探索でよい。1 行あたり数十トークンでも
 * ファイル全体では数千になるため、hover のたびに線形走査はしない。
 */
function tokenIndexAt(analysis, pos) {
    const toks = analysis.tokens;
    let lo = 0, hi = toks.length - 1, found = -1;
    while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const t = toks[mid];
        const startsAfter = t.line > pos.line || (t.line === pos.line && t.col > pos.character);
        const endsBefore = t.endLine < pos.line
            || (t.endLine === pos.line && t.endCol <= pos.character);
        if (startsAfter)
            hi = mid - 1;
        else if (endsBefore)
            lo = mid + 1;
        else {
            found = mid;
            break;
        }
    }
    return found;
}
exports.tokenIndexAt = tokenIndexAt;
/** `pos` を覆うトークン。無ければ undefined。 */
function tokenAt(analysis, pos) {
    const i = tokenIndexAt(analysis, pos);
    return i < 0 ? undefined : analysis.tokens[i];
}
exports.tokenAt = tokenAt;
/**
 * `pos` の**直前**（同じ位置で終わるものを含む）にあるトークンの添字。
 *
 * `x.` の `.` や、呼び出しの `(` を後ろ向きに探すときの起点。行をまたいで
 * 正しく動くのが要点で、これができないと複数行にまたがる呼び出しを扱えない。
 */
function tokenIndexBefore(analysis, pos) {
    const toks = analysis.tokens;
    let lo = 0, hi = toks.length - 1, best = -1;
    while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const t = toks[mid];
        // t の終端が pos 以下なら候補。
        const endsAtOrBefore = t.endLine < pos.line
            || (t.endLine === pos.line && t.endCol <= pos.character);
        if (endsAtOrBefore) {
            best = mid;
            lo = mid + 1;
        }
        else
            hi = mid - 1;
    }
    return best;
}
exports.tokenIndexBefore = tokenIndexBefore;
/** トークンの範囲を VS Code の Range にする。 */
function tokenRange(t) {
    return new vscode.Range(t.line, t.col, t.endLine, t.endCol);
}
exports.tokenRange = tokenRange;
/**
 * 位置 `pos` にある識別子とその範囲。識別子トークンの上でなければ null。
 *
 * 旧実装は `getWordRangeAtPosition()` に識別子の正規表現を渡していたので、コメントや
 * 文字列の中の語も拾っていた（`# int を返す` の `int` に hover が出た）。いまはトークンが
 * `comment` / `str` かどうかを lexer が答えているので、その手の誤爆が構造的に起きない。
 */
function wordAt(document, analysis, pos) {
    const t = tokenAt(analysis, pos);
    if (!t || t.kind !== 'ident')
        return null;
    const range = tokenRange(t);
    return { word: document.getText(range), range };
}
exports.wordAt = wordAt;
/** `pos` の識別子が呼び出しのキーワード引数の名前（`(` か `,` の直後で、次が `=`）か。 */
function isKeywordArgLabel(document, analysis, pos) {
    const i = tokenIndexAt(analysis, pos);
    if (i < 1 || i + 1 >= analysis.tokens.length)
        return false;
    const prev = analysis.tokens[i - 1], next = analysis.tokens[i + 1];
    const text = (t) => document.getText(tokenRange(t));
    return next.kind === 'op' && text(next) === '='
        && prev.kind === 'op' && (text(prev) === '(' || text(prev) === ',');
}
exports.isKeywordArgLabel = isKeywordArgLabel;
/** ちょうどその位置で宣言されているシンボル（名前トークンの上にカーソルがある場合）。 */
function declarationAt(analysis, pos, word) {
    return analysis.symbols.find(s => s.at.line === pos.line && s.name === word &&
        pos.character >= s.at.col && pos.character <= s.at.col + s.name.length);
}
exports.declarationAt = declarationAt;
/**
 * その名前の宣言のうち、`line` から見えるもの。見えなければ `undefined`（name_scope_plan.md の 2-1）。
 *
 * ⚠ 見えない名前を**別の宣言に結び付けない**。以前は見えなければ「ファイル内で最初の同名の宣言」を返していたので、
 *   未宣言の `font` がクラスのフィールド `font` として hover され、定義へ移動もそこへ飛んだ（利用者の報告）。
 *   呼び出し元（hover・定義へ移動・シグネチャヘルプ・レシーバの型の推定）はどれも `undefined` を「出さない」として扱う。
 */
function lookup(analysis, name, line, at) {
    // 型検査器がこの位置の結び付きを決めていれば、それに従う（name_scope_plan.md の 2-2）。パーサのスコープ木は
    // ブロックスコープも宣言の順序も見ないので、ブロックの後・宣言より前の読みを中の宣言に結び付けてしまう。
    if (at) {
        const index = useIndexOf(analysis);
        const key = `${at.line}:${at.col}`;
        if (index.has(key)) {
            const decl = index.get(key);
            if (!decl)
                return undefined;
            const hit = analysis.symbols.find(s => s.name === name && s.at.line === decl.line && s.at.col === decl.col);
            if (hit)
                return hit;
        }
    }
    return visibleSymbols(analysis, line).find(s => s.name === name);
}
exports.lookup = lookup;
// ===== 型ごとのメンバの表 =====
/** 型名（メンバ表の鍵）として引けるか。 */
function knownType(analysis, t) {
    return !!t && (analysis.members[t] !== undefined || preludeMembers[t] !== undefined || builtinValueMembers(t) !== null);
}
exports.knownType = knownType;
/** `a, b[c, d], e` を最上位のカンマで分ける。 */
function splitTopLevel(s) {
    const out = [];
    let depth = 0;
    let start = 0;
    for (let i = 0; i < s.length; i++) {
        const c = s[i];
        if (c === '[' || c === '(')
            depth++;
        else if (c === ']' || c === ')')
            depth--;
        else if (c === ',' && depth === 0) {
            out.push(s.slice(start, i).trim());
            start = i + 1;
        }
    }
    out.push(s.slice(start).trim());
    return out;
}
const builtinValueMemberCache = new Map();
/**
 * 組み込みの値の型（`str` / `list[int]` / `dict[str, int]` / `Result[int, str]` …）のメソッドの表。型検査器が戻り値の型を
 * 引く表（`src/type_check/builtin_method_sigs.rs`）から作り、型引数（`T` / `K` / `V` / `E`）をレシーバの型で置き換える
 * （open_bugs.md #66）。組み込みの値の型でなければ null。
 */
function builtinValueMembers(typeName) {
    const cached = builtinValueMemberCache.get(typeName);
    if (cached !== undefined)
        return cached;
    let result = null;
    const m = /^(\w+)(?:\[(.*)\])?$/.exec(typeName.trim());
    const table = m ? builtinMethodTables[m[1]] : undefined;
    if (m && table) {
        const args = m[2] !== undefined ? splitTopLevel(m[2]) : [];
        // 型引数を書いていない（`list` だけ）ときは型引数の名前のまま出す
        const subst = new Map();
        table.params.forEach((p, i) => { if (args[i])
            subst.set(p, args[i]); });
        const re = table.params.length ? new RegExp(`\\b(${table.params.join('|')})\\b`, 'g') : null;
        const sub = (s) => s === null || !re ? s : s.replace(re, name => { var _a; return (_a = subst.get(name)) !== null && _a !== void 0 ? _a : name; });
        result = {
            bases: [],
            members: table.members.map(mem => ({
                name: mem.name,
                kind: mem.kind,
                type: sub(mem.type),
                access: mem.access,
                params: mem.params.map(p => {
                    var _a;
                    return ({
                        name: p.name,
                        label: (_a = sub(p.label)) !== null && _a !== void 0 ? _a : p.label,
                        type: sub(p.type),
                        optional: p.optional,
                        variadic: p.variadic,
                    });
                }),
            })),
        };
    }
    builtinValueMemberCache.set(typeName, result);
    return result;
}
/** 継承元トレイトのメンバも含めて集める。 */
function membersOf(analysis, typeName, seen = new Set()) {
    var _a, _b;
    if (seen.has(typeName))
        return [];
    seen.add(typeName);
    const table = (_b = (_a = analysis.members[typeName]) !== null && _a !== void 0 ? _a : preludeMembers[typeName]) !== null && _b !== void 0 ? _b : builtinValueMembers(typeName);
    if (!table)
        return [];
    const out = [...table.members];
    for (const base of table.bases)
        out.push(...membersOf(analysis, base, seen));
    return out;
}
exports.membersOf = membersOf;
//# sourceMappingURL=analysis_store.js.map