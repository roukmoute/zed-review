use super::{
    PullRequest,
    drafts::{PendingReview, SummaryRef, pending, write_summary},
};
use crate::{Draft, Provider, Publication, Review, Target, check_checkout};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

// Keep an ordered copy of the confirmed parts. Splitting Markdown on the
// separator would corrupt comments containing their own horizontal rules.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Part {
    pub id: String,
    body: String,
}

impl From<&Draft> for Part {
    fn from(draft: &Draft) -> Self {
        Self {
            id: draft.id.clone(),
            body: draft.body.clone(),
        }
    }
}

pub(super) fn markdown(parts: &[Part]) -> String {
    parts
        .iter()
        .map(|part| part.body.as_str())
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Summary {
    reference: SummaryRef,
    parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    writing: Option<Vec<Part>>,
    #[serde(default)]
    stale: bool,
}

impl Summary {
    pub(crate) fn position(&self, id: &str) -> Option<usize> {
        self.parts.iter().position(|part| part.id == id)
    }

    pub(crate) fn includes(&self, draft: &Draft) -> bool {
        self.parts
            .iter()
            .chain(self.writing.iter().flatten())
            .any(|part| part.id == draft.id)
    }

    pub(crate) fn synced(&self, draft: &Draft) -> bool {
        self.writing.is_none()
            && !self.stale
            && self
                .parts
                .iter()
                .any(|part| part.id == draft.id && part.body == draft.body)
    }

    pub(super) fn verified_parts(
        &self,
        review: &PendingReview,
        selected: &[&Draft],
    ) -> Result<Vec<Part>> {
        ensure!(
            self.reference == SummaryRef::from(review)
                && self.reference.body == markdown(&self.parts)
                && self.parts.len() == selected.len()
                && selected.iter().all(|draft| self.synced(draft)),
            "Le résumé en attente diffère de la sélection. Vérifie le résumé dans GitHub avant de publier."
        );
        Ok(self.parts.clone())
    }
}

impl Review {
    fn confirm_summary(&mut self, reference: SummaryRef, parts: Vec<Part>) -> Result<()> {
        if let Some(old) = &self.link.github_summary {
            for part in old.parts.iter().chain(old.writing.iter().flatten()) {
                self.link.pending.remove(&part.id);
                self.link.missing_drafts.remove(&part.id);
            }
        }
        for part in &parts {
            self.link.pending.insert(part.id.clone());
        }
        self.link.github_summary = (!parts.is_empty()).then_some(Summary {
            reference,
            parts,
            writing: None,
            stale: false,
        });
        self.link.save(&self.folder)
    }

    pub(crate) fn refresh_summary(&mut self) -> Result<()> {
        let Some(summary) = self.link.github_summary.clone() else {
            return Ok(());
        };
        let pull = PullRequest::new(&self.url, &self.base, &self.head)?;
        let current = pending(&pull)?.as_ref().map(SummaryRef::from);
        if let Some(ref actual) = current {
            ensure!(
                actual.author_id == summary.reference.author_id,
                "Ce résumé appartient à un autre compte GitHub."
            );
            if actual == &summary.reference {
                if summary.stale || summary.writing.is_some() {
                    self.confirm_summary(summary.reference, summary.parts)?;
                }
                return Ok(());
            }
            if let Some(parts) = summary.writing {
                let mut expected = summary.reference.clone();
                expected.body = markdown(&parts);
                if actual == &expected {
                    return self.confirm_summary(expected, parts);
                }
            }
        }
        // Never reconstruct individual comments from a body edited elsewhere,
        // or silently re-create a review somebody submitted in the browser.
        if let Some(saved) = &mut self.link.github_summary {
            saved.stale = true;
        }
        self.link.save(&self.folder)
    }

    pub(crate) fn sync_summary(&mut self, drafts: &[&Draft], include: bool) -> Result<()> {
        if self
            .link
            .github_summary
            .as_ref()
            .is_some_and(|summary| summary.writing.is_some() || summary.stale)
        {
            self.refresh_summary()?;
            ensure!(
                !self
                    .link
                    .github_summary
                    .as_ref()
                    .is_some_and(|summary| summary.stale),
                "Le résumé de la revue GitHub a changé ou n’est plus en attente. Tes commentaires sont conservés en local."
            );
        }
        let previous = self.link.github_summary.clone();
        let mut parts = previous
            .as_ref()
            .map(|summary| summary.parts.clone())
            .unwrap_or_default();
        for draft in drafts {
            ensure!(
                self.available(draft) && draft.target == Some(Target::General),
                "Commentaire général indisponible."
            );
            if include {
                draft.check_editor(Provider::GitHub)?;
                if let Some(part) = parts.iter_mut().find(|part| part.id == draft.id) {
                    part.body.clone_from(&draft.body);
                } else {
                    parts.push(Part::from(*draft));
                }
            } else {
                parts.retain(|part| part.id != draft.id);
            }
        }
        if previous.is_none() && parts.is_empty() {
            return Ok(());
        }
        let pull = PullRequest::new(&self.url, &self.base, &self.head)?;
        let result = write_summary(
            &pull,
            previous.as_ref().map(|summary| &summary.reference),
            &markdown(&parts),
            |reference| {
                check_checkout(&self.folder.join("checkout"), &self.head)?;
                for draft in drafts {
                    draft.check_markdown()?;
                }
                // Persist the exact body we are about to write before invoking
                // gh. A lost response must never append the same section twice.
                self.link.github_summary = Some(Summary {
                    reference: reference.clone(),
                    parts: previous
                        .as_ref()
                        .map(|summary| summary.parts.clone())
                        .unwrap_or_default(),
                    writing: Some(parts.clone()),
                    stale: false,
                });
                self.link.save(&self.folder)
            },
        );
        match result {
            Ok(reference) => self.confirm_summary(reference, parts),
            Err(error) => {
                if super::rejected(&error) {
                    self.link.github_summary = previous;
                    self.link.save(&self.folder)?;
                } else if let Some(summary) = &mut self.link.github_summary {
                    summary.stale = true;
                    self.link.save(&self.folder)?;
                }
                Err(error)
            }
        }
    }
}

impl PullRequest {
    pub(crate) fn update_summary_part(
        &self,
        draft: &Draft,
        publication: &Publication,
        parts: &[Part],
        before: impl FnOnce() -> Result<()>,
    ) -> Result<Vec<Part>> {
        let mut updated = parts.to_vec();
        let part = updated
            .iter_mut()
            .find(|part| part.id == draft.id)
            .context("Commentaire introuvable dans le résumé publié.")?;
        ensure!(
            part.body == publication.body,
            "Le commentaire publié a changé."
        );
        part.body.clone_from(&draft.body);
        let full = Draft {
            id: format!("summary-{}", publication.receipt),
            body: markdown(&updated),
            target: Some(Target::General),
            ..Draft::default()
        };
        let original = Publication {
            body: markdown(parts),
            ..publication.clone()
        };
        self.update(&full, &original, before)?;
        Ok(updated)
    }
}
