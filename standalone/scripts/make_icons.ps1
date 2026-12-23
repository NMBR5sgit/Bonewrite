# Regenerate the application icon sizes from the master artwork
# assets/branding/bonewrite_icon.png (transparent background):
#   assets/branding/icons/bonewrite-<n>.png  for the Linux hicolor theme,
#                                            the AppImage and the Studio window
#   assets/branding/icons/bonewrite.ico      for Windows (PNG-compressed entries)
#   packaging/windows/assets/*.png           MSIX package tiles (ADR-0038):
#                                            Square44x44Logo, Square150x150Logo
#                                            and StoreLogo at 100% and 200%
# Usage: powershell -File scripts\make_icons.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$root = Split-Path $PSScriptRoot -Parent
$master = Join-Path $root 'assets\branding\bonewrite_icon.png'
$outDir = Join-Path $root 'assets\branding\icons'
$msixDir = Join-Path $root 'packaging\windows\assets'
New-Item -ItemType Directory -Force -Path $outDir, $msixDir | Out-Null
$src = [System.Drawing.Image]::FromFile($master)
try {
    if ($src.Width -ne $src.Height) { throw "master icon must be square ($($src.Width)x$($src.Height))" }
    # Renders the master artwork at $n px and returns the PNG bytes.
    function Render-Png([int]$n) {
        $bmp = New-Object System.Drawing.Bitmap $n, $n, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceCopy
        $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $attr = New-Object System.Drawing.Imaging.ImageAttributes
        $attr.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY)
        $g.DrawImage($src, (New-Object System.Drawing.Rectangle 0, 0, $n, $n), 0, 0, $src.Width, $src.Height, [System.Drawing.GraphicsUnit]::Pixel, $attr)
        $g.Dispose()
        $ms = New-Object IO.MemoryStream
        $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
        return ,$ms.ToArray()
    }
    $sizes = 16, 24, 32, 48, 64, 128, 256, 512
    $pngs = @{}
    foreach ($n in $sizes) {
        $pngs[$n] = Render-Png $n
        [IO.File]::WriteAllBytes((Join-Path $outDir "bonewrite-$n.png"), $pngs[$n])
    }
    # ICO: header, one directory entry per size (<= 256), PNG payloads.
    $icoSizes = $sizes | Where-Object { $_ -le 256 }
    $ms = New-Object IO.MemoryStream
    $w = New-Object IO.BinaryWriter $ms
    $w.Write([UInt16]0); $w.Write([UInt16]1); $w.Write([UInt16]$icoSizes.Count)
    $offset = 6 + 16 * $icoSizes.Count
    foreach ($n in $icoSizes) {
        $dim = if ($n -ge 256) { 0 } else { $n }
        $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
        $w.Write([UInt16]1); $w.Write([UInt16]32)
        $w.Write([UInt32]$pngs[$n].Length); $w.Write([UInt32]$offset)
        $offset += $pngs[$n].Length
    }
    foreach ($n in $icoSizes) { $w.Write($pngs[$n]) }
    $w.Flush()
    [IO.File]::WriteAllBytes((Join-Path $outDir 'bonewrite.ico'), $ms.ToArray())
    $w.Dispose()
    # MSIX tiles at the exact sizes the manifest references (ADR-0038).
    $tiles = @(
        @('Square44x44Logo', 44),
        @('Square44x44Logo.scale-200', 88),
        @('Square150x150Logo', 150),
        @('Square150x150Logo.scale-200', 300),
        @('StoreLogo', 50),
        @('StoreLogo.scale-200', 100)
    )
    foreach ($t in $tiles) {
        [IO.File]::WriteAllBytes((Join-Path $msixDir "$($t[0]).png"), (Render-Png $t[1]))
    }
} finally {
    $src.Dispose()
}
Get-ChildItem $outDir | ForEach-Object { '{0,-32} {1,8}' -f $_.Name, $_.Length }
Get-ChildItem $msixDir | ForEach-Object { '{0,-32} {1,8}' -f "packaging\windows\assets\$($_.Name)", $_.Length }