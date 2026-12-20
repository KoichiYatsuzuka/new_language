# compare_native_ir.ps1 — 2 つの exe が gate/ の全部のコンパイル済みモジュールに同じ LLVM IR を生成するか（object_memory_plan.md 3-9）
#
#   ./scripts/compare_native_ir.ps1 -A <base.exe>               # A と target/release の exe を比べる
#   ./scripts/compare_native_ir.ps1 -A <a.exe> -B <b.exe>
#   ./scripts/compare_native_ir.ps1 -A <a.exe> -BEnv AR_OWNED_ADDR_TEST=1   # B だけ環境変数を足す（試験用のフラグの IR を見る）
#   ./scripts/compare_native_ir.ps1 -A <a.exe> -Filter blk_     # パスの一部で絞る
#
# 一覧（gate/arc_modules.txt と examples/arc_modules.txt）の `native` のモジュールを、それぞれの exe で `--compile` して生成 IR を
# 保存し（`AR_DUMP_LL`）、行ごとに比べる。`dump_native_ir.ps1`（代表 6 モジュール）の、全部のモジュールの版。
# - コールバックの表の型の行（`; ArCallbacks: N fields` と `%ArCallbacks = type {..}`）と実行時の表の型の行（`%ArRuntime = type {..}`・
#   object_memory_plan.md 3-24 の ⅹⅳ で足した）は比べない: 表にエントリを足すと全部のモジュールで変わるが、エントリの番号で引くので生成コードには
#   関係しない。
# - 生成 IR を書いたら clang は呼ばない（`AR_DUMP_LL_ONLY=1`）。⚠ このフラグを知らない古い exe は clang まで走る（遅いだけ）。
# - `--compile` は .arc / .ars を書き換えるので、始める前に退避し、終わったら（失敗しても）戻す。
# - exe ごとの IR は exe のハッシュ（と -BEnv）で target/ir_dump/ に保存し、同じ exe なら作り直さない（-Fresh で作り直す）。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること。
param(
    [Parameter(Mandatory = $true)][string]$A,
    [string]$B = '',
    [string]$BEnv = '',
    [string]$Filter = '',
    [int]$Jobs = 0,
    [switch]$Fresh,
    [int]$TimeoutSec = 180
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($B -eq '') { $B = Join-Path $repo 'target\release\arrow.exe' }
foreach ($e in @($A, $B)) { if (-not (Test-Path $e)) { Write-Host "NOT FOUND: $e" -ForegroundColor Red; exit 2 } }
$A = (Resolve-Path $A).Path
$B = (Resolve-Path $B).Path
if ($Jobs -le 0) { $Jobs = [Math]::Max(1, [Environment]::ProcessorCount / 2) }

# 一覧の native のモジュール
$items = @()
foreach ($s in @('gate', 'examples')) {
    $list = Join-Path $repo "$s\arc_modules.txt"
    foreach ($line in [IO.File]::ReadAllLines($list, [Text.Encoding]::UTF8)) {
        $t = $line.Trim()
        if ($t -eq '' -or $t.StartsWith('#')) { continue }
        $parts = $t -split '\s+', 2
        if ($parts[0] -ne 'native') { continue }
        if ($Filter -ne '' -and $parts[1] -notmatch $Filter) { continue }
        $src = Join-Path $repo ($parts[1] -replace '/', '\')
        $items += [pscustomobject]@{ Src = $src; Rel = $parts[1]; Key = ($parts[1] -replace '[\\/.]', '_') }
    }
}
Write-Host "modules: $($items.Count)"

# .arc / .ars を退避する
$backup = Join-Path $env:TEMP ("ar_ir_cmp_backup_" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $backup | Out-Null
$saved = @()
# 無かったもの（終わったら消す: 機械語なしの .arc が残ると、compile_arcs が新しいと見て作り直さない）
$absent = @()
foreach ($it in $items) {
    foreach ($ext in @('.arc', '.ars')) {
        $f = [IO.Path]::ChangeExtension($it.Src, $ext)
        if (Test-Path $f) {
            $dst = Join-Path $backup ($it.Key + $ext)
            Copy-Item $f $dst -Force
            $saved += , @($f, $dst)
        } else {
            $absent += $f
        }
    }
}

# exe ごとに全部のモジュールの IR を保存する。保存先を返す
function Invoke-Dump([string]$Exe, [string]$ExtraEnv) {
    $hash = (Get-FileHash $Exe -Algorithm SHA256).Hash.Substring(0, 16)
    $tag = if ($ExtraEnv -ne '') { $hash + '_' + ($ExtraEnv -replace '[^A-Za-z0-9]', '_') } else { $hash }
    $dir = Join-Path $repo "target\ir_dump\$tag"
    $done = Join-Path $dir '.done'
    $want = ($items | ForEach-Object { $_.Key }) -join "`n"
    if (-not $Fresh -and (Test-Path $done) -and ([IO.File]::ReadAllText($done) -eq $want)) {
        Write-Host "reuse: $dir"
        return $dir
    }
    if (Test-Path $dir) { Remove-Item $dir -Recurse -Force }
    New-Item -ItemType Directory -Force $dir | Out-Null
    $queue = New-Object System.Collections.Queue
    $items | ForEach-Object { $queue.Enqueue($_) }
    $running = @()
    $bad = @()
    while ($queue.Count -gt 0 -or $running.Count -gt 0) {
        while ($running.Count -lt $Jobs -and $queue.Count -gt 0) {
            $it = $queue.Dequeue()
            $psi = New-Object System.Diagnostics.ProcessStartInfo
            $psi.FileName = $Exe
            $psi.Arguments = "--compile `"$($it.Src)`""
            $psi.WorkingDirectory = $repo
            $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
            $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
            $psi.EnvironmentVariables['AR_DUMP_LL'] = (Join-Path $dir ($it.Key + '.ll'))
            $psi.EnvironmentVariables['AR_DUMP_LL_ONLY'] = '1'
            if ($ExtraEnv -ne '') {
                $kv = $ExtraEnv -split '=', 2
                $psi.EnvironmentVariables[$kv[0]] = $kv[1]
            }
            $p = [Diagnostics.Process]::Start($psi)
            $running += [pscustomobject]@{ It = $it; P = $p; Out = $p.StandardOutput.ReadToEndAsync(); Err = $p.StandardError.ReadToEndAsync(); Start = [DateTime]::UtcNow }
        }
        Start-Sleep -Milliseconds 50
        $still = @()
        foreach ($r in $running) {
            if (-not $r.P.HasExited) {
                if (([DateTime]::UtcNow - $r.Start).TotalSeconds -gt $TimeoutSec) {
                    & taskkill /T /F /PID $r.P.Id | Out-Null
                    $bad += $r.It.Rel
                    continue
                }
                $still += $r
                continue
            }
            $r.P.WaitForExit()
            if (-not (Test-Path (Join-Path $dir ($r.It.Key + '.ll')))) {
                $bad += $r.It.Rel
                Write-Host "NO IR: $($r.It.Rel)`n$($r.Out.Result)$($r.Err.Result)" -ForegroundColor Red
            }
        }
        $running = $still
    }
    if ($bad.Count -gt 0) { throw "no IR for $($bad.Count) module(s) with $Exe" }
    [IO.File]::WriteAllText($done, $want)
    return $dir
}

# 表の型の行を除いた行
function Get-IrLines([string]$Path) {
    return @([IO.File]::ReadAllLines($Path) | Where-Object { $_ -notmatch '^; ArCallbacks: \d+ fields' -and $_ -notmatch '^%ArCallbacks = type ' -and $_ -notmatch '^%ArRuntime = type ' })
}

$diffs = @()
try {
    $dirA = Invoke-Dump $A ''
    $dirB = Invoke-Dump $B $BEnv
    foreach ($it in $items) {
        $la = Get-IrLines (Join-Path $dirA ($it.Key + '.ll'))
        $lb = Get-IrLines (Join-Path $dirB ($it.Key + '.ll'))
        $same = $la.Count -eq $lb.Count
        if ($same) {
            for ($i = 0; $i -lt $la.Count; $i++) { if ($la[$i] -cne $lb[$i]) { $same = $false; break } }
        }
        if (-not $same) {
            $diffs += $it.Rel
            Write-Host ("DIFF {0} ({1} -> {2} lines)" -f $it.Rel, $la.Count, $lb.Count) -ForegroundColor Yellow
        }
    }
}
finally {
    foreach ($p in $saved) { Copy-Item $p[1] $p[0] -Force; (Get-Item $p[0]).LastWriteTimeUtc = (Get-Item $p[1]).LastWriteTimeUtc }
    foreach ($f in $absent) { if (Test-Path $f) { Remove-Item $f -Force } }
    Remove-Item $backup -Recurse -Force
}
Write-Host ("A: {0}`nB: {1}{2}`nIR dumps: {3} | {4}" -f $A, $B, $(if ($BEnv -ne '') { " ($BEnv)" } else { '' }), $dirA, $dirB)
if ($diffs.Count -gt 0) {
    Write-Host "NATIVE-IR: $($diffs.Count) of $($items.Count) module(s) differ" -ForegroundColor Red
    exit 1
}
Write-Host "NATIVE-IR: SAME ($($items.Count) modules)" -ForegroundColor Green
exit 0
