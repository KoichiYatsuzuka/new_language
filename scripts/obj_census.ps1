# obj_census.ps1 — 生成コードの参照カウントの数え違いを探すゲート（object_memory_plan.md 3-8・D-8 の安全網）
#
#   ./scripts/obj_census.ps1                 # 専用のビルドを作り、gate/ の正常系を VM だけとコンパイル済みで走らせて比べる
#   ./scripts/obj_census.ps1 -SkipBuild      # 作ってある exe（target\objcensus）をそのまま使う
#   ./scripts/obj_census.ps1 -Filter ffi\    # 相対パスの一部で絞る（調べるとき）
#   ./scripts/obj_census.ps1 -Fresh          # 保存した結果を読まずに走らせ直す
#   ./scripts/obj_census.ps1 -OwnedTest      # gate/ の .arc を試験用のフラグ（AR_OWNED_ADDR_TEST=1・object_memory_plan.md 3-9）で作り直して
#                                            # 走らせ、終わったらフラグなしで作り直す（持っているポインタの後始末の経路を確かめる）
#
# 何を見るか:
#   feature `obj_census` のビルド（src/obj_census.rs）は、オブジェクト（インスタンスのブロック・list / dict / set のブロック・文字列のボックス）を
#   作った数と放した数を種類ごとに数え、`AR_OBJ_CENSUS=1` で終わったときに `OBJ-CENSUS inst=<作った>/<放した> ...` を出す。
#   同じテストを `AR_OBJ_CENSUS_VM_ONLY=1`（.arc の機械語を使わない）と付けないで走らせ、種類ごとに**終わったときに生きている
#   数（作った − 放した）**を比べる。生成コードが参照カウントを数え違えると、ここが食い違う（多ければ漏れ、少なければ二重の解放）。
#   作った数は比べない（生成コードは一時的な値を作る数が VM と違う）。
#   ⚠ さらに、生きている数は**どちらの実行でも 0** であること。0 でなければ VM 自身かインタープリタの漏れで、生成コードと
#     比べても見つからないので落とす。⚠ 例外は下の `$KnownLeaks`（3-8 の始めに測った 6 件のうち、残る 4 件・open_bugs.md #53）: 書いてある数と
#     **ちょうど同じ**なら通す。数が変わった・漏れが消えたときも落とす（一覧を直す）。
#   放したブロックのフラグ: このビルドは放したブロックの確保を返さず、管理用の 8 バイトにフラグ（参照カウント 0）を書く。参照カウントの増減が放したブロックに触れると
#   `internal error: a reference count of a freed ... block was changed` で止まる（終わり方が 0 でない → FAIL）。
#
# 前提: gate/ の .arc を今の exe（target\release）で作っておくこと（compile_arcs.ps1 -Set gate を前段で呼ぶ。-SkipArcs で飛ばす）。
#   .arc の機械語は作った exe と同じコールバックの表を使うので、このビルドからも読める。
#
# 出力: 食い違い・漏れ・失敗の一覧と、最後の行 `OBJ-CENSUS-GATE: OK`（1 つでもあれば `FAIL` で exit 1）。
# ⚠ 結果は target/gate_results/ に保存する（gate_run.ps1）。exe・テストの木・環境変数が同じなら次は読むだけ。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param(
    [switch]$SkipBuild,
    [switch]$SkipArcs,
    [switch]$Fresh,
    [string]$Filter = '',
    [int]$Jobs = 0,
    [int]$TimeoutSec = 60,
    [switch]$OwnedTest
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'gate_run.ps1')
. (Join-Path $PSScriptRoot 'gate_judge.ps1')

# ── 専用のビルド（target\objcensus・target\release は触らない）────────────────────────────
$target = Join-Path $repo 'target\objcensus'
$exe = Join-Path $target 'release\arrow.exe'
if (-not $SkipBuild) {
    Write-Host 'cargo build --release --features obj_census (target\objcensus)' -ForegroundColor Cyan
    $env:CARGO_TARGET_DIR = $target
    # ⚠ cargo は進み具合を stderr に書く。`Stop` のままだと PS5.1 がそれをエラーとして止める
    $ErrorActionPreference = 'Continue'
    try {
        & cargo build --release --features obj_census 2>&1 | Select-Object -Last 3 | ForEach-Object { Write-Host $_ }
        $code = $LASTEXITCODE
    } finally {
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        $ErrorActionPreference = 'Stop'
    }
    if ($code -ne 0) { Write-Host 'OBJ-CENSUS-GATE: FAIL (build failed)' -ForegroundColor Red; exit 1 }
}
if (-not (Test-Path -LiteralPath $exe)) { Write-Host "not found: $exe (run without -SkipBuild)" -ForegroundColor Red; exit 1 }

