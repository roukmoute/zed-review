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

    fn finish_review(
        &mut self,
        destination: &Destination,
        decision: Decision,
        summary: Option<&Draft>,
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
        // GitHub submits the message and decision as one review. Record
        // both together so a lost response cannot cause either to be resent.
        let before = || {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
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
                .review(decision, summary.map(|draft| draft.body.as_str()), before)
                .map(Some),
        };
        if attempted {
            match &result {
                Ok(note) => {
                    if let Some(value) = receipt {
                        self.link.receipts.insert(key, Some(value.into()));
                    }
                    if let (Some(draft), Some((id, note_id))) = (summary, note) {
                        self.record_publication(draft, id.clone(), *note_id);
                    }
                }
                Err(error) if gitlab::rejected(error) || github::rejected(error) => {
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
        ensure!(
            !decision.requires_summary(provider) || !summary.trim().is_empty(),
            "Ajoute un message général pour demander des modifications sur GitHub."
        );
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
        for (sent, draft) in comments.iter().enumerate() {
            review.publish_draft(draft, &destination).with_context(|| format!(
                "Envoi interrompu après {sent} sur {}. Vérifie « {} » sur {name}. Aucune décision envoyée.",
                comments.len(), draft.destination))?;
        }
        if self.decision != Decision::Comment || summary.is_some() {
            review
                .finish_review(&destination, self.decision, summary)
                .with_context(|| {
                    format!(
                        "{} sur {name}. Envoi final non confirmé. Vérifie la revue en ligne.",
                        count(comments.len())
                    )
                })?;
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

    #[test]
    fn github_batch() -> Result<()> {
        // Other tests run concurrently. Keep the fake CLI and review library
        // in a child process with no credentials or real gh on PATH.
        if env::var_os("ZED_REVIEW_BATCH_TEST").is_none() {
            let home = tempfile::tempdir()?;
            let root = home.path().canonicalize()?;
            let client = root.join("gh");
            fs::write(&client, include_bytes!("../../review/tests/review_gh.py"))?;
            fs::set_permissions(client, fs::Permissions::from_mode(0o700))?;
            std::os::unix::fs::symlink("/usr/bin/git", root.join("git"))?;
            let status = Command::new(env::current_exe()?)
                .args(["--exact", "batch::tests::github_batch"])
                .env_clear()
                .env("ZED_REVIEW_BATCH_TEST", "1")
                .env("ZED_REVIEW_DATA", root.join("data"))
                .env("GIT_ALLOW_PROTOCOL", "file")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("PATH", &root)
                .env("HOME", &root)
                .current_dir(&root)
                .status()?;
            ensure!(status.success(), "GitHub batch test failed");
            return Ok(());
        }
        assert_eq!(env::var_os("PATH"), env::var_os("HOME"));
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
        let mut review = Review::load(&folder)?;
        let mut metadata = json!({
            "html_url":url, "number":42, "user":{"id":7}, "state":"open",
            "base":{"sha":review.base}, "head":{"sha":review.head}
        });
        fs::write("pr.json", serde_json::to_vec(&metadata)?)?;
        for body in ["selected", "unselected"] {
            review
                .link
                .imports
                .push(serde_json::from_value::<Proposal>(json!({"body":body}))?);
        }
        review.link.save(&folder)?;
        let first = Review::load(&folder)?
            .drafts
            .first()
            .context("missing draft")?
            .id
            .clone();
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

        metadata["user"]["id"] = json!(8);
        fs::write("pr.json", serde_json::to_vec(&metadata)?)?;
        submit(Decision::RequestChanges, "Add a test", vec![first.clone()])?;
        assert!(submit(Decision::Comment, "", vec![first]).is_err());
        let current = Review::load(&folder)?;
        assert_eq!(
            current
                .drafts
                .iter()
                .filter(|d| current.available(d))
                .count(),
            1
        );
        let summary = current
            .drafts
            .iter()
            .find(|d| d.body == "Add a test")
            .context("missing summary")?;
        assert!(summary.published.is_some());
        Review::save_dialog(&folder, summary, "Two tests")?;
        Review::publish(&folder, summary, &current.base, &current.head)?;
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

        fs::write("reject", "")?;
        assert!(submit(Decision::RequestChanges, "Retry", vec![]).is_err());
        let current = Review::load(&folder)?;
        assert_eq!(
            current.link.receipts.get(&current.decision_key()),
            Some(&Some("approve".into()))
        );
        fs::remove_file("reject")?;
        submit(Decision::RequestChanges, "Retry", vec![])?;
        fs::write("lost", "")?;
        assert!(submit(Decision::Approve, "Done", vec![]).is_err());
        fs::remove_file("lost")?;
        assert!(submit(Decision::Approve, "", vec![]).is_err());
        assert!(submit(Decision::Comment, "Done", vec![]).is_err());
        Ok(())
    }
}
