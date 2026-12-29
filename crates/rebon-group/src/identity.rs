//! Which session a group server belongs to.
//!
//! An agent starts its MCP servers as child processes, and most agents put
//! their session id in the environment those children inherit. That is the
//! first answer and usually the only one needed (RFC-0009 §5):
//!
//! - Rebon sets `REBON_SESSION_ID` when a session starts or resumes.
//! - Claude Code sets `CLAUDE_CODE_SESSION_ID` (and `CLAUDE_PID`, its pid).
//! - Grok Build sets `GROK_SESSION_ID`.
//!
//! Codex scrubs its servers' environment instead and names the thread on
//! each call ([`from_call_meta`]). DeepSeek Harness strips every `DSH_*`
//! variable from its MCP children and sends nothing on the call, so a dsh
//! session says who it is on `group_join`.
//!
//! A process can carry more than one of them: Rebon started from Claude
//! Code's shell inherits Claude Code's variables and adds its own, and the
//! other way round. The server's parent process decides then — it is the
//! agent that started this server. When that cannot be told either, the
//! agent says who it is by passing its session id to `group_join`.
//!
//! One known gap: a server started before the agent switched sessions
//! (`/clear`, a resume inside the same process) still carries the old id.

use std::collections::HashMap;

/// The agent programs a member can be. Open-ended: an agent this table does
/// not know joins under the name it gives.
pub struct AgentKind;

impl AgentKind {
    pub const REBON: &'static str = "rebon";
    pub const CLAUDE_CODE: &'static str = "claude-code";
    pub const CODEX: &'static str = "codex";
    pub const ANTIGRAVITY: &'static str = "antigravity";
    pub const GROK: &'static str = "grok";
    pub const OPENCODE: &'static str = "opencode";
    /// DeepSeek Harness.
    pub const DSH: &'static str = "dsh";
    pub const PI: &'static str = "pi";
    pub const ZCODE: &'static str = "zcode";
    pub const GEMINI_CLI: &'static str = "gemini-cli";
    pub const QWEN_CODE: &'static str = "qwen-code";
    pub const KIMI_CLI: &'static str = "kimi-cli";
    pub const AMP: &'static str = "amp";
    pub const CURSOR_AGENT: &'static str = "cursor-agent";
    pub const CRUSH: &'static str = "crush";

    pub const KNOWN: &'static [&'static str] = &[
        Self::REBON,
        Self::CLAUDE_CODE,
        Self::CODEX,
        Self::ANTIGRAVITY,
        Self::GROK,
        Self::OPENCODE,
        Self::DSH,
        Self::PI,
        Self::ZCODE,
        Self::GEMINI_CLI,
        Self::QWEN_CODE,
        Self::KIMI_CLI,
        Self::AMP,
        Self::CURSOR_AGENT,
        Self::CRUSH,
    ];
}

/// The session a server serves: which program, and its session id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub agent: String,
    pub session_id: String,
}

impl Caller {
    pub fn key(&self) -> crate::model::MemberKey {
        crate::model::MemberKey {
            agent: self.agent.clone(),
            session_id: self.session_id.clone(),
        }
    }
}

/// An environment variable that names the session of the agent that set it.
struct SessionVar {
    agent: &'static str,
    var: &'static str,
    /// Lowercase fragments of the agent's executable name, for telling it
    /// apart from another agent in the ancestry.
    image: &'static [&'static str],
}

/// The agents whose session variable is known. Order breaks a tie nothing
/// else can: the first listed wins.
const SESSION_VARS: &[SessionVar] = &[
    SessionVar {
        agent: AgentKind::REBON,
        var: "REBON_SESSION_ID",
        image: &["rebon"],
    },
    SessionVar {
        agent: AgentKind::CLAUDE_CODE,
        var: "CLAUDE_CODE_SESSION_ID",
        image: &["claude"],
    },
    SessionVar {
        agent: AgentKind::PI,
        var: "PI_SESSION_ID",
        image: &["pi"],
    },
    SessionVar {
        agent: AgentKind::GEMINI_CLI,
        var: "GEMINI_SESSION_ID",
        image: &["gemini"],
    },
    SessionVar {
        agent: AgentKind::QWEN_CODE,
        var: "QWEN_CODE_SESSION_ID",
        image: &["qwen"],
    },
    // Grok Build gives its stdio MCP servers the session id and strips a
    // spoofed one (xai-grok-mcp `servers.rs`).
    SessionVar {
        agent: AgentKind::GROK,
        var: "GROK_SESSION_ID",
        image: &["grok"],
    },
];

