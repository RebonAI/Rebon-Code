use std::path::Path;
use std::sync::Arc;

use rebon_types::node_command::NpxArgs;
use serde_json::json;

use super::*;
use crate::test_registry::TestRegistry;

fn npx_over(registry: &TestRegistry, base: &Path) -> Npx {
    Npx::at(
        base.join("npx"),
        Options {
            registry: Some(registry.url()),
            ..Options::default()
        },
    )
}

fn publish_tool(registry: &TestRegistry, version: &str) {
    registry.publish(
        "tool",
        version,
        json!({ "bin": "cli.js" }),
        &[("cli.js", "console.log('tool')")],
    );
}

fn args(packages: &[&str], command: &str) -> NpxArgs {
    NpxArgs {
        packages: packages.iter().map(|p| p.to_string()).collect(),
        command: command.to_string(),
        ..NpxArgs::default()
    }
}

#[test]
fn an_exact_version_is_installed_with_what_it_depends_on() {
    let registry = TestRegistry::start();
    registry.publish("helper", "2.0.0", json!({}), &[("index.js", "")]);
    registry.publish(
        "tool",
        "1.0.0",
        json!({ "bin": "cli.js", "dependencies": { "helper": "^2" } }),
        &[("cli.js", "")],
    );
    let base = tempfile::tempdir().unwrap();
    let package = npx_over(&registry, base.path())
        .ensure("tool@1.0.0")
        .unwrap();
    assert_eq!(
        (package.name.as_str(), package.version.as_str()),
        ("tool", "1.0.0")
    );
    assert!(package.dir.join("node_modules/tool/cli.js").is_file());
    assert!(
        package.dir.join("node_modules/helper/index.js").is_file(),
        "dependencies are installed beside it"
    );
}

#[test]
fn an_exact_version_on_disk_needs_no_registry_at_all() {
    let mut registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    let first = npx.ensure("tool@1.0.0").unwrap();
    assert_eq!(registry.tarball_requests(), 1);

    registry.forget_requests();
    let second = npx.ensure("tool@1.0.0").unwrap();
    assert_eq!(second, first);
    assert!(registry.requests().is_empty(), "{:?}", registry.requests());

    // Nor is the registry needed when there is none to ask.
    registry.go_offline();
    assert_eq!(npx.ensure("tool@1.0.0").unwrap(), first);
}

