//! A submission is bound to the exact handoff displayed in the chooser.
use super::{
    Decision, Destination, Draft, Provider, Review, Target, check_checkout, engine, github, gitlab,
    submission::Selection,
};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;

pub(super) type Version = [u8; 32];

pub(super) struct Batch {
    version: Version,
    pub(super) drafts: Vec<Draft>,
    decision: Decision,
}

impl Review {
    pub(super) fn version(&self) -> Result<Version> {
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, &(&self.url, &self.head, &self.base, &self.link))?;
        // Confirm exactly the destinations and text displayed in the chooser.
        serde_json::to_writer(&mut hash, &self.warning)?;
        // Published summaries live entirely in the handoff above. A successful
        // batch may add one before we check the final decision.
        for draft in self.drafts.iter().filter(|d| !d.id.starts_with("summary-")) {
            serde_json::to_writer(
                &mut hash,
                &(
                    &draft.id,
                    &draft.title,
                    &draft.destination,
                    &draft.target,
                    &draft.body,
                ),
            )?;
        }
        Ok(hash.finalize().into())
    }

    pub(super) fn decision_key(&self) -> String {
        format!("decision-{}", self.head)
    }

    pub(super) fn finish_review(
        &mut self,
        destination: &Destination,
        decision: Decision,
        summary: Option<&Draft>,
        pending: Option<github::submission::Submission<'_>>,
    ) -> Result<()> {
        ensure!(
            Self::load(&self.folder)?.version()? == self.version()?,
            "La revue a changé."
        );
        let receipt = match decision {
            Decision::Comment => None,
            Decision::Approve => Some("approve"),
            Decision::RequestChanges => Some("request_changes"),
        };
        let key = self.decision_key();
        let previous = self.link.receipts.get(&key).cloned();
        let mut attempted = false;
        // GitHub submits the selected threads, message and decision in one
        // request. Journal them together to prevent a retry on response loss.
        let before = || {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
            if let Some(submission) = &pending {
                for (draft, _) in &submission.comments {
                    draft.check_editor(Provider::GitHub)?;
                    self.link.receipts.insert(draft.id.clone(), None);
                }
            }
            if receipt.is_some() {
                self.link.receipts.insert(key.clone(), None);
            }
            if let Some(draft) = summary {
                self.link.receipts.insert(draft.id.clone(), None);
            }
            self.link.save(&self.folder)?;
            attempted = true;
            Ok(())
        };
        let result = match destination {
            Destination::GitLab(_) => {
                gitlab::decide(&self.url, &self.base, &self.head, decision, before).map(|()| None)
            }
            Destination::GitHub(pull) => pull
                .review(
                    decision,
                    pending
                        .as_ref()
                        .and_then(|submission| submission.body.as_deref())
                        .or_else(|| summary.map(|draft| draft.body.as_str())),
                    pending.as_ref().map(|submission| submission.id),
                    before,
                )
                .map(Some),
        };
        if attempted {
            match &result {
                Ok(note) => {
                    if let Some(submission) = &pending {
                        for (draft, id) in &submission.comments {
                            self.record_publication(draft, id.to_string(), Some(*id));
                        }
                        if !submission.parts.is_empty() {
                            self.link
                                .published_summaries
                                .insert(submission.id.to_string(), submission.parts.clone());
                            self.link.github_summary = None;
                        }
                    }
                    if let Some(value) = receipt {
                        self.link.receipts.insert(key, Some(value.into()));
                    }
                    if let (Some(draft), Some((id, note_id))) = (summary, note) {
                        self.record_publication(draft, id.clone(), *note_id);
                    }
                }
                Err(error) if gitlab::rejected(error) || github::rejected(error) => {
                    if let Some(submission) = &pending {
                        for (draft, _) in &submission.comments {
                            self.link.receipts.remove(&draft.id);
                        }
                    }
                    if receipt.is_some() {
                        if let Some(old) = previous {
                            self.link.receipts.insert(key, old);
                        } else {
                            self.link.receipts.remove(&key);
                        }
                    }
                    if let Some(draft) = summary {
                        self.link.receipts.remove(&draft.id);
                    }
                }
                Err(_) => {}
            }
            self.link
                .save(&self.folder)
                .context("Vérifie la revue en ligne. Enregistrement local impossible.")?;
        }
        result.map(|_| ())
    }
}

