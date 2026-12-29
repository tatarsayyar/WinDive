use super::*;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("windive-memory-{}-{:?}", std::process::id(), std::thread::current().id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Temp {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn check(test: impl FnOnce(&MemoryStore)) {
    let dir = Temp::new();
    let s = MemoryStore::open(&dir.0).unwrap();
    test(&s);
    s.rt.block_on(s.tree.close()).unwrap();
}

#[test]
fn bm25_russian_english_and_metadata() {
    check(|s| {
        for (id,text,app) in [("metal","Выбираю матовую бронзу","paint"),("db","SurrealKV хранит версии","rust"),
            ("other","Версии материалов и бронзу","paint")] {
            s.call(&json!({"op":"remember","id":id,"kind":"pref","text":text,"app":app,"tags":["пример"]})).unwrap();
        }
        for (q,id) in [("МАТОВУЮ бронзу","metal"),("surrealkv","db"),("rust","db")] {
            let r = s.call(&json!({"op":"recall","query":q,"limit":1})).unwrap();
            assert_eq!(r["memories"][0]["id"],id);
            assert_eq!(r["memories"].as_array().unwrap().len(),1);
        }
        let r = s.call(&json!({"op":"recall","query":"пример","app":"paint","kind":"pref"})).unwrap();
        assert_eq!(r["memories"].as_array().unwrap().len(),2);
    });
}

#[test]
fn graph_walk_stops_at_two_hops() {
    check(|s| {
        s.call(&json!({"op":"remember","kind":"fact","id":"user","text":"пользователь"})).unwrap();
        for (src,rel,dst) in [("user","prefers","bronze"),("bronze","uses","matte"),("matte","has","texture")] {
            s.call(&json!({"op":"link","src":src,"rel":rel,"dst":dst})).unwrap();
        }
        let r = s.call(&json!({"op":"recall","query":"пользователь"})).unwrap();
        assert_eq!(r["edges"].as_array().unwrap().len(),2);
        assert_eq!(r["edges"][1]["dst"],"matte");
        s.call(&json!({"op":"forget","id":"user"})).unwrap();
        assert_eq!(s.call(&json!({"op":"stats"})).unwrap()["edges"],2);
    });
}

#[test]
fn forget_preserves_native_versions_and_clear_keeps_sessions() {
    check(|s| {
        let v = s.call(&json!({"op":"remember","kind":"episode","text":"Первая версия"})).unwrap();
        let id = &v["id"];
        s.call(&json!({"op":"remember","kind":"episode","id":id,"text":"Вторая версия"})).unwrap();
        s.call(&json!({"op":"forget","id":id})).unwrap();
        assert_eq!(s.call(&json!({"op":"recall","query":"версия"})).unwrap()["memories"],json!([]));
        let t = s.call(&json!({"op":"timeline","id":id})).unwrap();
        let rows = t["versions"].as_array().unwrap();
        assert_eq!(rows.len(),3);
        assert!(rows[0]["valid_to"].is_number() && rows[0]["version"].is_number());
        assert_eq!(rows[2]["text"],"Первая версия");
        s.set_session("codex","thread_id_1").unwrap();
        assert_eq!(s.call(&json!({"op":"export"})).unwrap()["memories"], t["versions"]);
        s.call(&json!({"op":"clear"})).unwrap();
        assert_eq!(s.get_session("codex").unwrap().as_deref(),Some("thread_id_1"));
        assert_eq!(s.call(&json!({"op":"timeline"})).unwrap()["versions"],json!([]));
    });
}

#[test]
fn rejects_credentials_in_text_metadata_and_edges() {
    check(|s| {
        for text in ["sk-example", "AIzaExample", "пароль 1234", "password: example", "Bearer abc"] {
            assert!(s.call(&json!({"op":"remember","kind":"fact","text":text})).is_err());
            assert!(s.call(&json!({"op":"remember","kind":"skill","text":"note","tags":[text]})).is_err());
            assert!(s.call(&json!({"op":"link","src":"a","rel":"b","dst":"c","note":text})).is_err());
            assert!(s.set_session("codex",text).is_err());
        }
        assert_eq!(s.call(&json!({"op":"stats"})).unwrap()["memories"],0);
        assert!(invoke(&json!({"op":"clear"})).is_err());
        assert!(invoke(&json!({"op":"export"})).is_err());
    });
}

#[test]
fn parallel_sessions_and_idempotent_migration() {
    let dir = Temp::new();
    let old = dir.0.join("agent-session.json");
    let original = br#"{"codex":"old_thread","claude":"sk-example","antigravity":"thread_abc"}"#;
    fs::write(&old, original).unwrap();
    let s = MemoryStore::open(&dir.0).unwrap();
    assert_eq!(s.get_session("codex").unwrap().as_deref(),Some("old_thread"));
    assert_eq!(s.get_session("claude").unwrap(),None);
    assert!(matches!(MemoryStore::open(&dir.0), Err(e) if e == BUSY));
    std::thread::scope(|scope| {
        let a = scope.spawn(|| s.set_session("opencode","ses_abcdefgh"));
        let b = scope.spawn(|| s.set_session("codex","new_thread"));
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
    });
    s.rt.block_on(s.tree.close()).unwrap();
    drop(s);
    let s = MemoryStore::open(&dir.0).unwrap();
    assert_eq!(s.get_session("codex").unwrap().as_deref(),Some("new_thread"));
    assert_eq!(s.get_session("opencode").unwrap().as_deref(),Some("ses_abcdefgh"));
    assert_eq!(s.call(&json!({"op":"stats"})).unwrap()["sessions"],3);
    assert_eq!(fs::read(old).unwrap(),original);
    s.rt.block_on(s.tree.close()).unwrap();
}
