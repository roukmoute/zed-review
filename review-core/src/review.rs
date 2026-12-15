//! The only authority for a Zed review is the local session outside the clone.
//! No forge URLs, shell commands or comment bodies come from LSP arguments.
mod appearance;
mod batch;
mod browser;
mod card;
mod catalog;
mod editor;
mod engine;
mod formatting;
mod github;
mod gitlab;
mod launcher;
mod library;
mod lsp;
mod private_drafts;
mod source;
mod submission;

use anyhow::{Context, Result, bail, ensure};
use engine::regular_under;
use serde::{Deserialize, Serialize};
use source::Provider;

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub use editor::run_editor;
pub use engine::ReviewWindow;
pub use lsp::serve;

const STORE: &str = "zed.json";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Decision {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Serialize, Deserialize)]
struct Manual {
    id: String,
    path: String,
    start: u32,
    end: u32,
    body: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Handoff {
    run_id: String,
    #[serde(default)]
    imports: Vec<Proposal>,
    #[serde(default)]
    warning: String,
    // Keyed by the original proposal, even when the edited text changes.
    #[serde(default)]
    edits: BTreeMap<String, String>,
    // A published note keeps its last confirmed text until the server accepts the
    // correction. A local save must never turn it back into a new proposal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    corrections: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    note_ids: BTreeMap<String, u64>,
    #[serde(default)]
    manual: Vec<Manual>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    general: Vec<String>,
    // Only explicit local choices join the next submission. Imports never
    // supply this set, even when they append drafts to an active review.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pending: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    gitlab_drafts: BTreeMap<String, gitlab::DraftNote>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    github_drafts: BTreeMap<String, github::DraftNote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    github_summary: Option<github::summary::Summary>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    published_summaries: BTreeMap<String, Vec<github::summary::Part>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    draft_creations: BTreeMap<String, private_drafts::Creation>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    missing_drafts: BTreeSet<String>,
    // Retain receipts across filters and rounds. None means a POST was
    // attempted but its outcome is unknown, so a retry could duplicate it.
    receipts: BTreeMap<String, Option<String>>,
}

impl Handoff {
    fn read(folder: &Path) -> Result<Self> {
        let path = folder.join(STORE);
        ensure!(regular_under(folder, &path), "Transfert Zed introuvable.");
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }

