use super::{PullRequest, drafts::pending};
use crate::{Decision, Destination, Draft, Review, Target};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;

pub(crate) struct Submission<'a> {
    pub id: u64,
    pub comments: Vec<(&'a Draft, u64)>,
}

impl Review {
    pub(crate) fn has_pending_github_review(&self) -> bool {
        self.drafts.iter().any(|draft| {
            self.available(draft)
                && self.has_private_note(draft)
                && !self.link.missing_drafts.contains(&draft.id)
        })
    }

    fn checked_selection<'a>(
        &self,
        pull: &PullRequest,
        drafts: &'a [Draft],
    ) -> Result<Submission<'a>> {
        // GitHub submits the entire review. An explicit id prevents a second
        // review from being sent, but it does not restrict its comments.
        let review = pending(pull)?
            .context("Revue en attente introuvable. Actualise la PR dans Zed Review.")?;
        ensure!(
            review.body.is_empty(),
            "Cette revue contient déjà un message général sur GitHub. Vérifie-le et termine la revue sur GitHub."
        );
        let mut selected = BTreeSet::new();
        let mut comments = Vec::new();
        for draft in drafts
            .iter()
            .filter(|draft| matches!(draft.target, Some(Target::Inline { .. })))
        {
            let note = self
                .link
                .github_drafts
                .get(&draft.id)
                .context("Brouillon privé GitHub introuvable.")?;
            review.verify(draft, note)?;
            ensure!(
                selected.insert(&note.id),
                "Un même commentaire GitHub apparaît deux fois."
            );
            comments.push((draft, note.database_id));
        }
        ensure!(
            !comments.is_empty()
                && selected.len() == review.comments.len()
                && review.comments.keys().all(|id| selected.contains(id)),
            "La revue en attente contient d’autres commentaires. Vérifie-les sur GitHub avant de publier."
        );
        Ok(Submission {
            id: review.database_id,
            comments,
        })
    }

    pub(crate) fn submit_pending(
        &mut self,
        destination: &Destination,
        drafts: &[Draft],
        decision: Decision,
        summary: Option<&Draft>,
    ) -> Result<()> {
        let Destination::GitHub(pull) = destination else {
            anyhow::bail!("Une PR GitHub est requise.");
        };
        ensure!(
            self.drafts
                .iter()
                .filter(|draft| self.available(draft)
                    && self.has_private_note(draft)
                    && !self.link.missing_drafts.contains(&draft.id))
                .all(|draft| drafts.iter().any(|selected| selected.id == draft.id)),
            "GitHub envoie la revue entière. Utilise « − » pour garder les commentaires décochés en local."
        );
        // Local comments explicitly selected alongside synced ones must join
        // this review before the final comparison with GitHub.
        for draft in drafts
            .iter()
            .filter(|draft| matches!(draft.target, Some(Target::Inline { .. })))
        {
            self.stage_for_submission(draft)?;
        }
        let mut submission = self.checked_selection(pull, drafts)?;
        let mut sent_general = false;
        for draft in drafts
            .iter()
            .filter(|draft| draft.target == Some(Target::General))
        {
            self.publish_draft(draft, destination)?;
            sent_general = true;
        }
        if sent_general {
            submission = self.checked_selection(pull, drafts)?;
        }
        self.finish_review(destination, decision, summary, Some(submission))
    }
}
