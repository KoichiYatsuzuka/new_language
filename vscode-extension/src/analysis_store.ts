/**
 * analysis_store.ts — ドキュメントの解析結果（wasm が返す JSON）の型・キャッシュ・組み込みの宣言と、そこからの検索。
 *
 * 言語機能（`wasm_providers.ts`）はここから解析結果を引く。言語仕様の判断は持たない（wasm の答えを引くだけ）。
 */

import * as path from 'path';
import * as vscode from 'vscode';
import { analyze, builtinMethods, builtinTypes, builtinsSource, keywords, metaBuiltins, type AnalysisResult, type BuiltinMethodTable, type BuiltinType, type Keyword } from './frontend';
import { setHostCwd } from './wasm_host';

// ===== 解析結果の型（frontend が返す JSON の形） =====

interface Pos { line: number; col: number }

/**
 * 定義の場所（別のファイルでもよい・`analyze.rs` の `def_json`）。行は 0 始まり、列は **0 始まりの文字単位**
 * （UTF-16 ではない）で、パスは wasm の形（`/D:/a/b.ar`）。[`defLocation`] で VS Code の位置に直す。
 */
export interface DefLoc { file: string; line: number; charCol: number }

/** 宣言 1 件。`at` は名前トークンの位置（0 始まり）。 */
export interface Symbol {
    name: string;
    kind: string;
    at: Pos;
    mutability: string | null;
    typeAnn: string | null;
    /** 注釈が無い宣言の型（型検査器が束縛した瞬間に記録した型・`type_check::BindingRecord`）。 */
    inferred: string | null;
    signature: string | null;
    doc: string | null;
    access: string | null;
    container: string | null;
    bases: string[];
    scope: number;
    bodyScope: number | null;
    /** 定義が `at` 以外（import 先）にあるときの場所。 */
    def?: DefLoc | null;
    /** import で束縛した名前（`at` は import 文）。`def` が無くても `at` へは飛ばない。 */
    imported?: boolean;
    /** メタ関数の種類。装飾子に書けるのは `meta` だけで、どちらも `reflect(..)` の対象にはならない。 */
    metafn?: 'meta' | 'pre' | null;
}

interface Scope { parent: number; startLine: number; endLine: number }
interface ExprType { at: Pos; type: string }
/**
 * 識別子を**使っている位置**が指す宣言（型検査器の結び付き・name_scope_plan.md の 2-2）。
 * `decl` は宣言の名前の位置。`null` は「ここから見えない名前」（型検査のエラー）で、hover も定義へ移動も出さない。
 */
interface NameUse { at: Pos; decl: Pos | null }
/** メタ関数の定義 1 つの範囲（`start` は `meta` / `pre` の位置・`endLine` は次の文の手前の行で、ファイルの終わりまでなら -1）。 */
interface MetaFn { start: Pos; endLine: number }
/**
 * 型注釈位置に現れた型名 1 件（`let x: int` の `int`）。
 *
 * これはパーサ（`parse_type_expr`）だけが知っている事実で、**名前からは復元できない**。
 * `int` / `str` / `float` / `bool` / `uint` / `set` / `slice` / `path` / `type` の 9 個は
 * 型名であると同時に `builtins.ars` の組み込み関数でもあるので、名前引きだけに頼ると
 * 型注釈中の `int` が「キャスト関数」として着色・hover される。
 */
interface TypeRef { at: Pos; name: string }

/**
 * トークン 1 個の範囲と粗い種別。位置は 0 始まり・列は UTF-16（VS Code と同じ）。
 *
 * これが入ったことで、このファイルから**自前の字句解析が消えた**。以前は行を
 * 識別子の正規表現で走査し、文字列とコメントを `maskLine()` で潰していたが、
 * それは本物の lexer とズレる（複数行 `"""…"""`・`m"…"` / `$…$`・`r"` のプレフィックス）。
 *
 * ⚠ `tokens` は **`ok: false` のときも現在のテキストのもの**が来る。`Lexer::tokenize()` は
 *   失敗しないため。だから構文エラー中でも色と語の特定だけは正確に保てる。
 */
