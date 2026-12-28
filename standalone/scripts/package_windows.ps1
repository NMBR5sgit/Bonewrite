# Windows portable package (ADR-0036): bonewrite.exe, bonewrite-studio.exe
# and bonewrite-worker.exe side by side (the worker must sit next to the
# app for plugin isolation, ADR-0029), plus licences and third-party
# notices. MSI/MSIX installers are an M10 item.
# Usage: powershell -File scripts\package_windows.ps1 [-Out target\packages] [-NoBuild]
param(
    [string]$Out = '',
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
if (-not $Out) { $Out = Join-Path $root 'target\packages' }
if (-not [IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $root $Out }
$Out = [IO.Path]::GetFullPath($Out)
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"$' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'no workspace version in Cargo.toml' }
if (-not $NoBuild) {
    # cargo reports progress on stderr; PowerShell 5 would turn that into a
    # terminating error under 'Stop', so only the exit code decides.
    $ErrorActionPreference = 'Continue'
    & cargo build --release --locked -p bw_app_ui -p bw_cli -p bw_worker -p bw_mcp 2>&1 | ForEach-Object { "$_" } | Select-String -Pattern '^(error|warning)|Finished'
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -ne 0) { throw 'release build failed' }
}
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$bin = Join-Path $targetDir 'release'
$name = "Bonewrite-$version-windows-x86_64"
$stage = Join-Path ([IO.Path]::GetTempPath()) ("bw_pkg_" + [Guid]::NewGuid().ToString('N'))
$dir = Join-Path $stage $name
New-Item -ItemType Directory -Force -Path $dir, $Out | Out-Null
try {
    foreach ($b in 'bonewrite', 'bonewrite-studio', 'bonewrite-worker', 'bonewrite-mcp') {
        $exe = Join-Path $bin "$b.exe"
        if (-not (Test-Path $exe)) { throw "$exe missing" }
        Copy-Item $exe $dir
    }
    Copy-Item (Join-Path $root 'assets\branding\icons\bonewrite.ico') $dir
    foreach ($f in 'THIRD_PARTY.md', 'THIRD_PARTY_NOTICES.txt', 'LICENSE-MIT', 'LICENSE-APACHE', 'PLUGIN_GUIDE.md', 'README.md') {
        if (-not (Test-Path $f)) { throw "$f missing" }
        Copy-Item $f $dir
    }
    # User docs keep the docs\ layout (their links are relative, ADR-0042).
    New-Item -ItemType Directory -Force -Path (Join-Path $dir 'docs') | Out-Null
    foreach ($f in 'docs\GETTING_STARTED.md', 'docs\USER_GUIDE.md', 'docs\CLI_REFERENCE.md', 'docs\FORMAT_CAPABILITY_MATRIX.md', 'docs\MCP.md') {
        if (-not (Test-Path $f)) { throw "$f missing" }
        Copy-Item $f (Join-Path $dir 'docs')
    }
    $readme = @"
Bonewrite $version (Windows x86_64, portable)

bonewrite-studio.exe   the Studio
bonewrite.exe          headless command line (bonewrite --help)
bonewrite-worker.exe   plugin worker process; keep it next to the others
                       so native plugins run isolated from the app
bonewrite-mcp.exe      MCP server for AI agents over stdio (docs\MCP.md)

Licence: MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE).
Third-party components and their licences: THIRD_PARTY.md; the notices
their licences require: THIRD_PARTY_NOTICES.txt.
User data (plugins, settings, crash reports): %LOCALAPPDATA%\Bonewrite, or the
folder in the BONEWRITE_DATA_DIR environment variable.
"@
    [IO.File]::WriteAllText((Join-Path $dir 'README.txt'), $readme.Replace("`r`n", "`n").Replace("`n", "`r`n"), (New-Object Text.UTF8Encoding $false))
    & (Join-Path $dir 'bonewrite.exe') --version
    if ($LASTEXITCODE -ne 0) { throw 'packaged bonewrite.exe does not run' }
    $zip = Join-Path $Out "$name.zip"
    if (Test-Path $zip) { Remove-Item $zip }
    Compress-Archive -Path $dir -DestinationPath $zip
    $hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
    [IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n", (New-Object Text.UTF8Encoding $false))
    "package: $zip"
    "sha256:  $hash"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
