# native_coverage.ps1 — 関数のうち機械語になったものの数と、ならなかった理由の内訳（full_compile_plan.md 5-1）
#
#   ./scripts/native_coverage.ps1                    # gate/ の全部の .ar（_error を除く）を target/release の exe で --compile する
#   ./scripts/native_coverage.ps1 -Root examples     # 例題で
#   ./scripts/native_coverage.ps1 -Exe <a.exe>       # ほかの exe で
#   ./scripts/native_coverage.ps1 -Top 60            # 内訳を 60 行まで出す（既定 40）
#
# 数え方: `--compile` は関数ごとの結果を `AR_NATIVE_REPORT=<file>` に 1 行ずつ書く（`ファイル \t 名前 \t native|interpreted|template|definition-native|definition-interpreted|toplevel-native|toplevel-interpreted|nested-native|nested-interpreted \t 理由`・
# `module_compiler::compile_native`）。数える関数は、最上位の `fn` / `gen` と、クラス・trait の本体を持つメソッド（抽象メソッドは数えない・
# パーサが作る `__init__` を含む）。テンプレートの定義は数えず（`template` の行）、具体化した宣言を数える。
# 定義の中の式（クラスの `const` / `static mut` の値・enum の値・装飾子・5-3）は `definition-*` の行、
# 定義でない最上位の文（変数の宣言は右辺・5-4）は `toplevel-*` の行、機械語になった関数の中で定義した関数（5-5）は `nested-*` の行で、
# どれも関数と別に数える（外の関数が VM で動くなら、中の関数は数えない）。
# 理由は `'..'` で囲んだ部分（名前・型）を `'…'` に伏せて種類にまとめる（構文は `` ` `` で囲む・`llvm_codegen::Elig`）。
#
# ⚠ `--compile` は `.arc` / `.ars` を元の .ar の隣に書くので、対象のフォルダを一時フォルダに写してから走らせる（gate/ を汚さない）。
# ⚠ コンパイルできないファイル（外部の資源が要る・静的なエラー）は `FAILED` に数え、関数は数えない。
# 結果の全部の行は target/native_coverage/<exe のハッシュ>/<Root>.tsv。最後の行は `NATIVE-COVERAGE: <機械語> / <関数> ...`。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること。
param(
    [string]$Exe = '',
    [string]$Root = 'gate',
    [int]$Jobs = 0,
    [int]$TimeoutSec = 180,
    [int]$Top = 40
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\release\arrow.exe' }
if (-not (Test-Path $Exe)) { Write-Host "NOT FOUND: $Exe" -ForegroundColor Red; exit 2 }
$Exe = (Resolve-Path $Exe).Path
if ($Jobs -le 0) { $Jobs = [Math]::Max(1, [Environment]::ProcessorCount / 2) }
$src = Join-Path $repo $Root
if (-not (Test-Path $src)) { Write-Host "NOT FOUND: $src" -ForegroundColor Red; exit 2 }

$hash = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash.Substring(0, 16).ToLower()
$outDir = Join-Path $repo "target\native_coverage\$hash"
New-Item -ItemType Directory -Force $outDir | Out-Null
$work = Join-Path ([IO.Path]::GetTempPath()) ("ar_native_coverage_" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$copy = Join-Path $work $Root
$reports = Join-Path $work '_reports'
New-Item -ItemType Directory -Force $reports | Out-Null
Copy-Item -Recurse $src $copy

$files = @(Get-ChildItem $copy -Recurse -Filter *.ar | Where-Object { $_.BaseName -notmatch '_errors?$' } | Sort-Object FullName)
Write-Host "native_coverage: $($files.Count) file(s) under $Root, $Jobs job(s), exe $hash"

$sw = [Diagnostics.Stopwatch]::StartNew()
$failed = @()
$queue = New-Object System.Collections.Queue
for ($i = 0; $i -lt $files.Count; $i++) { $queue.Enqueue([pscustomobject]@{ I = $i; File = $files[$i] }) }
$running = @()
while ($queue.Count -gt 0 -or $running.Count -gt 0) {
    while ($running.Count -lt $Jobs -and $queue.Count -gt 0) {
        $it = $queue.Dequeue()
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $Exe
        $psi.Arguments = "--compile `"$($it.File.FullName)`""
        $psi.WorkingDirectory = $repo   # ar_config.json（clang の場所）を引くため
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $psi.EnvironmentVariables['AR_NATIVE_REPORT'] = Join-Path $reports ('{0:D5}.tsv' -f $it.I)
        $p = [Diagnostics.Process]::Start($psi)
        $running += [pscustomobject]@{ It = $it; P = $p; Out = $p.StandardOutput.ReadToEndAsync(); Err = $p.StandardError.ReadToEndAsync(); Start = [DateTime]::UtcNow }
    }
    Start-Sleep -Milliseconds 50
    $still = @()
    foreach ($r in $running) {
        $rel = $r.It.File.FullName.Substring($work.Length + 1)
        if (-not $r.P.HasExited) {
            if (([DateTime]::UtcNow - $r.Start).TotalSeconds -gt $TimeoutSec) {
                & taskkill /T /F /PID $r.P.Id | Out-Null
                $failed += [pscustomobject]@{ Rel = $rel; Why = "timed out after $TimeoutSec s" }
                continue
            }
            $still += $r
            continue
        }
        $r.P.WaitForExit()
        if ($r.P.ExitCode -ne 0) {
            $first = (($r.Err.Result + $r.Out.Result) -split "`r?`n" | Where-Object { $_ -match '\S' } | Select-Object -First 1)
            $failed += [pscustomobject]@{ Rel = $rel; Why = "exit $($r.P.ExitCode): $first" }
        }
    }
    $running = $still
}
$elapsed = $sw.Elapsed.TotalSeconds

# 結果を集める
$rows = @()
foreach ($f in Get-ChildItem $reports -Filter *.tsv) {
    foreach ($line in [IO.File]::ReadAllLines($f.FullName, [Text.Encoding]::UTF8)) {
        $c = $line -split "`t", 4
        if ($c.Count -lt 3) { continue }
        $file = $c[0]
        if ($file.StartsWith($work)) { $file = $file.Substring($work.Length + 1) }
        $rows += [pscustomobject]@{ File = $file; Name = $c[1]; Kind = $c[2]; Why = $(if ($c.Count -ge 4) { $c[3] } else { '' }) }
    }
}
$tsv = Join-Path $outDir "$($Root -replace '[\\/]', '_').tsv"
[IO.File]::WriteAllLines($tsv, @($rows | ForEach-Object { "$($_.File)`t$($_.Name)`t$($_.Kind)`t$($_.Why)" }), (New-Object Text.UTF8Encoding $false))
Remove-Item -Recurse -Force $work

$native = @($rows | Where-Object Kind -eq 'native').Count
$interp = @($rows | Where-Object Kind -eq 'interpreted')
$templ = @($rows | Where-Object Kind -eq 'template').Count
$total = $native + $interp.Count
$defNative = @($rows | Where-Object Kind -eq 'definition-native').Count
$defInterp = @($rows | Where-Object Kind -eq 'definition-interpreted')
$topNative = @($rows | Where-Object Kind -eq 'toplevel-native').Count
$topInterp = @($rows | Where-Object Kind -eq 'toplevel-interpreted')
$nestNative = @($rows | Where-Object Kind -eq 'nested-native').Count
$nestInterp = @($rows | Where-Object Kind -eq 'nested-interpreted')

Write-Host ''
Write-Host ("{0,6}  {1}" -f 'count', "reason (names and types shown as '…')")
$groups = $interp | Group-Object { $_.Why -replace "'[^']*'", "'…'" } | Sort-Object @{ Expression = 'Count'; Descending = $true }, Name
foreach ($g in ($groups | Select-Object -First $Top)) {
    $ex = $g.Group[0]
    Write-Host ("{0,6}  {1}" -f $g.Count, $g.Name)
    Write-Host ("        e.g. {0}: {1} — {2}" -f $ex.File, $ex.Name, $ex.Why) -ForegroundColor DarkGray
}
if ($groups.Count -gt $Top) { Write-Host "  ... $($groups.Count - $Top) more kind(s) in $tsv" }
foreach ($part in @(@{ Label = 'value in a definition'; Rows = $defInterp }, @{ Label = 'top-level statement'; Rows = $topInterp }, @{ Label = 'nested function'; Rows = $nestInterp })) {
    foreach ($g in ($part.Rows | Group-Object { $_.Why -replace "'[^']*'", "'…'" } | Sort-Object @{ Expression = 'Count'; Descending = $true }, Name)) {
        Write-Host ("{0,6}  {1}: {2}" -f $g.Count, $part.Label, $g.Name)
        Write-Host ("        e.g. {0}: {1} — {2}" -f $g.Group[0].File, $g.Group[0].Name, $g.Group[0].Why) -ForegroundColor DarkGray
    }
}
foreach ($f in $failed) { Write-Host "FAILED  $($f.Rel)  $($f.Why)" -ForegroundColor Yellow }
Write-Host ''
Write-Host ("files: {0}, failed to compile: {1}, template definitions (not counted): {2}, {3:N0} s; rows: {4}" -f $files.Count, $failed.Count, $templ, $elapsed, $tsv)
Write-Host ("values in definitions: {0} / {1} are native" -f $defNative, ($defNative + $defInterp.Count))
Write-Host ("top-level statements: {0} / {1} are native" -f $topNative, ($topNative + $topInterp.Count))
Write-Host ("nested functions of native code: {0} / {1} are native" -f $nestNative, ($nestNative + $nestInterp.Count))
Write-Host ("NATIVE-COVERAGE: {0} / {1} functions are native, {2} interpreted ({3} kind(s) of reason)" -f $native, $total, $interp.Count, $groups.Count)
exit 0
