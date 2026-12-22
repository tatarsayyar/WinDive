//! Shared-mode WASAPI and bounded RIFF/WAVE I/O for speech.
use crate::{CANCEL, R};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    marker::PhantomData,
    path::Path,
    ptr,
    rc::Rc,
    sync::atomic::Ordering::Relaxed,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_NOPERSIST, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, EDataFlow,
        IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        WAVEFORMATEX, eCapture, eConsole, eRender,
    },
    System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize},
};

const MIC_RATE: u32 = 16_000;
const PLAY_RATE: u32 = 24_000;
const CHUNK: usize = 320; // 20 ms at MIC_RATE
const POLL: Duration = Duration::from_millis(4);
const IDLE: Duration = Duration::from_millis(20);

fn check_cancel() -> R {
    if CANCEL.load(Relaxed) {
        Err("Stopped".into())
    } else {
        Ok(())
    }
}

// COM initialization and all associated interfaces stay on this thread.
struct Com(bool, PhantomData<Rc<()>>);
impl Com {
    fn new() -> R<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false, PhantomData)); // borrow the existing apartment
        }
        hr.ok()?; // S_FALSE also needs a matching CoUninitialize
        Ok(Self(true, PhantomData))
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn endpoint(devices: &IMMDeviceEnumerator, flow: EDataFlow, id: &str) -> R<IMMDevice> {
    unsafe {
        if id.is_empty() || id == "default" {
            return Ok(devices.GetDefaultAudioEndpoint(flow, eConsole)?);
        }
        // Match an active endpoint ID from the requested flow, never a render device for capture.
        let list = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        for index in 0..list.GetCount()? {
            let device = list.Item(index)?;
            let name = device.GetId()?;
            let candidate = name.to_string();
            CoTaskMemFree(Some(name.0.cast()));
            if candidate? == id {
                return Ok(device);
            }
        }
    }
    Err("Audio endpoint not found".into())
}

