//! `rebon-verve` as Node and as `npx`: the real binary, started the ways
//! Rebon starts it, against a registry the test serves itself.
//!
//! Cargo builds the binary for these (`CARGO_BIN_EXE_rebon-verve`), so none of
//! them can be skipped for want of a runner.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use rebon_npx::test_registry::TestRegistry;
use rebon_types::node_command::VERVE_NODE_FLAGS;
use serde_json::json;

fn runner() -> &'static str {
    env!("CARGO_BIN_EXE_rebon-verve")
}

/// A config home of its own, and the registry the test serves.
struct Setup {
    config: tempfile::TempDir,
    registry: TestRegistry,
}

impl Setup {
    fn new() -> Self {
        let registry = TestRegistry::start();
        registry.publish(
            "echo-args",
            "1.0.0",
            json!({ "bin": "cli.js" }),
            &[(
                "cli.js",
                "console.log(JSON.stringify(process.argv.slice(2)));\n\
                 if (process.env.EXIT_WITH) process.exitCode = Number(process.env.EXIT_WITH);",
            )],
        );
        registry.publish(
            "shebang",
            "2.0.0",
            json!({ "bin": { "shebang": "run.js", "other": "other.js" } }),
            &[
                (
                    "run.js",
                    "#!/usr/bin/env node\nconsole.log('ran with a shebang');",
                ),
                ("other.js", "console.log('other');"),
            ],
        );
        registry.publish(
            "multi",
            "1.0.0",
            json!({ "bin": { "a": "a.js", "b": "b.js" } }),
            &[("a.js", "console.log('a')"), ("b.js", "console.log('b')")],
        );
        Self {
            config: tempfile::tempdir().unwrap(),
            registry,
        }
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env("REBON_CONFIG_DIR", self.config.path())
            .env("NPM_CONFIG_REGISTRY", self.registry.url())
            // A proxy on this machine must not stand between the test and
            // the registry on 127.0.0.1.
            .env_remove("HTTPS_PROXY")
            .env_remove("https_proxy")
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .env_remove("NODE_USE_ENV_PROXY")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, program: &Path, args: &[&str]) -> Output {
        self.command(program).args(args).output().unwrap()
    }

    fn bin_dir(&self) -> PathBuf {
        self.config.path().join("runtime").join("bin")
    }

