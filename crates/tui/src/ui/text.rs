#[cfg(test)]
use super::tests::ROW_RENDERS;
use super::theme::SELECTED;
use crossterm::style::Colored;
use ratatui::Frame;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::symbols::half_block;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
struct Row {
    line: Arc<Line<'static>>,
    bytes: Range<usize>,
    inset: usize,
    edge: Option<(char, Color)>,
}

impl Row {
    fn edge(at: usize, symbol: char, color: Color) -> Self {
        Self {
            bytes: at..at,
            edge: Some((symbol, color)),
            ..Self::default()
        }
    }

    fn prepend(&mut self, prefix: Span<'static>) {
        self.inset += prefix.width();
        Arc::make_mut(&mut self.line).spans.insert(0, prefix);
    }
}

#[derive(Default)]
struct PaintedRow {
    line: Option<Arc<Line<'static>>>,
    cells: Vec<Cell>,
}

impl PaintedRow {
    fn draw(&mut self, row: &Row, area: Rect, buffer: &mut Buffer) {
        let line = &row.line;
        let start = buffer.index_of(area.x, area.y);
        let width = usize::from(area.width);
        let cells = start..start + width;
        if self.cells.len() == width && self.line.as_ref().is_some_and(|old| Arc::ptr_eq(old, line))
        {
            buffer.content[cells].clone_from_slice(&self.cells);
            return;
        }
        #[cfg(test)]
        ROW_RENDERS.with(|n| n.set(n.get() + 1));
        if let Some((symbol, color)) = row.edge {
            // The uncovered half of each cell inherits the surrounding pane's background
            if !Colored::ansi_color_disabled_memoized() {
                for cell in &mut buffer.content[cells.clone()] {
                    cell.set_char(symbol).set_fg(color);
                }
            }
        } else {
            line.as_ref().render(area, buffer);
            if let Some(bg) = line.style.bg {
                buffer.set_style(area, Style::new().bg(bg));
            }
        }
        self.line = Some(Arc::clone(line));
        self.cells.clear();
        self.cells.extend_from_slice(&buffer.content[cells]);
    }
}

#[derive(Default)]
pub struct Document {
    width: usize,
    plain: String,
    rows: Vec<Row>,
    viewport: Vec<PaintedRow>,
}

pub fn clean(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c.is_control() && c != '\n') {
        return Cow::Borrowed(text);
    }
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

fn push_span(row: &mut Line<'static>, text: &str, style: Style) {
    if let Some(last) = row.spans.last_mut().filter(|s| s.style == style) {
        last.content.to_mut().push_str(text);
    } else {
        row.push_span(Span::styled(text.to_owned(), style));
    }
}

impl Document {
    pub fn new(width: u16) -> Self {
        Self {
            width: usize::from(width.max(1)),
            ..Self::default()
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn text(&self) -> &str {
        &self.plain
    }

    pub fn background_at(&self, index: usize) -> Option<Color> {
        self.rows.get(index)?.line.style.bg
    }

    pub fn ends_with_block(&self) -> bool {
        self.rows.last().is_some_and(|row| row.edge.is_some())
    }

    pub fn block_padding(&self) -> usize {
        usize::from(self.width >= 8)
    }

    pub fn block(&mut self, color: Color, render: impl FnOnce(&mut Self)) {
        let start = self.len();
        let padding = self.block_padding();
        self.width -= padding * 2;
        render(self);
        self.width += padding * 2;
        if start == self.len() {
            return;
        }
        for row in &mut self.rows[start..] {
            if padding != 0 {
                row.prepend(Span::raw(" "));
            }
            let line = Arc::make_mut(&mut row.line);
            line.style = line.style.bg(color);
        }
        // Visual padding must not introduce newlines into copied text
        let first = self.rows[start].bytes.start;
        self.rows
            .insert(start, Row::edge(first, half_block::LOWER, color));
        self.rows
            .push(Row::edge(self.plain.len(), half_block::UPPER, color));
    }

    // Soft wraps add no bytes
    pub fn append_rows(&mut self, source: &Self, range: Range<usize>) {
        let rows = &source.rows[range];
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return;
        };
        if !self.rows.is_empty() {
            self.plain.push('\n');
        }
        let start = first.bytes.start;
        let offset = self.plain.len();
        self.plain.push_str(&source.plain[start..last.bytes.end]);
        self.rows.extend(rows.iter().map(|row| Row {
            line: Arc::clone(&row.line),
            bytes: (row.bytes.start - start + offset)..(row.bytes.end - start + offset),
            inset: row.inset,
            edge: row.edge,
        }));
    }

    pub fn replace_rows(&mut self, range: Range<usize>, mut source: Self) {
        let start = self.rows[range.start].bytes.start;
        let old_end = self.rows[range.end - 1].bytes.end;
        let end = start + source.plain.len();
        self.plain.replace_range(start..old_end, &source.plain);
        for row in &mut source.rows {
            row.bytes = start + row.bytes.start..start + row.bytes.end;
        }
        for row in &mut self.rows[range.end..] {
            row.bytes = end + (row.bytes.start - old_end)..end + (row.bytes.end - old_end);
        }
        self.rows.splice(range, source.rows);
    }

    pub fn sync_rows(&mut self, offset: usize, source: &Self) {
        let keep = self.rows[offset..]
            .iter()
            .zip(&source.rows)
            .take_while(|(a, b)| Arc::ptr_eq(&a.line, &b.line))
            .count();
        if keep < source.len() {
            self.truncate(offset + keep);
            self.append_rows(source, keep..source.len());
        }
    }

    pub fn truncate(&mut self, rows: usize) {
        if rows >= self.rows.len() {
            return;
        }
        self.rows.truncate(rows);
        self.plain
            .truncate(self.rows.last().map_or(0, |r| r.bytes.end));
    }

    pub fn remove_first_rows(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let bytes = self
            .rows
            .get(count)
            .map_or(self.plain.len(), |row| row.bytes.start);
        self.plain.drain(..bytes);
        self.rows.drain(..count);
        for row in &mut self.rows {
            row.bytes.start -= bytes;
            row.bytes.end -= bytes;
        }
    }

    pub fn push<'a>(&mut self, line: impl Into<Line<'a>>) {
        self.push_line(&line.into());
    }

