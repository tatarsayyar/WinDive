//! Use WIC's native BGRA conversion and an in-memory output stream.
use crate::platform::frame::Bgra;
use windows::{
    Win32::{
        Graphics::Imaging::*,
        System::{
            Com::{StructuredStorage::*, *},
            Variant::*,
        },
    },
    core::{PWSTR, Result, w},
};
pub struct Jpeg(IWICImagingFactory);
impl Jpeg {
    pub fn new() -> std::result::Result<Self, String> {
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map(Self)
            .map_err(|_| "Не удалось открыть WIC".into())
    }
    pub fn factory(&self) -> &IWICImagingFactory {
        &self.0
    }
    pub fn encode(&self, b: &Bgra) -> std::result::Result<Vec<u8>, String> {
        self.encode_quality(b, 0.7)
    }
    pub fn encode_quality(&self, b: &Bgra, q: f32) -> std::result::Result<Vec<u8>, String> {
        if b.width as u64 * b.height as u64 > 22_000_000
            || b.data.len() != b.width as usize * b.height as usize * 4
            || b.data.is_empty()
        {
            return Err("Повреждённый кадр".into());
        }
        self.write(b, q).map_err(|e| format!("JPEG 0x{:08x}", e.code().0))
    }
    fn write(&self, b: &Bgra, q: f32) -> Result<Vec<u8>> {
        unsafe {
            let stream = CreateStreamOnHGlobal(Default::default(), true)?;
            let enc = self.0.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut opts) = (None, None);
            enc.CreateNewFrame(&mut frame, &mut opts)?;
            let frame = frame.unwrap();
            if let Some(ref bag) = opts {
                let key = PROPBAG2 {
                    pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
                    ..Default::default()
                };
                let mut value = VARIANT::default();
                let v = &mut *value.Anonymous.Anonymous;
                v.vt = VT_R4;
                v.Anonymous.fltVal = q.clamp(0.1, 1.0);
                bag.Write(1, &key, &value)?;
            }
            frame.Initialize(opts.as_ref())?;
            frame.SetSize(b.width, b.height)?;
            let source = self.0.CreateBitmapFromMemory(
                b.width,
                b.height,
                &GUID_WICPixelFormat32bppBGRA,
                b.width * 4,
                &b.data,
            )?;
            let converted = WICConvertBitmapSource(&GUID_WICPixelFormat24bppBGR, &source)?;
            frame.WriteSource(&converted, std::ptr::null())?;
            frame.Commit()?;
            enc.Commit()?;
            let mut stat = STATSTG::default();
            stream.Stat(&mut stat, STATFLAG_NONAME)?;
            if stat.cbSize == 0 || stat.cbSize > 128 * 1024 * 1024 {
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
            }
            let mut data = vec![0; stat.cbSize as usize];
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            let mut received = 0;
            stream
                .Read(data.as_mut_ptr().cast(), data.len() as _, Some(&mut received))
                .ok()?;
            if u64::from(received) != stat.cbSize {
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
            }
            Ok(data)
        }
    }
}
