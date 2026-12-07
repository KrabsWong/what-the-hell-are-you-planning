# Project rules for coding agents

Read `PRODUCT.md` and `DESIGN.md` before changing the interface. Keep implementation changes scoped to the user's request.

## Language: English only

- All app and repository content uses English only: interface strings (buttons, menus, labels, tooltips, placeholders, empty states, errors, notices), documentation (`README`, `USER_GUIDE`, `PRODUCT`, `DESIGN`, `docs/`), code comments and doc comments, test names and QA output, generated or exported content, and commit messages.
- Exceptions: user-authored data, quoted source text, and content the user explicitly asks to keep in another language. Never rewrite user data to satisfy this rule.
- Convert existing non-English content when touching that file; do not add new non-English paragraphs.
- Identifiers (variables, functions, files) are always English.

## Icons: Lucide only

- Find interface icons at https://lucide.dev/icons/. Check the icon's meaning, not just its shape. Prefer familiar task semantics; do not use Git icons for research planning.
- Follow `docs/specs/ICON_GUIDELINES.md` for selection, implementation, resource embedding, and verification. This applies to navigation, buttons, statuses, menus, onboarding, and exported report controls.
- Reuse the Lucide assets in the pinned `gpui-kit-assets` dependency through `gpui_kit::assets::IconName`. Do not add another icon library or use Unicode/emoji as interface icons.
- Every referenced icon must be embedded in `src/ui_assets.rs` via `AppIcons`, including icons used only while loading or handling errors. An enum compiling does not prove its asset is bundled.
- Use `controls::tool_icon` for icon-only actions, `Button::icon` for labeled actions, and `component::Icon` for passive indicators. Supply meaningful tooltips and accessible names for icon-only controls.
- Before finishing icon changes, run `python3 script/check_icons.py`, `cargo test --quiet`, and the relevant isolated UI QA. Check both light and dark screenshots. Do not restart the user's running app unless requested.
- Product branding, native macOS window controls, diagrams, mathematical notation, punctuation, keyboard shortcut labels, and user-authored content are not interface icons; preserve them.

## Maintained documentation

When changing research behavior, keep `docs/specs/RESEARCH_WORKFLOW_STRATEGY.md` consistent with the implementation. When changing icon conventions, update `docs/specs/ICON_GUIDELINES.md`.

## Solution documents

- Architecture and implementation proposals live in `docs/solutions/SOLUTION_<TOPIC>.md`. Behavioral specifications that must track the implementation stay in `docs/specs/` (for example `docs/specs/RESEARCH_WORKFLOW_STRATEGY.md`); cross-link the two instead of duplicating them.
- Every solution document uses this structure, in order: `Status` (with date), `Background`, `Goals / Non-goals`, `Design`, `Interface contract`, `Deployment and configuration`, `Rollout plan`, `Risks and boundaries`, `Update log`. Include a Mermaid diagram when topology or a call sequence matters; add images only when they carry information text cannot.
- Keep a solution document current: when the implementation changes, edit the same document and append a dated entry to its `Update log`. Do not create a second document to revise the same solution.
- The English-only rule applies to `docs/` as well.
