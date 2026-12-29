// stress.js — 全例題に対して VS Code の言語機能 7 種を走らせる回帰チェック。
//
//   ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe" stress.js
//
// 目的は「落ちないこと」と「取りこぼしが増えていないこと」の 2 点。
//   threw        : 例外を投げた例題（0 でなければならない）
//   hover misses : 宣言の上で hover が出なかった件数（0 が正常）
//   def   misses : 宣言の上で go-to-definition が解決しなかった件数（0 が正常）。飛び先のファイルが無いのも miss。
//                  ⚠ import で束縛した名前は import 先の定義へ飛ぶ。import 先にソースが無い名前
//                  （`import[py-int] time` など・解析結果の `def` が null）は**飛ばないのが正しい**ので
//                  miss に数えず `def none` に数える（以前は import 文そのものに飛んで「解決」していた・
//                  VSIX_update_plan.md D）。そこで飛んでしまったら miss。
//   tag   misses : `import[lang]` タグごとの最小フィクスチャで別名が索引に載らなかった件数。
//   scope misses : test_fixtures/name_scope_cases.ar のフラグ（`use:<name>=<label|none>`）どおりに、使っている位置の
//                  定義へ移動が見える宣言へ飛ぶか・見えない名前に hover も定義も出ないか（0 が正常・name_scope_plan.md の 2-3）。
//                  ⚠ 宣言の位置しか見ない上の数え上げでは、使っている位置が別の宣言に結び付くエラーを数えられない。
//                  例題が 1 本も無いタグ（実測: cpp-dll）はこれでしか守れない。
//   compl misses : 補完のフィクスチャ（`COMPLETION_FIXTURE`）で、組み込みの型名（`int` / `list` / `int32` …）が型の位置・
//                  式の位置に型として出なかった・余計な候補が出た件数（0 が正常）。
//   bind  misses : import が束縛する名前が索引に載っていない件数（0 が正常）。
//                  期待値は**ソースの行スキャン**で作る — パーサから取ると一致して
//                  しまい、まさにこの種の欠落を検出できない（`importBindings` の注記）。
//   typed vars   : 型注釈の無い変数宣言のうち、型（`inferred`）が出た件数。0 にはならない
//                  （型検査器自身が型を知らない宣言がある）ので**減ったら退行**として見る。
//                  型は型検査器の束縛の記録を「文の位置＋名前」で突き合わせて付けるので、
//                  突き合わせが外れるとここが減る（2026-10-01 時点 1980 / 2382・組み込みの戻り値の型・組み込みの型のメソッドを含む）。
//   no symbols   : 宣言が 1 つも取れなかった例題。ParseError 例題と、宣言を含まない
//                  例題（math_string.ar）だけが該当するのが正常。
//
// PATH 上の node が古い環境向けに、VS Code 同梱の Node で動かすことを想定している
// （wasm の新しめの命令を解釈できる必要がある）。
//
// out_debug/ を使うので、事前に `npx tsc -p tsconfig.debug.json` を通しておくこと。
'use strict';
const fs=require('fs'), path=require('path');
const Module=require('module');
const orig=Module._load.bind(Module);
Module._load=function(req,parent,isMain){
  if(req==='vscode') return require(path.join(__dirname,'out_debug','vscode_mock'));
  return orig(req,parent,isMain);
};
const {loadFrontend,frontendLoadError,analyze}=require('./out_debug/frontend');
const P=require('./out_debug/wasm_providers');

if(!loadFrontend(__dirname)){ console.error('load failed:',frontendLoadError()); process.exit(1); }
// このリポジトリでビルドした arrow を、利用者の arrow の代わりにする（std_lib/ はリポジトリのもの）
require('./out_debug/wasm_host').setHostArrowDir(path.join(__dirname,'..','target','release'));

// 組み込みスタブも activate() と同じように読む。
// ⚠ ここが抜けていると、この掃引は**実際の拡張が決して見ない**「組み込みの無い世界」を
//    調べることになる。`int` / `str` / `float` / `bool` / `uint` / `set` / `slice` /
//    `path` / `type` は builtins.ars で `fn` として宣言されているので、prelude を読んで
//    初めて「型名が組み込み関数に当たる」経路が動く。読まないと退行を取り逃がす。
if(!P.loadPrelude()){
  console.error('WARNING: builtins.ars failed to load — builtin names will be missing');
}

