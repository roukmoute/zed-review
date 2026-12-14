//! Only the final action sends the selection to the LSP for validation and publication.
use super::{Decision, Review, batch};
use crate::appearance::{
    self, ACCENT, ACTIVE_BG, AMBER, BORDER, CANVAS, INK, MUTED, SIDEBAR, SURFACE, WARN, semibold,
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
    #[serde(skip)]
    checked: bool,
}

#[derive(Serialize, Deserialize)]
struct Content {
    url: String,
    head: String,
    drafts: Vec<Item>,
    last_decision: Option<String>,
    uncertain: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Selection {
    pub(super) ids: Vec<String>,
    pub(super) decision: Decision,
    pub(super) summary: String,
}

pub(super) fn open(review: &Review, events: Sender<Result<Option<Selection>>>) -> Result<()> {
    let mut seen = HashSet::new();
    let content = Content {
        url: review.url.clone(),
        head: review.head.clone(),
        last_decision: review
            .link
            .receipts
            .get(&review.decision_key())
            .map(|value| {
                match value.as_deref() {
                    Some("approve") => "Approbation envoyée depuis Zed.",
                    Some("request_changes") => "Demande de modifications envoyée depuis Zed.",
                    _ => "Décision non confirmée. Vérifie la MR dans GitLab.",
                }
                .into()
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
                checked: false,
            })
            .collect(),
    };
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
    fn heading(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            appearance::title(ui, "Envoyer la revue", 20.);
            ui.separator();
            let url = &self.content.url;
            let mr = url.rsplit('/').next().unwrap_or_default();
            ui.label(
                RichText::new(format!("MR !{mr}"))
                    .font(semibold(14.))
                    .color(ACCENT),
            );
            ui.label(
                RichText::new(&self.content.head[..8])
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
                "Certains envois restent incertains. Vérifie les commentaires dans GitLab.",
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
            Decision::Approve => "Approuver cette version de la MR, avec ou sans commentaire.",
            Decision::RequestChanges => {
                "Demander des modifications sur GitLab avant de fusionner la MR."
            }
        };
        ui.colored_label(MUTED, help);
        ui.horizontal(|ui| {
            let total = self.content.drafts.len();
            let count = self
                .content
                .drafts
                .iter()
                .filter(|item| item.checked)
                .count();
            appearance::title(ui, "Brouillons à publier", 15.);
            ui.label(
                RichText::new(format!("{count} / {total}"))
                    .font(semibold(14.))
                    .color(ACCENT),
            );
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
                ui.colored_label(MUTED, "Aucun brouillon à publier. Tu peux ajouter un commentaire général ou donner ton avis sur la MR.");
            });
            return;
        }
        ScrollArea::vertical()
            .id_salt("drafts")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in &mut self.content.drafts {
                    let (fill, stroke) = if item.checked {
                        (ACTIVE_BG, ACCENT)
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
                            label.append(&item.title, 0., TextFormat::simple(semibold(14.), INK));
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
        ui.horizontal(|ui| {
            appearance::title(ui, "Commentaire général", 14.);
            ui.colored_label(MUTED, "Facultatif");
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
                                .hint_text("Écrire un message pour l’ensemble de la MR…")
                                .desired_width(f32::INFINITY)
                                .desired_rows(3),
                        );
                    });
            });
        if !self.error.is_empty() {
            ui.colored_label(WARN, &self.error);
        }
        let count = self
            .content
            .drafts
            .iter()
            .filter(|item| item.checked)
            .count()
            + usize::from(!self.summary.trim().is_empty());
        let valid = self.decision != Decision::Comment || count > 0;
        let label = match self.decision {
            Decision::Comment => "Envoyer les commentaires",
            Decision::Approve => "Approuver la MR",
            Decision::RequestChanges => "Demander des modifications",
        };
        ui.horizontal(|ui| {
            let cancel = ui
                .add(Button::new("Annuler").min_size(vec2(88., 36.)))
                .clicked();
            let send = ui
                .with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let send = appearance::primary(ui, label, valid);
                    let help = if !valid {
                        "Coche un brouillon ou écris un commentaire général.".to_owned()
                    } else if count == 0 {
                        "Envoi immédiat sur GitLab · Décision seule".to_owned()
                    } else {
                        format!("Envoi immédiat sur GitLab · {}", batch::count(count))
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