export interface Token {
    /**
     * `newline` は括弧の外の論理的な行末（`Token::Newline`・行末から次の行の先頭まで）。括弧の中の改行は
     * lexer が読み飛ばすので来ない。「直前のトークンが前の文のものか」はこれで分かる（`completionContext`）。
     */
    kind: 'ident' | 'keyword' | 'str' | 'num' | 'comment' | 'op' | 'newline';
    line: number;
    col: number;
    endLine: number;
    endCol: number;
}
export interface Member {
    name: string;
    kind: string;
    type: string | null;
    mutability?: string;
    access: string;
    params?: { name: string; label: string; type: string | null; optional: boolean; variadic: boolean }[];
    /** 値テンプレートの宣言 `<|N: int|>` と前提条件 ` {i < N}`（どちらも無ければ空）。 */
    dep?: [string, string] | null;
    doc?: string | null;
    /** 定義の場所（`mod.f` の `f` から飛ぶ先）。 */
    def?: DefLoc | null;
}
interface MemberTable { members: Member[]; bases: string[] }

export interface Analysis extends AnalysisResult {
    symbols: Symbol[];
    scopes: Scope[];
    exprTypes: ExprType[];
    /** 旧い wasm は出さない（`useIndexOf` が空として扱う）。 */
    uses?: NameUse[];
    typeRefs: TypeRef[];
    tokens: Token[];
    /** `tokens` と同じく、構文エラー中でも今のテキストのもの。旧い wasm は出さない。 */
    metaFns?: MetaFn[];
    /**
     * 構文エラーで**パーサが止まった位置**。`ok` が true のときは null。
     *
     * これが来る前は、拡張がエラーメッセージ本文に正規表現を当てて行・列を
     * 読み直していた。`parse_program` が `Result<_, String>` を返す ＝ 位置を
     * 人間向けの文章に埋めて捨てるため、それ以外に手が無かった。
     */
    parseErrorAt: Pos | null;
    members: Record<string, MemberTable>;
    /** 構文エラー中に、直前に通ったテキストの結果（`lastGood`）を今のトークンに重ねたものか（`getAnalysis`）。位置がずれうる。 */
    stale?: boolean;
    /**
     * 構文エラーはあるが、エラーの文を差し替えて読み直せた結果か（`ok` は false・open_bugs.md #68）。宣言・型・スコープは
     * **今のテキスト**のもの（差し替えた行の宣言だけが無い）。旧い wasm は出さない。
     */
    recovered?: boolean;
    /** この結果を作ったテキストの行（`getAnalysis` が付ける）。`stale` のとき、今のテキストと同じ所かを確かめるのに使う。 */
    sourceLines?: string[];
}

/**
 * `line:col` → その位置に書かれた型名。`analysis.typeRefs` の逆引き。
 *
 * 解析結果はバージョン単位でキャッシュされるので、索引も同じ寿命で持てる。
 */
const typeRefIndexCache = new WeakMap<Analysis, Map<string, string>>();

export function typeRefsOf(analysis: Analysis): Map<string, string> {
    let index = typeRefIndexCache.get(analysis);
    if (!index) {
        index = new Map();
        // 旧い wasm（`typeRefs` を出さない版）と組み合わさっても落ちないようにする。
        for (const ref of analysis.typeRefs ?? []) {
            index.set(`${ref.at.line}:${ref.at.col}`, ref.name);
        }
        typeRefIndexCache.set(analysis, index);
    }
    return index;
}

/** `line:col`（使っている位置）→ 宣言の位置（`null` は見えない名前）。`analysis.uses` の逆引き。 */
const useIndexCache = new WeakMap<Analysis, Map<string, Pos | null>>();

export function useIndexOf(analysis: Analysis): Map<string, Pos | null> {
    let index = useIndexCache.get(analysis);
    if (!index) {
        index = new Map();
        for (const u of analysis.uses ?? []) {
            index.set(`${u.at.line}:${u.at.col}`, u.decl);
        }
        useIndexCache.set(analysis, index);
    }
    return index;
}

