//! Commands that mean "Node", run on Verve.
//!
//! Rebon does not use a Node.js installation, even when the machine has one:
//! everything it spawns that Node would have run goes through the bundled
//! `rebon-verve` ([`crate::sibling_binary::verve_runner`]). Configuration
//! written for Node keeps working, because the command line is turned into a
//! Verve one at the moment the process is started — this module is the one
//! place that does it, so an ACP agent, an MCP server, a hook and a plugin's
//! command cannot disagree about what `npx -y pkg` means:
//!
//! | written | started as |
//! |---|---|
//! | `npx [-y] [--package=p] spec args…` (also `npx.cmd`, `npx.exe`, a path) | `rebon-verve x [--package p] spec args…` |
//! | `node [flags] script args…` (also `node.exe`, a path) | `rebon-verve -A [flags Verve has] script args…` |
//! | `cmd /c npx …`, `cmd /c node …` | the same, without `cmd` |
//! | `rebon-verve …` (the bare name) | the `rebon-verve` shipped beside rebon |
//!
//! Anything else is left as it is. `npm`, `uvx`, `python` and the rest are not
//! this module's: a command that is not Node is not rewritten into one.
//!
//! [`NpxArgs`] is the grammar of `npx`'s command line — what the rewrite reads
//! and what `rebon-verve x` (and `rebon-verve` started as `npx`) parses, so the
//! two ends of the rewrite cannot drift apart.

use std::ffi::OsString;
use std::fmt;

/// The `rebon-verve` subcommand that runs a package's command, as `npx` does.
pub const X_SUBCOMMAND: &str = "x";

/// A node-ish command that could not be turned into a Verve one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCommandError {
    message: String,
}

impl NodeCommandError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for NodeCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NodeCommandError {}

/// A program and its arguments, ready for `Command::new(program).args(args)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub program: OsString,
    pub args: Vec<String>,
}

/// What to start for `command args…`: itself, unless it is a Node command, in
/// which case `rebon-verve` and the arguments that make it do the same.
///
/// An error means the command is Node's and cannot run on Verve — the runner
/// is not installed beside rebon, or the command line uses something Verve
/// has no answer for — and says which.
pub fn resolve(command: &str, args: &[String]) -> Result<Resolved, NodeCommandError> {
    resolve_with(command, args, || {
        crate::sibling_binary::verve_runner().map(OsString::from)
    })
}

/// [`resolve`], given how to find the runner: the lookup is only made when the
/// command needs it.
pub fn resolve_with(
    command: &str,
    args: &[String],
    runner: impl FnOnce() -> Result<OsString, String>,
) -> Result<Resolved, NodeCommandError> {
    match rewrite(command, args)? {
        Some(rewritten) => Ok(Resolved {
            program: runner().map_err(NodeCommandError::new)?,
            args: rewritten,
        }),
        None => Ok(Resolved {
            program: command.into(),
            args: args.to_vec(),
        }),
    }
}

/// The arguments `rebon-verve` takes in place of `command args…`, or `None`
/// when the command is not Node's.
pub fn rewrite(command: &str, args: &[String]) -> Result<Option<Vec<String>>, NodeCommandError> {
    match kind_of(command) {
        Some(Kind::Npx) => Ok(Some(npx_to_x(args)?)),
        Some(Kind::Node) => Ok(Some(node_to_verve(args))),
        Some(Kind::Runner) => Ok(Some(args.to_vec())),
        Some(Kind::Cmd) => match cmd_inner(args) {
            Some((inner, rest)) => rewrite(inner, rest),
            None => Ok(None),
        },
        None => Ok(None),
    }
}

/// Whether `command` is one Rebon runs on Verve: a Node command, or the
/// runner by name. A manifest may use these without declaring an external
/// requirement, because nothing outside Rebon is needed to start them.
pub fn runs_on_verve(command: &str) -> bool {
    matches!(
        kind_of(command),
        Some(Kind::Npx | Kind::Node | Kind::Runner)
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Node,
    Npx,
    /// The bare name `rebon-verve`: it means the one beside rebon.
    Runner,
    /// `cmd`, which Windows configurations put in front of `npx`.
    Cmd,
}

/// The last path component of `command`, under either separator, without a
/// Windows executable suffix and in lower case: how `C:\nodejs\NPX.CMD` and
/// `/usr/bin/node` are told apart from `nodemon`.
fn program_stem(command: &str) -> String {
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let lower = name.to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stem) = lower.strip_suffix(suffix) {
            return stem.to_string();
        }
    }
    lower
}

