# Copy this tree into a clone of the GitHub repository (NMBR5sgit/Bonewrite),
# where it lives in `standalone/`, and put the CI workflow at the repository
# root (GitHub only runs workflows from `.github/workflows` there).
# Only files are copied; nothing is committed or pushed.
#
# Usage: powershell -File scripts\sync_repo.ps1 -Repo <path to the clone>
param([Parameter(Mandatory = $true)][string]$Repo)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$Repo = (Resolve-Path $Repo).Path
if (-not (Test-Path (Join-Path $Repo '.git'))) { throw "$Repo is not a git clone" }
$dest = Join-Path $Repo 'standalone'
# /MIR mirrors into standalone/ only: files deleted here are deleted there.
robocopy $root $dest /MIR /XD (Join-Path $root 'target') (Join-Path $root '.github') (Join-Path $root 'dist') (Join-Path $root 'rc') /NFL /NDL /NJH /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE)" }
$wf = Join-Path $Repo '.github\workflows'
New-Item -ItemType Directory -Force $wf | Out-Null
Copy-Item (Join-Path $root '.github\workflows\ci.yml') (Join-Path $wf 'standalone-ci.yml') -Force
"synced $root -> $dest (workflow: .github/workflows/standalone-ci.yml)"
exit 0