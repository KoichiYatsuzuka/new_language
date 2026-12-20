# clean_build_artifacts.ps1 — ビルドと検査が target/ の下に残す古い一時ファイルを、最終更新の日時で消す
#
#   ./scripts/clean_build_artifacts.ps1                 # 7 日以上更新の無いものを消す
#   ./scripts/clean_build_artifacts.ps1 -DryRun         # 消すものと容量を表示するだけ
#   ./scripts/clean_build_artifacts.ps1 -Days 14        # 日数を変える
#   ./scripts/clean_build_artifacts.ps1 -RepoRoot <dir> # 別の根（テストが偽の木で使う）
#
# 対象（容量の大きい順の 8 種・2026-12-10 に測った値）と、何を 1 つの「もの」として日時を見るか:
#   1. target/debug/incremental                    （12 GB） 単位ごとのディレクトリ（arrow-<hash>）
#   2. crates/arrow-frontend/target/debug          （8 GB）  その incremental の単位ごとと、deps のファイル
#   3. target/debug/deps                           （2.4 GB）ファイル 1 つずつ（下の ⚠ の規則つき）
#   4. target/gate_results                         （2.2 GB）exe のハッシュごとのディレクトリ
#   5. target/ir_dump                              （0.8 GB）exe のハッシュごとのディレクトリ
#   6. target/ の実験用のビルド（aligned・hack55・wt_base32 …）  ディレクトリ丸ごと
#   7. target/ のスクリプト専用のビルド（nodefault・profdbg・objcensus …） ディレクトリ丸ごと
#   8. target/gate_results_*（negctl・rootA・rootB）  exe のハッシュごとのディレクトリ
#   6 と 7 は「target/ 直下で CACHEDIR.TAG を持つディレクトリのうち debug と release 以外」として名前を決め打ちしない
#   （新しい実験用のビルドも拾う）。
#
# ディレクトリの「最終更新」は、そのディレクトリと中身全部のうちいちばん新しい LastWriteTime（Windows のディレクトリの
# 日時は直下の増減でしか変わらず、中のファイルを書き換えても変わらないため）。
#
# ⚠ deps は「7 日以上前」だけでは消さない。同じクレートの同じ種類（名前から -<16 桁のハッシュ> を除いたものと拡張子が
#   同じ）のうち、いちばん新しいものは古くても残す。cargo は変わっていない依存のクレートを作り直さないので、その成果オブジェクトは
#   古いまま使われ続ける。消すと次のビルドで作り直しになる（エラーではないが毎週の作り直しになる）。
# ⚠ cargo / rustc / arrow.exe が動いている間は何もしない（exit 3）。ビルドの途中で成果オブジェクトを消すと、そのビルドが壊れる。
#   -IgnoreRunningBuilds で無視する（テスト用）。
# ⚠ target/release（ゲートが使う arrow.exe）・Cargo.lock・.cargo/ など、上の 8 種以外には触れない。
# ⚠ ここで消すものは全部作り直せる。消して困るのは時間だけ（incremental を消すと次のビルドが遅い・gate_results を消すと
#   その exe のゲートを走らせ直す）。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること。
#
# exit: 0 = 済み（消すものが無いときも）・1 = 消せなかったものがある・3 = ビルドが動いていたので何もしなかった
param(
    [int]$Days = 7,
    [switch]$DryRun,
    [switch]$IgnoreRunningBuilds,
    [string]$RepoRoot = ''
)

$ErrorActionPreference = 'Stop'
if ($RepoRoot -eq '') { $RepoRoot = Split-Path -Parent $PSScriptRoot }
$RepoRoot = (Resolve-Path -LiteralPath $RepoRoot).Path

# 動いているビルドの名前を返す（無ければ空）。
# 戻り値: [string[]] 動いているプロセスの名前（重複なし）
function Get-RunningBuildProcess {
    $names = @('cargo', 'rustc', 'arrow')
    return @(Get-Process -Name $names -ErrorAction SilentlyContinue | Select-Object -ExpandProperty ProcessName -Unique)
}