struct Stream {
    client: IAudioClient,
    started: bool,
    _com: Com, // drop after the client (and after its services in callers)
}
impl Stream {
    fn new(flow: EDataFlow, id: &str, rate: u32) -> R<Self> {
        check_cancel()?;
        let com = Com::new()?;
        let devices = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let device = endpoint(&devices, flow, id)?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let format = WAVEFORMATEX {
            wFormatTag: 1, // PCM
            nChannels: 1,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // The shared-mode engine remixes and resamples between this format and the device mix.
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | AUDCLNT_STREAMFLAGS_NOPERSIST;
        unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 300_000, 0, &format, None)? };
        Ok(Self {
            client,
            started: false,
            _com: com,
        })
    }

    fn start(&mut self) -> R {
        if !self.started {
            check_cancel()?;
            unsafe { self.client.Start()? };
            self.started = true;
        }
        Ok(())
    }

    fn stop(&mut self) -> R {
        if self.started {
            unsafe { self.client.Stop()? };
            self.started = false;
        }
        Ok(())
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Capture mono PCM16 at 16 kHz. `mic` is an active endpoint ID, or empty for the default.
/// Silent packets and idle periods both deliver zero-filled chunks.
pub fn capture(mic: &str, mut consume: impl FnMut(&[i16]) -> crate::R<bool>) -> crate::R {
    let mut stream = Stream::new(eCapture, mic, MIC_RATE)?;
    let capture: IAudioCaptureClient = unsafe { stream.client.GetService()? };
    let capacity = unsafe { stream.client.GetBufferSize()? };
    let mut packet = Vec::<i16>::new();
    let silence = [0; CHUNK];
    stream.start()?;
    // Allow for device packet jitter before filling a gap with synthetic silence.
    let mut heartbeat = Instant::now() + 2 * IDLE;
    loop {
        check_cancel()?;
        let (mut data, mut frames, mut flags) = (ptr::null_mut(), 0, 0);
        unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
        if frames == 0 {
            // AUDCLNT_S_BUFFER_EMPTY: no buffer was acquired
            let now = Instant::now();
            if now >= heartbeat {
                heartbeat = now + IDLE;
                if consume(&silence)? {
                    return Ok(());
                }
            } else {
                thread::sleep(POLL.min(heartbeat - now));
            }
            continue;
        }
        let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
        if frames > capacity || (!silent && data.is_null()) {
            unsafe { capture.ReleaseBuffer(frames)? };
            return Err("Invalid audio capture packet".into());
        }
        packet.resize(frames as usize, 0);
        if silent {
            packet.fill(0);
        } else {
            // Copy bytes so we don't need to assume alignment of the WASAPI packet.
            unsafe { ptr::copy_nonoverlapping(data, packet.as_mut_ptr().cast(), packet.len() * 2) };
        }
        unsafe { capture.ReleaseBuffer(frames)? };
        for chunk in packet.chunks(CHUNK) {
            check_cancel()?;
            if consume(chunk)? {
                return Ok(());
            }
        }
        heartbeat = Instant::now() + 2 * IDLE;
    }
}

/// Streams mono PCM16 at 24 kHz to the default render endpoint.
pub struct Player {
    render: IAudioRenderClient,
    stream: Stream,
    capacity: u32,
}
impl Player {
    pub fn new() -> R<Self> {
        let stream = Stream::new(eRender, "", PLAY_RATE)?;
        let render = unsafe { stream.client.GetService()? };
        let capacity = unsafe { stream.client.GetBufferSize()? };
        if capacity == 0 {
            return Err("Empty audio render buffer".into());
        }
        Ok(Self {
            render,
            stream,
            capacity,
        })
    }

    fn check_cancel(&mut self) -> R {
        if let Err(error) = check_cancel() {
            let _ = self.stream.stop();
            let _ = unsafe { self.stream.client.Reset() };
            return Err(error);
        }
        Ok(())
    }

    pub fn play(&mut self, mut samples: &[i16]) -> R {
        self.check_cancel()?;
        while !samples.is_empty() {
            self.check_cancel()?;
            let padding = unsafe { self.stream.client.GetCurrentPadding()? };
            let count = samples.len().min(self.capacity.saturating_sub(padding) as usize);
            if count == 0 {
                thread::sleep(POLL);
                continue;
            }
            let frames = count as u32;
            unsafe {
                let dst = self.render.GetBuffer(frames)?;
                if dst.is_null() {
                    self.render.ReleaseBuffer(0, 0)?;
                    return Err("Null audio render buffer".into());
                }
                ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), dst, count * 2);
                self.render.ReleaseBuffer(frames, 0)?;
            }
            self.stream.start()?; // prime the buffer before starting
            samples = &samples[count..];
        }
        self.check_cancel()
    }

    pub fn drain(&mut self) -> R {
        loop {
            self.check_cancel()?;
            if !self.stream.started || unsafe { self.stream.client.GetCurrentPadding()? } == 0 {
                return Ok(());
            }
            thread::sleep(POLL);
        }
    }
}

const MAX_SECONDS: u32 = 90;
const MAX_WAV_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CHANNELS: usize = 8;
const MAX_FRAME_BYTES: usize = MAX_CHANNELS * 4;

fn le16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}
fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

struct WavFormat {
    rate: u32,
    stride: usize,
    width: usize,
    float: bool,
}
impl WavFormat {
    fn parse(bytes: &[u8]) -> R<Self> {
        if bytes.len() < 16 {
            return Err("Short WAV format".into());
        }
        let mut tag = le16(bytes);
        let channels = le16(&bytes[2..]) as usize;
        let rate = le32(&bytes[4..]);
        let stride = le16(&bytes[12..]) as usize;
        let bits = le16(&bytes[14..]);
        if tag == 0xfffe {
            // Extensible PCM is left-aligned in its container; read using container width.
            if bytes.len() < 40
                || le16(&bytes[16..]) < 22
                || !(1..=bits).contains(&le16(&bytes[18..]))
                || bytes[26..40] != [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]
            {
                return Err("Invalid extensible WAV format".into());
            }
            tag = le16(&bytes[24..]);
            if tag == 3 && le16(&bytes[18..]) != 32 {
                return Err("Invalid WAV float width".into());
            }
        }
        let width = usize::from(bits / 8);
        if !matches!((tag, bits), (1, 8 | 16 | 24 | 32) | (3, 32))
            || !(1..=MAX_CHANNELS).contains(&channels)
            || !(8_000..=192_000).contains(&rate)
            || stride != channels * width
            || le32(&bytes[8..]) != rate * stride as u32
        {
            return Err("Unsupported WAV format".into());
        }
        Ok(Self {
            rate,
            stride,
            width,
            float: tag == 3,
        })
    }

