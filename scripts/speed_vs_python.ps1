# speed_vs_python.ps1 — VM・コンパイル済みを CPython と並べて測り、遅い過程を優先順位に分類する（speed_plan.md 1-2）
#
#   ./scripts/speed_vs_python.ps1                      # 区間・単価（micro）・そのほかの操作（ops）・起動を測り、表を作る
#   ./scripts/speed_vs_python.ps1 -Only ops,startup    # 測るものを絞る（sections / micro / ops / startup）
#   ./scripts/speed_vs_python.ps1 -TableOnly           # 測らずに -OutDir の CSV から表だけ作り直す
#
# 分類（speed_plan.md §0。比が -Threshold〔既定 1.1〕を超えるもの）:
#   P1 … コンパイル済み ÷ Python   P2 … VM ÷ Python   P3 … コンパイル済み ÷ VM
#   1 つの過程が複数に当たるときは全部のフラグを付ける（計画書ではいちばん高い優先順位のフェーズに置く）
#   `*` … その関数はコンパイルの対象外で、コンパイル済みのモードでも丸ごと VM で動いている（空のループは VM のものを引く）
#
# 仕組み:
#   * 区間・単価・操作は scripts/speed_modes.ps1 の -Modes interp,native,python を使う（同じセッションで交互・中央値・
#     1 回目は捨てる・CHECK の一致も見る）。単価は「空の while のループとの差」なので、ループの費用は入っていない
#     （1 反復 コンパイル済み 0.75 ns・VM 37 ns・Python 40 ns）。名前が _loop で終わるものはループ込みの 1 要素あたり
#   * 起動は、何もしないプログラム・`import[py] time` だけのプログラムを Python と交互に走らせたプロセス全体の時間
#   * 単価の差は、ループの形の違いと揺れに数 ns 埋もれる。-MinNs（既定 3 ns）より小さい値は比の分母では -MinNs とみなし、
#     遅い側との差が -MinNs 以下なら分類しない（例: Python で 2 ns の操作が 11 ns なら比は 3.6 以上と読む）
#   * 結果は -OutDir に CSV と vs_python.md（計画書に貼れる表）を残す

param(
    [string]$Exe = '',
    [string[]]$Only = @('sections', 'micro', 'ops', 'startup'),
    [int]$Reps = 5,
    [int]$Scale = 5,
    [int]$OpsScale = 2,
    [double]$Threshold = 1.1,
    [double]$MinNs = 3.0,
    [switch]$TableOnly,
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($Exe -eq '') { $Exe = Join-Path $repo 'target\release\arrow.exe' }
if (-not (Test-Path $Exe)) { throw "not found: $Exe" }
$Exe = (Resolve-Path $Exe).Path
if ($OutDir -eq '') { $OutDir = Join-Path $env:TEMP 'arrow_speed_vs_python' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$sm = Join-Path $PSScriptRoot 'speed_modes.ps1'
$modes = @('interp', 'native', 'python')

function Median($xs) {
    $s = @($xs | Sort-Object); $n = $s.Count
    if ($n % 2) { return $s[($n - 1) / 2] }
    return ($s[$n / 2 - 1] + $s[$n / 2]) / 2
}

# ── 起動（プロセス全体の時間） ──────────────────────────────────────────────────────
function Run-Wall([string]$file, [string]$argv, [string]$cwd) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $file; $psi.Arguments = $argv; $psi.WorkingDirectory = $cwd
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(60000)) {
        & taskkill /T /F /PID $p.Id | Out-Null
        Write-Host "ABNORMAL TERMINATION: $file $argv exceeded 60 s (killed)" -ForegroundColor Red
        exit 1
    }
    $p.WaitForExit()
    $t = $sw.Elapsed.TotalSeconds
    if ($p.ExitCode -ne 0) { throw "FAIL $file $argv exit=$($p.ExitCode)`n$($e.Result)" }
    return $t
}

