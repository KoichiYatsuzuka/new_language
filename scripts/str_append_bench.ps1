# str_append_bench.ps1 - string appends by final length, and the memory of joined strings (speed_plan.md 2-32).
#
#   ./scripts/str_append_bench.ps1                                        # target/release/arrow.exe and CPython
#   ./scripts/str_append_bench.ps1 -Exes base=<a.exe>,cur=<b.exe>         # several exes in turn
#   ./scripts/str_append_bench.ps1 -Exes base=<a.exe>,cur=<b.exe> -Memory # peak working set instead of the time
#
# Why: str_accumulate_loop of ops.ar stops at 100 characters, which hid a cost proportional to the length (compiled code
# took 15 us per append at 100,000 characters). Rows: char / number / plain are s += "x" / s += str(i) / s = s + "x",
# `aliased` keeps the older value in another variable, `once` appends a single time. The number is the final length.
#
# The exes compile the modules themselves, all runs alternate, and round 0 is discarded. Results must agree (CHECK).
# Take a control in the same session (-Exes a=x.exe,b=x.exe): the noise differs from session to session (vm-pitfalls 1).
param(
    [string[]]$Exes = @(),
    [int]$Reps = 5,
    [switch]$Memory
)
$repo = Split-Path -Parent $PSScriptRoot
if ($Exes.Count -eq 0) { $Exes = @("cur=$(Join-Path $repo 'target\release\arrow.exe')") }
$labeledExes = @(foreach ($item in $Exes) {
    $label, $path = $item -split '=', 2
    if (-not $path -or -not (Test-Path $path)) { throw "-Exes takes label=path of an existing exe: $item" }
    "$label=$((Resolve-Path $path).Path)"
})
$runner = Join-Path $PSScriptRoot 'str_append\run.py'
if ($Memory) {
    & python -I $runner memory @labeledExes
} else {
    & python -I $runner time $Reps @labeledExes
}
exit $LASTEXITCODE
