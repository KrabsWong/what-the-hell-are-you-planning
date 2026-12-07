//! Collection-runtime prompt assembly shared by desktop and server runs.
//!
//! The caller decides which collection runtime is available and supplies the
//! runtime-specific instruction text. The desktop keeps its browser-capability
//! guidance; a server passes `allow_browser = false` so `ego` instructions are
//! never injected, and `allow_model_native_search = true` so a missing local
//! search MCP does not emit the desktop-only "COLLECTION RUNTIME UNAVAILABLE"
//! warning.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectionRuntime {
    Search,
    Browser,
    Unavailable,
}

#[derive(Clone, Copy, Debug)]
pub struct ResearchPromptContext<'a> {
    pub agent: &'a str,
    pub allow_browser: bool,
    pub allow_model_native_search: bool,
    pub allow_external_actions: bool,
    /// Instruction block for the configured search MCP, when available.
    pub search_instructions: Option<&'a str>,
    /// Instruction block for `ego(lite)`, when a browser is available.
    pub browser_instructions: Option<&'a str>,
}

/// Append collection guidance to a research prompt.
///
/// Returns an error only when the caller selected [`CollectionRuntime::Browser`]
/// with `allow_browser = true` but did not supply browser instructions.
pub fn append_collection_prompt(
    prompt: &mut String,
    runtime: CollectionRuntime,
    context: &ResearchPromptContext<'_>,
) -> Result<(), String> {
    match runtime {
        CollectionRuntime::Search => {
            if let Some(instructions) = context.search_instructions
                && context.allow_model_native_search
            {
                prompt.push_str(instructions);
            }
            if context.allow_browser {
                prompt.push_str("\nBROWSER CAPABILITY AVAILABLE: A local ego(lite) browser is enabled as an advanced capability. Use search and fetch for ordinary evidence; escalate to the browser only when a source genuinely requires a signed-in session, verification, interactive navigation or human review. Never log in with credentials or submit purchases or orders. On a browser permission prompt or Space handoff, return partial with blocker browser_handoff and wait for explicit confirmation; never bypass it with another browser or background fetching. If browser evidence is unavailable, record the gap and continue.");
                if context.allow_external_actions {
                    prompt.push_str(" When the task instructions explicitly authorize browser modifications (such as organizing lists or updating items), you may use ego(lite) to execute and verify those authorized changes.");
                }
                prompt.push('\n');
                if context.agent == "Codex" {
                    prompt.push_str("\nCODEX BROWSER TRANSPORT: planning_ego is a shell-independent MCP bridge; use its guide and run tools for browser scripts instead of invoking ego-browser from the shell or changing sandbox settings. planning_search remains the default for collection.\n");
                }
            } else if context.agent == "Codex" {
                prompt.push_str("\nCODEX SEARCH TRANSPORT: Use only the planning_search MCP tools. Ignore any browser instructions from older sessions; the browser capability is disabled for this workspace. If the search bridge is unavailable, report that specific blocker.\n");
            }
        }
        CollectionRuntime::Browser => {
            if context.allow_browser {
                let instructions = context.browser_instructions.ok_or(
                    "Browser instructions are required when the browser runtime is enabled.",
                )?;
                prompt.push_str(instructions);
                if context.allow_external_actions {
                    prompt.push_str("When the task instructions explicitly authorize browser modifications (such as organizing lists or updating items), you may use ego(lite) to execute and verify those authorized changes.\n");
                }
                if context.agent == "Codex" {
                    prompt.push_str("\nCODEX BROWSER TRANSPORT: Use the planning_ego MCP server's guide tool to read the full installed browser guide, then its run tool for browser scripts. This replaces the shell-based ego-browser invocation described above and in older session messages. Codex shell sandbox cannot connect to the macOS browser service. Pass JavaScript directly as the script argument; do not invoke ego-browser through shell, request Full Access, or change sandbox settings. All Space ownership, user handoff and access restrictions above still apply. If the bridge is unavailable, report that specific blocker.\n");
                }
            } else if context.allow_model_native_search {
                if let Some(instructions) = context.search_instructions {
                    prompt.push_str(instructions);
                }
            }
        }
        CollectionRuntime::Unavailable => {
            if !context.allow_model_native_search {
                prompt.push_str("\nCOLLECTION RUNTIME UNAVAILABLE: The search MCP is not installed at the configured path and the ego(lite) browser capability is not enabled. Do not use a browser or any background fetching. Continue with the supplied materials and existing evidence, record this as an evidence gap, and return partial results with explicit gaps rather than fabricating sources. The user can set up the search runtime or enable the ego(lite) capability in Settings.\n");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(
        allow_browser: bool,
        allow_model_native_search: bool,
        search: Option<&'a str>,
        browser: Option<&'a str>,
    ) -> ResearchPromptContext<'a> {
        ResearchPromptContext {
            agent: "Codex",
            allow_browser,
            allow_model_native_search,
            allow_external_actions: true,
            search_instructions: search,
            browser_instructions: browser,
        }
    }

    #[test]
    fn server_unavailable_runtime_omits_the_desktop_warning() {
        let mut prompt = String::new();
        append_collection_prompt(
            &mut prompt,
            CollectionRuntime::Unavailable,
            &context(false, true, None, None),
        )
        .unwrap();
        assert!(!prompt.contains("COLLECTION RUNTIME UNAVAILABLE"));
        assert!(prompt.is_empty());
    }

    #[test]
    fn desktop_unavailable_runtime_keeps_the_warning() {
        let mut prompt = String::new();
        append_collection_prompt(
            &mut prompt,
            CollectionRuntime::Unavailable,
            &context(false, false, None, None),
        )
        .unwrap();
        assert!(prompt.contains("COLLECTION RUNTIME UNAVAILABLE"));
    }

    #[test]
    fn server_browser_runtime_never_injects_ego_instructions() {
        let mut prompt = String::new();
        append_collection_prompt(
            &mut prompt,
            CollectionRuntime::Browser,
            &context(false, true, Some("SEARCH"), Some("EGO SHOULD NOT APPEAR")),
        )
        .unwrap();
        assert!(!prompt.contains("EGO SHOULD NOT APPEAR"));
        assert!(prompt.contains("SEARCH"));
    }

    #[test]
    fn desktop_browser_runtime_injects_ego_instructions() {
        let mut prompt = String::new();
        append_collection_prompt(
            &mut prompt,
            CollectionRuntime::Browser,
            &context(true, true, Some("SEARCH"), Some("EGO")),
        )
        .unwrap();
        assert!(prompt.starts_with("EGO"));
    }

    #[test]
    fn browser_runtime_requires_instructions_when_enabled() {
        let mut prompt = String::new();
        assert!(
            append_collection_prompt(
                &mut prompt,
                CollectionRuntime::Browser,
                &context(true, true, None, None),
            )
            .is_err()
        );
    }
}