class Doc{
  constructor(fp,src){ this.fileName=fp; this.version=1; this.languageId='arrow';
    const raw=src.replace(/\r\n/g,'\n'); this._l=raw.split('\n');
    if(this._l[this._l.length-1]==='') this._l.pop();
    this.lineCount=this._l.length;
    // ⚠ `scheme: 'file'` が要る。無いと拡張はパスを渡さずに解析し（`analyzeDocument`）、import が
    //   1 つも読めない（実際の VS Code と違う世界を調べることになる）。
    this.uri={scheme:'file',fsPath:fp,toString(){return 'file://'+fp}};}
  lineAt(n){return {text:this._l[n]??'',range:null};}
  getText(r){ if(!r) return this._l.join('\n');
    if(r.start.line===r.end.line) return (this._l[r.start.line]??'').slice(r.start.character,r.end.character);
    const out=[]; for(let i=r.start.line;i<=r.end.line;i++){const ln=this._l[i]??'';
      out.push(i===r.start.line?ln.slice(r.start.character):i===r.end.line?ln.slice(0,r.end.character):ln);}
    return out.join('\n');}
  getWordRangeAtPosition(p,re){ const line=this._l[p.line]; if(line===undefined) return undefined;
    const r=new RegExp((re??/\w+/).source,'g'); let m;
    while((m=r.exec(line))!==null){ if(m.index<=p.character && m.index+m[0].length>p.character)
      return {start:{line:p.line,character:m.index},end:{line:p.line,character:m.index+m[0].length}};}
    return undefined;}
}

function walk(dir,out=[]){ for(const e of fs.readdirSync(dir,{withFileTypes:true})){
  const p=path.join(dir,e.name);
  if(e.isDirectory()){ if(e.name!=='archived') walk(p,out); }
  else if(e.name.endsWith('.ar')) out.push(p);} return out; }


// ── import が束縛する名前を**ソースから**割り出す ───────────────────────────────
//
// ⚠⚠ **ここだけはパーサを通さない。** この検査の目的は「パーサ側の索引に載り忘れた名前」を
//    見つけることなので、期待値もパーサから取ると**必ず一致してしまい何も検出しない**。
//    実際、`import[cpp-dll]` の別名が索引に載っていなかった欠落は、hover/def の母集団を
//    `provideDocumentSymbols` から取っていたために**probe されず miss にも数えられず**、
//    全ゲート緑のまま残り続けた（計画 §1-g）。だから素朴な行スキャンで独立に作る。
//
// ⚠ 近似で構わない（誤検出が出たらここを狭める）。狙いは網羅ではなく
//    「タグを足したときに索引フックだけ忘れる」形の再発を止めること。
function importBindings(lines){
  const out=[];
  for(let i=0;i<lines.length;i++){
    const t=lines[i].trim();
    if(t.startsWith('#')) continue;
    let m;
    // import は最上位にしか書けない（字下げした import は ParseError の例題）。
    if(lines[i]!==lines[i].trimStart()) continue;
    if((m=/^import(?:\[([\w-]+)\])?\s+([A-Za-z_][\w.]*)(?:\s*\[[^\]]*\])?(?:\s+as\s+([A-Za-z_]\w*))?\s*$/.exec(t))){
      // CPython と同じく、Arrow / Python の `import a.b` は先頭の `a` を束縛する。cpp / cs / js / rs の
      // ドット区切りはファイルの場所なので末尾（`src/module_path.rs` の `has_packages`）。
      const tag=m[1]??'';
      const packages=['', 'ar', 'tl', 'ar-auto', 'tl-auto', 'arc', 'tlc', 'py', 'py-int'].includes(tag);
      out.push({name:m[3]??(packages?m[2].split('.')[0]:m[2].split('.').pop()), line:i});
    }else if((m=/^from\s+[A-Za-z_][\w.]*\s+import(?:\[[\w-]+\])?\s+(.+)$/.exec(t))){
      for(const part of m[1].split(',')){
        const a=/^([A-Za-z_]\w*)(?:\s+as\s+([A-Za-z_]\w*))?$/.exec(part.trim());
        if(a) out.push({name:a[2]??a[1], line:i});
      }
    }
  }
  return out;
}


