//! What it takes to change a settings file as text, whatever language it is in.

use std::ops::Range;

/// White space, as JSON has it.
pub const SPACE: [char; 4] = [' ', '\t', '\n', '\r'];

/// Nothing in it but white space (and a byte order mark).
pub fn blank(text: &str) -> bool {
    text.trim_start_matches('\u{FEFF}').trim_matches(SPACE).is_empty()
}

/// The line ending in use around `at`.
pub fn newline(text: &str, at: usize) -> &'static str {
    let (before, after) = text.split_at_checked(at).unwrap_or((text, ""));
    let line = match before.rfind('\n') {
        Some(i) => &before[..i],
        None => after.split_once('\n').map_or("", |(line, _)| line),
    };
    if line.ends_with('\r') { "\r\n" } else { "\n" }
}

/// `text` with each range replaced. The ranges are in order and don't overlap.
pub fn splice(text: &str, edits: &[(Range<usize>, String)]) -> String {
    let more: usize = edits.iter().map(|(_, new)| new.len()).sum();
    let mut out = String::with_capacity(text.len() + more);
    let mut at = 0;
    for (r, new) in edits {
        out.push_str(text.get(at..r.start).unwrap_or_default());
        out.push_str(new);
        at = r.end;
    }
    out.push_str(text.get(at..).unwrap_or_default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_and_newline() {
        assert!(blank("") && blank(" \r\n\t") && blank("\u{FEFF}\r\n"));
        assert!(!blank("{}") && !blank("\u{FEFF}#"));
        assert_eq!(newline("", 0), "\n");
        assert_eq!(newline("ab", 1), "\n");
        assert_eq!(newline("a\r\nb", 4), "\r\n");
        // No line break before it: the next one counts.
        assert_eq!(newline("ab\r\nc", 1), "\r\n");
        // Mixed: the nearest one before it counts.
        assert_eq!(newline("a\r\nb\nc", 6), "\n");
        assert_eq!(newline("a\nb\r\nc", 6), "\r\n");
        assert_eq!(newline("a\nb", 99), "\n");
    }

    #[test]
    fn splices() {
        assert_eq!(splice("abcdef", &[(1..1, "X".into()), (1..3, String::new()), (5..6, "Y".into())]), "aXdeY");
        assert_eq!(splice("é", &[(2..2, "!".into())]), "é!");
        // A range that can't be is left out, never a panic.
        assert_eq!(splice("é", &[(1..9, String::new())]), "");
    }
}
