use super::{
    Draft, Provider, Review, STORE,
    batch::{Batch, Version},
    editor, editor_body, submission,
};
use crate::engine;
use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, never, select, tick, unbounded};
use lsp_server::{Connection, Message, Notification, Request, Response};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use url::Url;

const ADD: &str = "zed-review.add";
const GENERAL: &str = "zed-review.addGeneral";
const PUBLISH: &str = "zed-review.publish";
const UPDATE: &str = "zed-review.update";
const SUBMIT: &str = "zed-review.submit";
const TOGGLE_PENDING: &str = "zed-review.togglePending";
const OPEN: &str = "zed-review.open";
const PREVIEW: &str = "zed-review.preview";
const EDIT: &str = "zed-review.edit";
const MARKDOWN: &str = "zed-review.editMarkdown";

fn uri(path: &Path) -> String {
    Url::from_file_path(path)
        .expect("absolute checkout path")
        .into()
}

fn document(params: &Value) -> Option<String> {
    // Zed escapes brackets in paths such as pages/[id].tsx.
    let url = Url::parse(params["textDocument"]["uri"].as_str()?).ok()?;
    Some(uri(&url.to_file_path().ok()?))
}

fn range(start: u32, end: u32, column: usize) -> Value {
    json!({"start":{"line":start, "character":0}, "end":{"line":end, "character":column}})
}

fn point(value: &Value) -> Option<(u64, u64)> {
    Some((value["line"].as_u64()?, value["character"].as_u64()?))
}

// LSP selections have an exclusive end. If a whole line was selected, the
// next line at column zero isn't part of the comment.
fn selected_lines(range: &Value, count: u64) -> Option<(u64, u64)> {
    let start = point(&range["start"])?;
    let end = point(&range["end"])?;
    if end < start || start.0 >= count {
        return None;
    }
    let last = if end.0 > start.0 && end.1 == 0 {
        end.0 - 1
    } else {
        end.0
    };
    (last < count).then_some((start.0 + 1, last + 1))
}

impl Review {
    fn relative_source(&self, file: &str) -> Option<String> {
        let path = Url::parse(file).ok()?.to_file_path().ok()?;
        let path = path
            .strip_prefix(self.folder.join("checkout"))
            .ok()?
            .to_str()?;
        #[cfg(windows)]
        let relative = path.replace('\\', "/");
        #[cfg(windows)]
        let path = relative.as_str();
        super::source_path(path).then(|| path.to_owned())
    }

    fn add_command(&self, file: &str, from: u64, to: u64) -> Value {
        let title = if from == to {
            format!("Zed Review · Ajouter un commentaire · ligne {from}")
        } else {
            format!("Zed Review · Ajouter un commentaire · lignes {from}–{to}")
        };
        let arguments = [json!(self.link.run_id), json!(file), json!(from), json!(to)];
        json!({"title":title,"command":ADD,"arguments":arguments})
    }

    fn source(&self, draft: &Draft) -> Option<(String, u32, u32)> {
        let loc = draft.location.as_ref()?;
        let path = self.folder.join("checkout").join(&loc.path);
        Some((uri(&path), loc.start - 1, loc.end - 1))
    }

    fn arguments(&self, draft: &Draft, command: &str) -> Value {
        let flag = command == OPEN || (command == TOGGLE_PENDING && !self.in_review(draft));
        json!([self.link.run_id, draft.id, flag])
    }

    fn diagnostics(&self) -> BTreeMap<String, Vec<Value>> {
        let mut files = BTreeMap::<_, Vec<Value>>::new();
        for draft in &self.drafts {
            if !draft.visible(&self.link) {
                continue;
            }
            let Some((file, _, end)) = self.source(draft) else {
                continue;
            };
            files.entry(file).or_default().push(json!({
                "range":range(end,end,0), "source":"Zed Review", "severity":2,
                "message":{"kind":"markdown","value": draft.card(self).markdown},
                "data":{"runId": self.link.run_id, "draftId": draft.id, "provider": self.provider,
                    "available": self.available(draft) && !self.in_review(draft),
                    "inReview": self.in_review(draft),
                    "remoteDraft": self.remote_draft(draft),
                    "supportsPrivate": self.supports_private(draft),
                    "editable": self.editable(draft), "published": draft.published.is_some(),
                    "modified": self.provider.is_some() && draft.modified()}
            }));
        }
        files
    }

