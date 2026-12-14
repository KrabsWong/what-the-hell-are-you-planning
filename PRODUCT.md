# Product

## Register

product

## Users

Primarily desktop users without a developer background. They use the task manager to organize research projects, choose topics, add materials and follow research progress and results. The interface supports continuous operational work, with Chinese task content alongside the existing English action labels.

## Product Purpose

A native Rust / gpui-kit task workspace for automatic topic planning, manual approval and stage changes, per-stage Agent and model selection, ego(lite) collection, PDF/image materials, logs and reports. Success means the user knows where to act next, approval and execution boundaries stay clear, and real data keeps saving. ego(lite) is agent-owned: the interface never exposes a manual browser-launch action, and the user only switches to an already-open Space when an agent hands it over.

## Brand Personality

Keep the current native desktop direction: simple, restrained and practical, with rounded workspace surfaces and softly elevated dialogs throughout the app. Liquid Glass is off by default. Settings > General offers an opt-in native macOS 26+ appearance with coordinated light/dark colors; unsupported platforms and Reduce Transparency disable the switch with an explanation. System fonts, compact layout, the existing warm neutral palette and light/dark themes are implementation constraints.

When enabled on macOS 26+, the application uses native Liquid Glass in the sidebar, top navigation toolbar, bottom status bar and gutters around the rounded workspace. The rounded workspace uses a dense translucent wash over the same native material, with a lighter charcoal tone in dark mode and neutral frosted white in light mode; dialogs remain opaque. Normal startup uses the existing workspace and saved appearance. An isolated QA preview remains available with sample data.

## Anti-references

Keep action labels and icons visible at rest and distinct from explanatory copy. Auxiliary actions and icon controls follow the main-branch appearance, without permanent button surfaces or borders on every control. Preserve hover and keyboard focus feedback. Status tags must not look like buttons.

## Design Principles

1. Actionable controls are identifiable at rest.
2. Primary actions, secondary actions, navigation and destructive actions each have a consistent appearance. Reserve the primary fill for the main advancing action in a local group; use secondary buttons or icon controls for supporting actions and a More menu for suitable low-frequency actions. Do not give every action equal prominence.
3. Preserve the layout, data and research workflow users already learned.
4. Disabled actions explain why; the user should not have to guess.
5. Default pages foreground tasks, progress, results and the next step; model paths, sessions and stage rules stay in settings.
6. Theme switching, narrow windows, keyboard use and responsive scrolling through long readers, histories, collections, settings, materials and dialogs remain available. Scrolling smoothness under concurrent updates and saves is a release gate, not a benchmark aspiration.

## Research intake

Ordinary Research begins with a one-sentence request. The app first generates a short research understanding describing the question, result, scope and assumptions. Users can correct it or answer up to two material clarification questions. **Confirm and generate plan** saves confirmation before generating any goals or tasks. Review and execution approval remain separate. Each submitted clarification round retains its feedback, timestamp and preceding understanding. Unsubmitted clarification drafts save locally and can be reopened after interruption. An interrupted understanding can resume its stopped agent session, or restart the same round from saved context when no compatible session remains; background sessions are checked before another attempt starts. Requests, feedback and confirmation survive navigation and restart; changed research inputs require a current confirmed understanding. The maintained current/target route and action contract lives in [Route and action matrix](docs/specs/ROUTE_ACTION_MATRIX.md).

Settings > General exposes a persisted **Output language** choice. **Match request** keeps the language the user wrote in; an explicit choice overrides generated summaries, plans, task instructions and reports across ordinary Research. User-authored text, quoted source text, URLs and protocol field names remain unchanged.

Settings > General also exposes a persisted **Interface language** choice. English is the default; **简体中文** is available first, with more languages added later. The interface language changes application-owned controls, statuses, notices and error messages immediately, including the Settings page itself. It is separate from **Output language** and never rewrites user-authored content, quoted source text, saved reports or generated research output.

Release builds check for signed application updates every 12 hours by default. Settings > General > App updates can disable automatic checks or start one manually; installation and restart always require confirmation. Development builds without Sparkle report that updates are unavailable.

## Research workspace

The sidebar has one domain: **Research**. It contains **All research**, the project list, **Paused projects** and **Archive** for archived research; reports are read from task and goal details. A research plan is generated at planning time, and edits require a new reviewed version and fresh approval. Agent and model are selected per stage in Settings, with both OpenCode and Codex supported. Approved steps use the selected agent's normal permissions; review report content before acting. When a run meets a sign-in, CAPTCHA or browser handoff, it records an evidence gap and continues instead of waiting for input.

When a Research Topic becomes complete, the app publishes its final reports automatically by default when the repository and automatic-publishing switch are enabled in Settings. A user only needs the **Publish update** action when changing an already published report or retrying a failed push. After the public page is verified online, the app may send a short answer-first summary with the permanent report URL to the configured channel when the global notification service is enabled. Publishing and notification errors never change research completion.

## Accessibility & Inclusion

No specific certification standard was requested. Check text and control contrast, keep keyboard focus visible, give icons accessible names and tooltips, and never rely on color alone to distinguish buttons. Desktop pointer targets are about 32 px; compact windows may scroll; Chinese text and long labels need real-device testing.

Archive supports permanent deletion of an archived goal/task and its descendants, or an entire archived topic. Confirmation names the target and counts tasks, planning requests and runs. Related saved results and local publication snapshots are removed; shared planning requests retain surviving goals. Deleting the last goal of an archived topic removes the emptied topic and its planning history; an archived topic that still has goals remains, and the Archive topic directory omits topics without goals. Active or recoverable sessions and external research dependencies block deletion. Deletion is not undoable. Exported files, original materials and remotely published pages remain outside this local operation.
