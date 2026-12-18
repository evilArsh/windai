#[cfg(test)]
use super::tests::ROW_RENDERS;
use super::theme::SELECTED;
use ratatui::Frame;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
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
}

#[derive(Default)]
struct PaintedRow {
    line: Option<Arc<Line<'static>>>,
    cells: Vec<Cell>,
}

impl PaintedRow {
    fn draw(&mut self, line: &Arc<Line<'static>>, area: Rect, buffer: &mut Buffer) {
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
        line.as_ref().render(area, buffer);
        if let Some(bg) = line.style.bg {
            buffer.set_style(area, Style::new().bg(bg));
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

    pub fn background(&mut self, start: usize, color: Color) {
        for row in &mut self.rows[start..] {
            let line = Arc::make_mut(&mut row.line);
            line.style = line.style.bg(color);
        }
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
        if !self.rows.is_empty() {
            self.plain.push('\n');
        }
        let mut start = self.plain.len();
        let mut row = Line::default();
        let mut used = 0;
        for span in &line.spans {
            let style = line.style.patch(span.style);
            let width = span.width();
            if used + width <= self.width && !span.content.chars().any(char::is_control) {
                self.plain.push_str(&span.content);
                push_span(&mut row, &span.content, style);
                used += width;
                continue;
            }
            for word in span.content.split_word_bounds() {
                let width = word.width();
                if used > 0
                    && used + width > self.width
                    && width <= self.width
                    && !word.trim().is_empty()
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
                    if used > 0 && used + width > self.width {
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
        });
    }

    pub fn raw(&mut self, text: &str, style: Style) {
        for line in clean(text).split('\n') {
            self.push(Line::styled(line, style));
        }
    }

    pub fn hit(&self, row: usize, col: usize) -> Range<usize> {
        let Some(row) = self.rows.get(row) else {
            return self.plain.len()..self.plain.len();
        };
        let mut x = 0;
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
        (index, self.plain[row.bytes.start..end].width())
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
            self.viewport[index % height].draw(&row.line, rect, frame.buffer_mut());
            let Some(range) = &selection else { continue };
            let start = range.start.max(row.bytes.start);
            let end = range.end.min(row.bytes.end);
            if start < end && self.plain.is_char_boundary(start) && self.plain.is_char_boundary(end)
            {
                let left = self.plain[row.bytes.start..start].width() as u16;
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

    #[test]
    fn clean_borrows_plain_markdown_and_normalizes_control_characters() {
        let text = "**Body**\n\nHello 👩‍💻";
        assert!(matches!(clean(text), Cow::Borrowed(_)));
        assert_eq!(clean("a\r\nb\rc\t\x1b\u{85}"), "a\nb\nc    ");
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
