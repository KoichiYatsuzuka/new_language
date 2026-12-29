/**
 * receiver_types.ts — `.` の前の式（レシーバ）の型を、型検査器が付けた型と宣言表から引く。
 */

import * as vscode from 'vscode';
import {
    type Analysis, inMetaFn, knownType, lookup, type Member, membersOf, type Symbol, type Token, tokenIndexBefore,
    tokenRange, useIndexOf,
} from './analysis_store';

/** `reflect(X)` のメタ情報の型。`X` の宣言の種類で決まる（`src/meta_expand/body_check.rs` が型検査へ渡す種別と同じ対応）。 */
const META_TYPE_OF: { [kind: string]: string | undefined } = {
    class: 'meta_class', trait: 'meta_class', enum: 'meta_class', new_type: 'meta_new_type',
    function: 'meta_function', generator: 'meta_function', variable: 'meta_instance',
};

/** 添字 `k` のトークンが、組み込みの `reflect` か（利用者が宣言した `reflect` は識別子のまま来る）。 */
export function isBuiltinReflect(analysis: Analysis, document: vscode.TextDocument, k: number): boolean {
    const t = analysis.tokens[k];
    return t?.kind === 'keyword' && document.getText(tokenRange(t)) === 'reflect';
}

/**
 * 組み込みの `reflect(X)` の閉じ括弧（トークン `close`）から、メタ情報の型を引く。ほかの呼び出しと、`X` の宣言が分からないものは null。
 *
 * 型検査器の型（`exprTypes`）が無い所で使う: メタ関数の外の `reflect(..)` は、型検査の前に展開されて消える。
 */
function metaInfoType(analysis: Analysis, document: vscode.TextDocument, close: number, depth: number): string | null {
    const textOf = (k: number) => analysis.tokens[k] ? document.getText(tokenRange(analysis.tokens[k])) : '';
    let open = close - 1;
    for (let inner = 0; open >= 0; open--) {
        const text = analysis.tokens[open].kind === 'op' ? textOf(open) : '';
        if (text === ')') inner++;
        else if (text === '(' && inner-- === 0) break;
    }
    if (open < 0 || !isBuiltinReflect(analysis, document, open - 1)) return null;
    let last = open + 1;
    while (textOf(last + 1) === '.') last += 2;
    const target = analysis.tokens[last];
    if (target?.kind !== 'ident') return null;
    if (last === open + 1) {
        const kind = lookup(analysis, textOf(last), target.line, { line: target.line, col: target.col })?.kind;
        return META_TYPE_OF[kind ?? ''] ?? null;
    }
    const owner = depth < 32 ? typeOfExprEndingAt(analysis, document, last - 2, depth + 1) : null;
    const kind = owner ? membersOf(analysis, owner).find(m => m.name === textOf(last))?.kind : undefined;
    return META_TYPE_OF[kind ?? ''] ?? null;
}

export function isAfterDot(analysis: Analysis, document: vscode.TextDocument, idx: number): boolean {
    const before = analysis.tokens[idx - 1];
    return !!before && before.kind === 'op' && document.getText(tokenRange(before)) === '.';
}

