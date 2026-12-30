# metafn_syntax.ps1 — メタ関数の新しい構文の目標の試験（metafn_syntax_plan.md の 1-1）。
#
#   ./scripts/metafn_syntax.ps1              # 検体の「通った数 / 全部」と、旧構文の残る .ar / .in の数
#   ./scripts/metafn_syntax.ps1 -Reasons     # 外れた理由と、旧構文の残るファイルの一覧も出す
#   ./scripts/metafn_syntax.ps1 -Exe <exe>   # 別の exe（既定は target\release\arrow.exe）
#
# 検体は scripts/metafn_syntax/<群>/*.ar。書き方と判定は metafn_env.ps1 と同じ（`# wants:` など）。
#   define = `meta` / `pre` の定義、reflect = `reflect(..)`、decorator = `@`、names = 予約語でない語、old = 旧構文の案内
# 旧構文の数え方は、文字列とコメントを除いた行の正規表現（案内を確かめるテストだけは数えない）。
# 最後の行は `METAFN-SYNTAX: <通った数> / <全部>   old syntax: <数> file(s)`。全部通って残りが 0 なら exit 0、でなければ 1、
# 走らせられなければ 2。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param([string]$Exe = '', [switch]$Reasons, [int]$Jobs = 0)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

$out = & (Join-Path $PSScriptRoot 'metafn_env.ps1') -Exe $Exe -Root (Join-Path $PSScriptRoot 'metafn_syntax') -Reasons:$Reasons -Jobs $Jobs 6>&1
$code = $LASTEXITCODE
$out | ForEach-Object { Write-Host $_ }
$total = [regex]::Match(($out | Select-Object -Last 1 | Out-String), 'METAFN-ENV: (\d+) / (\d+)')
if (($code -gt 1) -or (-not $total.Success)) { exit 2 }

# 旧構文を確かめるファイル
$guides = '^scripts/metafn_syntax/old/|^(gate/lang/metafn|examples/basics)/metafn_old_\w+_error\.ar$'
$old = '\bexprconst\b|^\s*!\[?[A-Za-z_]|(^|[(,=\[{:!+]|\breturn|\bin)\s*\^\s*[A-Za-z_]'
$left = @()
foreach ($rel in @(& git -C $repo ls-files -co --exclude-standard -- '*.ar' '*.in' | Where-Object { $_ -notmatch $guides })) {
    $path = Join-Path $repo $rel
    if (-not (Test-Path -LiteralPath $path)) { continue }
    $text = [IO.File]::ReadAllText($path, [Text.Encoding]::UTF8)
    if ($text -notmatch 'exprconst|!|\^') { continue }
    foreach ($line in ($text -split "`r?`n")) {
        $bare = ($line -replace '"(\\.|[^"\\])*"|''(\\.|[^''\\])*''', '""') -replace '#.*$', ''
        if ($bare -match $old) { $left += $rel; break }
    }
}
if ($Reasons) { $left | ForEach-Object { Write-Host "  old syntax: $_" } }
$ok = ($code -eq 0) -and ($left.Count -eq 0)
Write-Host ('METAFN-SYNTAX: {0} / {1}   old syntax: {2} file(s)' -f $total.Groups[1].Value, $total.Groups[2].Value, $left.Count) -ForegroundColor $(if ($ok) { 'Green' } else { 'Yellow' })
if ($ok) { exit 0 } else { exit 1 }
