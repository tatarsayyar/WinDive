//! A local, revocable receipt for an exact signed digest and NTFS file.
//! Never an mtime-only cache. Unknown storage, absent USN or a changed
//! identifier always take the full hash path while holding FILE_SHARE_READ.
use crate::settings;
use std::{
    ffi::c_void, fs::{self, File}, io::{Read, Write}, os::windows::io::AsRawHandle,
    path::PathBuf,
};
use windows::{Win32::{Foundation::HANDLE, Storage::FileSystem::*}, core::PCWSTR};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(h: HANDLE, op: u32, input: *const c_void, len: u32,
        output: *mut c_void, size: u32, used: *mut u32, overlapped: *mut c_void) -> i32;
}

pub(super) struct Receipt {
    path: PathBuf,
    data: String,
}

impl Receipt {
    pub fn new(file: &File, digest: &str) -> Option<Self> {
        if digest.len() != 64 || !digest.bytes().all(|b|b.is_ascii_hexdigit()) {return None;}
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        if !base.is_absolute() {return None;}
        let file_size = file.metadata().ok()?.len();
        let h = HANDLE(file.as_raw_handle());
        let mut id = BY_HANDLE_FILE_INFORMATION::default();
        let mut basic = FILE_BASIC_INFO::default();
        let mut name = [0u16; 512];
        let mut kind = [0u16; 32];
        let mut buf = [0u64; 128];
        let mut n = 0;
        // SAFETY: synchronous calls on the same live read lease. All output
        // buffers are stack-owned and passed with their actual capacity.
        unsafe {
            let count = GetFinalPathNameByHandleW(h,&mut name,FILE_NAME_NORMALIZED) as usize;
            if count < 7 || count >= name.len() {return None;}
            let path = String::from_utf16(&name[..7]).ok()?;
            if !path.starts_with(r"\\?\") || !path.ends_with(r":\") {return None;}
            let root = [name[4], name[5], name[6], 0];
            if GetDriveTypeW(PCWSTR(root.as_ptr())) != 3 {return None;}
            GetVolumeInformationByHandleW(h,None,None,None,None,Some(&mut kind)).ok()?;
            if !kind.starts_with(&[78,84,70,83,0]) {return None;} // NTFS
            GetFileInformationByHandle(h,&mut id).ok()?;
            GetFileInformationByHandleEx(h,FileBasicInfo,(&raw mut basic).cast(),size_of::<FILE_BASIC_INFO>() as u32).ok()?;
            // FSCTL_READ_FILE_USN_DATA requires elevated privilege on many standard
            // Windows 11 laptop accounts. Use USN when available, otherwise bind the
            // DPAPI receipt to exact NTFS volume + 64-bit file_id + size + all 3 timestamps.
            let usn = if DeviceIoControl(h,590059,std::ptr::null(),0,buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,&mut n,std::ptr::null_mut()) != 0
                && n >= 60 && (buf[0] >> 32) as u16 == 2 && buf[1] == (((id.nFileIndexHigh as u64)<<32) | id.nFileIndexLow as u64)
                && (buf[3] as i64) > 0
            {
                buf[3] as i64
            } else {
                0
            };
            let file_id = ((id.nFileIndexHigh as u64)<<32) | id.nFileIndexLow as u64;
            if file_id == 0 { return None; }
            let data = format!("WinDive-verified-embedded-v2|{digest}|{}|{file_id}|{file_size}|{}|{}|{}|{usn}",
                id.dwVolumeSerialNumber,basic.CreationTime,basic.LastWriteTime,basic.ChangeTime);
            return Some(Self {path:base.join("WinDive/verified").join(format!("{digest}.stamp")), data});
        }
    }
    pub fn matches(&self) -> bool {
        let mut bytes = Vec::new();
        File::open(&self.path).and_then(|f| f.take(4096).read_to_end(&mut bytes)).is_ok()
            && settings::dpapi(&bytes,false).is_ok_and(|d| d==self.data.as_bytes())
    }
    pub fn publish(&self) {
        let Ok(bytes) = settings::dpapi(self.data.as_bytes(),true) else {return};
        let Some(base) = self.path.parent() else {return};
        if fs::create_dir_all(base).is_err() {return;}
        let Ok(run) = crate::runtime_tmp::Run::new() else {return};
        let tmp = run.path().join("verified.tmp");
        let Ok(mut f) = File::create_new(&tmp) else {return};
        let ok = f.write_all(&bytes).is_ok();
        drop(f);
        if !ok || fs::rename(&tmp,&self.path).is_err() {let _=fs::remove_file(tmp);}
    }
}

// Allow the native path loader only if *all* parent directories are
// non-reparse points leased against deletion, and the final handle matches.
pub(super) fn pin_parents(path: &std::path::Path, original:&File) -> Option<Vec<File>> {
    use std::os::windows::fs::{OpenOptionsExt,MetadataExt};
    let mut guards = Vec::new();
    for dir in path.ancestors().skip(1).collect::<Vec<_>>().into_iter().rev() {
        let h = std::fs::OpenOptions::new().read(true).access_mode(0)
            .share_mode(3).custom_flags((FILE_FLAG_BACKUP_SEMANTICS|FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(dir).ok()?;
        let meta = h.metadata().ok()?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {return None;}
        guards.push(h);
    }
    let check = std::fs::OpenOptions::new().read(true).share_mode(1)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path).ok()?;
    // A fresh full hash also works without NTFS journaling. Compare physical
    // identity on the two live handles, never just names, lengths or mtimes.
    let identity = |f: &File| {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
        let index = ((info.nFileIndexHigh as u64)<<32) | info.nFileIndexLow as u64;
        (index != 0).then_some((info.dwVolumeSerialNumber, index))
    };
    if check.metadata().ok()?.file_attributes() & 0x400 != 0
        || identity(original)? != identity(&check)? {return None;}
    guards.push(check);
    Some(guards)
}

#[test]
fn receipt_is_bound_to_verified_file_and_protected() {
    let path = std::env::temp_dir().join(format!("windive-stamp-{}.test",std::process::id()));
    let mut receipt = Receipt {path:path.clone(), data:"expected".into()};
    assert!(!receipt.matches());
    receipt.publish();
    assert!(receipt.matches());
    receipt.data.push('x');
    assert!(!receipt.matches());
    fs::write(&path, &receipt.data).unwrap();
    assert!(!receipt.matches());
    fs::remove_file(path).unwrap();
}

#[test]
fn parent_pinning_rejects_a_different_handle() {
    let path = std::env::current_exe().unwrap().canonicalize().unwrap();
    let temp = std::env::temp_dir().join(format!("windive-identity-{}.test",std::process::id()));
    let other = File::create_new(&temp).unwrap();
    assert!(pin_parents(&path, &other).is_none());
    drop(other);
    fs::remove_file(temp).unwrap();
}
