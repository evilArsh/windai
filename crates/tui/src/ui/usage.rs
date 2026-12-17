use super::layout::Screen;
use super::text::Document;
use super::theme::{MINT, MUTED, SKY, TEXT, fg};
use crate::backend::{Catalog, View};
use agent::context::{Context, Kind};
use agent::tree::Node;
use ai::Usage;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

#[derive(Clone, Copy)]
pub(super) struct Totals {
    input: u64,
    output: u64,
    reads: Option<u64>,
}

fn reported(entry: &Context) -> Option<Usage> {
    let Kind::Message {
        model: Some(_),
        adapter: Some(adapter),
        data,
        ..
    } = &entry.data
    else {
        return None;
    };
    let usage = data.meta.usage?;
    (adapter.is_llm()
        && data.role.is_assistant()
        && usage.input_tokens >= 0
        && usage.output_tokens >= 0)
        .then_some(usage)
}

impl Totals {
    pub(super) fn of(node: &Node) -> Option<Self> {
        // Forked histories include entries already counted on the parent.
        node.contexts()
            .entries()
            .iter()
            .filter(|entry| entry.node == node.id())
            .filter_map(reported)
            .map(|usage| Self {
                input: usage.input_tokens as u64,
                output: usage.output_tokens as u64,
                reads: usage
                    .cached_input_tokens
                    .filter(|n| (0..=usage.input_tokens).contains(n))
                    .map(|n| n as u64),
            })
            .reduce(Self::combine)
    }

    fn combine(self, other: Self) -> Self {
        Self {
            input: self.input + other.input,
            output: self.output + other.output,
            reads: self.reads.zip(other.reads).map(|(a, b)| a + b),
        }
    }
}

// Context occupancy is a snapshot. Previous requests already contributed to its input.
fn context_window(view: &View, catalog: &Catalog) -> Option<(u64, u64)> {
    let entry = view.root()?.latest_model_reply()?;
    let usage = reported(entry)?;
    let Kind::Message { model, adapter, .. } = &entry.data else {
        return None;
    };
    let limit = catalog
        .snapshot
        .models
        .iter()
        .find(|m| Some(&m.id) == model.as_ref() && Some(m.adapter) == *adapter)
        .and_then(|m| m.context_window.as_deref())
        .and_then(parse_window)?;
    Some((
        usage.input_tokens as u64 + usage.output_tokens as u64,
        limit,
    ))
}

pub(super) fn draw(
    frame: &mut Frame,
    screen: &mut Screen,
    totals: Totals,
    view: &View,
    catalog: &Catalog,
) {
    if screen.main.height < 2 || !screen.menu.is_empty() {
        return;
    }
    screen.main.height -= 1;
    let row = Rect::new(screen.main.x, screen.main.bottom(), screen.main.width, 1);
    let Totals {
        input,
        output,
        reads,
    } = totals;
    let total = input + output;
    let window = context_window(view, catalog);
    let label = Span::styled(short(total), fg(MINT).bold().underlined());
    let width = label.width().min(usize::from(row.width)) as u16;
    screen.usage = Rect::new(row.right() - width, row.y, width, 1);
    frame.render_widget(label, screen.usage);
    let mut line = Line::default();
    if let Some((used, limit)) = window {
        let fill = used as f64 * 100.0 / limit as f64;
        line.push_span(Span::styled(
            format!("{fill:.0}%/{}", short(limit)),
            fg(SKY),
        ));
        line.push_span(Span::styled(" │ ", fg(MUTED)));
    } else if let Some(reads) = reads {
        line.push_span(Span::styled(format!("实际消耗 {}", total - reads), fg(SKY)));
        line.push_span(Span::styled(" │ ", fg(MUTED)));
    }
    let available = usize::from(row.width - width);
    if line.width() > available {
        line = Line::default();
    }
    let arrows = Span::styled(
        format!("↑{} ↓{} │ ", short(input), short(output)),
        fg(MUTED),
    );
    if arrows.width() + line.width() <= available {
        line.spans.insert(0, arrows);
    }
    frame.render_widget(
        line.right_aligned(),
        Rect {
            width: row.width - width,
            ..row
        },
    );
}

pub(super) fn details(doc: &mut Document, view: &View, catalog: &Catalog) {
    doc.raw("主节点", fg(MINT).bold());
    let Some(Totals {
        input,
        output,
        reads,
    }) = view.root().and_then(Totals::of)
    else {
        doc.raw("暂无有效计量", fg(MUTED));
        return;
    };
    let total = input + output;
    let count = |n: Option<u64>| n.map_or_else(|| "—".into(), |v| v.to_string());
    let rate = reads.filter(|_| input > 0).map_or_else(
        || "—".into(),
        |n| format!("{:.1}%", n as f64 * 100.0 / input as f64),
    );
    for (label, value) in [
        ("总量", total.to_string()),
        ("输入", input.to_string()),
        ("缓存命中率", rate),
        ("未缓存输入", count(reads.map(|n| input - n))),
        ("缓存读取", count(reads)),
        ("输出", output.to_string()),
        ("实际消耗", count(reads.map(|n| total - n))),
    ] {
        doc.push(Line::from(vec![
            Span::styled(format!("{label}  "), fg(MUTED)),
            Span::styled(value, fg(TEXT)),
        ]));
    }
    if let Some((used, window)) = context_window(view, catalog) {
        doc.raw(
            &format!("上下文剩余约 {} / {window}", window.saturating_sub(used)),
            fg(SKY),
        );
    }
    if let Some(children) = view
        .nodes
        .iter()
        .filter(|n| n.parent().is_some())
        .filter_map(Totals::of)
        .reduce(Totals::combine)
    {
        doc.raw(
            &format!("子模型合计  ↑{} ↓{}", children.input, children.output),
            fg(MUTED),
        );
    }
}

fn parse_window(raw: &str) -> Option<u64> {
    let text = raw.trim();
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    let scale = match unit.trim().to_ascii_lowercase().as_str() {
        "" => 1,
        "k" | "kb" => 1_000,
        "m" | "mb" => 1_000_000,
        _ => return None,
    };
    number
        .parse::<u64>()
        .ok()?
        .checked_mul(scale)
        .filter(|n| *n > 0)
}

fn short(n: u64) -> String {
    let (scale, suffix) = match n {
        0..1_000 => return n.to_string(),
        1_000..1_000_000 => (1_000, 'k'),
        1_000_000..1_000_000_000 => (1_000_000, 'm'),
        _ => (1_000_000_000, 'b'),
    };
    let scaled = format!("{:.1}", n as f64 / scale as f64);
    format!("{}{suffix}", scaled.trim_end_matches(".0"))
}

#[cfg(test)]
mod tests {
    use super::parse_window;

    #[test]
    fn windows_use_decimal_units_and_reject_invalid_or_overflowing_sizes() {
        for (text, expected) in [
            ("1m", 1_000_000),
            (" 128Kb ", 128_000),
            ("128K", 128_000),
            ("64000", 64_000),
        ] {
            assert_eq!(parse_window(text), Some(expected));
        }
        for text in [
            "",
            "0",
            "0k",
            "-1",
            "2GB",
            "1.5m",
            "100KbB",
            "18446744073709551615K",
        ] {
            assert_eq!(parse_window(text), None);
        }
    }
}
