# Render the original CamWisp paths for Windows and Android. No network or phone needed.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$root = Split-Path $PSScriptRoot -Parent
[xml]$logo = Get-Content -Raw -LiteralPath "$root/assets/camwisp.svg"
$images = @()
foreach ($size in 16, 24, 32, 48, 64, 128, 256, 512) {
    $bitmap = [Drawing.Bitmap]::new($size,$size)
    $g = [Drawing.Graphics]::FromImage($bitmap)
    $g.SmoothingMode = 'AntiAlias'
    # Reserve a transparent gutter on Windows, including the 16px caption icon.
    $inset = if ($size -eq 512) { 0 } else { [Math]::Max(1, [Math]::Round($size/16)) }
    $g.TranslateTransform($inset,$inset)
    $scale = ($size-2*$inset)/100
    $g.ScaleTransform($scale,$scale)
    foreach ($p in $logo.svg.path) {
        $path = [Drawing.Drawing2D.GraphicsPath]::new()
        $tokens = $p.d.Split(' ')
        $i = 0
        while ($i -lt $tokens.Length) {
            switch ($tokens[$i++]) {
                'M' { $x = [float]$tokens[$i++]; $y = [float]$tokens[$i++] }
                'L' {
                    $nx = [float]$tokens[$i++]; $ny = [float]$tokens[$i++]
                    $path.AddLine($x,$y,$nx,$ny)
                    $x = $nx; $y = $ny
                }
                'C' {
                    $v = [float[]]$tokens[$i..($i+5)]
                    $i += 6
                    $path.AddBezier($x,$y,$v[0],$v[1],$v[2],$v[3],$v[4],$v[5])
                    $x = $v[4]; $y = $v[5]
                }
                'Z' { $path.CloseFigure() }
                default { throw "Unexpected SVG command" }
            }
        }
        $brush = [Drawing.SolidBrush]::new([Drawing.ColorTranslator]::FromHtml($p.fill))
        $g.FillPath($brush,$path)
        $brush.Dispose()
        $path.Dispose()
    }
    $g.Dispose()
    $png = [IO.MemoryStream]::new()
    $bitmap.Save($png,[Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
    if ($size -eq 512) {
        [IO.File]::WriteAllBytes("$root/assets/camwisp.png",$png.ToArray())
    } else {
        $images += @{Size=$size; Data=$png.ToArray()}
    }
    $png.Dispose()
}
$writer = [IO.BinaryWriter]::new([IO.File]::Create("$root/assets/camwisp.ico"))
try {
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$images.Count)
    $offset = 6 + 16*$images.Count
    foreach ($img in $images) {
        $writer.Write([byte]($img.Size % 256))
        $writer.Write([byte]($img.Size % 256))
        $writer.Write([uint16]0)
        $writer.Write([uint16]1)
        $writer.Write([uint16]32)
        $writer.Write([uint32]$img.Data.Length)
        $writer.Write([uint32]$offset)
        $offset += $img.Data.Length
    }
    foreach ($img in $images) { $writer.Write($img.Data) }
} finally { $writer.Dispose() }

foreach ($aliasPath in "assets/icon.ico", "dist/unpacked/icon.ico") {
    Copy-Item -LiteralPath "$root/assets/camwisp.ico" -Destination "$root/$aliasPath" -Force
}

# NSIS Modern UI artwork at its native dimensions.
$mark = [Drawing.Image]::FromFile("$root/assets/camwisp.png")
foreach ($layout in 'welcome','header') {
    $welcome = $layout -eq 'welcome'
    $width,$height = if ($welcome) { 164,314 } else { 150,57 }
    $canvas = [Drawing.Bitmap]::new($width,$height,[Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $surface = [Drawing.Graphics]::FromImage($canvas)
    $surface.SmoothingMode = 'AntiAlias'
    $surface.InterpolationMode = 'HighQualityBicubic'
    if ($welcome) {
        $surface.Clear([Drawing.ColorTranslator]::FromHtml('#102434'))
        foreach ($radius in 58,80,104,132,164,201,241) {
            $pen = [Drawing.Pen]::new([Drawing.Color]::FromArgb(40,90,224,200),1)
            $surface.DrawEllipse($pen,(82-$radius),(94-$radius),(2*$radius),(2*$radius))
            $pen.Dispose()
        }
        $surface.DrawImage($mark,42,54,80,80)
    } else {
        $surface.Clear([Drawing.Color]::White)
        $surface.DrawImage($mark,88,8,40,40)
    }
    $canvas.Save("$root/assets/setup-$layout.bmp",[Drawing.Imaging.ImageFormat]::Bmp)
    $surface.Dispose()
    $canvas.Dispose()
}
$mark.Dispose()
$dir = "$root/apps/android/app/src/main/res/drawable"
$head = '<vector xmlns:android="http://schemas.android.com/apk/res/android" android:width="108dp" android:height="108dp" android:viewportWidth="128" android:viewportHeight="128">'
foreach ($kind in 'foreground','monochrome') {
    $body = foreach ($part in $logo.svg.path[1..2]) {
        $color = if ($kind -eq 'monochrome') { '#FFFFFF' } else { $part.fill }
        '    <path android:fillColor="{0}" android:pathData="{1}" />' -f $color,$part.d
    }
    $head,'  <group android:translateX="14" android:translateY="14">',$body,'  </group>','</vector>' |
        Set-Content -Encoding utf8 "$dir/ic_launcher_$kind.xml"
}
'<shape xmlns:android="http://schemas.android.com/apk/res/android" android:shape="rectangle"><solid android:color="#102434" /></shape>' |
    Set-Content -Encoding utf8 "$dir/ic_launcher_background.xml"
