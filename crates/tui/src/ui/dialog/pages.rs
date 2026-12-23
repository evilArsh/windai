use crate::backend::Catalog;
use crate::ui::REASONS;
use crate::ui::command::Command;
use crate::ui::text::Document;
use crate::ui::theme::{MINT, MUTED, REASON_COLORS, RED, SKY, TEXT, fg};
use crate::ui::usage::{NET_ICON, TOTAL_ICON};
use ratatui::text::{Line, Span};

pub const TABS: [&str; 3] = ["Info", "Models", "Resources"];

pub fn diagnostics(doc: &mut Document, catalog: &Catalog) {
    if catalog.snapshot.diagnostics.is_empty() {
        doc.raw("No scan errors", fg(MINT));
    }
    for issue in &catalog.snapshot.diagnostics {
        doc.raw(&issue.path.to_string_lossy(), fg(SKY).bold());
        doc.raw(&issue.reason, fg(RED));
        doc.raw("Not loaded", fg(MUTED));
        doc.push("");
    }
}

pub fn module(doc: &mut Document, name: &str, catalog: &Catalog, tab: usize) {
    let snapshot = &catalog.snapshot;
    let Some(module) = catalog.module(name) else {
        doc.raw("Mod unavailable", fg(RED));
        return;
    };
    let models = snapshot.models.iter().filter(|m| m.id.source == name);
    match tab {
        0 => {
            let manifest = module.package.manifest();
            doc.raw(&format!("v{}", manifest.version), fg(MINT).bold());
            if let Some(description) = &manifest.description {
                doc.raw(description, fg(TEXT));
                doc.push("");
            }
            let enabled = if manifest.default_enabled {
                "Yes"
            } else {
                "No"
            };
            doc.raw(&format!("Enabled for new topics  {enabled}"), fg(MUTED));
            for (title, count) in TABS[1..]
                .iter()
                .zip([models.count(), module.resources.len()])
            {
                doc.push(Line::from(vec![
                    Span::styled(format!("{count:>3}  "), fg(SKY).bold()),
                    Span::styled(*title, fg(TEXT)),
                ]));
            }
        }
        2 => resources(doc, &module.resources),
        _ => unreachable!("invalid module tab"),
    }
    if doc.len() == 0 {
        doc.raw("No resources", fg(MUTED));
    }
}

fn resources(doc: &mut Document, items: &[&module::ResourceDescriptor]) {
    for item in items {
        doc.raw(
            &format!("{}  {}", item.key.resource_type, item.name),
            fg(SKY).bold(),
        );
        if let Some(desc) = &item.description {
            doc.raw(desc, fg(TEXT));
        }
        doc.push("");
    }
}

