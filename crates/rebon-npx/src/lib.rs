//! `npx` without Node.
//!
//! `npx some-package args` installs the package and what it depends on, then
//! runs the command it provides. Here the installing is Verve's installer
//! ([`verve::npm`], which never runs a package's scripts) into a cache under
//! the config home, and the running is `rebon-verve` — `rebon-verve x` is the
//! command line, [`rebon_types::node_command`] is how an `npx` written
//! anywhere in Rebon's configuration becomes one. This crate is the part in
//! the middle: which version a spec means, where it lives on disk, that two
//! processes starting together install it once, and which script its command
//! is.
//!
//! The cache is `<config home>/runtime/npx/`:
//!
//! ```text
//! cache/                       tarballs, by content, shared by every package
//! pkgs/<name>@<version>/       one package version: package.json, node_modules/
//! pkgs/<name>@<version>.lock   held while that version is being installed
//! ```
//!
//! A version spelled out (`pi-acp@0.0.35`) is found on disk and used with no
//! network at all. A range or a tag is asked of the registry each time, since
//! it can mean a newer version tomorrow; when the registry cannot be reached
//! the newest version already on disk that the spec admits is used instead,
//! so an agent that ran yesterday starts today on a plane.

mod bin;
mod range;
mod spec;
#[cfg(any(test, feature = "test-support"))]
pub mod test_registry;

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs2::FileExt;
use rebon_types::node_command::NpxArgs;
use serde_json::{json, Value};
use verve::npm::{InstallError, InstallOptions, Url};

pub use range::{Range, Version};
pub use spec::{PackageSpec, Request};

/// What can stop an `npx`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("`{spec}` cannot be run: {reason}")]
    Spec { spec: String, reason: String },
    #[error("`{0}` is not a registry URL")]
    Registry(String),
    /// Asking the registry which version a range or tag means.
    #[error("could not look up `{spec}`: {source}")]
    Lookup {
        spec: String,
        #[source]
        source: InstallError,
    },
    #[error("could not install `{spec}`: {source}")]
    Install {
        spec: String,
        #[source]
        source: InstallError,
    },
    /// `--offline`, or no way to reach the registry, and no version of the
    /// package on disk that the spec admits.
    #[error("`{spec}` is not in the cache and the registry is not reachable{reason}")]
    NotCached { spec: String, reason: String },
    #[error("`{package}` provides no command to run (its package.json has no `bin`)")]
    NoBin { package: String },
    #[error(
        "`{package}` provides several commands ({}); run one with `--package {package} <command>`",
        commands.join(", ")
    )]
    AmbiguousBin {
        package: String,
        commands: Vec<String>,
    },
    #[error("no command `{command}` in {packages}; they provide: {}", available.join(", "))]
    UnknownBin {
        command: String,
        packages: String,
        available: Vec<String>,
    },
    #[error("`{package}`'s command `{command}` names {path}, which is outside the package")]
    BinEscapes {
        package: String,
        command: String,
        path: String,
    },
    #[error("`{package}`'s command `{command}` is missing: {path} is not a file")]
    BinMissing {
        package: String,
        command: String,
        path: PathBuf,
    },
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Where packages come from, and whether to go and ask.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// The registry's URL; npm's own when `None`.
    pub registry: Option<String>,
    /// Never reach the network: what is on disk, or an error.
    pub offline: bool,
    /// An HTTP proxy, `http://host:port`.
    pub proxy: Option<String>,
}

impl Options {
    /// The options `npx` would have: `registry` and `offline` as the command
    /// line gave them, the registry otherwise from `NPM_CONFIG_REGISTRY` and
    /// the proxy from `HTTPS_PROXY` / `HTTP_PROXY`.
    pub fn from_env(registry: Option<String>, offline: bool) -> Self {
        Self::from_env_with(registry, offline, |name| std::env::var(name).ok())
    }

    /// [`Options::from_env`], reading the environment through `env`.
    pub fn from_env_with(
        registry: Option<String>,
        offline: bool,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let first = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| env(name).filter(|value| !value.trim().is_empty()))
        };
        Self {
            registry: registry.or_else(|| first(&["NPM_CONFIG_REGISTRY", "npm_config_registry"])),
            offline,
            proxy: first(&["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]),
        }
    }
}

/// An installed package version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: String,
    /// The folder with its `package.json` and `node_modules`: the package
    /// itself is `dir/node_modules/<name>`.
    pub dir: PathBuf,
}

impl Package {
    fn root(&self) -> PathBuf {
        self.dir.join("node_modules").join(&self.name)
    }

    /// The commands it provides, by name, as the script each one runs.
    pub fn commands(&self) -> Result<BTreeMap<String, PathBuf>, Error> {
        let root = self.root();
        let manifest_path = root.join("package.json");
        let text = std::fs::read_to_string(&manifest_path).map_err(io(&manifest_path))?;
        let manifest: Value = serde_json::from_str(&text).map_err(|error| Error::Io {
            path: manifest_path.clone(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, error),
        })?;
        bin::commands(&self.name, &root, &manifest)
    }
}

