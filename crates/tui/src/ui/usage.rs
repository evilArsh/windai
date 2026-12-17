use super::layout::Screen;
use super::text::Document;
use super::theme::{MINT, MUTED, SKY, TEXT, fg};
use crate::backend::{Catalog, View};
use agent::context::Kind;
use ai::Usage;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

fn latest(view: &View, catalog: &Catalog) -> Option<(Usage, Option<u64>)> {
    let root = view.root()?;
    let Kind::Message {
        model,
        adapter: Some(adapter),
        data,
        ..
    } = &root.contexts().latest_reply(root.id())?.data
    else {
        return None;
    };
    let mut usage = data.meta.usage?;
    if !adapter.is_llm() || usage.input_tokens < 0 || usage.output_tokens < 0 {
        return None;
    }
    usage.cached_input_tokens = usage
        .cached_input_tokens
        .filter(|n| (0..=usage.input_tokens).contains(n));
    let window = catalog
        .snapshot
        .models
        .iter()
        .find(|m| Some(&m.id) == model.as_ref() && m.adapter == *adapter)
        .and_then(|m| m.context_window.as_deref())
        .and_then(parse_window);
    Some((usage, window))
}

pub(super) fn draw(frame: &mut Frame, screen: &mut Screen, view: &View, catalog: &Catalog) {
    if screen.main.height < 2 || !screen.menu.is_empty() {
        return;
    }
    let Some((usage, window)) = latest(view, catalog) else {
        return;
    };
    screen.main.height -= 1;
    let row = Rect::new(screen.main.x, screen.main.bottom(), screen.main.width, 1);
    let input = usage.input_tokens as u64;
    let output = usage.output_tokens as u64;
    let total = input + output;
    let label = if window.is_some() {
        format!("本次 {}", short(total))
    } else if let Some(reads) = usage.cached_input_tokens {
        let net = total - reads as u64;
        let label = format!("实际消耗 {net}");
        if label.width() <= usize::from(row.width) {
            label
        } else {
            format!("实际消耗 {}", short(net))
        }
    } else {
        "实际消耗 —".into()
    };
    let label = Span::styled(label, fg(MINT).bold().underlined());
    let width = label.width().min(usize::from(row.width)) as u16;
    screen.usage = Rect::new(row.right() - width, row.y, width, 1);
    frame.render_widget(label, screen.usage);
    let Some(window) = window else { return };
    let fill = total as f64 * 100.0 / window as f64;
    let mut line = Line::from(vec![
        Span::styled(format!("{fill:.0}%/{}", short(window)), fg(SKY)),
        Span::styled(" │ ", fg(MUTED)),
    ]);
    let available = usize::from(row.width - width);
    if line.width() > available {
        return;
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
    doc.raw("主节点 · 最近一次请求", fg(MINT).bold());
    let Some((usage, window)) = latest(view, catalog) else {
        doc.raw("暂无有效计量", fg(MUTED));
        return;
    };
    let input = usage.input_tokens as u64;
    let output = usage.output_tokens as u64;
    let total = input + output;
    let reads = usage.cached_input_tokens.map(|n| n as u64);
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
    if let Some(window) = window {
        doc.raw(
            &format!("上下文剩余约 {} / {window}", window.saturating_sub(total)),
            fg(SKY),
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