pub fn help(doc: &mut Document) {
    let help = Command::Help.name();
    let example = format!("Send a command as text, e.g. /{help} sends {help}");
    let legend = crate::ui::sidebar::legend();
    doc.raw("Basics", fg(MINT).bold());
    for (key, hint) in [
        ("Enter", "Send a message or run a command"),
        ("Shift+Enter / Alt+Enter / Ctrl+J", "New line"),
        ("/", "Open commands. Use ↑ ↓ to choose and Tab to complete"),
        ("Paths", "Send paths such as /tmp/example directly"),
        ("//", example.as_str()),
        ("?", "Open help at an empty prompt"),
        ("Shift+Tab", "Save reasoning effort for this topic"),
    ] {
        instruction(doc, key, hint);
    }
    let mut levels = Line::from(Span::styled("Effort  ", fg(SKY)));
    for (level, color) in REASONS.iter().zip(REASON_COLORS) {
        if *level != REASONS[0] {
            levels.push_span(Span::styled(" → ", fg(MUTED)));
        }
        levels.push_span(Span::styled(level.label(), fg(color)));
    }
    doc.push(levels);
    instruction(doc, "Border", "Warmer colors mean higher effort");
    instruction(
        doc,
        NET_ICON,
        "Tokens used = input + output − cache reads (K = 1,000, M = 1,000,000)",
    );
    instruction(
        doc,
        TOTAL_ICON,
        &format!(
            "Total tokens = input + output. Click for {}",
            Command::Usage.name()
        ),
    );
    instruction(
        doc,
        "Ctrl+C",
        "Clear input or copy the selection if input is empty",
    );
    instruction(
        doc,
        "Quit",
        "With empty input, press Ctrl+C twice within 2 seconds",
    );
    instruction(
        doc,
        "While exiting",
        "Ctrl+C to force quit. Unsaved work may be lost",
    );
    doc.push("");
    for (title, commands, popup) in [
        ("Commands", Command::MAIN, false),
        ("Panel commands", &[Command::Cancel, Command::Close], true),
    ] {
        doc.raw(title, fg(MINT).bold());
        for command in commands {
            let (hint, shortcut) = command.description(popup);
            doc.push(Line::from(vec![
                Span::styled(format!("{:<12}", command.name()), fg(SKY)),
                Span::styled(hint, fg(TEXT)),
                Span::styled(format!("  {shortcut}"), fg(MUTED)),
            ]));
        }
        doc.push("");
    }
    doc.raw("Editing", fg(MINT).bold());
    for (key, hint) in [
        ("/ at the start", "Run a command and keep the draft"),
        ("Shift+Arrow", "Select text"),
        ("Ctrl+A / Ctrl+E", "Go to line start or end"),
        ("Ctrl+B / Ctrl+F", "Move one character left or right"),
        ("Alt+B / Alt+F", "Move one word left or right"),
        ("Ctrl+P / Ctrl+N", "Move up or down one line"),
        ("Ctrl+H / Ctrl+W", "Delete the previous character or word"),
        ("Ctrl+K / Ctrl+U", "Delete to line end or clear the draft"),
    ] {
        instruction(doc, key, hint);
    }
    doc.push("");
    doc.raw("Panels", fg(MINT).bold());
    for (key, hint) in [
        (
            "F5",
            "Toggle the last visible thinking block or click its title",
        ),
        (
            "Approval",
            "Deny by default. Select Allow once and press Enter to approve. Esc resets to Deny",
        ),
        ("F9", "Toggle tools in the sidebar"),
        ("Tree", legend.as_str()),
        (
            "Alt+↑ / Alt+↓",
            "Select an instance. Enter opens it with an empty prompt",
        ),
        ("Click", "Inspect an instance, a Mod or token usage"),
        ("Click tool", "Expand or collapse arguments and output"),
        (
            "Models",
            "Click a model or press Enter or Space to toggle it",
        ),
        ("Sessions", "Filter by title or ID"),
        (
            "Buttons",
            "Select with ← →, Tab or click. Press Enter to confirm",
        ),
        ("Esc", "Clear selection or go back"),
        ("↑ / ↓", "Select or scroll"),
        ("PgUp / PgDn", "Scroll one page"),
        ("Ctrl+Home / Ctrl+End", "Go to the first or last message"),
        ("End", "Follow new messages or logs"),
        (
            "Drag / Double-click / Triple-click",
            "Copy text, a word or a line",
        ),
    ] {
        instruction(doc, key, hint);
    }
    doc.push("");
    doc.raw("Model setup and Mods", fg(MINT).bold());
    for (key, hint) in [
        (
            Command::Login.name().as_ref(),
            "Add a model to quickstart. Repeat to add more",
        ),
        ("Fields", "Use ↑ ↓ or Tab for fields and ← → for choices"),
        (
            "Provider / Adapter",
            "Click to focus, then click again to cycle",
        ),
        ("Model", "Enter a model ID that supports the selected API"),
        ("Enter", "Next field or preview after the API key"),
        ("Tab / Shift+Tab", "Switch tabs, files or samples"),
        ("← / →", "Switch tabs"),
        ("Space", "Toggle a Mod or model"),
        ("N / E", "New Mod / Edit Mod or model rule"),
        ("D / R", "Open diagnostics / Rescan Mods there"),
        ("F1", "Show Mod format or rule syntax in the editor"),
        ("Ctrl+N", "Add a file. Enter a relative path"),
        ("Ctrl+S", "Validate and preview. Use null to clear a rule"),
    ] {
        instruction(doc, key, hint);
    }
}

fn instruction(doc: &mut Document, key: &str, hint: &str) {
    doc.push(Line::from(vec![
        Span::styled(format!("{key}  "), fg(SKY)),
        Span::styled(hint, fg(TEXT)),
    ]));
}
