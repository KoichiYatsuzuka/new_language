# release.ps1 -- raise the version, rebuild, tag, and deploy arrow.exe / the VSIX / ar_config.json.
#
#   ./scripts/release.ps1 -Version 0.4.1 [-Tag v0_4_1] [-DeployDir ..\Arrow] [-CommitTrailer '...']
#
# Steps (the `release` skill has the reasons and the traps):
#   0. examples cargo build --release, then scripts/check_examples.ps1: normal examples exit 0, *_error ones exit
#               non-zero (gate_speed_plan.md D-16). Stops before anything is changed.
#   1. bump    the version in Cargo.toml, crates/arrow-frontend/Cargo.toml, vscode-extension/package.json,
#               package-lock.json and make-vsix.ps1 (scripts/release_files.py bump; stops if any site moved)
#   2. build    cargo build --release -p arrow -p arrow-runtime -p arrow-launcher -p arrow-standalone (arrow.exe and, for
#               --standalone, arrow_runtime.dll / arrow_launcher.exe; full_compile_plan.md 3-6; for --standalone-exe, arrow_standalone_rt.lib; 6-7; for --bundle, arrow_standalone.exe; 4-1) and make-vsix.ps1 (arrow-<Version>.vsix)
#   3. commit   the bump and the new VSIX (the old VSIX is removed from git), on the current branch; no push
#   4. tag      an annotated tag on that commit
#   5. deploy   move <DeployDir>\{arrow.exe, arrow-<prev>.vsix, ar_config.json} (and arrow_runtime.dll /
#               arrow_launcher.exe / arrow_standalone_rt.lib / arrow_standalone.exe when there) to <DeployDir>\old\v<prev>\,
#               (targets\ and INSTALL.md, which release_published.py places, go there too)
#               then copy the new exe / DLL / launcher / VSIX and the deployed ar_config.json, with the sections it lacks added from
#               packaging/ar_config.json (scripts/release_files.py config; every script reads this file, so no development paths).
#               bridge\js_bridge.cjs is replaced too when it changed (the old one goes to old\v<prev>\bridge\).
#               lib\ (start.o, windows.lib) is made by scripts/platforms/windows_parts.py: with it, building a program needs clang + lld
#               but no Visual Studio / Windows SDK (full_compile_plan.md D-30; an old one goes to old\v<prev>\lib\).
#               third_party\ is (re)written: the notices of the Rust crates, the Rust standard library and typeshed inside arrow.exe
#               and the programs it builds (scripts/platforms/target_parts.py).
#   6. smoke    scripts/release_smoke.ps1 -ArrowDir <DeployDir>: the deployed exe runs a one-line script, and
#               --standalone builds it into a program that runs without arrow.exe
#   7. push tag git push <Remote> <Tag> -- the tag only, never a branch (-NoPushTag skips it).
#               Done last, so a failed build / deploy never publishes a tag.
#
# Re-running after a failure is safe: a step already done is skipped (version already raised and its VSIX
# committed / tag already on HEAD / tag already on the remote at the same commit); the backup folder is
# never overwritten. When only step 7 failed (network), run `git push <Remote> <Tag>` by hand.
#
# ASCII-only on purpose: PowerShell 5.1 reads BOM-less .ps1 as ANSI (Japanese text lives in release_files.py).

