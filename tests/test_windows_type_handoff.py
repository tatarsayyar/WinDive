"""Run the actual desktop handoff coordinator without opening a microphone."""
import os
from pathlib import Path
import subprocess

import pytest


@pytest.mark.skipif(os.name != 'nt', reason='Windows desktop runtime')
def test_live_yields_to_type_and_respects_stop(tmp_path):
    csc = Path(os.environ["WINDIR"]) / "Microsoft.NET/Framework64/v4.0.30319/csc.exe"
    handoff = Path(__file__).resolve().parents[1] / "clients/windows/desktop/TypeHandoff.cs"
    test = tmp_path / "Test.cs"
    binary = tmp_path / "handoff-test.exe"
    test.write_text(r"""
using System;
using System.Threading;
using System.Threading.Tasks;

class Test {
    static void Check(bool pass){if(!pass)throw new Exception("handoff invariant");}
    static int? Owner(int pid){return pid==30?(int?)null:pid==40?2:1;}
    static bool? Capture(int pid){return TypeHandoff.OtherCapture(1,pid,1,Owner);}
    static void Ownership(){
        // An active foreign client wins regardless of its name or packaging.
        // Idle or expired audio sessions, unrelated logins and this GUI do not.
        Check(TypeHandoff.OtherCapture(0,11,1,Owner)==false);
        Check(TypeHandoff.OtherCapture(2,11,1,Owner)==false);
        Check(Capture(0)==null && Capture(30)==null && Capture(40)==false);
        using(var p=System.Diagnostics.Process.GetCurrentProcess())Check(Capture(p.Id)==false);
        Check(Capture(11)==true);
        var old=TypeHandoff.OwnWorker(11);
        Check(Capture(11)==false && Capture(12)==true);
        using(TypeHandoff.OwnWorker(12)){
            old.Dispose(); // cleanup of an old child cannot unmark the next one
            Check(Capture(12)==false && Capture(11)==true);
            Check(TypeHandoff.AnyRecording(new[]{12,30,40,15},Capture)==true);
        }
        Check(Capture(12)==true);
        // A stale Win32 access record doesn't identify a relaunch, or a second
        // executable of the same name in another directory.
        var entry=@"C:#Program Files#Type#Type.exe";
        Check(TypeHandoff.MatchesUsage(entry,500,@"c:\program files\Type\Type.exe",480));
        Check(!TypeHandoff.MatchesUsage(entry,500,@"C:\Program Files\Type\Type.exe",501));
        Check(!TypeHandoff.MatchesUsage(entry,500,@"C:\Other\Type.exe",400));
    }
    static bool? Probe(int process){
        if(process==-1)throw new InvalidOperationException("process has exited");
        if(process==-2)return null;
        return process==1;
    }
    static async Task Run(){
        Ownership();
        // A disappearing helper must not hide a recording sibling. Uncertain
        // ownership alone must not authorize resuming a paused Live session.
        Check(TypeHandoff.AnyRecording(new[]{-1,0,1},Probe)==true);
        Check(TypeHandoff.AnyRecording(new[]{-2,1},Probe)==true);
        Check(TypeHandoff.AnyRecording(new[]{-1,0},Probe)==null);
        Check(TypeHandoff.AnyRecording(new[]{-2,0},Probe)==null);
        Check(TypeHandoff.AnyRecording(new[]{0},Probe)==false);
        bool? busy=false;
        long clock=0;
        int launches=0, yielded=0, resumed=0;
        var h=new TypeHandoff(()=>busy,()=>clock,500);
        var stop=new CancellationTokenSource();
        var exit=new TaskCompletionSource<int>();
        var released=false;
        var run=h.Run(ct=>{
            launches++;
            if(launches==1){
                ct.Register(()=>released=true);
                return exit.Task;
            }
            return Task.FromResult(42);
        },paused=>{
            Check(!h.Releasing && exit.Task.IsCompleted);
            if(paused)yielded++;else resumed++;
        },stop.Token);
        Check(launches==1 && !released && !h.Releasing);
        busy=true;h.Poll();h.Poll();
        Check(released && h.Paused && h.Releasing && yielded==0 && launches==1);
        busy=false;clock=800;
        Check(launches==1); // the first worker hasn't exited yet
        busy=null;exit.SetResult(2);
        await Task.Delay(160);
        Check(launches==1 && h.Paused && !h.Releasing && yielded==1);
        busy=true;clock=1000;h.Poll();
        busy=false;clock=1450;
        await Task.Delay(160);
        Check(launches==1);
        clock=1600;
        Check(await run==42 && launches==2 && yielded==1 && resumed==1 && !h.Paused);
        busy=true;
        var next=h.Run(ct=>{launches++;return Task.FromResult(0);},p=>{},stop.Token);
        Check(launches==2 && h.Paused && !h.Releasing);
        stop.Cancel();busy=false;clock=9999;
        Check(await next==2 && !h.Paused && launches==2);
        Check(await h.Run(ct=>Task.FromResult(0),p=>{},stop.Token)==2);

        // The second caller starts before the first has finished. Re-open
        // only when both have stopped and the grace period has elapsed.
        var owners=new[]{11,12};
        var shared=new TypeHandoff(()=>TypeHandoff.AnyRecording(owners,Capture),()=>clock);
        clock=0;
        int starts=0;
        var job=shared.Run(ct=>{starts++;return Task.FromResult(12);},p=>{},CancellationToken.None);
        Check(shared.Paused && starts==0);
        owners=new[]{12};clock=200;shared.Poll();
        await Task.Delay(100);
        Check(starts==0 && shared.Paused);
        owners=new[]{30};clock=400;shared.Poll();
        await Task.Delay(100);
        Check(starts==0);
        owners=new int[0];clock=579;
        await Task.Delay(100);
        Check(starts==0);
        clock=580;
        Check(await job==12 && starts==1 && !shared.Paused);
    }
    static void Main(){Run().GetAwaiter().GetResult();}
}
""", encoding="utf8")
    subprocess.run([csc, "/nologo", "/out:" + str(binary), handoff, test], check=True, timeout=20)
    subprocess.run([binary], check=True, timeout=10)