    fn save(&self, folder: &Path) -> Result<()> {
        engine::write_atomic(&folder.join(STORE), &serde_json::to_vec(self)?)?;
        // Make the rename durable before handing a request to the remote CLI.
        #[cfg(unix)]
        fs::File::open(folder)?.sync_all()?;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
enum Target {
    Inline { path: String, start: u32, end: u32 },
    General,
    Reply { discussion: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Location {
    path: String,
    start: u32,
    end: u32,
}

fn source_path(path: &str) -> bool {
    #[cfg(windows)]
    if path.contains(['\\', ':'])
        || path
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(".git") || part.ends_with(['.', ' ']))
    {
        return false;
    }
    !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".." | ".git"))
}

fn tracked_source(root: &Path, path: &str) -> bool {
    let file = root.join(path);
    source_path(path)
        && regular_under(root, &file)
        && engine::single_link(&file).unwrap_or(false)
        && engine::git(root)
            .args(["--literal-pathspecs", "ls-files", "-z", "--", path])
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|out| {
                out.status.success() && out.stdout.strip_suffix(&[0]) == Some(path.as_bytes())
            })
}

impl Location {
    fn at(root: &Path, path: &str, start: u32, end: u32) -> Option<Self> {
        let file = root.join(path);
        if start == 0 || end < start || !source_path(path) || !regular_under(root, &file) {
            return None;
        }
        let contents = fs::read_to_string(file).ok()?;
        if contents.contains('\0') {
            return None;
        }
        contents.lines().nth(end as usize - 1)?;
        Some(Self {
            path: path.into(),
            start,
            end,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    #[serde(default)]
    title: String,
    body: String,
    path: Option<String>,
    start: Option<u32>,
    end: Option<u32>,
    discussion: Option<String>,
}

impl Proposal {
    fn target(&self) -> Result<Target> {
        ensure!(
            !self.body.trim().is_empty(),
            "Un brouillon importé est vide."
        );
        match (&self.path, self.start, self.end, &self.discussion) {
            (Some(path), Some(start), Some(end), None)
                if source_path(path) && start > 0 && end >= start =>
            {
                Ok(Target::Inline {
                    path: path.clone(),
                    start,
                    end,
                })
            }
            (None, None, None, Some(id))
                if (8..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                Ok(Target::Reply {
                    discussion: id.clone(),
                })
            }
            (None, None, None, None) => Ok(Target::General),
            _ => bail!("Ancre ou identifiant de discussion invalide."),
        }
    }

    fn id(&self, head: &str) -> Result<String> {
        let hash = Sha256::digest(serde_json::to_vec(&(head, self.target()?, &self.body))?);
        Ok(format!("import-{hash:x}"))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Publication {
    receipt: String,
    body: String,
    note_id: Option<u64>,
}

#[derive(Clone, Default)]
struct Draft {
    id: String,
    title: String,
    body: String,
    published: Option<Publication>,
    card: std::cell::OnceCell<card::Card>,
    editor: PathBuf,
    location: Option<Location>,
    destination: String,
    target: Option<Target>,
}

impl Draft {
    fn imported(
        root: &Path,
        runtime: &Path,
        link: &Handoff,
        head: &str,
        comment: &Proposal,
    ) -> Result<Self> {
        let target = comment.target()?;
        let (location, destination) = match &target {
            Target::General => (None, "Discussion générale".into()),
            Target::Reply { discussion } => (None, format!("Fil {discussion}")),
            Target::Inline { path, start, end } => {
                ensure!(
                    tracked_source(root, path),
                    "Fichier importé non suivi par Git."
                );
                let location = Location::at(root, path, *start, *end)
                    .context("Lignes importées introuvables dans le fichier.")?;
                let anchor = if start == end {
                    format!("{path}:{start}")
                } else {
                    format!("{path}:{start}-{end}")
                };
                (Some(location), anchor)
            }
        };
        let id = comment.id(head)?;
        let editor = runtime.join(format!("{id}.md"));
        let body = link.edits.get(&id).unwrap_or(&comment.body).clone();
        let title = if comment.title.trim().is_empty() {
            "Commentaire".into()
        } else {
            comment.title.clone()
        };
        Ok(Self {
            id,
            title,
            body,
            editor,
            location,
            destination,
            target: Some(target),
            ..Self::default()
        })
    }

    fn file(&self) -> Option<&str> {
        self.location.as_ref().map(|loc| loc.path.as_str())
    }

    fn modified(&self) -> bool {
        self.published.as_ref().is_some_and(|p| p.body != self.body)
    }

    fn visible(&self, link: &Handoff) -> bool {
        !matches!(link.receipts.get(&self.id), Some(None))
    }

    fn status(&self, link: &Handoff) -> &'static str {
        match link.receipts.get(&self.id) {
            Some(Some(_)) if self.modified() => "Publié · Modifications locales",
            Some(Some(_)) => "Publié",
            Some(None) => "Envoi incertain, vérifier sur la plateforme",
            None if self.target.is_none() => "Ancre ou fil introuvable, lecture seule",
            None if link
                .github_summary
                .as_ref()
                .is_some_and(|summary| summary.includes(self)) =>
            {
                if link
                    .github_summary
                    .as_ref()
                    .is_some_and(|summary| summary.synced(self))
                {
                    "Brouillon GitHub"
                } else {
                    "Brouillon local · Résumé GitHub à vérifier"
                }
            }
            None if link.missing_drafts.contains(&self.id) => {
                if link.github_drafts.contains_key(&self.id) {
                    "Brouillon local · Introuvable sur GitHub"
                } else {
                    "Brouillon local · Introuvable sur GitLab"
                }
            }
            None if link.draft_creations.contains_key(&self.id) => {
                "Brouillon local · Synchronisation à vérifier"
            }
            None => match (
                link.gitlab_drafts.get(&self.id),
                link.github_drafts.get(&self.id),
            ) {
                (Some(remote), _) if remote.body == self.body => "Brouillon GitLab",
                (Some(_), _) => "Brouillon GitLab · Modifications locales",
                (_, Some(remote)) if remote.body == self.body => "Brouillon GitHub",
                (_, Some(_)) => "Brouillon GitHub · Modifications locales",
                _ if link.pending.contains(&self.id) => "Brouillon local · Dans la revue",
                _ => "Brouillon local",
            },
        }
    }

    fn read_editor(&self) -> Result<String> {
        ensure!(
            regular_under(self.editor.parent().unwrap(), &self.editor)
                && engine::single_link(&self.editor)?,
            "Le fichier du brouillon doit être un fichier local sans lien."
        );
        Ok(editor_body(&fs::read_to_string(&self.editor)?))
    }

    fn check_markdown(&self) -> Result<()> {
        // A review summary comes directly from the selection window and
        // has no separate Markdown buffer.
        if self.editor.as_os_str().is_empty() {
            return Ok(());
        }
        if self.editor.try_exists()? || self.editor.is_symlink() {
            ensure!(
                self.read_editor()? == self.body,
                "Le texte du brouillon a changé. Rouvre-le et enregistre-le dans Zed avant de publier."
            );
        }
        Ok(())
    }

    fn check_editor(&self, provider: Provider) -> Result<()> {
        self.check_markdown()?;
        ensure!(!self.body.trim().is_empty(), "Le commentaire est vide.");
        ensure!(
            provider != Provider::GitLab
                || !self.body.lines().any(|line| line
                    .trim_start()
                    .strip_prefix('/')
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_alphabetic()))),
            "Ce texte contient une possible commande rapide GitLab. Envoi refusé."
        );
        Ok(())
    }
}

// Zed can add a final newline on save. Preserve Markdown indentation, line
// breaks and trailing spaces within the comment.
fn editor_body(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.strip_suffix('\n').unwrap_or(&text).to_owned()
}

struct Review {
    folder: PathBuf,
    runtime: PathBuf,
    url: String,
    provider: Option<Provider>,
    head: String,
    base: String,
    link: Handoff,
    drafts: Vec<Draft>,
    warning: String,
}

fn check_checkout(checkout: &Path, head: &str) -> Result<()> {
    let run = |args: &[&str]| -> Result<Vec<u8>> {
        let output = engine::git(checkout)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        ensure!(output.status.success(), "Lecture du clone Git impossible.");
        Ok(output.stdout)
    };
    ensure!(
        String::from_utf8(run(&["rev-parse", "HEAD"])?)?.trim() == head
            && run(&["status", "--porcelain", "--untracked-files=no"])?.is_empty(),
        "Le clone a changé depuis la revue. Vérifie le commit et les modifications locales."
    );
    Ok(())
}

enum Destination {
    GitLab(Option<Vec<u8>>),
    GitHub(github::PullRequest),
}

impl Review {
    fn remote(&self) -> Result<Provider> {
        self.provider.context("Cette revue est locale.")
    }

    fn destination(&self, batch: Option<(&[Draft], Decision)>) -> Result<Destination> {
        match self.remote()? {
            Provider::GitLab => {
                let diffs = batch
                    .map(|(drafts, decision)| {
                        gitlab::preflight(&self.url, &self.base, &self.head, drafts, decision)
                    })
                    .transpose()?;
                Ok(Destination::GitLab(diffs))
            }
            Provider::GitHub => {
                let pull = github::PullRequest::new(&self.url, &self.base, &self.head)?;
                if let Some((drafts, decision)) = batch {
                    pull.preflight(drafts, decision)?;
                }
                Ok(Destination::GitHub(pull))
            }
        }
    }

    fn suggestion(&self, draft: &Draft) -> Option<String> {
        let Target::Inline { path, start, end } = draft.target.as_ref()? else {
            return None;
        };
        let checkout = self.folder.join("checkout");
        let git = |args: &[&str]| {
            let output = crate::engine::git(&checkout)
                .env("GIT_NO_LAZY_FETCH", "1")
                .args(args)
                .stdin(Stdio::null())
                .output()
                .ok()?;
            output.status.success().then_some(output.stdout)
        };
        // Only quote tracked content from the exact revision under review.
        let blob = git(&["cat-file", "blob", &format!("{}:{path}", self.head)])?;
        let source = std::str::from_utf8(&blob).ok()?;
        if source::provider(&self.url) == Some(Provider::GitHub) {
            return formatting::suggestion_block(source, *start, *end, "suggestion");
        }
        let diff = git(&[
            "--literal-pathspecs",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--unified=3",
            &self.base,
            &self.head,
            "--",
            path,
        ])
        .unwrap_or_default();
        gitlab::suggestion_block(source, &String::from_utf8_lossy(&diff), *start, *end)
    }

    fn load(folder: &Path) -> Result<Self> {
        let session = engine::load_review(folder)?;
        let link = Handoff::read(folder)?;
        ensure!(
            link.run_id == session.key()?,
            "Le dossier ne correspond pas à cette revue."
        );
        let checkout = folder.join("checkout");
        check_checkout(&checkout, &session.head)?;
        let runtime = folder.to_owned();
        let drafts = link
            .imports
            .iter()
            .map(|comment| Draft::imported(&checkout, &runtime, &link, &session.head, comment))
            .collect::<Result<Vec<_>>>()?;
        let mut review = Self {
            folder: folder.into(),
            runtime,
            provider: session.provider(),
            url: session.source,
            head: session.head,
            base: session.base,
            warning: link.warning.clone(),
            link,
            drafts,
        };
        for manual in &review.link.manual {
            let draft = review.manual_draft(manual)?;
            review.drafts.push(draft);
        }
        for id in &review.link.general {
            let body = review
                .link
                .edits
                .get(id)
                .context("Commentaire général manquant.")?;
            review.drafts.push(review.general_draft(id, body)?);
        }
        // Keep published summaries editable alongside imported comments.
        for (id, body) in &review.link.edits {
            if id.starts_with("summary-") && matches!(review.link.receipts.get(id), Some(Some(_))) {
                let key = Sha256::digest(serde_json::to_vec(&(&review.link.run_id, id))?);
                review.drafts.push(Draft {
                    id: id.clone(),
                    title: "Commentaire général".into(),
                    destination: "Discussion générale".into(),
                    target: Some(Target::General),
                    editor: review
                        .runtime
                        .join(format!("Commentaire général - {key:x}.md")),
                    body: body.clone(),
                    ..Draft::default()
                });
            }
        }
        for draft in &mut review.drafts {
            if let Some(Some(receipt)) = review.link.receipts.get(&draft.id) {
                draft.published = Some(Publication {
                    receipt: receipt.clone(),
                    note_id: review.link.note_ids.get(&draft.id).copied(),
                    body: draft.body.clone(),
                });
                if let Some(local) = review.link.corrections.get(&draft.id) {
                    draft.body.clone_from(local);
                }
            }
        }
        // Preserve the order of proposals within each source file.
        review.drafts.sort_by(|a, b| a.file().cmp(&b.file()));
        Ok(review)
    }

    fn available(&self, draft: &Draft) -> bool {
        self.provider.is_some()
            && draft.target.is_some()
            && !self.link.receipts.contains_key(&draft.id)
    }

    fn in_review(&self, draft: &Draft) -> bool {
        self.link.pending.contains(&draft.id) && self.available(draft)
    }

    fn pending_count(&self) -> usize {
        self.drafts
            .iter()
            .filter(|draft| self.in_review(draft))
            .count()
    }

    fn set_pending(&mut self, draft: &Draft, included: bool) -> Result<bool> {
        // Change the selection only after the remote operation is confirmed.
        if self.needs_sync(draft, included) {
            return Ok(false);
        }
        if included {
            ensure!(
                self.available(draft),
                "Ce commentaire ne peut pas rejoindre la revue."
            );
            Ok(self.link.pending.insert(draft.id.clone()))
        } else {
            Ok(self.link.pending.remove(&draft.id))
        }
    }

    fn editable(&self, draft: &Draft) -> bool {
        draft.target.is_some() && draft.visible(&self.link)
    }

    fn manual_draft(&self, manual: &Manual) -> Result<Draft> {
        let Manual {
            id,
            path,
            start,
            end,
            body,
        } = manual;
        let checkout = self.folder.join("checkout");
        ensure!(
            id.starts_with("manual-") && tracked_source(&checkout, path),
            "Choisis un fichier suivi par Git dans le clone de cette revue."
        );
        let location = Location::at(&checkout, path, *start, *end)
            .context("Sélection indisponible dans ce fichier texte.")?;
        let target = Target::Inline {
            path: path.clone(),
            start: *start,
            end: *end,
        };
        // The editor path also binds a pending dialog to the exact snapshot and anchor.
        let identity =
            serde_json::to_vec(&(&self.link.run_id, &self.base, &self.head, &target, id))?;
        let key = format!("{:x}", Sha256::digest(identity));
        Ok(Draft {
            id: id.clone(),
            title: "Commentaire manuel".into(),
            body: self.link.edits.get(id).unwrap_or(body).clone(),
            editor: self
                .runtime
                .join(format!("Brouillon manuel - {}.md", &key[..24])),
            location: Some(location),
            destination: if start == end {
                format!("{path}:{start}")
            } else {
                format!("{path}:{start}-{end}")
            },
            target: Some(target),
            ..Draft::default()
        })
    }

    fn general_draft(&self, id: &str, body: &str) -> Result<Draft> {
        let key = Sha256::digest(serde_json::to_vec(&(
            &self.link.run_id,
            &self.head,
            &self.base,
            id,
        ))?);
        Ok(Draft {
            id: id.into(),
            title: "Commentaire général".into(),
            destination: "Discussion générale".into(),
            body: body.into(),
            editor: self
                .runtime
                .join(format!("Commentaire général - {key:x}.md")),
            target: Some(Target::General),
            ..Draft::default()
        })
    }

    fn new_general(&self) -> Result<Draft> {
        self.remote()?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).context("Impossible de créer l’identifiant du brouillon.")?;
        self.general_draft(&format!("general-{:032x}", u128::from_le_bytes(nonce)), "")
    }

    fn new_draft(&self, path: &str, start: u32, end: u32) -> Result<Draft> {
        let current = Self::load(&self.folder)?;
        ensure!(
            current.link.run_id == self.link.run_id
                && current.head == self.head
                && current.base == self.base,
            "La revue a changé. Rouvre le fichier dans Zed."
        );
        // Two independent comments can have the same location and wording.
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).context("Impossible de créer l’identifiant du brouillon.")?;
        current.manual_draft(&Manual {
            id: format!("manual-{:032x}", u128::from_le_bytes(nonce)),
            path: path.into(),
            start,
            end,
            body: String::new(),
        })
    }

