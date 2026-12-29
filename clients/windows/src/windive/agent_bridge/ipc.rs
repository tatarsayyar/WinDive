//! One local session, one serialized receiver. Never retry a submitted effect.
use super::*;
use std::{
    ffi::c_void,
    fs::File,
    io::{Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
};
type Handle = *mut c_void;
#[repr(C)]
struct Security {
    size: u32,
    descriptor: Handle,
    inherit: i32,
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        open: u32,
        mode: u32,
        count: u32,
        out: u32,
        input: u32,
        timeout: u32,
        sa: *const Security,
    ) -> Handle;
    fn ConnectNamedPipe(h: Handle, o: Handle) -> i32;
    fn DisconnectNamedPipe(h: Handle) -> i32;
    fn GetNamedPipeClientProcessId(h: Handle, id: *mut u32) -> i32;
    fn GetNamedPipeServerProcessId(h: Handle, id: *mut u32) -> i32;
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn LocalFree(h: Handle) -> Handle;
}
#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16,
        rev: u32,
        sd: *mut Handle,
        len: *mut u32,
    ) -> i32;
}
fn name() -> String {
    let mut session = 0;
    unsafe {
        ProcessIdToSessionId(std::process::id(), &mut session);
    }
    format!(r"\\.\pipe\WinDive-Bridge-{session}")
}
fn peer(file: &File, server: bool) -> bool {
    let mut pid = 0;
    let h = file.as_raw_handle();
    let ok = unsafe {
        if server {
            GetNamedPipeClientProcessId(h, &mut pid)
        } else {
            GetNamedPipeServerProcessId(h, &mut pid)
        }
    };
    ok != 0
        && pid != 0
        && crate::platform::win::probe::image_path(pid)
            .is_some_and(|s| std::env::current_exe().is_ok_and(|path| path.to_string_lossy().eq_ignore_ascii_case(&s)))
}
fn pipe(first: bool) -> Option<File> {
    let name: Vec<_> = name().encode_utf16().chain([0]).collect();
    let mut sa = Security {
        size: size_of::<Security>() as u32,
        descriptor: std::ptr::null_mut(),
        inherit: 0,
    };
    unsafe {
        // Protected owner-only DACL. Reject remote clients; FILE_FLAG_FIRST_PIPE_INSTANCE
        // guards the first server instance while nMaxInstances=8 prevents head-of-line
        // blocking when windive_wait_change holds a connection open.
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows::core::w!("D:P(A;;GA;;;OW)").0,
            1,
            &mut sa.descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return None;
        }
        let open_mode = if first { 3 | 0x80000 } else { 3 };
        let h = CreateNamedPipeW(name.as_ptr(), open_mode, 8, 8, 65536, 65536, 1000, &sa);
        LocalFree(sa.descriptor);
        if h as isize == -1 {
            None
        } else {
            Some(File::from_raw_handle(h))
        }
    }
}
fn send(f: &mut File, v: &Value) -> Option<()> {
    let b = serde_json::to_vec(v).ok()?;
    f.write_all(&(b.len() as u32).to_le_bytes()).ok()?;
    f.write_all(&b).ok()
}
fn recv(f: &mut File, max: usize) -> Option<Value> {
    let mut n = [0; 4];
    f.read_exact(&mut n).ok()?;
    let len = u32::from_le_bytes(n) as usize;
    if len > max {
        return None;
    }
    let mut b = vec![0; len];
    f.read_exact(&mut b).ok()?;
    serde_json::from_slice(&b).ok()
}
pub(crate) fn listen() {
    let _ = std::thread::Builder::new().name("WinDive bridge".into()).spawn(|| {
        let Some(mut f) = pipe(true) else { return };
        loop {
            let h = f.as_raw_handle();
            if unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) } == 0
                && std::io::Error::last_os_error().raw_os_error() != Some(535)
            {
                break;
            }
            let client = f;
            let _ = std::thread::Builder::new().name("WinDive bridge req".into()).spawn(move || {
                let mut client = client;
                let Ok(_apt) = crate::Apartment::new() else { return };
                if peer(&client, true)
                    && let Some(q) = recv(&mut client, LIMIT)
                {
                    let r = invoke(&q, true);
                    if send(&mut client, &r).is_some() {
                        let _ = client.read_exact(&mut [0]);
                    }
                }
                unsafe { DisconnectNamedPipe(client.as_raw_handle()); }
            });
            loop {
                if let Some(next) = pipe(false) {
                    f = next;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    });
}
pub(super) fn forward(q: &Value) -> Value {
    // SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, never allow impersonation.
    // Wait briefly if the single-instance pipe is still disconnecting from the
    // previous client; nothing has been submitted yet so retrying open is safe.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2000);
    let opened = loop {
        match File::options()
            .read(true)
            .write(true)
            .custom_flags(0x110000)
            .open(name())
        {
            Err(e) if e.raw_os_error() == Some(231) && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            other => break other,
        }
    };
    match opened {
        Ok(mut f) if peer(&f, false) => {
            if send(&mut f, q).is_some()
                && let Some(r) = recv(&mut f, 24 << 20)
            {
                let _ = f.write_all(&[1]);
                return r;
            }
            failure("Result unknown. Observe before any further action.")
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => invoke(q, false),
        _ => failure("Bridge busy or different WinDive binary"),
    }
}
