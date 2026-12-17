using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32;

// All calls except the worker itself run on the WPF dispatcher. Each lease
// owns one worker. A new worker cannot start until the old process has exited.
internal sealed class TypeHandoff {
    const string Usage=@"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged";
    readonly Func<bool?> recording;
    readonly Func<long> now;
    readonly int grace;
    CancellationTokenSource lease;
    long lastBusy;
    internal bool Paused {get;private set;}
    // Cancellation only requests shutdown. The worker releases its device
    // asynchronously and Run clears the lease once that worker has exited.
    internal bool Releasing {get{return Paused && lease!=null;}}
    internal TypeHandoff(Func<bool?> recording,Func<long> now,int grace=180){
        this.recording=recording;this.now=now;this.grace=grace;
    }

    static int workerId;
    static readonly int guiId=SelfId();
    static int SelfId(){using(var p=Process.GetCurrentProcess())return p.Id;}

    // Register the exact child before it receives the Live job. Other Python
    // programs, even another WinDive instance, must not be mistaken for it.
    internal static IDisposable OwnWorker(int pid){return new Worker(pid);}
    sealed class Worker:IDisposable {
        readonly int id;
        internal Worker(int pid){
            if(pid<=0)throw new ArgumentOutOfRangeException("pid");
            id=pid;Interlocked.Exchange(ref workerId,id);
        }
        public void Dispose(){Interlocked.CompareExchange(ref workerId,0,id);}
    }

    internal static bool? Recording(){
        // Core Audio covers both desktop and packaged clients. Windows does
        // not expose their intent: a call or recorder also takes priority.
        bool ambiguous;
        var active=CaptureSessions(out ambiguous);
        if(active.HasValue)return active;
        var fallback=ClientRecording(null);
        // An ambiguous active capture (e.g. shared between processes)
        // cannot be cleared by an empty Win32-only history.
        if(ambiguous && fallback!=true)return null;
        return fallback;
    }

    [DllImport("kernel32.dll")]
    static extern bool ProcessIdToSessionId(int pid,out int session);
    internal static bool? OtherCapture(int state,int pid,int session,Func<int,int?> lookup){
        if(state!=1 || pid==guiId || pid>0 && pid==Volatile.Read(ref workerId))return false;
        if(pid<=0)return null;
        var owner=lookup(pid);
        if(!owner.HasValue)return null;
        return owner.Value==session;
    }

    // Read session metadata only. No IAudioClient, audio stream or device
    // settings. Re-enumerate after every change of RDP capture endpoint.
    internal static bool? CaptureSessions(out bool ambiguous){
        ambiguous=false;
        int session;
        if(!ProcessIdToSessionId(guiId,out session))return null;
        DeviceEnumerator devices=null;
        DeviceCollection inputs=null;
        try{
            devices=(DeviceEnumerator)new MMDevices();
            devices.EnumAudioEndpoints(1,1,out inputs); // eCapture, DEVICE_STATE_ACTIVE
            int count;inputs.GetCount(out count);
            if(count==0)return null;
            var unclear=false;
            var found=AnyRecording(Indices(count),i=>{
                Device device=null;
                object manager=null;
                Sessions sessions=null;
                try{
                    inputs.Item(i,out device);
                    Guid iid=typeof(SessionManager).GUID;
                    device.Activate(ref iid,23,IntPtr.Zero,out manager);
                    ((SessionManager)manager).GetSessionEnumerator(out sessions);
                    int n;sessions.GetCount(out n);
                    return AnyRecording(Indices(n),j=>{
                        object raw=null;
                        try{
                            sessions.GetSession(j,out raw);
                            var ctrl=(SessionControl)raw;
                            int state,pid;ctrl.GetState(out state);
                            if(state!=1)return false;
                            var owner=ctrl.GetProcessId(out pid)==0
                                ?OtherCapture(state,pid,session,OwnerSession):null;
                            if(!owner.HasValue)unclear=true;
                            return owner;
                        }finally{Release(raw);}
                    });
                }finally{Release(sessions);Release(manager);Release(device);}
            });
            ambiguous=unclear;
            return found;
        }catch(Exception){return null;}
        finally{Release(inputs);Release(devices);}
    }
    static int? OwnerSession(int pid){
        int id;return ProcessIdToSessionId(pid,out id)?(int?)id:null;
    }
    static IEnumerable<int> Indices(int count){for(int i=0;i<count;i++)yield return i;}
    static void Release(object value){if(value!=null)Marshal.ReleaseComObject(value);}

