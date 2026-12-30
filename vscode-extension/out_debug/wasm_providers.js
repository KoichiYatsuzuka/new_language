"use strict";
/**
 * wasm_providers.ts — VS Code の言語機能 7 種を、Arrow の**本物のフロントエンド**で実装する。
 *
 * 解析は `frontend.ts` 経由で wasm（`crates/arrow-frontend`）に投げる。その中身は
 * `cargo run` が使うのと同一の lexer / parser / type_checker なので、ここには
 * 「Arrow の文法とはどういうものか」という判断が**一切無い**。このファイルがやるのは
 * 解析結果を VS Code のオブジェクトへ翻訳することだけ。
 *
 * 旧実装（analysis.ts / type_infer.ts）は行単位の正規表現で同じことを近似していたため、
 * Rust 側に構文が増えるたびに手で追随する必要があり、実際 16 個のキーワードが取り残されて
 * いた（`protocol` は宣言として認識すらされていなかった）。その構造的な原因を消すのが目的。
 */
Object.defineProperty(exports, "__esModule", { value: true });
exports.provideDiagnostics = exports.provideDocumentSymbols = exports.provideDefinition = exports.cellMarkerLines = exports.provideSignatureHelp = exports.provideCompletionItems = exports.provideDocumentSemanticTokens = exports.SEMANTIC_TOKENS_LEGEND = exports.provideInlayHints = exports.provideHover = exports.loadPrelude = exports.forgetDocument = exports.clearAnalysisCache = void 0;
const fs = require("fs");
const vscode = require("vscode");
const frontend_1 = require("./frontend");
const wasm_host_1 = require("./wasm_host");
const analysis_store_1 = require("./analysis_store");
const receiver_types_1 = require("./receiver_types");
var analysis_store_2 = require("./analysis_store");
Object.defineProperty(exports, "clearAnalysisCache", { enumerable: true, get: function () { return analysis_store_2.clearAnalysisCache; } });
Object.defineProperty(exports, "forgetDocument", { enumerable: true, get: function () { return analysis_store_2.forgetDocument; } });
Object.defineProperty(exports, "loadPrelude", { enumerable: true, get: function () { return analysis_store_2.loadPrelude; } });
// ===== 表示用の整形 =====
/** hover に出す 1 行目。`public mut x: int` / `fn f(let a: int) -> str` の形。 */
function renderSignature(sym, inferred) {
    var _a, _b, _c, _d, _e;
    if (sym.signature && (sym.kind === 'function' || sym.kind === 'generator')) {
        return `${sym.access ? sym.access + ' ' : ''}${sym.signature}`;
    }
    switch (sym.kind) {
        case 'class': return `class ${(_a = sym.signature) !== null && _a !== void 0 ? _a : sym.name}`;
        case 'tag': return (_b = sym.signature) !== null && _b !== void 0 ? _b : `tag ${sym.name}`;
        case 'trait': return `trait ${sym.name}`;
        case 'protocol': return `protocol ${sym.name}`;
        case 'enum': return `enum ${sym.name}`;
        case 'new_type': return `new_type ${sym.name}: ${(_c = sym.typeAnn) !== null && _c !== void 0 ? _c : '?'}`;
        case 'alias': return `alias ${sym.name}`;
        case 'module': return (_d = sym.signature) !== null && _d !== void 0 ? _d : `module ${sym.name}`;
        case 'enum_member': return `${sym.container}.${sym.name}`;
        default: {
            const ty = (_e = sym.typeAnn) !== null && _e !== void 0 ? _e : inferred;
            const prefix = [sym.access, sym.mutability].filter(Boolean).join(' ');
            const head = prefix ? `${prefix} ${sym.name}` : sym.name;
            return ty ? `${head}: ${ty}` : head;
        }
    }
}
/** hover に出すメンバの 1 行目。`fn read(let backward: bool)` / `FileOpenMode.read` / `let x: int` の形。 */
function renderMember(owner, mem) {
    var _a;
    if (mem.params) {
        const params = mem.params.filter(p => p.name !== 'self').map(p => p.label).join(', ');
        const [values, cond] = (_a = mem.dep) !== null && _a !== void 0 ? _a : ['', ''];
        return `fn ${mem.name}${values}(${params})${cond}` + (mem.type ? ` -> ${mem.type}` : '');
    }
    if (mem.kind === 'enum_member')
        return `${owner}.${mem.name}`;
    const head = mem.mutability ? `${mem.mutability} ${mem.name}` : mem.name;
    return mem.type ? `${head}: ${mem.type}` : head;
}
function symbolKindOf(kind) {
    switch (kind) {
        case 'class': return vscode.SymbolKind.Class;
        case 'trait':
        case 'protocol': return vscode.SymbolKind.Interface;
        case 'enum': return vscode.SymbolKind.Enum;
        case 'enum_member': return vscode.SymbolKind.EnumMember;
        case 'function':
        case 'generator': return vscode.SymbolKind.Function;
        case 'field': return vscode.SymbolKind.Field;
        case 'param': return vscode.SymbolKind.Variable;
        case 'module': return vscode.SymbolKind.Module;
        case 'new_type':
        case 'tag':
        case 'alias': return vscode.SymbolKind.TypeParameter;
        default: return vscode.SymbolKind.Variable;
    }
}
function completionKindOf(kind) {
    switch (kind) {
        case 'class': return vscode.CompletionItemKind.Class;
        case 'trait':
        case 'protocol': return vscode.CompletionItemKind.Interface;
        case 'enum': return vscode.CompletionItemKind.Enum;
        case 'enum_member': return vscode.CompletionItemKind.EnumMember;
        case 'function':
        case 'generator': return vscode.CompletionItemKind.Function;
        case 'method':
        case 'static_method': return vscode.CompletionItemKind.Method;
        case 'field': return vscode.CompletionItemKind.Field;
        case 'param': return vscode.CompletionItemKind.Variable;
        case 'module': return vscode.CompletionItemKind.Module;
        default: return vscode.CompletionItemKind.Variable;
    }
}
// ===== 1. Hover =====
function provideHover(document, position) {
    var _a, _b;
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    if (!analysis)
        return undefined;
    const w = (0, analysis_store_1.wordAt)(document, analysis, position);
    if (!w)
        return keywordHover(document, analysis, position);
    const declared = (0, analysis_store_1.declarationAt)(analysis, position, w.word);
    // 型検査器が「ここから見えない名前」と決めた位置には何も出さない（型も補わない・name_scope_plan.md の 2-2）。
    if (!declared && (0, analysis_store_1.useIndexOf)(analysis).get(`${w.range.start.line}:${w.range.start.character}`) === null) {
        return undefined;
    }
    let sym = declared !== null && declared !== void 0 ? declared : (0, analysis_store_1.lookup)(analysis, w.word, position.line, { line: w.range.start.line, col: w.range.start.character });
    // 型位置に書かれた名前で、引けた宣言が型でない（＝`int` のような型名/関数の兼用名）なら、
    // 関数のシグネチャを見せてはいけない。ユーザー定義のクラス・トレイト等はこの分岐を
    // 通さず下の通常経路へ流し、継承元や docstring も含めてそのまま見せる。
    if ((0, analysis_store_1.typeRefsOf)(analysis).has(`${position.line}:${w.range.start.character}`)
        && (!sym || !TYPE_TOKEN_OF[sym.kind])) {
        const md = new vscode.MarkdownString();
        md.appendCodeblock(`type ${w.word}`, 'arrow');
        return new vscode.Hover(md, w.range);
    }
    // `expr.name` の `name` は、レシーバの型のメンバとして引く（補完と同じ `receiverTypeAt` / `membersOf`）。
    // ⚠ 名前だけで引いた宣言が**レシーバの型のもの**なら従来どおりそれを見せる。名前が引けない・
    //   別の型の同名の宣言に当たった（`f.read()` の `read` が `FileOpenMode.read`）ときだけこの経路。
    //   組み込みの型（`FileObject`）のメソッドは利用者のファイルの宣言表に無いので、ここでしか引けない。
    const receiver = (0, receiver_types_1.receiverTypeAt)(analysis, document, w.range.start);
    // レシーバの型のメンバがこのファイルで宣言されていれば、その宣言を見せる（定義へ移動と同じ・name_scope_plan.md の 2-1）。
    // ⚠ 以前は名前だけで引いた「ファイル内で最初の同名の宣言」がたまたま同じメンバに当たって見えていた。
    if ((receiver === null || receiver === void 0 ? void 0 : receiver.type) && (sym === null || sym === void 0 ? void 0 : sym.container) !== receiver.type) {
        const owned = analysis.symbols.find(s => s.container === receiver.type && s.name === w.word);
        if (owned)
            sym = owned;
    }
    if ((receiver === null || receiver === void 0 ? void 0 : receiver.type) && (sym === null || sym === void 0 ? void 0 : sym.container) !== receiver.type) {
        const mem = (0, analysis_store_1.membersOf)(analysis, receiver.type).find(m => m.name === w.word);
        if (mem) {
            const md = new vscode.MarkdownString();
            md.appendCodeblock(renderMember(receiver.type, mem), 'arrow');
            md.appendMarkdown(`\n\nmember of \`${(0, receiver_types_1.shownOwner)(receiver.type)}\``);
            if (mem.doc)
                md.appendMarkdown('\n\n---\n\n' + mem.doc);
            return new vscode.Hover(md, w.range);
        }
    }
    // ⚠ `.` の後ろの名前を、名前だけで引いた**別のもの**の宣言として見せない（`mhn.warmup` の `warmup` に
    //   同じファイルの `fn warmup` を出していた・VSIX_update_plan.md D）。レシーバの型のメンバだけが正しい。
    if (receiver && !declared && (sym === null || sym === void 0 ? void 0 : sym.container) !== receiver.type)
        sym = undefined;
    // キーワード引数の名前（`f(a = 1)` の `a`）は変数ではない。式の型で補うと呼び出し全体の型（関数の型）を
    // その名前の型として見せてしまう（2-1 で `lookup` が別の宣言を返さなくなって表に出た）。
    if (!sym && (0, analysis_store_1.isKeywordArgLabel)(document, analysis, position))
        return undefined;
    // 宣言に紐づく推論型を優先し、無ければ**この識別子で終わる式**の型で補う（`exprTypeOfToken`）。
    // ⚠ 以前は同じ行でカーソルより左で終わる最も近い式の型を拾っていたので、型の付かない名前（見えない名前・
    //   内包表記の変数）に、隣の式の型（呼び出し先の関数の型など）を出していた（name_scope_plan.md の 2-1）。
    const tok = (0, analysis_store_1.tokenAt)(analysis, position);
    const inferred = (_a = sym === null || sym === void 0 ? void 0 : sym.inferred) !== null && _a !== void 0 ? _a : (tok ? (0, receiver_types_1.exprTypeOfToken)(analysis, tok) : undefined);
    if (!sym) {
        // 宣言が引けなくても、型検査器が式の型を出していれば見せる価値がある。
        if (!inferred)
            return undefined;
        const md = new vscode.MarkdownString();
        md.appendCodeblock(`${w.word}: ${inferred}`, 'arrow');
        return new vscode.Hover(md, w.range);
    }
    const md = new vscode.MarkdownString();
    // 型ガードで絞り込んだ位置（`if x is int:` の中・`else:` の中）は絞り込んだ型を見せる（open_bugs.md の #69）
    const narrowed = tok ? (0, receiver_types_1.narrowedTypeAt)(analysis, document, tok, sym) : undefined;
    if (narrowed) {
        md.appendCodeblock(renderSignature({ ...sym, typeAnn: null }, narrowed), 'arrow');
        md.appendMarkdown(`\n\nnarrowed from \`${(_b = sym.typeAnn) !== null && _b !== void 0 ? _b : sym.inferred}\``);
        return new vscode.Hover(md, w.range);
    }
    md.appendCodeblock(renderSignature(sym, inferred), 'arrow');
    if (sym.bases.length > 0 && (sym.kind === 'class' || sym.kind === 'trait')) {
        md.appendMarkdown(`\n\nimplements: ${sym.bases.map(b => `\`${b}\``).join(', ')}`);
    }
    if (sym.container) {
        md.appendMarkdown(`\n\nmember of \`${sym.container}\``);
    }
    if (sym.doc) {
        md.appendMarkdown('\n\n---\n\n' + sym.doc);
    }
    return new vscode.Hover(md, w.range);
}
exports.provideHover = provideHover;
/** 説明を持つ語（メタ関数の `meta` / `pre` / `reflect` / `code` / `quote`）のホバー（metafn_env_plan.md 7-3）。 */
function keywordHover(document, analysis, position) {
    const t = (0, analysis_store_1.tokenAt)(analysis, position);
    if (!t || t.kind !== 'keyword')
        return undefined;
    const range = (0, analysis_store_1.tokenRange)(t);
    const word = analysis_store_1.preludeKeywords.find(k => k.name === document.getText(range));
    if (!(word === null || word === void 0 ? void 0 : word.doc))
        return undefined;
    const md = new vscode.MarkdownString();
    md.appendCodeblock(word.name, 'arrow');
    md.appendMarkdown('\n\n' + word.doc);
    return new vscode.Hover(md, range);
}
// ===== 2. Inlay hints =====
function provideInlayHints(document, range) {
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    if (!analysis)
        return [];
    const hints = [];
    for (const sym of analysis.symbols) {
        // 注釈が既に書いてある宣言にヒントは要らない。
        if (sym.typeAnn)
            continue;
        if (sym.kind !== 'variable' && sym.kind !== 'param')
            continue;
        if (sym.at.line < range.start.line || sym.at.line > range.end.line)
            continue;
        // 推論型は型検査器の答えをそのまま使う（`inferred` は型検査器の束縛の記録）。
        const inferred = sym.inferred;
        if (!inferred)
            continue;
        const at = new vscode.Position(sym.at.line, sym.at.col + sym.name.length);
        const hint = new vscode.InlayHint(at, `: ${inferred}`, vscode.InlayHintKind.Type);
        hint.paddingLeft = false;
        hints.push(hint);
    }
    return hints;
}
exports.provideInlayHints = provideInlayHints;
// ===== 3. Semantic tokens =====
exports.SEMANTIC_TOKENS_LEGEND = new vscode.SemanticTokensLegend(['class', 'interface', 'enum', 'enumMember', 'function', 'method',
    'property', 'parameter', 'variable', 'namespace', 'type'], ['declaration']);
