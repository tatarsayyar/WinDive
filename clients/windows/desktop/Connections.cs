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
    void WireConnections(){
        endpoint=Read(EndpointFile);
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
            if(Combo("Vendor").SelectedIndex!=Custom)return;
            Find<PasswordBox>("ApiKey").Clear();
            string addr="";
            try{addr=Normalize(Box("Endpoint").Text);}catch(Exception){}
            Txt("KeyInfo").Text=addr!=""&&File.Exists(Credential(Custom,addr))?
                "Ключ для этого адреса сохранён.":"Укажите новый ключ для этого адреса. Проверьте, кому принадлежит сервер.";
        };
        win.Closed+=(s,e)=>{try{if(accessory!=null&&!accessory.HasExited)accessory.Kill();}catch(Exception){}};
    }

    void VoiceHelp(){
        var choice=Combo("LiveModel").SelectedItem as string;
        Show("VoicePack",choice==Speech);
        int id=Combo("Vendor").SelectedIndex;
        Txt("LiveHelp").Text=IsLocalVoice(choice)?
            (choice==Speech?"GigaAM v4 · дополнительный пакет 559 МБ. ":"Vosk · встроенное распознавание. Возможны ошибки в словах. ")+
            "Звук остаётся на компьютере. Выбранная модель получает текст и снимки экрана.":
            "Микрофон и экран передаются в "+(id==1?"Gemini Live.":"OpenAI Realtime.");
    }
    void ConnectionFields(int id){
        Show("PlanPanel",id==Plan);Show("ApiPanel",id!=Plan&&!Local(id));
        Show("Model",id!=Plan);Show("PlanModels",id==Plan);
        Show("EndpointPanel",id==Custom);Show("GoogleCredit",id==1);
        if(id==Custom)Box("Endpoint").Text=endpoint;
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
                list.SelectedIndex=Math.Max(0,Array.FindIndex(options,x=>x.slug==GetModel(Plan)));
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