impl Batch {
    pub(super) fn new(review: &Review, version: Version, selection: Selection) -> Result<Self> {
        let provider = review.remote()?;
        ensure!(
            review.version()? == version,
            "La revue a changé. Vérifie à nouveau les brouillons."
        );
        let Selection {
            ids,
            decision,
            summary,
        } = selection;
        if decision != Decision::Comment {
            ensure!(
                !matches!(review.link.receipts.get(&review.decision_key()), Some(None)),
                "Une décision précédente reste incertaine. Vérifie la revue en ligne avant de poursuivre."
            );
        }
        let mut seen = BTreeSet::new();
        let mut drafts = Vec::new();
        for id in ids {
            ensure!(
                seen.insert(id.clone()),
                "Brouillon sélectionné plusieurs fois."
            );
            let draft = review
                .drafts
                .iter()
                .find(|d| d.id == id && review.available(d))
                .context("Un brouillon sélectionné est indisponible.")?;
            drafts.push(draft.clone());
        }
        ensure!(
            !decision.requires_summary(provider)
                || !summary.trim().is_empty()
                || (provider == Provider::GitHub
                    && review.has_pending_github_review()
                    && drafts
                        .iter()
                        .any(|draft| draft.target == Some(Target::General))),
            "Ajoute un message général pour demander des modifications sur GitHub."
        );
        if !summary.trim().is_empty() {
            let hash = Sha256::digest(serde_json::to_vec(&(&review.head, &summary))?);
            let draft = Draft {
                id: format!("summary-{hash:x}"),
                destination: "Commentaire général".into(),
                title: "Commentaire général".into(),
                target: Some(Target::General),
                body: summary,
                ..Draft::default()
            };
            ensure!(
                review.available(&draft),
                "Ce message général a déjà fait l’objet d’un envoi. Vérifie la revue en ligne."
            );
            ensure!(
                !drafts
                    .iter()
                    .any(|d| d.target == draft.target && d.body == draft.body),
                "Ce message général figure déjà parmi les commentaires sélectionnés."
            );
            drafts.push(draft);
        }
        ensure!(
            !drafts.is_empty() || decision != Decision::Comment,
            "Choisis au moins un commentaire."
        );
        for draft in &drafts {
            draft.check_editor(provider)?;
        }
        Ok(Self {
            version,
            drafts,
            decision,
        })
    }

    pub(super) fn publish(self, folder: &Path) -> Result<String> {
        let _lock = engine::acquire_review(folder)?;
        let mut review = Review::load(folder)?;
        let provider = review.remote()?;
        let name = provider.name();
        ensure!(
            review.version()? == self.version,
            "La revue a changé pendant la sélection. Vérifie les brouillons."
        );
        for draft in &self.drafts {
            draft.check_editor(provider)?;
        }
        let destination = review.destination(Some((&self.drafts, self.decision)))?;
        // GitLab receives an ordinary note. On GitHub the same text belongs
        // in the review body, never in a second issue comment.
        let (comments, summary) = match self.drafts.split_last() {
            Some((last, rest))
                if provider == Provider::GitHub && last.id.starts_with("summary-") =>
            {
                (rest, Some(last))
            }
            _ => (self.drafts.as_slice(), None),
        };
        if provider == Provider::GitHub && review.has_pending_github_review() {
            review.submit_pending(&destination, comments, self.decision, summary)?;
        } else {
            for (sent, draft) in comments.iter().enumerate() {
                review.publish_draft(draft, &destination).with_context(|| format!(
                "Envoi interrompu après {sent} sur {}. Vérifie « {} » sur {name}. Aucune décision envoyée.",
                comments.len(), draft.destination))?;
            }
            if self.decision != Decision::Comment || summary.is_some() {
                review
                    .finish_review(&destination, self.decision, summary, None)
                    .with_context(|| {
                        format!(
                            "{} sur {name}. Envoi final non confirmé. Vérifie la revue en ligne.",
                            count(comments.len())
                        )
                    })?;
            }
        }
        // Unchecked private notes still belong to the review on GitLab.
        let count_before = review.link.pending.len();
        review.link.pending.retain(|id| {
            review.link.gitlab_drafts.contains_key(id) || review.link.github_drafts.contains_key(id)
        });
        if review.link.pending.len() != count_before {
            review.link.save(folder).context(
                "Envoi confirmé. Impossible de réinitialiser la sélection des brouillons.",
            )?;
        }
        let status = match self.decision {
            Decision::Comment => "Statut inchangé.",
            Decision::Approve => &format!("{} approuvée.", provider.noun()),
            Decision::RequestChanges => "Modifications demandées.",
        };
        Ok(format!(
            "Envoi {name} confirmé · {}. {status}",
            count(self.drafts.len())
        ))
    }
}

