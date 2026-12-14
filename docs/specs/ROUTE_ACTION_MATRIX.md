# Route and action matrix

Last source review: 2026-11-09, through user commit `98b71d4` (historical review evidence archived).

This is the single maintained description of navigation routes and lifecycle actions. Product and user documents link here instead of restating route behavior. Research prompt and evidence policy remains in [Research Workflow Strategy](RESEARCH_WORKFLOW_STRATEGY.md).

## Status legend

| Status | Meaning |
| --- | --- |
| **Current** | Present in the reviewed working-tree candidate and inspected in domain code, UI code or tests. This is not release approval. |
| **Current, acceptance pending** | Implemented but its owning task has not completed independent acceptance. Do not describe it as a settled target. |
| **Target** | Required contract that is not yet implemented or verified. |

Navigation is still changing under T08 (global search), T10 (creation/draft policy), T12 (typed navigation controller) and T19 (native keyboard/layout and scrolling evidence). T08's full global-search QA passed at r34, and T19's full keyboard/visual suite passed at r34, but their T10 integration, native matrix and release gates remain pending. T12 now stores page identity, task/result selection, task-editor overlays, Settings/query/goal-panel page values and live bounded Back return frames in typed `nav::NavState`. Settings is a workspace-level page with no All-research parent; Back appears only when a real return frame exists. Remaining internal page payload fields (global status, editor/search payloads) still use direct app fields and are tracked as a documentation/scoped-cleanup deferral, not a claimed completed extraction; those rows state current behavior rather than a completed target.

## Route matrix