    fn actions(&self, params: &Value, line_count: u64) -> Vec<Value> {
        let mut actions = Vec::new();
        let Some(line) = params["range"]["start"]["line"].as_u64() else {
            return actions;
        };
        let Some(file) = document(params) else {
            return actions;
        };
        // Offer discussions with no source anchor on the first line of a
        // source file, without inventing a diagnostic or changing its badge.
        let discussions = line == 0 && line_count > 0;
        for (i, draft) in self.drafts.iter().enumerate() {
            let editor = file == uri(&draft.editor);
            let source = self.source(draft);
            let here = source.as_ref().map_or(discussions, |(path, start, end)| {
                &file == path && (*start..=*end).contains(&(line as u32))
            });
            if !editor && !here {
                continue;
            }
            let mut action = |command: &str, label: &str| {
                let title = format!("Zed Review · {label} · {}. {}", i + 1, draft.title);
                actions.push(json!({"title":title,"kind":"quickfix",
                    "command":{"title":title,"command":command,"arguments":self.arguments(draft, command)}}));
            };
            if editor && source.is_some() {
                action(OPEN, "Voir le code");
            }
            if !draft.visible(&self.link) {
                continue;
            }
            if !editor {
                action(PREVIEW, "Aperçu du commentaire");
            }
            if self.editable(draft) {
                if !editor {
                    action(
                        EDIT,
                        if draft.published.is_some() {
                            "Modifier le commentaire publié"
                        } else {
                            "Modifier le brouillon"
                        },
                    );
                }
                // Filtered actions can be applied automatically on save.
                if params["context"]["only"].is_null()
                    && let Some(provider) = self.provider
                {
                    if self.available(draft) {
                        if self.in_review(draft) {
                            action(
                                TOGGLE_PENDING,
                                match (self.needs_sync(draft, false), provider) {
                                    (true, Provider::GitHub) => {
                                        "Retirer le brouillon de GitHub et le garder en local"
                                    }
                                    (true, Provider::GitLab) => {
                                        "Retirer le brouillon de GitLab et le garder en local"
                                    }
                                    _ => "Retirer de la revue",
                                },
                            );
                        } else {
                            action(
                                TOGGLE_PENDING,
                                match (self.supports_private(draft), provider) {
                                    (true, Provider::GitHub) => {
                                        "Ajouter à la revue · Brouillon privé GitHub"
                                    }
                                    (true, Provider::GitLab) => {
                                        "Ajouter à la revue · Brouillon privé GitLab"
                                    }
                                    _ => "Ajouter à la revue",
                                },
                            );
                            action(PUBLISH, &provider.publication_label(false));
                        }
                    } else if draft.modified() {
                        action(UPDATE, &provider.publication_label(true));
                    }
                }
                if !editor {
                    action(MARKDOWN, "Modifier dans un onglet Markdown");
                }
            }
        }
        if self.provider.is_some() && line_count > 0 {
            let title = "Zed Review · Ajouter un commentaire général…";
            actions.push(json!({"title":title,"kind":"quickfix",
                "command":{"title":title,"command":GENERAL,"arguments":[self.link.run_id]}}));
            let count = self.pending_count();
            let title = if count == 0 {
                "Zed Review · Envoyer la revue…".to_owned()
            } else {
                format!("Zed Review · Terminer la revue ({count})…")
            };
            actions.push(json!({"title":title,"kind":"quickfix",
                "command":{"title":title,"command":SUBMIT,"arguments":[self.link.run_id]}}));
        }
        if let Some((from, to)) = selected_lines(&params["range"], line_count) {
            let command = self.add_command(&file, from, to);
            actions.push(json!({"title":command["title"], "kind":"quickfix", "command": command}));
        }
        actions
    }
}

