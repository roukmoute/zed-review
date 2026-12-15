use crate::{engine, gitlab};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use url::{Position, Url};

pub(crate) fn prepare(input: &str, base: Option<&str>, head: Option<&str>) -> Result<PathBuf> {
    ensure!(
        !input.is_empty(),
        "Choisis un dépôt Git ou une URL de revue."
    );
    if input.contains("://") {
        ensure!(
            base.is_none() && head.is_none(),
            "Les révisions d’une revue distante sont déterminées par la plateforme."
        );
        return Remote::parse(input)?.prepare();
    }
    let path = Path::new(input);
    let path = match path.strip_prefix("~") {
        Ok(relative) => dirs::home_dir()
            .context("Dossier personnel introuvable.")?
            .join(relative),
        Err(_) => path.to_owned(),
    };
    let repository = repository_root(&path)?;
    let head = commit(&repository, head.unwrap_or("HEAD"))?;
    let base = match base {
        Some(revision) => commit(&repository, revision)?,
        None => first_parent(&repository, &head)?,
    };
    create_local(&repository, None, &base, &head)
}

pub(crate) fn import(
    repository: &Path,
    gitlab: Option<&str>,
    github: Option<&str>,
    base: &str,
    head: &str,
) -> Result<PathBuf> {
    let repository = repository_root(repository)?;
    let url = match (gitlab, github) {
        (Some(input), None) => Some(gitlab_url(input)?),
        (None, Some(input)) => Some(Remote::github(input)?.url.into()),
        (None, None) => None,
        (Some(_), Some(_)) => anyhow::bail!("Choisis une seule destination pour la revue."),
    };
    validate_pair(base, head)?;
    ensure!(
        commit(&repository, base)? == base && commit(&repository, head)? == head,
        "Révisions importées introuvables dans le dépôt."
    );
    create_local(&repository, url.as_deref(), base, head)
}

fn repository_root(path: &Path) -> Result<PathBuf> {
    let root = git(path)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("Impossible d’ouvrir ce dossier avec Git.")?;
    ensure!(root.status.success(), "Choisis un dépôt Git local.");
    let root = String::from_utf8(root.stdout)?;
    Ok(dunce::canonicalize(root.trim_end_matches(['\r', '\n']))?)
}

fn git(path: &Path) -> Command {
    let mut command = engine::git(path);
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdin(Stdio::null());
    command
}

fn commit(repository: &Path, revision: &str) -> Result<String> {
    ensure!(
        !revision.is_empty()
            && !revision.starts_with('-')
            && !revision.chars().any(char::is_control),
        "Référence Git invalide."
    );
    let response = git(repository)
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ])
        .output()?;
    ensure!(
        response.status.success(),
        "Révision Git introuvable — {revision}"
    );
    Ok(String::from_utf8(response.stdout)?.trim().to_owned())
}

fn first_parent(repository: &Path, head: &str) -> Result<String> {
    let output = git(repository)
        .args(["rev-list", "--parents", "--max-count=1", head, "--"])
        .output()?;
    ensure!(output.status.success(), "Historique Git illisible.");
    let line = String::from_utf8(output.stdout)?;
    let mut commits = line.split_whitespace();
    ensure!(commits.next() == Some(head), "Historique Git inattendu.");
    Ok(commits.next().unwrap_or(head).to_owned())
}

fn validate_pair(base: &str, head: &str) -> Result<()> {
    ensure!(
        matches!(head.len(), 40 | 64)
            && base.len() == head.len()
            && [base, head].iter().all(|sha| sha
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                && !sha.bytes().all(|byte| byte == b'0')),
        "Identifiants de commits Git invalides."
    );
    Ok(())
}

pub(crate) fn demo(repository: &Path, base: &str, head: &str) -> Result<PathBuf> {
    let path = repository
        .to_str()
        .context("Chemin de démonstration illisible.")?;
    engine::create_session(
        "Démo · Facturation",
        None,
        base,
        head,
        None,
        |destination| checkout(destination, base, head, Origin::Local(path)),
    )
}

fn create_local(repository: &Path, url: Option<&str>, base: &str, head: &str) -> Result<PathBuf> {
    let path = repository.to_str().context("Chemin de dépôt invalide.")?;
    let gitlab = url.filter(|input| provider(input) == Some(Provider::GitLab));
    engine::create_session(
        url.unwrap_or(path),
        gitlab,
        base,
        head,
        None,
        |destination| checkout(destination, base, head, Origin::Local(path)),
    )
}

