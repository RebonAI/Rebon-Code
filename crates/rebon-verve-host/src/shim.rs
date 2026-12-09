//! `node` and `npx` on PATH, for the processes `rebon-verve` runs.
//!
//! A package run on Verve may itself start `node` or `npx` — a launcher
//! script, a postinstall-free CLI that re-executes itself, a tool that shells
//! out to `npx prettier`. With Node absent from the machine that would fail,
//! and with Node present it would escape Verve. So `<config home>/runtime/bin`
//! holds a `node` and an `npx` that are `rebon-verve` itself (a hard link, or
//! a copy where the two are on different volumes), which behaves as the name
//! it was started under says (see [`crate::runner`]); an unrestricted run
//! puts that folder first on its PATH, and everything it starts inherits it.
//!
//! The folder follows the `rebon-verve` that last refreshed it: when the
//! installed one is another file, or the same file changed, the links are
//! made again.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use fs2::FileExt;

/// The folder the shims live in.
pub fn dir() -> PathBuf {
    rebon_session::config_home::default_config_home_dir()
        .join("runtime")
        .join("bin")
}

/// The executable suffix of this platform.
const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

/// What the shims are called.
fn names() -> [String; 2] {
    [format!("node{EXE}"), format!("npx{EXE}")]
}

/// The stamp of the executable the shims were made from: where it is, how
/// big, when it was written. Equality is the question — a stamp that differs
/// in any part means the shims are of some other build.
fn stamp_of(executable: &Path) -> io::Result<String> {
    let metadata = std::fs::metadata(executable)?;
    let modified = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    Ok(format!(
        "{}\n{}\n{modified}\n",
        executable.display(),
        metadata.len()
    ))
}

/// Makes the shims in `dir` hard links to `executable` (copies where it
/// cannot link), unless they already are: the work of the first run after an
/// install or update, and a few `stat`s on every other.
pub fn refresh(executable: &Path, dir: &Path) -> io::Result<()> {
    refresh_with(executable, dir, &|from, to| std::fs::hard_link(from, to))
}

/// [`refresh`], given how a link is made.
pub fn refresh_with(
    executable: &Path,
    dir: &Path,
    link: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    // Started as a shim, the executable is the shim itself: there is nothing
    // newer to make the shims from, and replacing them with themselves would
    // remove them.
    if executable
        .parent()
        .is_some_and(|parent| same_folder(parent, dir))
    {
        return Ok(());
    }
    let stamp = stamp_of(executable)?;
    let marker = dir.join(".stamp");
    let current = || {
        std::fs::read_to_string(&marker).is_ok_and(|text| text == stamp)
            && names().iter().all(|name| dir.join(name).is_file())
    };
    if current() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    // Two runs after an update at once make the links once.
    let lock_path = dir.join(".lock");
    let lock = File::create(&lock_path)?;
    lock.lock_exclusive()?;
    if current() {
        return Ok(());
    }
    let [node, npx] = names();
    let node = dir.join(node);
    replace(&node, |to| link_or_copy(executable, to, link))?;
    // The second is made from the first: the two are in one folder, where a
    // link works even when `executable` is on another volume.
    replace(&dir.join(npx), |to| link_or_copy(&node, to, link))?;
    std::fs::write(&marker, stamp)?;
    drop(lock);
    Ok(())
}

/// Whether two paths are one folder, spelled however.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn link_or_copy(
    from: &Path,
    to: &Path,
    link: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match link(from, to) {
        Ok(()) => Ok(()),
        Err(error) => {
            tracing::debug!(%error, from = %from.display(), to = %to.display(), "no link; copying");
            std::fs::copy(from, to).map(drop)
        }
    }
}

/// Puts a new file at `path`. An old one may be running — Windows will not
/// delete or overwrite a running program but will rename it — so it is moved
/// aside first, and removed if it can be (a later refresh removes the rest).
fn replace(path: &Path, make: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let mut aside = None;
    if path.symlink_metadata().is_ok() {
        let old = path.with_file_name(format!(
            "{}.old-{}",
            path.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id()
        ));
        std::fs::rename(path, &old)?;
        aside = Some(old);
    }
    make(path)?;
    if let Some(old) = aside {
        if let Err(error) = std::fs::remove_file(&old) {
            tracing::debug!(%error, path = %old.display(), "an old shim is still in use; left for the next refresh");
        }
    }
    sweep(path.parent());
    Ok(())
}

/// Removes shims that earlier refreshes had to leave because they were running.
fn sweep(dir: Option<&Path>) {
    let Some(entries) = dir.and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().contains(".old-") {
            if let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::debug!(%error, path = %entry.path().display(), "an old shim is still in use");
            }
        }
    }
}

/// `current` (a `PATH`) with `dir` first, or `None` when it already is.
fn path_with_first(dir: &Path, current: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    let mut paths: Vec<PathBuf> = std::env::split_paths(current).collect();
    if paths.first().is_some_and(|first| first == dir) {
        return None;
    }
    paths.insert(0, dir.to_path_buf());
    match std::env::join_paths(paths) {
        Ok(joined) => Some(joined),
        Err(error) => {
            tracing::warn!(%error, "the node shims could not be put on PATH");
            None
        }
    }
}

/// `dir` first on this process's `PATH`, which everything it starts
/// inherits. Only called at the start of `main`, before a thread exists to
/// read the environment.
fn put_first_on_path(dir: &Path) {
    let current = std::env::var_os("PATH").unwrap_or_default();
    if let Some(path) = path_with_first(dir, &current) {
        std::env::set_var("PATH", path);
    }
}

/// The environment variable that turns the shims off: `0`, `off`, `no` or
/// `false`. For a machine that does not want a folder of links in its config
/// home, and for tests that start the runner and want the home left alone.
pub const SHIMS_ENV: &str = "REBON_VERVE_SHIMS";

