# Copies real files through the Windows clipboard, in both directions, with the
# headless client as the other computer. Restores copied text afterwards.
# -Helper goes through the clipboard helper, as the Windows service does.
param([Parameter(Mandatory)][string]$Bin, [Parameter(Mandatory)][string]$Work, [switch]$Helper)
$script:bad = 0
Add-Type -AssemblyName System.Windows.Forms
function Assert-That($what, $ok) { if ($ok) { "ok    $what" } else { $script:bad++; "FAIL  $what" } }
# Names, sizes and contents of everything below the given paths.
function Get-Tree($paths) {
    foreach ($p in $paths) {
        Get-Item -LiteralPath $p; Get-ChildItem -LiteralPath $p -Recurse -ErrorAction SilentlyContinue
    }
}
function Get-Print($paths) {
    $rows = foreach ($p in $paths) {
        $root = (Split-Path $p).TrimEnd('\')
        foreach ($i in Get-Tree $p) {
            $name = $i.FullName.Substring($root.Length)
            if ($i.PSIsContainer) { "$name\" } else { "$name $((Get-FileHash -LiteralPath $i.FullName).Hash)" }
        }
    }
    ($rows | Sort-Object -Unique) -join "`n"
}
$dir = Join-Path $Work "files-$PID"
$src = "$dir\from\My folder"
New-Item -ItemType Directory -Force "$src\deep\empty" | Out-Null
$r = New-Object Random 5
$b = New-Object byte[] (30MB); $r.NextBytes($b); [IO.File]::WriteAllBytes("$src\deep\video.bin", $b)
$b = New-Object byte[] (3MB); $r.NextBytes($b); [IO.File]::WriteAllBytes("$dir\from\photo.jpg", $b)
[IO.File]::WriteAllText("$src\notes $([char]0xE9)$([char]0x5B57).txt", 'hello')
[IO.File]::WriteAllText("$src\nothing.txt", '')
$f = [IO.File]::Create("$dir\from\huge.bin"); $f.SetLength(1GB + 1); $f.Close()
$saved = Get-Clipboard -Raw
$do = {
    param($client, $addr)
    function Copy-And-Get($paths, $mbps) {
        $out = "$dir\get.txt"
        $p = Start-Process $client -ArgumentList "get $addr `"$dir\in`" $mbps" -WindowStyle Hidden -PassThru -RedirectStandardOutput $out
        Start-Sleep -Milliseconds 1200
        Set-Clipboard -LiteralPath $paths
        if (-not $p.WaitForExit(20000)) { Stop-Process -Id $p.Id -Force; 'timed out' }
        [IO.File]::ReadAllLines($out)
    }
    $l = Copy-And-Get @($src, "$dir\from\photo.jpg")
    $got = @($l | Where-Object { $_ -match '^got ' } | ForEach-Object { $_.Substring(4) })
    Assert-That 'files copied on Windows arrive intact' ($got.Count -eq 2 -and (Get-Print $got) -eq (Get-Print @($src, "$dir\from\photo.jpg")))
    Assert-That 'progress is shown while receiving' ($l -contains 'progress 0' -and $l -contains 'progress 100')
    $l | Where-Object { $_ -match ' MB in|ping' }

    $l = & $client put $addr $src
    Assert-That 'progress is shown while sending' ($l -contains 'progress 0' -and $l -contains 'progress 100')
    $pasted = @([Windows.Forms.Clipboard]::GetFileDropList())
    Assert-That 'files sent to Windows are ready to paste' ($pasted.Count -eq 1 -and (Get-Print $pasted) -eq (Get-Print $src))
    # Paste the way File Explorer does.
    New-Item -ItemType Directory -Force "$dir\pasted" | Out-Null
    (New-Object -ComObject Shell.Application).Namespace("$dir\pasted").Self.InvokeVerb('Paste')
    $want = Get-Print $src
    for ($i = 0; $i -lt 30; $i++) {
        Start-Sleep -Milliseconds 200
        $have = try { Get-Print "$dir\pasted\My folder" } catch { '' }
        if ($have -eq $want) { break }
    }
    Assert-That 'File Explorer pastes them' ($have -eq $want)
    Set-Clipboard -Value 'text again'

    $l = Copy-And-Get "$dir\from\huge.bin"
    Assert-That 'more than 1 GB is refused' ("$l" -match 'TooBig')

    'on a 14 Mbit/s link:'
    $l = Copy-And-Get "$dir\from\photo.jpg" 14
    Assert-That 'a slow link works too' ("$l" -match 'got ')
    $l | Where-Object { $_ -match ' MB in|ping' }
}
try { & (Join-Path $PSScriptRoot 'with-host.ps1') -Bin $Bin -Work $Work -Do $do -HostArgs $(if ($Helper) { '--clipboard-helper' }) }
catch { $script:bad++; "FAIL  the test stopped: $_" }
finally {
    if ($saved) { Set-Clipboard -Value $saved } else { Set-Clipboard -Value $null }
    Remove-Item -Recurse -Force -Confirm:$false $dir
}
"$script:bad failed"
