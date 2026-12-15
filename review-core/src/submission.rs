//! Only an explicit Send action authorizes publication. Other actions switch
//! between native windows without losing the user's unfinished review.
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
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Serialize, Deserialize)]
struct Item {
    id: String,
    title: String,
    destination: String,
    body: String,
    badge: DraftBadge,
    #[serde(default)]
    in_review: bool,
    #[serde(default)]
    checked: bool,
}

impl Item {
    fn general_controls(
        &mut self,
        ui: &mut Ui,
        label: LayoutJob,
        provider: Provider,
    ) -> Option<Action> {
        let (symbol, hint) = match (self.in_review, provider) {
            (true, _) if !self.badge.linked => (
                "−",
                "Retirer de la revue et conserver le brouillon en local.",
            ),
            (true, Provider::GitHub) => (
                "−",
                "Retirer uniquement ce commentaire du résumé GitHub et le garder en local.",
            ),
            (true, Provider::GitLab) => {
                ("−", "Retirer le brouillon de GitLab et le garder en local.")
            }
            (false, Provider::GitHub) => {
                ("+", "Ajouter au résumé Markdown privé de la revue GitHub.")
            }
            (false, Provider::GitLab) => {
                ("+", "Ajouter à la revue comme brouillon privé sur GitLab.")
            }
        };
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), ui.spacing().interact_size.y),
            Layout::right_to_left(Align::Center),
            |ui| {
                let toggle = ui
                    .button(RichText::new(symbol).font(semibold(16.)))
                    .on_hover_text(hint);
                let edit = ui.button("Modifier");
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.checkbox(&mut self.checked, label)
                });
                if toggle.clicked() {
                    Some(Action::Toggle(self.id.clone(), !self.in_review))
                } else if edit.clicked() {
                    Some(Action::Edit(self.id.clone()))
                } else {
                    None
                }
            },
        )
        .inner
    }
}

#[derive(Serialize, Deserialize)]
struct Content {
    provider: Provider,
    url: String,
    head: String,
    drafts: Vec<Item>,
    last_decision: Option<String>,
    uncertain: bool,
    #[serde(default)]
    resume: Option<(Decision, String)>,
}

impl Content {
    fn github_review(&self) -> bool {
        self.provider == Provider::GitHub && self.drafts.iter().any(|item| item.badge.linked)
    }

    fn github_summary(&self) -> bool {
        self.github_review()
            && self
                .drafts
                .iter()
                .any(|item| item.badge.general && item.checked)
    }

    fn needs_final_message(&self, decision: Decision) -> bool {
        decision.requires_summary(self.provider) && !self.github_summary()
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

#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Send(Selection),
    NewGeneral,
    Edit(String),
    Toggle(String, bool),
}

#[derive(Serialize, Deserialize)]
struct Reply {
    action: Action,
    unfinished: Option<Selection>,
}

struct Saved {
    run_id: String,
    head: String,
    decision: Decision,
    summary: String,
    changes: HashMap<String, bool>,
}

#[derive(Default, Clone)]
pub(super) struct Form(Arc<Mutex<Option<Saved>>>);

impl Form {
    fn saved(&self) -> std::sync::MutexGuard<'_, Option<Saved>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn clear(&self) {
        *self.saved() = None;
    }

    fn restore(&self, run_id: &str, content: &mut Content) {
        let saved = self.saved();
        if let Some(saved) = saved
            .as_ref()
            .filter(|saved| saved.run_id == run_id && saved.head == content.head)
        {
            content.resume = Some((saved.decision, saved.summary.clone()));
            for item in &mut content.drafts {
                if let Some(checked) = saved.changes.get(&item.id) {
                    item.checked = *checked;
                }
            }
        }
    }

    fn remember(&self, run_id: String, content: &Content, reply: &Reply) -> Result<()> {
        let selection = match &reply.action {
            Action::Send(selection) => selection,
            _ => reply
                .unfinished
                .as_ref()
                .context("Sélection de revue manquante.")?,
        };
        let selected = selection.ids.iter().collect::<HashSet<_>>();
        let mut changes = HashMap::new();
        for item in &content.drafts {
            let checked = selected.contains(&item.id);
            if checked != item.in_review {
                changes.insert(item.id.clone(), checked);
            }
        }
        // An explicit edit or +/- must take precedence over a temporary checkmark.
        if let Action::Edit(id) | Action::Toggle(id, _) = &reply.action {
            changes.remove(id);
        }
        *self.saved() = Some(Saved {
            run_id,
            head: content.head.clone(),
            summary: selection.summary.clone(),
            decision: selection.decision,
            changes,
        });
        Ok(())
    }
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
        resume: None,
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
                in_review: review.in_review(draft),
                checked: review.in_review(draft),
            })
            .collect(),
    };
    // Keep the list stable while the reviewer checks and unchecks items.
    content.drafts.sort_by_cached_key(|draft| {
        let position = review
            .link
            .github_summary
            .as_ref()
            .and_then(|summary| summary.position(&draft.id))
            .unwrap_or(usize::MAX);
        (!draft.badge.general, position, !draft.checked)
    });
    Ok(content)
}