pub(super) fn count(number: usize) -> String {
    format!("{number} commentaire{}", if number > 1 { "s" } else { "" })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{Proposal, launcher, source};
    use serde_json::{Value, json};
    use std::{env, fs, os::unix::fs::PermissionsExt, process::Command};

    fn check_manual_drafts(folder: &Path) -> Result<()> {
        let review = Review::load(folder)?;
        fs::write(
            "pr.json",
            serde_json::to_vec(&json!({
                "html_url":review.url, "number":41, "user":{"id":8}, "state":"open",
                "base":{"sha":review.base}, "head":{"sha":review.head}
            }))?,
        )?;
        let first = review.new_draft("invoice.js", 5, 6)?;
        let separate = review.new_draft("invoice.js", 5, 6)?;
        Review::save_new(folder, &first, "First comment", true)?;
        Review::save_new(folder, &separate, "Separate comment", false)?;
        let saved = Review::load(folder)?;
        assert_eq!(saved.pending_count(), 0);
        Review::sync_private(folder, saved.latest_draft(&first)?, true)?;
        let review = Review::load(folder)?;
        let draft = review.latest_draft(&first)?;
        assert!(review.remote_draft(draft));
        assert_eq!(review.pending_count(), 1);
        assert!(review.in_review(draft));
        assert!(!review.in_review(review.latest_draft(&separate)?));
        let error = Review::publish(folder, draft, &review.base, &review.head, false)
            .err()
            .context("A staged draft was published individually")?;
        assert!(error.to_string().contains("fait partie de la revue"));
        review.open_editor(draft)?;
        fs::write(&draft.editor, "Edited in Markdown\n")?;
        review.save_editor(draft, "Edited in Markdown\n")?;

        let review = Review::load(folder)?;
        let edited = review.latest_draft(&first)?;
        assert!(review.in_review(edited));
        assert_eq!(edited.body, "Edited in Markdown");
        assert!(!review.remote_draft(edited));
        Review::sync_private(folder, edited, true)?;
        assert!(Review::load(folder)?.remote_draft(edited));
        Review::save_dialog(folder, edited, &edited.body, false)?;
        Review::sync_private(folder, edited, false)?;
        let review = Review::load(folder)?;
        assert_eq!(review.pending_count(), 0);
        assert_eq!(review.latest_draft(&first)?.body, "Edited in Markdown");
        assert!(review.link.receipts.is_empty());
        assert!(!Path::new("log").exists());
        Ok(())
    }

    fn run_isolated(test: &str, cli: &str, fixture: &[u8]) -> Result<bool> {
        // Other tests run concurrently. Keep the fake CLI and review library
        // in a child process with no credentials or real gh on PATH.
        if env::var_os("ZED_REVIEW_BATCH_TEST").is_none() {
            let home = tempfile::tempdir()?;
            let root = home.path().canonicalize()?;
            let client = root.join(cli);
            fs::write(&client, fixture)?;
            if cli == "gh" {
                fs::write(
                    root.join("github_graphql.py"),
                    include_bytes!("../../review/tests/github_graphql.py"),
                )?;
            }
            fs::set_permissions(client, fs::Permissions::from_mode(0o700))?;
            std::os::unix::fs::symlink("/usr/bin/git", root.join("git"))?;
            let status = Command::new(env::current_exe()?)
                .args(["--exact", test])
                .env_clear()
                .env("ZED_REVIEW_BATCH_TEST", "1")
                .env("ZED_REVIEW_DATA", root.join("data"))
                .env("GIT_ALLOW_PROTOCOL", "file")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("PATH", &root)
                .env("HOME", &root)
                .current_dir(&root)
                .status()?;
            ensure!(status.success(), "{test} failed");
            return Ok(true);
        }
        assert_eq!(env::var_os("PATH"), env::var_os("HOME"));
        Ok(false)
    }

    #[test]
    fn gitlab_private_drafts() -> Result<()> {
        if run_isolated(
            "batch::tests::gitlab_private_drafts",
            "glab",
            include_bytes!("../../review/tests/review_glab.py"),
        )? {
            return Ok(());
        }
        let demo = launcher::demo()?;
        let session = engine::load_review(&demo)?;
        let url = "https://gitlab.example/team/project/-/merge_requests/12";
        let folder = source::import(
            &demo.join("checkout"),
            Some(url),
            None,
            &session.base,
            &session.head,
        )?;
        let mut review = Review::load(&folder)?;
        for body in ["selected", "unselected"] {
            review
                .link
                .imports
                .push(serde_json::from_value(json!({"body":body}))?);
        }
        review.link.save(&folder)?;
        let remote = json!({
            "mr": {"id":60, "iid":12, "web_url":url, "state":"opened",
                "diff_refs":{"base_sha":session.base, "start_sha":session.base, "head_sha":session.head}},
            "next":1, "drafts":{}, "threads":[]
        });
        fs::write("remote.json", serde_json::to_vec(&remote)?)?;
        let review = Review::load(&folder)?;
        let [first, other] = review.drafts.as_slice() else {
            anyhow::bail!("unexpected number of imported drafts");
        };
        // A lost response must not trigger another POST, even after an edit.
        fs::write("lost-response", "")?;
        assert!(Review::sync_private(&folder, first, true).is_err());
        fs::remove_file("lost-response")?;
        assert!(!Review::load(&folder)?.remote_draft(first));
        Review::save_dialog(&folder, first, "revised", true)?;
        let reloaded = Review::load(&folder)?;
        let revised = reloaded.latest_draft(first)?;
        Review::sync_private(&folder, revised, true)?;
        fs::write("reject", "")?;
        assert!(Review::sync_private(&folder, other, true).is_err());
        fs::remove_file("reject")?;
        let current = Review::load(&folder)?;
        assert!(current.remote_draft(revised));
        assert!(current.link.draft_creations.is_empty());
        assert!(!current.in_review(other));
        assert_eq!(current.latest_draft(other)?.body, other.body);
        Review::sync_private(&folder, other, true)?;
        let read_remote =
            || -> Result<Value> { Ok(serde_json::from_slice(&fs::read("remote.json")?)?) };
        let mut remote = read_remote()?;
        assert_eq!(remote["threads"], json!([]));
        assert_eq!(remote["drafts"]["1"]["note"], revised.body);
        remote["drafts"]["2"]["note"] = json!("edited on GitLab");
        fs::write("remote.json", serde_json::to_vec(&remote)?)?;
        Review::refresh_private(&folder)?;
        let current = Review::load(&folder)?;
        assert_eq!(current.latest_draft(other)?.body, "edited on GitLab");
        assert_eq!(current.pending_count(), 2);

        let selection = Selection {
            decision: Decision::Comment,
            summary: String::new(),
            ids: vec![first.id.clone()],
        };
        Batch::new(&current, current.version()?, selection)?.publish(&folder)?;
        let current = Review::load(&folder)?;
        let sent = current.latest_draft(first)?;
        assert!(sent.published.is_some() && current.editable(sent));
        assert_eq!(current.link.note_ids[&first.id], 101);
        assert!(current.remote_draft(current.latest_draft(other)?));
        assert!(current.in_review(other));
        let remote = read_remote()?;
        assert_eq!(remote["threads"][0]["notes"][0]["body"], revised.body);
        assert_eq!(remote["drafts"]["2"]["note"], "edited on GitLab");
        assert_eq!(
            fs::read_to_string("log")?.lines().collect::<Vec<_>>(),
            [
                "POST /draft_notes",
                "PUT /draft_notes/1",
                "POST /draft_notes",
                "POST /draft_notes",
                "PUT /draft_notes/1/publish"
            ]
        );
        Ok(())
    }

    #[test]
    fn github_general_comments() -> Result<()> {
        if run_isolated(
            "batch::tests::github_general_comments",
            "gh",
            include_bytes!("../../review/tests/review_gh.py"),
        )? {
            return Ok(());
        }
        let demo = launcher::demo()?;
        let session = engine::load_review(&demo)?;
        let url = "https://github.com/acme/demo/pull/42";
        let folder = source::import(
            &demo.join("checkout"),
            None,
            Some(url),
            &session.base,
            &session.head,
        )?;
        fs::write(
            "pr.json",
            serde_json::to_vec(&json!({
                "html_url":url, "number":42, "user":{"id":8}, "state":"open",
                "base":{"sha":session.base}, "head":{"sha":session.head}
            }))?,
        )?;
        let save = |body: &str| -> Result<Draft> {
            let draft = Review::load(&folder)?.new_general()?;
            Review::save_new(&folder, &draft, body, true)?;
            let saved = Review::load(&folder)?.latest_draft(&draft)?.clone();
            Review::sync_private(&folder, &saved, true)?;
            Ok(saved)
        };
        let first = save("Intro\n\n---\n\nDetails")?;
        let second = save("Add tests")?;
        let current = Review::load(&folder)?;
        let selection = |ids| Selection {
            ids,
            decision: Decision::RequestChanges,
            summary: String::new(),
        };
        let selected = vec![second.id.clone(), first.id.clone()];
        let submit = |ids| -> Result<String> {
            let current = Review::load(&folder)?;
            Batch::new(&current, current.version()?, selection(ids))?.publish(&folder)
        };
        assert!(current.remote_draft(&first) && current.remote_draft(&second));
        assert!(submit(vec![first.id.clone()]).is_err());
        let pending: Value = serde_json::from_slice(&fs::read("pending.json")?)?;
        let mut edited = pending.clone();
        edited["body"] = json!("Edited from GitHub");
        fs::write("pending.json", serde_json::to_vec(&edited)?)?;
        Review::refresh_private(&folder)?;
        let conflicted = Review::load(&folder)?;
        assert!(!conflicted.remote_draft(&first));
        assert_eq!(conflicted.latest_draft(&first)?.body, first.body);
        assert!(submit(selected.clone()).is_err());
        assert!(!Path::new("log").exists());
        fs::write("pending.json", serde_json::to_vec(&pending)?)?;
        fs::write("reject", "")?;
        assert!(submit(selected.clone()).is_err());
        fs::remove_file("reject")?;
        assert_eq!(Review::load(&folder)?.pending_count(), 2);
        submit(selected)?;
        let current = Review::load(&folder)?;
        assert!(current.link.github_summary.is_none());
        assert_eq!(current.pending_count(), 0);
        let record = |path| -> Result<Value> { Ok(serde_json::from_slice(&fs::read(path)?)?) };
        assert_eq!(
            record("review.json")?["body"],
            "Intro\n\n---\n\nDetails\n\n---\n\nAdd tests"
        );
        assert_eq!(record("review.json")?["state"], "CHANGES_REQUESTED");
        let fix = |draft: &Draft, body: &str| -> Result<()> {
            let current = Review::load(&folder)?;
            let published = current.latest_draft(draft)?;
            assert!(current.editable(published) && published.published.is_some());
            Review::save_dialog(&folder, published, body, false)?;
            Review::publish(&folder, published, &current.base, &current.head, false)?;
            Ok(())
        };
        fix(&second, "Please add tests")?;
        assert_eq!(
            record("review.json")?["body"],
            "Intro\n\n---\n\nDetails\n\n---\n\nPlease add tests"
        );
        fix(&first, "New intro")?;
        assert_eq!(
            record("review.json")?["body"],
            "New intro\n\n---\n\nPlease add tests"
        );
        let mut remote = record("review.json")?;
        remote["body"] = json!("External correction");
        fs::write("review.json", serde_json::to_vec(&remote)?)?;
        assert!(fix(&first, "Local correction").is_err());
        assert_eq!(record("review.json")?, remote);
        assert_eq!(
            Review::load(&folder)?.latest_draft(&first)?.body,
            "Local correction"
        );
        assert!(!fs::read_to_string("log")?.contains("/issues/"));
        Ok(())
    }

    #[test]
    fn github_pending_batch() -> Result<()> {
        if run_isolated(
            "batch::tests::github_pending_batch",
            "gh",
            include_bytes!("../../review/tests/review_gh.py"),
        )? {
            return Ok(());
        }
        let demo = launcher::demo()?;
        let session = engine::load_review(&demo)?;
        let url = "https://github.com/acme/demo/pull/42";
        let folder = source::import(
            &demo.join("checkout"),
            None,
            Some(url),
            &session.base,
            &session.head,
        )?;
        fs::write(
            "pr.json",
            serde_json::to_vec(&json!({
                "html_url":url, "number":42, "user":{"id":8}, "state":"open",
                "base":{"sha":session.base}, "head":{"sha":session.head}
            }))?,
        )?;
        let save = |line, body: &str, include| -> Result<Draft> {
            let draft = Review::load(&folder)?.new_draft("invoice.js", line, 6)?;
            Review::save_new(&folder, &draft, body, include)?;
            let saved = Review::load(&folder)?.latest_draft(&draft)?.clone();
            if include {
                Review::sync_private(&folder, &saved, true)?;
            }
            Ok(saved)
        };
        let first = save(5, "Multiline", true)?;
        let other = save(6, "Single", true)?;
        let local = save(6, "Local", false)?;
        let submit = |ids: Vec<String>, decision, body: &str| -> Result<String> {
            let current = Review::load(&folder)?;
            let selection = Selection {
                decision,
                summary: body.into(),
                ids,
            };
            Batch::new(&current, current.version()?, selection)?.publish(&folder)
        };
        let selection = vec![first.id.clone(), other.id.clone()];
        assert!(submit(vec![first.id.clone()], Decision::Comment, "").is_err());
        assert!(Review::publish(&folder, &first, &session.base, &session.head, true).is_err());
        let snapshot: Value = serde_json::from_slice(&fs::read("pending.json")?)?;
        let mut pending = snapshot.clone();
        pending["body"] = json!("General message entered on github.com");
        fs::write("pending.json", serde_json::to_vec(&pending)?)?;
        assert!(submit(selection.clone(), Decision::Approve, "").is_err());

        // A comment created outside the app (on a later page) must not
        // be included when submitting the pending review.
        let mut pending = snapshot.clone();
        let mut extra = pending["comments"][0].clone();
        extra["id"] = json!("another-comment");
        pending["comments"]
            .as_array_mut()
            .context("missing comments")?
            .push(extra);
        fs::write("pending.json", serde_json::to_vec(&pending)?)?;
        assert!(submit(selection.clone(), Decision::Approve, "").is_err());
        assert!(!Path::new("log").exists());
        let mut pending = snapshot;
        pending["comments"][1]["body"] = json!("Changed on GitHub");
        fs::write("pending.json", serde_json::to_vec(&pending)?)?;
        assert!(submit(selection.clone(), Decision::Comment, "").is_err());
        Review::refresh_private(&folder)?;
        assert_eq!(
            Review::load(&folder)?.latest_draft(&other)?.body,
            "Changed on GitHub"
        );
        assert!(!Path::new("log").exists());

        fs::write("reject", "")?;
        assert!(submit(selection.clone(), Decision::Approve, "").is_err());
        fs::remove_file("reject")?;
        let rejected = Review::load(&folder)?;
        assert_eq!(rejected.pending_count(), 2);
        assert!(rejected.link.receipts.is_empty());
        let mut all = selection.clone();
        all.push(local.id.clone());
        let general = rejected.new_general()?;
        Review::save_new(&folder, &general, "General remark", false)?;
        all.push(general.id.clone());
        submit(all, Decision::RequestChanges, "Please fix")?;
        let current = Review::load(&folder)?;
        assert_eq!(current.pending_count(), 0);
        assert!(current.link.github_drafts.is_empty());
        assert_eq!(current.link.note_ids[&first.id], 4_500_000_000);
        for draft in [&first, &other, &local, &general] {
            let sent = current.latest_draft(draft)?;
            assert!(current.editable(sent) && sent.published.is_some());
        }
        assert!(submit(selection, Decision::Comment, "").is_err());
        let records = fs::read_to_string("log")?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(
            records,
            vec![
                json!(["POST","pulls/42/reviews/99/events",{"event":"APPROVE"}]),
                json!(["POST","pulls/42/reviews/99/events",{"event":"REQUEST_CHANGES","body":"General remark\n\n---\n\nPlease fix"}]),
            ]
        );
        let single = save(6, "Comment only", true)?;
        Review::publish(&folder, &single, &session.base, &session.head, true)?;
        assert!(
            Review::load(&folder)?
                .latest_draft(&single)?
                .published
                .is_some()
        );
        let later = save(6, "After a network failure", true)?;
        fs::write("lost", "")?;
        assert!(submit(vec![later.id.clone()], Decision::Approve, "").is_err());
        let uncertain = Review::load(&folder)?;
        assert_eq!(uncertain.link.receipts.get(&later.id), Some(&None));
        assert_eq!(
            uncertain.link.receipts.get(&uncertain.decision_key()),
            Some(&None)
        );
        assert!(submit(vec![later.id], Decision::Comment, "").is_err());
        Ok(())
    }

    #[test]
    fn github_batch() -> Result<()> {
        if run_isolated(
            "batch::tests::github_batch",
            "gh",
            include_bytes!("../../review/tests/review_gh.py"),
        )? {
            return Ok(());
        }
        let demo = launcher::demo()?;
        let session = engine::load_review(&demo)?;
        check_manual_drafts(&source::import(
            &demo.join("checkout"),
            None,
            Some("https://github.com/acme/demo/pull/41"),
            &session.base,
            &session.head,
        )?)?;
        let url = "https://github.com/acme/demo/pull/42";
        let folder = source::import(
            &demo.join("checkout"),
            None,
            Some(url),
            &session.base,
            &session.head,
        )?;
        let mut review = Review::load(&folder)?;
        let mut metadata = json!({
            "html_url":url, "number":42, "user":{"id":7}, "state":"open",
            "base":{"sha":review.base}, "head":{"sha":review.head}
        });
        fs::write("pr.json", serde_json::to_vec(&metadata)?)?;
        for body in ["selected", "unselected", "later"] {
            review
                .link
                .imports
                .push(serde_json::from_value::<Proposal>(json!({"body":body}))?);
        }
        review.link.save(&folder)?;
        let mut review = Review::load(&folder)?;
        let [first, other, later] = review.drafts.as_slice() else {
            anyhow::bail!("unexpected number of imported drafts");
        };
        let first = first.id.clone();
        let other = other.id.clone();
        let later = later.id.clone();
        review.link.pending.extend([first.clone(), other.clone()]);
        review.link.save(&folder)?;
        let submit = |decision, summary: &str, ids: Vec<String>| -> Result<String> {
            let current = Review::load(&folder)?;
            let selection = Selection {
                decision,
                summary: summary.into(),
                ids,
            };
            Batch::new(&current, current.version()?, selection)?.publish(&folder)
        };
        assert!(submit(Decision::Comment, "", vec![]).is_err());
        assert!(submit(Decision::RequestChanges, "  ", vec![first.clone()]).is_err());
        assert!(submit(Decision::Approve, "", vec![first.clone()]).is_err());
        assert!(!Path::new("log").exists());
        assert_eq!(Review::load(&folder)?.link.pending, review.link.pending);

        metadata["user"]["id"] = json!(8);
        fs::write("pr.json", serde_json::to_vec(&metadata)?)?;
        submit(Decision::RequestChanges, "Add a test", vec![first.clone()])?;
        assert!(submit(Decision::Comment, "", vec![first]).is_err());
        let current = Review::load(&folder)?;
        assert!(current.link.pending.is_empty());
        assert_eq!(
            current
                .drafts
                .iter()
                .filter(|d| current.available(d))
                .map(|d| &d.id)
                .collect::<Vec<_>>(),
            [&other, &later]
        );
        let summary = current
            .drafts
            .iter()
            .find(|d| d.body == "Add a test")
            .context("missing summary")?;
        assert!(summary.published.is_some());
        Review::save_dialog(&folder, summary, "Two tests", false)?;
        Review::publish(&folder, summary, &current.base, &current.head, false)?;
        submit(Decision::Approve, "", vec![])?;
        submit(Decision::Comment, "Looks good", vec![])?;
        let current = Review::load(&folder)?;
        assert_eq!(
            current.link.receipts.get(&current.decision_key()),
            Some(&Some("approve".into()))
        );
        assert!(
            current
                .drafts
                .iter()
                .any(|d| d.body == "Two tests" && !d.modified())
        );
        let records = fs::read_to_string("log")?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        let head = current.head;
        assert_eq!(
            json!(records),
            json!([
                ["POST", "issues/42/comments", {"body":"selected"}],
                ["POST", "pulls/42/reviews", {"event":"REQUEST_CHANGES","body":"Add a test","commit_id":head}],
                ["PUT", "pulls/42/reviews/72", {"body":"Two tests"}],
                ["POST", "pulls/42/reviews", {"event":"APPROVE","commit_id":head}],
                ["POST", "pulls/42/reviews", {"event":"COMMENT","body":"Looks good","commit_id":head}]
            ])
        );

        let mut current = Review::load(&folder)?;
        current.link.pending.extend([other.clone(), later.clone()]);
        current.link.save(&folder)?;
        fs::write("reject", "")?;
        assert!(submit(Decision::Comment, "", vec![other.clone()]).is_err());
        assert_eq!(Review::load(&folder)?.link.pending, current.link.pending);
        fs::remove_file("reject")?;

        fs::write("reject-review", "")?;
        assert!(submit(Decision::RequestChanges, "Retry", vec![other.clone()]).is_err());
        let current = Review::load(&folder)?;
        assert_eq!(current.link.pending, BTreeSet::from([later]));
        assert!(submit(Decision::Comment, "", vec![other]).is_err());
        assert_eq!(
            current.link.receipts.get(&current.decision_key()),
            Some(&Some("approve".into()))
        );
        fs::remove_file("reject-review")?;
        submit(Decision::RequestChanges, "Retry", vec![])?;
        assert!(Review::load(&folder)?.link.pending.is_empty());
        fs::write("lost", "")?;
        assert!(submit(Decision::Approve, "Done", vec![]).is_err());
        fs::remove_file("lost")?;
        assert!(submit(Decision::Approve, "", vec![]).is_err());
        assert!(submit(Decision::Comment, "Done", vec![]).is_err());
        Ok(())
    }
}
