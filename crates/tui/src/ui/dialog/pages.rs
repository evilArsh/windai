use crate::backend::Catalog;
use crate::ui::REASONS;
use crate::ui::command::Command;
use crate::ui::text::Document;
use crate::ui::theme::{MINT, MUTED, REASON_COLORS, RED, SKY, TEXT, fg};
use module::ResourceInfo;
use ratatui::text::{Line, Span};

pub const TABS: [&str; 5] = ["详情", "模型", "提示词", "技能", "MCP"];

pub fn diagnostics(doc: &mut Document, catalog: &Catalog) {
    if catalog.snapshot.diagnostics.is_empty() {
        doc.raw("无扫描错误", fg(MINT));
    }
    for issue in &catalog.snapshot.diagnostics {
        doc.raw(&issue.path, fg(SKY).bold());
        doc.raw(&issue.reason, fg(RED));
        doc.raw(
            if issue.retained_previous {
                "沿用上一版本"
            } else {
                "未加载"
            },
            fg(MUTED),
        );
        doc.push("");
    }
}

pub fn module(doc: &mut Document, name: &str, catalog: &Catalog, tab: usize) {
    let snapshot = &catalog.snapshot;
    let Some(module) = catalog.module(name) else {
        doc.raw("Mod 不可用", fg(RED));
        return;
    };
    let models = snapshot.models.iter().filter(|m| m.id.source == name);
    match tab {
        0 => {
            doc.raw(&format!("v{}", module.info.version), fg(MINT).bold());
            if let Some(description) = &module.info.description {
                doc.raw(description, fg(TEXT));
                doc.push("");
            }
            let enabled = if module.info.default_enabled {
                "是"
            } else {
                "否"
            };
            doc.raw(&format!("新话题默认启用    {enabled}"), fg(MUTED));
            for (title, count) in TABS[1..].iter().zip([
                models.count(),
                module.prompts.len(),
                module.skills.len(),
                module.mcp.len(),
            ]) {
                doc.push(Line::from(vec![
                    Span::styled(format!("{count:>3}  "), fg(SKY).bold()),
                    Span::styled(*title, fg(TEXT)),
                ]));
            }
        }
        2 => {
            for prompt in &module.prompts {
                doc.raw(&format!("▤ {prompt}"), fg(TEXT));
            }
        }
        3 => resources(doc, &module.skills),
        _ => resources(doc, &module.mcp),
    }
    if doc.len() == 0 {
        doc.raw("暂无资源", fg(MUTED));
    }
}

fn resources(doc: &mut Document, items: &[&ResourceInfo]) {
    for item in items {
        doc.raw(&item.name, fg(SKY).bold());
        if let Some(desc) = &item.description {
            doc.raw(desc, fg(TEXT));
        }
        doc.push("");
    }
}

pub fn help(doc: &mut Document) {
    doc.raw("输入与退出", fg(MINT).bold());
    instruction(doc, "Enter", "发送消息或执行选中的指令");
    instruction(doc, "Shift+Tab", "循环切换思考级别，下个模型请求生效");
    let mut levels = Line::from(Span::styled("思考级别  ", fg(SKY)));
    for (level, color) in REASONS.into_iter().zip(REASON_COLORS) {
        if level != REASONS[0] {
            levels.push_span(Span::styled(" → ", fg(MUTED)));
        }
        levels.push_span(Span::styled(level, fg(color)));
    }
    doc.push(levels);
    instruction(doc, "输入框边框", "颜色越暖，推理可能消耗的 token 越多");
    for (key, hint) in [
        ("Shift+Enter / Alt+Enter / Ctrl+J", "换行"),
        ("Ctrl+A / Ctrl+E", "移动到当前行的开头或末尾"),
        ("Ctrl+B / Ctrl+F", "向左或向右移动一个字符"),
        ("Alt+B / Alt+F", "向前或向后移动一个词"),
        ("Ctrl+P / Ctrl+N", "在草稿中上移或下移一行"),
        ("Ctrl+H / Ctrl+W", "删除前一个字符或词"),
        ("Ctrl+K / Ctrl+U", "删除至行尾或清空草稿"),
        (
            "/",
            "查看指令，↑↓ 选择，Tab 补全，输入 // 可发送以 / 开头的消息",
        ),
        ("草稿", "在草稿开头输入 / 执行指令，执行后保留原文"),
        ("Shift + 方向键", "选择草稿中的文字"),
        (
            "Ctrl+C",
            "先清空输入。输入为空时可复制选区，2 秒内连按两次退出",
        ),
        ("退出期间", "再次按 Ctrl+C 强制退出，未写入的内容可能丢失"),
    ] {
        instruction(doc, key, hint);
    }
    doc.push("");
    for (title, commands, popup) in [
        ("主界面指令", Command::MAIN, false),
        ("弹窗指令", &[Command::Cancel, Command::Close], true),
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
    doc.raw("面板与弹窗", fg(MINT).bold());
    for (key, hint) in [
        ("正文", "点击 📄 展开或收起工具输出，点击用量查看明细"),
        (
            "thinking",
            "点击标题展开或收起，F5 切换当前可见的最后一个标题",
        ),
        ("实例树", "○ 空闲  ▶ 运行  ◷ 等待  ◆ 审批  ✔ 完成  ✘ 中止"),
        ("F9", "侧栏打开时，展开或收起默认折叠的工具实例"),
        (
            "Alt+↑ / Alt+↓",
            "选择侧栏实例，输入框为空时按 Enter 查看详情",
        ),
        ("单击", "查看侧栏实例或 Mod 的详情"),
        ("↑ / ↓", "选择列表项或滚动内容"),
        (
            "模型列表",
            "单击输入框上方的模型列表，单击模型或按 Enter、空格切换勾选",
        ),
        ("会话列表", "输入标题或标识筛选"),
        ("按钮", "用 ← →、Tab 或鼠标选择，Enter 确认"),
        ("F6", "查看待审批调用，Esc 稍后处理"),
        ("Esc", "清除选区或返回"),
        ("Ctrl+Home / Ctrl+End", "编辑草稿时滚动正文至开头或末尾"),
        ("PgUp / PgDn", "正文或弹窗翻页"),
        (
            "拖动 / 双击 / 三击",
            "选择字符、词或整行，松开鼠标时自动复制",
        ),
        ("End", "恢复跟随最新消息或日志"),
    ] {
        instruction(doc, key, hint);
    }
    doc.push("");
    doc.raw("模型配置与 Mod 管理", fg(MINT).bold());
    for (key, hint) in [
        ("首次配置", "↑ ↓ 或 Tab 切换字段，← → 选择提供商和适配器"),
        ("Enter", "进入下一项，在 API Key 栏预览配置"),
        (
            "Tab / Shift+Tab",
            "切换页签、文件或预演样例，页签也可用 ← → 切换",
        ),
        ("空格", "启停 Mod 或勾选模型"),
        ("N / E", "新建 Mod 或编辑所选 Mod、模型规则"),
        ("D / R", "查看扫描诊断，在诊断页重新扫描"),
        ("F1", "编辑时查看 Mod 格式或规则语法"),
        ("Ctrl+N", "新增文件，输入相对路径后按 Enter"),
        ("Ctrl+S", "校验并预览，规则填 null 可清除规则"),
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