// ===== キャッシュ =====

interface CacheEntry {
    /** このバージョンの解析結果。構文エラーなら `null`。 */
    fresh: Analysis | null;
    /** 直近で構文が通ったとき（か、エラーの文を差し替えて読み直せたとき・`recovered`）の結果。入力途中の穴埋めに使う。 */
    lastGood: Analysis | null;
    /**
     * プロバイダへ実際に渡すもの。構文エラー中は「`lastGood` の宣言表 ＋
     * **現在のテキストの** `tokens`」を合成したもの。
     *
     * 合成をここに 1 つ持つのは、providers が呼ばれるたびに作り直すと
     * `typeRefIndexCache`（Analysis をキーにする WeakMap）が毎回ミスするため。
     */
    view: Analysis | null;
    version: number;
}

export const cache = new Map<string, CacheEntry>();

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
export let prelude: Symbol[] = [];
let preludeMembers: Record<string, MemberTable> = {};
/**
 * 型注釈に書ける組み込みの型名（`int` / `list` / `Option` / `int32` …）。型検査器の表を wasm から受け取る。
 *
 * ⚠ `int` / `str` / `float` … は `builtins.ars` では変換関数（`fn int(..)`）なので、`prelude` には関数として載る。
 *   補完ではこちらを優先し、**型として**出す（型の位置で関数を外すと型名が 1 つも出なかった）。
 */
export let preludeTypes: BuiltinType[] = [];
/**
 * 組み込みの値（`str` / `list[T]` / `Result[T, E]` …）のメソッドの表（open_bugs.md #66）。型検査器が戻り値の型を引く表と
 * 同じもの（`src/type_check/builtin_method_sigs.rs`）を wasm から受け取る。レシーバの型ごとの表は `builtinValueMembers`。
 */
let builtinMethodTables: Record<string, BuiltinMethodTable> = {};
/**
 * 補完に出す予約語（字句解析器の一覧・`lexer::KEYWORDS`）。wasm から受け取る（open_bugs.md #86）。
 *
 * ⚠ 補完の提供元が候補を 1 件でも返すと、VS Code は単語の補完（文書の中の単語）を出さない。以前はここに予約語が無く、
 *   予約語は提供元が空を返したときに文書の中に同じ単語があった場合だけ出ていた。
 */
export let preludeKeywords: Keyword[] = [];
/** メタ関数の中だけで見える組み込みの関数（`gensym` / `compile_error` / `literal`）。wasm から受け取る（metafn_env_plan.md 7-2）。 */
export let metaPrelude: Symbol[] = [];
/** `@` の後に書ける組み込みの装飾子（`checked`）。 */
export let builtinDecorators: { name: string; doc: string }[] = [];

/** 拡張の activate から 1 度だけ呼ぶ。失敗しても致命的ではない（組み込みが出ないだけ）。 */
export function loadPrelude(): boolean {
    try {
        // 型名と予約語は組み込みの宣言が読めなくても出す（wasm の表から直接受け取る）。
        preludeTypes = builtinTypes();
        preludeKeywords = keywords();
        const meta = metaBuiltins();
        if (meta) {
            builtinDecorators = meta.decorators;
            const declared = analyze(meta.source) as Analysis | null;
            metaPrelude = (declared?.symbols ?? []).filter(s => s.scope === 0);
        }
        const source = builtinsSource();
        if (source === null) return false;
        const result = analyze(source) as Analysis | null;
        if (!result?.ok) return false;
        // トップレベル（スコープ 0）の宣言だけを組み込みとして扱う。
        // ⚠ 列挙の要素（`FileOpenMode.read` の `read`）は除く。宣言表ではスコープ 0 に載るが、
        //   名前だけで見える大域の名前ではない（`FileOpenMode.` の後の補完は `preludeMembers` が出す）。
        //   入れると `f.read()` の `read` の hover が `FileOpenMode.read` になり、素の補完にも
        //   `read` / `write` / `top` / `end` … が並ぶ。
        prelude = result.symbols.filter(s => s.scope === 0 && s.kind !== 'enum_member');
        preludeMembers = result.members;
        builtinMethodTables = builtinMethods();
        builtinValueMemberCache.clear();
        return true;
    } catch {
        return false;
    }
}

