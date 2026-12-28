# gate_worktree.ps1 — **ステージした内容だけ**を別の作業ツリーでビルドし、ゲートを通す。待つ間、手元のツリーでは次のタスクを編集できる。
#
#   git add <このタスクのファイル>
#   ./scripts/gate_worktree.ps1                 # 裏で走らせる（全部で約 10 分・初回はビルドのぶん長い）
#   （手元では次のタスクを編集し、ステージしてもよい。試しているのは始めたときの tree）
#   `GATE-WORKTREE: OK <tree>` を見てから、その tree をコミットにする（index と手元のファイルは動かない）:
#   git update-ref HEAD $(git commit-tree <tree> -p HEAD -F <文面のファイル>)
#
#   -Tree <tree>     # ステージした内容でなく、前に `git write-tree` で控えた tree を試す（タスクを続けて試すとき）
#   -Path <dir>      # 作業ツリーの置き場（既定は リポジトリの隣の nl_gate。無ければ作る。このスクリプト専用で、中の変更は捨てる）
#   -Skip <名前,..>  # 飛ばす段: wasm（wasm のビルドと、それを使う compare_wasm / metafn_env の拡張の側）・repl
#
# 走らせるもの: structure_check → release の exe と wasm のビルド（並べて）→ gates_every_time → 単体テスト（cargo test --lib）・
# repl_session・stale_doc_refs・compare_wasm_frontend・metafn_env（metafn_env は通った数を出すだけで、合否に入れない）。
# 出力は <作業ツリー>\target\gate_worktree\<段>.txt。最後の行は `GATE-WORKTREE: OK <tree>`（tree はステージした内容の `git write-tree`）。
# 1 つでも落ちたら `GATE-WORKTREE: FAILED <段>` で exit 1。時間切れは exit 2。
# ⚠ 作業ツリーの vscode-extension\node_modules は手元のものへのジャンクション。作業ツリーを消すときは、先にこれを `cmd /c rmdir` で外す
#   （そのまま中身ごと消すと、手元の node_modules が消える）。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param([string]$Tree = '', [string]$Path = '', [string[]]$Skip = @(), [int]$TimeoutSec = 3600)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Path) { $Path = Join-Path (Split-Path -Parent $repo) 'nl_gate' }
$clock = [Diagnostics.Stopwatch]::StartNew()

function Invoke-GitHere {
    # ⚠ git は進み具合を stderr に書く。'Stop' のままだと PS 5.1 がそれを例外にする
    $prev = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $out = & git @args 2>$null
    $code = $LASTEXITCODE; $ErrorActionPreference = $prev
    if ($code -ne 0) { Write-Host "git $args failed (exit $code)" -ForegroundColor Red; exit 2 }
    return $out
}

# ── ステージした内容を、ブランチに載せないコミットにして取り出す ──────────────────────────────
$tree = if ($Tree) { $Tree } else { Invoke-GitHere -C $repo write-tree }
$commit = Invoke-GitHere -C $repo commit-tree $tree -p HEAD -m 'gate_worktree snapshot'
$mark = Join-Path $Path 'target\gate_worktree'
if (-not (Test-Path -LiteralPath $Path)) {
    $null = Invoke-GitHere -C $repo worktree add --detach $Path $commit
    $null = New-Item -ItemType Directory -Force $mark
} elseif (Test-Path -LiteralPath $mark) {
    $null = Invoke-GitHere -C $Path reset --hard $commit
} else {
    # ほかの用途の作業ツリーの変更を捨てないため
    Write-Host "$Path exists and was not made by this script" -ForegroundColor Red; exit 2
}
Get-ChildItem -LiteralPath $mark -Filter *.txt | Remove-Item -Force
# git で追跡しないがビルドに要るもの（版の固定と、機械ごとの設定）
foreach ($f in @('Cargo.lock', 'crates\arrow-frontend\Cargo.lock', '.cargo\config.toml')) {
    $src = Join-Path $repo $f; $dst = Join-Path $Path $f
    if (Test-Path -LiteralPath $src) {
        if ((-not (Test-Path -LiteralPath $dst)) -or ((Get-FileHash $src).Hash -ne (Get-FileHash $dst).Hash)) { Copy-Item -LiteralPath $src $dst -Force }
    }
}
$modules = Join-Path $Path 'vscode-extension\node_modules'
if (-not (Test-Path -LiteralPath $modules)) {
    $null = New-Item -ItemType Junction -Path $modules -Value (Join-Path $repo 'vscode-extension\node_modules')
}
Write-Host ("gate_worktree: tree {0} in {1}" -f $tree, $Path) -ForegroundColor Cyan

