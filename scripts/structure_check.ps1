# structure_check.ps1 — ソースの大きさ・重複・ディレクトリ間の結合を数え、上限と照らす（structure_plan.md 1-2・約 10 秒）。
#
#   ./scripts/structure_check.ps1            # 上限を超えたもの・例外より増えたものがあれば exit 1
#   ./scripts/structure_check.ps1 -Update    # 減った分だけ例外の上限を下げ、要らない例外を消す
#   ./scripts/structure_check.ps1 -Pairs     # 重複の組（行数・2 つの場所）
#   ./scripts/structure_check.ps1 -Edges     # ディレクトリの間の参照の数。-From type_check -To parser で参照の場所
#
# 上限: ファイル 1000 行・関数 200 行・型（定義と impl の合計）500 行・重複（8 行以上の完全一致）0・循環 0。数え方は
# structure_check/check.py の先頭。超えてよいものは structure_check/exceptions.json に上限と理由を書く。
# ⚠ -Update は上限を下げるだけ。新しい例外を足すこと・上限を上げることは、理由を書いて手で行う。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること。
param([switch]$Update, [switch]$Pairs, [switch]$Edges, [string]$From = '', [string]$To = '')

$repo = Split-Path -Parent $PSScriptRoot
$argv = @((Join-Path $PSScriptRoot 'structure_check\check.py'))
if ($Update) { $argv += '--update' }
if ($Pairs) { $argv += '--pairs' }
if ($Edges) { $argv += '--edges'; if ($From -ne '' -and $To -ne '') { $argv += @($From, $To) } }
$prev = [Console]::OutputEncoding
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Push-Location $repo
try { & python @argv; $code = $LASTEXITCODE } finally { Pop-Location; [Console]::OutputEncoding = $prev }
exit $code
