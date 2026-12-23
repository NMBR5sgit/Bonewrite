# Install-test the Linux packages in clean distribution containers
# (scripts/linux_install_test.sh). Packages default to target\linux-out.
# Usage: powershell -File scripts\linux_install_test.ps1 [-Images ubuntu:24.04,debian:12]
param(
    [string[]]$Images = @('ubuntu:20.04', 'ubuntu:22.04', 'ubuntu:24.04', 'debian:12'),
    [string]$Packages = '',
    # Where the per-distribution rc matrices (ADR-0042) are written.
    [string]$Results = ''
)
$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Packages) { $Packages = Join-Path $root 'target\linux-out' }
if (-not $Results) { $Results = Join-Path $root 'target\rc\linux' }
New-Item -ItemType Directory -Force $Results | Out-Null
$fail = 0
foreach ($img in $Images) {
    docker run --rm `
        -v "${Packages}:/pkg:ro" `
        -v "$(Join-Path $root 'assets\fixtures'):/fixtures:ro" `
        -v "$(Join-Path $root 'scripts'):/scripts:ro" `
        -v "${Results}:/results" `
        $img bash /scripts/linux_install_test.sh
    $code = $LASTEXITCODE
    "{0,-14} exit={1}" -f $img, $code
    if ($code -ne 0) { $fail++ }
}
exit $fail