    fn save_new(folder: &Path, draft: &Draft, body: &str, in_review: bool) -> Result<()> {
        let _lock = engine::acquire_review(folder)?;
        let mut current = Self::load(folder)?;
        ensure!(!body.trim().is_empty(), "Le commentaire est vide.");
        ensure!(
            !current.drafts.iter().any(|d| d.id == draft.id)
                && !current.link.receipts.contains_key(&draft.id)
                && !current.link.edits.contains_key(&draft.id),
            "Ce brouillon a déjà été enregistré."
        );
        let saved = match &draft.target {
            Some(Target::General) if draft.id.starts_with("general-") => {
                current.remote()?;
                let saved = current.general_draft(&draft.id, body)?;
                current.link.general.push(draft.id.clone());
                current.link.edits.insert(draft.id.clone(), body.into());
                saved
            }
            Some(Target::Inline { path, start, end }) => {
                let manual = Manual {
                    id: draft.id.clone(),
                    path: path.clone(),
                    start: *start,
                    end: *end,
                    body: body.into(),
                };
                let saved = current.manual_draft(&manual)?;
                current.link.manual.push(manual);
                saved
            }
            _ => bail!("Ancre du commentaire absente."),
        };
        ensure!(
            saved.editor == draft.editor
                && saved.location == draft.location
                && !saved.editor.try_exists()?
                && !saved.editor.is_symlink(),
            "La revue ou le fichier a changé. Rouvre le commentaire dans Zed."
        );
        current.set_pending(&saved, in_review)?;
        current.link.save(folder)
    }

