/**
 * arrow_program.ts — 利用者の機械に入っている `arrow` を探す（REPL の起動と、`arrow` のフォルダの `ar_config.json`）。
 *
 * ⚠ `vscode` に依存しないこと（拡張の外から Node.js で試す・`test_fixtures/test_arrow_program.js`）。
 */

import * as fs from 'fs';
import * as path from 'path';

/**
 * `configured`（設定 `arrow.executablePath`）、空なら PATH の `arrow` の絶対パス（記号リンクは解く）。無ければ null。
 *
 * ⚠ 設定に書いたものが無いときに PATH へ戻らない: 別の版の `arrow` が黙って動くのを防ぐ。
 */
export function findArrow(configured: string, searchPath: string = process.env.PATH ?? ''): string | null {
    if (configured !== '') return programFile(configured);
    const name = process.platform === 'win32' ? 'arrow.exe' : 'arrow';
    for (const dir of searchPath.split(path.delimiter)) {
        const found = dir === '' ? null : programFile(path.join(dir, name));
        if (found) return found;
    }
    return null;
}

/** 走らせられるファイルなら、その絶対パス。 */
function programFile(file: string): string | null {
    try {
        fs.accessSync(file, fs.constants.X_OK);
        return fs.statSync(file).isFile() ? fs.realpathSync.native(file) : null;
    } catch {
        return null;
    }
}
