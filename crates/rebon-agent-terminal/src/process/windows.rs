//! Windows 的 npm 会把 Unix 启动脚本、.cmd 和 .ps1 放在同一目录。
//! 直接让 portable-pty 找文件会选中无扩展名的脚本，导致 CreateProcessW 报 193。

use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Result};
use portable_pty::CommandBuilder;

pub(super) fn resolve(program: &str, cwd: &Path) -> Result<CommandBuilder> {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&paths)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| cwd.join(path))
        .collect::<Vec<_>>();
    resolve_in(program, cwd, &dirs)
}

fn resolve_in(program: &str, cwd: &Path, dirs: &[PathBuf]) -> Result<CommandBuilder> {
    let name = Path::new(program);
    let explicit = name.is_absolute() || name.components().count() > 1;
    let local = [cwd.to_path_buf()];
    let search = if explicit { &local[..] } else { dirs };
    let mut unsupported = None;
    for dir in search {
        if let Some(command) = candidate(&dir.join(name), dirs, &mut unsupported) {
            return Ok(command);
        }
    }
    if let Some(shim) = unsupported {
        bail!(
            "cannot run {} directly in a terminal; select its executable or Node entry point",
            shim.display()
        );
    }
    bail!("agent executable not found: {program}")
}

fn candidate(
    base: &Path,
    dirs: &[PathBuf],
    unsupported: &mut Option<PathBuf>,
) -> Option<CommandBuilder> {
    let ext = base.extension().and_then(OsStr::to_str);
    for suffix in ["exe", "com", "cmd", "bat"] {
        if ext.is_some_and(|ext| !ext.eq_ignore_ascii_case(suffix)) {
            continue;
        }
        let file = base.with_extension(suffix);
        if !file.is_file() {
            continue;
        }
        if matches!(suffix, "exe" | "com") {
            return Some(CommandBuilder::new(file));
        }
        if let Some(cmd) = npm_launcher(&file, dirs) {
            return Some(cmd);
        }
        unsupported.get_or_insert(file);
    }
    None
}

// 只识别 npm 的标准 Node 启动行。不执行脚本里的 shell 语句，也不把用户的
// 参数交给 cmd.exe 重新解释。未知的包装脚本要求调用方明确选择程序。
fn npm_launcher(shim: &Path, dirs: &[PathBuf]) -> Option<CommandBuilder> {
    let mut source = String::new();
    File::open(shim)
        .ok()?
        .take(16 * 1024)
        .read_to_string(&mut source)
        .ok()?;
    let home = shim.parent()?;
    let node = std::iter::once(home)
        .chain(dirs.iter().map(PathBuf::as_path))
        .map(|dir| dir.join("node.exe"))
        .find(|file| file.is_file())?;
    for line in source.lines().rev() {
        let Some((_, launch)) = line.split_once(r#""%_prog%""#) else {
            continue;
        };
        let Some((flags, path)) = launch.split_once(r#""%dp0%\"#) else {
            continue;
        };
        let Some((relative, tail)) = path.split_once('"') else {
            continue;
        };
        if tail.trim() != "%*"
            || !flags.split_whitespace().all(|flag| {
                matches!(
                    flag,
                    "--no-warnings" | "--no-deprecation" | "--enable-source-maps"
                ) || flag.strip_prefix("--no-warnings=").is_some_and(|code| {
                    !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric())
                })
            })
        {
            continue;
        }
        let (root, relative) = if home.ends_with(".bin") && relative.starts_with(r"..\") {
            (home.parent()?, &relative[3..])
        } else {
            (home, relative)
        };
        let relative = Path::new(relative);
        if !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        {
            continue;
        }
        let script = root.join(relative);
        if script.is_file() {
            let mut cmd = CommandBuilder::new(node);
            cmd.args(flags.split_whitespace());
            cmd.arg(script);
            return Some(cmd);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npm_shim_skips_unix_sibling_and_preserves_arguments() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("测试 path");
        let package = dir.join("node_modules").join("cli");
        std::fs::create_dir_all(&package)?;
        for file in [
            dir.join("node.exe"),
            dir.join("demo"),
            package.join("cli.js"),
        ] {
            std::fs::write(file, "")?;
        }
        let shim = dir.join("demo.cmd");
        std::fs::write(
            &shim,
            r#"endLocal & "%_prog%" --no-warnings=DEP0040 "%dp0%\node_modules\cli\cli.js" %*"#,
        )?;
        let mut cmd = resolve_in("demo", temp.path(), std::slice::from_ref(&dir))?;
        cmd.arg("line 1\n中文 & %PATH%");
        assert_eq!(
            cmd.get_argv(),
            &[
                dir.join("node.exe").into_os_string(),
                "--no-warnings=DEP0040".into(),
                package.join("cli.js").into_os_string(),
                "line 1\n中文 & %PATH%".into(),
            ]
        );
        assert!(resolve_in(shim.to_str().unwrap(), temp.path(), &[]).is_ok());
        Ok(())
    }

    #[test]
    fn native_executable_wins_and_batch_commands_do_not_run() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        std::fs::write(dir.join("demo.cmd"), "echo arbitrary %*")?;
        let dirs = [dir.to_owned()];
        assert!(resolve_in("demo", dir, &dirs).is_err());
        std::fs::write(dir.join("demo.exe"), "")?;
        let cmd = resolve_in("demo", dir, &dirs)?;
        assert_eq!(cmd.get_argv()[0], dir.join("demo.exe").as_os_str());
        assert!(resolve_in(r".\missing\demo", dir, &dirs).is_err());
        Ok(())
    }
}
