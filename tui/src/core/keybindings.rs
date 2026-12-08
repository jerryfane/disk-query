//! Key chords: parse, format, match against crossterm events, validate bindings.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::types::{ChordKey, KeyChord};

/// `"Opt"` on macOS, `"Alt"` elsewhere — how chords are spelled to the user.
pub fn alt_label() -> &'static str {
    if cfg!(target_os = "macos") { "Opt" } else { "Alt" }
}

fn parse_key_token(raw: &str) -> Option<ChordKey> {
    let lower = raw.to_lowercase();
    match lower.as_str() {
        "left" | "arrowleft" | "←" => return Some(ChordKey::Left),
        "right" | "arrowright" | "→" => return Some(ChordKey::Right),
        "up" | "arrowup" | "↑" => return Some(ChordKey::Up),
        "down" | "arrowdown" | "↓" => return Some(ChordKey::Down),
        "pageup" | "pgup" => return Some(ChordKey::PageUp),
        "pagedown" | "pgdn" | "pgdown" => return Some(ChordKey::PageDown),
        "home" => return Some(ChordKey::Home),
        "end" => return Some(ChordKey::End),
        "enter" | "return" | "ret" => return Some(ChordKey::Enter),
        "tab" => return Some(ChordKey::Tab),
        "backspace" | "bksp" | "backsp" => return Some(ChordKey::Backspace),
        "delete" | "del" => return Some(ChordKey::Delete),
        "esc" | "escape" => return Some(ChordKey::Esc),
        "space" | "spc" => return Some(ChordKey::Space),
        _ => {}
    }
    if let Some(rest) = lower.strip_prefix('f')
        && let Ok(n) = rest.parse::<u8>()
        && (1..=12).contains(&n)
    {
        return Some(ChordKey::F(n));
    }
    let mut chars = lower.chars();
    let ch = chars.next()?;
    if chars.next().is_none() && ch.is_ascii_graphic() {
        return Some(ChordKey::Char(ch));
    }
    None
}

/// Split a chord string on `+`, preserving a literal `+` key (e.g. `Ctrl++` or `+`).
fn split_chord_parts(s: &str) -> Vec<&str> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed == "+" {
        return vec!["+"];
    }
    // If ending with `++` (optionally with whitespace between), the final token is `+`.
    let mut parts: Vec<&str> = Vec::new();
    let mut rest = trimmed;
    let mut trailing_plus = false;
    if let Some(before) = rest.strip_suffix('+') {
        let before_trimmed = before.trim_end();
        if let Some(prefix) = before_trimmed.strip_suffix('+') {
            rest = prefix;
            trailing_plus = true;
        }
    }
    for part in rest.split('+') {
        let p = part.trim();
        if !p.is_empty() {
            parts.push(p);
        }
    }
    if trailing_plus {
        parts.push("+");
    }
    parts
}

/// Parse `Ctrl+Alt+K`, `Ctrl+Opt+←`, `F12`, `Alt+F8`, `Ctrl+PgUp`, `Ctrl+/`, `Ctrl+↑`.
/// Case-insensitive modifiers (`ctrl`, `control`, `alt`, `opt`, `option`, `shift`);
/// arrows as words or `←↑→↓`; `PgUp`/`PgDn`. None if not a chord.
pub fn parse_chord(s: &str) -> Option<KeyChord> {
    let parts = split_chord_parts(s);
    if parts.is_empty() {
        return None;
    }
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let last_idx = parts.len() - 1;

    for (idx, part) in parts.iter().enumerate() {
        let lower = part.to_lowercase();
        if idx < last_idx {
            match lower.as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" | "opt" | "option" | "meta" | "cmd" | "command" | "super" => alt = true,
                "shift" => shift = true,
                _ => return None,
            }
        } else {
            let key = parse_key_token(part)?;
            return Some(KeyChord { ctrl, alt, shift, key });
        }
    }
    None
}

