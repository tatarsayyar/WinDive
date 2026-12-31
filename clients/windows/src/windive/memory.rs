//! One lazy store per process. Only committed, non-private data crosses the MCP boundary.
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs, path::{Path, PathBuf}, sync::{Mutex, OnceLock}, time::{SystemTime, UNIX_EPOCH},
};
use surrealkv::{Durability, LSMIterator, Transaction, Tree, TreeBuilder};
use tokio::runtime::{Builder, Runtime};

type R<T> = Result<T, String>;
const BUSY: &str = "Memory is locked by another WinDive process. Use the tray or close the other instance.";
const BAD: &str = "Invalid or private memory field";
const IO: &str = "Memory storage failed";
const HARNESS: [&str; 6] = ["opencode", "codex", "antigravity", "claude", "kimi", "hermes"];
static STORE: OnceLock<MemoryStore> = OnceLock::new();

fn db(e: surrealkv::Error) -> String {
    match e {
        surrealkv::Error::Other(s) if s.contains("already locked") => BUSY,
        surrealkv::Error::Io(e) if matches!(e.raw_os_error(), Some(32 | 33)) => BUSY,
        _ => IO,
    }.into()
}
fn store() -> R<&'static MemoryStore> {
    static OPEN: Mutex<()> = Mutex::new(());
    if let Some(s) = STORE.get() { return Ok(s); }
    let _guard = OPEN.lock().map_err(|_| IO)?;
    if STORE.get().is_none() {
        let s = MemoryStore::open(&crate::settings::local()?.join("WinDive"))?;
        STORE.set(s).map_err(|_| IO)?;
    }
    STORE.get().ok_or_else(|| IO.into())
}
pub(crate) fn close() {
    if let Some(s) = STORE.get() { let _ = s.rt.block_on(s.tree.close()); }
}
fn private(s: &str) -> bool {
    crate::drive::private_text(s) || s.to_ascii_lowercase().contains("aiza")
}
fn valid_session(id: &str) -> bool {
    crate::agent_bridge::valid_id(id) && !private(id)
}
fn legacy(root: &Path) -> R<Value> {
    match fs::read(root.join("agent-session.json")) {
        Ok(b) if b.len() <= 65536 => serde_json::from_slice(&b).map_err(|_| IO.into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        _ => Err(IO.into()),
    }
}
struct MemoryStore {
    tree: Tree,
    rt: Runtime,
    dir: PathBuf,
    writes: Mutex<()>,
}
impl MemoryStore {
    fn open(root: &Path) -> R<Self> {
        let dir = root.join("memory.skv");
        let rt = Builder::new_current_thread().enable_time().build().map_err(|_| IO)?;
        let tree = rt.block_on(TreeBuilder::new().with_path(dir.clone()).with_versioning(true, 0)
            .build_async()).map_err(db)?;
        let s = Self { tree, rt, dir, writes: Mutex::new(()) };
        let mut tx = s.tree.begin().map_err(db)?;
        if rows(&tx, "sess:", false)?.is_empty() {
            let old = legacy(root).unwrap_or(Value::Null);
            let mut migrated = false;
            for h in HARNESS {
                if let Some(id) = old[h].as_str().filter(|id| valid_session(id)) {
                    put(&mut tx, &format!("sess:{h}"), &json!(id))?;
                    migrated = true;
                }
            }
            if migrated {
                s.commit(&mut tx)?;
            }
        }
        Ok(s)
    }
    fn commit(&self, tx: &mut Transaction) -> R<()> {
        tx.set_durability(Durability::Immediate);
        self.rt.block_on(tx.commit()).map_err(db)
    }
    fn get_session(&self, h: &str) -> R<Option<String>> {
        let tx = self.tree.begin().map_err(db)?;
        Ok(get(&tx, &format!("sess:{h}"))?.as_str().filter(|v| valid_session(v)).map(str::to_owned))
    }
    fn set_session(&self, h: &str, id: &str) -> R<()> {
        if !HARNESS.contains(&h) || !valid_session(id) { return Err(BAD.into()); }
        let mut tx = self.tree.begin().map_err(db)?;
        put(&mut tx, &format!("sess:{h}"), &json!(id))?;
        self.commit(&mut tx)
    }
    fn call(&self, a: &Value) -> R<Value> {
        let op = a["op"].as_str().ok_or(BAD)?;
        let limit = match a.get("limit") {
            Some(v) => v.as_u64().filter(|n| (1..=50).contains(n)).ok_or(BAD)? as usize,
            None => 10,
        };
        let write = matches!(op, "remember" | "link" | "forget" | "clear");
        let _guard = write.then(|| self.writes.lock()).transpose().map_err(|_| IO)?;
        let mut tx = self.tree.begin().map_err(db)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| IO)?;
        let ms = now.as_millis() as u64;
        let result = match op {
            "remember" => {
                let id = if a.get("id").is_some() { symbol(a, "id")?.to_owned() }
                    else { format!("m{:x}", now.as_nanos()).chars().map(|c| {
                        if c.is_ascii_digit() { (c as u8 - b'0' + b'g') as char } else { c }
                    }).collect() };
                let key = format!("mem:{id}");
                let old = get(&tx, &key)?;
                let kind = field(a, "kind", 8)?;
                if !matches!(kind, "fact" | "pref" | "skill" | "episode" | "pitfall") { return Err(BAD.into()); }
                let tags = a.get("tags").cloned().unwrap_or(json!([]));
                if !tags.as_array().is_some_and(|v| v.len() <= 16 && v.iter().all(|t| clean(t, 64).is_ok())) {
                    return Err(BAD.into());
                }
                let row = json!({"id":id,"kind":kind,"text":field(a,"text",4096)?,
                    "app":optional(a,"app",128)?,"tags":tags,
                    "created_at":old["created_at"].as_u64().unwrap_or(ms),"updated_at":ms,"valid_to":null});
                put(&mut tx, &key, &row)?;
                row
            }
            "link" => {
                let (src, rel, dst) = (symbol(a,"src")?,symbol(a,"rel")?,symbol(a,"dst")?);
                let row = json!({"src":src,"rel":rel,"dst":dst,"note":optional(a,"note",512)?,
                    "valid_from":ms,"valid_to":null});
                put(&mut tx, &format!("edge:{src}:{rel}:{dst}"), &row)?;
                row
            }
            "forget" => {
                let id = symbol(a,"id")?;
                let key = format!("mem:{id}");
                let mut row = get(&tx, &key)?;
                if row.is_null() { return Err("Unknown memory id".into()); }
                if row["valid_to"].is_null() {
                    row["valid_to"] = json!(ms);
                    row["updated_at"] = json!(ms);
                    put(&mut tx, &key, &row)?;
                    for mut e in active(&tx, "edge:")? {
                        if e["src"] == id || e["dst"] == id {
                            e["valid_to"] = json!(ms);
                            put(&mut tx, &edge_key(&e), &e)?;
                        }
                    }
                }
                json!({"id":id,"valid_to":row["valid_to"]})
            }
            "timeline" => {
                let id = a.get("id").map(|_| symbol(a,"id")).transpose()?;
                let mut history = if let Some(id) = id {
                    let key = format!("mem:{id}");
                    collect(tx.history(key.as_str(),format!("{key}\0").as_str()).map_err(db)?,true)?
                } else { rows(&tx,"mem:",true)? };
                history.sort_by_key(|v| std::cmp::Reverse(v["version"].as_u64()));
                history.truncate(limit);
                json!({"versions":history})
            }
            "recall" => recall(&tx, a, limit)?,
            "stats" => json!({"memories":active(&tx,"mem:")?.len(),"edges":active(&tx,"edge:")?.len(),
                "sessions":rows(&tx,"sess:",false)?.len(),"bytes":size(&self.dir)?}),
            "export" => json!({"memories":rows(&tx,"mem:",true)?,"edges":rows(&tx,"edge:",true)?}),
            "clear" => {
                let memories = rows(&tx,"mem:",false)?;
                let edges = rows(&tx,"edge:",false)?;
                for v in &memories { tx.delete(format!("mem:{}",symbol(v,"id")?).as_str()).map_err(db)?; }
                for v in &edges { tx.delete(edge_key(v).as_str()).map_err(db)?; }
                json!({"cleared":memories.len()+edges.len()})
            }
            _ => return Err(BAD.into()),
        };
        if write { self.commit(&mut tx)?; }
        Ok(result)
    }
}

