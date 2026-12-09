use rebon_tool::{ExecutionSurface, PromptProfile, Tool, Toolset, INVOKE_DEFERRED_TOOL_NAME};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolExposure {
    Eager,
    Deferred,
    Hidden,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BuiltinToolExposurePolicy {
    /// Which room the agent is in. Carried on the policy rather than read
    /// from the global at each decision so the table below is a pure
    /// function of (tool, surface) — testable, and ready for the day a
    /// process hosts one of each.
    surface: ExecutionSurface,
    /// Which prompt surface the process sends. The lean profile keeps the
    /// rarely used planning tools out of every request; the legacy profile
    /// is the table as it stood before.
    profile: PromptProfile,
    /// Which file tools the session leads with. The shell-first set keeps
    /// the dedicated read, search and write tools behind ToolSearch.
    toolset: Toolset,
}

impl BuiltinToolExposurePolicy {
    pub(crate) fn default_coding_agent() -> Self {
        Self::for_surface(rebon_tool::execution_surface())
    }

    pub(crate) fn for_surface(surface: ExecutionSurface) -> Self {
        Self::new(surface, PromptProfile::current(), Toolset::current())
    }

    pub(crate) fn new(surface: ExecutionSurface, profile: PromptProfile, toolset: Toolset) -> Self {
        Self {
            surface,
            profile,
            toolset,
        }
    }

    /// This table for a session that cannot run Bash: the shell-first set
    /// would leave it no way to read at all, so it keeps the file tools.
    pub(crate) fn without_shell(self) -> Self {
        Self {
            toolset: Toolset::Files,
            ..self
        }
    }

    pub(crate) fn is_shell_toolset(&self) -> bool {
        !self.profile.is_legacy() && self.toolset.is_shell()
    }

    pub(crate) fn exposure_for(&self, tool: &dyn Tool) -> ToolExposure {
        if !tool.is_enabled() {
            return ToolExposure::Hidden;
        }

        let id = tool.id();
        let name = id.as_str();
        if self.surface.is_unattended() && unattended_dead_end(name) {
            return ToolExposure::Hidden;
        }

        if !self.profile.is_legacy() {
            match name {
                // A plan the user must approve before any code is written is
                // the exception; the tool stays one ToolSearch away.
                // Multi-replacement edits are an Edit convenience and are
                // found the same way.
                "EnterPlanMode" | "MultiEdit" => return ToolExposure::Deferred,
                // The ledger answers only inside an /ultraplan run, and that
                // run's execution policy promotes it back
                // (`is_eager_promotion`).
                "PlanLedger" => return ToolExposure::Hidden,
                // The shell-first set reads and searches with Bash and
                // changes files with Edit; Read stays one ToolSearch away
                // for images, PDFs and notebooks.
                "Read" | "Write" | "Glob" | "Grep" if self.toolset.is_shell() => {
                    return ToolExposure::Deferred
                }
                _ => {}
            }
        }

        match name {
            name if name == INVOKE_DEFERRED_TOOL_NAME => ToolExposure::Eager,
            "ToolSearch" | "Read" | "Glob" | "Grep" | "Edit" | "Write" | "MultiEdit" | "Bash"
            | "ShellOutput" | "ShellStop" | "Skill" | "Agent" | "TaskCreate" | "TaskGet"
            | "TaskList" | "TaskUpdate" | "AskUserQuestion" | "EscalateQuestion"
            | "ResolveEscalation" | "EnterPlanMode" | "ExitPlanMode" => ToolExposure::Eager,
            // PlanLedger is the ultraplan ledger and answers
            // "only available while an /ultraplan execution policy is
            // active" to everyone else. It used to reach Eager through
            // the `_` arm below by accident — nothing declared it, and
            // the trait default says do not defer. Named here so that
            // accident is a decision: eager where a plan run can start,
            // hidden where one cannot (see `unattended_dead_end`).
            "PlanLedger" => ToolExposure::Eager,

            // SaveMemory is eager because deferring it starved memory. A
            // model reaches for a tool it can see; one it must first look
            // up with ToolSearch it saved through almost never. And the
            // memory prompt section offers the tool only to a turn that
            // carries it, so a deferred SaveMemory also told every session
            // with Write/Edit to hand-edit memory files instead.
            "SaveMemory" => ToolExposure::Eager,

            // NotebookEdit only applies to .ipynb files, which most
            // sessions never touch — it stays discoverable via ToolSearch
            // rather than costing every session its schema.
            // Profiles are a low-frequency decision about the user's own
            // setup. The model reaches them through ToolSearch rather than
            // carrying two schemas in every session's prompt.
            name if name == rebon_tool::NOTEBOOK_EDIT_TOOL_NAME => ToolExposure::Deferred,
            "Workflow" | "StructuredOutput" | "ProfileSwitch" | "ProfileSave" => {
                ToolExposure::Deferred
            }

            // PowerShell is eager wherever it is a shell the model is expected
            // to reach for: whenever the user selected it (or selected both),
            // and on Windows, where it is the native shell. Elsewhere under
            // `auto` it stays registered but discoverable through ToolSearch,
            // so a Linux session does not carry its schema for nothing.
            "PowerShell" => {
                let selected = matches!(
                    rebon_tool::shell_tool_preference(),
                    rebon_tool::ShellToolPreference::PowerShell
                        | rebon_tool::ShellToolPreference::Both
                );
                if selected || cfg!(windows) {
                    ToolExposure::Eager
                } else {
                    ToolExposure::Deferred
                }
            }

            // `ListPeers` only finds a session for `SendMessage` to reach, so it
            // is loaded with it rather than sent in every session's tool list.
            "Mcp" | "Monitor" | "SendMessage" | "ListPeers" | "CronCreate" | "CronList"
            | "CronDelete" | "ScheduleWakeup" | "Sleep" | "TeamCreate" | "TeamDelete"
            | "WebSearch" | "WebFetch" => ToolExposure::Deferred,

            name if name.starts_with("mcp__") => {
                if tool.should_defer() {
                    ToolExposure::Deferred
                } else {
                    ToolExposure::Eager
                }
            }

            // Preserve TodoWrite's legacy feature flag and defer switch exactly.
            "TodoWrite" => {
                if tool.should_defer() {
                    ToolExposure::Deferred
                } else {
                    ToolExposure::Eager
                }
            }

            // Compatibility fallback for non-builtin/unknown tools.
            _ => {
                if tool.should_defer() {
                    ToolExposure::Deferred
                } else {
                    ToolExposure::Eager
                }
            }
        }
    }

    pub(crate) fn is_eager(&self, tool: &dyn Tool) -> bool {
        self.exposure_for(tool) == ToolExposure::Eager
    }

    pub(crate) fn is_deferred(&self, tool: &dyn Tool) -> bool {
        self.exposure_for(tool) == ToolExposure::Deferred
    }
}

/// Tools that cannot succeed when nobody is watching, and are therefore
/// not shown at all in [`rebon_tool::ExecutionSurface::Unattended`].
///
/// Every name here was measured failing on Terminal-Bench 4.0 r1,
/// and each fails for its own reason:
///
/// - `EnterPlanMode` / `ExitPlanMode`: nobody can approve a plan, so
///   `ExitPlanMode` falls to the unattended approver, which prefers the
///   `yes_auto` option — and that choice lands in the session record and
///   really does drive permission resolution. 27 of 27 trials escalated
///   themselves into auto mode this way, then lost 22 calls to the
///   classifier's fail-closed rule. Not exposing plan mode severs the
///   chain at step 3, before the escalation exists to be undone.
/// - `AskUserQuestion`: `requires_permission_broker_response` forces an
///   Ask in *every* mode, `bypassPermissions` included, so there is no
///   configuration in which this returns an answer here. 6 calls, 0
///   answers — and the model reached for it precisely *after* being
///   refused, which is the right instinct into a dead end.
/// - `PlanLedger`: refuses unless an ultraplan execution policy is
///   running, and unattended runs do not start one. 4 calls, 0 successes.
/// - `Workflow`: spawns a fleet of sub-agents, and unattended sessions
///   are built with `sub_agents_enabled: false`. 1 call, 0 successes.
///
/// `run_code` belongs to the same list by symptom, but not by mechanism:
/// it fails wherever the `rebon-verve` runner it runs on is not reachable,
/// attended or not, so it is gated in `RunCodeTool::is_enabled` instead —
/// the check that already runs first here.
fn unattended_dead_end(name: &str) -> bool {
    matches!(
        name,
        "EnterPlanMode" | "ExitPlanMode" | "AskUserQuestion" | "PlanLedger" | "Workflow"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use rebon_tool::ToolContext;
    use rebon_tools_core::{ToolId, ToolInputSchema, ToolResult};
    use serde_json::{json, Value};

    /// A tool that is nothing but its name — which is all the exposure
    /// table ever looks at.
    struct NamedTool(&'static str);

    #[async_trait]
    impl Tool for NamedTool {
        fn id(&self) -> ToolId {
            ToolId::new(self.0)
        }

        fn description(&self) -> &str {
            "stub"
        }

        fn input_schema(&self) -> ToolInputSchema {
            json!({ "type": "object" })
        }

        async fn call(&self, _input: Value, _context: &ToolContext) -> ToolResult<Value> {
            Ok(Value::Null)
        }
    }

    fn exposure(surface: ExecutionSurface, name: &'static str) -> ToolExposure {
        BuiltinToolExposurePolicy::new(surface, PromptProfile::Legacy, Toolset::Files)
            .exposure_for(&NamedTool(name))
    }

    fn lean_exposure(surface: ExecutionSurface, name: &'static str) -> ToolExposure {
        BuiltinToolExposurePolicy::new(surface, PromptProfile::Lean, Toolset::Files)
            .exposure_for(&NamedTool(name))
    }

    fn shell_exposure(
        surface: ExecutionSurface,
        profile: PromptProfile,
        name: &'static str,
    ) -> ToolExposure {
        BuiltinToolExposurePolicy::new(surface, profile, Toolset::Shell)
            .exposure_for(&NamedTool(name))
    }

    /// Every tool that is not a file reader, searcher or writer.
    const NON_FILE_TOOLS: &[&str] = &[
        "Bash",
        "Edit",
        "ToolSearch",
        "ShellOutput",
        "ShellStop",
        "Skill",
        "Agent",
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskUpdate",
        "AskUserQuestion",
        "ExitPlanMode",
        "EnterPlanMode",
        "SaveMemory",
        "ReadMemory",
        "WebFetch",
        "Workflow",
        "NotebookEdit",
        "SomeFuturePluginTool",
    ];

    /// The shell-first set defers exactly the dedicated read, search and
    /// write tools (MultiEdit is deferred on the lean profile already) and
    /// leaves every other tool where the file-tool set puts it.
    #[test]
    fn the_shell_toolset_defers_only_the_file_read_search_and_write_tools() {
        for surface in [ExecutionSurface::Interactive, ExecutionSurface::Unattended] {
            for name in ["Read", "Write", "Glob", "Grep", "MultiEdit"] {
                assert_eq!(
                    lean_exposure(surface, name) == ToolExposure::Deferred,
                    name == "MultiEdit",
                    "{name} standard"
                );
                assert_eq!(
                    shell_exposure(surface, PromptProfile::Lean, name),
                    ToolExposure::Deferred,
                    "{name} shell"
                );
            }
            for name in NON_FILE_TOOLS {
                assert_eq!(
                    shell_exposure(surface, PromptProfile::Lean, name),
                    lean_exposure(surface, name),
                    "{name}"
                );
            }
            assert_eq!(
                shell_exposure(surface, PromptProfile::Lean, "Bash"),
                ToolExposure::Eager
            );
            assert_eq!(
                shell_exposure(surface, PromptProfile::Lean, "Edit"),
                ToolExposure::Eager
            );
        }
    }

    /// The legacy profile restores the old surface whole, so the shell-first
    /// set changes nothing under it.
    #[test]
    fn the_legacy_profile_ignores_the_shell_toolset() {
        for name in ["Read", "Write", "Glob", "Grep", "MultiEdit", "Bash", "Edit"] {
            assert_eq!(
                shell_exposure(ExecutionSurface::Interactive, PromptProfile::Legacy, name),
                exposure(ExecutionSurface::Interactive, name),
                "{name}"
            );
        }
    }

    /// The lean profile defers the opt-in planning entry and MultiEdit and
    /// hides the ultraplan ledger outside a run; everything else matches the
    /// legacy table, and the unattended dead ends stay hidden.
    #[test]
    fn the_lean_profile_moves_only_the_rarely_used_planning_tools() {
        let surface = ExecutionSurface::Interactive;
        assert_eq!(
            lean_exposure(surface, "EnterPlanMode"),
            ToolExposure::Deferred
        );
        assert_eq!(lean_exposure(surface, "MultiEdit"), ToolExposure::Deferred);
        assert_eq!(lean_exposure(surface, "PlanLedger"), ToolExposure::Hidden);
        assert_eq!(lean_exposure(surface, "ExitPlanMode"), ToolExposure::Eager);
        for name in [
            "Read",
            "Edit",
            "Write",
            "Bash",
            "Agent",
            "SaveMemory",
            "WebFetch",
            "Workflow",
        ] {
            assert_eq!(
                lean_exposure(surface, name),
                exposure(surface, name),
                "{name}"
            );
        }
        for name in ["EnterPlanMode", "PlanLedger"] {
            assert_eq!(
                lean_exposure(ExecutionSurface::Unattended, name),
                ToolExposure::Hidden,
                "{name}"
            );
        }
    }

    /// The 13 calls that could not have succeeded, plus
    /// the plan-mode pair whose approval nobody was there to give.
    #[test]
    fn unattended_hides_the_tools_that_have_no_one_to_answer_them() {
        for name in [
            "EnterPlanMode",
            "ExitPlanMode",
            "AskUserQuestion",
            "PlanLedger",
            "Workflow",
        ] {
            assert_eq!(
                exposure(ExecutionSurface::Unattended, name),
                ToolExposure::Hidden,
                "{name} is a dead end when nobody is watching"
            );
        }
    }

    /// The same names are how an attended session works, so hiding them
    /// there would be the worse mistake.
    #[test]
    fn interactive_keeps_every_one_of_them() {
        for name in [
            "EnterPlanMode",
            "ExitPlanMode",
            "AskUserQuestion",
            "PlanLedger",
        ] {
            assert_eq!(
                exposure(ExecutionSurface::Interactive, name),
                ToolExposure::Eager,
                "{name} is how an attended session asks"
            );
        }
        assert_eq!(
            exposure(ExecutionSurface::Interactive, "Workflow"),
            ToolExposure::Deferred
        );
    }

    /// Hiding is narrow: the surface changes nothing for the tools that
    /// work the same in an empty room.
    #[test]
    fn the_working_tools_are_untouched_by_the_surface() {
        for name in ["Bash", "Read", "Edit", "ToolSearch", "Skill"] {
            assert_eq!(
                exposure(ExecutionSurface::Unattended, name),
                exposure(ExecutionSurface::Interactive, name),
                "{name} does not depend on anyone being there"
            );
        }
        assert_eq!(
            exposure(ExecutionSurface::Unattended, "Bash"),
            ToolExposure::Eager
        );
        assert_eq!(
            exposure(ExecutionSurface::Unattended, "WebSearch"),
            ToolExposure::Deferred
        );
    }

    /// `PlanLedger` used to land on Eager through the unknown-tool arm,
    /// which meant nothing had decided it. Now it is named — and the
    /// unknown-tool arm still answers for names nobody has heard of.
    #[test]
    fn an_unknown_tool_still_falls_through_to_eager() {
        assert_eq!(
            exposure(ExecutionSurface::Interactive, "SomeFuturePluginTool"),
            ToolExposure::Eager
        );
        assert_eq!(
            exposure(ExecutionSurface::Unattended, "SomeFuturePluginTool"),
            ToolExposure::Eager
        );
    }

    /// The memory pair is direct, not deferred: the router consults both in
    /// the same turn it decides something, and a ToolSearch round trip in
    /// between is the difference between memory being used and being
    /// skipped. It is why `InvokeDeferredTool` refuses `ReadMemory` — that
    /// refusal is this table's answer, not a missing registration.
    #[test]
    fn the_memory_tools_are_direct_on_every_surface() {
        for surface in [ExecutionSurface::Interactive, ExecutionSurface::Unattended] {
            for name in ["ReadMemory", "SaveMemory"] {
                assert_eq!(
                    exposure(surface, name),
                    ToolExposure::Eager,
                    "{name} must reach the model without a discovery round trip"
                );
            }
        }
    }
}
