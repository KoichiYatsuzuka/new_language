// arrow_program_check.js — 「Send to REPL」が、どの `arrow` をどこで起動するかを確かめる（`src/arrow_program.ts`・`src/extension.ts`）。
//
// `vscode` を小さな偽物に替えて、できた拡張（out/extension.js）の `activate` とコマンドを動かす。端末は作らず、渡した引数だけを見る。
// ⚠ VS Code の中の端末の動きは見ない。
//
// 使い方（`npm run compile` の後）: node arrow_program_check.js
// 最後の行は `ARROW-PROGRAM: OK`。違えば exit 1。
const assert = require("assert");
const fs = require("fs");
const Module = require("module");
const os = require("os");
const path = require("path");

const exe = process.platform === "win32" ? "arrow.exe" : "arrow";
const work = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), "arrow program ")));
const make = (...parts) => {
  const file = path.join(work, ...parts);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, "", { mode: 0o755 });
  return file;
};
const onPath = make("on path", exe);
const configured = make("configured", exe);
const script = make("project", "a.ar");

/** 起きたことの記録と、テストごとに変える値。 */
const state = { setting: "", file: script, terminals: [], errors: [] };
const listeners = {};
const anything = new Proxy(function () {}, {
  get: (_, name) => (name === Symbol.toPrimitive ? () => "" : anything),
  apply: () => anything,
  construct: () => anything,
});
const terminals = [];
const vscode = new Proxy(
  {
    window: {
      terminals,
      onDidCloseTerminal: () => ({}),
      createTerminal(options) {
        const t = { options, sent: [], show() {}, sendText(text) { this.sent.push(text); } };
        terminals.push(t);
        state.terminals.push(t);
        return t;
      },
      showErrorMessage: (m) => state.errors.push(m),
      showWarningMessage: (m) => state.errors.push(m),
      get activeTextEditor() {
        return {
          document: { languageId: "arrow", uri: { fsPath: state.file }, getText: () => "print(1)" },
          selection: { isEmpty: false },
        };
      },
    },
    workspace: {
      textDocuments: [],
      getConfiguration: () => ({ get: () => state.setting }),
      createFileSystemWatcher: () => ({ onDidChange() {}, onDidCreate() {}, onDidDelete() {} }),
      onDidOpenTextDocument() {}, onDidChangeTextDocument() {}, onDidCloseTextDocument() {}, onDidChangeConfiguration() {},
    },
    commands: { registerCommand: (name, run) => (listeners[name] = run) },
  },
  { get: (target, name) => (name in target ? target[name] : anything) }
);
const load = Module._load;
Module._load = (request, ...rest) => (request === "vscode" ? vscode : load(request, ...rest));

process.env.PATH = [path.join(work, "empty"), path.dirname(onPath)].join(path.delimiter);
require("./out/extension.js").activate({ extensionPath: __dirname, subscriptions: [] });

/** コマンドを 1 回走らせて、できた端末とエラーを返す。 */
function send(changes) {
  Object.assign(state, { setting: "", file: script, terminals: [], errors: [] }, changes);
  terminals.length = 0;
  listeners["arrow.sendToRepl"]();
  return state;
}

try {
  let r = send({});
  assert.deepStrictEqual(r.errors, []);
  assert.deepStrictEqual(r.terminals[0].options, { name: "Arrow REPL", cwd: path.dirname(script), shellPath: onPath, shellArgs: ["--repl"] });
  assert.deepStrictEqual(r.terminals[0].sent, ["print(1)", "\n##REPL_EXEC##"]);

  r = send({ setting: configured });
  assert.strictEqual(r.terminals[0].options.shellPath, configured);

  r = send({ setting: path.join(work, "missing", exe) });
  assert.strictEqual(r.terminals.length, 0, "a wrong setting does not fall back to PATH");
  assert.match(r.errors[0], /'arrow' was not found/);

  // 利用者の Rust のプロジェクトの中のファイルは、cargo を走らせない
  fs.writeFileSync(path.join(work, "project", "Cargo.toml"), '[package]\nname = "mine"\n');
  r = send({});
  assert.strictEqual(r.terminals[0].options.shellPath, onPath);

  // Arrow のリポジトリの中のファイルは、そのソースの arrow
  const repo = path.resolve(__dirname, "..");
  r = send({ file: path.join(repo, "gate", "lib", "check.ar") });
  assert.strictEqual(r.terminals[0].options.cwd.toLowerCase(), repo.toLowerCase());
  assert.strictEqual(r.terminals[0].sent[0], "cargo run -- --repl");
  console.log("ARROW-PROGRAM: OK");
} finally {
  fs.rmSync(work, { recursive: true, force: true });
}
