# gate_fresh_arc.ps1 — gate/ のコンパイル済みモジュール（.arc）を今の exe で全部作り直してから gate/ を走らせる（speed_plan.md 2-10）
#
#   ./scripts/gate_fresh_arc.ps1                 # 全部作り直す → gates_every_time と同じ判定
#   ./scripts/gate_fresh_arc.ps1 -Filter native_ # 名前で絞って作り直す（走らせるのは全部）
#   ./scripts/gate_fresh_arc.ps1 -Exe <a.exe>    # ほかの exe で作り直す（走らせるのは今までどおり target/release の exe）
#
# なぜ要るか: .arc は作ったときの exe の生成コードを埋め込む。ネイティブ codegen の意味を変えたら、作り直した .arc で
# 結果まで確かめる（`compare_native_ir` / `check_native_ir_abi` は IR だけを見る）。
#
# ⚠ object_memory_plan.md 2-1 の後（利用者の決定 2026-12-04）、.arc は git で追跡しない（.gitignore）。作り直しは
#   compile_arcs.ps1（一覧は gate/arc_modules.txt）。ふだんの gates_every_time も古い・無い .arc を作るので、これは
#   「exe より新しい .arc も含めて全部作り直す」ときに使う。以前の -Keep（作り直したものを残す）は既定になった
#   （戻す先の git の内容が無い）。
param(
    [string]$Exe = '',
    [string]$Filter = '',
    [int]$TimeoutSec = 120
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\release\arrow.exe' }
$Exe = (Resolve-Path $Exe).Path

& (Join-Path $PSScriptRoot 'compile_arcs.ps1') -Set gate -Exe $Exe -Force -Filter $Filter -TimeoutSec $TimeoutSec
if ($LASTEXITCODE -ne 0) { Write-Host 'GATE-FRESH-ARC: FAILED (compile_arcs)' -ForegroundColor Red; exit 1 }
& (Join-Path $PSScriptRoot 'gates_every_time.ps1') -SkipTestBuild -SkipArcs
$code = $LASTEXITCODE
if ($code -eq 0) { Write-Host 'GATE-FRESH-ARC: OK' -ForegroundColor Green } else { Write-Host 'GATE-FRESH-ARC: FAILED' -ForegroundColor Red }
exit $code
