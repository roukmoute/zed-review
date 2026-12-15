use crate::{Draft, Provider, Review, Target, check_checkout, engine, github, gitlab};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Serialize, Deserialize)]
pub(super) struct Creation {
    author_id: u64,
    body: String,
}

enum Note {
    GitLab(gitlab::DraftNote),
    GitHub(github::DraftNote),
}

impl Review {
    pub(super) fn has_private_note(&self, draft: &Draft) -> bool {
        self.link.gitlab_drafts.contains_key(&draft.id)
            || self.link.github_drafts.contains_key(&draft.id)
            || self
                .link
                .github_summary
                .as_ref()
                .is_some_and(|summary| summary.includes(draft))
            || self.link.draft_creations.contains_key(&draft.id)
    }

    pub(super) fn supports_private(&self, draft: &Draft) -> bool {
        self.available(draft)
            && match self.provider {
                Some(Provider::GitLab) => true,
                Some(Provider::GitHub) => {
                    matches!(draft.target, Some(Target::Inline { .. } | Target::General))
                }
                None => false,
            }
    }

    pub(super) fn remote_draft(&self, draft: &Draft) -> bool {
        if self.link.missing_drafts.contains(&draft.id) {
            return false;
        }
        match self.provider {
            Some(Provider::GitLab) => self
                .link
                .gitlab_drafts
                .get(&draft.id)
                .is_some_and(|note| note.body == draft.body),
            Some(Provider::GitHub) if draft.target == Some(Target::General) => self
                .link
                .github_summary
                .as_ref()
                .is_some_and(|summary| summary.synced(draft)),
            Some(Provider::GitHub) => self
                .link
                .github_drafts
                .get(&draft.id)
                .is_some_and(|note| note.body == draft.body),
            None => false,
        }
    }

    pub(super) fn needs_sync(&self, draft: &Draft, include: bool) -> bool {
        self.supports_private(draft) && (include || self.has_private_note(draft))
    }

    pub(super) fn sync_private(folder: &Path, expected: &Draft, include: bool) -> Result<()> {
        let _lock = engine::acquire_review(folder)?;
        let mut current = Self::current(folder, expected)?;
        ensure!(
            current.needs_sync(expected, include),
            "Ce brouillon a changé de statut."
        );
        if current.provider == Some(Provider::GitHub) && expected.target == Some(Target::General) {
            return current.sync_summary(&[expected], include);
        }
        current.recover_creation(expected)?;
        if include {
            current.save_private(expected)
        } else {
            current.withdraw_private(expected)
        }
    }

    fn recover_creation(&mut self, draft: &Draft) -> Result<()> {
        let Some(attempt) = self.link.draft_creations.get(&draft.id) else {
            return Ok(());
        };
        // Never repeat a creation on a lost response. Match the exact text that
        // was sent, even if the user has since changed the local copy.
        let mut original = draft.clone();
        original.body.clone_from(&attempt.body);
        let note = match self.remote()? {
            Provider::GitLab => gitlab::find_draft(
                &self.url,
                &self.base,
                &self.head,
                &original,
                attempt.author_id,
            )?
            .map(Note::GitLab),
            Provider::GitHub => github::find_draft(
                &self.url,
                &self.base,
                &self.head,
                &original,
                attempt.author_id,
            )?
            .map(Note::GitHub),
        }
        .context("Création non confirmée. Vérifie tes brouillons en ligne avant de continuer.")?;
        self.remember_private(draft, note)
    }

    fn remember_private(&mut self, draft: &Draft, note: Note) -> Result<()> {
        match note {
            Note::GitLab(note) => {
                ensure!(
                    !self
                        .link
                        .gitlab_drafts
                        .iter()
                        .any(|(key, other)| key != &draft.id && other.id == note.id),
                    "Ce brouillon GitLab est déjà associé à un autre commentaire."
                );
                self.link.gitlab_drafts.insert(draft.id.clone(), note);
            }
            Note::GitHub(note) => {
                ensure!(
                    !self
                        .link
                        .github_drafts
                        .iter()
                        .any(|(key, other)| key != &draft.id && other.id == note.id),
                    "Ce brouillon GitHub est déjà associé à un autre commentaire."
                );
                self.link.github_drafts.insert(draft.id.clone(), note);
            }
        }
        self.link.draft_creations.remove(&draft.id);
        self.link.missing_drafts.remove(&draft.id);
        self.link.pending.insert(draft.id.clone());
        self.link.save(&self.folder)
    }