# 試験用のフラグ（3-9）: .arc をフラグつきで作り直す。走らせた後にフラグなしで作り直す（下の finally）。実行の環境にもフラグを入れて、保存した結果を
# フラグなしの .arc の結果と分ける（実行時には読まない）
$runEnv = @{}
if ($OwnedTest) {
    $env:AR_OWNED_ADDR_TEST = '1'
    try {
        & (Join-Path $PSScriptRoot 'compile_arcs.ps1') -Set gate -Force
        $code = $LASTEXITCODE
    } finally {
        Remove-Item Env:AR_OWNED_ADDR_TEST -ErrorAction SilentlyContinue
    }
    if ($code -ne 0) { Write-Host 'OBJ-CENSUS-GATE: FAIL (compile_arcs with AR_OWNED_ADDR_TEST failed)' -ForegroundColor Red; exit 1 }
    $runEnv['AR_OWNED_ADDR_TEST'] = '1'
} elseif (-not $SkipArcs) {
    & (Join-Path $PSScriptRoot 'compile_arcs.ps1') -Set gate
    if ($LASTEXITCODE -ne 0) { Write-Host 'OBJ-CENSUS-GATE: FAIL (compile_arcs failed)' -ForegroundColor Red; exit 1 }
}

# ── 走らせる: gate/ の正常系（`_error` を除く）を 2 通りで ─────────────────────────────────
$root = Join-Path $repo 'gate'
$files = @(Get-GateTestFiles $root | Where-Object { $_.BaseName -notmatch '_error$' } | Sort-Object FullName | ForEach-Object { $_.FullName })
if ($Filter) { $files = @($files | Where-Object { $_.Substring($root.Length + 1) -like "*$Filter*" }) }
if ($files.Count -eq 0) { Write-Host 'OBJ-CENSUS-GATE: FAIL (no test file)' -ForegroundColor Red; exit 1 }

try {
    $vm = Invoke-GateRun -Exe $exe -Root $root -Files $files -WorkDir 'file' -TimeoutSec $TimeoutSec -Jobs $Jobs -Fresh:$Fresh `
        -ExtraEnv (@{ AR_OBJ_CENSUS = '1'; AR_OBJ_CENSUS_VM_ONLY = '1' } + $runEnv)
    $nat = Invoke-GateRun -Exe $exe -Root $root -Files $files -WorkDir 'file' -TimeoutSec $TimeoutSec -Jobs $Jobs -Fresh:$Fresh `
        -ExtraEnv (@{ AR_OBJ_CENSUS = '1' } + $runEnv)
} finally {
    if ($OwnedTest) {
        Write-Host 'rebuilding gate .arc without AR_OWNED_ADDR_TEST' -ForegroundColor Cyan
        & (Join-Path $PSScriptRoot 'compile_arcs.ps1') -Set gate -Force | Select-Object -Last 1 | ForEach-Object { Write-Host $_ }
    }
}

# stderr の `OBJ-CENSUS inst=a/b ...` を { 種類 = @(作った, 放した) } にする。無ければ $null。
function Read-Census([string]$ErrPath) {
    $text = Read-GateText $ErrPath
    $line = @($text -split "`r?`n" | Where-Object { $_ -match '^OBJ-CENSUS ' }) | Select-Object -Last 1
    if (-not $line) { return $null }
    $m = [ordered]@{}
    foreach ($kv in ($line -split '\s+' | Select-Object -Skip 1)) {
        if ($kv -match '^(\w+)=(\d+)/(\d+)$') { $m[$Matches[1]] = @([long]$Matches[2], [long]$Matches[3]) }
    }
    return $m
}

