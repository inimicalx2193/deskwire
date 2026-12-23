# Installs, updates and removes Deskwire silently, for the build machine.
# Do not run it on a computer where Deskwire is in use: it quits it.
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'
$dir = "$env:LOCALAPPDATA\Programs\Deskwire"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if (Test-Path $dir) { throw 'Deskwire is already installed here' }
function Assert-That($what, $ok) { if ($ok) { "ok    $what" } else { throw "FAIL  $what" } }
function Invoke-Silently($exe) {
    $p = Start-Process $exe -ArgumentList '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -PassThru
    if (-not $p.WaitForExit(90000)) { throw "$exe did not finish" }
    if ($p.ExitCode) { throw "$exe ended with $($p.ExitCode)" }
}
function Start-Deskwire {
    $p = Start-Process "$dir\Deskwire.exe" -ArgumentList '--hidden' -PassThru
    Start-Sleep 4
    Assert-That 'the app keeps running' (-not $p.HasExited)
    $p
}
Invoke-Silently $Setup
Assert-That 'the app is installed' (Test-Path "$dir\Deskwire.exe")
Assert-That 'the Start menu entry exists' (Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Deskwire.lnk")
$p = Start-Deskwire
Assert-That 'it listens for the Mac' (Get-NetTCPConnection -State Listen -LocalPort 47800 -ErrorAction SilentlyContinue)
Invoke-Silently $Setup
Assert-That 'updating closes the running app' $p.HasExited
$p = Start-Deskwire
if (-not (Test-Path $run)) { New-Item $run | Out-Null }
New-ItemProperty $run -Name Deskwire -Value "`"$dir\Deskwire.exe`" --hidden" -Force | Out-Null
Invoke-Silently "$dir\unins000.exe"
# The uninstaller finishes from a copy of itself.
for ($i = 0; $i -lt 40 -and (Test-Path "$dir\Deskwire.exe"); $i++) { Start-Sleep -Milliseconds 500 }
Assert-That 'removing closes the running app' $p.HasExited
Assert-That 'the app is gone' (-not (Test-Path "$dir\Deskwire.exe"))
Assert-That 'it no longer starts with Windows' (-not (Get-ItemProperty $run).Deskwire)