    // IUnknown vtable slots from mmdeviceapi.h and audiopolicy.h. Methods
    // without parameters below are unused slots before the queried methods.
    [ComImport,Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
    class MMDevices {}
    [ComImport,Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface DeviceEnumerator {
        void EnumAudioEndpoints(int flow,int mask,out DeviceCollection devices);
    }
    [ComImport,Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface DeviceCollection {
        void GetCount(out int count);
        void Item(int index,out Device device);
    }
    [ComImport,Guid("D666063F-1587-4E43-81F1-B948E807363F"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Device {
        void Activate(ref Guid iid,int context,IntPtr args,[MarshalAs(UnmanagedType.IUnknown)]out object obj);
    }
    [ComImport,Guid("77AA99A0-1BD6-484F-8BC7-2C654C9A9B6F"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface SessionManager {
        void GetAudioSessionControl();void GetSimpleAudioVolume();
        void GetSessionEnumerator(out Sessions sessions);
    }
    [ComImport,Guid("E2F5BB11-0570-40CA-ACDD-3AA01277DEE8"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Sessions {
        void GetCount(out int count);
        void GetSession(int index,[MarshalAs(UnmanagedType.IUnknown)]out object session);
    }
    [ComImport,Guid("BFB7FF88-7239-4FC9-8FA2-07C950BE9C6D"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface SessionControl {
        void GetState(out int state);
        void GetDisplayName();void SetDisplayName();void GetIconPath();void SetIconPath();
        void GetGroupingParam();void SetGroupingParam();void RegisterAudioSessionNotification();
        void UnregisterAudioSessionNotification();void GetSessionIdentifier();void GetSessionInstanceIdentifier();
        [PreserveSig]int GetProcessId(out int pid);
    }

    // A helper process may disappear between enumeration and StartTime.
    // Keep checking other processes and registry entries for a definite owner.
    internal static bool? AnyRecording<T>(IEnumerable<T> items,Func<T,bool?> probe){
        bool? result=false;
        foreach(var item in items){
            bool? active;
            try{active=probe(item);}
            catch(Exception){active=null;}
            if(active==true)return true;
            if(active==null)result=null;
        }
        return result;
    }

    internal static bool? ClientRecording(string application){
        // Older audio drivers may not expose per-process sessions. The
        // fallback also rejects old consent entries from other executables.
        try{
            using(var root=Registry.CurrentUser.OpenSubKey(Usage)){
                if(root==null)return null;
                return AnyRecording(root.GetSubKeyNames(),path=>{
                    if(!path.EndsWith(".exe",StringComparison.OrdinalIgnoreCase))return false;
                    var name=Path.GetFileNameWithoutExtension(path.Replace('#','\\'));
                    if(String.IsNullOrEmpty(name) || (application!=null && !String.Equals(name,application,StringComparison.OrdinalIgnoreCase)))return false;
                    using(var key=root.OpenSubKey(path)){
                        if(key==null)return false;
                        long start=Convert.ToInt64(key.GetValue("LastUsedTimeStart",0L));
                        if(start<=0||Convert.ToInt64(key.GetValue("LastUsedTimeStop",0L))>=start)return false;
                        int session;
                        using(var me=Process.GetCurrentProcess())session=me.SessionId;
                        var instances=Process.GetProcessesByName(name);
                        try{
                            return AnyRecording(instances,p=>{
                                var owner=OtherCapture(1,p.Id,session,OwnerSession);
                                if(owner!=true)return owner;
                                return MatchesUsage(path,start,p.MainModule.FileName,p.StartTime.ToFileTime());
                            });
                        }finally{foreach(var proc in instances)proc.Dispose();}
                    }
                });
            }
        }catch(Exception){return null;}
    }

    internal static bool MatchesUsage(string path,long start,string file,long created){
        return created<=start && String.Equals(path,file.Replace('\\','#'),StringComparison.OrdinalIgnoreCase);
    }

    internal void Poll(){
        if(Paused){
            if(recording()!=false)lastBusy=now();
            return;
        }
        if(lease==null || lease.IsCancellationRequested)return;
        if(recording()!=true)return;
        Paused=true;
        lastBusy=now();
        lease.Cancel();
    }

    internal async Task<int> Run(Func<CancellationToken,Task<int>> worker,
                                 Action<bool> status,CancellationToken stop){
        if(lease!=null||Paused)throw new InvalidOperationException("Live already running");
        try{
            while(!stop.IsCancellationRequested){
                using(var token=CancellationTokenSource.CreateLinkedTokenSource(stop)){
                    lease=token;
                    try{
                        Poll();
                        if(!Paused && !stop.IsCancellationRequested){
                            int code=await worker(token.Token);
                            if(!Paused)return code;
                        }
                    }catch(OperationCanceledException){
                        if(!token.IsCancellationRequested)throw;
                        if(!Paused)return 2;
                    }finally{lease=null;}
                }
                if(stop.IsCancellationRequested)return 2;
                status(true);
                // Dictation apps can briefly release the device before inserting text.
                // Never restart on missing or ambiguous ownership information.
                while(!stop.IsCancellationRequested){
                    if(recording()!=false)lastBusy=now();
                    else if(now()-lastBusy>=grace)break;
                    await Task.Delay(40,stop);
                }
                if(stop.IsCancellationRequested)return 2;
                Paused=false;
                status(false);
            }
        }catch(OperationCanceledException){if(!stop.IsCancellationRequested)throw;return 2;}
        finally{Paused=false;}
        return 2;
    }
}
