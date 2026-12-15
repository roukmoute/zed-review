//! Only the final action sends the selection to the LSP for validation and publication.
use super::{Decision, Review, batch, card::DraftBadge, source::Provider};
use crate::appearance::{
    self, ACCENT, AMBER, BORDER, CANVAS, INK, MUTED, SIDEBAR, SURFACE, WARN, semibold,
};
use anyhow::{Context, Result, ensure};
use crossbeam_channel::Sender;
use eframe::egui::{
    self, Align, Button, FontId, Frame, Key, Layout, Modifiers, RichText, ScrollArea, Stroke, Ui,
    text::{LayoutJob, TextFormat},
    vec2,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, Write};
use std::process::{Command, Stdio};

#[derive(Serialize, Deserialize)]
struct Item {
    id: String,
    title: String,
    destination: String,
    body: String,
    badge: DraftBadge,
    #[serde(default)]
    checked: bool,
}

#[derive(Serialize, Deserialize)]
struct Content {
    provider: Provider,
    url: String,
    head: String,
    drafts: Vec<Item>,
    last_decision: Option<String>,
    uncertain: bool,
}

impl Content {
    fn github_review(&self) -> bool {
        self.provider == Provider::GitHub && self.drafts.iter().any(|item| item.badge.linked)
    }

