# standalone_core.ps1 — VM の無い exe（`crates/arrow-core` をリンクした `arrow_standalone_core.exe`）で、単独のプログラムが動くかを数える
# （full_compile_plan.md 6-3。目標 3 の完了条件までの進み具合。6-5 で配る exe と DLL が arrow-core になるまで使う）。
#
# `arrow.exe` と、名前を `arrow_standalone.exe` に変えた `arrow_standalone_core.exe` を target/standalone_core/ に並べ、
# `standalone_gate.ps1 -Goal 2` をその `arrow.exe` で走らせる（`--standalone-exe` は隣の `arrow_standalone.exe` にモジュールを付ける）。
# ⚠ ビルドの識別子は VM の有無で変わらない（`build.rs`）ので、`arrow.exe` は VM の無い exe を受け付ける。
#   exe が同じなら基準の結果（gate/ の保存）もそのまま使える（保存は exe のハッシュごと）。
#
# 使い方:
#   ./scripts/standalone_core.ps1                  # ビルドして、全部を数える
#   ./scripts/standalone_core.ps1 -SkipBuild -Only 'lang\\basics\\'
#   ./scripts/standalone_core.ps1 -Min 635 -MinPython 143
# exit と最後の行は `standalone_gate.ps1` と同じ。ビルドできない・VM のコードが入っているときは exit 2。
# ⚠ このファイルは日本語コメントを含むので UTF-8 BOM 付きで保存すること（PS5.1 は BOM 無しを ANSI で読む）。
param(
    [string]$Only = '',
    [int]$Min = -1,
    [int]$MinPython = -1,
    [int]$Jobs = 0,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$release = Join-Path $repo 'target\release'

if (-not $SkipBuild) {
    Push-Location $repo
    try {
        $ErrorActionPreference = 'Continue'
        cargo build --release -p arrow -p arrow-standalone --features arrow-standalone/core
        $code = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'
    }
    finally { Pop-Location }
    if ($code -ne 0) { Write-Host 'STANDALONE-CORE: the build failed' -ForegroundColor Red; exit 2 }
}
$core = Join-Path $release 'arrow_standalone_core.exe'
if (-not (Test-Path $core)) { Write-Host "not built: $core (run without -SkipBuild)" -ForegroundColor Red; exit 2 }

# VM のコンパイラだけが持つ文字列（`src/vm/compiler/entry.rs` の診断の環境変数の名前）が無いことを見る。同じ文字列が `arrow.exe` に在ることも確かめる
# （文面を変えたときに、何も見ない確かめにならないように）。
$marker = 'AR_VM_DUMP'
function Test-Marker([string]$Path) {
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($Path))
    return $text.Contains($marker)
}
if (-not (Test-Marker (Join-Path $release 'arrow.exe'))) { Write-Host "'$marker' is not in arrow.exe; choose another marker of the VM" -ForegroundColor Red; exit 2 }
if (Test-Marker $core) { Write-Host "$core contains the VM ('$marker')" -ForegroundColor Red; exit 2 }

$dir = Join-Path $repo 'target\standalone_core'
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item -LiteralPath (Join-Path $release 'arrow.exe') -Destination (Join-Path $dir 'arrow.exe')
Copy-Item -LiteralPath $core -Destination (Join-Path $dir 'arrow_standalone.exe')
Write-Host ('STANDALONE-CORE: {0:N1} MB without the VM, {1:N1} MB with it' -f ((Get-Item $core).Length / 1MB), ((Get-Item (Join-Path $release 'arrow_standalone.exe')).Length / 1MB))

$gateArgs = @{ Goal = 2; Exe = (Join-Path $dir 'arrow.exe'); Min = $Min; MinPython = $MinPython; Jobs = $Jobs }
if ($Only) { $gateArgs.Only = $Only }
& (Join-Path $PSScriptRoot 'standalone_gate.ps1') @gateArgs
exit $LASTEXITCODE
