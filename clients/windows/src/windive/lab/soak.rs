//! Per-process counters only. No thread names, addresses, payloads or paths.
use std::mem::{size_of, size_of_val};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS},
};

#[repr(C)]
#[derive(Default)]
struct Memory {
    size: u32,
    faults: u32,
    peak: usize,
    working_set: usize,
    remaining: [usize; 6],
    // PROCESS_MEMORY_COUNTERS_EX::PrivateUsage, not resident working set.
    private_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(process: HANDLE, out: *mut Memory, bytes: u32) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Thread32First(snapshot: HANDLE, entry: *mut u32) -> i32;
    fn Thread32Next(snapshot: HANDLE, entry: *mut u32) -> i32;
}
#[link(name = "iphlpapi")]
unsafe extern "system" {
    fn GetExtendedTcpTable(
        buf: *mut u32, bytes: *mut u32, sort: i32, family: u32, class: u32, reserved: u32,
    ) -> u32;
}

fn thread_count(pid: u32) -> i64 {
    // THREADENTRY32 has seven DWORD-sized fields. Read only th32OwnerProcessID.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(4, 0); // TH32CS_SNAPTHREAD
        if snapshot.is_invalid() { return -1; }
        let mut entry = [0u32; 7];
        entry[0] = size_of_val(&entry) as u32;
        let mut more = Thread32First(snapshot, entry.as_mut_ptr());
        let mut count = if more == 0 { -1 } else { 0 };
        while more != 0 {
            if entry[0] >= 16 && entry[3] == pid { count += 1; }
            entry[0] = size_of_val(&entry) as u32;
            more = Thread32Next(snapshot, entry.as_mut_ptr());
        }
        let _ = CloseHandle(snapshot);
        count
    }
}

fn owned(table: &[u32], stride: usize, pid: u32) -> Option<usize> {
    let (&count, data) = table.split_first()?;
    let rows = data.get(..(count as usize).checked_mul(stride)?)?;
    Some(rows.chunks_exact(stride).filter(|row| row.last() == Some(&pid)).count())
}

fn tcp(family: u32, stride: usize, pid: u32) -> Option<usize> {
    // TCP_TABLE_OWNER_PID_ALL for AF_INET / AF_INET6. The final DWORD
    // of MIB_TCP[6]ROW_OWNER_PID is the PID in both layouts.
    let mut table = vec![0u32; 1024];
    for _ in 0..3 {
        let mut bytes = size_of_val(table.as_slice()) as u32;
        let status = unsafe { GetExtendedTcpTable(table.as_mut_ptr(), &mut bytes, 0, family, 5, 0) };
        match status {
            0 => return owned(table.get(..bytes as usize / 4)?, stride, pid),
            122 if bytes <= 16 * 1024 * 1024 => table.resize(bytes.div_ceil(4) as usize, 0),
            _ => return None,
        }
    }
    None
}

pub(super) fn sample(i: usize) {
    let pid = std::process::id();
    let threads = thread_count(pid);
    let sockets = tcp(2, 6, pid).zip(tcp(23, 14, pid)).map_or(-1, |(v4, v6)| (v4 + v6) as i64);
    let (ram_kb, private_kb, gdi, user) = unsafe {
        let handle = GetCurrentProcess();
        let mut m = Memory::default();
        let bytes = size_of::<Memory>() as u32;
        m.size = bytes;
        let kb = if K32GetProcessMemoryInfo(handle, &mut m, bytes) != 0 {
            (m.working_set / 1024) as i64
        } else { -1 };
        let private = if kb < 0 { -1 } else { (m.private_usage / 1024) as i64 };
        (kb, private, GetGuiResources(handle, GR_GDIOBJECTS), GetGuiResources(handle, GR_USEROBJECTS))
    };
    println!("soak turn={i} ram_kb={ram_kb} threads={threads} gdi={gdi} user={user} sockets={sockets} private_kb={private_kb}");
}

#[test]
fn owner_counts_only_complete_rows_of_our_process() {
    for stride in [6, 14] {
        let mut data = vec![0; 1 + stride * 3];
        data[0] = 3;
        data[stride] = 37;
        data[stride * 2] = 58;
        data[stride * 3] = 37;
        assert_eq!(owned(&data, stride, 37), Some(2));
        data.pop();
        assert_eq!(owned(&data, stride, 37), None);
    }
}
