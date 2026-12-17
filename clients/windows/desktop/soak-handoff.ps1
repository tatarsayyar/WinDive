# Windows PowerShell or pwsh. No microphone, window, key, or network access.
# Run from any directory: .\soak-handoff.ps1 -Seconds 300
param([ValidateRange(1,86400)][int]$Seconds=300)
$ErrorActionPreference='Stop'
$source=Join-Path $PSScriptRoot 'TypeHandoff.cs'
$csc=Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$base=[IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$name='windive-soak-'+[guid]::NewGuid().ToString('N')
$dir=(New-Item -ItemType Directory -Path (Join-Path $base $name)).FullName
$test=Join-Path $dir 'Test.cs'
$exe=Join-Path $dir 'Test.exe'
try {
    @'
using System;
using System.Diagnostics;
using System.Threading;
using System.Threading.Tasks;
class Soak {
    const int A=2000000001, B=2000000002, Own=2000000003;
    static Stopwatch clock=Stopwatch.StartNew();
    static long cycles, starts, stops, resumes, probes, peakTicks;
    static readonly long[] times=new long[1001];
    static int peakHandles;
    static void Check(bool ok,string why){if(!ok)throw new Exception(why);}
    static bool? Active(int pid){return TypeHandoff.OtherCapture(1,pid,1,id=>1);}
    static async Task Cycle(int scenario){
        int stage=0, opened=0, cancelled=0, paused=0, returned=0;
        long lastBusy=0;
        var exit=new TaskCompletionSource<int>();
        using(var token=new CancellationTokenSource())
        using(TypeHandoff.OwnWorker(Own)){
            Func<bool?> read=()=>{
                probes++;
                if(stage==0 || stage==5)return Active(Own);
                lastBusy=clock.ElapsedMilliseconds;
                if(stage==1)return Active(A);
                if(stage==2)return TypeHandoff.AnyRecording(new[]{Own,A,B},Active);
                if(stage==3)return Active(B);
                if(stage==4){stage=5;return null;} // an uncertain read must delay restart
                throw new Exception("unknown stage");
            };
            var h=new TypeHandoff(read,()=>clock.ElapsedMilliseconds);
            var task=h.Run(ct=>{
                starts++;
                if(++opened==1){
                    ct.Register(()=>{cancelled++;stops++;});
                    return exit.Task;
                }
                Check(opened==2 && exit.Task.IsCompleted && stage==5,"overlap or stale owner");
                long delay=clock.ElapsedMilliseconds-lastBusy;
                Check(delay>=180,"resumed before grace period");
                times[Math.Min(delay,1000)]++;resumes++;
                return Task.FromResult(42);
            },waiting=>{if(waiting)paused++;else returned++;},token.Token);
            Check(opened==1 && !h.Paused,"self-interruption");
            if(scenario==0){
                token.Cancel(); // stop while listening
            }else{
                stage=1;
                long t=Stopwatch.GetTimestamp();
                h.Poll();
                peakTicks=Math.Max(peakTicks,Stopwatch.GetTimestamp()-t);
                Check(h.Releasing && cancelled==1,"missed cancellation");
                stage=2;h.Poll();
                stage=3;h.Poll();
                Check(opened==1 && h.Releasing,"second client raced release");
                if(scenario==1)token.Cancel();  // stop during release
                if(scenario==3)stage=4;
            }
            exit.SetResult(2);
            if(scenario==2)token.Cancel(); // stop while a second app still owns capture
            int code=await task;
            Check(cancelled==1 && !h.Paused && !h.Releasing,"invalid final state");
            if(scenario==3)Check(code==42 && paused==1 && returned==1 && opened==2,"bad resume");
            else Check(code==2 && returned==0 && opened==1,"restart on stop");
        }
    }
    static void Sample(string label){
        GC.Collect();GC.WaitForPendingFinalizers();GC.Collect();
        using(var p=Process.GetCurrentProcess()){
            peakHandles=Math.Max(peakHandles,p.HandleCount);
            Console.WriteLine("{0} elapsed_ms={1} cycles={2} handles={3} managed_bytes={4} private_bytes={5} cpu_ms={6}",
                label,clock.ElapsedMilliseconds,cycles,p.HandleCount,GC.GetTotalMemory(false),
                p.PrivateMemorySize64,(long)p.TotalProcessorTime.TotalMilliseconds);
        }
    }
    static int Percent(int n){
        long seen=0;
        for(int i=0;i<times.Length;i++){seen+=times[i];if(seen*100>=n*resumes)return i;}
        return 1000;
    }
    static async Task Run(int seconds){
        for(int i=0;i<12;i++)await Cycle(i%4);
        Array.Clear(times,0,times.Length);
        starts=stops=resumes=probes=peakTicks=0;
        clock.Restart();
        Sample("start");
        long next=30000;
        do {
            for(int i=0;i<4;i++){await Cycle(i);cycles++;}
            if(clock.ElapsedMilliseconds>=next){Sample("sample");next+=30000;}
        }while(clock.ElapsedMilliseconds<seconds*1000L);
        Sample("finish");
        Check(starts==cycles+resumes && cycles==stops && resumes*4==cycles,"counter mismatch");
        Console.WriteLine("starts={0} cancellations={1} resumes={2} probes={3} max_cancel_us={4} sampled_peak_handles={5}",
            starts,stops,resumes,probes,peakTicks*1000000/Stopwatch.Frequency,peakHandles);
        Console.WriteLine("simulated_resume_ms p50={0} p95={1} p99={2} errors=0 (1000 denotes >=1000)",
            Percent(50),Percent(95),Percent(99));
    }
    static int Main(string[] args){
        try{Run(int.Parse(args[0])).GetAwaiter().GetResult();return 0;}
        catch(Exception e){Console.Error.WriteLine("Cycle "+cycles+" failed: "+e);return 1;}
    }
}
'@ | Set-Content -LiteralPath $test -Encoding UTF8
    & $csc /nologo /optimize+ "/out:$exe" $source $test
    if($LASTEXITCODE){throw 'Handoff stress test compilation failed'}
    & $exe $Seconds
    if($LASTEXITCODE){throw 'Handoff stress test failed'}
} finally {
    if([IO.Path]::GetFullPath($dir) -eq [IO.Path]::GetFullPath((Join-Path $base $name))){
        foreach($file in $test,$exe){
            if(Test-Path -LiteralPath $file){Remove-Item -LiteralPath $file}
        }
        [IO.Directory]::Delete($dir,$false)
    }
}