fn kind_of(command: &str) -> Option<Kind> {
    let stem = program_stem(command);
    let bare = !command.contains(['/', '\\']);
    match stem.as_str() {
        "node" | "nodejs" => Some(Kind::Node),
        "npx" => Some(Kind::Npx),
        // A path to a runner is a runner already; only the bare name is a
        // request for the one shipped here.
        "rebon-verve" if bare => Some(Kind::Runner),
        "cmd" => Some(Kind::Cmd),
        _ => None,
    }
}

/// `cmd /c <program> <args…>`: the program and its arguments, when the line
/// is that. `/d` and `/s` before `/c` change nothing here.
fn cmd_inner(args: &[String]) -> Option<(&str, &[String])> {
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match flag.to_ascii_lowercase().as_str() {
            "/d" | "/s" => rest = tail,
            "/c" => {
                return match tail {
                    [program, tail @ ..]
                        if matches!(
                            kind_of(program),
                            Some(Kind::Node | Kind::Npx | Kind::Runner)
                        ) =>
                    {
                        Some((program, tail))
                    }
                    _ => None,
                };
            }
            _ => return None,
        }
    }
    None
}

// ---------------------------------------------------------------------------
// npx
// ---------------------------------------------------------------------------

/// `npx`'s command line, as `rebon-verve x` reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NpxArgs {
    /// `--package` / `-p`, in order. Empty means the command is itself the
    /// package.
    pub packages: Vec<String>,
    /// The package to run when `packages` is empty, else the command to find
    /// in them.
    pub command: String,
    /// What the command is given, as written.
    pub args: Vec<String>,
    /// `--registry`.
    pub registry: Option<String>,
    /// `--offline`: do not reach the network.
    pub offline: bool,
    /// `--install-only`: install the package into the npx cache without running it.
    pub install_only: bool,
}

/// Flags `npx` takes that change nothing here: it never asks, so `--yes` is
/// the only mode, and what it prints is not Rebon's to switch.
const NPX_IGNORED: &[&str] = &[
    "-y",
    "--yes",
    "-q",
    "--quiet",
    "--silent",
    "--prefer-online",
    "--prefer-offline",
    "--no-update-notifier",
];

impl NpxArgs {
    /// Reads what follows `npx` (or `rebon-verve x`): flags up to the first
    /// word, which is the command; everything after it belongs to the command,
    /// flags included.
    pub fn parse(args: &[String]) -> Result<Self, NodeCommandError> {
        let mut parsed = NpxArgs::default();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if arg == "--" {
                return parsed.take_command(rest.next(), rest);
            }
            if !arg.starts_with('-') || arg == "-" {
                return parsed.take_command(Some(arg), rest);
            }
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value.to_string())),
                None => (arg.as_str(), None),
            };
            let mut value = |name: &str| match inline.clone() {
                Some(value) => Ok(value),
                None => rest
                    .next()
                    .cloned()
                    .ok_or_else(|| NodeCommandError::new(format!("npx: {name} needs a value"))),
            };
            match flag {
                "-p" | "--package" => parsed.packages.push(value(flag)?),
                "--registry" => parsed.registry = Some(value(flag)?),
                "--offline" => parsed.offline = true,
                "--install-only" => parsed.install_only = true,
                flag if NPX_IGNORED.contains(&flag) && inline.is_none() => {}
                "-c" | "--call" | "--no" | "-n" | "--no-install" => {
                    return Err(NodeCommandError::new(format!(
                        "npx {flag} is not supported: Rebon runs `npx` on Verve, which installs what is asked for and runs its command"
                    )));
                }
                _ => {
                    return Err(NodeCommandError::new(format!(
                        "npx flag {arg} is not supported on Verve"
                    )));
                }
            }
        }
        Err(NodeCommandError::new(
            "npx needs a package or command to run",
        ))
    }

    fn take_command<'a>(
        mut self,
        command: Option<&String>,
        rest: impl Iterator<Item = &'a String>,
    ) -> Result<Self, NodeCommandError> {
        self.command = command
            .ok_or_else(|| NodeCommandError::new("npx needs a package or command to run"))?
            .clone();
        self.args = rest.cloned().collect();
        Ok(self)
    }

    /// `rebon-verve`'s arguments that run this: `x`, what was asked, then the
    /// command and its arguments.
    pub fn to_x_args(&self) -> Vec<String> {
        let mut args = vec![X_SUBCOMMAND.to_string()];
        for package in &self.packages {
            args.push("--package".into());
            args.push(package.clone());
        }
        if let Some(registry) = &self.registry {
            args.push("--registry".into());
            args.push(registry.clone());
        }
        if self.offline {
            args.push("--offline".into());
        }
        if self.install_only {
            args.push("--install-only".into());
        }
        // `--` so that a command that starts with a dash is still the command.
        args.push("--".into());
        args.push(self.command.clone());
        args.extend(self.args.iter().cloned());
        args
    }
}

