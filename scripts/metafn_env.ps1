# metafn_env.ps1 — メタ関数の作成環境の試験（metafn_env_plan.md の 1-1）。目標 1〜6 と `delegate` に届いたかを数える。
#
#   ./scripts/metafn_env.ps1               # 全部。群ごとの「通った数 / 全部」と合計を出す
#   ./scripts/metafn_env.ps1 -Reasons      # 外れた理由も出す
#   ./scripts/metafn_env.ps1 -CliOnly      # arrow.exe の検体だけ（拡張のビルドをしない）
#   ./scripts/metafn_env.ps1 -SkipBuild    # 拡張は前にビルドしたもの（target\metafn_env）を使う
#   ./scripts/metafn_env.ps1 -Exe <exe>    # 別の exe（既定は target\release\arrow.exe）
#   ./scripts/metafn_env.ps1 -Root <dir>   # 別の検体のフォルダ（この判定そのものを確かめるとき。拡張の検体は走らせない）
#
# 検体は scripts/metafn_env/<群>/*.ar（arrow.exe の診断と実行）と scripts/metafn_env/editor_check.js（拡張の診断・補完・
# ホバー・引数の表示・括弧の設定）。まだ無い機能を先に書いてあるので、機能の書き方が決まったら検体を合わせる。
#
# .ar の期待の書き方（種類の名前がまだ決まっていないので、gate/ の `# expect:` でなく段階と文面で書く）:
#   - `# wants: <段階> ["断片"]` … その行にエラーが出て、文面に断片を含む。段階は
#       error = 実行する前のエラーで、構文エラーではないもの（static / expand / resolve） ／ parse = 構文エラー ／ any = そのどちらでも
#   - `# wants-file: <段階> ["断片"]` … 行を問わない。
#   - `# OK` … その行にエラーも警告も出ない。
#   - どれも無いファイルは、exit 0 で診断が無ければ 1 件。
#   ⚠ 期待の無い行に 1 つでもエラーが出たファイルは、中の行を全部「外れ」にする（構文エラーで止まったファイルの `# OK` を通ったと
#     数えないため）。期待に合わない構文・展開のエラーも、そこで検査が止まるので同じ。実行時のエラーはどの期待も満たさない。
#
# ⚠ 拡張は target\metafn_env の下へビルドし、vscode-extension\ と crates\arrow-frontend\target には書かない（VSIX を作る
#   ほかの作業とぶつからないため）。
# 最後の行は `METAFN-ENV: <通った数> / <全部>`。全部通れば exit 0、足りなければ 1、走らせられなければ 2。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param([string]$Exe = '', [string]$Root = '', [switch]$Reasons, [switch]$CliOnly, [switch]$SkipBuild, [int]$Jobs = 0, [int]$TimeoutSec = 3600)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'gate_run.ps1')
. (Join-Path $PSScriptRoot 'gate_judge.ps1')
if (-not $Exe) { $Exe = Join-Path $repo 'target\release\arrow.exe' }
if (-not (Test-Path -LiteralPath $Exe)) { Write-Host "no exe: $Exe" -ForegroundColor Red; exit 2 }
$custom = [bool]$Root
if (-not $Root) { $Root = Join-Path $PSScriptRoot 'metafn_env' }
$Root = (Resolve-Path -LiteralPath $Root).Path

# 群 → 目標（計画書の 1 節の番号）。まとめはこの順に出す
$goals = [ordered]@{ 'g1' = '1 analysis while typing'; types = '2 types'; values = '3 value templates'
    apply = '4 parallel / sequential'; 'g5' = '5 completion / hover'; 'g6' = '6 <! !> brackets'; delegate = 'delegate'
    base = 'open bugs (#3 #4 #5)'; splice = 'splice / enum / new_type (D-8)'; imports = 'imported declarations (D-14)'; stdlib = 'std_lib (D-10)'; 'glib' = 'std_lib in the editor (D-11)'
    'gimports' = 'imported declarations in the editor (D-14)' }
$score = [ordered]@{}
function Add-Score([string]$Group, [int]$Good, [int]$All, [string]$Name, $Why) {
    if (-not $score.Contains($Group)) { $score[$Group] = @(0, 0) }
    $score[$Group][0] += $Good; $score[$Group][1] += $All
    Write-Host ('{0,3} / {1,-3} {2}' -f $Good, $All, $Name) -ForegroundColor $(if ($Good -eq $All) { 'Green' } else { 'Yellow' })
    if ($Reasons) { foreach ($w in $Why) { Write-Host "          $w" } }
}

