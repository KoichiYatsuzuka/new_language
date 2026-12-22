# dependent_types.ps1 — 制限付き依存型の受け入れ試験（dependent_types_plan.md の 1-3）
#
#   ./scripts/dependent_types.ps1              # 試験の全部を走らせ、「期待どおり n / 全 m」を出す
#   ./scripts/dependent_types.ps1 -Reasons     # 外れた理由も出す
#   ./scripts/dependent_types.ps1 -Exe <exe>   # 別の exe（既定は target\release\arrow.exe）
#
# 試験は dependent_types_examples.md の例の全部。まだ通らないファイルは scripts/dependent_types/ に置き、全部通ったファイルは
# gate/lang/dependent/ へ移す（移したものは「毎回」のゲートも見る）。このスクリプトは両方を数える。
#
# 数えるもの:
#   - `# expect: static <種類>` の行: その行でその種類のエラーが出れば「期待どおり」。
#   - `# OK` の行: その行でエラーも警告も出なければ「期待どおり」。
#   - 期待の無いファイル（正常系）: exit 0 で診断が無ければ 1 件「期待どおり」。
#   ⚠ 期待に無いエラーが 1 つでも出たファイルは、中の行を全部「外れ」にする（構文のエラーで止まると、`# OK` の行にはエラーが出ないので、
#     そのまま数えると通ったように見える）。
# 最後の行は `DEPENDENT-TYPES: <期待どおり> / <全部>`。全部が期待どおりなら exit 0、そうでなければ exit 1。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param([string]$Exe = '', [switch]$Reasons, [int]$Jobs = 0)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'gate_run.ps1')
. (Join-Path $PSScriptRoot 'gate_judge.ps1')
if (-not $Exe) { $Exe = Join-Path $repo 'target\release\arrow.exe' }

$files = @()
foreach ($d in @('scripts\dependent_types', 'gate\lang\dependent')) {
    $full = Join-Path $repo $d
    if (Test-Path -LiteralPath $full) {
        $files += @(Get-ChildItem -LiteralPath $full -Filter *.ar | Sort-Object Name | ForEach-Object { $_.FullName })
    }
}
if ($files.Count -eq 0) { Write-Host 'no test files' -ForegroundColor Red; exit 1 }
# ⚠ 木の指紋は scripts/ と gate/ の両方を見る必要があるので、毎回走らせる（12 件で 1 秒程度）
$res = Invoke-GateRun -Exe $Exe -Root (Join-Path $repo 'scripts') -Files $files -WorkDir file -TimeoutSec 30 -Jobs $Jobs -Fresh

$good = 0; $all = 0
foreach ($r in $res) {
    $exp = Read-GateExpectations $r.File
    $why = @($exp.Errors)
    $diags = Read-GateDiag $r.DiagPath
    $n = 0; $m = 0
    if ($exp.Items.Count -eq 0) {
        $m = 1
        if ($r.TimedOut) { $why += 'timed out' }
        elseif (($r.Exit -eq 0) -and ($null -ne $diags) -and ($diags.Count -eq 0)) { $n = 1 }
        else { foreach ($d in @($diags)) { if ($d) { $why += ('{0} {1} at line {2}: {3}' -f $d.stage, $d.kind, (Get-GateDiagLine $d $r.File), $d.message) } } }
    } else {
        $okLines = @()
        $lines = [IO.File]::ReadAllLines($r.File, [Text.Encoding]::UTF8)
        for ($k = 0; $k -lt $lines.Count; $k++) { if ($lines[$k] -match '\S.*#\s*OK\b') { $okLines += ($k + 1) } }
        $m = $exp.Items.Count + $okLines.Count
        $left = New-Object System.Collections.Generic.List[object]
        foreach ($d in @($diags)) { if ($d) { $left.Add([pscustomobject]@{ D = $d; Line = (Get-GateDiagLine $d $r.File) }) } }
        foreach ($x in $exp.Items) {
            $hit = $left | Where-Object { $_.D.stage -eq $x.Stage -and "$($_.D.kind)" -eq "$($x.Kind)" -and $_.Line -eq $x.Line } | Select-Object -First 1
            if ($hit) { $n++; $null = $left.Remove($hit) }
            else { $why += ('missing: {0} {1} at line {2}' -f $x.Stage, $x.Kind, $x.Line) }
        }
        # 期待した行に別の種類が出たもの・`# OK` の行に出たものは、その行だけの外れ。ほかの行のエラーはファイルごと外す
        $marked = @($okLines) + @($exp.Items | ForEach-Object { $_.Line })
        $bad = @($okLines | Where-Object { $l = $_; @($left | Where-Object { $_.Line -eq $l }).Count -gt 0 })
        $n += $okLines.Count - $bad.Count
        foreach ($c in $left) {
            $why += ('unexpected: {0} {1} at line {2}: {3}' -f $c.D.stage, $c.D.kind, $c.Line, $c.D.message)
            if (($c.D.stage -ne 'static') -or ($marked -notcontains $c.Line)) { $n = 0 }
        }
        if ($r.TimedOut -or ($null -eq $diags) -or ($r.Exit -eq 0)) { $n = 0; $why += "exit '$($r.Exit)'" }
    }
    $good += $n; $all += $m
    $color = if ($n -eq $m) { 'Green' } else { 'Yellow' }
    Write-Host ('{0,3} / {1,-3} {2}' -f $n, $m, $r.File.Substring($repo.Length + 1)) -ForegroundColor $color
    if ($Reasons) { foreach ($w in $why) { Write-Host "          $w" } }
}
$color = if ($good -eq $all) { 'Green' } else { 'Yellow' }
Write-Host ('DEPENDENT-TYPES: {0} / {1}' -f $good, $all) -ForegroundColor $color
if ($good -eq $all) { exit 0 } else { exit 1 }