    fn ensure_editor(&self, path: &Path) -> Result<()> {
        ensure!(
            path.parent() == Some(&self.runtime)
                && path.extension().is_some_and(|ext| ext == "md")
                && !path.is_symlink(),
            "Chemin de brouillon non valide."
        );
        Ok(())
    }

    // File names are bound to an immutable snapshot and draft.
    fn latest_draft(&self, expected: &Draft) -> Result<&Draft> {
        self.drafts
            .iter()
            .find(|d| {
                d.id == expected.id && d.editor == expected.editor && d.target == expected.target
            })
            .context("Ce brouillon n’appartient plus à cette revue.")
    }

    // Editing must not overwrite a newer save from another window.
    fn current(folder: &Path, expected: &Draft) -> Result<Self> {
        let review = Self::load(folder)?;
        let draft = review.latest_draft(expected)?;
        ensure!(
            draft.body == expected.body
                && draft.published == expected.published
                && review.editable(draft),
            "Ce commentaire a été modifié dans une autre fenêtre. Rouvre-le avant d’enregistrer."
        );
        Ok(review)
    }

    fn open_editor(&self, draft: &Draft) -> Result<()> {
        let _lock = engine::acquire_review(&self.folder)?;
        let current = Self::current(&self.folder, draft)?;
        current.ensure_editor(&draft.editor)?;
        if draft.editor.try_exists()? || draft.editor.is_symlink() {
            // An interrupted save may have left an unsynced edit. Never overwrite it.
            draft.read_editor()?;
        } else {
            use std::io::Write;
            let mut file = tempfile::NamedTempFile::new_in(&self.runtime)?;
            writeln!(file, "{}", draft.body)?;
            file.persist_noclobber(&draft.editor)?;
        }
        Ok(())
    }

