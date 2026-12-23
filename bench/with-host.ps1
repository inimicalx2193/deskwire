# Starts a host on the loopback address, runs client commands, stops the host.
param([Parameter(Mandatory)][string]$Bin, [Parameter(Mandatory)][string]$Work, [Parameter(Mandatory)][scriptblock]$Do, [string]$HostArgs)
$addr = '127.0.0.1:47811'
$client = "$Bin\deskwire-test.exe"
$env:DESKWIRE_HOME = "$Work\dw-host"
$h = Start-Process "$Bin\deskwire-host.exe" -ArgumentList "--bind $addr --pair $HostArgs" -WindowStyle Hidden -PassThru -RedirectStandardOutput "$Work\host.out" -RedirectStandardError "$Work\host.err"
try {
    Start-Sleep -Milliseconds 700
    $env:DESKWIRE_HOME = "$Work\dw-client"
    if (-not (Test-Path "$Work\dw-client\trusted")) {
        $code = [regex]::Match((Get-Content "$Work\host.out" -Raw), 'minutes\): (\S+)').Groups[1].Value
        & $client pair $addr $code
    }
    & $Do $client $addr
} finally {
    "host still running: $(-not $h.HasExited)"
    if (-not $h.HasExited) { Stop-Process -Id $h.Id -Force }
    Get-Content "$Work\host.out", "$Work\host.err" | Where-Object { $_ -notmatch 'pairing code' }
}