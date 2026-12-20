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

import * as fs from 'fs';
import * as path from 'path';
import * as vscode from 'vscode';
import { analyze, builtinMethods, builtinTypes, builtinsSource, isFrontendReady, keywords, type AnalysisResult, type BuiltinMethodTable, type BuiltinType, type Keyword, type WasmDiagnostic } from './frontend';
import { displayPaths, setHostCwd, toHostPath } from './wasm_host';

// ===== 解析結果の型（frontend が返す JSON の形） =====

interface Pos { line: number; col: number }

/**
 * 定義の場所（別のファイルでもよい・`analyze.rs` の `def_json`）。行は 0 始まり、列は **0 始まりの文字単位**
 * （UTF-16 ではない）で、パスは wasm の形（`/D:/a/b.ar`）。[`defLocation`] で VS Code の位置に直す。
 */
interface DefLoc { file: string; line: number; charCol: number }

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
}

interface Scope { parent: number; startLine: number; endLine: number }
interface ExprType { at: Pos; type: string }
/**
 * 識別子を**使っている位置**が指す宣言（型検査器の結び付き・name_scope_plan.md の 2-2）。
 * `decl` は宣言の名前の位置。`null` は「ここから見えない名前」（型検査のエラー）で、hover も定義へ移動も出さない。
 */