    fn save_editor(&self, draft: &Draft, buffer: &str) -> Result<()> {
        let _lock = engine::acquire_review(&self.folder)?;
        let current = Self::current(&self.folder, draft)?;
        current.ensure_editor(&draft.editor)?;
        let body = draft.read_editor()?;
        ensure!(
            body == editor_body(buffer),
            "Le fichier du brouillon a changé sur le disque. Vérifie son contenu."
        );
        current.save_body(draft, body, false)
    }

    fn save_dialog(folder: &Path, draft: &Draft, body: &str, in_review: bool) -> Result<()> {
        let _lock = engine::acquire_review(folder)?;
        let mut current = Self::current(folder, draft)?;
        let selection_changed = current.set_pending(draft, in_review)?;
        // The optional Markdown tab may contain an edit we have not seen.
        // Never create a scratch file just to use the graphical editor.
        draft.check_markdown()?;
        if draft.body != body && draft.editor.try_exists()? {
            current.ensure_editor(&draft.editor)?;
            engine::write_atomic(&draft.editor, format!("{body}\n").as_bytes())?;
        }
        current.save_body(draft, body.to_owned(), selection_changed)
    }

    fn save_body(mut self, draft: &Draft, body: String, selection_changed: bool) -> Result<()> {
        let changed = body != draft.body;
        if changed {
            if let Some(published) = &draft.published {
                if body == published.body {
                    self.link.corrections.remove(&draft.id);
                } else {
                    self.link.corrections.insert(draft.id.clone(), body);
                }
            } else {
                self.link.edits.insert(draft.id.clone(), body);
            }
        }
        if changed || selection_changed {
            self.link.save(&self.folder)?;
        }
        Ok(())
    }

