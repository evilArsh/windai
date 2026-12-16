use super::layout::Screen;
use super::text::Document;
use super::theme::{GOLD, MINT, MUTED, SKY, TEXT, fg};
use crate::backend::{Catalog, View};
use agent::tree::TokenUsage;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

#[derive(Default, PartialEq)]
pub(super) struct UsageSummary {
    root: TokenUsage,
    children: TokenUsage,
    latest: Option<(u64, u64)>,
    window: Option<u64>,
}

impl UsageSummary {
    pub(super) fn new(view: &View, catalog: &Catalog) -> Self {
        let mut nodes = view.nodes.iter();
        let children = TokenUsage::collect(nodes.clone().filter(|node| node.parent().is_some()));
        let Some(root) = nodes.find(|node| node.parent().is_none()) else {
            return Self {
                children,
                ..Self::default()
            };
        };
        let window = root
            .model()
            .and_then(|id| {
                catalog
                    .snapshot
                    .models
                    .iter()
                    .find(|m| &m.id == id && m.is_llm)
            })
            .and_then(|m| m.context_window.as_deref())
            .and_then(parse_window);
        let latest = root.model_replies().last().and_then(|entry| {
            if entry
                .model_run()
                .is_some_and(|run| !run.is_llm || Some(&run.id) != root.model())
            {
                return None;
            }
            let usage = entry.message_data()?.meta.usage?;
            Some((
                usage.input_tokens.try_into().ok()?,
                usage.output_tokens.try_into().ok()?,
            ))
        });
        Self {
            root: root.usage(),
            children,
            latest,
            window,
        }
    }

    pub(super) fn draw(&self, frame: &mut Frame, screen: &mut Screen) {
        if self.root.measured_calls == 0 || screen.main.height < 2 || !screen.menu.is_empty() {
            return;
        }
        screen.main.height -= 1;
        let row = Rect::new(screen.main.x, screen.main.bottom(), screen.main.width, 1);
        let total = if self.window.is_some() {
            let prefix = if self.root.measured_calls != self.root.model_calls {
                "≥"
            } else {
                ""
            };
            format!("Σ {prefix}{}", short(self.root.total_tokens))
        } else {
            match self.root.net_tokens {
                Some(net) => {
                    let label = format!("实际消耗 {net}");
                    if label.width() <= usize::from(row.width) {
                        label
                    } else {
                        format!("实际消耗 {}", short(net))
                    }
                }
                None => "实际消耗 —".into(),
            }
        };
        let total = Span::styled(total, fg(MINT).bold().underlined());
        let width = total.width().min(usize::from(row.width)) as u16;
        screen.usage = Rect::new(row.right() - width, row.y, width, 1);
        frame.render_widget(total, screen.usage);
        let Some(window) = self.window else { return };
        let (arrows, fill) = match self.latest {
            Some((input, output)) => (
                format!("↑{} ↓{}", short(input), short(output)),
                format!("{:.0}%", (input + output) as f64 * 100.0 / window as f64),
            ),
            None => ("↑— ↓—".into(), "—".into()),
        };
        let mut line = Line::from(vec![
            Span::styled(format!("{fill}/{}", short(window)), fg(SKY)),
            Span::styled(" │ ", fg(MUTED)),
        ]);
        let available = usize::from(row.width - width);
        if line.width() > available {
            return;
        }
        let arrows = Span::styled(format!("{arrows} │ "), fg(MUTED));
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

    pub(super) fn details(&self, doc: &mut Document) {
        let root = &self.root;
        doc.raw("主节点", fg(MINT).bold());
        if root.measured_calls > 0 {
            let count = |n: Option<u64>| n.map_or_else(|| "—".into(), |v| v.to_string());
            let rate = root
                .cache_hit_rate
                .map_or_else(|| "—".into(), |r| format!("{:.1}%", r * 100.0));
            for (label, value) in [
                ("总量", root.total_tokens.to_string()),
                ("缓存命中率", rate),
                ("未缓存输入", count(root.uncached_input_tokens)),
                ("缓存读取", count(root.cached_input_tokens)),
                ("输出", root.output_tokens.to_string()),
                ("实际消耗", count(root.net_tokens)),
            ] {
                doc.push(Line::from(vec![
                    Span::styled(format!("{label}  "), fg(MUTED)),
                    Span::styled(value, fg(TEXT)),
                ]));
            }
            if let (Some((input, output)), Some(window)) = (self.latest, self.window) {
                doc.raw(
                    &format!(
                        "上下文剩余约 {} / {window}",
                        window.saturating_sub(input + output)
                    ),
                    fg(SKY),
                );
            }
            if root.measured_calls != root.model_calls {
                doc.raw("部分请求缺少有效计量，仅汇总已知用量", fg(GOLD));
            } else if root.cached_input_tokens.is_none() {
                doc.raw("缺少有效缓存读取量，无法计算实际消耗", fg(GOLD));
            }
        } else {
            doc.raw("暂无有效计量", fg(MUTED));
        }
        doc.push("");
        doc.raw("子模型合计", fg(MINT).bold());
        let children = &self.children;
        if children.measured_calls > 0 {
            doc.raw(
                &format!(
                    "输入 {}    输出 {}",
                    children.input_tokens, children.output_tokens
                ),
                fg(TEXT),
            );
        } else {
            doc.raw("暂无有效计量", fg(MUTED));
        }
        if children.measured_calls != children.model_calls {
            doc.raw("部分请求缺少有效计量，仅汇总已知用量", fg(GOLD));
        }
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