    fn mono(&self, frame: &[u8]) -> i64 {
        let mut channels = 0;
        let mut sum = 0;
        for sample in frame.chunks_exact(self.width) {
            let value = match self.width {
                1 => (i64::from(sample[0]) - 128) << 24,
                2 => i64::from(le16(sample) as i16) << 16,
                3 => i64::from(i32::from_le_bytes([0, sample[0], sample[1], sample[2]])),
                _ if self.float => {
                    let value = f32::from_bits(le32(sample));
                    if value.is_nan() {
                        0
                    } else {
                        (f64::from(value.clamp(-1.0, 1.0)) * 2_147_483_648.0) as i64
                    }
                }
                _ => i64::from(le32(sample) as i32),
            };
            sum += value;
            channels += 1;
        }
        sum / channels
    }
}

/// Read up to 90 seconds of integer PCM or float32 WAV, downmixed and resampled to 16 kHz.
pub fn read_wav(path: &Path) -> R<Vec<i16>> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    decode_wav(BufReader::new(file), len)
}

fn decode_wav(mut input: impl Read + Seek, len: u64) -> R<Vec<i16>> {
    let mut header = [0; 12];
    input.read_exact(&mut header)?;
    let end = 8 + u64::from(le32(&header[4..]));
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || !(12..=len.min(MAX_WAV_BYTES)).contains(&end) {
        return Err("Invalid or oversized WAV container".into());
    }
    let (mut format, mut data) = (None, None);
    let mut pos = 12;
    for _ in 0..4096 {
        if pos == end {
            break;
        }
        let mut chunk = [0; 8];
        if end - pos < 8 {
            return Err("Truncated WAV chunk header".into());
        }
        input.read_exact(&mut chunk)?;
        let size = u64::from(le32(&chunk[4..]));
        let start = pos + 8;
        pos = start + size + (size & 1);
        if pos > end {
            return Err("Truncated WAV chunk".into());
        }
        match &chunk[..4] {
            b"fmt " if format.is_none() => {
                let mut bytes = [0; 40];
                let bytes = &mut bytes[..size.min(40) as usize];
                input.read_exact(bytes)?;
                format = Some(WavFormat::parse(bytes)?);
            }
            b"data" if data.is_none() => data = Some((start, size)),
            b"fmt " | b"data" => return Err("Duplicate WAV chunk".into()),
            _ => {}
        }
        input.seek(SeekFrom::Start(pos))?;
    }
    if pos != end {
        return Err("Too many WAV chunks".into());
    }
    let format = format.ok_or("Missing WAV format")?;
    let (start, size) = data.ok_or("Missing WAV data")?;
    let stride = format.stride as u64;
    let frames = size / stride;
    if size % stride != 0 || frames > u64::from(format.rate * MAX_SECONDS) {
        return Err("Invalid or oversized WAV data".into());
    }
    input.seek(SeekFrom::Start(start))?;
    let mut result = Vec::with_capacity((frames * u64::from(MIC_RATE)).div_ceil(u64::from(format.rate)) as usize);
    let mut frame = [0; MAX_FRAME_BYTES];
    let frame = &mut frame[..format.stride];
    // Integrate sample intervals with integer weights (a box filter for downsampling).
    // Each input frame spans MIC_RATE ticks; each output sample spans format.rate ticks.
    let (mut filled, mut sum) = (0, 0i64);
    let pcm16 = |sum: i64, ticks| (sum / (i64::from(ticks) * 65536)).clamp(-32768, 32767) as i16;
    for _ in 0..frames {
        input.read_exact(frame)?;
        let sample = format.mono(frame);
        let mut left = MIC_RATE;
        while left != 0 {
            let used = left.min(format.rate - filled);
            sum += sample * i64::from(used);
            left -= used;
            filled += used;
            if filled == format.rate {
                result.push(pcm16(sum, filled));
                (filled, sum) = (0, 0);
            }
        }
    }
    if filled != 0 {
        result.push(pcm16(sum, filled));
    }
    Ok(result)
}