param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$Tag,
    [string]$DeployDir,
    # Version of the files now in $DeployDir (taken from its arrow-<v>.vsix when omitted).
    [string]$PrevVersion,
    # Appended to the commit message (e.g. a Co-Authored-By line).
    [string]$CommitTrailer = '',
    # Remote the tag is pushed to (step 7).
    [string]$Remote = 'origin',
    # Skip step 7 (leave the tag local).
    [switch]$NoPushTag,
    # Examples allowed to fail the step-0 check (known to fail on this machine only; e.g. a missing crate).
    [string[]]$AllowExampleFailures = @(),
    [int]$TimeoutSec = 3600
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Tag)       { $Tag = 'v' + ($Version -replace '\.', '_') }
if (-not $DeployDir) { $DeployDir = Join-Path (Split-Path -Parent $repo) 'Arrow' }
$DeployDir = [System.IO.Path]::GetFullPath($DeployDir)
$helper = Join-Path $PSScriptRoot 'release_files.py'
$vsixRel = "vscode-extension/arrow-$Version.vsix"
$vsix = Join-Path $repo $vsixRel
$exe  = Join-Path $repo 'target\release\arrow.exe'
# --standalone copies the first two from next to arrow.exe (full_compile_plan.md 3-4) and --bundle appends the program to a copy of the
# third (4-1); they are deployed with it.
# Not required in the deploy folder before the first release that ships them (moved to the backup only when there).
$runtimeFiles = @('arrow_runtime.dll', 'arrow_launcher.exe', 'arrow_standalone_rt.lib', 'arrow_standalone.exe')
$cargoBuild = 'build --release -p arrow -p arrow-runtime -p arrow-launcher -p arrow-standalone'
# lib\ next to the deployed arrow.exe: what programs are linked with, so a user needs clang + lld but no Visual Studio / Windows SDK
# (full_compile_plan.md D-30). The C code inside the shipped static library must not call VC++'s own helper functions, which lib\ does not
# have: the flags come from windows_parts.py and reach the C compiler through these variables (both cargo builds below).
$libFiles = @('lib\start.o', 'lib\windows.lib')
$windowsParts = Join-Path $PSScriptRoot 'platforms\windows_parts.py'
$cFlags = (& python -X utf8 $windowsParts c-flags x86_64)
if ($LASTEXITCODE -ne 0 -or -not $cFlags) { throw "$windowsParts c-flags failed" }
$env:CFLAGS_x86_64_pc_windows_msvc = $cFlags
$env:CXXFLAGS_x86_64_pc_windows_msvc = $cFlags

if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "-Version must look like 0.4.1 (got '$Version')" }

function Step([string]$text) { Write-Host "== $text" -ForegroundColor Cyan }

# Run a native command with the console inherited, killing its tree when it exceeds the limit.
function Invoke-Limited([string]$file, [string]$argLine, [string]$workDir = $repo) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $file
    $psi.Arguments = $argLine
    $psi.WorkingDirectory = $workDir
    $psi.UseShellExecute = $false
    $p = [System.Diagnostics.Process]::Start($psi)
    if (-not $p.WaitForExit($TimeoutSec * 1000)) {
        & taskkill /T /F /PID $p.Id 2>&1 | Out-Null
        Write-Host ("ABNORMAL TERMINATION: '{0} {1}' did not finish in {2} s (killed)" -f $file, $argLine, $TimeoutSec) -ForegroundColor Red
        exit 2
    }
    $p.WaitForExit()
    if ($p.ExitCode -ne 0) { throw "'$file $argLine' failed (exit $($p.ExitCode))" }
}

# (Not named `Git`: PowerShell names are case-insensitive, so it would hijack every `& git ...` below.)
function Invoke-Git([string]$argLine) { Invoke-Limited 'git' $argLine }

# Same, but capture stdout+stderr (returned with the exit code) instead of showing them.
function Invoke-Captured([string]$file, [string]$argLine, [string]$workDir = $repo) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $file
    $psi.Arguments = $argLine
    $psi.WorkingDirectory = $workDir
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    $p = [System.Diagnostics.Process]::Start($psi)
    $oTask = $p.StandardOutput.ReadToEndAsync()
    $eTask = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit($TimeoutSec * 1000)) {
        & taskkill /T /F /PID $p.Id 2>&1 | Out-Null
        Write-Host ("ABNORMAL TERMINATION: '{0} {1}' did not finish in {2} s (killed)" -f $file, $argLine, $TimeoutSec) -ForegroundColor Red
        exit 2
    }
    $p.WaitForExit()
    return @{ Out = $oTask.Result; Err = $eTask.Result; Code = $p.ExitCode }
}

# True when <path> is in the HEAD commit (ls-tree: no stderr, which PS 5.1 would turn into an error).
function In-Head([string]$path) { return [bool](& git ls-tree --name-only HEAD -- $path) }

function Read-CargoVersion {
    $t = [System.IO.File]::ReadAllText((Join-Path $repo 'Cargo.toml'), [System.Text.Encoding]::UTF8)
    $m = [regex]::Match($t, 'name = "arrow"\r?\nversion = "([^"]+)"')
    if (-not $m.Success) { throw 'Cargo.toml: the [package] version line of "arrow" was not found' }
    return $m.Groups[1].Value
}