# ── 段を走らせる ─────────────────────────────────────────────────────────────────────────────
function Start-Step([string]$Name, [string]$Command, [string]$Dir = $Path) {
    $log = Join-Path $mark "$Name.txt"
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $env:ComSpec
    $psi.Arguments = '/d /c "' + $Command + ' <NUL >"' + $log + '" 2>&1"'
    $psi.WorkingDirectory = $Dir; $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    return [pscustomobject]@{ Name = $Name; Log = $log; P = [Diagnostics.Process]::Start($psi); Sw = [Diagnostics.Stopwatch]::StartNew() }
}
function Get-ScriptCommand([string]$Script) { return 'powershell -NoProfile -ExecutionPolicy Bypass -File scripts\' + $Script }

$failed = @()
# 段を待ち、落ちた段を $failed に足す。$Info の段は最後の行だけ見せて合否に入れない
function Wait-Steps($Steps, [string[]]$Info = @()) {
    foreach ($s in $Steps) {
        $left = [int][Math]::Max(1000, ($TimeoutSec * 1000) - $clock.ElapsedMilliseconds)
        if (-not $s.P.WaitForExit($left)) {
            foreach ($x in $Steps) { if (-not $x.P.HasExited) { & taskkill /T /F /PID $x.P.Id *> $null } }
            Write-Host "ABNORMAL TERMINATION: '$($s.Name)' did not finish in $TimeoutSec s (killed)" -ForegroundColor Red
            exit 2
        }
        $last = [IO.File]::ReadAllLines($s.Log) | Where-Object { $_.Trim() } | Select-Object -Last 1
        $ok = $s.P.ExitCode -eq 0
        $what = if ($Info -contains $s.Name) { 'info' } elseif ($ok) { 'ok' } else { 'FAILED' }
        Write-Host ('  {0,-7}{1,-16}{2,6:N0} s  {3}' -f $what, $s.Name, $clock.Elapsed.TotalSeconds, $last) -ForegroundColor $(if ($what -eq 'FAILED') { 'Red' } else { 'Gray' })
        if ($what -eq 'FAILED') { $script:failed += $s.Name }
    }
}
function Stop-IfFailed {
    if ($script:failed.Count) { Write-Host ("GATE-WORKTREE: FAILED {0} (logs: {1})" -f ($script:failed -join ', '), $mark) -ForegroundColor Red; exit 1 }
}

Wait-Steps @(Start-Step 'structure' (Get-ScriptCommand 'structure_check.ps1'))
Stop-IfFailed
$withWasm = $Skip -notcontains 'wasm'
$wasmDir = Join-Path $Path 'target\metafn_env\wasm'
$steps = @(Start-Step 'build_exe' 'cargo build --release')
if ($withWasm) {
    $steps += Start-Step 'build_wasm' ('cargo build --release --target wasm32-unknown-unknown --target-dir "' + $wasmDir + '"') (Join-Path $Path 'crates\arrow-frontend')
}
Wait-Steps $steps
Stop-IfFailed
Wait-Steps @(Start-Step 'every_time' (Get-ScriptCommand 'gates_every_time.ps1'))
# ⚠ ここからは .arc を作り直さないものだけなので並べてよい（compare_wasm は gate/ の .arc を読む）
$steps = @(Start-Step 'stale_refs' (Get-ScriptCommand 'stale_doc_refs.ps1'))
# 毎回のゲートは単体テストのビルドだけを見る。ビルドは済んでいるので、走らせるのは十数秒
# 本物の DxLib.h は git で追跡していないので、この作業ツリーには無い（このテストは手元の cargo test が走らせる）
$steps += Start-Step 'unit_tests' 'cargo test --lib -- --skip test_real_dxlib_header_structs'
if ($Skip -notcontains 'repl') { $steps += Start-Step 'repl' (Get-ScriptCommand 'repl_session.ps1') }
if ($withWasm) { $steps += Start-Step 'compare_wasm' (Get-ScriptCommand ('compare_wasm_frontend.ps1 -Wasm "' + $wasmDir + '\wasm32-unknown-unknown\release\arrow_frontend.wasm"')) }
$steps += Start-Step 'metafn_env' (Get-ScriptCommand $(if ($withWasm) { 'metafn_env.ps1 -Reasons' } else { 'metafn_env.ps1 -Reasons -CliOnly' }))
Wait-Steps $steps -Info @('metafn_env')
Stop-IfFailed
Write-Host ("GATE-WORKTREE: OK {0} ({1:N0} s)" -f $tree, $clock.Elapsed.TotalSeconds) -ForegroundColor Green
exit 0
