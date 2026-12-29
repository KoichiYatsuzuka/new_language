# compare_base.ps1 — 構文を書き換える前と後で、gate/ の結果が同じか（metafn_syntax_plan.md の 1-2・4-3）。
#
#   ./scripts/metafn_syntax/compare_base.ps1 -Base <基準の作業ツリー>             # 基準の exe + gate/ と、手元の exe + gate/
#   ./scripts/metafn_syntax/compare_base.ps1 -Base <基準> -New <基準>             # 負の対照（同じものを 2 回走らせて比べる）
#   -ShowDiff で違いの中身も出す
#
# 比べるもの: exit・stdout・診断の（段階・種類・ファイル・行）の列。文面は比べない（新しい語に変わるため）。
# compare_outputs と違い、2 つの側の gate/ の中身も違う（基準は旧構文）。exe は、どちらも <作業ツリー>\target\release\arrow.exe。
# 4 節の決定で変わるテストは changed.txt に理由つきで書く（一覧にあるのに同じなら、それも知らせて落とす）。
# ⚠ 先に両方の .arc を作っておく（それぞれの作業ツリーの compile_arcs.ps1 -Set gate）。
# 最後の行は `COMPARE-BASE: <同じ数> / <比べた数>`。違いが無ければ exit 0、あれば 1。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param([Parameter(Mandatory = $true)][string]$Base, [string]$New = '', [switch]$ShowDiff, [int]$Jobs = 0)

$ErrorActionPreference = 'Stop'
$scripts = Split-Path -Parent $PSScriptRoot
$repo = Split-Path -Parent $scripts
. (Join-Path $scripts 'gate_ab.ps1')
if (-not $New) { $New = $repo }
$Base = (Resolve-Path -LiteralPath $Base).Path; $New = (Resolve-Path -LiteralPath $New).Path

function Invoke-Side([string]$Tree, [string]$Results, [switch]$Fresh) {
    $suite = Get-GateSuiteArgs (Join-Path $Tree 'gate')
    return @(Invoke-GateRun -Exe (Resolve-GateAbExe (Join-Path $Tree 'target\release\arrow.exe')) @suite -Jobs $Jobs -ResultsRoot $Results -Fresh:$Fresh)
}

# 診断 1 件の、文面を除いた形。expand の診断の位置は文面にだけある
function Get-DiagShape($Diag, [string]$Tree) {
    $at = if ($null -ne $Diag.line) { '{0}:{1}' -f $Diag.file, $Diag.line }
          else { ([regex]::Matches([string]$Diag.message, ' at ([^\r\n]+?:\d+):\d+') | ForEach-Object { $_.Groups[1].Value }) -join ' < ' }
    $frames = @($Diag.frames | Where-Object { $_ } | ForEach-Object { '{0}:{1}' -f $_.fn, $_.line }) -join ' '
    return ('{0} {1} {2} {3}' -f $Diag.stage, $Diag.kind, ($at -replace '\\', '/'), $frames)
}

function Get-Record($R, [string]$Tree) {
    if ($R.TimedOut) { return $null }
    $out = (Read-GateText $R.OutPath) -replace "`r`n", "`n"
    # ⚠ Read-GateDiag は配列を 1 つの値として返す。パイプへ直接流すと、診断が 2 件以上のとき全部が 1 つの `$_` になる
    $diags = Read-GateDiag $R.DiagPath
    $shapes = @(foreach ($d in @($diags)) { if ($d) { Get-DiagShape $d $Tree } }) -join "`n"
    $text = "EXIT=$($R.Exit)`n--- STDOUT ---`n$out`n--- DIAG ---`n$shapes"
    foreach ($form in @($Tree, ($Tree -replace '\\', '/'), ($Tree -replace '\\', '\\'))) { $text = $text.Replace($form, '<root>') }
    return ConvertTo-GateAbStable $text
}

$changed = @{}
foreach ($line in [IO.File]::ReadAllLines((Join-Path $PSScriptRoot 'changed.txt'), [Text.Encoding]::UTF8)) {
    $t = $line.Trim()
    if (($t -eq '') -or $t.StartsWith('#')) { continue }
    $parts = $t -split '\s+', 2
    if ($parts.Count -ne 2) { Write-Host "changed.txt: write a reason after the file: $t" -ForegroundColor Red; exit 2 }
    $changed[$parts[0]] = $parts[1]
}

$control = $Base -eq $New
$a = Invoke-Side $Base ''
$b = Invoke-Side $New $(if ($control) { Join-Path $repo 'target\gate_results_negctl' } else { '' }) -Fresh:$control
$of = @{}; foreach ($r in $b) { $of[$r.Rel] = $r }
$same = 0; $bad = @(); $listed = 0
foreach ($r in $a) {
    $name = $r.Rel -replace '\\', '/'
    $other = $of[$r.Rel]
    $why = $changed[$name]
    if ($null -eq $other) {
        if ($why -and -not $control) { $listed++ } else { $bad += "$name  only in the base" }
        continue
    }
    $of.Remove($r.Rel)
    $ta = Get-Record $r $Base; $tb = Get-Record $other $New
    if (($null -eq $ta) -or ($null -eq $tb)) { $bad += "$name  timeout"; continue }
    if ($ta -ceq $tb) {
        if ($why -and -not $control) { $bad += "$name  listed in changed.txt, but the results are the same" } else { $same++ }
        continue
    }
    if ($why -and -not $control) { $listed++; continue }
    $bad += "$name  differs"
    if ($ShowDiff) {
        $bad += @(Compare-Object ($ta -split "`n") ($tb -split "`n") -CaseSensitive | Select-Object -First 12 | ForEach-Object { '    {0} {1}' -f $_.SideIndicator, $_.InputObject })
    }
}
$added = @($of.Keys | ForEach-Object { $_ -replace '\\', '/' } | Sort-Object)
$bad | ForEach-Object { Write-Host $_ -ForegroundColor Yellow }
if ($added.Count) { Write-Host ("only in the new gate/ ({0}): {1}" -f $added.Count, ($added -join ', ')) }
$total = $a.Count - $listed
$ok = ($bad.Count -eq 0)
Write-Host ('COMPARE-BASE: {0} / {1}   changed on purpose: {2}{3}' -f $same, $total, $listed, $(if ($control) { ' (negative control)' } else { '' })) -ForegroundColor $(if ($ok) { 'Green' } else { 'Yellow' })
if ($ok) { exit 0 } else { exit 1 }
