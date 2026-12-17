using Microsoft.Win32;
using System;
using System.IO;
using System.Diagnostics;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.Threading;

// Take a local snapshot for Drive jobs. Only exact names cross from
// the planner. No model-provided paths, shortcut arguments or shell syntax.
internal class WindowsApps {
    readonly Dictionary<string,string> items=new Dictionary<string,string>();
    readonly HashSet<string> ambiguous=new HashSet<string>();
    static readonly object cacheLock=new object();
    static Dictionary<string,string> cached;
    static DateTime cachedAt=DateTime.MinValue;
    static bool warming;
    static readonly Regex denied=new Regex(@"^(?:cmd|powershell(?:_ise)?|pwsh|wt|windowsterminal|conhost|wscript|cscript|mshta|regedit|rundll32|regsvr32|msiexec|mmc|freefallopenai|freefall-windows|unins.*|uninstall.*)$",RegexOptions.IgnoreCase);

    static bool SameAppTarget(string a,string b) {
        if(String.Equals(a,b,StringComparison.OrdinalIgnoreCase))return true;
        bool aAppx=a.StartsWith("appx:",StringComparison.OrdinalIgnoreCase);
        bool bAppx=b.StartsWith("appx:",StringComparison.OrdinalIgnoreCase);
        // Modern Windows ships Store stubs (appx:) alongside system .exe wrappers
        // for Notepad, Calculator, Paint, etc. Prefer the real .exe instead of
        // deleting both into ambiguous.
        if(aAppx!=bAppx)return true;
        if(!aAppx && !bAppx){
            try{
                var sa=Path.GetFileNameWithoutExtension(a);
                var sb=Path.GetFileNameWithoutExtension(b);
                if(String.Equals(sa,sb,StringComparison.OrdinalIgnoreCase))return true;
                // Windows Server ships calc.exe stub alongside win32calc.exe in System32.
                if((String.Equals(sa,"calc",StringComparison.OrdinalIgnoreCase)&&String.Equals(sb,"win32calc",StringComparison.OrdinalIgnoreCase))||
                   (String.Equals(sa,"win32calc",StringComparison.OrdinalIgnoreCase)&&String.Equals(sb,"calc",StringComparison.OrdinalIgnoreCase)))return true;
            }catch(Exception){}
        }
        return false;
    }

    internal void Add(string label,string value) {
        if(String.IsNullOrWhiteSpace(label)||String.IsNullOrWhiteSpace(value))return;
        var name=label.Trim().ToLowerInvariant();
        if(name.EndsWith(".exe"))name=name.Substring(0,name.Length-4);
        if(name.Length==0||name.Length>128||Regex.IsMatch(name,@"[\\/:;\x00-\x1f""]")||denied.IsMatch(name)||ambiguous.Contains(name))return;
        string old;
        if(items.TryGetValue(name,out old)){
            if(String.Equals(old,value,StringComparison.OrdinalIgnoreCase))return;
            if(SameAppTarget(old,value)){
                // Prefer direct .exe path over appx: stub when both describe the same app.
                if(old.StartsWith("appx:",StringComparison.OrdinalIgnoreCase) && !value.StartsWith("appx:",StringComparison.OrdinalIgnoreCase))
                    items[name]=value;
                return;
            }
            ambiguous.Add(name);items.Remove(name);return;
        }
        items[name]=value;
    }

    void Exe(string path,params string[] names) {
        if(String.IsNullOrEmpty(path))return;
        path=Environment.ExpandEnvironmentVariables(path.Trim().Trim('"'));
        if(!Regex.IsMatch(path,@"^[a-zA-Z]:\\[^""]+\.exe$",RegexOptions.IgnoreCase))return;
        var stem=Path.GetFileNameWithoutExtension(path);
        if(denied.IsMatch(stem)||!File.Exists(path))return;
        Add(stem,path);
        foreach(var n in names)Add(n,path);
    }

