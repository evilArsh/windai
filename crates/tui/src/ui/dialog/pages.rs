use crate::backend::Catalog;
use crate::ui::command::Command;
use crate::ui::text::Document;
use crate::ui::theme::{MINT, MUTED, RED, SKY, TEXT, fg};
use module::ResourceInfo;
use ratatui::text::{Line, Span};

pub const TABS: [&str; 5] = ["详情", "模型", "提示词", "技能", "MCP"];

pub fn diagnostics(doc: &mut Document, catalog: &Catalog) {
    if catalog.snapshot.diagnostics.is_empty() {
        doc.raw("未发现 Mod 扫描错误", fg(MINT));
    }
    for issue in &catalog.snapshot.diagnostics {
        doc.raw(&issue.path, fg(SKY).bold());
        doc.raw(&issue.reason, fg(RED));
        doc.raw(
            if issue.retained_previous {
                "继续使用上次加载成功的版本"
            } else {
                "本次未加载此 Mod"
            },
            fg(MUTED),
        );
        doc.push("");
    }
}

pub fn module(doc: &mut Document, name: &str, catalog: &Catalog, tab: usize) {
    let snapshot = &catalog.snapshot;
    let Some(module) = catalog.module(name) else {
        doc.raw("此 Mod 已不可用", fg(RED));
        return;
    };
    let models = snapshot.models.iter().filter(|m| m.id.source == name);
    match tab {
        0 => {
            doc.raw(
                &format!("◇ {name}   v{}", module.info.version),
                fg(MINT).bold(),
            );
            doc.push("");
            doc.raw(
                module.info.description.as_deref().unwrap_or("暂无描述"),
                fg(TEXT),
            );
            doc.push("");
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
        doc.raw("暂无此类资源", fg(MUTED));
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
    for (key, hint) in [
        ("Enter", "发送消息或执行选中的指令"),
        (
            "/",
            "查看指令，↑↓ 选择，Tab 补全，输入 // 可发送以 / 开头的消息",
        ),
        ("草稿", "在草稿开头输入 / 执行指令，执行后保留原文"),
        ("Esc", "主界面立即中止当前会话的任务，弹窗内清除选区或返回"),
        ("Ctrl+C", "有选区时复制，2 秒内连按两次停止所有会话并退出"),
        ("退出期间", "再次按 Ctrl+C 强制退出，未写入的内容可能丢失"),
    ] {
        instruction(doc, key, hint);
    }
    doc.push("");
    doc.raw("主界面指令", fg(MINT).bold());
    for command in Command::MAIN {
        let (hint, shortcut) = command.description(false);
        doc.push(Line::from(vec![
            Span::styled(format!("{:<12}", command.name()), fg(SKY)),
            Span::styled(hint, fg(TEXT)),
            Span::styled(format!("  {shortcut}"), fg(MUTED)),
        ]));
    }
    doc.push("");
    doc.raw("面板与弹窗", fg(MINT).bold());
    for (key, hint) in [
        (
            "正文",
            "高亮底色表示用户输入，点击工具结果所在行可展开或收起",
        ),
        (
            "Mod 管理",
            "F2 打开管理，N 新建 Mod，E 编辑所选 Mod 或模型规则",
        ),
        (
            "编辑与预演",
            "Tab 切换文件或预演样例，Ctrl+N 新增文件，Ctrl+S 校验并预览",
        ),
        (
            "思考过程",
            "点击标题展开或收起，F5 切换当前可见的最后一个标题",
        ),
        (
            "↑↓ / Enter",
            "选择并打开实例、Mod 或工具结果，实例弹窗显示完整结果",
        ),
        ("/", "在弹窗内查看当前可用指令，切换会话时输入文字可筛选"),
        (
            "/next /previous",
            "在 Mod 弹窗内切换页签，也可使用 Tab 或左右方向键",
        ),
        (
            "/open",
            "在列表内执行所选操作，管理 Mod 和模型时也可按空格切换勾选",
        ),
        (
            "/approvals",
            "查看所有会话的待审批调用，左右选择，Enter 确认，Esc 稍后处理",
        ),
        ("/cancel", "在实例弹窗内中止该实例，也可按 Ctrl+X"),
        ("/close", "关闭弹窗"),
        ("Ctrl+Home / Ctrl+End", "编辑草稿时滚动正文至开头或末尾"),
        ("Shift + 方向键", "选择草稿中的文字"),
        ("拖动 / 双击 / 三击", "选择字符、词或整行，拖至边缘可滚动"),
        ("End", "恢复跟随最新消息或日志"),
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
