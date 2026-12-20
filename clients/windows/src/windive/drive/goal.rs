//! Data belongs to the session. Only opaque references cross the planner boundary.
//! A receipt authorises observation, never a replay of an uncertain write.
use super::*;
use crate::excel::objects::{self, Table};
use freefall_windows::win::probe;
use std::collections::VecDeque;
use std::time::{Duration, Instant};
const STALE: &str = "Источник изменился или недоступен. Обновите данные перед переносом.";
const UNCERTAIN: &str = "Запись не подтверждена. Проверьте документ. Повтор отключён.";
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Pending,
    Dispatched,
    Verified,
    Uncertain,
    Invalidated,
}
#[derive(Default)]
pub(super) struct Work {
    facts: VecDeque<Fact>,
    selected: Option<u64>,
    next: u64,
    edit: Option<crate::duplex::Receipt>,
    receipt: Option<([u8; 32], [u8; 32])>,
    documents: VecDeque<Document>,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Object {
    Text,
    Subtitle,
    Chart,
}
struct Document {
    peer: isize,
    fact: u64,
    object: Object,
    graph: Graph,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Name {
    Number,
    Text,
    Url,
    Path,
    Aggregate(Op),
    RangeSummary,
}
struct Fact {
    id: u64,
    name: Name,
    value: String,
    source: Arc<Source>,
    at: Instant,
}
#[derive(PartialEq)]
enum Source {
    Range(Table),
    Label {
        owner: isize,
        pid: u32,
        birth: u64,
        name: String,
    },
}
impl Source {
    fn current(&self) -> bool {
        match self {
            Self::Range(t) => t.current(),
            Self::Label {
                owner,
                pid,
                birth,
                name,
            } => {
                probe::pid_of(probe::hwnd(*owner)) == *pid
                    && probe::start_time(*pid) == Some(*birth)
                    && crate::duplex::unique_label(*owner, name)
            }
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Sum,
    Mean,
    Min,
    Max,
    Count,
}
impl Op {
    fn apply(self, x: &[f64]) -> Option<String> {
        if x.is_empty() {
            return None;
        }
        let y = match self {
            Self::Sum => x.iter().sum::<f64>(),
            Self::Mean => x.iter().sum::<f64>() / x.len() as f64,
            Self::Min => x.iter().copied().reduce(f64::min)?,
            Self::Max => x.iter().copied().reduce(f64::max)?,
            Self::Count => x.len() as f64,
        };
        let s = y.to_string();
        (y.is_finite() && s.len() <= 24 && !private_text(&s)).then_some(s)
    }
    fn label(self, en: bool) -> &'static str {
        let pair = match self {
            Self::Sum => ("Сумма", "Sum"),
            Self::Mean => ("Среднее", "Average"),
            Self::Min => ("Минимум", "Minimum"),
            Self::Max => ("Максимум", "Maximum"),
            Self::Count => ("Количество", "Count"),
        };
        if en { pair.1 } else { pair.0 }
    }
    fn parse(s: &str) -> Vec<Self> {
        let mut found = Vec::new();
        for w in s.split(|c: char| !c.is_alphabetic()) {
            let op = match w {
                "сумма" | "сумму" | "итог" | "sum" | "total" => Self::Sum,
                "среднее" | "average" | "mean" => Self::Mean,
                "максимум" | "maximum" | "max" => Self::Max,
                "минимум" | "minimum" | "min" => Self::Min,
                "количество" | "count" => Self::Count,
                _ => continue,
            };
            if !found.contains(&op) {
                found.push(op);
            }
        }
        found
    }
}
#[derive(Clone, Copy)]
enum Stage {
    Acquire = 0,
    Transform = 1,
    Apply = 2,
    Verify = 3,
    Saved = 4,
}
#[derive(Clone, Copy)]
struct Graph([State; 5]);
impl Graph {
    fn new() -> Self {
        Self([State::Pending; 5])
    }
    fn observed(&mut self, stage: Stage) {
        let i = stage as usize;
        if self.0[..i].iter().all(|s| *s == State::Verified) {
            self.0[i] = State::Verified
        }
    }
    fn begin(&mut self) -> Result<(), String> {
        if self.0[Stage::Acquire as usize] != State::Verified
            || self.0[Stage::Transform as usize] != State::Verified
            || self.0[Stage::Apply as usize] != State::Pending
        {
            return Err(UNCERTAIN.into());
        }
        self.0[Stage::Apply as usize] = State::Dispatched;
        Ok(())
    }
    fn finish(&mut self, ok: bool) -> State {
        let result = if ok && self.0[2] == State::Dispatched {
            State::Verified
        } else {
            State::Uncertain
        };
        self.0[2] = result;
        self.0[Stage::Verify as usize] = result;
        result
    }
}
pub(super) fn references(s: &str) -> bool {
    s.split(|c: char| !c.is_alphabetic()).any(|w| {
        matches!(
            w,
            "это"
                | "эту"
                | "итог"
                | "результат"
                | "сумму"
                | "максимум"
                | "минимум"
                | "среднее"
                | "метку"
                | "результаты"
                | "их"
                | "maximum"
                | "minimum"
                | "average"
                | "results"
                | "them"
                | "вычисленное"
                | "его"
                | "её"
                | "туда"
                | "that"
                | "it"
                | "result"
                | "sum"
                | "total"
        )
    })
}
impl Work {
    pub(super) fn fact_count(&self)->usize {self.facts.len()}
    pub(super) fn observe_number(
        &mut self,
        owner: isize,
        task: &str,
        value: &str,
        labels: impl Iterator<Item = String>,
    ) {
        // Never promote arbitrary answers or PINs. A model cannot mint a fact.
        let normalized = value.trim().trim_end_matches('.');
        if normalized.is_empty() || sensitive(task) || private_text(task) || private_text(normalized) {
            return;
        }
        let q = task.to_lowercase();
        let number = normalized.len() <= 8
            && normalized.bytes().all(|b| b.is_ascii_digit())
            && [
                "в каком году",
                "какой год",
                "сколько",
                "количество",
                "what year",
                "which year",
                "how many",
                "count ",
            ]
            .iter()
            .any(|s| q.contains(s));
        if [
            "pin",
            "код",
            "парол",
            "родил",
            "рожд",
            "birth",
            "card",
            "login",
            "вход",
            "аккаунт",
            "профил",
            "телефон",
            "паспорт",
            "доступ",
            "банк",
            "secret",
        ]
        .iter()
        .any(|s| q.contains(s))
        {
            return;
        }
        let kind = if number {
            Name::Number
        } else {
            // Only an exact, independently confirmed visible text label, and
            // only for an explicit request. Never read an editor's Value.
            let Some(expected) = requested_label(&q) else { return };
            if normalized.chars().all(|c| !c.is_alphabetic()) || label_kind(normalized) != Some(expected) {
                return;
            }
            expected
        };
        self.selected = None;
        let mut candidates = labels.filter(|s| {
            if !number {
                return s == normalized;
            }
            s.len() <= 160
                && !private_text(s)
                && !sensitive(s)
                && !s.contains(['@', '/', '\\'])
                && s.split(|c: char| !c.is_numeric()).any(|v| v == normalized)
        });
        let Some(name) = candidates.next() else { return };
        if candidates.next().is_some() {
            return;
        }
        let pid = probe::pid_of(probe::hwnd(owner));
        let Some(birth) = probe::start_time(pid) else { return };
        let source = Source::Label {
            owner,
            pid,
            birth,
            name,
        };
        if !source.current() {
            return;
        }
        self.add(kind, normalized.to_owned(), Arc::new(source));
    }
    fn remember_document(&mut self, peer: isize, fact: u64, object: Object, graph: Graph) {
        if self.documents.len() == 16 {
            self.documents.pop_front();
        }
        self.documents.push_back(Document {
            peer,
            fact,
            object,
            graph,
        });
    }
    fn add(&mut self, name: Name, value: String, source: Arc<Source>) {
        if let Some(i) = self
            .facts
            .iter()
            .position(|f| f.name == name && f.source == source && f.value == value)
        {
            let mut prior = self.facts.remove(i).unwrap();
            prior.at = Instant::now();
            self.selected = Some(prior.id);
            self.facts.push_back(prior);
            return;
        }
        if self.facts.len() == 16 {
            self.facts.pop_front();
        }
        self.next += 1;
        self.selected = Some(self.next);
        self.facts.push_back(Fact {
            id: self.next,
            name,
            value,
            source,
            at: Instant::now(),
        });
    }
    fn acquire(&mut self, mut table: Table, ops: &[Op], label: Option<Name>, en: bool) -> Result<(), String> {
        self.selected = None;
        let first = table.label.take();
        let mut parts = Vec::new();
        if let Some(requested) = label {
            let text = first.as_deref().ok_or(STALE)?;
            let kind = label_kind(text).ok_or(STALE)?;
            if requested != kind {
                return Err(STALE.into());
            }
            parts.push((kind, text.to_owned()));
        }
        for op in ops {
            parts.push((Name::Aggregate(*op), op.apply(&table.numbers).ok_or(STALE)?));
        }
        let source = Arc::new(Source::Range(table));
        let summary = compose(&parts, en)?;
        for (key, value) in parts {
            self.add(key, value, source.clone());
        }
        if let Some(value) = summary {
            self.add(Name::RangeSummary, value, source);
        }
        Ok(())
    }
    // An explicit reference never falls back to a recent but unrelated fact.
    // Combining aggregates is only safe when they share a source revision.
    fn select(&mut self, ops: &[Op], label: Option<Name>, en: bool) -> Result<(), String> {
        let mut parts = Vec::new();
        let mut source = None;
        for name in label.into_iter().chain(ops.iter().copied().map(Name::Aggregate)) {
            let f = self.facts.iter().rev().find(|f| f.name == name).ok_or(STALE)?;
            if f.at.elapsed() >= Duration::from_secs(600) || source.as_ref().is_some_and(|s| s != &f.source) {
                self.selected = None;
                return Err(STALE.into());
            }
            source = Some(f.source.clone());
            parts.push((name, f.value.clone()));
            self.selected = Some(f.id);
        }
        if let Some(source) = source
            && let Some(value) = compose(&parts, en)?
        {
            self.add(Name::RangeSummary, value, source);
        }
        Ok(())
    }
    fn selected(&self) -> Option<&Fact> {
        self.selected.and_then(|id| self.facts.iter().find(|f| f.id == id))
    }
    fn invalidate(&mut self, source: &Arc<Source>) {
        self.facts.retain(|f| {
            if f.source != *source {
                return true;
            }
            for doc in self.documents.iter_mut().filter(|d| d.fact == f.id) {
                doc.graph.0.fill(State::Invalidated);
            }
            false
        });
        self.selected = None;
    }
    pub(super) fn current(&mut self) -> Result<(u64, String), String> {
        let f = self.selected().ok_or(STALE)?;
        if f.at.elapsed() < Duration::from_secs(600) && f.source.current() {
            return Ok((f.id, f.value.clone()));
        }
        let source = f.source.clone();
        self.invalidate(&source);
        Err(STALE.into())
    }
    pub(super) fn token(&self) -> Option<String> {
        self.selected()
            .filter(|f| f.at.elapsed() < Duration::from_secs(600))
            .map(|f| format!("$fact_{}", f.id))
    }
    pub(super) fn expand(&mut self, text: &str) -> Result<String, String> {
        let (id, v) = self.current()?;
        let tag = format!("$fact_{id}");
        if text.matches(&tag).count() != 1
            || text
                .split_once(&tag)
                .is_some_and(|(_, v)| v.starts_with(|c: char| c.is_ascii_digit()))
        {
            return Err(STALE.into());
        }
        let out = text.replace(&tag, &v);
        if out.contains("$fact_") || private_text(&out) || sensitive(&out) {
            return Err(STALE.into());
        }
        Ok(out)
    }
}
fn label_kind(text: &str) -> Option<Name> {
    if text.is_empty()
        || text.chars().count() > 96
        || text.chars().any(char::is_control)
        || private_text(text)
        || sensitive(text)
        || text.contains(['@', '?', '#', '$', '%'])
        || text.starts_with(['=', '+', '-'])
    {
        return None;
    }
    if text.contains("://") {
        return web_address(text).map(|_| Name::Url);
    }
    if text.contains(['\\', '/']) {
        let path = std::path::Path::new(text);
        let ext = path.extension()?.to_str()?;
        return objects::local_document(path, ext).then_some(Name::Path);
    }
    Some(Name::Text)
}
fn requested_label(s: &str) -> Option<Name> {
    s.split(|c: char| !c.is_alphabetic()).find_map(|w| match w {
        "метка" | "метку" | "меткой" | "подписью" | "label" => Some(Name::Text),
        "ссылку" | "url" => Some(Name::Url),
        "путь" | "path" => Some(Name::Path),
        _ => None,
    })
}
fn compose(parts: &[(Name, String)], en: bool) -> Result<Option<String>, String> {
    if parts.is_empty() {
        return Err(STALE.into());
    }
    if parts.len() == 1 {
        return Ok(None);
    }
    let summary = parts
        .iter()
        .map(|(key, value)| match key {
            Name::Aggregate(op) => format!("{} {value}", op.label(en)),
            _ => value.clone(),
        })
        .collect::<Vec<_>>()
        .join(" · ");
    if private_text(&summary) || sensitive(&summary) {
        return Err(STALE.into());
    }
    Ok(Some(summary))
}
fn text_destination(task: &str, name: &str) -> Option<std::path::PathBuf> {
    let path = task.trim_end_matches(['.', '!', ' ', '»', '"']);
    let start = path.find(":\\").or_else(|| path.find(":/"))?.checked_sub(1)?;
    let p = std::path::PathBuf::from(path.get(start..)?);
    if !objects::local_document(&p, "txt")
        || p.file_stem()?.to_str()?.to_lowercase() != name
        || !p.symlink_metadata().ok()?.is_file()
    {
        return None;
    }
    Some(p)
}
fn text_saved(p: &std::path::Path, expected: &str) -> bool {
    use std::io::Read;
    let mut data = Vec::new();
    if std::fs::File::open(p)
        .and_then(|f| f.take(4097).read_to_end(&mut data))
        .is_err()
        || data.len() > 4096
    {
        return false;
    }
    if let Some(t) = data.strip_prefix(&[0xff, 0xfe]) {
        return expected.encode_utf16().flat_map(u16::to_le_bytes).eq(t.iter().copied());
    }
    data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data) == expected.as_bytes()
}
// Classic Notepad exposes its dirty state in the window caption. Only accept
// a dirty -> clean transition of the same document, never just a sent Ctrl+S.
fn note_dirty(peer: isize, name: &str) -> Option<bool> {
    let mut title = [0u16; 512];
    let len = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(probe::hwnd(peer), &mut title) };
    let title = String::from_utf16_lossy(&title[..len.max(0) as usize]).to_lowercase();
    let file = title.split(" - ").next()?.split(" — ").next()?.trim();
    let clean = file.trim_start_matches(['*', '●']).trim_start();
    (clean.strip_suffix(".txt").unwrap_or(clean) == name).then_some(file != clean)
}
fn writing(s: &str) -> bool {
    s.split(|c: char| !c.is_alphabetic()).any(|w| {
        matches!(
            w,
            "обнови"
                | "замени"
                | "update"
                | "replace"
                | "напиши"
                | "запиши"
                | "вставь"
                | "внеси"
                | "перенеси"
                | "впиши"
                | "введи"
                | "напечатай"
                | "write"
                | "enter"
                | "insert"
                | "paste"
                | "transfer"
                | "type"
        )
    })
}
fn negative(s: &str) -> bool {
    s.split(|c: char| !c.is_alphabetic()).any(|w| {
        matches!(
            w,
            "не" | "без" | "никогда" | "not" | "never" | "don" | "покажи" | "объясни" | "how" | "show"
        )
    })
}
fn named_peer(s: &str, owner: isize) -> Option<(isize, u32, String)> {
    let mut matches = probe::raw_windows().into_iter().filter_map(|w| {
        if w.hwnd == owner || !w.visible || w.cloaked || w.tool || w.pid == std::process::id() {
            return None;
        }
        let h = probe::hwnd(w.hwnd);
        if agent::live::fixture_window(h) == Some(false) {
            return None;
        }
        let mut title = [0u16; 512];
        let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, &mut title) };
        if n < 3 {
            return None;
        }
        let t = String::from_utf16_lossy(&title[..n as usize]).to_lowercase();
        let first = t
            .trim_start_matches('*')
            .split(" - ")
            .next()?
            .split(" — ")
            .next()?
            .split('.')
            .next()?
            .trim();
        if first.chars().count() < 3 || private_text(first) || session::denied(first, s) {
            return None;
        }
        let name = s
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .find(|v| *v == first)?;
        Some((w.hwnd, w.pid, name.to_owned()))
    });
    let one = matches.next()?;
    matches.next().is_none().then_some(one)
}
impl Drive {
    pub(super) fn document_goal(&mut self, task: &str) -> Result<Option<String>, String> {
        let s = task.trim().to_lowercase();
        if negative(&s) || sensitive(&s) || private_text(&s) || s.contains("://") {
            return Ok(None);
        }
        let write = writing(&s);
        let excel = crate::excel::foreground();
        let save = s
            .split(|c: char| !c.is_alphabetic())
            .any(|w| matches!(w, "сохрани" | "сохранить" | "save"));
        if !write && !excel {
            return Ok(None);
        }
        let source = crate::scene::window();
        let chart = s.split_whitespace().any(|v| v.starts_with("диаграм") || v == "chart");
        let guard = crate::scene::Guard {
            window: source,
            view: None,
            physical: self.physical,
            stop: self.stop.clone(),
            generation: self.generation.clone(),
            epoch: self.epoch,
        };
        if excel
            && chart
            && !write
            && s.split_whitespace()
                .any(|w| matches!(w, "создай" | "построй" | "create" | "build"))
            && (s.contains("столбчат") || s.contains("column chart"))
            && (s.contains("выделен") || s.contains("select"))
        {
            self.check(true)?;
            let mut table = objects::chart(save, || guard.valid())?;
            table.label = None;
            let mut graph = Graph::new();
            for stage in [Stage::Acquire, Stage::Transform, Stage::Apply, Stage::Verify] {
                graph.observed(stage);
            }
            if save {
                graph.observed(Stage::Saved);
            }
            self.work.add(
                Name::Aggregate(Op::Count),
                table.numbers.len().to_string(),
                Arc::new(Source::Range(table)),
            );
            let fact = self.work.selected.ok_or(STALE)?;
            self.work.remember_document(source, fact, Object::Chart, graph);
            return Ok(Some(
                if save {
                    "Диаграмма и ряд проверены. Книга сохранена."
                } else {
                    "Диаграмма создана. Ряд данных проверен."
                }
                .into(),
            ));
        }
        if chart {
            return Ok(None);
        }
        let from_range = excel && (s.contains("выделен") || s.contains("select"));
        let ops = Op::parse(&s);
        let label = requested_label(&s);
        let en = !s.chars().any(|c| ('а'..='я').contains(&c));
        if from_range && (!ops.is_empty() || label.is_some()) {
            self.check(true)?;
            self.work.selected = None;
            self.work.acquire(objects::read()?, &ops, label, en)?;
            if !write && (ops.len() > 1 || !s.contains(" и ") && !s.contains(" and "))
                || !write && (s.ends_with("только числом.") || s.ends_with("только числом"))
            {
                let (_, value) = self.work.current()?;
                return Ok(Some(format!("Ответ · {value}")));
            }
        } else if write && !self.work.facts.is_empty() && (!ops.is_empty() || label.is_some()) {
            self.work.select(&ops, label, en)?;
        }
        if !write || (!references(&s) && ops.is_empty() && label.is_none()) || self.work.selected.is_none() {
            return Ok(None);
        }
        let Some((peer, pid, name)) = named_peer(&s, source) else {
            return Ok(None);
        };
        let subtitle = s.contains("подзаголов") || s.contains("subtitle");
        if !subtitle
            && !(s.contains("цифрами")
                || s.contains("только число")
                || s.contains("number only")
                || self.work.selected().is_some_and(|f| f.name == Name::RangeSummary)
                || label.is_some())
        {
            return Ok(None);
        }
        if s.contains("слайд") && !(s.contains("текущ") || s.contains("активн"))
            || (s.contains("slide") && !s.contains("current") && !s.contains("active"))
        {
            return Ok(None);
        }
        let object = if subtitle { Object::Subtitle } else { Object::Text };
        let file = if save && !subtitle {
            if !probe::image_path(pid).is_some_and(|p| p.to_lowercase().ends_with(r"\notepad.exe")) {
                return Err("Подтверждение сохранения доступно для Блокнота.".into());
            }
            let path = text_destination(task, &name);
            if path.is_none() && task.contains(['\\', '/']) {
                return Err("Не удалось подтвердить путь файла Блокнота.".into());
            }
            path
        } else {
            None
        };
        let (id, value) = self.work.current()?;
        if self
            .work
            .documents
            .iter()
            .any(|d| d.peer == peer && d.object == object && d.fact == id)
        {
            return Err(UNCERTAIN.into());
        }
        let mut graph = Graph::new();
        graph.observed(Stage::Acquire);
        let switch = action("switch", &name);
        agent::live::check_switch(&switch, source)?;
        self.check_activation(&switch, task)?;
        self.check(true)?;
        if !guard.valid() {
            return Err(STALE.into());
        }
        let h = probe::hwnd(peer);
        freefall_windows::win::input::activate_window(h);
        let start = Instant::now();
        while crate::scene::window() != peer && start.elapsed() < Duration::from_millis(900) {
            self.wait(15)?;
        }
        self.check(true)?;
        let target = crate::scene::Guard {
            window: peer,
            view: None,
            ..guard
        };
        let matches = || target.valid() && probe::pid_of(h) == pid && agent::title_matches(h, &name);
        if !matches() {
            return Err(STALE.into());
        }
        graph.observed(Stage::Transform);
        graph.begin()?;
        self.work.remember_document(peer, id, object, graph);
        let write_result = (|| -> Result<(), String> {
            if subtitle {
                let prior = if s
                    .split_whitespace()
                    .any(|w| matches!(w, "обнови" | "замени" | "update" | "replace"))
                {
                    self.work.receipt
                } else {
                    if self
                        .work
                        .documents
                        .iter()
                        .rev()
                        .skip(1)
                        .any(|d| d.peer == peer && d.object == Object::Subtitle)
                    {
                        return Err("Подзаголовок уже заполнялся. Явно запросите обновление.".into());
                    }
                    None
                };
                if self.work.current()?.0 != id || !matches() {
                    return Err(STALE.into());
                }
                let record = objects::subtitle(peer, &value, prior, save, matches)?;
                self.work.receipt = Some(record);
                self.verified_note = true;
            } else {
                let until=Instant::now()+Duration::from_millis(350);
                let mut waits=0;
                let empty=loop{
                    self.check(true)?;
                    if !matches(){return Err(STALE.into())}
                    if let Some(value)=crate::duplex::empty_destination(peer){break value}
                    if Instant::now()>=until{return Err("Блокнот не передал фокус полю. Ввод отменён.".into())}
                    waits+=1;
                    self.wait(12)?;
                };
                if self.trace {println!("doc_guard=bound waits={waits} empty={empty}");}
                if !empty
                    || self
                        .work
                        .documents
                        .iter()
                        .rev()
                        .skip(1)
                        .any(|d| d.peer == peer && d.object == Object::Text)
                {
                    let update = s
                        .split_whitespace()
                        .any(|w| matches!(w, "обнови" | "замени" | "update" | "replace"));
                    if !update || !matches() || !self.work.edit.as_ref().is_some_and(|r| r.unchanged(peer)) {
                        return Err("Назначение не пусто или изменилось. Перезапись отменена.".into());
                    }
                    self.execute(&action("press", "ctrl+a"), [0.; 4])?;
                    if !self.work.edit.as_ref().is_some_and(|r| r.unchanged(peer)) {
                        return Err(UNCERTAIN.into());
                    }
                }
                if !matches() || self.work.current()?.0 != id || !matches() {
                    return Err(STALE.into());
                }
                self.execute(&action("type", &value), [0.; 4])?;
                self.work.edit = crate::duplex::Receipt::confirm(peer, &value);
                self.verified_note = self.work.edit.is_some();
            }
            Ok(())
        })();
        let result = graph.finish(write_result.is_ok() && self.verified_note && matches());
        if let Some(last) = self.work.documents.back_mut() {
            last.graph = graph;
        }
        write_result?;
        if result != State::Verified {
            return Err(UNCERTAIN.into());
        }
        if save && !subtitle {
            let current = |d: &Drive| matches() && d.work.edit.as_ref().is_some_and(|r| r.unchanged(peer));
            if !current(self) {
                return Err(UNCERTAIN.into());
            }
            let dirty = note_dirty(peer, &name) == Some(true);
            let confirmed = || {
                file.as_ref().map_or_else(
                    || dirty && note_dirty(peer, &name) == Some(false),
                    |p| text_saved(p, &value),
                )
            };
            self.execute(&action("press", "ctrl+s"), [0.; 4])?;
            let start = Instant::now();
            while matches() && !confirmed() && start.elapsed() < Duration::from_millis(1200) {
                self.wait(20)?;
            }
            if !current(self) || !confirmed() {
                return Err("Ввод проверен, сохранение текста на диск не подтверждено.".into());
            }
        }
        if save {
            if let Some(last) = self.work.documents.back_mut() {
                last.graph.observed(Stage::Saved);
            }
            return Ok(Some(
                if !subtitle && file.is_none() {
                    "Ввод проверен. Блокнот подтвердил сохранение."
                } else {
                    "Ввод проверен. Документ сохранён на диск."
                }
                .into(),
            ));
        }
        Ok(Some("Результат перенесён и проверен.".into()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uncertain_dispatch_cannot_run_twice() {
        let mut g = Graph::new();
        assert!(g.begin().is_err());
        g.observed(Stage::Acquire);
        g.observed(Stage::Transform);
        g.begin().unwrap();
        assert_eq!(g.finish(false), State::Uncertain);
        assert!(g.begin().is_err());
    }
    #[test]
    fn aggregates_are_bounded() {
        assert_eq!(Op::Sum.apply(&[20., 25.]).as_deref(), Some("45"));
        assert!(Op::Sum.apply(&[]).is_none());
        assert_eq!(Op::parse("minimum maximum"), [Op::Min, Op::Max]);
        assert_eq!(Op::Count.apply(&[20., 25.]).as_deref(), Some("2"));
    }
    fn fixture_source(name: &str) -> Arc<Source> {
        Arc::new(Source::Label {
            owner: 1,
            pid: 10,
            birth: 200,
            name: name.into(),
        })
    }
    #[test]
    fn named_facts_share_a_revision_and_invalidate_together() {
        let source = fixture_source("first");
        let mut work = Work::default();
        work.add(Name::Text, "Период".into(), source.clone());
        for op in [Op::Min, Op::Max, Op::Sum] {
            work.add(
                Name::Aggregate(op),
                op.apply(&[125., 225., 270., 315.]).unwrap(),
                source.clone(),
            );
        }
        let phrase = "сумму, максимум и минимум с меткой";
        work.select(&Op::parse(phrase), requested_label(phrase), false).unwrap();
        assert_eq!(
            work.selected().unwrap().value,
            "Период · Сумма 935 · Максимум 315 · Минимум 125"
        );
        let id = work.selected.unwrap();
        work.remember_document(3, id, Object::Subtitle, Graph::new());
        work.add(Name::Aggregate(Op::Min), "42".into(), fixture_source("changed"));
        assert!(work.select(&Op::parse(phrase), requested_label(phrase), false).is_err());
        work.invalidate(&source);
        assert!(work.token().is_none());
        assert_eq!(work.facts.len(), 1);
        assert_eq!(work.documents[0].graph.0, [State::Invalidated; 5]);
    }
    #[test]
    fn facts_expire_and_never_cache_credentials() {
        for t in [
            "password",
            "код 1234",
            "https://example.org/?key=1",
            "=formula",
            "a@b.example",
            "1234567890",
        ] {
            assert_eq!(label_kind(t), None);
        }
        assert_eq!(label_kind("Продажи"), Some(Name::Text));
        assert_eq!(label_kind("https://example.org/report"), Some(Name::Url));
        assert_eq!(label_kind(r"C:\test\example.txt"), Some(Name::Path));
        let mut work = Work::default();
        for i in 0..22 {
            work.add(Name::Number, i.to_string(), fixture_source("counter"));
        }
        assert_eq!(work.facts.len(), 16);
        work.facts.back_mut().unwrap().at -= Duration::from_secs(601);
        assert!(work.current().is_err());
        assert!(work.facts.is_empty());
    }
}