    fn save_private(&mut self, draft: &Draft) -> Result<()> {
        let provider = self.remote()?;
        draft.check_editor(provider)?;
        let gitlab_note = self.link.gitlab_drafts.get(&draft.id).cloned();
        let github_note = self.link.github_drafts.get(&draft.id).cloned();
        let before = |author_id| {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
            draft.check_editor(provider)?;
            if gitlab_note.is_none() && github_note.is_none() {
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
        };
        let result = match provider {
            Provider::GitLab => gitlab::save_draft(
                &self.url,
                &self.base,
                &self.head,
                draft,
                gitlab_note.as_ref(),
                before,
            )
            .map(Note::GitLab),
            Provider::GitHub => github::save_draft(
                &self.url,
                &self.base,
                &self.head,
                draft,
                github_note.as_ref(),
                before,
            )
            .map(Note::GitHub),
        };
        match result {
            Ok(note) => self.remember_private(draft, note),
            Err(error) => {
                if (gitlab::rejected(&error) || github::rejected(&error))
                    && self.link.draft_creations.remove(&draft.id).is_some()
                {
                    self.link.save(&self.folder)?;
                }
                Err(error)
            }
        }
    }

    fn withdraw_private(&mut self, draft: &Draft) -> Result<()> {
        let before = || {
            check_checkout(&self.folder.join("checkout"), &self.head)?;
            draft.check_markdown()
        };
        match self.remote()? {
            Provider::GitLab => {
                let previous = self
                    .link
                    .gitlab_drafts
                    .get(&draft.id)
                    .context("Brouillon privé GitLab introuvable.")?;
                gitlab::delete_draft(&self.url, &self.base, &self.head, draft, previous, before)?;
                self.link.gitlab_drafts.remove(&draft.id);
            }
            Provider::GitHub => {
                let previous = self
                    .link
                    .github_drafts
                    .get(&draft.id)
                    .context("Brouillon privé GitHub introuvable.")?;
                github::delete_draft(&self.url, &self.base, &self.head, draft, previous, before)?;
                self.link.github_drafts.remove(&draft.id);
            }
        }
        self.link.missing_drafts.remove(&draft.id);
        self.link.pending.remove(&draft.id);
        self.link.save(&self.folder)
    }

    pub(super) fn stage_for_submission(&mut self, draft: &Draft) -> Result<()> {
        ensure!(
            self.supports_private(draft) && !self.link.missing_drafts.contains(&draft.id),
            "Brouillon indisponible. Vérifie s’il a déjà été publié en ligne."
        );
        self.recover_creation(draft)?;
        if !self.remote_draft(draft) {
            self.save_private(draft)?;
        }
        Ok(())
    }

    pub(super) fn gitlab_for_submission(
        &mut self,
        draft: &Draft,
    ) -> Result<Option<gitlab::DraftNote>> {
        if !self.has_private_note(draft) {
            return Ok(None);
        }
        ensure!(
            self.remote()? == Provider::GitLab,
            "Utilise la revue GitHub en attente pour ce commentaire."
        );
        self.stage_for_submission(draft)?;
        // A linked note must always be published by its id. Posting to
        // /discussions would duplicate it and leave the private note behind.
        self.link
            .gitlab_drafts
            .get(&draft.id)
            .cloned()
            .context("Brouillon GitLab introuvable. Vérifie la MR.")
            .map(Some)
    }

    fn remote_bodies(&self) -> Result<BTreeMap<String, String>> {
        let mut bodies = BTreeMap::new();
        let available = self.drafts.iter().filter(|draft| self.available(draft));
        match self.remote()? {
            Provider::GitLab => {
                let linked = available
                    .filter_map(|draft| {
                        self.link
                            .gitlab_drafts
                            .get(&draft.id)
                            .map(|note| (draft, note))
                    })
                    .collect::<Vec<_>>();
                let mut remote = gitlab::list_drafts(&self.url, &self.base, &self.head, &linked)?;
                for (draft, previous) in linked {
                    if let Some(note) = remote.remove(&previous.id) {
                        bodies.insert(draft.id.clone(), note.body);
                    }
                }
            }
            Provider::GitHub => {
                let linked = available
                    .filter_map(|draft| {
                        self.link
                            .github_drafts
                            .get(&draft.id)
                            .map(|note| (draft, note))
                    })
                    .collect::<Vec<_>>();
                let mut remote = github::list_drafts(&self.url, &self.base, &self.head, &linked)?;
                for (draft, previous) in linked {
                    if let Some(note) = remote.remove(&previous.id) {
                        bodies.insert(draft.id.clone(), note.body);
                    }
                }
            }
        }
        Ok(bodies)
    }

    pub(super) fn refresh_private(folder: &Path) -> Result<()> {
        let _lock = engine::acquire_review(folder)?;
        let mut review = Self::load(folder)?;
        if review.provider == Some(Provider::GitHub) {
            review.refresh_summary()?;
        }
        if review.link.gitlab_drafts.is_empty() && review.link.github_drafts.is_empty() {
            return Ok(());
        }
        let mut remote = review.remote_bodies()?;
        let mut changed = false;
        for draft in &review.drafts {
            if !review.available(draft) {
                continue;
            }
            let previous = match review.provider {
                Some(Provider::GitLab) => review
                    .link
                    .gitlab_drafts
                    .get_mut(&draft.id)
                    .map(|note| &mut note.body),
                Some(Provider::GitHub) => review
                    .link
                    .github_drafts
                    .get_mut(&draft.id)
                    .map(|note| &mut note.body),
                None => None,
            };
            let Some(previous) = previous else { continue };
            let Some(body) = remote.remove(&draft.id) else {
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
            if *previous == body {
                continue;
            }
            // A successful update can lose its response. A matching remote
            // copy confirms the local edit without writing to either editor.
            if draft.body == body {
                *previous = body;
                changed = true;
            } else if draft.body == *previous && draft.check_markdown().is_ok() {
                if draft.editor.try_exists()? {
                    engine::write_atomic(&draft.editor, format!("{body}\n").as_bytes())?;
                }
                review.link.edits.insert(draft.id.clone(), body.clone());
                *previous = body;
                changed = true;
            }
        }
        if changed {
            review.link.save(folder)?;
        }
        Ok(())
    }
}
