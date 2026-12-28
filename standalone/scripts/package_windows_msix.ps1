# Bonewrite MSIX package (M10 installers, ADR-0038): unsigned
# Bonewrite-<v>-x64.msix built with the Windows SDK makeappx.exe from the
# four release executables, the AppxManifest template and generated tiles.
# Verified by a makeappx unpack round trip plus manifest checks.
#
# Signing needs the owner's certificate (MSIX Identity Publisher must equal
# the cert subject): pass -CertPath/-CertPassword (a .pfx), or sign later:
#   signtool sign /f cert.pfx /p <password> /fd SHA256 Bonewrite-<v>-x64.msix
#
# Usage: powershell -File scripts\package_windows_msix.ps1 [-Out target\packages]
#        [-NoBuild] [-MakeAppx <path>] [-CertPath <pfx>] [-CertPassword <pwd>]
param(
    [string]$Out = '',
    [switch]$NoBuild,
    [string]$MakeAppx = '',
    [string]$CertPath = '',
    [string]$CertPassword = ''
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
if (-not $Out) { $Out = Join-Path $root 'target\packages' }
if (-not [IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $root $Out }
$Out = [IO.Path]::GetFullPath($Out)
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"$' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $version) { throw 'no workspace version in Cargo.toml' }
# MSIX Identity Version must be four parts (x.y.z.w).
$msixVersion = if (($version.Split('.').Count) -eq 4) { $version } else { "$version.0" }

if (-not $NoBuild) {
    # cargo reports progress on stderr; PowerShell 5 would turn that into a
    # terminating error under 'Stop', so only the exit code decides.
    $ErrorActionPreference = 'Continue'
    & cargo build --release --locked -p bw_app_ui -p bw_cli -p bw_worker -p bw_mcp 2>&1 | ForEach-Object { "$_" } | Select-String -Pattern '^(error|warning)|Finished'
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -ne 0) { throw 'release build failed' }
}

# Locate makeappx.exe: newest Windows SDK, x64 preferred.
function Find-SdkTool([string]$Name) {
    if ($MakeAppx -and $Name -eq 'makeappx.exe') { return $MakeAppx }
    $best = $null
    foreach ($base in @('C:\Program Files (x86)\Windows Kits\10\bin', 'C:\Program Files\Windows Kits\10\bin')) {
        if (-not (Test-Path $base)) { continue }
        foreach ($verDir in (Get-ChildItem $base -Directory | Sort-Object { try { [version]$_.Name } catch { [version]'0.0' } } -Descending)) {
            foreach ($arch in 'x64', 'x86') {
                $exe = Join-Path $verDir.FullName "$arch\$Name"
                if (Test-Path $exe) { return $exe }
            }
        }
    }
    throw "$Name not found under the Windows Kits; pass -MakeAppx or install the SDK"
}
$makeappx = Find-SdkTool 'makeappx.exe'
$signtool = Find-SdkTool 'signtool.exe'

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$bin = Join-Path $targetDir 'release'
$name = "Bonewrite-$version-x64"
$stage = Join-Path ([IO.Path]::GetTempPath()) ("bw_msix_" + [Guid]::NewGuid().ToString('N'))
$pkgDir = Join-Path $stage 'pkg'
New-Item -ItemType Directory -Force -Path $pkgDir, (Join-Path $pkgDir 'Assets'), $Out | Out-Null
try {
    foreach ($b in 'bonewrite', 'bonewrite-studio', 'bonewrite-worker', 'bonewrite-mcp') {
        $exe = Join-Path $bin "$b.exe"
        if (-not (Test-Path $exe)) { throw "$exe missing" }
        # The build.rs embeds the icon only when the SDK rc.exe was found;
        # a release package without it is a hard failure (ADR-0038).
        $bytes = [IO.File]::ReadAllBytes($exe)
        $hasPng = $false
        for ($i = 0; $i -le $bytes.Length - 8; $i++) {
            if ($bytes[$i] -eq 0x89 -and $bytes[$i + 1] -eq 0x50 -and $bytes[$i + 2] -eq 0x4E -and $bytes[$i + 3] -eq 0x47) { $hasPng = $true; break }
        }
        if (-not $hasPng) { throw "$exe carries no icon resource (build.rs skipped it?)" }
        Copy-Item $exe $pkgDir
    }
    Get-ChildItem (Join-Path $root 'packaging\windows\assets') -Filter *.png | ForEach-Object { Copy-Item $_.FullName (Join-Path $pkgDir 'Assets') }
    if ((Get-ChildItem (Join-Path $pkgDir 'Assets') -Filter *.png).Count -lt 6) { throw 'MSIX tile assets missing; run scripts\make_icons.ps1' }
    $manifest = (Get-Content (Join-Path $root 'packaging\windows\AppxManifest.xml') -Raw).
        Replace('@VERSION@', $msixVersion).Replace('@ARCH@', 'x64')
    if ($manifest.Contains('@')) { throw 'unsubstituted placeholder in AppxManifest' }
    [IO.File]::WriteAllText((Join-Path $pkgDir 'AppxManifest.xml'), $manifest, (New-Object Text.UTF8Encoding $false))
    foreach ($f in 'THIRD_PARTY.md', 'THIRD_PARTY_NOTICES.txt', 'LICENSE-MIT', 'LICENSE-APACHE') {
        if (-not (Test-Path $f)) { throw "$f missing (spec: licences must ship in the installer)" }
        Copy-Item $f $pkgDir
    }
    New-Item -ItemType Directory -Force -Path (Join-Path $pkgDir 'docs') | Out-Null
    foreach ($f in 'PLUGIN_GUIDE.md', 'README.md', 'docs\GETTING_STARTED.md', 'docs\USER_GUIDE.md', 'docs\CLI_REFERENCE.md', 'docs\FORMAT_CAPABILITY_MATRIX.md', 'docs\MCP.md') {
        if (-not (Test-Path $f)) { throw "$f missing" }
        Copy-Item $f (Join-Path $pkgDir $f)
    }
    $readme = @"
Bonewrite $msixVersion (Windows x64, MSIX)

Full-trust desktop package. Installs per user; the worker process
bonewrite-worker.exe sits next to bonewrite-studio.exe as required.
Execution aliases: bonewrite.exe (CLI) and bonewrite-mcp.exe (MCP server) on the PATH via
%LOCALAPPDATA%\Microsoft\WindowsApps. File type: .bonewrite.

Unsigned build: sideload with Add-AppxPackage after enabling
developer mode, or sign first (see scripts\package_windows_msix.ps1).
Licence: MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE).
Third-party components and their licences: THIRD_PARTY.md; the notices
their licences require: THIRD_PARTY_NOTICES.txt.
"@
    [IO.File]::WriteAllText((Join-Path $pkgDir 'README.txt'), ($readme.Replace("`r`n", "`n").Replace("`n", "`r`n")), (New-Object Text.UTF8Encoding $false))

    $msix = Join-Path $Out "$name.msix"
    if (Test-Path $msix) { Remove-Item $msix }
    & $makeappx pack /d $pkgDir /p $msix /o
    if ($LASTEXITCODE -ne 0) { throw "makeappx pack failed ($LASTEXITCODE)" }

    # Round trip: unpack and check the package contents and manifest.
    $verify = Join-Path $stage 'verify'
    & $makeappx unpack /p $msix /d $verify
    if ($LASTEXITCODE -ne 0) { throw "makeappx unpack failed ($LASTEXITCODE)" }
    $vManifest = Join-Path $verify 'AppxManifest.xml'
    if (-not (Test-Path $vManifest)) { throw 'unpacked package has no AppxManifest.xml' }
    $vText = Get-Content $vManifest -Raw
    if ($vText -notmatch "Version=""$([regex]::Escape($msixVersion))""") { throw 'unpacked manifest version mismatch' }
    foreach ($f in 'bonewrite.exe', 'bonewrite-studio.exe', 'bonewrite-worker.exe', 'bonewrite-mcp.exe', 'docs\MCP.md', 'Assets\Square44x44Logo.png', 'Assets\Square150x150Logo.png', 'Assets\StoreLogo.png', 'THIRD_PARTY.md', 'THIRD_PARTY_NOTICES.txt', 'LICENSE-MIT', 'LICENSE-APACHE', 'README.md', 'PLUGIN_GUIDE.md', 'docs\GETTING_STARTED.md', 'docs\USER_GUIDE.md', 'docs\CLI_REFERENCE.md', 'docs\FORMAT_CAPABILITY_MATRIX.md') {
        if (-not (Test-Path (Join-Path $verify $f))) { throw "unpacked package is missing $f" }
    }

    if ($CertPath) {
        if (-not (Test-Path $CertPath)) { throw "certificate not found: $CertPath" }
        $signArgs = @('sign', '/f', $CertPath, '/fd', 'SHA256')
        if ($CertPassword) { $signArgs += @('/p', $CertPassword) }
        $signArgs += $msix
        & $signtool @signArgs
        if ($LASTEXITCODE -ne 0) { throw "signtool failed ($LASTEXITCODE)" }
        "signed:   $msix"
    } else {
        'unsigned: pass -CertPath/-CertPassword (or run signtool) to sign; the'
        '          Identity Publisher must equal the certificate subject.'
    }
    $hash = (Get-FileHash -Algorithm SHA256 $msix).Hash.ToLower()
    [IO.File]::WriteAllText("$msix.sha256", "$hash  $name.msix`n", (New-Object Text.UTF8Encoding $false))
    "package: $msix"
    "sha256:  $hash"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}