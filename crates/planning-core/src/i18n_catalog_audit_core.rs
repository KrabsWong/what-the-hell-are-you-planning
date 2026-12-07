//! Simplified Chinese translations for core audit gaps.
pub static CORE_AUDIT_TRANSLATIONS: &[(&str, &str)] = &[
    ("{} · {}", "{} · {}"),
    ("{} · {} · {}", "{} · {} · {}"),
    ("{} · {} ({})", "{} · {}（{}）"),
    ("{} #{}", "{} #{}"),
    ("{} · {} (#{})", "{} · {}（#{}）"),
    ("{}\n{}", "{}\n{}"),
    ("{title}\n{reason}", "{title}\n{reason}"),
    (" · {}", " · {}"),
    (" · {s}", " · {s}"),
    ("{}  {}/{}", "{}  {}/{}"),
    ("#{number}", "#{number}"),
    ("• {s}", "• {s}"),
    ("{date} · {}", "{date} · {}"),
    (
        "This task will start when a worker and its working folder/browser are available.",
        "当工作线程及其工作文件夹/浏览器可用时，此任务将开始。",
    ),
    (
        " · Archived topic. Existing goals and results remain available.",
        " · 已归档主题。现有目标和结果仍可查看。",
    ),
    (
        "Project \"{}\" (id {}) must be inside {}.",
        "项目“{}”（ID {}）必须位于 {} 内。",
    ),
    (
        "This folder already contains workspace.sqlite3. It looks like an app data folder; choose its parent folder instead, otherwise data will be nested one level deeper at workspace/workspace.",
        "此文件夹已包含 workspace.sqlite3。它看起来是应用数据文件夹；请选择其父文件夹，否则数据会在 workspace/workspace 中再嵌套一层。",
    ),
    ("Type a search term first.", "请先输入搜索词。"),
    ("No matching result is selected.", "未选择匹配结果。"),
    ("That result", "该结果"),
    ("{query} no longer exists.", "{query} 已不存在。"),
    (
        "Research titles, automation definitions and periods.",
        "研究标题、自动化定义和时段。",
    ),
    ("Close search", "关闭搜索"),
    (
        "Search across Research and Automations",
        "跨研究和自动化搜索",
    ),
    ("No matches", "无匹配项"),
    (
        "Type a title, automation name, period number or status.",
        "输入标题、自动化名称、时段编号或状态。",
    ),
    (
        "Nothing in {} matches that query. Try fewer words or choose All.",
        "{} 中没有与该查询匹配的内容。请减少关键词或选择“全部”。",
    ),
    (
        "Preview unavailable: {error}\n\n{}",
        "预览不可用：{error}\n\n{}",
    ),
];
