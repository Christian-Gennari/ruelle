# Flushes and ejects the Kobo drive, like "Eject" in Explorer. Needs no admin rights.
# Fails without ejecting when a program still uses the drive.
param([string]$Drive)
$ErrorActionPreference = 'Stop'
if (-not $Drive) {
  $Drive = (Get-Volume | Where-Object FileSystemLabel -eq 'KOBOeReader' | Select-Object -First 1).DriveLetter
}
if (-not $Drive) { throw 'no KOBOeReader drive found' }
if (-not (Test-Path "${Drive}:\.kobo\version")) { throw "${Drive}: is not a Kobo" }
Add-Type -TypeDefinition @'
using System; using System.ComponentModel; using System.Runtime.InteropServices; using Microsoft.Win32.SafeHandles;
public static class KoboVolume {
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
  static extern SafeFileHandle CreateFile(string n, uint a, uint s, IntPtr p, uint c, uint f, IntPtr t);
  [DllImport("kernel32.dll", SetLastError=true)]
  static extern bool DeviceIoControl(SafeFileHandle h, uint c, byte[] i, int il, byte[] o, int ol, out int r, IntPtr ov);
  [DllImport("kernel32.dll", SetLastError=true)]
  static extern bool FlushFileBuffers(SafeFileHandle h);
  public static void Eject(string drive) {
    int r;
    using (var h = CreateFile(@"\\.\" + drive + ":", 0xC0000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero)) {
      if (h.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error(), "open volume");
      FlushFileBuffers(h);
      bool locked = false;
      for (int i = 0; i < 20 && !locked; i++) {
        locked = DeviceIoControl(h, 0x90018, null, 0, null, 0, out r, IntPtr.Zero);
        if (!locked) System.Threading.Thread.Sleep(500);
      }
      if (!locked) throw new Win32Exception(Marshal.GetLastWin32Error(), "drive is in use");
      if (!DeviceIoControl(h, 0x90020, null, 0, null, 0, out r, IntPtr.Zero)) throw new Win32Exception(Marshal.GetLastWin32Error(), "dismount");
      DeviceIoControl(h, 0x2D4804, new byte[]{0}, 1, null, 0, out r, IntPtr.Zero);
      if (!DeviceIoControl(h, 0x2D4808, null, 0, null, 0, out r, IntPtr.Zero)) throw new Win32Exception(Marshal.GetLastWin32Error(), "eject");
    }
  }
}
'@
[KoboVolume]::Eject($Drive)
"ejected ${Drive}:"
