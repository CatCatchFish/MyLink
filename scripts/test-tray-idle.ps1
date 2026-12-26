# Run after cargo build --locked --release --bin mylink-app on a Windows desktop.
param(
    [string]$Binary = "$PSScriptRoot\..\target\release\mylink-app.exe",
    [ValidateRange(1,60)][int]$Seconds = 3,
    [ValidateRange(1,10)][int]$Rounds = 3,
    [switch]$MeasureFrequency,
    [switch]$ReportOnly
)
$ErrorActionPreference = 'Stop'
if (-not ('MyLinkTrayCheck' -as [type])) {
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public class MyLinkTrayCheck {
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, int msg, IntPtr w, IntPtr l);
[DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb,IntPtr extra);
delegate bool EnumProc(IntPtr h, IntPtr extra);
[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out int id);
[DllImport("user32.dll",CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h,StringBuilder text,int len);
[DllImport("user32.dll",CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h,StringBuilder text,int len);
[DllImport("kernel32.dll")] static extern bool QueryProcessCycleTime(IntPtr h,out ulong cycles);
public static ulong Cycles(IntPtr h){ulong n; QueryProcessCycleTime(h,out n); return n;}
public static IntPtr Find(int pid, bool tray) {
    IntPtr result = IntPtr.Zero;
    EnumWindows((h,e) => {
        int id;
        GetWindowThreadProcessId(h, out id);
        if (id != pid) return true;
        var b = new StringBuilder(100);
        if (tray) GetClassName(h,b,100); else GetWindowText(h,b,100);
        if (b.ToString() == (tray ? "tray_icon_app" : "MyLink")) result = h;
        return result == IntPtr.Zero;
    }, IntPtr.Zero);
    return result;
}
}
'@

}

function Wait-MyLinkWindow($Process, [bool]$Visible) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($Process.HasExited) { throw 'MyLink exited unexpectedly' }
        $window = [MyLinkTrayCheck]::Find($Process.Id, $false)
        if ($window -ne [IntPtr]::Zero -and [MyLinkTrayCheck]::IsWindowVisible($window) -eq $Visible) {
            return $window
        }
        Start-Sleep -Milliseconds 100
    } while ($timer.Elapsed.TotalSeconds -lt 10)
    throw "Window visibility did not reach $Visible"
}

function Measure-MyLinkInterval {
    if (!$MeasureFrequency) {
        Start-Sleep -Seconds $Seconds
        return ''
    }
    # Windows reports performance relative to nominal frequency, including boost.
    $samples = Get-Counter '\Processor Information(_Total)\% Processor Performance','\Processor Information(_Total)\% Processor Time' -MaxSamples $Seconds
    $values = $samples.CounterSamples
    $perf = ($values | Where-Object Path -Like '*performance' | Measure-Object CookedValue -Average).Average
    $load = ($values | Where-Object Path -Like '*time' | Measure-Object CookedValue -Average).Average
    return 'estimatedGHz={0:N3} systemCPU={1:N2}%' -f ($nominalMHz * $perf / 100000),$load
}
if ($MeasureFrequency) {
    $nominalMHz = (Get-CimInstance Win32_Processor | Select-Object -First 1).MaxClockSpeed
    "app=off nominalMHz=$nominalMHz $(Measure-MyLinkInterval)"
}
if (Get-Process -Name mylink-app -ErrorAction SilentlyContinue) {
    throw 'Exit MyLink before running the isolated tray test.'
}
$original = $env:APPDATA
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
try {
    $env:APPDATA = $root
    New-Item -ItemType Directory -Path "$root\MyLink" | Out-Null
    foreach ($minimized in $true, $false) {
        @{ host_auto_start=$false; start_minimized=$true; clipboard_sync=$false } |
            ConvertTo-Json | Set-Content "$root\MyLink\config.json" -Encoding ascii
        $options = @{ FilePath=$Binary; PassThru=$true; WindowStyle='Hidden' }
        if ($minimized) { $options.ArgumentList='--background' }
        $p = Start-Process @options
        try {
            Start-Sleep -Seconds 2
            $window = Wait-MyLinkWindow $p (!$minimized)
            if ($minimized) {
                # A second ordinary launch must wake the original host.
                $duplicate = Start-Process -FilePath $Binary -PassThru -WindowStyle Hidden
                if (!$duplicate.WaitForExit(5000)) { throw 'Duplicate host did not exit' }
                $window = Wait-MyLinkWindow $p $true
                Start-Sleep -Milliseconds 500
                if (![MyLinkTrayCheck]::PostMessageW($window,16,0,0)) { throw 'Close failed' }
                $window = Wait-MyLinkWindow $p $false
            }
            foreach ($round in 1..$Rounds) {
                if ($round -gt 1) {
                    $tray = [MyLinkTrayCheck]::Find($p.Id, $true)
                    # tray-icon 0.20.1 callback message and WM_LBUTTONUP.
                    if ($tray -eq [IntPtr]::Zero -or ![MyLinkTrayCheck]::PostMessageW($tray,6002,0,514)) {
                        throw 'Cannot restore the test window'
                    }
                    $window = Wait-MyLinkWindow $p $true
                    Start-Sleep -Milliseconds 900
                }
                if (!$minimized -or $round -gt 1) {
                    if (![MyLinkTrayCheck]::PostMessageW($window,16,0,0)) { throw 'WM_CLOSE failed' }
                    $window = Wait-MyLinkWindow $p $false
                }
                Start-Sleep -Seconds 1
                $p.Refresh()
                $base = $p.CPU
                $cycles = [MyLinkTrayCheck]::Cycles($p.Handle)
                $timer = [Diagnostics.Stopwatch]::StartNew()
                $system = Measure-MyLinkInterval
                $p.Refresh()
                if ($p.HasExited -or [MyLinkTrayCheck]::IsWindowVisible($window)) { throw 'Expected tray mode' }
                $usage = ($p.CPU - $base) * 100 / $timer.Elapsed.TotalSeconds
                $delta = [MyLinkTrayCheck]::Cycles($p.Handle) - $cycles
                "background=$minimized round=$round single-core={0:N2}% cycles=$delta $system" -f $usage
                if (!$ReportOnly -and $usage -gt 5) { throw 'High CPU usage while hidden' }
            }
        } finally {
            if (!$p.HasExited) {
                Stop-Process -InputObject $p
                if (!$p.WaitForExit(5000)) { throw 'Timed out stopping tray test' }
            }
        }
    }
} finally {
    $env:APPDATA = $original
    Remove-Item -LiteralPath "$root\MyLink\config.json" -ErrorAction SilentlyContinue
    [IO.Directory]::Delete("$root\MyLink", $false)
    [IO.Directory]::Delete($root, $false)
}