pub(crate) fn gitlab_url(input: &str) -> Result<String> {
    let source = Remote::parse(input)?;
    ensure!(
        source.provider == Provider::GitLab,
        "URL de MR GitLab attendue."
    );
    Ok(source.url.into())
}

pub(super) fn provider(url: &str) -> Option<Provider> {
    Remote::parse(url).ok().map(|remote| remote.provider)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Provider {
    GitLab,
    GitHub,
}

impl Provider {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
        }
    }

    pub(super) fn noun(self) -> &'static str {
        match self {
            Self::GitHub => "PR",
            Self::GitLab => "MR",
        }
    }

    pub(super) fn label(self, url: &str) -> String {
        let marker = match self {
            Self::GitHub => '#',
            Self::GitLab => '!',
        };
        let number = url.rsplit('/').next().unwrap_or_default();
        format!("{} {marker}{number}", self.noun())
    }
}

pub(super) struct Remote {
    provider: Provider,
    pub(super) url: Url,
    pub(super) project: String,
    pub(super) number: u64,
}

pub(super) fn remote_address(input: &str, malformed: &'static str) -> Result<(Provider, Url)> {
    let input = input.split(['?', '#']).next().context(malformed)?;
    let input = input.strip_suffix('/').unwrap_or(input);
    let url = Url::parse(input).context(malformed)?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some_and(|host| !host.starts_with('-'))
            && url.username().is_empty()
            && url.password().is_none()
            && url.port() != Some(0)
            && (url.as_str() == input
                || (url.path() == "/" && &url[..Position::BeforePath] == input)),
        "{malformed}"
    );
    let provider = if url.host_str() == Some("github.com") {
        ensure!(url.port().is_none(), "{malformed}");
        Provider::GitHub
    } else {
        Provider::GitLab
    };
    Ok((provider, url))
}

pub(super) fn valid_project(provider: Provider, project: &str) -> bool {
    project.contains('/')
        && (provider != Provider::GitHub || project.split('/').count() == 2)
        && project.split('/').all(|segment| {
            !segment.is_empty()
                && !segment.starts_with(['-', '.'])
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        })
}

impl Remote {
    pub(super) fn parse(input: &str) -> Result<Self> {
        let malformed = "Adresse HTTPS de MR GitLab ou de pull request GitHub attendue.";
        let (provider, url) = remote_address(input, malformed)?;
        let separator = match provider {
            Provider::GitHub => "/pull/",
            Provider::GitLab => "/-/merge_requests/",
        };
        let (project, number) = url
            .path()
            .strip_prefix('/')
            .and_then(|path| path.rsplit_once(separator))
            .context(malformed)?;
        ensure!(
            valid_project(provider, project)
                && !number.starts_with('0')
                && number.bytes().all(|c| c.is_ascii_digit()),
            "{malformed}"
        );
        Ok(Self {
            provider,
            project: project.to_owned(),
            number: number.parse().context(malformed)?,
            url,
        })
    }

    pub(super) fn github(input: &str) -> Result<Self> {
        let remote = Self::parse(input)?;
        ensure!(
            remote.provider == Provider::GitHub,
            "URL de PR GitHub attendue."
        );
        Ok(remote)
    }

    pub(super) fn github_metadata(&self) -> Result<Value> {
        let metadata = self.github_snapshot()?;
        ensure!(metadata["state"] == "open", "Cette PR n’est plus ouverte.");
        Ok(metadata)
    }

    fn github_snapshot(&self) -> Result<Value> {
        let metadata =
            crate::github::get(&format!("repos/{}/pulls/{}", self.project, self.number))?;
        ensure!(
            metadata["html_url"]
                .as_str()
                .is_some_and(|address| address.eq_ignore_ascii_case(self.url.as_str()))
                && metadata["number"] == self.number,
            "La PR retournée par GitHub ne correspond pas à cette revue."
        );
        Ok(metadata)
    }