/**
 * ドキュメント 1 つを wasm で解析する（キャッシュしない）。
 *
 * ファイルに保存されたドキュメントは**そのパスを渡す**。import は CLI と同じ規則でそこから探す
 * （`src/module_path.rs`）。カレントディレクトリ（CLI が `ar_config.json` を探す場所の 1 つ）には、
 * 利用者が `arrow` を走らせる場所に当たるワークスペースのフォルダを見せる（無ければファイルのディレクトリ）。
 */
export function analyzeDocument(document: vscode.TextDocument): Analysis | null {
    if (document.uri.scheme !== 'file') {
        return analyze(document.getText()) as Analysis | null;
    }
    // ⚠ 絶対パスにそろえる（VS Code の `fsPath` は常に絶対だが、デバッグランナーは引数のまま渡す）。
    //   相対のままだと import の探索の起点とカレントディレクトリがずれる。
    const fsPath = path.resolve(document.uri.fsPath);
    const folder = vscode.workspace.getWorkspaceFolder?.(document.uri);
    setHostCwd(folder ? folder.uri.fsPath : path.dirname(fsPath));
    return analyze(document.getText(), fsPath) as Analysis | null;
}

/**
 * ドキュメントを解析する（同一バージョンならキャッシュを返す）。
 *
 * 構文エラーのときは **`lastGood` を返す**。エディタのバッファは入力中ほぼ常に
 * 構文不正なので、そこで情報を捨てると「打っている最中だけ hover も補完も死ぬ」
 * という、直そうとしている問題より悪い状態になる。
 */
export function getAnalysis(document: vscode.TextDocument): Analysis | null {
    const key = document.uri.toString();
    const entry = cache.get(key);
    if (entry && entry.version === document.version) {
        return entry.view;
    }

    const result = analyzeDocument(document);
    const lastGood = entry?.lastGood ?? null;

    if (!result) {
        // wasm 自体が使えない。旧実装へのフォールバックはしない（二重実装を残さないため）。
        cache.set(key, { fresh: null, lastGood, view: lastGood, version: document.version });
        return lastGood;
    }
    if (!result.ok && result.recovered) {
        // 構文エラーだが、wasm がエラーの文を差し替えて読み直せた（open_bugs.md #68）。宣言・型は今のテキストのものなので
        // そのまま使い、次に読み直せなかったときの穴埋め（`lastGood`）にもする。`fresh` は null のまま（診断は構文エラー 1 件）。
        if (!result.tokens) result.tokens = [];
        result.sourceLines = document.getText().replace(/\r\n/g, '\n').split('\n');
        cache.set(key, { fresh: null, lastGood: result, view: result, version: document.version });
        return result;
    }
    if (!result.ok) {
        // 構文エラー。宣言・スコープ・型は `lastGood`（**古いテキスト**）で埋めるしかないが、
        // `tokens` だけは今のテキストのものが来ている（`Lexer::tokenize()` は失敗しない）。
        // 差し替えないと、打っている最中ずっと**別の場所**に色が付く。
        const view = lastGood ? { ...lastGood, tokens: result.tokens ?? [], metaFns: result.metaFns ?? [], stale: true } : null;
        cache.set(key, { fresh: null, lastGood, view, version: document.version });
        return view;
    }
    // `tokens` が無い wasm（このキーを出す前のビルド）と組み合わさっても落ちないようにする。
    // 色が出なくなるだけで、拡張全体は動く。
    if (!result.tokens) result.tokens = [];
    result.sourceLines = document.getText().replace(/\r\n/g, '\n').split('\n');
    cache.set(key, { fresh: result, lastGood: result, view: result, version: document.version });
    return result;
}