    fn publish(
        folder: &Path,
        draft: &Draft,
        base: &str,
        head: &str,
        from_editor: bool,
    ) -> Result<String> {
        let _lock = engine::acquire_review(folder)?;
        // A click can come from an older card. Resolve the saved text under
        // the same lock as the receipt, even before the next LSP refresh.
        let mut current = Self::load(folder)?;
        let provider = current.remote()?;
        ensure!(
            current.base == base && current.head == head,
            "La révision a changé. Vérifie la revue avant de publier."
        );
        let latest = current.latest_draft(draft)?.clone();
        if let Some(publication) = &draft.published {
            ensure!(
                latest.published.as_ref() == Some(publication)
                    && current.editable(&latest)
                    && latest.modified(),
                "Aucune correction à envoyer pour ce commentaire."
            );
            current.update_note(&latest, publication)?;
            return Ok(format!("Commentaire mis à jour sur {}.", provider.name()));
        }
        ensure!(
            current.available(&latest),
            "Brouillon déjà envoyé ou indisponible."
        );
        ensure!(
            !current.in_review(&latest) || (from_editor && current.has_private_note(&latest)),
            "Ce brouillon fait partie de la revue. Utilise « Envoyer la revue… »."
        );
        latest.check_editor(provider)?;
        let destination = current.destination(None)?;
        if provider == Provider::GitHub && current.has_private_note(&latest) {
            current.submit_pending(
                &destination,
                std::slice::from_ref(&latest),
                Decision::Comment,
                None,
            )?;
        } else {
            current.publish_draft(&latest, &destination)?;
        }
        Ok(format!("Commentaire publié sur {}.", provider.name()))
    }

