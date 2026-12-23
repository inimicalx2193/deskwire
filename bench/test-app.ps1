# Clicks through the Windows app with test keys on a loopback port, using the
# headless client as the paired device. Saves pictures of the window in $Work.
param([Parameter(Mandatory)][string]$Bin, [Parameter(Mandatory)][string]$Work)
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public static class Win {
  [DllImport("user32", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr p, IntPtr a, string c, string t);
  [DllImport("user32")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  [DllImport("user32")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
  [DllImport("user32", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, StringBuilder s);
  [DllImport("user32")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32")] public static extern bool SetProcessDPIAware();
  [DllImport("user32")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L, T, X, B; }
  [DllImport("user32")] static extern bool GetWindowRect(IntPtr h, out R r);
  public static IntPtr Find(uint pid) {
    IntPtr h = IntPtr.Zero;
    while ((h = FindWindowExW(IntPtr.Zero, h, "DeskwireHost", null)) != IntPtr.Zero) { uint p; GetWindowThreadProcessId(h, out p); if (p == pid) return h; }
    return IntPtr.Zero;
  }
  public static string Text(IntPtr h, int id) { var b = new StringBuilder(20000); SendMessageW(GetDlgItem(h, id), 0x0D, (IntPtr)b.Capacity, b); return b.ToString(); }
  public static void Click(IntPtr h, int id) { PostMessageW(GetDlgItem(h, id), 0xF5, IntPtr.Zero, IntPtr.Zero); System.Threading.Thread.Sleep(400); }
  public static void Shot(IntPtr h, string f) {
    R r; GetWindowRect(h, out r);
    using (var b = new System.Drawing.Bitmap(r.X - r.L, r.B - r.T)) {
      using (var g = System.Drawing.Graphics.FromImage(b)) { var dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
      b.Save(f);
    }
  }
}
'@ -ReferencedAssemblies System.Drawing
[void][Win]::SetProcessDPIAware()
$script:bad = 0
function Assert-That($what, $ok) { if ($ok) { "ok    $what" } else { $script:bad++; "FAIL  $what" } }

$addr = '127.0.0.1:47812'
$keys = Join-Path $Work "dw-app-$PID"
$env:DESKWIRE_HOME = "$keys\host"
$app = Start-Process "$Bin\deskwire-app.exe" -ArgumentList "--bind $addr" -PassThru
try {
    $env:DESKWIRE_HOME = "$keys\client"
    $client = "$Bin\deskwire-test.exe"
    Start-Sleep -Milliseconds 1500
    $h = [Win]::Find($app.Id)
    Assert-That 'window opens' ($h -ne [IntPtr]::Zero -and [Win]::IsWindowVisible($h))
    Assert-That 'no code until asked' ([Win]::Text($h, 103) -eq '')
    [Win]::Click($h, 102)
    $code = [Win]::Text($h, 103)
    Assert-That 'a code appears' ($code -match '^(\w{4}-){3}\w{4}$')
    [Win]::Shot($h, "$Work\app-code.png")
    [Win]::Click($h, 102)
    Assert-That 'pairing can be stopped' ([Win]::Text($h, 103) -eq '')
    $ErrorActionPreference = 'SilentlyContinue'
    $r = & $client pair $addr $code
    Assert-That 'a stopped code is refused' ("$r" -notmatch 'paired')
    [Win]::Click($h, 102)
    $new = [Win]::Text($h, 103)
    Assert-That 'each code is new' ($new -and $new -ne $code)
    $r = & $client pair $addr $new
    Start-Sleep -Milliseconds 700
    Assert-That 'the new code pairs' ("$r" -match 'paired')
    Assert-That 'the window says so' ([Win]::Text($h, 104) -match 'Paired with 127')

    $run = Start-Process $client -ArgumentList "run $addr app 4" -WindowStyle Hidden -PassThru -RedirectStandardOutput "$keys\run.txt"
    Start-Sleep -Milliseconds 1800
    [Win]::Click($h, 108)
    [Win]::Shot($h, "$Work\app-connected.png")
    $log = [Win]::Text($h, 110)
    Assert-That 'the log shows the connection' ($log -match '127\.0\.0\.1:\d+ connected')
    Assert-That 'the log has no codes' (-not $log.Contains($new) -and -not $log.Contains($code))
    $run.WaitForExit()
    Get-Content "$keys\run.txt" | Select-String '==|capture to|exact'
    & $client input $addr
    Start-Sleep -Milliseconds 800
    Assert-That 'the log shows the disconnection' ([Win]::Text($h, 110) -match 'disconnected')
    Assert-That 'the log file is written' ((Get-Content "$keys\host\log.txt" -Raw) -match 'connected')

    [Win]::Click($h, 107)
    $run = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').Deskwire
    Assert-That 'start at sign-in turns on' ($run -match 'deskwire-app\.exe" --hidden$')
    [Win]::Click($h, 107)
    $run = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').Deskwire
    Assert-That 'and off again' (-not $run)

    [void][Win]::PostMessageW($h, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 500
    Assert-That 'closing hides the window but keeps running' (-not $app.HasExited -and -not [Win]::IsWindowVisible($h))
    Assert-That 'a hidden app still accepts the paired device' ("$(& $client run $addr hidden 1)" -match 'frames')
    [Win]::Click($h, 109)
    Assert-That 'Quit ends it' ($app.WaitForExit(3000))
} finally {
    if (-not $app.HasExited) { Stop-Process -Id $app.Id -Force }
    Remove-Item -Recurse -Force -Confirm:$false $keys -ErrorAction SilentlyContinue
}
"$script:bad failed"
