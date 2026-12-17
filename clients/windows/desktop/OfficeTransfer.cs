using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Net;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

// A narrow Drive action. The model supplies tabular data only, never code,
// a file path, a formula, an existing document, or a COM member to invoke.
internal static class OfficeTransfer {
    // Office rejects incoming COM calls while a modal dialog is open.
    // Only retry a call the server explicitly rejected before execution.
    [ComImport, Guid("00000016-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMessageFilter {
        [PreserveSig] int HandleInComingCall(int type, IntPtr caller, int ticks, IntPtr info);
        [PreserveSig] int RetryRejectedCall(IntPtr callee, int ticks, int reason);
        [PreserveSig] int MessagePending(IntPtr callee, int ticks, int type);
    }
    [DllImport("ole32.dll")]
    static extern int CoRegisterMessageFilter(IMessageFilter filter, out IMessageFilter previous);
    sealed class BusyFilter : IMessageFilter {
        internal CancellationToken Stop;
        internal IProgress<string> Progress;
        bool announced;
        public int HandleInComingCall(int type, IntPtr caller, int ticks, IntPtr info){return 0;}
        public int MessagePending(IntPtr callee, int ticks, int type){return 2;}
        public int RetryRejectedCall(IntPtr callee, int ticks, int reason) {
            if(Stop.IsCancellationRequested || (reason!=1 && reason!=2))return -1;
            if(!announced && ticks>=1200) {
                Progress.Report("Office занят. Проверьте диалог Excel или Word.");
                announced=true;
            }
            return 400;
        }
    }
    internal sealed class Plan {
        public string name {get;set;}
        public string[][] rows {get;set;}
    }

    static Plan ParsePlan(string text, string model, string key, CancellationToken stop) {
        var json=new JavaScriptSerializer();
        var schema=new {
            type="object",additionalProperties=false,required=new[]{"name","rows"},
            properties=new {
                name=new {type="string"},
                rows=new {type="array",items=new {type="array",items=new {type="string"}}}
            }
        };
        byte[] data=Encoding.UTF8.GetBytes(json.Serialize(new {
            model=model,store=false,
            instructions="Extract a rectangular table for new Excel and Word documents. First row is headers. Preserve exact supplied values and language. Use plain values, no formulas or markup. No invented facts. Only generate sample data if requested. If impossible return empty rows. Use the requested base filename without extension or path, default Freefall.",
            input=text,text=new {format=new {type="json_schema",name="office_table",strict=true,schema=schema}}
        }));
        var req=(HttpWebRequest)WebRequest.Create("https://api.openai.com/v1/responses");
        req.AllowAutoRedirect=false;req.Method="POST";req.ContentType="application/json";
        req.Headers[HttpRequestHeader.Authorization]="Bearer "+key;
        req.ContentLength=data.Length;
        string content;
        using(stop.Register(req.Abort)){
            using(var s=req.GetRequestStream())s.Write(data,0,data.Length);
            using(var res=req.GetResponse())
            using(var input=new StreamReader(res.GetResponseStream(),Encoding.UTF8))content=input.ReadToEnd();
        }
        var response=json.Deserialize<Dictionary<string,object>>(content);
        if((string)response["status"]=="completed")
            foreach(Dictionary<string,object> item in (System.Collections.IEnumerable)response["output"]){
                if((string)item["type"]!="message")continue;
                foreach(Dictionary<string,object> part in (System.Collections.IEnumerable)item["content"])
                    if((string)part["type"]=="output_text")return json.Deserialize<Plan>((string)part["text"]);
            }
        throw new InvalidDataException("Не удалось разобрать таблицу. Укажите столбцы и строки.");
    }

    internal static string Check(Plan p, string folder) {
        if(p==null || p.rows==null || p.rows.Length<2 || p.rows[0]==null || p.rows[0].Length<1 ||
            p.rows[0].Length>63 || p.rows.Length>32767)
            throw new InvalidDataException("Для таблицы Word нужны заголовок и данные, до 63 столбцов и 32767 строк.");
        foreach(string[] row in p.rows){
            if(row==null || row.Length!=p.rows[0].Length)throw new InvalidDataException("Разное число столбцов.");
            foreach(string value in row)
                if(value==null || value.Length>32767 || Regex.IsMatch(value,@"[\x00-\x1f]") ||
                    Regex.IsMatch(value,@"^\s*[=+@-]") && !Regex.IsMatch(value,@"^-\d+(\.\d+)?$"))
                    throw new InvalidDataException("Нужны простые значения без формул и управляющих символов.");
        }
        if(!Regex.IsMatch(p.name??"", @"\A[\p{L}\p{N}_-][\p{L}\p{N}_ -]{0,79}\z") ||
            Regex.IsMatch(p.name.Trim(),@"^(CON|PRN|AUX|NUL|COM\d|LPT\d)$",RegexOptions.IgnoreCase))
            throw new InvalidDataException("Укажите простое имя файлов без пути и расширения.");
        string stem=Path.Combine(folder,p.name.Trim());
        if(File.Exists(stem+".xlsx") || File.Exists(stem+".docx"))
            throw new InvalidDataException("Файл уже существует. Укажите другое имя для двух файлов.");
        return stem;
    }

    static object CellValue(string value) {
        if(Regex.IsMatch(value,@"^-?(0|[1-9][0-9]*)(\.[0-9]+)?\z") && value.Length<=15)
            return double.Parse(value,CultureInfo.InvariantCulture);
        return value;
    }
    static dynamic NewOffice(string id) {
        return Activator.CreateInstance(Type.GetTypeFromProgID(id,true));
    }
    static void Transfer(Plan plan, IProgress<string> log, CancellationToken stop, bool excelOnly, string source) {
        string stem=Check(plan,Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory));
        int n=plan.rows.Length,m=plan.rows[0].Length;
        var values=new object[n,m];
        for(int r=0;r<n;r++)for(int c=0;c<m;c++)values[r,c]=CellValue(plan.rows[r][c]);
        stop.ThrowIfCancellationRequested();
        log.Report("Открываю новую книгу Excel…");
        dynamic excel=NewOffice("Excel.Application");
        if(!excelOnly)excel.Visible=true;
        try {
        dynamic book=excel.Workbooks.Add(-4167);
        dynamic sheet=book.Worksheets[1];
        dynamic block=sheet.Range[sheet.Cells[1,1],sheet.Cells[n,m]];
        stop.ThrowIfCancellationRequested();
        block.NumberFormat="@";
        block.Value2=values;
        for(int r=0;r<n;r++)for(int c=0;c<m;c++)
            if(values[r,c] is double) {
                dynamic cell=block.Cells[r+1,c+1];
                cell.NumberFormat="General";
                cell.Value2=values[r,c];
            }
        dynamic head=block.Rows[1];
        head.Font.Bold=true;
        head.Font.Color=0xffffff;
        head.Interior.Color=0x794818;
        block.Columns.AutoFit();
        for(int c=1;c<=m;c++){
            dynamic col=block.Columns[c];
            col.ColumnWidth=Math.Max(12.0,Math.Min(55.0,(double)col.ColumnWidth+3.0));
        }
        block.WrapText=true;
        block.Rows.AutoFit();
        if(excelOnly){
            sheet.Name="Данные";
            head.RowHeight=30;
            head.VerticalAlignment=-4108;
            for(int r=2;r<=n;r++){
                dynamic row=block.Rows[r];
                if(r%2==0)row.Interior.Color=0xF5F7E7;
                row.RowHeight=Math.Max(23.0,(double)row.RowHeight);
                row.VerticalAlignment=-4108;
            }
            for(int c=1;c<=m;c++){
                int places=0;
                for(int r=1;r<n;r++){
                    string raw=plan.rows[r][c-1];
                    if(values[r,c-1] is double && raw.Contains("."))places=Math.Max(places,raw.Length-raw.IndexOf('.')-1);
                }
                if(places>0)sheet.Range[sheet.Cells[2,c],sheet.Cells[n,c]].NumberFormat="0."+new string('0',places);
                dynamic col=block.Columns[c];
                col.ColumnWidth=Math.Max(18.0,(double)col.ColumnWidth+3);
            }
            block.AutoFilter();
            excel.ActiveWindow.SplitRow=1;
            excel.ActiveWindow.FreezePanes=true;
            excel.ActiveWindow.DisplayGridlines=false;
            if(!String.IsNullOrEmpty(source)){
                dynamic footer=sheet.Range[sheet.Cells[n+2,1],sheet.Cells[n+2,Math.Max(3,m)]];
                footer.Merge();footer.WrapText=true;footer.RowHeight=42;
                footer.NumberFormat="@";footer.Value2="Источник  ·  "+source;
                footer.Font.Color=0x705B49;footer.Font.Size=10;
            }
        }
        stop.ThrowIfCancellationRequested();
        if(File.Exists(stem+".xlsx"))throw new IOException();
        book.SaveAs(stem+".xlsx",51);
        log.Report("Сохранено "+Path.GetFileName(stem)+".xlsx");
        // Read from the saved Excel range. Populate Word from that readback.
        object[,] saved=(object[,])block.Value2;
        for(int r=0;r<n;r++)for(int c=0;c<m;c++){
            var v=saved[r+1,c+1]??"";
            if(!Object.Equals(v,values[r,c]))throw new InvalidDataException("Excel изменил значение ячейки. Перенос остановлен.");
        }
        if(excelOnly){
            log.Report("Прочитано из книги и сверено ячеек " + (n*m) + ".");
            return;
        }
        stop.ThrowIfCancellationRequested();
        log.Report("Переношу данные из Excel в Word…");
        dynamic word=NewOffice("Word.Application");
        word.Visible=true;
        dynamic doc=word.Documents.Add();
        dynamic table=doc.Tables.Add(doc.Range(0,0),n,m);
        table.Borders.Enable=1;
        table.Rows[1].HeadingFormat=-1;
        table.Rows[1].Range.Bold=-1;
        table.Rows[1].Range.Font.Color=0xffffff;
        table.Rows[1].Shading.BackgroundPatternColor=0x794818;
        for(int r=1;r<=n;r++){
            stop.ThrowIfCancellationRequested();
            for(int c=1;c<=m;c++){
                string s=Convert.ToString(saved[r,c],CultureInfo.InvariantCulture);
                dynamic range=table.Cell(r,c).Range;
                range.Text=s;
                if(((string)table.Cell(r,c).Range.Text).TrimEnd('\r','\a')!=s)
                    throw new InvalidDataException("Значения Excel и Word отличаются. Проверьте документ.");
            }
        }
        table.AutoFitBehavior(2);
        stop.ThrowIfCancellationRequested();
        if(File.Exists(stem+".docx"))throw new IOException();
        doc.SaveAs2(stem+".docx",16);
        if(!File.Exists(stem+".docx") || !File.Exists(stem+".xlsx"))throw new IOException();
        log.Report("Сохранено "+Path.GetFileName(stem)+".docx. Сверено ячеек "+(n*m)+".");
        GC.KeepAlive(book);
        GC.KeepAlive(excel);
        GC.KeepAlive(word);
        } finally {
            if(excelOnly)excel.Visible=true;
        }
    }
    internal static Task<int> Run(string text,string model,string key,IProgress<string> progress,CancellationToken stop,Plan extracted=null,string source=null) {
        var done=new TaskCompletionSource<int>();
        var thread=new Thread(()=>{
            int result=1;
            try {
                if(extracted==null)progress.Report("Разбираю таблицу через OpenAI…");
                var plan=extracted??ParsePlan(text,model,key,stop);
                var filter=new BusyFilter{Stop=stop,Progress=progress};
                IMessageFilter previous,unused;
                Marshal.ThrowExceptionForHR(CoRegisterMessageFilter(filter,out previous));
                try {Transfer(plan,progress,stop,extracted!=null,source);}
                finally {CoRegisterMessageFilter(previous,out unused);GC.KeepAlive(filter);}
                result=0;
            } catch(OperationCanceledException) {
                result=2;
            } catch(WebException ex) {
                using(var res=ex.Response as HttpWebResponse){
                    if(!stop.IsCancellationRequested)progress.Report("OpenAI недоступен. "+(res==null?ex.Status.ToString():"HTTP "+(int)res.StatusCode));
                }
            } catch(InvalidDataException ex) {
                progress.Report(ex.Message);
            } catch(IOException) {
                progress.Report("Проверьте доступ к рабочему столу и имена файлов.");
            } catch(Exception ex) {
                progress.Report("Проверьте Office и открытые диалоги. "+ex.GetType().Name+" 0x"+ex.HResult.ToString("X8"));
            } finally {
                done.TrySetResult(stop.IsCancellationRequested?2:result);
            }
        });
        thread.IsBackground=true;
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        return done.Task;
    }
}
