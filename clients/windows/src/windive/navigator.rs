//! Voice control for the foreground window, with local observation and conservative confirmation.
use super::{
    commands::{self, Intent},
    feedback, hints,
    scene::{Frame, Guard, Watcher},
};
use freefall_client_core::{backend::Input, lines::Button, plan::PlannedEvent as E, protocol::Mode};
use freefall_windows::win::{ax::LiveControl as Node, input::WinInput};
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::*};
const CHANGED: &str = "Окно или элемент изменились. Покажите номера заново.";
pub(super) const MISSING: &str = "Элемент не найден. Скажите «Покажи номера» или «Покажи сетку».";
type R<T> = Result<T, String>;
type Rect = [i32; 4];

#[derive(Default)]
pub struct Navigator {
    pub screen: super::panorama::Selection,
    watcher: Option<Watcher>,
    spoken: bool,
    persist_speech: bool,
    context: Option<Context>,
    pub(super) hint: Option<(isize, Rect)>,
    last: Option<String>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Activate,
    Focus,
    Toggle(bool),
}
impl Pending {
    fn for_intent(intent: &Intent, offered: Option<Self>) -> Self {
        match intent {
            Intent::Set(_, state) => Self::Toggle(*state),
            Intent::Focus(_) => Self::Focus,
            Intent::Press(q) if q.starts_with("номер ") => offered.unwrap_or_default(),
            Intent::Next(_) | Intent::Choose(_) | Intent::Commit => offered.unwrap_or_default(),
            _ => Self::Activate,
        }
    }
    fn desired(self) -> Option<bool> {
        if let Self::Toggle(v) = self { Some(v) } else { None }
    }
    fn satisfied(self, n: &Node) -> R<bool> {
        match self {
            Self::Toggle(value) => n
                .toggle
                .map(|v| v == value)
                .ok_or_else(|| "Нет доступного флажка".into()),
            Self::Focus => Ok(n.focus),
            Self::Activate => Ok(false),
        }
    }
}
fn refresh(nodes: &[Node], previous: &Node) -> R<Node> {
    let mut found = nodes.iter().filter(|n| n.same(previous) && n.enabled);
    let first = found.next().ok_or(CHANGED)?;
    if found.next().is_some() {
        return Err(CHANGED.into());
    }
    Ok(first.clone())
}
struct Context {
    pending: Pending,
    guard: Guard,
    created: Instant,
    choices: Vec<Node>,
    index: usize,
    grid: Option<Rect>,
}
fn cells(r: Rect) -> Vec<Rect> {
    let [x, y, right, bottom] = r;
    (0..9)
        .map(|i| {
            let c = i % 3;
            let row = i / 3;
            [
                x + (right - x) * c / 3,
                y + (bottom - y) * row / 3,
                x + (right - x) * (c + 1) / 3,
                y + (bottom - y) * (row + 1) / 3,
            ]
        })
        .collect()
}
fn point(r: Rect) -> (i32, i32) {
    (r[0].midpoint(r[2]), r[1].midpoint(r[3]))
}
fn owns(g: &Guard, (x, y): (i32, i32)) -> bool {
    g.valid()
        && g.view.is_some_and(|v| v.contains((x, y)))
        && unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT).0 as isize == g.window }
}
fn send(input: &mut WinInput, events: &[E]) -> R<()> {
    input.post(events, Mode::Drive, None).map(|_| ())
}
pub(super) fn click(input: &mut WinInput, g: &Guard, p: (i32, i32)) -> R<()> {
    if !owns(g, p) {
        return Err(CHANGED.into());
    }
    let button = Button::Left;
    let posted = send(
        input,
        &[
            E::MouseMove {
                x: p.0 as f64,
                y: p.1 as f64,
            },
            E::MouseDown { button },
            E::MouseUp { button },
        ],
    );
    let release = input.release_all();
    posted?;
    release?;
    Ok(())
}
pub(super) fn drag(input: &mut WinInput, g: &Guard, observer: &Watcher, source: &Node, destination: &Node) -> R<()> {
    let (a, b) = (source.center(), destination.center());
    drag_points(input, g, a, b, |end| {
        observer.verify(if end { destination } else { source }, g)
    })
}
// Preserve one physical down/up pair for an entire pen gesture, including closed loops.
// Stop on foreground change, input takeover or loss of ownership anywhere along the curve.
pub(super) fn pencil(input: &mut WinInput, g: &Guard, points: &[(i32,i32)]) -> R<()> {
    if !(2..=1200).contains(&points.len()) || !points.iter().all(|&p| owns(g,p)) {
        return Err(CHANGED.into());
    }
    let button=Button::Left;
    let draw=(|| -> R<()> {
        for (i,&(x,y)) in points.iter().enumerate() {
            if !owns(g,(x,y)) {return Err(CHANGED.into());}
            input.pencil_move(x,y)?;
            if i==0 {
                if !owns(g,(x,y)) {return Err(CHANGED.into());}
                send(input,&[E::MouseDown{button}])?;
            }
            // Give Paint a rendering opportunity before lifting at the end of a curve.
            let delay=if i==0 || i+1==points.len() {12} else {5};
            std::thread::sleep(Duration::from_millis(delay));
        }
        if !g.valid() {return Err(CHANGED.into());}
        send(input,&[E::MouseUp{button}])
    })();
    let release=input.release_all();
    draw?;
    release?;
    Ok(())
}