/** `owner.name` の `name`（トークン `idx`）を、レシーバの型のメンバ表から引く。引けなければ undefined。 */
export function memberAfterDot(analysis: Analysis, document: vscode.TextDocument, idx: number): Member | undefined {
    const owner = typeOfExprEndingAt(analysis, document, idx - 2, 0);
    if (!owner) return undefined;
    const name = document.getText(tokenRange(analysis.tokens[idx]));
    return membersOf(analysis, owner).find(m => m.name === name);
}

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
export function receiverTypeAt(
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

/**
 * 型検査器が**トークン `t` で終わる式**に付けた型（`exprTypes`）。
 *
 * 式の node の位置は末尾のトークンの先頭（`f()` なら `)`・`a.b` なら `b`）。⚠ 近くの別の式の
 * 型を拾わないよう、位置が一致するものだけを見る。1 つの位置に来るのはいちばん内側の式だけ（`a == b` の `b` の位置には
 * `b` の型・`crates/arrow-frontend` の `expr_types_json`・open_bugs.md の #30・2026-12-23）。
 */
export function exprTypeOfToken(analysis: Analysis, t: Token): string | undefined {
    return analysis.exprTypes.find(e => e.at.line === t.line && e.at.col === t.col)?.type;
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
export function narrowedTypeAt(analysis: Analysis, document: vscode.TextDocument, t: Token, sym: Symbol): string | undefined {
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

/** メタ関数の中の、型の値（`f.type`）のメンバ表の鍵。外の型の値は `.name` などを持たない（`crates/arrow-frontend` の `add_meta_members`）。 */
const TYPE_IN_META = '<type>';

/** メンバ表の鍵 `owner` を、表示する型の名前に直す。 */
export function shownOwner(owner: string): string {
    return owner === TYPE_IN_META ? 'type' : owner;
}

/**
 * トークン `idx` で終わるレシーバの式の型（メンバ表の鍵）。分からなければ null。
 *
 * - 識別子 1 つ（`x.`）: 型名そのもの → 宣言の注釈 → 束縛した型 → 推論型（従来どおり）
 * - `a.b.`: `a` の型のメンバ `b` の型（モジュールのサブモジュールは `pkg.util`・フィールドは注釈）。
 *   引けなければ型検査器が `a.b` に付けた型
 * - `f().` / `x[0].`: 型検査器が式に付けた型。組み込みの `reflect(X).` は `X` のメタ情報の型
 *
 * ⚠ 以前は `.` の直前の識別子 1 つだけを名前で引いていたので、`a.b.` は `b` という名前の**別のもの**の型を
 *   拾いえた（VSIX_update_plan.md 5-5）。
 */
function typeOfExprEndingAt(analysis: Analysis, document: vscode.TextDocument, idx: number, depth: number): string | null {
    const t = analysis.tokens[idx];
    if (!t) return null;
    const text = document.getText(tokenRange(t));
    /** 型 `ty` のメンバ表の鍵。表が無ければ null。 */
    const known = (ty: string | null | undefined): string | null => {
        const key = ty === 'type' && inMetaFn(analysis, t.line) ? TYPE_IN_META : ty;
        return knownType(analysis, key) ? key : null;
    };
    const inferred = () => known(exprTypeOfToken(analysis, t));
    if (t.kind === 'ident') {
        const before = analysis.tokens[idx - 1];
        if (before && before.kind === 'op' && document.getText(tokenRange(before)) === '.') {
            // 入れ子の上限は壊れた入力（`a.....`）で回り続けない保険。
            const owner = depth < 32 ? typeOfExprEndingAt(analysis, document, idx - 2, depth + 1) : null;
            if (owner) {
                const mem = membersOf(analysis, owner).find(m => m.name === text);
                const ty = known(mem?.type);
                if (ty) return ty;
            }
            return inferred();
        }
        // レシーバそのものが型名（`MyEnum.` / `MyClass.`）かモジュールの束縛名ならその表。
        if (knownType(analysis, text)) return text;
        const sym = lookup(analysis, text, t.line, { line: t.line, col: t.col });
        // 型ガードで絞り込んだ位置（`if x is Dog:` の中の `x.`）は絞り込んだ型のメンバ（open_bugs.md の #69）
        const narrowed = sym ? narrowedTypeAt(analysis, document, t, sym) : undefined;
        return known(narrowed) ?? known(sym?.typeAnn) ?? known(sym?.inferred) ?? inferred();
    }
    if (t.kind === 'op' && text === ')') return metaInfoType(analysis, document, idx, depth) ?? inferred();
    if (t.kind === 'op' && text === ']') return inferred();
    return null;
}
