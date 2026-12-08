//! Indentation-based foldable regions.

use crate::editor::textops::{indent_width, is_blank};
use crate::types::FoldRange;

/// Every foldable block: a line followed by lines indented deeper (blank lines inside
/// belong to the block; trailing blanks do not). `collapsed: false`.
///
/// Sorted by `start`, outer before inner on a shared start (druk's `foldableRegions`).
pub fn foldable_regions(lines: &[String], tab_size: u8) -> Vec<FoldRange> {
    let tab = tab_size.max(1) as usize;
    let mut regions = Vec::new();
    let mut open: Vec<(usize, usize)> = Vec::new(); // (indent, start)
    let mut last_filled: Option<usize> = None;
    let close = |indent: Option<usize>,
                 open: &mut Vec<(usize, usize)>,
                 last_filled: Option<usize>,
                 regions: &mut Vec<FoldRange>| {
        while let Some(&(ind, start)) = open.last() {
            if let Some(i) = indent
                && ind < i
            {
                break;
            }
            open.pop();
            if let Some(lf) = last_filled
                && lf > start
            {
                regions.push(FoldRange { start, end: lf, collapsed: false });
            }
        }
    };
    for (i, line) in lines.iter().enumerate() {
        if is_blank(line) {
            continue;
        }
        let indent = indent_width(line, tab);
        close(Some(indent), &mut open, last_filled, &mut regions);
        open.push((indent, i));
        last_filled = Some(i);
    }
    close(None, &mut open, last_filled, &mut regions);
    regions.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    regions
}

/// Does any line start a foldable block? (Reserves the gutter's fold column.)
pub fn has_foldable(lines: &[String], tab_size: u8) -> bool {
    let tab = tab_size.max(1) as usize;
    let mut prev: Option<usize> = None;
    for line in lines {
        if is_blank(line) {
            continue;
        }
        let indent = indent_width(line, tab);
        if let Some(p) = prev
            && indent > p
        {
            return true;
        }
        prev = Some(indent);
    }
    false
}

/// Does `line` start a foldable block (the next non-blank line is indented deeper)?
pub fn folds_from(lines: &[String], line: usize, tab_size: u8) -> bool {
    let tab = tab_size.max(1) as usize;
    let Some(own) = lines.get(line) else { return false };
    if is_blank(own) {
        return false;
    }
    let own = indent_width(own, tab);
    for next in lines.iter().skip(line + 1) {
        if is_blank(next) {
            continue;
        }
        return indent_width(next, tab) > own;
    }
    false
}

/// The region anchored at `line`: it runs to the last non-blank line indented deeper.
pub fn region_at(lines: &[String], line: usize, tab_size: u8) -> Option<FoldRange> {
    if !folds_from(lines, line, tab_size) {
        return None;
    }
    let tab = tab_size.max(1) as usize;
    let own = indent_width(&lines[line], tab);
    let mut end = line;
    for (i, next) in lines.iter().enumerate().skip(line + 1) {
        if is_blank(next) {
            continue;
        }
        if indent_width(next, tab) <= own {
            break;
        }
        end = i;
    }
    (end > line).then_some(FoldRange { start: line, end, collapsed: false })
}

/// The innermost region containing `line` (a region contains its anchor).
pub fn innermost_region(regions: &[FoldRange], line: usize) -> Option<FoldRange> {
    let mut best: Option<FoldRange> = None;
    for r in regions {
        if line < r.start || line > r.end {
            continue;
        }
        match best {
            None => best = Some(*r),
            Some(b) if r.start > b.start || (r.start == b.start && r.end < b.end) => best = Some(*r),
            _ => {}
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.split('\n').map(String::from).collect()
    }

    #[test]
    fn regions_basic() {
        let l = lines("fn a() {\n  x\n\n  y\n}\nz");
        let r = foldable_regions(&l, 2);
        assert_eq!(r, vec![FoldRange { start: 0, end: 3, collapsed: false }]);
        assert!(has_foldable(&l, 2));
        assert!(folds_from(&l, 0, 2));
        assert!(!folds_from(&l, 1, 2));
        assert_eq!(region_at(&l, 0, 2), Some(FoldRange { start: 0, end: 3, collapsed: false }));
    }

    #[test]
    fn nested_and_trailing_blanks() {
        let l = lines("a\n  b\n    c\n    d\n  e\n\n\nf");
        let r = foldable_regions(&l, 2);
        assert_eq!(
            r,
            vec![
                FoldRange { start: 0, end: 4, collapsed: false },
                FoldRange { start: 1, end: 3, collapsed: false },
            ]
        );
        assert_eq!(innermost_region(&r, 2).unwrap().start, 1);
        assert_eq!(innermost_region(&r, 4).unwrap().start, 0);
        assert_eq!(innermost_region(&r, 7), None);
    }

    #[test]
    fn tabs_count_as_stops() {
        let l = lines("a\n\tb\n\t\tc");
        let r = foldable_regions(&l, 4);
        assert_eq!(r.len(), 2);
        assert!(!has_foldable(&lines("a\nb\nc"), 2));
    }
}
