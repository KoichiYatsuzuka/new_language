"use strict";
/**
 * arrow_program.ts — 利用者の機械に入っている `arrow` を探す（REPL の起動と、`arrow` のフォルダの `ar_config.json`）。
 *
 * ⚠ `vscode` に依存しないこと（拡張の外から Node.js で試す・`test_fixtures/test_arrow_program.js`）。
 */
Object.defineProperty(exports, "__esModule", { value: true });
exports.findArrow = void 0;
const fs = require("fs");
const path = require("path");
/**
 * `configured`（設定 `arrow.executablePath`）、空なら PATH の `arrow` の絶対パス（記号リンクは解く）。無ければ null。
 *
 * ⚠ 設定に書いたものが無いときに PATH へ戻らない: 別の版の `arrow` が黙って動くのを防ぐ。
 */
function findArrow(configured, searchPath) {
    var _a;
    if (searchPath === void 0) { searchPath = (_a = process.env.PATH) !== null && _a !== void 0 ? _a : ''; }
    if (configured !== '')
        return programFile(configured);
    const name = process.platform === 'win32' ? 'arrow.exe' : 'arrow';
    for (const dir of searchPath.split(path.delimiter)) {
        const found = dir === '' ? null : programFile(path.join(dir, name));
        if (found)
            return found;
    }
    return null;
}
exports.findArrow = findArrow;
/** 走らせられるファイルなら、その絶対パス。 */
function programFile(file) {
    try {
        fs.accessSync(file, fs.constants.X_OK);
        return fs.statSync(file).isFile() ? fs.realpathSync.native(file) : null;
    }
    catch {
        return null;
    }
}
//# sourceMappingURL=arrow_program.js.map