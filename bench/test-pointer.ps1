# Checks that the text cursor is sent in white on dark backgrounds and in black
# on light ones. Moves the pointer for a few seconds, then puts it back.
param([Parameter(Mandatory)][string]$Bin, [Parameter(Mandatory)][string]$Work)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$addr = '127.0.0.1:47813'
$keys = Join-Path $Work "dw-pointer-$PID"
New-Item -ItemType Directory -Force $keys | Out-Null
$env:DESKWIRE_HOME = "$keys\host"
$srv = Start-Process "$Bin\deskwire-host.exe" -ArgumentList "--bind $addr --pair" -WindowStyle Hidden -PassThru -RedirectStandardOutput "$keys\host.txt"
$home0 = [Windows.Forms.Cursor]::Position
$bad = 0
try {
    Start-Sleep -Milliseconds 1200
    $code = [regex]::Match((Get-Content "$keys\host.txt" -Raw), '(\w{4}-){3}\w{4}').Value
    $env:DESKWIRE_HOME = "$keys\client"
    $null = & "$Bin\deskwire-test.exe" pair $addr $code
    $f = New-Object Windows.Forms.Form -Property @{ Text = 'Deskwire pointer test'; TopMost = $true; StartPosition = 'CenterScreen'; Width = 500; Height = 240; Cursor = [Windows.Forms.Cursors]::IBeam }
    $dark = New-Object Windows.Forms.Panel -Property @{ Dock = 'Left'; Width = 240; BackColor = 'Black' }
    $f.BackColor = 'White'; $f.Controls.Add($dark); $f.Show()
    $p = Start-Process "$Bin\deskwire-test.exe" -ArgumentList "watch $addr 4" -WindowStyle Hidden -PassThru -RedirectStandardOutput "$keys\out.txt"
    function Move-To($x) {
        [Windows.Forms.Cursor]::Position = $f.PointToScreen((New-Object Drawing.Point $x, 100))
        for ($i = 0; $i -lt 30; $i++) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 20 }
    }
    Move-To 120; Start-Sleep -Milliseconds 300
    foreach ($x in 380, 120, 380, 122) { Move-To $x }
    [void]$p.WaitForExit(8000)
    $f.Close()
    $seen = @(Get-Content "$keys\out.txt" | Where-Object { $_ -match '^pointer' })
    $seen
    $colours = @($seen | ForEach-Object { if ($_ -match ': (\d+) white, (\d+) black') { if ([int]$Matches[1] -gt [int]$Matches[2]) { 'white' } else { 'black' } } })
    $last = ($colours | Select-Object -Last 4) -join ' '
    if ($last -eq 'black white black white') { 'ok    the text cursor suits its background' } else { $bad++; "FAIL  the last colours were: $last" }
} finally {
    [Windows.Forms.Cursor]::Position = $home0
    if (-not $srv.HasExited) { Stop-Process -Id $srv.Id -Force }
    Start-Sleep -Milliseconds 200
    Remove-Item -Recurse -Force -Confirm:$false $keys -ErrorAction SilentlyContinue
}
"$bad failed"