// ── タグ別の最小フィクスチャ ─────────────────────────────────────────────────
//
// ⚠⚠ **例題ベースの検査だけでは届かないタグがある。** 実測（2026-09-20）で
//    `import[cpp-dll]` は `examples/archived/` 以外に**1 本も無い** — まさにこのタグの
//    索引フックが抜けていたのに、全ゲートが緑のままだった理由がこれ。
//    例題を足すには DLL の同梱が要るので、ここは**解析だけ**の最小ソースで代替する
//    （エディタビルドは import 先を読まないので、実体が無くても解析は通る）。
//
// ⚠ 新しい `import[lang]` タグを足したら、ここにも 1 行足すこと。
const TAG_FIXTURES = [
  ['ar-auto (bare)',  'import some_module\n',                          'some_module'],
  ['ar-auto (as)',    'import some_module as sm\n',                     'sm'],
  ['ar',              'import[ar] some_module as sm\n',                 'sm'],
  ['py',              'import[py] json as j\n',                         'j'],
  ['py-int',          'import[py-int] math\n',                          'math'],
  ['rs (version)',    'import[rs] libm[0.2] as lm\n',                    'lm'],
  ['cs-dll',          'import[cs-dll] Some.Bridge as sb\n',             'sb'],
  ['cs-proc',         'import[cs-proc] Shell as sh\n',                   'sh'],
  ['cpp-dll',         'import[cpp-dll] Dir.Header as hd\n',             'hd'],
  ['cpp-lib',         'import[cpp-lib] Dir.Header as hl\n',             'hl'],
  ['js-proc',         'import[js-proc] pkg as p\n',                      'p'],
  ['from (bare)',     'from some_module import thing\n',                 'thing'],
  ['from (as)',       'from some_module import thing as t\n',            't'],
  ['from[py]',        'from mod import[py] thing as t2\n',               't2'],
];

function checkTagFixtures(){
  const misses=[];
  for(const [label, src, bind] of TAG_FIXTURES){
    const doc=new Doc(`<fixture:${label}>`, src + '\nfn main() -> None:\n    pass\n');
    let names=new Set();
    try{
      (function w(ns){for(const n of ns){names.add(n.name); w(n.children);}})(P.provideDocumentSymbols(doc));
    }catch(e){ misses.push(`  TAG   THREW ${label}  ${String(e).split('\n')[0]}`); continue; }
    if(!names.has(bind)) misses.push(`  TAG   MISS  ${label}  '${bind}' not in the symbol index`);
  }
  return misses;
}

// ── 使っている位置の結び付き（name_scope_plan.md の 2-3）───────────────────────────
function checkScopeFixture(){
  const f=path.join(__dirname,'test_fixtures','name_scope_cases.ar');
  const doc=new Doc(f,fs.readFileSync(f,'utf8'));
  const decls={}, cases=[], misses=[];
  for(let ln=0; ln<doc.lineCount; ln++){
    const text=doc._l[ln];
    const hash=text.indexOf('#'); if(hash<0) continue;
    const code=text.slice(0,hash), note=text.slice(hash);
    const d=/decl:(\w+)/.exec(note); if(d) decls[d[1]]=ln;
    const u=/use:(\w+)=(\w+)/.exec(note);
    if(u){ const m=new RegExp('\\b'+u[1]+'\\b').exec(code);
      if(!m) misses.push(`  SCOPE BAD   L${ln+1}  '${u[1]}' not on the line`);
      else cases.push({ln, col:m.index, name:u[1], want:u[2]}); }
  }
  for(const c of cases){
    const p={line:c.ln, character:c.col};
    let h, loc;
    try{ h=P.provideHover(doc,p); loc=P.provideDefinition(doc,p); }
    catch(e){ misses.push(`  SCOPE THREW L${c.ln+1}  ${String(e).split('\n')[0]}`); continue; }
    const l=Array.isArray(loc)?loc[0]:loc;
    if(c.want==='none'){
      if(h||l) misses.push(`  SCOPE MISS  L${c.ln+1}  '${c.name}' should be unresolved (hover=${!!h} def=${l?l.range.start.line+1:'-'})`);
    } else {
      const want=decls[c.want];
      if(want===undefined) misses.push(`  SCOPE BAD   L${c.ln+1}  no decl:${c.want}`);
      else if(!l || l.range.start.line!==want) misses.push(`  SCOPE MISS  L${c.ln+1}  '${c.name}' -> ${l?l.range.start.line+1:'-'} (want L${want+1})`);
    }
  }
  return {misses, total:cases.length};
}