/** ドキュメントが閉じられたらキャッシュを捨てる。 */
export function forgetDocument(document: vscode.TextDocument): void {
    cache.delete(document.uri.toString());
}

/**
 * 解析キャッシュを全部捨てる。
 *
 * ⚠ **import 先が変わったら必ず呼ぶこと**（`invalidateModules` と対で・`extension.ts`）。キャッシュの鍵は
 *    `document.version` だけなので、テキストが変わらない限り古い解析結果（古い import 先の型）を返し続ける。
 */
export function clearAnalysisCache(): void {
    cache.clear();
}

/** この版の解析が構文エラーだったか（診断の出し分けに使う）。 */
export function freshParseFailed(document: vscode.TextDocument): boolean {
    const e = cache.get(document.uri.toString());
    return !!e && e.version === document.version && e.fresh === null;
}

// ===== スコープ・シンボル探索 =====

/** `line` を含むスコープ id を、内側から外側へ並べて返す。 */
function scopeChainAt(analysis: Analysis, line: number): number[] {
    // 行を含む最も内側のスコープを選ぶ（同じ行を含むものが複数あれば後ろ＝より内側）。
    let innermost = 0;
    analysis.scopes.forEach((s, id) => {
        const end = s.endLine < 0 ? Number.MAX_SAFE_INTEGER : s.endLine;
        if (line >= s.startLine && line <= end) innermost = id;
    });

    const chain: number[] = [];
    let cur = innermost;
    const guard = analysis.scopes.length + 1;   // 壊れた親リンクで無限ループしない保険
    for (let i = 0; i < guard && cur >= 0; i++) {
        chain.push(cur);
        const parent: number = analysis.scopes[cur]?.parent ?? -1;
        cur = parent;
    }
    return chain;
}

/**
 * 位置がメタ関数の定義の中か。
 *
 * 範囲の後ろの空行は、`meta` / `pre` より右にカーソルがあるときだけ中とみなす（字下げして続きを書いている）。`character` を省けば行だけを見る。
 */
export function inMetaFn(analysis: Analysis, line: number, character = Number.MAX_SAFE_INTEGER): boolean {
    return (analysis.metaFns ?? []).some(m => line >= m.start.line && (m.endLine < 0 || line <= m.endLine) && character > m.start.col);
}

/**
 * `line` の位置から見える宣言を返す（内側のスコープが外側を隠す）。
 *
 * これがスコープ無視の名前列挙（旧実装はファイル内の全シンボルを 128 件返していた）を
 * 直している中核。可視性の判断はパーサが作ったスコープ木がそのまま根拠になる。
 */
export function visibleSymbols(analysis: Analysis, line: number, character?: number): Symbol[] {
    const chain = scopeChainAt(analysis, line);
    const seen = new Set<string>();
    const out: Symbol[] = [];
    for (const scopeId of chain) {
        for (const s of analysis.symbols) {
            if (s.scope !== scopeId) continue;
            if (seen.has(s.name)) continue;
            seen.add(s.name);
            out.push(s);
        }
    }
    // 組み込みは最も外側。ユーザーが同名を宣言していればそちらが勝つ。
    for (const s of inMetaFn(analysis, line, character) ? [...metaPrelude, ...prelude] : prelude) {
        if (seen.has(s.name)) continue;
        seen.add(s.name);
        out.push(s);
    }
    return out;
}

// ===== トークン列（自前の字句解析を置き換える土台） =====

/**
 * `analysis.tokens` の中で `pos` を覆うトークンの添字。無ければ -1。
 *
 * トークンは位置順に並んでいるので二分探索でよい。1 行あたり数十トークンでも
 * ファイル全体では数千になるため、hover のたびに線形走査はしない。
 */
export function tokenIndexAt(analysis: Analysis, pos: vscode.Position): number {
    const toks = analysis.tokens;
    let lo = 0, hi = toks.length - 1, found = -1;
    while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const t = toks[mid];
        const startsAfter = t.line > pos.line || (t.line === pos.line && t.col > pos.character);
        const endsBefore = t.endLine < pos.line
            || (t.endLine === pos.line && t.endCol <= pos.character);
        if (startsAfter) hi = mid - 1;
        else if (endsBefore) lo = mid + 1;
        else { found = mid; break; }
    }
    return found;
}

