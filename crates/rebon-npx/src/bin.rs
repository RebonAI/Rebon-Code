//! The commands a package provides: its `package.json`'s `bin`, as the scripts
//! they name.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::spec::unscoped;
use crate::Error;

/// The commands `package` (installed in `dir`) provides, by name, as the
/// script each runs.
///
/// `bin` as a string is the package's one command, named as the package is
/// without its scope; as an object it names each command. A script that would
/// leave the package's directory is an error, not a command: the path is the
/// publisher's text.
pub fn commands(
    package: &str,
    dir: &Path,
    manifest: &Value,
) -> Result<BTreeMap<String, PathBuf>, Error> {
    let declared: Vec<(String, &str)> = match manifest.get("bin") {
        Some(Value::String(script)) => vec![(unscoped(package).to_string(), script.as_str())],
        Some(Value::Object(commands)) => commands
            .iter()
            .filter_map(|(name, script)| script.as_str().map(|script| (name.clone(), script)))
            .collect(),
        _ => Vec::new(),
    };
    declared
        .into_iter()
        .map(|(name, script)| {
            let path = inside(dir, script).ok_or_else(|| Error::BinEscapes {
                package: package.to_string(),
                command: name.clone(),
                path: script.to_string(),
            })?;
            Ok((name, path))
        })
        .collect()
}

/// `script` under `dir`, or `None` when it is absolute or climbs out.
fn inside(dir: &Path, script: &str) -> Option<PathBuf> {
    let mut path = dir.to_path_buf();
    let mut depth = 0usize;
    for component in Path::new(script).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                path.push(part);
                depth += 1;
            }
            Component::ParentDir if depth > 0 => {
                path.pop();
                depth -= 1;
            }
            _ => return None,
        }
    }
    (depth > 0).then_some(path)
}

/// The one script `npx <package>` runs: the command named as the package is,
/// else the only command there is.
pub fn default_command(
    package: &str,
    commands: &BTreeMap<String, PathBuf>,
) -> Result<(String, PathBuf), Error> {
    if let Some(script) = commands.get(unscoped(package)) {
        return Ok((unscoped(package).to_string(), script.clone()));
    }
    let mut each = commands.iter();
    match (each.next(), each.next()) {
        (Some((name, script)), None) => Ok((name.clone(), script.clone())),
        (None, _) => Err(Error::NoBin {
            package: package.to_string(),
        }),
        _ => Err(Error::AmbiguousBin {
            package: package.to_string(),
            commands: commands.keys().cloned().collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir() -> PathBuf {
        PathBuf::from("/cache/pkg")
    }

    fn commands_of(package: &str, manifest: Value) -> Result<BTreeMap<String, PathBuf>, Error> {
        commands(package, &dir(), &manifest)
    }

    #[test]
    fn a_string_bin_is_the_package_s_one_command_named_like_the_package() {
        let bins = commands_of("cowsay", json!({"bin": "./cli.js"})).unwrap();
        assert_eq!(bins.len(), 1);
        assert_eq!(bins["cowsay"], dir().join("cli.js"));
        let scoped = commands_of("@scope/tool", json!({"bin": "bin/run.mjs"})).unwrap();
        assert_eq!(scoped["tool"], dir().join("bin").join("run.mjs"));
    }

    #[test]
    fn an_object_bin_names_each_command() {
        let bins = commands_of(
            "p",
            json!({"bin": {"a": "./a.js", "b": "sub/b.js", "skip": 3}}),
        )
        .unwrap();
        assert_eq!(bins.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(bins["b"], dir().join("sub").join("b.js"));
    }

    #[test]
    fn a_script_that_leaves_the_package_is_an_error_naming_it() {
        for script in ["../escape.js", "/etc/passwd", "a/../../x.js", ".", "./"] {
            let error = commands_of("p", json!({"bin": {"x": script}})).unwrap_err();
            assert!(
                matches!(&error, Error::BinEscapes { command, .. } if command == "x"),
                "{script}: {error}"
            );
        }
        #[cfg(windows)]
        assert!(commands_of("p", json!({"bin": {"x": "C:\\x.js"}})).is_err());
        // Going up and back down inside the package is fine.
        let bins = commands_of("p", json!({"bin": {"x": "a/../b.js"}})).unwrap();
        assert_eq!(bins["x"], dir().join("b.js"));
    }

    #[test]
    fn the_default_command_is_the_one_named_like_the_package_or_the_only_one() {
        let named = commands_of("tool", json!({"bin": {"tool": "t.js", "other": "o.js"}})).unwrap();
        assert_eq!(default_command("tool", &named).unwrap().0, "tool");
        let scoped =
            commands_of("@s/tool", json!({"bin": {"tool": "t.js", "other": "o.js"}})).unwrap();
        assert_eq!(default_command("@s/tool", &scoped).unwrap().0, "tool");
        let only = commands_of("tool", json!({"bin": {"run": "r.js"}})).unwrap();
        assert_eq!(default_command("tool", &only).unwrap().0, "run");
        let string = commands_of("@s/tool", json!({"bin": "t.js"})).unwrap();
        assert_eq!(default_command("@s/tool", &string).unwrap().0, "tool");
    }

    #[test]
    fn no_command_and_several_unnamed_commands_are_errors_that_say_so() {
        let none = commands_of("tool", json!({"name": "tool"})).unwrap();
        assert!(matches!(
            default_command("tool", &none),
            Err(Error::NoBin { .. })
        ));
        let empty = commands_of("tool", json!({"bin": {}})).unwrap();
        assert!(matches!(
            default_command("tool", &empty),
            Err(Error::NoBin { .. })
        ));
        let several = commands_of("tool", json!({"bin": {"a": "a.js", "b": "b.js"}})).unwrap();
        let error = default_command("tool", &several).unwrap_err();
        assert!(
            matches!(&error, Error::AmbiguousBin { commands, .. } if commands == &["a", "b"]),
            "{error}"
        );
        let message = error.to_string();
        assert!(message.contains("a, b"), "{message}");
        assert!(message.contains("--package tool"), "{message}");
    }
}
