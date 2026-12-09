//! The `rebon-verve` command line: Verve's own, and the two things Rebon adds
//! to it.
//!
//! - **`x`**: `rebon-verve x [npx flags] <package> [args…]` is `npx` — it
//!   installs the package (see [`rebon_npx`]) and runs its command, unrestricted
//!   and with the arguments given, as `node` would run a script.
//! - **a name**: started as `node` (or `nodejs`) it takes Node's command line,
//!   started as `npx` it takes `npx`'s. [`crate::shim`] puts those two names on
//!   the PATH of what an unrestricted run starts, so a package that starts
//!   `node` or `npx` is still on Verve.
//!
//! Both read the command line through [`rebon_types::node_command`], the one
//! place that knows what a Node command line means here — the same function
//! that turns an `npx` in a configuration file into `rebon-verve x`.
//!
//! `REBON_VERVE_SHIMS=off` leaves the shims out.
//!
//! Anything else is `verve run`, with Cordis defined as the in-process plugin
//! host defines it.

use std::ffi::OsString;
use std::process::ExitCode;

use rebon_npx::{Npx, Options};
use rebon_types::node_command::{self, NodeCommandError, NpxArgs, X_SUBCOMMAND};

/// The exit code of a command line that is not one: Verve's, and Node's.
const BAD_COMMAND_LINE: u8 = 9;

/// What a command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    /// Verve's own command line, after the program name.
    Verve(Vec<String>),
    /// `x`: run a package's command.
    X(NpxArgs),
}

/// What `program args…` asks for. `program` is how the process was started: a
/// shim is `node` or `npx` here, and `rebon-verve` is itself.
fn invocation(program: &str, args: &[String]) -> Result<Invocation, NodeCommandError> {
    let line = match node_command::rewrite(program, args)? {
        Some(line) => line,
        None => args.to_vec(),
    };
    match line.split_first() {
        Some((first, rest)) if first == X_SUBCOMMAND => Ok(Invocation::X(NpxArgs::parse(rest)?)),
        _ => Ok(Invocation::Verve(line)),
    }
}

/// Whether a Verve command line grants everything (`-A`): what starts whatever
/// it likes, and so is given `node` and `npx` to start.
fn grants_everything(line: &[String]) -> bool {
    line.iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "-A" || arg == "--allow-all")
}

/// Runs the command line, as `main` of the `rebon-verve` binary.
pub fn main(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let (program, rest) = match args.split_first() {
        Some((program, rest)) => (program.clone(), rest),
        None => ("rebon-verve".to_string(), &[][..]),
    };
    match invocation(&program, rest) {
        Ok(Invocation::Verve(line)) => run(&program, line),
        Ok(Invocation::X(npx)) => x(&program, &npx),
        Err(error) => {
            eprintln!("rebon-verve: {error}");
            ExitCode::from(BAD_COMMAND_LINE)
        }
    }
}

