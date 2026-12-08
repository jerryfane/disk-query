//! Markdown → blocks for the rendered view (headings, paragraphs, lists, task items,
//! quotes, fenced code highlighted via the registry, tables, rules).

use crate::editor::LanguageRegistry;
use crate::editor::highlight::{highlight_lines, plain_language};
use crate::types::{MarkdownBlock, MdSpan, MdStyle, StyledLine};

/// Parse a markdown document into structured blocks ready for rendering.
pub fn parse_markdown(text: &str, registry: &LanguageRegistry) -> Vec<MarkdownBlock> {
    let raw_lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let n = raw_lines.len();
    let mut blocks: Vec<MarkdownBlock> = Vec::new();
    let mut i = 0;

    while i < n {
        let line = raw_lines[i];
        let trimmed = line.trim();

        // Blank line
        if trimmed.is_empty() {
            if !blocks.is_empty() && !matches!(blocks.last(), Some(MarkdownBlock::Blank)) {
                blocks.push(MarkdownBlock::Blank);
            }
            i += 1;
            continue;
        }

        // Fenced code block (``` or ~~~)
        if let Some((fc, flen, lang_str)) = parse_fence_open(trimmed) {
            i += 1;
            let mut code_lines: Vec<&str> = Vec::new();
            while i < n {
                let cur = raw_lines[i].trim();
                if is_fence_close(cur, fc, flen) {
                    i += 1;
                    break;
                }
                code_lines.push(raw_lines[i]);
                i += 1;
            }
            let lang_info = lang_str
                .as_deref()
                .and_then(|name| registry.by_name(name))
                .unwrap_or_else(plain_language);
            let styled: Vec<StyledLine> = if lang_info.id == "plain" {
                code_lines
                    .iter()
                    .map(|l| StyledLine { text: (*l).to_string(), spans: Vec::new() })
                    .collect()
            } else {
                highlight_lines(registry, &lang_info, &code_lines)
            };
            blocks.push(MarkdownBlock::Code { lang: lang_str, lines: styled });
            continue;
        }

        // ATX Heading (`#` .. `######`)
        if let Some((level, body)) = parse_atx_heading(trimmed) {
            blocks.push(MarkdownBlock::Heading { level, spans: parse_inline(body) });
            i += 1;
            continue;
        }

        // Horizontal rule (`---`, `***`, `___`)
        if is_horizontal_rule(trimmed) {
            blocks.push(MarkdownBlock::Rule);
            i += 1;
            continue;
        }

        // GFM Table (header row + separator row)
        if i + 1 < n && line.contains('|') && is_table_separator(raw_lines[i + 1]) {
            let header = split_table_row(line);
            let cols = header.len();
            i += 2;
            let mut rows = Vec::new();
            while i < n {
                let r = raw_lines[i];
                if r.trim().is_empty() || !r.contains('|') {
                    break;
                }
                let mut cells = split_table_row(r);
                cells.resize(cols, String::new());
                rows.push(cells);
                i += 1;
            }
            blocks.push(MarkdownBlock::Table { header, rows });
            continue;
        }

        // Blockquote (`> ...`)
        if trimmed.starts_with('>') {
            let mut parts: Vec<&str> = Vec::new();
            while i < n {
                let t = raw_lines[i].trim_start();
                if let Some(rest) = t.strip_prefix('>') {
                    let body = rest.strip_prefix(' ').unwrap_or(rest).trim_end();
                    if body.is_empty() {
                        if !parts.is_empty() {
                            blocks.push(MarkdownBlock::Quote(parse_inline(&parts.join(" "))));
                            parts.clear();
                        }
                    } else {
                        parts.push(body);
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            if !parts.is_empty() {
                blocks.push(MarkdownBlock::Quote(parse_inline(&parts.join(" "))));
            }
            continue;
        }

        // List item (unordered / ordered / task checkbox)
        if let Some(item) = parse_list_item(line) {
            let mut body = item.text.to_string();
            i += 1;
            // Collect indented continuation lines belonging to this list item.
            while i < n {
                let next = raw_lines[i];
                let nt = next.trim();
                if nt.is_empty()
                    || parse_fence_open(nt).is_some()
                    || parse_atx_heading(nt).is_some()
                    || is_horizontal_rule(nt)
                    || nt.starts_with('>')
                    || parse_list_item(next).is_some()
                {
                    break;
                }
                if next.starts_with(' ') || next.starts_with('\t') {
                    if !body.is_empty() {
                        body.push(' ');
                    }
                    body.push_str(nt);
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::ListItem {
                depth: item.depth,
                ordered: item.ordered,
                checked: item.checked,
                spans: parse_inline(&body),
            });
            continue;
        }

        // Setext heading (`Title\n===` or `Title\n---`)
        if i + 1 < n
            && let Some(level) = setext_underline(raw_lines[i + 1].trim())
        {
            blocks.push(MarkdownBlock::Heading { level, spans: parse_inline(trimmed) });
            i += 2;
            continue;
        }

        // Paragraph: join consecutive plain lines
        let mut para = Vec::new();
        while i < n {
            let cur = raw_lines[i];
            let ct = cur.trim();
            if ct.is_empty()
                || parse_fence_open(ct).is_some()
                || parse_atx_heading(ct).is_some()
                || is_horizontal_rule(ct)
                || ct.starts_with('>')
                || parse_list_item(cur).is_some()
                || (i + 1 < n && cur.contains('|') && is_table_separator(raw_lines[i + 1]))
            {
                break;
            }
            // Check if the next line is a setext underline for this single-line para
            if !para.is_empty() && setext_underline(ct).is_some() {
                break;
            }
            para.push(ct);
            i += 1;
        }
        if !para.is_empty() {
            blocks.push(MarkdownBlock::Paragraph(parse_inline(&para.join(" "))));
        }
    }

    // Trim trailing blank block if any.
    while matches!(blocks.last(), Some(MarkdownBlock::Blank)) {
        blocks.pop();
    }
    blocks
}

fn parse_fence_open(trimmed: &str) -> Option<(u8, usize, Option<String>)> {
    let b = trimmed.as_bytes();
    let &fc = b.first()?;
    if fc != b'`' && fc != b'~' {
        return None;
    }
    let count = b.iter().take_while(|&&c| c == fc).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    // Backtick fences cannot contain backticks in their info string (that's inline code).
    if fc == b'`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().filter(|s| !s.is_empty()).map(String::from);
    Some((fc, count, lang))
}

fn is_fence_close(trimmed: &str, fc: u8, min_len: usize) -> bool {
    let b = trimmed.as_bytes();
    let count = b.iter().take_while(|&&c| c == fc).count();
    count >= min_len && b[count..].iter().all(|c| c.is_ascii_whitespace())
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&c| c == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let body = rest.trim();
    // Strip optional closing `###` sequence preceded by whitespace.
    let stripped = body.trim_end_matches('#');
    let body = if stripped.len() < body.len() && (stripped.is_empty() || stripped.ends_with([' ', '\t'])) {
        stripped.trim_end()
    } else {
        body
    };
    Some((hashes as u8, body))
}

fn setext_underline(trimmed: &str) -> Option<u8> {
    if trimmed.len() < 2 {
        return None;
    }
    if trimmed.bytes().all(|b| b == b'=') {
        Some(1)
    } else if trimmed.bytes().all(|b| b == b'-') {
        Some(2)
    } else {
        None
    }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut marker = 0u8;
    let mut count = 0usize;
    for b in trimmed.bytes() {
        if b == b' ' || b == b'\t' {
            continue;
        }
        if matches!(b, b'-' | b'*' | b'_') && (marker == 0 || marker == b) {
            marker = b;
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let cells = split_table_row(trimmed);
    if cells.is_empty() {
        return false;
    }
    cells.iter().all(|cell| {
        let c = cell.trim();
        if c.is_empty() {
            return false;
        }
        let s = c.strip_prefix(':').unwrap_or(c);
        let s = s.strip_suffix(':').unwrap_or(s);
        !s.is_empty() && s.bytes().all(|b| b == b'-')
    })
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            cur.push('|');
            chars.next();
        } else if ch == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

struct ParsedListItem<'a> {
    depth: usize,
    ordered: Option<u64>,
    checked: Option<bool>,
    text: &'a str,
}

fn parse_list_item(line: &str) -> Option<ParsedListItem<'_>> {
    let mut indent = 0usize;
    let mut byte_idx = 0usize;
    for (i, ch) in line.char_indices() {
        match ch {
            ' ' => {
                indent += 1;
                byte_idx = i + 1;
            }
            '\t' => {
                indent += 2;
                byte_idx = i + 1;
            }
            _ => break,
        }
    }
    let rest = &line[byte_idx..];
    let b = rest.as_bytes();
    if b.len() < 2 {
        return None;
    }

    let (ordered, after_marker) = if matches!(b[0], b'-' | b'*' | b'+') && matches!(b[1], b' ' | b'\t') {
        (None, rest[2..].trim_start())
    } else {
        let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || digits > 9 || digits + 1 >= b.len() {
            return None;
        }
        if !matches!(b[digits], b'.' | b')') || !matches!(b[digits + 1], b' ' | b'\t') {
            return None;
        }
        let n = rest[..digits].parse::<u64>().ok()?;
        (Some(n), rest[digits + 2..].trim_start())
    };

    // Optional GFM task list checkbox: `[ ] ` / `[x] ` / `[X] `
    let (checked, text) = if let Some(after) = after_marker
        .strip_prefix("[ ] ")
        .or_else(|| (after_marker == "[ ]").then_some(""))
    {
        (Some(false), after.trim_start())
    } else if let Some(after) = after_marker
        .strip_prefix("[x] ")
        .or_else(|| after_marker.strip_prefix("[X] "))
        .or_else(|| (after_marker == "[x]" || after_marker == "[X]").then_some(""))
    {
        (Some(true), after.trim_start())
    } else {
        (None, after_marker)
    };

    Some(ParsedListItem { depth: indent / 2, ordered, checked, text })
}

// ═══════════════════════════════════════════════════════════════════════════
// Inline parser
// ═══════════════════════════════════════════════════════════════════════════

/// Inline spans: `**bold**`, `*italic*`/`_italic_`, `` `code` ``, `~~strike~~`,
/// `[label](url)`, autolinks.
pub fn parse_inline(text: &str) -> Vec<MdSpan> {
    let mut out = Vec::new();
    parse_inline_into(text, MdStyle::default(), None, &mut out);
    out
}

fn push_span(out: &mut Vec<MdSpan>, text: &str, style: MdStyle, url: Option<&str>) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.style == style
        && last.url.as_deref() == url
    {
        last.text.push_str(text);
        return;
    }
    out.push(MdSpan { text: text.to_string(), style, url: url.map(String::from) });
}

fn parse_inline_into(text: &str, style: MdStyle, url: Option<&str>, out: &mut Vec<MdSpan>) {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    let mut plain_start = 0;

    let flush = |from: usize, to: usize, out: &mut Vec<MdSpan>| {
        if to > from {
            push_span(out, &text[from..to], style, url);
        }
    };

    while i < n {
        let c = b[i];

        // Backslash escape for ASCII punctuation
        if c == b'\\' && i + 1 < n && b[i + 1].is_ascii_punctuation() {
            flush(plain_start, i, out);
            push_span(out, &text[i + 1..i + 2], style, url);
            i += 2;
            plain_start = i;
            continue;
        }

        // Inline code: `` `...` `` (supports multi-backtick delimiters)
        if c == b'`' {
            let ticks = b[i..].iter().take_while(|&&ch| ch == b'`').count();
            if let Some(close_at) = find_closing_backticks(b, i + ticks, ticks) {
                flush(plain_start, i, out);
                let mut inner = &text[i + ticks..close_at];
                // CommonMark strips one leading & trailing space if both present and not all spaces.
                if inner.len() >= 2
                    && inner.starts_with(' ')
                    && inner.ends_with(' ')
                    && inner.bytes().any(|ch| ch != b' ')
                {
                    inner = &inner[1..inner.len() - 1];
                }
                let code_style = MdStyle { code: true, ..style };
                push_span(out, inner, code_style, url);
                i = close_at + ticks;
                plain_start = i;
                continue;
            }
        }

        // Image `![alt](url)` or link `[label](url)`
        if (c == b'[' || (c == b'!' && i + 1 < n && b[i + 1] == b'['))
            && let Some((label, link_url, end)) = parse_md_link(text, i)
        {
            flush(plain_start, i, out);
            let link_style = MdStyle { link: true, ..style };
            let display = if label.is_empty() { link_url } else { label };
            parse_inline_into(display, link_style, Some(link_url), out);
            i = end;
            plain_start = i;
            continue;
        }

        // Angle-bracket autolink `<https://...>` / `<mailto:...>`
        if c == b'<'
            && let Some((link_url, end)) = parse_angle_autolink(text, i)
        {
            flush(plain_start, i, out);
            let link_style = MdStyle { link: true, ..style };
            push_span(out, link_url, link_style, Some(link_url));
            i = end;
            plain_start = i;
            continue;
        }

        // Bare autolink `https://...` or `http://...`
        if (text[i..].starts_with("https://") || text[i..].starts_with("http://"))
            && url.is_none()
            && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
        {
            let end = scan_bare_url(text, i);
            if end > i + 8 {
                flush(plain_start, i, out);
                let link_url = &text[i..end];
                let link_style = MdStyle { link: true, ..style };
                push_span(out, link_url, link_style, Some(link_url));
                i = end;
                plain_start = i;
                continue;
            }
        }

        // Strikethrough `~~...~~`
        if c == b'~' && i + 1 < n && b[i + 1] == b'~' && !style.strike {
            if let Some(close) = find_delimiter(text, i + 2, "~~") {
                flush(plain_start, i, out);
                let st = MdStyle { strike: true, ..style };
                parse_inline_into(&text[i + 2..close], st, url, out);
                i = close + 2;
                plain_start = i;
                continue;
            }
        }

        // Bold + italic `***...***` or `___...___`
        if (c == b'*' || c == b'_')
            && i + 2 < n
            && b[i + 1] == c
            && b[i + 2] == c
            && (c == b'*' || is_underscore_open_ok(b, i))
        {
            let delim = if c == b'*' { "***" } else { "___" };
            if let Some(close) = find_emph_close(text, i + 3, delim, c == b'_') {
                flush(plain_start, i, out);
                let st = MdStyle { bold: true, italic: true, ..style };
                parse_inline_into(&text[i + 3..close], st, url, out);
                i = close + 3;
                plain_start = i;
                continue;
            }
        }

        // Bold `**...**` or `__...__`
        if (c == b'*' || c == b'_')
            && i + 1 < n
            && b[i + 1] == c
            && !style.bold
            && (c == b'*' || is_underscore_open_ok(b, i))
        {
            let delim = if c == b'*' { "**" } else { "__" };
            if let Some(close) = find_emph_close(text, i + 2, delim, c == b'_') {
                flush(plain_start, i, out);
                let st = MdStyle { bold: true, ..style };
                parse_inline_into(&text[i + 2..close], st, url, out);
                i = close + 2;
                plain_start = i;
                continue;
            }
        }

        // Italic `*...*` or `_..._`
        if (c == b'*' || c == b'_')
            && !style.italic
            && (i + 1 < n && b[i + 1] != c && !b[i + 1].is_ascii_whitespace())
            && (c == b'*' || is_underscore_open_ok(b, i))
        {
            let delim = if c == b'*' { "*" } else { "_" };
            if let Some(close) = find_single_emph_close(text, i + 1, c) {
                let _ = delim;
                flush(plain_start, i, out);
                let st = MdStyle { italic: true, ..style };
                parse_inline_into(&text[i + 1..close], st, url, out);
                i = close + 1;
                plain_start = i;
                continue;
            }
        }

        // Advance one UTF-8 char
        let step = text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += step;
    }

    flush(plain_start, n, out);
}

fn find_closing_backticks(b: &[u8], mut i: usize, ticks: usize) -> Option<usize> {
    let n = b.len();
    while i < n {
        if b[i] == b'`' {
            let run = b[i..].iter().take_while(|&&c| c == b'`').count();
            if run == ticks {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn parse_md_link(text: &str, start: usize) -> Option<(&str, &str, usize)> {
    let b = text.as_bytes();
    let n = b.len();
    let open_bracket = if b[start] == b'!' { start + 1 } else { start };
    if open_bracket >= n || b[open_bracket] != b'[' {
        return None;
    }
    // Find matching `]` allowing nested `[...]` and skipping inline code / escapes.
    let mut i = open_bracket + 1;
    let mut depth = 1usize;
    while i < n && depth > 0 {
        if b[i] == b'\\' && i + 1 < n {
            i += 2;
            continue;
        }
        if b[i] == b'[' {
            depth += 1;
        } else if b[i] == b']' {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
        i += 1;
    }
    if depth != 0 || i + 1 >= n || b[i + 1] != b'(' {
        return None;
    }
    let label = &text[open_bracket + 1..i];
    // Find matching `)` allowing balanced parentheses inside URLs (e.g. Wikipedia links).
    let url_start = i + 2;
    let mut j = url_start;
    let mut pdepth = 1usize;
    while j < n && pdepth > 0 {
        if b[j] == b'\\' && j + 1 < n {
            j += 2;
            continue;
        }
        if b[j] == b'(' {
            pdepth += 1;
        } else if b[j] == b')' {
            pdepth -= 1;
            if pdepth == 0 {
                break;
            }
        }
        j += 1;
    }
    if pdepth != 0 {
        return None;
    }
    let raw_url = text[url_start..j].trim();
    // Strip optional title `"..."` after whitespace in `(url "title")`.
    let url = raw_url.split_whitespace().next().unwrap_or("");
    let url = url.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(url);
    Some((label, url, j + 1))
}

fn parse_angle_autolink(text: &str, start: usize) -> Option<(&str, usize)> {
    let rest = &text[start + 1..];
    let end_rel = rest.find('>')?;
    let inner = &rest[..end_rel];
    if inner.contains(char::is_whitespace) {
        return None;
    }
    if inner.starts_with("http://") || inner.starts_with("https://") || inner.starts_with("mailto:") {
        Some((inner, start + 1 + end_rel + 1))
    } else {
        None
    }
}

fn scan_bare_url(text: &str, start: usize) -> usize {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = start;
    while i < n && !b[i].is_ascii_whitespace() && !matches!(b[i], b'<' | b'>' | b'"' | b'\'') {
        i += 1;
    }
    while i > start && matches!(b[i - 1], b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b']') {
        i -= 1;
    }
    i
}

fn is_underscore_open_ok(b: &[u8], i: usize) -> bool {
    i == 0 || !b[i - 1].is_ascii_alphanumeric()
}

fn is_underscore_close_ok(b: &[u8], after: usize) -> bool {
    after >= b.len() || !b[after].is_ascii_alphanumeric()
}

fn find_delimiter(text: &str, from: usize, delim: &str) -> Option<usize> {
    let b = text.as_bytes();
    let d = delim.as_bytes();
    let mut i = from;
    while i + d.len() <= b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 2;
            continue;
        }
        if &b[i..i + d.len()] == d && i > from {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_emph_close(text: &str, from: usize, delim: &str, check_word_boundary: bool) -> Option<usize> {
    let b = text.as_bytes();
    let d = delim.as_bytes();
    let mut i = from;
    while i + d.len() <= b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 2;
            continue;
        }
        if b[i] == b'`' {
            let ticks = b[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close) = find_closing_backticks(b, i + ticks, ticks) {
                i = close + ticks;
                continue;
            }
        }
        if &b[i..i + d.len()] == d
            && i > from
            && !b[i - 1].is_ascii_whitespace()
            && (!check_word_boundary || is_underscore_close_ok(b, i + d.len()))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_single_emph_close(text: &str, from: usize, ch: u8) -> Option<usize> {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = from;
    while i < n {
        if b[i] == b'\\' && i + 1 < n {
            i += 2;
            continue;
        }
        if b[i] == b'`' {
            let ticks = b[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close) = find_closing_backticks(b, i + ticks, ticks) {
                i = close + ticks;
                continue;
            }
        }
        if b[i] == ch {
            // Skip `**` inside `*...*` so `*a **b** c*` matches the outer `*`.
            if i + 1 < n && b[i + 1] == ch {
                i += 2;
                continue;
            }
            if i > from
                && !b[i - 1].is_ascii_whitespace()
                && (ch != b'_' || is_underscore_close_ok(b, i + 1))
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_paragraphs_rules_quotes() {
        let reg = LanguageRegistry::builtin();
        let md = "# Title\n\nHello **world** and *rust*.\n\n> Quoted `code`\n\n---\n\nSub\n---";
        let blocks = parse_markdown(md, &reg);
        assert!(matches!(&blocks[0], MarkdownBlock::Heading { level: 1, .. }));
        assert_eq!(blocks[1], MarkdownBlock::Blank);
        assert!(matches!(&blocks[2], MarkdownBlock::Paragraph(s) if s.len() >= 4));
        assert!(blocks.iter().any(|b| matches!(b, MarkdownBlock::Quote(_))));
        assert!(blocks.contains(&MarkdownBlock::Rule));
        assert!(matches!(blocks.last(), Some(MarkdownBlock::Heading { level: 2, .. })));
    }

    #[test]
    fn lists_nested_ordered_and_tasks() {
        let reg = LanguageRegistry::builtin();
        let md = "- [x] Done task\n- [ ] Todo task\n  - nested bullet\n1. First\n2. Second";
        let blocks = parse_markdown(md, &reg);
        assert_eq!(blocks.len(), 5);
        assert!(matches!(&blocks[0], MarkdownBlock::ListItem { depth: 0, ordered: None, checked: Some(true), .. }));
        assert!(matches!(&blocks[1], MarkdownBlock::ListItem { depth: 0, ordered: None, checked: Some(false), .. }));
        assert!(matches!(&blocks[2], MarkdownBlock::ListItem { depth: 1, ordered: None, checked: None, .. }));
        assert!(matches!(&blocks[3], MarkdownBlock::ListItem { depth: 0, ordered: Some(1), checked: None, .. }));
        assert!(matches!(&blocks[4], MarkdownBlock::ListItem { depth: 0, ordered: Some(2), checked: None, .. }));
    }

    #[test]
    fn fenced_code_highlighted_and_tables() {
        let reg = LanguageRegistry::builtin();
        let md = "```rust\nlet x = 42;\n```\n\n| Name | Value |\n| --- | ---: |\n| a | 1 |\n| b | 2 |";
        let blocks = parse_markdown(md, &reg);
        match &blocks[0] {
            MarkdownBlock::Code { lang, lines } => {
                assert_eq!(lang.as_deref(), Some("rust"));
                assert_eq!(lines.len(), 1);
                assert!(lines[0].spans.iter().any(|s| s.group == "keyword"));
                assert!(lines[0].spans.iter().any(|s| s.group == "number"));
            }
            other => panic!("expected Code, got {other:?}"),
        }
        match blocks.last().unwrap() {
            MarkdownBlock::Table { header, rows } => {
                assert_eq!(header, &["Name", "Value"]);
                assert_eq!(rows, &[vec!["a", "1"], vec!["b", "2"]]);
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }

    #[test]
    fn inline_formatting_links_autolinks_and_snake_case() {
        let spans = parse_inline("foo_bar_baz **bold** *it* ~~del~~ `a*b` [druk](https://example.com) https://rust-lang.org.");
        assert_eq!(spans[0].text, "foo_bar_baz ");
        assert_eq!(spans[0].style, MdStyle::default());
        assert!(spans.iter().any(|s| s.text == "bold" && s.style.bold));
        assert!(spans.iter().any(|s| s.text == "it" && s.style.italic));
        assert!(spans.iter().any(|s| s.text == "del" && s.style.strike));
        assert!(spans.iter().any(|s| s.text == "a*b" && s.style.code));
        assert!(spans.iter().any(|s| s.text == "druk" && s.style.link && s.url.as_deref() == Some("https://example.com")));
        assert!(spans.iter().any(|s| s.text == "https://rust-lang.org" && s.style.link));
    }
}
