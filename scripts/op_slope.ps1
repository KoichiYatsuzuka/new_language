# op_slope.ps1 - unit cost of one light VM instruction, in ns and cycles (call_speed_plan.md 4-1).
#
# A `while` loop holds k copies (k = 0, 4, 16, 32) of one statement (`x` / `y = x` / `acc += 1.0` / `y = i + 1`, two VM
# instructions each, or the four mixed); the slope of the time per iteration over k is the cost of one statement.
# The exes run alternately and each cell is the median of -Reps runs. -Python adds CPython running the same statements.
# Cycles: ns x the clock measured first by scripts/op_slope/ghz.rs (a chain of dependent adds; built once into
# target/op_slope). No CPU counters: this machine has no admin rights and no WSL (4-1).
#
#   ./scripts/op_slope.ps1                                   # target/release/arrow.exe
#   ./scripts/op_slope.ps1 -Exes "a=base.exe","b=cur.exe" -Python -Reps 7
#
# Take a negative control (the same exe twice under two names): the slope moves by ~0.3 ns between runs.
param(
    [string[]]$Exes = @('cur=target\release\arrow.exe'),
    [int]$Reps = 5,
    [switch]$Python,
    [double]$Ghz = 0
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $PSScriptRoot 'op_slope'
$outDir = Join-Path $root 'target\op_slope'
New-Item -ItemType Directory -Force $outDir | Out-Null

if ($Ghz -le 0) {
    $ghzExe = Join-Path $outDir 'ghz.exe'
    $ghzSrc = Join-Path $dir 'ghz.rs'
    if (-not (Test-Path $ghzExe) -or (Get-Item $ghzSrc).LastWriteTime -gt (Get-Item $ghzExe).LastWriteTime) {
        & rustc -O $ghzSrc -o $ghzExe
        if ($LASTEXITCODE -ne 0) { throw 'rustc ghz.rs failed' }
    }
    $vals = & $ghzExe | ForEach-Object { if ($_ -match 'GHz ~ ([\d.]+)') { [double]$Matches[1] } }
    $Ghz = ($vals | Sort-Object)[[int][math]::Floor($vals.Count / 2)]
    "clock: $Ghz GHz (median of $($vals.Count))"
}

$args2 = @()
foreach ($e in $Exes) {
    $name, $exe = $e.Split('=', 2)
    if (-not [System.IO.Path]::IsPathRooted($exe)) { $exe = Join-Path $root $exe }
    if (-not (Test-Path $exe)) { throw "not found: $exe" }
    $args2 += "$name=$exe"
}
if ($Python) { $args2 += 'python' }
& python (Join-Path $dir 'slope.py') $Ghz $Reps (Join-Path $outDir 'work') @args2
if ($LASTEXITCODE -ne 0) { throw 'slope.py failed' }
