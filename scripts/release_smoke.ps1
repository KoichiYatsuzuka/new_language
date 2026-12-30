# release_smoke.ps1 -- smoke run of a deployed (or built) Arrow folder: step 6 of release.ps1.
#
#   ./scripts/release_smoke.ps1 [-ArrowDir ..\Arrow]     # default: target\release
#
# 1. arrow.exe runs a one-line script written next to it (prints 3).
# 2. arrow.exe --standalone builds that script into a folder under %TEMP%, and the program made there
#    (<name>.exe = arrow_launcher.exe + arrow_runtime.dll, full_compile_plan.md 3-4) prints 3 with PATH narrowed to
#    System32 (no arrow.exe, no .ar). This catches a deploy folder whose arrow_runtime.dll / arrow_launcher.exe are
#    missing or come from another build (--standalone refuses them).
# 3. arrow.exe --standalone-exe builds it into a second folder as one exe (the modules linked with arrow_standalone_rt.lib,
#    full_compile_plan.md 6-7), which prints 3 alone in that folder, PATH narrowed the same way. This catches a missing
#    or stale arrow_standalone_rt.lib.
# 4. arrow.exe --bundle packs the folder of step 2 into one exe (arrow_standalone.exe + the modules, full_compile_plan.md
#    4-1), which prints 3 too. This catches a missing or stale arrow_standalone.exe.
# 5. arrow.exe runs a script in the temporary folder that imports std_lib (the standard library next to arrow.exe,
#    metafn_env_plan.md 6-2), which prints 3. This catches a deploy folder without std_lib/.
# The script and the temporary folder are removed afterwards. Last line: RELEASE-SMOKE: ok; exit 1 on a failure.
#
# ASCII-only on purpose (see release.ps1).

param([string]$ArrowDir = '', [int]$TimeoutSec = 600)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $ArrowDir) { $ArrowDir = Join-Path $repo 'target\release' }
$ArrowDir = [System.IO.Path]::GetFullPath($ArrowDir)
$exe = Join-Path $ArrowDir 'arrow.exe'
if (-not (Test-Path $exe)) { Write-Host "arrow.exe not found: $exe" -ForegroundColor Red; exit 1 }

# Run a program, capturing stdout+stderr; $env = $null keeps the parent's environment.
function Invoke-Smoke([string]$file, [string]$argLine, [string]$workDir, $envVars) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $file
    $psi.Arguments = $argLine
    $psi.WorkingDirectory = $workDir
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    if ($null -ne $envVars) {
        $psi.EnvironmentVariables.Clear()
        foreach ($k in $envVars.Keys) { $psi.EnvironmentVariables[$k] = [string]$envVars[$k] }
    }
    $p = [System.Diagnostics.Process]::Start($psi)
    $oTask = $p.StandardOutput.ReadToEndAsync()
    $eTask = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit($TimeoutSec * 1000)) {
        & taskkill /T /F /PID $p.Id 2>&1 | Out-Null
        throw "'$file $argLine' did not finish in $TimeoutSec s (killed)"
    }
    $p.WaitForExit()
    return @{ Out = $oTask.Result; Err = $eTask.Result; Code = $p.ExitCode }
}

function Assert-Three($r, [string]$what) {
    if ($r.Code -ne 0 -or $r.Out.Trim() -ne '3') {
        Write-Host $r.Out
        Write-Host $r.Err -ForegroundColor Red
        throw "$what failed (exit $($r.Code))"
    }
    Write-Host "  ok: $what printed 3"
}

$stem = '__release_smoke'
$smoke = Join-Path $ArrowDir "$stem.ar"
$out = Join-Path ([System.IO.Path]::GetTempPath()) ("arrow_release_smoke_{0}" -f $PID)
try {
    [System.IO.File]::WriteAllText($smoke, "let x: int = 1 + 2`nprint(x)`n", (New-Object System.Text.UTF8Encoding($false)))
    Assert-Three (Invoke-Smoke $exe ('"{0}"' -f $smoke) $ArrowDir $null) 'arrow.exe'

    if (Test-Path $out) { Remove-Item -Recurse -Force $out }
    $b = Invoke-Smoke $exe ('--standalone "{0}" -o "{1}"' -f $smoke, $out) $ArrowDir $null
    if ($b.Code -ne 0) { Write-Host $b.Out; Write-Host $b.Err -ForegroundColor Red; throw "arrow.exe --standalone failed (exit $($b.Code))" }
    $sys32 = Join-Path $env:SystemRoot 'System32'
    $narrow = @{ SystemRoot = $env:SystemRoot; windir = $env:SystemRoot; SystemDrive = $env:SystemDrive
                 TEMP = $env:TEMP; TMP = $env:TEMP; PATH = "$sys32;$env:SystemRoot" }
    Assert-Three (Invoke-Smoke (Join-Path $out "$stem.exe") '' $out $narrow) "the program built by --standalone ($stem.exe)"

    $one = Join-Path $out 'one'
    $b = Invoke-Smoke $exe ('--standalone-exe "{0}" -o "{1}"' -f $smoke, $one) $ArrowDir $null
    if ($b.Code -ne 0) { Write-Host $b.Out; Write-Host $b.Err -ForegroundColor Red; throw "arrow.exe --standalone-exe failed (exit $($b.Code))" }
    $made = @(Get-ChildItem -LiteralPath $one -Force | ForEach-Object Name)
    if ($made.Count -ne 1 -or $made[0] -ne "$stem.exe") { throw "--standalone-exe made '$($made -join ', ')' instead of $stem.exe alone" }
    Assert-Three (Invoke-Smoke (Join-Path $one "$stem.exe") '' $one $narrow) "the one exe built by --standalone-exe ($stem.exe)"

    $bundled = Join-Path $out 'bundled\program.exe'
    $b = Invoke-Smoke $exe ('--bundle "{0}" -o "{1}"' -f $out, $bundled) $ArrowDir $null
    if ($b.Code -ne 0) { Write-Host $b.Out; Write-Host $b.Err -ForegroundColor Red; throw "arrow.exe --bundle failed (exit $($b.Code))" }
    Assert-Three (Invoke-Smoke $bundled '' (Split-Path -Parent $bundled) $narrow) 'the one exe packed by --bundle (program.exe)'

    $far = Join-Path $out 'std\uses_std_lib.ar'
    New-Item -ItemType Directory -Force (Split-Path -Parent $far) | Out-Null
    $code = "from std_lib.class_tools import default_constructor`n@default_constructor`nclass P:`n    let x: int`nprint(P(3).x)`n"
    [System.IO.File]::WriteAllText($far, $code, (New-Object System.Text.UTF8Encoding($false)))
    Assert-Three (Invoke-Smoke $exe ('"{0}"' -f $far) (Split-Path -Parent $far) $null) 'a script in another folder that imports std_lib'
} catch {
    Write-Host "RELEASE-SMOKE: FAILED ($($_.Exception.Message))" -ForegroundColor Red
    exit 1
} finally {
    Remove-Item $smoke -ErrorAction SilentlyContinue
    if (Test-Path $out) { Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue }
}
Write-Host 'RELEASE-SMOKE: ok' -ForegroundColor Green
exit 0
