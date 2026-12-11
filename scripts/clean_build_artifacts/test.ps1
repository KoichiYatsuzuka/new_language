# clean_build_artifacts/test.ps1 — clean_build_artifacts.ps1 を偽のリポジトリの木で確かめる
#
#   ./scripts/clean_build_artifacts/test.ps1     # 全部通れば最後の行が CLEAN-BUILD-ARTIFACTS-TEST: OK（exit 0）
#
# 一時ディレクトリに target/ と crates/arrow-frontend/target/ の形を作り、日時を 30 日前（古い）・20 日前（古いが組で新しい）・
# 今（新しい）に設定してから本体を -RepoRoot で走らせ、残るもの・消えるものを照らす。本物の target/ には触れない。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること。
$ErrorActionPreference = 'Stop'
$cleaner = Join-Path (Split-Path -Parent $PSScriptRoot) 'clean_build_artifacts.ps1'
$failures = New-Object System.Collections.Generic.List[string]

# 偽の木を作る。全部を 30 日前にしてから、$NewFiles を今に、$MidFiles を 20 日前にする。
#   $Root : [string] 根（空のディレクトリ）
# 戻り値: なし（ファイルを作る）
function New-FakeTree([string]$Root) {
    $files = @(
        'Cargo.lock',
        'target/CACHEDIR.TAG',
        'target/debug/incremental/arrow-old1/s-a/q.bin',
        'target/debug/incremental/arrow-live/s-old/q.bin',
        'target/debug/incremental/arrow-live/s-new/q.bin',
        'target/debug/deps/libfoo-0000000000000001.rlib',
        'target/debug/deps/libfoo-0000000000000002.rlib',
        'target/debug/deps/libbar-0000000000000003.rlib',
        'target/debug/deps/libbaz-0000000000000004.rlib',
        'target/debug/deps/arrow.exe',
        'crates/arrow-frontend/target/debug/deps/libq-0000000000000005.rlib',
        'crates/arrow-frontend/target/debug/deps/libq-0000000000000006.rlib',
        'crates/arrow-frontend/target/debug/incremental/fe-old/s-a/q.bin',
        'target/gate_results/aaaa000000000000/k/out.txt',
        'target/gate_results/bbbb000000000000/k/out.txt',
        'target/gate_results_rootA/cccc000000000000/k/out.txt',
        'target/ir_dump/DDDD000000000000/m.ll',
        'target/aligned/CACHEDIR.TAG',
        'target/aligned/release/arrow.exe',
        'target/nodefault/CACHEDIR.TAG',
        'target/nodefault/debug/libx.rlib',
        'target/notcargo/data.txt',
        'target/release/CACHEDIR.TAG',
        'target/release/arrow.exe'
    )
    foreach ($relative in $files) {
        $path = Join-Path $Root $relative
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path) | Out-Null
        Set-Content -LiteralPath $path -Value 'x' -Encoding ascii
    }
    $old_time = (Get-Date).AddDays(-30)
    # 深いものから: ファイルの日時を変えても親のディレクトリの日時は変わらない
    Get-ChildItem -LiteralPath $Root -Recurse -Force | Sort-Object { $_.FullName.Length } -Descending |
        ForEach-Object { $_.LastWriteTime = $old_time }
    foreach ($relative in @('target/debug/incremental/arrow-live/s-new/q.bin', 'target/debug/deps/libbar-0000000000000003.rlib',
                            'crates/arrow-frontend/target/debug/deps/libq-0000000000000006.rlib',
                            'target/gate_results/bbbb000000000000/k/out.txt', 'target/nodefault/debug/libx.rlib')) {
        (Get-Item -LiteralPath (Join-Path $Root $relative)).LastWriteTime = Get-Date
    }
    (Get-Item -LiteralPath (Join-Path $Root 'target/debug/deps/libfoo-0000000000000002.rlib')).LastWriteTime = (Get-Date).AddDays(-20)
}

# 期待を照らし、違えば $failures に足す。
#   $Root : [string] 根
#   $Case : [string] 表示用の名前
#   $Gone : [string[]] 消えているべきもの
#   $Kept : [string[]] 残っているべきもの
function Assert-Tree([string]$Root, [string]$Case, [string[]]$Gone, [string[]]$Kept) {
    foreach ($relative in $Gone) { if (Test-Path -LiteralPath (Join-Path $Root $relative)) { $failures.Add("$Case : should be deleted: $relative") } }
    foreach ($relative in $Kept) { if (-not (Test-Path -LiteralPath (Join-Path $Root $relative))) { $failures.Add("$Case : should be kept: $relative") } }
}