# ---------------------------------------------------------------- preconditions
Step 'preconditions'
Push-Location $repo
try {
    $dirty = & git status --porcelain
    if ($dirty) { $dirty | ForEach-Object { Write-Host "  $_" }; throw 'the working tree is not clean (commit or stash first)' }

    if (-not (Test-Path $DeployDir)) { throw "deploy folder not found: $DeployDir" }
    if (-not $PrevVersion) {
        $old = @(Get-ChildItem $DeployDir -Filter 'arrow-*.vsix' -File)
        if ($old.Count -ne 1) { throw "cannot tell the deployed version: $($old.Count) arrow-*.vsix in $DeployDir (pass -PrevVersion)" }
        $PrevVersion = $old[0].BaseName.Substring('arrow-'.Length)
    }
    if ($PrevVersion -eq $Version) { throw "$DeployDir already holds arrow-$Version.vsix" }
    $backup = Join-Path $DeployDir "old\v$PrevVersion"
    if ((Test-Path $backup) -and @(Get-ChildItem $backup -Force).Count -gt 0) {
        throw "backup folder already has files: $backup (never overwritten; move it away first)"
    }
    foreach ($f in @('arrow.exe', "arrow-$PrevVersion.vsix", 'ar_config.json')) {
        if (-not (Test-Path (Join-Path $DeployDir $f))) { throw "deployed file missing: $DeployDir\$f" }
    }

    & git rev-parse -q --verify "refs/tags/$Tag" | Out-Null
    $tagExists = ($LASTEXITCODE -eq 0)
    $head = (& git rev-parse HEAD).Trim()
    if ($tagExists) {
        $tagged = (& git rev-parse "$Tag^{commit}").Trim()
        if ($tagged -ne $head) { throw "tag $Tag already exists on $tagged (HEAD is $head)" }
    }

    if (-not $NoPushTag) {
        # `git remote` lists names on stdout only (a failing `get-url` writes stderr, which PS 5.1 turns into an error).
        if (@(& git remote) -notcontains $Remote) { throw "remote '$Remote' not found (pass -Remote, or -NoPushTag)" }
    }

    $current = Read-CargoVersion
    Write-Host "  repo version $current -> $Version, deployed $PrevVersion, tag $Tag, deploy to $DeployDir"
    Write-Host "  branch $((& git branch --show-current).Trim())"

    # ------------------------------------------------------------ 0. examples
    # gate_speed_plan.md D-16 / 5-4: examples/ (the user-facing samples) is not in the every-time gates, which look at
    # gate/ only. Check it once per release: normal examples exit 0, *_error examples exit non-zero
    # (scripts/check_examples.ps1). Done BEFORE the bump, so a failure leaves nothing to undo; the current source is
    # built first (a no-op when target/release is up to date). Pass -AllowExampleFailures name1,name2 only for an
    # example known to fail on this machine (say why in the release notes).
    Step 'check examples/ (scripts/check_examples.ps1)'
    Invoke-Limited 'cargo' $cargoBuild
    $allowArg = if ($AllowExampleFailures.Count -gt 0) { '-Allow ' + ($AllowExampleFailures -join ',') } else { '' }
    Invoke-Limited 'powershell' ('-NoProfile -ExecutionPolicy Bypass -File "{0}" {1}' -f (Join-Path $PSScriptRoot 'check_examples.ps1'), $allowArg)

    # ------------------------------------------------------------ 1. bump
    $bumped = $false
    if ($current -ne $Version) {
        if ($tagExists) { throw "tag $Tag exists but the version is still $current" }
        Step "bump $current -> $Version"
        Invoke-Limited 'python' ('-X utf8 "{0}" bump "{1}" {2} {3}' -f $helper, $repo, $current, $Version)
        $bumped = $true
    } else {
        Step "version is already $Version (bump skipped)"
        if (-not (In-Head $vsixRel)) { throw "version is already $Version but $vsixRel is not committed; build and commit it, then re-run" }
    }

    # ------------------------------------------------------------ 2. build
    Step "cargo $cargoBuild"
    Invoke-Limited 'cargo' $cargoBuild
    foreach ($f in @('arrow.exe') + $runtimeFiles) {
        $p = Join-Path $repo "target\release\$f"
        if (-not (Test-Path $p)) { throw "$f not produced: $p" }
    }

    if ($bumped) {
        Step 'make-vsix.ps1'
        Invoke-Limited 'powershell' ('-NoProfile -ExecutionPolicy Bypass -File "{0}"' -f (Join-Path $repo 'vscode-extension\make-vsix.ps1'))
        if (-not (Test-Path $vsix)) { throw "VSIX not produced: $vsix" }

        # ------------------------------------------------------------ 3. commit
        Step 'commit'
        $oldVsix = "vscode-extension/arrow-$current.vsix"
        if (In-Head $oldVsix) { Invoke-Git "rm -q `"$oldVsix`"" }
        Invoke-Git 'add -u'
        Invoke-Git "add `"$vsixRel`""
        $msg = Join-Path ([System.IO.Path]::GetTempPath()) "arrow_release_msg_$Version.txt"
        $trailerArg = if ($CommitTrailer) { '"' + ($CommitTrailer -replace '"', '\"') + '"' } else { '' }
        Invoke-Limited 'python' ('-X utf8 "{0}" message "{1}" {2} {3} "{4}" {5}' -f $helper, $msg, $PrevVersion, $Version, $DeployDir, $trailerArg)
        Invoke-Git "commit -q -F `"$msg`""
        Remove-Item $msg
        & git log --oneline -1
    }

    # ------------------------------------------------------------ 4. tag
    $head = (& git rev-parse HEAD).Trim()
    if (-not $tagExists) {
        Step "tag $Tag"
        Invoke-Git "tag -a $Tag -m `"Arrow $Version`""
    } else {
        Step "tag $Tag already on HEAD (skipped)"
    }
} finally { Pop-Location }

# ---------------------------------------------------------------- 5. deploy
Step "back up $PrevVersion -> $backup"
New-Item -ItemType Directory -Force $backup | Out-Null
foreach ($f in @('arrow.exe', "arrow-$PrevVersion.vsix", 'ar_config.json')) {
    Move-Item (Join-Path $DeployDir $f) (Join-Path $backup $f)
    Write-Host "  moved $f"
}
foreach ($f in $runtimeFiles) {
    if (Test-Path (Join-Path $DeployDir $f)) {
        Move-Item (Join-Path $DeployDir $f) (Join-Path $backup $f)
        Write-Host "  moved $f"
    } else {
        Write-Host "  $f was not deployed yet (nothing to move)"
    }
}
# What release_published.py placed for the previous version: the parts in targets\ are refused by a newer arrow, so they do not stay.
foreach ($f in @('targets', 'INSTALL.md')) {
    if (Test-Path (Join-Path $DeployDir $f)) {
        Move-Item (Join-Path $DeployDir $f) (Join-Path $backup $f)
        Write-Host "  moved $f"
    }
}
foreach ($f in $libFiles) {
    if (Test-Path (Join-Path $DeployDir $f)) {
        New-Item -ItemType Directory -Force (Join-Path $backup 'lib') | Out-Null
        Move-Item (Join-Path $DeployDir $f) (Join-Path $backup $f)
        Write-Host "  moved $f"
    }
}
# std_lib/ (the standard library) belongs to the exe next to it, so it moves and is replaced as a whole.
if (Test-Path (Join-Path $DeployDir 'std_lib')) {
    Move-Item (Join-Path $DeployDir 'std_lib') (Join-Path $backup 'std_lib')
    Write-Host '  moved std_lib'
} else {
    Write-Host '  std_lib was not deployed yet (nothing to move)'
}

Step "deploy $Version -> $DeployDir"
Copy-Item $exe  (Join-Path $DeployDir 'arrow.exe')
Copy-Item $vsix (Join-Path $DeployDir "arrow-$Version.vsix")
$pairs = @(@($exe, 'arrow.exe'), @($vsix, "arrow-$Version.vsix"))
foreach ($f in $runtimeFiles) {
    $src = Join-Path $repo "target\release\$f"
    Copy-Item $src (Join-Path $DeployDir $f)
    $pairs += , @($src, $f)
}
Invoke-Limited 'python' ('-X utf8 "{0}" config "{1}" "{2}" "{3}"' -f $helper, (Join-Path $repo 'packaging\ar_config.json'), (Join-Path $backup 'ar_config.json'), (Join-Path $DeployDir 'ar_config.json'))
foreach ($pair in $pairs) {
    $a = (Get-FileHash $pair[0]).Hash; $b = (Get-FileHash (Join-Path $DeployDir $pair[1])).Hash
    if ($a -ne $b) { throw "copy mismatch: $($pair[1])" }
    Write-Host "  copied $($pair[1])"
}

Invoke-Limited 'python' ('-X utf8 "{0}" libs x86_64 "{1}" "{2}"' -f $windowsParts, (Join-Path $DeployDir 'lib'), (Join-Path $DeployDir 'arrow_standalone_rt.lib'))
foreach ($f in $libFiles) {
    if (-not (Test-Path (Join-Path $DeployDir $f))) { throw "$f was not made in $DeployDir" }
    Write-Host "  made $f"
}

Invoke-Limited 'python' ('-X utf8 "{0}" std_lib "{1}" "{2}"' -f $helper, $repo, $DeployDir)

$bridgeSrc = Join-Path $repo 'bridge\js_bridge.cjs'
$bridgeDst = Join-Path $DeployDir 'bridge\js_bridge.cjs'
if ((Test-Path $bridgeDst) -and ((Get-FileHash $bridgeSrc).Hash -ne (Get-FileHash $bridgeDst).Hash)) {
    New-Item -ItemType Directory -Force (Join-Path $backup 'bridge') | Out-Null
    Move-Item $bridgeDst (Join-Path $backup 'bridge\js_bridge.cjs')
    Copy-Item $bridgeSrc $bridgeDst
    Write-Host '  bridge\js_bridge.cjs changed: replaced (old one backed up)'
} else {
    Write-Host '  bridge\js_bridge.cjs unchanged'
}

# arrow.exe contains Rust crates, the Rust standard library and type stubs generated from typeshed (stubs/generated/,
# pandas_import_plan.md 1-6); their licenses ask for the notices to ship with it (full_compile_plan.md 8-3).
$thirdParty = Join-Path $DeployDir 'third_party'
New-Item -ItemType Directory -Force $thirdParty | Out-Null
Invoke-Limited 'python' ('-X utf8 "{0}" third-party x86_64-pc-windows-msvc "{1}"' -f (Join-Path $PSScriptRoot 'platforms\target_parts.py'), $thirdParty)
Write-Host '  third_party\LICENSE-arrow.txt, THIRD_PARTY.txt and COPYRIGHT-rust-library.html written'

# ---------------------------------------------------------------- 6. smoke
Step 'smoke run of the deployed exe and of a --standalone program (scripts/release_smoke.ps1)'
Invoke-Limited 'powershell' ('-NoProfile -ExecutionPolicy Bypass -File "{0}" -ArrowDir "{1}"' -f (Join-Path $PSScriptRoot 'release_smoke.ps1'), $DeployDir)

# ---------------------------------------------------------------- 7. push the tag
if ($NoPushTag) {
    Step "push tag skipped (-NoPushTag): git push $Remote $Tag when wanted"
} else {
    Step "push tag $Tag -> $Remote"
    $local = (& git -C $repo rev-parse "$Tag^{commit}").Trim()
    $r = Invoke-Captured 'git' "ls-remote --tags $Remote refs/tags/$Tag^{}"
    if ($r.Code -ne 0) { Write-Host $r.Err -ForegroundColor Red; throw "git ls-remote $Remote failed (exit $($r.Code)); push by hand: git push $Remote $Tag" }
    $remoteCommit = ($r.Out.Trim() -split '\s+')[0]
    if ($remoteCommit -eq $local) {
        Write-Host "  already on $Remote at $local (skipped)"
    } elseif ($remoteCommit) {
        throw "tag $Tag already exists on $Remote at $remoteCommit (local $local); not overwritten"
    } else {
        Invoke-Git "push $Remote refs/tags/${Tag}:refs/tags/$Tag"
        Write-Host "  pushed (branches are NOT pushed)"
    }
}

Write-Host ''
Write-Host "released $Version (tag $Tag) to $DeployDir; previous files in $backup" -ForegroundColor Green
Write-Host 'branches are NOT pushed (git push when wanted)'
Write-Host "when GitHub Releases has $Version (about 40 minutes): python -X utf8 scripts/release_published.py $Version --deploy `"$DeployDir`""