/// The session a tool call says it comes from, when the agent puts it on the
/// call rather than in the environment. Codex scrubs its MCP servers'
/// environment but sends `_meta["x-codex-turn-metadata"]` on every
/// `tools/call` (codex-rs `core/src/mcp_tool_call.rs`). Its `session_id` is
/// what Codex's hooks are given too, so a member found here is the one a
/// hook finds; a sub-agent's thread shares its parent's session. Qwen Code's
/// stdio clients can send `qwen-code/invocation` version 1 with `sessionId`.
pub fn from_call_meta(meta: &serde_json::Value) -> Option<Caller> {
    let (agent, id) = if let Some(codex) = meta.get("x-codex-turn-metadata") {
        (
            AgentKind::CODEX,
            ["session_id", "thread_id"]
                .iter()
                .find_map(|key| codex.get(*key).and_then(serde_json::Value::as_str))?,
        )
    } else {
        let qwen = meta.get("qwen-code/invocation")?;
        if qwen.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
            return None;
        }
        (
            AgentKind::QWEN_CODE,
            qwen.get("sessionId").and_then(serde_json::Value::as_str)?,
        )
    };
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    Some(Caller {
        agent: agent.to_string(),
        session_id: id.to_string(),
    })
}

/// The process that started this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parent {
    pub pid: u32,
    /// The executable's file name, e.g. `claude.exe`.
    pub image: String,
}

/// Who this process serves, from its own environment and parent.
pub fn detect() -> Option<Caller> {
    let env: HashMap<String, String> = std::env::vars().collect();
    resolve(&env, parent_process().as_ref())
}

/// [`detect`] over a given environment and parent, for tests and for hosts
/// that know better than the process environment. `REBON_GROUP_AGENT` limits
/// detection to the configured host so a nested CLI cannot inherit its
/// launching agent's identity.
pub fn resolve(env: &HashMap<String, String>, parent: Option<&Parent>) -> Option<Caller> {
    let expected = env.get("REBON_GROUP_AGENT").map(|agent| agent.trim());
    let present: Vec<(&SessionVar, &str)> = SESSION_VARS
        .iter()
        .filter(|known| expected.is_none_or(|agent| known.agent == agent))
        .filter_map(|known| {
            env.get(known.var)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .map(|value| (known, value))
        })
        .collect();
    let pick = match present.as_slice() {
        [] => return None,
        [only] => *only,
        several => parent
            .and_then(|parent| by_parent(several, parent, env))
            .unwrap_or(several[0]),
    };
    Some(Caller {
        agent: pick.0.agent.to_string(),
        session_id: pick.1.to_string(),
    })
}

/// The candidate whose program is the parent: by executable name, else — for
/// Claude Code, which records its pid — by pid.
fn by_parent<'a>(
    candidates: &[(&'a SessionVar, &'a str)],
    parent: &Parent,
    env: &HashMap<String, String>,
) -> Option<(&'a SessionVar, &'a str)> {
    let image = parent.image.to_lowercase();
    candidates
        .iter()
        .find(|(known, _)| known.image.iter().any(|fragment| image.contains(fragment)))
        .or_else(|| {
            let claude_pid = env.get("CLAUDE_PID")?.trim().parse::<u32>().ok()?;
            (claude_pid == parent.pid)
                .then(|| {
                    candidates
                        .iter()
                        .find(|(known, _)| known.agent == AgentKind::CLAUDE_CODE)
                })
                .flatten()
        })
        .copied()
}

/// This process's parent, when the platform will say.
pub fn parent_process() -> Option<Parent> {
    platform::parent_process()
}

#[cfg(unix)]
mod platform {
    use super::Parent;

    pub(super) fn parent_process() -> Option<Parent> {
        let pid = std::os::unix::process::parent_id();
        let image = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|name| name.trim().to_string())
            .unwrap_or_default();
        Some(Parent { pid, image })
    }
}

