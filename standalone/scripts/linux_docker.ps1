# Run a command inside the Bonewrite Linux build container (ubuntu:20.04,
# glibc 2.31; packaging/linux/Dockerfile). The source tree is mounted
# read-only at /src; the Linux target dir and cargo registry live in named
# Docker volumes, so nothing on the host changes except files written to
# the mounted /out folder (default: target/linux-out).
#
# Usage:
#   powershell -File scripts\linux_docker.ps1                 # Linux gate
#   powershell -File scripts\linux_docker.ps1 -Command 'scripts/package_linux.sh'
param(
    [string]$Command = 'bash scripts/gate.sh',
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Out) { $Out = Join-Path $root 'target\linux-out' }
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$image = 'bonewrite-build:ubuntu20.04'
docker build -q -t $image (Join-Path $root 'packaging\linux') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'docker build failed' }
# The host tree is mounted read-only at /host and copied (without target/
# and .git/) into the container's own /src, so the command can write next
# to the sources (Cargo.lock updates, test scratch files) without changing
# anything on the host.
$Command = "mkdir -p /src && tar -C /host --exclude=./target --exclude=./.git -cf - . | tar -C /src -xf - && cd /src && $Command"
docker run --rm `
    -v "${root}:/host:ro" `
    -v "${Out}:/out" `
    -v bonewrite-linux-target:/target `
    -v bonewrite-linux-registry:/opt/cargo/registry `
    -e CARGO_TARGET_DIR=/target `
    -e BW_OUT=/out `
    -w /src `
    $image bash -lc $Command
exit $LASTEXITCODE
