# gate_fresh_arc.ps1 — gate/ のコンパイル済みモジュール（.arc）を今の exe で作り直した状態で gate/ を走らせる（speed_plan.md 2-10）
#
#   ./scripts/gate_fresh_arc.ps1                 # 作り直す → gates_every_time と同じ判定 → 元の .arc に戻す
#   ./scripts/gate_fresh_arc.ps1 -Filter native_ # 名前で絞って作り直す（走らせるのは全部）
#
# なぜ要るか: コミットしてある gate/ の .arc は作ったときの exe の生成コードを埋め込んでいるので、ふだんのゲートは
# **今のネイティブ codegen を通らない**（`compare_native_ir` / `check_native_ir_abi` は IR だけを見る）。生成コードの意味を
# 変えたら、作り直した .arc で結果まで確かめる。
#
# 仕組み: git の管理下の gate/**/*.arc を、隣の .ar から `--compile` で作り直す（作れないものは FAIL）。走らせた後は、
# 作り直しで変わったファイル（.arc / .ars）を git の内容に戻す（-Keep で残す）。作業ツリーに gate/ の未コミットの .arc / .ars が
# あると戻せないので、先に止まる。
param(
    [string]$Exe = '',
    [string]$Filter = '',
    [switch]$Keep,
    [int]$TimeoutSec = 120
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\release\arrow.exe' }
$Exe = (Resolve-Path $Exe).Path

Push-Location $repo
try {
    $dirty = @(& git status --porcelain -- 'gate/**/*.arc' 'gate/**/*.ars' | Where-Object { $_ -notmatch '^\?\?' -and $_ -notmatch '^A ' })
    if ($dirty.Count -gt 0) { throw "gate/ has uncommitted .arc / .ars (commit or restore them first):`n$($dirty -join "`n")" }
    $arcs = @(& git ls-files 'gate/**/*.arc' 'gate/*.arc' | Where-Object { $Filter -eq '' -or $_ -match $Filter })
    $fail = @()
    $noDll = @()
    $sw = [Diagnostics.Stopwatch]::StartNew()
    foreach ($arc in $arcs) {
        $src = [System.IO.Path]::ChangeExtension($arc, '.ar')
        if (-not (Test-Path $src)) { continue }   # 元が .ar でない（外部言語の道具が作ったもの）
        # 古い .arc が DLL を持っていたか（作り直して DLL が消えていたら、コンパイルに失敗している）
        $hadDll = (Get-Item $arc).Length -gt 20000
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $Exe
        $psi.Arguments = "--compile `"$src`""
        $psi.WorkingDirectory = $repo
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $p = [Diagnostics.Process]::Start($psi)
        $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit($TimeoutSec * 1000)) {
            & taskkill /T /F /PID $p.Id | Out-Null
            Write-Host "ABNORMAL TERMINATION: --compile $src exceeded $TimeoutSec s (killed)" -ForegroundColor Red
            $fail += $src; continue
        }
        $p.WaitForExit()
        $text = $o.Result + $e.Result
        if ($p.ExitCode -ne 0) { $fail += $src; Write-Host "FAIL --compile $src`n$text" -ForegroundColor Red; continue }
        if ($hadDll -and $text -notmatch 'embedded') { $noDll += $src; Write-Host "NO DLL $src`n$text" -ForegroundColor Red }
    }
    Write-Host ("recompiled {0} module(s) in {1:N0}s; failed {2}, lost the DLL {3}" -f $arcs.Count, $sw.Elapsed.TotalSeconds, $fail.Count, $noDll.Count)
    & (Join-Path $PSScriptRoot 'gates_every_time.ps1') -SkipTestBuild
    $code = $LASTEXITCODE
} finally {
    if (-not $Keep) { & git checkout --quiet -- 'gate/**/*.arc' 'gate/**/*.ars' 'gate/*.arc' 'gate/*.ars' 2>$null }
    Pop-Location
}
if ($fail.Count -gt 0 -or $noDll.Count -gt 0 -or $code -ne 0) {
    Write-Host 'GATE-FRESH-ARC: FAILED' -ForegroundColor Red
    exit 1
}
Write-Host 'GATE-FRESH-ARC: OK' -ForegroundColor Green