    fn excludes_github_draft(&self) -> bool {
        self.provider == Provider::GitHub
            && self
                .drafts
                .iter()
                .any(|item| item.badge.linked && !item.checked)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Selection {
    pub(super) ids: Vec<String>,
    pub(super) decision: Decision,
    pub(super) summary: String,
}

impl Decision {
    pub(super) fn requires_summary(self, provider: Provider) -> bool {
        provider == Provider::GitHub && self == Self::RequestChanges
    }
}

fn content_for_review(review: &Review) -> Result<Content> {
    let provider = review
        .provider
        .context("Choisis une PR GitHub ou une MR GitLab.")?;
    let mut seen = HashSet::new();
    let mut content = Content {
        provider,
        url: review.url.clone(),
        head: review.head.clone(),
        last_decision: review
            .link
            .receipts
            .get(&review.decision_key())
            .map(|value| match value.as_deref() {
                Some("approve") => "Approbation envoyée depuis Zed.".into(),
                Some("request_changes") => "Demande de modifications envoyée depuis Zed.".into(),
                _ => format!(
                    "Décision non confirmée. Vérifie la {} sur {}.",
                    provider.noun(),
                    provider.name()
                ),
            }),
        uncertain: review
            .drafts
            .iter()
            .any(|draft| matches!(review.link.receipts.get(&draft.id), Some(None))),
        drafts: review
            .drafts
            .iter()
            .filter(|draft| review.available(draft) && seen.insert(&draft.id))
            .map(|draft| Item {
                id: draft.id.clone(),
                title: draft.title.clone(),
                destination: draft.destination.clone(),
                body: draft.body.clone(),
                badge: DraftBadge::for_review(review, draft),
                checked: review.in_review(draft),
            })
            .collect(),
    };
    // Keep the list stable while the reviewer checks and unchecks items.
    content.drafts.sort_by_key(|draft| !draft.checked);
    Ok(content)
}

pub(super) fn open(review: &Review, events: Sender<Result<Option<Selection>>>) -> Result<()> {
    let content = content_for_review(review)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--zed-submit")
        .current_dir(&review.folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("Impossible d’ouvrir la fenêtre d’envoi de la revue.")?;
    std::thread::spawn(move || {
        let exchange = || -> Result<Option<Selection>> {
            let sent = child
                .stdin
                .take()
                .context("Connexion à Zed interrompue.")
                .and_then(|input| write_line(input, &content));
            let output = child.wait_with_output()?;
            sent?;
            ensure!(
                output.status.success(),
                "La fenêtre d’envoi s’est interrompue."
            );
            if output.stdout.is_empty() {
                return Ok(None);
            }
            Ok(Some(serde_json::from_slice(&output.stdout)?))
        };
        let _ = events.send(exchange());
    });
    Ok(())
}

fn write_line(mut writer: impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

pub(super) fn run() -> Result<()> {
    let mut line = String::new();
    ensure!(
        io::stdin().read_line(&mut line)? > 0,
        "Connexion à Zed interrompue."
    );
    let content: Content = serde_json::from_str(&line)?;
    eframe::run_native(
        "Envoyer la revue · Zed Review",
        eframe::NativeOptions {
            centered: true,
            viewport: egui::ViewportBuilder::default()
                .with_app_id("io.github.roukmoute.ZedReview.submission")
                .with_active(true)
                .with_inner_size(vec2(980., 680.))
                .with_min_inner_size(vec2(740., 500.)),
            ..Default::default()
        },
        Box::new(move |cc| {
            appearance::install(&cc.egui_ctx);
            Ok(Box::new(Submission {
                content,
                decision: Decision::Comment,
                summary: String::new(),
                error: String::new(),
            }))
        }),
    )
    .map_err(|error| anyhow::anyhow!("Impossible d’ouvrir la fenêtre d’envoi. {error}"))
}

struct Submission {
    content: Content,
    decision: Decision,
    summary: String,
    error: String,
}

impl Submission {
    fn selected_count(&self) -> usize {
        self.content
            .drafts
            .iter()
            .filter(|item| item.checked)
            .count()
    }

    fn heading(&mut self, ui: &mut Ui) {
        let provider = self.content.provider;
        ui.horizontal(|ui| {
            appearance::title(ui, "Envoyer la revue", 20.);
            ui.separator();
            let url = &self.content.url;
            ui.label(
                RichText::new(provider.label(url))
                    .font(semibold(14.))
                    .color(ACCENT),
            );
            ui.label(
                RichText::new(self.content.head.get(..8).unwrap_or(&self.content.head))
                    .monospace()
                    .color(MUTED),
            )
            .on_hover_text(&self.content.head);
            ui.add(egui::Label::new(RichText::new(url).color(MUTED)).truncate())
                .on_hover_text(url);
        });
        if let Some(decision) = &self.content.last_decision {
            ui.colored_label(MUTED, decision);
        }
        if self.content.uncertain {
            ui.colored_label(
                AMBER,
                format!(
                    "Certains envois restent incertains. Vérifie les commentaires sur {}.",
                    provider.name()
                ),
            );
        }
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x * 2.) / 3.;
            for (decision, label) in [
                (Decision::Comment, "Commenter"),
                (Decision::Approve, "Approuver"),
                (Decision::RequestChanges, "Demander des modifications"),
            ] {
                let selected = decision == self.decision;
                let color = if decision == Decision::RequestChanges {
                    AMBER
                } else {
                    ACCENT
                };
                let caption = RichText::new(label).font(semibold(13.)).color(if selected {
                    color
                } else {
                    INK
                });
                let mut button = Button::new(caption).min_size(vec2(width, 38.));
                if selected {
                    button = button
                        .fill(color.gamma_multiply(0.13))
                        .stroke(Stroke::new(1., color));
                }
                if ui.add(button).clicked() {
                    self.decision = decision;
                }
            }
        });
        let help = match self.decision {
            Decision::Comment => "Publier les commentaires sans changer le statut de la revue.",
            Decision::Approve => "Approuver cette version avec ou sans commentaire.",
            Decision::RequestChanges if provider == Provider::GitHub => {
                "GitHub exige un commentaire général pour demander des modifications."
            }
            Decision::RequestChanges => {
                "Demander des modifications sur GitLab avant de fusionner la MR."
            }
        };
        ui.colored_label(MUTED, help);
        ui.horizontal(|ui| {
            let total = self.content.drafts.len();
            let count = self.selected_count();
            appearance::title(ui, "Brouillons dans la revue", 15.);
            ui.label(
                RichText::new(format!("{count} sur {total}"))
                    .font(semibold(14.))
                    .color(ACCENT),
            );
            if count < total && ui.available_width() > 455. && !self.content.excludes_github_draft()
            {
                ui.colored_label(MUTED, "Seuls les brouillons cochés seront publiés.");
            }
            if total > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let all = count == total;
                    if ui
                        .button(if all {
                            "Tout désélectionner"
                        } else {
                            "Tout sélectionner"
                        })
                        .clicked()
                    {
                        for item in &mut self.content.drafts {
                            item.checked = !all;
                        }
                    }
                });
            }
        });
    }

    fn drafts(&mut self, ui: &mut Ui) {
        if self.content.drafts.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.colored_label(MUTED, "Aucun brouillon à publier. Tu peux ajouter un commentaire général ou donner ton avis.");
            });
            return;
        }
        ScrollArea::vertical()
            .id_salt("drafts")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in &mut self.content.drafts {
                    let color = item.badge.color();
                    let (fill, stroke) = if item.checked {
                        (color.gamma_multiply(0.10), color)
                    } else {
                        (SURFACE, BORDER)
                    };
                    Frame::new()
                        .fill(fill)
                        .stroke(Stroke::new(1., stroke))
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 4.;
                            let mut label = LayoutJob::default();
                            label.append(
                                &format!("●  {}", item.badge.label),
                                0.,
                                TextFormat::simple(semibold(12.), color),
                            );
                            label.append(&item.title, 14., TextFormat::simple(semibold(14.), INK));
                            label.append(
                                &item.destination,
                                16.,
                                TextFormat::simple(FontId::monospace(13.), MUTED),
                            );
                            ui.checkbox(&mut item.checked, label);
                            // Render the literal payload, including links, HTML comments
                            // and code fences, without fetching embedded Markdown images.
                            ui.indent(&item.id, |ui| {
                                ui.add(egui::Label::new(&item.body).wrap().selectable(true));
                            });
                        });
                }
            });
    }

    fn footer(&mut self, ui: &mut Ui) -> (bool, bool) {
        let provider = self.content.provider;
        let required = self.decision.requires_summary(provider);
        ui.horizontal(|ui| {
            appearance::title(ui, "Commentaire général", 14.);
            if required {
                ui.colored_label(AMBER, "Obligatoire");
            } else {
                ui.colored_label(MUTED, "Facultatif");
            }
        });
        Frame::new()
            .fill(SIDEBAR)
            .stroke(Stroke::new(1., BORDER))
            .inner_margin(10)
            .corner_radius(7)
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("summary")
                    .max_height(64.)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.summary)
                                .frame(Frame::NONE)
                                .hint_text(if required {
                                    "Explique les modifications que tu demandes…".to_owned()
                                } else {
                                    format!(
                                        "Écrire un message pour l’ensemble de la {}…",
                                        provider.noun()
                                    )
                                })
                                .desired_width(f32::INFINITY)
                                .desired_rows(3),
                        );
                    });
            });
        if !self.error.is_empty() {
            ui.colored_label(WARN, &self.error);
        }
        let has_summary = !self.summary.trim().is_empty();
        let count = self.selected_count() + usize::from(has_summary);
        let missing_summary = required && !has_summary;
        let incomplete = self.content.excludes_github_draft();
        let github_review = self.content.github_review();
        if github_review {
            ui.colored_label(
                if incomplete { AMBER } else { MUTED },
                "GitHub publie ensemble tous les brouillons de la revue en attente.",
            );
        }
        if incomplete {
            ui.colored_label(
                AMBER,
                "Recoche les brouillons GitHub ou utilise « − » sur leurs cartes pour les garder en local.",
            );
        }
        let valid =
            !incomplete && !missing_summary && (self.decision != Decision::Comment || count > 0);
        let label = match self.decision {
            Decision::Comment if github_review => "Envoyer la revue GitHub".to_owned(),
            Decision::Comment => "Envoyer les commentaires".to_owned(),
            Decision::Approve => format!("Approuver la {}", provider.noun()),
            Decision::RequestChanges => "Demander des modifications".to_owned(),
        };
        ui.horizontal(|ui| {
            let cancel = ui
                .add(Button::new("Annuler").min_size(vec2(88., 36.)))
                .clicked();
            let send = ui
                .with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let send = appearance::primary(ui, &label, valid);
                    let help = if incomplete {
                        "Un brouillon de la revue GitHub est décoché.".to_owned()
                    } else if missing_summary {
                        "Explique ta demande dans le commentaire général.".to_owned()
                    } else if !valid {
                        "Coche un brouillon ou écris un commentaire général.".to_owned()
                    } else if count == 0 {
                        format!("Envoi immédiat sur {} · Décision seule", provider.name())
                    } else {
                        format!(
                            "Envoi immédiat sur {} · {}",
                            provider.name(),
                            batch::count(count)
                        )
                    };
                    ui.label(RichText::new(help).size(12.).color(MUTED));
                    send
                })
                .inner;
            (cancel, send)
        })
        .inner
    }
}