function Measure-Startup {
    $dir = Join-Path $OutDir 'startup'
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item (Join-Path $repo 'ar_config.json') $dir -Force
    $enc = New-Object System.Text.UTF8Encoding $false
    $progs = [ordered]@{
        startup             = @("print(`"hi`")`n", "print(`"hi`")`n")
        startup_import_py   = @("import[py] time`nprint(`"hi`")`n", "import time`nprint(`"hi`")`n")
    }
    $py = (Get-Command python).Source
    $acc = @{}
    foreach ($name in $progs.Keys) {
        [IO.File]::WriteAllText((Join-Path $dir "$name.ar"), $progs[$name][0], $enc)
        [IO.File]::WriteAllText((Join-Path $dir "$name.py"), $progs[$name][1], $enc)
        $acc["$name/interp"] = @(); $acc["$name/python"] = @()
    }
    for ($r = 0; $r -le 15; $r++) {
        foreach ($name in $progs.Keys) {
            $a = Run-Wall $Exe "-src `"$(Join-Path $dir "$name.ar")`"" $dir
            $b = Run-Wall $py "`"$(Join-Path $dir "$name.py")`"" $dir
            if ($r -gt 0) { $acc["$name/interp"] += $a; $acc["$name/python"] += $b }
        }
    }
    $rows = foreach ($k in $acc.Keys) {
        $name, $mode = $k.Split('/')
        [pscustomobject]@{ exe = 'A'; mode = $mode; metric = $name; median = (Median $acc[$k]); n = $acc[$k].Count }
    }
    $rows | Export-Csv -NoTypeInformation -Encoding UTF8 -Path (Join-Path $OutDir 'startup.csv')
}

if (-not $TableOnly) {
    foreach ($what in $Only) {
        $csv = Join-Path $OutDir "$what.csv"
        switch ($what) {
            'sections' { & $sm -Exe $Exe -Modes $modes -Reps $Reps -Scale $Scale -Csv $csv }
            'micro'    { & $sm -Exe $Exe -Modes $modes -Reps $Reps -Scale $Scale -Micro -Csv $csv }
            'ops'      { & $sm -Exe $Exe -Modes $modes -Reps $Reps -Scale $OpsScale -Ops -Csv $csv }
            'startup'  { Measure-Startup }
            default    { throw "unknown: $what (sections / micro / ops / startup)" }
        }
    }
}

# ── 表 ─────────────────────────────────────────────────────────────────────────────
# 測る関数の名前が指標の名前と違うもの（コンパイルの対象外かどうかは、この関数で見る）
$kernelOf = @{ make_closure_loop = 'o_make_closures'; call_trait = 'o_trait_loop'; is_type = 'o_is_type_loop_of' }
$md = @("# VM・コンパイル済み・Python（$(Get-Date -Format 'yyyy-MM-dd')・中央値）", '', "- exe: ``$Exe``", '')
$all = @()
foreach ($what in 'sections', 'micro', 'ops', 'startup') {
    $csv = Join-Path $OutDir "$what.csv"
    if (-not (Test-Path $csv)) { continue }
    $data = Import-Csv $csv
    $nc = @()
    if (Test-Path "$csv.notcompiled.txt") { $nc = @(Get-Content "$csv.notcompiled.txt" -Encoding utf8 | ForEach-Object { $_.Trim([char]0xFEFF) }) }
    $perOp = $what -in 'micro', 'ops'
    # コンパイルの対象外の関数は VM で動くので、コンパイル済みの空のループを引いた値には VM のループの費用が残る。その分を引く
    $loopGap = 0.0
    if ($perOp) {
        $e = @{}
        foreach ($m in 'interp', 'native') { $e[$m] = [double]($data | Where-Object { $_.metric -eq 'empty_loop' -and $_.mode -eq $m } | Select-Object -First 1).median }
        $loopGap = $e['interp'] - $e['native']
    }
    foreach ($metric in @($data | ForEach-Object { $_.metric } | Select-Object -Unique)) {
        if ($metric -in 'peak_mb', 'setup' -or ($metric -eq 'process_wall')) { continue }
        $fn = if ($kernelOf.ContainsKey($metric)) { $kernelOf[$metric] } elseif ($what -eq 'ops') { "o_$metric" } else { "m_$metric" }
        $star = if ($fn -in $nc) { '*' } else { '' }
        $v = @{}
        foreach ($m in $modes) {
            $row = $data | Where-Object { $_.metric -eq $metric -and $_.mode -eq $m } | Select-Object -First 1
            $v[$m] = $null
            if (-not $row) { continue }
            $v[$m] = [double]$row.median
            if ($m -eq 'native' -and $star -eq '*' -and -not $metric.EndsWith('_loop')) { $v[$m] -= $loopGap }
        }
        $floor = if ($perOp) { $MinNs } else { 0.0 }
        $ratio = { param($a, $b) if ($null -eq $a -or $null -eq $b) { $null } else { [math]::Max($a, 0.0) / [math]::Max($b, $floor) } }
        $slow = { param($a, $b, $r) $null -ne $r -and $r -gt $Threshold -and ($a - $b) -gt $floor }
        $rn = & $ratio $v['native'] $v['python']
        $rv = & $ratio $v['interp'] $v['python']
        $rs = & $ratio $v['native'] $v['interp']
        $cls = @()
        if (& $slow $v['native'] $v['python'] $rn) { $cls += 'P1' }
        if (& $slow $v['interp'] $v['python'] $rv) { $cls += 'P2' }
        # 起動はコンパイルに関わらない（両モードで同じ）ので P1 に数える
        if ($what -eq 'startup' -and (& $slow $v['interp'] $v['python'] $rv)) { $cls = @('P1', 'P2') }
        if (& $slow $v['native'] $v['interp'] $rs) { $cls += 'P3' }
        $all += [pscustomobject]@{ what = $what; metric = "$metric$star"; interp = $v['interp']; native = $v['native']; python = $v['python']; vm_py = $rv; native_py = $rn; native_vm = $rs; class = ($cls -join ' ') }
    }
}
function Cell($x, [bool]$ns) {
    if ($null -eq $x) { return '-' }
    if ($ns) { if ([math]::Abs($x) -lt 1) { return '<1' } elseif ([math]::Abs($x) -ge 100) { return '{0:N0}' -f $x } else { return '{0:N1}' -f $x } }
    return '{0:N4}' -f $x
}
function RCell($x) { if ($null -eq $x) { '-' } else { '{0:N2}' -f $x } }
foreach ($what in 'sections', 'micro', 'ops', 'startup') {
    $rowsOf = @($all | Where-Object { $_.what -eq $what })
    if ($rowsOf.Count -eq 0) { continue }
    $ns = $what -in 'micro', 'ops'
    $unit = if ($ns) { 'ns' } else { 's' }
    $md += "## $what ($unit)"; $md += ''
    $md += '| 過程 | VM | コンパイル済み | Python | VM / Python | コンパイル済み / Python | コンパイル済み / VM | 分類 |'
    $md += '|---|---:|---:|---:|---:|---:|---:|---|'
    foreach ($r in $rowsOf) {
        $md += "| $($r.metric) | $(Cell $r.interp $ns) | $(Cell $r.native $ns) | $(Cell $r.python $ns) | $(RCell $r.vm_py) | $(RCell $r.native_py) | $(RCell $r.native_vm) | $($r.class) |"
    }
    $md += ''
}
foreach ($p in 'P1', 'P2', 'P3') {
    $key = @{ P1 = 'native_py'; P2 = 'vm_py'; P3 = 'native_vm' }[$p]
    $list = @($all | Where-Object { $_.class -match $p } | Sort-Object -Property $key -Descending)
    $md += "## $p ($($list.Count))"; $md += ''
    $md += ($list | ForEach-Object { "- $($_.what)/$($_.metric) $(RCell $_.$key)" }); $md += ''
}
$mdPath = Join-Path $OutDir 'vs_python.md'
$md | Set-Content -Path $mdPath -Encoding utf8
$all | Export-Csv -NoTypeInformation -Encoding UTF8 -Path (Join-Path $OutDir 'classified.csv')
foreach ($p in 'P1', 'P2', 'P3') { Write-Host ("{0}: {1}" -f $p, @($all | Where-Object { $_.class -match $p }).Count) }
Write-Host "table: $mdPath"
Write-Host 'SPEED-VS-PYTHON-DONE'