$expected_gone = @(
    'target/debug/incremental/arrow-old1',                          # 単位の中が全部古い
    'target/debug/deps/libfoo-0000000000000001.rlib',               # 古く、同じ組にもっと新しいものがある
    'crates/arrow-frontend/target/debug/deps/libq-0000000000000005.rlib',
    'crates/arrow-frontend/target/debug/incremental/fe-old',
    'target/gate_results/aaaa000000000000',
    'target/gate_results_rootA/cccc000000000000',
    'target/ir_dump/DDDD000000000000',
    'target/aligned'                                                # CACHEDIR.TAG を持つ実験用のビルドで全部古い
)
$expected_kept = @(
    'Cargo.lock',
    'target/debug/incremental/arrow-live/s-old/q.bin',              # 単位の中に新しいものがある
    'target/debug/deps/libfoo-0000000000000002.rlib',               # 古いが組でいちばん新しい
    'target/debug/deps/libbar-0000000000000003.rlib',               # 新しい
    'target/debug/deps/libbaz-0000000000000004.rlib',               # 古いが組に 1 つだけ
    'target/debug/deps/arrow.exe',                                  # ハッシュの無い名前
    'crates/arrow-frontend/target/debug/deps/libq-0000000000000006.rlib',
    'target/gate_results/bbbb000000000000/k/out.txt',               # ディレクトリは古いが中に新しいファイル
    'target/gate_results', 'target/gate_results_rootA', 'target/ir_dump',
    'target/nodefault/CACHEDIR.TAG',                                # 中に新しいファイル
    'target/notcargo/data.txt',                                     # CACHEDIR.TAG が無い
    'target/release/arrow.exe'                                      # release は対象外
)

$work_root = Join-Path ([IO.Path]::GetTempPath()) ("ar_clean_test_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
try {
    # 1. -DryRun は何も消さない
    $case_root = Join-Path $work_root 'dry'
    New-FakeTree $case_root
    $output = & powershell -NoProfile -ExecutionPolicy Bypass -File $cleaner -RepoRoot $case_root -DryRun -IgnoreRunningBuilds
    if ($LASTEXITCODE -ne 0) { $failures.Add("dry-run: exit $LASTEXITCODE") }
    Assert-Tree $case_root 'dry-run' @() ($expected_gone + $expected_kept)
    if (-not ($output -match 'CLEAN-BUILD-ARTIFACTS: 8 entries')) { $failures.Add("dry-run: expected 8 entries, got: $($output[-1])") }

    # 2. 本番: 古いものだけ消える
    $case_root = Join-Path $work_root 'apply'
    New-FakeTree $case_root
    & powershell -NoProfile -ExecutionPolicy Bypass -File $cleaner -RepoRoot $case_root -IgnoreRunningBuilds | Out-Null
    if ($LASTEXITCODE -ne 0) { $failures.Add("apply: exit $LASTEXITCODE") }
    Assert-Tree $case_root 'apply' $expected_gone $expected_kept

    # 3. 2 回目は消すものが無い
    $output = & powershell -NoProfile -ExecutionPolicy Bypass -File $cleaner -RepoRoot $case_root -IgnoreRunningBuilds
    if (-not ($output -match 'CLEAN-BUILD-ARTIFACTS: 0 entries')) { $failures.Add("second run: expected 0 entries, got: $($output[-1])") }

    # 4. -Days を大きくすれば何も消えない
    $case_root = Join-Path $work_root 'days'
    New-FakeTree $case_root
    & powershell -NoProfile -ExecutionPolicy Bypass -File $cleaner -RepoRoot $case_root -Days 60 -IgnoreRunningBuilds | Out-Null
    Assert-Tree $case_root 'days=60' @() ($expected_gone + $expected_kept)

    # 5. target/ が無い根でも落ちない
    $case_root = Join-Path $work_root 'empty'
    New-Item -ItemType Directory -Force -Path $case_root | Out-Null
    $output = & powershell -NoProfile -ExecutionPolicy Bypass -File $cleaner -RepoRoot $case_root -IgnoreRunningBuilds
    if ($LASTEXITCODE -ne 0 -or -not ($output -match 'CLEAN-BUILD-ARTIFACTS: 0 entries')) { $failures.Add("empty root: exit $LASTEXITCODE / $($output[-1])") }
} finally {
    if (Test-Path -LiteralPath $work_root) { Remove-Item -LiteralPath $work_root -Recurse -Force }
}

foreach ($failure in $failures) { Write-Host "FAIL: $failure" -ForegroundColor Red }
if ($failures.Count -gt 0) { Write-Host "CLEAN-BUILD-ARTIFACTS-TEST: $($failures.Count) FAILED"; exit 1 }
Write-Host 'CLEAN-BUILD-ARTIFACTS-TEST: OK'
exit 0
