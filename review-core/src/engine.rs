use crate::source::{self, Provider};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Session {
    pub source: String,
    pub gitlab_url: Option<String>,
    pub base: String,
    pub head: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

impl Session {
    // Keep the 0.1.0 session key. GitHub reviews already stored the canonical
    // PR as their source. A local checkout always has an absolute path.
    pub(super) fn provider(&self) -> Option<Provider> {
        if self.archived {
            return None;
        }
        if self.gitlab_url.is_some() {
            return Some(Provider::GitLab);
        }
        let remote = source::Remote::github(&self.source).ok()?;
        (remote.url.as_str() == self.source).then_some(Provider::GitHub)
    }

    pub fn key(&self) -> Result<String> {
        // Closing and reopening a request must retain the same checkout and drafts.
        let identity = Self {
            archived: false,
            ..self.clone()
        };
        let hash = Sha256::digest(serde_json::to_vec(&identity)?);
        Ok(format!("{hash:x}")[..32].to_owned())
    }
}

pub(crate) const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg(unix)]
    {
        Command::new(program)
    }
    #[cfg(windows)]
    {
        let mut command = Command::new(program);
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        command
    }
}

pub(super) fn api_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = command(program);
    // Keep host credentials independent of the reviewed repository's config.
    #[cfg(unix)]
    command.current_dir("/");
    #[cfg(windows)]
    command.current_dir(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
    command
}

pub(crate) fn git(repo: &Path) -> Command {
    let mut command = command("git");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(name);
    }
    command
        .arg("-C")
        .arg(dunce::simplified(repo))
        .args(["-c", "core.hooksPath=/dev/null"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    command
}

pub(crate) fn data_dir() -> Result<PathBuf> {
    let path = std::env::var_os("ZED_REVIEW_DATA")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|dir| dir.join("zed-review/data")))
        .context("Dossier de données introuvable.")?;
    ensure!(
        path.is_absolute(),
        "ZED_REVIEW_DATA doit être un chemin absolu."
    );
    let reviews = path.join("reviews");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(&reviews)?;
    let path = dunce::canonicalize(path)?;
    ensure!(
        dunce::canonicalize(reviews)? == path.join("reviews"),
        "Bibliothèque invalide."
    );
    Ok(path)
}

pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Dossier manquant")?)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    // Windows cannot flush a directory handle. Flush the renamed file while
    // we still hold the writable handle, before recording a remote operation.
    #[cfg(windows)]
    file.persist(path)?.sync_all()?;
    #[cfg(unix)]
    file.persist(path)?;
    Ok(())
}

pub(super) fn single_link(path: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        Ok(path.symlink_metadata()?.nlink() == 1)
    }

    #[cfg(windows)]
    {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        ordinary_file(&file)
    }
}

#[cfg(windows)]
fn ordinary_file(file: &File) -> std::io::Result<bool> {
    let info = winapi_util::file::information(file)?;
    Ok(file.metadata()?.is_file()
        && info.file_attributes() & u64::from(FILE_ATTRIBUTE_REPARSE_POINT) == 0
        && info.number_of_links() == 1)
}

pub(crate) fn regular_under(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && dunce::canonicalize(path).is_ok_and(|p| p == path)
        && path.symlink_metadata().is_ok_and(|m| m.is_file())
}

pub(crate) fn acquire_review(folder: &Path) -> Result<File> {
    ensure!(
        folder.parent() == Some(data_dir()?.join("reviews").as_path())
            && dunce::canonicalize(folder)? == folder,
        "Répertoire de revue invalide."
    );
    open_lock(folder, "operation.lock", |file| {
        file.try_lock()
            .context("Une opération est déjà en cours sur cette revue.")
    })
}

fn open_lock(folder: &Path, name: &str, lock: impl FnOnce(&File) -> Result<()>) -> Result<File> {
    let path = folder.join(name);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    // Without FILE_SHARE_DELETE the file cannot be replaced while locked.
    #[cfg(windows)]
    options
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(&path)?;
    lock(&file)?;
    #[cfg(unix)]
    let valid = {
        let locked = file.metadata()?;
        let current = path.symlink_metadata()?;
        locked.is_file()
            && locked.nlink() == 1
            && locked.ino() == current.ino()
            && locked.dev() == current.dev()
    };
    #[cfg(windows)]
    let valid = ordinary_file(&file)? && regular_under(folder, &path);
    ensure!(valid, "Verrou de revue invalide.");
    Ok(file)
}

// Each macOS editor and the picker have their own process. A shared lock
// counts them without keeping a list of PIDs that can go stale after a crash.
pub struct ReviewWindow(File);