const TOKEN_TYPE_OF = {
    class: 'class',
    trait: 'interface',
    protocol: 'interface',
    enum: 'enum',
    enum_member: 'enumMember',
    function: 'function',
    generator: 'function',
    field: 'property',
    param: 'parameter',
    variable: 'variable',
    module: 'namespace',
    new_type: 'type',
    tag: 'type',
    alias: 'type',
};
/**
 * **型位置に現れた名前**が、同名の宣言を持つときのトークン種別。
 *
 * `TOKEN_TYPE_OF` と分けてあるのは、型位置では「関数」「変数」といった種別を
 * 採ってはいけないから。ここに載っていない種別（`function` など）だった場合は
 * 汎用の `type` に落とす — それが `int` を関数色にしないための分岐そのもの。
 */
const TYPE_TOKEN_OF = {
    class: 'class',
    trait: 'interface',
    protocol: 'interface',
    enum: 'enum',
    new_type: 'type',
    tag: 'type',
    alias: 'type',
};
function provideDocumentSemanticTokens(document) {
    const builder = new vscode.SemanticTokensBuilder(exports.SEMANTIC_TOKENS_LEGEND);
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    if (!analysis)
        return builder.build();
    // 宣言そのものには declaration 修飾を付ける。
    const declAt = new Map();
    for (const s of analysis.symbols)
        declAt.set(`${s.at.line}:${s.at.col}`, s);
    const uses = (0, analysis_store_1.useIndexOf)(analysis);
    const typeRefs = (0, analysis_store_1.typeRefsOf)(analysis);
    // 走るのは**識別子トークンだけ**。以前は行を `/[A-Za-z_]\w*/g` で総なめし、
    // 文字列とコメントを `maskLine()` で潰していたが、それは lexer とズレる
    // （複数行 `"""…"""` の 2 行目以降・`m"…"` / `$…$`・`r"` のプレフィックス）。
    // いまは「何が識別子か」を lexer が答えるので、その手の誤検出が構造的に起きない。
    let line = -1;
    let byName = new Map();
    for (let ti = 0; ti < analysis.tokens.length; ti++) {
        const t = analysis.tokens[ti];
        if (t.kind !== 'ident')
            continue;
        // 可視シンボルは行ごとに変わる。行が変わったときだけ引き直す。
        if (t.line !== line) {
            line = t.line;
            byName = new Map();
            for (const s of (0, analysis_store_1.visibleSymbols)(analysis, line)) {
                if (!byName.has(s.name))
                    byName.set(s.name, s);
            }
        }
        // 識別子は 1 行に収まる（複数行に跨るのは文字列だけ）。
        const length = t.endCol - t.col;
        const at = `${t.line}:${t.col}`;
        const decl = declAt.get(at);
        // 型位置の識別子は、**名前引きより先に**型として確定させる。
        // ここを通さないと `let x: int` の `int` が prelude の `fn int` に当たり、
        // 型名がキャスト関数として着色される。パーサが型位置だと言っている以上、
        // 名前が何であれ型が正しい。
        if (!decl && typeRefs.has(at)) {
            const named = byName.get(document.getText((0, analysis_store_1.tokenRange)(t)));
            const typeTok = (named && TYPE_TOKEN_OF[named.kind]) || 'type';
            builder.push(t.line, t.col, length, exports.SEMANTIC_TOKENS_LEGEND.tokenTypes.indexOf(typeTok), 0);
            continue;
        }
        // `a.B` の `B`（`.` の直後）は、このファイルのスコープの名前ではなく**レシーバのメンバ**。
        // レシーバ（モジュール・クラス）のメンバ表で引き、型・名前空間と分かれば決める。
        // ここを通さないと `cg.Adsorbate(` は宣言が見えず着色されないまま TextMate の
        // `function-call` に落ち、クラスが関数色になる。同名の別の名前（`byName`）も拾わない。
        if (!decl && (0, receiver_types_1.isAfterDot)(analysis, document, ti)) {
            const member = (0, receiver_types_1.memberAfterDot)(analysis, document, ti);
            const memberTok = member && (member.kind === 'module' ? 'namespace' : TYPE_TOKEN_OF[member.kind]);
            if (memberTok) {
                builder.push(t.line, t.col, length, exports.SEMANTIC_TOKENS_LEGEND.tokenTypes.indexOf(memberTok), 0);
            }
            // 引けなかった（フィールド・メソッド・未解決）ものは従来どおり TextMate に任せる。
            continue;
        }
        // 型検査器が使っている位置の結び付きを決めていれば、それに従う（見えない名前は着色しない・name_scope_plan.md の 2-2）。
        let sym = decl;
        if (!sym && uses.has(at)) {
            const target = uses.get(at);
            sym = target ? declAt.get(`${target.line}:${target.col}`) : undefined;
            if (!sym)
                continue;
        }
        sym !== null && sym !== void 0 ? sym : (sym = byName.get(document.getText((0, analysis_store_1.tokenRange)(t))));
        if (!sym)
            continue;
        const type = TOKEN_TYPE_OF[sym.kind];
        if (!type)
            continue;
        builder.push(t.line, t.col, length, exports.SEMANTIC_TOKENS_LEGEND.tokenTypes.indexOf(type), decl ? 1 : 0);
    }
    return builder.build();
}
exports.provideDocumentSemanticTokens = provideDocumentSemanticTokens;
// ===== 4. Completion =====
function provideCompletionItems(document, position) {
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    // 解析結果が無くても（wasm が使えない・解析が例外で終わり、それまでに通った結果も無い）組み込みの型と予約語は出す。
    // 以前は空を返し、VS Code の単語の補完（文書の中の単語）だけになっていた（open_bugs.md #86）。
    if (!analysis) {
        return [
            ...analysis_store_1.preludeTypes.map(builtinTypeItem),
            ...keywordItems(analysis_store_1.preludeKeywords, new Set(analysis_store_1.preludeTypes.map(t => t.name))),
        ];
    }
    // コメント・文字列の中では何も出さない。
    // 旧実装は `maskLine()` でレシーバの誤認（`# … functions.ar …` で `functions.` の
    // メンバが出た）だけは防いでいたが、スコープ補完はそのまま出ていた。
    // いまは lexer が「ここはコメント/文字列」と答えるので、まとめて止められる。
    if (insideCommentOrString(analysis, document, position))
        return [];
    const receiver = (0, receiver_types_1.receiverTypeAt)(analysis, document, position);
    if (receiver) {
        // `.` の直後で型が引けないなら**何も出さない**。スコープ内の名前を出すと
        // 明らかに無関係な候補が並ぶ（`c.` に 54 件出た）。
        if (receiver.type === null)
            return [];
        // 同名メンバは 1 件に畳む。クラスが明示 `__init__` を持ちつつ自動生成版も
        // AST に載る（シグネチャが違えば両方残る）ため、素直に出すと二重に見える。
        const uniq = new Map();
        for (const mem of (0, analysis_store_1.membersOf)(analysis, receiver.type)) {
            if (!uniq.has(mem.name))
                uniq.set(mem.name, mem);
        }
        const resolved = receiver.type;
        void resolved;
        return [...uniq.values()].map(mem => {
            var _a;
            const item = new vscode.CompletionItem(mem.name, completionKindOf(mem.kind));
            item.detail = mem.params
                ? `${mem.name}(${mem.params.filter(p => p.name !== 'self').map(p => p.label).join(', ')})`
                    + (mem.type ? ` -> ${mem.type}` : '')
                : ((_a = mem.type) !== null && _a !== void 0 ? _a : '');
            if (mem.doc)
                item.documentation = new vscode.MarkdownString(mem.doc);
            // private メンバは候補の末尾へ回す（消さないのは、クラス内からは正当なため）。
            item.sortText = mem.access === 'public' ? `0${mem.name}` : `9${mem.name}`;
            return item;
        });
    }
    // `.` の後ろでなければ、その位置から**見えている**名前だけを返す。
    // ただし型注釈位置なら型だけに絞る（`let x: ` の後ろに変数や関数を出さない）。
    const context = completionContext(analysis, document, position);
    const wantTypes = context === 'type';
    const visible = (0, analysis_store_1.visibleSymbols)(analysis, position.line, position.character);
    if (context === 'decorator' || context === 'meta_decorator') {
        const isRuntime = (sym) => context === 'decorator' && sym.kind === 'function' && !sym.metafn && !analysis_store_1.prelude.includes(sym);
        const own = visible.filter(sym => sym.metafn === 'meta' || (sym.imported && sym.kind === 'module') || isRuntime(sym));
        const builtin = analysis_store_1.builtinDecorators.filter(d => !own.some(sym => sym.name === d.name)).map(d => {
            const item = new vscode.CompletionItem(d.name, vscode.CompletionItemKind.Function);
            item.detail = `@${d.name}`;
            item.documentation = new vscode.MarkdownString(d.doc);
            return item;
        });
        return [...own.map(symbolItem), ...builtin];
    }
    if (context === 'meta_info') {
        // `reflect(..)` の対象は、前に宣言したもの（import した名前を含む。モジュールは `reflect(m.名前)` の入口）だけ。
        // メタ関数の中では、型パラメータの名前などは見ない
        const isTarget = (sym) => sym.scope === 0 && !sym.metafn && !sym.container
            && (META_INFO_KINDS.has(sym.kind) || (sym.imported && sym.kind === 'module')) && sym.at.line < position.line && analysis.symbols.includes(sym);
        return visible.filter(isTarget).map(symbolItem);
    }
    // 利用者が同じ名前を宣言していれば（`class Path:` など）そちらが勝つ。組み込みの関数（`fn int(..)`）は型に置き換える。
    const shadowed = new Set(visible.filter(sym => !analysis_store_1.prelude.includes(sym)).map(sym => sym.name));
    const types = analysis_store_1.preludeTypes.filter(t => !shadowed.has(t.name));
    const typeNames = new Set(types.map(t => t.name));
    const symbolItems = visible
        .filter(sym => !typeNames.has(sym.name))
        .filter(sym => !wantTypes || TYPE_TOKEN_OF[sym.kind] !== undefined)
        .map(symbolItem);
    // 予約語: 型の位置では出さない（型に書ける `None` / `Self` / `Any` … は組み込みの型として出る）。文の先頭では文の先頭に
    // 来る語（`let` / `if` / `return` …）、それ以外では文の途中に来る語（`True` / `and` / `mut` …）。
    // メタ関数の語は、書ける所だけ（`Keyword.places`）。
    const place = keywordPlace(analysis, document, position);
    const fits = (k) => (context === 'stmt' ? k.stmt : k.expr) && (!k.places || (place !== undefined && k.places.includes(place)));
    const keywordsHere = wantTypes ? [] : analysis_store_1.preludeKeywords.filter(k => fits(k) && !shadowed.has(k.name));
    return [...symbolItems, ...types.map(builtinTypeItem), ...keywordItems(keywordsHere, typeNames)];
}
exports.provideCompletionItems = provideCompletionItems;
/** メタ関数の語を出し分ける、カーソルの所。どれでもなければ undefined。 */
function keywordPlace(analysis, document, position) {
    if ((0, analysis_store_1.inMetaFn)(analysis, position.line, position.character))
        return 'inside';
    if (callContext(analysis, document, position))
        return 'argument';
    return /^\s/.test(document.lineAt(position.line).text) ? undefined : 'top';
}
/** `reflect(..)` の対象になる宣言の種類（クラス・trait・enum・関数・`gen`・`new_type`・変数）。 */
const META_INFO_KINDS = new Set(['class', 'trait', 'enum', 'function', 'generator', 'new_type', 'variable']);
/** 宣言 1 つの補完候補。 */
function symbolItem(sym) {
    const item = new vscode.CompletionItem(sym.name, completionKindOf(sym.kind));
    item.detail = renderSignature(sym);
    if (sym.doc)
        item.documentation = new vscode.MarkdownString(sym.doc);
    return item;
}
/** 予約語の補完候補。組み込みの型と同じ名前（`None` / `Any` …）は型の候補に任せて出さない。 */
function keywordItems(list, typeNames) {
    return list
        .filter(k => !typeNames.has(k.name))
        .map(k => {
        const item = new vscode.CompletionItem(k.name, vscode.CompletionItemKind.Keyword);
        item.detail = 'keyword';
        return item;
    });
}
/**
 * カーソルがコメント・文字列の中にいるか（補完を出さない）。
 *
 * ⚠ カーソルの位置で**始まる**トークンはカーソルを含まない。`let x: |# note` はコメントの手前で、以前はコメントの中と
 *   みなして補完が空になっていた（open_bugs.md #86）。
 * ⚠ カーソルの位置で**終わる**トークンは、コメントなら中にいる（行末まで続く・`# abc|`）。文字列は閉じていなければ中に
 *   いる（`"abc|`。閉じていない文字列は lexer がファイルの終わりまで読む）。
 */
