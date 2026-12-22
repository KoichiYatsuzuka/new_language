# check_time.ps1 — 型検査（構文解析・展開を含む）の時間を、2 つの exe で比べる（dependent_types_plan.md の 1-4）
#
#   ./scripts/check_time.ps1 -A <基準の exe> [-B <exe>] [-Copies 150] [-Reps 15] [-Block <塊の .ar>]
#
# scripts/check_time/block.ar の塊を -Copies 回並べた 1 つのプログラムを `AR_CHECK_ONLY=1`（実行しない）で走らせ、プロセスの時間を測る。
# 空のプログラムの時間を引いたものが、構文解析から型検査までの時間。順番は A・A（対照）・B を 1 回ずつ交互にし、最初の 1 周は捨てる。
#
# 出力: 中央値（ms）・A に対する比・A どうしの差（この回の揺らぎ）。最後の行は `CHECK-TIME: B/A = <比> (noise <対照の比>)`。
# ⚠ 判定はしない（数 % の差は、同じ回の対照の幅と比べて読む）。1 分ほどで終わる大きさにしてある。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param(
    [Parameter(Mandatory = $true)][string]$A,
    [string]$B = '',
    [int]$Copies = 150,
    [int]$Reps = 15,
    [string]$Block = '',
    [int]$TimeoutSec = 60
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $B) { $B = Join-Path $repo 'target\release\arrow.exe' }
if (-not $Block) { $Block = Join-Path $PSScriptRoot 'check_time\block.ar' }
$A = (Resolve-Path -LiteralPath $A).Path; $B = (Resolve-Path -LiteralPath $B).Path

$work = Join-Path $env:TEMP ('arrow_check_time_' + $PID)
$null = New-Item -ItemType Directory -Force -Path $work
$utf8 = New-Object Text.UTF8Encoding $false
$text = [IO.File]::ReadAllText($Block, [Text.Encoding]::UTF8)
$sb = New-Object Text.StringBuilder
for ($i = 0; $i -lt $Copies; $i++) { $null = $sb.Append($text.Replace('@N@', "$i")).Append("`n") }
$big = Join-Path $work 'big.ar'; $empty = Join-Path $work 'empty.ar'
[IO.File]::WriteAllText($big, $sb.ToString(), $utf8)
[IO.File]::WriteAllText($empty, "let x = 1`n", $utf8)
$lines = ($sb.ToString() -split "`n").Count

function Measure-Run([string]$Exe, [string]$File) {
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe; $psi.Arguments = '"' + $File + '"'; $psi.WorkingDirectory = $work
    $psi.UseShellExecute = $false; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $psi.EnvironmentVariables['AR_CHECK_ONLY'] = '1'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit($TimeoutSec * 1000)) {
        & taskkill /T /F /PID $p.Id *> $null
        throw "ABNORMAL TERMINATION: $Exe did not finish in $TimeoutSec s"
    }
    $ms = $sw.Elapsed.TotalMilliseconds
    # ⚠ 型検査のエラーで終わったものを速さとして数えない
    if ($p.ExitCode -ne 0) { throw "$Exe failed on $File (exit $($p.ExitCode)): $($o.Result) $($e.Result)" }
    return $ms
}
function Get-Median([double[]]$v) { $s = @($v | Sort-Object); return $s[[int][Math]::Floor($s.Count / 2)] }

try {
    $cols = @(@{ N = 'A'; E = $A }, @{ N = 'A(control)'; E = $A }, @{ N = 'B'; E = $B })
    $t = @{}; $base = @{}
    foreach ($c in $cols) { $t[$c.N] = @(); $base[$c.N] = @() }
    for ($r = 0; $r -le $Reps; $r++) {
        # 並びを回す（いつも同じ順だと、前の実行の影響が 1 つの列に寄る）
        for ($k = 0; $k -lt 3; $k++) {
            $c = $cols[($k + $r) % 3]
            $m = Measure-Run $c.E $big; $z = Measure-Run $c.E $empty
            if ($r -gt 0) { $t[$c.N] += $m; $base[$c.N] += $z }
        }
    }
    Write-Host "program: $Copies block(s), $lines lines, $Reps run(s)"
    $net = @{}
    foreach ($c in $cols) {
        $net[$c.N] = (Get-Median $t[$c.N]) - (Get-Median $base[$c.N])
        Write-Host ('{0,-11} check {1,8:N1} ms   (startup {2,5:N1} ms, min {3,8:N1}, max {4,8:N1})' -f $c.N, $net[$c.N], (Get-Median $base[$c.N]),
            ($t[$c.N] | Measure-Object -Minimum).Minimum, ($t[$c.N] | Measure-Object -Maximum).Maximum)
    }
    Write-Host ('CHECK-TIME: B/A = {0:N3} (noise {1:N3})' -f ($net['B'] / $net['A']), ($net['A(control)'] / $net['A']))
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