/** `pos` を覆うトークン。無ければ undefined。 */
export function tokenAt(analysis: Analysis, pos: vscode.Position): Token | undefined {
    const i = tokenIndexAt(analysis, pos);
    return i < 0 ? undefined : analysis.tokens[i];
}

/**
 * `pos` の**直前**（同じ位置で終わるものを含む）にあるトークンの添字。
 *
 * `x.` の `.` や、呼び出しの `(` を後ろ向きに探すときの起点。行をまたいで
 * 正しく動くのが要点で、これができないと複数行にまたがる呼び出しを扱えない。
 */
export function tokenIndexBefore(analysis: Analysis, pos: vscode.Position): number {
    const toks = analysis.tokens;
    let lo = 0, hi = toks.length - 1, best = -1;
    while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const t = toks[mid];
        // t の終端が pos 以下なら候補。
        const endsAtOrBefore = t.endLine < pos.line
            || (t.endLine === pos.line && t.endCol <= pos.character);
        if (endsAtOrBefore) { best = mid; lo = mid + 1; } else hi = mid - 1;
    }
    return best;
}

/** トークンの範囲を VS Code の Range にする。 */
export function tokenRange(t: Token): vscode.Range {
    return new vscode.Range(t.line, t.col, t.endLine, t.endCol);
}

/**
 * 位置 `pos` にある識別子とその範囲。識別子トークンの上でなければ null。
 *
 * 旧実装は `getWordRangeAtPosition()` に識別子の正規表現を渡していたので、コメントや
 * 文字列の中の語も拾っていた（`# int を返す` の `int` に hover が出た）。いまはトークンが
 * `comment` / `str` かどうかを lexer が答えているので、その手の誤爆が構造的に起きない。
 */
export function wordAt(document: vscode.TextDocument, analysis: Analysis, pos: vscode.Position):
    { word: string; range: vscode.Range } | null {
    const t = tokenAt(analysis, pos);
    if (!t || t.kind !== 'ident') return null;
    const range = tokenRange(t);
    return { word: document.getText(range), range };
}

/** `pos` の識別子が呼び出しのキーワード引数の名前（`(` か `,` の直後で、次が `=`）か。 */
export function isKeywordArgLabel(document: vscode.TextDocument, analysis: Analysis, pos: vscode.Position): boolean {
    const i = tokenIndexAt(analysis, pos);
    if (i < 1 || i + 1 >= analysis.tokens.length) return false;
    const prev = analysis.tokens[i - 1], next = analysis.tokens[i + 1];
    const text = (t: Token) => document.getText(tokenRange(t));
    return next.kind === 'op' && text(next) === '='
        && prev.kind === 'op' && (text(prev) === '(' || text(prev) === ',');
}

/** ちょうどその位置で宣言されているシンボル（名前トークンの上にカーソルがある場合）。 */
export function declarationAt(analysis: Analysis, pos: vscode.Position, word: string): Symbol | undefined {
    return analysis.symbols.find(
        s => s.at.line === pos.line && s.name === word &&
             pos.character >= s.at.col && pos.character <= s.at.col + s.name.length,
    );
}

/**
 * その名前の宣言のうち、`line` から見えるもの。見えなければ `undefined`（name_scope_plan.md の 2-1）。
 *
 * ⚠ 見えない名前を**別の宣言に結び付けない**。以前は見えなければ「ファイル内で最初の同名の宣言」を返していたので、
 *   未宣言の `font` がクラスのフィールド `font` として hover され、定義へ移動もそこへ飛んだ（利用者の報告）。
 *   呼び出し元（hover・定義へ移動・シグネチャヘルプ・レシーバの型の推定）はどれも `undefined` を「出さない」として扱う。
 */