    fn prepare(&self) -> Result<PathBuf> {
        let metadata = match self.provider {
            Provider::GitHub => self.github_snapshot()?,
            Provider::GitLab => gitlab::snapshot(&self.url)?,
        };
        let archived = match (self.provider, metadata["state"].as_str()) {
            (Provider::GitHub, Some("open")) | (Provider::GitLab, Some("opened")) => false,
            (Provider::GitHub, Some("closed")) | (Provider::GitLab, Some("closed" | "merged")) => {
                true
            }
            _ => anyhow::bail!("État de revue inconnu. Actualise la liste."),
        };
        let (base, head) = match self.provider {
            Provider::GitHub => (&metadata["base"]["sha"], &metadata["head"]["sha"]),
            Provider::GitLab => {
                let refs = &metadata["diff_refs"];
                ensure!(
                    metadata["sha"].is_null() || metadata["sha"] == refs["head_sha"],
                    "La MR évolue. Réessaie dans un instant."
                );
                (&refs["base_sha"], &refs["head_sha"])
            }
        };
        let base = base.as_str().context("Base de la revue indisponible.")?;
        let head = head
            .as_str()
            .context("Révision de la revue indisponible.")?;
        validate_pair(base, head)?;
        let publication_url = (self.provider == Provider::GitLab).then_some(self.url.as_str());
        let folder = engine::create_session(
            self.url.as_str(),
            publication_url,
            base,
            head,
            Some(archived),
            |destination| checkout(destination, base, head, Origin::Remote(self, archived)),
        )?;
        if self.provider == Provider::GitLab && !archived {
            crate::Review::refresh_private(&folder).context(
                "Actualisation des brouillons GitLab impossible. Ta copie reste disponible dans « Revues récentes ».",
            )?;
        }
        Ok(folder)
    }

    fn fetch(&self, destination: &Path, base: &str, head: &str, archived: bool) -> Result<()> {
        let https = format!("{}/{}.git", &self.url[..Position::BeforePath], self.project);
        let ssh = format!(
            "ssh://git@{}/{}.git",
            self.url.host_str().context("Hôte absent.")?,
            self.project,
        );
        let refs = match self.provider {
            Provider::GitLab => vec![format!(
                "refs/merge-requests/{}/head:refs/zed-review/head",
                self.number
            )],
            // The target branch may have advanced since the PR branched off.
            Provider::GitHub => vec![
                format!("refs/pull/{}/head:refs/zed-review/head", self.number),
                format!("{base}:refs/zed-review/base"),
            ],
        };
        let fetch = |access: Access| {
            let run = |refs: &[String]| {
                let mut command = git(destination);
                let remote = match access {
                    Access::Https => &https,
                    Access::Account => {
                        self.use_account(&mut command);
                        &https
                    }
                    Access::Ssh(agent) => {
                        if let Some(socket) = agent {
                            command.env("SSH_AUTH_SOCK", socket);
                        }
                        &ssh
                    }
                };
                fetch_command(command)
                    .env("LC_ALL", "C")
                    .arg(remote)
                    .args(refs)
                    .output()
                    .map(Fetch::from_output)
            };
            // GitLab eventually removes refs/merge-requests/:iid/head after
            // closure. The pinned commits can still be available in the repo.
            let fetched = run(&refs)?;
            if !archived || fetched != Fetch::MissingRef {
                return Ok(fetched);
            }
            run(&[
                format!("{head}:refs/zed-review/head"),
                format!("{base}:refs/zed-review/base"),
            ])
        };
        let attempts = [Access::Https, Access::Account, Access::Ssh(None)];
        for access in attempts {
            let result = fetch(access)?;
            // Desktop launchers can inherit a different agent than the terminal.
            #[cfg(unix)]
            let result = if matches!(access, Access::Ssh(None))
                && result == Fetch::KeyRejected
                && let Some(socket) = bitwarden_socket()
            {
                fetch(Access::Ssh(Some(&socket)))?
            } else {
                result
            };
            match result {
                Fetch::Ready => return Ok(()),
                Fetch::MissingRef => anyhow::bail!(
                    "Révision de la revue introuvable sur le serveur. Actualise la liste des revues."
                ),
                Fetch::HostKey => anyhow::bail!(
                    "Git ne reconnaît pas la clé du serveur SSH. Vérifie l’identité du serveur avant de réessayer."
                ),
                Fetch::KeyRejected if matches!(access, Access::Ssh(_)) => anyhow::bail!(
                    "Git n’a pas pu lire le dépôt en HTTPS et le serveur a refusé la clé SSH. Vérifie le droit de lecture du code et la clé proposée par ton agent SSH."
                ),
                Fetch::Failed | Fetch::KeyRejected => {}
            }
        }
        anyhow::bail!(
            "La revue est visible sur {}, mais Git n’a pas pu récupérer le code de {}. Vérifie l’accès en lecture au dépôt et la connexion au serveur.",
            self.provider.name(),
            self.project
        )
    }

