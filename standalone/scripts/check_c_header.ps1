# Compile crates/plugin-abi/tests/c/layout_check.c with MSVC (C11) to prove
# the public C header matches the pinned Rust ABI layout.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { Write-Error 'MSVC not found'; exit 2 }
$vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
$out = Join-Path $root 'target\c_header_check'
New-Item -ItemType Directory -Force -Path $out | Out-Null
$src = Join-Path $root 'crates\plugin-abi\tests\c\layout_check.c'
cmd /c "`"$vcvars`" >nul 2>&1 && cl /nologo /std:c11 /W4 /WX /Fo`"$out\\`" /Fe`"$out\layout_check.exe`" `"$src`""
if ($LASTEXITCODE -ne 0) { Write-Output "c-header exit=$LASTEXITCODE"; exit $LASTEXITCODE }
& "$out\layout_check.exe"
Write-Output "c-header exit=$LASTEXITCODE"
exit $LASTEXITCODE
