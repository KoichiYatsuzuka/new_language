// on_enter_check.js — 改行したときの字下げの規則（language-configuration.json の onEnterRules）を確かめる（open_bugs.md #85）。
//
// VS Code は規則を前から順に見て、最初に beforeText が当たった規則の action を使う。ここでも同じ順に当てる。
//   1. 手書きの例（CASES）: 行ごとに期待する action（indent / outdent / none）と一致すること。1 つでも違えば exit 1。
//   2. gate/ と examples/ の全 .ar: 次の空でない行が深い行（ブロックを開く行）に indent が当たる割合と、次の行が深くない行に
//      indent が当たる数、outdent の後の行が浅くない数を数える。下限・上限（LIMITS）を外れたら exit 1。
// ⚠ 押したときの実際の動きは VS Code の中でしか確かめられない。ここで見るのは規則の正規表現（VS Code と同じ JS の RegExp）だけ。
//
// 使い方（VS Code 同梱の Node で走らせる。PATH の node は古いことがある）:
//   ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe" on_enter_check.js
const fs = require("fs");
const path = require("path");

const repo = path.resolve(__dirname, "..");
const config = JSON.parse(fs.readFileSync(path.join(__dirname, "language-configuration.json"), "utf8"));
const rules = (config.onEnterRules || []).map((r) => ({
  before: new RegExp(typeof r.beforeText === "string" ? r.beforeText : r.beforeText.pattern),
  action: r.action.indent,
}));

/** 最初に当たった規則の action（無ければ "none"）。 */
function actionFor(line) {
  for (const r of rules) {
    if (r.before.test(line)) return r.action;
  }
  return "none";
}

// ── 1. 手書きの例 ──
const CASES = [
  ["if x:", "indent"],
  ["    elif y > 0:  # note", "indent"],
  ["else:", "indent"],
  ["for i in range(3):", "indent"],
  ["while k < 3:", "indent"],
  ["match v:", "indent"],
  ["    case Color.RED:", "indent"],
  ["block:", "indent"],
  ["try:", "indent"],
  ["except ValueError as e:", "indent"],
  ["finally:", "indent"],
  ["fn f(let x: int) -> int:", "indent"],
  ["gen g() -> int:", "indent"],
  ["class C(Base):", "indent"],
  ["class Box[T]:", "indent"],
  ["trait Shape:", "indent"],
  ["enum Color:", "indent"],
  ["let y = if c -> int:", "indent"],
  ["mng <- async->int:", "indent"],
  ['if s == "#":', "indent"],
  ["if s == ':':", "indent"],
  ["return for v in vs -> list[int]:", "indent"],
  ["public:", "none"],
  ["    private:  ", "none"],
  ["protected:", "none"],
  ["x = 1  # TODO:", "none"],
  ["# comment:", "none"],
  ['print("a:")', "none"],
  ["let d = {", "none"],
  ["return x", "outdent"],
  ["        return", "outdent"],
  ["pass", "outdent"],
  ["break", "outdent"],
  ["continue", "outdent"],
  ['raise ValueError("bad")', "outdent"],
  ["block_return 5", "outdent"],
  ["return [", "none"],
  ["return (a +", "none"],
  ["return a == \\", "none"],
  ["return f(a,", "none"],
  ["returned = 1", "none"],
  ["passes += 1", "none"],
  ["loop_yield v", "none"],
];

let failed = 0;
for (const [line, want] of CASES) {
  const got = actionFor(line);
  if (got !== want) {
    console.log(`CASE MISMATCH: ${JSON.stringify(line)} -> ${got} (expected ${want})`);
    failed++;
  }
}
console.log(`cases: ${CASES.length - failed} / ${CASES.length} ok`);

// ── 2. gate/ と examples/ の全 .ar ──
function walk(dir, out) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else if (e.name.endsWith(".ar")) out.push(p);
  }
}
const files = [];
for (const r of ["gate", "examples"]) walk(path.join(repo, r), files);
const indentOf = (l) => l.match(/^\s*/)[0].length;

// メタ関数の空の断片（`mut out = code:`）は次の行が深くならないのが正しいので、規則の外れに数えない。
const emptyFragment = (l) => /\bcode:\s*(#.*)?$/.test(l);

let openers = 0, indentHit = 0, indentFalse = 0, outdentHit = 0, outdentWrong = 0;
const falseEx = [], wrongEx = [];
for (const f of files) {
  const lines = fs.readFileSync(f, "utf8").split(/\r?\n/);
  let inTriple = false;
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    const triples = (l.match(/"""/g) || []).length;
    const skip = inTriple || triples > 0;
    if (triples % 2 === 1) inTriple = !inTriple;
    if (skip || l.trim() === "" || l.trim().startsWith("#")) continue;
    let j = i + 1;
    while (j < lines.length && (lines[j].trim() === "" || lines[j].trim().startsWith("#"))) j++;
    if (j >= lines.length) continue;
    const deeper = indentOf(lines[j]) > indentOf(l);
    const where = `${path.relative(repo, f)}:${i + 1}: ${l.trim().slice(0, 80)}`;
    const act = actionFor(l);
    if (deeper) openers++;
    if (act === "indent") {
      if (deeper) indentHit++;
      else if (!emptyFragment(l)) {
        indentFalse++;
        falseEx.push(where);
      }
    } else if (act === "outdent") {
      outdentHit++;
      if (indentOf(lines[j]) >= indentOf(l)) {
        outdentWrong++;
        wrongEx.push(where);
      }
    }
  }
}

// 外れる・誤って当たる数の上限（2026-12-18 の測定: 開く行 19,947 のうち 19,308 に当たる・エラー 28・outdent の外れ 4）。
// ⚠ 増えたら規則か例題を見直す（下の一覧に行が出る）。
const LIMITS = { minIndentRatio: 0.96, maxIndentFalse: 40, maxOutdentWrong: 10 };
const ratio = indentHit / openers;
console.log(`files=${files.length} openers=${openers} indent_hit=${indentHit} (${(ratio * 100).toFixed(1)}%) indent_false=${indentFalse}`);
console.log(`outdent=${outdentHit} outdent_next_not_shallower=${outdentWrong}`);
if (ratio < LIMITS.minIndentRatio || indentFalse > LIMITS.maxIndentFalse || outdentWrong > LIMITS.maxOutdentWrong) {
  console.log("--- indent where the next line is not deeper");
  falseEx.forEach((e) => console.log(e));
  console.log("--- outdent where the next line is not shallower");
  wrongEx.forEach((e) => console.log(e));
  failed++;
}
console.log(failed === 0 ? "ON-ENTER: OK" : "ON-ENTER: FAIL");
process.exit(failed === 0 ? 0 : 1);