export function lookup(analysis: Analysis, name: string, line: number, at?: Pos): Symbol | undefined {
    // 型検査器がこの位置の結び付きを決めていれば、それに従う（name_scope_plan.md の 2-2）。パーサのスコープ木は
    // ブロックスコープも宣言の順序も見ないので、ブロックの後・宣言より前の読みを中の宣言に結び付けてしまう。
    if (at) {
        const index = useIndexOf(analysis);
        const key = `${at.line}:${at.col}`;
        if (index.has(key)) {
            const decl = index.get(key);
            if (!decl) return undefined;
            const hit = analysis.symbols.find(
                s => s.name === name && s.at.line === decl.line && s.at.col === decl.col);
            if (hit) return hit;
        }
    }
    return visibleSymbols(analysis, line).find(s => s.name === name);
}

// ===== 型ごとのメンバの表 =====

/** 型名（メンバ表の鍵）として引けるか。 */
export function knownType(analysis: Analysis, t: string | null | undefined): t is string {
    return !!t && (analysis.members[t] !== undefined || preludeMembers[t] !== undefined || builtinValueMembers(t) !== null);
}

/** `a, b[c, d], e` を最上位のカンマで分ける。 */
function splitTopLevel(s: string): string[] {
    const out: string[] = [];
    let depth = 0;
    let start = 0;
    for (let i = 0; i < s.length; i++) {
        const c = s[i];
        if (c === '[' || c === '(') depth++;
        else if (c === ']' || c === ')') depth--;
        else if (c === ',' && depth === 0) {
            out.push(s.slice(start, i).trim());
            start = i + 1;
        }
    }
    out.push(s.slice(start).trim());
    return out;
}

const builtinValueMemberCache = new Map<string, MemberTable | null>();

/**
 * 組み込みの値の型（`str` / `list[int]` / `dict[str, int]` / `Result[int, str]` …）のメソッドの表。型検査器が戻り値の型を
 * 引く表（`src/type_check/builtin_method_sigs.rs`）から作り、型引数（`T` / `K` / `V` / `E`）をレシーバの型で置き換える
 * （open_bugs.md #66）。組み込みの値の型でなければ null。
 */
function builtinValueMembers(typeName: string): MemberTable | null {
    const cached = builtinValueMemberCache.get(typeName);
    if (cached !== undefined) return cached;
    let result: MemberTable | null = null;
    const m = /^(\w+)(?:\[(.*)\])?$/.exec(typeName.trim());
    const table = m ? builtinMethodTables[m[1]] : undefined;
    if (m && table) {
        const args = m[2] !== undefined ? splitTopLevel(m[2]) : [];
        // 型引数を書いていない（`list` だけ）ときは型引数の名前のまま出す
        const subst = new Map<string, string>();
        table.params.forEach((p, i) => { if (args[i]) subst.set(p, args[i]); });
        const re = table.params.length ? new RegExp(`\\b(${table.params.join('|')})\\b`, 'g') : null;
        const sub = (s: string | null): string | null =>
            s === null || !re ? s : s.replace(re, name => subst.get(name) ?? name);
        result = {
            bases: [],
            members: table.members.map(mem => ({
                name: mem.name,
                kind: mem.kind,
                type: sub(mem.type),
                access: mem.access,
                params: mem.params.map(p => ({
                    name: p.name,
                    label: sub(p.label) ?? p.label,
                    type: sub(p.type),
                    optional: p.optional,
                    variadic: p.variadic,
                })),
            })),
        };
    }
    builtinValueMemberCache.set(typeName, result);
    return result;
}

/** 継承元トレイトのメンバも含めて集める。 */
export function membersOf(analysis: Analysis, typeName: string, seen = new Set<string>()): Member[] {
    if (seen.has(typeName)) return [];
    seen.add(typeName);
    const table = analysis.members[typeName] ?? preludeMembers[typeName] ?? builtinValueMembers(typeName);
    if (!table) return [];
    const out = [...table.members];
    for (const base of table.bases) out.push(...membersOf(analysis, base, seen));
    return out;
}
