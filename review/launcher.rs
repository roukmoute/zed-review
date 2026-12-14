//! Native entry point for Finder and Explorer. Keep user data outside the bundle.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(target_os = "macos")]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn directory(key: &str, fallback: &Path) -> io::Result<PathBuf> {
    let path = env::var_os(key)
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback.to_owned());
    if !path.is_absolute() {
        return Err(io::Error::other(format!("{key} must be an absolute path")));
    }
    Ok(path)
}

fn launch() -> io::Result<ExitCode> {
    let exe = env::current_exe()?;
    let bin = exe
        .parent()
        .ok_or_else(|| io::Error::other("Missing application directory"))?;
    #[cfg(target_os = "macos")]
    let (base, editor, cli, defaults) = (
        directory("HOME", Path::new(""))?.join("Library/Application Support/Zed Review"),
        bin.join("zed"),
        bin.join("cli"),
        bin.join("../Resources/settings.json"),
    );
    #[cfg(windows)]
    let (base, editor, cli, defaults) = (
        directory("LOCALAPPDATA", Path::new(""))?.join("Zed Review"),
        bin.join("app/Zed.exe"),
        bin.join("app/bin/zed.exe"),
        bin.join("app/settings.json"),
    );

    let profile = directory("ZED_REVIEW_PROFILE", &base.join("profile"))?;
    let data = directory("ZED_REVIEW_DATA", &base.join("data"))?;
    let config = profile.join("config");
    fs::create_dir_all(&config)?;
    let settings = fs::read(defaults)?;
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(config.join("settings.json"))
    {
        Ok(mut file) => file.write_all(&settings)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let mut command = Command::new(editor);
    command
        .env("ZED_REVIEW_PROFILE", profile)
        .env("ZED_REVIEW_DATA", data)
        .env("ZED_REVIEW_CLI", cli)
        .arg("--review")
        .args(env::args_os().skip(1));

    #[cfg(target_os = "macos")]
    {
        // Finder does not load the shell's Homebrew paths for gh and glab.
        let mut paths: Vec<_> =
            env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect();
        paths.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            directory("HOME", Path::new(""))?.join(".local/bin"),
        ]);
        command.env("PATH", env::join_paths(paths).map_err(io::Error::other)?);
        Err(command.exec())
    }
    #[cfg(windows)]
    {
        // A GUI application started from Explorer has no console. Provide
        // explicit pipes for CLI consumers including automation and imports.
        let result = command.creation_flags(0x08000000).output()?;
        io::stdout().write_all(&result.stdout)?;
        io::stderr().write_all(&result.stderr)?;
        Ok(if result.status.success() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

fn main() -> io::Result<ExitCode> {
    launch()
}
