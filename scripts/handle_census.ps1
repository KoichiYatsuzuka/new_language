# handle_census.ps1 — 生成コードがインタープリターのどこに頼っているかを数える（object_memory_plan.md 3-15）
#
#   ./scripts/handle_census.ps1                      # target/release の exe で、一覧の全部の native のモジュールを数える
#   ./scripts/handle_census.ps1 -A <base.exe>        # 基準の exe と並べ、コールバックごとの増減を出す
#   ./scripts/handle_census.ps1 -Filter owned_       # パスの一部で絞る
#   ./scripts/handle_census.ps1 -Top 30 -Functions   # 頼る箇所の多い関数も出す
#   ./scripts/handle_census.ps1 -Dynamic             # 実行時に呼んだ回数（gate の正常系・下の「実行時の回数」）
#
# 何を数えるか:
#   gate/arc_modules.txt と examples/arc_modules.txt の native のモジュールの生成 IR（compare_native_ir.ps1 が exe のハッシュごとに
#   target/ir_dump/ へ保存したもの。無ければ作る）の、コールバックの呼び出し箇所の数（静的な数・実行の回数ではない）。
#   IR を保存するとき exe が隣に書く `<モジュール>.ll.cb.tsv`（関数・エントリの番号・名前・頼り方・箇所の数）を集める
#   （src/partial_compiler/llvm_codegen/cb_census.rs）。頼り方:
#     Handle  … アリーナのハンドルを受け取るか返す
#     Arena   … アリーナの保存点・巻き戻し
#     Bridge  … ポインタとハンドルの変換
#     Interp  … ハンドルは使わないがインタープリターの状態（大域・クラスの名前の表）を引く
#     Runtime … ポインタ・数・エラーのフラグだけ（インタープリターなしの実行時の部品に残る見込み）
#   表に無いエントリ（UNCLASSIFIED）があれば exit 1（cb_census.rs の CB_TABLE に足す）。
#
# 実行時の回数（-Dynamic）: 静的な箇所の数は外れたときの経路の箇所も数えるので、本当に呼んだ回数も数える。gate の .arc を AR_CB_COUNT つきで作り直し
#   （生成コードがコールバックを引くたびに DLL の表へ 1 を足す）、gate の正常系を AR_CB_COUNT つきで走らせ、終わったときに exe が標準エラーへ
#   出すエントリごとの回数（src/cb_count.rs）を足す。終わったら gate の .arc をフラグなしで作り直す。-A の基準の exe も AR_CB_COUNT を知っていること
#   （3-15 より前の exe は数えない）。-Functions は頼る回数の多いテストと、頼る回数の多い関数（.arc :: 関数・多い順のコールバック。
#   `CB-SITE` の行・object_memory_plan.md 3-14 の ⅰ より前の exe は出さない）。
# 出力: 頼り方ごとの合計・コールバックごとの数（-A なら基準との差）、最後の行 `HANDLE-CENSUS: Handle=.. Arena=.. ..`。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param(
    [string]$Exe = '',
    [string]$A = '',
    [string]$Filter = '',
    [int]$Top = 40,
    [switch]$Functions,
    [switch]$Dynamic,
    [switch]$Fresh
)
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\release\arrow.exe' }
$Exe = (Resolve-Path $Exe).Path
$kinds = @('Handle', 'Arena', 'Bridge', 'Interp', 'Runtime', 'UNCLASSIFIED')

# exe の IR の保存先（compare_native_ir.ps1 に作らせる。同じ exe を A と B に渡すと 1 回だけ作る）
function Get-DumpDir([string]$E) {
    # ⚠ 名前つきの引数は配列でなく表で渡す（配列の '-A' は位置の引数になる）
    $args2 = @{ A = $E; B = $E }
    if ($Filter -ne '') { $args2['Filter'] = $Filter }
    if ($Fresh) { $args2['Fresh'] = $true }
    # compare_native_ir.ps1 は Write-Host で書くので、情報の流れ（6）も受ける
    $out = & (Join-Path $PSScriptRoot 'compare_native_ir.ps1') @args2 *>&1 | ForEach-Object { "$_" -split "`r?`n" }
    $line = $out | Where-Object { $_ -match '^IR dumps: ' } | Select-Object -Last 1
    if (-not $line) { $out | ForEach-Object { Write-Host $_ }; throw "no IR dump for $E" }
    $dir = ($line -replace '^IR dumps: ', '' -split ' \| ')[0].Trim()
    $ll = @(Get-ChildItem $dir -Filter '*.ll')
    $tsv = @(Get-ChildItem $dir -Filter '*.ll.cb.tsv')
    if ($ll.Count -ne $tsv.Count) {
        throw "the dumps in $dir have no census (an exe older than cb_census.rs, or a stale dump: run with -Fresh)"
    }
    return $dir
}