fn npx_to_x(args: &[String]) -> Result<Vec<String>, NodeCommandError> {
    Ok(NpxArgs::parse(args)?.to_x_args())
}

// ---------------------------------------------------------------------------
// node
// ---------------------------------------------------------------------------

/// Whether a flag takes a value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Takes {
    Nothing,
    Value,
}

/// The Node flags `rebon-verve` has, spelled as Node spells them. Verve's `run`
/// ends with an error on any flag it does not know, and Node mode takes an
/// unknown valued flag's value for the script, so what is not here is not
/// passed on (see [`node_flags`]). A test starts the runner with each.
pub const VERVE_NODE_FLAGS: &[(&str, bool)] = &[
    ("--no-warnings", false),
    ("--jitless", false),
    ("--expose-gc", false),
    ("--expose_gc", false),
    ("--napi-modules", false),
    ("--experimental-vm-modules", false),
    ("--no-addons", false),
    ("--allow-addons", false),
    ("--permission", false),
    ("--experimental-permission", false),
    ("--use-env-proxy", false),
    ("--allow-worker", false),
    ("--allow-child-process", false),
    ("--allow-run", false),
    ("--no-code-cache", false),
    ("--code-cache", true),
    ("--max-old-space-size", true),
    ("--stack-size", true),
    ("--stack_size", true),
    ("--disable-proto", true),
    ("--allow-fs-read", true),
    ("--allow-fs-write", true),
    ("-e", true),
    ("--eval", true),
    ("-p", true),
    ("--print", true),
];

/// Node flags that Verve has no equivalent of but that take a value written as
/// a separate word, so dropping the flag must drop the word too.
const NODE_VALUED_UNSUPPORTED: &[&str] = &[
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "--input-type",
    "-C",
    "--conditions",
    "--env-file",
    "--title",
    "--inspect-port",
    "--stack-trace-limit",
];

fn node_flag_takes(flag: &str) -> Option<Takes> {
    VERVE_NODE_FLAGS
        .iter()
        .find(|(name, _)| *name == flag)
        .map(|(_, valued)| {
            if *valued {
                Takes::Value
            } else {
                Takes::Nothing
            }
        })
}

/// `node [flags] script args…` as `rebon-verve` arguments.
///
/// Node starts with everything its user may do, so `-A` leads — unless the
/// line asks for Node's permission model (`--permission`), which is then the
/// caller's own and passed on with its `--allow-fs-*` grants. The rest is
/// [`node_flags`].
fn node_to_verve(args: &[String]) -> Vec<String> {
    let (kept, permissioned) = keep_node_flags(args);
    if permissioned {
        kept
    } else {
        std::iter::once("-A".to_string()).chain(kept).collect()
    }
}

/// Whether `command` is `node` (or `nodejs`), however it is spelled: what
/// `rebon-verve` started under that name answers to, as Node.
pub fn is_node_program(command: &str) -> bool {
    kind_of(command) == Some(Kind::Node)
}

/// A Node command line as Verve's Node mode (`verve::cli::main_node`) takes it:
/// the flags Verve has, then the script and what follows, which belong to the
/// script and are never read.
///
/// Any other flag is dropped with a warning. Node mode would ignore an unknown
/// flag too, but it would take the value of `--env-file .env` for the script;
/// here the value goes with its flag. `--version` and `--help`, which Node mode
/// answers itself, are for the caller to pass on as they are.
pub fn node_flags(args: &[String]) -> Vec<String> {
    keep_node_flags(args).0
}