# 診断の行。expand の診断は位置を持たず、文面の `while expanding '..' at <ファイル>:<行>:<桁>` だけにある（最後がいちばん外側）。
function Get-WantLine($Diag, [string]$File) {
    $line = Get-GateDiagLine $Diag $File
    if (($null -eq $line) -and ($Diag.stage -eq 'expand')) {
        $leaf = [regex]::Escape((Split-Path -Leaf $File))
        $m = [regex]::Matches([string]$Diag.message, " at [^\r\n]*?${leaf}:(\d+):\d+")
        if ($m.Count) { return [int]$m[$m.Count - 1].Groups[1].Value }
    }
    return $line
}

function Test-WantStage([string]$Want, [string]$Stage) {
    switch ($Want) {
        'parse' { return $Stage -eq 'parse' }
        'error' { return @('static', 'expand', 'resolve') -contains $Stage }
        'any'   { return @('parse', 'static', 'expand', 'resolve') -contains $Stage }
    }
    throw "unknown stage '$Want'"
}

# ── arrow.exe の検体 ─────────────────────────────────────────────────────────────────────────
$files = @(Get-ChildItem -LiteralPath $Root -Filter *.ar -Recurse | Where-Object { $_.FullName -notmatch '_mods\\' } |
    Sort-Object FullName | ForEach-Object { $_.FullName })
if ($files.Count -eq 0) { Write-Host "no test files in $Root" -ForegroundColor Red; exit 2 }
$res = @(Invoke-GateRun -Exe $Exe -Root $Root -Files $files -WorkDir file -TimeoutSec 30 -Jobs $Jobs -Fresh)
foreach ($r in $res) {
    $why = @(); $wants = @(); $okLines = @()
    $lines = [IO.File]::ReadAllLines($r.File, [Text.Encoding]::UTF8)
    for ($k = 0; $k -lt $lines.Count; $k++) {
        $m = [regex]::Match($lines[$k], '#\s*wants(-file)?:\s*(.*)$')
        if ($m.Success) {
            $q = [regex]::Match($m.Groups[2].Value.Trim(), '^(error|parse|any)(?:\s+"([^"]*)")?$')
            if (-not $q.Success) { Write-Host ("{0}:{1}: cannot read the expectation" -f $r.File, ($k + 1)) -ForegroundColor Red; exit 2 }
            $wants += [pscustomobject]@{ Stage = $q.Groups[1].Value; Part = $q.Groups[2].Value
                Line = $(if ($m.Groups[1].Success) { $null } else { $k + 1 }) }
        } elseif ($lines[$k] -match '\S.*#\s*OK\b') { $okLines += ($k + 1) }
    }
    if (($r.File -match '_error\.ar$') -ne ($wants.Count -gt 0)) {
        Write-Host ("{0}: a file has '# wants:' lines exactly when its name ends with _error" -f $r.File) -ForegroundColor Red; exit 2
    }
    $diags = Read-GateDiag $r.DiagPath
    $left = New-Object System.Collections.Generic.List[object]
    foreach ($d in @($diags)) { if ($d) { $left.Add([pscustomobject]@{ D = $d; Line = (Get-WantLine $d $r.File) }) } }
    $n = 0
    if ($wants.Count -eq 0) {
        $total = 1
        if ((-not $r.TimedOut) -and ($r.Exit -eq 0) -and ($null -ne $diags) -and ($left.Count -eq 0)) { $n = 1 }
        else { $why += "exit '$($r.Exit)'" }
    } else {
        $total = $wants.Count + $okLines.Count
        foreach ($w in $wants) {
            $hit = $left | Where-Object { (Test-WantStage $w.Stage $_.D.stage) -and (($null -eq $w.Line) -or ($_.Line -eq $w.Line)) -and
                ([string]$_.D.message).Contains($w.Part) } | Select-Object -First 1
            if ($hit) { $n++; $null = $left.Remove($hit) }
            else { $why += ('missing at line {0}: {1} "{2}"' -f $(if ($null -eq $w.Line) { 'any' } else { $w.Line }), $w.Stage, $w.Part) }
        }
        $leftLines = @($left | ForEach-Object { $_.Line })
        $n += @($okLines | Where-Object { $leftLines -notcontains $_ }).Count
        $marked = @($okLines) + @($wants | ForEach-Object { $_.Line })
        if (@($left | Where-Object { ($null -eq $_.Line) -or ($marked -notcontains $_.Line) -or ($_.D.stage -ne 'static') }).Count) { $n = 0 }
        if ($r.TimedOut -or ($null -eq $diags) -or ($r.Exit -eq 0)) { $n = 0; $why += "exit '$($r.Exit)'" }
    }
    if ($r.TimedOut) { $why += 'timed out' }
    foreach ($c in $left) { $why += ('unexpected: {0} {1} at line {2}: {3}' -f $c.D.stage, $c.D.kind, $c.Line, (ConvertTo-GateOneLine $c.D.message)) }
    $rel = $r.File.Substring($Root.Length + 1)
    Add-Score ($rel -split '\\')[0] $n $total $rel $why
}