# 保存先の全部の .cb.tsv を読み、(エントリ → 名前・頼り方・数)、頼り方ごとの合計、関数ごとの (Handle+Arena+Bridge) の数を返す
function Read-Census([string]$Dir) {
    $byCb = @{}; $byKind = @{}; $byFn = @{}
    foreach ($k in $kinds) { $byKind[$k] = 0 }
    foreach ($f in Get-ChildItem $Dir -Filter '*.ll.cb.tsv') {
        $mod = $f.Name -replace '\.ll\.cb\.tsv$', ''
        foreach ($l in [IO.File]::ReadAllLines($f.FullName)) {
            if ($l -eq '') { continue }
            $p = $l -split "`t"
            $fn, $n, $name, $kind, $c = $p[0], [int]$p[1], $p[2], $p[3], [int]$p[4]
            if (-not $byCb.ContainsKey($n)) { $byCb[$n] = [pscustomobject]@{ N = $n; Name = $name; Kind = $kind; Count = 0 } }
            $byCb[$n].Count += $c
            $byKind[$kind] += $c
            if ($kind -in @('Handle', 'Arena', 'Bridge')) {
                $key = "$mod :: $fn"
                if (-not $byFn.ContainsKey($key)) { $byFn[$key] = 0 }
                $byFn[$key] += $c
            }
        }
    }
    return @{ Cb = $byCb; Kind = $byKind; Fn = $byFn; Modules = @(Get-ChildItem $Dir -Filter '*.ll').Count }
}

# 実行時の回数（-Dynamic）: gate の .arc を exe `E` で AR_CB_COUNT つきに作り直し、gate の正常系を AR_CB_COUNT つきで走らせ、標準エラーの
# `CB-COUNT<TAB>エントリ<TAB>名前<TAB>頼り方<TAB>回数` を足す（src/cb_count.rs）。Read-Census と同じ形で返す（Modules は走らせたテストの数）。
function Read-Dynamic([string]$E) {
    $root = Join-Path $repo 'gate'
    $files = @(Get-GateTestFiles $root | Where-Object { $_.BaseName -notmatch '_error$' } | Sort-Object FullName | ForEach-Object { $_.FullName })
    if ($Filter -ne '') { $files = @($files | Where-Object { $_.Substring($root.Length + 1) -like "*$Filter*" }) }
    $env:AR_CB_COUNT = '1'
    try {
        & (Join-Path $PSScriptRoot 'compile_arcs.ps1') -Set gate -Exe $E -Force | Select-Object -Last 1 | ForEach-Object { Write-Host $_ }
    } finally {
        Remove-Item Env:AR_CB_COUNT -ErrorAction SilentlyContinue
    }
    $runs = Invoke-GateRun -Exe $E -Root $root -Files $files -WorkDir 'file' -Fresh -ExtraEnv @{ AR_CB_COUNT = '1' }
    $byCb = @{}; $byKind = @{}; $byFn = @{}; $bySite = @{}
    foreach ($k in $kinds) { $byKind[$k] = 0 }
    $failed = 0
    foreach ($r in $runs) {
        if ($r.TimedOut -or $r.Exit -ne 0) { $failed++; continue }
        foreach ($l in ((Read-GateText $r.ErrPath) -split "`r?`n")) {
            # 関数ごとの回数（3-14 の ⅰ）: `CB-SITE<TAB>.arc<TAB>関数<TAB>エントリ<TAB>名前<TAB>頼り方<TAB>回数`
            if ($l -match '^CB-SITE\t') {
                $p = $l -split "`t"
                if ($p[5] -notin @('Handle', 'Arena', 'Bridge')) { continue }
                $key = "$($p[1]) :: $($p[2])"
                if (-not $bySite.ContainsKey($key)) { $bySite[$key] = @{ Total = [long]0; Cb = @{} } }
                $bySite[$key].Total += [long]$p[6]
                if (-not $bySite[$key].Cb.ContainsKey($p[4])) { $bySite[$key].Cb[$p[4]] = [long]0 }
                $bySite[$key].Cb[$p[4]] += [long]$p[6]
                continue
            }
            if ($l -notmatch '^CB-COUNT\t') { continue }
            $p = $l -split "`t"
            $n, $name, $kind, $c = [int]$p[1], $p[2], $p[3], [long]$p[4]
            if (-not $byCb.ContainsKey($n)) { $byCb[$n] = [pscustomobject]@{ N = $n; Name = $name; Kind = $kind; Count = [long]0 } }
            $byCb[$n].Count += $c
            $byKind[$kind] += $c
            if ($kind -in @('Handle', 'Arena', 'Bridge')) {
                if (-not $byFn.ContainsKey($r.Rel)) { $byFn[$r.Rel] = [long]0 }
                $byFn[$r.Rel] += $c
            }
        }
    }
    if ($failed -gt 0) { Write-Host "dynamic: $failed test(s) failed or timed out (not counted)" -ForegroundColor Yellow }
    return @{ Cb = $byCb; Kind = $byKind; Fn = $byFn; Site = $bySite; Modules = $files.Count }
}

