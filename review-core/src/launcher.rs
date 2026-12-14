use crate::{Draft, Handoff, Proposal, Review, engine, source, source_path, tracked_source};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const HELP: &str = "Zed Review · independent code review for Git, GitHub and GitLab

  zed-review                              Open the library
  zed-review --browse [ID]                Browse merge requests and pull requests
  zed-review PATH [--base REF] [--head REF]
  zed-review HTTPS_MR_OR_PR_URL
  zed-review --import FILE.json
  zed-review --list
  zed-review --open ID
  zed-review --export ID                  Print Markdown to stdout
  zed-review --demo                       Open a local sample

Add --prepare-only to prepare a checkout and print the review directory
without launching the editor. No command publishes a comment.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    version: u32,
    repository: PathBuf,
    base: String,
    head: String,
    gitlab_url: Option<String>,
    github_url: Option<String>,
    #[serde(default)]
    warning: String,
    comments: Vec<Proposal>,
}

fn import(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_file() && path.metadata()?.len() <= 16 * 1024 * 1024,
        "Le fichier d’import doit être un fichier JSON de moins de 16 Mio."
    );
    let input: Import = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        input.version == 1 && input.repository.is_absolute(),
        "Format de revue invalide."
    );
    for comment in &input.comments {
        let target = comment.target()?;
        ensure!(
            input.github_url.is_none() || !matches!(target, crate::Target::Reply { .. }),
            "Les réponses aux fils GitLab ne peuvent pas être envoyées sur GitHub."
        );
    }
    let folder = source::import(
        &input.repository,
        input.gitlab_url.as_deref(),
        input.github_url.as_deref(),
        &input.base,
        &input.head,
    )?;
    append(&folder, input.comments, input.warning)?;
    Ok(folder)
}

fn append(folder: &Path, comments: Vec<Proposal>, warning: String) -> Result<()> {
    let _lock = engine::acquire_review(folder)?;
    let mut review = Review::load(folder)?;
    let mut ids = review
        .drafts
        .iter()
        .map(|d| d.id.clone())
        .collect::<BTreeSet<_>>();
    for comment in comments {
        let draft = Draft::imported(
            &folder.join("checkout"),
            &review.runtime,
            &review.link,
            &review.head,
            &comment,
        )?;
        if ids.insert(draft.id) {
            review.link.imports.push(comment);
        }
    }
    review.link.warning = warning;
    review.link.save(folder)
}

fn stored(id: &str) -> Result<PathBuf> {
    ensure!(
        id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "Identifiant de revue invalide."
    );
    let folder = engine::data_dir()?.join("reviews").join(id);
    engine::load_review(&folder)?;
    Ok(folder)
}

pub(crate) struct Entry {
    pub id: String,
    pub source: String,
    pub head: String,
    pub count: usize,
    pub archived: bool,
}

