using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Speech.Recognition;
using System.Speech.Synthesis;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Markup;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Microsoft.Win32;
using WinForms = System.Windows.Forms;

internal sealed partial class Freefall {
    static readonly string Home=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"Freefall","Desktop");
    static readonly string Root=AppDomain.CurrentDomain.BaseDirectory;
    static readonly string[] Vendors={"openai","gemini","anthropic","openrouter","ollama","lmstudio","vllm","deepseek","gigachat","openai-compatible","chatgpt-plan"};
    static readonly string[] Labels={"OpenAI","Gemini","Anthropic","OpenRouter","Ollama","LM Studio","vLLM","DeepSeek","GigaChat","API-ключ · формат OpenAI","ChatGPT · подписка"};
    static readonly string[] Modes={"drive","background","dry-run","guide","drive"};
    static readonly string[] Names={"Drive","Single","Plan","Guide","Live"};
    static readonly string[] OpenAILiveModels={"gpt-realtime-2.1","gpt-realtime-2.1-mini"};
    static readonly string[] GeminiLiveModels={"gemini-3.8-live"};
    const string OpenAIDefault="gpt-6.2-sol";
    const string GeminiDefault="gemini-3.8-flash";
    const int HOTKEY_ID=0x5744; // "WD"
    const uint MOD_CONTROL=0x0002, MOD_SHIFT=0x0004, MOD_NOREPEAT=0x4000, VK_SPACE=0x20;
    const int WM_HOTKEY=0x0312;

    static readonly UTF8Encoding Utf=new UTF8Encoding(false);
    static readonly Regex SecretPattern=new Regex(@"(?:sk-[A-Za-z0-9_-]{12,}|AIza[A-Za-z0-9_-]{20,}|Bearer\s+[A-Za-z0-9._-]{12,}|://[^\s/@]+:[^\s/@]+@)",RegexOptions.IgnoreCase);
    static readonly double[] VuWeights={0.52,0.84,1.0,0.80,0.56};

    readonly Grid view;
    readonly Window win;
    readonly Stopwatch clock=new Stopwatch();
    readonly DispatcherTimer tick=new DispatcherTimer();
    readonly DispatcherTimer micGuard=new DispatcherTimer();
    readonly TypeHandoff handoff;
    readonly object standbyLock=new object();

    Process standbyProc;
    CancellationTokenSource active;
    SpeechRecognitionEngine dictation;
    SpeechSynthesizer speaker;
    WinForms.NotifyIcon tray;
    IntPtr trayIconHandle=IntPtr.Zero;
    HwndSource hwndSource;
    Updates pendingUpdate;
    bool autoUpdate,sessionEnding;

    int mode,vendor,steps,micDevice=-1;
    bool checking,closing,office,interrupted,sheet,isLight,isPinned,loadingPrefs;
    string last="",model,liveModel="";
    Window bar;
    double barLeft=double.NaN,barTop=double.NaN;
    bool liveReady;
    string liveError;
    List<MicOption> mics=new List<MicOption>();

    bool Live {get{return mode==4;}}
    bool Drive {get{return Live||mode==0;}}

    static string PythonExe(){return Path.Combine(Root,@"brain\python\python.exe");}
    static string KeyFile(int id){return Path.Combine(Home,Vendors[id]+".dpapi");}
    static string ModelFile(int id){return Path.Combine(Home,Vendors[id]+".model");}
    static string LiveModelFile(int id){return Path.Combine(Home,Vendors[id]+".livemodel");}
    static bool Local(int id){return id>=4&&id<=6;}
    static string Read(string path,string fallback=""){return File.Exists(path)?File.ReadAllText(path,Utf).Trim():fallback;}

    static string DefaultLiveModel(int id){
        if(id==0)return OpenAILiveModels[0];
        if(id==1)return GeminiLiveModels[0];
        return BuiltInVoice;
    }

    static string[] LiveChoices(int id){
        if(id==0)return OpenAILiveModels.Concat(new[]{BuiltInVoice,Speech}).ToArray();
        if(id==1)return GeminiLiveModels.Concat(new[]{BuiltInVoice,Speech}).ToArray();
        return new[]{BuiltInVoice,Speech};
    }

    static string GetModel(int id){
        if(id==1)return Read(ModelFile(id),Suggested(GeminiDefault));
        if(id==3)return Read(ModelFile(id),Suggested(FastVision));
        if(id!=0)return Read(ModelFile(id),id==DeepSeek?Suggested("deepseek-flash"):"");
        string saved=Read(ModelFile(id));
        if(saved.Length>0)return saved;
        string legacy=Read(Path.Combine(Home,"model.txt"));
        return legacy.Length==0||legacy=="gpt-6-luna"?Suggested(OpenAIDefault):legacy;
    }

    static string GetLiveModel(int id){
        string def=DefaultLiveModel(id);
        if(def.Length==0)return "";
        string saved=Read(LiveModelFile(id),def);
        if(id==1 && saved=="gemini-live-1")return GeminiLiveModels[0];
        return saved.Length>0?saved:def;
    }

    static string ServiceLabel(int id,string lm){
        if(IsLocalVoice(lm))return lm+" · "+Labels[id];
        if(id==0)return lm=="gpt-realtime-2.1-mini"?"Realtime 2.1 Mini":"Realtime 2.1";
        if(id==1)return "Gemini 3.8 Live";
        return "Нужен OpenAI или Gemini";
    }

    static void Write(string path,byte[] content){
        Directory.CreateDirectory(Path.GetDirectoryName(path));
        string tmp=path+"."+Guid.NewGuid().ToString("N");
        try{File.WriteAllBytes(tmp,content);if(File.Exists(path))File.Replace(tmp,path,null);else File.Move(tmp,path);}
        finally{if(File.Exists(tmp))File.Delete(tmp);}
    }

    static System.Windows.Media.Brush Ink(string hex){
        var b=(SolidColorBrush)new BrushConverter().ConvertFromString(hex);
        b.Freeze();
        return b;
    }

    static string SanitizeDiagnostic(string raw){
        if(String.IsNullOrWhiteSpace(raw))return "";
        string s=SecretPattern.Replace(raw,"[скрыто]").Trim();
        return s.Length>240?s.Substring(0,240)+"…":s;
    }

    T Find<T>(string name) where T:FrameworkElement{return (T)view.FindName(name);}
    Button Btn(string name){return Find<Button>(name);}
    TextBlock Txt(string name){return Find<TextBlock>(name);}
    TextBox Box(string name){return Find<TextBox>(name);}
    CheckBox Check(string name){return Find<CheckBox>(name);}
    ComboBox Combo(string name){return Find<ComboBox>(name);}
    void Show(string name,bool visible){var el=Find<FrameworkElement>(name);if(el!=null)el.Visibility=visible?Visibility.Visible:Visibility.Collapsed;}

    static Grid Layout(){
        using(var stream=typeof(Freefall).Assembly.GetManifestResourceStream("Main.xaml"))return (Grid)XamlReader.Load(stream);
    }

    static FrameworkElement NewBar(Grid layout){
        return (FrameworkElement)((DataTemplate)layout.Resources["LiveBar"]).LoadContent();
    }

    T Part<T>(string name) where T:FrameworkElement{
        return bar==null?null:(T)LogicalTreeHelper.FindLogicalNode((FrameworkElement)bar.Content,name);
    }

    void ApplyPalette(ResourceDictionary res,bool light){
        if(!light){
            res["BgCanvas"]=Ink("#000000");
            res["BgHeader"]=Ink("#080808");
            res["BgSurface"]=Ink("#101010");
            res["BgSurfaceAlt"]=Ink("#181818");
            res["BgInput"]=Ink("#0B0B0B");
            res["BorderHair"]=Ink("#262626");
            res["BorderStrong"]=Ink("#3F3F3F");
            res["InkPrimary"]=Ink("#FAFAFA");
            res["InkSecondary"]=Ink("#A3A3A3");
            res["InkMuted"]=Ink("#6E6E6E");
            res["Accent"]=Ink("#FA1622");
            res["AccentSoft"]=Ink("#24080B");
            res["AccentBorder"]=Ink("#5C151C");
            res["AccentInk"]=Ink("#FFFFFF");
            res["CtaBg"]=Ink("#FAFAFA");
            res["CtaInk"]=Ink("#000000");
            res["SwitchTrackOff"]=Ink("#2D2D2D");
            res["SwitchKnobOff"]=Ink("#CFCFCF");
            res["CapsuleBg"]=Ink("#F50A0A0A");
            res["CapsuleBorder"]=Ink("#343434");
        }else{
            res["BgCanvas"]=Ink("#FFFFFF");
            res["BgHeader"]=Ink("#FAFAFA");
            res["BgSurface"]=Ink("#F5F5F5");
            res["BgSurfaceAlt"]=Ink("#EAEAEA");
            res["BgInput"]=Ink("#FFFFFF");
            res["BorderHair"]=Ink("#DCDCDC");
            res["BorderStrong"]=Ink("#B2B2B2");
            res["InkPrimary"]=Ink("#101010");
            res["InkSecondary"]=Ink("#525252");
            res["InkMuted"]=Ink("#808080");
            res["Accent"]=Ink("#C9000C");
            res["AccentSoft"]=Ink("#FDECEE");
            res["AccentBorder"]=Ink("#F2B5BA");
            res["AccentInk"]=Ink("#FFFFFF");
            res["CtaBg"]=Ink("#101010");
            res["CtaInk"]=Ink("#FFFFFF");
            res["SwitchTrackOff"]=Ink("#CCCCCC");
            res["SwitchKnobOff"]=Ink("#FFFFFF");
            res["CapsuleBg"]=Ink("#F8FFFFFF");
            res["CapsuleBorder"]=Ink("#CCCCCC");
        }
    }

    static ImageSource LoadWindowIcon(){
        try{
            using(var s=typeof(Freefall).Assembly.GetManifestResourceStream("windive.ico")){
                if(s==null)return null;
                var mem=new MemoryStream();s.CopyTo(mem);mem.Position=0;
                var frame=BitmapFrame.Create(mem,BitmapCreateOptions.PreservePixelFormat,BitmapCacheOption.OnLoad);
                frame.Freeze();
                return frame;
            }
        }catch(Exception){return null;}
    }

    static Icon LoadTrayIcon(){
        try{
            using(var s=typeof(Freefall).Assembly.GetManifestResourceStream("windive.ico")){
                if(s!=null)return new Icon(s,32,32);
            }
        }catch(Exception){}
        return null;
    }

    void ApplyTheme(bool light,bool persist=true){
        isLight=light;
        ApplyPalette(view.Resources,light);
        if(bar!=null)ApplyPalette(bar.Resources,light);
        if(win!=null){
            win.Background=(System.Windows.Media.Brush)view.Resources["BgCanvas"];
            ApplyDwmTitleBar(light);
        }
        Btn("ThemeBtn").Content=light?"\uE708":"\uE706";
        Btn("ThemeBtn").ToolTip=light?"Переключить на тёмную тему":"Переключить на светлую тему";
        StyleThemeToggle();
        StyleTabs();
        StylePin();
        Badge(win==null);
        if(persist&&win!=null)try{Write(Path.Combine(Home,"theme.txt"),Utf.GetBytes(light?"light":"dark"));}catch(Exception){}
    }

    void ApplyDwmTitleBar(bool light){
        if(win==null)return;
        try{
            var hwnd=new WindowInteropHelper(win).Handle;
            if(hwnd!=IntPtr.Zero){
                int dark=light?0:1;
                DwmSetWindowAttribute(hwnd,20,ref dark,4);
            }
        }catch(Exception){}
    }

    void StyleThemeToggle(){
        var darkBtn=Btn("ThemeDarkBtn");
        var lightBtn=Btn("ThemeLightBtn");
        var activeBg=(System.Windows.Media.Brush)view.Resources["CtaBg"];
        var activeFg=(System.Windows.Media.Brush)view.Resources["CtaInk"];
        var idleFg=(System.Windows.Media.Brush)view.Resources["InkSecondary"];
        darkBtn.Background=!isLight?activeBg:System.Windows.Media.Brushes.Transparent;
        darkBtn.Foreground=!isLight?activeFg:idleFg;
        lightBtn.Background=isLight?activeBg:System.Windows.Media.Brushes.Transparent;
        lightBtn.Foreground=isLight?activeFg:idleFg;
    }

    void StylePin(){
        var pin=Btn("PinBtn");
        pin.Foreground=(System.Windows.Media.Brush)view.Resources[isPinned?"Accent":"InkSecondary"];
        pin.ToolTip=isPinned?"Закреплено поверх окон (нажмите чтобы открепить)":"Закрепить поверх всех окон";
    }

    void StyleTabs(){
        var accent=(System.Windows.Media.Brush)view.Resources["Accent"];
        var primary=(System.Windows.Media.Brush)view.Resources["InkPrimary"];
        var secondary=(System.Windows.Media.Brush)view.Resources["InkSecondary"];
        for(int i=0;i<Names.Length;i++){
            var b=Btn(Names[i]);
            bool on=i==mode;
            b.BorderBrush=on?accent:System.Windows.Media.Brushes.Transparent;
            b.Foreground=on?primary:secondary;
            b.FontWeight=on?FontWeights.SemiBold:FontWeights.Medium;
        }
    }

    void SetVuLevel(int level){
        level=Math.Max(0,Math.Min(100,level));
        bool activeSignal=level>=6;
        var activeFill=(System.Windows.Media.Brush)view.Resources["Accent"];
        var idleMain=(System.Windows.Media.Brush)view.Resources["BorderStrong"];
        var idleBar=(System.Windows.Media.Brush)view.Resources["InkMuted"];
        for(int i=0;i<5;i++){
            double w=VuWeights[i];
            double h=activeSignal?Math.Max(4,Math.Min(17,4+(level/100.0)*13.0*w)):(i%2==1?6.5:4.0);
            var mainBar=Find<Border>("Vu"+(i+1));
            if(mainBar!=null){mainBar.Height=h;mainBar.Background=activeSignal?activeFill:idleMain;}
            if(bar!=null){
                var capBar=Part<Border>("BarVu"+(i+1));
                if(capBar!=null){capBar.Height=Math.Max(3.5,h*0.92);capBar.Background=activeSignal?activeFill:idleBar;}
            }
        }
    }

    void FocusInput(){if(Live)Btn("Start").Focus();else Box("Task").Focus();}

    void Status(string text,bool bad=false){
        Txt("Status").Text=text;
        Txt("Status").ToolTip=text;
        var key=bad?"Accent":"InkSecondary";
        Txt("Status").Foreground=(System.Windows.Media.Brush)view.Resources[key];
        var dot=Find<System.Windows.Shapes.Ellipse>("StatusDot");
        if(dot!=null)dot.Fill=(System.Windows.Media.Brush)view.Resources[bad?"Accent":(active!=null?"Accent":"InkMuted")];
    }

    void LiveState(string text){
        Txt("LiveTitle").Text=text;
        bool isLiveActive=active!=null && Live && liveError==null;
        Show("LiveHints",active==null&&liveError==null);
        var ring=Find<Border>("LiveRing");
        var glyph=Find<TextBlock>("LiveGlyph");
        if(ring!=null&&glyph!=null){
            ring.Background=(System.Windows.Media.Brush)view.Resources[isLiveActive?"AccentSoft":"BgSurfaceAlt"];
            ring.BorderBrush=(System.Windows.Media.Brush)view.Resources[isLiveActive?"AccentBorder":"BorderStrong"];
            glyph.Foreground=(System.Windows.Media.Brush)view.Resources[isLiveActive?"Accent":"InkPrimary"];
        }
        if(bar==null)return;
        var st=Part<TextBlock>("LiveState");
        if(st!=null)st.Text="·  "+text;
        var dot=Part<System.Windows.Shapes.Ellipse>("ActiveDot");
        if(dot!=null)dot.Fill=(System.Windows.Media.Brush)bar.Resources[liveError!=null||liveReady?"Accent":"InkMuted"];
    }

    void Latest(string text){
        Txt("LiveDetail").Text=text;
        if(bar!=null){
            var lt=Part<TextBlock>("Latest");
            if(lt!=null)lt.Text=text;
        }
    }

    void ShowBar(){
        liveReady=false;liveError=null;
        micGuard.Start();
        Rect bounds=SystemParameters.WorkArea;
        bar=new Window{
            Title="windive. Live",Width=384,Height=56,Topmost=true,ShowActivated=false,
            WindowStyle=WindowStyle.None,ResizeMode=ResizeMode.NoResize,ShowInTaskbar=false,
            AllowsTransparency=true,Background=System.Windows.Media.Brushes.Transparent,
            Icon=win!=null?win.Icon:null
        };
        ApplyPalette(bar.Resources,isLight);
        bar.Content=NewBar(view);
        bar.Left=double.IsNaN(barLeft)?(bounds.Right-bar.Width-18):Math.Max(bounds.Left+8,Math.Min(bounds.Right-bar.Width-8,barLeft));
        bar.Top=double.IsNaN(barTop)?(bounds.Bottom-bar.Height-18):Math.Max(bounds.Top+8,Math.Min(bounds.Bottom-bar.Height-8,barTop));
        bar.ApplyTemplate();
        bar.Show();
        bar.UpdateLayout();
        var endBtn=Part<Button>("End");
        if(endBtn!=null)endBtn.Click+=(s,e)=>Cancel();
        var grip=Part<Grid>("Grip");
        if(grip!=null)grip.MouseLeftButtonDown+=(s,e)=>{
            if(e.ClickCount==2){ShowMainWindow();}
            else if(e.LeftButton==MouseButtonState.Pressed){
                try{bar.DragMove();barLeft=bar.Left;barTop=bar.Top;}catch(Exception){}
            }
        };
        bar.Closing+=(s,e)=>{if(bar!=null){e.Cancel=true;Cancel();}};
        LiveState("Подключаюсь…");
        Latest(ServiceLabel(vendor,liveModel)+"  ·  Esc × 2");
        SetVuLevel(0);
        Meter();
    }

    void CloseBar(){
        micGuard.Stop();
        Window previous=bar;bar=null;
        if(previous!=null){
            barLeft=previous.Left;barTop=previous.Top;
            previous.Close();
        }
        SetVuLevel(0);
        LiveState("Готов к голосу");
        Latest(liveError??"Нажмите «Запустить Live» или Ctrl+Shift+Space и говорите свободно.");
    }

    void ShowMainWindow(){
        if(win==null)return;
        if(!win.IsVisible)win.Show();
        if(win.WindowState==WindowState.Minimized)win.WindowState=WindowState.Normal;
        win.Activate();
        FocusInput();
    }

    void PrewarmWorker(){
        if(win==null||closing)return;
        string py=PythonExe();
        if(!File.Exists(py)||!File.Exists(Path.Combine(Root,"session.py")))return;
        Task.Run(()=>{
            lock(standbyLock){
                if(closing)return;
                if(standbyProc!=null){
                    try{if(!standbyProc.HasExited)return;}catch(Exception){}
                    try{standbyProc.Dispose();}catch(Exception){}
                    standbyProc=null;
                }
                try{
                    var info=new ProcessStartInfo(py,"-I -B -u session.py"+(liveModel==Speech?" --gigaam":"")){
                        WorkingDirectory=Root,CreateNoWindow=true,UseShellExecute=false,
                        RedirectStandardInput=true,RedirectStandardOutput=true,RedirectStandardError=true,
                        StandardOutputEncoding=Utf,StandardErrorEncoding=Utf
                    };
                    standbyProc=Process.Start(info);
                }catch(Exception){standbyProc=null;}
            }
        });
    }

    Process TakeStandbyOrSpawn(){
        lock(standbyLock){
            if(standbyProc!=null){
                var p=standbyProc;standbyProc=null;
                try{if(!p.HasExited)return p;}catch(Exception){}
                try{p.Dispose();}catch(Exception){}
            }
        }
        var info=new ProcessStartInfo(PythonExe(),"-I -B -u session.py"){
            WorkingDirectory=Root,CreateNoWindow=true,UseShellExecute=false,
            RedirectStandardInput=true,RedirectStandardOutput=true,RedirectStandardError=true,
            StandardOutputEncoding=Utf,StandardErrorEncoding=Utf
        };
        return Process.Start(info);
    }

    void DisposeStandby(){
        lock(standbyLock){
            var p=standbyProc;standbyProc=null;
            if(p==null)return;
            try{p.StandardInput.BaseStream.Close();}catch(Exception){}
            try{if(!p.WaitForExit(400))p.Kill();}catch(Exception){}
            try{p.Dispose();}catch(Exception){}
        }
    }

    DateTime lastMicSignal;
    bool silentInput;
    void TypeState(bool paused){
        if(active==null||active.IsCancellationRequested)return;
        // Standby only loads modules and the speech model. No job, key or
        // audio handle until Type exits and the previous worker has stopped.
        if(paused)PrewarmWorker();
        liveReady=false;silentInput=false;liveError=null;interrupted=false;
        SetVuLevel(0);
        if(paused&&handoff.Releasing){
            LiveState("Освобождаю микрофон…");
            Latest("Другое приложение использует микрофон");
            Status("Освобождаю микрофон…");
            return;
        }
        LiveState(paused?"Пауза · микрофон занят":"Подключаюсь…");
        Latest(paused?"Live вернётся, когда другое приложение освободит микрофон":"Возвращаюсь к голосовому управлению");
        Status(paused?"Live освободил микрофон. Остановить Live — Ctrl+Shift+Space.":"Возвращаю микрофон Live");
    }

    void ReleaseLive(string reason){
        if(!Live||active==null||active.IsCancellationRequested)return;
        liveError=reason;Cancel();
    }

    void OnSessionSwitch(object sender,SessionSwitchEventArgs e){
        if(e.Reason!=SessionSwitchReason.RemoteDisconnect&&e.Reason!=SessionSwitchReason.SessionLock)return;
        win.Dispatcher.BeginInvoke(new Action(()=>{
            EndVoice();
            ReleaseLive("Связь с рабочим столом прервана. Запустите Live после возвращения.");
        }));
    }

    void InitTray(){
        try{
            var icon=LoadTrayIcon();
            if(icon==null)return;
            var menu=new WinForms.ContextMenuStrip();
            menu.Items.Add("Открыть windive.",null,(s,e)=>win.Dispatcher.BeginInvoke(new Action(ShowMainWindow)));
            menu.Items.Add("Live Старт / Стоп  (Ctrl+Shift+Space)",null,(s,e)=>win.Dispatcher.BeginInvoke(new Action(ToggleHotkeyAction)));
            menu.Items.Add("Переключить тему",null,(s,e)=>win.Dispatcher.BeginInvoke(new Action(()=>ApplyTheme(!isLight))));
            menu.Items.Add(new WinForms.ToolStripSeparator());
            menu.Items.Add("Выход",null,(s,e)=>win.Dispatcher.BeginInvoke(new Action(()=>win.Close())));
            tray=new WinForms.NotifyIcon{
                Icon=icon,
                Text="windive. · Голосовое управление Windows",
                Visible=true,
                ContextMenuStrip=menu
            };
            tray.MouseClick+=(s,e)=>{
                if(e.Button==WinForms.MouseButtons.Left)win.Dispatcher.BeginInvoke(new Action(ShowMainWindow));
            };
        }catch(Exception){}
    }

    void DisposeTray(){
        try{
            if(tray!=null){tray.Visible=false;if(tray.Icon!=null)tray.Icon.Dispose();tray.Dispose();tray=null;}
            if(trayIconHandle!=IntPtr.Zero){DestroyIcon(trayIconHandle);trayIconHandle=IntPtr.Zero;}
        }catch(Exception){}
    }

    IntPtr WndProc(IntPtr hwnd,int msg,IntPtr wParam,IntPtr lParam,ref bool handled){
        if(msg==WM_HOTKEY && wParam.ToInt32()==HOTKEY_ID){
            handled=true;
            ToggleHotkeyAction();
        }
        return IntPtr.Zero;
    }

    async void ToggleHotkeyAction(){
        if(active!=null){Cancel();return;}
        if(Live && Ready() && (vendor<2||LocalVoice) && !Find<Grid>("Prefs").IsVisible){
            await Run();
            return;
        }
        ShowMainWindow();
    }

    void RefreshMics(bool preserveSelection=true){
        int wanted=preserveSelection?micDevice:-1;
        mics=AudioDevices.ListInputs();
        var cb=Combo("MicDevice");
        cb.ItemsSource=mics;
        int idx=mics.FindIndex(x=>x.Id==wanted);
        cb.SelectedIndex=idx>=0?idx:0;
        UpdateMicTag();
    }

    void UpdateMicTag(){
        var chosen=mics.FirstOrDefault(x=>x.Id==micDevice)??mics.FirstOrDefault();
        string name=chosen!=null?chosen.Name:"Системный";
        if(name=="Системный по умолчанию")name="Микрофон: авто";
        Txt("LiveMicName").Text=name;
    }

    Freefall(Window window,bool mock=false,bool previewLight=false){
        win=window;view=Layout();
        Txt("Version").Text="v"+Updates.VersionText;
        Combo("Vendor").ItemsSource=ProviderOrder.Select(i=>Labels[i]).ToArray();
        Combo("Vendor").SelectionChanged+=(s,e)=>{if(!loadingPrefs)LoadFields();};
        if(!mock){
            isLight=Read(Path.Combine(Home,"theme.txt"),"dark")=="light";
            isPinned=Read(Path.Combine(Home,"pin.txt"),"0")=="1";
            endpoint=Read(EndpointFile);
            vendor=Math.Max(0,Array.IndexOf(Vendors,Read(Path.Combine(Home,"provider.txt"),File.Exists(KeyFile(0))?"openai":"openai-compatible")));
            model=GetModel(vendor);
            liveModel=GetLiveModel(vendor);
            int parsedMic;
            micDevice=int.TryParse(Read(Path.Combine(Home,"mic.txt"),"-1"),out parsedMic)?parsedMic:-1;
            string savedVoice=Read(Path.Combine(Home,"livevoice.txt"),"");
            Check("LiveVoice").IsChecked=savedVoice.Length>0?(savedVoice=="1"):!SystemParameters.IsRemoteSession;
            Check("Full").IsChecked=Read(Path.Combine(Home,"full.txt"),"0")=="1";
            Check("Speak").IsChecked=Read(Path.Combine(Home,"speak.txt"),"0")=="1";
            RefreshMics(true);
        }else{
            isLight=previewLight;
            vendor=0;model=OpenAIDefault;liveModel=OpenAILiveModels[0];
            Check("LiveVoice").IsChecked=false;
            Check("Full").IsChecked=true;
            mics=new List<MicOption>{new MicOption{Id=-1,Name="Системный по умолчанию"}};
            Combo("MicDevice").ItemsSource=mics;Combo("MicDevice").SelectedIndex=0;
            UpdateMicTag();
        }
        ApplyTheme(isLight,false);
        Choose(4);
        Status("Готов к работе");
        Meter();
        if(mock)return;

        win.Content=view;
        win.Width=Math.Min(656,SystemParameters.WorkArea.Width-32);
        win.Height=Math.Min(600,SystemParameters.WorkArea.Height-48);
        win.MinWidth=Math.Min(590,win.Width);win.MinHeight=Math.Min(520,win.Height);
        win.WindowStartupLocation=WindowStartupLocation.CenterScreen;
        win.Title="windive.";
        win.Icon=LoadWindowIcon();
        win.Topmost=isPinned;
        win.Background=(System.Windows.Media.Brush)view.Resources["BgCanvas"];

        win.SourceInitialized+=(s,e)=>{
            ApplyDwmTitleBar(isLight);
            try{
                var hwnd=new WindowInteropHelper(win).Handle;
                hwndSource=HwndSource.FromHwnd(hwnd);
                if(hwndSource!=null)hwndSource.AddHook(WndProc);
                RegisterHotKey(hwnd,HOTKEY_ID,MOD_CONTROL|MOD_SHIFT|MOD_NOREPEAT,VK_SPACE);
            }catch(Exception){}
        };

        for(int i=0;i<Names.Length;i++){int index=i;Btn(Names[i]).Click+=(s,e)=>Choose(index);}
        Btn("Settings").Click+=(s,e)=>Prefs(true);
        Btn("ModelBadge").Click+=(s,e)=>Prefs(true);
        Btn("LiveMicBtn").Click+=(s,e)=>Prefs(true);
        Btn("ThemeBtn").Click+=(s,e)=>ApplyTheme(!isLight);
        Btn("ThemeDarkBtn").Click+=(s,e)=>ApplyTheme(false);
        Btn("ThemeLightBtn").Click+=(s,e)=>ApplyTheme(true);
        Btn("PinBtn").Click+=(s,e)=>{
            isPinned=!isPinned;win.Topmost=isPinned;StylePin();
            try{Write(Path.Combine(Home,"pin.txt"),Utf.GetBytes(isPinned?"1":"0"));}catch(Exception){}
            Status(isPinned?"Окно закреплено поверх остальных":"Обычный режим окна");
        };
        WireConnections();
        Btn("RefreshMic").Click+=(s,e)=>{RefreshMics(true);Status("Список микрофонов обновлён");};
        Btn("Save").Click+=(s,e)=>Save();
        Btn("Back").Click+=(s,e)=>Prefs(false);
        var policy=Path.Combine(Home,"auto-update.txt");
        autoUpdate=Read(policy,"1")=="1";
        Check("AutoUpdate").IsChecked=autoUpdate;
        Check("AutoUpdate").Click+=(s,e)=>{
            bool enabled=Check("AutoUpdate").IsChecked==true;
            try{
                Write(policy,Utf.GetBytes(enabled?"1":"0"));
                autoUpdate=enabled;
            }catch(Exception){
                Check("AutoUpdate").IsChecked=autoUpdate;
                Status("Не удалось сохранить настройку обновлений.",true);
            }
        };
        Btn("Check").Click+=async(s,e)=>await UpdatesCheck(false);
        Btn("InstallUpdate").Click+=(s,e)=>{
            if(pendingUpdate!=null&&pendingUpdate.Installer!=null&&active==null){
                try{pendingUpdate.Install();pendingUpdate=null;autoUpdate=false;win.Close();}
                catch(Exception){Status("Не удалось запустить установщик обновления.",true);}
            }
        };
        Btn("Start").Click+=async(s,e)=>await Run();
        Btn("Stop").Click+=(s,e)=>Cancel();
        Btn("ToggleLog").Click+=(s,e)=>Expand(Box("Log").Visibility!=Visibility.Visible);
        Btn("Mic").Click+=(s,e)=>Dictate();
        Btn("Tools").Click+=(s,e)=>Tools();
        Box("Task").TextChanged+=(s,e)=>Show("Hint",!Live&&Box("Task").Text.Length==0);
        Box("Task").GotKeyboardFocus+=(s,e)=>Find<Border>("Editor").BorderBrush=(System.Windows.Media.Brush)view.Resources["BorderStrong"];
        Box("Task").LostKeyboardFocus+=(s,e)=>Find<Border>("Editor").BorderBrush=(System.Windows.Media.Brush)view.Resources["BorderHair"];
        Check("Full").Click+=(s,e)=>{
            bool on=Check("Full").IsChecked==true;
            try{Write(Path.Combine(Home,"full.txt"),Utf.GetBytes(on?"1":"0"));}catch(Exception){}
            Scope();
            Status(on?"Полный доступ включён и сохранён. Рискованные действия подтверждаются.":"Обычный доступ");
        };
        Check("LiveVoice").Click+=(s,e)=>{
            bool on=Check("LiveVoice").IsChecked==true;
            try{Write(Path.Combine(Home,"livevoice.txt"),Utf.GetBytes(on?"1":"0"));}catch(Exception){}
            Status(on?"Голосовые ответы включены":"Ответы текстом · микрофон принимает команды");
        };
        Combo("Target").DropDownOpened+=(s,e)=>RefreshApps();
        win.PreviewKeyDown+=async(s,e)=>{
            if(e.Key==Key.Escape && speaker!=null)speaker.SpeakAsyncCancelAll();
            if(e.Key==Key.Escape && dictation!=null){EndVoice();e.Handled=true;}
            if(e.Key==Key.Enter && Keyboard.Modifiers==ModifierKeys.Control && Find<Grid>("Work").IsVisible){
                e.Handled=true;await Run();
            }
        };
        view.SizeChanged+=(s,e)=>ResizeLog();
        tick.Interval=TimeSpan.FromSeconds(1);tick.Tick+=(s,e)=>Meter();
        handoff=new TypeHandoff(TypeHandoff.Recording,()=>clock.ElapsedMilliseconds);
        micGuard.Interval=TimeSpan.FromMilliseconds(80);
        micGuard.Tick+=(s,e)=>{
            bool wasPaused=handoff.Paused;
            handoff.Poll();
            if(!wasPaused&&handoff.Releasing)TypeState(true);
        };
        SystemEvents.SessionSwitch+=OnSessionSwitch;
        win.Closed+=(s,e)=>{
            SystemEvents.SessionSwitch-=OnSessionSwitch;
            micGuard.Stop();
            DisposeStandby();
            DisposeTray();
            try{
                if(hwndSource!=null){
                    UnregisterHotKey(hwndSource.Handle,HOTKEY_ID);
                    hwndSource.RemoveHook(WndProc);
                }
            }catch(Exception){}
        };
        win.Closing+=(s,e)=>{
            if(active!=null){e.Cancel=true;closing=true;Cancel();}
            else{closing=true;EndVoice();if(speaker!=null)speaker.Dispose();DisposeStandby();}
        };
        win.Loaded+=async(s,e)=>{
            InitTray();
            WindowsApps.WarmUpAsync();
            PrewarmWorker();
            if(!Ready()){Prefs(true);Status(model.Length>0&&!Local(vendor)&&!RecentVision(model,DateTime.UtcNow,true)?ExpiredModel:"Выберите подписку, ключ API или локальную модель.");}else FocusInput();
            await UpdatesCheck(true);
        };
    }

    [DllImport("dwmapi.dll")]static extern int DwmSetWindowAttribute(IntPtr hwnd,int attr,ref int value,int size);
    [DllImport("user32.dll")]static extern bool RegisterHotKey(IntPtr hWnd,int id,uint fsModifiers,uint vk);
    [DllImport("user32.dll")]static extern bool UnregisterHotKey(IntPtr hWnd,int id);
    [DllImport("user32.dll")]static extern bool DestroyIcon(IntPtr hIcon);

    bool Ready(){return model.Length>0 && (Local(vendor)||(RecentVision(model,DateTime.UtcNow,true)&&File.Exists(Credential(vendor,endpoint))));}

    void Badge(bool mock=false){
        string screenShort=model==OpenAIDefault?"Sol":model==GeminiDefault?"3.8 Flash":model;
        string caption=Live?ServiceLabel(vendor,liveModel)+(vendor<2?" · "+screenShort:""):Labels[vendor]+(model.Length>0?" · "+screenShort:"");
        Txt("ModelName").Text=caption;
        Btn("ModelBadge").ToolTip=caption+Environment.NewLine+"Нажмите для настройки моделей";
        bool ok=mock||(Ready()&&(!Live||vendor<2||LocalVoice));
        Find<System.Windows.Shapes.Ellipse>("Dot").Fill=(System.Windows.Media.Brush)view.Resources[ok?"InkPrimary":"Accent"];
    }

    void LoadFields(){
        int id=ProviderSelection;if(id<0)return;
        Box("Model").Text=GetModel(id);
        var lmBox=Combo("LiveModel");
        var choices=LiveChoices(id);
        lmBox.ItemsSource=choices;
        lmBox.IsEnabled=true;
        string savedLm=GetLiveModel(id);
        int idx=Array.IndexOf(choices,savedLm);
        lmBox.SelectedIndex=idx>=0?idx:0;
        var key=Find<PasswordBox>("ApiKey");key.Clear();key.IsEnabled=!Local(id);
        Txt("KeyInfo").Text=Local(id)?"Укажите имя загруженной модели на локальном сервере. Ключ не требуется.":
            File.Exists(Credential(id,endpoint))?"Ключ сохранён и зашифрован Windows DPAPI. Оставьте поле пустым, чтобы не менять его.":
            "Ключ будет зашифрован для вашей учётной записи Windows. У каждого сервиса свой ключ.";
        ConnectionFields(id);
    }

    void Prefs(bool on){
        if(active!=null||connecting)return;EndVoice();
        Show("Prefs",on);Show("Work",!on);Show("StopInfo",!on);
        if(on){
            loadingPrefs=true;
            Combo("Vendor").SelectedIndex=Array.IndexOf(ProviderOrder,vendor);
            LoadFields();
            RefreshMics(true);
            Check("Speak").IsChecked=Read(Path.Combine(Home,"speak.txt"))=="1";
            StyleThemeToggle();
            loadingPrefs=false;
        }else{
            Find<PasswordBox>("ApiKey").Clear();
            FocusInput();
        }
    }

    void Save(){
        int id=ProviderSelection;if(id<0)return;
        string m=Box("Model").Text.Trim(),k=Find<PasswordBox>("ApiKey").Password.Trim();
        if(m!=""&&!Local(id)&&!RecentVision(m,DateTime.UtcNow,true)){Status(ExpiredModel,true);return;}
        if(!Regex.IsMatch(m,@"^[a-zA-Z0-9][a-zA-Z0-9_.:/-]{0,127}$")||m.Contains("..")){
            Status("Укажите корректное имя модели.",true);return;
        }
        try{
            string address=id==Custom?Normalize(Box("Endpoint").Text):endpoint;
            if(id==Plan&&!File.Exists(KeyFile(Plan))){Status("Войдите в ChatGPT.",true);return;}
            if(!Local(id)&&id!=Plan){
                if(k.Length>0){
                    if((id!=Custom&&k.Length<12)||k.Any(char.IsWhiteSpace)){Status("Проверьте ключ API.",true);return;}
                    Write(Credential(id,address),ProtectedData.Protect(Utf.GetBytes(k),null,DataProtectionScope.CurrentUser));
                }
                if(!File.Exists(Credential(id,address))){Status("Введите ключ выбранного сервиса.",true);return;}
            }
            if(id==Custom){
                Write(Path.Combine(Home,"custom-"+ServerId(address)+".model"),Utf.GetBytes(m));
                Write(EndpointFile,Utf.GetBytes(address));endpoint=address;
            }
            string lm=Combo("LiveModel").SelectedItem as string??DefaultLiveModel(id);
            var chosenMic=Combo("MicDevice").SelectedItem as MicOption;
            micDevice=chosenMic!=null?chosenMic.Id:-1;
            Write(ModelFile(id),Utf.GetBytes(m));
            if(lm.Length>0)Write(LiveModelFile(id),Utf.GetBytes(lm));
            Write(Path.Combine(Home,"provider.txt"),Utf.GetBytes(Vendors[id]));
            Write(Path.Combine(Home,"mic.txt"),Utf.GetBytes(micDevice.ToString(CultureInfo.InvariantCulture)));
            Write(Path.Combine(Home,"speak.txt"),Utf.GetBytes(Check("Speak").IsChecked==true?"1":"0"));
            bool rewarm=(liveModel==Speech)!=(lm==Speech);
            model=m;vendor=id;liveModel=lm;liveError=null;
            if(rewarm||lm==Speech){DisposeStandby();PrewarmWorker();}
            UpdateMicTag();
            Latest("Нажмите «Запустить Live» или Ctrl+Shift+Space и говорите свободно.");
            Choose(mode);Prefs(false);Status("Настройки сохранены");
        }catch(ArgumentException){Status("Укажите HTTPS-адрес API без пароля и параметров.",true);}
        catch(Exception){Status("Ошибка сохранения. Проверьте доступ к профилю.",true);}
    }

    async Task UpdatesCheck(bool automatic){
        if(checking||active!=null)return;
        checking=true;Btn("Check").IsEnabled=false;
        if(!automatic)Txt("UpdateInfo").Text="Проверяю обновления…";
        try{
            var u=await Task.Run(()=>Updates.Find(Home));
            pendingUpdate=u;
            Txt("UpdateInfo").Text=u.Message;
            bool hasInstaller=u.Installer!=null;
            Show("InstallUpdate",hasInstaller);
            // Never close the app unexpectedly during startup; notify cleanly instead.
            if(hasInstaller)Status(autoUpdate?"WinDive обновится при выходе.":"Обновление доступно в настройках.");
        }catch(Exception){
            if(!automatic)Txt("UpdateInfo").Text="Не удалось проверить обновления. Повторите позже.";
        }finally{checking=false;Btn("Check").IsEnabled=true;}
    }

    void RefreshApps(){
        var target=Combo("Target");string prev=target.Text;
        try{target.ItemsSource=WindowsApps.Running();target.Text=prev;}catch(Exception){Status("Введите имя процесса вручную.",true);}
    }

    void Choose(int id){
        EndVoice();mode=id;office=false;sheet=false;
        Badge(win==null);
        StyleTabs();
        if(!Drive&&win!=null)RefreshApps();
        Scope();
    }

    void Scope(){
        bool drive=Drive&&!office;
        Show("Target",!Drive);Show("Full",drive);
        Show("Task",!Live);Show("Hint",!Live&&Box("Task").Text.Length==0);
        Show("LivePanel",Live);Show("LiveMicBtn",Live);Show("Mic",!Live);Show("Tools",!Live);
        Show("LiveVoice",Live&&!LocalVoice&&vendor<2);
        var startBtn=Btn("Start");
        startBtn.Style=(Style)view.Resources[Live?"AccentBtn":"PrimaryBtn"];
        if(Live){
            Txt("Scope").Text=LocalVoice?liveModel+" · "+Labels[vendor]:vendor<2?
                "Экран + микрофон ("+ServiceLabel(vendor,liveModel)+")":
                "Выберите OpenAI или Gemini в настройках для Live";
            Txt("Scope").ToolTip=Txt("Scope").Text;
            Txt("StopInfo").Text="Esc × 2";
            Txt("Hotkey").Text="Ctrl+Shift+Space";
            startBtn.Content=vendor<2||LocalVoice?"Запустить Live":"Выбрать сервис";
            return;
        }
        string who=Local(vendor)?"Локальная модель":Labels[vendor];
        Txt("Scope").Text=office?"Новые файлы на рабочем столе · в OpenAI идёт только текст":
            drive?(who+" · экран и ввод"+(Check("Full").IsChecked==true?" · полный доступ":"")):
            new[]{"",who+" · одно окно, курсор остаётся у вас",who+" · проверка плана без кликов",who+" · объяснение без действий"}[mode];
        Txt("Scope").ToolTip=Txt("Scope").Text;
        Txt("Hint").Text=office?"Укажите столбцы, строки и общее имя двух новых файлов.":new[]{
            "Например: открой Блокнот, составь план встречи и сохрани на рабочий стол.",
            "Что сделать в выбранном окне?",
            "Какие действия нужно проверить в режиме плана?",
            "Что объяснить на экране этого окна?"}[mode];
        startBtn.Content=office?"Создать файлы":new[]{"Запустить Drive","Выполнить","Показать план","Объяснить"}[mode];
        Txt("Hotkey").Text="Ctrl+Enter";
        Txt("StopInfo").Text=office?"Стоп в окне":"Esc × 2";
        Btn("Tools").Content=office?"Excel → Word ×":"Инструменты ›";
        if(sheet){
            Btn("Tools").Content="В Excel ×";
            Txt("Scope").Text=who+" · экран → таблица .xlsx на рабочем столе";
            Txt("Hint").Text="Опишите данные. С новой строки укажите ссылку https и имя файла .xlsx.";
        }
    }

    void Tools(){
        if(office||sheet){Choose(0);return;}
        var menu=new ContextMenu();
        var again=new MenuItem{Header="Вернуть последнее задание",IsEnabled=last!=""};
        again.Click+=(s,e)=>Box("Task").Text=last;menu.Items.Add(again);
        var clear=new MenuItem{Header="Очистить задание"};
        clear.Click+=(s,e)=>Box("Task").Clear();menu.Items.Add(clear);
        var export=new MenuItem{Header="Результат в Excel"};
        export.Click+=(s,e)=>{Choose(0);sheet=true;Scope();};menu.Items.Add(export);
        var table=new MenuItem{Header="Excel → Word · OpenAI"};
        table.Click+=(s,e)=>{if(vendor!=0){Status("Для переноса таблицы нужен OpenAI.",true);return;}Choose(0);office=true;Scope();};menu.Items.Add(table);
        menu.PlacementTarget=Btn("Tools");menu.IsOpen=true;
    }

    void Dictate(){
        if(dictation!=null){dictation.RecognizeAsyncStop();return;}
        try{
            var rec=SpeechRecognitionEngine.InstalledRecognizers().OrderByDescending(r=>r.Culture.TwoLetterISOLanguageName==CultureInfo.CurrentUICulture.TwoLetterISOLanguageName).FirstOrDefault();
            if(rec==null){Status("В Windows нет распознавания речи. Введите задачу текстом.",true);return;}
            var engine=new SpeechRecognitionEngine(rec);dictation=engine;
            engine.LoadGrammar(new DictationGrammar());engine.SetInputToDefaultAudioDevice();
            engine.SpeechRecognized+=(s,e)=>{if(dictation==engine)Box("Task").AppendText((Box("Task").Text.Length==0?"":" ")+e.Result.Text);};
            engine.RecognizeCompleted+=(s,e)=>{if(dictation==engine)EndVoice();};
            engine.RecognizeAsync(RecognizeMode.Multiple);
            Btn("Mic").Foreground=(System.Windows.Media.Brush)view.Resources["Accent"];
            Status("Диктовка · "+rec.Culture.DisplayName);
        }catch(Exception){EndVoice();Status("Проверьте микрофон и распознавание речи Windows.",true);}
    }

    void EndVoice(){
        var e=dictation;dictation=null;if(e==null)return;
        try{e.RecognizeAsyncCancel();}catch(Exception){}
        try{e.Dispose();}catch(Exception){}
        Btn("Mic").Foreground=(System.Windows.Media.Brush)view.Resources["InkSecondary"];
        Status("Диктовка завершена");
    }

    void Expand(bool show){
        Show("Log",show);
        Btn("ToggleLog").Content=show?"Журнал ⌃":"Журнал ⌄";
        ResizeLog();
    }

    void ResizeLog(){
        Box("Log").Height=Math.Min(150,Math.Max(56,view.ActualHeight-440));
    }

    void Meter(){
        string elapsed=String.Format("{0:00}:{1:00}",(int)clock.Elapsed.TotalMinutes,clock.Elapsed.Seconds);
        if(bar!=null){
            var tm=Part<TextBlock>("Time");
            if(tm!=null)tm.Text=elapsed;
        }
        int digit=steps%10;
        string word=steps%100>=11&&steps%100<=14?"шагов":digit==1?"шаг":digit>=2&&digit<=4?"шага":"шагов";
        Txt("Progress").Text=String.Format("{0} · {1} {3} · {2}",active==null?"Готов":"В работе",steps,elapsed,word);
    }

    void Line(string line){
        if(String.IsNullOrEmpty(line))return;
        if(line.StartsWith("live.level: ")){
            int lvl;
            if(int.TryParse(line.Substring(12).Trim(),out lvl)){
                SetVuLevel(lvl);
                if(liveReady && Live && active!=null && !active.IsCancellationRequested){
                    if(lvl>0){
                        lastMicSignal=DateTime.UtcNow;
                        if(silentInput){silentInput=false;Latest("Сигнал микрофона восстановлен");}
                    }else if(!silentInput && (DateTime.UtcNow-lastMicSignal).TotalSeconds>=12){
                        silentInput=true;
                        Latest("Нет сигнала. Проверьте микрофон на устройстве подключения.");
                    }
                }
            }
            return;
        }
        if(line.StartsWith("steps: ")){int.TryParse(line.Substring(7),out steps);Meter();return;}
        if(Live && active!=null && !active.IsCancellationRequested){
            if(line.StartsWith("live.error: ")){
                liveError=SanitizeDiagnostic(line.Substring(12));
                LiveState("Ошибка Live");Latest(liveError);Status(liveError,true);
            }else if(line.StartsWith("live: ")){
                string state=line.Substring(6);
                if(state=="Слушаю"&&!liveReady){liveReady=true;lastMicSignal=DateTime.UtcNow;silentInput=false;Latest("Можно говорить · Esc × 2");}
                LiveState(state);Status(state);
                if(liveReady)return;
            }else if(line.StartsWith("say: "))Latest(line.Substring(5));
            else if(line.StartsWith("Вы: ")||line.StartsWith("WinDive: ")||line.StartsWith("Действие: "))Latest(line);
        }
        if(line.StartsWith("session ")){Status("Ядро подключено");line="Ядро подключено.";}
        if(line.StartsWith("stopped: user")||line.Contains("interrupted by the user"))interrupted=true;
        if(line.StartsWith("say: ")){
            line=line.Substring(5);
            if(!Live&&Check("Speak").IsChecked==true)try{
                if(speaker==null)speaker=new SpeechSynthesizer();speaker.SpeakAsync(line);
            }catch(Exception){}
        }
        if(line.StartsWith("c_")&&line.Contains("ok=true"))return;
        var log=Box("Log");
        if(log.Text.Length>64000)log.Text=log.Text.Substring(log.Text.Length-48000);
        log.AppendText(line+Environment.NewLine);log.ScrollToEnd();
    }

    void Cancel(){
        if(active==null)return;
        Status("Останавливаю…");
        if(Live)LiveState("Останавливаю…");
        active.Cancel();
    }

    void Busy(bool running){
        foreach(string n in new[]{"Task","Full","Target","Modes","Tools","Settings","Mic","ModelBadge","LiveVoice","LiveMicBtn"})
            Find<FrameworkElement>(n).IsEnabled=!running;
        Show("Start",!running);Show("Hotkey",!running);Show("Stop",running);
    }

    int Worker(string content,string target,string m,string lm,int service,string token,bool full,string which,CancellationToken cancel,string resultPath,bool liveVoice,bool afterType){
        var apps=which=="drive"?WindowsApps.DiscoverCached():null;
        if(cancel.IsCancellationRequested)return 2;
        byte[] bytes=Utf.GetBytes(new JavaScriptSerializer{MaxJsonLength=8388608}.Serialize(new {
            live=Live,endpoint=service==Custom?endpoint:"",liveVoice=liveVoice,liveModel=lm,micDevice=micDevice,mode=which,consent=which=="drive",afterType=afterType,
            task=content,target=target,key=token,model=m,vendor=Vendors[service],full=full,apps=apps,sheet=resultPath
        })+"\n");
        using(var proc=TakeStandbyOrSpawn())
        using(TypeHandoff.OwnWorker(proc.Id)) {
            proc.OutputDataReceived+=(s,e)=>{if(e.Data!=null)win.Dispatcher.BeginInvoke(new Action(()=>{if(!cancel.IsCancellationRequested)Line(e.Data);}));};
            proc.ErrorDataReceived+=(s,e)=>{
                if(String.IsNullOrWhiteSpace(e.Data))return;
                string clean=SanitizeDiagnostic(e.Data);
                if(clean.Length>0)win.Dispatcher.BeginInvoke(new Action(()=>{if(!cancel.IsCancellationRequested)Line("[ядро] "+clean);}));
            };
            proc.BeginOutputReadLine();proc.BeginErrorReadLine();
            var pipe=proc.StandardInput.BaseStream;
            try{pipe.Write(bytes,0,bytes.Length);pipe.Flush();}finally{Array.Clear(bytes,0,bytes.Length);}
            using(cancel.Register(()=>{try{pipe.Close();}catch(IOException){}}))proc.WaitForExit();
            return proc.ExitCode;
        }
    }

    bool askingShare;
    bool AcceptSharing(){
        if(Local(vendor))return true;
        string scope=office?"office":Live?"live":Drive?"drive":"window";
        string service=Vendors[vendor];
        if(vendor==Custom)service+="-"+ServerId(endpoint);
        if(Live&&LocalVoice)scope="localvoice";
        string approval=Path.Combine(Home,"share-v1-"+service+"-"+scope+".txt");
        string data=office?"Введённое задание для подготовки таблицы":
            Live&&LocalVoice?"Распознанная команда, снимки экрана и текст интерфейса":
            Live?"Звук микрофона, снимки основного экрана, текст интерфейса и команды":
            Drive?"Задание, снимки основного экрана и текст интерфейса":
            "Задание, снимки выбранного окна и текст интерфейса";
        askingShare=true;
        try{
            if(Read(approval)=="yes")return true;
            string notice=data+" будут передаваться в "+(vendor==Custom?endpoint:Labels[vendor])+". Закройте конфиденциальные данные. "+
                (vendor==GigaChat?"Снимки загружаются в хранилище GigaChat и могут остаться там при сбое удаления. ":"")+
                (vendor==Plan?"Используются лимиты подписки ChatGPT. ":"Сервис может взимать плату за API. ")+"Разрешить передачу для этого режима и сервиса на этом компьютере?";
            if(MessageBox.Show(win,notice,"WinDive · Передача данных",MessageBoxButton.YesNo,
                                MessageBoxImage.Information,MessageBoxResult.No)!=MessageBoxResult.Yes)return false;
            Write(approval,Utf.GetBytes("yes"));
            return true;
        }catch(Exception){Status("Не удалось сохранить согласие в профиле Windows.",true);return false;}
        finally{askingShare=false;}
    }

    async Task Run(){
        if(active!=null||askingShare)return;EndVoice();
        if(speaker!=null){
            try{speaker.SpeakAsyncCancelAll();}catch(Exception){}
            try{speaker.Dispose();}catch(Exception){}speaker=null;
        }
        bool liveVoice=!LocalVoice&&Check("LiveVoice").IsChecked==true;
        if(connecting)return;
        if(Live&&vendor>1&&!LocalVoice){Prefs(true);Status("Выберите OpenAI или Gemini для Live.");return;}
        string content=Live?"":Box("Task").Text.Trim(),target=Drive?"":Combo("Target").Text.Trim();
        if(!Live&&content.Length==0){Status("Введите задачу.",true);Box("Task").Focus();return;}
        if(!Drive && target==""){Status("Выберите открытое приложение.",true);return;}
        string resultPath=null,stem=null,source=null;
        if(sheet){
            string[] lines=content.Split('\n').Select(x=>x.Trim()).ToArray();
            string name=lines.LastOrDefault(l=>Regex.IsMatch(l,@"^[\p{L}\p{N}_-][\p{L}\p{N}_ -]{0,79}\.xlsx$",RegexOptions.IgnoreCase));
            stem=name==null?"WinDive_"+DateTime.Now.ToString("yyyyMMdd_HHmmss"):Path.GetFileNameWithoutExtension(name);
            if(File.Exists(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory),stem+".xlsx"))){
                Status("На рабочем столе уже есть этот файл. Укажите другое имя.",true);return;
            }
            source=lines.FirstOrDefault(l=>l.StartsWith("https://"));
            resultPath=Path.Combine(Home,Guid.NewGuid().ToString("N")+".table.json");
        }
        string token="";
        try{
            if(!Ready())throw new InvalidDataException();
            if(!Local(vendor)&&vendor!=Plan)token=Utf.GetString(ProtectedData.Unprotect(File.ReadAllBytes(Credential(vendor,endpoint)),null,DataProtectionScope.CurrentUser));
        }catch(Exception){Prefs(true);Status("Сохраните настройки и ключ API.",true);return;}

        if(!AcceptSharing())return;
        active=new CancellationTokenSource();var cancel=active.Token;
        if(!Live)last=content;
        steps=0;interrupted=false;Busy(true);Box("Log").Clear();Expand(!Live);
        clock.Restart();tick.Start();Meter();Status("Запускаю…");
        bool full=Drive&&Check("Full").IsChecked==true;
        var old=win.WindowState;
        try{
            int code;
            if(office){
                var log=new Progress<string>(msg=>{Line(msg);Status(msg);});
                code=await OfficeTransfer.Run(content,model,token,log,cancel);
            }else{
                if(Drive)win.WindowState=WindowState.Minimized;
                if(Live)ShowBar();
                bool afterType=false;
                Func<CancellationToken,Task<int>> worker=ct=>Task.Run(()=>Worker(content,target,model,liveModel,vendor,token,full,Modes[mode],ct,resultPath,liveVoice,afterType));
                code=Live?await handoff.Run(worker,paused=>{if(!paused)afterType=true;TypeState(paused);},cancel):await worker(cancel);
                if(sheet && code==0 && !cancel.IsCancellationRequested && !interrupted){
                    win.WindowState=old;
                    if(File.Exists(resultPath)){
                        var plan=new OfficeTransfer.Plan{name=stem,rows=new JavaScriptSerializer().Deserialize<string[][]>(Read(resultPath))};
                        var log=new Progress<string>(msg=>{Line(msg);Status(msg);});
                        code=await OfficeTransfer.Run(null,null,null,log,cancel,plan,source);
                    }else{
                        Line("Модель не вернула проверяемую таблицу. Книга не создана.");code=1;
                    }
                }
            }
            bool stopped=active.IsCancellationRequested||interrupted||code==2;
            if(Live){
                if(!stopped&&code!=0&&liveError==null){
                    Expand(true);
                    liveError="Ошибка Live. Проверьте микрофон, ключ API и журнал.";
                }
                Status(liveError??(stopped?"Остановлено":"Live завершён"),liveError!=null);
            }else{
                if(!stopped&&code!=0)Expand(true);
                Status(stopped?"Остановлено":code==0?"Готово. Проверьте результат.":"Задача не завершена — подробности в журнале.",code!=0&&!stopped);
            }
        }catch(Exception ex){
            Expand(true);
            Line("[ошибка запуска] "+SanitizeDiagnostic(ex.Message));
            Status("Ошибка запуска. Подробности в журнале.",true);
        }finally{
            if(resultPath!=null)try{File.Delete(resultPath);}catch(IOException){}
            if(Live)CloseBar();
            tick.Stop();clock.Stop();active.Dispose();active=null;Busy(false);Meter();
            if(!closing){
                PrewarmWorker();
                win.WindowState=old;
            }else win.Close();
        }
    }

    static void SaveElementPng(FrameworkElement el,int width,int height,string path){
        var size=new System.Windows.Size(width,height);
        el.Measure(size);el.Arrange(new Rect(size));el.UpdateLayout();
        var bitmap=new RenderTargetBitmap(width,height,96,96,PixelFormats.Pbgra32);
        bitmap.Render(el);
        var enc=new PngBitmapEncoder();
        enc.Frames.Add(BitmapFrame.Create(bitmap));
        using(var s=File.Create(path))enc.Save(s);
    }

    static void Preview(string path,bool light=false,int modeIndex=4,bool showPrefs=false,bool showLog=false){
        var app=new Freefall(null,true,light);
        if(showPrefs){app.Prefs(true);}
        else{
            app.Choose(modeIndex);
            if(modeIndex==4){
                app.LiveState("Слушаю");
                app.Latest("Вы: Открой Блокнот и запиши план на завтра");
                app.SetVuLevel(72);
                app.Status("Слушаю · микрофон активен");
            }else if(modeIndex==0){
                app.Box("Task").Text="Открой Калькулятор, сложи 1450 и 2890 и запиши итог в Блокнот.";
                app.Show("Hint",false);
                if(showLog){
                    app.Expand(true);
                    app.Box("Log").Text="Ядро подключено.\nДействие: open \"Калькулятор\"\nДействие: press 1 4 5 0 + 2 8 9 0 enter\nИтог: 4340 записано в Блокнот.";
                    app.steps=3;app.Meter();
                }
            }
        }
        SaveElementPng(app.view,640,560,path);
    }

    static void PreviewBar(string path,bool light){
        var app=new Freefall(null,true,light);
        var host=new Grid{Width=396,Height=76,Background=Ink(light?"#E6E6E6":"#1C1C1C")};
        app.ApplyPalette(host.Resources,light);
        var content=NewBar(app.view);
        content.Margin=new Thickness(10);
        host.Children.Add(content);
        host.Measure(new System.Windows.Size(396,76));
        host.Arrange(new Rect(0,0,396,76));
        host.UpdateLayout();
        var st=(TextBlock)LogicalTreeHelper.FindLogicalNode(content,"LiveState");
        var lt=(TextBlock)LogicalTreeHelper.FindLogicalNode(content,"Latest");
        var tm=(TextBlock)LogicalTreeHelper.FindLogicalNode(content,"Time");
        if(st!=null)st.Text="·  Слушаю";
        if(lt!=null)lt.Text="Вы: Переключись на Блокнот";
        if(tm!=null)tm.Text="00:18";
        var accent=(System.Windows.Media.Brush)host.Resources["Accent"];
        double[] hs={8,13,16,12,9};
        for(int i=0;i<5;i++){
            var b=(Border)LogicalTreeHelper.FindLogicalNode(content,"BarVu"+(i+1));
            if(b!=null){b.Height=hs[i];b.Background=accent;}
        }
        SaveElementPng(host,396,76,path);
    }

    [STAThread] static void Main(string[] args){
        if(args.Length==1&&args[0]=="--render-preview"){
            Preview(Path.Combine(Environment.CurrentDirectory,"Freefall-preview.png"),false,4,false,false);
            return;
        }
        if(args.Length==2&&args[0]=="--render-preview-all"){
            string dir=args[1];Directory.CreateDirectory(dir);
            Preview(Path.Combine(dir,"windive-dark.png"),false,4,false,false);
            Preview(Path.Combine(dir,"windive-light.png"),true,4,false,false);
            Preview(Path.Combine(dir,"windive-drive-dark.png"),false,0,false,true);
            Preview(Path.Combine(dir,"windive-settings-dark.png"),false,4,true,false);
            Preview(Path.Combine(dir,"windive-settings-light.png"),true,4,true,false);
            PreviewBar(Path.Combine(dir,"windive-livebar-dark.png"),false);
            PreviewBar(Path.Combine(dir,"windive-livebar-light.png"),true);
            return;
        }
        Directory.CreateDirectory(Home);
        System.Net.ServicePointManager.SecurityProtocol=System.Net.SecurityProtocolType.Tls12;
        bool first;
        using(var mutex=new Mutex(true,@"Local\Freefall.OpenAI.Desktop",out first)){
            if(!first){MessageBox.Show("WinDive уже открыт. Выберите его на панели задач или нажмите Ctrl+Shift+Space.");return;}
            var app=new Application();var window=new Window();var desktop=new Freefall(window);
            app.SessionEnding+=(s,e)=>desktop.sessionEnding=true;
            app.Run(window);
            // Normal exit only, after the Live worker, audio and tray have shut down.
            var update=desktop.pendingUpdate;
            if(desktop.closing&&!desktop.sessionEnding&&desktop.active==null&&desktop.autoUpdate&&
                update!=null&&update.Installer!=null){
                try{update.Install();}
                catch(Exception){/* Keep the verified download for the next launch. */}
            }
        }
    }
}