    fn update_note(&mut self, draft: &Draft, publication: &Publication) -> Result<()> {
        let provider = self.remote()?;
        draft.check_editor(provider)?;
        let before = || {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
            draft.check_editor(provider)
        };
        match provider {
            Provider::GitLab => gitlab::update(
                &self.url,
                &self.base,
                &self.head,
                draft.target.as_ref().context("Ancre ou fil introuvable.")?,
                publication,
                &draft.body,
                before,
            )?,
            Provider::GitHub => {
                let pull = github::PullRequest::new(&self.url, &self.base, &self.head)?;
                if let Some(parts) = self.link.published_summaries.get(&publication.receipt)
                    && draft.target == Some(Target::General)
                    && parts.iter().any(|part| part.id == draft.id)
                {
                    let updated = pull.update_summary_part(draft, publication, parts, before)?;
                    self.link
                        .published_summaries
                        .insert(publication.receipt.clone(), updated);
                } else {
                    pull.update(draft, publication, before)?;
                }
            }
        }
        self.link.edits.insert(draft.id.clone(), draft.body.clone());
        self.link.corrections.remove(&draft.id);
        self.link
            .save(&self.folder)
            .context("Commentaire mis à jour à distance, enregistrement local impossible.")
    }

    fn record_publication(&mut self, draft: &Draft, receipt: String, note_id: Option<u64>) {
        self.link.gitlab_drafts.remove(&draft.id);
        self.link.github_drafts.remove(&draft.id);
        self.link.missing_drafts.remove(&draft.id);
        self.link.draft_creations.remove(&draft.id);
        self.link.pending.remove(&draft.id);
        self.link.receipts.insert(draft.id.clone(), Some(receipt));
        if let Some(note) = note_id {
            self.link.note_ids.insert(draft.id.clone(), note);
        }
        if draft.id.starts_with("summary-") {
            self.link.edits.insert(draft.id.clone(), draft.body.clone());
        }
    }