fn format_key(key: ChordKey) -> String {
    match key {
        ChordKey::Char(c) => c.to_ascii_uppercase().to_string(),
        ChordKey::F(n) => format!("F{n}"),
        ChordKey::Up => "↑".into(),
        ChordKey::Down => "↓".into(),
        ChordKey::Left => "←".into(),
        ChordKey::Right => "→".into(),
        ChordKey::PageUp => "PgUp".into(),
        ChordKey::PageDown => "PgDn".into(),
        ChordKey::Home => "Home".into(),
        ChordKey::End => "End".into(),
        ChordKey::Enter => "Enter".into(),
        ChordKey::Tab => "Tab".into(),
        ChordKey::Backspace => "Bksp".into(),
        ChordKey::Delete => "Del".into(),
        ChordKey::Esc => "Esc".into(),
        ChordKey::Space => "Space".into(),
    }
}

/// `Ctrl+Opt+K` (using `alt` as the Alt spelling), arrows as `←↑→↓`.
pub fn format_chord(chord: &KeyChord, alt: &str) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if chord.ctrl {
        parts.push("Ctrl".into());
    }
    if chord.alt {
        parts.push(alt.to_string());
    }
    if chord.shift {
        parts.push("Shift".into());
    }
    parts.push(format_key(chord.key));
    parts.join("+")
}

fn canonical_key_name(key: ChordKey) -> String {
    match key {
        ChordKey::Char(c) => c.to_ascii_lowercase().to_string(),
        ChordKey::F(n) => format!("f{n}"),
        ChordKey::Up => "up".into(),
        ChordKey::Down => "down".into(),
        ChordKey::Left => "left".into(),
        ChordKey::Right => "right".into(),
        ChordKey::PageUp => "pageup".into(),
        ChordKey::PageDown => "pagedown".into(),
        ChordKey::Home => "home".into(),
        ChordKey::End => "end".into(),
        ChordKey::Enter => "return".into(),
        ChordKey::Tab => "tab".into(),
        ChordKey::Backspace => "backspace".into(),
        ChordKey::Delete => "delete".into(),
        ChordKey::Esc => "escape".into(),
        ChordKey::Space => "space".into(),
    }
}

/// Stable identity for conflict detection (Shift and Alt share the secondary bucket).
pub fn chord_id(chord: &KeyChord) -> String {
    let secondary = chord.alt || chord.shift;
    format!(
        "{}{}:{}",
        if chord.ctrl { "c" } else { "" },
        if secondary { "a" } else { "" },
        canonical_key_name(chord.key)
    )
}

fn event_key(code: KeyCode) -> Option<(ChordKey, bool)> {
    match code {
        KeyCode::Char(' ') => Some((ChordKey::Space, false)),
        KeyCode::Char(c) => Some((ChordKey::Char(c.to_ascii_lowercase()), false)),
        KeyCode::F(n) => Some((ChordKey::F(n), false)),
        KeyCode::Up => Some((ChordKey::Up, false)),
        KeyCode::Down => Some((ChordKey::Down, false)),
        KeyCode::Left => Some((ChordKey::Left, false)),
        KeyCode::Right => Some((ChordKey::Right, false)),
        KeyCode::PageUp => Some((ChordKey::PageUp, false)),
        KeyCode::PageDown => Some((ChordKey::PageDown, false)),
        KeyCode::Home => Some((ChordKey::Home, false)),
        KeyCode::End => Some((ChordKey::End, false)),
        KeyCode::Enter => Some((ChordKey::Enter, false)),
        KeyCode::Tab => Some((ChordKey::Tab, false)),
        KeyCode::BackTab => Some((ChordKey::Tab, true)),
        KeyCode::Backspace => Some((ChordKey::Backspace, false)),
        KeyCode::Delete => Some((ChordKey::Delete, false)),
        KeyCode::Esc => Some((ChordKey::Esc, false)),
        _ => None,
    }
}

