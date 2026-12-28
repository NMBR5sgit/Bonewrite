# Bonewrite MSI (M10 installers, ADR-0038): per-machine install to
# Program Files\Bonewrite, Start-menu shortcut, .bonewrite association,
# licences and THIRD_PARTY.md. Built with the WiX Toolset pinned at 5.0.2
# (MS-RL; no Open Source Maintenance Fee, which starts with WiX v6), installed
# as a local dotnet tool into target\tools\wix (never global).
# The MSI is unsigned: sign with signtool /f cert.pfx /fd SHA256 <msi>.
# Usage: powershell -File scripts\package_windows_msi.ps1 [-Out target\packages] [-NoBuild]
param(
    [string]$Out = '',
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
$wixVersion = '5.0.2'
if (-not $Out) { $Out = Join-Path $root 'target\packages' }
if (-not [IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $root $Out }
$Out = [IO.Path]::GetFullPath($Out)
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"$' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'no workspace version in Cargo.toml' }
if (-not $NoBuild) {
    $ErrorActionPreference = 'Continue'
    & cargo build --release --locked -p bw_app_ui -p bw_cli -p bw_worker -p bw_mcp 2>&1 | ForEach-Object { "$_" } | Select-String -Pattern '^(error|warning)|Finished'
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -ne 0) { throw 'release build failed' }
}
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$bin = Join-Path $targetDir 'release'
foreach ($b in 'bonewrite', 'bonewrite-studio', 'bonewrite-worker', 'bonewrite-mcp') {
    $exe = Join-Path $bin "$b.exe"
    if (-not (Test-Path $exe)) { throw "$exe missing" }
    $bytes = [IO.File]::ReadAllBytes($exe)
    $hasPng = $false
    for ($i = 0; $i -le $bytes.Length - 8; $i++) {
        if ($bytes[$i] -eq 0x89 -and $bytes[$i + 1] -eq 0x50 -and $bytes[$i + 2] -eq 0x4E -and $bytes[$i + 3] -eq 0x47) { $hasPng = $true; break }
    }
    if (-not $hasPng) { throw "$exe carries no icon resource (build.rs skipped it?)" }
}
foreach ($f in 'THIRD_PARTY.md', 'THIRD_PARTY_NOTICES.txt', 'LICENSE-MIT', 'LICENSE-APACHE', 'PLUGIN_GUIDE.md', 'README.md', 'docs\GETTING_STARTED.md', 'docs\USER_GUIDE.md', 'docs\CLI_REFERENCE.md', 'docs\FORMAT_CAPABILITY_MATRIX.md', 'docs\MCP.md') {
    if (-not (Test-Path $f)) { throw "$f missing (licences must ship in the installer)" }
}

# Local WiX tool, pinned.
$toolDir = Join-Path $targetDir 'tools\wix'
$wix = Join-Path $toolDir 'wix.exe'
$have = if (Test-Path $wix) { (& $wix --version) } else { '' }
if (-not $have -or -not $have.StartsWith($wixVersion)) {
    New-Item -ItemType Directory -Force -Path $toolDir | Out-Null
    $ErrorActionPreference = 'Continue'
    if (Test-Path $wix) { & dotnet tool uninstall wix --tool-path $toolDir 2>&1 | Out-Null }
    & dotnet tool install wix --version $wixVersion --tool-path $toolDir 2>&1 | Out-Null
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -ne 0) { throw "dotnet tool install wix $wixVersion failed" }
}
$have = & $wix --version
if (-not $have.StartsWith($wixVersion)) { throw "wix $have found, expected $wixVersion" }

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$msi = Join-Path $Out "Bonewrite-$version-x64.msi"
if (Test-Path $msi) { Remove-Item $msi }
$ErrorActionPreference = 'Continue'
& $wix build -arch x64 -d "Version=$version" -d "BinDir=$bin" -d "DocDir=$root" -d "IconFile=$(Join-Path $root 'assets\branding\icons\bonewrite.ico')" -o $msi (Join-Path $root 'packaging\windows\bonewrite.wxs') 2>&1 | ForEach-Object { "$_" }
$code = $LASTEXITCODE
$ErrorActionPreference = 'Stop'
if ($code -ne 0) { throw "wix build failed ($code)" }

# Verify without installing: administrative extraction into a temp dir.
$stage = Join-Path ([IO.Path]::GetTempPath()) ('bw_msi_' + [Guid]::NewGuid().ToString('N'))
try {
    $p = Start-Process msiexec.exe -ArgumentList @('/a', "`"$msi`"", '/qn', "TARGETDIR=`"$stage`"") -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "msiexec /a failed ($($p.ExitCode))" }
    $files = Get-ChildItem $stage -Recurse -File | ForEach-Object { $_.Name }
    foreach ($f in 'bonewrite.exe', 'bonewrite-studio.exe', 'bonewrite-worker.exe', 'bonewrite-mcp.exe', 'MCP.md', 'THIRD_PARTY.md', 'THIRD_PARTY_NOTICES.txt', 'LICENSE-MIT', 'LICENSE-APACHE') {
        if ($files -notcontains $f) { throw "MSI is missing $f" }
    }
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
$hash = (Get-FileHash -Algorithm SHA256 $msi).Hash.ToLower()
[IO.File]::WriteAllText("$msi.sha256", "$hash  Bonewrite-$version-x64.msi`n", (New-Object Text.UTF8Encoding $false))
"package: $msi"
"sha256:  $hash"