    pub fn push_line(&mut self, line: &Line<'_>) {
        self.wrap_line(line, self.width);
    }

    fn wrap_line(&mut self, line: &Line<'_>, columns: usize) {
        if !self.rows.is_empty() {
            self.plain.push('\n');
        }
        let mut start = self.plain.len();
        let mut row = Line::default();
        let mut used = 0;
        for span in &line.spans {
            let style = line.style.patch(span.style);
            let width = span.width();
            if used + width <= columns && !span.content.chars().any(char::is_control) {
                self.plain.push_str(&span.content);
                push_span(&mut row, &span.content, style);
                used += width;
                continue;
            }
            for word in span.content.split_word_bounds() {
                let width = word.width();
                if used > 0 && used + width > columns && width <= columns && !word.trim().is_empty()
                {
                    self.finish_row(row, start);
                    row = Line::default();
                    start = self.plain.len();
                    used = 0;
                }
                for unit in word.graphemes(true) {
                    if unit.chars().any(char::is_control) {
                        continue;
                    }
                    let width = unit.width();
                    if used > 0 && used + width > columns {
                        self.finish_row(row, start);
                        row = Line::default();
                        start = self.plain.len();
                        used = 0;
                    }
                    self.plain.push_str(unit);
                    used += width;
                    push_span(&mut row, unit, style);
                }
            }
        }
        self.finish_row(row, start);
    }

    fn finish_row(&mut self, line: Line<'static>, start: usize) {
        self.rows.push(Row {
            line: Arc::new(line),
            bytes: start..self.plain.len(),
            inset: 0,
            edge: None,
        });
    }

    pub fn raw(&mut self, text: &str, style: Style) {
        for line in clean(text).split('\n') {
            self.push(Line::styled(line, style));
        }
    }

    // Keep labels and continuation padding out of selection and clipboard text
    pub fn prefixed(&mut self, label: Span<'static>, text: &str, style: Style) {
        let inset = label.width();
        if self.width < inset + 2 {
            self.raw(text, style);
            return;
        }
        let start = self.len();
        for line in clean(text).split('\n') {
            self.wrap_line(&Line::styled(line, style), self.width - inset);
        }
        let mut first = Some(label);
        for row in &mut self.rows[start..] {
            let prefix = first.take().unwrap_or_else(|| Span::raw(" ".repeat(inset)));
            row.prepend(prefix);
        }
    }

    pub fn hit(&self, row: usize, col: usize) -> Range<usize> {
        let Some(row) = self.rows.get(row) else {
            return self.plain.len()..self.plain.len();
        };
        if col < row.inset {
            return row.bytes.start..row.bytes.start;
        }
        let mut x = row.inset;
        let mut start = row.bytes.start;
        for unit in self.plain[row.bytes.clone()].graphemes(true) {
            x += unit.width();
            if x > col {
                return start..start + unit.len();
            }
            start += unit.len();
        }
        row.bytes.end..row.bytes.end
    }