    fn publish_draft(&mut self, draft: &Draft, destination: &Destination) -> Result<()> {
        ensure!(
            self.available(draft),
            "Brouillon déjà envoyé ou indisponible."
        );
        let provider = self.remote()?;
        draft.check_editor(provider)?;
        let private = self.gitlab_for_submission(draft)?;
        let before = || {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
            draft.check_editor(provider)?;
            self.link.receipts.insert(draft.id.clone(), None);
            self.link.save(&self.folder)
        };
        let result = match (destination, private.as_ref()) {
            (Destination::GitLab(_), Some(previous)) => {
                gitlab::publish_draft(&self.url, &self.base, &self.head, draft, previous, before)
            }
            (Destination::GitLab(diffs), None) => gitlab::publish(
                &self.url,
                &self.base,
                &self.head,
                draft.target.as_ref().context("Ancre ou fil introuvable.")?,
                &draft.body,
                diffs.as_deref(),
                before,
            ),
            (Destination::GitHub(pull), _) => pull.publish(draft, before),
        };
        match result {
            Ok((receipt, note_id)) => {
                self.record_publication(draft, receipt, note_id);
                self.link
                    .save(&self.folder)
                    .context("Commentaire publié, enregistrement local impossible")
            }
            Err(error) => {
                if (github::rejected(&error) || gitlab::rejected(&error))
                    && self.link.receipts.remove(&draft.id).is_some()
                {
                    self.link.save(&self.folder)?;
                }
                Err(error)
            }
        }
    }
}

/// Called before Zed initializes its application or starts worker threads.
pub fn run_command(args: &[std::ffi::OsString]) -> Option<Result<()>> {
    match args {
        [flag] if flag == "--zed-editor" => Some(run_editor()),
        [flag] if flag == "--zed-submit" => Some(submission::run()),
        [flag, checkout] if flag == "--zed-lsp" => Some(serve(Path::new(checkout))),
        [flag, rest @ ..] if flag == "--review" => Some(launcher::run(rest)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn manual_anchors_require_literal_tracked_paths_and_valid_source_text() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = dunce::canonicalize(temp.path())?;
        let path = "Facture (test) [id].php";
        fs::write(root.join(path), "première\n  🐝\n")?;
        fs::write(root.join("binary"), b"a\0b")?;
        fs::write(root.join("invalid"), [0xff])?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join(path), root.join("alias"))?;
        assert!(engine::git(&root).args(["init", "-q"]).status()?.success());
        assert!(
            engine::git(&root)
                .args(["add", "-f", "."])
                .status()?
                .success()
        );
        assert!(tracked_source(&root, path));
        assert!(Location::at(&root, path, 1, 2).is_some());
        for invalid in ["binary", "invalid", "alias"] {
            assert!(Location::at(&root, invalid, 1, 1).is_none());
        }
        #[cfg(unix)]
        fs::write(root.join("*"), "not tracked")?;
        assert!(!tracked_source(&root, "*"));
        assert!(!tracked_source(&root, "alias"));
        fs::hard_link(root.join(path), root.join("other"))?;
        assert!(!tracked_source(&root, path));
        for invalid in ["", "/tmp/file", "../file", "dir/../x", "a\nb", "dir/.git/x"] {
            assert!(!source_path(invalid));
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_anchors_require_relative_git_paths() {
        assert!(source_path("src/features/[id].ts"));
        for invalid in [
            r"..\other",
            "C:/file",
            "src/file:stream",
            ".GIT/config",
            "dir/name.",
        ] {
            assert!(!source_path(invalid));
        }
    }

    #[test]
    fn imports_cannot_silently_change_destinations() -> Result<()> {
        for invalid in [
            json!({"body":"text", "path":"a"}),
            json!({"body":"x", "start":2}),
            json!({"body":"x","discussion":"../../"}),
            json!({"body":"x","path":"../outside","start":1,"end":1}),
        ] {
            assert!(
                serde_json::from_value::<Proposal>(invalid)?
                    .target()
                    .is_err()
            );
        }
        Ok(())
    }
}