    void Registered() {
        foreach(var hive in new[]{RegistryHive.CurrentUser,RegistryHive.LocalMachine})
        foreach(var view in new[]{RegistryView.Registry64,RegistryView.Registry32})try{
            using(var root=RegistryKey.OpenBaseKey(hive,view))
            using(var apps=root.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\App Paths")){
                if(apps==null)continue;
                foreach(string app in apps.GetSubKeyNames())try{
                    using(var entry=apps.OpenSubKey(app))Exe(entry.GetValue(null) as string,app);
                }catch(Exception){}
            }
        }catch(Exception){}
    }

    void Menu() {
        try{
            dynamic shell=Activator.CreateInstance(Type.GetTypeFromProgID("Shell.Application",true));
            dynamic folder=shell.NameSpace("shell:AppsFolder");
            foreach(dynamic item in folder.Items())try{
                string label=item.Name,path=item.Path;
                if(Regex.IsMatch(path,@"^[\w.-]+![\w.-]+$")){
                    if(!Regex.IsMatch(path,@"(?i)WindowsTerminal|PowerShell|CommandPrompt"))Add(label,"appx:"+path);
                } else {
                    Exe(path,label);
                    string target=item.ExtendedProperty("System.Link.TargetParsingPath") as string;
                    Exe(target,label);
                }
            }catch(Exception){}
        }catch(Exception){}
    }

    string DefaultBrowserKey() {
        try{
            using(var k=Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice")){
                string progId=(k!=null?k.GetValue("ProgId") as string:"")??"";
                if(progId.IndexOf("Chrome",StringComparison.OrdinalIgnoreCase)>=0 && items.ContainsKey("chrome"))return "chrome";
                if(progId.IndexOf("Yandex",StringComparison.OrdinalIgnoreCase)>=0 && items.ContainsKey("browser"))return "browser";
                if(progId.IndexOf("Firefox",StringComparison.OrdinalIgnoreCase)>=0 && items.ContainsKey("firefox"))return "firefox";
                if(progId.IndexOf("MSEdge",StringComparison.OrdinalIgnoreCase)>=0 && items.ContainsKey("msedge"))return "msedge";
            }
        }catch(Exception){}
        if(items.ContainsKey("chrome"))return "chrome";
        if(items.ContainsKey("msedge"))return "msedge";
        if(items.ContainsKey("firefox"))return "firefox";
        return null;
    }

    void Aliases() {
        // Add common Russian and English aliases for already-discovered apps.
        var map=new Dictionary<string,string[]>{
            {"chrome",new[]{"хром","гугл хром","гугл","google","google chrome"}},
            {"msedge",new[]{"edge","эдж","microsoft edge"}},
            {"firefox",new[]{"фаерфокс","mozilla firefox"}},
            {"excel",new[]{"эксель","microsoft excel"}},
            {"winword",new[]{"word","ворд","microsoft word"}},
            {"powerpnt",new[]{"powerpoint","пауэрпоинт","microsoft powerpoint"}},
            {"telegram",new[]{"телеграм","телеграмм"}},
            {"code",new[]{"vs code","vscode","visual studio code"}},
        };
        foreach(var kv in map){
            string target;
            if(items.TryGetValue(kv.Key,out target)){
                foreach(var alias in kv.Value)Add(alias,target);
            }
        }
        // Map generic "браузер" / "browser" to the actual Windows default browser!
        string browserKey=DefaultBrowserKey();
        string browserTarget;
        if(browserKey!=null && items.TryGetValue(browserKey,out browserTarget)){
            Add("браузер",browserTarget);
            Add("browser",browserTarget);
        }
    }

    internal static Dictionary<string,string> Discover() {
        // Shell.Application COM requires STA; run on an STA thread if called from MTA ThreadPool.
        if(Thread.CurrentThread.GetApartmentState()!=ApartmentState.STA){
            Dictionary<string,string> result=null;
            var t=new Thread(()=>{result=DiscoverOnSta();});
            t.SetApartmentState(ApartmentState.STA);
            t.IsBackground=true;
            t.Start();
            t.Join(4000);
            if(result!=null)return result;
        }
        return DiscoverOnSta();
    }