# もの（ファイルかディレクトリ）が $CutoffUtc より後に更新されているか。ディレクトリは中身全部を見る。
#   $Entry     : [IO.FileSystemInfo] 見るもの
#   $CutoffUtc : [datetime] これより後の更新があれば「新しい」
# 戻り値: [bool] 新しいものが 1 つでもあれば $true（見つけた時点で打ち切る）
# 例: Test-UpdatedSince (Get-Item target\ir_dump\ABC) ([datetime]::UtcNow.AddDays(-7))
function Test-UpdatedSince([IO.FileSystemInfo]$Entry, [datetime]$CutoffUtc) {
    if ($Entry.LastWriteTimeUtc -gt $CutoffUtc) { return $true }
    if ($Entry -is [IO.DirectoryInfo]) {
        foreach ($inner in $Entry.EnumerateFileSystemInfos('*', [IO.SearchOption]::AllDirectories)) {
            if ($inner.LastWriteTimeUtc -gt $CutoffUtc) { return $true }
        }
    }
    return $false
}

# もののバイト数（ディレクトリは中のファイルの合計）。
#   $Entry : [IO.FileSystemInfo]
# 戻り値: [long]
function Get-EntryBytes([IO.FileSystemInfo]$Entry) {
    if ($Entry -is [IO.FileInfo]) { return $Entry.Length }
    $total_bytes = [long]0
    foreach ($file in ([IO.DirectoryInfo]$Entry).EnumerateFiles('*', [IO.SearchOption]::AllDirectories)) { $total_bytes += $file.Length }
    return $total_bytes
}

# deps のファイルのうち、消してよい古いもの（古く、かつ同じ組にもっと新しいものがある）を返す。
#   $DepsDir   : [string] deps ディレクトリ
#   $CutoffUtc : [datetime]
# 戻り値: [IO.FileSystemInfo[]]。組の鍵は名前から -<16 桁のハッシュ> を除いたもの（libfoo-0123….rlib → libfoo|.rlib）。
#   ハッシュを持たない名前（arrow.exe など cargo が上の階へ写す元）は消さない。
# 例: Get-StaleDepsFile 'target\debug\deps' $cutoff
function Get-StaleDepsFile([string]$DepsDir, [datetime]$CutoffUtc) {
    $hashed_name = '^(?<stem>.+)-[0-9a-f]{16}(?<ext>\..*)?$'
    $groups = @{}
    foreach ($file in ([IO.DirectoryInfo]$DepsDir).EnumerateFileSystemInfos()) {
        if ($file.Name -notmatch $hashed_name) { continue }
        $group_key = $Matches['stem'] + '|' + $Matches['ext']
        if (-not $groups.ContainsKey($group_key)) { $groups[$group_key] = New-Object System.Collections.Generic.List[IO.FileSystemInfo] }
        $groups[$group_key].Add($file)
    }
    $stale_files = @()
    foreach ($members in $groups.Values) {
        $newest = $members | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        foreach ($file in $members) {
            if ($file.FullName -ne $newest.FullName -and -not (Test-UpdatedSince $file $CutoffUtc)) { $stale_files += $file }
        }
    }
    return $stale_files
}

# ディレクトリ直下のもののうち、$CutoffUtc より後の更新が無いものを返す。
#   $Dir       : [string]
#   $CutoffUtc : [datetime]
# 戻り値: [IO.FileSystemInfo[]]（$Dir が無ければ空）
function Get-StaleChild([string]$Dir, [datetime]$CutoffUtc) {
    if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { return @() }
    return @(([IO.DirectoryInfo]$Dir).EnumerateFileSystemInfos() | Where-Object { -not (Test-UpdatedSince $_ $CutoffUtc) })
}