fn put(tx: &mut Transaction, key: &str, value: &Value) -> R<()> {
    tx.set(key, value.to_string().into_bytes()).map_err(db)
}
fn get(tx: &Transaction, key: &str) -> R<Value> {
    tx.get(key).map_err(db)?.map(|b| serde_json::from_slice(&b).map_err(|_| IO.to_owned()))
        .transpose().map(|v| v.unwrap_or(Value::Null))
}
fn collect(mut it: impl LSMIterator, history: bool) -> R<Vec<Value>> {
    let mut out = Vec::new();
    it.seek_first().map_err(db)?;
    while it.valid() {
        if !it.key().is_tombstone() {
            let mut v: Value = serde_json::from_slice(&it.value().map_err(db)?).map_err(|_| IO)?;
            if history { v["version"] = json!(it.key().timestamp()); }
            out.push(v);
        }
        it.next().map_err(db)?;
    }
    Ok(out)
}
fn rows(tx: &Transaction, prefix: &str, history: bool) -> R<Vec<Value>> {
    let end = format!("{prefix}\u{10ffff}");
    if history { collect(tx.history(prefix,end.as_str()).map_err(db)?, true) }
    else { collect(tx.range(prefix,end.as_str()).map_err(db)?, false) }
}
fn active(tx: &Transaction, prefix: &str) -> R<Vec<Value>> {
    Ok(rows(tx,prefix,false)?.into_iter().filter(|v| v["valid_to"].is_null()).collect())
}
fn edge_key(e: &Value) -> String {
    format!("edge:{}:{}:{}", string(e,"src"),string(e,"rel"),string(e,"dst"))
}
fn string<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or_default() }
fn clean(v: &Value, max: usize) -> R<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= max && !private(s))
        .ok_or_else(|| BAD.into())
}
fn field<'a>(a: &'a Value, k: &str, max: usize) -> R<&'a str> { clean(&a[k], max) }
fn optional<'a>(a: &'a Value, k: &str, max: usize) -> R<&'a str> {
    a.get(k).map(|v| clean(v,max)).transpose().map(|v| v.unwrap_or(""))
}
fn symbol<'a>(a: &'a Value, k: &str) -> R<&'a str> {
    let s = field(a,k,96)?;
    if !s.chars().all(|c| c.is_alphanumeric() || "._-".contains(c)) { return Err(BAD.into()); }
    Ok(s)
}
fn size(dir: &Path) -> R<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir).map_err(|_| IO)? {
        let e = entry.map_err(|_| IO)?;
        let kind = e.file_type().map_err(|_| IO)?;
        if kind.is_dir() { total += size(&e.path())?; }
        else if kind.is_file() { total += e.metadata().map_err(|_| IO)?.len(); }
    }
    Ok(total)
}

