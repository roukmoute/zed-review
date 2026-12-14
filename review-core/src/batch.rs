//! A submission is bound to the exact handoff displayed in the chooser.
use super::{
    Decision, Draft, Review, Target, check_checkout, engine, gitlab, submission::Selection,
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

    fn send_decision(&mut self, decision: Decision) -> Result<()> {
        ensure!(
            Self::load(&self.folder)?.version()? == self.version()?,
            "La revue a changé."
        );
        let receipt = match decision {
            Decision::Comment => return Ok(()),
            Decision::Approve => "approve",
            Decision::RequestChanges => "request_changes",
        };
        let key = self.decision_key();
        let previous = self.link.receipts.get(&key).cloned();
        let mut attempted = false;
        let result = gitlab::decide(&self.url, &self.base, &self.head, decision, || {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
            self.link.receipts.insert(key.clone(), None);
            self.link.save(&self.folder)?;
            attempted = true;
            Ok(())
        });
        if attempted {
            match &result {
                Ok(()) => {
                    self.link.receipts.insert(key, Some(receipt.into()));
                }
                Err(error) if gitlab::rejected(error) => {
                    if let Some(old) = previous {
                        self.link.receipts.insert(key, old);
                    } else {
                        self.link.receipts.remove(&key);
                    }
                }
                // A missing response does not imply the server did nothing.
                Err(_) => {}
            }
            self.link
                .save(&self.folder)
                .context("Vérifie la décision dans GitLab. Enregistrement local impossible.")?;
        }
        result
    }
}

impl Batch {
    pub(super) fn new(review: &Review, version: Version, selection: Selection) -> Result<Self> {
        ensure!(
            review.gitlab && review.version()? == version,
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
                "Une décision précédente reste incertaine. Vérifie la MR dans GitLab avant de poursuivre."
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
                "Ce message général a déjà fait l’objet d’un envoi. Vérifie la MR dans GitLab."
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
            draft.check_editor()?;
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
        ensure!(
            review.gitlab && review.version()? == self.version,
            "La revue a changé pendant la sélection. Vérifie les brouillons."
        );
        for draft in &self.drafts {
            draft.check_editor()?;
        }
        let diffs = gitlab::preflight(
            &review.url,
            &review.base,
            &review.head,
            &self.drafts,
            self.decision,
        )?;
        for (sent, draft) in self.drafts.iter().enumerate() {
            review.publish_draft(draft, Some(&diffs)).with_context(|| format!(
                "Envoi interrompu après {sent} sur {}. Vérifie « {} » sur GitLab. Aucune décision envoyée.",
                self.drafts.len(), draft.destination))?;
        }
        if self.decision != Decision::Comment {
            review.send_decision(self.decision).with_context(|| {
                format!(
                    "{} sur GitLab. Décision non confirmée. Vérifie la MR dans GitLab.",
                    count(self.drafts.len())
                )
            })?;
        }
        let status = match self.decision {
            Decision::Comment => "Statut inchangé.",
            Decision::Approve => "MR approuvée.",
            Decision::RequestChanges => "Modifications demandées.",
        };
        Ok(format!(
            "Envoi GitLab confirmé · {}. {status}",
            count(self.drafts.len())
        ))
    }
}

pub(super) fn count(number: usize) -> String {
    format!("{number} commentaire{}", if number > 1 { "s" } else { "" })
}