/// [`node_flags`], and whether the line asks for Node's permission model.
fn keep_node_flags(args: &[String]) -> (Vec<String>, bool) {
    let mut kept = Vec::new();
    let mut permissioned = false;
    let mut evaluated = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        // `--` ends Node's own flags. Verve wants a script where they end, so
        // the separator itself is not passed on; with `-e` there is no script,
        // and the separator is what tells it that what follows is arguments.
        if arg == "--" {
            if evaluated {
                kept.push(arg.clone());
            }
            kept.extend(rest.by_ref().cloned());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            kept.push(arg.clone());
            kept.extend(rest.by_ref().cloned());
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg.as_str(), None),
        };
        match node_flag_takes(flag) {
            Some(takes) => {
                permissioned |= matches!(flag, "--permission" | "--experimental-permission");
                evaluated |= matches!(flag, "-e" | "--eval" | "-p" | "--print");
                kept.push(arg.clone());
                if takes == Takes::Value && inline.is_none() {
                    kept.extend(rest.next().cloned());
                }
            }
            None => {
                let mut dropped = arg.clone();
                if inline.is_none() && NODE_VALUED_UNSUPPORTED.contains(&flag) {
                    if let Some(value) = rest.next() {
                        dropped = format!("{arg} {value}");
                    }
                }
                tracing::warn!(
                    flag = %dropped,
                    "node flag is not supported by Verve and was left out"
                );
            }
        }
    }
    (kept, permissioned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn rewritten(command: &str, args: &[&str]) -> Option<Vec<String>> {
        rewrite(command, &words(args)).expect("a command line that rewrites")
    }

    #[test]
    fn the_separator_stays_after_an_inline_script_and_goes_before_a_file() {
        // `-e` has no script file: `--` is what says the rest are arguments.
        assert_eq!(
            rewritten("node", &["-e", "code", "--", "--acp"]),
            Some(words(&["-A", "-e", "code", "--", "--acp"]))
        );
        assert_eq!(
            rewritten("node", &["--eval=code", "--", "a"]),
            Some(words(&["-A", "--eval=code", "--", "a"]))
        );
        // With a script file it is the script that ends the flags.
        assert_eq!(
            rewritten("node", &["--", "server.js", "--acp"]),
            Some(words(&["-A", "server.js", "--acp"]))
        );
    }

    #[test]
    fn npx_in_every_spelling_becomes_x() {
        let expected = words(&["x", "--", "pi-acp@0.0.35", "--flag"]);
        for command in [
            "npx",
            "npx.cmd",
            "npx.exe",
            "NPX.CMD",
            r"C:\Program Files\nodejs\npx.cmd",
            "/usr/local/bin/npx",
        ] {
            assert_eq!(
                rewritten(command, &["-y", "pi-acp@0.0.35", "--flag"]),
                Some(expected.clone()),
                "{command}"
            );
        }
    }

    #[test]
    fn npx_flags_are_read_up_to_the_command_and_not_past_it() {
        // `-y` after the command is the command's.
        assert_eq!(
            rewritten("npx", &["pkg", "-y", "--package=x"]),
            Some(words(&["x", "--", "pkg", "-y", "--package=x"]))
        );
        // Packages, in both spellings and in order; the command is a bin.
        assert_eq!(
            rewritten("npx", &["--package=a@1", "-p", "b", "--yes", "tool", "go"]),
            Some(words(&[
                "x",
                "--package",
                "a@1",
                "--package",
                "b",
                "--",
                "tool",
                "go"
            ]))
        );
        assert_eq!(
            rewritten("npx", &["--package", "@s/p@^2", "bin"]),
            Some(words(&["x", "--package", "@s/p@^2", "--", "bin"]))
        );
        // `--` ends the flags; the command may begin with a dash.
        assert_eq!(
            rewritten("npx", &["-y", "--", "-odd", "a"]),
            Some(words(&["x", "--", "-odd", "a"]))
        );
        // A registry and offline pass through.
        assert_eq!(
            rewritten("npx", &["--registry=https://r.example/", "--offline", "p"]),
            Some(words(&[
                "x",
                "--registry",
                "https://r.example/",
                "--offline",
                "--",
                "p"
            ]))
        );
    }

    #[test]
    fn an_npx_line_verve_cannot_run_is_an_error_not_a_guess() {
        for args in [
            &["-y"][..],
            &[][..],
            &["--package"][..],
            &["--frobnicate", "p"][..],
            &["-c", "echo hi"][..],
            &["--no-install", "p"][..],
            &["--yes=1", "p"][..],
        ] {
            assert!(
                rewrite("npx", &words(args)).is_err(),
                "{args:?} should be refused"
            );
        }
        let message = rewrite("npx", &words(&["--frobnicate", "p"]))
            .unwrap_err()
            .to_string();
        assert!(message.contains("--frobnicate"), "{message}");
    }

    #[test]
    fn node_runs_unrestricted_with_the_flags_verve_has() {
        assert_eq!(
            rewritten("node", &["server.js", "--port", "3"]),
            Some(words(&["-A", "server.js", "--port", "3"]))
        );
        for command in [
            "node.exe",
            "nodejs",
            r"C:\Program Files\nodejs\node.exe",
            "/usr/bin/node",
        ] {
            assert_eq!(
                rewritten(command, &["--no-warnings", "--stack-size=4096", "x.mjs"]),
                Some(words(&[
                    "-A",
                    "--no-warnings",
                    "--stack-size=4096",
                    "x.mjs"
                ])),
                "{command}"
            );
        }
        // A valued flag in two words keeps its value.
        assert_eq!(
            rewritten("node", &["--disable-proto", "throw", "x.js"]),
            Some(words(&["-A", "--disable-proto", "throw", "x.js"]))
        );
    }

    #[test]
    fn node_flags_verve_lacks_are_dropped_with_their_value() {
        assert_eq!(
            rewritten(
                "node",
                &[
                    "--enable-source-maps",
                    "-r",
                    "dotenv/config",
                    "--import=./x.mjs",
                    "--trace-warnings",
                    "main.js",
                    "-r",
                    "kept"
                ]
            ),
            Some(words(&["-A", "main.js", "-r", "kept"]))
        );
    }

    #[test]
    fn node_eval_takes_its_source_and_the_rest_is_its_arguments() {
        assert_eq!(
            rewritten("node", &["-e", "console.log(1)", "a", "--b"]),
            Some(words(&["-A", "-e", "console.log(1)", "a", "--b"]))
        );
        assert_eq!(
            rewritten("node", &["--eval=0"]),
            Some(words(&["-A", "--eval=0"]))
        );
    }

    #[test]
    fn a_script_s_own_arguments_are_never_read_as_node_flags() {
        assert_eq!(
            rewritten("node", &["s.js", "--no-warnings", "-e", "-A"]),
            Some(words(&["-A", "s.js", "--no-warnings", "-e", "-A"]))
        );
        assert_eq!(
            rewritten("node", &["--", "s.js", "--jitless"]),
            Some(words(&["-A", "s.js", "--jitless"]))
        );
    }

    #[test]
    fn what_node_mode_is_given_is_the_flags_verve_has_without_the_grant() {
        // `main_node` grants everything itself, so no `-A`; and a flag it would
        // ignore takes its value with it, where Node mode would read the value as
        // the script.
        assert_eq!(
            node_flags(&words(&[
                "--env-file",
                ".env",
                "--expose-gc",
                "app.js",
                "x"
            ])),
            words(&["--expose-gc", "app.js", "x"])
        );
        assert_eq!(
            node_flags(&words(&["-p", "1+1", "--", "a"])),
            words(&["-p", "1+1", "--", "a"])
        );
        assert_eq!(
            node_flags(&words(&["--", "app.js", "--jitless"])),
            words(&["app.js", "--jitless"])
        );
        assert_eq!(
            node_flags(&words(&["--permission", "--allow-fs-read=/d", "x.js"])),
            words(&["--permission", "--allow-fs-read=/d", "x.js"])
        );
    }

    #[test]
    fn only_node_itself_is_the_node_program() {
        for node in [
            "node",
            "node.exe",
            "NODE.EXE",
            "nodejs",
            "/usr/bin/node",
            "C:/tools/node.exe",
        ] {
            assert!(is_node_program(node), "{node}");
        }
        assert!(is_node_program(r"C:\tools\node.exe"));
        for other in ["npx", "nodemon", "rebon-verve", "cmd", "python"] {
            assert!(!is_node_program(other), "{other}");
        }
    }

    #[test]
    fn node_s_permission_model_is_kept_not_widened() {
        assert_eq!(
            rewritten("node", &["--permission", "--allow-fs-read=/data", "x.js"]),
            Some(words(&["--permission", "--allow-fs-read=/data", "x.js"]))
        );
    }

    #[test]
    fn cmd_c_in_front_of_node_is_dropped() {
        assert_eq!(
            rewritten("cmd", &["/c", "npx", "-y", "pkg"]),
            Some(words(&["x", "--", "pkg"]))
        );
        assert_eq!(
            rewritten("cmd.exe", &["/d", "/s", "/C", "node", "a.js"]),
            Some(words(&["-A", "a.js"]))
        );
        // `cmd` running something else is left alone.
        assert_eq!(rewritten("cmd", &["/c", "dir"]), None);
        assert_eq!(rewritten("cmd", &["/k", "npx", "pkg"]), None);
        assert_eq!(rewritten("cmd", &[]), None);
    }

    #[test]
    fn what_is_not_node_is_untouched() {
        for command in [
            "uvx",
            "python",
            "bash",
            "npm",
            "pnpm",
            "node-gyp",
            "nodemon",
            "npx-cli",
            "mynode",
            "rebon",
            "/opt/rebon-verve",
            r"C:\Rebon\rebon-verve.exe",
            "",
        ] {
            assert_eq!(rewritten(command, &["-y", "x"]), None, "{command:?}");
        }
    }

    #[test]
    fn the_bare_runner_name_is_the_runner_beside_rebon() {
        let resolved = resolve_with("rebon-verve", &words(&["x", "p"]), || {
            Ok("/rebon/rebon-verve".into())
        })
        .unwrap();
        assert_eq!(resolved.program, OsString::from("/rebon/rebon-verve"));
        assert_eq!(resolved.args, words(&["x", "p"]));
        let resolved = resolve_with("rebon-verve.exe", &[], || Ok("R".into())).unwrap();
        assert_eq!(resolved.program, OsString::from("R"));

        // A node command resolves the same way.
        let resolved = resolve_with("npx", &words(&["-y", "p"]), || Ok("R".into())).unwrap();
        assert_eq!(resolved.program, OsString::from("R"));
        assert_eq!(resolved.args, words(&["x", "--", "p"]));
    }

    #[test]
    fn a_command_that_is_not_node_never_asks_for_the_runner() {
        let resolved = resolve_with("uvx", &words(&["tool"]), || {
            panic!("the runner is not needed for uvx")
        })
        .unwrap();
        assert_eq!(resolved.program, OsString::from("uvx"));
        assert_eq!(resolved.args, words(&["tool"]));
    }

    #[test]
    fn a_missing_runner_is_the_error_and_names_what_is_missing() {
        let error = resolve_with("node", &words(&["a.js"]), || {
            Err("`rebon-verve` was not found beside the running executable".into())
        })
        .unwrap_err();
        assert!(error.to_string().contains("rebon-verve"), "{error}");
    }

    #[test]
    fn manifests_may_use_the_commands_that_run_on_verve_without_declaring_them() {
        for command in ["node", "npx", "npx.cmd", "node.exe", "rebon-verve"] {
            assert!(runs_on_verve(command), "{command}");
        }
        for command in ["claude-agent-acp", "python", "cmd", "/x/rebon-verve", "npm"] {
            assert!(!runs_on_verve(command), "{command}");
        }
    }

    #[test]
    fn the_npx_grammar_round_trips_through_x() {
        let parsed = NpxArgs::parse(&words(&[
            "-y",
            "-p",
            "a",
            "--registry",
            "r",
            "--offline",
            "tool",
            "--x",
            "-y",
        ]))
        .unwrap();
        assert_eq!(parsed.packages, ["a"]);
        assert_eq!(parsed.command, "tool");
        assert_eq!(parsed.args, ["--x", "-y"]);
        assert_eq!(parsed.registry.as_deref(), Some("r"));
        assert!(parsed.offline);
        // What `rebon-verve x` is given reads back as the same line.
        let x = parsed.to_x_args();
        assert_eq!(x[0], X_SUBCOMMAND);
        assert_eq!(NpxArgs::parse(&x[1..]).unwrap(), parsed);
    }
}