fn words(s: &str) -> impl Iterator<Item=String> + '_ {
    s.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).map(|s| s.to_lowercase())
}
fn recall(tx: &Transaction, a: &Value, limit: usize) -> R<Value> {
    let query = field(a, "query", 512)?;
    let terms: HashSet<_> = words(query).collect();
    let mut df = HashMap::new();
    let mut total = 0_u64;
    let mut docs = Vec::new();
    for v in active(tx,"mem:")? {
        if ["kind","app"].iter().any(|k| a.get(*k).is_some_and(|x| x != &v[*k])) { continue; }
        let mut tf = HashMap::new();
        let mut len = 0;
        for w in words(string(&v,"text")).chain(words(string(&v,"app"))).chain(words(string(&v,"id")))
            .chain(v["tags"].as_array().into_iter().flatten().flat_map(|t| words(t.as_str().unwrap_or("")))) {
            len += 1;
            if terms.contains(&w) { *tf.entry(w).or_insert(0) += 1; }
        }
        for w in tf.keys() { *df.entry(w.clone()).or_insert(0) += 1; }
        total += len as u64;
        docs.push((v, tf, len));
    }
    let n = docs.len() as f64;
    let avg = total.max(1) as f64 / n.max(1.);
    let mut hits = Vec::new();
    for (mut v, tf, len) in docs {
        if tf.is_empty() { continue; }
        let norm = 1.2 * (0.25 + 0.75 * f64::from(len) / avg);
        let score: f64 = tf.into_iter().map(|(w, count)| {
            let f = f64::from(count);
            ((n + 1.) / (f64::from(df[&w]) + 0.5)).ln() * f * 2.2 / (f + norm)
        }).sum();
        v["score"] = json!(score);
        hits.push(v);
    }
    hits.sort_by(|a,b| b["score"].as_f64().partial_cmp(&a["score"].as_f64()).unwrap());
    hits.truncate(limit);
    let mut seen = HashSet::new();
    for v in &hits {
        seen.insert(string(v,"id"));
        seen.insert(string(v,"app"));
        seen.extend(v["tags"].as_array().into_iter().flatten().filter_map(Value::as_str));
    }
    let edges = active(tx,"edge:")?;
    let mut related = Vec::new();
    let mut seen_edges = HashSet::new();
    for _ in 0..2 {
        let mut next = HashSet::new();
        for e in &edges {
            let (src,dst) = (string(e,"src"),string(e,"dst"));
            if (seen.contains(src) || seen.contains(dst)) && seen_edges.insert(edge_key(e)) {
                related.push(e);
                next.extend([src,dst]);
                if related.len() == 100 { break; }
            }
        }
        if related.len() == 100 { break; }
        seen.extend(next);
    }
    Ok(json!({"memories":hits,"edges":related}))
}

