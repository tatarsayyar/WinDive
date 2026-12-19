//! The API key stays in the existing edit control. This page only owns public model IDs.
use super::*;

struct Catalog {
    models: Vec<String>,
    matches: Vec<usize>,
    offset: usize,
}
thread_local! {static PAGE:RefCell<Option<Catalog>>=const{RefCell::new(None)};}
pub fn open() -> bool {
    PAGE.with_borrow(Option::is_some)
}

pub fn show(hwnd: HWND, models: Vec<String>) {
    set(child(hwnd, SEARCH), "");
    PAGE.replace(Some(Catalog {
        models,
        matches: vec![],
        offset: 0,
    }));
    filter(hwnd);
    render_page(hwnd, true);
    status(
        hwnd,
        if PROVIDER.get() == Provider::OpenCode {
            bi("Select an OpenCode model that supports images and click Test model.", "Модели из OpenCode. Выберите вариант с поддержкой изображений и нажмите «Проверить модель».")
        } else {
            bi("Includes models with unknown image support. Test your choice.", "Показаны модели с изображениями и модели без данных о поддержке. Проверьте выбранную модель.")
        },
        false,
    );
}

pub fn filter(hwnd: HWND) {
    let words = text(child(hwnd, SEARCH)).to_lowercase();
    PAGE.with_borrow_mut(|p| {
        let Some(p) = p else { return };
        p.offset = 0;
        p.matches = p
            .models
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let label = id.to_lowercase();
                words
                    .split_whitespace()
                    .all(|word| label.contains(word))
                    .then_some(index)
            })
            .collect();
    });
    refresh(hwnd);
}
pub fn row(id: i32) -> Option<String> {
    PAGE.with_borrow(|p| {
        let page = p.as_ref()?;
        let idx = page.matches.get(page.offset + (id - FIRST) as usize)?;
        Some(page.models[*idx].clone())
    })
}
pub fn label_text() -> String {
    PAGE.with_borrow(|p| {
        p.as_ref().map_or_else(String::new, |page| {
            let n = page.matches.len();
            if n == 0 {
                bi("No matches. Try a different search.", "Совпадений нет. Измените запрос.").into()
            } else {
                format!("{}–{} {} {n}", page.offset + 1, (page.offset + COUNT).min(n), bi("of", "из"))
            }
        })
    })
}
fn refresh(hwnd: HWND) {
    let Some((back, next)) =
        PAGE.with_borrow(|p| p.as_ref().map(|p| (p.offset > 0, p.offset + COUNT < p.matches.len())))
    else {
        return;
    };
    for id in FIRST..=LAST {
        let value = row(id);
        set(child(hwnd, id), value.as_deref().unwrap_or(""));
        unsafe {
            let _ = ShowWindow(child(hwnd, id), if value.is_some() { SW_SHOWNA } else { SW_HIDE });
        }
    }
    unsafe {
        let _ = EnableWindow(child(hwnd, PREVIOUS), back);
        let _ = EnableWindow(child(hwnd, NEXT), next);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
pub fn action(hwnd: HWND, id: i32) {
    match id {
        NEXT | PREVIOUS => {
            PAGE.with_borrow_mut(|p| {
                if let Some(p) = p {
                    if id == PREVIOUS {
                        p.offset = p.offset.saturating_sub(COUNT)
                    } else if p.offset + COUNT < p.matches.len() {
                        p.offset += COUNT;
                    }
                }
            });
            refresh(hwnd);
        }
        TAB | FIRST..=LAST => {
            let value = if id == TAB {
                None
            } else {
                let Some(value) = row(id) else { return };
                Some(value)
            };
            PAGE.take();
            set(child(hwnd, SEARCH), "");
            let target = if PROVIDER.get() == Provider::OpenCode {
                OC_MODEL
            } else {
                MODEL
            };
            if let Some(model) = value {
                set(child(hwnd, target), &model);
                status(hwnd, bi("Model selected. Test it and click Save.", "Модель выбрана. Проверьте её и нажмите «Сохранить»."), false);
            } else {
                status(hwnd, bi("Model selection unchanged.", "Выбор модели не изменён."), false);
            }
            render_page(hwnd, true);
            unsafe {
                let _ = SetFocus(Some(child(hwnd, target)));
            }
        }
        _ => {}
    }
}
