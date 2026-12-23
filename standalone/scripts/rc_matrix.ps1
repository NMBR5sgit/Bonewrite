# Release-candidate format matrix (ADR-0042), run against a packaged or built
# `bonewrite.exe`. Twin of scripts/rc_matrix.sh (same cases, same TSV); keep
# the two in step.
#
# Usage: powershell -File scripts\rc_matrix.ps1 -Bonewrite <path\bonewrite.exe> [-Fixtures <dir>] [-Work <dir>]
#
# For every mesh fixture (glb, fbx, obj, stl, ply, dae, 3mf) and every target extension:
#   - targets with an exporter (glb, gltf, fbx, obj, stl, ply, bonewrite):
#     exit 0, a non-empty output, and the output imports again with exit 0;
#   - import-only targets (dae, 3mf): exit 4 and "no exporter" on stderr;
# and every file in <fixtures>\malformed must be refused with exit 3.
# Any other outcome (including 7 = silent data loss, or a crash) fails.
# Writes <work>\rc_matrix.tsv; exits with the number of failed cases (max 100).
param(
    [Parameter(Mandatory = $true)][string]$Bonewrite,
    [string]$Fixtures = '',
    [string]$Work = ''
)
$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Fixtures) { $Fixtures = Join-Path $root 'assets\fixtures' }
if (-not $Work) { $Work = Join-Path $root 'target\rc\windows' }
$Bonewrite = (Resolve-Path $Bonewrite).Path
$exportExts = 'glb', 'gltf', 'fbx', 'obj', 'stl', 'ply', 'bonewrite'
$importOnlyExts = 'dae', '3mf'

New-Item -ItemType Directory -Force (Join-Path $Work 'out'), (Join-Path $Work 'store') | Out-Null
$store = Join-Path $Work 'store'
$errFile = Join-Path $Work 'err.txt'
$rows = New-Object System.Collections.Generic.List[string]
$rows.Add("input`ttarget`texpected`texit`treimport`tresult")
$script:pass = 0
$script:fail = 0

function Record($in, $target, $expected, $code, $re, [bool]$ok) {
    $result = if ($ok) { 'PASS' } else { 'FAIL' }
    if ($ok) { $script:pass++ } else { $script:fail++; [Console]::Error.WriteLine("FAIL $in -> ${target}: expected $expected, exit $code, reimport $re") }
    $rows.Add("$in`t$target`t$expected`t$code`t$re`t$result")
}

function Run-Bw([string[]]$a) {
    # A Process, not `& exe 2> file`: PowerShell 5 wraps native stderr in
    # error records and breaks lines at the console width.
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Bonewrite
    $psi.Arguments = (@($a) + @('--plugins-root', $store) | ForEach-Object { '"' + ($_ -replace '"', '\"') + '"' }) -join ' '
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $outTask = $p.StandardOutput.ReadToEndAsync()
    $err = $p.StandardError.ReadToEnd()
    $p.WaitForExit()
    [IO.File]::WriteAllText((Join-Path $Work 'stdout.txt'), $outTask.Result)
    [IO.File]::WriteAllText($errFile, $err)
    return $p.ExitCode
}

$inputs = Get-ChildItem $Fixtures -File | Where-Object { $_.Extension -in '.glb', '.fbx', '.obj', '.stl', '.ply', '.dae', '.3mf' } | Sort-Object { $_.Extension }, Name
foreach ($f in $inputs) {
    $srcExt = $f.Extension.TrimStart('.')
    foreach ($ext in $exportExts) {
        $out = Join-Path $Work "out\$($f.BaseName).from-$srcExt.$ext"
        Remove-Item $out -ErrorAction SilentlyContinue
        $code = Run-Bw @('--import', $f.FullName, '--export', $out)
        $re = '-'
        $ok = $false
        if ($code -eq 0 -and (Test-Path $out) -and (Get-Item $out).Length -gt 0) {
            $re = Run-Bw @('--import', $out)
            $ok = $re -eq 0
        }
        Record $f.Name $ext 'exit 0, reimport 0' $code $re $ok
    }
    foreach ($ext in $importOnlyExts) {
        $code = Run-Bw @('--import', $f.FullName, '--export', (Join-Path $Work "out\$($f.BaseName).from-$srcExt.$ext"))
        $ok = ($code -eq 4) -and ((Get-Content $errFile -Raw) -match 'no exporter')
        Record $f.Name $ext 'exit 4 (import-only)' $code '-' $ok
    }
}
foreach ($f in Get-ChildItem (Join-Path $Fixtures 'malformed') -File | Where-Object { $_.Extension -notin '.txt', '.md' } | Sort-Object Name) {
    $code = Run-Bw @('--import', $f.FullName, '--export', (Join-Path $Work 'out\malformed.glb'))
    Record "malformed/$($f.Name)" 'glb' 'exit 3 (refused)' $code '-' ($code -eq 3)
}

$tsv = Join-Path $Work 'rc_matrix.tsv'
[IO.File]::WriteAllText($tsv, (($rows -join "`n") + "`n"), (New-Object Text.UTF8Encoding $false))
"rc matrix: $($script:pass) passed, $($script:fail) failed ($tsv)"
exit ([Math]::Min($script:fail, 100))