impl ReviewWindow {
    pub fn register() -> Result<Self> {
        Self::in_directory(&data_dir()?)
    }

    fn in_directory(data: &Path) -> Result<Self> {
        open_lock(data, "windows.lock", |file| Ok(file.try_lock_shared()?)).map(Self)
    }

    pub fn return_if_last(self, open_library: impl FnOnce() -> Result<()>) -> Result<()> {
        self.0.unlock()?;
        match self.0.try_lock() {
            Ok(()) => open_library(),
            Err(std::fs::TryLockError::WouldBlock) => Ok(()),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

pub(crate) fn load_review(folder: &Path) -> Result<Session> {
    let path = folder.join("review.json");
    ensure!(regular_under(folder, &path), "Revue introuvable.");
    let session: Session = serde_json::from_slice(&fs::read(path)?)?;
    let checkout = folder.join("checkout");
    ensure!(
        folder == data_dir()?.join("reviews").join(session.key()?)
            && dunce::canonicalize(&checkout)? == checkout
            && checkout.is_dir()
            && [&session.base, &session.head]
                .iter()
                .all(|sha| matches!(sha.len(), 40 | 64)
                    && sha.bytes().all(|b| b.is_ascii_hexdigit())),
        "Emplacement ou révision de revue invalide."
    );
    if let Some(url) = &session.gitlab_url {
        ensure!(
            url == &session.source && crate::source::gitlab_url(url)? == *url,
            "URL de revue invalide."
        );
    }
    Ok(session)
}

pub(crate) fn create_session(
    source: &str,
    url: Option<&str>,
    base: &str,
    head: &str,
    archived: Option<bool>,
    checkout_builder: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let mut session = Session {
        source: source.into(),
        gitlab_url: url.map(str::to_owned),
        base: base.into(),
        head: head.into(),
        archived: archived.unwrap_or(false),
    };
    let library = data_dir()?.join("reviews");
    let key = session.key()?;
    let folder = library.join(&key);
    // Build elsewhere on the same filesystem. A failed checkout must never
    // replace an existing review or leave a partial one in the library.
    if !folder.try_exists()? {
        let staging = tempfile::tempdir_in(&library)?;
        let checkout = staging.path().join("checkout");
        checkout_builder(&checkout)?;
        crate::check_checkout(&checkout, head)?;
        write_atomic(
            &staging.path().join("review.json"),
            &serde_json::to_vec(&session)?,
        )?;
        crate::Handoff {
            run_id: key,
            ..Default::default()
        }
        .save(staging.path())?;
        if let Err(error) = fs::rename(staging.path(), &folder)
            && !folder.try_exists()?
        {
            return Err(error.into());
        }
    }
    let stored = load_review(&folder)?;
    // An offline import carries no evidence that a request has reopened.
    if archived.is_none() {
        session.archived = stored.archived;
    }
    if session != stored {
        let _lock = acquire_review(&folder)?;
        let mut current = load_review(&folder)?;
        current.archived = session.archived;
        ensure!(
            current == session,
            "Cette revue ne correspond pas au dépôt."
        );
        write_atomic(&folder.join("review.json"), &serde_json::to_vec(&session)?)?;
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_editor_returns_to_recent_reviews() -> Result<()> {
        let data = tempfile::tempdir()?;
        let data = dunce::canonicalize(data.path())?;
        let first = ReviewWindow::in_directory(&data)?;
        let second = ReviewWindow::in_directory(&data)?;
        first.return_if_last(|| anyhow::bail!("another editor is open"))?;
        let mut opened = false;
        second.return_if_last(|| {
            opened = true;
            Ok(())
        })?;
        assert!(opened);
        Ok(())
    }

    #[test]
    fn existing_picker_suppresses_return_and_quit_releases_its_lock() -> Result<()> {
        let data = tempfile::tempdir()?;
        let data = dunce::canonicalize(data.path())?;
        let picker = ReviewWindow::in_directory(&data)?;
        let editor = ReviewWindow::in_directory(&data)?;
        editor.return_if_last(|| anyhow::bail!("duplicate picker"))?;
        drop(picker);
        let editor = ReviewWindow::in_directory(&data)?;
        let failed = editor.return_if_last(|| anyhow::bail!("launch failed"));
        assert!(failed.is_err());
        let mut retried = false;
        ReviewWindow::in_directory(&data)?.return_if_last(|| {
            retried = true;
            Ok(())
        })?;
        assert!(retried);
        Ok(())
    }
}
