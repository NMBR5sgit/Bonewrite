# Build the Arch Linux package in a clean archlinux container from the .deb
# of the last package_linux.sh run (target\linux-out), then install-test it
# in another clean archlinux container (ADR-0051). Nothing on the host
# changes except the files written to the output folder.
# Usage: powershell -File scripts\package_arch.ps1 [-Packages target\linux-out] [-NoTest]
param(
    [string]$Packages = '',
    [switch]$NoTest
)
$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Packages) { $Packages = Join-Path $root 'target\linux-out' }
$image = 'archlinux:latest'
docker run --rm `
    -v "${Packages}:/pkg:ro" `
    -v "${root}:/src:ro" `
    -v "${Packages}:/out" `
    $image bash /src/scripts/package_arch.sh
if ($LASTEXITCODE -ne 0) { "package_arch.sh failed ($LASTEXITCODE)"; exit 1 }
if ($NoTest) { exit 0 }
docker run --rm `
    -v "${Packages}:/pkg:ro" `
    -v "$(Join-Path $root 'assets\fixtures'):/fixtures:ro" `
    -v "$(Join-Path $root 'scripts'):/scripts:ro" `
    $image bash /scripts/arch_install_test.sh
$code = $LASTEXITCODE
"archlinux      exit=$code"
exit $code
