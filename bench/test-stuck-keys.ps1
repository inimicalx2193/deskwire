# Checks that no key stays held after the terminal host is stopped with Ctrl+C,
# and that a new host clears modifier keys left held by a crash.
# Needs the paired test keys that with-host.ps1 leaves in $Work.
param([Parameter(Mandatory)][string]$Bin, [Parameter(Mandatory)][string]$Work)
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class Kb {
  [DllImport("user32")] static extern short GetAsyncKeyState(int v);
  [DllImport("user32")] static extern void keybd_event(byte v, byte s, uint f, UIntPtr x);
  public static bool Down(int v) { return (GetAsyncKeyState(v) & 0x8000) != 0; }
  public static void RightCtrl(bool down) { keybd_event(0xA3, 0x1D, down ? 1u : 3u, UIntPtr.Zero); }
}
'@
$F24 = 0x87; $RCTRL = 0xA3; $addr = '127.0.0.1:47813'
$script:bad = 0
function Assert-That($what, $ok) { if ($ok) { "ok    $what" } else { $script:bad++; "FAIL  $what" } }
function Start-TestHost {
    $env:DESKWIRE_HOME = "$Work\dw-host"
    Start-Process "$Bin\deskwire-host.exe" -ArgumentList "--bind $addr" -WindowStyle Hidden -PassThru
    Start-Sleep -Milliseconds 800
}
# Presses Ctrl+C in another program's console.
$press = @'
param($target)
Add-Type -Namespace N -Name C -MemberDefinition '[DllImport("kernel32")] public static extern bool FreeConsole(); [DllImport("kernel32")] public static extern bool AttachConsole(uint p); [DllImport("kernel32")] public static extern bool SetConsoleCtrlHandler(IntPtr h, bool a); [DllImport("kernel32")] public static extern bool GenerateConsoleCtrlEvent(uint e, uint g);'
[void][N.C]::FreeConsole(); [void][N.C]::AttachConsole([uint32]$target); [void][N.C]::SetConsoleCtrlHandler([IntPtr]::Zero, $true)
[void][N.C]::GenerateConsoleCtrlEvent(0, 0); Start-Sleep -Milliseconds 300
'@
$script = "$Work\press-ctrl-c.ps1"
[IO.File]::WriteAllText($script, $press)

$h = Start-TestHost
$c = $null
try {
    $env:DESKWIRE_HOME = "$Work\dw-client"
    $c = Start-Process "$Bin\deskwire-test.exe" -ArgumentList "hold $addr" -WindowStyle Hidden -PassThru
    Start-Sleep -Milliseconds 1200
    Assert-That 'the client holds a key' ([Kb]::Down($F24))
    Start-Process powershell.exe -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$script`" $($h.Id)" -WindowStyle Hidden -Wait
    Assert-That 'Ctrl+C stops the host' ($h.WaitForExit(3000))
    Assert-That 'the held key was released' (-not [Kb]::Down($F24))

    [Kb]::RightCtrl($true)
    Assert-That 'a Ctrl key is left held, as after a crash' ([Kb]::Down($RCTRL))
    $h = Start-TestHost
    Assert-That 'a new host clears it' (-not [Kb]::Down($RCTRL))
} finally {
    [Kb]::RightCtrl($false)
    foreach ($p in $h, $c) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force } }
    Remove-Item $script -ErrorAction SilentlyContinue
}
"$script:bad failed"