impl eframe::App for Submission {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let escape = ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        let panel = Frame::new()
            .fill(CANVAS)
            .inner_margin(egui::Margin::symmetric(20, 12));
        egui::Panel::top("review-heading")
            .resizable(false)
            .frame(panel)
            .show(ui, |ui| self.heading(ui));
        let (cancel, send) = egui::Panel::bottom("review-actions")
            .resizable(false)
            .frame(panel)
            .show(ui, |ui| self.footer(ui))
            .inner;
        egui::CentralPanel::default()
            .frame(panel.inner_margin(egui::Margin::symmetric(20, 0)))
            .show(ui, |ui| self.drafts(ui));
        if escape || cancel {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if send {
            let selected = Selection {
                ids: self
                    .content
                    .drafts
                    .iter()
                    .filter(|item| item.checked)
                    .map(|item| item.id.clone())
                    .collect(),
                decision: self.decision,
                summary: self.summary.clone(),
            };
            match write_line(io::stdout().lock(), &selected) {
                Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                Err(error) => self.error = format!("Connexion à Zed interrompue. {error}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Draft, Handoff, Target, appearance::BLUE, gitlab::DraftNote};

    fn sample_review(provider: Provider, url: &str) -> Review {
        let draft = |id: &str| Draft {
            id: id.into(),
            body: "Texte".into(),
            target: Some(Target::General),
            ..Draft::default()
        };
        let mut review = Review {
            folder: Default::default(),
            runtime: Default::default(),
            url: url.into(),
            provider: Some(provider),
            head: String::new(),
            base: String::new(),
            warning: String::new(),
            link: Handoff::default(),
            drafts: vec![
                draft("imported"),
                draft("added"),
                draft("sent"),
                draft("uncertain"),
            ],
        };
        review
            .link
            .receipts
            .insert("sent".into(), Some("71".into()));
        review.link.receipts.insert("uncertain".into(), None);
        review
    }

    #[test]
    fn only_pending_drafts_are_preselected_across_the_dialog_pipe() -> Result<()> {
        let mut review = sample_review(Provider::GitHub, "https://github.com/acme/demo/pull/42");
        let fresh = content_for_review(&review)?;
        assert_eq!(fresh.drafts.len(), 2);
        assert!(fresh.drafts.iter().all(|draft| !draft.checked));
        review.link.pending.insert("added".into());
        let mut pipe = Vec::new();
        write_line(&mut pipe, &content_for_review(&review)?)?;
        let mut dialog: Content = serde_json::from_slice(&pipe)?;
        assert!(dialog.uncertain);
        assert!(
            dialog
                .drafts
                .iter()
                .all(|draft| draft.badge.color() == AMBER
                    && draft.badge.label.starts_with("Brouillon local"))
        );
        assert_eq!(
            dialog
                .drafts
                .iter()
                .map(|item| (item.id.as_str(), item.checked))
                .collect::<Vec<_>>(),
            [("added", true), ("imported", false)]
        );

        // Cancelling the dialog discards its temporary selection only.
        for item in &mut dialog.drafts {
            item.checked = !item.checked;
        }
        let reopened = content_for_review(&review)?;
        assert_eq!(
            reopened
                .drafts
                .iter()
                .filter(|item| item.checked)
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["added"]
        );
        Ok(())
    }

    #[test]
    fn github_requires_every_linked_draft_even_with_local_edits() -> Result<()> {
        let mut review = sample_review(Provider::GitHub, "https://github.com/acme/demo/pull/42");
        let draft = review
            .drafts
            .iter_mut()
            .find(|draft| draft.id == "added")
            .context("missing inline draft")?;
        draft.target = Some(Target::Inline {
            path: "main.rs".into(),
            start: 5,
            end: 7,
        });
        review.link.github_drafts.insert(
            draft.id.clone(),
            crate::github::DraftNote {
                id: "comment".into(),
                database_id: 14,
                review_id: "review".into(),
                author_id: 7,
                body: draft.body.clone(),
            },
        );
        let initial = content_for_review(&review)?;
        assert!(initial.github_review());
        assert!(initial.excludes_github_draft());

        review.link.pending.insert("added".into());
        let mut dialog = content_for_review(&review)?;
        assert!(!dialog.excludes_github_draft());
        let item = dialog
            .drafts
            .iter_mut()
            .find(|draft| draft.checked)
            .context("missing checked draft")?;
        assert_eq!(item.badge.color(), BLUE);
        assert_eq!(item.badge.label, "Brouillon GitHub");
        item.checked = false;
        assert!(dialog.excludes_github_draft());

        review.link.pending.clear();
        review
            .link
            .github_drafts
            .get_mut("added")
            .context("missing remote note")?
            .body = "Avant".into();
        let changed = content_for_review(&review)?;
        assert!(
            changed
                .drafts
                .iter()
                .all(|draft| draft.badge.color() == AMBER)
        );
        assert!(changed.excludes_github_draft());
        review.link.missing_drafts.insert("added".into());
        let missing = content_for_review(&review)?;
        assert!(!missing.github_review());
        assert!(!missing.excludes_github_draft());
        Ok(())
    }

    #[test]
    fn only_confirmed_matching_gitlab_drafts_are_blue() -> Result<()> {
        let mut review = sample_review(
            Provider::GitLab,
            "https://gitlab.example/acme/demo/-/merge_requests/42",
        );
        let checked_badge = |review: &Review| -> Result<DraftBadge> {
            content_for_review(review)?
                .drafts
                .into_iter()
                .find(|item| item.checked)
                .map(|item| item.badge)
                .context("missing checked draft badge")
        };
        // A preselected local draft from v0.4 has no private copy on GitLab.
        review.link.pending.insert("added".into());
        let local = checked_badge(&review)?;
        assert_eq!(local.color(), AMBER);
        assert!(local.label.starts_with("Brouillon local"));

        review.link.gitlab_drafts.insert(
            "added".into(),
            DraftNote {
                id: 12,
                author_id: 7,
                body: "Texte".into(),
            },
        );
        let synced = checked_badge(&review)?;
        assert_eq!(synced.color(), BLUE);
        assert_eq!(synced.label, "Brouillon GitLab");

        review.drafts[1].body = "Modification".into();
        let changed = checked_badge(&review)?;
        assert_eq!(changed.color(), AMBER);
        assert!(changed.label.contains("Modifications locales"));
        review.link.pending.clear();
        assert!(!content_for_review(&review)?.excludes_github_draft());
        Ok(())
    }
}