    fn use_account(&self, command: &mut Command) {
        let helper = match self.provider {
            Provider::GitLab => {
                gitlab::configure_account(command, &self.url);
                "glab"
            }
            Provider::GitHub => {
                command
                    .env("GH_HOST", "github.com")
                    .env("GH_PROMPT_DISABLED", "1");
                "gh"
            }
        };
        // Keep the CLI credential inside Git's helper protocol. Reset other
        // helpers so they cannot store it, and limit this retry to one origin.
        let origin = &self.url[..Position::BeforePath];
        command.args([
            "-c",
            "credential.helper=",
            "-c",
            &format!("credential.{origin}.helper=!{helper} auth git-credential"),
            "-c",
            "http.followRedirects=false",
        ]);
    }
}

#[derive(Clone, Copy)]
enum Access<'a> {
    Https,
    Account,
    Ssh(Option<&'a Path>),
}

#[derive(PartialEq, Eq)]
enum Fetch {
    Ready,
    MissingRef,
    KeyRejected,
    HostKey,
    Failed,
}

impl Fetch {
    fn from_output(output: std::process::Output) -> Self {
        if output.status.success() {
            return Self::Ready;
        }
        // Git errors may contain a rewritten URL or a credential.
        let error = String::from_utf8_lossy(&output.stderr);
        if error.contains("couldn't find remote ref") || error.contains("not our ref") {
            Self::MissingRef
        } else if error.contains("Host key verification failed") {
            Self::HostKey
        } else if error.contains("Permission denied (publickey")
            || error.contains("agent refused operation")
            || error.contains("Too many authentication failures")
        {
            Self::KeyRejected
        } else {
            Self::Failed
        }
    }
}

#[cfg(unix)]
fn bitwarden_socket() -> Option<PathBuf> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let home = dirs::home_dir()?;
    let owner = home.metadata().ok()?.uid();
    let current = std::env::var_os("SSH_AUTH_SOCK").and_then(|path| fs::metadata(path).ok());
    [
        ".bitwarden-ssh-agent.sock",
        #[cfg(target_os = "linux")]
        ".var/app/com.bitwarden.desktop/data/.bitwarden-ssh-agent.sock",
        #[cfg(target_os = "linux")]
        "snap/bitwarden/current/.bitwarden-ssh-agent.sock",
        #[cfg(target_os = "macos")]
        "Library/Containers/com.bitwarden.desktop/Data/.bitwarden-ssh-agent.sock",
    ]
    .into_iter()
    .map(|name| home.join(name))
    .find(|path| {
        path.symlink_metadata().is_ok_and(|info| {
            info.file_type().is_socket()
                && info.uid() == owner
                && current
                    .as_ref()
                    .is_none_or(|active| (info.dev(), info.ino()) != (active.dev(), active.ino()))
        })
    })
}

