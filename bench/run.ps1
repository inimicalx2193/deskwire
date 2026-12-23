# Measures the host with scripted browser and terminal activity.
# The browser uses a throwaway profile in $Work, and only that one is closed.
param(
    [Parameter(Mandatory)][string]$Bin,
    [Parameter(Mandatory)][string]$Work,
    [int]$Seconds = 5,
    [double]$Mbps = 14,
    [string[]]$Modes = @('type', 'wheel', 'load', 'video')
)
$root = Split-Path (Split-Path $PSScriptRoot)
$page = ([Uri](Join-Path $root 'probe\bench\page.html')).AbsoluteUri
$out = Join-Path $Work "app-bench-$(Get-Date -Format HHmmss)"
$do = {
    param($client, $addr)
    foreach ($mode in $Modes) {
        $dir = Join-Path $out $mode
        New-Item -ItemType Directory -Force $dir | Out-Null
        Start-Process "$env:ProgramFiles\Google\Chrome\Application\chrome.exe" -ArgumentList "--user-data-dir=`"$dir`" --no-first-run --no-default-browser-check --kiosk `"$page#$mode`""
        Start-Sleep 3
        & $client run $addr $mode $Seconds
        & $client run $addr $mode $Seconds $Mbps
        Get-CimInstance Win32_Process -Filter "Name='chrome.exe'" |
            Where-Object { $_.CommandLine -and $_.CommandLine.Contains($dir) } |
            ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    }
    # Fast log output, like a busy build or agent.
    $loop = "`$e=(Get-Date).AddSeconds($($Seconds + 4)); `$i=0; while((Get-Date) -lt `$e){ `$i++; Write-Host ('{0:HH:mm:ss.fff} step {1} compiled module_{2} in {3} ms' -f (Get-Date),`$i,(`$i*7919%997),(`$i*31%89)); Start-Sleep -Milliseconds 15 }"
    $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($loop))
    Start-Process powershell.exe -WindowStyle Maximized -ArgumentList "-NoProfile -EncodedCommand $enc"
    Start-Sleep 2
    & $client run $addr terminal $Seconds $Mbps
}
& (Join-Path $PSScriptRoot 'with-host.ps1') -Bin $Bin -Work $Work -Do $do
Start-Sleep 1
if (Test-Path $out) { Remove-Item -Recurse -Force -Confirm:$false $out -ErrorAction SilentlyContinue }