#[test]
fn a_tag_and_a_range_are_asked_of_the_registry_every_time() {
    let registry = TestRegistry::start();
    for version in ["1.0.0", "1.2.0", "2.0.0"] {
        publish_tool(&registry, version);
    }
    registry.tag("tool", "next", "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());

    assert_eq!(npx.ensure("tool").unwrap().version, "2.0.0", "latest");
    assert_eq!(npx.ensure("tool@latest").unwrap().version, "2.0.0");
    assert_eq!(npx.ensure("tool@next").unwrap().version, "1.0.0");
    assert_eq!(npx.ensure("tool@^1").unwrap().version, "1.2.0");
    assert_eq!(npx.ensure("tool@~1.0").unwrap().version, "1.0.0");

    // A version published since is what the next ask gets.
    publish_tool(&registry, "1.3.0");
    assert_eq!(npx.ensure("tool@^1").unwrap().version, "1.3.0");
    // Asking found each document again, and every tarball was fetched once.
    assert_eq!(registry.tarball_requests(), 4);
}

#[test]
fn a_range_with_no_version_in_it_is_the_registry_s_answer_not_the_cache_s() {
    let registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    npx.ensure("tool@1.0.0").unwrap();
    let error = npx.ensure("tool@^5").unwrap_err();
    assert!(
        matches!(
            &error,
            Error::Lookup {
                source: InstallError::NoMatchingVersion { .. },
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn a_package_the_registry_does_not_have_is_an_error_and_leaves_nothing_behind() {
    let registry = TestRegistry::start();
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    for spec in ["nothing-here", "nothing-here@1.0.0"] {
        let error = npx.ensure(spec).unwrap_err();
        assert!(error.to_string().contains("nothing-here"), "{error}");
    }
    let pkgs = base.path().join("npx/pkgs");
    let left: Vec<_> = std::fs::read_dir(&pkgs)
        .map(|entries| entries.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(
        left.iter()
            .all(|name| name.to_string_lossy().ends_with(".lock")),
        "{left:?}"
    );
}

#[test]
fn a_version_that_was_never_published_fails_the_install_and_clears_it() {
    let registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    let error = npx.ensure("tool@9.9.9").unwrap_err();
    assert!(matches!(error, Error::Install { .. }), "{error}");
    assert!(!base.path().join("npx/pkgs/tool@9.9.9").exists());
    // The next ask is as clean as the first.
    assert!(matches!(
        npx.ensure("tool@9.9.9"),
        Err(Error::Install { .. })
    ));
}

#[test]
fn with_the_registry_gone_a_range_or_tag_takes_the_newest_version_on_disk() {
    let mut registry = TestRegistry::start();
    for version in ["1.0.0", "1.2.0", "2.0.0", "2.1.0-beta.1"] {
        publish_tool(&registry, version);
    }
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    for spec in [
        "tool@1.0.0",
        "tool@1.2.0",
        "tool@2.0.0",
        "tool@2.1.0-beta.1",
    ] {
        npx.ensure(spec).unwrap();
    }
    registry.go_offline();

    assert_eq!(npx.ensure("tool@^1").unwrap().version, "1.2.0");
    assert_eq!(npx.ensure("tool@<2").unwrap().version, "1.2.0");
    assert_eq!(npx.ensure("tool@1.0.x").unwrap().version, "1.0.0");
    // A tag admits every version; releases rank above a newer prerelease.
    assert_eq!(npx.ensure("tool").unwrap().version, "2.0.0");
    assert_eq!(npx.ensure("tool@next").unwrap().version, "2.0.0");
    // What the cache has nothing for stays an error, and says why.
    let error = npx.ensure("tool@^3").unwrap_err();
    assert!(matches!(&error, Error::Lookup { .. }), "{error}");
    let error = npx.ensure("other").unwrap_err();
    assert!(matches!(&error, Error::Lookup { .. }), "{error}");
    // An exact version that is not on disk cannot be had.
    let error = npx.ensure("tool@1.1.0").unwrap_err();
    assert!(matches!(&error, Error::Install { .. }), "{error}");
}

#[test]
fn a_prerelease_is_chosen_offline_only_when_nothing_else_will_do() {
    let mut registry = TestRegistry::start();
    publish_tool(&registry, "3.0.0-rc.1");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    npx.ensure("tool@3.0.0-rc.1").unwrap();
    registry.go_offline();
    assert_eq!(npx.ensure("tool").unwrap().version, "3.0.0-rc.1");
    assert!(
        npx.ensure("tool@^3").is_err(),
        "^3 does not admit a prerelease"
    );
    assert_eq!(npx.ensure("tool@^3.0.0-0").unwrap().version, "3.0.0-rc.1");
}

#[test]
fn offline_by_choice_never_asks_and_says_so_when_nothing_is_there() {
    let registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    publish_tool(&registry, "1.1.0");
    let base = tempfile::tempdir().unwrap();
    npx_over(&registry, base.path())
        .ensure("tool@1.0.0")
        .unwrap();
    registry.forget_requests();

    let offline = Npx::at(
        base.path().join("npx"),
        Options {
            registry: Some(registry.url()),
            offline: true,
            ..Options::default()
        },
    );
    // The registry has 1.1.0; offline, 1.0.0 is what there is.
    assert_eq!(offline.ensure("tool@^1").unwrap().version, "1.0.0");
    assert!(matches!(
        offline.ensure("tool@^7"),
        Err(Error::NotCached { .. })
    ));
    assert!(matches!(
        offline.ensure("other"),
        Err(Error::NotCached { .. })
    ));
    // An exact version that is not on disk cannot be had without the registry,
    // and the error says why.
    let error = offline.ensure("tool@1.1.0").unwrap_err();
    assert!(
        matches!(error, Error::Install { .. }) && error.to_string().contains("offline"),
        "{error}"
    );
    assert!(registry.requests().is_empty(), "{:?}", registry.requests());
}

#[test]
fn two_installs_of_one_version_at_once_fetch_it_once() {
    let registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = Arc::new(npx_over(&registry, base.path()));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let npx = npx.clone();
            std::thread::spawn(move || npx.ensure("tool@1.0.0").unwrap())
        })
        .collect();
    let packages: Vec<Package> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(packages.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(registry.tarball_requests(), 1, "{:?}", registry.requests());
    assert!(packages[0].dir.join("node_modules/tool/cli.js").is_file());
}

#[test]
fn an_install_cut_short_is_finished_by_the_next_one() {
    let registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    // What a killed install leaves: the folder, no marker.
    let dir = base.path().join("npx/pkgs/tool@1.0.0");
    std::fs::create_dir_all(dir.join("node_modules/tool")).unwrap();
    std::fs::write(dir.join("node_modules/tool/package.json"), "{").unwrap();
    let package = npx.ensure("tool@1.0.0").unwrap();
    assert!(package.dir.join(".rebon-ready").is_file());
    assert!(
        package.commands().is_ok(),
        "the package.json is whole again"
    );
}

#[test]
fn a_package_whose_files_were_removed_is_installed_again() {
    let registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    let package = npx.ensure("tool@1.0.0").unwrap();
    std::fs::remove_dir_all(package.dir.join("node_modules")).unwrap();
    npx.ensure("tool@1.0.0").unwrap();
    assert!(package.dir.join("node_modules/tool/cli.js").is_file());
}

#[test]
fn a_scoped_package_lives_in_one_folder_and_runs_as_its_unscoped_name() {
    let registry = TestRegistry::start();
    registry.publish(
        "@acme/tool",
        "1.0.0",
        json!({ "bin": "bin/run.js" }),
        &[("bin/run.js", "")],
    );
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());
    let script = npx.script(&args(&[], "@acme/tool@1.0.0")).unwrap();
    assert!(
        script.ends_with("bin/run.js") || script.ends_with(r"bin\run.js"),
        "{script:?}"
    );
    assert!(base.path().join("npx/pkgs/@acme+tool@1.0.0").is_dir());
    assert_eq!(npx.ensure("@acme/tool").unwrap().version, "1.0.0");
}

#[test]
fn the_script_is_the_package_s_default_command() {
    let registry = TestRegistry::start();
    publish_tool(&registry, "1.0.0");
    registry.publish(
        "many",
        "1.0.0",
        json!({ "bin": { "many": "m.js", "extra": "e.js" } }),
        &[("m.js", ""), ("e.js", "")],
    );
    registry.publish(
        "ambiguous",
        "1.0.0",
        json!({ "bin": { "a": "a.js", "b": "b.js" } }),
        &[("a.js", ""), ("b.js", "")],
    );
    registry.publish("plain", "1.0.0", json!({}), &[("index.js", "")]);
    registry.publish("dangling", "1.0.0", json!({ "bin": "gone.js" }), &[]);
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());

    assert!(npx.script(&args(&[], "tool")).unwrap().ends_with("cli.js"));
    assert!(npx.script(&args(&[], "many")).unwrap().ends_with("m.js"));
    assert!(matches!(
        npx.script(&args(&[], "ambiguous")),
        Err(Error::AmbiguousBin { .. })
    ));
    assert!(matches!(
        npx.script(&args(&[], "plain")),
        Err(Error::NoBin { .. })
    ));
    assert!(matches!(
        npx.script(&args(&[], "dangling")),
        Err(Error::BinMissing { .. })
    ));
}

#[test]
fn with_packages_the_command_is_a_name_among_what_they_provide() {
    let registry = TestRegistry::start();
    registry.publish(
        "ambiguous",
        "1.0.0",
        json!({ "bin": { "a": "a.js", "b": "b.js" } }),
        &[("a.js", ""), ("b.js", "")],
    );
    publish_tool(&registry, "1.0.0");
    let base = tempfile::tempdir().unwrap();
    let npx = npx_over(&registry, base.path());

    assert!(npx
        .script(&args(&["ambiguous"], "b"))
        .unwrap()
        .ends_with("b.js"));
    // The command may be in any of several packages.
    assert!(npx
        .script(&args(&["tool@1.0.0", "ambiguous"], "a"))
        .unwrap()
        .ends_with("a.js"));
    assert!(npx
        .script(&args(&["tool@1.0.0", "ambiguous"], "tool"))
        .unwrap()
        .ends_with("cli.js"));
    let error = npx.script(&args(&["ambiguous"], "c")).unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, Error::UnknownBin { .. }), "{message}");
    assert!(
        message.contains("`c`") && message.contains("a, b"),
        "{message}"
    );
}

#[test]
fn the_registry_and_proxy_come_from_the_command_line_and_then_the_environment() {
    let env = |name: &str| match name {
        "NPM_CONFIG_REGISTRY" => Some("https://mirror.example/".to_string()),
        "https_proxy" => Some("http://proxy.example:8080".to_string()),
        "HTTP_PROXY" => Some("http://other.example".to_string()),
        _ => None,
    };
    let from_env = Options::from_env_with(None, false, env);
    assert_eq!(
        from_env.registry.as_deref(),
        Some("https://mirror.example/")
    );
    assert_eq!(from_env.proxy.as_deref(), Some("http://proxy.example:8080"));
    let flagged = Options::from_env_with(Some("https://flag.example/".into()), true, env);
    assert_eq!(flagged.registry.as_deref(), Some("https://flag.example/"));
    assert!(flagged.offline);
    let blank = Options::from_env_with(None, false, |name| {
        (name == "NPM_CONFIG_REGISTRY").then(|| "  ".to_string())
    });
    assert_eq!(blank, Options::default());
}

#[test]
fn a_registry_that_is_not_a_url_is_refused_before_anything_is_fetched() {
    let base = tempfile::tempdir().unwrap();
    let npx = Npx::at(
        base.path().join("npx"),
        Options {
            registry: Some("not a url".into()),
            ..Options::default()
        },
    );
    assert!(matches!(npx.ensure("tool@^1"), Err(Error::Registry(_))));
    assert!(matches!(npx.ensure("tool@1.0.0"), Err(Error::Registry(_))));
}

#[test]
fn a_spec_the_installer_cannot_take_is_refused_without_touching_the_disk() {
    let base = tempfile::tempdir().unwrap();
    let npx = Npx::at(base.path().join("npx"), Options::default());
    for spec in ["./local", "github:a/b", "https://x.example/p.tgz", ""] {
        assert!(
            matches!(npx.ensure(spec), Err(Error::Spec { .. })),
            "{spec}"
        );
    }
    assert!(!base.path().join("npx").exists());
}