# 1 回の実行の失敗の理由（無ければ $null）。
function Get-RunProblem($r, $census) {
    if ($r.TimedOut) { return 'timeout' }
    if ($r.Exit -ne 0) {
        $tail = @((Read-GateText $r.ErrPath) -split "`r?`n" | Where-Object { $_.Trim() }) | Select-Object -Last 1
        return "exit $($r.Exit): $tail"
    }
    if ($null -eq $census) { return 'no OBJ-CENSUS line' }
    return $null
}

function Format-Live($census) {
    return (@($census.Keys | ForEach-Object { '{0}={1}' -f $_, ($census[$_][0] - $census[$_][1]) }) -join ' ')
}

# 終わったときに放していないブロックが残る既知のテスト（相対パス → 生きている数・open_bugs.md #53・2026-12-06 に測った）。
#   - 非同期タスクと `mut` で共有したインスタンスのクラスの、メソッドの本体（AST）の文字列のリテラル。クラスはプロセスが終わるまで
#     放さない（object_memory_plan.md D-12）: 共有中のインスタンスがクラスの参照を返すのは持ち主のスレッドだけで（#41）、予備のコピーはプロセスの
#     表に残る（value/thread_classes.rs・2-10）。クラスごとに決まった数で、タスクを走らせても増えない（2026-12-18 に確かめた）
#   ⚠ 3-8 で載せた「クラスの `static mut` の list がそのクラスのインスタンスを持つ」2 件は、終わるときに `static mut` の値を捨てる
#     ようにして消えた（2026-12-18・`clear_class_statics`）
$KnownLeaks = @{
    'async\async_mut_share_instance_class.ar' = 'inst=0 list=0 dict=0 set=0 str=2'
    'ffi\list_push_inline.ar'                 = 'inst=0 list=0 dict=0 set=0 str=1'
    'ffi\native_builtin_methods.ar'           = 'inst=0 list=0 dict=0 set=0 str=3'
    'lang\classes\private_method.ar'         = 'inst=0 list=0 dict=0 set=0 str=7'
}

$problems = New-Object System.Collections.Generic.List[string]
$knownSeen = 0
$ok = 0
for ($i = 0; $i -lt $files.Count; $i++) {
    $rel = $vm[$i].Rel
    $cv = Read-Census $vm[$i].ErrPath
    $cn = Read-Census $nat[$i].ErrPath
    $pv = Get-RunProblem $vm[$i] $cv
    $pn = Get-RunProblem $nat[$i] $cn
    if ($pv) { $problems.Add("FAIL       $rel (VM only): $pv"); continue }
    if ($pn) { $problems.Add("FAIL       $rel (compiled): $pn"); continue }
    $diff = @($cv.Keys | Where-Object { ($cv[$_][0] - $cv[$_][1]) -ne ($cn[$_][0] - $cn[$_][1]) })
    if ($diff.Count -gt 0) {
        $problems.Add("LIVE-DIFF  $rel  VM only: $(Format-Live $cv)  compiled: $(Format-Live $cn)")
        continue
    }
    $leak = @($cv.Keys | Where-Object { ($cv[$_][0] - $cv[$_][1]) -ne 0 })
    $live = Format-Live $cv
    if ($KnownLeaks.ContainsKey($rel)) {
        if ($live -ne $KnownLeaks[$rel]) {
            $problems.Add("KNOWN-LEAK-CHANGED $rel  now: $live  listed: $($KnownLeaks[$rel])  (update `$KnownLeaks and open_bugs.md #53)")
            continue
        }
        $knownSeen++
    } elseif ($leak.Count -gt 0) {
        $problems.Add("LEAK       $rel  (both modes) $live")
        continue
    }
    $ok++
}

foreach ($p in $problems) { Write-Host $p -ForegroundColor Red }
Write-Host ("obj_census: {0} file(s), {1} OK ({2} with a known leak), {3} problem(s)" -f $files.Count, $ok, $knownSeen, $problems.Count)
if ($problems.Count -gt 0) {
    Write-Host 'OBJ-CENSUS-GATE: FAIL' -ForegroundColor Red
    exit 1
}
Write-Host 'OBJ-CENSUS-GATE: OK' -ForegroundColor Green
exit 0