// A locked CLI keeps one atomic override per runner, never rewrites the rollback JSON.
fn pending(root: &Path, h: &str) -> R<PathBuf> {
    if !HARNESS.contains(&h) { return Err(BAD.into()); }
    Ok(root.join(format!("agent-session.{h}.json")))
}
pub(crate) fn get_session(root: &Path, h: &str) -> R<Option<String>> {
    let path = pending(root,h)?;
    let queued = fs::read(&path).ok().and_then(|b| serde_json::from_slice::<String>(&b).ok())
        .filter(|id| valid_session(id));
    match store() {
        Ok(s) => {
            if let Some(id) = &queued {
                s.set_session(h,id)?;
                let _ = fs::remove_file(path);
            }
            s.get_session(h)
        }
        Err(e) if e == BUSY => Ok(queued.or_else(|| legacy(root).ok()?[h].as_str()
            .filter(|id| valid_session(id)).map(str::to_owned))),
        Err(e) => Err(e),
    }
}
pub(crate) fn set_session(root: &Path, h: &str, id: &str) -> R<()> {
    let path = pending(root,h)?;
    if !valid_session(id) { return Err(BAD.into()); }
    match store() {
        Ok(s) => s.set_session(h,id),
        Err(e) if e == BUSY => {
            let tmp = path.with_extension(format!("{}.tmp",std::process::id()));
            fs::write(&tmp,json!(id).to_string()).and_then(|_| fs::rename(&tmp,path)).map_err(|_| IO.into())
        }
        Err(e) => Err(e),
    }
}
pub(crate) fn invoke(a: &Value) -> R<Value> {
    if !matches!(string(a,"op"), "remember"|"recall"|"link"|"timeline"|"forget"|"stats") {
        return Err(BAD.into());
    }
    store()?.call(a)
}

/// Record a structural `fail -> recover` pitfall into SurrealKV (0 secrets, bounded, deduped).
pub(crate) fn record_pitfall(app: &str, failed_op: &str, recovery_op: &str) {
    let app = app.trim();
    let failed_op = failed_op.trim();
    let recovery_op = recovery_op.trim();
    if app.is_empty() || failed_op.is_empty() || recovery_op.is_empty()
        || private(app) || private(failed_op) || private(recovery_op)
    {
        return;
    }
    let slug: String = format!("{app}_{failed_op}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .take(40)
        .collect();
    let text = format!("Avoid {failed_op} in {app}; use {recovery_op} instead.");
    if text.len() > 240 || private(&text) { return; }
    let _ = invoke(&json!({
        "op": "remember",
        "id": format!("pitfall_{slug}"),
        "kind": "pitfall",
        "app": app.chars().take(64).collect::<String>(),
        "text": text,
        "tags": ["pitfall", "auto"]
    }));
}

/// Recall up to 3 relevant `pitfall` hints (<= 420 chars total) for user-message injection
/// (NEVER mutates immutable system prompt / KV-cache prefix).
pub(crate) fn pitfall_hints(app: &str, task: &str) -> Option<String> {
    let query = format!("{app} {task}");
    let q = query.trim();
    if q.is_empty() || private(q) { return None; }
    let res = invoke(&json!({
        "op": "recall",
        "kind": "pitfall",
        "query": q.chars().take(240).collect::<String>(),
        "limit": 3
    })).ok()?;
    let rows = res["memories"].as_array()?;
    let mut out = String::new();
    for r in rows {
        if let Some(t) = r["text"].as_str() && !private(t) {
            if !out.is_empty() { out.push_str(" | "); }
            if out.len() + t.len() > 420 { break; }
            out.push_str(t);
        }
    }
    (!out.is_empty()).then_some(out)
}
pub(crate) fn maintenance(clear: bool) -> R<()> {
    let op = if clear { "clear" } else { "export" };
    println!("{}",store()?.call(&json!({"op":op}))?);
    Ok(())
}

#[cfg(test)]
mod tests;