/// Whether `value`, [`SHIMS_ENV`]'s, leaves the shims on.
fn shims_wanted(value: Option<&str>) -> bool {
    !matches!(
        value
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("0" | "off" | "no" | "false")
    )
}

/// Makes the shims current and puts them first on PATH, for a run that
/// starts what it likes. A shim that cannot be made is said once on stderr
/// and the run goes on without: it is what a package that starts `node` is
/// missing, not what this run needs.
pub fn provide() {
    if !shims_wanted(std::env::var(SHIMS_ENV).ok().as_deref()) {
        return;
    }
    let dir = dir();
    let outcome = std::env::current_exe().and_then(|executable| refresh(&executable, &dir));
    match outcome {
        Ok(()) => put_first_on_path(&dir),
        Err(error) => eprintln!(
            "rebon-verve: could not prepare `node` and `npx` in {}: {error}",
            dir.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executable(dir: &Path, bytes: &[u8]) -> PathBuf {
        let path = dir.join(format!("rebon-verve{EXE}"));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn shim(dir: &Path, name: &str) -> Vec<u8> {
        std::fs::read(dir.join(format!("{name}{EXE}"))).unwrap()
    }

    #[test]
    fn the_shims_are_the_runner_under_two_names() {
        let root = tempfile::tempdir().unwrap();
        let exe = executable(root.path(), b"runner one");
        let bin = root.path().join("runtime").join("bin");
        refresh(&exe, &bin).unwrap();
        assert_eq!(shim(&bin, "node"), b"runner one");
        assert_eq!(shim(&bin, "npx"), b"runner one");
    }

    #[test]
    fn a_current_folder_is_left_alone_and_a_changed_runner_is_followed() {
        let root = tempfile::tempdir().unwrap();
        let exe = executable(root.path(), b"runner one");
        let bin = root.path().join("bin");
        refresh(&exe, &bin).unwrap();
        // A refresh that finds nothing to do makes no link at all.
        refresh_with(&exe, &bin, &|_, _| {
            panic!("a current folder is not relinked")
        })
        .unwrap();

        // The same file, rewritten (an update in place), is another runner.
        std::fs::write(&exe, b"runner two, longer").unwrap();
        refresh(&exe, &bin).unwrap();
        assert_eq!(shim(&bin, "node"), b"runner two, longer");
        assert_eq!(shim(&bin, "npx"), b"runner two, longer");

        // Another file at another path (a reinstall elsewhere) is too.
        let moved = root.path().join("moved");
        std::fs::create_dir(&moved).unwrap();
        let other = executable(&moved, b"third");
        refresh(&other, &bin).unwrap();
        assert_eq!(shim(&bin, "node"), b"third");
        let leftovers: Vec<_> = std::fs::read_dir(&bin)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".old-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn the_shims_are_on_unless_the_environment_says_off() {
        for on in [
            None,
            Some(""),
            Some("1"),
            Some("on"),
            Some("yes"),
            Some("anything"),
        ] {
            assert!(shims_wanted(on), "{on:?}");
        }
        for off in ["0", "off", "OFF", " no ", "false", "False"] {
            assert!(!shims_wanted(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn started_as_a_shim_the_folder_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let exe = executable(root.path(), b"runner");
        let bin = root.path().join("bin");
        refresh(&exe, &bin).unwrap();
        let node = bin.join(format!("node{EXE}"));
        // The shim, started, asks to refresh from itself: nothing happens, and
        // in particular nothing is removed.
        refresh(&node, &bin).unwrap();
        refresh(&node, &root.path().join("bin").join(".").join("")).unwrap();
        assert_eq!(shim(&bin, "node"), b"runner");
        assert_eq!(shim(&bin, "npx"), b"runner");
    }

    #[test]
    fn a_shim_that_was_deleted_is_made_again() {
        let root = tempfile::tempdir().unwrap();
        let exe = executable(root.path(), b"runner");
        let bin = root.path().join("bin");
        refresh(&exe, &bin).unwrap();
        std::fs::remove_file(bin.join(format!("npx{EXE}"))).unwrap();
        refresh(&exe, &bin).unwrap();
        assert_eq!(shim(&bin, "npx"), b"runner");
    }

    #[test]
    fn where_a_link_cannot_be_made_the_runner_is_copied() {
        let root = tempfile::tempdir().unwrap();
        let exe = executable(root.path(), b"runner");
        let bin = root.path().join("bin");
        refresh_with(&exe, &bin, &|_, _| Err(io::Error::other("another volume"))).unwrap();
        assert_eq!(shim(&bin, "node"), b"runner");
        assert_eq!(shim(&bin, "npx"), b"runner");
    }

    #[test]
    fn a_runner_that_is_not_there_is_an_error_not_an_empty_folder() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        assert!(refresh(&root.path().join("nothing"), &bin).is_err());
        assert!(!bin.exists());
    }

    #[test]
    fn the_folder_goes_first_on_path_once() {
        let bin = PathBuf::from("/runtime/bin");
        let original = std::env::join_paths(["/a", "/b"]).unwrap();
        let first = path_with_first(&bin, &original).unwrap();
        let paths: Vec<PathBuf> = std::env::split_paths(&first).collect();
        assert_eq!(
            paths,
            [bin.clone(), PathBuf::from("/a"), PathBuf::from("/b")]
        );
        assert_eq!(path_with_first(&bin, &first), None, "already first");
        // No PATH at all is a PATH of just the folder.
        let only = path_with_first(&bin, std::ffi::OsStr::new("")).unwrap();
        assert!(std::env::split_paths(&only).any(|path| path == bin));
    }
}