/// Write mono 24 kHz PCM16 WAV.
pub fn write_wav(path: &Path, samples: &[i16]) -> R {
    let size = wav_size(samples.len())?;
    let mut output = BufWriter::new(File::create(path)?);
    encode_wav(&mut output, samples, size)?;
    output.flush()?;
    Ok(())
}

fn wav_size(samples: usize) -> R<u32> {
    samples
        .checked_mul(2)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n <= u32::MAX - 36)
        .ok_or_else(|| "Too many samples for WAV".into())
}

fn encode_wav(mut output: impl Write, samples: &[i16], size: u32) -> R {
    output.write_all(b"RIFF")?;
    output.write_all(&(36 + size).to_le_bytes())?;
    output.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
    output.write_all(&PLAY_RATE.to_le_bytes())?;
    output.write_all(&(PLAY_RATE * 2).to_le_bytes())?;
    output.write_all(b"\x02\0\x10\0data")?;
    output.write_all(&size.to_le_bytes())?;
    for sample in samples {
        output.write_all(&sample.to_le_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn decode(bytes: &[u8]) -> R<Vec<i16>> {
        decode_wav(Cursor::new(bytes), bytes.len() as u64)
    }

    #[test]
    fn writes_canonical_wav_and_resamples_24k() -> R {
        let samples = [0, 3000, 6000, -6000, -3000, 0, 42];
        let mut wav = Vec::new();
        encode_wav(&mut wav, &samples, wav_size(samples.len())?)?;
        assert_eq!(
            &wav[..44],
            b"RIFF\x32\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x0e\0\0\0"
        );
        assert_eq!(
            &wav[44..],
            &[0, 0, 0xb8, 0x0b, 0x70, 0x17, 0x90, 0xe8, 0x48, 0xf4, 0, 0, 42, 0]
        );
        assert_eq!(decode(&wav)?, [1000, 5000, -5000, -1000, 42]);
        assert!(decode(&wav[..wav.len() - 1]).is_err());
        assert!(wav_size(usize::MAX).is_err());
        Ok(())
    }

    fn fixture(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let align = channels * (bits / 8);
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        for field in [tag, channels] {
            wav.extend(field.to_le_bytes());
        }
        for field in [rate, rate * u32::from(align)] {
            wav.extend(field.to_le_bytes());
        }
        for field in [align, bits] {
            wav.extend(field.to_le_bytes());
        }
        wav.extend(b"JUNK\x01\0\0\0\x77\0data"); // odd ancillary chunk and padding
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(data);
        if !data.len().is_multiple_of(2) {
            wav.push(0);
        }
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        wav
    }

    #[test]
    fn mixes_stereo_and_handles_odd_chunks() -> R {
        let data: Vec<_> = [6000i16, 0, 0, -6000, 6000, 6000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        assert_eq!(decode(&fixture(1, 2, 48_000, 16, &data))?, [2000]);
        assert_eq!(
            decode(&fixture(1, 1, 8_000, 8, &[0, 128, 255]))?,
            [-32768, -32768, 0, 0, 32512, 32512]
        );
        Ok(())
    }

    #[test]
    fn handles_float_extensible_and_limits() -> R {
        let floats: Vec<_> = [-1.0f32, 0.5, f32::NAN, 2.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        assert_eq!(
            decode(&fixture(3, 1, MIC_RATE, 32, &floats))?,
            [-32768, 16384, 0, 32767]
        );
        let mut extensible = fixture(1, 1, MIC_RATE, 24, &[0, 0, 128]);
        extensible[16..20].copy_from_slice(&40u32.to_le_bytes());
        extensible[20..22].copy_from_slice(&0xfffeu16.to_le_bytes());
        extensible.splice(
            36..36,
            [
                22, 0, 20, 0, 4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113,
            ],
        );
        let size = (extensible.len() - 8) as u32;
        extensible[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(decode(&extensible)?, [-32768]);
        assert!(decode(&fixture(1, 2, MIC_RATE, 16, &[0; 3])).is_err());
        assert!(decode(&fixture(1, 1, 8_000, 8, &vec![0; (8000 * MAX_SECONDS + 1) as usize])).is_err());
        Ok(())
    }
}