    fn shim(&self, name: &str) -> PathBuf {
        self.bin_dir()
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

#[test]
fn x_installs_the_package_and_runs_its_command_with_the_arguments_given() {
    let setup = Setup::new();
    let output = setup.run(
        Path::new(runner()),
        &["x", "echo-args@1.0.0", "one", "--two", "-y"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), r#"["one","--two","-y"]"#);
    // It is in the cache, under the config home the run was given.
    assert!(setup
        .config
        .path()
        .join("runtime/npx/pkgs/echo-args@1.0.0/node_modules/echo-args/cli.js")
        .is_file());
}

#[test]
fn x_hands_back_the_exit_code_of_the_command() {
    let setup = Setup::new();
    let mut command = setup.command(Path::new(runner()));
    let output = command
        .args(["x", "echo-args@1.0.0"])
        .env("EXIT_WITH", "7")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{}", stderr(&output));
}

#[test]
fn a_second_run_of_an_exact_version_does_not_touch_the_registry() {
    let setup = Setup::new();
    assert!(setup
        .run(Path::new(runner()), &["x", "echo-args@1.0.0"])
        .status
        .success());
    setup.registry.forget_requests();
    let output = setup.run(Path::new(runner()), &["x", "echo-args@1.0.0", "again"]);
    assert_eq!(stdout(&output), r#"["again"]"#);
    assert!(
        setup.registry.requests().is_empty(),
        "{:?}",
        setup.registry.requests()
    );
}

#[test]
fn a_bare_name_runs_the_latest_and_a_command_with_a_shebang_line_runs() {
    let setup = Setup::new();
    let output = setup.run(
        Path::new(runner()),
        &["x", "--package", "shebang", "shebang"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "ran with a shebang");
    let other = setup.run(
        Path::new(runner()),
        &["x", "--package=shebang@2.0.0", "other"],
    );
    assert_eq!(stdout(&other), "other");
}

#[test]
fn x_that_cannot_run_says_why_and_exits_nonzero() {
    let setup = Setup::new();
    // A package the registry has not got.
    let missing = setup.run(Path::new(runner()), &["x", "no-such-package@1.0.0"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("no-such-package"),
        "{}",
        stderr(&missing)
    );
    // Two commands and none named for the package.
    let ambiguous = setup.run(Path::new(runner()), &["x", "multi@1.0.0"]);
    assert_eq!(ambiguous.status.code(), Some(1));
    assert!(
        stderr(&ambiguous).contains("several commands"),
        "{}",
        stderr(&ambiguous)
    );
    // Naming one of them is how it is run.
    let named = setup.run(Path::new(runner()), &["x", "--package", "multi@1.0.0", "b"]);
    assert_eq!(stdout(&named), "b", "{}", stderr(&named));
    // An npx flag that has no meaning here is the command line's fault.
    let flag = setup.run(Path::new(runner()), &["x", "--frobnicate", "echo-args"]);
    assert_eq!(flag.status.code(), Some(9));
    assert!(stderr(&flag).contains("--frobnicate"), "{}", stderr(&flag));
    // `--offline` with nothing cached.
    let offline = setup.run(Path::new(runner()), &["x", "--offline", "echo-args"]);
    assert_eq!(offline.status.code(), Some(1));
    assert!(
        stderr(&offline).contains("not in the cache"),
        "{}",
        stderr(&offline)
    );
}

#[test]
fn an_unrestricted_run_gets_node_and_npx_first_on_its_path() {
    let setup = Setup::new();
    let output = setup.run(
        Path::new(runner()),
        &["-A", "-e", "console.log(process.env.PATH)"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let path = stdout(&output);
    let first = std::env::split_paths(&path).next().unwrap();
    assert_eq!(first, setup.bin_dir(), "{path}");
    assert!(setup.shim("node").is_file() && setup.shim("npx").is_file());
}

#[test]
fn a_contained_run_is_left_as_it_was() {
    let setup = Setup::new();
    let output = setup.run(
        Path::new(runner()),
        &["--permission", "-e", "console.log('contained')"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "contained");
    assert!(
        !setup.bin_dir().exists(),
        "no shims for a run that may start nothing"
    );
}

#[test]
fn the_environment_can_turn_the_shims_off() {
    let setup = Setup::new();
    let output = setup
        .command(Path::new(runner()))
        .env("REBON_VERVE_SHIMS", "off")
        .args(["-A", "-e", "console.log(process.env.PATH)"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!setup.bin_dir().exists(), "no shims when they are off");
    assert!(!stdout(&output).contains("runtime"), "{}", stdout(&output));
}

#[test]
fn the_node_shim_is_node_and_the_npx_shim_is_npx() {
    let setup = Setup::new();
    // The first unrestricted run makes the shims.
    assert!(setup
        .run(Path::new(runner()), &["x", "echo-args@1.0.0"])
        .status
        .success());
    let node = setup.shim("node");
    let npx = setup.shim("npx");

    // `node -e`, with a flag Verve has, one it does not, and arguments.
    let output = setup.run(
        &node,
        &[
            "--no-warnings",
            "--enable-source-maps",
            "-e",
            "console.log(JSON.stringify(process.argv.slice(1)))",
            "a",
            "--no-warnings",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), r#"["a","--no-warnings"]"#);

    // `node script args`, as a hook or a launcher runs it.
    let script = setup.config.path().join("script.js");
    std::fs::write(
        &script,
        "console.log(JSON.stringify(process.argv.slice(2)))",
    )
    .unwrap();
    let output = setup.run(&node, &[script.to_str().unwrap(), "x", "y"]);
    assert_eq!(stdout(&output), r#"["x","y"]"#);

    // Node's own exit code.
    let output = setup.run(&node, &["-e", "process.exit(5)"]);
    assert_eq!(output.status.code(), Some(5));

    // `npx -y package args`, installing nothing it has not got.
    setup.registry.forget_requests();
    let output = setup.run(&npx, &["-y", "echo-args@1.0.0", "via", "npx"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), r#"["via","npx"]"#);
    assert!(setup.registry.requests().is_empty());
}

#[test]
fn what_a_node_command_starts_through_path_is_on_verve_too() {
    // The shims are `rebon-verve` under two names, found first on the PATH
    // of an unrestricted run: the guest sees them as the programs there.
    let setup = Setup::new();
    let output = setup.run(
        Path::new(runner()),
        &[
            "-A",
            "-e",
            "const fs = require('fs'), path = require('path');\n\
             const dir = process.env.PATH.split(path.delimiter)[0];\n\
             console.log(JSON.stringify(fs.readdirSync(dir).filter(n => !n.startsWith('.')).map(n => n.replace(/\\.exe$/, '')).sort()))",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), r#"["node","npx"]"#);
}

/// `flag` written as the rewrite writes it, ahead of a script that does nothing.
fn flag_line(setup: &Setup, flag: &str, valued: bool) -> Vec<String> {
    match (flag, valued) {
        ("-e" | "--eval" | "-p" | "--print", _) => vec![flag.to_string(), "0".to_string()],
        (_, true) => {
            let value = match flag {
                "--disable-proto" => "throw".to_string(),
                // Verve keeps compiled code there; a folder of the test's own.
                "--code-cache" => setup
                    .config
                    .path()
                    .join("code")
                    .to_string_lossy()
                    .into_owned(),
                _ => "0".to_string(),
            };
            vec![format!("{flag}={value}"), "-e".to_string(), "0".to_string()]
        }
        _ => vec![flag.to_string(), "-e".to_string(), "0".to_string()],
    }
}

#[test]
fn every_flag_the_rewrite_keeps_is_a_flag_the_runner_takes() {
    // `rebon_types::node_command` writes these onto `rebon-verve`'s command
    // line; Verve ends with an error on a flag it does not know.
    let setup = Setup::new();
    for (flag, valued) in VERVE_NODE_FLAGS {
        let mut args: Vec<String> = vec!["-A".into()];
        args.extend(flag_line(&setup, flag, *valued));
        let output = setup
            .command(Path::new(runner()))
            .args(&args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{flag}: {args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn the_node_shim_takes_every_flag_the_rewrite_keeps_in_node_mode_too() {
    let setup = Setup::new();
    assert!(setup
        .run(Path::new(runner()), &["-A", "-e", "0"])
        .status
        .success());
    let node = setup.shim("node");
    for (flag, valued) in VERVE_NODE_FLAGS {
        let args = flag_line(&setup, flag, *valued);
        let output = setup.command(&node).args(&args).output().unwrap();
        assert!(
            output.status.success(),
            "{flag}: {args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn the_node_shim_answers_as_node_does() {
    let setup = Setup::new();
    assert!(setup
        .run(Path::new(runner()), &["-A", "-e", "0"])
        .status
        .success());
    let node = setup.shim("node");

    // The version is Node's, spelled as Node spells it, and the same one
    // the program sees.
    let version = setup.run(&node, &["--version"]);
    assert!(version.status.success(), "{}", stderr(&version));
    let printed = stdout(&version);
    assert!(printed.starts_with('v'), "{printed}");
    assert_eq!(stdout(&setup.run(&node, &["-v"])), printed);
    assert_eq!(
        stdout(&setup.run(&node, &["-p", "process.version"])),
        printed
    );

    // Everything is granted, as it is to Node.
    let output = setup.run(
        &node,
        &[
            "-p",
            "process.permission.has('child') && process.permission.has('fs.write')",
        ],
    );
    assert_eq!(stdout(&output), "true", "{}", stderr(&output));

    // A flag Verve lacks takes its value with it, rather than the value being
    // read as the script to run.
    let output = setup.run(
        &node,
        &[
            "--env-file",
            ".env",
            "-e",
            "console.log(JSON.stringify(process.argv.slice(1)))",
            "a",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), r#"["a"]"#);
}

#[test]
fn a_program_a_guest_starts_by_name_runs_on_verve() {
    // `child_process` in a guest, started the ways a package starts `node`
    // and `npx`: directly, and through the shell.
    let setup = Setup::new();
    let output = setup.run(
        Path::new(runner()),
        &[
            "-A",
            "-e",
            "const cp = require('child_process');\n\
             const direct = cp.spawnSync('node', ['-p', 'process.versions.verve']);\n\
             const shell = cp.execSync('node -p 40+2').toString().trim();\n\
             const npx = cp.spawnSync('npx', ['-y', 'echo-args@1.0.0', 'z']);\n\
             console.log(JSON.stringify([String(direct.stdout).trim() !== '', direct.status, shell, String(npx.stdout).trim(), npx.status]))",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), r#"[true,0,"42","[\"z\"]",0]"#);
}
