//! Data belongs to the session. Only opaque references cross the planner boundary.
//! A receipt authorises observation, never a replay of an uncertain write.
use super::*;
use crate::excel::objects::{self, Table};
use freefall_windows::win::probe;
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
    fact: Option<Fact>,
    next: u64,
    edit: Option<crate::duplex::Receipt>,
    receipt: Option<([u8; 32], [u8; 32])>,
    last: Option<(isize, u64, Graph)>,
}
struct Fact {
    id: u64,
    value: String,
    source: Source,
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
#[derive(Clone, Copy)]
enum Op {
    Sum,
    Mean,
    Min,
    Max,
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
        };
        let s = y.to_string();
        (y.is_finite() && s.len() <= 24 && !private_text(&s)).then_some(s)
    }
    fn parse(s: &str) -> Option<Self> {
        let mut found = None;
        for w in s.split(|c: char| !c.is_alphabetic()) {
            let op = match w {
                "сумма" | "сумму" | "итог" | "sum" | "total" => Self::Sum,
                "среднее" | "average" | "mean" => Self::Mean,
                "максимум" | "maximum" => Self::Max,
                "минимум" | "minimum" => Self::Min,
                _ => continue,
            };
            if found.is_some() {
                return None;
            }
            found = Some(op)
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
}
#[derive(Clone, Copy)]
struct Graph([State; 4]);
impl Graph {
    fn new() -> Self {
        Self([State::Pending; 4])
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
    pub(super) fn observe_number(
        &mut self,
        owner: isize,
        task: &str,
        value: &str,
        labels: impl Iterator<Item = String>,
    ) {
        // Never promote arbitrary answers or PINs. A model cannot mint a fact.
        let normalized = value.trim().trim_end_matches('.');
        if normalized.is_empty()
            || normalized.len() > 8
            || !normalized.bytes().all(|b| b.is_ascii_digit())
            || sensitive(task)
            || private_text(task)
            || private_text(normalized)
        {
            return;
        }
        let q = task.to_lowercase();
        if ![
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
        .any(|s| q.contains(s))
            || [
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
        self.fact = None;
        let mut candidates = labels.filter(|s| {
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
        self.next += 1;
        self.fact = Some(Fact {
            id: self.next,
            source,
            value: normalized.to_owned(),
            at: Instant::now(),
        });
    }
    fn acquire(&mut self, op: Op) -> Result<(), String> {
        let source = objects::read()?;
        let value = op.apply(&source.numbers).ok_or(STALE)?;
        let source = Source::Range(source);
        if !source.current() {
            return Err(STALE.into());
        }
        if self
            .fact
            .as_ref()
            .is_some_and(|f| f.source == source && f.value == value)
        {
            self.fact.as_mut().unwrap().at = Instant::now();
            return Ok(());
        }
        self.next += 1;
        self.fact = Some(Fact {
            id: self.next,
            source,
            value,
            at: Instant::now(),
        });
        Ok(())
    }
    pub(super) fn current(&mut self) -> Result<(u64, String), String> {
        if let Some(f) = &self.fact
            && f.at.elapsed() < Duration::from_secs(600)
            && f.source.current()
        {
            return Ok((f.id, f.value.clone()));
        }
        self.fact = None;
        if let Some(t) = self.last.as_mut() {
            t.2.0.fill(State::Invalidated);
        }
        Err(STALE.into())
    }
    pub(super) fn token(&self) -> Option<String> {
        self.fact.as_ref().map(|f| format!("$fact_{}", f.id))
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
        if !write && !crate::excel::foreground() {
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
        if crate::excel::foreground()
            && chart
            && !write
            && s.split_whitespace()
                .any(|w| matches!(w, "создай" | "построй" | "create" | "build"))
            && (s.contains("столбчат") || s.contains("column chart"))
            && (s.contains("выделен") || s.contains("select"))
        {
            self.check(true)?;
            objects::chart(|| guard.valid())?;
            return Ok(Some("Диаграмма создана. Ряд данных проверен.".into()));
        }
        if chart {
            return Ok(None);
        }
        let from_range = crate::excel::foreground() && (s.contains("выделен") || s.contains("select"));
        if from_range && let Some(op) = Op::parse(&s) {
            self.check(true)?;
            if let Err(e) = self.work.acquire(op) {
                self.work.fact = None;
                return if write { Err(e) } else { Ok(None) };
            }
            if !write && !s.contains(" и ") && !s.contains(" and ")
                || !write && (s.ends_with("только числом.") || s.ends_with("только числом"))
            {
                let (_, value) = self.work.current()?;
                return Ok(Some(format!("Ответ · {value}")));
            }
        }
        if !write || !references(&s) || self.work.fact.is_none() {
            return Ok(None);
        }
        let Some((peer, pid, name)) = named_peer(&s, source) else {
            return Ok(None);
        };
        let subtitle = s.contains("подзаголов") || s.contains("subtitle");
        if !subtitle && !(s.contains("цифрами") || s.contains("только число") || s.contains("number only"))
        {
            return Ok(None);
        }
        if s.contains("слайд") && !(s.contains("текущ") || s.contains("активн"))
            || (s.contains("slide") && !s.contains("current") && !s.contains("active"))
        {
            return Ok(None);
        }
        let (id, value) = self.work.current()?;
        if self.work.last.is_some_and(|(h, i, _)| h == peer && i == id) {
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
        if !matches() || self.work.current()?.0 != id || !matches() {
            return Err(STALE.into());
        }
        graph.observed(Stage::Transform);
        graph.begin()?;
        self.work.last = Some((peer, id, graph));
        let write_result = (|| -> Result<(), String> {
            if subtitle {
                let prior = if s
                    .split_whitespace()
                    .any(|w| matches!(w, "обнови" | "замени" | "update" | "replace"))
                {
                    self.work.receipt
                } else {
                    None
                };
                let record = objects::subtitle(peer, &value, prior, matches)?;
                self.work.receipt = Some(record);
                self.verified_note = true;
            } else {
                if !crate::duplex::empty_destination(peer) {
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
                self.verified_note &= self.work.edit.is_some();
            }
            Ok(())
        })();
        let result = graph.finish(write_result.is_ok() && self.verified_note && matches());
        self.work.last = Some((peer, id, graph));
        write_result?;
        if result != State::Verified {
            return Err(UNCERTAIN.into());
        }
        if s.contains("сохрани") || s.split_whitespace().any(|w| w == "save") {
            if !matches() {
                return Err(UNCERTAIN.into());
            }
            self.execute(&action("press", "ctrl+s"), [0.; 4])?;
            return Ok(Some("Ввод проверен. Команда сохранения отправлена.".into()));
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
        assert!(Op::parse("minimum maximum").is_none());
    }
}
