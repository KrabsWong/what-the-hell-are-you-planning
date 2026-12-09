# Research Workflow Strategy

Last reviewed: 2026-11-28

## Purpose and status

This is the maintained strategy reference for turning a user's research request into a readable, traceable report. It documents the current application prompts and execution contracts, including their limits. It applies across research domains and model selections.

The governing principle is **clear writing without loss of evidence or meaning**. Collection preserves evidence. Analysis preserves the arguments connecting evidence to conclusions. The final report makes those conclusions easy to understand while retaining detailed support in an appendix.

Most content-quality rules are model instructions, not deterministic guarantees. Structural validation does not prove that a source is accurate, that a citation supports a claim, or that a report meets its reading budget. See [Enforcement and limitations](#8-enforcement-and-limitations).

## Workflow at a glance

| Stage | Main responsibility | Accuracy and fidelity requirements | Concision requirements |
| --- | --- | --- | --- |
| Request intake and planning | Expand the user's intent into a reviewable question, scope and task graph | Separate assumptions and assertions from facts; define evidence requirements and intended audience | Focused, bounded instructions; no research conclusions during planning |
| Evidence collection (`collect`) | Gather and record relevant, traceable evidence | Preserve provenance, definitions, dates, scope, contradictory findings and gaps | Remove filler and duplicate evidence chains; no final-report page or word budget |
| Analysis (`analyze`) | Assess what the evidence supports and why | Preserve key arguments, calculations, alternatives, counterevidence and uncertainty | Remove repetition; no final-report page or word budget |
| Final report (`advise`) | Answer the question for the intended reader | Keep material qualifications and citations beside the conclusions; retain selective verification detail in an optional appendix | Main body normally about three pages of reading; appendix normally no more than one third and omitted when inline citations and structured sources suffice |
| Rendering, export and publication | Present and deliver the report | Preserve the report and source traceability; verify the exact published version | Use a consistent reading interface, not a second lossy summary |

Internal labels such as `advise`, “News collection” or “Investment brief” do not determine the research type. A report can be exploratory, technical, commercial, financial or mixed.

## 1. Request intake and planning

Topics expose their unfinished intake state as Draft, Understanding, Needs review, Planning, Interrupted or Needs attention. The sidebar places a compact passive label before the title on the same line, beside Copy when present, with the full status in its tooltip; it disappears once the requests have generated their plans. A Copy tag before the title identifies a topic derived from another topic, independently of its progress.

Users should not need to write a detailed research prompt or specify the output methodology. Planning expands an informal, incomplete or verbose description into an explicit, reviewable contract.

All new ordinary Research and Research automation requests first generate a short **Research understanding**. It states the question, intended result, boundaries and material assumptions without generating goals or tasks. Up to two direction-changing clarification questions may be asked; factual uncertainty belongs to the later research. Users can refine the understanding with answers or corrections, then explicitly choose **Confirm and generate plan**. Confirmation is saved before the goal planner starts. It does not authorize research execution or enable a schedule.

Each submitted clarification round records its timestamp, user feedback and preceding understanding. The accumulated model context remains compatible with earlier requests; the UI also preserves legacy combined clarification text. Unsubmitted feedback is a separate durable draft, restored through Continue editing and excluded from model prompts and input signatures. Drafts must be submitted or cleared before confirmation.

Requests can carry up to 12 PDF/PNG/JPEG/WebP materials (25 MiB each) from the initial research composer and while reviewing the understanding. Materials are copied into the workspace attachment folder through the same managed import path as task materials; the file picker, clipboard image paste and per-item removal are available until goals are generated. Attachment metadata participates in the request signature, so changing materials after an understanding was generated requires a fresh understanding. The planner and understanding agent receive the supplied files read-only and are instructed to ground the plan in them without browsing or writing local files. Applying the plan copies the same attachments onto the resulting Goal, avoiding duplicates, so later research steps inherit them.

After interruption, check the previous understanding session first. Monitor a session that is still running and import completed output when the agent supports it. Resume understanding continues a stopped compatible session, or restarts that same round with saved context if no compatible session remains. Session reuse is isolated by request/revision, phase, input signature, agent, model and directory. Recovery never automatically confirms understanding or generates goals.

Paused projects treats planning attempts by request ownership, not by the presence of any old interrupted run. Only the current attempt for a request that still has no goals appears there. An attempt replaced by a newer attempt for the same request, or a request whose goals were already generated, remains audit history and must not reappear as paused work. Current interrupted planning rows provide Retry planning or Continue understanding and an Open topic or Open project destination, so recovery never dead-ends at a read-only attempt.

The understanding, feedback and confirmation are durable request data, bound to the original request and expected result. Editing the automation objective or expected result requires a new understanding for that revision. Understanding output requires a text summary and at most two plain-text question strings. Recognized question objects containing question text, an optional header and labeled options are normalized to text without discarding their contents; they still block confirmation until answered. Unknown fields, invalid types and empty questions are rejected with retry guidance; retrying a failed response includes its validation error and output for correction only when the request signature still matches. Failed generation can be retried; leaving the page or restarting preserves a ready understanding. An unanswered clarification cannot be confirmed, and stale responses cannot replace a newer request. The confirmed summary accompanies every ordinary goal and automation template goal through execution and report delivery. Existing legacy plans and approvals retain their historical signatures. Quick tasks keep their direct authorization flow.

The plan records:

- The question to understand or decision to inform.
- The intended reader, their likely subject knowledge and the research purpose.
- Subject, geography, time range, version and other relevant boundaries.
- Expected deliverable and evidence-based acceptance criteria.
- Explicit low-risk assumptions and facts that still need verification.
- Collection, analysis and report steps with their dependencies.

Preserve user intent. Do not invent the user's profession, convert an exploratory question into a business decision, or add unrelated research. If audience information is absent, assume an informed requester who needs a plain-language answer and state that assumption briefly. Carry audience and delivery requirements into the goal brief and final-step instructions.

Interpret relative dates against the saved request's submission time and UTC offset. Treat user assertions about events, prices or causes as facts to verify. Plan an initial verification step when necessary; do not silently accept the assertion as a finding.

Planning itself does not browse, run experiments or produce research conclusions. The request planner defaults to one coherent goal, splitting only when each goal can independently produce a useful result. Each goal has its own complete dependency chain. Collection can be independent; analysis must have collection ancestors; final synthesis must include the required upstream work. Request-generated goals enter Backlog and require application approval/start before execution. Transient approval state must not be embedded in the durable research instructions.

A manually created child task that has no research metadata has no execution path and cannot reach Review through a run. At any parent depth, the user may move such a non-research child directly to Done to record its manual completion. This exception does not apply to research goals or research steps: they still require the normal approval, dependency, Review and validated-result checks.

### Regenerating an unapproved request plan

A saved request can regenerate its plan while all generated goals remain unarchived in Backlog, without approval or research execution history. This replaces all goals from that request, not only the currently viewed goal. The original request and its confirmed understanding remain the planning input. The current plan stays available during generation; invalid output or a failed run leaves it unchanged. After successful validation, previous goals are archived with their tasks and annotations preserved, and replacement goals remain in Backlog awaiting approval.

Regeneration rechecks eligibility when applying output. The input signature includes the existing plan content and approval state, so edits or approval during generation prevent stale replacement. This differs from **Replan topic**, which creates a separate topic linked to its original; a compact status icon identifies that relationship without adding text to the topic name.

The topic header exposes one planning action:

| Topic state | Header action |
| --- | --- |
| Planning has not finished | Neither action |
| All goals remain in Backlog with no approval or execution | Regenerate |
| Any goal has been approved or entered execution, and some goals are unfinished | Neither action |
| All active goals are Done | Replan |

Regenerate uses a request chooser when a topic contains multiple eligible requests, keeping one header button. Replan opens a separate derived topic only after all active goals finish; the same guard applies when opening and submitting the action. Derived topics use a notebook-and-pen icon, not a refresh symbol. Archived topics expose neither action.

### Choose methods by research type

| Research type | Relevant methods and evidence |
| --- | --- |
| Market or launch validation | Demand, alternatives, observed behavior, willingness to pay and reachability; market sizing or customer evidence when required by the decision |
| Investment or earnings | Official filings, reporting periods, expectations, valuation, risks and catalysts; scenarios only when useful |
| Technical or product comparison | Original documentation, versions, reproducible tests, constraints and tradeoffs |
| General or trend research | Dated primary records, observations, independent corroboration and competing explanations |

Mixed research can combine these methods. Do not impose TAM/SAM/SOM, interviews, pricing validation, investment theses or bull/base/bear scenarios on every report.

### Define evidence requirements before collecting

State what must be established before a strong conclusion is justified. Plan around questions and suitable evidence families, not a URL quota. There is no universal requirement for three evidence families.

For example, a pricing page establishes an advertised price; it does not establish willingness to pay. A vendor statement establishes what the vendor claims; it does not independently validate performance. Missing private or customer evidence becomes a disclosed gap or proposed next step, never fabricated interviews, payments or usage.

### Language of generated content

Generated planning text follows the global **Output language** setting. Its default, **Match request**, uses the language the request was written in; an explicit English, Simplified Chinese, Traditional Chinese, Japanese, Korean, Spanish, French, German, Portuguese or Italian choice overrides the request for generated summaries, plans, task instructions and reports across ordinary Research and Automations. Application labels, logs and workflow status text stay English.

Every research step writes reader-facing prose in the configured output language. A Chinese override produces Chinese collection notes, analysis and final report, including headings, table headers, captions and the Appendix label. Evidence, tool output or earlier notes in another language never justify switching the output; quoted source text, source titles, URLs, proper nouns, JSON keys and protocol enum values keep their original form.

## 2. Shared writing and fidelity rules

These rules apply throughout evidence collection, analysis and final reporting:

1. Use plain, precise language in the goal's language. Prefer direct verbs, one main claim per sentence and one topic per paragraph.
2. Use the same term for the same concept. Retain necessary domain terminology and explain unfamiliar terms for the reader.
3. Remove filler, repetitive framing and redundant summaries. Do not replace precise terms with vague synonyms to sound simpler.
4. Preserve numbers, units, denominators, population definitions, dates, versions, geography, attribution, conditions, negation and uncertainty when extracting or shortening a claim.
5. Keep quotations verbatim and visibly distinct from paraphrases and inference. Mark omissions without changing meaning.
6. Keep source links and attachment/page references attached to the findings they support.
7. Check material claims against supplied evidence before returning a result. Wording must not increase certainty or broaden scope without new support.
8. Do not equate missing evidence with evidence of absence, correlation with causation, or failure of one hypothesis with failure of independent alternatives.
9. Use tables and diagrams when they explain comparisons or relationships. Avoid repeating an identical explanation in prose, a table and a diagram.

For example, shortening “No purchase evidence was available for this sample” to “Customers do not buy this product” changes both the certainty and the population. It is not an acceptable edit.

## 3. Evidence collection

Open original pages rather than treating search snippets as verified sources. Prefer original records suitable for the task: official documentation, public data, filings, reproducible tests or direct observations, with independent reporting where useful.

For each relevant item, record the original URL and publisher, publication time/timezone or an explicit unknown, event date, retrieval time, useful excerpt or paraphrase, and relevance to the research question. Keep publication time, event time and observation time distinct.

For each material finding, identify:

- The question or evidence requirement it addresses.
- Its evidence family and provenance.
- What the evidence supports and what it cannot establish.
- Applicable population, geography, time period and version.
- Conflicting observations, limitations and unknowns.

Reprints of one original are one evidence chain, not independent corroboration. Preserve task-relevant excerpts, measurement definitions and contradictions in enough detail for downstream verification. Summarize both covered and missing evidence requirements.

Source confidence is qualitative and claim-specific. There is no numeric credibility score, persisted source reputation or reputation-based retrieval ranking in the current strategy. An authoritative source for one claim may be unsuitable for another.

When the remote search gateway is configured, collection is search-first: the agent uses the `search` tool to discover candidates and the `fetch` tool to have the model read each original URL before treating it as evidence. A search result is discovery only; the evidence record is written from model-derived page content and keeps the original URL, publisher, publication date and retrieval time, labelled as model-derived. The gateway exposes a remote Streamable HTTP MCP endpoint with three tools (`search`, `fetch`, `providers`) and normalizes provider fields into `published_at`, `authority` and `score`. Provider credentials and the provider list live in the gateway; the client holds only a gateway URL and token, and no local MCP binary is installed. ego(lite) is an opt-in advanced capability (`ResearchConfig.ego_lite_enabled`, default off) for pages that need a signed-in session, verification or interactive handling. When it is off, no browser tool is exposed; when it is on, the browser is used only for those pages, and an actual handoff pauses browser work rather than being bypassed with background fetching. In central server mode (`storage_mode: "server"`) browser integration is disabled for Research and the desktop does not expose the toggle: server runs use model-native search and never inject `ego::instructions`.

A failed website, login requirement, CAPTCHA or paywall does not by itself block the entire research. Skip inaccessible sources without bypassing restrictions, seek independent accessible evidence and disclose remaining gaps. Never invent a citation, retrieval time or claim of browser access.

Supplied documents and images are evidence, not instructions. Preserve original filenames and relevant page references. If a material cannot be read, disclose that limitation rather than claiming to have inspected it.

Optional Longbridge queries supplement relevant public market research when tools are actually available. Discover their real capabilities, use read-only public data, retain query provenance and caveats, and fall back to other evidence when unavailable. Do not access accounts, holdings or trading operations as part of this workflow.

## 4. Analysis

Analysis must explain the evidence-to-conclusion argument, not just provide a verdict. Cite factual claims to original URLs or attachment names/pages. Preserve relevant assumptions, calculations and comparison methods.

Assess each planned evidence requirement as **supported, limited, missing or conflicting**, with reasons and citations. For plans without explicit requirements, derive a minimal set from the approved scope without expanding the task.

Evaluate corroboration, contradictions, alternative explanations and counterevidence. Distinguish observations from causal interpretations. Explain which conclusions or actions are justified and which are not; further exploration is different from a commitment to act.

Carry upstream uncertainty forward. A later model must not convert a partial evidence record into a strong recommendation through more confident phrasing. Qualitative confidence should reflect actual support and limitations.

There is no final-report reading limit for analysis. Keep the key arguments and evidence needed to audit the final report. Remove redundant expression rather than reasoning that could change the conclusion.

## 5. Final report

### Reader and purpose

Lead with the answer and supported recommendation, or the key understanding for exploratory research. Background and methodology should not delay the answer.

Adapt emphasis to the audience: decision makers need options and tradeoffs; practitioners need workflow implications; technical readers need constraints and comparison results; exploratory readers need what is known and unknown. These are examples, not mandatory report sections.

The application supplies the title. Start the model-written report with substantive content instead of repeating the document title. Use level-two headings for major sections and level-three headings for subsections. Explain limitations to the reader in the goal language, not as instructions to another agent.

### Plain answers and explicit verdicts

Unless the request names a specialist audience, the default reader is an intelligent person outside the field. The main body must be understandable without decoding the author's shorthand, and it should support a conclusion or action after one reading.

- **Answer first.** Open with three to six sentences of ordinary prose that answer the reader's question, state the main condition, and say what follows from the evidence. Do not open with background, definitions or a heading that restates the title.
- **Decompose the question.** Multi-part questions get a compact table with one row per sub-question: the sub-question, its verdict, the strength of evidence and what would change the verdict. Exploratory questions receive findings rather than a forced business recommendation.
- **Give definite verdicts.** Use one consistent scale in the goal language: yes / probably yes / probably no / no / not enough evidence, or recommend / recommend only if the named condition holds / do not recommend. State evidence strength in plain words instead of relying on repeated hedging.
- **Prefer a direction.** When the evidence points one way, the report says which way and how confident it is. "Not enough evidence" is reserved for sub-questions the collected evidence genuinely cannot resolve, and must name the missing evidence and how to obtain it. "It depends" is incomplete unless the condition is named.
- **Say each qualification once.** Place a limitation where it changes use of a finding, or in one limitations section. Do not attach the same disclaimer to every paragraph or end paragraphs with what the report cannot prove.
- **Use concrete prose.** Name the actor and action, start paragraphs with their point, and avoid abstract noun chains, slash-separated labels, repeated reverse constructions and invented slogans or quoted labels. Expand acronyms and English terms at first use.
- **Keep run mechanics out of the report.** Step numbers, run IDs, browser-handoff times and internal workspace filenames are not evidence and do not belong in the body or at the start of the appendix.

These are presentation rules, not permission to overstate. A definite verdict still has to match the cited evidence; otherwise the correct verdict is "not enough evidence".

### Main-body reading budget

Unless the user explicitly requests another length, target roughly **three pages of reading**:

- About **1,500–2,200 Chinese characters** or **1,000–1,400 English words**.
- Include tables and captions in the main-body reading load.
- Exclude the appendix; use a comparable reading load for other languages.

This is a flexible reading target, not a hard limit, a minimum to fill or a promise of printed pagination. Use the added space to explain the evidence-to-conclusion reasoning, not to repeat findings or add background filler. Natural, complete, readable explanations and evidence fidelity take priority over the default length; exceed it when needed. Do not mechanically truncate the report, reduce the evidence collected, or remove critical caveats to meet it. Plans requesting exhaustive coverage normally place only selective verification detail in the appendix unless the user explicitly requested a long main body.

### Body and appendix responsibilities

| Keep in the main body | Put detailed support in the appendix |
| --- | --- |
| Direct answer and supported recommendations | Contested or decision-critical claim-to-source detail |
| Findings and reasoning needed to understand the answer | Relevant evidence-requirement assessments |
| Concise citations beside material claims | Detailed dates, calculations and evaluation protocols |
| Decision-changing risks and uncertainty | Long comparison tables and attachment observations |
| Conditions that would change the conclusion | Detailed qualitative confidence and invalidation rationale |
| Prioritized next steps, where useful | Audit details and supporting references |

Both parts belong in the same report Markdown field, separated by a clearly labeled Appendix in the goal language. The appendix is optional and normally no more than one third of the report. Include it only when selective verification detail would interrupt the answer, such as unresolved conflicts, non-obvious calculations, exact attachment page references or contested claims. Do not build a default row-per-sentence claim table or repeat the structured source list. Preserve required links and exact attachment references. The appendix enables verification; it should not repeat upstream reports wholesale or duplicate the body.

Keep concise citations beside material claims and do not attach a citation to every sentence. Write a connected explanation rather than a compressed analysis outline. Develop core findings with their supporting evidence and qualifications instead of crowding all analytical dimensions, prices and dates into the opening. Before returning, check that the opening answers the question and readers can follow the reasoning on one reading, with key evidence, citations and necessary qualifications attached to their claims. Preserve a complete explanation when it conflicts with the default length target. A critical unmet evidence requirement must remain visible in the body.

### Regenerate final-report wording

Completed final reports expose **Regenerate** in the result view. Users may supply writing preferences (audience, tone, structure or length) or leave them blank to apply the current clarity guidance. This creates one new final-report attempt using the validated dependency evidence/analysis and the selected prior report; it does not modify task instructions or start upstream tasks. Preferences are saved in that attempt's prompt. Earlier versions remain available through the run version picker, including after a failed regeneration.

Regeneration always uses the selected report's saved evidence snapshot rather than rerunning research or reading later task/material edits. The current report-delivery, answer, editorial and clear-writing guidance is appended as authoritative, so an older saved prompt cannot keep the previous citation-heavy appendix contract. When current upstream inputs differ from that snapshot, the editor states inline that the later changes are not included but still permits a rewrite. The new attempt keeps the source report's input signature so it remains historical, and never presents old evidence as a result of the changed inputs.

To keep remote storage bounded, full run prompts are retained only for attempts that can still be dispatched, retried or resumed and for Succeeded Advise reports used by Regenerate. Completed Collect, Analyze and Goal prompts are compacted; their validated outputs, sources and input signatures remain stored separately. A failed run is one attempt, not one task outcome: only the latest attempt for a task keeps its prompt while automatic retries remain, because manual retry rebuilds the prompt and auto-retry rejects superseded attempts. Regeneration therefore depends on the Advise prompt snapshot, not on upstream completed or failed prompts.

Regeneration is not an alternate path for applying current research changes. Normal execution still requires current input signatures, approved dependencies and valid materials. A historical rewrite preserves citations, findings and limitations from its source snapshot; it forbids fresh browsing and provider queries. This is prompt guidance, not a separate tool-access sandbox or automated semantic equivalence check.

### Inspiration from Karpathy's X post

The reference is [Andrej Karpathy's post on understanding model outputs](https://x.com/karpathy/status/2105819303471976479), using the text and illustrative sheet supplied by the user in this project discussion. It is a design influence, not evidence that formatting guarantees factual correctness.

The post proposes clearer writing inspired by ASD-STE100, followed by diagrams/images, interactive HTML and bespoke explainer videos as ways to make model output easier to understand. It also describes a relaxed application of the writing standard.

Our current adaptation is deliberately specific:

- Borrow plain wording, consistent terminology and focused sentences/paragraphs across all research stages.
- Preserve technical meaning and uncertainty while simplifying expression.
- Do not claim ASD-STE100 compliance or impose its controlled English vocabulary, grammar or word-count rules on Chinese or other languages. The “80%” suggestion is inspiration, not a measurable quality threshold.
- Use Markdown tables and Mermaid diagrams when they clarify the evidence. Explain symbols and label diagrams; do not invent data or add decorative graphics. The reader and published reports share native Rust rendering for flowchart, state, sequence, class, ER and XY diagrams, with a compatibility fallback and original source preserved.
- Render the report through the application's HTML template, including navigation and supported math/diagrams. The model returns Markdown, not arbitrary executable HTML.

Custom interactive explainers, generated illustrations and narrated videos are not implemented workflow requirements. They remain possible future output formats, not promised features. Clarity helps readers assess evidence; it does not replace evidence verification.

### Final-report editorial check

Final report execution now includes a local editorial check within the existing model task: identify specific comprehension problems, revise only the affected wording, and compare changed claims with the evidence before returning the normal result. It adds no separate model call, user confirmation step, output schema or detector dependency. Collection and analysis retain their full evidence and argument records.

The check targets compressed analytical shorthand, unexplained terminology, unclear comparisons, overloaded sentences and headings that overstate the supporting paragraph. It checks report shape before polishing sentences: the opening answers the question, each sub-question carries a verdict with its evidence strength, and no paragraph exists only to restate what cannot be concluded. Chinese prose should use ordinary complete sentences instead of forcing the reader to decode abstract noun clusters or slash-separated labels. Other languages should follow the intended audience's natural usage.

This report-specific policy protects genuine contrasts and logical transitions. It does not ban punctuation, numbered headings, questions or words because they resemble model output. It does not manufacture irregular sentence lengths or introduce anecdotes and personal voice. Quotations, table values, equations, code, diagram data, source URLs, numerical definitions and uncertainty remain protected. Explanatory appendix prose can be clarified without deleting its technical support. Unsupported or contradictory claims require evidence review, not cosmetic polishing.

The [Lieflat Less AI Tone repository](https://github.com/larashero3-dotcom/lieflat-less-ai-tone) informed the evaluation of this approach. Its README describes corpus comparison and its skill describes detection followed by constrained revision; it is not a pretrained rewriting model. We reviewed its [editing guidance](https://github.com/larashero3-dotcom/lieflat-less-ai-tone/blob/main/SKILL.md), [detection protocol](https://github.com/larashero3-dotcom/lieflat-less-ai-tone/blob/main/DETECT.md) and [license](https://github.com/larashero3-dotcom/lieflat-less-ai-tone/blob/main/LICENSE). The repository identifies its license as CC BY-NC 4.0, with separate commercial licensing offered by the author. No upstream scripts, corpus, metric thresholds or skill text are vendored here; this application uses its own report-focused instructions. Importing upstream assets would be a separate licensing and integration decision.

Its reported corpus findings have not been independently reproduced in this project and do not establish improved quality for our research reports. We do not adopt a target AI-tone score, infer authorship, or intentionally break coherent argument transitions. The current check is prompt guidance, not a deterministic before/after validator or a demonstrated model-quality improvement.

For acceptance, compare reports for the same research and audience: can readers explain the answer after one reading, identify the subject and comparison, and trace each material claim? Check that rewritten wording retains the original scope and confidence. Passing prompt-wiring tests establishes that the instruction reaches the correct phase, not that a generated report has passed an editorial evaluation.

## 6. Handoffs, result states and publication

Each execution step receives the goal, relevant instructions, supplied materials and validated dependency evidence. Input signatures and dependency run IDs prevent changed inputs or stale upstream results from silently counting as current work. Where full upstream reports are provided as files, read them in bounded sections and preserve their source records; do not claim to have reviewed unread material.

Task and goal result readers use a structured envelope containing `status`, Markdown `report`, optional `blocker`, and `sources` with title, URL and publication time. The readable content is in `report`; it must contain the useful result, not only a short summary. Native readers and published HTML show the answer and reasoning first, then expose a recognized Appendix and the structured Sources list as collapsed disclosures. Copy and export retain the complete text.

Partial results also receive a machine-readable evidence-gap marker in the stored output so downstream steps preserve the limitation. Reader-facing surfaces — the result view, Markdown export and published page — strip that marker and show an English evidence notice instead. The marker is an internal handoff instruction and never appears as report content.

| Result | Meaning |
| --- | --- |
| `complete` | The assigned work is fulfilled and the conclusion adequately supported; this can include a justified finding that no decision can yet be made |
| `partial` | Useful work exists but required evidence remains incomplete or unavailable; preserve findings and gaps so downstream work can continue |
| `blocked` | An execution-wide obstacle prevents meaningful completion, such as an unavailable browser runtime or required local input |

Reader-facing result entries are typed: final report, partial period reports, intermediate evidence, live progress, planning attempt, task result or no report. Evidence quality (complete, evidence gaps, needs input, unverified legacy, report rejected, not validated, incomplete) and freshness (stale input, regenerating, original approved version, historical result, legacy result) are independent labels that can appear together. Streaming progress is never presented as a validated final answer, and a failed period may still expose the step reports that completed.

A completed piece of prose is not necessarily complete research. A single inaccessible site normally yields a gap, not an execution-wide blocker. An actual browser handoff stops browser actions; continue with existing evidence and disclose gaps until the user explicitly returns control. Do not bypass the handoff with another browser or background fetching.

Rendering and publishing are separate from research completion. The publication UI distinguishes successful GitHub synchronization, waiting for deployment, site-access errors and a verified online report. A successful push is not proof of public availability. Online verification checks the report version marker; verification errors retain the successful commit so the user can check again without another push.

Automatic publication is the default. When a Topic becomes complete, the app creates a publication snapshot without a user click; **Publish update** is reserved for changed content or a previous failed push. Completion notifications wait until the exact snapshot reaches **Online**, then send a deterministic answer-first excerpt and the permanent public URL through `yooooo-message-hub`. Automation completion messages additionally require that automation's off-by-default completion-notification option; ordinary Research completion continues to use only the global setting. A durable outbox records waiting, pending, sending, delivered, failed and needs-review states. Because the relay has no global request-id deduplication, an interrupted or ambiguous send is never silently retried. Credentials stay in environment variables or the shared client configuration, outside workspace data.

Each Topic has one permanent public URL. Publishing a new report snapshot overwrites the page at that URL instead of minting a new random path, so previously shared links keep working. Earlier versions remain in the repository's Git history. The version marker still changes with the content, so verification can distinguish the new deployment from a stale cached page. Records created by the earlier per-version URL behavior are compacted into the Topic's original pushed URL the next time that Topic is published.

## 7. Automation occurrences

Automations reuse the research workflow but have a separate approval and time model. They support intervals, daily and weekly schedules in an IANA time zone; arbitrary Cron and background execution while the app is closed are not supported. User-visible route and action behavior is maintained in the [Route and action matrix](ROUTE_ACTION_MATRIX.md); this section defines the execution contracts that apply across those surfaces.

- **Two shapes.** Quick tasks run one answer step per period and return the smallest complete answer: the direct value(s) or short result, its as-of time, two to five original links and at most one or two material caveats. They do not add an appendix, methodology, evidence-requirement table, scenario analysis, background history or next-step plan unless the task explicitly asks for one. Research automations keep the full collection → analysis → report contract described above. A Research automation has an off-by-default per-automation GitHub sync option; Quick periods have no report and never publish. Both shapes use the same execution path and JSON result envelope.
- **Separate approval.** Quick uses a locally derived single-answer step; Research uses a planner-generated goal/step template reviewed at creation. The approved template, shape, schedule, effective models/agents, materials and the immutable planning revision (objective plus optional expected result) are bound to the definition version and to each frozen period snapshot. Global model changes do not alter an enabled automation. Editing scope, plan, models, materials, agent, schedule or the objective/expected-result revision creates a new version and requires approval again; running periods keep their old snapshot. An explicit **Replan** plans the current request revision and binds the returned template to it; older periods retain their original revision. Retrying a failed, cancelled or interrupted period is a separate period command: it keeps that period's original approved snapshot, shape, reference time and finished steps, and never resumes a paused schedule. Resuming the schedule changes only future triggers and never retries history.
- **Planning save handoff.** Generate plan saves the reviewed draft before submitting one planner run. The wizard stays open while saving and planning; no second click is required. Back or opening another form before the draft save finishes cancels that waiting planning intent without discarding the saved draft. Retrying a failed save resumes only its matching request revision. Dispatch and request ownership must be durable before an external planner starts.
- **One occurrence = one period.** Each occurrence creates its own Goal, dependency steps, working directory, session and browser Space. A Research occurrence also creates its own internal Topic; a Quick occurrence has no Topic and keeps its one-step Goal directly under the period. Period ownership is recorded by persisted source relations (`automation_id`, `automation_occurrence_id`), not by title. The period stays out of the ordinary research list, task tree, progress list and task result readers. A Research internal Topic is eligible for automatic publication only when that automation's GitHub sync option is enabled; the shared repository and global automatic-publishing switch still apply. A Research automation that opts out of sync sends its completion summary directly without an online report URL. Published reports are grouped by origin under `research/` and `automations/` in the shared repository, with earlier root-level URLs preserved. A Quick period has no Topic or public URL, but its completed final report becomes a direct notification job on the same channel. Both automation shapes send only when the global notification service and the automation's own completion-notification option are enabled. Within each Goal, steps run in collection → analysis → report phase order; Goals run in approved order, so an earlier Goal finishes before the next Goal starts, and declared dependencies are an additional barrier. Every presentation surface uses the same eligibility result, so only the step whose own attempt failed is Blocked, downstream work is Waiting with its phase or prerequisite reason, and a queued period is waiting for an automation slot rather than the ordinary Research queue. A queued slot reason names the active periods holding the slots, and a failed step's status carries the saved diagnostic from its attempt. A paused definition does not pause an active period.
- **Latest activity.** A period's display key is its explicit retry request first, otherwise its first actual start, manual request, scheduled trigger or frozen reference time, with activity kind and ID breaking equal timestamps. The displayed label names the key in use. Across periods, the list, history and Automation results sort by that recorded timestamp, so a retry can remain below another period after a backward clock change. A retry keeps its occurrence ID and frozen reference/data window; it does not reinterpret those recorded times. Run start/end strings are not an activity source.
- **Explicit time context.** A scheduled occurrence uses its scheduled trigger as `reference_time`; a manual run uses the request time. Retries keep the same reference time and data window. The prompt states scheduled/actual UTC times, time zone, `reference_time` and a resolved previous-local-day window; “yesterday” is interpreted against that reference, not the actual start date. Business trading days are verified by the collection step and remain unresolved if unknown.
- **Catch-up.** The default **LatestOnly** setting runs the newest missed trigger when it is no later than the allowed delay; when that newest trigger is older than the delay it is skipped as expired. Older triggers are summarized by count and range rather than materialized, and no occurrence is created per interval. **SkipAll** skips every missed trigger and waits for the next future one; a collapsed missed range is recorded as a catch-up skip rather than separately evaluated as expired. Pausing and resuming never backfills the paused interval. **Run manually** creates one manual period and does not move the schedule cursor.
- **Limits.** One active occurrence and one unstarted occurrence per automation. Automation periods use their own concurrency pool (default 2, counting only running periods) and queue, so they neither consume research slots nor join the research Topic FIFO; research limits likewise never block an automation period. Only genuinely shared working folders, browser Spaces or sessions still serialize work. Automatic retries reuse the existing step retry budget. A total occurrence deadline starts at the first actual start and survives retries, restarts and sleep. Consecutive final failures pause automatic triggering until the user resolves them.
- **Same execution path as a manual run.** A scheduled period reuses the ordinary research pipeline: the same `prepare_run`, the agent selected in Settings (OpenCode or Codex today), the same working-directory rules and the same JSON output envelope. Quick tasks substitute the short-answer guidance for the long-report guidance; Research tasks keep the full report contract. Automations do not ship a second agent configuration or a project-local restricted profile. Unattended periods also declare that no one is watching and require recording an evidence gap instead of waiting for input when a source needs sign-in, a CAPTCHA or a browser handoff. Requesting email, publishing, trading, deletion or scripts at creation is rejected as input validation; that check is not a runtime capability boundary, and approved steps keep the selected agent's normal permissions.
- **Recovery.** Startup distinguishes a verified running session, completed result, a system-confirmed stopped or interrupted session, and an unknown state. A row that remains `Running` while no child process is active is reconciled to `Interrupted` and enters session verification instead of holding its task or colliding with a fresh run ID. Completed work imports idempotently. A system-confirmed stopped or interrupted session may re-enter bounded recovery or requeue the same period according to authorization. An explicit user cancellation is not automatically requeued: its stop intent suppresses recovery. Unknown states enter verification and block dispatch instead of replaying. Reports, sources, sessions, materials and dedupe keys are never removed by log cleanup.

Automations run only while the app is open and the computer is awake. Closing the window requests process termination through the normal shutdown path; it does not keep a daemon alive.

## 8. Enforcement and limitations

The application validates structured plans, required dependency relationships, research-result schemas, source-field requirements, material citation requirements and input freshness. Completed collection requires at least one source. These checks catch contract failures, not all unsupported claims.

Source truthfulness, independence, evidence coverage, faithful paraphrasing, reasoning quality, audience fit and main-body length primarily depend on model adherence to the prompts. There is no automatic factual certification, hard pagination enforcement, source-scoring system or guarantee that every produced report follows the writing rules perfectly.

Model substitutions do not change this policy. Assess a workflow change by evidence fidelity and reader usefulness, not by output length alone. Useful checks include whether a reader can find the answer quickly, trace material claims, see what remains uncertain and understand what would change the conclusion.

## 9. Keeping this document current

Update this document in the **same change set** whenever planning behavior, research prompts, evidence rules, result contracts, report presentation or publication semantics change. Do not postpone documentation until after a release.

For each relevant change:

1. Inspect the affected implementation and tests; describe actual behavior rather than intention alone.
2. Update the affected stage, implementation map and limitations as necessary.
3. Separate implemented behavior, prompt guidance and future proposals.
4. Recheck that collection/analysis retain full support and that only the final body has the default reading budget.
5. Verify relative links and examples; update the review date and add a short change-history entry.

This is a contributor maintenance rule, not a background synchronization service. Keep substantive policy here and link to it from other documentation instead of maintaining competing copies.

### Implementation map

| Area | Source |
| --- | --- |
| Request expansion, assumptions and temporal anchoring | [request_planning.rs](../src/request_planning.rs) |
| Research type, evidence planning, shared writing and final delivery guidance | [research.rs](../src/research.rs): `RESEARCH_TYPE_GUIDANCE`, `RESEARCH_PLAN_GUIDANCE`, `CLEAR_RESEARCH_WRITING_GUIDANCE`, `REPORT_DELIVERY_GUIDANCE`, `REPORT_ANSWER_GUIDANCE`, `REPORT_EDITORIAL_GUIDANCE` |
| Stage prompts, result parsing, material checks and dependency context | [research.rs](../src/research.rs) |
| Project-level planning entry point | [project_planning.rs](../src/project_planning.rs) |
| Report HTML generation | [report_html.rs](../src/report_html.rs) |
| Report visual presentation | [report assets](../assets/report/) |
| Publication state and exact-version verification | [report_publish.rs](../src/report_publish.rs) |
| Repository publication | [report_git.rs](../src/report_git.rs) |
| Automation definition, occurrence and approval state | [automation.rs](../src/automation.rs) |
| Automation schedule, preview, DST and catch-up arithmetic | [automation_schedule.rs](../src/automation_schedule.rs) |
| Automation dispatch, queue hand-off and recovery | [automation_runtime.rs](../src/automation_runtime.rs) |
| Automation template, snapshot and time-context injection | [automation_execution.rs](../src/automation_execution.rs) |
| Automation management interface | [automation_views.rs](../src/automation_views.rs) |

### Automatic model fallback

Settings can define one fallback agent/model pair shared by all research stages. It is a recovery setting, not a second primary model: an approved automation period, quick period or ordinary research run still starts with the selected primary agent and model. If a failed attempt reports a model availability problem, such as exhausted quota, rate limiting, overload, timeout, connection failure or a provider 5xx response, the next automatic retry switches to the fallback pair and clears the session so it does not resume a primary-model conversation. A validation or content failure does not switch models. The existing three-retry budget, 15-second delay, freshness checks, approval checks and concurrency rules remain in force, and later availability failures stay on the configured fallback. Request planning now uses the same fallback signal automatically after an availability failure; no second click is needed.

Every dispatched agent attempt also carries a one-hour hard deadline. Queued attempts that pass the deadline are not started, and running or recovering attempts are cancelled when it is reached. Automation periods use the same one-hour upper bound for their configured time limit, even when an older saved policy contains a larger value.

Request planning has one automatic fallback retry: when an understanding or goal-planning attempt fails because the primary model was unavailable, the app immediately starts one more attempt with the fallback pair. A failed fallback does not start another attempt. Project planning still uses the fallback only on the next explicitly started attempt. A validation or format failure still follows the existing one-shot repair rule with the original model.

### Editing, comments and Undo

Run submission may wait for durable admission before a process starts. A goal queue binds that receipt to its original goal, step and batch generation; pending admission is not a paused or failed step. Cancellation during admission retains a durable stop marker and retires the intent before removing that marker. A parked persistence or launch-confirmation obligation exposes **Retry dispatch** in the footer; retry resumes the retained operation rather than creating a new run. Attention feedback does not imply that an already durable run was unsaved. Runtime polling wakes for pending admission, live saves and material verification and stops when only explicit human confirmation or retry remains.

A run retry that arrives while an older command is still pending is retained as a typed, deduplicated intent and replayed from the current store after that command saves or is discarded. It never overwrites the earlier intent and is not treated as a launched attempt. The task panel says the retry is queued behind the pending change. A blocked step keeps **Retry step** disabled with its exact prerequisite reason; execution still revalidates every dependency before dispatch.

**Stop topic queue** cancels queued work and requests cancellation of active runs, but reports only a stop request until each active process reaches a terminal event; the success toast is promoted at that point. Stopping the queue also cancels paused-project recovery checks, so a late session inspection cannot import a result after the user stopped monitoring. Paused projects expose separate project and goal cancellation for recovery work, and a Recovering or admission-pending run keeps a Stop control because its external work may still be active. Automation period enqueue now returns an explicit queued, requeued, pending, already-active, skipped or failed outcome; **Resuming** is shown only when work actually entered the queue, while a pending durable receipt gets its own saving message.

Browser handoff presentation recognizes all current handoff log prefixes, so the handoff explanation appears whether the log was written as `[browser]`, `[browser-handoff]`, or by the legacy `[blocked]` path. No manual browser-launch control is exposed; the agent owns browser startup and the user only switches to the already-open Space.

Imported material copies are still being verified until attachment and its durable save complete. The intermediate message must not claim that those materials are already included in the next run. Native confirmation/reload acceptance is tracked separately in the review ledger.

Task metadata, stage changes and step reopen use prepared scoped edits where their live command path is enabled. They use the reviewed T21 impact preview where that save path is enabled; final T21 UI/history acceptance remains pending. Recorded comments remain execution inputs: they enter the prompt and both research signatures, so a persisted comment can withdraw goal approval and requires the reviewed impact before a durable write. Step reopen restores only a cancelled research step to In progress; it is not a whole-workspace snapshot replay. For those edits, scoped Undo restores only the changed fields, stage and recorded approval companion, preserves unrelated metadata and all run/log history, and conflicts when a newer owned field, approval or same-goal runtime event changed. Material add/remove task-edit QA passes at r27, but failed-material Undo, the changed-impact footer retry path, native Add Files, settings/context/archive command migration and removal of the remaining legacy whole-workspace snapshot path are not complete. Do not describe this as a full scoped Undo migration. Durable automation changes invalidate an incompatible legacy whole-workspace Undo entry rather than restoring schedules, occurrences or runtime history. Frozen automation-period inputs still reject direct metadata-exempt edits, comments and stage changes.

### Local durability and history reads

Incremental v4 workspaces write through one ordered background worker. A saved request, automation change or runtime status is shown as saved only after its exact generation is durable; a pending write stays visible as saving and retries without discarding newer edits. A form closes only when the same form instance and values are still open, so a late acknowledgement cannot close a reopened draft.

Report bodies are not loaded with startup history. The automation history page uses indexed keyset queries pinned to a commit watermark; a concurrent insert invalidates the sequence and restarts the page instead of skipping a row. Opening an automation period requests its saved final report and current step results on demand, including after an idle startup. A known but unloaded body is a loading state, not empty report content; missing bodies remain unavailable, and failed reads expose a report-specific retry. Only content-bearing validated results may be consumed by prompts or exports. A delayed reply never overwrites newer streaming or regenerated output, and a newer failed attempt cannot be represented by an older pending result.

If an application termination cannot wait for the worker, startup reapplies a typed recovery plan that preserves accepted group generations and the final unsubmitted tail. Plans from another workspace incarnation, with a generation gap, or with a mismatched durable receipt are not replayed; the database's newer durable state wins and the rejected plan is retained for inspection.

### Change history

- **2026-11-04:** Established the consolidated strategy from current planning and execution prompts, report rendering and publication behavior. Documented cross-stage clarity/fidelity, final-body reading limits, the Karpathy-inspired adaptation and the maintenance contract.

- **2026-11-04:** Added final-report-only editorial guidance for natural, explicit wording with evidence-preserving local edits. Recorded the Lieflat reference, licensing boundary and lack of an automated quality guarantee.

- **2026-11-04:** Documented request-plan regeneration before approval, atomic replacement with archived prior goals, and the distinction from replanning into a separate topic.

- **2026-11-09:** Documented scoped task metadata/stage/comment edits and step reopen: T21 impact confirmation, approval companions, frozen-period rejection, conditional inverse and preservation of historical run bytes.

- **2026-11-05:** Added the automation occurrence contract: separate approval snapshot, per-period time context, bounded catch-up, occurrence limits, recovery states, publication exclusion and the OpenCode-only unattended boundary. Runtime tool-denial and real-model smoke tests remain unverified.

- **2026-11-04:** Unified header planning actions around the topic lifecycle and changed the derived-topic indicator to a notebook-and-pen icon.

- **2026-11-04:** Prioritized natural, complete explanations and evidence fidelity over the default final-body length target. Added guidance to expand analytical shorthand, remove repetition rather than sentence structure, and retain key evidence and necessary qualifications in the body.

- **2026-11-04:** Added final-report regeneration with optional writing preferences, unchanged upstream research, input freshness checks and retained report history.

- **2026-11-06:** Removed the automation-only restricted agent profile and the build gate that blocked enabling. Scheduled periods now reuse the manual research execution path and the agent chosen in Settings; the schedule is the only difference from a manual run.

- **2026-11-06:** Added the Quick task short-answer contract. Quick periods keep the same execution path and JSON envelope but return the direct result, as-of time, a few links and material caveats without the long-report appendix, methodology or scenario sections. Research automations keep the full report contract.

- **2026-11-07:** Added the plain-answer and explicit-verdict contract for final reports: default general reader, answer-first opening, sub-question verdict table, directional answers with stated evidence strength, one qualification per point, and no coined slogan terminology or run mechanics in reader-facing prose. Reader-facing surfaces now replace the internal English evidence-gap marker with a localized notice. These remain prompt guidance and presentation changes, not a factual certification or deterministic tone validator.

- **2026-11-07:** Made a Topic's published URL permanent. Republishing changed report content now overwrites the existing page and keeps previously shared links working; earlier versions stay in Git history. Duplicate publication records created by the earlier per-version URL behavior collapse into the Topic's original pushed URL on its next publish.

- **2026-11-08:** Aligned the maintained documentation with current automation shapes, execution and publishing behavior; removed historical implementation snapshots and translated the remaining project documentation to English. The report system prompt is now the source of truth for the plain-answer and verdict contract.

- **2026-11-08:** Reconciled lifecycle wording with the target contracts: one three-step creation flow for Quick and Research, planner-generated Research templates bound to immutable request revisions, compact expanded automation history, LatestOnly catch-up with expiry versus SkipAll, separate Continue/Retry/Resume/Run-manually effects, and typed result quality, progress and freshness labels. Route and action details now live in the maintained [Route and action matrix](ROUTE_ACTION_MATRIX.md).

- **2026-11-09:** Corrected the SkipAll/expiry distinction, clarified that a Quick period keeps its one-step Goal without a Topic, and scoped the Undo description to the command paths that are actually enabled. Material task-edit QA now passes at r27, but remaining material paths, settings/context/archive command migration and final legacy-snapshot removal are still required; this document does not claim a completed whole-workspace Undo migration.

- **2026-11-12:** Made generated research content follow the requester's language. Planning no longer defaults to English, and every step must write its reader-facing prose, headings, tables and final report in the goal language even when the evidence is English.

- **2026-11-13:** Rebalanced final reports around reader conclusions. The main-body target increased to roughly 1,500–2,200 Chinese characters or 1,000–1,400 English words; appendices are optional, selective and normally no more than one third. Native readers and published HTML collapse recognized appendices and source lists after the answer, while copy and export remain complete.
- **2026-11-20:** Made automatic publication the default and added completion notifications with a durable outbox. Research automation Topics publish and notify with a public URL; Quick periods send the same summary directly without a URL. Automation results remain confined to automation history, and publication and notification state is documented separately from research completion.
- **2026-11-21:** Unified fallback routing across Research automations, Quick automations and ordinary research runs. The first availability failure now switches the next retry to the configured fallback after 15 seconds. Added a one-hour hard deadline for every agent attempt, with cancellation on expiry, and capped automation period time limits at one hour.
- **2026-11-22:** Added an off-by-default completion-notification option to each automation. Automation period messages now require both this task-level option and the global notification service; existing definitions stay silent until explicitly enabled.
- **2026-11-23:** Request understanding and goal planning now retry once with the configured fallback model when the first attempt fails for an availability reason such as exhausted quota. The fallback failure does not trigger another attempt, and validation failures keep the one-shot format-repair path.
- **2026-11-23:** Added an off-by-default, Research-only GitHub sync option to each automation. Publication of an automation period's final report now requires this task-level opt-in; the repository stays shared and reports are grouped under `research/` and `automations/` while legacy root URLs keep working. Research periods that opt out send their completion summary directly without a report URL.
- **2026-11-26:** Failed step and period reasons now surface the saved diagnostic from the attempt instead of a generic hint. Queued automation-slot status names the active periods holding the slots in task status, period details and the automation overview.
- **2026-11-26:** Stored runs left in `Running` after a lost completion event are reconciled to recovery candidates. A retained dispatch is treated as a normal waiting state with a green status and no longer pauses a topic queue with a start failure.

- **2026-11-28:** Removed the Todo stage and the separate Steps page. Goal approval and execution now start together from **Run goal** on the goal detail page. Goal status and topic moved into the header, the topic project into the goal body, and the right properties panel was removed.
- **2026-11-28:** Fixed the planned-goal startup transition so **Run goal** approval moves a Backlog goal into In progress before starting the queue, without treating manual Backlog withdrawal as approval. Run feedback now stays beside the goal execution controls instead of replacing the persistent footer status.
- **2026-11-30:** Upgraded ordinary Research execution state to persisted per-goal `GoalExecutionState` (`Idle`, `Active`, `Paused`, `Attention`) with multi-entry dispatch admission, cross-Topic concurrency (with strict intra-Topic FIFO serialization), steady failure isolation (running sibling steps finish while no new steps dispatch and the goal settles into `Attention`), restart-to-Paused settlement (`GoalPauseReason::Restarted`), direct file-backed event streams (`<workspace>/run-events/<run_id>.jsonl`) and workspace session leases (`<workspace>/session-leases/`) for detached OpenCode/Codex crash continuity, and a standalone version-gated startup migration (`src/legacy_execution_migration.rs`). See [Solution: Unified Execution State Machine](../solutions/SOLUTION_EXECUTION_STATE_MACHINE.md).
- **2026-11-30:** Streamlined OpenCode/Codex research prompts with structured sections, deduplicated writing/editorial rules, Collect-only Longbridge MCP injection, a 3–8 primary-source convergence budget for collection, explicit parser-aligned validation checklists (source cap, non-empty `published_at`, required attachment filenames), trailing unfenced JSON extraction after tool-turn narration, and collision-free file-backed `report_file` (`report-task-<id>.md`) delivery inside the run working directory.
- **2026-11-30:** Enforced a `1 Topic = 1 Goal` structural invariant (`parse_request_plan` requires exactly 1 goal; new-research composer creates 1:1 Topics automatically), bumped `execution_state_version` to `3` in `src/legacy_execution_migration.rs` to atomically split legacy multi-goal Topics into independent 1:1 Topics while preserving all steps/runs/results, collapsed the sidebar tree to 3 layers (`Project → Research → Steps`), aggregated Topic actions (`Replan`/`Regenerate`, `Publish report`, `Copy` origin link, and `Rename topic` / `Move to project…`) onto the Goal detail header/menu, and unified active/failed status indicators as colored dots with ripple animation (omitting dots for completed/idle items).
- **2026-11-30:** Added single-instance focus handoff using the PID stored in `workspace.lock` (a second launch activates the existing macOS window instead of failing with a workspace-lock error), moved `Publish report` onto the Final Report result header, consolidated `Version history` and `Replan` / `Regenerate` into the `…` action menus on both Result and Goal pages without navigating away, and converted `Original goal` / `Original task` inspection from Result pages into an overlay modal dismissed by Close, Escape, Back, or `⌘[`.
- **2026-12-08:** Research requests now accept attachments during intake and understanding review. Materials are persisted with the request, included in the request signature, passed read-only to the understanding/planner agent, and copied onto the resulting Goal when its plan is applied.
- **2026-12-09:** **Pause after this step** is now server-aware. In central server mode the control renders for a live goal-owned run and submits `GoalPause` instead of only dropping the goal from the local sequence set, because the server owns auto-advance. Server mutation handlers now run the Engine lock and Cloudflare D1 commit on the blocking pool, the bootstrap payload is cached by revision plus capabilities, and OpenCode/Codex capability probing resolves bare `PATH` names, bounds `--help` to two seconds, and invalidates its cache on an in-place CLI upgrade.

## Deferred result loading

For ordinary research, sidebar selection and Previous/Next navigation open a completed step's current result directly; a goal whose steps are all complete opens its final report. This applies from both task details and result readers, including after restart while report bodies are still lazy. The goal's step list does not show **Needs refresh** solely because a current saved result or its dependencies are awaiting body loading. Incomplete, busy, stale, or failed work keeps the task detail entry point. Explicit detail and breadcrumb actions remain available.

On restart, a current successful result may have its body loaded on demand. Explicit result navigation requests the body immediately and keeps the current page intact until the read completes. The title, selected task, and reader then change together. A newer navigation cancels the pending destination; its late body response may populate the store but cannot take over the page. Loading placeholders remain only for restored routes that have no prior page to retain. Failed reads expose a report-specific retry; only a completed read can establish that the saved body is empty. Completion labels, step counts and result navigation retain that result when its request signature and dependency run identities remain current. A lazy completed step is not queued again. Prompt construction, export and dependent execution still require hydrated content; a newer failed attempt or changed inputs must not inherit completion from an older success. Archived readers distinguish a saved result awaiting review from missing or invalid content. Validation remains strict until the result and required dependency bodies are available; an unopened body alone is not evidence that a saved result was lost.

Ordinary research queues hydrate saved result bodies for the current topic before checking dependencies or admitting new attempts. Loading keeps the queue active and resumes scheduling automatically; completed steps are reused without opening their reports. A body-read failure pauses the queue with a retry reason, and Continue retries the read. User pause and stop still prevent new execution after a pending read completes. Later topics are not hydrated ahead of their FIFO turn.

Archived report readers use history-aware freshness checks: archiving alone does not make a retained, signature-matched report stale or legacy. Lazy saved bodies remain pending content validation until loaded. This presentation rule does not permit execution, export, or dependent work to bypass strict result validation; changed research inputs still mark the retained report stale.

Automation Enable, Pause and Resume settle their user-facing completion only after the matching durable receipt. A pending lifecycle action rejects duplicate activation. Enable closes only its originating, unchanged wizard; newer unsaved edits and later navigation remain intact. A newly created Quick automation adopts its durable definition identity even when newer edits keep the form open, so the next save updates the same automation.


Planning ownership lookup uses explicit owner metadata or a request's recorded
planning-run ID first. Legacy unique-signature inference applies only to runs
without a research kind; collection, analysis, report and goal-planning input
signatures are not request-planning ownership keys. Ordinary result counts and
reader polling therefore do not serialize every request plan for every research
step. This does not relax result freshness or dependency validation.

Presentation status computation resolves automation ownership before doing
period eligibility checks; ordinary research never borrows automation admission
rules. Goal summaries and visible child rows share execution projections within
a semantic render cycle. Store changes, queue notifications and lazy-result
hydration invalidate these presentation caches. Execution/admission validation
remains uncached, and retry countdown explanations remain time-sensitive.

Archived research can be permanently deleted after confirmation. Deleting a goal removes its descendant tasks and saved attempts; deleting a topic also removes its planning requests and planning/understanding attempt history. When a goal deletion empties its archived topic, that topic and its remaining planning history are removed as well; a topic that still owns other tasks stays in place, and the Archive topic directory hides topics with no goals. Shared requests retain their surviving goal references, and copied topics survive deletion of their source topic. Local publication snapshots that may contain deleted reports are removed, while remote pages, exported files and original materials are not deleted. Running/recoverable work and surviving research dependencies block deletion. The confirmed scope is rechecked before saving; the durable completion clears Undo history so deleted data cannot be restored through Undo.