if ($Dynamic) {
    . (Join-Path $PSScriptRoot 'gate_run.ps1')
    . (Join-Path $PSScriptRoot 'gate_judge.ps1')
    $dirB = '(dynamic: gate/ normal tests)'
    try {
        $b = Read-Dynamic $Exe
        $base = $null
        if ($A -ne '') { $base = Read-Dynamic ((Resolve-Path $A).Path) }
    } finally {
        Write-Host 'rebuilding gate .arc without AR_CB_COUNT' -ForegroundColor Cyan
        & (Join-Path $PSScriptRoot 'compile_arcs.ps1') -Set gate -Force | Select-Object -Last 1 | ForEach-Object { Write-Host $_ }
    }
} else {
    $dirB = Get-DumpDir $Exe
    $b = Read-Census $dirB
    $base = $null
    if ($A -ne '') {
        $A = (Resolve-Path $A).Path
        $base = Read-Census (Get-DumpDir $A)
    }
}

$unit = if ($Dynamic) { 'calls at run time' } else { 'call sites' }
Write-Host ("{0}: {1}  ({2})" -f $(if ($Dynamic) { 'tests' } else { 'modules' }), $b.Modules, $dirB)
Write-Host ''
Write-Host "by kind ($unit)"
foreach ($k in $kinds) {
    $line = '  {0,-13} {1,7}' -f $k, $b.Kind[$k]
    if ($base) { $line += ('   base {0,7}  diff {1,7:+0;-0;0}' -f $base.Kind[$k], ($b.Kind[$k] - $base.Kind[$k])) }
    Write-Host $line
}
Write-Host ''
Write-Host "by callback (top $Top)"
$all = @{}
foreach ($n in $b.Cb.Keys) { $all[$n] = $b.Cb[$n] }
if ($base) { foreach ($n in $base.Cb.Keys) { if (-not $all.ContainsKey($n)) { $all[$n] = $base.Cb[$n] } } }
$rows = foreach ($n in $all.Keys) {
    $now = if ($b.Cb.ContainsKey($n)) { $b.Cb[$n].Count } else { 0 }
    $was = if ($base -and $base.Cb.ContainsKey($n)) { $base.Cb[$n].Count } else { 0 }
    [pscustomobject]@{ N = $n; Name = $all[$n].Name; Kind = $all[$n].Kind; Now = $now; Was = $was }
}
$rows = $rows | Sort-Object -Property @{ Expression = { $_.Now }; Descending = $true }, N
foreach ($r in ($rows | Select-Object -First $Top)) {
    $line = '  {0,3} {1,-22} {2,-8} {3,7}' -f $r.N, $r.Name, $r.Kind, $r.Now
    if ($base) { $line += ('   base {0,7}  diff {1,7:+0;-0;0}' -f $r.Was, ($r.Now - $r.Was)) }
    Write-Host $line
}
if ($base) {
    $changed = $rows | Where-Object { $_.Now -ne $_.Was }
    Write-Host ''
    Write-Host "changed callbacks: $(@($changed).Count)"
    foreach ($r in ($changed | Sort-Object -Property @{ Expression = { $_.Now - $_.Was } }, N)) {
        Write-Host ('  {0,3} {1,-22} {2,-8} {3,7} -> {4,7}' -f $r.N, $r.Name, $r.Kind, $r.Was, $r.Now)
    }
}
if ($Functions) {
    Write-Host ''
    Write-Host "$(if ($Dynamic) { 'tests' } else { 'functions' }) with the most Handle/Arena/Bridge $unit (top $Top)"
    foreach ($e in ($b.Fn.GetEnumerator() | Sort-Object -Property Value -Descending | Select-Object -First $Top)) {
        Write-Host ('  {0,6}  {1}' -f $e.Value, $e.Key)
    }
    if ($Dynamic) {
        # 関数ごと（.arc :: 関数）の回数と、多い順のコールバック（3-14 の ⅰ）
        Write-Host ''
        Write-Host "functions with the most Handle/Arena/Bridge $unit (top $Top)"
        foreach ($e in ($b.Site.GetEnumerator() | Sort-Object -Property { $_.Value.Total } -Descending | Select-Object -First $Top)) {
            $cbs = ($e.Value.Cb.GetEnumerator() | Sort-Object -Property Value -Descending | Select-Object -First 4 | ForEach-Object { "$($_.Key) $($_.Value)" }) -join ', '
            Write-Host ('  {0,7}  {1}  [{2}]' -f $e.Value.Total, $e.Key, $cbs)
        }
    }
}
$summary = ($kinds | ForEach-Object { "$_=$($b.Kind[$_])" }) -join ' '
if ($b.Kind['UNCLASSIFIED'] -gt 0) {
    $u = $rows | Where-Object { $_.Kind -eq 'UNCLASSIFIED' } | ForEach-Object { $_.N }
    Write-Host "UNCLASSIFIED fields: $($u -join ', ') (add them to CB_TABLE in cb_census.rs)" -ForegroundColor Red
    Write-Host "HANDLE-CENSUS: FAIL $summary" -ForegroundColor Red
    exit 1
}
Write-Host "HANDLE-CENSUS: $summary"
