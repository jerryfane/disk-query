//! Themes: the two built-in palettes (GitHub Dark = `dark`, GitHub Light = `light`),
//! resolution with transparency, and syntax-style lookup with scope fallback.

use std::collections::BTreeMap;

use ratatui::style::{Color, Modifier, Style};

use crate::types::{IconTheme, ResolvedTheme, SyntaxStyle, Theme, ThemeUi, UiColors};

const fn hex(rgb: u32) -> Color {
    Color::Rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

fn fg(rgb: u32) -> SyntaxStyle {
    SyntaxStyle { fg: Some(hex(rgb)), ..SyntaxStyle::default() }
}

fn syntax(entries: &[(&str, SyntaxStyle)]) -> BTreeMap<String, SyntaxStyle> {
    entries.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

/// GitHub Dark — druk's default `dark`.
pub fn github_dark() -> Theme {
    let italic = |rgb| SyntaxStyle { italic: true, ..fg(rgb) };
    let bold = |rgb| SyntaxStyle { bold: true, ..fg(rgb) };
    Theme {
        id: "dark".into(),
        name: "GitHub Dark".into(),
        ui: ThemeUi {
            accent: hex(0x58a6ff),
            active_tab_fg: hex(0xe6edf3),
            bar_bg: hex(0x010409),
            bg: hex(0x0d1117),
            current_line: hex(0x161b22),
            cursor: hex(0xe6edf3),
            dim: hex(0x8b949e),
            dirty: hex(0xd29922),
            error: hex(0xf85149),
            faint: hex(0x6e7681),
            folder: hex(0xe6edf3),
            git_added: hex(0x3fb950),
            git_deleted: hex(0xf85149),
            git_modified: hex(0xd29922),
            gutter: hex(0x484f58),
            inactive_tab_fg: hex(0x8b949e),
            indent_guide: hex(0x1a1e24),
            panel_bg: hex(0x161b22),
            scrollbar: hex(0x484f58),
            status_bg: hex(0x1f6feb),
            status_fg: hex(0xffffff),
            text: hex(0xe6edf3),
            tree_focus_bg: hex(0x21262d),
            tree_selected_bg: hex(0x193356),
        },
        syntax: syntax(&[
            ("attribute", fg(0x79c0ff)),
            ("boolean", fg(0x79c0ff)),
            ("comment", italic(0x8b949e)),
            ("constant", fg(0x79c0ff)),
            ("constructor", fg(0xd2a8ff)),
            ("embedded", fg(0xe6edf3)),
            ("error", fg(0xf85149)),
            ("escape", fg(0x79c0ff)),
            ("function", fg(0xd2a8ff)),
            ("keyword", fg(0xff7b72)),
            ("keyword.operator", fg(0xff7b72)),
            ("label", fg(0xff7b72)),
            ("markup.heading", bold(0x79c0ff)),
            ("markup.italic", italic(0xe6edf3)),
            ("markup.link", fg(0xa5d6ff)),
            ("markup.link.label", fg(0x79c0ff)),
            ("markup.link.url", SyntaxStyle { underline: true, ..fg(0xa5d6ff) }),
            ("markup.list", fg(0xff7b72)),
            ("markup.quote", italic(0x8b949e)),
            ("markup.raw", fg(0xa5d6ff)),
            ("markup.strong", bold(0xe6edf3)),
            ("namespace", fg(0x79c0ff)),
            ("number", fg(0x79c0ff)),
            ("operator", fg(0xff7b72)),
            ("property", fg(0x79c0ff)),
            ("punctuation", fg(0x8b949e)),
            ("punctuation.special", fg(0x79c0ff)),
            ("string", fg(0xa5d6ff)),
            ("tag", fg(0x7ee787)),
            ("type", fg(0xff7b72)),
            ("variable", fg(0xffa657)),
            ("variable.builtin", fg(0x79c0ff)),
            ("variable.member", fg(0xe6edf3)),
        ]),
    }
}

/// GitHub Light — druk's `light`.
pub fn github_light() -> Theme {
    let italic = |rgb| SyntaxStyle { italic: true, ..fg(rgb) };
    let bold = |rgb| SyntaxStyle { bold: true, ..fg(rgb) };
    Theme {
        id: "light".into(),
        name: "GitHub Light".into(),
        ui: ThemeUi {
            accent: hex(0x0969da),
            active_tab_fg: hex(0x1f2328),
            bar_bg: hex(0xeaeef2),
            bg: hex(0xffffff),
            current_line: hex(0xf6f8fa),
            cursor: hex(0x1f2328),
            dim: hex(0x656d76),
            dirty: hex(0x9a6700),
            error: hex(0xcf222e),
            faint: hex(0x8c959f),
            folder: hex(0x1f2328),
            git_added: hex(0x1a7f37),
            git_deleted: hex(0xcf222e),
            git_modified: hex(0x9a6700),
            gutter: hex(0x8c959f),
            inactive_tab_fg: hex(0x656d76),
            indent_guide: hex(0xf2f2f2),
            panel_bg: hex(0xf6f8fa),
            scrollbar: hex(0xafb8c1),
            status_bg: hex(0x0969da),
            status_fg: hex(0xffffff),
            text: hex(0x1f2328),
            tree_focus_bg: hex(0xeaeef2),
            tree_selected_bg: hex(0xddf4ff),
        },
        syntax: syntax(&[
            ("attribute", fg(0x0550ae)),
            ("boolean", fg(0x0550ae)),
            ("comment", italic(0x6e7781)),
            ("constant", fg(0x0550ae)),
            ("constructor", fg(0x8250df)),
            ("embedded", fg(0x1f2328)),
            ("error", fg(0xcf222e)),
            ("escape", fg(0x0550ae)),
            ("function", fg(0x8250df)),
            ("keyword", fg(0xcf222e)),
            ("keyword.operator", fg(0xcf222e)),
            ("label", fg(0xcf222e)),
            ("markup.heading", bold(0x0550ae)),
            ("markup.italic", italic(0x1f2328)),
            ("markup.link", fg(0x0a3069)),
            ("markup.link.label", fg(0x0550ae)),
            ("markup.link.url", SyntaxStyle { underline: true, ..fg(0x0a3069) }),
            ("markup.list", fg(0xcf222e)),
            ("markup.quote", italic(0x6e7781)),
            ("markup.raw", fg(0x0a3069)),
            ("markup.strong", bold(0x1f2328)),
            ("namespace", fg(0x0550ae)),
            ("number", fg(0x0550ae)),
            ("operator", fg(0xcf222e)),
            ("property", fg(0x0550ae)),
            ("punctuation", fg(0x6e7781)),
            ("punctuation.special", fg(0x0550ae)),
            ("string", fg(0x0a3069)),
            ("tag", fg(0x116329)),
            ("type", fg(0xcf222e)),
            ("variable", fg(0x953800)),
            ("variable.builtin", fg(0x0550ae)),
            ("variable.member", fg(0x1f2328)),
        ]),
    }
}

/// `[dark, light]`.
pub fn builtin_themes() -> Vec<Theme> {
    vec![github_dark(), github_light()]
}

/// Exactly druk's `colorsFor`: every ThemeUi colour, plus
/// `border = blend(bar_bg, dim, 0.35)`, `hover_bg = blend(panel_bg, text, 0.07)`,
/// `sidebar_bg = panel_bg` (Reset when transparent), `solid_bar_bg = bar_bg`,
/// `solid_bg = bg`; with `transparent`, `bar_bg` and `bg` become `Color::Reset`.
pub fn resolve_colors(ui: &ThemeUi, transparent: bool) -> UiColors {
    let clear = |c: Color| if transparent { Color::Reset } else { c };
    UiColors {
        bg: clear(ui.bg),
        panel_bg: ui.panel_bg,
        bar_bg: clear(ui.bar_bg),
        status_bg: ui.status_bg,
        status_fg: ui.status_fg,
        text: ui.text,
        dim: ui.dim,
        faint: ui.faint,
        accent: ui.accent,
        active_tab_fg: ui.active_tab_fg,
        inactive_tab_fg: ui.inactive_tab_fg,
        tree_selected_bg: ui.tree_selected_bg,
        tree_focus_bg: ui.tree_focus_bg,
        dirty: ui.dirty,
        error: ui.error,
        folder: ui.folder,
        cursor: ui.cursor,
        scrollbar: ui.scrollbar,
        gutter: ui.gutter,
        current_line: ui.current_line,
        indent_guide: ui.indent_guide,
        git_added: ui.git_added,
        git_modified: ui.git_modified,
        git_deleted: ui.git_deleted,
        sidebar_bg: clear(ui.panel_bg),
        solid_bg: ui.bg,
        solid_bar_bg: ui.bar_bg,
        border: blend(ui.bar_bg, ui.dim, 0.35),
        hover_bg: blend(ui.panel_bg, ui.text, 0.07),
    }
}

/// True when the colour is dark by druk's luminance rule (`0.299r + 0.587g + 0.114b < 128`).
/// Non-RGB colours count as dark.
pub(crate) fn is_dark(c: Color) -> bool {
    match c {
        Color::Rgb(r, g, b) => f32::from(r) * 0.299 + f32::from(g) * 0.587 + f32::from(b) * 0.114 < 128.0,
        _ => true,
    }
}

/// Colours + syntax (a theme with an empty syntax map borrows GitHub Dark/Light's by
/// the luminance of `bg`: dark when `0.299r + 0.587g + 0.114b < 128`) + icons.
pub fn resolve(theme: &Theme, transparent: bool, icons: Option<IconTheme>) -> ResolvedTheme {
    let dark = is_dark(theme.ui.bg);
    let syntax = if theme.syntax.is_empty() {
        if dark { github_dark().syntax } else { github_light().syntax }
    } else {
        theme.syntax.clone()
    };
    ResolvedTheme {
        id: theme.id.clone(),
        colors: resolve_colors(&theme.ui, transparent),
        syntax,
        icons,
        light: !dark,
    }
}

/// Style for a capture group with parent-scope fallback (`type.builtin` → `type`);
/// unknown groups get plain `text`.
pub fn syntax_style(theme: &ResolvedTheme, group: &str) -> Style {
    let mut key = group;
    loop {
        if let Some(s) = theme.syntax.get(key) {
            return to_style(s, theme.colors.text);
        }
        match key.rfind('.') {
            Some(at) => key = &key[..at],
            None => return Style::new().fg(theme.colors.text),
        }
    }
}

/// A [`SyntaxStyle`] as a ratatui [`Style`]; a missing fg becomes `text`.
pub(crate) fn to_style(s: &SyntaxStyle, text: Color) -> Style {
    let mut st = Style::new().fg(s.fg.unwrap_or(text));
    if let Some(bg) = s.bg {
        st = st.bg(bg);
    }
    if s.bold {
        st = st.add_modifier(Modifier::BOLD);
    }
    if s.italic {
        st = st.add_modifier(Modifier::ITALIC);
    }
    if s.underline {
        st = st.add_modifier(Modifier::UNDERLINED);
    }
    st
}

/// Linear blend of two RGB colours (`t` = 0 → `a`, 1 → `b`); non-RGB returns `a`.
pub fn blend(a: Color, b: Color, t: f32) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |x: u8, y: u8| {
                let v = f32::from(x) + (f32::from(y) - f32::from(x)) * t;
                v.round().clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_colours_match_druk() {
        let c = resolve_colors(&github_dark().ui, false);
        // mixColors('#010409', '#8b949e', .35) = #31363d, hover #252a31
        assert_eq!(c.border, Color::Rgb(0x31, 0x36, 0x3d));
        assert_eq!(c.hover_bg, Color::Rgb(0x25, 0x2a, 0x31));
        assert_eq!(c.sidebar_bg, c.panel_bg);
        let t = resolve_colors(&github_dark().ui, true);
        assert_eq!(t.bg, Color::Reset);
        assert_eq!(t.bar_bg, Color::Reset);
        assert_eq!(t.sidebar_bg, Color::Reset);
        assert_eq!(t.solid_bg, hex(0x0d1117));
        assert_eq!(t.border, c.border);
    }

    #[test]
    fn syntax_fallback_and_borrow() {
        let r = resolve(&github_dark(), false, None);
        assert!(!r.light);
        assert_eq!(syntax_style(&r, "type.builtin").fg, Some(hex(0xff7b72)));
        assert_eq!(syntax_style(&r, "nope").fg, Some(hex(0xe6edf3)));
        let mut bare = github_light();
        bare.syntax.clear();
        let r = resolve(&bare, false, None);
        assert!(r.light);
        assert_eq!(syntax_style(&r, "keyword").fg, Some(hex(0xcf222e)));
        assert_eq!(blend(Color::Reset, Color::White, 0.5), Color::Reset);
    }
}
