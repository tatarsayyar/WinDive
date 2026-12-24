//! Browser tab switching helper and window caption reader.
use super::*;

fn relative_tab_key(task: &str) -> Option<&'static str> {
    let request = task.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    let words = request.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.as_str() {
        "перейти" | "перейди" | "переключи" | "переключись" | "переключить"
        | "переключи вкладку" | "переключить вкладку" | "другая вкладка" | "другую вкладку"
        | "на другую вкладку" | "перейди на другую вкладку" | "перейти на другую вкладку"
        | "переключись на другую вкладку" | "переключись на следующую вкладку"
        | "перейди на следующую вкладку" | "следующая вкладка" | "следующую вкладку"
        | "switch" | "switch tab" | "switch tabs" | "switch to another tab" | "next tab" => Some("ctrl+tab"),
        "предыдущая вкладка" | "предыдущую вкладку" | "перейди на предыдущую вкладку"
        | "переключись на предыдущую вкладку" | "previous tab" | "switch to the previous tab" => Some("ctrl+shift+tab"),
        _ => None,
    }
}

pub(in crate::drive) fn local_relative_tab(task: &str) -> bool {
    relative_tab_key(task).is_some() && browser(scene::window())
}

fn strip_bounds(owner: isize) -> Option<[i32; 4]> {
    use windows::Win32::{Foundation::RECT, UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::GetWindowRect}};
    let h = probe::hwnd(owner);
    let mut rect = RECT::default();
    unsafe { GetWindowRect(h, &mut rect) }.ok()?;
    let dpi = unsafe { GetDpiForWindow(h) }.max(96) as i32;
    Some([rect.left, rect.top, rect.right, rect.top + 56 * dpi / 96])
}

fn browser_tabs(nodes: &[LiveControl], owner: isize) -> impl Iterator<Item = &LiveControl> {
    let strip = strip_bounds(owner);
    let tabs = nodes.iter().filter(|n| {
        n.kind == crate::platform::uia::control::TAB_ITEM
            && n.enabled
            && n.rect[2] > n.rect[0]
            && n.rect[3] > n.rect[1]
    });
    let top = tabs.clone().map(|n| n.rect[1]).min();
    tabs.filter(move |n| {
        top.is_some_and(|y| n.rect[1].abs_diff(y) <= 12)
            && strip.is_some_and(|[_, y, _, bottom]| (y..bottom).contains(&n.rect[1]))
    })
}

fn selected_browser_tab(nodes: &[LiveControl], owner: isize) -> Option<&[i32]> {
    let mut selected = browser_tabs(nodes, owner).filter(|n| n.selected == Some(true));
    let first = selected.next()?;
    (!first.runtime_id.is_empty() && selected.next().is_none()).then_some(first.runtime_id.as_slice())
}

fn adjacent_tab(mut tabs: Vec<&LiveControl>, reverse: bool) -> Option<Vec<i32>> {
    if tabs.len() < 2 { return None; }
    tabs.sort_by_key(|n| n.rect[0]);
    if tabs.windows(2).any(|p| p[0].rect[0] == p[1].rect[0]) { return None; }
    let mut selected = tabs.iter().enumerate().filter(|(_, n)| n.selected == Some(true));
    let (i, old) = selected.next()?;
    if selected.next().is_some()
        || old.runtime_id.is_empty()
        || tabs.iter().filter(|n| n.runtime_id == old.runtime_id).count() != 1
    {
        return None;
    }
    let next = if reverse { (i + tabs.len() - 1) % tabs.len() } else { (i + 1) % tabs.len() };
    let id = &tabs[next].runtime_id;
    (!id.is_empty() && tabs.iter().filter(|n| n.runtime_id == *id).count() == 1).then(|| id.clone())
}

pub(in crate::drive) fn relative_tab_task(drive: &mut Drive, task: &str) -> ResultOf<Option<&'static str>> {
    let owner = scene::window();
    let Some(key) = relative_tab_key(task).filter(|_| browser(owner)) else { return Ok(None) };
    let _motion = crate::platform::win::monitor::watch_motion();
    let check = |physical| {
        scene::window() == owner
            && physical != u64::MAX
            && crate::platform::win::monitor::user_input_count() == physical
    };
    let frame = drive.nav.observer().read(640)?;
    if frame.window != owner || !frame.valid() || !check(drive.physical) { return Err(STALE.into()); }
    if browser_tabs(&frame.nodes, owner).count() < 2 {
        return Err(crate::i18n::bi(
            "Two browser tabs could not be confirmed.",
            "Не удалось подтвердить две вкладки браузера.",
        ).into());
    }
    let destination = adjacent_tab(browser_tabs(&frame.nodes, owner).collect(), key == "ctrl+shift+tab")
        .ok_or_else(|| crate::i18n::bi("Cannot identify the adjacent tab.", "Не удалось определить соседнюю вкладку.").to_owned())?;
    drive.check(true)?;
    if !check(drive.physical) { return Err(STALE.into()); }
    drive.execute(&action("press", key), [0.; 4])?;
    let started = Instant::now();
    let until = started + Duration::from_millis(1100);
    let mut selected_since = None::<Instant>;
    loop {
        drive.check(true)?;
        if !check(drive.physical) { return Err(STALE.into()); }
        let confirmed = drive.nav.observer().read(180).is_ok_and(|current| {
            current.window == owner
                && current.valid()
                && current.time >= started
                && selected_browser_tab(&current.nodes, owner) == Some(destination.as_slice())
                && !browser_tabs(&current.nodes, owner).any(|n| n.focus && n.runtime_id != destination)
        });
        if confirmed {
            if selected_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(260) { break; }
        } else {
            selected_since = None;
        }
        if Instant::now() >= until {
            return Err(crate::i18n::bi("Tab change could not be confirmed.", "Смена вкладки не подтверждена.").into());
        }
        thread::sleep(Duration::from_millis(15));
    }
    drive.check(true)?;
    if !check(drive.physical) { return Err(STALE.into()); }
    if drive.trace {
        println!("relative_tab moves=1 confirmed=true identity=true held={}", drive.held_count());
    }
    Ok(Some(crate::i18n::bi("Tab switched.", "Вкладка переключена.")))
}

pub(super) fn caption(window: isize) -> Vec<u16> {
    let mut title = vec![0; 512];
    // SAFETY: a bounded caller-owned UTF-16 buffer, used for comparison only.
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(probe::hwnd(window), &mut title) };
    title.truncate(n.max(0) as usize);
    title
}

#[test]
fn adjacent_tab_uses_visual_order_and_requires_unique_identity() {
    let tab = |x, id, selected| LiveControl {
        rect: [x, 0, x + 40, 30],
        runtime_id: vec![id],
        selected: Some(selected),
        ..Default::default()
    };
    let a = tab(0, 1, true);
    let b = tab(50, 2, false);
    let c = tab(100, 3, false);
    assert_eq!(adjacent_tab(vec![&c, &a, &b], false), Some(vec![2]));
    assert_eq!(adjacent_tab(vec![&c, &a, &b], true), Some(vec![3]));
    assert!(adjacent_tab(vec![&a, &tab(50, 1, false)], false).is_none());
    assert!(adjacent_tab(vec![&a, &tab(50, 2, true)], false).is_none());
}