# ── 拡張の検体 ───────────────────────────────────────────────────────────────────────────────
# 子プロセスを時間制限つきで走らせる。超えたら木ごと止めて exit 2。戻り値: @{ Exit; Out; Err }
function Invoke-Child([string]$File, [string]$Arguments, [string]$WorkDir, [int]$Limit, [hashtable]$Env = @{}) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $File; $psi.Arguments = $Arguments; $psi.WorkingDirectory = $WorkDir
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [Text.Encoding]::UTF8; $psi.StandardErrorEncoding = [Text.Encoding]::UTF8
    foreach ($k in $Env.Keys) { $psi.EnvironmentVariables[$k] = [string]$Env[$k] }
    $p = [Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit($Limit * 1000)) {
        & taskkill /T /F /PID $p.Id *> $null
        Write-Host "ABNORMAL TERMINATION: '$File $Arguments' did not finish in $Limit s (killed)" -ForegroundColor Red
        exit 2
    }
    $p.WaitForExit()
    return @{ Exit = $p.ExitCode; Out = $o.Result; Err = $e.Result }
}

if (-not ($CliOnly -or $custom)) {
    $ext = Join-Path $repo 'vscode-extension'
    $work = Join-Path $repo 'target\metafn_env'
    $wasm = Join-Path $work 'wasm\wasm32-unknown-unknown\release\arrow_frontend.wasm'
    $outJs = Join-Path $work 'out_debug'
    $code = @("$env:LOCALAPPDATA\Programs\Microsoft VS Code\Code.exe", "$env:ProgramFiles\Microsoft VS Code\Code.exe") |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    $node = if ($code) { $code } else { (Get-Command node -ErrorAction SilentlyContinue).Source }
    if (-not $node) { Write-Host "no Node runtime (VS Code's Code.exe or node)" -ForegroundColor Red; exit 2 }
    $nodeEnv = if ($code) { @{ ELECTRON_RUN_AS_NODE = '1' } } else { @{} }
    if (-not $SkipBuild) {
        Write-Host 'Building the frontend (wasm) and the extension into target\metafn_env ...' -ForegroundColor Cyan
        $b = Invoke-Child 'cargo' ('build --release --target wasm32-unknown-unknown --target-dir "{0}"' -f (Join-Path $work 'wasm')) (Join-Path $repo 'crates\arrow-frontend') $TimeoutSec
        if ($b.Exit -ne 0) { Write-Host $b.Err; Write-Host 'the wasm build failed' -ForegroundColor Red; exit 2 }
        $tsc = Join-Path $ext 'node_modules\typescript\bin\tsc'
        $b = Invoke-Child $node ('"{0}" -p tsconfig.debug.json --outDir "{1}"' -f $tsc, $outJs) $ext 300 $nodeEnv
        if ($b.Exit -ne 0) { Write-Host $b.Out; Write-Host 'tsc failed' -ForegroundColor Red; exit 2 }
    }
    if (-not (Test-Path -LiteralPath $wasm)) { Write-Host "no wasm: $wasm (run without -SkipBuild)" -ForegroundColor Red; exit 2 }
    $c = Invoke-Child $node ('"{0}" "{1}" "{2}" "{3}" "{4}"' -f (Join-Path $PSScriptRoot 'metafn_env\editor_check.js'), $outJs, $wasm, $ext, (Split-Path -Parent $Exe)) $repo 300 $nodeEnv
    $seen = 0; $done = -1
    foreach ($line in ($c.Out -split "`r?`n")) {
        $f = $line -split "`t"
        if ($f[0] -eq 'CASE') { $seen++; Add-Score ('g' + $f[1]) ([int]($f[2] -eq 'ok')) 1 ('editor: ' + $f[3]) @($f[4] | Where-Object { $_ }) }
        elseif ($f[0] -eq 'DONE') { $done = [int]$f[1] }
    }
    if (($c.Exit -ne 0) -or ($done -ne $seen)) {
        Write-Host $c.Out; Write-Host $c.Err
        Write-Host "editor_check.js stopped (exit $($c.Exit), $seen case(s))" -ForegroundColor Red; exit 2
    }
}

Write-Host ''
$good = 0; $all = 0
foreach ($k in @(@($goals.Keys) + @($score.Keys | Where-Object { -not $goals.Contains($_) }))) {
    if (-not $score.Contains($k)) { continue }
    $good += $score[$k][0]; $all += $score[$k][1]
    Write-Host ('{0,3} / {1,-3} {2}' -f $score[$k][0], $score[$k][1], $(if ($goals.Contains($k)) { $goals[$k] } else { $k }))
}
Write-Host ('METAFN-ENV: {0} / {1}' -f $good, $all) -ForegroundColor $(if ($good -eq $all) { 'Green' } else { 'Yellow' })
if ($good -eq $all) { exit 0 } else { exit 1 }