// ── 補完に組み込みの型名が型として出るか ────────────────────────────────────────
// `int` / `str` / `float` … は builtins.ars では変換関数（`fn int(..)`）なので、宣言表だけから補完を作ると
// 型の位置（`let x: `）に 1 つも出なかった。型の位置でも式の位置でも**型として**（Class）出ること、
// 利用者が同じ名前を宣言したらそちらだけが出ることを見る。`|` はカーソルの位置（解析の前に取り除く）。
const COMPLETION_FIXTURE = [
  'class Code:',
  '    mut s: str',
  'fn area(w: float, h: float) -> float:',
  '    let a: |float = w * h',
  '    return |a',
  'let n = area(1.0, 2.0)',
];
const COMPLETION_WANT = [
  // [ラベル, 型の位置で出るべきか, 式の位置で出るべきか]
  ['int', true, true], ['float', true, true], ['str', true, true], ['bool', true, true],
  ['list', true, true], ['dict', true, true], ['Option', true, true], ['Any', true, true],
  ['int32', true, true], ['float64', true, true], ['Code', true, true],
  ['area', false, true], ['w', false, true],
];
function checkCompletionFixture(){
  const misses=[], marks=[];
  const lines=COMPLETION_FIXTURE.map((l,ln)=>{ const c=l.indexOf('|'); if(c>=0) marks.push({line:ln,character:c}); return l.replace('|',''); });
  const doc=new Doc('<fixture:completion>', lines.join('\n')+'\n');
  const [typePos, exprPos]=marks;
  const CLASS=6;   // vscode.CompletionItemKind.Class
  for(const [where, pos, col] of [['type', typePos, 1], ['expr', exprPos, 2]]){
    let items;
    try{ items=P.provideCompletionItems(doc,pos); }
    catch(e){ misses.push(`  COMPL THREW ${where}  ${String(e).split('\n')[0]}`); continue; }
    for(const want of COMPLETION_WANT){
      const name=want[0], hits=items.filter(i=>i.label===name);
      if(!want[col]){ if(hits.length) misses.push(`  COMPL MISS  ${where}  '${name}' should not be offered`); continue; }
      if(hits.length!==1) { misses.push(`  COMPL MISS  ${where}  '${name}' offered ${hits.length} time(s) (want 1)`); continue; }
      const isType = want[1];
      if(isType && hits[0].kind!==CLASS) misses.push(`  COMPL MISS  ${where}  '${name}' kind ${hits[0].kind} (want Class)`);
    }
    // 利用者の `class Code` が組み込みの `Code` に勝つ（説明が組み込みの書き方 `Code` ではない）
    const code=items.find(i=>i.label==='Code');
    if(code && code.detail==='Code') misses.push(`  COMPL MISS  ${where}  'Code' is the built-in, not the user's class`);
  }
  return {misses, total:COMPLETION_WANT.length*2};
}

const files=walk(path.join(__dirname,'..','examples'));
let ok=0, failed=0, noSym=0, totalSym=0, totalHover=0, hoverMiss=0, totalDef=0, defMiss=0, defNone=0;
let totalBind=0, bindMiss=0;
let totalVars=0, typedVars=0;
const problems=[];

