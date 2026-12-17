//! One authenticated session for the Windows task window. The launcher
//! computes both HMACs with the bundled brain's owner protocol. Only
//! single-use proofs and task data reach the client, on an inherited pipe.
use super::*;
use crate::transport::Incoming;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    url: String,
    mode: String,
    app: Option<String>,
    task: String,
    #[serde(default)]
    live: bool,
    drive_consent: bool,
    nonce: String,
    app_proof: String,
    brain_proof: String,
    #[serde(default)]
    apps: std::collections::BTreeMap<String, String>,
}

pub struct Proof {
    pub live: bool,
    nonce: String,
    app: String,
    brain: String,
    pub apps: std::collections::BTreeMap<String, String>,
}

pub fn parse(line: &str) -> Result<(Args, Proof), String> {
    let r: Request = serde_json::from_str(line).map_err(|_| "invalid window request")?;
    let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if !hex(&r.nonce) || !hex(&r.app_proof) || !hex(&r.brain_proof) || r.brain_proof == r.app_proof {
        return Err("invalid owner proof".into());
    }
    crate::transport::loopback_addr(&r.url)?;
    let mode = match (r.mode.as_str(), r.app.as_deref(), r.drive_consent) {
        ("drive", None, true) => Mode::Drive,
        ("background", Some(s), false) if !s.trim().is_empty() => Mode::Background,
        ("guide", Some(s), false) if !s.trim().is_empty() => Mode::Guide,
        ("dry-run", Some(s), false) if !s.trim().is_empty() => Mode::DryRun,
        _ => return Err("invalid scope or missing single-task consent".into()),
    };
    if r.live && mode != Mode::Drive {
        return Err("live requires drive consent".into());
    }
    if (!r.live && r.task.trim().is_empty()) || r.task.len() > 24000 {
        return Err("invalid task".into());
    }
    Ok((
        Args {
            brain: r.url,
            text: (!r.task.trim().is_empty()).then_some(r.task),
            mode,
            private: r.app,
            fake: false,
            seconds: u64::MAX,
        },
        Proof {
            live: r.live,
            nonce: r.nonce,
            app: r.app_proof,
            brain: r.brain_proof,
            apps: r.apps,
        },
    ))
}

pub(super) struct Owned<T> {
    inner: T,
    proof: Option<Proof>,
    expected: Option<String>,
}

impl<T: Transport> Owned<T> {
    pub(super) fn new(inner: T, proof: Option<Proof>) -> Self {
        Self {
            inner,
            proof,
            expected: None,
        }
    }
}

impl<T: Transport> Transport for Owned<T> {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        if self.expected.is_some() {
            return Err("unverified brain".into());
        }
        let Some(p) = self.proof.take() else {
            return self.inner.send_text(text);
        };
        let mut msg: Value = serde_json::from_str(&text).map_err(|_| "invalid handshake")?;
        if msg["type"] != "session.create" {
            return Err("expected session.create".into());
        }
        msg["data"]["owner_nonce"] = Value::String(p.nonce);
        if let Some(caps) = msg["data"]["capabilities"].as_array_mut() {
            caps.push(Value::String("windows.desktop.v1".into()));
            if p.live {
                caps.push(Value::String("live".into()));
            }
        }
        msg["data"]["owner_proof"] = Value::String(p.app);
        self.expected = Some(p.brain);
        self.inner.send_text(msg.to_string())
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        if self.proof.is_some() || self.expected.is_some() {
            return Err("unverified brain".into());
        }
        self.inner.send_binary(bytes)
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        if self.proof.is_some() {
            return Err("missing handshake".into());
        }
        let incoming = self.inner.recv(timeout)?;
        if let (Some(expected), Some(first)) = (&self.expected, &incoming) {
            let Incoming::Text(raw) = first else {
                return Err("brain did not authenticate".into());
            };
            let msg: Value = serde_json::from_str(raw).map_err(|_| "invalid reply")?;
            if msg["type"] != "session.created" || msg["data"]["owner_proof"].as_str() != Some(expected.as_str()) {
                return Err("wrong brain identity".into());
            }
            self.expected = None;
        }
        Ok(incoming)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn request() -> Value {
        json!({"mode":"drive","app":null,"task":"sample","drive_consent":true,
             "url":"ws://127.0.0.1:8765/v1/session","nonce":"a".repeat(64),
             "app_proof":"b".repeat(64),"brain_proof":"c".repeat(64)})
    }
    #[test]
    fn single_task_consent_and_scope() {
        let (a, _) = parse(&request().to_string()).unwrap();
        assert_eq!(a.seconds, u64::MAX);
        assert!(a.private.is_none());
        for (field, value) in [
            ("drive_consent", json!(false)),
            ("mode", json!("background")),
            ("app", json!("notepad")),
            ("task", json!(" ")),
            ("url", json!("ws://192.0.2.1:1/v1/session")),
        ] {
            let mut req = request();
            req[field] = value;
            assert!(parse(&req.to_string()).is_err());
        }
    }
    #[test]
    fn live_may_listen_without_a_task_only_under_drive_consent() {
        let mut r = request();
        r["live"] = json!(true);
        r["task"] = json!("");
        let (a, p) = parse(&r.to_string()).unwrap();
        assert!(a.text.is_none() && p.live);
        r["drive_consent"] = json!(false);
        assert!(parse(&r.to_string()).is_err());
        r["task"] = json!("task");
        r["mode"] = json!("guide");
        r["app"] = json!("notepad");
        assert!(parse(&r.to_string()).is_err());
    }
    #[test]
    fn verify_brain_before_any_frames_or_commands() {
        for (kind, hex, ok) in [
            ("session.created", "c", true),
            ("session.created", "b", false),
            ("computer.commands", "c", false),
        ] {
            let (t, mut server) = crate::transport::mem_pair();
            let mut auth = Owned::new(t, Some(parse(&request().to_string()).unwrap().1));
            auth.send_text(json!({"type":"session.create","data":{}}).to_string())
                .unwrap();
            assert!(auth.send_binary(vec![1]).is_err());
            let Some(Incoming::Text(create)) = server.recv(Duration::ZERO).unwrap() else {
                panic!()
            };
            assert!(create.contains(&"b".repeat(64)) && !create.contains(&"c".repeat(64)));
            server
                .send_text(json!({"type":kind,"data":{"owner_proof":hex.repeat(64)}}).to_string())
                .unwrap();
            assert_eq!(auth.recv(Duration::ZERO).is_ok(), ok);
            assert_eq!(auth.send_binary(vec![2]).is_ok(), ok);
        }
    }
}