function insideCommentOrString(analysis, document, position) {
    const here = (0, analysis_store_1.tokenAt)(analysis, position);
    if (here && (here.kind === 'comment' || here.kind === 'str')
        && !(here.line === position.line && here.col === position.character)) {
        return true;
    }
    const i = (0, analysis_store_1.tokenIndexBefore)(analysis, position);
    if (i < 0)
        return false;
    const t = analysis.tokens[i];
    if (t.endLine !== position.line || t.endCol !== position.character)
        return false;
    if (t.kind === 'comment')
        return true;
    return t.kind === 'str' && !stringIsClosed(document.getText((0, analysis_store_1.tokenRange)(t)));
}
/** 文字列のトークンの字が閉じの引用符で終わっているか（`insideCommentOrString`）。 */
function stringIsClosed(text) {
    const m = /^[A-Za-z]*("""|'''|"|'|\$)/.exec(text);
    if (!m)
        return true; // 引用符で始まらない形は、閉じているとみなす（補完を止めない）
    const quote = m[1];
    const body = text.slice(m[0].length);
    if (body.length < quote.length || !body.endsWith(quote))
        return false;
    // 閉じの引用符の直前の `\` が奇数個なら、その引用符はエスケープ（raw 文字列は除く）。
    if (/r/i.test(m[0].slice(0, m[0].length - quote.length)))
        return true;
    let backslashes = 0;
    for (let k = body.length - quote.length - 1; k >= 0 && body[k] === '\\'; k--)
        backslashes++;
    return backslashes % 2 === 0;
}
/**
 * 組み込みの型名の補完候補。型の位置でも式の位置（`x is int` / `int(s)` / `xs => py_list[int]`）でも型として出す。
 * 同名の変換関数（`fn int(..)`）があれば、そのシグネチャを説明に添える。
 */
function builtinTypeItem(t) {
    const item = new vscode.CompletionItem(t.name, vscode.CompletionItemKind.Class);
    item.detail = t.form;
    const conv = analysis_store_1.prelude.find(sym => sym.name === t.name && sym.kind === 'function');
    const lines = [t.doc];
    if (conv)
        lines.push('', '```arrow', renderSignature(conv), '```');
    item.documentation = new vscode.MarkdownString(lines.join('\n'));
    return item;
}
/**
 * カーソルの位置の種類: 型注釈の中（`type`・型だけを出す）か、`@` の後（`decorator`・関数も書ける所と、`meta_decorator`・配置メタ関数
 * だけの所）か、`reflect(` の後（`meta_info`・宣言だけを出す）か、文の先頭（`stmt`）か、文の途中（`expr`）か。
 *
 * `typeRefs` は使えない — 補完は入力途中に呼ばれるので構文エラー中がほとんどで、
 * そのとき `typeRefs` は lastGood（**古いテキスト**）由来になり位置が合わない。
 * トークン列は現在のテキストのものが必ず来るので、そちらで判定する。
 *
 * 打ちかけの語（カーソルの位置で終わる識別子・予約語。`let x: in|` の `in`・`fo|`）は読み飛ばして、その手前を見る。
 * 予約語の字の打ちかけを読み飛ばさないと、`in` で型の位置でなくなっていた（open_bugs.md #86）。
 * 手前が無いか行末（`newline`）なら文の先頭。型の位置は `inTypeAnnotation`。
 *
 * ⚠ トークン列には括弧の外の行末（`newline`）が入る。`if x:` / `fn f():` の**次の行の先頭**では直前が
 *   `newline` なので型の位置にならない（以前は改行が入らず、ブロックの 1 行目で型しか補完に出なかった・
 *   VSIX_update_plan.md 5-4）。括弧の中の改行（`fn f(a:` の次の行）は lexer が出さないので型の位置のまま。
 */
function completionContext(analysis, document, position) {
    let i = (0, analysis_store_1.tokenIndexBefore)(analysis, position);
    if (i >= 0) {
        const t = analysis.tokens[i];
        if ((t.kind === 'ident' || t.kind === 'keyword')
            && t.endLine === position.line && t.endCol === position.character) {
            i--;
        }
    }
    if (i < 0 || analysis.tokens[i].kind === 'newline')
        return 'stmt';
    const mark = decoratorMark(analysis, document, i);
    // 実行時の装飾子（関数）は、`fn` とクラスの前に 1 行に 1 つ書く。`@[a, |` とメンバーの前には書けない
    if (mark >= 0)
        return mark === i && !directlyInType(analysis, document, mark) ? 'decorator' : 'meta_decorator';
    if (opText(analysis, document, i) === '(' && (0, receiver_types_1.isBuiltinReflect)(analysis, document, i - 1))
        return 'meta_info';
    return inTypeAnnotation(analysis, document, i) ? 'type' : 'expr';
}
/** 添字 `i` の演算子の字。演算子でなければ空。 */
function opText(analysis, document, i) {
    const t = analysis.tokens[i];
    return (t === null || t === void 0 ? void 0 : t.kind) === 'op' ? document.getText((0, analysis_store_1.tokenRange)(t)) : '';
}
/** 添字 `k` のトークンが文の先頭か（コメントだけの行の後には `newline` が無い）。 */
function startsStatement(analysis, k) {
    const before = analysis.tokens[k - 1];
    return !before || before.kind === 'newline' || (before.kind === 'comment' && before.endLine < analysis.tokens[k].line);
}
/** 文の先頭のトークン `i` が、クラス・trait などの本体の直下にあるか（字下げの浅い、いちばん近い前の文で決める）。 */
function directlyInType(analysis, document, i) {
    for (let k = i - 1; k >= 0; k--) {
        const t = analysis.tokens[k];
        if (t.kind === 'newline' || t.kind === 'comment' || t.col >= analysis.tokens[i].col || !startsStatement(analysis, k))
            continue;
        return ['class', 'trait', 'protocol', 'enum'].includes(document.getText((0, analysis_store_1.tokenRange)(t)));
    }
    return false;
}
/** 添字 `i` のトークンの直後が装飾子の名前を書く所（`@|` と、`@[a, |` の並びの中）なら、その `@` の添字。違えば -1。 */
function decoratorMark(analysis, document, i) {
    let k = i;
    if (opText(analysis, document, k) === ',' || opText(analysis, document, k) === '[') {
        // `@[` まで戻る。間にあるのは、書き終えた装飾子（呼び出しの引数は括弧ごと飛ばす）
        let depth = 0;
        for (; k >= 0 && analysis.tokens[k].kind !== 'newline'; k--) {
            const s = opText(analysis, document, k);
            if (s === ')' || s === ']')
                depth++;
            else if (s === '[' && depth === 0)
                break;
            else if (s === '(' || s === '[') {
                if (depth === 0)
                    return -1;
                depth--;
            }
        }
        k--;
    }
    return opText(analysis, document, k) === '@' && startsStatement(analysis, k) ? k : -1;
}
/**
 * 添字 `i` のトークンの直後が型注釈の中か（`completionContext`）。
 *
 * - 直前が `:` か `->`（`let x: |` / `-> |`）。`:` は辞書リテラルやスライスでも使うが、そこで型候補が出ても
 *   実害が小さく、逆に `let x: ` を取りこぼすほうが痛い。
 * - 型引数の中（`list[|` / `dict[str, |` / `Union[int, Option[|`・open_bugs.md #86）: `[` / `,` から外へたどり、
 *   囲む `[` を 1 つ以上越えて、型の名前（識別子・予約語・`.`・閉じた `[..]`・`,`）だけを経て `:` / `->` に着けば型の位置。
 *   ほかのもの（`=` / `(` / 数・文字列 / 行末）に着いたら型の位置ではない（`d[k, |` / `f(a, |`）。囲む `[` を越えずに
 *   着いた `:`（`fn f(a: int, |`）も型の位置ではない（次は仮引数の名前）。
 */
function inTypeAnnotation(analysis, document, i) {
    const toks = analysis.tokens;
    const textOf = (k) => document.getText((0, analysis_store_1.tokenRange)(toks[k]));
    if (toks[i].kind !== 'op')
        return false;
    const first = textOf(i);
    if (first === ':' || first === '->')
        return true;
    if (first !== '[' && first !== ',')
        return false;
    let depth = 0; // たどる途中で閉じた `[..]` の深さ
    let opened = 0; // 越えた囲む `[` の数
    for (let k = i; k >= 0; k--) {
        const t = toks[k];
        if (t.kind === 'ident' || t.kind === 'keyword')
            continue;
        if (t.kind !== 'op')
            return false;
        const s = textOf(k);
        if (s === ']') {
            depth++;
            continue;
        }
        if (s === '[') {
            if (depth > 0)
                depth--;
            else
                opened++;
            continue;
        }
        if (s === ',' || s === '.')
            continue;
        if (depth === 0 && (s === ':' || s === '->'))
            return opened > 0;
        return false;
    }
    return false;
}
// ===== 5. Signature help =====
/**
 * カーソルが入っている呼び出しの「関数名」と「今何番目の引数か」を返す。
 *
 * トークン列を後ろ向きにたどるので、**呼び出しが複数行にまたがっていても効く**。
 * 旧実装は `document.lineAt(position.line)` で 1 行しか見ておらず、
 * 引数を改行で並べた呼び出しではシグネチャヘルプが出ないままだった。
 */
function callContext(analysis, document, position) {
    let i = (0, analysis_store_1.tokenIndexBefore)(analysis, position);
    let depth = 0;
    let argIndex = 0;
    for (; i >= 0; i--) {
        const t = analysis.tokens[i];
        // 括弧の外の行末（前の文）まで戻ったら、カーソルは呼び出しの中にいない。
        if (t.kind === 'newline')
            return undefined;
        if (t.kind !== 'op')
            continue;
        const text = document.getText((0, analysis_store_1.tokenRange)(t));
        if (text === ')' || text === ']' || text === '}')
            depth++;
        else if (text === '[' || text === '{') {
            if (depth === 0)
                return undefined; // 呼び出しではなく添字/辞書の中
            depth--;
        }
        else if (text === '(') {
            if (depth === 0) {
                const head = analysis.tokens[i - 1];
                if (!head || head.kind !== 'ident')
                    return undefined;
                return { name: document.getText((0, analysis_store_1.tokenRange)(head)), argIndex, head };
            }
            depth--;
        }
        else if (text === ',' && depth === 0)
            argIndex++;
    }
    return undefined;
}
function provideSignatureHelp(document, position) {
    var _a;
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    if (!analysis)
        return undefined;
    const ctx = callContext(analysis, document, position);
    if (!ctx)
        return undefined;
    // `mod.f(` / `obj.m(`: レシーバの型のメンバのシグネチャ。⚠ 名前だけで引き直さない（同じ名前の別の関数の
    // シグネチャが出ていた・VSIX_update_plan.md 5-2）。
    const receiver = (0, receiver_types_1.receiverTypeAt)(analysis, document, new vscode.Position(ctx.head.line, ctx.head.col));
    if (receiver) {
        if (!receiver.type)
            return undefined;
        const owner = receiver.type;
        const mem = (0, analysis_store_1.membersOf)(analysis, owner).find(m => m.name === ctx.name);
        if (!(mem === null || mem === void 0 ? void 0 : mem.params))
            return undefined;
        const ps = mem.params.filter(p => p.name !== 'self');
        const info = new vscode.SignatureInformation(renderMember(owner, mem));
        info.parameters = ps.map(p => new vscode.ParameterInformation(p.label));
        if (mem.doc)
            info.documentation = new vscode.MarkdownString(mem.doc);
        const help = new vscode.SignatureHelp();
        help.signatures = [info];
        help.activeSignature = 0;
        help.activeParameter = Math.min(ctx.argIndex, Math.max(ps.length - 1, 0));
        return help;
    }
    // 関数・ジェネレータ、またはクラス名（＝自動生成コンストラクタ）。
    const sym = (0, analysis_store_1.lookup)(analysis, ctx.name, position.line);
    let label;
    let params = [];
    if (sym && (sym.kind === 'function' || sym.kind === 'generator') && sym.signature) {
        label = sym.signature;
        params = sym.bases.filter(p => p !== 'self');
    }
    else if (sym && sym.kind === 'class') {
        const init = (0, analysis_store_1.membersOf)(analysis, sym.name).find(m => m.name === '__init__');
        const ps = ((_a = init === null || init === void 0 ? void 0 : init.params) !== null && _a !== void 0 ? _a : []).filter(p => p.name !== 'self');
        label = `${sym.name}(${ps.map(p => p.label).join(', ')})`;
        params = ps.map(p => p.label);
    }
    if (!label)
        return undefined;
    const info = new vscode.SignatureInformation(label);
    info.parameters = params.map(p => new vscode.ParameterInformation(p));
    if (sym === null || sym === void 0 ? void 0 : sym.doc)
        info.documentation = new vscode.MarkdownString(sym.doc);
    const help = new vscode.SignatureHelp();
    help.signatures = [info];
    help.activeSignature = 0;
    help.activeParameter = Math.min(ctx.argIndex, Math.max(params.length - 1, 0));
    return help;
}
exports.provideSignatureHelp = provideSignatureHelp;
// ===== REPL のセル =====
/**
 * REPL へ送るセルの区切り（行頭の `#%%` で始まる**コメント**）がある行（0 始まり）。解析できないときは null。
 *
 * ⚠ 以前は行に `/^#%%/` を当てていたので、`"""…"""` の中の行頭にある `#%%`（lexer では文字列の中身）も
 *   区切りにしていた（VSIX_update_plan.md 5-6）。lexer がコメントとした範囲だけを見る。
 */
function cellMarkerLines(document) {
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    if (!analysis)
        return null;
    const lines = new Set();
    for (const t of analysis.tokens) {
        if (t.kind !== 'comment' || t.col !== 0)
            continue;
        if (document.getText(new vscode.Range(t.line, 0, t.line, 3)) === '#%%')
            lines.add(t.line);
    }
    return lines;
}
exports.cellMarkerLines = cellMarkerLines;
// ===== 6. Go to definition =====
function provideDefinition(document, position) {
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    if (!analysis)
        return undefined;
    const w = (0, analysis_store_1.wordAt)(document, analysis, position);
    if (!w)
        return undefined;
    // 宣言そのものの上（`import ..base` の `base` など）なら、その宣言の行き先。⚠ 直前が `.` でも
    // メンバ参照ではないので、下のレシーバの経路より先に見る。
    const declared = (0, analysis_store_1.declarationAt)(analysis, position, w.word);
    if (declared)
        return symbolLocation(document, declared);
    // `obj.member` の member なら、レシーバの型のメンバ宣言へ飛ばす。
    // 直前のトークンが `.` かをトークン列で見る（行頭が `.` の継続行でも効く）。
    const prev = analysis.tokens[(0, analysis_store_1.tokenIndexAt)(analysis, position) - 1];
    if (prev && prev.kind === 'op' && document.getText((0, analysis_store_1.tokenRange)(prev)) === '.') {
        const recv = (0, receiver_types_1.receiverTypeAt)(analysis, document, new vscode.Position(prev.endLine, prev.endCol));
        if (recv === null || recv === void 0 ? void 0 : recv.type) {
            // import 先のメンバ（`mod.f`・import したクラスのメソッド）は定義の場所を持つ。
            const mem = (0, analysis_store_1.membersOf)(analysis, recv.type).find(m => m.name === w.word);
            if (mem === null || mem === void 0 ? void 0 : mem.def)
                return defLocation(mem.def);
            const member = analysis.symbols.find(s => s.container === recv.type && s.name === w.word);
            if (member) {
                return new vscode.Location(document.uri, new vscode.Position(member.at.line, member.at.col));
            }
        }
        // ⚠ レシーバの付いた名前は、**名前だけで探し直さない**。以前はここから下の `lookup` に落ち、
        //   `mhn.warmup()` の `warmup` から同じファイルの無関係な `fn warmup` に飛んでいた（VSIX_update_plan.md D）。
        return undefined;
    }
    const sym = (0, analysis_store_1.lookup)(analysis, w.word, position.line, { line: w.range.start.line, col: w.range.start.character });
    if (!sym)
        return undefined;
    // 組み込み（builtins.ars 由来）はこのファイルの中に定義が無いので飛ばない。
    if (analysis_store_1.prelude.includes(sym))
        return undefined;
    return symbolLocation(document, sym);
}
exports.provideDefinition = provideDefinition;
/**
 * 宣言の行き先。import で束縛した名前は import 先の定義（`def`）。⚠ その `at` は import 文なので、`def` が
 * 無ければ飛ばない（以前は import 文に飛んで終わっていた・VSIX_update_plan.md D）。
 */
function symbolLocation(document, sym) {
    if (sym.def)
        return defLocation(sym.def);
    if (sym.imported)
        return undefined;
    return new vscode.Location(document.uri, new vscode.Position(sym.at.line, sym.at.col));
}
/**
 * 解析結果の定義の場所（[`DefLoc`]）を VS Code の位置にする。ファイルが無ければ undefined。
 *
 * 列は文字単位で来る（wasm にはそのファイルの本文が無い・`analyze.rs` の `def_json`）ので、その行を読んで
 * UTF-16 に直す。⚠ 読めなかったら飛ばない（列のずれた位置へ黙って飛ばさない）。
 */
function defLocation(def) {
    var _a;
    const host = (0, wasm_host_1.toHostPath)(def.file);
    if (!host)
        return undefined;
    let text;
    try {
        text = fs.readFileSync(host, 'utf8');
    }
    catch {
        return undefined;
    }
    // ⚠ lexer は先頭の BOM を読み飛ばしてから数える（`Lexer::new`）。VS Code も BOM を行に含めない。
    const line = (_a = text.replace(/^﻿/, '').split(/\r?\n/)[def.line]) !== null && _a !== void 0 ? _a : '';
    const col = Array.from(line).slice(0, def.charCol).join('').length;
    return new vscode.Location(vscode.Uri.file(host), new vscode.Position(def.line, col));
}
// ===== 7. Document symbols（アウトライン） =====
function provideDocumentSymbols(document) {
    var _a, _b;
    const analysis = (0, analysis_store_1.getAnalysis)(document);
    if (!analysis)
        return [];
    const byScope = new Map();
    const containers = new Map();
    // 宣言順に作る（親は子より先に現れる）。
    for (const sym of analysis.symbols) {
        if (sym.kind === 'param')
            continue;
        const range = new vscode.Range(sym.at.line, sym.at.col, sym.at.line, sym.at.col + sym.name.length);
        const node = new vscode.DocumentSymbol(sym.name, renderSignature(sym), symbolKindOf(sym.kind), range, range);
        if (sym.bodyScope !== null && sym.bodyScope !== undefined) {
            containers.set(sym.bodyScope, node);
        }
        const list = (_a = byScope.get(sym.scope)) !== null && _a !== void 0 ? _a : [];
        list.push(node);
        byScope.set(sym.scope, list);
    }
    // 子スコープの宣言を、そのスコープを本体に持つ宣言へぶら下げる。
    for (const [scopeId, nodes] of byScope) {
        const parent = containers.get(scopeId);
        if (parent)
            parent.children = nodes;
    }
    return (_b = byScope.get(0)) !== null && _b !== void 0 ? _b : [];
}
exports.provideDocumentSymbols = provideDocumentSymbols;
// ===== 8. Diagnostics =====
function provideDiagnostics(document) {
    var _a, _b, _c;
    if (!(0, frontend_1.isFrontendReady)())
        return [];
    const key = document.uri.toString();
    const entry = analysis_store_1.cache.get(key);
    // 解析を（必要なら）走らせてキャッシュを更新する。
    (0, analysis_store_1.getAnalysis)(document);
    const updated = analysis_store_1.cache.get(key);
    // 構文エラー中は型診断を出さない。壊れた AST から出るエラーは的外れになるうえ、
    // 打っている最中ずっと赤線が点滅する。構文エラー自体だけを 1 件出す。
    if ((0, analysis_store_1.freshParseFailed)(document)) {
        const raw = (0, analysis_store_1.analyzeDocument)(document);
        const message = (0, wasm_host_1.displayPaths)((_a = raw === null || raw === void 0 ? void 0 : raw.parseError) !== null && _a !== void 0 ? _a : 'parse error');
        // 位置はパーサが控えたもの（止まったトークン）。以前はエラー文章を
        // 正規表現で読み直していたが、あれは「メッセージの書き方」に依存する推測だった。
        const at = (_b = raw === null || raw === void 0 ? void 0 : raw.parseErrorAt) !== null && _b !== void 0 ? _b : null;
        let range;
        if (at) {
            // 波線はそのトークン 1 個分。トークン列は構文エラー中も現在のテキストのもの。
            const t = (raw === null || raw === void 0 ? void 0 : raw.tokens)
                ? (0, analysis_store_1.tokenAt)(raw, new vscode.Position(at.line, at.col))
                : undefined;
            range = t ? (0, analysis_store_1.tokenRange)(t) : new vscode.Range(at.line, at.col, at.line, at.col + 1);
        }
        else {
            range = document.lineAt(Math.max(document.lineCount - 1, 0)).range;
        }
        const d = new vscode.Diagnostic(range, message, vscode.DiagnosticSeverity.Error);
        d.source = 'arrow';
        return [d];
    }
    const analysis = (_c = updated === null || updated === void 0 ? void 0 : updated.fresh) !== null && _c !== void 0 ? _c : entry === null || entry === void 0 ? void 0 : entry.fresh;
    if (!analysis)
        return [];
    return analysis.diagnostics.map(d => toDiagnostic(document, analysis, d));
}
exports.provideDiagnostics = provideDiagnostics;
function toDiagnostic(document, analysis, d) {
    let range;
    if (d.at) {
        // 波線の長さは、その位置にあるトークンの実際の長さ。旧実装は
        // `/[A-Za-z_]\w*/` を当てていたので、演算子や文字列リテラルを指す診断では
        // 常に 1 文字になっていた。
        const t = (0, analysis_store_1.tokenAt)(analysis, new vscode.Position(d.at.line, d.at.col));
        range = t
            ? (0, analysis_store_1.tokenRange)(t)
            : new vscode.Range(d.at.line, d.at.col, d.at.line, d.at.col + 1);
    }
    else {
        // 位置が無い診断（型検査器が span を持たないケース）はファイル先頭 1 文字に置く。
        // 捨てないのは、`class_trait_error.ar` の「mut フィールドに既定値」のように
        // 実際のエラーがここにしか現れないものがあるため。
        range = new vscode.Range(0, 0, 0, 1);
    }
    const diag = new vscode.Diagnostic(range, (0, wasm_host_1.displayPaths)(d.message), d.severity === 0 ? vscode.DiagnosticSeverity.Error : vscode.DiagnosticSeverity.Warning);
    diag.source = d.source || 'arrow';
    return diag;
}
//# sourceMappingURL=wasm_providers.js.map