#[cfg(windows)]
mod platform {
    use super::Parent;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    /// Walks a process snapshot twice over: once for this process's entry,
    /// which names the parent, and the parent's, which names its image.
    pub(super) fn parent_process() -> Option<Parent> {
        let processes = snapshot()?;
        let me = std::process::id();
        let parent_pid = processes.iter().find(|(pid, _, _)| *pid == me)?.1;
        let image = processes
            .iter()
            .find(|(pid, _, _)| *pid == parent_pid)
            .map(|(_, _, image)| image.clone())
            .unwrap_or_default();
        Some(Parent {
            pid: parent_pid,
            image,
        })
    }

    /// (pid, parent pid, image name) for every process.
    fn snapshot() -> Option<Vec<(u32, u32, String)>> {
        // SAFETY: a process snapshot takes no pointers; the handle is checked
        // and closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: PROCESSENTRY32W is plain data; dwSize tells the API how
        // much of it may be written, and the handle stays open for the walk.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut processes = Vec::new();
        let mut has_entry = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while has_entry {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            processes.push((
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..len]),
            ));
            has_entry = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: the handle came from CreateToolhelp32Snapshot above.
        unsafe {
            CloseHandle(snapshot);
        }
        Some(processes)
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    pub(super) fn parent_process() -> Option<super::Parent> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn parent(pid: u32, image: &str) -> Parent {
        Parent {
            pid,
            image: image.to_string(),
        }
    }

    #[test]
    fn known_agent_names_are_distinct_and_cover_common_clients() {
        let names: std::collections::HashSet<_> = AgentKind::KNOWN.iter().copied().collect();
        assert_eq!(names.len(), AgentKind::KNOWN.len());
        for agent in [
            "pi",
            "zcode",
            "gemini-cli",
            "qwen-code",
            "kimi-cli",
            "amp",
            "cursor-agent",
            "crush",
        ] {
            assert!(names.contains(agent), "{agent}");
        }
        assert!(names
            .iter()
            .all(|name| !name.is_empty() && *name == name.to_lowercase()));
    }

    #[test]
    fn a_configured_external_host_does_not_inherit_the_launchers_identity() {
        for &agent in AgentKind::KNOWN {
            let inherited = env(&[
                ("REBON_GROUP_AGENT", agent),
                ("REBON_SESSION_ID", "parent-rebon"),
                ("CLAUDE_CODE_SESSION_ID", "parent-claude"),
                ("GROK_SESSION_ID", "parent-grok"),
            ]);
            let caller = resolve(&inherited, Some(&parent(10, "rebon-cli.exe")));
            match agent {
                AgentKind::REBON | AgentKind::CLAUDE_CODE | AgentKind::GROK => {
                    assert_eq!(caller.unwrap().agent, agent);
                }
                _ => assert_eq!(caller, None, "{agent}"),
            }
        }
        assert_eq!(
            resolve(
                &env(&[
                    ("REBON_GROUP_AGENT", "unknown"),
                    ("REBON_SESSION_ID", "parent")
                ]),
                None
            ),
            None
        );
    }

    #[test]
    fn one_session_variable_names_the_caller() {
        let caller = resolve(&env(&[("CLAUDE_CODE_SESSION_ID", "aa38901a")]), None).unwrap();
        assert_eq!(caller.agent, AgentKind::CLAUDE_CODE);
        assert_eq!(caller.session_id, "aa38901a");
        let caller = resolve(&env(&[("REBON_SESSION_ID", "k7m2q-4xr9t")]), None).unwrap();
        assert_eq!(caller.agent, AgentKind::REBON);
    }

    #[test]
    fn no_session_variable_is_no_caller() {
        assert_eq!(resolve(&env(&[("PATH", "/bin")]), None), None);
        assert_eq!(resolve(&env(&[("REBON_SESSION_ID", "  ")]), None), None);
    }