pub(crate) fn list() -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(engine::data_dir()?.join("reviews"))? {
        let folder = item?.path();
        if let Ok(session) = engine::load_review(&folder) {
            let time = folder.join(crate::STORE).metadata()?.modified()?;
            let state = Handoff::read(&folder)?;
            let count = state.imports.len()
                + state.manual.len()
                + state
                    .receipts
                    .iter()
                    .filter(|(id, receipt)| id.starts_with("summary-") && receipt.is_some())
                    .count();
            entries.push((
                time,
                Entry {
                    id: session.key()?,
                    source: session.source,
                    head: session.head,
                    count,
                    archived: session.archived,
                },
            ));
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

pub(crate) fn export(id: &str) -> Result<String> {
    use std::fmt::Write;
    let review = Review::load(&stored(id)?)?;
    let mut output = format!(
        "# Revue de code\n\n{}\n\n`{}` → `{}`\n",
        review.url, review.base, review.head
    );
    if !review.warning.is_empty() {
        writeln!(output, "\n{}", review.warning)?;
    }
    for draft in &review.drafts {
        writeln!(
            output,
            "\n## {} · {}\n\n{}\n\n{}",
            draft.title,
            draft.destination,
            draft.status(&review.link),
            draft.body
        )?;
    }
    Ok(output)
}

fn first_file(review: &Review) -> Result<Option<OsString>> {
    let checkout = review.folder.join("checkout");
    if let Some(location) = review
        .drafts
        .iter()
        .filter(|d| d.visible(&review.link) && d.location.is_some())
        .min_by_key(|d| d.published.is_some())
        .and_then(|draft| draft.location.as_ref())
    {
        let mut path = checkout.join(&location.path).into_os_string();
        path.push(format!(":{}", location.end));
        return Ok(Some(path));
    }
    let revisions = if source::provider(&review.url) == Some(source::Provider::GitHub) {
        format!("{}...{}", review.base, review.head)
    } else {
        format!("{}..{}", review.base, review.head)
    };
    for args in [
        &[
            "diff",
            "--no-ext-diff",
            "--name-only",
            "--diff-filter=ACMRT",
            "-z",
            &revisions,
            "--",
        ][..],
        &["ls-files", "-z"][..],
    ] {
        let result = engine::git(&checkout).args(args).output()?;
        ensure!(
            result.status.success(),
            "Impossible de lister les fichiers de la revue."
        );
        for name in result.stdout.split(|byte| *byte == 0) {
            let Ok(path) = std::str::from_utf8(name) else {
                continue;
            };
            if source_path(path) && tracked_source(&checkout, path) {
                return Ok(Some(checkout.join(path).into_os_string()));
            }
        }
    }
    Ok(None)
}

pub(crate) fn open(folder: &Path) -> Result<()> {
    let review = Review::load(folder)?;
    // LaunchServices reopens the library and drops the custom profile when
    // asked to open the outer .app. Start the bundled editor directly instead.
    #[cfg(target_os = "macos")]
    let cli = std::env::current_exe()?;
    #[cfg(not(target_os = "macos"))]
    let cli = std::env::var_os("ZED_REVIEW_CLI").context("Utilise le lanceur zed-review.")?;
    let profile = std::env::var_os("ZED_REVIEW_PROFILE").context("Profil Zed Review absent.")?;
    let mut command = engine::command(cli);
    command
        .env("ZED_REVIEW_DATA", engine::data_dir()?)
        .arg("--user-data-dir")
        .arg(profile)
        .arg(folder.join("checkout"));
    if let Some(file) = first_file(&review)? {
        command.arg(file);
    }
    #[cfg(target_os = "macos")]
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Échec du lancement de Zed Review.")?;
    #[cfg(not(target_os = "macos"))]
    ensure!(
        command.status()?.success(),
        "Échec du lancement de Zed Review."
    );
    Ok(())
}

pub(crate) fn demo() -> Result<PathBuf> {
    let temp = tempfile::tempdir_in(engine::data_dir()?)?;
    let repo = temp.path();
    let git = |args: &[&str]| -> Result<String> {
        let result = engine::git(repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", engine::NULL_DEVICE)
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .args([
                "-c",
                "user.name=Review",
                "-c",
                "user.email=demo@example.org",
            ])
            .args(args)
            .output()?;
        ensure!(
            result.status.success(),
            "Création du dépôt de démonstration impossible."
        );
        Ok(String::from_utf8(result.stdout)?.trim().to_owned())
    };
    git(&["init", "--quiet"])?;
    let file = repo.join("invoice.js");
    fs::write(
        &file,
        "export function total(items) {\n  return items.reduce((sum, item) => sum + item.price, 0)\n}\n",
    )?;
    git(&["add", "invoice.js"])?;
    git(&["commit", "-qm", "Compute invoice total"])?;
    let base = git(&["rev-parse", "HEAD"])?;
    fs::write(
        &file,
        "export function total(items) {\n  return items.reduce((sum, item) => sum + item.price, 0)\n}\n\nexport function checkout(items, discount) {\n  const amount = total(items) - discount\n  return amount\n}\n",
    )?;
    git(&["commit", "-qam", "Apply discount"])?;
    let head = git(&["rev-parse", "HEAD"])?;
    let folder = source::demo(repo, &base, &head)?;
    append(&folder, vec![Proposal {
        title:"Montant de la facture".into(), body:"Que se passe-t-il si la remise dépasse le total ?\n\n```suggestion:-0+0\n  const amount = Math.max(0, total(items) - discount)\n```".into(),
        path:Some("invoice.js".into()),start:Some(6),end:Some(6),discussion:None,
    }], String::new())?;
    Ok(folder)
}

pub(crate) fn run(args: &[OsString]) -> Result<()> {
    match run_with_output(args, &mut io::stdout()) {
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            Ok(())
        }
        result => result,
    }
}

fn run_with_output(args: &[OsString], out: &mut impl Write) -> Result<()> {
    match args {
        [] => return crate::library::show(crate::library::Start::Recent),
        [flag] if flag == "--browse" => return crate::library::show(crate::library::Start::Browse),
        [flag, id] if flag == "--browse" => {
            let id = id.to_str().context("Identifiant de revue invalide.")?;
            let session = engine::load_review(&stored(id)?)?;
            return crate::library::show(crate::library::Start::Current(session.source));
        }
        _ => {}
    }
    let mut base = None;
    let mut head = None;
    let mut prepare = false;
    let mut positional = Vec::new();
    let mut iter = args
        .iter()
        .map(|arg| arg.to_str().context("Argument UTF-8 attendu."));
    while let Some(arg) = iter.next() {
        match arg? {
            "--prepare-only" => prepare = true,
            "--base" => base = Some(iter.next().context("--base REF")??),
            "--head" => head = Some(iter.next().context("--head REF")??),
            value => positional.push(value),
        }
    }
    let folder = match positional.as_slice() {
        [input] if !input.starts_with('-') => source::prepare(input, base, head)?,
        _ if base.is_some() || head.is_some() => bail!("Choisis un dépôt pour --base et --head."),
        ["--help" | "-h"] => {
            writeln!(out, "{HELP}")?;
            return Ok(());
        }
        ["--version"] => {
            writeln!(out, "Zed Review {}", env!("CARGO_PKG_VERSION"))?;
            return Ok(());
        }
        ["--list"] => {
            for entry in list()? {
                writeln!(
                    out,
                    "{}  {}  {}  {}",
                    entry.id, entry.head, entry.count, entry.source
                )?;
            }
            return Ok(());
        }
        ["--export", id] => {
            write!(out, "{}", export(id)?)?;
            return Ok(());
        }
        ["--demo"] => demo()?,
        ["--open", id] => stored(id)?,
        ["--import", path] => import(Path::new(path))?,
        _ => bail!("{HELP}"),
    };
    if prepare {
        Review::load(&folder)?;
        writeln!(out, "{}", folder.display())?;
        Ok(())
    } else {
        open(&folder)
    }
}
