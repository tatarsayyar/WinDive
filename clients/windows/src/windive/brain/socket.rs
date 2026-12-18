//! WinHTTP owns TLS, proxy discovery and WebSocket framing. One reader, one writer.
use super::{
    Endpoint, Http, IdleSession, Slot, WinHttpConnect, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, check, handle, lease_session, wide,
};
use serde_json::Value;
use std::{
    ptr::null,
    sync::{Arc, mpsc},
};
use windows::Win32::Networking::WinHttp::*;

struct Channel {
    socket: Http,
    _connection: Http,
    _session: IdleSession,
}
// SAFETY: the handles own no thread-local data. After upgrade only Receive and
// QueryCloseStatus run on the reader. There is only one sender. Parent handles
// are retained through the last pending call, including on cancellation.
unsafe impl Send for Channel {}
unsafe impl Sync for Channel {}
pub(crate) struct Socket {
    channel: Arc<Channel>,
    pub rx: mpsc::Receiver<Result<Value, String>>,
}
impl Socket {
    pub fn connect(slot: &Slot) -> Result<Self, String> {
        let google = slot.protocol == "google-live";
        let target = slot.url.strip_prefix("wss://").ok_or("Нужен адрес WSS.")?;
        let (url, query) = target.split_once('?').unwrap_or((target, ""));
        let address = format!("https://{url}");
        let ep = Endpoint::parse(&address)?;
        let mut path = if ep.base.is_empty() {
            "/".to_owned()
        } else {
            ep.base.to_owned()
        };
        if !query.is_empty() {
            path.push('?');
            path.push_str(query);
        }
        if !google && !query.split('&').any(|q| q.starts_with("model=")) {
            path.push(if query.is_empty() { '?' } else { '&' });
            path.push_str("model=");
            path.push_str(&slot.model);
        }
        if slot.key.is_empty() || !slot.key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Проверьте ключ Live".into());
        }
        let session = lease_session(ep.is_local())?;
        // SAFETY: all W strings and header buffers live through the synchronous calls.
        let channel = unsafe {
            let conn = handle(WinHttpConnect(session.http.0, wide(ep.host).as_ptr(), ep.port, 0))?;
            let req = handle(WinHttpOpenRequest(
                conn.0,
                wide("GET").as_ptr(),
                wide(&path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE.0,
            ))?;
            let disable = 7u32;
            check(WinHttpSetOption(req.0, 63, (&raw const disable).cast(), 4))?;
            check(WinHttpSetOption(req.0, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, null(), 0))?;
            check(WinHttpSetTimeouts(req.0, 4000, 6000, 4500, 12000))?;
            let mut h: Vec<u16> = if google {
                "x-goog-api-key: "
            } else {
                "Authorization: Bearer "
            }
            .encode_utf16()
            .collect();
            h.extend(slot.key.encode_utf16());
            h.extend([13, 10, 0]);
            let sent = check(WinHttpSendRequest(req.0, h.as_ptr(), u32::MAX, null(), 0, 0, 0));
            h.fill(0);
            sent?;
            check(WinHttpReceiveResponse(req.0, null()))?;
            let mut status = 0u32;
            let mut len = 4;
            check(WinHttpQueryHeaders(
                req.0,
                19 | 0x2000_0000,
                null(),
                (&raw mut status).cast(),
                &mut len,
                std::ptr::null_mut(),
            ))?;
            if status != 101 {
                return Err(format!("Live HTTP {status}"));
            }
            let socket = handle(WinHttpWebSocketCompleteUpgrade(req.0, None))?;
            drop(req);
            let ms = 1200u32;
            check(WinHttpSetOption(
                socket.0,
                WINHTTP_OPTION_WEB_SOCKET_CLOSE_TIMEOUT,
                (&raw const ms).cast(),
                4,
            ))?;
            Arc::new(Channel {
                socket,
                _connection: conn,
                _session: session,
            })
        };
        let (tx, rx) = mpsc::sync_channel(64);
        let reader = channel.clone();
        std::thread::spawn(move || {
            loop {
                let item = reader.receive();
                let end = item.is_err();
                if tx.send(item).is_err() || end {
                    break;
                }
            }
        });
        Ok(Self { channel, rx })
    }
    pub fn send(&self, value: Value) -> Result<(), String> {
        let data = serde_json::to_vec(&value).map_err(|_| "Live JSON")?;
        let code = unsafe {
            WinHttpWebSocketSend(
                self.channel.socket.0,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(&data),
            )
        };
        if code == 0 {
            Ok(())
        } else {
            Err(format!("Live WS Send {code}"))
        }
    }
}
impl Drop for Socket {
    fn drop(&mut self) {
        // Stop capture and playback independently of a slow peer's close acknowledgement.
        let channel = self.channel.clone();
        std::thread::spawn(move || unsafe { WinHttpWebSocketClose(channel.socket.0, 1000, None, 0) });
    }
}
impl Channel {
    fn receive(&self) -> Result<Value, String> {
        let mut buf = [0u8; 16384];
        let mut data = Vec::new();
        loop {
            let mut n = 0;
            let mut kind = WINHTTP_WEB_SOCKET_BUFFER_TYPE::default();
            let code = unsafe {
                WinHttpWebSocketReceive(
                    self.socket.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut n,
                    &mut kind,
                )
            };
            if code != 0 {
                return Err(format!("Live WS Receive {code}"));
            }
            if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                let mut status = 0;
                let mut reason = [0u8; 128];
                unsafe {
                    WinHttpWebSocketQueryCloseStatus(
                        self.socket.0,
                        &mut status,
                        Some(reason.as_mut_ptr().cast()),
                        reason.len() as u32,
                        &mut n,
                    );
                }
                let reason = String::from_utf8_lossy(&reason).to_lowercase();
                let limit =
                    if reason.contains("quota") || reason.contains("resource exhausted") || reason.contains("429") {
                        " · лимит 429"
                    } else {
                        ""
                    };
                return Err(format!("Live WS close {status}{limit}"));
            }
            if data.len() + n as usize > 4 * 1024 * 1024 {
                return Err("Слишком большой кадр Live".into());
            }
            data.extend_from_slice(&buf[..n as usize]);
            if kind == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE
                || kind == WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE
            {
                return serde_json::from_slice(&data).map_err(|_| "Live WS JSON".into());
            }
        }
    }
}