pub(super) fn open(
    review: &Review,
    events: Sender<Result<Option<Action>>>,
    form: &Form,
) -> Result<()> {
    let mut content = content_for_review(review)?;
    let run_id = review.link.run_id.clone();
    let form = form.clone();
    form.restore(&run_id, &mut content);
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--zed-submit")
        .current_dir(&review.folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("Impossible d’ouvrir la fenêtre d’envoi de la revue.")?;
    std::thread::spawn(move || {
        let exchange = || -> Result<Option<Action>> {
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
                form.clear();
                return Ok(None);
            }
            let reply: Reply = serde_json::from_slice(&output.stdout)?;
            form.remember(run_id, &content, &reply)?;
            Ok(Some(reply.action))
        };
        if events.send(exchange()).is_err() {
            eprintln!("Connexion à Zed interrompue.");
        }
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
    let mut content: Content = serde_json::from_str(&line)?;
    let (decision, summary) = content
        .resume
        .take()
        .unwrap_or((Decision::Comment, String::new()));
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
                decision,
                summary,
                management: None,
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
    management: Option<Action>,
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
            Decision::RequestChanges if self.content.github_summary() => {
                "Le résumé de la revue GitHub accompagne ta demande de modifications."
            }
            Decision::RequestChanges if provider == Provider::GitHub => {
                "Ajoute un message final pour demander des modifications sur GitHub."
            }
            Decision::RequestChanges => {
                "Demander des modifications sur GitLab avant de fusionner la MR."
            }
        };
        ui.colored_label(MUTED, help);
        ui.horizontal(|ui| {
            let total = self.content.drafts.len();
            let count = self.selected_count();
            appearance::title(ui, "Brouillons", 15.);
            ui.label(
                RichText::new(format!("{count} sur {total}"))
                    .font(semibold(14.))
                    .color(ACCENT),
            );
            if count < total && ui.available_width() > 680. && !self.content.excludes_github_draft()
            {
                ui.colored_label(MUTED, "Seuls les brouillons cochés seront publiés.");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button(RichText::new("+ Commentaire général").font(semibold(13.)))
                    .on_hover_text("Rédiger un brouillon sans l’associer à une ligne de code.")
                    .clicked()
                {
                    self.management = Some(Action::NewGeneral);
                }
                if total > 0 {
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
                }
            });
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
                let mut general = false;
                for item in &mut self.content.drafts {
                    if general != item.badge.general {
                        general = item.badge.general;
                        if general && self.content.provider == Provider::GitHub {
                            ui.horizontal(|ui| {
                                appearance::title(ui, "Commentaires généraux", 14.);
                                ui.label(
                                    RichText::new(
                                        "Les brouillons GitHub partagent un résumé Markdown privé.",
                                    )
                                    .size(12.)
                                    .color(MUTED),
                                );
                            });
                        } else {
                            appearance::title(
                                ui,
                                if general {
                                    "Commentaires généraux"
                                } else {
                                    "Autres commentaires"
                                },
                                14.,
                            );
                        }
                    }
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
                            if general {
                                if let Some(action) =
                                    item.general_controls(ui, label, self.content.provider)
                                {
                                    self.management = Some(action);
                                }
                            } else {
                                label.append(
                                    &item.destination,
                                    16.,
                                    TextFormat::simple(FontId::monospace(13.), MUTED),
                                );
                                ui.checkbox(&mut item.checked, label);
                            }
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
        let github_summary = self.content.github_summary();
        let required = self.content.needs_final_message(self.decision);
        ui.horizontal(|ui| {
            appearance::title(ui, "Message final", 14.);
            if required {
                ui.colored_label(AMBER, "Obligatoire");
            } else {
                ui.colored_label(MUTED, "Facultatif");
            }
            if github_summary {
                ui.colored_label(
                    MUTED,
                    "Ajouté à la fin du résumé Markdown uniquement à l’envoi.",
                );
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
                                } else if github_summary {
                                    "Compléter le résumé privé de la PR…".to_owned()
                                } else {
                                    format!(
                                        "Écrire un message pour l’ensemble de la {}…",
                                        provider.noun()
                                    )
                                })
                                .desired_width(f32::INFINITY)
                                .desired_rows(2),
                        );
                    });
            });
        if !self.error.is_empty() {
            ui.colored_label(WARN, &self.error);
        }
        let has_summary = !self.summary.trim().is_empty();
        let count = self.selected_count() + usize::from(has_summary && !github_summary);
        let missing_summary = required && !has_summary;
        let incomplete = self.content.excludes_github_draft();
        let github_review = self.content.github_review();
        if github_review && !incomplete {
            ui.colored_label(
                MUTED,
                if github_summary {
                    "Envoie toute la revue depuis Zed. Le site GitHub peut omettre le résumé privé."
                } else {
                    "GitHub publie ensemble tous les brouillons de la revue en attente."
                },
            );
        }
        if incomplete {
            ui.colored_label(
                AMBER,
                "GitHub publie les brouillons ensemble. Coche-les ou utilise « − » pour les garder en local.",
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
                        "Explique ta demande dans le message final.".to_owned()
                    } else if !valid {
                        "Coche un brouillon ou écris un message final.".to_owned()
                    } else if count == 0 {
                        format!("Envoi immédiat sur {} · Décision seule", provider.name())
                    } else if github_summary && has_summary {
                        format!("GitHub · {} + message final", batch::count(count))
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
        } else if send || self.management.is_some() {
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
            let reply = match self.management.take() {
                Some(action) => Reply {
                    action,
                    unfinished: Some(selected),
                },
                None => Reply {
                    action: Action::Send(selected),
                    unfinished: None,
                },
            };
            match write_line(io::stdout().lock(), &reply) {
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
    fn managing_a_draft_and_retrying_keep_the_unpublished_message_for_this_revision() -> Result<()>
    {
        let mut review = sample_review(Provider::GitHub, "https://github.com/acme/demo/pull/42");
        let content = content_for_review(&review)?;
        let form = Form::default();
        let selection = || Selection {
            ids: vec!["added".into()],
            decision: Decision::RequestChanges,
            summary: "Message **final**".into(),
        };
        for reply in [
            Reply {
                action: Action::NewGeneral,
                unfinished: Some(selection()),
            },
            Reply {
                action: Action::Send(selection()),
                unfinished: None,
            },
        ] {
            form.remember("run".into(), &content, &reply)?;
            let mut restored = content_for_review(&review)?;
            form.restore("run", &mut restored);
            assert_eq!(
                restored.resume,
                Some((Decision::RequestChanges, selection().summary))
            );
            assert!(
                restored
                    .drafts
                    .iter()
                    .any(|draft| draft.id == "added" && draft.checked)
            );
        }
        let mut elsewhere = content_for_review(&review)?;
        form.restore("other", &mut elsewhere);
        assert!(elsewhere.resume.is_none());
        review.head = "new".into();
        let mut next = content_for_review(&review)?;
        form.restore("run", &mut next);
        assert!(next.resume.is_none());
        form.clear();
        assert!(form.saved().is_none());
        Ok(())
    }

    #[test]
    fn github_generals_follow_summary_order_and_replace_the_required_final_message() -> Result<()> {
        let mut review = sample_review(Provider::GitHub, "https://github.com/acme/demo/pull/42");
        review
            .link
            .pending
            .extend(["imported".into(), "added".into()]);
        assert!(content_for_review(&review)?.needs_final_message(Decision::RequestChanges));
        review.link.github_summary = Some(serde_json::from_value(serde_json::json!({
            "reference": {"id": "review", "database_id": 9, "author_id": 7, "body": "Texte\n\n---\n\nTexte"},
            "parts": [{"id": "added", "body": "Texte"}, {"id": "imported", "body": "Texte"}]
        }))?);
        let dialog = content_for_review(&review)?;
        assert!(!dialog.needs_final_message(Decision::RequestChanges));
        assert_eq!(
            dialog
                .drafts
                .iter()
                .map(|draft| draft.id.as_str())
                .collect::<Vec<_>>(),
            ["added", "imported"]
        );
        assert!(
            dialog
                .drafts
                .iter()
                .all(|draft| draft.badge.general && draft.badge.synced)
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
        assert!(dialog.needs_final_message(Decision::RequestChanges));
        let general = dialog
            .drafts
            .iter_mut()
            .find(|draft| draft.badge.general)
            .context("missing general draft")?;
        general.checked = true;
        assert!(!dialog.needs_final_message(Decision::RequestChanges));
        let item = dialog
            .drafts
            .iter_mut()
            .find(|draft| draft.badge.linked)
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
