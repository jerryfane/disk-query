//! Vim modal editing: normal / insert / visual (char + line).
//!
//! Supported: counts; `h j k l w b e 0 ^ $ gg G { }`; `f F t T ; ,`; `i a I A o O`;
//! `x X dd D dw de cw cc C yy Y y p P`; `v V` + `d y c x > <`; text objects
//! `iw aw i" a" i' a' i( a( i[ a[ i{ a{`; `u` / `Ctrl+R`; `zz`; `J`; `r<char>`.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::editor::buffer::{Document, SelMode};
use crate::editor::textops::{char_at, char_len, class_of, first_non_blank, indent_of, is_blank};
use crate::types::{CursorPos, EditCommand, VimMode, VimOutcome};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
}

impl Op {
    fn as_char(self) -> char {
        match self {
            Op::Delete => 'd',
            Op::Change => 'c',
            Op::Yank => 'y',
            Op::Indent => '>',
            Op::Outdent => '<',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindKind {
    Forward,      // f
    Backward,     // F
    TillForward,  // t
    TillBackward, // T
}

impl FindKind {
    fn as_char(self) -> char {
        match self {
            FindKind::Forward => 'f',
            FindKind::Backward => 'F',
            FindKind::TillForward => 't',
            FindKind::TillBackward => 'T',
        }
    }

    fn opposite(self) -> Self {
        match self {
            FindKind::Forward => FindKind::Backward,
            FindKind::Backward => FindKind::Forward,
            FindKind::TillForward => FindKind::TillBackward,
            FindKind::TillBackward => FindKind::TillForward,
        }
    }

    fn is_forward(self) -> bool {
        matches!(self, FindKind::Forward | FindKind::TillForward)
    }

    fn is_till(self) -> bool {
        matches!(self, FindKind::TillForward | FindKind::TillBackward)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prefix {
    G,
    Z,
    Replace,
    Find(FindKind),
    TextObj(bool), // true = inner ('i'), false = around ('a')
}

#[derive(Debug, Clone, Default)]
pub struct VimMachine {
    mode: VimMode,
    visual_line: bool,
    visual_anchor: CursorPos,
    /// Numeric prefix before an operator or standalone command.
    count: String,
    /// Saved count from before a pending operator (so `2d3w` has count 6).
    op_count: String,
    pending_op: Option<Op>,
    pending_prefix: Option<Prefix>,
    register: String,
    register_linewise: bool,
    last_find: Option<(FindKind, char)>,
}

impl VimMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> VimMode {
        self.mode
    }

    /// Pending operator/count text (`2d`), for the status bar.
    pub fn pending(&self) -> String {
        let mut s = String::new();
        s.push_str(&self.op_count);
        if let Some(op) = self.pending_op {
            s.push(op.as_char());
        }
        s.push_str(&self.count);
        match self.pending_prefix {
            Some(Prefix::G) => s.push('g'),
            Some(Prefix::Z) => s.push('z'),
            Some(Prefix::Replace) => s.push('r'),
            Some(Prefix::Find(k)) => s.push(k.as_char()),
            Some(Prefix::TextObj(inner)) => s.push(if inner { 'i' } else { 'a' }),
            None => {}
        }
        s
    }

    /// Feed one key. In insert mode only `Esc` is consumed (back to normal, cursor one
    /// left) — everything else returns `consumed: false` for normal typing. In normal
    /// and visual modes every printable key is consumed.
    pub fn handle_key(&mut self, doc: &mut Document, key: &KeyEvent) -> VimOutcome {
        if key.kind == KeyEventKind::Release {
            return VimOutcome::default();
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if self.mode == VimMode::Insert {
            if !ctrl && !alt && key.code == KeyCode::Esc {
                self.mode = VimMode::Normal;
                self.clear_pending();
                let c = doc.cursor();
                if c.col > 0 {
                    doc.set_cursor(CursorPos::new(c.line, c.col - 1));
                }
                self.clamp_normal(doc);
                doc.seal_history();
                return VimOutcome { consumed: true, ..Default::default() };
            }
            return VimOutcome::default();
        }

        if alt {
            return VimOutcome::default();
        }

        let v0 = doc.version();
        let mut out = VimOutcome::default();

        if ctrl {
            match key.code {
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    let count = self.take_count().0;
                    self.clear_pending();
                    for _ in 0..count {
                        doc.apply(EditCommand::Redo);
                    }
                    self.clamp_normal(doc);
                    out.consumed = true;
                }
                KeyCode::Char('d') => {
                    let count = self.take_count().0;
                    self.clear_pending();
                    self.move_lines_vertical(doc, 10 * count, false);
                    self.sync_visual(doc);
                    out.consumed = true;
                }
                KeyCode::Char('u') => {
                    let count = self.take_count().0;
                    self.clear_pending();
                    self.move_lines_vertical(doc, 10 * count, true);
                    self.sync_visual(doc);
                    out.consumed = true;
                }
                _ => return VimOutcome::default(),
            }
            out.edited = doc.version() != v0;
            return out;
        }

        // Escape handling in Normal and Visual modes.
        if key.code == KeyCode::Esc {
            if self.mode == VimMode::Visual {
                self.exit_visual(doc);
                self.clear_pending();
                out.consumed = true;
            } else if !self.pending().is_empty() {
                self.clear_pending();
                out.consumed = true;
            }
            // In Normal mode with nothing pending, leave unconsumed so `app` can focus sidebar.
            return out;
        }

        // Pending single-character arguments (`r<char>`, `f<char>`, `t<char>`, `F<char>`, `T<char>`).
        if let Some(Prefix::Replace) = self.pending_prefix {
            let count = self.take_count().0;
            self.clear_pending();
            if let KeyCode::Char(ch) = key.code {
                self.do_replace_char(doc, ch, count);
            }
            self.clamp_normal(doc);
            out.consumed = true;
            out.edited = doc.version() != v0;
            return out;
        }

        if let Some(Prefix::Find(kind)) = self.pending_prefix {
            let op = self.pending_op;
            let count = self.take_count().0;
            self.clear_pending();
            if let KeyCode::Char(ch) = key.code {
                self.last_find = Some((kind, ch));
                self.run_find(doc, kind, ch, count, false, op, &mut out);
            }
            self.finish_step(doc);
            out.consumed = true;
            out.edited = doc.version() != v0;
            return out;
        }

        // Normalize arrow/nav keys to vim keys, or extract printable char.
        let ch = match key.code {
            KeyCode::Char(c) => c,
            KeyCode::Left => 'h',
            KeyCode::Right => 'l',
            KeyCode::Up => 'k',
            KeyCode::Down => 'j',
            KeyCode::Backspace => {
                self.clear_pending();
                self.move_left(doc, 1);
                self.finish_step(doc);
                return VimOutcome { consumed: true, ..Default::default() };
            }
            KeyCode::Enter => {
                self.clear_pending();
                self.move_lines_vertical(doc, 1, false);
                let l = doc.cursor().line;
                doc.set_cursor(CursorPos::new(l, first_non_blank(doc.line(l))));
                self.finish_step(doc);
                return VimOutcome { consumed: true, ..Default::default() };
            }
            KeyCode::Delete => 'x',
            _ => return VimOutcome::default(),
        };

        out.consumed = true;

        // Pending text object (`i` / `a` waiting for target char like `w`, `"`, `(`, `{`, ...).
        if let Some(Prefix::TextObj(inner)) = self.pending_prefix {
            let op = self.pending_op;
            self.clear_pending();
            self.run_text_object(doc, inner, ch, op, &mut out);
            self.finish_step(doc);
            out.edited = doc.version() != v0;
            return out;
        }

        // Pending `g` or `z`.
        if let Some(Prefix::G) = self.pending_prefix {
            let op = self.pending_op;
            let (count, counted) = self.take_count();
            self.clear_pending();
            if ch == 'g' {
                let target_line = if counted { count.saturating_sub(1).min(doc.line_count() - 1) } else { 0 };
                let target = CursorPos::new(target_line, first_non_blank(doc.line(target_line)));
                if let Some(op) = op {
                    self.apply_linewise_motion(doc, op, doc.cursor().line, target_line, &mut out);
                } else {
                    doc.set_cursor(target);
                }
            }
            self.finish_step(doc);
            out.edited = doc.version() != v0;
            return out;
        }

        if let Some(Prefix::Z) = self.pending_prefix {
            let (count, counted) = self.take_count();
            self.clear_pending();
            if ch == 'z' {
                if counted {
                    let line = count.saturating_sub(1).min(doc.line_count() - 1);
                    doc.set_cursor(CursorPos::new(line, first_non_blank(doc.line(line))));
                }
                out.center = true;
            }
            self.finish_step(doc);
            out.edited = doc.version() != v0;
            return out;
        }

        // Numeric count prefix (`0` starts a motion unless already accumulating digits).
        if ch.is_ascii_digit() && !(ch == '0' && self.count.is_empty()) {
            if self.count.len() < 6 {
                self.count.push(ch);
            }
            return out;
        }

        // If an operator is pending (`d`, `c`, `y`, `>`, `<`).
        if let Some(op) = self.pending_op {
            if (ch == 'i' || ch == 'a') && matches!(op, Op::Delete | Op::Change | Op::Yank) {
                self.pending_prefix = Some(Prefix::TextObj(ch == 'i'));
                return out;
            }
            if let Some(fk) = parse_find(ch) {
                self.pending_prefix = Some(Prefix::Find(fk));
                return out;
            }
            if ch == 'g' {
                self.pending_prefix = Some(Prefix::G);
                return out;
            }
            let (count, counted) = self.take_count();
            self.clear_pending();
            if ch == op.as_char() {
                self.apply_doubled_op(doc, op, count, &mut out);
            } else {
                self.apply_operator_motion(doc, op, ch, count, counted, &mut out);
            }
            self.finish_step(doc);
            out.edited = doc.version() != v0;
            return out;
        }

        // Visual mode dispatch.
        if self.mode == VimMode::Visual {
            self.dispatch_visual(doc, ch, &mut out);
            self.finish_step(doc);
            out.edited = doc.version() != v0;
            return out;
        }

        // Normal mode dispatch.
        self.dispatch_normal(doc, ch, &mut out);
        self.finish_step(doc);
        out.edited = doc.version() != v0;
        out
    }

    /// Back to normal, clearing pending state and any selection.
    pub fn reset(&mut self, doc: &mut Document) {
        self.mode = VimMode::Normal;
        self.visual_line = false;
        self.clear_pending();
        doc.set_selection_mode(None, SelMode::Plain);
        self.clamp_normal(doc);
    }

    // ── state helpers ────────────────────────────────────────────────────────

    fn clear_pending(&mut self) {
        self.count.clear();
        self.op_count.clear();
        self.pending_op = None;
        self.pending_prefix = None;
    }

    /// Multiply `op_count` and `count`, returning `(effective_count, any_digits_entered)`.
    fn take_count(&mut self) -> (usize, bool) {
        let has_op = !self.op_count.is_empty();
        let has_c = !self.count.is_empty();
        let a = self.op_count.parse::<usize>().unwrap_or(1).max(1);
        let b = self.count.parse::<usize>().unwrap_or(1).max(1);
        self.op_count.clear();
        self.count.clear();
        (a.saturating_mul(b).min(100_000), has_op || has_c)
    }

    fn begin_op(&mut self, op: Op) {
        self.op_count = std::mem::take(&mut self.count);
        self.pending_op = Some(op);
    }

    fn clamp_normal(&self, doc: &mut Document) {
        if self.mode == VimMode::Insert {
            return;
        }
        let c = doc.cursor();
        let len = doc.line_len(c.line);
        let max_col = len.saturating_sub(1);
        if c.col > max_col {
            let desired = doc.desired_col();
            doc.set_cursor(CursorPos::new(c.line, max_col));
            doc.set_desired_col(desired);
        }
    }

    fn sync_visual(&self, doc: &mut Document) {
        if self.mode == VimMode::Visual {
            let mode = if self.visual_line { SelMode::VisualLine } else { SelMode::VisualChar };
            doc.set_selection_mode(Some(self.visual_anchor), mode);
        }
    }

    fn finish_step(&self, doc: &mut Document) {
        self.clamp_normal(doc);
        if self.mode == VimMode::Visual {
            self.sync_visual(doc);
        }
    }

    fn exit_visual(&mut self, doc: &mut Document) {
        self.mode = VimMode::Normal;
        self.visual_line = false;
        doc.set_selection_mode(None, SelMode::Plain);
    }

    fn set_register(&mut self, text: String, linewise: bool, out: &mut VimOutcome) {
        if !text.is_empty() || linewise {
            self.register = text.clone();
            self.register_linewise = linewise;
            out.yanked = Some(text);
        }
    }

    // ── normal mode ──────────────────────────────────────────────────────────

    fn dispatch_normal(&mut self, doc: &mut Document, ch: char, out: &mut VimOutcome) {
        if let Some(fk) = parse_find(ch) {
            self.pending_prefix = Some(Prefix::Find(fk));
            return;
        }
        match ch {
            'g' => {
                self.pending_prefix = Some(Prefix::G);
                return;
            }
            'z' => {
                self.pending_prefix = Some(Prefix::Z);
                return;
            }
            'r' => {
                self.pending_prefix = Some(Prefix::Replace);
                return;
            }
            'd' => {
                self.begin_op(Op::Delete);
                return;
            }
            'c' => {
                self.begin_op(Op::Change);
                return;
            }
            'y' => {
                self.begin_op(Op::Yank);
                return;
            }
            '>' => {
                self.begin_op(Op::Indent);
                return;
            }
            '<' => {
                self.begin_op(Op::Outdent);
                return;
            }
            _ => {}
        }

        let (count, counted) = self.take_count();

        if self.run_motion(doc, ch, count, counted) {
            return;
        }

        match ch {
            'i' => {
                doc.set_selection_mode(None, SelMode::Plain);
                self.mode = VimMode::Insert;
            }
            'a' => {
                doc.set_selection_mode(None, SelMode::Plain);
                let c = doc.cursor();
                if doc.line_len(c.line) > 0 && c.col < doc.line_len(c.line) {
                    doc.set_cursor(CursorPos::new(c.line, c.col + 1));
                }
                self.mode = VimMode::Insert;
            }
            'I' => {
                doc.set_selection_mode(None, SelMode::Plain);
                let l = doc.cursor().line;
                doc.set_cursor(CursorPos::new(l, first_non_blank(doc.line(l))));
                self.mode = VimMode::Insert;
            }
            'A' => {
                doc.set_selection_mode(None, SelMode::Plain);
                let l = doc.cursor().line;
                doc.set_cursor(CursorPos::new(l, doc.line_len(l)));
                self.mode = VimMode::Insert;
            }
            'o' => {
                doc.set_selection_mode(None, SelMode::Plain);
                let l = doc.cursor().line;
                doc.set_cursor(CursorPos::new(l, doc.line_len(l)));
                doc.apply(EditCommand::Newline);
                self.mode = VimMode::Insert;
            }
            'O' => {
                doc.set_selection_mode(None, SelMode::Plain);
                let l = doc.cursor().line;
                let indent = indent_of(doc.line(l)).to_string();
                let pos = CursorPos::new(l, 0);
                doc.replace(pos, pos, &format!("{indent}\n"));
                doc.set_cursor(CursorPos::new(l, char_len(&indent)));
                self.mode = VimMode::Insert;
            }
            'v' => {
                self.mode = VimMode::Visual;
                self.visual_line = false;
                self.visual_anchor = doc.cursor();
                self.sync_visual(doc);
            }
            'V' => {
                self.mode = VimMode::Visual;
                self.visual_line = true;
                self.visual_anchor = doc.cursor();
                self.sync_visual(doc);
            }
            'x' => {
                let c = doc.cursor();
                let len = doc.line_len(c.line);
                if len > 0 && c.col < len {
                    let end = CursorPos::new(c.line, (c.col + count).min(len));
                    let removed = doc.text_range(c, end);
                    doc.replace(c, end, "");
                    doc.set_cursor(c);
                    self.set_register(removed, false, out);
                }
            }
            'X' => {
                let c = doc.cursor();
                if c.col > 0 {
                    let start = CursorPos::new(c.line, c.col.saturating_sub(count));
                    let removed = doc.text_range(start, c);
                    doc.replace(start, c, "");
                    doc.set_cursor(start);
                    self.set_register(removed, false, out);
                }
            }
            's' => {
                let c = doc.cursor();
                let len = doc.line_len(c.line);
                if len > 0 && c.col < len {
                    let end = CursorPos::new(c.line, (c.col + count).min(len));
                    let removed = doc.text_range(c, end);
                    doc.replace(c, end, "");
                    doc.set_cursor(c);
                    self.set_register(removed, false, out);
                }
                self.mode = VimMode::Insert;
            }
            'S' => {
                self.apply_doubled_op(doc, Op::Change, count, out);
            }
            'D' => {
                let c = doc.cursor();
                let end = CursorPos::new(c.line, doc.line_len(c.line));
                if end > c {
                    let removed = doc.text_range(c, end);
                    doc.replace(c, end, "");
                    doc.set_cursor(c);
                    self.set_register(removed, false, out);
                }
            }
            'C' => {
                let c = doc.cursor();
                let end = CursorPos::new(c.line, doc.line_len(c.line));
                if end > c {
                    let removed = doc.text_range(c, end);
                    doc.replace(c, end, "");
                    doc.set_cursor(c);
                    self.set_register(removed, false, out);
                }
                self.mode = VimMode::Insert;
            }
            'Y' => {
                self.apply_doubled_op(doc, Op::Yank, count, out);
            }
            'p' => self.do_paste(doc, false, count),
            'P' => self.do_paste(doc, true, count),
            'u' => {
                for _ in 0..count {
                    doc.apply(EditCommand::Undo);
                }
            }
            'J' => {
                let joins = if counted && count > 1 { count - 1 } else { 1 };
                self.do_join(doc, joins);
            }
            _ => {}
        }
    }

    // ── visual mode ──────────────────────────────────────────────────────────

    fn dispatch_visual(&mut self, doc: &mut Document, ch: char, out: &mut VimOutcome) {
        if let Some(fk) = parse_find(ch) {
            self.pending_prefix = Some(Prefix::Find(fk));
            return;
        }
        match ch {
            'g' => {
                self.pending_prefix = Some(Prefix::G);
                return;
            }
            'z' => {
                self.pending_prefix = Some(Prefix::Z);
                return;
            }
            'i' | 'a' => {
                self.pending_prefix = Some(Prefix::TextObj(ch == 'i'));
                return;
            }
            _ => {}
        }

        let (count, counted) = self.take_count();
        if self.run_motion(doc, ch, count, counted) {
            return;
        }

        match ch {
            'v' => {
                if !self.visual_line {
                    self.exit_visual(doc);
                } else {
                    self.visual_line = false;
                }
            }
            'V' => {
                if self.visual_line {
                    self.exit_visual(doc);
                } else {
                    self.visual_line = true;
                }
            }
            'o' => {
                let cur = doc.cursor();
                let anc = self.visual_anchor;
                self.visual_anchor = cur;
                doc.set_cursor(anc);
            }
            'd' | 'x' => {
                if self.visual_line {
                    let (a, b) = ordered_lines(self.visual_anchor.line, doc.cursor().line);
                    self.exit_visual(doc);
                    doc.set_cursor(CursorPos::new(a, 0));
                    self.delete_lines_range(doc, a, b, out);
                } else if let Some(sel) = doc.selection() {
                    let (s, e) = sel.ordered();
                    let removed = doc.text_range(s, e);
                    self.exit_visual(doc);
                    doc.set_cursor(s);
                    doc.replace(s, e, "");
                    doc.set_cursor(s);
                    self.set_register(removed, false, out);
                } else {
                    self.exit_visual(doc);
                }
            }
            'c' => {
                if self.visual_line {
                    let (a, b) = ordered_lines(self.visual_anchor.line, doc.cursor().line);
                    self.exit_visual(doc);
                    doc.set_cursor(CursorPos::new(a, 0));
                    self.change_lines_range(doc, a, b, out);
                } else if let Some(sel) = doc.selection() {
                    let (s, e) = sel.ordered();
                    let removed = doc.text_range(s, e);
                    self.exit_visual(doc);
                    doc.set_cursor(s);
                    doc.replace(s, e, "");
                    doc.set_cursor(s);
                    self.set_register(removed, false, out);
                    self.mode = VimMode::Insert;
                } else {
                    self.exit_visual(doc);
                }
            }
            'y' => {
                if self.visual_line {
                    let (a, b) = ordered_lines(self.visual_anchor.line, doc.cursor().line);
                    let yanked = yank_lines_text(doc, a, b);
                    self.exit_visual(doc);
                    doc.set_cursor(CursorPos::new(a, 0));
                    self.set_register(yanked, true, out);
                } else if let Some(sel) = doc.selection() {
                    let (s, e) = sel.ordered();
                    let yanked = doc.text_range(s, e);
                    self.exit_visual(doc);
                    doc.set_cursor(s);
                    self.set_register(yanked, false, out);
                } else {
                    self.exit_visual(doc);
                }
            }
            '>' => {
                let (a, b) = ordered_lines(self.visual_anchor.line, doc.cursor().line);
                self.exit_visual(doc);
                self.indent_lines(doc, a, b, false);
            }
            '<' => {
                let (a, b) = ordered_lines(self.visual_anchor.line, doc.cursor().line);
                self.exit_visual(doc);
                self.indent_lines(doc, a, b, true);
            }
            'p' | 'P' => {
                let reg = self.register.clone();
                let linewise = self.register_linewise;
                if let Some(sel) = doc.selection() {
                    let (s, e) = sel.ordered();
                    let replaced = doc.text_range(s, e);
                    self.exit_visual(doc);
                    let body = if linewise { reg.strip_suffix('\n').unwrap_or(&reg) } else { &reg };
                    let end = doc.replace(s, e, body);
                    doc.set_cursor(if end > s { doc.step_left(end) } else { s });
                    self.set_register(replaced, false, out);
                } else {
                    self.exit_visual(doc);
                }
            }
            _ => {}
        }
    }

    // ── motions ──────────────────────────────────────────────────────────────

    fn run_motion(&mut self, doc: &mut Document, ch: char, count: usize, counted: bool) -> bool {
        match ch {
            'h' => self.move_left(doc, count),
            'l' => self.move_right(doc, count),
            'j' => self.move_lines_vertical(doc, count, false),
            'k' => self.move_lines_vertical(doc, count, true),
            'w' => {
                let p = word_forward(doc, doc.cursor(), count);
                doc.set_cursor(p);
            }
            'b' => {
                let p = word_backward(doc, doc.cursor(), count);
                doc.set_cursor(p);
            }
            'e' => {
                let p = word_end(doc, doc.cursor(), count);
                doc.set_cursor(p);
            }
            '0' => {
                let l = doc.cursor().line;
                doc.set_cursor(CursorPos::new(l, 0));
            }
            '^' => {
                let l = doc.cursor().line;
                doc.set_cursor(CursorPos::new(l, first_non_blank(doc.line(l))));
            }
            '$' => {
                let l = doc.cursor().line;
                let max_col = doc.line_len(l).saturating_sub(1);
                doc.set_cursor(CursorPos::new(l, max_col));
            }
            'G' => {
                let line = if counted {
                    count.saturating_sub(1).min(doc.line_count() - 1)
                } else {
                    last_content_line(doc)
                };
                doc.set_cursor(CursorPos::new(line, first_non_blank(doc.line(line))));
            }
            '{' => {
                let line = paragraph_up(doc, doc.cursor().line, count);
                doc.set_cursor(CursorPos::new(line, 0));
            }
            '}' => {
                let line = paragraph_down(doc, doc.cursor().line, count);
                doc.set_cursor(CursorPos::new(line, 0));
            }
            ';' | ',' => {
                if let Some((kind, target)) = self.last_find {
                    let kind = if ch == ';' { kind } else { kind.opposite() };
                    let mut dummy = VimOutcome::default();
                    self.run_find(doc, kind, target, count, true, None, &mut dummy);
                }
            }
            _ => return false,
        }
        true
    }

    fn move_left(&self, doc: &mut Document, count: usize) {
        let c = doc.cursor();
        doc.set_cursor(CursorPos::new(c.line, c.col.saturating_sub(count)));
    }

    fn move_right(&self, doc: &mut Document, count: usize) {
        let c = doc.cursor();
        let max_col = doc.line_len(c.line).saturating_sub(1);
        doc.set_cursor(CursorPos::new(c.line, (c.col + count).min(max_col)));
    }

    fn move_lines_vertical(&self, doc: &mut Document, count: usize, up: bool) {
        let mut line = doc.cursor().line;
        for _ in 0..count {
            let next = if up { doc.prev_visible(line) } else { doc.next_visible(line) };
            match next {
                Some(l) => line = l,
                None => break,
            }
        }
        doc.set_cursor_line_keep_col(line);
    }

    // ── operators ────────────────────────────────────────────────────────────

    fn apply_doubled_op(&mut self, doc: &mut Document, op: Op, count: usize, out: &mut VimOutcome) {
        let from = doc.cursor().line;
        let to = (from + count - 1).min(doc.line_count() - 1);
        match op {
            Op::Delete => self.delete_lines_range(doc, from, to, out),
            Op::Change => self.change_lines_range(doc, from, to, out),
            Op::Yank => {
                let text = yank_lines_text(doc, from, to);
                self.set_register(text, true, out);
            }
            Op::Indent => self.indent_lines(doc, from, to, false),
            Op::Outdent => self.indent_lines(doc, from, to, true),
        }
    }

    fn apply_linewise_motion(
        &mut self,
        doc: &mut Document,
        op: Op,
        from: usize,
        to: usize,
        out: &mut VimOutcome,
    ) {
        let (a, b) = ordered_lines(from, to);
        match op {
            Op::Delete => self.delete_lines_range(doc, a, b, out),
            Op::Change => self.change_lines_range(doc, a, b, out),
            Op::Yank => {
                let text = yank_lines_text(doc, a, b);
                doc.set_cursor(CursorPos::new(a, first_non_blank(doc.line(a))));
                self.set_register(text, true, out);
            }
            Op::Indent => self.indent_lines(doc, a, b, false),
            Op::Outdent => self.indent_lines(doc, a, b, true),
        }
    }

    fn apply_operator_motion(
        &mut self,
        doc: &mut Document,
        op: Op,
        ch: char,
        count: usize,
        counted: bool,
        out: &mut VimOutcome,
    ) {
        let start = doc.cursor();
        // Linewise motions.
        match ch {
            'j' => {
                let mut l = start.line;
                for _ in 0..count {
                    if let Some(n) = doc.next_visible(l) {
                        l = n;
                    }
                }
                self.apply_linewise_motion(doc, op, start.line, l, out);
                return;
            }
            'k' => {
                let mut l = start.line;
                for _ in 0..count {
                    if let Some(p) = doc.prev_visible(l) {
                        l = p;
                    }
                }
                self.apply_linewise_motion(doc, op, start.line, l, out);
                return;
            }
            'G' => {
                let to = if counted {
                    count.saturating_sub(1).min(doc.line_count() - 1)
                } else {
                    last_content_line(doc)
                };
                self.apply_linewise_motion(doc, op, start.line, to, out);
                return;
            }
            '{' => {
                let to = paragraph_up(doc, start.line, count);
                self.apply_linewise_motion(doc, op, start.line, to, out);
                return;
            }
            '}' => {
                let to = paragraph_down(doc, start.line, count);
                self.apply_linewise_motion(doc, op, start.line, to, out);
                return;
            }
            ';' | ',' => {
                if let Some((kind, target)) = self.last_find {
                    let kind = if ch == ';' { kind } else { kind.opposite() };
                    self.run_find(doc, kind, target, count, true, Some(op), out);
                }
                return;
            }
            _ => {}
        }

        // Charwise motions -> half-open `[from, to)`.
        let range: Option<(CursorPos, CursorPos)> = match ch {
            'h' => {
                let from = CursorPos::new(start.line, start.col.saturating_sub(count));
                (from < start).then_some((from, start))
            }
            'l' => {
                let len = doc.line_len(start.line);
                let to = CursorPos::new(start.line, (start.col + count).min(len));
                (to > start).then_some((start, to))
            }
            '0' => (start.col > 0).then_some((CursorPos::new(start.line, 0), start)),
            '^' => {
                let fnb = CursorPos::new(start.line, first_non_blank(doc.line(start.line)));
                if fnb < start {
                    Some((fnb, start))
                } else if fnb > start {
                    Some((start, fnb))
                } else {
                    None
                }
            }
            '$' => {
                let end = CursorPos::new(start.line, doc.line_len(start.line));
                (end > start).then_some((start, end))
            }
            'w' => {
                let end = if op == Op::Change {
                    // `cw` behaves like `ce` when on a non-blank character.
                    let on_word = char_at(doc.line(start.line), start.col).is_some_and(|c| class_of(c) != 0);
                    if on_word {
                        let e = word_end(doc, start, count);
                        CursorPos::new(e.line, (e.col + 1).min(doc.line_len(e.line)))
                    } else {
                        word_forward_op(doc, start, count)
                    }
                } else {
                    word_forward_op(doc, start, count)
                };
                (end > start).then_some((start, end))
            }
            'e' => {
                let e = word_end(doc, start, count);
                let end = CursorPos::new(e.line, (e.col + 1).min(doc.line_len(e.line)));
                (end > start).then_some((start, end))
            }
            'b' => {
                let b = word_backward(doc, start, count);
                (b < start).then_some((b, start))
            }
            _ => None,
        };

        if let Some((from, to)) = range {
            self.apply_charwise_op(doc, op, from, to, out);
        }
    }

    fn apply_charwise_op(
        &mut self,
        doc: &mut Document,
        op: Op,
        from: CursorPos,
        to: CursorPos,
        out: &mut VimOutcome,
    ) {
        match op {
            Op::Indent => self.indent_lines(doc, from.line, to.line, false),
            Op::Outdent => self.indent_lines(doc, from.line, to.line, true),
            Op::Yank => {
                let text = doc.text_range(from, to);
                doc.set_cursor(from);
                self.set_register(text, false, out);
            }
            Op::Delete => {
                let text = doc.text_range(from, to);
                doc.replace(from, to, "");
                doc.set_cursor(from);
                self.set_register(text, false, out);
            }
            Op::Change => {
                let text = doc.text_range(from, to);
                doc.replace(from, to, "");
                doc.set_cursor(from);
                self.set_register(text, false, out);
                self.mode = VimMode::Insert;
            }
        }
    }

    fn delete_lines_range(&mut self, doc: &mut Document, from: usize, to: usize, out: &mut VimOutcome) {
        let to = to.min(doc.line_count() - 1);
        let yanked = yank_lines_text(doc, from, to);
        self.set_register(yanked, true, out);
        if from == 0 && to == doc.line_count() - 1 {
            let end = CursorPos::new(to, doc.line_len(to));
            doc.replace(CursorPos::new(0, 0), end, "");
            doc.set_cursor(CursorPos::new(0, 0));
        } else if to + 1 < doc.line_count() {
            doc.replace(CursorPos::new(from, 0), CursorPos::new(to + 1, 0), "");
            let l = from.min(doc.line_count() - 1);
            doc.set_cursor(CursorPos::new(l, first_non_blank(doc.line(l))));
        } else {
            let prev = from - 1;
            let s = CursorPos::new(prev, doc.line_len(prev));
            let e = CursorPos::new(to, doc.line_len(to));
            doc.replace(s, e, "");
            let l = prev.min(doc.line_count() - 1);
            doc.set_cursor(CursorPos::new(l, first_non_blank(doc.line(l))));
        }
    }

    fn change_lines_range(&mut self, doc: &mut Document, from: usize, to: usize, out: &mut VimOutcome) {
        let to = to.min(doc.line_count() - 1);
        let yanked = yank_lines_text(doc, from, to);
        self.set_register(yanked, true, out);
        let indent = indent_of(doc.line(from)).to_string();
        let s = CursorPos::new(from, 0);
        let e = CursorPos::new(to, doc.line_len(to));
        doc.replace(s, e, &indent);
        doc.set_cursor(CursorPos::new(from, char_len(&indent)));
        self.mode = VimMode::Insert;
    }

    fn indent_lines(&self, doc: &mut Document, from: usize, to: usize, outdent: bool) {
        let to = to.min(doc.line_count() - 1);
        let tab = doc.tab_size() as usize;
        doc.transaction(|d| {
            for l in from..=to {
                let line = d.line(l).to_string();
                if outdent {
                    let drop = crate::editor::textops::outdent_width(&line, tab);
                    if drop > 0 {
                        d.replace(CursorPos::new(l, 0), CursorPos::new(l, drop), "");
                    }
                } else if !is_blank(&line) {
                    let spaces = " ".repeat(tab);
                    d.replace(CursorPos::new(l, 0), CursorPos::new(l, 0), &spaces);
                }
            }
        });
        doc.set_cursor(CursorPos::new(from, first_non_blank(doc.line(from))));
    }

    // ── find (f F t T ; ,) ───────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn run_find(
        &mut self,
        doc: &mut Document,
        kind: FindKind,
        ch: char,
        count: usize,
        repeat: bool,
        op: Option<Op>,
        out: &mut VimOutcome,
    ) {
        let c = doc.cursor();
        let Some(target_col) = find_on_line(doc.line(c.line), c.col, kind, ch, count, repeat) else {
            return;
        };
        let target = CursorPos::new(c.line, target_col);
        let Some(op) = op else {
            doc.set_cursor(target);
            return;
        };
        let (from, to) = if kind.is_forward() {
            (c, CursorPos::new(c.line, (target_col + 1).min(doc.line_len(c.line))))
        } else {
            (target, c)
        };
        if to > from {
            self.apply_charwise_op(doc, op, from, to, out);
        }
    }

    // ── text objects ─────────────────────────────────────────────────────────

    fn run_text_object(
        &mut self,
        doc: &mut Document,
        inner: bool,
        target: char,
        op: Option<Op>,
        out: &mut VimOutcome,
    ) {
        let Some((from, to)) = find_text_object(doc, inner, target) else {
            return;
        };
        if let Some(op) = op {
            if from == to {
                // Empty inner object like `ci"` or `ci()` on `""` / `()`: still enter insert inside.
                if op == Op::Change {
                    doc.set_cursor(from);
                    self.mode = VimMode::Insert;
                }
                return;
            }
            self.apply_charwise_op(doc, op, from, to, out);
        } else if self.mode == VimMode::Visual && from < to {
            self.visual_line = false;
            self.visual_anchor = from;
            doc.set_cursor(doc.step_left(to));
        }
    }

    // ── paste, replace, join ─────────────────────────────────────────────────

    fn do_paste(&self, doc: &mut Document, before: bool, count: usize) {
        if self.register.is_empty() {
            return;
        }
        if self.register_linewise {
            let body = self.register.strip_suffix('\n').unwrap_or(&self.register);
            let mut repeated = String::new();
            for i in 0..count {
                if i > 0 {
                    repeated.push('\n');
                }
                repeated.push_str(body);
            }
            let l = doc.cursor().line;
            let insert_line = if before {
                let p = CursorPos::new(l, 0);
                doc.replace(p, p, &format!("{repeated}\n"));
                l
            } else {
                let p = CursorPos::new(l, doc.line_len(l));
                doc.replace(p, p, &format!("\n{repeated}"));
                l + 1
            };
            doc.set_cursor(CursorPos::new(insert_line, first_non_blank(doc.line(insert_line))));
        } else {
            let repeated = self.register.repeat(count);
            let c = doc.cursor();
            let len = doc.line_len(c.line);
            let at = if !before && c.col < len { CursorPos::new(c.line, c.col + 1) } else { c };
            let end = doc.replace(at, at, &repeated);
            let landed = if end > at { doc.step_left(end) } else { at };
            doc.set_cursor(landed);
        }
    }

    fn do_replace_char(&self, doc: &mut Document, ch: char, count: usize) {
        let c = doc.cursor();
        let len = doc.line_len(c.line);
        if len == 0 || c.col + count > len {
            return;
        }
        let end = CursorPos::new(c.line, c.col + count);
        let rep: String = std::iter::repeat_n(ch, count).collect();
        doc.replace(c, end, &rep);
        doc.set_cursor(CursorPos::new(c.line, c.col + count - 1));
    }

    fn do_join(&self, doc: &mut Document, joins: usize) {
        doc.transaction(|d| {
            let l = d.cursor().line;
            let mut last_join_col = d.cursor().col;
            for _ in 0..joins {
                if l + 1 >= d.line_count() {
                    break;
                }
                let cur = d.line(l).to_string();
                let next = d.line(l + 1).to_string();
                let next_fnb = first_non_blank(&next);
                let next_empty = next_fnb == char_len(&next);
                let cur_len = char_len(&cur);
                let sep = if cur.is_empty() || cur.ends_with([' ', '\t']) || next_empty { "" } else { " " };
                last_join_col = cur_len;
                d.replace(CursorPos::new(l, cur_len), CursorPos::new(l + 1, next_fnb), sep);
            }
            d.set_cursor(CursorPos::new(l, last_join_col.min(d.line_len(l).saturating_sub(1))));
        });
    }
}

// ── pure motion / search helpers ─────────────────────────────────────────────

fn parse_find(ch: char) -> Option<FindKind> {
    match ch {
        'f' => Some(FindKind::Forward),
        'F' => Some(FindKind::Backward),
        't' => Some(FindKind::TillForward),
        'T' => Some(FindKind::TillBackward),
        _ => None,
    }
}

fn ordered_lines(a: usize, b: usize) -> (usize, usize) {
    if a <= b { (a, b) } else { (b, a) }
}

fn yank_lines_text(doc: &Document, from: usize, to: usize) -> String {
    let to = to.min(doc.line_count() - 1);
    let mut s = doc.lines()[from..=to].join("\n");
    s.push('\n');
    s
}

fn last_content_line(doc: &Document) -> usize {
    let n = doc.line_count();
    if n > 1 && doc.line(n - 1).is_empty() { n - 2 } else { n - 1 }
}

fn find_on_line(line: &str, col: usize, kind: FindKind, target: char, count: usize, repeat: bool) -> Option<usize> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let skip = if repeat && kind.is_till() { 1 } else { 0 };
    let mut left = count;
    if kind.is_forward() {
        let start = col + 1 + skip;
        for (i, &c) in chars.iter().enumerate().skip(start) {
            if c == target {
                left -= 1;
                if left == 0 {
                    if kind == FindKind::Forward {
                        return Some(i);
                    }
                    let pos = i - 1;
                    return (pos != col).then_some(pos);
                }
            }
        }
    } else {
        if col < 1 + skip {
            return None;
        }
        let start = (col - 1 - skip).min(chars.len() - 1);
        for i in (0..=start).rev() {
            if chars[i] == target {
                left -= 1;
                if left == 0 {
                    if kind == FindKind::Backward {
                        return Some(i);
                    }
                    let pos = i + 1;
                    return (pos != col).then_some(pos);
                }
            }
        }
    }
    None
}

/// Vim `w` motion: start of next word.
fn word_forward(doc: &Document, mut pos: CursorPos, count: usize) -> CursorPos {
    for _ in 0..count {
        pos = step_word_forward(doc, pos, false);
    }
    pos
}

/// Operator `w` motion (e.g. `dw`): never eats the newline off the end of the current line
/// if we started on a word on this line and the next word is on the following line.
fn word_forward_op(doc: &Document, start: CursorPos, count: usize) -> CursorPos {
    let mut pos = start;
    for i in 0..count {
        let last_step = i + 1 == count;
        pos = step_word_forward(doc, pos, last_step);
    }
    pos
}

fn step_word_forward(doc: &Document, pos: CursorPos, stop_at_eol: bool) -> CursorPos {
    let chars: Vec<char> = doc.line(pos.line).chars().collect();
    let mut col = pos.col;
    if col < chars.len() {
        let kind = class_of(chars[col]);
        if kind != 0 {
            while col < chars.len() && class_of(chars[col]) == kind {
                col += 1;
            }
        }
        while col < chars.len() && class_of(chars[col]) == 0 {
            col += 1;
        }
        if col < chars.len() || stop_at_eol {
            return CursorPos::new(pos.line, col);
        }
    }
    // Cross to next line's first non-blank (or empty line).
    let mut line = pos.line + 1;
    while line < doc.line_count() {
        let l = doc.line(line);
        if l.is_empty() {
            return CursorPos::new(line, 0);
        }
        let fnb = first_non_blank(l);
        if fnb < char_len(l) {
            return CursorPos::new(line, fnb);
        }
        line += 1;
    }
    let last = doc.line_count() - 1;
    CursorPos::new(last, doc.line_len(last).saturating_sub(1))
}

/// Vim `b` motion: start of previous word.
fn word_backward(doc: &Document, mut pos: CursorPos, count: usize) -> CursorPos {
    for _ in 0..count {
        pos = step_word_backward(doc, pos);
    }
    pos
}

fn step_word_backward(doc: &Document, pos: CursorPos) -> CursorPos {
    let mut line = pos.line;
    let mut chars: Vec<char> = doc.line(line).chars().collect();
    let mut col = pos.col.min(chars.len());
    loop {
        if col == 0 {
            if line == 0 {
                return CursorPos::new(0, 0);
            }
            line -= 1;
            chars = doc.line(line).chars().collect();
            if chars.is_empty() {
                return CursorPos::new(line, 0);
            }
            col = chars.len();
        }
        while col > 0 && class_of(chars[col - 1]) == 0 {
            col -= 1;
        }
        if col > 0 {
            let kind = class_of(chars[col - 1]);
            while col > 0 && class_of(chars[col - 1]) == kind {
                col -= 1;
            }
            return CursorPos::new(line, col);
        }
    }
}

/// Vim `e` motion: end of current/next word (inclusive char index).
fn word_end(doc: &Document, mut pos: CursorPos, count: usize) -> CursorPos {
    for _ in 0..count {
        pos = step_word_end(doc, pos);
    }
    pos
}

fn step_word_end(doc: &Document, pos: CursorPos) -> CursorPos {
    let mut line = pos.line;
    let mut chars: Vec<char> = doc.line(line).chars().collect();
    let mut col = pos.col + 1;
    loop {
        while col < chars.len() && class_of(chars[col]) == 0 {
            col += 1;
        }
        if col < chars.len() {
            let kind = class_of(chars[col]);
            while col + 1 < chars.len() && class_of(chars[col + 1]) == kind {
                col += 1;
            }
            return CursorPos::new(line, col);
        }
        if line + 1 >= doc.line_count() {
            let len = chars.len();
            return CursorPos::new(line, len.saturating_sub(1));
        }
        line += 1;
        chars = doc.line(line).chars().collect();
        col = 0;
    }
}

fn paragraph_up(doc: &Document, mut row: usize, count: usize) -> usize {
    for _ in 0..count {
        if row == 0 {
            break;
        }
        row -= 1;
        while row > 0 && !is_blank(doc.line(row)) {
            row -= 1;
        }
    }
    row
}

fn paragraph_down(doc: &Document, mut row: usize, count: usize) -> usize {
    let max_row = doc.line_count() - 1;
    for _ in 0..count {
        if row >= max_row {
            break;
        }
        row += 1;
        while row < max_row && !is_blank(doc.line(row)) {
            row += 1;
        }
    }
    row
}

/// Find half-open range `[from, to)` for a vim text object (`iw`, `aw`, `i"`, `a(`, `i{`, ...).
fn find_text_object(doc: &Document, inner: bool, target: char) -> Option<(CursorPos, CursorPos)> {
    match target {
        'w' => find_word_object(doc, inner),
        '"' | '\'' | '`' => find_quote_object(doc, inner, target),
        '(' | ')' | 'b' => find_pair_object(doc, inner, '(', ')'),
        '[' | ']' => find_pair_object(doc, inner, '[', ']'),
        '{' | '}' | 'B' => find_pair_object(doc, inner, '{', '}'),
        '<' | '>' => find_pair_object(doc, inner, '<', '>'),
        _ => None,
    }
}

fn find_word_object(doc: &Document, inner: bool) -> Option<(CursorPos, CursorPos)> {
    let c = doc.cursor();
    let chars: Vec<char> = doc.line(c.line).chars().collect();
    if chars.is_empty() {
        return None;
    }
    let at = c.col.min(chars.len() - 1);
    let kind = class_of(chars[at]);
    let mut s = at;
    while s > 0 && class_of(chars[s - 1]) == kind {
        s -= 1;
    }
    let mut e = at + 1;
    while e < chars.len() && class_of(chars[e]) == kind {
        e += 1;
    }
    if !inner && kind != 0 {
        // `aw`: include trailing spaces if any, else leading spaces.
        let mut e2 = e;
        while e2 < chars.len() && class_of(chars[e2]) == 0 {
            e2 += 1;
        }
        if e2 > e {
            e = e2;
        } else {
            while s > 0 && class_of(chars[s - 1]) == 0 {
                s -= 1;
            }
        }
    }
    Some((CursorPos::new(c.line, s), CursorPos::new(c.line, e)))
}

fn find_quote_object(doc: &Document, inner: bool, quote: char) -> Option<(CursorPos, CursorPos)> {
    let c = doc.cursor();
    let chars: Vec<char> = doc.line(c.line).chars().collect();
    // Collect unescaped quote indices on the current line.
    let mut quotes = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if chars[i] == quote {
            quotes.push(i);
        }
        i += 1;
    }
    // Pair them: (0,1), (2,3), ... Pick the pair enclosing cursor, or the first pair after cursor.
    let mut chosen = None;
    for pair in quotes.chunks_exact(2) {
        let (open, close) = (pair[0], pair[1]);
        if c.col >= open && c.col <= close {
            chosen = Some((open, close));
            break;
        }
        if open > c.col && chosen.is_none() {
            chosen = Some((open, close));
        }
    }
    let (open, close) = chosen?;
    if inner {
        Some((CursorPos::new(c.line, open + 1), CursorPos::new(c.line, close)))
    } else {
        Some((CursorPos::new(c.line, open), CursorPos::new(c.line, close + 1)))
    }
}

fn find_pair_object(doc: &Document, inner: bool, open: char, close: char) -> Option<(CursorPos, CursorPos)> {
    let text = doc.text();
    let chars: Vec<char> = text.chars().collect();
    let cur_idx = pos_to_offset(doc, doc.cursor());
    if cur_idx >= chars.len() {
        return None;
    }

    let open_idx = if chars[cur_idx] == open {
        cur_idx
    } else {
        let mut depth = 1usize;
        let start = if cur_idx > 0 && chars[cur_idx] == close { cur_idx - 1 } else { cur_idx };
        let mut found = None;
        let mut i = start;
        loop {
            if chars[i] == close {
                depth += 1;
            } else if chars[i] == open {
                depth -= 1;
                if depth == 0 {
                    found = Some(i);
                    break;
                }
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        found?
    };

    let mut depth = 1usize;
    let mut close_idx = None;
    for (i, &ch) in chars.iter().enumerate().skip(open_idx + 1) {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                close_idx = Some(i);
                break;
            }
        }
    }
    let close_idx = close_idx?;

    if inner {
        Some((offset_to_pos(doc, open_idx + 1), offset_to_pos(doc, close_idx)))
    } else {
        Some((offset_to_pos(doc, open_idx), offset_to_pos(doc, close_idx + 1)))
    }
}

fn pos_to_offset(doc: &Document, pos: CursorPos) -> usize {
    let mut off = 0;
    for l in 0..pos.line.min(doc.line_count()) {
        off += doc.line_len(l) + 1;
    }
    off + pos.col.min(doc.line_len(pos.line))
}

fn offset_to_pos(doc: &Document, mut off: usize) -> CursorPos {
    for l in 0..doc.line_count() {
        let len = doc.line_len(l);
        if off <= len {
            return CursorPos::new(l, off);
        }
        off -= len + 1;
    }
    let last = doc.line_count() - 1;
    CursorPos::new(last, doc.line_len(last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn k(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn esc() -> KeyEvent {
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    }

    fn feed(vim: &mut VimMachine, doc: &mut Document, keys: &str) -> VimOutcome {
        let mut last = VimOutcome::default();
        for ch in keys.chars() {
            let o = vim.handle_key(doc, &k(ch));
            if o.yanked.is_some() {
                last.yanked = o.yanked;
            }
            last.consumed = o.consumed;
            last.edited |= o.edited;
            last.center |= o.center;
        }
        last
    }

    #[test]
    fn modes_and_insert_escape() {
        let mut doc = Document::new("hello");
        let mut vim = VimMachine::new();
        assert_eq!(vim.mode(), VimMode::Normal);

        // Normal Esc with nothing pending is NOT consumed (app hands focus to tree).
        assert!(!vim.handle_key(&mut doc, &esc()).consumed);

        // Enter insert via `a` -> cursor moves right to col 1, typing unconsumed.
        let o = vim.handle_key(&mut doc, &k('a'));
        assert!(o.consumed);
        assert_eq!(vim.mode(), VimMode::Insert);
        assert_eq!(doc.cursor(), CursorPos::new(0, 1));
        assert!(!vim.handle_key(&mut doc, &k('x')).consumed);

        // Escape leaves Insert and moves cursor 1 left.
        let o = vim.handle_key(&mut doc, &esc());
        assert!(o.consumed);
        assert_eq!(vim.mode(), VimMode::Normal);
        assert_eq!(doc.cursor(), CursorPos::new(0, 0));
    }

    #[test]
    fn motions_and_counts() {
        let mut doc = Document::new("  foo bar baz\nsecond line\n\nfourth line");
        let mut vim = VimMachine::new();

        feed(&mut vim, &mut doc, "^");
        assert_eq!(doc.cursor(), CursorPos::new(0, 2));
        feed(&mut vim, &mut doc, "2w");
        assert_eq!(doc.cursor(), CursorPos::new(0, 10));
        feed(&mut vim, &mut doc, "e");
        assert_eq!(doc.cursor(), CursorPos::new(0, 12));
        feed(&mut vim, &mut doc, "b");
        assert_eq!(doc.cursor(), CursorPos::new(0, 10));
        feed(&mut vim, &mut doc, "0");
        assert_eq!(doc.cursor(), CursorPos::new(0, 0));
        feed(&mut vim, &mut doc, "$");
        assert_eq!(doc.cursor(), CursorPos::new(0, 12));
        feed(&mut vim, &mut doc, "}");
        assert_eq!(doc.cursor(), CursorPos::new(2, 0));
        feed(&mut vim, &mut doc, "{");
        assert_eq!(doc.cursor(), CursorPos::new(0, 0));
        feed(&mut vim, &mut doc, "G");
        assert_eq!(doc.cursor(), CursorPos::new(3, 0));
        feed(&mut vim, &mut doc, "gg");
        assert_eq!(doc.cursor(), CursorPos::new(0, 2));
        feed(&mut vim, &mut doc, "2G");
        assert_eq!(doc.cursor(), CursorPos::new(1, 0));
    }

    #[test]
    fn find_and_repeat() {
        let mut doc = Document::new("a,b,c,d");
        let mut vim = VimMachine::new();
        feed(&mut vim, &mut doc, "f,");
        assert_eq!(doc.cursor(), CursorPos::new(0, 1));
        feed(&mut vim, &mut doc, ";");
        assert_eq!(doc.cursor(), CursorPos::new(0, 3));
        feed(&mut vim, &mut doc, ",");
        assert_eq!(doc.cursor(), CursorPos::new(0, 1));
        feed(&mut vim, &mut doc, "tc");
        assert_eq!(doc.cursor(), CursorPos::new(0, 3));
        feed(&mut vim, &mut doc, "df,");
        assert_eq!(doc.text(), "a,bd");
    }

    #[test]
    fn operators_yank_paste_undo_redo() {
        let mut doc = Document::new("one\ntwo\nthree");
        let mut vim = VimMachine::new();
        let o = feed(&mut vim, &mut doc, "dd");
        assert_eq!(doc.text(), "two\nthree");
        assert_eq!(o.yanked.as_deref(), Some("one\n"));
        feed(&mut vim, &mut doc, "p");
        assert_eq!(doc.text(), "two\none\nthree");
        feed(&mut vim, &mut doc, "u");
        assert_eq!(doc.text(), "two\nthree");
        vim.handle_key(&mut doc, &ctrl('r'));
        assert_eq!(doc.text(), "two\none\nthree");
    }

    #[test]
    fn dw_cw_de_and_d_c() {
        let mut doc = Document::new("alpha beta gamma");
        let mut vim = VimMachine::new();
        feed(&mut vim, &mut doc, "dw");
        assert_eq!(doc.text(), "beta gamma");
        feed(&mut vim, &mut doc, "cw");
        assert_eq!(vim.mode(), VimMode::Insert);
        assert_eq!(doc.text(), " gamma");
        vim.handle_key(&mut doc, &esc());
        feed(&mut vim, &mut doc, "D");
        assert_eq!(doc.text(), "");
    }

    #[test]
    fn text_objects() {
        let mut doc = Document::new("fn foo(\"hello world\") { bar(1, 2) }");
        let mut vim = VimMachine::new();
        // Move inside "hello world"
        feed(&mut vim, &mut doc, "f\"l");
        feed(&mut vim, &mut doc, "di\"");
        assert_eq!(doc.text(), "fn foo(\"\") { bar(1, 2) }");
        feed(&mut vim, &mut doc, "u");
        // Move into bar
        feed(&mut vim, &mut doc, "fb");
        feed(&mut vim, &mut doc, "diw");
        assert_eq!(doc.text(), "fn foo(\"hello world\") { (1, 2) }");
        // Delete inside ()
        feed(&mut vim, &mut doc, "f1");
        feed(&mut vim, &mut doc, "da(");
        assert_eq!(doc.text(), "fn foo(\"hello world\") {  }");
    }

    #[test]
    fn visual_and_visual_line() {
        let mut doc = Document::new("aa\nbb\ncc");
        let mut vim = VimMachine::new();
        feed(&mut vim, &mut doc, "Vjd");
        assert_eq!(doc.text(), "cc");
        assert_eq!(vim.mode(), VimMode::Normal);
        feed(&mut vim, &mut doc, "u");
        feed(&mut vim, &mut doc, "vlx");
        assert_eq!(doc.text(), "\nbb\ncc");
    }

    #[test]
    fn join_replace_center_pending() {
        let mut doc = Document::new("hello\n   world");
        let mut vim = VimMachine::new();
        feed(&mut vim, &mut doc, "J");
        assert_eq!(doc.text(), "hello world");
        feed(&mut vim, &mut doc, "0rH");
        assert_eq!(doc.text(), "Hello world");
        feed(&mut vim, &mut doc, "2d");
        assert_eq!(vim.pending(), "2d");
        assert!(vim.handle_key(&mut doc, &esc()).consumed);
        assert_eq!(vim.pending(), "");
        let o = feed(&mut vim, &mut doc, "zz");
        assert!(o.center);
    }
}
