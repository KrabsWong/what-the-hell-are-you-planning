//! Simplified Chinese translations for automation audit gaps.
pub static AUTOMATION_AUDIT_TRANSLATIONS: &[(&str, &str)] = &[
    (
        "{activity_text} · {status} · {definition_name}",
        "{activity_text} · {status} · {definition_name}",
    ),
    (
        "{activity} · {status} · {name}",
        "{activity} · {status} · {name}",
    ),
    ("[Output truncated for display]", "[输出已截断]"),
    ("none", "无"),
    ("{} · {}", "{} · {}"),
    ("{kind} {time}", "{kind} {time}"),
    ("{owner} · {kind}", "{owner} · {kind}"),
    ("{owner} · {step}", "{owner} · {step}"),
    ("{kind} · {identifier}", "{kind} · {identifier}"),
    ("{kind} · {timezone}", "{kind} · {timezone}"),
    (
        "{missed}\nEach run stops after {limit}, and {failures} failures in a row pause the automation.",
        "{missed}\n每次运行会在 {limit} 后停止，连续 {failures} 次失败会暂停此自动化。",
    ),
    ("{} s", "{} 秒"),
    (
        "Scheduled for: {scheduled}\nActual start: {started}\nTime zone: {}\nReference time: {}\nData window: {}\n{}\n{}",
        "计划时间：{scheduled}\n实际开始：{started}\n时区：{}\n参考时间：{}\n数据窗口：{}\n{}\n{}",
    ),
    (
        "{} goal(s) · runs unchanged each period; no replanning\n{}",
        "{} 个目标 · 每个时段运行不变；不会重新规划\n{}",
    ),
    ("{} {when}", "{} {when}"),
    (
        "Goal title \"{goal_title}\": {}",
        "目标标题“{goal_title}”：{}",
    ),
    ("Goal \"{goal_title}\": {}", "目标“{goal_title}”：{}"),
    (
        "Step title \"{step_title}\": {}",
        "步骤标题“{step_title}”：{}",
    ),
    (
        "Step \"{step_title}\": instructions must be 1–12,000 bytes.",
        "步骤“{step_title}”：指令长度必须为 1–12,000 字节。",
    ),
    (
        "Step \"{step_title}\": {message}",
        "步骤“{step_title}”：{message}",
    ),
    (
        "{}\n\nConfirmed research understanding\n{}",
        "{}\n\n已确认的研究理解：\n{}",
    ),
    (
        "[log] Detailed log cleared by the automation retention setting. The report, sources and session identity were kept.",
        "[日志] 详细日志已按自动化保留设置清除。报告、来源和会话身份已保留。",
    ),
    (
        "{}\n\n{}\n\nExpected result:\n{}",
        "{}\n\n{}\n\n预期结果：\n{}",
    ),
    (
        "The requested time range is not derived by the scheduler; verify it against the reference time in the collection step.",
        "请求的时间范围并非由调度器推导；请对照收集步骤中的参考时间进行核实。",
    ),
    ("{}: {}", "{}：{}"),
    ("{field}: {message}", "{field}：{message}"),
    ("sending email", "发送邮件"),
    ("sending messages", "发送消息"),
    ("placing orders or trading", "下单或交易"),
    ("publishing or deploying", "发布或部署"),
    ("pushing to Git", "推送到 Git"),
    ("deleting files", "删除文件"),
    ("running scripts or shell commands", "运行脚本或 Shell 命令"),
    (
        "Use an IANA time zone such as Asia/Shanghai, not a fixed offset.",
        "请使用 IANA 时区（例如 Asia/Shanghai），不要使用固定 UTC 偏移。",
    ),
    (
        "The previous session is still running. Stop it before retrying this period.",
        "上一个会话仍在运行。请先停止它，再重试此时段。",
    ),
    (
        "Checking the previous session before retrying this period.",
        "正在重试前检查上一个会话。",
    ),
    (
        "The previous session could not be confirmed. Review its result, then retry the period explicitly.",
        "无法确认上一个会话。请查看其结果，然后显式重试此时段。",
    ),
    (
        "This step belongs to an automation period that is not active. Use Run manually on the automation or open its history to retry the period.",
        "此步骤属于一个未激活的自动化时段。请在自动化上选择“手动运行”，或打开其历史记录重试该时段。",
    ),
    (
        "This automation period is no longer available.",
        "此自动化时段不再可用。",
    ),
    (
        "This step is not next in its automation period. {detail} The next eligible step is {}.",
        "此步骤不是其自动化时段中的下一步。{detail} 下一个符合条件的步骤是 {}。",
    ),
    ("{error} {detail}", "{error} {detail}"),
    (
        "This automation period is not active. Use Run manually on the automation or open its history to retry the period.",
        "此自动化时段未激活。请在自动化上选择“手动运行”，或打开其历史记录重试该时段。",
    ),
    (
        "Resolve the stop journal before resuming this period.",
        "请先处理停止日志，再恢复此时段。",
    ),
    (
        "A stop request is still recorded for this period.",
        "此时段仍记录了停止请求。",
    ),
    ("Local storage is unavailable.", "本地存储不可用。"),
    (
        "This period is not queued, running or waiting to retry.",
        "此时段未处于排队、运行或等待重试状态。",
    ),
    (
        "This period passed its start delay and was not queued.",
        "此时段已超过开始延迟，未进入队列。",
    ),
    (
        "This period passed its deadline and was not queued.",
        "此时段已超过截止时间，未进入队列。",
    ),
    (
        "The request was still queued after its allowed delay.",
        "请求在允许的延迟后仍处于排队状态。",
    ),
    (
        "[automation] Cancelled because the occurrence time limit was reached.",
        "[自动化] 因达到此时段的时间限制而取消。",
    ),
    (
        "The automation's total time limit was reached.",
        "已达到此自动化的总时间限制。",
    ),
    (
        "Automation stopped at its time limit.",
        "自动化因达到时间限制而停止。",
    ),
    (
        "[automation] Report regeneration exceeded its own time limit; the previous successful report is preserved.",
        "[自动化] 恢复的报告重新生成超过了自身时间限制；先前的成功报告已保留。",
    ),
    ("Automation complete", "自动化已完成"),
    (
        "Automation recovered · future triggers resumed",
        "自动化已恢复 · 后续触发已恢复",
    ),
    (
        "Automation run completed · result is unread",
        "自动化运行已完成 · 结果未读",
    ),
    (
        "The final report did not pass validation.",
        "最终报告未通过验证。",
    ),
    (
        "The final report did not pass validation. Review the run.",
        "最终报告未通过验证。请查看该运行。",
    ),
    (
        "Waiting for the approved step retry; the period, inputs and time window are unchanged.",
        "正在等待已批准步骤的重试；此时段、输入和时间窗口均未改变。",
    ),
    ("The automation step failed.", "自动化步骤失败。"),
    (
        "This run needs attention. Review its message before continuing.",
        "此运行需要注意。请查看其消息后再继续。",
    ),
    (
        "A run needs attention. Open it to see the reason.",
        "某个运行需要注意。请打开它以查看原因。",
    ),
    ("The run was cancelled.", "运行已取消。"),
];
