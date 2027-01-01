# hand.ps1 <exe> <arguments file> <steps file> <out folder>: goes through docs/CHECKLIST.md without a person.
# The app runs on a Windows desktop of its own that nobody sees, with a data folder of its own. Its windows and
# file dialogs are real; keys and mouse come as window messages. One step a line: click, right, ctrlclick, double
# or move x y; drag x y x y; keys ctrl-k ctrl-c; type text; file path (fills in a file dialog); cancel; replace yes;
# dpi 144 width height; wait ms; shot name; dialogshot name.
param($Exe, $ArgFile, $StepFile, $Out, [int]$W = 1440, [int]$H = 900, [switch]$Inside)
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System; using System.Collections.Generic; using System.Drawing; using System.Runtime.InteropServices; using System.Text; using System.Threading;
public static class Hand {
 const string U = "user32.dll";
 [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct SI { public int cb; public string r, desktop, title; public int x, y, xs, ys, xc, yc, fill, flags; public short show, r2; public IntPtr r3, i, o, e; }
 [StructLayout(LayoutKind.Sequential)] struct PI { public IntPtr p, t; public int pid, tid; }
 [DllImport(U, CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr CreateDesktopW(string n, IntPtr a, IntPtr b, int f, uint acc, IntPtr s);
 [DllImport(U)] static extern bool CloseDesktop(IntPtr d);
 [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool CreateProcessW(string a, StringBuilder c, IntPtr p, IntPtr t, bool inh, uint f, IntPtr env, string dir, ref SI si, out PI pi);
 [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr h, uint ms); [DllImport("kernel32.dll")] static extern bool TerminateProcess(IntPtr h, uint c);
 public static string OnDesktop(string name, string cmd, uint ms) { var d = CreateDesktopW(name, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero); if (d == IntPtr.Zero) return "no desktop " + Marshal.GetLastWin32Error();
  var si = new SI(); si.cb = Marshal.SizeOf(si); si.desktop = "WinSta0\\" + name; PI pi; if (!CreateProcessW(null, new StringBuilder(cmd), IntPtr.Zero, IntPtr.Zero, false, 0x08000000, IntPtr.Zero, null, ref si, out pi)) return "no process " + Marshal.GetLastWin32Error();
  var r = WaitForSingleObject(pi.p, ms); if (r != 0) TerminateProcess(pi.p, 1); CloseDesktop(d); return r == 0 ? "done" : "TIMEOUT"; }
 public struct R { public int L, T, Rt, B; }
 [DllImport(U)] public static extern bool SetProcessDPIAware(); [DllImport(U)] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f); [DllImport(U)] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f); [DllImport(U)] public static extern bool SetForegroundWindow(IntPtr h);
 [DllImport(U)] static extern bool GetWindowRect(IntPtr h, out R r); [DllImport(U)] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l); [DllImport(U, CharSet = CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, string l); [DllImport(U, CharSet = CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, StringBuilder l);
 delegate bool F(IntPtr h, IntPtr l); [DllImport(U)] static extern bool EnumWindows(F f, IntPtr l); [DllImport(U)] static extern bool EnumChildWindows(IntPtr p, F f, IntPtr l); [DllImport(U)] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p); [DllImport(U)] static extern bool IsWindowVisible(IntPtr h); [DllImport(U)] static extern int GetDlgCtrlID(IntPtr h);
 [DllImport(U, CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n); [DllImport(U, CharSet = CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
 [DllImport(U)] static extern bool AttachThreadInput(uint a, uint b, bool on); [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId(); [DllImport(U)] static extern bool SetKeyboardState(byte[] s); [DllImport(U)] static extern uint MapVirtualKeyW(uint c, uint t); [DllImport(U)] static extern IntPtr SetFocus(IntPtr h);
 static string Class(IntPtr h) { var s = new StringBuilder(200); GetClassNameW(h, s, 200); return s.ToString(); } public static string Title(IntPtr h) { var s = new StringBuilder(300); GetWindowTextW(h, s, 300); return s.ToString(); }
 public static List<IntPtr> Windows(int pid) { var all = new List<IntPtr>(); EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid && IsWindowVisible(h)) all.Add(h); return true; }, IntPtr.Zero); return all; }
 public static IntPtr AppWindow(int pid) { foreach (var h in Windows(pid)) { R r; GetWindowRect(h, out r); if (Class(h) != "#32770" && r.Rt - r.L > 300 && r.B - r.T > 200) return h; } return IntPtr.Zero; }
 public static IntPtr Dialog(int pid, IntPtr not) { for (int i = 0; i < 100; i++) { foreach (var h in Windows(pid)) if (Class(h) == "#32770" && h != not) return h; Thread.Sleep(100); } return IntPtr.Zero; }
 public static string Fill(IntPtr d, string path) { Thread.Sleep(900); IntPtr edit = IntPtr.Zero; for (int i = 0; i < 40 && edit == IntPtr.Zero; i++) { EnumChildWindows(d, (h, l) => { if (Class(h) == "Edit" && IsWindowVisible(h)) { int id = GetDlgCtrlID(h); if (id == 1148 || id == 1001) edit = h; } return true; }, IntPtr.Zero); Thread.Sleep(100); }
  if (edit == IntPtr.Zero) return "no field for the name"; var was = new StringBuilder(500); SendMessageW(edit, 13, (IntPtr)500, was); SendMessageW(edit, 12, IntPtr.Zero, path); Thread.Sleep(200); PostMessageW(d, 0x111, (IntPtr)1, IntPtr.Zero); return "\"" + Title(d) + "\" proposed \"" + was + "\""; }
 public static void Shot(IntPtr h, string to) { R r; GetWindowRect(h, out r); using (var b = new Bitmap(r.Rt - r.L, r.B - r.T)) { using (var g = Graphics.FromImage(b)) { var dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); } b.Save(to); } }
 static void Hold(IntPtr h, bool ctrl, bool shift, bool alt, ThreadStart what) { uint p; uint t = GetWindowThreadProcessId(h, out p), me = GetCurrentThreadId(); AttachThreadInput(me, t, true); var s = new byte[256]; if (ctrl) s[17] = s[162] = 0x80; if (shift) s[16] = s[160] = 0x80; if (alt) s[18] = s[164] = 0x80; SetKeyboardState(s); what(); Thread.Sleep(120); SetKeyboardState(new byte[256]); AttachThreadInput(me, t, false); }
 public static void Key(IntPtr h, string k) { bool c = k.Contains("ctrl-"), s = k.Contains("shift-"), a = k.Contains("alt-"); string n = k.Substring(k.LastIndexOf('-') + 1); uint v = n.Length == 1 ? (uint)char.ToUpper(n[0]) : n[0] == 'f' && n.Length < 4 ? 111 + uint.Parse(n.Substring(1)) : n == "enter" ? 13u : n == "escape" ? 27u : n == "tab" ? 9u : n == "down" ? 40u : n == "up" ? 38u : n == "home" ? 36u : n == "end" ? 35u : n == "right" ? 39u : 0u;
  var l = (IntPtr)(1 | (MapVirtualKeyW(v, 0) << 16) | (a ? 1u << 29 : 0)); Hold(h, c, s, a, () => { PostMessageW(h, a && !c ? 0x104u : 0x100u, (IntPtr)v, l); Thread.Sleep(80); PostMessageW(h, a && !c ? 0x105u : 0x101u, (IntPtr)v, (IntPtr)(l.ToInt64() | 0xC0000000L)); }); }
 [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool i, int p); [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, IntPtr n, uint t, uint x); [DllImport("kernel32.dll")] static extern bool WriteProcessMemory(IntPtr p, IntPtr a, int[] b, IntPtr n, IntPtr w);
 [DllImport(U, EntryPoint = "SendMessageTimeoutW", SetLastError = true)] static extern IntPtr SendRect(IntPtr h, uint m, IntPtr w, ref R l, uint f, uint ms, out IntPtr r);
 public static void Dpi(IntPtr h, int pid, int dpi, int w, int t) { ShowWindow(h, 9); Thread.Sleep(300); var r = new R { L = 0, T = 0, Rt = w, B = t }; IntPtr got; var ok = SendRect(h, 0x2E0, (IntPtr)(dpi << 16 | dpi), ref r, 2, 5000, out got); Last = ok + " error " + Marshal.GetLastWin32Error(); }
 public static string Last; [DllImport(U)] static extern bool ShowWindow(IntPtr h, int c);
 static IntPtr At(int x, int y) { return (IntPtr)((y << 16) | (x & 0xffff)); }
 public static void Move(IntPtr h, int x, int y, int held) { PostMessageW(h, 0x200, (IntPtr)held, At(x, y)); }
 public static void Click(IntPtr h, int x, int y, string kind) { bool right = kind == "right"; int m = kind == "ctrlclick" ? 8 : 0; Hold(h, m != 0, false, false, () => { Move(h, x, y, m); Thread.Sleep(120); for (int i = 0; i < (kind == "double" ? 2 : 1); i++) { PostMessageW(h, right ? 0x204u : 0x201u, (IntPtr)(m | (right ? 2 : 1)), At(x, y)); Thread.Sleep(40); PostMessageW(h, right ? 0x205u : 0x202u, (IntPtr)m, At(x, y)); Thread.Sleep(40); } }); }
 public static void Drag(IntPtr h, int x, int y, int x2, int y2) { Move(h, x, y, 0); Thread.Sleep(80); PostMessageW(h, 0x201, (IntPtr)1, At(x, y)); for (int i = 1; i <= 8; i++) { Thread.Sleep(30); Move(h, x + (x2 - x) * i / 8, y + (y2 - y) * i / 8, 1); } Thread.Sleep(60); PostMessageW(h, 0x202, IntPtr.Zero, At(x2, y2)); }
}
'@
[void](New-Item -ItemType Directory -Force $Out)
if (!$Inside) { $q = '"'; $cmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File $q$PSCommandPath$q -Exe $q$Exe$q -ArgFile $q$ArgFile$q -StepFile $q$StepFile$q -Out $q$Out$q -W $W -H $H -Inside"; $r = [Hand]::OnDesktop("SqlStudioHand$PID", $cmd, 100000); Get-Content "$Out\log.txt"; $r; return }
$log = "$Out\log.txt"; 'started' | Set-Content $log -Encoding utf8; function Say($t) { $t | Add-Content $log -Encoding utf8 }
trap { Say "FAILED: $_"; if ($p -and !$p.HasExited) { $p.Kill() }; exit 1 }
[void][Hand]::SetProcessDPIAware(); $data = "$Out\data"; [void](New-Item -ItemType Directory -Force $data)
$i = New-Object Diagnostics.ProcessStartInfo $Exe, ((Get-Content $ArgFile -Raw).Trim()); $i.UseShellExecute = $false; $i.EnvironmentVariables['LOCALAPPDATA'] = $data; $p = [Diagnostics.Process]::Start($i)
$h = [IntPtr]::Zero; foreach ($n in 1..600) { $h = [Hand]::AppWindow($p.Id); if ($h -ne [IntPtr]::Zero) { break }; Start-Sleep -Milliseconds 10 }; if ($h -eq [IntPtr]::Zero) { throw 'no window' }
[void][Hand]::SetWindowPos($h, [IntPtr]0, 0, 0, $W, $H, 0); [void][Hand]::SetForegroundWindow($h); Start-Sleep -Milliseconds 2500
foreach ($s in (Get-Content $StepFile -Encoding utf8 | Where-Object { $_.Trim() -and $_ -notlike '#*' })) { $k, $v = $s.Trim() -split ' ', 2; $xy = @($v -split '[ ,]')
 if ($p.HasExited) { Say "THE APP IS GONE before: $s"; break }
 switch -regex ($k) {
  '^(click|right|ctrlclick|double)$' { [Hand]::Click($h, $xy[0], $xy[1], $k) } '^move$' { [Hand]::Move($h, $xy[0], $xy[1], 0) } '^drag$' { [Hand]::Drag($h, $xy[0], $xy[1], $xy[2], $xy[3]) }
  '^keys$' { foreach ($one in $v -split ' ') { [Hand]::Key($h, $one) } } '^type$' { foreach ($c in $v.ToCharArray()) { [void][Hand]::PostMessageW($h, 0x102, [IntPtr][int]$c, [IntPtr]1); Start-Sleep -Milliseconds 12 } }
  '^dpi$' { [Hand]::Dpi($h, $p.Id, $xy[0], $xy[1], $xy[2]); Say "dpi: $([Hand]::Last)" } '^wait$' { Start-Sleep -Milliseconds ([int]$v) } '^shot$' { [Hand]::Shot($h, "$Out\$v.png") }
  '^file$' { $d = [Hand]::Dialog($p.Id, [IntPtr]::Zero); if ($d -eq [IntPtr]::Zero) { Say "NO DIALOG for $v" } else { Say "$(([Hand]::Fill($d, $v))) -> $v" } }
  '^dialogshot$' { $d = [Hand]::Dialog($p.Id, [IntPtr]::Zero); Start-Sleep -Milliseconds 800; [Hand]::Shot($d, "$Out\$v.png"); Say "dialog `"$([Hand]::Title($d))`"" }
  '^cancel$' { $d = [Hand]::Dialog($p.Id, [IntPtr]::Zero); Start-Sleep -Milliseconds 800; Say "cancel `"$([Hand]::Title($d))`""; [void][Hand]::PostMessageW($d, 0x111, [IntPtr]2, [IntPtr]0) }
  '^replace$' { $a = [Hand]::Dialog($p.Id, [IntPtr]::Zero); Start-Sleep -Milliseconds 900; foreach ($w in [Hand]::Windows($p.Id)) { Say "open: `"$([Hand]::Title($w))`"" }; $n = if ($v -eq 'yes') { 6 } else { 7 }; foreach ($w in [Hand]::Windows($p.Id)) { if ($w -ne $h) { [void][Hand]::PostMessageW($w, 0x466, [IntPtr]$n, [IntPtr]0) } } }
 }; Start-Sleep -Milliseconds 250 }
Say "title at the end: $([Hand]::Title($h))"; if (!$p.HasExited) { $p.Kill() }; Say 'finished'