interface NameUse { at: Pos; decl: Pos | null }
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
interface Token {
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
interface Member {
    name: string;
    kind: string;
    type: string | null;
    mutability?: string;
    access: string;
    params?: { name: string; label: string; type: string | null; optional: boolean; variadic: boolean }[];
    doc?: string | null;
    /** 定義の場所（`mod.f` の `f` から飛ぶ先）。 */
    def?: DefLoc | null;
}
interface MemberTable { members: Member[]; bases: string[] }

interface Analysis extends AnalysisResult {
    symbols: Symbol[];
    scopes: Scope[];
    exprTypes: ExprType[];
    /** 旧い wasm は出さない（`useIndexOf` が空として扱う）。 */
    uses?: NameUse[];
    typeRefs: TypeRef[];
    tokens: Token[];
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

function typeRefsOf(analysis: Analysis): Map<string, string> {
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

function useIndexOf(analysis: Analysis): Map<string, Pos | null> {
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

const cache = new Map<string, CacheEntry>();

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
let prelude: Symbol[] = [];
let preludeMembers: Record<string, MemberTable> = {};
/**
 * 型注釈に書ける組み込みの型名（`int` / `list` / `Option` / `int32` …）。型検査器の表を wasm から受け取る。
 *
 * ⚠ `int` / `str` / `float` … は `builtins.ars` では変換関数（`fn int(..)`）なので、`prelude` には関数として載る。
 *   補完ではこちらを優先し、**型として**出す（型の位置で関数を外すと型名が 1 つも出なかった）。
 */
let preludeTypes: BuiltinType[] = [];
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
let preludeKeywords: Keyword[] = [];

/** 拡張の activate から 1 度だけ呼ぶ。失敗しても致命的ではない（組み込みが出ないだけ）。 */
export function loadPrelude(): boolean {
    try {
        // 型名と予約語は組み込みの宣言が読めなくても出す（wasm の表から直接受け取る）。
        preludeTypes = builtinTypes();
        preludeKeywords = keywords();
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
function analyzeDocument(document: vscode.TextDocument): Analysis | null {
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
function getAnalysis(document: vscode.TextDocument): Analysis | null {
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
        const view = lastGood ? { ...lastGood, tokens: result.tokens ?? [], stale: true } : null;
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
function freshParseFailed(document: vscode.TextDocument): boolean {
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
 * `line` の位置から見える宣言を返す（内側のスコープが外側を隠す）。
 *
 * これがスコープ無視の名前列挙（旧実装はファイル内の全シンボルを 128 件返していた）を
 * 直している中核。可視性の判断はパーサが作ったスコープ木がそのまま根拠になる。
 */
function visibleSymbols(analysis: Analysis, line: number): Symbol[] {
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
    for (const s of prelude) {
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
function tokenIndexAt(analysis: Analysis, pos: vscode.Position): number {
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
function tokenAt(analysis: Analysis, pos: vscode.Position): Token | undefined {
    const i = tokenIndexAt(analysis, pos);
    return i < 0 ? undefined : analysis.tokens[i];
}

/**
 * `pos` の**直前**（同じ位置で終わるものを含む）にあるトークンの添字。
 *
 * `x.` の `.` や、呼び出しの `(` を後ろ向きに探すときの起点。行をまたいで
 * 正しく動くのが要点で、これができないと複数行にまたがる呼び出しを扱えない。
 */
function tokenIndexBefore(analysis: Analysis, pos: vscode.Position): number {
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
function tokenRange(t: Token): vscode.Range {
    return new vscode.Range(t.line, t.col, t.endLine, t.endCol);
}

/**
 * 位置 `pos` にある識別子とその範囲。識別子トークンの上でなければ null。
 *
 * 旧実装は `getWordRangeAtPosition()` に識別子の正規表現を渡していたので、コメントや
 * 文字列の中の語も拾っていた（`# int を返す` の `int` に hover が出た）。いまはトークンが
 * `comment` / `str` かどうかを lexer が答えているので、その手の誤爆が構造的に起きない。
 */
function wordAt(document: vscode.TextDocument, analysis: Analysis, pos: vscode.Position):
    { word: string; range: vscode.Range } | null {
    const t = tokenAt(analysis, pos);
    if (!t || t.kind !== 'ident') return null;
    const range = tokenRange(t);
    return { word: document.getText(range), range };
}

/** `pos` の識別子が呼び出しのキーワード引数の名前（`(` か `,` の直後で、次が `=`）か。 */
function isKeywordArgLabel(document: vscode.TextDocument, analysis: Analysis, pos: vscode.Position): boolean {
    const i = tokenIndexAt(analysis, pos);
    if (i < 1 || i + 1 >= analysis.tokens.length) return false;
    const prev = analysis.tokens[i - 1], next = analysis.tokens[i + 1];
    const text = (t: Token) => document.getText(tokenRange(t));
    return next.kind === 'op' && text(next) === '='
        && prev.kind === 'op' && (text(prev) === '(' || text(prev) === ',');
}

/** ちょうどその位置で宣言されているシンボル（名前トークンの上にカーソルがある場合）。 */
function declarationAt(analysis: Analysis, pos: vscode.Position, word: string): Symbol | undefined {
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
function lookup(analysis: Analysis, name: string, line: number, at?: Pos): Symbol | undefined {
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


// ===== 表示用の整形 =====

/** hover に出す 1 行目。`public mut x: int` / `fn f(let a: int) -> str` の形。 */
function renderSignature(sym: Symbol, inferred?: string): string {
    if (sym.signature && (sym.kind === 'function' || sym.kind === 'generator')) {
        return `${sym.access ? sym.access + ' ' : ''}${sym.signature}`;
    }
    switch (sym.kind) {
        case 'class':    return `class ${sym.name}`;
        case 'trait':    return `trait ${sym.name}`;
        case 'protocol': return `protocol ${sym.name}`;
        case 'enum':     return `enum ${sym.name}`;
        case 'new_type': return `new_type ${sym.name}: ${sym.typeAnn ?? '?'}`;
        case 'alias':    return `alias ${sym.name}`;
        case 'module':   return sym.signature ?? `module ${sym.name}`;
        case 'enum_member': return `${sym.container}.${sym.name}`;
        default: {
            const ty = sym.typeAnn ?? inferred;
            const prefix = [sym.access, sym.mutability].filter(Boolean).join(' ');
            const head = prefix ? `${prefix} ${sym.name}` : sym.name;
            return ty ? `${head}: ${ty}` : head;
        }
    }
}

/** hover に出すメンバの 1 行目。`fn read(let backward: bool)` / `FileOpenMode.read` / `let x: int` の形。 */
function renderMember(owner: string, mem: Member): string {
    if (mem.params) {
        const params = mem.params.filter(p => p.name !== 'self').map(p => p.label).join(', ');
        return `fn ${mem.name}(${params})` + (mem.type ? ` -> ${mem.type}` : '');
    }
    if (mem.kind === 'enum_member') return `${owner}.${mem.name}`;
    const head = mem.mutability ? `${mem.mutability} ${mem.name}` : mem.name;
    return mem.type ? `${head}: ${mem.type}` : head;
}

function symbolKindOf(kind: string): vscode.SymbolKind {
    switch (kind) {
        case 'class':       return vscode.SymbolKind.Class;
        case 'trait':
        case 'protocol':    return vscode.SymbolKind.Interface;
        case 'enum':        return vscode.SymbolKind.Enum;
        case 'enum_member': return vscode.SymbolKind.EnumMember;
        case 'function':
        case 'generator':   return vscode.SymbolKind.Function;
        case 'field':       return vscode.SymbolKind.Field;
        case 'param':       return vscode.SymbolKind.Variable;
        case 'module':      return vscode.SymbolKind.Module;
        case 'new_type':
        case 'alias':       return vscode.SymbolKind.TypeParameter;
        default:            return vscode.SymbolKind.Variable;
    }
}

function completionKindOf(kind: string): vscode.CompletionItemKind {
    switch (kind) {
        case 'class':         return vscode.CompletionItemKind.Class;
        case 'trait':
        case 'protocol':      return vscode.CompletionItemKind.Interface;
        case 'enum':          return vscode.CompletionItemKind.Enum;
        case 'enum_member':   return vscode.CompletionItemKind.EnumMember;
        case 'function':
        case 'generator':     return vscode.CompletionItemKind.Function;
        case 'method':
        case 'static_method': return vscode.CompletionItemKind.Method;
        case 'field':         return vscode.CompletionItemKind.Field;
        case 'param':         return vscode.CompletionItemKind.Variable;
        case 'module':        return vscode.CompletionItemKind.Module;
        default:              return vscode.CompletionItemKind.Variable;
    }
}

// ===== 1. Hover =====

export function provideHover(
    document: vscode.TextDocument,
    position: vscode.Position,
): vscode.Hover | undefined {
    const analysis = getAnalysis(document);
    if (!analysis) return undefined;
    const w = wordAt(document, analysis, position);
    if (!w) return undefined;

    const declared = declarationAt(analysis, position, w.word);
    // 型検査器が「ここから見えない名前」と決めた位置には何も出さない（型も補わない・name_scope_plan.md の 2-2）。
    if (!declared && useIndexOf(analysis).get(`${w.range.start.line}:${w.range.start.character}`) === null) {
        return undefined;
    }
    let sym = declared ?? lookup(analysis, w.word, position.line,
        { line: w.range.start.line, col: w.range.start.character });

    // 型位置に書かれた名前で、引けた宣言が型でない（＝`int` のような型名/関数の兼用名）なら、
    // 関数のシグネチャを見せてはいけない。ユーザー定義のクラス・トレイト等はこの分岐を
    // 通さず下の通常経路へ流し、継承元や docstring も含めてそのまま見せる。
    if (typeRefsOf(analysis).has(`${position.line}:${w.range.start.character}`)
        && (!sym || !TYPE_TOKEN_OF[sym.kind])) {
        const md = new vscode.MarkdownString();
        md.appendCodeblock(`type ${w.word}`, 'arrow');
        return new vscode.Hover(md, w.range);
    }

    // `expr.name` の `name` は、レシーバの型のメンバとして引く（補完と同じ `receiverTypeAt` / `membersOf`）。
    // ⚠ 名前だけで引いた宣言が**レシーバの型のもの**なら従来どおりそれを見せる。名前が引けない・
    //   別の型の同名の宣言に当たった（`f.read()` の `read` が `FileOpenMode.read`）ときだけこの経路。
    //   組み込みの型（`FileObject`）のメソッドは利用者のファイルの宣言表に無いので、ここでしか引けない。
    const receiver = receiverTypeAt(analysis, document, w.range.start);
    // レシーバの型のメンバがこのファイルで宣言されていれば、その宣言を見せる（定義へ移動と同じ・name_scope_plan.md の 2-1）。
    // ⚠ 以前は名前だけで引いた「ファイル内で最初の同名の宣言」がたまたま同じメンバに当たって見えていた。
    if (receiver?.type && sym?.container !== receiver.type) {
        const owned = analysis.symbols.find(s => s.container === receiver.type && s.name === w.word);
        if (owned) sym = owned;
    }
    if (receiver?.type && sym?.container !== receiver.type) {
        const mem = membersOf(analysis, receiver.type).find(m => m.name === w.word);
        if (mem) {
            const md = new vscode.MarkdownString();
            md.appendCodeblock(renderMember(receiver.type, mem), 'arrow');
            md.appendMarkdown(`\n\nmember of \`${receiver.type}\``);
            if (mem.doc) md.appendMarkdown('\n\n---\n\n' + mem.doc);
            return new vscode.Hover(md, w.range);
        }
    }
    // ⚠ `.` の後ろの名前を、名前だけで引いた**別のもの**の宣言として見せない（`mhn.warmup` の `warmup` に
    //   同じファイルの `fn warmup` を出していた・VSIX_update_plan.md D）。レシーバの型のメンバだけが正しい。
    if (receiver && !declared && sym?.container !== receiver.type) sym = undefined;

    // キーワード引数の名前（`f(a = 1)` の `a`）は変数ではない。式の型で補うと呼び出し全体の型（関数の型）を
    // その名前の型として見せてしまう（2-1 で `lookup` が別の宣言を返さなくなって表に出た）。
    if (!sym && isKeywordArgLabel(document, analysis, position)) return undefined;

    // 宣言に紐づく推論型を優先し、無ければ**この識別子で終わる式**の型で補う（`exprTypeOfToken`）。
    // ⚠ 以前は同じ行でカーソルより左で終わる最も近い式の型を拾っていたので、型の付かない名前（見えない名前・
    //   内包表記の変数）に、隣の式の型（呼び出し先の関数の型など）を出していた（name_scope_plan.md の 2-1）。
    const tok = tokenAt(analysis, position);
    const inferred = sym?.inferred ?? (tok ? exprTypeOfToken(analysis, tok) : undefined);

    if (!sym) {
        // 宣言が引けなくても、型検査器が式の型を出していれば見せる価値がある。
        if (!inferred) return undefined;
        const md = new vscode.MarkdownString();
        md.appendCodeblock(`${w.word}: ${inferred}`, 'arrow');
        return new vscode.Hover(md, w.range);
    }

    const md = new vscode.MarkdownString();
    // 型ガードで絞り込んだ位置（`if x is int:` の中・`else:` の中）は絞り込んだ型を見せる（open_bugs.md の #69）
    const narrowed = tok ? narrowedTypeAt(analysis, document, tok, sym) : undefined;
    if (narrowed) {
        md.appendCodeblock(renderSignature({ ...sym, typeAnn: null }, narrowed), 'arrow');
        md.appendMarkdown(`\n\nnarrowed from \`${sym.typeAnn ?? sym.inferred}\``);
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

// ===== 2. Inlay hints =====

export function provideInlayHints(
    document: vscode.TextDocument,
    range: vscode.Range,
): vscode.InlayHint[] {
    const analysis = getAnalysis(document);
    if (!analysis) return [];

    const hints: vscode.InlayHint[] = [];
    for (const sym of analysis.symbols) {
        // 注釈が既に書いてある宣言にヒントは要らない。
        if (sym.typeAnn) continue;
        if (sym.kind !== 'variable' && sym.kind !== 'param') continue;
        if (sym.at.line < range.start.line || sym.at.line > range.end.line) continue;

        // 推論型は型検査器の答えをそのまま使う（`inferred` は型検査器の束縛の記録）。
        const inferred = sym.inferred;
        if (!inferred) continue;

        const at = new vscode.Position(sym.at.line, sym.at.col + sym.name.length);
        const hint = new vscode.InlayHint(at, `: ${inferred}`, vscode.InlayHintKind.Type);
        hint.paddingLeft = false;
        hints.push(hint);
    }
    return hints;
}

// ===== 3. Semantic tokens =====

export const SEMANTIC_TOKENS_LEGEND = new vscode.SemanticTokensLegend(
    ['class', 'interface', 'enum', 'enumMember', 'function', 'method',
     'property', 'parameter', 'variable', 'namespace', 'type'],
    ['declaration'],
);

const TOKEN_TYPE_OF: Record<string, string> = {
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
    alias: 'type',
};

/**
 * **型位置に現れた名前**が、同名の宣言を持つときのトークン種別。
 *
 * `TOKEN_TYPE_OF` と分けてあるのは、型位置では「関数」「変数」といった種別を
 * 採ってはいけないから。ここに載っていない種別（`function` など）だった場合は
 * 汎用の `type` に落とす — それが `int` を関数色にしないための分岐そのもの。
 */
const TYPE_TOKEN_OF: Record<string, string> = {
    class: 'class',
    trait: 'interface',
    protocol: 'interface',
    enum: 'enum',
    new_type: 'type',
    alias: 'type',
};

export function provideDocumentSemanticTokens(
    document: vscode.TextDocument,
): vscode.SemanticTokens {
    const builder = new vscode.SemanticTokensBuilder(SEMANTIC_TOKENS_LEGEND);
    const analysis = getAnalysis(document);
    if (!analysis) return builder.build();

    // 宣言そのものには declaration 修飾を付ける。
    const declAt = new Map<string, Symbol>();
    for (const s of analysis.symbols) declAt.set(`${s.at.line}:${s.at.col}`, s);
    const uses = useIndexOf(analysis);

    const typeRefs = typeRefsOf(analysis);

    // 走るのは**識別子トークンだけ**。以前は行を `/[A-Za-z_]\w*/g` で総なめし、
    // 文字列とコメントを `maskLine()` で潰していたが、それは lexer とズレる
    // （複数行 `"""…"""` の 2 行目以降・`m"…"` / `$…$`・`r"` のプレフィックス）。
    // いまは「何が識別子か」を lexer が答えるので、その手の誤検出が構造的に起きない。
    let line = -1;
    let byName = new Map<string, Symbol>();
    for (let ti = 0; ti < analysis.tokens.length; ti++) {
        const t = analysis.tokens[ti];
        if (t.kind !== 'ident') continue;
        // 可視シンボルは行ごとに変わる。行が変わったときだけ引き直す。
        if (t.line !== line) {
            line = t.line;
            byName = new Map<string, Symbol>();
            for (const s of visibleSymbols(analysis, line)) {
                if (!byName.has(s.name)) byName.set(s.name, s);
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
            const named = byName.get(document.getText(tokenRange(t)));
            const typeTok = (named && TYPE_TOKEN_OF[named.kind]) || 'type';
            builder.push(t.line, t.col, length,
                SEMANTIC_TOKENS_LEGEND.tokenTypes.indexOf(typeTok), 0);
            continue;
        }

        // `a.B` の `B`（`.` の直後）は、このファイルのスコープの名前ではなく**レシーバのメンバ**。
        // レシーバ（モジュール・クラス）のメンバ表で引き、型・名前空間と分かれば決める。
        // ここを通さないと `cg.Adsorbate(` は宣言が見えず着色されないまま TextMate の
        // `function-call` に落ち、クラスが関数色になる。同名の別の名前（`byName`）も拾わない。
        if (!decl && isAfterDot(analysis, document, ti)) {
            const member = memberAfterDot(analysis, document, ti);
            const memberTok = member && (member.kind === 'module' ? 'namespace' : TYPE_TOKEN_OF[member.kind]);
            if (memberTok) {
                builder.push(t.line, t.col, length,
                    SEMANTIC_TOKENS_LEGEND.tokenTypes.indexOf(memberTok), 0);
            }
            // 引けなかった（フィールド・メソッド・未解決）ものは従来どおり TextMate に任せる。
            continue;
        }

        // 型検査器が使っている位置の結び付きを決めていれば、それに従う（見えない名前は着色しない・name_scope_plan.md の 2-2）。
        let sym: Symbol | undefined = decl;
        if (!sym && uses.has(at)) {
            const target = uses.get(at);
            sym = target ? declAt.get(`${target.line}:${target.col}`) : undefined;
            if (!sym) continue;
        }
        sym ??= byName.get(document.getText(tokenRange(t)));
        if (!sym) continue;
        const type = TOKEN_TYPE_OF[sym.kind];
        if (!type) continue;
        builder.push(t.line, t.col, length, SEMANTIC_TOKENS_LEGEND.tokenTypes.indexOf(type),
            decl ? 1 : 0);
    }
    return builder.build();
}

function isAfterDot(analysis: Analysis, document: vscode.TextDocument, idx: number): boolean {
    const before = analysis.tokens[idx - 1];
    return !!before && before.kind === 'op' && document.getText(tokenRange(before)) === '.';
}

/** `owner.name` の `name`（トークン `idx`）を、レシーバの型のメンバ表から引く。引けなければ undefined。 */
function memberAfterDot(analysis: Analysis, document: vscode.TextDocument, idx: number): Member | undefined {
    const owner = typeOfExprEndingAt(analysis, document, idx - 2, 0);
    if (!owner) return undefined;
    const name = document.getText(tokenRange(analysis.tokens[idx]));
    return membersOf(analysis, owner).find(m => m.name === name);
}

// ===== 4. Completion =====

/**
 * `expr.` の `expr` が何型かを、直前の識別子から素直に引く。
 *
 * 戻り値は 3 通りを区別する:
 *   - `undefined`     … `.` の直後ではない（通常のスコープ補完）
 *   - `{ type: … }`   … レシーバの型が分かった（そのメンバを出す）
 *   - `{ type: null }`… `.` の直後だが型が分からない
 *
 * 3 つ目を 1 つ目と混同してはいけない。混同すると「型が引けなかった `.` の後ろに
 * スコープ内の全名前が出る」ことになり、`c.` に 54 件並んだ。
 */
function receiverTypeAt(
    analysis: Analysis,
    document: vscode.TextDocument,
    position: vscode.Position,
): { type: string | null } | undefined {
    // `.` の直前にある識別子トークンを探す。
    //
    // 旧実装は行を `maskLine()` で潰してから `/([A-Za-z_]\w*)\s*\.\s*$/` を当てていた。
    // トークンで見れば、コメント・文字列の中の `.` を誤認する余地が最初から無く
    // （`# functions.ar — …` で補完が出ていた）、`.` と名前の間に改行があっても効く。
    const dotIdx = tokenIndexBefore(analysis, position);
    if (dotIdx < 0) return undefined;
    const dot = analysis.tokens[dotIdx];
    if (dot.kind !== 'op' || document.getText(tokenRange(dot)) !== '.') return undefined;

    return { type: typeOfExprEndingAt(analysis, document, dotIdx - 1, 0) };
}

/** 型名（メンバ表の鍵）として引けるか。 */
function knownType(analysis: Analysis, t: string | null | undefined): t is string {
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

/**
 * 型検査器が**トークン `t` で終わる式**に付けた型（`exprTypes`）。
 *
 * 式の node の位置は末尾のトークンの先頭（`f()` なら `)`・`a.b` なら `b`）。⚠ 近くの別の式の
 * 型を拾わないよう、位置が一致するものだけを見る。同じ位置に複数あれば型名として引けるものを選ぶ。
 */
function exprTypeOfToken(analysis: Analysis, t: Token): string | undefined {
    let found: string | undefined;
    for (const e of analysis.exprTypes) {
        if (e.at.line !== t.line || e.at.col !== t.col) continue;
        if (knownType(analysis, e.type)) return e.type;
        found ??= e.type;
    }
    return found;
}

/**
 * 変数 `sym` を**使っている位置**（トークン `t`）で型検査器が付けた型が、宣言の型と違えばその型（型ガードで絞り込んだ型・
 * open_bugs.md の #69）。同じなら・宣言の位置なら・判らなければ undefined。
 *
 * 型検査器は読みの位置ごとに型を焼く（`if x is int:` の中・`else:` の中は絞り込んだ型）ので、`exprTypes` の型がそのまま答え。
 * ⚠ 構文エラー中の解析は直前に通ったテキストのもの（`getAnalysis` の `lastGood`・`stale`）で、位置がずれていることがある。
 *   そのテキストでも同じ行の先頭からこのトークンの終わりまでが今と同じときだけ使う（`x.` と打った行が前と同じ `x` の行）。
 *   別の式の型を拾わないため。その位置の使用（`uses`）が別の宣言を指すときも使わない（仮引数の使用は `uses` に無い）。
 * ⚠ 宣言の型の綴り（注釈の `typeAnn` は書いたまま）と比べるので、空白は除いて比べる。
 */
function narrowedTypeAt(analysis: Analysis, document: vscode.TextDocument, t: Token, sym: Symbol): string | undefined {
    if (analysis.stale) {
        const old = analysis.sourceLines?.[t.line];
        const now = document.lineAt(t.line).text;
        if (old === undefined || old.slice(0, t.endCol) !== now.slice(0, t.endCol) || t.endLine !== t.line) return undefined;
    }
    if (sym.kind !== 'variable' && sym.kind !== 'param') return undefined;
    if (t.line === sym.at.line && t.col === sym.at.col) return undefined;
    const decl = useIndexOf(analysis).get(`${t.line}:${t.col}`);
    if (decl === null || (decl && (decl.line !== sym.at.line || decl.col !== sym.at.col))) return undefined;
    const ty = exprTypeOfToken(analysis, t);
    const declared = sym.inferred ?? sym.typeAnn;
    if (!ty || !declared) return undefined;
    const norm = (s: string) => s.replace(/\s+/g, '');
    return norm(ty) === norm(declared) ? undefined : ty;
}

/**
 * トークン `idx` で終わるレシーバの式の型（メンバ表の鍵）。分からなければ null。
 *
 * - 識別子 1 つ（`x.`）: 型名そのもの → 宣言の注釈 → 束縛した型 → 推論型（従来どおり）
 * - `a.b.`: `a` の型のメンバ `b` の型（モジュールのサブモジュールは `pkg.util`・フィールドは注釈）。
 *   引けなければ型検査器が `a.b` に付けた型
 * - `f().` / `x[0].`: 型検査器が式に付けた型
 *
 * ⚠ 以前は `.` の直前の識別子 1 つだけを名前で引いていたので、`a.b.` は `b` という名前の**別のもの**の型を
 *   拾いえた（VSIX_update_plan.md 5-5）。
 */
function typeOfExprEndingAt(analysis: Analysis, document: vscode.TextDocument, idx: number, depth: number): string | null {
    const t = analysis.tokens[idx];
    if (!t) return null;
    const text = document.getText(tokenRange(t));
    const inferred = () => {
        const ty = exprTypeOfToken(analysis, t);
        return knownType(analysis, ty) ? ty : null;
    };
    if (t.kind === 'ident') {
        const before = analysis.tokens[idx - 1];
        if (before && before.kind === 'op' && document.getText(tokenRange(before)) === '.') {
            // 入れ子の上限は壊れた入力（`a.....`）で回り続けない保険。
            const owner = depth < 32 ? typeOfExprEndingAt(analysis, document, idx - 2, depth + 1) : null;
            if (owner) {
                const mem = membersOf(analysis, owner).find(m => m.name === text);
                if (knownType(analysis, mem?.type)) return mem!.type;
            }
            return inferred();
        }
        // レシーバそのものが型名（`MyEnum.` / `MyClass.`）かモジュールの束縛名ならその表。
        if (knownType(analysis, text)) return text;
        const sym = lookup(analysis, text, t.line, { line: t.line, col: t.col });
        // 型ガードで絞り込んだ位置（`if x is Dog:` の中の `x.`）は絞り込んだ型のメンバ（open_bugs.md の #69）
        const narrowed = sym ? narrowedTypeAt(analysis, document, t, sym) : undefined;
        if (knownType(analysis, narrowed)) return narrowed;
        if (knownType(analysis, sym?.typeAnn)) return sym!.typeAnn;
        if (knownType(analysis, sym?.inferred)) return sym!.inferred;
        return inferred();
    }
    if (t.kind === 'op' && (text === ')' || text === ']')) return inferred();
    return null;
}

/** 継承元トレイトのメンバも含めて集める。 */
function membersOf(analysis: Analysis, typeName: string, seen = new Set<string>()): Member[] {
    if (seen.has(typeName)) return [];
    seen.add(typeName);
    const table = analysis.members[typeName] ?? preludeMembers[typeName] ?? builtinValueMembers(typeName);
    if (!table) return [];
    const out = [...table.members];
    for (const base of table.bases) out.push(...membersOf(analysis, base, seen));
    return out;
}

export function provideCompletionItems(
    document: vscode.TextDocument,
    position: vscode.Position,
): vscode.CompletionItem[] {
    const analysis = getAnalysis(document);
    // 解析結果が無くても（wasm が使えない・解析が例外で終わり、それまでに通った結果も無い）組み込みの型と予約語は出す。
    // 以前は空を返し、VS Code の単語の補完（文書の中の単語）だけになっていた（open_bugs.md #86）。
    if (!analysis) {
        return [
            ...preludeTypes.map(builtinTypeItem),
            ...keywordItems(preludeKeywords, new Set(preludeTypes.map(t => t.name))),
        ];
    }

    // コメント・文字列の中では何も出さない。
    // 旧実装は `maskLine()` でレシーバの誤認（`# … functions.ar …` で `functions.` の
    // メンバが出た）だけは防いでいたが、スコープ補完はそのまま出ていた。
    // いまは lexer が「ここはコメント/文字列」と答えるので、まとめて止められる。
    if (insideCommentOrString(analysis, document, position)) return [];

    const receiver = receiverTypeAt(analysis, document, position);
    if (receiver) {
        // `.` の直後で型が引けないなら**何も出さない**。スコープ内の名前を出すと
        // 明らかに無関係な候補が並ぶ（`c.` に 54 件出た）。
        if (receiver.type === null) return [];
        // 同名メンバは 1 件に畳む。クラスが明示 `__init__` を持ちつつ自動生成版も
        // AST に載る（シグネチャが違えば両方残る）ため、素直に出すと二重に見える。
        const uniq = new Map<string, Member>();
        for (const mem of membersOf(analysis, receiver.type)) {
            if (!uniq.has(mem.name)) uniq.set(mem.name, mem);
        }
        const resolved: string = receiver.type;
        void resolved;
        return [...uniq.values()].map(mem => {
            const item = new vscode.CompletionItem(mem.name, completionKindOf(mem.kind));
            item.detail = mem.params
                ? `${mem.name}(${mem.params.filter(p => p.name !== 'self').map(p => p.label).join(', ')})`
                  + (mem.type ? ` -> ${mem.type}` : '')
                : (mem.type ?? '');
            if (mem.doc) item.documentation = new vscode.MarkdownString(mem.doc);
            // private メンバは候補の末尾へ回す（消さないのは、クラス内からは正当なため）。
            item.sortText = mem.access === 'public' ? `0${mem.name}` : `9${mem.name}`;
            return item;
        });
    }

    // `.` の後ろでなければ、その位置から**見えている**名前だけを返す。
    // ただし型注釈位置なら型だけに絞る（`let x: ` の後ろに変数や関数を出さない）。
    const context = completionContext(analysis, document, position);
    const wantTypes = context === 'type';
    const visible = visibleSymbols(analysis, position.line);
    // 利用者が同じ名前を宣言していれば（`class Path:` など）そちらが勝つ。組み込みの関数（`fn int(..)`）は型に置き換える。
    const shadowed = new Set(visible.filter(sym => !prelude.includes(sym)).map(sym => sym.name));
    const types = preludeTypes.filter(t => !shadowed.has(t.name));
    const typeNames = new Set(types.map(t => t.name));
    const symbolItems = visible
        .filter(sym => !typeNames.has(sym.name))
        .filter(sym => !wantTypes || TYPE_TOKEN_OF[sym.kind] !== undefined)
        .map(sym => {
            const item = new vscode.CompletionItem(sym.name, completionKindOf(sym.kind));
            item.detail = renderSignature(sym);
            if (sym.doc) item.documentation = new vscode.MarkdownString(sym.doc);
            return item;
        });
    // 予約語: 型の位置では出さない（型に書ける `None` / `Self` / `Any` … は組み込みの型として出る）。文の先頭では文の先頭に
    // 来る語（`let` / `if` / `return` …）、それ以外では文の途中に来る語（`True` / `and` / `mut` …）。
    const keywordsHere = wantTypes ? [] : preludeKeywords.filter(k => (context === 'stmt' ? k.stmt : k.expr));
    return [...symbolItems, ...types.map(builtinTypeItem), ...keywordItems(keywordsHere, typeNames)];
}

/** 予約語の補完候補。組み込みの型と同じ名前（`None` / `Any` …）は型の候補に任せて出さない。 */
function keywordItems(list: Keyword[], typeNames: Set<string>): vscode.CompletionItem[] {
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
function insideCommentOrString(analysis: Analysis, document: vscode.TextDocument, position: vscode.Position): boolean {
    const here = tokenAt(analysis, position);
    if (here && (here.kind === 'comment' || here.kind === 'str')
        && !(here.line === position.line && here.col === position.character)) {
        return true;
    }
    const i = tokenIndexBefore(analysis, position);
    if (i < 0) return false;
    const t = analysis.tokens[i];
    if (t.endLine !== position.line || t.endCol !== position.character) return false;
    if (t.kind === 'comment') return true;
    return t.kind === 'str' && !stringIsClosed(document.getText(tokenRange(t)));
}

/** 文字列のトークンの字が閉じの引用符で終わっているか（`insideCommentOrString`）。 */
function stringIsClosed(text: string): boolean {
    const m = /^[A-Za-z]*("""|'''|"|'|\$)/.exec(text);
    if (!m) return true;   // 引用符で始まらない形は、閉じているとみなす（補完を止めない）
    const quote = m[1];
    const body = text.slice(m[0].length);
    if (body.length < quote.length || !body.endsWith(quote)) return false;
    // 閉じの引用符の直前の `\` が奇数個なら、その引用符はエスケープ（raw 文字列は除く）。
    if (/r/i.test(m[0].slice(0, m[0].length - quote.length))) return true;
    let backslashes = 0;
    for (let k = body.length - quote.length - 1; k >= 0 && body[k] === '\\'; k--) backslashes++;
    return backslashes % 2 === 0;
}

/**
 * 組み込みの型名の補完候補。型の位置でも式の位置（`x is int` / `int(s)` / `xs => py_list[int]`）でも型として出す。
 * 同名の変換関数（`fn int(..)`）があれば、そのシグネチャを説明に添える。
 */
function builtinTypeItem(t: BuiltinType): vscode.CompletionItem {
    const item = new vscode.CompletionItem(t.name, vscode.CompletionItemKind.Class);
    item.detail = t.form;
    const conv = prelude.find(sym => sym.name === t.name && sym.kind === 'function');
    const lines = [t.doc];
    if (conv) lines.push('', '```arrow', renderSignature(conv), '```');
    item.documentation = new vscode.MarkdownString(lines.join('\n'));
    return item;
}

/**
 * カーソルの位置の種類: 型注釈の中（`type`・型だけを出す）か、文の先頭（`stmt`）か、文の途中（`expr`）か。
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
function completionContext(
    analysis: Analysis,
    document: vscode.TextDocument,
    position: vscode.Position,
): 'type' | 'stmt' | 'expr' {
    let i = tokenIndexBefore(analysis, position);
    if (i >= 0) {
        const t = analysis.tokens[i];
        if ((t.kind === 'ident' || t.kind === 'keyword')
            && t.endLine === position.line && t.endCol === position.character) {
            i--;
        }
    }
    if (i < 0 || analysis.tokens[i].kind === 'newline') return 'stmt';
    return inTypeAnnotation(analysis, document, i) ? 'type' : 'expr';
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
function inTypeAnnotation(analysis: Analysis, document: vscode.TextDocument, i: number): boolean {
    const toks = analysis.tokens;
    const textOf = (k: number) => document.getText(tokenRange(toks[k]));
    if (toks[i].kind !== 'op') return false;
    const first = textOf(i);
    if (first === ':' || first === '->') return true;
    if (first !== '[' && first !== ',') return false;
    let depth = 0;     // たどる途中で閉じた `[..]` の深さ
    let opened = 0;    // 越えた囲む `[` の数
    for (let k = i; k >= 0; k--) {
        const t = toks[k];
        if (t.kind === 'ident' || t.kind === 'keyword') continue;
        if (t.kind !== 'op') return false;
        const s = textOf(k);
        if (s === ']') { depth++; continue; }
        if (s === '[') {
            if (depth > 0) depth--; else opened++;
            continue;
        }
        if (s === ',' || s === '.') continue;
        if (depth === 0 && (s === ':' || s === '->')) return opened > 0;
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
function callContext(
    analysis: Analysis,
    document: vscode.TextDocument,
    position: vscode.Position,
): { name: string; argIndex: number; head: Token } | undefined {
    let i = tokenIndexBefore(analysis, position);
    let depth = 0;
    let argIndex = 0;
    for (; i >= 0; i--) {
        const t = analysis.tokens[i];
        // 括弧の外の行末（前の文）まで戻ったら、カーソルは呼び出しの中にいない。
        if (t.kind === 'newline') return undefined;
        if (t.kind !== 'op') continue;
        const text = document.getText(tokenRange(t));
        if (text === ')' || text === ']' || text === '}') depth++;
        else if (text === '[' || text === '{') {
            if (depth === 0) return undefined;   // 呼び出しではなく添字/辞書の中
            depth--;
        } else if (text === '(') {
            if (depth === 0) {
                const head = analysis.tokens[i - 1];
                if (!head || head.kind !== 'ident') return undefined;
                return { name: document.getText(tokenRange(head)), argIndex, head };
            }
            depth--;
        } else if (text === ',' && depth === 0) argIndex++;
    }
    return undefined;
}

export function provideSignatureHelp(
    document: vscode.TextDocument,
    position: vscode.Position,
): vscode.SignatureHelp | undefined {
    const analysis = getAnalysis(document);
    if (!analysis) return undefined;
    const ctx = callContext(analysis, document, position);
    if (!ctx) return undefined;

    // `mod.f(` / `obj.m(`: レシーバの型のメンバのシグネチャ。⚠ 名前だけで引き直さない（同じ名前の別の関数の
    // シグネチャが出ていた・VSIX_update_plan.md 5-2）。
    const receiver = receiverTypeAt(analysis, document, new vscode.Position(ctx.head.line, ctx.head.col));
    if (receiver) {
        if (!receiver.type) return undefined;
        const owner = receiver.type;
        const mem = membersOf(analysis, owner).find(m => m.name === ctx.name);
        if (!mem?.params) return undefined;
        const ps = mem.params.filter(p => p.name !== 'self');
        const info = new vscode.SignatureInformation(renderMember(owner, mem));
        info.parameters = ps.map(p => new vscode.ParameterInformation(p.label));
        if (mem.doc) info.documentation = new vscode.MarkdownString(mem.doc);
        const help = new vscode.SignatureHelp();
        help.signatures = [info];
        help.activeSignature = 0;
        help.activeParameter = Math.min(ctx.argIndex, Math.max(ps.length - 1, 0));
        return help;
    }

    // 関数・ジェネレータ、またはクラス名（＝自動生成コンストラクタ）。
    const sym = lookup(analysis, ctx.name, position.line);
    let label: string | undefined;
    let params: string[] = [];

    if (sym && (sym.kind === 'function' || sym.kind === 'generator') && sym.signature) {
        label = sym.signature;
        params = sym.bases.filter(p => p !== 'self');
    } else if (sym && sym.kind === 'class') {
        const init = membersOf(analysis, sym.name).find(m => m.name === '__init__');
        const ps = (init?.params ?? []).filter(p => p.name !== 'self');
        label = `${sym.name}(${ps.map(p => p.label).join(', ')})`;
        params = ps.map(p => p.label);
    }
    if (!label) return undefined;

    const info = new vscode.SignatureInformation(label);
    info.parameters = params.map(p => new vscode.ParameterInformation(p));
    if (sym?.doc) info.documentation = new vscode.MarkdownString(sym.doc);

    const help = new vscode.SignatureHelp();
    help.signatures = [info];
    help.activeSignature = 0;
    help.activeParameter = Math.min(ctx.argIndex, Math.max(params.length - 1, 0));
    return help;
}

// ===== REPL のセル =====

/**
 * REPL へ送るセルの区切り（行頭の `#%%` で始まる**コメント**）がある行（0 始まり）。解析できないときは null。
 *
 * ⚠ 以前は行に `/^#%%/` を当てていたので、`"""…"""` の中の行頭にある `#%%`（lexer では文字列の中身）も
 *   区切りにしていた（VSIX_update_plan.md 5-6）。lexer がコメントとした範囲だけを見る。
 */
export function cellMarkerLines(document: vscode.TextDocument): Set<number> | null {
    const analysis = getAnalysis(document);
    if (!analysis) return null;
    const lines = new Set<number>();
    for (const t of analysis.tokens) {
        if (t.kind !== 'comment' || t.col !== 0) continue;
        if (document.getText(new vscode.Range(t.line, 0, t.line, 3)) === '#%%') lines.add(t.line);
    }
    return lines;
}

// ===== 6. Go to definition =====

export function provideDefinition(
    document: vscode.TextDocument,
    position: vscode.Position,
): vscode.Location | undefined {
    const analysis = getAnalysis(document);
    if (!analysis) return undefined;
    const w = wordAt(document, analysis, position);
    if (!w) return undefined;

    // 宣言そのものの上（`import ..base` の `base` など）なら、その宣言の行き先。⚠ 直前が `.` でも
    // メンバ参照ではないので、下のレシーバの経路より先に見る。
    const declared = declarationAt(analysis, position, w.word);
    if (declared) return symbolLocation(document, declared);

    // `obj.member` の member なら、レシーバの型のメンバ宣言へ飛ばす。
    // 直前のトークンが `.` かをトークン列で見る（行頭が `.` の継続行でも効く）。
    const prev = analysis.tokens[tokenIndexAt(analysis, position) - 1];
    if (prev && prev.kind === 'op' && document.getText(tokenRange(prev)) === '.') {
        const recv = receiverTypeAt(analysis, document,
            new vscode.Position(prev.endLine, prev.endCol));
        if (recv?.type) {
            // import 先のメンバ（`mod.f`・import したクラスのメソッド）は定義の場所を持つ。
            const mem = membersOf(analysis, recv.type).find(m => m.name === w.word);
            if (mem?.def) return defLocation(mem.def);
            const member = analysis.symbols.find(s => s.container === recv.type && s.name === w.word);
            if (member) {
                return new vscode.Location(document.uri,
                    new vscode.Position(member.at.line, member.at.col));
            }
        }
        // ⚠ レシーバの付いた名前は、**名前だけで探し直さない**。以前はここから下の `lookup` に落ち、
        //   `mhn.warmup()` の `warmup` から同じファイルの無関係な `fn warmup` に飛んでいた（VSIX_update_plan.md D）。
        return undefined;
    }

    const sym = lookup(analysis, w.word, position.line,
        { line: w.range.start.line, col: w.range.start.character });
    if (!sym) return undefined;
    // 組み込み（builtins.ars 由来）はこのファイルの中に定義が無いので飛ばない。
    if (prelude.includes(sym)) return undefined;
    return symbolLocation(document, sym);
}

/**
 * 宣言の行き先。import で束縛した名前は import 先の定義（`def`）。⚠ その `at` は import 文なので、`def` が
 * 無ければ飛ばない（以前は import 文に飛んで終わっていた・VSIX_update_plan.md D）。
 */
function symbolLocation(document: vscode.TextDocument, sym: Symbol): vscode.Location | undefined {
    if (sym.def) return defLocation(sym.def);
    if (sym.imported) return undefined;
    return new vscode.Location(document.uri, new vscode.Position(sym.at.line, sym.at.col));
}

/**
 * 解析結果の定義の場所（[`DefLoc`]）を VS Code の位置にする。ファイルが無ければ undefined。
 *
 * 列は文字単位で来る（wasm にはそのファイルの本文が無い・`analyze.rs` の `def_json`）ので、その行を読んで
 * UTF-16 に直す。⚠ 読めなかったら飛ばない（列のずれた位置へ黙って飛ばさない）。
 */
function defLocation(def: DefLoc): vscode.Location | undefined {
    const host = toHostPath(def.file);
    if (!host) return undefined;
    let text: string;
    try {
        text = fs.readFileSync(host, 'utf8');
    } catch {
        return undefined;
    }
    // ⚠ lexer は先頭の BOM を読み飛ばしてから数える（`Lexer::new`）。VS Code も BOM を行に含めない。
    const line = text.replace(/^﻿/, '').split(/\r?\n/)[def.line] ?? '';
    const col = Array.from(line).slice(0, def.charCol).join('').length;
    return new vscode.Location(vscode.Uri.file(host), new vscode.Position(def.line, col));
}

// ===== 7. Document symbols（アウトライン） =====

export function provideDocumentSymbols(
    document: vscode.TextDocument,
): vscode.DocumentSymbol[] {
    const analysis = getAnalysis(document);
    if (!analysis) return [];

    const byScope = new Map<number, vscode.DocumentSymbol[]>();
    const containers = new Map<number, vscode.DocumentSymbol>();

    // 宣言順に作る（親は子より先に現れる）。
    for (const sym of analysis.symbols) {
        if (sym.kind === 'param') continue;
        const range = new vscode.Range(
            sym.at.line, sym.at.col,
            sym.at.line, sym.at.col + sym.name.length,
        );
        const node = new vscode.DocumentSymbol(
            sym.name, renderSignature(sym), symbolKindOf(sym.kind), range, range);
        if (sym.bodyScope !== null && sym.bodyScope !== undefined) {
            containers.set(sym.bodyScope, node);
        }
        const list = byScope.get(sym.scope) ?? [];
        list.push(node);
        byScope.set(sym.scope, list);
    }

    // 子スコープの宣言を、そのスコープを本体に持つ宣言へぶら下げる。
    for (const [scopeId, nodes] of byScope) {
        const parent = containers.get(scopeId);
        if (parent) parent.children = nodes;
    }
    return byScope.get(0) ?? [];
}

// ===== 8. Diagnostics =====

export function provideDiagnostics(document: vscode.TextDocument): vscode.Diagnostic[] {
    if (!isFrontendReady()) return [];

    const key = document.uri.toString();
    const entry = cache.get(key);
    // 解析を（必要なら）走らせてキャッシュを更新する。
    getAnalysis(document);
    const updated = cache.get(key);

    // 構文エラー中は型診断を出さない。壊れた AST から出るエラーは的外れになるうえ、
    // 打っている最中ずっと赤線が点滅する。構文エラー自体だけを 1 件出す。
    if (freshParseFailed(document)) {
        const raw = analyzeDocument(document);
        const message = displayPaths(raw?.parseError ?? 'parse error');
        // 位置はパーサが控えたもの（止まったトークン）。以前はエラー文章を
        // 正規表現で読み直していたが、あれは「メッセージの書き方」に依存する推測だった。
        const at = raw?.parseErrorAt ?? null;
        let range: vscode.Range;
        if (at) {
            // 波線はそのトークン 1 個分。トークン列は構文エラー中も現在のテキストのもの。
            const t = raw?.tokens
                ? tokenAt(raw, new vscode.Position(at.line, at.col))
                : undefined;
            range = t ? tokenRange(t) : new vscode.Range(at.line, at.col, at.line, at.col + 1);
        } else {
            range = document.lineAt(Math.max(document.lineCount - 1, 0)).range;
        }
        const d = new vscode.Diagnostic(range, message, vscode.DiagnosticSeverity.Error);
        d.source = 'arrow';
        return [d];
    }

    const analysis = updated?.fresh ?? entry?.fresh;
    if (!analysis) return [];
    return analysis.diagnostics.map(d => toDiagnostic(document, analysis, d));
}

function toDiagnostic(
    document: vscode.TextDocument,
    analysis: Analysis,
    d: WasmDiagnostic,
): vscode.Diagnostic {
    let range: vscode.Range;
    if (d.at) {
        // 波線の長さは、その位置にあるトークンの実際の長さ。旧実装は
        // `/[A-Za-z_]\w*/` を当てていたので、演算子や文字列リテラルを指す診断では
        // 常に 1 文字になっていた。
        const t = tokenAt(analysis, new vscode.Position(d.at.line, d.at.col));
        range = t
            ? tokenRange(t)
            : new vscode.Range(d.at.line, d.at.col, d.at.line, d.at.col + 1);
    } else {
        // 位置が無い診断（型検査器が span を持たないケース）はファイル先頭 1 文字に置く。
        // 捨てないのは、`class_trait_error.ar` の「mut フィールドに既定値」のように
        // 実際のエラーがここにしか現れないものがあるため。
        range = new vscode.Range(0, 0, 0, 1);
    }
    const diag = new vscode.Diagnostic(
        range, displayPaths(d.message),
        d.severity === 0 ? vscode.DiagnosticSeverity.Error : vscode.DiagnosticSeverity.Warning,
    );
    diag.source = d.source || 'arrow';
    return diag;
}
