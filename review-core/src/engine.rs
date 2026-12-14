use crate::source::{self, Provider};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Session {
    pub source: String,
    pub gitlab_url: Option<String>,
    pub base: String,
    pub head: String,
}

impl Session {
    // Keep the 0.1.0 session key. GitHub reviews already stored the canonical
    // PR as their source. A local checkout always has an absolute path.
    pub(super) fn provider(&self) -> Option<Provider> {
        if self.gitlab_url.is_some() {
            return Some(Provider::GitLab);
        }
        let remote = source::Remote::github(&self.source).ok()?;
        (remote.url.as_str() == self.source).then_some(Provider::GitHub)
    }

    pub fn key(&self) -> Result<String> {
        let hash = Sha256::digest(serde_json::to_vec(self)?);
        Ok(format!("{hash:x}")[..32].to_owned())
    }
}

pub(crate) fn git(repo: &Path) -> Command {
    let mut command = Command::new("git");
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
        .arg(repo)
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
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&reviews)?;
    let path = path.canonicalize()?;
    ensure!(
        reviews.canonicalize()? == path.join("reviews"),
        "Bibliothèque invalide."
    );
    Ok(path)
}

pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Dossier manquant")?)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn regular_under(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && path.canonicalize().is_ok_and(|p| p == path)
        && path.symlink_metadata().is_ok_and(|m| m.is_file())
}

pub(crate) fn acquire_review(folder: &Path) -> Result<File> {
    ensure!(
        folder.parent() == Some(data_dir()?.join("reviews").as_path())
            && folder.canonicalize()? == folder,
        "Répertoire de revue invalide."
    );
    let path = folder.join("operation.lock");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    file.try_lock()
        .context("Une opération est déjà en cours sur cette revue.")?;
    let locked = file.metadata()?;
    let current = path.symlink_metadata()?;
    ensure!(
        locked.is_file()
            && locked.nlink() == 1
            && locked.ino() == current.ino()
            && locked.dev() == current.dev(),
        "Verrou de revue invalide."
    );
    Ok(file)
}

pub(crate) fn load_review(folder: &Path) -> Result<Session> {
    let path = folder.join("review.json");
    ensure!(regular_under(folder, &path), "Revue introuvable.");
    let session: Session = serde_json::from_slice(&fs::read(path)?)?;
    let checkout = folder.join("checkout");
    ensure!(
        folder == data_dir()?.join("reviews").join(session.key()?)
            && checkout.canonicalize()? == checkout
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
    checkout_builder: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let session = Session {
        source: source.into(),
        gitlab_url: url.map(str::to_owned),
        base: base.into(),
        head: head.into(),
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
    ensure!(
        load_review(&folder)? == session,
        "Cette revue ne correspond pas au dépôt."
    );
    Ok(folder)
}