| Route or surface | Entry point | Current behavior | Required target | Status |
| --- | --- | --- | --- | --- |
| Research (All research) | Sidebar **All research** | Status filter and list-local search operate on the current view; list presentation; project groups. No **New research** button on this page. | Same view, plus the one global search overlay with explicit Research scope after T08. Back must preserve the originating filter and scroll under T10/T12. | **Current**; T08/T10/T12 pending |
| Projects, Topics, Goals and steps | Sidebar tree, list and breadcrumbs | Project and Topic pages, Goal detail, step detail and result routes use structural breadcrumbs. The header contains Back and breadcrumbs without a recent-task menu. | Keep structural crumbs. Detail/drill-down Back returns to the initiating context, including filters and scroll, after T10/T12. Archived presentation follows the accepted T22 contract. | **Current**; T10/T12 pending |
| Paused projects | Sidebar **Paused projects** | Lists interrupted or recovery-related research that needs explicit continuation. | Keep the route; T10 return context applies. | **Current** |
| Archive | Sidebar **Archive**, in the Research section | Shows archived ordinary research tasks and Goals; completed Goals keep their completion count and retained results as read-only archived history. | Keep the accepted archived-history presentation and **Restore** without approval or execution controls; archive itself does not require reapproval. T10 return context still applies. | **Current, acceptance pending**; historical archived Back evidence predates list-only presentation, and fresh completed 3/3 archive/restore remains open |
| Goal completion count | Count beside a goal in All research or Archive | Passive metadata; it does not open another page or expand inline children. | Keep it as quiet text without a chevron. | **Implemented** |
| Settings | Workspace identity menu → **Settings…** | Opens model, agent, stage and application settings; the workspace row shows the selected state. | Back from a settings sub-page or edit returns to Settings with unrelated input preserved after T10. | **Current**; T10 pending |
| Global search | Footer **Search** or **⌘K** | Full global-search QA passes at r34, including Stay/second Enter and deleted-target cases; the shared T10 dirty/origin integration and final T08 release gate remain pending. It is not claimed here as a settled released route. | One overlay invoked from every route and modal context, with explicit Research scope, visible target kinds, result destinations, and Escape restoring caller, focus and draft. | **Current, acceptance pending** (T08; r34 QA pass) |
| Back and breadcrumbs | Top-left **← Back** (⌘[), clickable crumbs | Breadcrumbs are structural. Back first uses the bounded return frame recorded by a user drill-down (for example a report entry → caller, **Open steps** → the initiating All/Project/Topic/Archive list with its scroll), restoring the captured route, filter, scroll and selected item where available, then falls back to the structural parent. Report back from results (simplify r25) and from an archived Goal (native r13) passed, as did Search Stay/Discard/Back. The full chain has offline coverage; final native replay remains required. Background completion paths never record or consume an origin. | Detail and drill-down flows return to the initiating context with filters, scroll and selected item; breadcrumbs remain structural parents; if no valid origin exists, use the structural parent fallback. T12 must migrate live routes to typed state without changing these destinations. | **Current, acceptance pending** (T10/T12); structural fallback is **Current** |
| Previous/Next | Step detail and report header | Ordinary research keeps its wrapping project-tree order; from both details and readers, a completed step opens its current report and a fully completed goal opens its final report, including current lazy bodies after restart. Busy, stale or failed work keeps task details. | Keep this contract. Full keyboard/visual QA passes at r34; remaining native matrix, resize and scrolling acceptance stay with T19/T20. | **Current** |
| Deferred research result | Sidebar, ordinary Previous/Next, recent result, explicit result/version entry | Request a lazy body immediately while retaining the visible caller. Commit title, task context and reader together after the read. New navigation, Back, search, overlays and workspace changes cancel the pending destination; late body responses may hydrate data without moving the page. | Verify newest-intent behavior, failure/retry and confirmed-empty state; restored routes may show Loading saved report. | **Current, acceptance pending** (V01/V02) |
| New research | Project page toolbar only | Opens the research creation form for that project with a visible **Project** selector. Topic and deeper pages do not expose this button or a ⌘N shortcut. Dirty text is retained when moving within the form. | Preserve the picker. Cancel and Back restore the original route and a dirty draft offers Save / Discard / Stay under T10. | **Current**; T10 acceptance pending |

## Action matrix

| Action | Visible label | Scope and effect | Status |
| --- | --- | --- | --- |
| Advance the research creation form | **Continue**, or **Understand research** | Validates the current step. Research opens understanding review; explicit confirmation then starts goal planning. | **Current** |
| Go back one wizard step | **Back** | Moves one step back inside the same draft and keeps entered values. It does not cancel the draft. | **Current** |
| Start new research | Project page **New research** | Opens the research request form for that project. It does not run research before planning is reviewed. | **Current**; T10 acceptance pending |
| Generate project topics | **Generate topics** in project planning | Starts planning. Success keeps the current page, adds the generated Goals to **Backlog** and shows a toast prompting the user to open the project; it does not navigate or start research. | **Current** (T02 background-navigation contract) |
| Leave a dirty form | **Save … and continue** / **Discard and continue** / **Stay** | Offers an explicit choice before a user navigation or dismiss action can lose unsaved task-edit or research-request input. Generating a plan is separate from saving the request. | **Current**; T10 acceptance pending |
| Restore archived research | **Restore** | Returns archived ordinary research to its prior lifecycle and makes retained results available again; it does not require reapproval by itself. | **Current, acceptance pending** (T22 fresh completed-goal native restore remains open) |
| Global search | **Search** or **⌘K** | Full global-search QA passes at r34; Escape/Stay/Discard/Back and deleted-target feedback are exercised. Final T10 shared dirty/origin integration and T08 release acceptance remain pending. | **Current, acceptance pending** (T08; r34 QA pass) |
| Navigate back | **← Back** (⌘[) | Uses the recorded return frame for implemented drill-downs: report/task result → calling page, **Open steps** → the initiating All/Project/Topic/Archive list with its scroll, and global-search selection → caller (Stay/Discard/Back exercised natively). Otherwise falls back to the structural parent. A step drill-down captures its under-page state. The research-settings shortcut records its origin before opening model settings. Final native coverage remains required. | Required target remains the initiating context with filters, scroll and selected item for every detail/drill-down flow, structural-parent fallback when no valid origin exists, and typed route state under T12. | **Current, acceptance pending** (T10/T12); structural fallback is **Current** |

## Action emphasis

This section makes target contract 11 inspectable without turning every page into a uniform row of buttons.

| Level | Current candidate | Required target |
| --- | --- | --- |
| Primary | Filled button for the local advancing action: project-page **New research**, **Continue** / **Understand research** / **Confirm and generate plan**, **View final report** / **View latest result**, and **Regenerate** on the completed report reader before its neighbor arrows. | One primary fill per local action group. A group with two equally prominent actions must be split or one action demoted. |
| Secondary | Ghost supporting controls via `quiet_button`, such as Settings, Back, Close and contextual secondary actions; the primary choice depends on the page and state. | Keep labels visible and provide hover/focus feedback. A permanent border is not required for every action. |
| Icon | Ghost Lucide controls with fixed square hit area, tooltip and accessible name, such as **Project options**, display options, open/close, and the theme switch. | Keep a full hit area and a meaningful label; icon-only is only for compact, well-understood actions. |
| More | ⋯ for low-frequency actions such as **Rename project…** and **Working folder…**. | Move suitable low-frequency actions here; never hide the page's main action or an important disabled reason. |
| Danger | Red outline and tint for **Stop task** and for removing material. | Keep danger separate from ordinary Close/Cancel; state the scope in the tooltip. |

Current source after the user correction: the project toolbar retains **New research** as the primary action and **Run / resume** as a supporting action. These source changes still need native light/dark, compact-window and keyboard validation under T19/T20; a source edit is not native acceptance.

Open verification follow-up: confirm the project toolbar hierarchy on the isolated native app in both themes and required sizes. Native validation remains pending, not fully accepted. Fake or non-functional links remain unacceptable in any state.

## Lifecycle terms

Each term below has one meaning across the interface, logs and documentation.

| Term | Definition |
| --- | --- |
| **Final report** | A validated reader-facing report for the current input revision. |
| **Intermediate evidence** | Completed collection or analysis output without a validated final report for that Goal. It is not presented as an answer. |
| **Live progress** | Streaming or in-flight output. It is never styled as a validated final answer. |
| **Evidence quality** | Complete, Evidence gaps, Needs input, Unverified legacy, Report rejected, Not validated or Incomplete. It is independent of run state and freshness. |
| **Evidence gap** | A disclosed limitation or unverified item inside a report, or a gap recorded when a run meets sign-in, CAPTCHA or browser handoff. A validated report can carry evidence gaps; a gap alone does not make the run failed. |
| **Freshness** | Stale input, Regenerating, Original approved version, Historical result or Legacy result. Applicable labels can appear together. |

The typed result presentation above is the accepted T06 contract for the reviewed candidate. It is current inspectable behavior, not a release approval; integration and native release gates remain.

## Performance and durability boundaries

The current implementation retains ordered v4 persistence and asynchronous history/body reads. Earlier checkpoint timing and native observations apply only to their named sources. The r194/r196 ledger and r195 live measurements are historical evidence, not performance results for the new profile/cache changes at `98b71d4`.

| Area | Current source contract | Remaining verification |
| --- | --- | --- |
| History and reader loading | Metadata and body loading stay separate. Current durable lazy results remain navigable; pending, failed and confirmed-empty bodies are distinct. Explicit navigation prepares the destination before committing it. | V01/V02: restart, exact result identity, newest intent, cancellation, scoped retry and absent-body handling. |
| Saving and dispatch | Ordered receipts and durable admission remain in place; no change to these guarantees is inferred from the new visual work. | Preserve prior crash/durability evidence with its scope; rerun affected checks if these paths change. |
| Rendering and scrolling | Status validation is reused across wheel redraws, invalidated on semantic changes/epoch/queue updates, and excludes retry countdown caching. Sidebar identity is fixed outside navigation scrolling. Dev/dependency opt-level is 3. | V05: actual candidate and normal input/draw path, correctness after cache invalidation, native repeated scrolling at ≤1000 records. Author-reported headless passes do not prove native smoothness. |
| Scale | ≤1000 records remains the required performance scope; isolated hitches may be named follow-ups under the user policy. Larger history/body stress remains diagnostic. | Retain build/profile/source provenance and frame distributions; sustained stalls, lost position and wrong displacement still fail. |

## Approval and capability boundary

Creation and edit validate the research objective and expected-result fields, and Research templates validate generated Goal titles, step titles, briefs and instructions, for obvious external-action requests. The same checks run at Continue, create, revise and approve. These checks are input validation and prompt guidance, not a runtime sandbox.

Material contents, comments, model output and generated report text are not exhaustively validated. Approved steps use the selected OpenCode or Codex agent with its normal permissions. Prompt wording that says not to send, publish, trade or delete is guidance and can be ignored by a model. Review reports before acting. When a run meets a sign-in, CAPTCHA or browser handoff, it records an evidence gap and continues.

## Verification boundaries

The correction review inspected all changed implementation and QA source at `ce38de5`/`98b71d4`; commit-reported test results were not independently rerun during that documentation task. Current native acceptance remains pending under V01–V05. Prior evidence is not discarded, but ordinary result-first restart navigation, atomic loading transitions, resized geometry and fixed-sidebar behavior need their own current-case evidence. Real remote publication, physical sleep/disk failure combinations and the prior zero-horizontal-delta Computer limitation remain explicit boundaries. Never relabel source assertions, author-reported test results or static screenshots as native smoothness proof.

## Related documents

- [PRODUCT.md](../../PRODUCT.md) defines the product purpose and interaction principles.
- [DESIGN.md](../../DESIGN.md) defines visual and interaction design.
- [USER_GUIDE.md](../../USER_GUIDE.md) describes the user-visible flow.
- [RESEARCH_WORKFLOW_STRATEGY.md](RESEARCH_WORKFLOW_STRATEGY.md) defines planning, evidence, report and publication policy.
