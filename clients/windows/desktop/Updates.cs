using System;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Text;
using System.Reflection;
using System.Security.Cryptography;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;
using System.Collections.Generic;

class Updates {
    internal static readonly string VersionText=Assembly.GetExecutingAssembly().GetName().Version.ToString(3);
    internal const string FeedName="WinDive-Windows.json";
    const string Product="WinDive-Windows-x64";
    const int ManifestLimit=16384, PackageLimit=200000000;
    internal string Message, Installer;
    string digest, receipt;
    Version version;

    // The upstream project supplies source code only. A build with no release
    // repository is offline unless its owner configures an HTTPS feed.
    internal static Uri Repository(string slug) {
        if(!Regex.IsMatch(slug,@"\A[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9_.-]{1,100}\z")
           ||slug.EndsWith("/.")||slug.EndsWith("/..")
           ||slug.Equals("walidboulanouar/freefall",StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException();
        return new Uri("https://github.com/"+slug+"/releases/latest/download/");
    }
    static Uri Https(Uri uri) {
        if(!uri.IsAbsoluteUri || uri.Scheme!="https" || uri.UserInfo!="" || uri.Fragment!="")
            throw new InvalidDataException();
        return uri;
    }
    static Uri Source(string home) {
        string cfg=Path.Combine(home,"update-url.txt");
        if(File.Exists(cfg)){
            Uri root=Https(new Uri(Read(cfg).Trim().TrimEnd('/')+"/",UriKind.Absolute));
            if(root.Query!="" || (root.Host=="github.com" &&
               root.AbsolutePath.StartsWith("/walidboulanouar/freefall/",StringComparison.OrdinalIgnoreCase)))
                throw new InvalidDataException();
            return root;
        }
        using(var source=Assembly.GetExecutingAssembly().GetManifestResourceStream("windive.repo")){
            if(source==null)return null;
            using(var reader=new StreamReader(source))return Repository(reader.ReadToEnd().Trim());
        }
    }
    static void Fetch(Uri uri, Stream dest, int limit) {
        // Old .NET Framework defaults can exclude TLS 1.2. Keep the system
        // default (zero) intact and only extend a legacy process protocol list.
        if(ServicePointManager.SecurityProtocol!=0)
            ServicePointManager.SecurityProtocol|=SecurityProtocolType.Tls12;
        for(int i=0;i<6;i++){
            var req=(HttpWebRequest)WebRequest.Create(Https(uri));
            req.AllowAutoRedirect=false;
            req.Timeout=8000;req.ReadWriteTimeout=15000;req.UserAgent="WinDive-Windows/"+VersionText;
            using(var response=(HttpWebResponse)req.GetResponse()) {
                switch((int)response.StatusCode){
                    case 301:case 302:case 303:case 307:case 308:
                        uri=new Uri(uri,response.Headers["Location"]);
                        continue;
                    case 200:break;
                    default:throw new InvalidDataException();
                }
                if(response.ContentLength>limit)throw new InvalidDataException();
                using(var stream=response.GetResponseStream()){
                    byte[] buf=new byte[65536];int n;
                    while((n=stream.Read(buf,0,buf.Length))>0) {
                        if((limit-=n)<0)throw new InvalidDataException();
                        dest.Write(buf,0,n);
                    }
                }
                return;
            }
        }
        throw new InvalidDataException();
    }
    static string Read(string path){
        if(new FileInfo(path).Length>ManifestLimit)throw new InvalidDataException();
        return File.ReadAllText(path,new UTF8Encoding(false,true));
    }
    static string Hash(Stream file){
        if(file.Length<=0 || file.Length>PackageLimit)throw new InvalidDataException();
        using(var sha=SHA256.Create())return BitConverter.ToString(sha.ComputeHash(file)).Replace("-","");
    }
    static string Hash(string path){
        using(var file=File.OpenRead(path))return Hash(file);
    }
    static Updates Signed(string manifest) {
        var map=new JavaScriptSerializer{MaxJsonLength=ManifestLimit,RecursionLimit=3}
            .Deserialize<Dictionary<string,string>>(manifest);
        if(map==null||map.Count!=4||map["product"]!=Product)throw new InvalidDataException();
        var v=Version.Parse(map["version"]);
        if(v.Revision>=0||v.Build<0||v.ToString(3)!=map["version"]||
           v.Major>255||v.Minor>255||v.Build>65535)throw new InvalidDataException();
        string hash=map["sha256"];
        if(!Regex.IsMatch(hash,@"\A[0-9A-F]{64}\z"))throw new InvalidDataException();
        byte[] data=Encoding.ASCII.GetBytes(Product+"\n"+v+"\n"+hash);
        using(var rsa=new RSACryptoServiceProvider())
        using(var pub=new StreamReader(Assembly.GetExecutingAssembly().GetManifestResourceStream("updates.pub"))){
            rsa.PersistKeyInCsp=false;
            rsa.FromXmlString(pub.ReadToEnd());
            if(!rsa.PublicOnly||rsa.KeySize<2048||!rsa.VerifyData(data,"SHA256",Convert.FromBase64String(map["signature"])))
                throw new InvalidDataException();
        }
        return new Updates{version=v,digest=hash};
    }
    void CheckReceipt(){
        if(!File.Exists(receipt))return;
        var accepted=Signed(Read(receipt));
        if(version<accepted.version || (version==accepted.version && digest!=accepted.digest))
            throw new InvalidDataException("Обновление WinDive устарело или было заменено.");
    }
    static void Promote(string tmp,string file){
        if(File.Exists(file))File.Replace(tmp,file,null);else File.Move(tmp,file);
    }
    static Updates Verify(string manifest,string folder,Uri root) {
        var update=Signed(manifest);
        if(update.version<=Version.Parse(VersionText))
            return new Updates{Message="Установлена версия WinDive "+VersionText+". Более нового пакета нет."};
        update.receipt=Path.Combine(folder,"WinDive-accepted.json");
        update.CheckReceipt();
        string name="WinDive-"+update.version+"-x64.msi";
        string file=Path.Combine(folder,name);
        if(root!=null && (!File.Exists(file)||Hash(file)!=update.digest)){
            string tmp=file+"."+Guid.NewGuid().ToString("N");
            try{
                using(var s=new FileStream(tmp,FileMode.CreateNew,FileAccess.Write))Fetch(new Uri(root,name),s,PackageLimit);
                if(Hash(tmp)!=update.digest)throw new InvalidDataException();
                Promote(tmp,file);
            }finally{if(File.Exists(tmp))File.Delete(tmp);}
        }
        if(Hash(file)!=update.digest)throw new InvalidDataException();
        // Record only complete packages. Recheck after download to handle a
        // second instance finishing a newer update while this one was busy.
        using(File.Open(update.receipt+".lock",FileMode.OpenOrCreate,FileAccess.Write,FileShare.None)){
            update.CheckReceipt();
            string tmp=update.receipt+"."+Guid.NewGuid().ToString("N");
            try{
                File.WriteAllText(tmp,manifest);
                Promote(tmp,update.receipt);
            }finally{if(File.Exists(tmp))File.Delete(tmp);}
        }
        update.Installer=file;
        update.Message="WinDive "+update.version+" готов к установке.";
        return update;
    }
    // Used by the offline release verifier. Neither downloads nor stages a package.
    internal static void ValidateRelease(string folder,Version expected){
        var package=Signed(Read(Path.Combine(folder,FeedName)));
        if(package.version!=expected ||
           Hash(Path.Combine(folder,"WinDive-"+expected+"-x64.msi"))!=package.digest)
            throw new InvalidDataException();
    }
    internal static Updates Find(string home) {
        string folder=Directory.CreateDirectory(Path.Combine(home,"Updates")).FullName;
        string manifest=Path.Combine(folder,FeedName);
        Updates local=null;
        if(File.Exists(manifest)){
            local=Verify(Read(manifest),folder,null);
            if(local.Installer!=null)return local;
        }
        Uri root=Source(home);
        if(root==null)return local??new Updates{Message="Канал обновлений WinDive не настроен. Доступна установка из подписанного локального пакета."};
        using(var mem=new MemoryStream()){
            Fetch(new Uri(root,FeedName),mem,ManifestLimit);
            return Verify(new UTF8Encoding(false,true).GetString(mem.ToArray()).TrimStart('\uFEFF'),folder,root);
        }
    }
    internal void Install(){
        using(var file=File.OpenRead(Installer)){
            CheckReceipt();
            if(version<=Version.Parse(VersionText) || Hash(file)!=digest)throw new InvalidDataException();
            Process.Start(new ProcessStartInfo(Path.Combine(Environment.SystemDirectory,"msiexec.exe"),
                "/i \""+Installer+"\" /passive /norestart MSIRESTARTMANAGERCONTROL=Disable"){UseShellExecute=true,Verb="runas"});
        }
    }
}
