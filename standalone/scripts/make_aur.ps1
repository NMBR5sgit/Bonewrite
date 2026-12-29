# Generate and test the AUR package bonewrite-bin for a published release
# (scripts/make_aur.sh, ADR-0051). The .deb checksum is read from the
# release's SHA256SUMS. Output: packaging/aur/bonewrite-bin/{PKGBUILD,.SRCINFO}.
# Usage: powershell -File scripts\make_aur.ps1 [-Version 1.10.0]
param([string]$Version = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Version) {
    $Version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.*)"$' | Select-Object -First 1).Matches[0].Groups[1].Value
}
$sums = (Invoke-WebRequest -UseBasicParsing "https://github.com/NMBR5sgit/Bonewrite/releases/download/v$Version/SHA256SUMS").Content
if ($sums -is [byte[]]) { $sums = [Text.Encoding]::UTF8.GetString($sums) }
$line = ($sums -split "`n") | Where-Object { $_ -match "bonewrite_${Version}_amd64\.deb" } | Select-Object -First 1
if (-not $line) { throw "no .deb in the v$Version SHA256SUMS" }
$sha = ($line -split '\s+')[0]
$out = Join-Path $root 'packaging\aur\bonewrite-bin'
New-Item -ItemType Directory -Force $out | Out-Null
$ErrorActionPreference = 'Continue'
docker run --rm -v "${root}:/src:ro" -v "${out}:/out" -e "BW_VERSION=$Version" -e "BW_DEB_SHA256=$sha" `
    archlinux:latest bash /src/scripts/make_aur.sh
exit $LASTEXITCODE