for(const f of files){
  const doc=new Doc(f,fs.readFileSync(f,'utf8'));
  try{
    const outline=P.provideDocumentSymbols(doc);
    const diags=P.provideDiagnostics(doc);
    P.provideDocumentSemanticTokens(doc);
    P.provideInlayHints(doc,{start:{line:0,character:0},end:{line:doc.lineCount,character:0}});

    // 全宣言で hover / definition / completion / signature を叩く
    const probe=[]; (function w(ns){for(const n of ns){probe.push(n.selectionRange.start); w(n.children);}})(outline);
    // import で束縛した名前のうち、飛び先が無いもの（`def` が null）。その位置では飛ばないのが正しい。
    const noTarget=new Set((analyze(doc.getText(), f)?.symbols ?? [])
      .filter(s=>s.imported && !s.def).map(s=>`${s.at.line}:${s.at.col}`));
    for(const p of probe){
      totalHover++; if(!P.provideHover(doc,p)) { hoverMiss++; problems.push(`  HOVER MISS  ${path.relative(process.cwd(),f)}  L${p.line+1}:${p.character+1}`);}
      totalDef++;
      const loc=P.provideDefinition(doc,p);
      const where=`${path.relative(process.cwd(),f)}  L${p.line+1}:${p.character+1}`;
      if(noTarget.has(`${p.line}:${p.character}`)){
        defNone++;
        if(loc) { defMiss++; problems.push(`  DEF   MISS  ${where}  (import without a source jumped somewhere)`); }
      } else if(!loc) { defMiss++; problems.push(`  DEF   MISS  ${where}`); }
      else if(loc.uri.fsPath && !fs.existsSync(loc.uri.fsPath)) { defMiss++; problems.push(`  DEF   MISS  ${where}  (target ${loc.uri.fsPath} does not exist)`); }
    }
    for(let i=0;i<doc.lineCount;i+=7){
      P.provideCompletionItems(doc,{line:i,character:doc.lineAt(i).text.length});
      P.provideSignatureHelp(doc,{line:i,character:doc.lineAt(i).text.length});
    }
    totalSym+=probe.length;

    // 注釈の無い変数宣言に型が出ているか（ヘッダの `typed vars`）。
    for(const s of analyze(doc.getText())?.symbols ?? []){
      if(s.kind!=='variable' || s.typeAnn) continue;
      totalVars++; if(s.inferred) typedVars++;
    }

    // import が束縛する名前は**必ず**索引に載っていること（計画 #6）。
    const declared=new Set(); (function w(ns){for(const n of ns){declared.add(n.name); w(n.children);}})(outline);
    for(const b of importBindings(doc.getText().split('\n'))){
      totalBind++;
      if(!declared.has(b.name)){
        bindMiss++;
        problems.push(`  BIND  MISS  ${path.relative(process.cwd(),f)}  L${b.line+1}  '${b.name}' not in the symbol index`);
      }
    }

    if(probe.length===0 && doc.lineCount>5) { noSym++; problems.push(`  NO SYMBOLS  ${path.relative(process.cwd(),f)}`); }
    ok++;
  }catch(e){
    failed++;
    problems.push(`  THREW       ${path.relative(process.cwd(),f)}  ${String(e).split('\n')[0]}`);
  }
}
console.log(`files          : ${files.length}`);
console.log(`ok             : ${ok}`);
console.log(`threw          : ${failed}   <- must be 0`);
console.log(`no symbols     : ${noSym}`);
console.log(`symbols probed : ${totalSym}`);
console.log(`hover misses   : ${hoverMiss} / ${totalHover}`);
console.log(`def   misses   : ${defMiss} / ${totalDef}`);
console.log(`def   none     : ${defNone}   (import で束縛した名前で、import 先にソースが無いもの。飛ばないのが正しい)`);
console.log(`bind  misses   : ${bindMiss} / ${totalBind}   <- must be 0 (import が束縛する名前が索引に無い)`);
console.log(`typed vars     : ${typedVars} / ${totalVars}   <- 減ったら退行 (注釈の無い変数宣言に型が出た数)`);
const tagMisses = checkTagFixtures();
console.log(`tag   misses   : ${tagMisses.length} / ${TAG_FIXTURES.length}   <- must be 0 (タグ別フィクスチャ)`);
problems.push(...tagMisses);
const scope = checkScopeFixture();
console.log(`scope misses   : ${scope.misses.length} / ${scope.total}   <- must be 0 (使っている位置の結び付き・test_fixtures/name_scope_cases.ar)`);
problems.push(...scope.misses);
const compl = checkCompletionFixture();
console.log(`compl misses   : ${compl.misses.length} / ${compl.total}   <- must be 0 (組み込みの型名が補完に型として出るか)`);
problems.push(...compl.misses);
if(problems.length){ console.log('\nproblems:'); problems.slice(0,25).forEach(p=>console.log(p)); }