enum Origin<'a> {
    Local(&'a str),
    Remote(&'a Remote, bool),
}

// Do not keep a remote or a FETCH_HEAD containing a rewritten URL or credentials.
fn fetch_command(mut command: Command) -> Command {
    command.args([
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--update-shallow",
        "--",
    ]);
    command
}

fn checkout(destination: &Path, base: &str, head: &str, source: Origin<'_>) -> Result<()> {
    validate_pair(base, head)?;
    fs::create_dir(destination)?;
    let object_format = if head.len() == 64 { "sha256" } else { "sha1" };
    ensure!(
        git(destination)
            .args([
                "init",
                "--quiet",
                "--template=",
                &format!("--object-format={object_format}")
            ])
            .output()?
            .status
            .success(),
        "Impossible de créer le dépôt de revue."
    );
    match source {
        Origin::Remote(remote, archived) => remote.fetch(destination, base, head, archived)?,
        Origin::Local(repository) => ensure!(
            fetch_command(git(destination))
                .env("GIT_ALLOW_PROTOCOL", "file")
                .args([
                    repository,
                    &format!("{head}:refs/zed-review/head"),
                    &format!("{base}:refs/zed-review/base")
                ])
                .output()?
                .status
                .success(),
            "Impossible de copier les deux révisions depuis le dépôt local."
        ),
    }
    ensure!(
        commit(destination, "refs/zed-review/head")? == head && commit(destination, base)? == base,
        "Les révisions ont changé depuis l’ouverture de la revue. Réessaie."
    );
    ensure!(
        git(destination)
            .args([
                "checkout",
                "--quiet",
                "--no-recurse-submodules",
                "--detach",
                head,
                "--"
            ])
            .output()?
            .status
            .success(),
        "Impossible d’extraire le code à relire."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_urls_cannot_switch_providers() -> Result<()> {
        let merge_request = "https://gitlab.example:8443/team/subgroup/project/-/merge_requests/12";
        assert_eq!(
            gitlab_url(&format!("{merge_request}/?view=inline#note_17"))?,
            merge_request
        );
        let pull_request = "https://github.com/team/project/pull/42";
        let remote = Remote::parse(&format!("{pull_request}#discussion_r1234"))?;
        assert!(remote.provider == Provider::GitHub);
        assert_eq!(remote.url.as_str(), pull_request);
        assert_eq!(remote.project, "team/project");
        assert_eq!(remote.number, 42);
        assert!(gitlab_url(pull_request).is_err());
        assert!(Remote::github(merge_request).is_err());
        assert_eq!(Remote::github(pull_request)?.number, 42);
        for malformed in [
            "https://github.com/team/sub/project/pull/42",
            "https://github.com:8443/team/project/pull/42",
            "https://github.com/team/project/-/merge_requests/42",
            "https://github.com.example/team/project/pull/42",
            "https://gitlab.example//team/project/-/merge_requests/12",
            "https://gitlab.example/team/project/-/merge_requests/0",
            "https://gitlab.example/team/project/-/merge_requests/012",
            "https://gitlab.example/team/project/-/merge_requests/12/other",
            "https://gitlab.example/group/../team/project/-/merge_requests/12",
            "https://gitlab.example/team%2Fgroup/project/-/merge_requests/12",
            "https://name:token@gitlab.example/team/project/-/merge_requests/12",
            "http://gitlab.example/team/project/-/merge_requests/12",
            "file:///tmp/repo/-/merge_requests/12",
        ] {
            assert!(Remote::parse(malformed).is_err(), "{malformed}");
        }
        Ok(())
    }

    #[test]
    fn validate_complete_commit_ids() {
        let sha = "a".repeat(40);
        let long_sha = "b".repeat(64);
        assert!(validate_pair(&sha, &sha).is_ok());
        assert!(validate_pair(&long_sha, &long_sha).is_ok());
        for invalid in ["main", "--all", &long_sha, &"0".repeat(40), &"z".repeat(40)] {
            assert!(validate_pair(invalid, &sha).is_err());
            assert!(validate_pair(&sha, invalid).is_err());
        }
    }

    #[test]
    fn isolated_checkout_uses_only_committed_data_and_preserves_a_detached_source() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("local repo");
        fs::create_dir(&source)?;
        let run = |args: &[&str]| -> Result<()> {
            let output = git(&source)
                .env("GIT_CONFIG_GLOBAL", engine::NULL_DEVICE)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()?;
            ensure!(
                output.status.success(),
                "git {args:?} — {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(())
        };
        run(&["init", "--quiet", "--template="])?;
        let file = source.join("hello.txt");
        fs::write(&file, "first")?;
        run(&["add", "hello.txt"])?;
        run(&["commit", "-m", "initial"])?;
        let base = commit(&source, "HEAD")?;
        assert_eq!(first_parent(&source, &base)?, base);
        run(&["checkout", "--detach"])?;
        fs::write(&file, "review")?;
        run(&["commit", "-am", "second"])?;
        let head = commit(&source, "HEAD")?;
        assert_eq!(first_parent(&source, &head)?, base);
        assert_eq!(commit(&source, "HEAD~1")?, base);
        assert!(commit(&source, "--all").is_err());
        fs::write(&file, "uncommitted")?;
        let destination = temp.path().join("checkout");
        checkout(
            &destination,
            &base,
            &head,
            Origin::Local(source.to_str().context("test path")?),
        )?;
        assert_eq!(commit(&destination, "HEAD")?, head);
        assert_eq!(fs::read_to_string(destination.join("hello.txt"))?, "review");
        assert_eq!(fs::read_to_string(file)?, "uncommitted");
        for repository in [&source, &destination] {
            assert!(
                !git(repository)
                    .args(["symbolic-ref", "-q", "HEAD"])
                    .output()?
                    .status
                    .success()
            );
        }
        assert!(!destination.join(".git/FETCH_HEAD").exists());
        assert!(git(&destination).arg("remote").output()?.stdout.is_empty());
        Ok(())
    }
}
