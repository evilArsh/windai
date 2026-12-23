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
use unicode_width::UnicodeWidthStr;

pub(super) const NET_ICON: &str = "⚡";
pub(super) const TOTAL_ICON: &str = "⛁";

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
        // Forked histories include entries already counted on the parent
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

    fn net_tokens(self) -> Option<String> {
        let net = self.input + self.output - self.reads?;
        Some(match net {
            0..1_000 => net.to_string(),
            1_000..1_000_000 => scaled(net, 1_000, 'K'),
            _ => scaled(net, 1_000_000, 'M'),
        })
    }
}

// Context occupancy is a snapshot that includes previous requests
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
    totals: Option<Totals>,
    view: &View,
    catalog: &Catalog,
    expanded: bool,
) {
    let input = screen.input_box;
    let row = Rect::new(input.x + 2, input.y - 1, input.width - 3, 1);
    let level = catalog.configured_reason();
    let label = level.as_ref().map_or("unknown", super::Reason::label);
    let total = totals
        .map(|t| short(t.input + t.output))
        .unwrap_or_default();
    let suffix = total.len() + usize::from(!total.is_empty());
    let full = if expanded {
        "[▾ Models]"
    } else {
        "[▴ Models]"
    };
    let button = if usize::from(row.width) >= full.width() + 1 + label.len() + suffix {
        full
    } else if expanded {
        "[▾]"
    } else {
        "[▴]"
    };
    let mut line = Line::from(Span::styled(button, fg(SKY).bold()));
    screen.models = Rect::new(row.x, row.y, line.width() as u16, 1);
    line.push_span(Span::styled(
        format!(" {label}"),
        fg(level.map_or(super::theme::GOLD, super::Reason::color)).bold(),
    ));
    if let Some(totals) = totals {
        let room = usize::from(row.width).saturating_sub(line.width() + suffix);
        let arrows = format!(" ↑{} ↓{} │", short(totals.input), short(totals.output));
        if arrows.width() <= room {
            let remaining = room - arrows.width();
            line.push_span(Span::styled(arrows, fg(MUTED)));
            let detail = if let Some((used, limit)) = context_window(view, catalog) {
                let fill = used as f64 * 100.0 / limit as f64;
                Some(format!(" {fill:.0}%/{}", short(limit)))
            } else {
                totals.net_tokens().map(|net| format!(" {NET_ICON} {net}"))
            };
            if let Some(detail) = detail
                && detail.width() + 2 <= remaining
            {
                line.push_span(Span::styled(detail, fg(SKY)));
                line.push_span(Span::styled(" │", fg(MUTED)));
            }
        }
        line.push_span(" ");
        let start = line.width();
        if start + TOTAL_ICON.width() + 1 + total.len() <= usize::from(row.width) {
            line.push_span(Span::styled(TOTAL_ICON, fg(MINT).bold()));
            line.push_span(" ");
        }
        line.push_span(Span::styled(total, fg(MINT).bold().underlined()));
        screen.usage = Rect::new(
            row.x + start as u16,
            row.y,
            (line.width() - start) as u16,
            1,
        )
        .intersection(row);
    }
    frame.render_widget(line, row);
}

pub(super) fn details(doc: &mut Document, view: &View, catalog: &Catalog) {
    doc.raw("Root", fg(MINT).bold());
    let Some(totals) = view.root().and_then(Totals::of) else {
        doc.raw("No usage data", fg(MUTED));
        return;
    };
    let Totals {
        input,
        output,
        reads,
    } = totals;
    let total = input + output;
    let count = |n: Option<u64>| n.map_or_else(|| "—".into(), |v| v.to_string());
    let rate = reads.filter(|_| input > 0).map_or_else(
        || "—".into(),
        |n| format!("{:.1}%", n as f64 * 100.0 / input as f64),
    );
    for (label, value) in [
        ("Total", total.to_string()),
        ("Input", input.to_string()),
        ("Cache hit rate", rate),
        ("Uncached input", count(reads.map(|n| input - n))),
        ("Cached input", count(reads)),
        ("Output", output.to_string()),
        (NET_ICON, totals.net_tokens().unwrap_or_else(|| "—".into())),
    ] {
        doc.push(Line::from(vec![
            Span::styled(format!("{label}  "), fg(MUTED)),
            Span::styled(value, fg(TEXT)),
        ]));
    }
    if let Some((used, window)) = context_window(view, catalog) {
        doc.raw(
            &format!("Context left ~{} / {window}", window.saturating_sub(used)),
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
            &format!("Child models  ↑{} ↓{}", children.input, children.output),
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
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => scaled(n, 1_000, 'k'),
        1_000_000..1_000_000_000 => scaled(n, 1_000_000, 'm'),
        _ => scaled(n, 1_000_000_000, 'b'),
    }
}

fn scaled(n: u64, scale: u64, suffix: char) -> String {
    let scaled = format!("{:.1}", n as f64 / scale as f64);
    format!("{}{suffix}", scaled.trim_end_matches(".0"))
}

#[cfg(test)]
mod tests {
    use super::{Totals, parse_window};

    #[test]
    fn net_tokens_use_decimal_k_and_m_after_subtracting_cache_reads() {
        for (net, expected) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1K"),
            (10_500, "10.5K"),
            (1_000_000, "1M"),
            (2_370_000, "2.4M"),
            (1_000_000_000, "1000M"),
        ] {
            let totals = Totals {
                input: 500,
                output: net,
                reads: Some(500),
            };
            assert_eq!(totals.net_tokens().as_deref(), Some(expected));
        }
    }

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
