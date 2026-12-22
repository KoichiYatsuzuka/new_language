"use strict";
/**
 * receiver_types.ts — `.` の前の式（レシーバ）の型を、型検査器が付けた型と宣言表から引く。
 */
Object.defineProperty(exports, "__esModule", { value: true });
exports.narrowedTypeAt = exports.exprTypeOfToken = exports.receiverTypeAt = exports.memberAfterDot = exports.isAfterDot = void 0;
const analysis_store_1 = require("./analysis_store");
function isAfterDot(analysis, document, idx) {
    const before = analysis.tokens[idx - 1];
    return !!before && before.kind === 'op' && document.getText((0, analysis_store_1.tokenRange)(before)) === '.';
}
exports.isAfterDot = isAfterDot;
/** `owner.name` の `name`（トークン `idx`）を、レシーバの型のメンバ表から引く。引けなければ undefined。 */
function memberAfterDot(analysis, document, idx) {
    const owner = typeOfExprEndingAt(analysis, document, idx - 2, 0);
    if (!owner)
        return undefined;
    const name = document.getText((0, analysis_store_1.tokenRange)(analysis.tokens[idx]));
    return (0, analysis_store_1.membersOf)(analysis, owner).find(m => m.name === name);
}
exports.memberAfterDot = memberAfterDot;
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
function receiverTypeAt(analysis, document, position) {
    // `.` の直前にある識別子トークンを探す。
    //
    // 旧実装は行を `maskLine()` で潰してから `/([A-Za-z_]\w*)\s*\.\s*$/` を当てていた。
    // トークンで見れば、コメント・文字列の中の `.` を誤認する余地が最初から無く
    // （`# functions.ar — …` で補完が出ていた）、`.` と名前の間に改行があっても効く。
    const dotIdx = (0, analysis_store_1.tokenIndexBefore)(analysis, position);
    if (dotIdx < 0)
        return undefined;
    const dot = analysis.tokens[dotIdx];
    if (dot.kind !== 'op' || document.getText((0, analysis_store_1.tokenRange)(dot)) !== '.')
        return undefined;
    return { type: typeOfExprEndingAt(analysis, document, dotIdx - 1, 0) };
}
exports.receiverTypeAt = receiverTypeAt;
/**
 * 型検査器が**トークン `t` で終わる式**に付けた型（`exprTypes`）。
 *
 * 式の node の位置は末尾のトークンの先頭（`f()` なら `)`・`a.b` なら `b`）。⚠ 近くの別の式の
 * 型を拾わないよう、位置が一致するものだけを見る。同じ位置に複数あれば型名として引けるものを選ぶ。
 */
function exprTypeOfToken(analysis, t) {
    let found;
    for (const e of analysis.exprTypes) {
        if (e.at.line !== t.line || e.at.col !== t.col)
            continue;
        if ((0, analysis_store_1.knownType)(analysis, e.type))
            return e.type;
        found !== null && found !== void 0 ? found : (found = e.type);
    }
    return found;
}
exports.exprTypeOfToken = exprTypeOfToken;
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
function narrowedTypeAt(analysis, document, t, sym) {
    var _a, _b;
    if (analysis.stale) {
        const old = (_a = analysis.sourceLines) === null || _a === void 0 ? void 0 : _a[t.line];
        const now = document.lineAt(t.line).text;
        if (old === undefined || old.slice(0, t.endCol) !== now.slice(0, t.endCol) || t.endLine !== t.line)
            return undefined;
    }
    if (sym.kind !== 'variable' && sym.kind !== 'param')
        return undefined;
    if (t.line === sym.at.line && t.col === sym.at.col)
        return undefined;
    const decl = (0, analysis_store_1.useIndexOf)(analysis).get(`${t.line}:${t.col}`);
    if (decl === null || (decl && (decl.line !== sym.at.line || decl.col !== sym.at.col)))
        return undefined;
    const ty = exprTypeOfToken(analysis, t);
    const declared = (_b = sym.inferred) !== null && _b !== void 0 ? _b : sym.typeAnn;
    if (!ty || !declared)
        return undefined;
    const norm = (s) => s.replace(/\s+/g, '');
    return norm(ty) === norm(declared) ? undefined : ty;
}
exports.narrowedTypeAt = narrowedTypeAt;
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
function typeOfExprEndingAt(analysis, document, idx, depth) {
    const t = analysis.tokens[idx];
    if (!t)
        return null;
    const text = document.getText((0, analysis_store_1.tokenRange)(t));
    const inferred = () => {
        const ty = exprTypeOfToken(analysis, t);
        return (0, analysis_store_1.knownType)(analysis, ty) ? ty : null;
    };
    if (t.kind === 'ident') {
        const before = analysis.tokens[idx - 1];
        if (before && before.kind === 'op' && document.getText((0, analysis_store_1.tokenRange)(before)) === '.') {
            // 入れ子の上限は壊れた入力（`a.....`）で回り続けない保険。
            const owner = depth < 32 ? typeOfExprEndingAt(analysis, document, idx - 2, depth + 1) : null;
            if (owner) {
                const mem = (0, analysis_store_1.membersOf)(analysis, owner).find(m => m.name === text);
                if ((0, analysis_store_1.knownType)(analysis, mem === null || mem === void 0 ? void 0 : mem.type))
                    return mem.type;
            }
            return inferred();
        }
        // レシーバそのものが型名（`MyEnum.` / `MyClass.`）かモジュールの束縛名ならその表。
        if ((0, analysis_store_1.knownType)(analysis, text))
            return text;
        const sym = (0, analysis_store_1.lookup)(analysis, text, t.line, { line: t.line, col: t.col });
        // 型ガードで絞り込んだ位置（`if x is Dog:` の中の `x.`）は絞り込んだ型のメンバ（open_bugs.md の #69）
        const narrowed = sym ? narrowedTypeAt(analysis, document, t, sym) : undefined;
        if ((0, analysis_store_1.knownType)(analysis, narrowed))
            return narrowed;
        if ((0, analysis_store_1.knownType)(analysis, sym === null || sym === void 0 ? void 0 : sym.typeAnn))
            return sym.typeAnn;
        if ((0, analysis_store_1.knownType)(analysis, sym === null || sym === void 0 ? void 0 : sym.inferred))
            return sym.inferred;
        return inferred();
    }
    if (t.kind === 'op' && (text === ')' || text === ']'))
        return inferred();
    return null;
}
//# sourceMappingURL=receiver_types.js.map