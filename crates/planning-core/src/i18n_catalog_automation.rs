//! Simplified Chinese translations for automation UI copy.

pub static AUTOMATION_TRANSLATIONS: &[(&str, &str)] = &[
    (
        ": instructions must be 1–12,000 bytes.",
        "：指令长度必须为 1–12,000 字节。",
    ),
    (": {message}", "：{message}"),
    (
        "A completed step will continue with the next step of the same period.",
        "已完成的步骤将继续执行同一时段的下一步。",
    ),
    (
        "A concise answer with dates, sources and any evidence gaps.",
        "一份简洁的答案，包含日期、来源以及任何证据缺口。",
    ),
    (
        "A manual run needs a valid request identifier.",
        "手动运行需要有效的请求标识符。",
    ),
    (
        "A new report is being generated from existing evidence. The previous report remains visible and is labelled Regenerating.",
        "正在根据现有证据生成新报告。先前的报告仍会显示，并标记为“重新生成中”。",
    ),
    (
        "A newer planning revision exists. Review that plan instead.",
        "存在更新的规划修订。请改为查看该计划。",
    ),
    (
        "A newer scheduled occurrence replaced this unstarted request.",
        "较新的计划时段已取代此未开始的请求。",
    ),
    (
        "A queued manual run keeps its place; the scheduled occurrence was skipped.",
        "已排队的手动运行保留其位置；该计划时段已跳过。",
    ),
    (
        "A quick task must have exactly one goal and one step.",
        "快速任务必须恰好包含一个目标和一个步骤。",
    ),
    (
        "A quick task needs a step title and instructions.",
        "快速任务需要步骤标题和指令。",
    ),
    (
        "A quick task's only step cannot depend on another step.",
        "快速任务的唯一步骤不能依赖其他步骤。",
    ),
    ("About approved execution settings", "关于已批准的执行设置"),
    ("About run conditions", "关于运行条件"),
    ("About run limits", "关于运行限制"),
    (
        "Add the step instructions (1–12,000 bytes).",
        "添加步骤指令（1–12,000 字节）。",
    ),
    ("Advanced limits", "高级限制"),
    ("Agent", "代理"),
    ("All automations", "所有自动化"),
    ("Allowed delay (minutes)", "允许的延迟（分钟）"),
    (
        "Allowed delay must be a whole number of minutes.",
        "允许的延迟必须为整数分钟。",
    ),
    (
        "Allowed delay must be between 1 second and {} days.",
        "允许的延迟必须在 1 秒到 {} 天之间。",
    ),
    (
        "An automation can carry at most eight research goals.",
        "一个自动化最多可包含八个研究目标。",
    ),
    (
        "An occurrence cannot move from {} to {}.",
        "时段不能从 {} 转换为 {}。",
    ),
    ("Analysis", "分析"),
    ("Analyze", "分析"),
    ("Analyze against the task", "根据任务分析"),
    ("Answer the recurring question", "回答周期性问题"),
    ("Appendix", "附录"),
    (
        "Approval changed during recovery",
        "恢复期间批准状态发生变化",
    ),
    (
        "Approve this instruction and start future periods",
        "批准此指令并开始后续时段",
    ),
    (
        "Approve this plan and start future periods",
        "批准此计划并开始后续时段",
    ),
    ("Approved research plan", "已批准的研究计划"),
    ("Approved version: v{}", "已批准版本：v{}"),
    (
        "Approved version: v{} · current automation: v{}",
        "已批准版本：v{} · 当前自动化：v{}",
    ),
    ("Archived", "已归档"),
    (
        "Archived — this automation no longer runs.",
        "已归档 — 此自动化不再运行。",
    ),
    (
        "Automation archived · history kept",
        "自动化已归档 · 历史记录已保留",
    ),
    (
        "Automation definitions contain a duplicate or zero identifier.",
        "自动化定义包含重复或零标识符。",
    ),
    ("Automation enabled", "自动化已启用"),
    (
        "Automation enabled · newer edits remain unsaved",
        "自动化已启用 · 较新的编辑尚未保存",
    ),
    (
        "Automation name must be 1–160 characters.",
        "自动化名称必须为 1–160 个字符。",
    ),
    (
        "Automation names must be at most 160 characters.",
        "自动化名称最多 160 个字符。",
    ),
    ("Automation not found.", "找不到自动化。"),
    ("Automation occurrence approved", "自动化时段已批准"),
    ("Automation paused", "自动化已暂停"),
    ("Automation period", "自动化时段"),
    (
        "Automation plan generated · review and approve",
        "已生成自动化计划 · 请审核并批准",
    ),
    ("Automation result", "自动化结果"),
    ("Automation results", "自动化结果"),
    ("Automation run not found.", "找不到自动化运行。"),
    (
        "Automation run {} refers to a missing automation.",
        "自动化运行 {} 指向不存在的自动化。",
    ),
    (
        "Automation runs contain a duplicate or empty trigger key.",
        "自动化运行包含重复或空的触发键。",
    ),
    (
        "Automation runs contain a duplicate or zero identifier.",
        "自动化运行包含重复或零标识符。",
    ),
    ("Automation saved locally", "自动化已在本地保存"),
    (
        "Automation slots: {} of {} running · {} queued · {} waiting to retry. {}. Automation and research queues are independent.",
        "自动化名额：{} / {} 正在运行 · {} 个排队 · {} 个等待重试。{}。自动化队列和研究队列相互独立。",
    ),
    ("Automation type", "自动化类型"),
    ("Automations", "自动化"),
    ("Back", "返回"),
    ("Cancel", "取消"),
    ("Cancel period", "取消时段"),
    (
        "Cancel the active period and its scheduled retries; future triggers continue.",
        "取消当前时段及其计划重试；后续触发仍会继续。",
    ),
    (
        "Cancel this period and its scheduled retry",
        "取消此时段及其计划重试",
    ),
    ("Cancelled", "已取消"),
    ("Cancelling", "正在取消"),
    (
        "Captured with the research description as one immutable planning revision. Changing either field requires Replan and a new review.",
        "研究描述会作为一项不可变的规划修订被记录。更改任一字段都需要重新规划并重新审核。",
    ),
    (
        "Catch up: latest missed run, within {}",
        "补跑：仅最新的遗漏运行，且在 {} 内",
    ),
    ("Catch up: skip all missed runs", "补跑：跳过所有遗漏的运行"),
    (
        "Catch-up is set to skip missed periods.",
        "补跑规则设置为跳过遗漏的时段。",
    ),
    ("Checking after restart", "重启后检查中"),
    ("Choose a time zone.", "请选择时区。"),
    (
        "Choose an active research goal.",
        "请选择一个活动研究目标。",
    ),
    (
        "Choose an available model for the {} step in Settings before enabling.",
        "启用前，请在 Settings 中为 {} 步骤选择可用模型。",
    ),
    ("Choose an existing project.", "请选择一个现有项目。"),
    ("Choose at least one weekday.", "请至少选择一个工作日。"),
    ("Clear old detailed logs", "清除旧的详细日志"),
    ("Close", "关闭"),
    ("Close planning attempt", "关闭规划尝试"),
    ("Close result", "关闭结果"),
    ("Close settings", "关闭设置"),
    ("Collect", "收集"),
    ("Collect current evidence", "收集当前证据"),
    (
        "Confirm the direction or refine it before generating goals and tasks.",
        "在生成目标和任务前，请确认或完善方向。",
    ),
    (
        "Confirm the research understanding before applying a goal plan.",
        "在应用目标计划前，请确认研究理解。",
    ),
    (
        "Confirm the research understanding before generating goals. Each period then runs the approved plan inside its own topic under Automations.",
        "在生成目标前，请确认研究理解。随后每个时段都会在 Automations 下的独立主题中运行已批准的计划。",
    ),
    ("Continue", "继续"),
    ("Continue period", "继续时段"),
    (
        "Continue this period's unfinished steps using its original approved version. The schedule and definition are unchanged.",
        "使用其原始批准版本继续执行此时段未完成的步骤。排程和定义保持不变。",
    ),
    (
        "Continue to review and authorize this task",
        "继续审核并授权此任务",
    ),
    (
        "Continue to review the generated plan",
        "继续审核生成的计划",
    ),
    ("Continue to the schedule", "继续前往排程"),
    (
        "Copied as an unapproved draft. History was not copied.",
        "已复制为未批准的草稿。历史记录未复制。",
    ),
    (
        "Could not create the occurrence's research goal.",
        "无法创建此时段的研究目标。",
    ),
    (
        "Create a new version. You must review and enable it again.",
        "创建新版本后，必须重新审核并启用。",
    ),
    ("Current version {}", "当前版本 {}"),
    (
        "Daily at {hour:02}:{minute:02} · {}",
        "Daily {hour:02}:{minute:02} · {}",
    ),
    ("Data window: {}", "数据窗口：{}"),
    (
        "Default: one period (max 24 h)",
        "默认值：一个时段（最长 24 小时）",
    ),
    ("Depends on: {}", "依赖于：{}"),
    (
        "Describe each recurring goal in 1–12,000 bytes.",
        "请用 1–12,000 字节描述每个周期性目标。",
    ),
    (
        "Describe it once; confirm the research understanding, review the goals, then repeat the approved plan.",
        "只需描述一次；确认研究理解、审核目标，然后重复已批准的计划。",
    ),
    (
        "Describe the expected result (1–12,000 bytes).",
        "描述预期结果（1–12,000 字节）。",
    ),
    (
        "Describe the recurring check: the question and its scope.",
        "描述周期性检查：问题及其范围。",
    ),
    (
        "Describe the recurring task in 1–12,000 bytes.",
        "请用 1–12,000 字节描述周期性任务。",
    ),
    ("Describe the research once", "仅描述一次研究"),
    (
        "Describe the research scope and questions first.",
        "请先描述研究范围和问题。",
    ),
    (
        "Describe what the automation should do each period (1–12,000 bytes).",
        "请描述自动化每个时段应执行的操作（1–12,000 字节）。",
    ),
    ("Draft", "草稿"),
    (
        "Draft saved. Nothing will run until you enable it.",
        "草稿已保存。启用之前不会运行任何内容。",
    ),
    (
        "Each period repeats the approved research plan and saves its results in Automations.",
        "每个时段都会重复已批准的研究计划，并将结果保存在 Automations 中。",
    ),
    (
        "Each period repeats this plan unchanged after you enable it. Planning is never repeated unless you choose Replan.",
        "启用后，每个时段都会原样重复此计划。除非选择“重新规划”，否则不会再次规划。",
    ),
    (
        "Each period uses the approved agent and model shown here. Global model changes do not alter this automation. Editing the plan or agent creates a new version that requires approval.",
        "每个时段都使用此处显示的已批准代理和模型。全局模型更改不会影响此自动化。编辑计划或代理会创建需要批准的新版本。",
    ),
    ("Edit", "编辑"),
    ("Edit automation", "编辑自动化"),
    (
        "Enable again from now; paused time is not backfilled.",
        "从现在起重新启用；暂停期间不会补跑。",
    ),
    ("Enable automation", "启用自动化"),
    (
        "Enable this automation before pausing it.",
        "请先启用此自动化，然后才能暂停。",
    ),
    ("Enabled", "已启用"),
    (
        "Enabled again. The next trigger is computed from now; time spent paused is not backfilled.",
        "已重新启用。下一次触发从现在开始计算；暂停期间不会补跑。",
    ),
    (
        "Enabled the saved version; newer edits remain unsaved.",
        "已启用保存的版本；较新的编辑尚未保存。",
    ),
    (
        "Enabled. The first run starts after this moment.",
        "已启用。首次运行将在此时刻之后开始。",
    ),
    (
        "Enabling approves this instruction, agent, model, time zone and limits for repeated execution. Each period runs one step in its own folder under the Automations area, through the same research pipeline and agent as a manual run.",
        "启用即表示批准此指令、代理、模型、时区和限制用于重复执行。每个时段都会在 Automations 区域下的独立文件夹中运行一个步骤，并使用与手动运行相同的研究流程和代理。",
    ),
    (
        "Enabling approves this plan: every goal and step, the agent, models, time zone and limits. Each period creates a new topic under Automations with its own folder, session and browser Space, and never replans.",
        "启用即表示批准此计划：所有目标、步骤、代理、模型、时区和限制。每个时段都会在 Automations 下创建一个新主题，并带有独立文件夹、会话和浏览器 Space，且不会重新规划。",
    ),
    (
        "Enter a valid local time (00:00–23:59).",
        "请输入有效的本地时间（00:00–23:59）。",
    ),
    ("Enter a valid local time.", "请输入有效的本地时间。"),
    (
        "Enter a whole hour from 00 to 23.",
        "请输入 00 到 23 之间的整点。",
    ),
    (
        "Enter a whole minute from 00 to 59.",
        "请输入 00 到 59 之间的整分钟。",
    ),
    (
        "Enter a whole number for the interval.",
        "请输入整数形式的间隔。",
    ),
    ("Every day", "每天"),
    ("Every {minutes} minutes · {}", "每 {minutes} 分钟 · {}"),
    ("Every {} hours · {}", "每 {} 小时 · {}"),
    ("Evidence", "证据"),
    ("Evidence collection", "证据收集"),
    ("Execution", "执行"),
    (
        "Execution time limit must be between 1 minute and 1 hour.",
        "执行时间限制必须在 1 分钟到 1 小时之间。",
    ),
    ("Expected answer", "预期答案"),
    ("Expected answer (optional)", "预期答案（可选）"),
    ("Expected result", "预期结果"),
    ("Expected result (optional)", "预期结果（可选）"),
    ("Failed", "失败"),
    (
        "Failure threshold must be a whole number.",
        "失败阈值必须为整数。",
    ),
    ("Filter results by automation", "按自动化筛选结果"),
    ("Final report", "最终报告"),
    ("Fixed interval", "固定间隔"),
    ("Fri", "周五"),
    (
        "Generate or edit the recurring plan before enabling.",
        "启用前请生成或编辑周期性计划。",
    ),
    (
        "Generated 1 automation step · {}",
        "已生成 1 个自动化步骤 · {}",
    ),
    ("Goal {}/{} · {}", "目标 {}/{} · {}"),
    ("Hide", "隐藏"),
    ("Hide detailed verification notes", "隐藏详细验证说明"),
    ("History · {total}", "历史记录 · {total}"),
    ("Hour (00–23)", "小时（00–23）"),
    ("Hours", "小时"),
    ("Hours between runs", "运行间隔小时数"),
    ("IANA time zone", "IANA 时区"),
    ("Instruction", "指令"),
    ("Interrupted", "已中断"),
    ("Invalid local midnight.", "本地午夜无效。"),
    ("Invalid reference time.", "参考时间无效。"),
    ("Invalid scheduled time.", "计划时间无效。"),
    ("Latest activity", "最近活动"),
    ("Latest run", "最近运行"),
    ("Legacy automation planning history", "旧版自动化规划历史"),
    (
        "Live progress · not a validated answer",
        "实时进度 · 未经验证的答案",
    ),
    ("Load more history", "加载更多历史记录"),
    (
        "Load more · {remaining} remaining",
        "加载更多 · 剩余 {remaining} 条",
    ),
    ("Load more · {} remaining", "加载更多 · 剩余 {} 条"),
    (
        "Loading a saved step result… This period is still in progress; completed steps keep their saved results.",
        "正在加载已保存的步骤结果…此时段仍在进行中；已完成的步骤会保留其保存的结果。",
    ),
    ("Loading saved report", "正在加载已保存的报告"),
    (
        "Loading the saved report body… The period is complete; only its saved result text is being fetched.",
        "正在加载已保存的报告正文…此时段已完成；仅获取其保存的结果文本。",
    ),
    ("Log cleanup completed.", "日志清理已完成。"),
    ("Log cleanup preview", "日志清理预览"),
    ("No old detailed logs to clear.", "没有可清除的旧详细日志。"),
    ("Log retention (days)", "日志保留期限（天）"),
    (
        "Log retention must be a whole number of days.",
        "日志保留期限必须为整数天。",
    ),
    (
        "Log retention must be between 1 and 3,650 days.",
        "日志保留期限必须在 1 到 3,650 天之间。",
    ),
    ("Log retention: {} days", "日志保留：{} 天"),
    ("Log storage", "日志存储"),
    ("Manual", "手动"),
    ("Manual request", "手动请求"),
    ("Manual run", "手动运行"),
    (
        "Manual run queued. It uses the same approval and automation queue; the schedule did not move.",
        "手动运行已排队。它使用相同的批准状态和自动化队列；排程未改变。",
    ),
    ("Mark read", "标为已读"),
    ("Mark unread", "标为未读"),
    ("Minute (00–59)", "分钟（00–59）"),
    ("Minutes", "分钟"),
    ("Minutes between runs", "运行间隔分钟数"),
    ("Missed periods", "遗漏的时段"),
    (
        "Missed periods run only the newest one by default; it is skipped if older than the allowed delay. Runs happen only while the app is open and the computer is awake.",
        "默认情况下，遗漏的时段只运行最新一个；如果它超过允许的延迟，则跳过。只有当应用打开且计算机处于唤醒状态时才会运行。",
    ),
    (
        "Missed periods: catch up on the newest one only, and skip it if it is more than {delay} late.",
        "遗漏的时段：仅补跑最新一个，如果延迟超过 {delay} 则跳过。",
    ),
    (
        "Missed periods: skip all of them.",
        "遗漏的时段：全部跳过。",
    ),
    ("Model", "模型"),
    ("Mon", "周一"),
    ("Name (optional)", "名称（可选）"),
    ("Needs attention", "需要注意"),
    ("New automation", "新建自动化"),
    ("Next run", "下次运行"),
    ("Next runs", "后续运行"),
    ("Next three triggers", "接下来的三次触发"),
    (
        "No automation identifiers remain.",
        "没有可用的自动化标识符。",
    ),
    (
        "No automation run identifiers remain.",
        "没有可用的自动化运行标识符。",
    ),
    (
        "No automation runs yet. Create or enable an automation to collect periods here.",
        "尚无自动化运行。创建或启用一个自动化即可在此收集时段。",
    ),
    ("No automation versions remain.", "没有可用的自动化版本。"),
    ("No automations yet", "尚无自动化"),
    (
        "No calendar trigger could be computed; check the time zone and scheduled time.",
        "无法计算日历触发；请检查时区和计划时间。",
    ),
    (
        "No changes. Resolve the listed problem before it can run.",
        "没有更改。请先解决列出的问题，然后才能运行。",
    ),
    (
        "No final report is available. Review the completed steps below.",
        "没有可用的最终报告。请查看下面已完成的步骤。",
    ),
    ("No final report yet", "暂无最终报告"),
    ("No future trigger", "没有未来的触发"),
    (
        "No periods for this automation yet. Pick another automation or clear the filter.",
        "此自动化还没有时段。请选择另一个自动化或清除筛选。",
    ),
    ("No plan generated yet", "尚未生成计划"),
    (
        "No planner output was saved for this attempt.",
        "此尝试未保存规划器输出。",
    ),
    ("No planning attempts yet.", "尚无规划尝试。"),
    (
        "No report text was saved for this run. Review any completed steps below if you need the details.",
        "此运行未保存报告文本。如需详情，请查看下面已完成的步骤。",
    ),
    ("No report was saved", "未保存报告"),
    (
        "No runnable step remains for this occurrence.",
        "此时段没有可运行的步骤。",
    ),
    (
        "No runs yet. Enabling or Run manually will create the first period.",
        "尚无运行。启用或手动运行将创建第一个时段。",
    ),
    ("Not a calendar schedule.", "不是日历排程。"),
    (
        "Not captured for this historical request",
        "此历史请求未记录",
    ),
    ("Not run yet", "尚未运行"),
    ("Not started", "尚未开始"),
    (
        "Nothing runs until you resume. Resuming schedules the next run from that moment, and time spent paused is not backfilled.",
        "恢复之前不会运行任何内容。恢复会从那一刻起安排下一次运行；暂停期间不会补跑。",
    ),
    ("Objective", "目标"),
    (
        "One informational answer per period, saved in Automations without creating a project, topic or planning chain.",
        "每个时段仅生成一条信息性答案，保存在 Automations 中，不创建项目、主题或规划链。",
    ),
    (
        "One instruction, one short answer each period. No project or planning needed.",
        "一条指令，每个时段一个简短答案。无需项目或规划。",
    ),
    (
        "Only a failed or cancelled period can be retried in place.",
        "只有失败或已取消的时段可以原地重试。",
    ),
    (
        "Only a paused automation can be resumed.",
        "只有已暂停的自动化可以恢复。",
    ),
    (
        "Only an enabled automation can be paused.",
        "只有已启用的自动化可以暂停。",
    ),
    ("Only the latest missed period", "仅最新遗漏的时段"),
    ("Open", "打开"),
    (
        "Open all runs for this automation in Automation results",
        "在自动化结果中查看此自动化的全部运行记录",
    ),
    ("Open this period's result", "打开此时段的结果"),
    ("Open this planning attempt", "打开此规划尝试"),
    (
        "Open this unassigned legacy planning attempt",
        "打开此未分配的旧版规划尝试",
    ),
    ("Open {identifier} · {title}", "打开 {identifier} · {title}"),
    (
        "Optional: what the answer should contain and how you will judge it useful.",
        "可选：答案应包含哪些内容，以及你将如何判断其是否有用。",
    ),
    ("Pause", "暂停"),
    ("Pause after N failures", "连续失败 N 次后暂停"),
    (
        "Pause after consecutive failures must be between 1 and 10.",
        "连续失败阈值必须在 1 到 10 之间。",
    ),
    (
        "Pause after {} consecutive failures",
        "连续失败 {} 次后暂停",
    ),
    (
        "Pause and Run manually unlock once you review and enable this draft.",
        "审核并启用此草稿后，暂停和手动运行才会解锁。",
    ),
    ("Paused", "已暂停"),
    (
        "Paused after {} consecutive failed runs. Resolve the cause, then resume.",
        "已因连续 {} 次运行失败而暂停。请解决原因后恢复。",
    ),
    (
        "Paused. Future triggers stopped and unstarted requests were cancelled. A running period can finish.",
        "已暂停。未来触发已停止，未开始的请求已取消。正在运行的时段可以完成。",
    ),
    (
        "Period cancelled · its scheduled retry was stopped",
        "时段已取消 · 其计划重试已停止",
    ),
    (
        "Period topic: {} (under Automations)",
        "时段主题：{}（位于 Automations 下）",
    ),
    (
        "Period {} · {} · {activity_text} · {}",
        "时段 {} · {} · {activity_text} · {}",
    ),
    ("Plan", "计划"),
    (
        "Plan generated · review the goals and steps before enabling.",
        "已生成计划 · 启用前请审核目标和步骤。",
    ),
    (
        "Plan kept as history · replan the edited request",
        "计划已保留为历史记录 · 请重新规划已编辑的请求",
    ),
    ("Plan ready to review", "计划可供审核"),
    (
        "Plan the research again once. The new plan starts a new version you must approve.",
        "再次规划一次研究。新计划将开启一个你必须批准的新版本。",
    ),
    ("Plan versions", "计划版本"),
    ("Planning attempt {} · {}", "规划尝试 {} · {}"),
    ("Planning needs attention", "规划需要注意"),
    ("Planning request unavailable", "规划请求不可用"),
    ("Planning started…", "已开始规划…"),
    ("Planning the research plan…", "正在规划研究计划…"),
    ("Planning…", "正在规划…"),
    ("Preparing your research…", "正在准备研究…"),
    (
        "Queue one manual period. The schedule does not move.",
        "排队一个手动时段。排程不会改变。",
    ),
    ("Queued", "已排队"),
    ("Queued for automation slot", "等待自动化名额"),
    ("Quick task", "快速任务"),
    (
        "Quick tasks live under Automations and keep one short answer per period. They never create a project or topic.",
        "快速任务位于 Automations 下，每个时段保留一个简短答案。它们不会创建项目或主题。",
    ),
    (
        "Quick tasks need one instruction and a schedule. Research automations plan once, then repeat the approved plan. Everything here lives under Automations, separate from your projects and topics.",
        "快速任务需要一条指令和一个排程。研究自动化只规划一次，然后重复已批准的计划。这里的所有内容都位于 Automations 下，与你的项目和主题分开。",
    ),
    (
        "Read the saved report again. This does not rerun the automation.",
        "再次读取已保存的报告。这不会重新运行自动化。",
    ),
    (
        "Read-only planning history. Saved planner output is not a research report.",
        "只读规划历史。保存的规划器输出不是研究报告。",
    ),
    ("Recovering", "正在恢复"),
    (
        "Recurring information work. Runs happen only while the app is open and the computer is awake; missed periods follow the saved catch-up rule.",
        "周期性信息工作。只有当应用打开且计算机唤醒时才会运行；遗漏的时段遵循已保存的补跑规则。",
    ),
    ("Recurring task", "周期性任务"),
    ("Reference", "参考"),
    ("Reference time: {}", "参考时间：{}"),
    ("Replan", "重新规划"),
    (
        "Replanning starts a new version. Adjust the request, continue, then approve the new plan.",
        "重新规划会创建新版本。调整请求后继续，然后批准新计划。",
    ),
    ("Report", "报告"),
    ("Report could not be loaded", "无法加载报告"),
    ("Requested", "已请求"),
    ("Research", "研究"),
    ("Research automation", "研究自动化"),
    (
        "Research complete · {completed}/{total} steps",
        "研究完成 · 已完成 {completed}/{total} 个步骤",
    ),
    ("Research preparation requested", "已请求研究准备"),
    (
        "Research request submitted. Confirm its understanding before goals are generated.",
        "研究请求已提交。生成目标前请确认其研究理解。",
    ),
    (
        "Research steps · {completed}/{total}",
        "研究步骤 · {completed}/{total}",
    ),
    ("Research understanding ready", "研究理解已就绪"),
    (
        "Restore the archived automation before editing it.",
        "编辑前请先恢复已归档的自动化。",
    ),
    (
        "Restore the archived automation before enabling it.",
        "启用前请先恢复已归档的自动化。",
    ),
    (
        "Restore the archived automation before retrying this period.",
        "重试此时段前请先恢复已归档的自动化。",
    ),
    (
        "Restore the archived automation before running it.",
        "运行前请先恢复已归档的自动化。",
    ),
    ("Resume schedule", "恢复排程"),
    (
        "Resuming this period's unfinished steps.",
        "正在继续执行此时段未完成的步骤。",
    ),
    ("Retained report body", "已保留的报告正文"),
    ("Retried", "已重试"),
    ("Retry period", "重试时段"),
    ("Retry planning", "重试规划"),
    ("Retry planning to generate one.", "请重试规划以生成计划。"),
    (
        "Retry this period in place using approved version v{}. Finished steps keep their results; only unfinished work runs again.",
        "使用批准版本 v{} 原地重试此时段。已完成的步骤会保留结果；仅重新运行未完成的工作。",
    ),
    ("Retrying automatically", "正在自动重试"),
    (
        "Retrying period {} in place · approved version v{} · finished steps keep their results.",
        "正在原地重试时段 {} · 已批准版本 v{} · 已完成的步骤会保留结果。",
    ),
    (
        "Return to the planning step and review or retry the saved request.",
        "返回规划步骤，审核或重试保存的请求。",
    ),
    (
        "Return to the schedule and continue to authorize this task",
        "返回排程并继续授权此任务",
    ),
    (
        "Return to the schedule and continue to review this task.",
        "返回排程并继续审核此任务。",
    ),
    ("Review", "审核"),
    (
        "Review and approve the current version before resuming.",
        "恢复前请审核并批准当前版本。",
    ),
    ("Review and authorization", "审核与授权"),
    ("Review and enable", "审核并启用"),
    (
        "Review and enable this automation version before running it.",
        "运行前请审核并启用此自动化版本。",
    ),
    (
        "Review and enable this version before running it.",
        "运行前请审核并启用此版本。",
    ),
    ("Review generated plan", "审核生成的计划"),
    ("Review or retry", "审核或重试"),
    ("Review plan", "审核计划"),
    ("Review planning", "审核规划"),
    ("Review research understanding", "审核研究理解"),
    (
        "Review the generated plan before enabling",
        "启用前审核生成的计划",
    ),
    (
        "Review the task, schedule, run limits and approved execution snapshot.",
        "审核任务、排程、运行限制和已批准的执行快照。",
    ),
    ("Review understanding", "审核理解"),
    (
        "Revision {revision} · run {run_id} · {status}",
        "修订 {revision} · 运行 {run_id} · {status}",
    ),
    ("Revision {}", "修订 {}"),
    (
        "Revision {} · {} · plan history, not a research report",
        "修订 {} · {} · 规划历史，不是研究报告",
    ),
    ("Run #{run_id} · {}", "运行 #{run_id} · {}"),
    (
        "Run #{} · {} · {} · {} attempt(s)",
        "运行 #{} · {} · {} · {} 次尝试",
    ),
    ("Run limits", "运行限制"),
    ("Run manually", "手动运行"),
    (
        "Run {run_id} · {status} · owner unassigned",
        "运行 {run_id} · {status} · 所有者未分配",
    ),
    ("Running", "正在运行"),
    ("Running…", "正在运行…"),
    ("Sat", "周六"),
    ("Save draft", "保存草稿"),
    ("Save draft & finish", "保存并完成草稿"),
    ("Saved expected result", "已保存的预期结果"),
    ("Saved planner output", "已保存的规划器输出"),
    ("Saved report body missing", "已保存的报告正文缺失"),
    ("Saved report body unavailable", "已保存的报告正文不可用"),
    ("Saved task instructions", "已保存的任务指令"),
    ("Saved version {}", "已保存版本 {}"),
    (
        "Saved. The automation remains paused.",
        "已保存。自动化仍保持暂停。",
    ),
    (
        "Saved. The enabled version remains approved.",
        "已保存。已启用的版本仍保持批准状态。",
    ),
    (
        "Saves a draft and prepares a short research understanding. Confirm it before generating goals and tasks.",
        "保存草稿并准备简短的研究理解。生成目标和任务前请先确认它。",
    ),
    (
        "Saving the period retry · unfinished steps resume after the receipt.",
        "正在保存时段重试 · 收到回执后将继续未完成步骤。",
    ),
    ("Saving the reviewed request…", "正在保存审核后的请求…"),
    (
        "Saving… cleanup completes after the durable receipt.",
        "正在保存…收到持久化回执后完成清理。",
    ),
    (
        "Saving… enabling finishes after the durable receipt.",
        "正在保存…收到持久化回执后完成启用。",
    ),
    (
        "Saving… research preparation starts after the draft is durable.",
        "正在保存…草稿持久化后开始研究准备。",
    ),
    (
        "Saving… retry when the current change is durable.",
        "正在保存…当前更改持久化后重试。",
    ),
    (
        "Saving… the archive applies after the durable receipt.",
        "正在保存…收到持久化回执后应用归档。",
    ),
    (
        "Saving… the copy is created after the durable receipt.",
        "正在保存…收到持久化回执后创建副本。",
    ),
    (
        "Saving… the draft becomes durable after acknowledgement.",
        "正在保存…确认后草稿将持久化。",
    ),
    (
        "Saving… the manual run queues after the durable receipt.",
        "正在保存…收到持久化回执后排队手动运行。",
    ),
    (
        "Saving… the pause applies after the durable receipt.",
        "正在保存…收到持久化回执后应用暂停。",
    ),
    (
        "Saving… the period retry applies after the durable receipt.",
        "正在保存…收到持久化回执后应用时段重试。",
    ),
    (
        "Saving… the schedule resumes after the durable receipt.",
        "正在保存…收到持久化回执后恢复排程。",
    ),
    ("Schedule", "排程"),
    ("Scheduled", "已计划"),
    ("Scheduled run", "计划运行"),
    (
        "Scheduled: {scheduled} · Started: {started} · {}",
        "计划：{scheduled} · 开始：{started} · {}",
    ),
    ("Selected weekdays", "选定的工作日"),
    ("Session state unknown", "会话状态未知"),
    ("Session: {}", "会话：{}"),
    ("Settings", "设置"),
    ("Show", "显示"),
    ("Show detailed verification notes", "显示详细验证说明"),
    (
        "Showing latest {shown_count}",
        "仅显示最近 {shown_count} 条",
    ),
    ("Skip all missed periods", "跳过所有遗漏的时段"),
    ("Skipped", "已跳过"),
    ("Sources · {}", "来源 · {}"),
    ("Started", "已开始"),
    ("Step", "步骤"),
    ("Step instructions", "步骤指令"),
    (
        "Step {step} of 3 · Creating or saving never starts research.",
        "第 {step} 步，共 3 步 · 创建或保存不会启动研究。",
    ),
    (
        "Steps are already running or queued.",
        "步骤已经在运行或排队。",
    ),
    (
        "Stop future triggers and cancel unstarted requests. A running period can finish.",
        "停止未来触发并取消未开始的请求。正在运行的时段可以完成。",
    ),
    (
        "Stop requested · cancellation is not confirmed durable.",
        "已请求停止 · 取消尚未确认持久化。",
    ),
    (
        "Stop requested · cancellation not saved · Retry save: {message}",
        "已请求停止 · 取消未保存 · 重试保存：{message}",
    ),
    (
        "Stop requested · cancellation not saved · see the footer",
        "已请求停止 · 取消未保存 · 请查看页脚",
    ),
    (
        "Stop requested · period ended, cancellation not saved.",
        "已请求停止 · 时段已结束，取消未保存。",
    ),
    (
        "Stop requested · stop intent not recorded · Retry save: {message}",
        "已请求停止 · 未记录停止意图 · 重试保存：{message}",
    ),
    ("Stop requested · {error}", "已请求停止 · {error}"),
    ("Stop this run", "停止此运行"),
    ("Stopped before execution started.", "在开始执行前已停止。"),
    ("Stopped by the user.", "已由用户停止。"),
    (
        "Stopped externally · cancellation not saved · Retry save: {message}",
        "已从外部停止 · 取消未保存 · 重试保存：{message}",
    ),
    (
        "Stopped externally · stop intent not recorded · Retry save: {message}",
        "已从外部停止 · 未记录停止意图 · 重试保存：{message}",
    ),
    (
        "Stopped. The cancellation is saved and this period will not restart.",
        "已停止。取消已保存，此时段不会重新启动。",
    ),
    ("Stopping…", "正在停止…"),
    (
        "Stored directly under Automations (no topic).",
        "直接存储在 Automations 下（无主题）。",
    ),
    ("Succeeded", "成功"),
    ("Sun", "周日"),
    (
        "The allowed delay must be a positive duration.",
        "允许的延迟必须为正时长。",
    ),
    ("The anchor is out of range.", "锚点超出范围。"),
    (
        "The automation approval is stale. Review and enable it again.",
        "自动化的批准已过期。请重新审核并启用。",
    ),
    (
        "The automation changed before this occurrence was committed.",
        "在提交此时段之前自动化已更改。",
    ),
    (
        "The automation changed while its schedule was being evaluated.",
        "在评估排程时自动化已更改。",
    ),
    (
        "The automation for this period is no longer available.",
        "此时段对应的自动化已不可用。",
    ),
    (
        "The automation has no approved plan.",
        "自动化没有已批准的计划。",
    ),
    (
        "The automation has no approved snapshot.",
        "自动化没有已批准的快照。",
    ),
    (
        "The automation is no longer enabled.",
        "自动化不再处于启用状态。",
    ),
    (
        "The automation plan was revised; this request used an older version.",
        "自动化计划已修订；此请求使用了较旧版本。",
    ),
    (
        "The automation was archived before this request started.",
        "此请求开始前自动化已归档。",
    ),
    (
        "The automation was edited; this request was approved under an older version.",
        "自动化已编辑；此请求是在较旧版本下批准的。",
    ),
    (
        "The automation was paused before this request started.",
        "此请求开始前自动化已暂停。",
    ),
    (
        "The automation workspace is not ready yet. Try again.",
        "自动化工作区尚未就绪。请重试。",
    ),
    (
        "The automation's approval changed while an occurrence was interrupted. Review it before continuing.",
        "时段中断期间，自动化的批准状态发生变化。请继续前先查看。",
    ),
    (
        "The automation's project is not available.",
        "自动化的项目不可用。",
    ),
    (
        "The automation's project is unavailable.",
        "自动化的项目不可用。",
    ),
    (
        "The automation's project is unavailable. Choose another project first.",
        "自动化的项目不可用。请先选择另一个项目。",
    ),
    (
        "The automation's project was removed or is unavailable. Choose another project.",
        "自动化的项目已被移除或不可用。请选择另一个项目。",
    ),
    ("The calendar date is out of range.", "日历日期超出范围。"),
    (
        "The durable draft did not identify an automation for planning.",
        "持久化草稿未指定用于规划的自动化。",
    ),
    (
        "The execution deadline is out of range.",
        "执行截止时间超出范围。",
    ),
    (
        "The expected result is too long; use at most 12,000 bytes.",
        "预期结果过长；最多使用 12,000 字节。",
    ),
    (
        "The explicit retry will start a fresh attempt; the previous session is not resumed.",
        "显式重试将开启全新尝试；不会恢复先前的会话。",
    ),
    (
        "The interval is too large to schedule.",
        "间隔过大，无法排程。",
    ),
    (
        "The interval is too long for the first version (maximum 10 years).",
        "间隔对于第一个版本来说过长（最长 10 年）。",
    ),
    (
        "The interval must be at least {MIN_INTERVAL_MINUTES} minute.",
        "间隔必须至少为 {MIN_INTERVAL_MINUTES} 分钟。",
    ),
    (
        "The last step's background session is still shutting down. Retry becomes available when it finishes; it cannot extend the period.",
        "最后一步的后台会话仍在关闭。完成后即可重试；它无法延长此时段。",
    ),
    (
        "The local date has no resolvable start in this time zone.",
        "本地日期在此时区没有可解析的开始时间。",
    ),
    (
        "The newest trigger was more than {} minutes old when it became runnable.",
        "最新触发变为可运行时已超过 {} 分钟。",
    ),
    ("The next trigger is out of range.", "下一次触发超出范围。"),
    (
        "The objective is too long; use at most 12,000 bytes.",
        "目标过长；最多使用 12,000 字节。",
    ),
    (
        "The occurrence has no research goal.",
        "此时段没有研究目标。",
    ),
    (
        "The occurrence's execution time limit has been reached.",
        "此时段已达到执行时间限制。",
    ),
    ("The period has no final report.", "此时段没有最终报告。"),
    (
        "The plan could not start. Retry after resolving the pending change.",
        "计划无法启动。解决待处理更改后重试。",
    ),
    (
        "The plan revision is no longer current.",
        "计划修订不再是当前版本。",
    ),
    (
        "The plan that finished belongs to earlier planning text. The saved draft is unchanged; continue to replan against the current objective and expected result.",
        "完成的计划属于较早的规划文本。保存的草稿未更改；请继续针对当前目标和预期结果重新规划。",
    ),
    (
        "The plan was generated for a different automation.",
        "计划是针对另一个自动化生成的。",
    ),
    (
        "The plan's project no longer matches this automation.",
        "计划的项目不再匹配此自动化。",
    ),
    (
        "The planner finished this request. Review the goals and steps before enabling the draft; nothing runs until you approve it.",
        "规划器已完成此请求。启用草稿前请审核目标和步骤；未批准前不会运行任何内容。",
    ),
    (
        "The planner starts after this exact draft version is durable. No second click is needed.",
        "此草稿版本持久化后才会启动规划器。无需再次点击。",
    ),
    (
        "The planning inputs changed after this plan was generated.",
        "生成此计划后，规划输入已更改。",
    ),
    (
        "The planning request no longer exists.",
        "规划请求已不存在。",
    ),
    (
        "The previous attempt did not finish. The retry will start automatically; no action is needed.",
        "上一次尝试未完成。重试将自动开始；无需操作。",
    ),
    (
        "The previous attempt stopped. It will resume with the same approved period and inputs.",
        "上一次尝试已停止。它将使用相同的已批准时段和输入恢复。",
    ),
    (
        "The previous session's state cannot be confirmed. Check the result before continuing; no work was replayed.",
        "无法确认前一会话的状态。继续前请检查结果；没有重放任何工作。",
    ),
    (
        "The previous session's state cannot be confirmed; no work was replayed.",
        "无法确认前一会话的状态；没有重放任何工作。",
    ),
    ("The quick task has no step.", "快速任务没有步骤。"),
    (
        "The range spans {span} local days; exact calendar counting is limited to {MAX_EXACT_CALENDAR_DAYS} days. Narrow the range.",
        "范围跨越 {span} 个本地日；精确日历计数仅限于 {MAX_EXACT_CALENDAR_DAYS} 天。请缩小范围。",
    ),
    ("The reference date is out of range.", "参考日期超出范围。"),
    (
        "The request is being prepared. Goals and tasks are generated only after you confirm the research understanding. Nothing is enabled automatically.",
        "正在准备请求。只有你确认研究理解后才会生成目标和任务。不会自动启用任何内容。",
    ),
    (
        "The research request or expected result changed after planning. Use Replan to generate and review a new plan before enabling.",
        "规划后研究请求或预期结果已更改。请使用“重新规划”生成并审核新计划后再启用。",
    ),
    (
        "The run finished and its report is saved, but the app could not read it. Try loading it again.",
        "运行已完成且报告已保存，但应用无法读取它。请尝试重新加载。",
    ),
    (
        "The saved draft did not return an automation id.",
        "保存的草稿未返回自动化 ID。",
    ),
    ("The schedule anchor is out of range.", "排程锚点超出范围。"),
    ("The schedule is out of range.", "排程超出范围。"),
    (
        "The step instructions are too long; use at most 12,000 bytes.",
        "步骤指令过长；最多使用 12,000 字节。",
    ),
    ("The trigger count is too large.", "触发次数过多。"),
    ("There is no active run to stop.", "没有可停止的活动运行。"),
    (
        "These saved planning attempts belong to an automation project, but their original automation could not be verified. They stay in automation history and are never assigned by guesswork.",
        "这些已保存的规划尝试属于某个自动化项目，但无法验证其原始自动化。它们保留在自动化历史中，也不会通过猜测进行分配。",
    ),
    (
        "This automation already has an unstarted request. Wait for it to start or stop it first.",
        "此自动化已有一个未开始的请求。请等待其开始或先停止它。",
    ),
    (
        "This draft has a planning request that did not produce a reviewed plan. Review it and retry against the same request; the saved draft stays editable.",
        "此草稿的规划请求未生成经过审核的计划。请针对同一请求审核并重试；保存的草稿仍可编辑。",
    ),
    (
        "This goal already has an execution step.",
        "此目标已有执行步骤。",
    ),
    (
        "This occurrence is not ready to execute.",
        "此时段尚不可执行。",
    ),
    (
        "This period already ended · no restart will be attempted",
        "时段已结束 · 不会尝试重新启动",
    ),
    (
        "This period already ended; no restart will be attempted.",
        "时段已结束；不会尝试重新启动。",
    ),
    (
        "This period already has an active run; nothing new was queued.",
        "此时段已有活动运行；未排队新运行。",
    ),
    (
        "This period has no complete approved snapshot and cannot be retried.",
        "此时段没有完整的已批准快照，无法重试。",
    ),
    (
        "This period has no retained research steps to retry.",
        "此时段没有可重试的保留研究步骤。",
    ),
    (
        "This period is no longer active.",
        "此时段不再处于活动状态。",
    ),
    (
        "This period no longer belongs to this automation.",
        "此时段不再属于此自动化。",
    ),
    (
        "This period's approved snapshot is not valid: {error}",
        "此时段的已批准快照无效：{error}",
    ),
    (
        "This period's research ownership is incomplete.",
        "此时段的研究所有权不完整。",
    ),
    (
        "This period's research steps are no longer available.",
        "此时段的研究步骤已不可用。",
    ),
    (
        "This planning attempt is no longer available.",
        "此规划尝试已不可用。",
    ),
    (
        "This result used version {}. The current automation is version {}. Retrying keeps the original plan. To use the current settings, close this result and choose Run manually.",
        "此结果使用版本 {}。当前自动化为版本 {}。重试会保留原始计划。要使用当前设置，请关闭此结果并选择手动运行。",
    ),
    (
        "This task appears to ask for {}. Automation creation accepts information-collection and local-report work only; remove that action to continue. This is input validation, not a read-only sandbox.",
        "此任务似乎要求 {}。自动化创建仅接受信息收集和本地报告工作；请移除该操作后继续。这是输入验证，不是只读沙箱。",
    ),
    (
        "This trigger already has an occurrence.",
        "此触发已有对应时段。",
    ),
    (
        "This version is not approved, or its plan, schedule, models or materials changed. Review and enable it again.",
        "此版本未获批准，或其计划、排程、模型或资料已更改。请重新审核并启用。",
    ),
    ("Thu", "周四"),
    ("Time limit (minutes)", "时间限制（分钟）"),
    (
        "Time limit must be a whole number of minutes.",
        "时间限制必须为整数分钟。",
    ),
    ("Timeout: {}", "超时：{}"),
    (
        "Times use the schedule and time zone above.",
        "时间采用上方排程和时区。",
    ),
    ("Try again", "重试"),
    ("Tue", "周二"),
    ("Understand research", "理解研究"),
    ("Understanding ready to review", "研究理解可供审核"),
    ("Understanding research…", "正在理解研究…"),
    ("Understanding your research…", "正在理解你的研究…"),
    ("Unresolved · {reason}", "未解析 · {reason}"),
    ("Version {}", "版本 {}"),
    ("View all", "查看全部"),
    (
        "Wait for the pending save or planning receipt before enabling this automation.",
        "启用此自动化前，请等待挂起的保存或规划回执。",
    ),
    (
        "Wait for the pending save or planning receipt before pausing this automation.",
        "暂停此自动化前，请等待挂起的保存或规划回执。",
    ),
    (
        "Wait for the pending save or planning receipt before resuming this automation.",
        "恢复此自动化前，请等待挂起的保存或规划回执。",
    ),
    (
        "Waiting for an automation slot. {} of {} slots are in use; this starts automatically. {}.",
        "正在等待自动化名额。{} / {} 个名额正在使用；此操作会自动开始。{}。",
    ),
    ("Waiting to retry", "等待重试"),
    ("Wed", "周三"),
    (
        "Weekdays must be 0 (Monday) through 6 (Sunday).",
        "工作日必须为 0（周一）到 6（周日）。",
    ),
    (
        "Weekdays must be unique and sorted.",
        "工作日必须唯一且已排序。",
    ),
    ("What it does", "作用"),
    (
        "What should be checked each period?",
        "每个时段应检查什么？",
    ),
    ("Write the recurring report", "撰写周期性报告"),
    (
        "You can leave this page. Review the short understanding when it is ready; goals and tasks are generated only after confirmation.",
        "你可以离开此页面。研究理解就绪后请查看；只有在确认后才会生成目标和任务。",
    ),
    (
        "You can leave this page; planning continues in the background. When it finishes, review the generated goals and steps before enabling this draft.",
        "你可以离开此页面；规划会在后台继续。完成后，请在启用此草稿前查看生成的目标和步骤。",
    ),
    ("e.g. Shenzhen fuel price", "例如：深圳油价"),
    ("not assigned", "未分配"),
    (
        "{days} at {hour:02}:{minute:02} · {}",
        "{days} {hour:02}:{minute:02} · {}",
    ),
    ("{hours} h", "{hours} 小时"),
    ("{hours} h {minutes} min", "{hours} 小时 {minutes} 分钟"),
    ("{minutes} min", "{minutes} 分钟"),
    (
        "{occurrences} completed period(s), {:.1} KB of detailed logs. Reports, sources, materials and recovery records are kept.",
        "已完成 {occurrences} 个时段，详细日志 {:.1} KB。报告、来源、资料和恢复记录会保留。",
    ),
    (
        "{trigger_name} · {} earlier periods were summarized",
        "{trigger_name} · 已汇总 {} 个较早的时段",
    ),
    ("{unread} unread", "{unread} 条未读"),
    ("{} (copy)", "{}（副本）"),
    ("{} · No final report yet", "{} · 暂无最终报告"),
    ("{} · published {}", "{} · 发布于 {}"),
    (
        "{} · {}. Results and recovery records remain.",
        "{} · {}。结果和恢复记录会保留。",
    ),
    ("Completion notification", "完成通知"),
    ("Completion notification disabled", "完成通知已关闭"),
    ("Completion notification enabled", "完成通知已开启"),
    (
        "Global completion notifications are off in Settings > Publishing; no message is sent until they are enabled.",
        "Settings > Publishing 中的全局完成通知已关闭；开启前不会发送消息。",
    ),
    ("Notify when this automation finishes", "此自动化完成时通知"),
    (
        "Off by default. Enable only for automations whose results should be pushed to the configured channel.",
        "默认关闭。仅为需要将结果推送到指定渠道的自动化开启。",
    ),
    (
        "Saving… completion notification preference.",
        "正在保存…完成通知偏好。",
    ),
    (
        "Sends a short completion summary to the configured channel. Global completion notifications must also be enabled in Settings > Publishing.",
        "向指定渠道发送简短的完成摘要。还需在 Settings > Publishing 中开启全局完成通知。",
    ),
    (
        "The preference applies to future completed periods.",
        "此偏好适用于之后完成的时段。",
    ),
    ("GitHub sync", "GitHub 同步"),
    ("GitHub sync enabled", "GitHub 同步已开启"),
    ("GitHub sync disabled", "GitHub 同步已关闭"),
    ("Sync final report to GitHub", "将最终报告同步到 GitHub"),
    (
        "Saving… GitHub sync preference.",
        "正在保存…GitHub 同步偏好。",
    ),
    (
        "Publishes this automation's final report to the configured repository. Automatic publishing and a repository must also be enabled in Settings > Publishing.",
        "将此自动化的最终报告发布到配置的仓库。还需在 Settings > Publishing 中开启自动发布并配置仓库。",
    ),
    (
        "Automatic publishing or the repository is not configured in Settings > Publishing; no report will be synced until both are set.",
        "Settings > Publishing 中未开启自动发布或未配置仓库；两者都设置好后才会同步报告。",
    ),
    (
        "Research automations only. Off by default; the shared repository is configured in Settings > Publishing.",
        "仅适用于研究型自动化。默认关闭；共享仓库在 Settings > Publishing 中配置。",
    ),
    (
        "Enabling approves this instruction and its limits. Each period runs one step in its own folder under Automations.",
        "启用即批准此指令及其限制。每个时段在自动化下使用独立文件夹运行一个步骤。",
    ),
    (
        "Enabling approves this plan, its models and its limits. Each period reuses it in its own folder under Automations.",
        "启用即批准此计划及其模型与限制。每个时段在自动化下使用独立文件夹复用该计划。",
    ),
    (
        "Missed periods: newest only, within the allowed delay. Runs require the app open and the computer awake.",
        "遗漏时段仅运行最新的一个，且须在允许延迟内。运行需要应用开启且电脑唤醒。",
    ),
    ("Authorized external actions", "已授权的外部操作"),
    ("Allow authorized external actions", "允许已授权的外部操作"),
    (
        "Allows the agent to perform external modifications explicitly authorized in this automation's instructions instead of running read-only.",
        "允许智能体执行此自动化指令中明确授权的外部修改，而非仅以只读方式运行。",
    ),
    (
        "Enabled: the agent may perform external modifications explicitly authorized in the task instructions.",
        "已开启：智能体可执行任务指令中明确授权的外部修改。",
    ),
    (
        "Off by default (read-only): the agent will not modify external systems even if instructions mention changes.",
        "默认关闭（只读）：即使指令提及修改，智能体也不会修改外部系统。",
    ),
    (
        "Off by default (read-only). Enable only when this automation is authorized to modify external systems as instructed.",
        "默认关闭（只读）。仅在授权此自动化按指令修改外部系统时开启。",
    ),
    (
        "Saving… external-action preference.",
        "正在保存…外部操作偏好。",
    ),
    (
        "Authorized external actions enabled",
        "已授权的外部操作已开启",
    ),
    (
        "Authorized external actions disabled",
        "已授权的外部操作已关闭",
    ),
    (
        "The preference applies to future runs of this automation.",
        "此偏好适用于此自动化之后的运行。",
    ),
    ("External actions", "外部操作"),
    (
        "Off by default (read-only). When enabled, ordinary tasks may perform external modifications explicitly authorized in your task instructions; unauthorized trading, payments, or messaging remain forbidden.",
        "默认关闭（只读）。开启后，常规任务可执行你在任务指令中明确授权的外部修改；未经授权的交易、支付或发消息仍被禁止。",
    ),
    ("Dismiss", "关闭"),
];