/// `x`: install the package, then run its command.
fn x(program: &str, npx: &NpxArgs) -> ExitCode {
    let cache = Npx::in_config_home(Options::from_env(npx.registry.clone(), npx.offline));
    let script = match cache.script(npx) {
        Ok(script) => script,
        Err(error) => {
            eprintln!("rebon-verve x: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut line = vec!["-A".to_string(), script.to_string_lossy().into_owned()];
    line.extend(npx.args.iter().cloned());
    run(program, line)
}

/// Verve's `run`, with the PATH a run that grants everything is given.
fn run(program: &str, line: Vec<String>) -> ExitCode {
    if grants_everything(&line) {
        crate::shim::provide();
    }
    verve::cli::main_with(
        std::iter::once(program.to_string())
            .chain(line)
            .map(OsString::from),
        |runtime| cordis_verve::install(runtime).map(drop),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn read(program: &str, args: &[&str]) -> Result<Invocation, String> {
        invocation(program, &words(args)).map_err(|error| error.to_string())
    }

    #[test]
    fn under_its_own_name_the_command_line_is_verve_s() {
        for program in [
            "rebon-verve",
            "rebon-verve.exe",
            "/opt/rebon/rebon-verve",
            r"C:\r\rebon-verve.exe",
        ] {
            assert_eq!(
                read(program, &["run", "--allow-read", "a.js", "-A"]),
                Ok(Invocation::Verve(words(&[
                    "run",
                    "--allow-read",
                    "a.js",
                    "-A"
                ]))),
                "{program}"
            );
        }
        assert_eq!(
            read("rebon-verve", &["--version"]),
            Ok(Invocation::Verve(words(&["--version"])))
        );
        assert_eq!(read("rebon-verve", &[]), Ok(Invocation::Verve(Vec::new())));
    }

    #[test]
    fn x_is_npx_and_reads_what_follows_as_npx_does() {
        let Ok(Invocation::X(npx)) =
            read("rebon-verve", &["x", "--package=a@1", "tool", "-y", "go"])
        else {
            panic!("`x` is the npx subcommand");
        };
        assert_eq!(npx.packages, ["a@1"]);
        assert_eq!(npx.command, "tool");
        assert_eq!(npx.args, ["-y", "go"]);
        // What the rewrite writes is read back.
        let rewritten = node_command::rewrite("npx", &words(&["-y", "pkg@1", "a"]))
            .unwrap()
            .unwrap();
        let program_args: Vec<&str> = rewritten.iter().map(String::as_str).collect();
        assert!(matches!(
            read("rebon-verve", &program_args),
            Ok(Invocation::X(npx)) if npx.command == "pkg@1" && npx.args == ["a"]
        ));
        assert!(
            read("rebon-verve", &["x"]).is_err(),
            "x with nothing to run"
        );
        assert!(read("rebon-verve", &["x", "--frobnicate", "p"]).is_err());
    }

    #[test]
    fn started_as_npx_the_whole_line_is_npx_s() {
        for program in [
            "npx",
            "npx.exe",
            r"C:\rebon\runtime\bin\npx.exe",
            "/h/.rebon/runtime/bin/npx",
        ] {
            let Ok(Invocation::X(npx)) = read(program, &["-y", "pkg@1.0.0", "--flag"]) else {
                panic!("{program} runs a package");
            };
            assert_eq!(
                (npx.command.as_str(), npx.args.as_slice()),
                ("pkg@1.0.0", &["--flag".to_string()][..])
            );
        }
        assert!(read("npx", &[]).is_err());
    }

    #[test]
    fn started_as_node_the_line_is_node_s_and_runs_unrestricted() {
        for program in [
            "node",
            "node.exe",
            "nodejs",
            r"C:\rebon\runtime\bin\node.exe",
        ] {
            assert_eq!(
                read(program, &["--no-warnings", "server.js", "--port", "1"]),
                Ok(Invocation::Verve(words(&[
                    "-A",
                    "--no-warnings",
                    "server.js",
                    "--port",
                    "1"
                ]))),
                "{program}"
            );
        }
        // Flags Verve lacks are dropped, not passed on to be refused.
        assert_eq!(
            read("node", &["--enable-source-maps", "-e", "0"]),
            Ok(Invocation::Verve(words(&["-A", "-e", "0"])))
        );
    }

    #[test]
    fn only_a_run_that_grants_everything_gets_the_shims() {
        assert!(grants_everything(&words(&["-A", "s.js"])));
        assert!(grants_everything(&words(&[
            "--no-warnings",
            "--allow-all",
            "s.js"
        ])));
        assert!(!grants_everything(&words(&[
            "--permission",
            "--allow-fs-read=/x",
            "s.js"
        ])));
        assert!(!grants_everything(&words(&["--allow-read", "s.js"])));
        assert!(!grants_everything(&words(&["s.js", "--", "-A"])));
        assert!(!grants_everything(&[]));
    }
}
