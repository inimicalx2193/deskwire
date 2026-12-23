# Adds the service, checks it with the headless client, and removes it again.
# Run it as administrator, with no Deskwire running. -Keep leaves the service
# on, without the test's paired device. -Signal names a file that is created
# when an admin prompt should be opened; the test then cancels that prompt.
# Replaces what is on the clipboard.
param([Parameter(Mandatory)][string]$Bin, [Parameter(Mandatory)][string]$Work, [switch]$Keep, [string]$Signal)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
$script:bad = 0
function Assert-That($what, $ok) { if ($ok) { "ok    $what" } else { $script:bad++; "FAIL  $what" } }
function Request-Service($question) {
    $p = New-Object IO.Pipes.NamedPipeClientStream '.', 'deskwire-service', 'InOut', 'None', 'Identification'
    try {
        $p.Connect(2000)
        $b = [Text.Encoding]::ASCII.GetBytes("$question`n")
        $p.Write($b, 0, $b.Length)
        (New-Object IO.StreamReader $p).ReadToEnd()
    } finally { $p.Dispose() }
}
$app = "$Bin\deskwire-app.exe"
$client = "$Bin\deskwire-test.exe"
$addr = '127.0.0.1:47800'
$folder = "$env:ProgramFiles\Deskwire"
$env:DESKWIRE_HOME = "$Work\service-client"
$ci = [bool]$env:CI
if (Get-Service Deskwire -ErrorAction SilentlyContinue) { throw 'the service is already here' }

$on = Start-Process $app -ArgumentList '--service-on' -PassThru
try {
    for ($i = 0; $i -lt 60 -and -not $on.MainWindowTitle -and -not $on.HasExited; $i++) { Start-Sleep -Milliseconds 500; $on.Refresh() }
    Assert-That 'it offers a pairing code' ($on.MainWindowTitle -like 'Pair a device*')
    if (-not $on.HasExited) { Stop-Process -Id $on.Id -Force }
    Assert-That 'the service runs' ((Get-Service Deskwire).Status -eq 'Running')
    $children = @(Get-CimInstance Win32_Process -Filter "Name='Deskwire-service.exe'")
    Assert-That 'one supervisor and one host run' ($children.Count -eq 2)
    $acl = (Get-Acl "$folder\data").Access
    Assert-That 'only the system and administrators can open its keys' ($acl.Count -eq 2 -and -not ($acl.IdentityReference.Value -match 'Users|Everyone'))
    Assert-That 'the status has no code' ((Request-Service 'status 0') -match 'pairing \d+' -and (Request-Service 'status 0') -notmatch '\w{4}-\w{4}-')

    $code = (Request-Service 'pair').Trim() -replace '^code ', ''
    Assert-That 'a device pairs' ("$(& $client pair $addr $code)" -match 'paired')
    $r = (& $client run $addr service 3) -join "`n"
    $r
    if (-not $ci) { Assert-That 'the picture is exact' ($r -match ': [1-9]\d* right, 0 WRONG') }

    if (-not $ci) {
        # This window belongs to an administrator, like Task Manager's.
        $script:got = $false
        $f = New-Object Windows.Forms.Form -Property @{ Text = 'Deskwire test'; TopMost = $true; KeyPreview = $true; StartPosition = 'CenterScreen'; Width = 400; Height = 160 }
        $f.add_KeyDown({ if ($_.KeyCode -eq 'F24') { $script:got = $true } })
        $f.Show(); $f.Activate()
        $p = Start-Process $client -ArgumentList "act $addr `"$Work\window`" 3 76" -PassThru -WindowStyle Hidden
        while (-not $p.HasExited) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 20 }
        [Windows.Forms.Application]::DoEvents()
        $f.Close()
        Assert-That 'keys reach an administrator window' $script:got
    }
    if (-not $ci) {
        # Build machines run this outside the session that is on screen.
        $p = Start-Process $client -ArgumentList "get $addr `"$Work\in`"" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$Work\get.txt"
        Start-Sleep 3
        Set-Clipboard -Path $PSCommandPath
        if (-not $p.WaitForExit(15000)) { Stop-Process -Id $p.Id -Force }
        Assert-That 'a file copied on Windows arrives' ((Get-Content "$Work\get.txt" -Raw) -match '(?m)^got ')
        $null = & $client put $addr "$env:SystemRoot\win.ini"
        Start-Sleep 1
        Assert-That 'a file copied on the client can be pasted' ("$([Windows.Forms.Clipboard]::GetFileDropList())" -match 'win\.ini')
    }
    if ($Signal) {
        New-Item -ItemType File $Signal | Out-Null
        # Escape, half-way through, says no to the prompt.
        & $client act $addr "$Work\prompt" 10 01
    }
} finally {
    if ($Keep) {
        Set-Content "$folder\data\trusted" '' -NoNewline
        'the service stays on, with no paired devices'
    } else {
        $p = Start-Process $app -ArgumentList '--service-off' -PassThru
        if (-not $p.WaitForExit(40000)) { Stop-Process -Id $p.Id -Force }
        Assert-That 'the service is gone' (-not (Get-Service Deskwire -ErrorAction SilentlyContinue))
        Assert-That 'its files are gone' (-not (Test-Path $folder))
        Assert-That 'nothing keeps running' (-not (Get-Process Deskwire-service -ErrorAction SilentlyContinue))
        Assert-That 'the firewall rule is gone' (-not (Get-NetFirewallRule -DisplayName 'Deskwire service' -ErrorAction SilentlyContinue))
    }
}
"$script:bad failed"
if ($script:bad) { exit 1 }