pub(super) fn drag_points(
    input: &mut WinInput,
    g: &Guard,
    a: (i32, i32),
    b: (i32, i32),
    verify: impl Fn(bool) -> R<()>,
) -> R<()> {
    verify(true)?;
    if a == b || !owns(g, a) || !owns(g, b) {
        return Err(CHANGED.into());
    }
    let button = Button::Left;
    let posted = (|| -> R<()> {
        send(
            input,
            &[E::MouseMove {
                x: a.0 as f64,
                y: a.1 as f64,
            }],
        )?;
        if !owns(g, a) {
            return Err(CHANGED.into());
        }
        verify(false)?;
        send(input, &[E::MouseDown { button }])?;
        let began = Instant::now();
        for i in 1..=12 {
            let due = began + Duration::from_millis(i as u64 * 11);
            if let Some(left) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(left);
            }
            if !g.valid() {
                return Err(CHANGED.into());
            }
            let x = (a.0 + (b.0 - a.0) * i / 12) as f64;
            let y = (a.1 + (b.1 - a.1) * i / 12) as f64;
            send(input, &[E::MouseMove { x, y }])?;
        }
        if !g.valid() {
            return Err(CHANGED.into());
        }
        verify(true)?;
        send(input, &[E::MouseUp { button }])
    })();
    let release = input.release_all();
    posted?;
    release?;
    Ok(())
}
fn delivered(old: &[Node], new: &[Node], source: &Node, destination: &Node) -> bool {
    let id = |n: &&Node| {
        n.kind == source.kind
            && n.name == source.name
            && ((!source.runtime_id.is_empty() && n.runtime_id == source.runtime_id)
                || (!source.id.is_empty() && n.id == source.id))
    };
    if old.iter().filter(id).count() != 1 {
        return false;
    }
    let mut candidates = new.iter().filter(id);
    let Some(after) = candidates.next() else { return false };
    if candidates.next().is_some() || after.rect == source.rect {
        return false;
    }
    let (x, y) = after.center();
    // Reflow after a drop can move a whole list or panel. In that case
    // require the very same unique destination, not a neighbour in its old place.
    let same_target = |n: &&Node| {
        n.kind == destination.kind
            && n.name == destination.name
            && if !destination.runtime_id.is_empty() {
                n.runtime_id == destination.runtime_id
            } else {
                !destination.id.is_empty() && n.id == destination.id
            }
    };
    let bounds = if destination.runtime_id.is_empty() && destination.id.is_empty() {
        destination.rect
    } else {
        if old.iter().filter(same_target).count() != 1 {
            return false;
        }
        let mut targets = new.iter().filter(same_target);
        let Some(target) = targets.next() else { return false };
        if targets.next().is_some() || target.same(after) {
            return false;
        }
        target.rect
    };
    let [l, t, r, b] = bounds;
    x >= l && x < r && y >= t && y < b
}
fn verify(before: &Frame, after: &Frame, n: &Node, desired: Option<bool>, focus: bool) -> Option<&'static str> {
    if before.window != after.window || before.pid != after.pid || before.born != after.born {
        return None;
    }
    let mut exact = after.nodes.iter().filter(|m| m.same(n));
    let found = exact.next();
    if exact.next().is_some() {
        return None;
    }
    if let Some(want) = desired {
        return (found?.toggle == Some(want)).then_some("Состояние флажка подтверждено");
    }
    if focus || n.kind == 50004 {
        return found?.focus.then_some("Фокус подтверждён");
    }
    if let Some(m) = found {
        if m.toggle != n.toggle && m.toggle.is_some() {
            return Some(if n.kind == 50002 {
                "Флажок переключён"
            } else {
                "Состояние кнопки изменилось"
            });
        }
        if m.selected == Some(true) && n.selected != Some(true) {
            return Some("Выбор подтверждён");
        }
        if m.expanded != n.expanded && m.expanded.is_some() {
            return Some("Состояние списка изменилось");
        }
    }
    // An unrelated change (clock, cursor or animation) must never prove a click.
    if !n.id.is_empty()
        && n.id.ends_with("Button")
        && before
            .nodes
            .iter()
            .any(|v| v.id == "CalculatorResults" && after.nodes.iter().any(|m| m.id == v.id && m.name != v.name))
    {
        return Some("Показание Калькулятора изменилось");
    }
    None
}
impl Navigator {
    pub(crate) fn restore_speech(&mut self) {
        self.spoken = crate::settings::audio().spoken;
        self.persist_speech = true;
    }
    pub fn start(&mut self) {
        self.watcher.get_or_insert_with(Watcher::new);
    }
    pub(super) fn observer(&mut self) -> &Watcher {
        self.watcher.get_or_insert_with(Watcher::new)
    }
    pub fn cancel(&mut self) {
        self.context = None;
        self.last = None;
        hints::hide();
        feedback::quiet();
    }
    pub fn remember_edit(&mut self, confirmed: bool) {
        self.last = Some(
            if confirmed {
                "Ввод подтверждён"
            } else {
                "Текст отправлен, ввод не подтверждён"
            }
            .into(),
        );
    }
    pub fn respond(&self, message: &str) {
        if self.spoken {
            let _ = feedback::say(message);
        }
    }
    fn previous(&self) -> R<&Context> {
        self.context
            .as_ref()
            .filter(|ctx| ctx.guard.valid() && ctx.created.elapsed() < Duration::from_secs(12))
            .ok_or_else(|| CHANGED.into())
    }
    fn display(&mut self, g: &Guard, choices: Vec<Node>, index: usize, numbered: bool, pending: Pending) -> R<String> {
        if choices.is_empty() || index >= choices.len() {
            return Err(MISSING.into());
        }
        let view = g.view.ok_or(CHANGED)?;
        let rects = if numbered {
            choices
                .iter()
                .take(99)
                .map(|n| view.clip(n.rect).ok_or(CHANGED))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vec![view.clip(choices[index].rect).ok_or(CHANGED)?]
        };
        if !g.valid() {
            return Err(CHANGED.into());
        }
        if numbered {
            hints::show(g.window, rects, true, false)?;
        } else {
            hints::hide();
            self.hint = Some((g.window, rects[0]));
        }
        let note = if numbered {
            format!("Видно номеров — {}. Скажите «Нажми номер два»", choices.len().min(99))
        } else {
            format!(
                "Выбрано {} из {}. Скажите «Нажми» или «Другую»",
                index + 1,
                choices.len()
            )
        };
        self.context = Some(Context {
            guard: g.clone(),
            created: Instant::now(),
            choices,
            index,
            grid: None,
            pending,
        });
        Ok(note)
    }
    fn resolve(&self, frame: &Frame, q: &str, pending: Pending) -> R<Vec<Node>> {
        if let Some(i) = q.strip_prefix("номер ").and_then(commands::number) {
            let ctx = self.previous()?;
            let n = ctx.choices.get(i - 1).ok_or(MISSING)?;
            return Ok(vec![refresh(&frame.nodes, n)?]);
        }
        let choices = commands::filtered(&frame.nodes, q, pending == Pending::Focus, pending.desired().is_some());
        if choices.is_empty() {
            return Err(MISSING.into());
        }
        Ok(choices)
    }
    pub fn run(&mut self, intent: Intent, mut g: Guard, input: &mut WinInput, task: &str) -> R<String> {
        self.hint = None;
        if !g.valid() {
            return Err(CHANGED.into());
        }
        if !matches!(
            intent,
            Intent::Voice(_) | Intent::Dictate(_) | Intent::Hide | Intent::Read | Intent::Back | Intent::Screen(_)
        ) {
            g.view = Some(self.screen.bind(g.window)?);
        }
        let speaking = matches!(intent, Intent::Voice(_));
        let announcement = match &intent {
            Intent::Screen(n) => Some(feedback::screen_reply(*n)),
            _ => None,
        };
        let result = match self.perform(intent, &g, input, task) {
            Ok(status) => status,
            Err(reason) => {
                self.last = Some(reason.clone());
                return Err(reason);
            }
        };
        self.last = Some(result.clone());
        if !speaking {
            self.respond(announcement.as_deref().unwrap_or(&result));
        }
        Ok(result)
    }
    fn perform(&mut self, intent: Intent, g: &Guard, input: &mut WinInput, task: &str) -> R<String> {
        use Intent::*;
        match intent {
            Voice(on) => {
                if on {
                    feedback::say("Голосовые ответы включены")?;
                }
                if !on {
                    feedback::quiet()
                }
                if self.persist_speech {
                    let mut audio = crate::settings::audio();
                    audio.spoken = on;
                    crate::settings::save_audio(&audio)?;
                }
                self.spoken = on;
                return Ok(if on {
                    "Голосовые ответы включены"
                } else {
                    "Озвучка выключена"
                }
                .into());
            }
            Dictate(_) => return Err("Завершите сеанс и нажмите «Диктовать текст», чтобы печатать голосом.".into()),
            Hide => {
                self.cancel();
                return Ok("Подсказки скрыты".into());
            }
            Screen(n) => {
                let selection = super::panorama::Selection::choose(n)?;
                self.screen = selection;
                self.cancel();
                return Ok(selection.description());
            }
            Read => return self.last.clone().ok_or("Ещё нет результата".into()),
            Back => {
                self.context = None;
                hints::hide();
                if !g.valid() {
                    return Err(CHANGED.into());
                }
                super::drive::dispatch(input, &serde_json::json!({"action":"press","value":"alt+tab"}), [0.; 4])?;
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(240) {
                    if super::scene::window() != g.window {
                        return Ok("Активное окно сменилось".into());
                    }
                    std::thread::sleep(Duration::from_millis(12));
                }
                return Ok("Переход отправлен, смена окна не подтверждена".into());
            }
            Grid | Zoom(_) | Point(_) => {
                let b = g.view.ok_or(CHANGED)?.bounds;
                let r = match intent {
                    Grid => b,
                    Zoom(i) | Point(i) => {
                        if !hints::visible_for(g.window) {
                            return Err("Сетка скрыта. Скажите «Покажи сетку».".into());
                        }
                        let prev = self.previous()?.grid.ok_or("Сначала скажите «Покажи сетку»")?;
                        let part = *cells(prev).get(i.saturating_sub(1)).ok_or("Номер клетки от 1 до 9")?;
                        if matches!(intent, Point(_)) {
                            self.context = None;
                            hints::hide();
                            click(input, g, point(part))?;
                            return Ok("Клик отправлен. Результат проверьте на экране".into());
                        }
                        part
                    }
                    _ => unreachable!(),
                };
                if r[2] - r[0] < 12 || r[3] - r[1] < 12 {
                    return Err("Достигнут предел увеличения".into());
                }
                hints::show(g.window, cells(r), true, true)?;
                self.context = Some(Context {
                    guard: g.clone(),
                    created: Instant::now(),
                    choices: vec![],
                    index: 0,
                    grid: Some(r),
                    pending: Pending::Activate,
                });
                return Ok("Сетка. Скажите «Приблизь пять» или «Нажми клетку пять»".into());
            }
            _ => {}
        }
        let view = g.view.ok_or(CHANGED)?;
        // Contextual actions need the current state, even when geometry is unchanged.
        let revisit = matches!(&intent, Next(_) | Choose(_) | Commit | Set(_, _) | Focus(_))
            || matches!(&intent,Press(q) if q.starts_with("номер "));
        let mut before = if revisit {
            self.observer().read(370)?
        } else {
            self.observer().cached().map_or_else(|| self.observer().read(370), Ok)?
        };
        if !g.valid() || !before.valid() {
            return Err(CHANGED.into());
        }
        view.filter(&mut before.nodes);
        let pending = Pending::for_intent(&intent, self.context.as_ref().map(|ctx| ctx.pending));
        let focus = pending == Pending::Focus;
        let want = pending.desired();
        let selected = match intent {
            Numbers => {
                let mut all: Vec<_> = before.nodes.iter().filter(|n| n.actionable()).cloned().collect();
                all.sort_by_key(|v| (v.rect[1], v.rect[0]));
                all.truncate(99);
                return self.display(g, all, 0, true, pending);
            }
            Watch(q) => {
                let start = Instant::now();
                while g.valid() && start.elapsed() < Duration::from_secs(8) {
                    let choices = commands::matches(&before.nodes, &q, false);
                    if !choices.is_empty() {
                        return self.display(g, choices, 0, false, pending);
                    }
                    std::thread::sleep(Duration::from_millis(95));
                    before = self.observer().read(310)?;
                    view.filter(&mut before.nodes);
                }
                return Err("Наблюдение остановлено, элемент не обнаружен".into());
            }
            See(q) => {
                let matches = self.resolve(&before, &q, pending)?;
                return self.display(g, matches, 0, false, pending);
            }
            Next(_) | Choose(_) | Commit => {
                let ctx = self.previous()?;
                let count = ctx.choices.len();
                if count == 0 {
                    return Err(MISSING.into());
                }
                let index = match intent {
                    Next(d) => (ctx.index as i32 + d).rem_euclid(count as i32) as usize,
                    Choose(n) => n.saturating_sub(1),
                    _ => ctx.index,
                };
                let n = refresh(&before.nodes, ctx.choices.get(index).ok_or(MISSING)?)?;
                if intent != Commit {
                    return self.display(g, ctx.choices.clone(), index, false, pending);
                }
                n
            }
            Drag(from, to) => {
                // A numbered drop is always tied to the same generation, foreground and rectangles.
                let mut fresh = self.observer().read(310)?;
                view.filter(&mut fresh.nodes);
                let a = self.resolve(&fresh, &from, Pending::Activate)?;
                let b = self.resolve(&fresh, &to, Pending::Activate)?;
                if a.len() != 1
                    || b.len() != 1
                    || (!from.starts_with("номер ") && commands::score(&a[0], &from) < 5)
                    || (!to.starts_with("номер ") && commands::score(&b[0], &to) < 5)
                {
                    return Err("Уточните оба элемента по номерам".into());
                }
                if !fresh.valid() || !g.valid() {
                    return Err(CHANGED.into());
                }
                self.context = None;
                hints::hide();
                drag(input, g, self.observer(), &a[0], &b[0])?;
                let deadline = Instant::now() + Duration::from_millis(175);
                let mut moved = false;
                while g.valid() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(16));
                    let wait = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
                    if wait == 0 {
                        break;
                    }
                    let Ok(mut after) = self.observer().read(wait) else {
                        break;
                    };
                    if !g.valid()
                        || !after.valid()
                        || after.window != fresh.window
                        || after.pid != fresh.pid
                        || after.born != fresh.born
                    {
                        break;
                    }
                    view.filter(&mut after.nodes);
                    if delivered(&fresh.nodes, &after.nodes, &a[0], &b[0]) {
                        moved = true;
                        break;
                    }
                }
                return Ok(if moved {
                    "Положение элемента изменилось"
                } else {
                    "Перетаскивание завершено, результат не подтверждён"
                }
                .into());
            }
            Press(ref q) | Focus(ref q) | Set(ref q, _) => {
                let press_number = q.starts_with("номер ");
                let mut items = self.resolve(&before, q, pending)?;
                if items.len() > 1 {
                    return self.display(g, items, 0, true, pending);
                }
                let n = items.remove(0);
                if !press_number && commands::score(&n, q) < 5 {
                    return self.display(g, vec![n], 0, false, pending);
                }
                n
            }
            _ => unreachable!(),
        };
        hints::hide();
        self.context = None;
        if !g.valid() || !before.valid() {
            return Err(CHANGED.into());
        }
        if !focus && super::drive::session::denied(&selected.name, task) {
            return Err("Для этого действия требуется подтверждение вручную.".into());
        }
        if pending.satisfied(&selected)? {
            return Ok(if focus {
                "Поле уже в фокусе"
            } else {
                "Флажок уже в нужном состоянии"
            }
            .into());
        }
        // Never act on new coordinates of an element selected earlier by number.
        crate::overlay::target(g.window, &selected.name, selected.rect, focus);
        let watcher = self.observer();
        let handled = match watcher.act(selected.clone(), focus, g.clone()) {
            Err(err) if err == "Проверьте состояние после задержки" => {
                if !g.valid() || !before.valid() {
                    return Err(CHANGED.into());
                }
                // Queue observation behind the ambiguous invocation. Never replay it.
                if let Ok(mut after) = watcher.read(135)
                    && g.valid()
                {
                    view.filter(&mut after.nodes);
                    if let Some(result) = verify(&before, &after, &selected, want, focus) {
                        return Ok(result.into());
                    }
                }
                return Ok("Нет подтверждения действия. Проверьте окно перед повтором.".into());
            }
            result => result?,
        };
        if !handled {
            if want.is_some() || focus {
                return Err("Действие недоступно для этого элемента".into());
            }
            click(input, g, selected.center())?;
        }
        let deadline = Instant::now() + Duration::from_millis(190);
        while g.valid() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            let remain = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
            if remain == 0 {
                break;
            }
            let Ok(mut after) = watcher.read(remain) else {
                break;
            };
            if !g.valid() {
                return Err(CHANGED.into());
            }
            view.filter(&mut after.nodes);
            if let Some(result) = verify(&before, &after, &selected, want, focus) {
                return Ok(result.into());
            }
            if before.nodes != after.nodes && want.is_none() && !focus {
                return Ok("Интерфейс изменился, итог действия не подтверждён".into());
            }
        }
        Ok("Действие отправлено, результат не подтверждён".into())
    }
}