/// An `npx` over one cache directory.
#[derive(Debug, Clone)]
pub struct Npx {
    root: PathBuf,
    options: Options,
}

/// The marker a version's folder gets once its install finished: a folder
/// without it is an install that was cut short, and is installed again.
const READY: &str = ".rebon-ready";

/// Roughly one second of waiting on a registry that is not there, not three
/// minutes of it: the install's own retries are one, with its backoff.
const RETRIES: u32 = 1;

impl Npx {
    /// The cache in the config home: `<config home>/runtime/npx`.
    pub fn in_config_home(options: Options) -> Self {
        Self::in_config_dir(
            &rebon_session::config_home::default_config_home_dir(),
            options,
        )
    }

    /// The cache in the config directory `config_dir`.
    pub fn in_config_dir(config_dir: &Path, options: Options) -> Self {
        Self::at(config_dir.join("runtime").join("npx"), options)
    }

    pub fn at(root: impl Into<PathBuf>, options: Options) -> Self {
        Self {
            root: root.into(),
            options,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn packages_dir(&self) -> PathBuf {
        self.root.join("pkgs")
    }

    fn dir_of(&self, name: &str, version: &str) -> PathBuf {
        self.packages_dir()
            .join(format!("{}@{version}", name.replace('/', "+")))
    }

    fn install_options(&self) -> Result<InstallOptions, Error> {
        let mut options = InstallOptions {
            cache_dir: Some(self.root.join("cache")),
            offline: self.options.offline,
            proxy: self.options.proxy.clone(),
            retries: RETRIES,
            // What runs is the package, not what its authors develop with.
            include_dev: false,
            write_lockfile: false,
            ..Default::default()
        };
        if let Some(registry) = &self.options.registry {
            // A registry is a folder of packages: with or without the slash.
            let registry = if registry.ends_with('/') {
                registry.clone()
            } else {
                format!("{registry}/")
            };
            options.registry =
                Url::parse(&registry).map_err(|_| Error::Registry(registry.clone()))?;
        }
        Ok(options)
    }

    /// The package `spec` asks for, installed: found on disk, or fetched.
    pub fn ensure(&self, spec: &str) -> Result<Package, Error> {
        let spec = PackageSpec::parse(spec)?;
        let version = self.resolve(&spec)?;
        self.install(&spec.name, &version)
    }

    /// The script `args` runs.
    ///
    /// With no `--package`, the command is the package, and the script is the
    /// command the package is named for (or its only one). With `--package`,
    /// the command is the name of one of what those packages provide.
    pub fn script(&self, args: &NpxArgs) -> Result<PathBuf, Error> {
        let (package, command, script) = if args.packages.is_empty() {
            let package = self.ensure(&args.command)?;
            let commands = package.commands()?;
            let (command, script) = bin::default_command(&package.name, &commands)?;
            (package.name, command, script)
        } else {
            let mut provided = Vec::new();
            let mut found = None;
            for spec in &args.packages {
                let package = self.ensure(spec)?;
                let commands = package.commands()?;
                provided.extend(commands.keys().cloned());
                if found.is_none() {
                    if let Some(script) = commands.get(&args.command) {
                        found = Some((package.name.clone(), script.clone()));
                    }
                }
            }
            match found {
                Some((package, script)) => (package, args.command.clone(), script),
                None => {
                    return Err(Error::UnknownBin {
                        command: args.command.clone(),
                        packages: args.packages.join(", "),
                        available: provided,
                    })
                }
            }
        };
        if script.is_file() {
            Ok(script)
        } else {
            Err(Error::BinMissing {
                package,
                command,
                path: script,
            })
        }
    }

    /// The version `spec` means: spelled out, or asked of the registry, or
    /// when the registry is out of reach the newest on disk that it admits.
    fn resolve(&self, spec: &PackageSpec) -> Result<String, Error> {
        if let Request::Exact(version) = &spec.request {
            return Ok(version.clone());
        }
        if self.options.offline {
            return self.newest_cached(spec).ok_or(Error::NotCached {
                spec: spec.installer_spec(),
                reason: " (offline)".into(),
            });
        }
        match self.ask_registry(spec) {
            Ok(version) => Ok(version),
            // The registry could not be reached or answered with a failure:
            // what is on disk may still do. A package it does not know, or a
            // version it does not have, is an answer, and is not papered over.
            Err(
                error @ Error::Lookup {
                    source: InstallError::Http { .. },
                    ..
                },
            ) => match self.newest_cached(spec) {
                Some(version) => {
                    tracing::warn!(
                        spec = %spec.installer_spec(),
                        version = %version,
                        "the npm registry is not reachable; using the version already installed"
                    );
                    Ok(version)
                }
                None => Err(error),
            },
            Err(error) => Err(error),
        }
    }

    /// Which version the registry gives `spec`. Asking is `npm pack`: the
    /// tarball lands in the cache the install is about to read, and the file
    /// the pack leaves is not wanted.
    fn ask_registry(&self, spec: &PackageSpec) -> Result<String, Error> {
        static ASKED: AtomicU64 = AtomicU64::new(0);
        let scratch = self.root.join("tmp").join(format!(
            "{}-{}",
            std::process::id(),
            ASKED.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&scratch).map_err(io(&scratch))?;
        let lookup = verve::npm::pack(&spec.installer_spec(), &self.install_options()?, &scratch);
        if let Err(error) = std::fs::remove_dir_all(&scratch) {
            tracing::debug!(path = %scratch.display(), %error, "could not clear a scratch folder");
        }
        lookup
            .map(|packed| packed.version)
            .map_err(|source| Error::Lookup {
                spec: spec.installer_spec(),
                source,
            })
    }

    /// The newest version of `spec`'s package that is installed and that the
    /// spec admits. A tag names no versions, so any will do: the newest
    /// release, else the newest prerelease.
    fn newest_cached(&self, spec: &PackageSpec) -> Option<String> {
        let prefix = format!("{}@", spec.name.replace('/', "+"));
        let range = match &spec.request {
            Request::Range(text) => Range::parse(text),
            Request::Exact(_) | Request::Tag(_) => None,
        };
        let mut candidates: Vec<(Version, String)> = std::fs::read_dir(self.packages_dir())
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let version_text = name.strip_prefix(&prefix)?.to_string();
                let version = Version::parse(&version_text)?;
                is_ready(&entry.path(), &spec.name).then_some((version, version_text))
            })
            .filter(|(version, _)| range.as_ref().is_none_or(|range| range.satisfies(version)))
            .collect();
        // Releases outrank prereleases whatever their numbers, unless only
        // prereleases are there: a range that names one admitted it above.
        candidates.sort_by(|(a, _), (b, _)| (!a.is_prerelease(), a).cmp(&(!b.is_prerelease(), b)));
        candidates.pop().map(|(_, text)| text)
    }

    /// `name@version`, on disk: as it is when it was finished, else installed
    /// under a lock so that a second process waits for the first rather than
    /// writing over it.
    fn install(&self, name: &str, version: &str) -> Result<Package, Error> {
        let package = Package {
            name: name.to_string(),
            version: version.to_string(),
            dir: self.dir_of(name, version),
        };
        if is_ready(&package.dir, name) {
            return Ok(package);
        }
        // Before anything is written: a registry that is not one is no reason
        // to leave a folder behind.
        let options = self.install_options()?;
        let packages = self.packages_dir();
        std::fs::create_dir_all(&packages).map_err(io(&packages))?;
        let lock_path = packages.join(format!("{}@{version}.lock", name.replace('/', "+")));
        let lock = File::create(&lock_path).map_err(io(&lock_path))?;
        lock.lock_exclusive().map_err(io(&lock_path))?;
        // Whoever held the lock may have finished it.
        if is_ready(&package.dir, name) {
            return Ok(package);
        }
        let spec = format!("{name}@{version}");
        let outcome = install_locked(&package, &spec, &options);
        // The lock is the file handle: it is released as `lock` drops, after
        // the marker is written or the attempt abandoned.
        drop(lock);
        outcome.map(|()| package)
    }
}

/// Installs `package` into its folder, which the caller holds the lock of.
fn install_locked(package: &Package, spec: &str, options: &InstallOptions) -> Result<(), Error> {
    let dir = &package.dir;
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let manifest = json!({
        "name": "rebon-npx",
        "private": true,
        "dependencies": { &package.name: &package.version },
    });
    let manifest_path = dir.join("package.json");
    rebon_session::write_file_atomically(&manifest_path, manifest.to_string().as_bytes())
        .map_err(io(&manifest_path))?;
    match verve::npm::install(dir, options) {
        Ok(report) => {
            for skipped in &report.skipped {
                tracing::debug!(
                    package = %skipped.name,
                    reason = %skipped.reason,
                    "left out of {spec}"
                );
            }
            let marker = dir.join(READY);
            rebon_session::write_file_atomically(&marker, package.version.as_bytes())
                .map_err(io(&marker))
        }
        Err(source) => {
            // A folder that never finished is no use to anyone, and the next
            // attempt starts clean.
            if let Err(error) = std::fs::remove_dir_all(dir) {
                tracing::debug!(path = %dir.display(), %error, "could not clear an unfinished install");
            }
            Err(Error::Install {
                spec: spec.to_string(),
                source,
            })
        }
    }
}

/// Whether `dir` holds a finished install of `name`: the marker, and the
/// package it is a marker for.
fn is_ready(dir: &Path, name: &str) -> bool {
    dir.join(READY).is_file()
        && dir
            .join("node_modules")
            .join(name)
            .join("package.json")
            .is_file()
}

#[cfg(test)]
mod tests;
