// Measures SSMS and our app from outside, in the same way; the results are in docs/COMPARISON.md.
// usage: compare.exe ssms|ours small|big seconds-idle picture.png, with small.sql and big.sql beside it.
// Nobody may use the computer meanwhile: it stops when somebody does. SSMS runs in a profile of its own
// (/RootSuffix Compare), whose first questions have to be answered once by hand.
using System; using System.Collections.Generic; using System.Data.SqlClient; using System.Diagnostics; using System.Drawing; using System.Drawing.Imaging; using System.Linq; using System.Management; using System.Runtime.InteropServices; using System.Threading;
class P {
 [DllImport("user32.dll")] static extern bool EnumWindows(F f, IntPtr l); delegate bool F(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p); [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h); [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr h);
 [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out R r); [DllImport("user32.dll")] static extern bool SetProcessDPIAware(); [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h,int c); [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr a,int x,int y,int w,int t,uint f); [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h); [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr h,uint m,IntPtr w,IntPtr l); [DllImport("user32.dll")] static extern IntPtr SendMessageTimeoutW(IntPtr h,uint m,IntPtr w,IntPtr l,uint f,uint t,out IntPtr r); [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Pt p); [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h,uint f); [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint n);
 [DllImport("kernel32.dll")] static extern bool GetSystemTimes(out long i,out long k,out long u);
 struct R { public int L,T,Rt,B; } struct Pt { public int X,Y; }
 static Stopwatch t; static void Say(string k, object v){ Console.WriteLine(k+"="+v); }
 static IntPtr Main_(int pid){ IntPtr best=IntPtr.Zero; int area=0; EnumWindows((h,l)=>{ uint p; GetWindowThreadProcessId(h,out p); if(p==pid&&IsWindowVisible(h)){ R r; GetWindowRect(h,out r); int a=(r.Rt-r.L)*(r.B-r.T); if(a>area&&r.Rt-r.L>1000&&r.B-r.T>650){best=h;area=a;} } return true; },IntPtr.Zero); return best; }
 static List<int> Tree(int pid){ var kids=new Dictionary<int,List<int>>(); foreach(ManagementObject o in new ManagementObjectSearcher("SELECT ProcessId,ParentProcessId FROM Win32_Process").Get()){ int c=Convert.ToInt32(o["ProcessId"]),q=Convert.ToInt32(o["ParentProcessId"]); if(!kids.ContainsKey(q))kids[q]=new List<int>(); kids[q].Add(c);} var r=new List<int>{pid}; for(int i=0;i<r.Count;i++) if(kids.ContainsKey(r[i])) foreach(int c in kids[r[i]]) if(!r.Contains(c)) r.Add(c); return r; }
 static string Mem(int pid){ double pr=0,ws=0; int n=0; foreach(int i in Tree(pid)) try{ var p=Process.GetProcessById(i); pr+=p.PrivateMemorySize64; ws+=p.WorkingSet64; n++; }catch{} return string.Format("{0:0}|{1:0}|{2}",pr/1048576,ws/1048576,n); }
 static Bitmap shot; static Graphics gr; static Rectangle reg;
 static IntPtr own; static string who=""; static bool Ours(){ foreach(var q in new[]{new[]{0,0},new[]{reg.Width-1,0},new[]{0,reg.Height-1},new[]{reg.Width-1,reg.Height-1},new[]{reg.Width/2,reg.Height/2}}){ Pt z; z.X=reg.X+q[0]; z.Y=reg.Y+q[1]; var top=GetAncestor(WindowFromPoint(z),2); uint tp,op; GetWindowThreadProcessId(top,out tp); GetWindowThreadProcessId(own,out op); if(tp!=op){ try{ who=Process.GetProcessById((int)tp).ProcessName; }catch{ who="?"; } return false; } } return true; }
 [StructLayout(LayoutKind.Sequential)] struct LI { public uint size,time; } [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LI i); static uint Input(){ var i=new LI(); i.size=8; GetLastInputInfo(ref i); return i.time; } [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h,IntPtr dc,uint f);
 static uint input0; static void Check(){ if(Input()!=input0) throw new Exception("somebody uses the computer"); if(!Ours()) throw new Exception("the window is covered by "+who); }
 static byte[] Grab(){ Check();  gr.CopyFromScreen(reg.Location,Point.Empty,reg.Size); var d=shot.LockBits(new Rectangle(Point.Empty,reg.Size),ImageLockMode.ReadOnly,PixelFormat.Format32bppRgb); var b=new byte[d.Stride*d.Height]; Marshal.Copy(d.Scan0,b,0,b.Length); shot.UnlockBits(d); return b; }
 // Letters make many steps from light to dark along a line; an empty pane has nearly none.
 static int Steps(byte[] b){ int w=reg.Width*4,n=0; for(int y=0;y<reg.Height;y+=2){ for(int x=4;x<w;x+=4){ int i=y*w+x; if(Math.Abs(b[i+1]-b[i-3])>60)n++; } } return n; }
 static object Sql(SqlConnection c,string s){ using(var q=c.CreateCommand()){q.CommandText=s;q.CommandTimeout=60;return q.ExecuteScalar();} }
 static int Main(string[] a){
  SetProcessDPIAware(); timeBeginPeriod(1); bool ssms=a[0]=="ssms"; string dir=AppDomain.CurrentDomain.BaseDirectory, file=dir+a[1]+".sql"; Process.GetCurrentProcess().PriorityClass=ProcessPriorityClass.AboveNormal;
  var c=new SqlConnection(@"Server=(localdb)\SqlStudioDev;Database=SqlStudioBench;Integrated Security=true;Application Name=observer;Connect Timeout=60"); c.Open();
  Sql(c,"SELECT COUNT_BIG(CHECKSUM(Name,Note)) FROM (SELECT TOP 1000000 * FROM dbo.Big) x");
  string pid=""; string mine=ssms?"program_name LIKE '%Management Studio - Query%'":"program_name = 'SqlStudio'";
  var si=new ProcessStartInfo{UseShellExecute=false};
  if(ssms){ si.FileName=@"C:\Program Files\Microsoft SQL Server Management Studio 22\Release\Common7\IDE\SSMS.exe"; si.Arguments="\""+file+"\" -S \"(localdb)\\SqlStudioDev\" -d SqlStudioBench -C -N Optional /RootSuffix Compare"; }
  else { si.FileName=@"C:\dev\tests\sql-studio\target\ship\small\app.exe"; si.Arguments="-S \"(localdb)\\SqlStudioDev\" -d SqlStudioBench"; if(System.IO.Directory.Exists(dir+"data")) System.IO.Directory.Delete(dir+"data",true); System.IO.Directory.CreateDirectory(dir+"data"); si.EnvironmentVariables["LOCALAPPDATA"]=dir+"data"; }
  long i0,k0,u0; GetSystemTimes(out i0,out k0,out u0);
  input0=Input(); t=Stopwatch.StartNew(); var p=Process.Start(si); try { IntPtr w=IntPtr.Zero; double shown=0,ready=0;
  while(t.Elapsed.TotalSeconds<90){ if(w==IntPtr.Zero){ w=Main_(p.Id); if(w!=IntPtr.Zero) shown=t.Elapsed.TotalMilliseconds; }
   else { w=Main_(p.Id); if(IsWindowEnabled(w)&&(int)Sql(c,"SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE status='sleeping' AND "+(ssms?"host_process_id="+p.Id+" AND ":"")+mine)>0){ IntPtr x; if(SendMessageTimeoutW(w,0,IntPtr.Zero,IntPtr.Zero,0,10000,out x)!=IntPtr.Zero){ ready=t.Elapsed.TotalMilliseconds; break; } } }
   Thread.Sleep(5); }
  if(ready==0){ Say("FAILED","never connected"); try{p.Kill();}catch{} return 1; }
  Say("window_ms",(int)shown); Say("connected_ms",(int)ready);
  ShowWindow(w,9); SetWindowPos(w,(IntPtr)(-1),60,40,1600,1000,0x40); SetForegroundWindow(w); if(!ssms){ Thread.Sleep(800); foreach(char ch in System.IO.File.ReadAllText(file).Trim()){ PostMessageW(w,0x102,(IntPtr)ch,(IntPtr)1); Thread.Sleep(8);} PostMessageW(w,0x100,(IntPtr)27,(IntPtr)1); PostMessageW(w,0x101,(IntPtr)27,(IntPtr)unchecked((int)0xC0000001)); } Thread.Sleep(int.Parse(a[2])*1000); w=Main_(p.Id);
  Say("idle_private|ws|processes",Mem(p.Id)); double cpu=p.TotalProcessorTime.TotalSeconds; Say("cpu_seconds_so_far",cpu.ToString("0.0"));
  R r; GetWindowRect(w,out r); int W=r.Rt-r.L,H=r.B-r.T; Say("size",W+"x"+H); reg=new Rectangle(r.L+W*30/100,r.T+H*68/100,W*22/100,H*16/100); shot=new Bitmap(reg.Width,reg.Height,PixelFormat.Format32bppRgb); gr=Graphics.FromImage(shot);
  int rounds=a[1]=="small"?6:1;
  for(int n=0;n<rounds;n++){
   object before=Sql(c,"SELECT MAX(last_request_end_time) FROM sys.dm_exec_sessions WHERE "+(ssms?"host_process_id="+p.Id+" AND ":"")+mine);
   bool stop=false; var waits=new List<double>(); double worst=0; IntPtr hw=w; var ping=new Thread(()=>{ while(!stop){ var s=Stopwatch.StartNew(); IntPtr x; SendMessageTimeoutW(hw,0,IntPtr.Zero,IntPtr.Zero,0,60000,out x); lock(waits)waits.Add(s.Elapsed.TotalMilliseconds); Thread.Sleep(3);} }); ping.Priority=ThreadPriority.Highest;
   own=w; SetWindowPos(w,(IntPtr)(-1),0,0,0,0,0x43); Thread.Sleep(60); byte[] was=Grab(); int stepsBefore=Steps(was); long id=0; string sid=""; ping.Start(); var q=Stopwatch.StartNew();
   PostMessageW(w,0x100,(IntPtr)0x74,(IntPtr)0x003F0001); PostMessageW(w,0x101,(IntPtr)0x74,(IntPtr)unchecked((int)0xC03F0001));
   double text=0,last=0,done=0; bool gone=false; string server=""; double peak=0; double lastSql=0,lastMem=0; string lastFinished="";
   double limit=a[1]=="small"?6:240, quiet=a[1]=="small"?1.0:4.0;
   while(q.Elapsed.TotalSeconds<limit){ var b=Grab(); double now=q.Elapsed.TotalMilliseconds; if(!b.SequenceEqual(was)){ last=now; was=b; if(n==0||rounds==1) if(text==0&&Steps(b)>stepsBefore+200) text=now; }
    if(done==0&&(now-lastSql>(rounds>1?0:100))){ lastSql=now; using(var m=c.CreateCommand()){ m.CommandText="SELECT TOP 1 session_id, DATEDIFF(ms,last_request_start_time,last_request_end_time), status, last_request_end_time FROM sys.dm_exec_sessions WHERE "+(ssms?"host_process_id="+p.Id+" AND ":"")+mine+" AND last_request_end_time > @b AND status='sleeping' AND last_request_end_time >= last_request_start_time ORDER BY last_request_end_time DESC"; m.Parameters.Add("@b",System.Data.SqlDbType.DateTime).Value=before; using(var d=m.ExecuteReader()) if(d.Read()){ int ms=d.GetInt32(1); if(rounds>1||ms>200){ done=q.Elapsed.TotalMilliseconds; server=ms.ToString(); } } } }
    if(rounds==1&&now-lastMem>1000){ lastMem=now; try{ var z=Process.GetProcessById(p.Id); peak=Math.Max(peak,z.PrivateMemorySize64/1048576.0);}catch{} }
    if(done>0&&now-Math.Max(last,done)>quiet*1000) break; }
   stop=true; ping.Join(); waits.Sort(); worst=waits.Count>0?waits[waits.Count-1]:0; Pt pt; pt.X=reg.X+reg.Width/2; pt.Y=reg.Y+reg.Height/2; bool visible=Ours();
   Say("run"+n,string.Format("first_text={0:0} last_change={1:0} finished={2:0} server_ms={3} freeze_worst={4:0} freeze_p99={5:0.0} blocked_over_100ms={6:0} visible={7}",text,last,done,server,worst,waits[(int)(waits.Count*0.99)],waits.Where(x=>x>100).Sum(),visible));
   if(rounds==1){ Say("peak_private_main",(int)peak); Thread.Sleep(5000); Say("after_private|ws|processes",Mem(p.Id)); }
  }
  R f; GetWindowRect(w,out f); using(var bm=new Bitmap(f.Rt-f.L,f.B-f.T)) using(var g=Graphics.FromImage(bm)){ var dc=g.GetHdc(); PrintWindow(w,dc,2); g.ReleaseHdc(dc); bm.Save(a[3]); }
  long i1,k1,u1; GetSystemTimes(out i1,out k1,out u1); Say("processors_busy",100-100*(i1-i0)/Math.Max(1,(k1+u1)-(k0+u0)));
  } catch(Exception e){ Say("FAILED",e.Message); } if(ssms){ p.CloseMainWindow(); if(p.WaitForExit(20000)) return 0; } foreach(int i in Enumerable.Reverse(Tree(p.Id))) try{Process.GetProcessById(i).Kill();}catch{} return 0; } }
