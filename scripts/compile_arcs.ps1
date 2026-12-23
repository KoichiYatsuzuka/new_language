# compile_arcs.ps1 — コンパイル済みモジュール（.arc）を、一覧（gate/arc_modules.txt・examples/arc_modules.txt）の .ar から作る
#
#   ./scripts/compile_arcs.ps1                     # gate/ と examples/ の古い・無い .arc を、target/release の exe で作る
#   ./scripts/compile_arcs.ps1 -Set gate           # gate/ だけ（gates_every_time が前段で呼ぶ）
#   ./scripts/compile_arcs.ps1 -Force              # 全部作り直す
#   ./scripts/compile_arcs.ps1 -Exe <a.exe>        # ほかの exe で作る（A/B の基準など）
#   ./scripts/compile_arcs.ps1 -Filter native_     # パスの一部で絞る
#
# なぜ要るか（object_memory_plan.md 2-1 の後・利用者の決定 2026-12-04）: .arc は作った exe の生成コードとレイアウトの版を
# 埋め込むので、レイアウトを変えるたびに全部作り直すことになり、git で追跡するとバイナリの差分がたまる。⇒ .arc は追跡せず
# （.gitignore）、使う前にこのスクリプトで今の exe から作る。
#
# 作り直す条件: .arc が無い・.ar より古い・exe より古い（exe を作り直したら生成コードが変わりうる）・-Force。
# ⚠ 一覧の `optional` は作れなくても失敗にしない（警告だけ）: `examples/practical_examples/` のように外部の資源（DxLib.h）が
#   要り、どのゲートも成功を見ないもの。
# ⚠ 一覧の `native` は機械語を埋め込めること: 埋め込めなかったら失敗にする（clang が無いと --compile は「skipped」と
#   出すだけで、機械語なしの .arc を exit 0 で書く。そのまま走らせると生成コードを通らずにゲートが緑になる）。
# ⚠ 元の .ar が無い .arc（gate/ffi/newer_arc・older_arc と examples の同じもの・わざと版の違う .arc）は一覧に入れず、
#   git で追跡する（作り直すとエラーにならなくなる）。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること。
param(
    [ValidateSet('all', 'gate', 'examples')][string]$Set = 'all',
    [string]$Exe = '',
    [switch]$Force,
    [string]$Filter = '',
    [int]$Jobs = 0,
    [int]$TimeoutSec = 180
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\release\arrow.exe' }
if (-not (Test-Path $Exe)) { Write-Host "NOT FOUND: $Exe" -ForegroundColor Red; exit 2 }
$Exe = (Resolve-Path $Exe).Path
if ($Jobs -le 0) { $Jobs = [Math]::Max(1, [Environment]::ProcessorCount / 2) }
$exeTime = (Get-Item $Exe).LastWriteTimeUtc

# 一覧を読む: (モード, .ar の絶対パス)
$sets = if ($Set -eq 'all') { @('gate', 'examples') } else { @($Set) }
$items = @()
foreach ($s in $sets) {
    $list = Join-Path $repo "$s\arc_modules.txt"
    if (-not (Test-Path $list)) { Write-Host "NOT FOUND: $list" -ForegroundColor Red; exit 2 }
    foreach ($line in [IO.File]::ReadAllLines($list, [Text.Encoding]::UTF8)) {
        $t = $line.Trim()
        if ($t -eq '' -or $t.StartsWith('#')) { continue }
        $parts = $t -split '\s+', 2
        if ($parts.Count -ne 2 -or $parts[0] -notin 'native', 'source', 'optional') { throw "bad line in ${list}: $line" }
        if ($Filter -ne '' -and $parts[1] -notmatch $Filter) { continue }
        $src = Join-Path $repo ($parts[1] -replace '/', '\')
        if (-not (Test-Path $src)) { throw "${list}: no such source: $($parts[1])" }
        $items += [pscustomobject]@{ Mode = $parts[0]; Src = $src; Rel = $parts[1]; Arc = [IO.Path]::ChangeExtension($src, '.arc') }
    }
}

# 作り直すものを選ぶ
$todo = @($items | Where-Object {
    if ($Force -or -not (Test-Path $_.Arc)) { return $true }
    $arcTime = (Get-Item $_.Arc).LastWriteTimeUtc
    return ($arcTime -lt (Get-Item $_.Src).LastWriteTimeUtc) -or ($arcTime -lt $exeTime)
})

# .arc の version（0 は機械語なし）
function Get-ArcVersion([string]$Path) {
    $b = [IO.File]::ReadAllBytes($Path)
    if ($b.Length -lt 8) { return -1 }
    return [BitConverter]::ToUInt32($b, 4)
}

$sw = [Diagnostics.Stopwatch]::StartNew()
$fail = @()
$warn = @()
$queue = New-Object System.Collections.Queue
$todo | ForEach-Object { $queue.Enqueue($_) }
$running = @()
# .arc の版（arc_format::OBJECT_LAYOUT）を上げた後は、import 先の古い .arc を読めずに失敗しうる。ほかが済んでからもう 1 度だけ作る
$later = @()
$retried = $false
while ($queue.Count -gt 0 -or $running.Count -gt 0 -or $later.Count -gt 0) {
    if ($queue.Count -eq 0 -and $running.Count -eq 0) {
        $later | ForEach-Object { $queue.Enqueue($_) }
        $later = @()
        $retried = $true
    }
    while ($running.Count -lt $Jobs -and $queue.Count -gt 0) {
        $it = $queue.Dequeue()
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $Exe
        $psi.Arguments = "--compile `"$($it.Src)`""
        $psi.WorkingDirectory = $repo   # ar_config.json（clang の場所）を引くため
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $p = [Diagnostics.Process]::Start($psi)
        $running += [pscustomobject]@{ It = $it; P = $p; Out = $p.StandardOutput.ReadToEndAsync(); Err = $p.StandardError.ReadToEndAsync(); Start = [DateTime]::UtcNow }
    }
    Start-Sleep -Milliseconds 50
    $still = @()
    foreach ($r in $running) {
        if (-not $r.P.HasExited) {
            if (([DateTime]::UtcNow - $r.Start).TotalSeconds -gt $TimeoutSec) {
                & taskkill /T /F /PID $r.P.Id | Out-Null
                Write-Host "ABNORMAL TERMINATION: --compile $($r.It.Rel) exceeded $TimeoutSec s (killed)" -ForegroundColor Red
                $fail += $r.It.Rel
                continue
            }
            $still += $r
            continue
        }
        $r.P.WaitForExit()
        $text = $r.Out.Result + $r.Err.Result
        if ($r.P.ExitCode -ne 0 -and -not $retried -and $text -match 'its native code uses object layout') {
            $later += $r.It
        } elseif ($r.P.ExitCode -ne 0 -and $r.It.Mode -eq 'optional') {
            $warn += $r.It.Rel
            Write-Host "SKIPPED (optional) --compile $($r.It.Rel)`n$text" -ForegroundColor Yellow
        } elseif ($r.P.ExitCode -ne 0) {
            $fail += $r.It.Rel
            Write-Host "FAIL --compile $($r.It.Rel)`n$text" -ForegroundColor Red
        } elseif ($r.It.Mode -eq 'native' -and (Get-ArcVersion $r.It.Arc) -eq 0) {
            $fail += $r.It.Rel
            Write-Host "NO NATIVE CODE --compile $($r.It.Rel) (is clang on PATH?)`n$text" -ForegroundColor Red
        }
    }
    $running = $still
}

Write-Host ("COMPILE-ARCS: {0} rebuilt, {1} up to date, {2} failed, {3} optional skipped ({4:N0}s, exe {5})" -f `
    ($todo.Count - $fail.Count - $warn.Count), ($items.Count - $todo.Count), $fail.Count, $warn.Count, $sw.Elapsed.TotalSeconds, $Exe)
if ($fail.Count -gt 0) { exit 1 }
exit 0
