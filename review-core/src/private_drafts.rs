use crate::{Draft, Provider, Review, check_checkout, engine, gitlab};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize)]
pub(super) struct Creation {
    author_id: u64,
    body: String,
}

impl Review {
    fn has_private_note(&self, draft: &Draft) -> bool {
        self.link.gitlab_drafts.contains_key(&draft.id)
            || self.link.draft_creations.contains_key(&draft.id)
    }

    pub(super) fn gitlab_draft(&self, draft: &Draft) -> bool {
        !self.link.missing_drafts.contains(&draft.id)
            && self
                .link
                .gitlab_drafts
                .get(&draft.id)
                .is_some_and(|note| note.body == draft.body)
    }

    pub(super) fn needs_sync(&self, draft: &Draft, include: bool) -> bool {
        self.provider == Some(Provider::GitLab)
            && self.available(draft)
            && (include || self.has_private_note(draft))
    }

    pub(super) fn sync_private(folder: &Path, expected: &Draft, include: bool) -> Result<()> {
        let _lock = engine::acquire_review(folder)?;
        let mut current = Self::current(folder, expected)?;
        ensure!(
            current.needs_sync(expected, include),
            "Ce brouillon a changé de statut."
        );
        current.recover_creation(expected)?;
        if include {
            current.save_private(expected)?;
        } else {
            current.withdraw_private(expected)?;
        }
        Ok(())
    }

    fn recover_creation(&mut self, draft: &Draft) -> Result<()> {
        let Some(attempt) = self.link.draft_creations.get(&draft.id) else {
            return Ok(());
        };
        // Never repeat a POST on a lost response. Match the exact text that
        // was sent, even if the user has since changed the local copy.
        let mut original = draft.clone();
        original.body.clone_from(&attempt.body);
        let note = gitlab::find_draft(
            &self.url,
            &self.base,
            &self.head,
            &original,
            attempt.author_id,
        )?
        .context("Création non confirmée. Vérifie tes brouillons dans la MR avant de continuer.")?;
        self.remember_private(draft, note)
    }

    fn remember_private(&mut self, draft: &Draft, note: gitlab::DraftNote) -> Result<()> {
        ensure!(
            !self
                .link
                .gitlab_drafts
                .iter()
                .any(|(key, other)| key != &draft.id && other.id == note.id),
            "Ce brouillon GitLab est déjà associé à un autre commentaire."
        );
        self.link.draft_creations.remove(&draft.id);
        self.link.missing_drafts.remove(&draft.id);
        self.link.gitlab_drafts.insert(draft.id.clone(), note);
        self.link.pending.insert(draft.id.clone());
        self.link.save(&self.folder)
    }

    fn save_private(&mut self, draft: &Draft) -> Result<()> {
        draft.check_editor(Provider::GitLab)?;
        let previous = self.link.gitlab_drafts.get(&draft.id).cloned();
        let result = gitlab::save_draft(
            &self.url,
            &self.base,
            &self.head,
            draft,
            previous.as_ref(),
            |author_id| {
                check_checkout(&self.folder.join("checkout"), &self.head)?;
                draft.check_editor(Provider::GitLab)?;
                if previous.is_none() {
                    self.link.draft_creations.insert(
                        draft.id.clone(),
                        Creation {
                            author_id,
                            body: draft.body.clone(),
                        },
                    );
                    self.link.save(&self.folder)?;
                }
                Ok(())
            },
        );
        match result {
            Ok(note) => self.remember_private(draft, note),
            Err(error) => {
                if gitlab::rejected(&error) && self.link.draft_creations.remove(&draft.id).is_some()
                {
                    self.link.save(&self.folder)?;
                }
                Err(error)
            }
        }
    }

    fn withdraw_private(&mut self, draft: &Draft) -> Result<()> {
        let previous = self
            .link
            .gitlab_drafts
            .get(&draft.id)
            .context("Brouillon privé GitLab introuvable.")?;
        gitlab::delete_draft(&self.url, &self.base, &self.head, draft, previous, || {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
            draft.check_markdown()
        })?;
        self.link.gitlab_drafts.remove(&draft.id);
        self.link.missing_drafts.remove(&draft.id);
        self.link.pending.remove(&draft.id);
        self.link.save(&self.folder)
    }

    pub(super) fn private_for_submission(
        &mut self,
        draft: &Draft,
    ) -> Result<Option<gitlab::DraftNote>> {
        if !self.has_private_note(draft) {
            return Ok(None);
        }
        ensure!(
            self.remote()? == Provider::GitLab,
            "Destination GitLab invalide."
        );
        self.recover_creation(draft)?;
        if !self.gitlab_draft(draft) {
            self.save_private(draft)?;
        }
        // A linked note must always be published by its id. Posting to
        // /discussions would duplicate it and leave the private note behind.
        self.link
            .gitlab_drafts
            .get(&draft.id)
            .cloned()
            .context("Brouillon GitLab introuvable. Vérifie la MR.")
            .map(Some)
    }

    pub(super) fn refresh_private(folder: &Path) -> Result<()> {
        let _lock = engine::acquire_review(folder)?;
        let mut review = Self::load(folder)?;
        let linked = review
            .drafts
            .iter()
            .filter(|draft| review.available(draft))
            .filter_map(|draft| {
                review
                    .link
                    .gitlab_drafts
                    .get(&draft.id)
                    .map(|note| (draft, note))
            })
            .collect::<Vec<_>>();
        if linked.is_empty() {
            return Ok(());
        }
        let mut remote = gitlab::list_drafts(&review.url, &review.base, &review.head, &linked)?;
        let mut changed = false;
        for draft in &review.drafts {
            let Some(previous) = review.link.gitlab_drafts.get_mut(&draft.id) else {
                continue;
            };
            if review.link.receipts.contains_key(&draft.id) {
                continue;
            }
            let Some(note) = remote.remove(&previous.id) else {
                // A missing private note might already have been published on
                // the website. Do not silently duplicate it on submission.
                changed |= review.link.missing_drafts.insert(draft.id.clone());
                changed |= review.link.pending.remove(&draft.id);
                continue;
            };
            if review.link.missing_drafts.remove(&draft.id) {
                review.link.pending.insert(draft.id.clone());
                changed = true;
            }
            // A successful PUT can lose its response. A matching remote copy
            // confirms the local edit without writing to either editor.
            if previous.body != note.body && draft.body == note.body {
                *previous = note;
                changed = true;
            } else if previous.body != note.body
                && draft.body == previous.body
                && draft.check_markdown().is_ok()
            {
                if draft.editor.try_exists()? {
                    engine::write_atomic(&draft.editor, format!("{}\n", note.body).as_bytes())?;
                }
                review
                    .link
                    .edits
                    .insert(draft.id.clone(), note.body.clone());
                *previous = note;
                changed = true;
            }
        }
        if changed {
            review.link.save(folder)?;
        }
        Ok(())
    }
}