    /// Claude Code started from Rebon's shell inherits Rebon's variable; its
    /// MCP server's parent is Claude Code, so Claude Code it is.
    #[test]
    fn the_parent_decides_between_inherited_variables() {
        let both = env(&[
            ("REBON_SESSION_ID", "k7m2q-4xr9t"),
            ("CLAUDE_CODE_SESSION_ID", "aa38901a"),
        ]);
        let caller = resolve(&both, Some(&parent(10, "claude.exe"))).unwrap();
        assert_eq!(caller.agent, AgentKind::CLAUDE_CODE);
        let caller = resolve(&both, Some(&parent(10, "rebon-cli.exe"))).unwrap();
        assert_eq!(caller.agent, AgentKind::REBON);
    }

    /// Claude Code installed through npm runs as `node`: its pid, which it
    /// records in CLAUDE_PID, still identifies it.
    #[test]
    fn claude_codes_pid_identifies_it_when_its_image_does_not() {
        let both = env(&[
            ("REBON_SESSION_ID", "k7m2q-4xr9t"),
            ("CLAUDE_CODE_SESSION_ID", "aa38901a"),
            ("CLAUDE_PID", "4242"),
        ]);
        let caller = resolve(&both, Some(&parent(4242, "node.exe"))).unwrap();
        assert_eq!(caller.agent, AgentKind::CLAUDE_CODE);
        // Neither the image nor the pid: the table's order.
        let caller = resolve(&both, Some(&parent(7, "node.exe"))).unwrap();
        assert_eq!(caller.agent, AgentKind::REBON);
    }

    #[test]
    fn grok_builds_variable_names_a_grok_session() {
        let caller = resolve(&env(&[("GROK_SESSION_ID", "g-1")]), None).unwrap();
        assert_eq!(caller.agent, AgentKind::GROK);
    }

    #[test]
    fn codex_names_its_thread_on_the_call() {
        let meta = serde_json::json!({
            "x-codex-turn-metadata": { "session_id": "s-9", "thread_id": "019a-thread", "turn_id": "t" }
        });
        let caller = from_call_meta(&meta).unwrap();
        assert_eq!(caller.agent, AgentKind::CODEX);
        assert_eq!(caller.session_id, "s-9");
        // A call that names only its thread is that thread.
        let thread_only =
            serde_json::json!({ "x-codex-turn-metadata": { "thread_id": "019a-thread" } });
        assert_eq!(
            from_call_meta(&thread_only).unwrap().session_id,
            "019a-thread"
        );
        assert_eq!(
            from_call_meta(&serde_json::json!({ "progressToken": 1 })),
            None
        );
    }

    #[test]
    fn native_external_session_variables_are_used_only_for_the_configured_host() {
        for (agent, variable) in [
            (AgentKind::PI, "PI_SESSION_ID"),
            (AgentKind::GEMINI_CLI, "GEMINI_SESSION_ID"),
            (AgentKind::QWEN_CODE, "QWEN_CODE_SESSION_ID"),
        ] {
            let values = env(&[
                ("REBON_GROUP_AGENT", agent),
                ("REBON_SESSION_ID", "parent"),
                (variable, " native-session "),
            ]);
            let caller = resolve(&values, Some(&parent(10, "rebon-cli.exe"))).unwrap();
            assert_eq!(caller.agent, agent);
            assert_eq!(caller.session_id, "native-session");
            assert_eq!(resolve(&env(&[(variable, " ")]), None), None);
        }
    }

    #[test]
    fn qwen_stdio_invocation_metadata_names_its_session() {
        let caller = from_call_meta(&serde_json::json!({
            "qwen-code/invocation": { "version": 1, "sessionId": " qwen-session ", "promptId": "p" }
        }))
        .unwrap();
        assert_eq!(caller.agent, AgentKind::QWEN_CODE);
        assert_eq!(caller.session_id, "qwen-session");
        for invocation in [
            serde_json::json!({ "version": 1, "sessionId": " " }),
            serde_json::json!({ "version": 1, "sessionId": 1 }),
            serde_json::json!({ "version": 2, "sessionId": "s" }),
            serde_json::json!({ "sessionId": "s" }),
            serde_json::json!({ "version": 1 }),
        ] {
            assert_eq!(
                from_call_meta(&serde_json::json!({ "qwen-code/invocation": invocation })),
                None
            );
        }
    }

    #[test]
    fn this_process_has_a_parent() {
        assert!(parent_process().is_some_and(|parent| parent.pid != 0));
    }
}