/// Does `event` press `chord`? Ctrl (or macOS Cmd / `SUPER` via Kitty keyboard protocol)
/// must match `chord.ctrl`; Alt and Shift are one "secondary" bucket (so `Ctrl+Alt+P`
/// also answers `Ctrl+Shift+P` and `Cmd+Shift+P`); letters compare case-insensitively.
pub fn matches(chord: &KeyChord, event: &KeyEvent) -> bool {
    if event.kind == KeyEventKind::Release {
        return false;
    }
    let Some((ev_key, implied_shift)) = event_key(event.code) else { return false };
    let chord_key = match chord.key {
        ChordKey::Char(c) => ChordKey::Char(c.to_ascii_lowercase()),
        other => other,
    };
    if ev_key != chord_key {
        return false;
    }
    let ev_ctrl = event.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
    let ev_secondary = implied_shift
        || event.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::META);
    let chord_secondary = chord.alt || chord.shift;
    ev_ctrl == chord.ctrl && ev_secondary == chord_secondary
}

/// Why a chord cannot be a binding: no Ctrl and not a function key ("would be typing");
/// `Ctrl+I` (= Tab), `Ctrl+M` (= Enter), `Ctrl+[` (= Esc) are reserved.
pub fn binding_problem(chord: &KeyChord) -> Option<String> {
    if !chord.ctrl {
        return if matches!(chord.key, ChordKey::F(1..=12)) {
            None
        } else {
            Some("A shortcut needs Ctrl or a function key".into())
        };
    }
    if !(chord.alt || chord.shift) {
        let msg = match chord.key {
            ChordKey::Char('[') => Some("Ctrl+[ is Escape"),
            ChordKey::Char('c') | ChordKey::Char('C') => {
                Some("Ctrl+C copies the selection, or quits when there is none")
            }
            ChordKey::Char('h') | ChordKey::Char('H') => Some("Ctrl+H is Backspace"),
            ChordKey::Char('i') | ChordKey::Char('I') => Some("Ctrl+I is the Tab byte"),
            ChordKey::Char('j') | ChordKey::Char('J') => Some("Ctrl+J is a newline"),
            ChordKey::Char('m') | ChordKey::Char('M') => Some("Ctrl+M is Enter"),
            ChordKey::Space => Some("Ctrl+Space triggers autocomplete"),
            _ => None,
        };
        if let Some(m) = msg {
            return Some(m.into());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format_chords() {
        let c = parse_chord("Ctrl+Alt+K").unwrap();
        assert_eq!(c, KeyChord { ctrl: true, alt: true, shift: false, key: ChordKey::Char('k') });
        assert_eq!(format_chord(&c, "Opt"), "Ctrl+Opt+K");
        assert_eq!(format_chord(&c, "Alt"), "Ctrl+Alt+K");

        let arrow = parse_chord("ctrl+opt+←").unwrap();
        assert_eq!(arrow, KeyChord { ctrl: true, alt: true, shift: false, key: ChordKey::Left });
        assert_eq!(format_chord(&arrow, "Opt"), "Ctrl+Opt+←");

        assert_eq!(parse_chord("F12").unwrap().key, ChordKey::F(12));
        assert_eq!(format_chord(&parse_chord("Alt+F8").unwrap(), "Opt"), "Opt+F8");
        assert_eq!(format_chord(&parse_chord("Ctrl+PgUp").unwrap(), "Opt"), "Ctrl+PgUp");
        assert_eq!(format_chord(&parse_chord("Ctrl+/").unwrap(), "Opt"), "Ctrl+/");
        assert_eq!(format_chord(&parse_chord("Ctrl+↑").unwrap(), "Opt"), "Ctrl+↑");
        assert_eq!(parse_chord("Ctrl++").unwrap().key, ChordKey::Char('+'));

        assert!(parse_chord("").is_none());
        assert!(parse_chord("Ctrl+Shift").is_none());
        assert!(parse_chord("F13").is_none());
        assert!(parse_chord("Foo+A").is_none());
    }

    #[test]
    fn chord_id_shares_secondary_bucket() {
        let a = parse_chord("Ctrl+Alt+P").unwrap();
        let b = parse_chord("Ctrl+Shift+P").unwrap();
        let c = parse_chord("Ctrl+P").unwrap();
        assert_eq!(chord_id(&a), "ca:p");
        assert_eq!(chord_id(&a), chord_id(&b));
        assert_ne!(chord_id(&a), chord_id(&c));
    }

    #[test]
    fn matches_crossterm_events() {
        let chord = parse_chord("Ctrl+Alt+P").unwrap();
        assert!(matches(&chord, &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL | KeyModifiers::ALT)));
        // Kitty Ctrl+Shift+P matches Ctrl+Alt+P via shared secondary bucket.
        assert!(matches(&chord, &KeyEvent::new(KeyCode::Char('P'), KeyModifiers::CONTROL | KeyModifiers::SHIFT)));
        // Plain Ctrl+P does not match.
        assert!(!matches(&chord, &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)));
        // Release events do not match.
        let mut rel = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL | KeyModifiers::ALT);
        rel.kind = KeyEventKind::Release;
        assert!(!matches(&chord, &rel));

        let f8 = parse_chord("Alt+F8").unwrap();
        assert!(matches(&f8, &KeyEvent::new(KeyCode::F(8), KeyModifiers::SHIFT)));
        assert!(!matches(&f8, &KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE)));

        let stab = parse_chord("Shift+Tab").unwrap();
        assert!(matches(&stab, &KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)));
    }

    #[test]
    fn matches_macos_cmd_super_shortcuts() {
        let ctrl_z = parse_chord("Ctrl+Z").unwrap();
        let ctrl_s = parse_chord("Ctrl+S").unwrap();
        let ctrl_p = parse_chord("Ctrl+P").unwrap();
        let ctrl_f = parse_chord("Ctrl+F").unwrap();
        let ctrl_alt_p = parse_chord("Ctrl+Alt+P").unwrap();
        let ctrl_alt_z = parse_chord("Ctrl+Alt+Z").unwrap();
        let ctrl_alt_f = parse_chord("Ctrl+Alt+F").unwrap();

        // Cmd+Z / Cmd+S / Cmd+P / Cmd+F match Ctrl+<key> (and NOT secondary chords)
        assert!(matches(&ctrl_z, &KeyEvent::new(KeyCode::Char('z'), KeyModifiers::SUPER)));
        assert!(!matches(&ctrl_alt_z, &KeyEvent::new(KeyCode::Char('z'), KeyModifiers::SUPER)));
        assert!(matches(&ctrl_s, &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::SUPER)));
        assert!(matches(&ctrl_p, &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::SUPER)));
        assert!(!matches(&ctrl_alt_p, &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::SUPER)));
        assert!(matches(&ctrl_f, &KeyEvent::new(KeyCode::Char('f'), KeyModifiers::SUPER)));

        // Cmd+Shift+P / Cmd+Shift+Z / Cmd+Shift+F distinguish from plain Cmd+<key>
        let cmd_shift_p = KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SUPER | KeyModifiers::SHIFT);
        assert!(matches(&ctrl_alt_p, &cmd_shift_p));
        assert!(!matches(&ctrl_p, &cmd_shift_p));

        let cmd_shift_z = KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::SUPER | KeyModifiers::SHIFT);
        assert!(matches(&ctrl_alt_z, &cmd_shift_z));
        assert!(!matches(&ctrl_z, &cmd_shift_z));

        let cmd_shift_f = KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SUPER | KeyModifiers::SHIFT);
        assert!(matches(&ctrl_alt_f, &cmd_shift_f));
        assert!(!matches(&ctrl_f, &cmd_shift_f));
    }

    #[test]
    fn binding_problems() {
        assert!(binding_problem(&parse_chord("F1").unwrap()).is_none());
        assert!(binding_problem(&parse_chord("Alt+F8").unwrap()).is_none());
        assert!(binding_problem(&parse_chord("Ctrl+S").unwrap()).is_none());
        assert!(binding_problem(&parse_chord("Ctrl+Alt+I").unwrap()).is_none());
        assert!(binding_problem(&parse_chord("K").unwrap()).is_some());
        assert!(binding_problem(&parse_chord("Alt+K").unwrap()).is_some());
        assert!(binding_problem(&parse_chord("Ctrl+I").unwrap()).is_some());
        assert!(binding_problem(&parse_chord("Ctrl+M").unwrap()).is_some());
        assert!(binding_problem(&parse_chord("Ctrl+[").unwrap()).is_some());
        assert!(binding_problem(&parse_chord("Ctrl+C").unwrap()).is_some());
    }
}
