# Turns icon.html into deskwire.icns (Mac) and deskwire.ico (Windows), using
# Edge to draw it. The results are kept with the source, so this only runs
# after a change to the design. -Preview also saves a picture of all sizes.
param([string]$Preview)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$edge = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
$work = Join-Path $env:TEMP "deskwire-icon-$PID"
New-Item -ItemType Directory $work | Out-Null
try {
    $page = ([Uri](Join-Path $PSScriptRoot 'icon.html')).AbsoluteUri
    $p = Start-Process $edge -ArgumentList "--headless=new --disable-gpu --user-data-dir=`"$work\profile`" --virtual-time-budget=20000 --dump-dom `"$page`"" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$work\out.txt" -RedirectStandardError "$work\err.txt"
    if (-not $p.WaitForExit(60000)) { Stop-Process -Id $p.Id -Force; throw 'Edge did not finish' }
    # Edge's helpers may keep the file open for a moment after it ends.
    for ($i = 0; $i -lt 50; $i++) {
        $r = New-Object IO.StreamReader ([IO.File]::Open("$work\out.txt", 'Open', 'Read', 'ReadWrite,Delete'))
        $text = $r.ReadToEnd()
        $r.Close()
        if ($text -match '</html>') { break }
        Start-Sleep -Milliseconds 200
    }
    $png = @{}
    foreach ($m in [regex]::Matches($text, '(mac|windows) (\d+) ([A-Za-z0-9+/=]{50,})')) {
        $png["$($m.Groups[1].Value) $($m.Groups[2].Value)"] = [Convert]::FromBase64String($m.Groups[3].Value)
    }
    if ($png.Count -ne 15) { throw "expected 15 pictures, got $($png.Count)" }
} finally {
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force -Confirm:$false $work -ErrorAction SilentlyContinue
}

function Get-BigEndian([int]$v) { $b = [BitConverter]::GetBytes($v); [Array]::Reverse($b); , $b }
$body = New-Object IO.MemoryStream
foreach ($e in @(('icp4', 16), ('icp5', 32), ('ic11', 32), ('ic12', 64), ('ic07', 128), ('ic08', 256), ('ic13', 256), ('ic09', 512), ('ic14', 512), ('ic10', 1024))) {
    $b = $png["mac $($e[1])"]
    foreach ($part in [Text.Encoding]::ASCII.GetBytes($e[0]), (Get-BigEndian ($b.Length + 8)), $b) { $body.Write($part, 0, $part.Length) }
}
$f = [IO.File]::Create((Join-Path $PSScriptRoot 'deskwire.icns'))
foreach ($part in [Text.Encoding]::ASCII.GetBytes('icns'), (Get-BigEndian ([int]$body.Length + 8)), $body.ToArray()) { $f.Write($part, 0, $part.Length) }
$f.Close()

$sizes = 16, 20, 24, 32, 40, 48, 64, 256
$w = New-Object IO.BinaryWriter ([IO.File]::Create((Join-Path $PSScriptRoot 'deskwire.ico')))
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$at = 6 + 16 * $sizes.Count
foreach ($s in $sizes) {
    $n = $png["windows $s"].Length
    $w.Write([byte]($s % 256)); $w.Write([byte]($s % 256)); $w.Write([uint16]0)
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]$n); $w.Write([uint32]$at)
    $at += $n
}
foreach ($s in $sizes) { $w.Write([byte[]]$png["windows $s"]) }
$w.Close()

if ($Preview) {
    $image = { param($key) [Drawing.Image]::FromStream((New-Object IO.MemoryStream (, $png[$key]))) }
    $b = New-Object Drawing.Bitmap 1200, 760
    $g = [Drawing.Graphics]::FromImage($b)
    $g.Clear([Drawing.Color]::White)
    $g.FillRectangle((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(28, 29, 33))), 600, 0, 600, 760)
    $g.PixelOffsetMode = 'Half'
    foreach ($left in 0, 600) {
        $g.InterpolationMode = 'HighQualityBicubic'
        $g.DrawImage((& $image 'mac 1024'), $left + 10, 0, 440, 440)
        $g.InterpolationMode = 'NearestNeighbor'
        $g.DrawImage((& $image 'mac 128'), $left + 455, 40, 128, 128)
        $g.DrawImage((& $image 'mac 64'), $left + 487, 200, 64, 64)
        $x = $left + 20
        foreach ($s in 16, 24, 32) {
            $g.DrawImage((& $image "windows $s"), $x, 460, $s * 6, $s * 6)
            $g.DrawImage((& $image "windows $s"), $x, 680, $s, $s)
            $x += $s * 6 + 25
        }
        $g.DrawImage((& $image 'windows 48'), $left + 520, 540, 48, 48)
    }
    $b.Save($Preview)
}
