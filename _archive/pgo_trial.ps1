# layout_plan.md 1-3（2026-12-18）: PGO の試し。⚠ 採用しなかった（理由は _archive/README.md・layout_plan.md 1-3）。
# 記録用の exe を作り、gate/ と速度のベンチで記録を取り、記録ごとに exe を作る。
# 使い方: powershell -File _archive/pgo_trial.ps1 -Out <dir> [-Steps gen,train,merge,use]
#   gen: 記録用の exe（target/pgo_gen）・train: gate/ 全部（scan_examples）と speed_modes（区間・-Ops・-Micro）で記録
#   merge: gate.profdata（gate/ だけ）と all.profdata（全部）・use: 記録ごとに exe（target/pgo_use_*）を作り <dir> へ写す
#   llvm-profdata は rustup の llvm-tools（rustc と同じ LLVM）を使う: `rustup component add llvm-tools`
param(
    [string]$Out,
    [string]$Steps = 'gen,train,merge,use',
    [string]$Repo = (Split-Path -Parent $PSScriptRoot),
    [int]$LimitMin = 60
)
$ErrorActionPreference = 'Stop'
$stepList = @($Steps -split ',')   # ⚠ $steps と書くと型つきの引数 [string]$Steps と同じ変数になる
New-Item -ItemType Directory -Force $Out | Out-Null
$align = '-C llvm-args=-align-loops=32'   # ⚠ RUSTFLAGS を付けると .cargo/config.toml の rustflags は使われないので書き足す
$profdata = Get-ChildItem "$env:USERPROFILE\.rustup\toolchains" -Recurse -Filter llvm-profdata.exe | Select-Object -First 1 -ExpandProperty FullName
$raw = Join-Path $Out 'raw'
$genExe = Join-Path $Out 'gen.exe'

function Invoke-Bounded([string]$file, [string[]]$argv, [string]$dir, [string]$tag) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process $file -ArgumentList $argv -WorkingDirectory $dir -NoNewWindow -PassThru `
        -RedirectStandardOutput (Join-Path $Out "$tag.out") -RedirectStandardError (Join-Path $Out "$tag.err")
    if (-not $p.WaitForExit($LimitMin * 60000)) {
        taskkill /T /F /PID $p.Id | Out-Null
        throw "ABNORMAL TERMINATION: $tag exceeded $LimitMin min"
    }
    Write-Host ("{0}: {1:n0} s" -f $tag, $sw.Elapsed.TotalSeconds)
}
function Invoke-CargoRelease([string]$targetDir, [string]$flags, [string]$tag) {
    $env:CARGO_TARGET_DIR = $targetDir
    $env:RUSTFLAGS = $flags
    try { Invoke-Bounded 'cargo' @('build', '--release') $Repo $tag }
    finally { Remove-Item Env:CARGO_TARGET_DIR, Env:RUSTFLAGS -ErrorAction SilentlyContinue }
    $exe = Join-Path $targetDir 'release\arrow.exe'
    if (-not (Test-Path $exe)) { throw "build failed: $tag (see $tag.err)" }
    return $exe
}

if ($stepList -contains 'gen') {
    $tdir = Join-Path $Repo 'target\pgo_gen'
    $exe = Invoke-CargoRelease $tdir "$align -Cprofile-generate=$raw" 'build_gen'
    Copy-Item $exe $genExe -Force
}

if ($stepList -contains 'train') {
    New-Item -ItemType Directory -Force $raw | Out-Null
    # %4m: 同じ exe の記録を 4 つのファイルへ合わせながら書く（並列のプロセスでも壊れない・プロセスごとのファイルを作らない）
    $env:LLVM_PROFILE_FILE = Join-Path $raw 'gate_%4m.profraw'
    Invoke-Bounded 'powershell' @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $Repo 'scripts\scan_examples.ps1'),
        '-Exe', $genExe, '-SkipTestBuild', '-Fresh') $Repo 'train_gate'
    $env:LLVM_PROFILE_FILE = Join-Path $raw 'bench_%4m.profraw'
    foreach ($a in @(@(), @('-Ops'), @('-Micro'))) {
        $tag = 'train_bench' + ($a -join '')
        Invoke-Bounded 'powershell' (@('-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command',
            "& '$Repo\scripts\speed_modes.ps1' -Exe '$genExe' -Modes interp,native -Reps 2 -TimeoutSec 300 $($a -join ' ')")) $Repo $tag
    }
    Remove-Item Env:LLVM_PROFILE_FILE
}

if ($stepList -contains 'merge') {
    & $profdata merge -o (Join-Path $Out 'gate.profdata') (Get-ChildItem $raw -Filter 'gate_*.profraw').FullName
    # ⚠ raw/ には build script・proc-macro の記録（default_*.profraw・RUSTFLAGS がそれらにも効く）も落ちるので、名前で選ぶ
    #   （2026-12-18 の all.profdata はそれも混ぜていた。arrow.exe の関数とは名前が違うので結果には効かない）
    & $profdata merge -o (Join-Path $Out 'all.profdata') (Get-ChildItem $raw -Include 'gate_*.profraw', 'bench_*.profraw' -Path "$raw\*").FullName
    Get-ChildItem $Out -Filter '*.profdata' | ForEach-Object { Write-Host ("{0}: {1:n1} MB" -f $_.Name, ($_.Length / 1MB)) }
}

if ($stepList -contains 'use') {
    foreach ($name in 'gate', 'all') {
        $pd = Join-Path $Out "$name.profdata"
        $exe = Invoke-CargoRelease (Join-Path $Repo "target\pgo_use_$name") "$align -Cprofile-use=$pd" "build_use_$name"
        Copy-Item $exe (Join-Path $Out "pgo_$name.exe") -Force
    }
}
Write-Host 'PGO-DONE'