    pub fn position(&self, byte: usize) -> (usize, usize) {
        let index = self
            .rows
            .partition_point(|r| r.bytes.start <= byte)
            .saturating_sub(1);
        let Some(row) = self.rows.get(index) else {
            return (0, 0);
        };
        let end = byte.min(row.bytes.end);
        (index, row.inset + self.plain[row.bytes.start..end].width())
    }

    pub fn word(&self, byte: usize) -> Range<usize> {
        let line = self.logical_line(byte);
        for (i, word) in self.plain[line.clone()].split_word_bound_indices() {
            let start = line.start + i;
            if start + word.len() > byte {
                return start..start + word.len();
            }
        }
        byte..byte
    }

    pub fn logical_line(&self, byte: usize) -> Range<usize> {
        let byte = byte.min(self.plain.len());
        let start = self.plain[..byte].rfind('\n').map_or(0, |p| p + 1);
        let end = self.plain[byte..]
            .find('\n')
            .map_or(self.plain.len(), |p| p + byte);
        start..end
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        top: usize,
        selection: Option<Range<usize>>,
    ) {
        let area = area.intersection(frame.area());
        if area.is_empty() {
            return;
        }
        let height = usize::from(area.height);
        self.viewport.resize_with(height, PaintedRow::default);
        for (y, index) in (area.top()..area.bottom()).zip(top..self.rows.len()) {
            let row = &self.rows[index];
            let rect = Rect::new(area.x, y, area.width, 1);
            self.viewport[index % height].draw(row, rect, frame.buffer_mut());
            let Some(range) = &selection else { continue };
            let start = range.start.max(row.bytes.start);
            let end = range.end.min(row.bytes.end);
            if start < end && self.plain.is_char_boundary(start) && self.plain.is_char_boundary(end)
            {
                let left = (row.inset + self.plain[row.bytes.start..start].width()) as u16;
                let width = self.plain[start..end].width() as u16;
                let rect = Rect::new(area.x.saturating_add(left), y, width, 1).intersection(area);
                frame.buffer_mut().set_style(rect, SELECTED);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Modifier;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn clean_borrows_plain_markdown_and_normalizes_control_characters() {
        let text = "**Body**\n\nHello 👩‍💻";
        assert!(matches!(clean(text), Cow::Borrowed(_)));
        assert_eq!(clean("a\r\nb\rc\t\x1b\u{85}"), "a\nb\nc    ");
    }

    #[test]
    fn prefixed_rows_keep_selection_on_the_original_text_after_reflow_and_copy() {
        let text = "中文ab\nnext";
        let mut source = Document::new(9);
        source.prefixed(Span::raw("Out  "), text, Style::new());
        assert_eq!(source.len(), 3);
        let mut doc = Document::new(9);
        doc.append_rows(&source, 0..source.len());
        assert_eq!(doc.text(), text);
        assert!(doc.hit(0, 2).is_empty());
        assert_eq!(&doc.text()[doc.hit(0, 6)], "中");
        assert_eq!(doc.position(doc.hit(1, 5).start), (1, 5));
        assert_eq!(&doc.text()[doc.hit(0, 5).start..doc.hit(2, 8).end], text);
        let mut terminal = Terminal::new(TestBackend::new(9, 3)).unwrap();
        let frame = terminal
            .draw(|f| doc.draw(f, f.area(), 0, Some(0..text.len())))
            .unwrap();
        for row in 0..3 {
            assert!(!frame.buffer[(4, row)].modifier.contains(Modifier::REVERSED));
            assert!(frame.buffer[(5, row)].modifier.contains(Modifier::REVERSED));
        }
    }

    #[test]
    fn wide_and_combining_characters_use_one_hit_and_copy_without_soft_breaks() {
        let mut doc = Document::new(5);
        doc.raw("Ａe\u{301}👩‍💻ab\nＮＥＷ", Style::new());
        assert_eq!(doc.len(), 4);
        assert_eq!(doc.hit(0, 0), doc.hit(0, 1));
        assert_eq!(&doc.text()[doc.hit(0, 2)], "e\u{301}");
        assert_eq!(&doc.text()[doc.hit(0, 4)], "👩‍💻");
        assert_eq!(
            &doc.text()[doc.hit(0, 1).start..doc.hit(2, 1).end],
            "Ａe\u{301}👩‍💻ab\nＮ"
        );
        assert_eq!(doc.position(doc.hit(2, 2).start), (2, 2));
        assert_eq!(&doc.text()[doc.word(doc.hit(1, 1).start)], "ab");
        doc.truncate(2);
        assert_eq!(doc.text(), "Ａe\u{301}👩‍💻ab");
    }
}