# 消す候補を種類ごとに集める。
#   $Root      : [string] リポジトリの根
#   $CutoffUtc : [datetime]
# 戻り値: [pscustomobject[]]（Kind: 種類の名前・Entry: [IO.FileSystemInfo]）
function Get-CleanupCandidate([string]$Root, [datetime]$CutoffUtc) {
    $target_dir = Join-Path $Root 'target'
    $frontend_debug = Join-Path $Root 'crates\arrow-frontend\target\debug'
    $found = New-Object System.Collections.Generic.List[object]
    # ⚠ 配列に += で足さない: 候補が無いと $null が 1 つ入る
    $add = { param($kind, $entries) foreach ($e in $entries) { if ($null -ne $e) { $found.Add([pscustomobject]@{ Kind = $kind; Entry = $e }) } } }

    & $add 'debug/incremental' (Get-StaleChild (Join-Path $target_dir 'debug\incremental') $CutoffUtc)
    & $add 'frontend debug/incremental' (Get-StaleChild (Join-Path $frontend_debug 'incremental') $CutoffUtc)
    foreach ($deps_dir in @((Join-Path $target_dir 'debug\deps'), (Join-Path $frontend_debug 'deps'))) {
        if (Test-Path -LiteralPath $deps_dir -PathType Container) {
            $kind = if ($deps_dir.StartsWith($frontend_debug)) { 'frontend debug/deps' } else { 'debug/deps' }
            & $add $kind (Get-StaleDepsFile $deps_dir $CutoffUtc)
        }
    }
    if (Test-Path -LiteralPath $target_dir -PathType Container) {
        foreach ($results_dir in (Get-ChildItem -LiteralPath $target_dir -Directory -Filter 'gate_results*')) {
            & $add ('target/' + $results_dir.Name) (Get-StaleChild $results_dir.FullName $CutoffUtc)
        }
        & $add 'target/ir_dump' (Get-StaleChild (Join-Path $target_dir 'ir_dump') $CutoffUtc)
        foreach ($side_build in (Get-ChildItem -LiteralPath $target_dir -Directory)) {
            if ($side_build.Name -in @('debug', 'release')) { continue }
            if (-not (Test-Path -LiteralPath (Join-Path $side_build.FullName 'CACHEDIR.TAG'))) { continue }
            if (-not (Test-UpdatedSince $side_build $CutoffUtc)) { & $add 'target/ side build' @($side_build) }
        }
    }
    return $found.ToArray()
}

# --- 本体 ---
$running = Get-RunningBuildProcess
if ($running.Count -gt 0 -and -not $IgnoreRunningBuilds) {
    Write-Host "SKIPPED: build processes are running ($($running -join ', ')). Nothing was deleted." -ForegroundColor Yellow
    exit 3
}

$cutoff_utc = [datetime]::UtcNow.AddDays(-$Days)
$candidates = @(Get-CleanupCandidate $RepoRoot $cutoff_utc)
$total_freed_bytes = [long]0
$failed_count = 0
foreach ($candidate in $candidates) {
    $entry_bytes = Get-EntryBytes $candidate.Entry
    $relative = $candidate.Entry.FullName.Substring($RepoRoot.Length).TrimStart('\')
    $line = '{0,10:N1} MB  {1:yyyy-MM-dd}  {2}' -f ($entry_bytes / 1MB), $candidate.Entry.LastWriteTime, $relative
    if ($DryRun) { Write-Host "would delete $line"; $total_freed_bytes += $entry_bytes; continue }
    try {
        Remove-Item -LiteralPath $candidate.Entry.FullName -Recurse -Force
        Write-Host "deleted $line"
        $total_freed_bytes += $entry_bytes
    } catch {
        Write-Host "FAILED  $line : $($_.Exception.Message)" -ForegroundColor Red
        $failed_count += 1
    }
}

$verb = if ($DryRun) { 'would free' } else { 'freed' }
Write-Host ('CLEAN-BUILD-ARTIFACTS: {0} entries, {1} {2:N1} GB (older than {3} days){4}' -f `
    $candidates.Count, $verb, ($total_freed_bytes / 1GB), $Days, $(if ($failed_count) { ", $failed_count FAILED" } else { '' }))
if ($failed_count -gt 0) { exit 1 }
exit 0
