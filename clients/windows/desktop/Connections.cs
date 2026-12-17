using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text.RegularExpressions;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows;
using System.Windows.Controls;

internal sealed partial class Freefall {
    const int DeepSeek=7,GigaChat=8,Custom=9,Plan=10;
    static readonly int[] ProviderOrder={Custom,Plan,0,1,2,3,DeepSeek,GigaChat,4,5,6};
    int ProviderSelection {get{
        int i=Combo("Vendor").SelectedIndex;
        return i<0?-1:ProviderOrder[i];
    }}
    const string Speech="GigaAM v4";
    const string BuiltInVoice="Vosk";
    static bool IsLocalVoice(string modelName){return modelName==Speech||modelName==BuiltInVoice;}
    const string SpeechZip="WinDive-GigaAM-v4-x64.zip";
    static readonly string EndpointFile=Path.Combine(Home,"compatible-endpoint.txt");
    string endpoint="";
    bool connecting;
    Process accessory;
    bool LocalVoice { get {return IsLocalVoice(liveModel);} }
    static string ServerId(string url){
        using(var sha=SHA256.Create())return BitConverter.ToString(sha.ComputeHash(Utf.GetBytes(url))).Replace("-","");
    }
    static string Credential(int id,string url){
        return id==Custom?Path.Combine(Home,"custom-"+ServerId(url)+".dpapi"):KeyFile(id);
    }
    static string Normalize(string s){
        Uri u;
        if(!Uri.TryCreate(s.Trim(),UriKind.Absolute,out u)||u.UserInfo!=""||u.Query!=""||u.Fragment!=""||
           s.Any(char.IsControl)||s.Contains("\\")||s.Contains("@")||s.Contains("%")||
           !(u.Scheme=="https"||u.Scheme=="http"&&(u.Host=="localhost"||u.Host=="127.0.0.1"||u.Host=="[::1]")))
            throw new ArgumentException("HTTPS");
        return u.AbsoluteUri.TrimEnd('/');
    }
    static void Visit(string url){
        try{Process.Start(new ProcessStartInfo(url){UseShellExecute=true});}catch(Exception){}
    }
    const string RouterAddress="https://routerai.ru/api/v1";
    const string OpenRouterAddress="https://openrouter.ai/api/v1";
    const string OpenAIAddress="https://api.openai.com/v1";
    const string FastVision="deepseek/deepseek-v4.1-flash-1214";
    // Dates for screen model recommendations. Never infer age from a version number
    // or silently route an expired profile to another billable model.
    static bool RecentVision(string name,DateTime today,bool manual){
        DateTime released;
        switch((name??"").ToLowerInvariant()){
            case FastVision: case "deepseek-flash": released=new DateTime(2026,12,14);break;
            case "qwen/qwen4-35b-a3b": released=new DateTime(2026,12,4);break;
            case "gpt-6.3-astra": case "openai/gpt-6.3-astra": released=new DateTime(2026,12,11);break;
            case "gpt-6.2-astra": case "openai/gpt-6.2-astra":
            case OpenAIDefault: case "openai/gpt-6.2-sol": released=new DateTime(2026,11,17);break;
            case GeminiDefault: case "google/gemini-3.8-flash": released=new DateTime(2026,9,2);break;
            case "qwen/qwen3-vl-8b-instruct": case "qwen3-vl-8b-instruct":
            case "google/gemini-3.1-flash-lite": case "gemini-3.1-flash-lite":
            case "google/gemini-2.5-flash-lite": case "gemini-2.5-flash-lite":
            case "gigachat-2-pro": case "gpt-6-luna": return false;
            default: return manual&&!string.IsNullOrWhiteSpace(name);
        }
        return released<=today.Date && today.Date<=released.AddMonths(4);
    }
    static string Suggested(string name){return RecentVision(name,DateTime.UtcNow,false)?name:"";}
    const string ExpiredModel="Модель старше четырёх месяцев. Укажите свежую модель с поддержкой изображений.";
    static string ProfileModel(string address){
        if(address=="")return "";
        string fallback=address==RouterAddress||address==OpenRouterAddress?FastVision:address==OpenAIAddress?OpenAIDefault:"";
        return Read(Path.Combine(Home,"custom-"+ServerId(address)+".model"),Suggested(fallback));
    }
    static byte[] TestFrame(){
        using(var canvas=new System.Drawing.Bitmap(512,164))
        using(var g=System.Drawing.Graphics.FromImage(canvas))
        using(var font=new System.Drawing.Font("Arial",62,System.Drawing.FontStyle.Bold))
        using(var image=new MemoryStream()){
            g.Clear(System.Drawing.Color.White);
            g.DrawString("3168",font,System.Drawing.Brushes.Black,124,30);
            canvas.Save(image,System.Drawing.Imaging.ImageFormat.Jpeg);
            return image.ToArray();
        }
    }
    async Task TestEndpoint(){
        if(connecting||active!=null)return;
        var label=Txt("KeyInfo");
        try{
            string addr=Normalize(Box("Endpoint").Text);
            string name=Box("Model").Text.Trim();
            if(name!=""&&!RecentVision(name,DateTime.UtcNow,true)){label.Text=ExpiredModel;return;}
            string key=Find<PasswordBox>("ApiKey").Password.Trim();
            if(!Regex.IsMatch(name,@"^[a-zA-Z0-9][a-zA-Z0-9_.:/-]{0,127}$")||name.Contains("..")){
                label.Text="Введите имя модели с поддержкой изображений.";return;
            }
            if(key.Length==0&&File.Exists(Credential(Custom,addr)))
                key=Utf.GetString(ProtectedData.Unprotect(File.ReadAllBytes(Credential(Custom,addr)),null,DataProtectionScope.CurrentUser));
            if(key.Length==0||key.Any(char.IsWhiteSpace)){label.Text="Введите собственный ключ API.";return;}
            connecting=true;
            Find<Grid>("Prefs").IsEnabled=false;
            label.Text="Проверяю ответ модели…";
            var info=new ProcessStartInfo(PythonExe(),"-I -B -u session.py --check-vision"){
                WorkingDirectory=Root,UseShellExecute=false,CreateNoWindow=true,RedirectStandardInput=true,
                RedirectStandardError=true,RedirectStandardOutput=true,StandardOutputEncoding=Utf
            };
            using(var p=Process.Start(info)){
                accessory=p;
                byte[] bytes=Utf.GetBytes(new JavaScriptSerializer().Serialize(new {endpoint=addr,model=name,key=key,
                    image=Convert.ToBase64String(TestFrame())})+"\n");
                var output=p.StandardOutput.ReadToEndAsync();var errors=p.StandardError.ReadToEndAsync();
                try{await p.StandardInput.BaseStream.WriteAsync(bytes,0,bytes.Length);}
                finally{Array.Clear(bytes,0,bytes.Length);p.StandardInput.Close();}
                bool done=await Task.Run(()=>p.WaitForExit(30000));
                if(!done){try{p.Kill();}catch(Exception){}label.Text="Нет ответа за 30 секунд.";return;}
                string result=(await output).Trim();await errors;
                label.Text=result=="ok"?"Модель верно прочитала цифры. Нажмите «Сохранить».":
                    result=="auth"?"Сервер отклонил ключ. Проверьте адрес и права.":
                    result=="funds"?"Проверьте баланс и лимит API.":
                    result=="mismatch"?"Ответ получен, но цифры не совпали. Выберите другую модель.":
                    "Проверьте адрес, модель, поддержку изображений и потоковых ответов.";
            }
        }catch(Exception){label.Text="Проверьте адрес API и ключ этого сервера.";}
        finally{accessory=null;connecting=false;Find<Grid>("Prefs").IsEnabled=true;}
    }
    void WireConnections(){
        endpoint=Read(EndpointFile);
        Btn("ServerOpenAI").Click+=(s,e)=>Box("Endpoint").Text=OpenAIAddress;
        Btn("ServerRouter").Click+=(s,e)=>Box("Endpoint").Text=RouterAddress;
        Btn("ServerOpenRouter").Click+=(s,e)=>Box("Endpoint").Text=OpenRouterAddress;
        Btn("ProbeKey").Click+=async(s,e)=>await TestEndpoint();
        Btn("SignIn").Click+=async(s,e)=>await Connect("login");
        Btn("SignOut").Click+=async(s,e)=>await Connect("logout");
        Btn("RefreshModels").Click+=async(s,e)=>await Connect("models");
        Btn("Usage").Click+=(s,e)=>Visit("https://chatgpt.com/settings/usage");
        Btn("GoogleCredit").Click+=(s,e)=>Visit("https://developers.google.com/profile/help/benefits");
        Btn("DownloadVoice").Click+=async(s,e)=>await Connect("download");
        Btn("SelectVoice").Click+=async(s,e)=>{
            var pick=new Microsoft.Win32.OpenFileDialog{Filter="Пакет GigaAM (*.zip)|*.zip",CheckFileExists=true};
            if(pick.ShowDialog(win)==true)await Connect("install",pick.FileName);
        };
        Btn("TestVoice").Click+=async(s,e)=>await Connect("check");
        Combo("PlanModels").SelectionChanged+=(s,e)=>{
            var item=Combo("PlanModels").SelectedItem as ModelOption;
            if(item!=null)Box("Model").Text=item.slug;
        };
        Combo("LiveModel").SelectionChanged+=(s,e)=>VoiceHelp();
        Box("Endpoint").TextChanged+=(s,e)=>{
            if(ProviderSelection!=Custom)return;
            Find<PasswordBox>("ApiKey").Clear();
            string addr="";
            try{addr=Normalize(Box("Endpoint").Text);}catch(Exception){}
            Box("Model").Text=ProfileModel(addr);
            Txt("KeyInfo").Text=addr!=""&&File.Exists(Credential(Custom,addr))?
                "Ключ для этого адреса сохранён.":"Укажите новый ключ для этого адреса. Проверьте, кому принадлежит сервер.";
        };
        win.Closed+=(s,e)=>{try{if(accessory!=null&&!accessory.HasExited)accessory.Kill();}catch(Exception){}};
    }

