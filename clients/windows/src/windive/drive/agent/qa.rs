//! Read-only text evidence verification for CDP document reads.

pub(in crate::drive) fn proves(rows: &[String], reply: &str) -> bool {
    let normalized = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let s = normalized(reply);
    let text = normalized(&rows.join(" "));
    !s.is_empty()
        && text.match_indices(&s).any(|(at, part)| {
            let cuts_word = |a: Option<char>, b: Option<char>| {
                a.is_some_and(char::is_alphanumeric) && b.is_some_and(char::is_alphanumeric)
            };
            !cuts_word(text[..at].chars().next_back(), part.chars().next())
                && !cuts_word(part.chars().next_back(), text[at + part.len()..].chars().next())
        })
}

#[test]
fn proves_matches_whole_words_only() {
    let rows = vec!["Current Document".into(), "June 1997".into()];
    assert!(proves(&rows, "current document"));
    assert!(!proves(&rows, "window title"));
    assert!(!proves(&rows, ""));
    assert!(!proves(&rows, "199"));
}