struct Dialog {
    draft: Draft,
    creating: bool,
}

struct Server<'a> {
    connection: &'a Connection,
    folder: &'a Path,
    review: Option<Review>,
    next_id: i32,
    native_gutter: bool,
    choosing: Option<Version>,
    choices: Sender<Result<Option<submission::Action>>>,
    submission_form: submission::Form,
    submitting: bool,
    return_to_submission: bool,
    publishing: Option<Receiver<Result<String>>>,
    saving_dialog: Option<Sender<Result<(), String>>>,
    dialog: Option<Dialog>,
    line_counts: BTreeMap<String, u64>,
    events: Sender<editor::Event>,
    editors: BTreeMap<String, String>,
    dirty: BTreeSet<String>,
    watched: Vec<(PathBuf, Option<SystemTime>)>,
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}

impl Server<'_> {
    fn changed(&self) -> bool {
        self.watched
            .iter()
            .any(|(path, time)| modified(path) != *time)
    }

    fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.connection
            .sender
            .send(Notification::new(method.into(), params).into())?;
        Ok(())
    }

    fn message(&self, level: u8, message: impl AsRef<str>) -> Result<()> {
        self.notify(
            "window/showMessage",
            json!({"type":level, "message":message.as_ref()}),
        )
    }

    // Only count lines once per source file and review. Scrolling and cursor
    // movement generate many inlay and code-action requests for the same URI.
    fn source_lines(&mut self, params: &Value) -> u64 {
        let Some(review) = self.review.as_ref() else {
            return 0;
        };
        let Some(file) = document(params) else {
            return 0;
        };
        if self.dirty.contains(&file) {
            return 0;
        }
        *self.line_counts.entry(file).or_insert_with_key(|file| {
            let Some(path) = review.relative_source(file) else {
                return 0;
            };
            let root = self.folder.join("checkout");
            if !super::tracked_source(&root, &path) {
                return 0;
            }
            std::fs::read_to_string(root.join(path))
                .ok()
                .filter(|text| !text.contains('\0'))
                .map_or(0, |text| text.lines().count() as u64)
        })
    }

    fn reload(&mut self) -> Result<()> {
        self.line_counts.clear();
        let previous = self.review.take();
        let store = self.folder.join(STORE);
        for (path, time) in &mut self.watched {
            *time = modified(path);
        }
        if store.exists() {
            match Review::load(self.folder) {
                Ok(review) => {
                    if !review.warning.is_empty()
                        && previous.as_ref().is_none_or(|old| {
                            old.link.run_id != review.link.run_id || old.warning != review.warning
                        })
                    {
                        self.message(2, format!("Zed Review · {}", review.warning))?;
                    }
                    // The file watcher may see a save from another window before
                    // Zed echoes didChange. Only advance previously clean buffers.
                    if let Some(old) = &previous
                        && !self.editors.is_empty()
                        && old.link.run_id == review.link.run_id
                    {
                        for draft in &old.drafts {
                            if let Some(text) = self.editors.get_mut(&uri(&draft.editor))
                                && editor_body(text) == draft.body
                                && let Ok(latest) = review.latest_draft(draft)
                                && draft.body != latest.body
                            {
                                *text = format!("{}\n", latest.body);
                            }
                        }
                    }
                    let state = review.folder.join("review.json");
                    self.watched.truncate(2);
                    self.watched.push((state.clone(), modified(&state)));
                    self.review = Some(review);
                }
                Err(e) => self.message(1, format!("Zed Review · {e:#}"))?,
            }
        }
        let mut diagnostics = self
            .review
            .as_ref()
            .map(|r| r.diagnostics())
            .unwrap_or_default();
        if let Some(old) = &previous {
            for file in old.diagnostics().into_keys() {
                diagnostics.entry(file).or_default();
            }
        }
        for (file, entries) in diagnostics {
            self.notify(
                "textDocument/publishDiagnostics",
                json!({"uri":file,"diagnostics":entries}),
            )?;
        }
        Ok(())
    }

    fn add(&mut self, file: &str, from: u64, to: u64) -> Result<()> {
        let review = self.review.as_ref().context("Revue indisponible.")?;
        let path = review
            .relative_source(file)
            .context("Ce fichier ne fait pas partie du code de la revue.")?;
        let draft = review.new_draft(&path, from.try_into()?, to.try_into()?)?;
        self.open_dialog(draft, true, false)
    }

    fn execute(&mut self, params: &Value) -> Result<()> {
        ensure!(self.publishing.is_none(), "Un envoi est déjà en cours.");
        let review = self
            .review
            .as_ref()
            .context("Rouvre le dossier depuis Zed Review.")?;
        let args = &params["arguments"];
        if params["command"] == SUBMIT {
            // The native toolbar has no draft (or run) arguments. It may
            // only open the chooser for the server's current review.
            ensure!(
                args == &json!([review.link.run_id]) || (self.native_gutter && args == &json!([])),
                "La revue a changé."
            );
            return self.open_submission();
        }
        ensure!(args[0] == review.link.run_id, "La revue a changé.");
        if params["command"] == GENERAL {
            ensure!(
                args == &json!([review.link.run_id]),
                "Commande de revue invalide."
            );
            return self.open_dialog(review.new_general()?, true, false);
        }
        if params["command"] == ADD {
            let file = args[1].as_str().context("Fichier indisponible.")?;
            let line = |i: usize| args[i].as_u64().context("Numéro de ligne invalide.");
            let (from, to) = (line(2)?, line(3)?);
            ensure!(args.get(4).is_none(), "Plage de lignes invalide.");
            return self.add(file, from, to);
        }
        let draft = review
            .drafts
            .iter()
            .find(|d| args[1] == d.id)
            .context("Brouillon introuvable.")?;
        self.next_id += 1;
        let request = match params["command"].as_str() {
            Some(PREVIEW | EDIT) => {
                return self.open_dialog(draft.clone(), false, params["command"] == PREVIEW);
            }
            Some(MARKDOWN) => {
                self.check_dialog(draft)?;
                review.open_editor(draft)?;
                Request::new(
                    self.next_id.into(),
                    "window/showDocument".into(),
                    json!({"uri":uri(&draft.editor), "takeFocus":true, "selection":range(0,0,0)}),
                )
            }
            Some(OPEN) => {
                // Reveal the line carrying the note from its individual editor.
                let (file, _, line) = review.source(draft).context("Fichier indisponible.")?;
                Request::new(
                    self.next_id.into(),
                    "window/showDocument".into(),
                    json!({"uri":file, "takeFocus":true, "selection":range(line,line,0)}),
                )
            }
            Some(TOGGLE_PENDING) => {
                self.check_dialog(draft)?;
                ensure!(
                    self.choosing.is_none(),
                    "Termine d’abord l’envoi de la revue."
                );
                ensure!(
                    review.available(draft) && args == &review.arguments(draft, TOGGLE_PENDING),
                    "La sélection de ce brouillon a changé."
                );
                self.check_buffers(review, draft)?;
                let include = !review.in_review(draft);
                if review.needs_sync(draft, include) {
                    return self.sync_private(draft.clone(), include);
                }
                Review::save_dialog(self.folder, draft, &draft.body, include)?;
                return self.reload();
            }
            Some(PUBLISH) => {
                let valid = args == &review.arguments(draft, PUBLISH);
                ensure!(valid, "Commande de publication invalide.");
                ensure!(
                    review.available(draft) && !review.in_review(draft),
                    "Ce commentaire ne peut plus être publié."
                );
                return self.publish_one(draft.clone(), false);
            }
            Some(UPDATE) => {
                ensure!(
                    review.provider.is_some()
                        && args == &review.arguments(draft, UPDATE)
                        && draft.modified(),
                    "Aucune correction à envoyer pour ce commentaire."
                );
                return self.publish_one(draft.clone(), false);
            }
            _ => anyhow::bail!("Commande inconnue."),
        };
        self.connection.sender.send(request.into())?;
        Ok(())
    }

    fn open_dialog(&mut self, draft: Draft, creating: bool, preview: bool) -> Result<()> {
        ensure!(
            self.choosing.is_none() && self.publishing.is_none(),
            "Termine d’abord l’envoi de la revue."
        );
        ensure!(
            self.dialog.is_none(),
            "Un éditeur de commentaire est déjà ouvert."
        );
        let review = self.review.as_ref().context("Revue indisponible.")?;
        self.check_buffers(review, &draft)?;
        if !creating && (!preview || review.editable(&draft)) {
            Review::current(self.folder, &draft)?;
            draft.check_markdown()?;
        }
        editor::open(review, &draft, creating, preview, self.events.clone())?;
        self.dialog = Some(Dialog { draft, creating });
        Ok(())
    }

    fn check_review_buffers(&self) -> Result<()> {
        ensure!(
            self.dirty.is_empty(),
            "Le texte local a changé. Vérifie les modifications avant de continuer."
        );
        Ok(())
    }

    fn open_submission(&mut self) -> Result<()> {
        ensure!(
            self.dialog.is_none() && self.choosing.is_none() && self.publishing.is_none(),
            "Termine d’abord l’action en cours."
        );
        self.check_review_buffers()?;
        let review = self.review.as_ref().context("Revue indisponible.")?;
        let version = review.version()?;
        submission::open(review, self.choices.clone(), &self.submission_form)?;
        self.choosing = Some(version);
        Ok(())
    }

    fn selected(&mut self, result: Result<Option<submission::Action>>) -> Result<()> {
        let version = self.choosing.take().context("Fenêtre d’envoi fermée.")?;
        let Some(action) = result? else {
            return Ok(());
        };
        let review = self.review.as_ref().context("Revue indisponible.")?;
        self.check_review_buffers()?;
        ensure!(
            review.version()? == version,
            "La revue a changé. Rouvre la sélection."
        );
        let selection = match action {
            submission::Action::NewGeneral => {
                self.open_dialog(review.new_general()?, true, false)?;
                self.return_to_submission = true;
                return Ok(());
            }
            submission::Action::Edit(id) => {
                let draft = review
                    .drafts
                    .iter()
                    .find(|draft| draft.id == id && review.editable(draft))
                    .context("Commentaire général indisponible.")?;
                self.open_dialog(draft.clone(), false, false)?;
                self.return_to_submission = true;
                return Ok(());
            }
            submission::Action::Toggle(id, include) => {
                self.execute(&json!({"command":TOGGLE_PENDING,"arguments":[review.link.run_id, id, include]}))?;
                if self.publishing.is_none() {
                    return self.open_submission();
                }
                self.return_to_submission = true;
                return Ok(());
            }
            submission::Action::Send(selection) => selection,
        };
        let batch = Batch::new(review, version, selection)?;
        for draft in &batch.drafts {
            if !draft.editor.as_os_str().is_empty() {
                self.check_buffers(review, draft)?;
            }
        }
        // Only the chooser's explicit send button returns a selection.
        self.publish(move |folder| batch.publish(folder))?;
        self.submitting = true;
        Ok(())
    }

    fn sync_private(&mut self, draft: Draft, include: bool) -> Result<()> {
        self.publish(move |folder| {
            Review::sync_private(folder, &draft, include)
                .context("Texte conservé en local. Vérifie le brouillon privé en ligne")?;
            Ok(String::new())
        })
    }

    fn publish_one(&mut self, draft: Draft, from_editor: bool) -> Result<()> {
        let review = self.review.as_ref().context("Revue indisponible.")?;
        ensure!(
            review.editable(&draft) && (review.available(&draft) || draft.modified()),
            "Ce commentaire n’a aucune modification à envoyer."
        );
        ensure!(
            self.choosing.is_none(),
            "Termine d’abord l’envoi de la revue."
        );
        self.check_dialog(&draft)?;
        self.check_buffers(review, &draft)?;
        let base = review.base.clone();
        let head = review.head.clone();
        self.publish(move |folder| Review::publish(folder, &draft, &base, &head, from_editor))
    }

    fn publish(
        &mut self,
        job: impl FnOnce(&Path) -> Result<String> + Send + 'static,
    ) -> Result<()> {
        ensure!(self.publishing.is_none(), "Un envoi est déjà en cours.");
        let (send, receive) = crossbeam_channel::bounded(1);
        let folder = self.folder.to_owned();
        // Continue answering language-server requests during network I/O.
        std::thread::Builder::new().spawn(move || {
            let _ = send.send(job(&folder));
        })?;
        self.publishing = Some(receive);
        Ok(())
    }

    fn finished(&mut self, outcome: Result<String>) -> Result<()> {
        if std::mem::take(&mut self.submitting) && outcome.is_ok() {
            self.submission_form.clear();
        }
        if let Some(reply) = self.saving_dialog.take() {
            let reloaded = self.reload();
            let result = outcome.map(|_| ()).and(reloaded);
            reply.send(result.map_err(|error| format!("{error:#}")))?;
            return Ok(());
        }
        if outcome.is_ok() || self.changed() {
            self.reload()?;
        }
        if self.dialog.is_none()
            && std::mem::take(&mut self.return_to_submission)
            && let Err(error) = self.open_submission()
        {
            self.message(1, format!("Zed Review · {error:#}"))?;
        }
        match outcome {
            Ok(message) if message.is_empty() => Ok(()),
            Ok(message) => self.message(3, message),
            Err(error) => self.message(1, format!("Zed Review · {error:#}")),
        }
    }

    fn check_dialog(&self, draft: &Draft) -> Result<()> {
        ensure!(
            self.dialog
                .as_ref()
                .is_none_or(|open| open.draft.id != draft.id),
            "Termine d’abord la modification du commentaire."
        );
        Ok(())
    }

    fn check_buffers(&self, review: &Review, draft: &Draft) -> Result<()> {
        ensure!(
            self.editors
                .get(&uri(&draft.editor))
                .is_none_or(|t| editor_body(t) == draft.body),
            "Enregistre le brouillon dans Zed avant de continuer."
        );
        ensure!(
            !review
                .source(draft)
                .is_some_and(|(file, _, _)| self.dirty.contains(&file)),
            "Le texte local a changé. Vérifie les modifications avant de continuer."
        );
        Ok(())
    }

    fn save_dialog(&mut self, body: String, action: editor::Action) -> Result<bool> {
        ensure!(self.publishing.is_none(), "Un envoi est déjà en cours.");
        let review = self.review.as_ref().context("Revue indisponible.")?;
        let dialog = self.dialog.as_ref().context("Éditeur fermé.")?;
        let draft = &dialog.draft;
        self.check_buffers(review, draft)?;
        let included = matches!(action, editor::Action::Add | editor::Action::Finish);
        if dialog.creating {
            Review::save_new(self.folder, draft, &body, included)?;
        } else {
            Review::save_dialog(self.folder, draft, &body, included)?;
        }
        let mut saved = draft.clone();
        saved.body = body;
        saved.card.take();
        // A retry after a network failure must edit this same local draft.
        self.dialog = Some(Dialog {
            draft: saved.clone(),
            creating: false,
        });
        self.reload()?;
        let latest = self.review.as_ref().context("Revue indisponible.")?;
        if action != editor::Action::Publish && latest.needs_sync(&saved, included) {
            self.sync_private(saved, included)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn editor_event(&mut self, event: editor::Event) -> Result<()> {
        match event {
            editor::Event::Save(body, action, reply) => {
                // A failed save keeps the user's text in the editor for recovery.
                match self.save_dialog(body, action) {
                    Ok(true) => self.saving_dialog = Some(reply),
                    Ok(false) => reply.send(Ok(()))?,
                    Err(error) => reply.send(Err(format!("{error:#}")))?,
                }
            }
            editor::Event::Closed(result) => {
                let saved = self.dialog.take().context("Éditeur fermé.")?.draft;
                let resume = std::mem::take(&mut self.return_to_submission);
                match result? {
                    Some(editor::Action::Finish) => self.open_submission()?,
                    Some(editor::Action::Publish) => {
                        let review = self.review.as_ref().context("Revue indisponible.")?;
                        let current = review.latest_draft(&saved)?;
                        ensure!(
                            current.published == saved.published,
                            "Ce commentaire a déjà été envoyé."
                        );
                        self.publish_one(current.clone(), true)?;
                    }
                    Some(editor::Action::Draft | editor::Action::Add) | None => {
                        if resume {
                            self.open_submission()?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn save_editor(&mut self, file: &str) -> Result<()> {
        let Some(buffer) = self.editors.get(file) else {
            return Ok(());
        };
        let review = self.review.as_ref().context("Revue indisponible.")?;
        let draft = review
            .drafts
            .iter()
            .find(|d| file == uri(&d.editor))
            .context("Ce brouillon ne fait plus partie de la revue.")?;
        let sync = review.in_review(draft) && review.needs_sync(draft, false);
        review.save_editor(draft, buffer)?;
        let mut saved = draft.clone();
        saved.body = editor_body(buffer);
        saved.card.take();
        self.reload()?;
        if sync {
            self.sync_private(saved, true)?;
        }
        Ok(())
    }

    fn handle(&mut self, msg: Message) -> Result<bool> {
        match msg {
            Message::Request(req) => {
                if self.connection.handle_shutdown(&req)? {
                    return Ok(false);
                }
                let response = match req.method.as_str() {
                    "textDocument/codeAction" => {
                        let count = self.source_lines(&req.params);
                        let result = self
                            .review
                            .as_ref()
                            .map(|review| review.actions(&req.params, count))
                            .unwrap_or_default();
                        Response::new_ok(req.id, result)
                    }
                    "workspace/executeCommand" => {
                        if let Err(e) = self.execute(&req.params) {
                            self.message(1, format!("Zed Review · {e:#}"))?;
                        }
                        Response::new_ok(req.id, ())
                    }
                    _ => Response::new_err(req.id, -32601, "Méthode inconnue".into()),
                };
                self.connection.sender.send(response.into())?;
            }
            Message::Response(_) => {}
            Message::Notification(n) => {
                if n.method == "exit" {
                    return Ok(false);
                }
                if let Some(file) = document(&n.params) {
                    match n.method.as_str() {
                        "textDocument/didChange" | "textDocument/didOpen" => {
                            let Some(review) = self.review.as_ref() else {
                                return Ok(true);
                            };
                            let changed = n.method == "textDocument/didChange";
                            let contents = if changed {
                                &n.params["contentChanges"][0]["text"]
                            } else {
                                &n.params["textDocument"]["text"]
                            };
                            if review.drafts.iter().any(|d| uri(&d.editor) == file) {
                                let text = contents.as_str().unwrap_or_default();
                                self.editors.insert(file, text.to_owned());
                            } else if changed && review.relative_source(&file).is_some() {
                                self.dirty.insert(file);
                            }
                        }
                        "textDocument/didSave" | "textDocument/didClose" => {
                            self.line_counts.remove(&file);
                            let was_dirty = self.dirty.remove(&file);
                            if n.method == "textDocument/didClose" {
                                self.editors.remove(&file);
                            } else if !was_dirty && let Err(e) = self.save_editor(&file) {
                                self.message(1, format!("Zed Review · {e:#}"))?;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(true)
    }
}

fn run(connection: &Connection, root: &Path) -> Result<()> {
    // Zed can start this secondary server in any project. Only a managed
    // checkout with a handoff outside the repository can opt into publishing.
    let folder = root.parent().filter(|folder| {
        root.ends_with("checkout")
            && engine::data_dir()
                .is_ok_and(|data| folder.parent() == Some(data.join("reviews").as_path()))
    });
    let (initialize_id, init) = connection.initialize_start()?;
    let native_gutter = init["capabilities"]["experimental"]["zedReviewGutter"] == true;
    let capabilities = if let Some(folder) = folder {
        let session = engine::load_review(folder)?;
        let mut commands = vec![OPEN, PREVIEW, EDIT, MARKDOWN, ADD];
        if session.provider().is_some() {
            commands.extend([PUBLISH, UPDATE, SUBMIT, TOGGLE_PENDING, GENERAL]);
        }
        json!({"textDocumentSync":{"openClose":true,"change":1,"save":true},
            "experimental":{"zedReviewGutter":native_gutter},
            "codeActionProvider":true, "executeCommandProvider":{"commands":commands}})
    } else {
        json!({})
    };
    connection.initialize_finish(initialize_id, json!({"capabilities":capabilities}))?;
    let Some(folder) = folder else {
        for msg in &connection.receiver {
            if let Message::Request(req) = msg {
                if connection.handle_shutdown(&req)? {
                    break;
                }
                connection
                    .sender
                    .send(Response::new_ok(req.id, ()).into())?;
            }
        }
        return Ok(());
    };
    let (events, editor_events) = unbounded();
    let (choices, selections) = unbounded();
    let mut server = Server {
        choices,
        submission_form: submission::Form::default(),
        submitting: false,
        return_to_submission: false,
        choosing: None,
        publishing: None,
        saving_dialog: None,
        events,
        dialog: None,
        line_counts: BTreeMap::new(),
        connection,
        folder,
        review: None,
        next_id: 0,
        native_gutter,
        editors: BTreeMap::new(),
        dirty: BTreeSet::new(),
        watched: vec![(folder.join(STORE), None), (root.join(".git/HEAD"), None)],
    };
    server.reload()?;
    let timer = tick(Duration::from_secs(1));
    loop {
        let published = server.publishing.clone().unwrap_or_else(never);
        select! {
            recv(connection.receiver) -> msg => {
                let Ok(msg) = msg else { break };
                if !server.handle(msg)? { break; }
            },
            recv(editor_events) -> event => {
                if let Err(e) = server.editor_event(event?) {
                    server.message(1, format!("Zed Review · {e:#}"))?;
                }
            },
            recv(selections) -> event => {
                if let Err(error) = server.selected(event?) {
                    server.message(1, format!("Zed Review · {error:#}"))?;
                }
            },
            recv(published) -> result => {
                server.publishing = None;
                server.finished(result.context("Envoi interrompu. Vérifie la revue en ligne avant de réessayer.").and_then(|r| r))?;
            },
            recv(timer) -> _ => {
                if server.publishing.is_none() && server.changed() {
                    server.reload()?;
                }
            },
        }
    }
    Ok(())
}

pub fn serve(root: &Path) -> Result<()> {
    // Drop project-local and relative PATH entries before starting any
    // helper. This is a fresh, still single-threaded --zed-lsp process.
    let root = dunce::simplified(root);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let outside = std::env::split_paths(&path).filter(|p| {
        p.is_absolute() && dunce::canonicalize(p).is_ok_and(|dir| !dir.starts_with(root))
    });
    unsafe { std::env::set_var("PATH", std::env::join_paths(outside)?) };
    let (connection, threads) = Connection::stdio();
    run(&connection, root)?;
    drop(connection);
    threads.join()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selections_end_before_a_trailing_column_zero() {
        let lines = |start, end, column| selected_lines(&range(start, end, column), 5);
        assert_eq!(lines(0, 0, 0), Some((1, 1)));
        assert_eq!(lines(2, 4, 0), Some((3, 4)));
        assert_eq!(lines(2, 4, 1), Some((3, 5)));
        assert_eq!(lines(4, 5, 0), Some((5, 5)));
        assert_eq!(lines(4, 5, 2), None);
        assert_eq!(lines(3, 2, 0), None);
        assert_eq!(lines(5, 5, 0), None);
    }

    #[test]
    fn zed_can_escape_path_brackets_and_spaces() {
        let path = std::env::temp_dir().join("pages/[id] test.tsx");
        let escaped = uri(&path).replace('[', "%5B").replace(']', "%5D");
        let file = document(&json!({"textDocument": {"uri": escaped}}));
        assert_eq!(file, Some(uri(&path)));
    }
}