    void VoiceHelp(){
        var choice=Combo("LiveModel").SelectedItem as string;
        Show("VoicePack",choice==Speech);
        int id=ProviderSelection;
        Txt("LiveHelp").Text=IsLocalVoice(choice)?
            (choice==Speech?"GigaAM v4 · дополнительный пакет 559 МБ. ":"Vosk · встроенное распознавание. Возможны ошибки в словах. ")+
            "Звук остаётся на компьютере. Выбранная модель получает текст и снимки экрана.":
            "Микрофон и экран передаются в "+(id==1?"Gemini Live.":"OpenAI Realtime.");
    }
    void ConnectionFields(int id){
        Show("PlanPanel",id==Plan);Show("ApiPanel",id!=Plan&&!Local(id));
        Show("Model",id!=Plan);Show("PlanModels",id==Plan);
        Show("ProbeKey",id==Custom);Show("EndpointPanel",id==Custom);Show("GoogleCredit",id==1);
        if(id==Custom){
            string address=endpoint==""?OpenAIAddress:endpoint;
            Box("Endpoint").Text=address;
            Box("Model").Text=ProfileModel(address);
            if(address==endpoint&&!File.Exists(Path.Combine(Home,"custom-"+ServerId(address)+".model"))){
                string old=Read(ModelFile(id));
                if(old!="")Box("Model").Text=old;
            }
        }
        if(id==GigaChat)Txt("KeyInfo").Text="Ключ авторизации GigaChat для физлиц. Для TLS нужна доверенная цепочка сертификатов.";
        if(id==Plan){
            bool connected=File.Exists(KeyFile(Plan));
            Txt("PlanInfo").Text=connected?"Подписка ChatGPT · обновите список моделей при смене доступа.":
                "Войдите в ChatGPT и разрешите использование подписки. Доступ зависит от тарифа.";
            var list=Combo("PlanModels");
            list.DisplayMemberPath="label";list.SelectedValuePath="slug";
            list.ItemsSource=connected&&Box("Model").Text.Length>0?
                new[]{new ModelOption{slug=Box("Model").Text,label=Box("Model").Text}}:null;
            list.SelectedIndex=0;
        }
        VoiceHelp();
    }
    public sealed class ModelOption { public string slug{get;set;} public string label{get;set;} }
    async Task<string> Helper(string module,string args){
        var info=new ProcessStartInfo(PythonExe(),"-I -B -u -m freefall."+module+" "+args){
            WorkingDirectory=Root,CreateNoWindow=true,UseShellExecute=false,
            RedirectStandardOutput=true,RedirectStandardError=true,StandardOutputEncoding=Utf,StandardErrorEncoding=Utf
        };
        using(var p=Process.Start(info)){
            accessory=p;
            var read=p.StandardOutput.ReadToEndAsync();
            var errors=p.StandardError.ReadToEndAsync();
            await Task.Run(()=>p.WaitForExit());
            accessory=null;
            string message=await read;await errors;
            if(p.ExitCode!=0)throw new InvalidOperationException();
            return message.Trim();
        }
    }
    async Task Connect(string action,string path=""){
        if(connecting||active!=null)return;
        connecting=true;
        bool voice=action=="download"||action=="install"||action=="check";
        foreach(string n in new[]{"Save","Back","Vendor","LiveModel","SignIn","SignOut","RefreshModels","DownloadVoice","SelectVoice","TestVoice"})
            Find<FrameworkElement>(n).IsEnabled=false;
        var output=Txt(voice?"VoiceInfo":"PlanInfo");
        try{
            if(voice){
                if(action=="download"){
                    path=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),"Downloads",SpeechZip);
                    if(!File.Exists(path)){
                        output.Text="Сохраните "+SpeechZip+" в Загрузки или нажмите «Из ZIP».";
                        return;
                    }
                }
                if(closing)return;
                output.Text="Проверяю локальную модель…";
                if(action!="check")await Helper("live.gigaam","install \""+path+"\"");
                await Helper("live.gigaam","check");
                output.Text="GigaAM v4 готова. Сохраните настройки.";
            }else{
                output.Text=action=="login"?"Подтвердите доступ в браузере…":"Проверяю подключение…";
                string data=await Helper("windive_auth",action);
                Combo("PlanModels").ItemsSource=null;Box("Model").Text="";
                if(action=="logout"){output.Text="Вы вышли из ChatGPT.";Badge();return;}
                var options=new JavaScriptSerializer().Deserialize<ModelOption[]>(data);
                var list=Combo("PlanModels");
                list.ItemsSource=options;
                int selected=Array.FindIndex(options,x=>x.slug==GetModel(Plan)&&RecentVision(x.slug,DateTime.UtcNow,true));
                list.SelectedIndex=selected>=0?selected:Array.FindIndex(options,x=>Suggested(x.slug)!="");
                output.Text="Подписка ChatGPT подключена. Выберите модель и сохраните настройки.";
            }
        }catch(Exception){
            output.Text=voice?"Модель недоступна. Проверьте пакет GigaAM v4 для WinDive и свободное место.":
                action=="logout"?"Проверьте отключение WinDive в настройках ChatGPT.":"Проверьте вход, подключение к сети и право использования подписки ChatGPT.";
        }finally{
            foreach(string n in new[]{"Save","Back","Vendor","LiveModel","SignIn","SignOut","RefreshModels","DownloadVoice","SelectVoice","TestVoice"})
                Find<FrameworkElement>(n).IsEnabled=true;
            connecting=false;
        }
    }
}