    static Dictionary<string,string> DiscoverOnSta() {
        var w=new WindowsApps();
        string sys=Environment.SystemDirectory;
        w.Exe(Path.Combine(sys,"notepad.exe"),"Блокнот","Notepad");
        w.Exe(Path.Combine(sys,"calc.exe"),"Калькулятор","Calculator");
        w.Exe(Path.Combine(sys,"mspaint.exe"),"Paint","Рисование","Пэйнт");
        w.Exe(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows),"explorer.exe"),"Проводник","File Explorer");
        foreach(string root in new[]{Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86)})
        foreach(string rel in new[]{@"Microsoft Office\root\Office16",@"Microsoft Office\Office16"}){
            string office=Path.Combine(root,rel);
            w.Exe(Path.Combine(office,"excel.exe"),"Microsoft Excel","Excel","Эксель");
            w.Exe(Path.Combine(office,"winword.exe"),"Word","Microsoft Word","Ворд");
            w.Exe(Path.Combine(office,"powerpnt.exe"),"PowerPoint","Microsoft PowerPoint");
        }
        w.Registered();
        w.Menu();
        w.Aliases();
        lock(cacheLock){cached=new Dictionary<string,string>(w.items);cachedAt=DateTime.UtcNow;}
        return w.items;
    }

    internal static void WarmUpAsync() {
        lock(cacheLock){if(warming)return;warming=true;}
        var t=new Thread(()=>{
            try{DiscoverOnSta();}catch(Exception){}
            finally{lock(cacheLock){warming=false;}}
        });
        t.SetApartmentState(ApartmentState.STA);
        t.IsBackground=true;
        t.Start();
    }

    internal static Dictionary<string,string> DiscoverCached() {
        Dictionary<string,string> snap=null;
        bool stale=true;
        lock(cacheLock){
            if(cached!=null){
                snap=new Dictionary<string,string>(cached);
                stale=(DateTime.UtcNow-cachedAt).TotalSeconds>90;
            }
        }
        if(snap!=null){
            if(stale)WarmUpAsync();
            return snap;
        }
        return Discover();
    }

    internal static string[] Running() {
        var names=new SortedSet<string>(StringComparer.CurrentCultureIgnoreCase);
        int own;using(var current=Process.GetCurrentProcess())own=current.Id;
        foreach(Process p in Process.GetProcesses())using(p)try{
            if(p.MainWindowHandle!=IntPtr.Zero && p.Id!=own)names.Add(p.ProcessName);
        }catch(Exception){}
        var result=new string[names.Count];names.CopyTo(result);return result;
    }
}

internal sealed class MicOption {
    public int Id {get;set;}
    public string Name {get;set;}
    public override string ToString(){return Name;}
}

internal static class AudioDevices {
    [StructLayout(LayoutKind.Sequential,CharSet=CharSet.Unicode)]
    struct WAVEINCAPSW {
        public ushort wMid,wPid;
        public uint vDriverVersion;
        [MarshalAs(UnmanagedType.ByValTStr,SizeConst=32)]
        public string szPname;
        public uint dwFormats;
        public ushort wChannels,wReserved1;
    }
    [DllImport("winmm.dll")]static extern uint waveInGetNumDevs();
    [DllImport("winmm.dll",CharSet=CharSet.Unicode)]static extern uint waveInGetDevCapsW(UIntPtr id,out WAVEINCAPSW caps,uint size);

    internal static List<MicOption> ListInputs() {
        var list=new List<MicOption>{new MicOption{Id=-1,Name="Системный по умолчанию"}};
        try{
            uint count=waveInGetNumDevs();
            uint sz=(uint)Marshal.SizeOf(typeof(WAVEINCAPSW));
            for(uint i=0;i<count;i++){
                WAVEINCAPSW caps;
                if(waveInGetDevCapsW((UIntPtr)i,out caps,sz)==0){
                    string name=String.IsNullOrWhiteSpace(caps.szPname)?("Микрофон #"+(i+1)):caps.szPname.Trim();
                    list.Add(new MicOption{Id=(int)i,Name=name});
                }
            }
        }catch(Exception){}
        return list;
    }
}
