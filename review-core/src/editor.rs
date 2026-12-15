//! Comment editor for Zed Review. The GUI has no publishing capability.
//! Its private pipes carry display data and the user's save or publish choice.
//! Only the original LSP can validate the destination and publish remotely.
use super::{
    Draft, Review,
    card::DraftBadge,
    formatting::{self, Format},
    source::Provider,
};
use crate::appearance::{
    self, ACCENT, ACTIVE_BG, AMBER, BLUE, BORDER, CANVAS, INK, MUTED, SIDEBAR, SURFACE, WARN,
    semibold,
};
use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Sender, bounded};
use eframe::egui::{
    self, Align, Button, FontId, Frame, Id, Key, Layout, Modifiers, RichText, Stroke, Ui,
    text::{CCursor, CCursorRange},
    vec2,
};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, Stdio};

const EDIT_TITLE: &str = "Modifier le commentaire · Zed Review";
const EDIT_SIZE: egui::Vec2 = vec2(980., 556.);
const EDIT_MIN: egui::Vec2 = vec2(720., 390.);

#[derive(Serialize, Deserialize)]
struct Content {
    creating: bool,
    read_only: bool,
    editable: bool,
    provider: Option<Provider>,
    #[serde(default)]
    supports_private: bool,
    #[serde(default)]
    grouped_on_github: bool,
    published_body: Option<String>,
    badge: Option<DraftBadge>,
    #[serde(default)]
    pending_count: usize,
    #[serde(default)]
    in_review: bool,
    title: String,
    destination: String,
    url: String,
    body: String,
    suggestion: Option<String>,
}

impl Content {
    fn github_summary(&self) -> bool {
        self.provider == Some(Provider::GitHub)
            && self.badge.as_ref().is_some_and(|badge| badge.general)
    }

    fn review_choice(&self) -> Option<bool> {
        // An imported draft is never included just because another comment
        // has already started a review.
        (self.provider.is_some() && self.editable && self.published_body.is_none())
            .then_some(self.creating || self.in_review)
    }

    fn status(&self, synced_body: Option<&str>) -> (&str, egui::Color32) {
        if let Some(published) = &self.published_body {
            return if published == &self.body {
                ("Publié", ACCENT)
            } else {
                ("Publié · Modifications locales", AMBER)
            };
        }
        if self.creating {
            ("Nouveau commentaire", MUTED)
        } else if synced_body.is_some_and(|body| body != self.body) {
            ("Brouillon · Modifications locales", AMBER)
        } else if let Some(badge) = &self.badge {
            (&badge.label, badge.color())
        } else if self.editable {
            ("Brouillon local", AMBER)
        } else {
            ("Lecture seule", MUTED)
        }
    }

    fn save_label(&self, choice: Option<bool>) -> (String, egui::Color32) {
        match (choice, self.provider) {
            (Some(true), _) if self.github_summary() && self.supports_private => {
                ("Enregistrer dans le résumé GitHub".into(), BLUE)
            }
            (Some(true), Some(provider)) if self.supports_private => {
                let name = provider.name();
                let label = if self.badge.as_ref().is_some_and(|badge| badge.synced) {
                    format!("Mettre à jour le brouillon {name}")
                } else {
                    format!("Enregistrer le brouillon sur {name}")
                };
                (label, BLUE)
            }
            (Some(true), _) => ("Garder dans la revue en local".into(), AMBER),
            (Some(false), _) if self.in_review => ("Garder uniquement en local".into(), AMBER),
            _ => ("Enregistrer en local".into(), AMBER),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    Draft,
    Add,
    Finish,
    Publish,
}

impl Action {
    fn save(review_choice: Option<bool>) -> Self {
        match review_choice {
            Some(true) => Self::Add,
            _ => Self::Draft,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Submission {
    body: String,
    action: Action,
}

pub(super) enum Event {
    Save(String, Action, Sender<Result<(), String>>),
    Closed(Result<Option<Action>>),
}

fn send(mut writer: impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

pub(super) fn open(
    review: &Review,
    draft: &Draft,
    creating: bool,
    preview: bool,
    events: Sender<Event>,
) -> Result<()> {
    let badge = review
        .available(draft)
        .then(|| DraftBadge::for_review(review, draft));
    let grouped_on_github = review.provider == Some(Provider::GitHub)
        && badge.as_ref().is_some_and(|badge| badge.linked)
        && review.drafts.iter().any(|other| {
            other.id != draft.id
                && review.available(other)
                && DraftBadge::linked_to_review(review, other)
        });
    let content = Content {
        creating,
        read_only: preview,
        provider: review.provider,
        supports_private: review.supports_private(draft),
        grouped_on_github,
        editable: creating || review.editable(draft),
        published_body: draft.published.as_ref().map(|p| p.body.clone()),
        badge,
        pending_count: review.pending_count(),
        in_review: review.in_review(draft),
        title: draft.title.clone(),
        destination: draft.destination.clone(),
        url: review.url.clone(),
        body: draft.body.clone(),
        suggestion: review.suggestion(draft),
    };
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--zed-editor")
        .current_dir(&review.folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("Impossible de démarrer l’éditeur de commentaire.")?;
    // A native event loop needs its own main thread. Keep the LSP responsive
    // while the window is open, including when a long draft fills the pipe.
    std::thread::spawn(move || {
        let mut exchange = || -> Result<Option<Action>> {
            let mut input = child
                .stdin
                .take()
                .context("Entrée de l’éditeur indisponible.")?;
            let output = BufReader::new(
                child
                    .stdout
                    .take()
                    .context("Sortie de l’éditeur indisponible.")?,
            );
            send(&mut input, &content)?;
            for line in output.lines() {
                let submission: Submission = serde_json::from_str(&line?)?;
                let (reply, result) = bounded(1);
                events.send(Event::Save(submission.body, submission.action, reply))?;
                let saved = result.recv()?;
                send(&mut input, &saved)?;
                if saved.is_ok() {
                    return Ok(Some(submission.action));
                }
            }
            Ok(None)
        };
        let outcome = exchange();
        if outcome.is_err()
            && let Err(error) = child.kill()
        {
            eprintln!("Fermeture de l’éditeur impossible. {error}");
        }
        let status = child.wait();
        let closed = outcome.and_then(|action| {
            ensure!(
                status?.success(),
                "L’éditeur s’est arrêté. Essaie l’action « Modifier dans un onglet Markdown »."
            );
            Ok(action)
        });
        if events.send(Event::Closed(closed)).is_err() {
            eprintln!("Connexion à Zed interrompue.");
        }
    });
    Ok(())
}

fn read<T: serde::de::DeserializeOwned>() -> Result<T> {
    let mut line = String::new();
    ensure!(
        io::stdin().read_line(&mut line)? > 0,
        "Connexion à Zed interrompue."
    );
    Ok(serde_json::from_str(&line)?)
}

pub fn run_editor() -> Result<()> {
    let content: Content = read()?;
    let (title, size, minimum) = if content.read_only {
        // A short comment should feel like a card. Longer discussions and
        // suggestions can scroll without pushing the controls off screen.
        let rows = content.body.lines().take(16).count() as f32;
        let height = (228. + rows * 24.).min(560.);
        (
            "Aperçu du commentaire · Zed Review",
            vec2(800., height),
            vec2(520., 220.),
        )
    } else if content.creating {
        ("Ajouter un commentaire · Zed Review", EDIT_SIZE, EDIT_MIN)
    } else {
        (EDIT_TITLE, EDIT_SIZE, EDIT_MIN)
    };
    eframe::run_native(
        title,
        eframe::NativeOptions {
            centered: true,
            viewport: egui::ViewportBuilder::default()
                .with_app_id("io.github.roukmoute.ZedReview.editor")
                .with_active(true)
                .with_inner_size(size)
                .with_min_inner_size(minimum),
            ..Default::default()
        },
        Box::new(move |cc| {
            appearance::install(&cc.egui_ctx);
            Ok(Box::new(Editor {
                focus: !content.read_only,
                review_choice: content.review_choice(),
                synced_body: content
                    .badge
                    .as_ref()
                    .is_some_and(|badge| badge.synced)
                    .then(|| content.body.clone()),
                content,
                preview: false,
                markdown: CommonMarkCache::default(),
                selection: None,
                error: String::new(),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Impossible d’ouvrir l’éditeur de commentaire. {e}"))
}

struct Editor {
    content: Content,
    review_choice: Option<bool>,
    synced_body: Option<String>,
    preview: bool,
    markdown: CommonMarkCache,
    focus: bool,
    selection: Option<CCursorRange>,
    error: String,
}

fn editor_id() -> Id {
    Id::unique("zed-review-body")
}

impl Provider {
    pub(super) fn publication_label(self, update: bool) -> String {
        let action = if update { "Mettre à jour" } else { "Publier" };
        format!("{action} sur {}", self.name())
    }
}

impl Editor {
    fn submit(&self, action: Action) -> Result<()> {
        send(
            io::stdout().lock(),
            &Submission {
                body: self.content.body.clone(),
                action,
            },
        )?;
        read::<Result<(), String>>()?.map_err(anyhow::Error::msg)
    }

    fn format(&mut self, format: Format) {
        let end = self.content.body.chars().count();
        let selection = self.selection.map_or(end..end, |cursor| {
            let range = cursor.as_sorted_char_range();
            range.start.0..range.end.0
        });
        let range = formatting::apply(
            &mut self.content.body,
            selection,
            format,
            self.content.suggestion.as_deref(),
        );
        self.selection = Some(CCursorRange::two(
            CCursor::new(range.start),
            CCursor::new(range.end),
        ));
        self.focus = true;
    }

    fn header(&self, ui: &mut Ui) {
        let (status, color) = self.content.status(self.synced_body.as_deref());
        let title = |ui: &mut Ui, size| {
            ui.add(
                egui::Label::new(
                    RichText::new(&self.content.title)
                        .font(semibold(size))
                        .color(INK),
                )
                .truncate(),
            )
            .on_hover_text(&self.content.title);
        };
        ui.horizontal(|ui| {
            Frame::new()
                .fill(color.gamma_multiply(0.13))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("●   {status}"))
                            .font(semibold(12.))
                            .color(color),
                    );
                });
            ui.label(
                RichText::new(self.content.provider.map_or_else(
                    || "Revue locale".to_owned(),
                    |provider| provider.label(&self.content.url),
                ))
                .color(MUTED),
            )
            .on_hover_text(&self.content.url);
            ui.separator();
            ui.add(
                egui::Label::new(
                    RichText::new(&self.content.destination)
                        .monospace()
                        .color(MUTED),
                )
                .truncate(),
            )
            .on_hover_text(&self.content.destination);
            if !self.content.read_only {
                ui.separator();
                title(ui, 15.);
            }
        });
        if self.content.read_only {
            title(ui, 20.);
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        use Format::*;
        let narrow = ui.available_width() < 790.;
        ui.spacing_mut().item_spacing.x = if narrow { 1. } else { 4. };
        ui.spacing_mut().button_padding = vec2(6., 4.);
        for (tab, label) in [(false, "Écrire"), (true, "Aperçu")] {
            if ui
                .selectable_label(
                    self.preview == tab,
                    RichText::new(label).font(semibold(13.)),
                )
                .clicked()
            {
                self.preview = tab;
                self.focus = !tab;
            }
        }
        ui.separator();
        if self.preview {
            ui.label(RichText::new("Aperçu Markdown").color(MUTED));
            return;
        }
        for (format, icon, help) in [
            (Heading, "H", "Titre"),
            (Bold, "B", "Gras"),
            (Italic, "I", "Italique"),
            (Strike, "S", "Barré"),
            (Code, "<>", "Code en ligne"),
            (CodeBlock, "{ }", "Bloc de code"),
            (Link, "🔗", "Insérer un lien"),
            (Quote, "❞", "Citation"),
            (BulletList, "• ≡", "Liste à puces"),
            (OrderedList, "1.", "Liste numérotée"),
            (TaskList, "☑", "Liste de tâches"),
            (Table, "▦", "Tableau"),
        ] {
            if matches!(format, Code | BulletList) {
                ui.separator();
            }
            let label = RichText::new(icon).color(INK).size(15.);
            let label = match format {
                Bold => label.font(semibold(16.)),
                Italic => label.italics(),
                Strike => label.strikethrough(),
                Code | CodeBlock => label.monospace(),
                _ => label,
            };
            let shortcut = match format {
                Bold => Some(Key::B),
                Italic => Some(Key::I),
                Link => Some(Key::K),
                _ => None,
            };
            let tooltip = if let Some(key) = shortcut {
                let keys = ui
                    .ctx()
                    .format_shortcut(&egui::KeyboardShortcut::new(Modifiers::COMMAND, key));
                format!("{help}   {keys}")
            } else {
                help.to_owned()
            };
            let clicked = ui
                .add(
                    Button::new(label)
                        .frame_when_inactive(false)
                        .min_size(vec2(28., 30.)),
                )
                .on_hover_text(tooltip)
                .clicked();
            if clicked
                || shortcut
                    .is_some_and(|key| ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, key)))
            {
                self.format(format);
            }
        }
        ui.menu_button(RichText::new("☺").size(17.), |ui| {
            egui::Grid::new("emoji").show(ui, |ui| {
                for row in [
                    ["👍", "👎", "💡", "💬"],
                    ["😊", "🎉", "🚀", "❤"],
                    ["🐛", "⚠", "✔", "❓"],
                ] {
                    for symbol in row {
                        if ui.button(RichText::new(symbol).size(18.)).clicked() {
                            self.format(Emoji(symbol));
                            ui.close();
                        }
                    }
                    ui.end_row();
                }
            });
        })
        .response
        .on_hover_text("Insérer un emoji");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let button = Button::new(
                RichText::new("+  Suggestion")
                    .font(semibold(13.))
                    .color(ACCENT),
            )
            .fill(ACTIVE_BG)
            .min_size(vec2(115., 30.));
            if ui
                .add_enabled(self.content.suggestion.is_some(), button)
                .on_hover_text("Insérer les lignes commentées, puis modifier le code proposé")
                .on_disabled_hover_text(
                    "Sélectionne un commentaire sur une plage de code compatible.",
                )
                .clicked()
            {
                self.format(Suggestion);
            }
        });
    }

    fn show_preview(&mut self, ui: &mut Ui) {
        let body = &self.content.body;
        let mut next = 0;
        ui.style_mut()
            .text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(16.));
        ui.style_mut()
            .text_styles
            .insert(egui::TextStyle::Monospace, FontId::monospace(15.));
        for change in super::card::changes(body, self.content.suggestion.as_deref()) {
            let prose = &body[next..change.range.start];
            if !prose.trim().is_empty() {
                CommonMarkViewer::new().show(ui, &mut self.markdown, prose);
            }
            show_change(ui, change.before, change.after);
            next = change.range.end;
        }
        if !body[next..].trim().is_empty() {
            CommonMarkViewer::new().show(ui, &mut self.markdown, &body[next..]);
        }
    }

    // This view deliberately has no form, save shortcut, or publish action.
    // The writer's own Markdown preview tab remains part of its edit session.
    fn reader(&mut self, ui: &mut Ui) {
        let mut close = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let mut edit = false;
        egui::Panel::bottom("reader-actions")
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(CANVAS)
                    .inner_margin(egui::Margin::symmetric(20, 12)),
            )
            .show(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.content.editable {
                        edit = appearance::primary(ui, "Modifier", true);
                    }
                    close |= ui
                        .add(Button::new("Fermer").min_size(vec2(90., 36.)))
                        .clicked();
                });
            });
        egui::Panel::top("reader-heading")
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(CANVAS)
                    .inner_margin(egui::Margin::symmetric(20, 14)),
            )
            .show(ui, |ui| self.header(ui));
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(CANVAS)
                    .inner_margin(egui::Margin::symmetric(20, 0)),
            )
            .show(ui, |ui| {
                Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1., BORDER))
                    .inner_margin(16)
                    .corner_radius(8)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("reader-body")
                            .auto_shrink([false, false])
                            .show(ui, |ui| self.show_preview(ui));
                    });
            });
        if close {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if edit {
            self.content.read_only = false;
            self.focus = true;
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Title(EDIT_TITLE.into()));
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::MinInnerSize(EDIT_MIN));
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::InnerSize(EDIT_SIZE));
        }
    }

    fn review_option(&mut self, ui: &mut Ui) {
        let Some(include) = &mut self.review_choice else {
            return;
        };
        ui.horizontal(|ui| {
            let count = self.content.pending_count;
            let private = self.content.supports_private;
            let label = if self.content.in_review {
                "Conserver dans la revue"
            } else if count == 0 {
                "Démarrer une revue"
            } else {
                "Ajouter à la revue"
            };
            let color = if private && *include { BLUE } else { AMBER };
            ui.checkbox(
                include,
                RichText::new(label).font(semibold(14.)).color(color),
            );
            if count > 0 {
                ui.label(
                    RichText::new(format!("{} en attente", super::batch::count(count)))
                        .color(MUTED)
                        .size(13.),
                );
            }
            ui.separator();
            let hint = match (*include, private, self.content.provider) {
                (true, true, _) if self.content.github_summary() => {
                    "Résumé Markdown privé de la PR."
                }
                (true, true, Some(Provider::GitHub)) => "Visible uniquement par toi dans la PR.",
                (true, true, Some(Provider::GitLab)) => "Visible uniquement par toi dans la MR.",
                (true, _, _) => "Le brouillon reste en local.",
                (false, _, _) if self.content.github_summary() && self.content.in_review => {
                    "Retire ce commentaire du résumé privé."
                }
                (false, _, _) if self.content.in_review => {
                    "Enregistrer ne gardera que la copie locale."
                }
                (false, _, _) => "Le brouillon restera sur cet appareil.",
            };
            ui.label(RichText::new(hint).size(12.).color(MUTED));
        });
        if *include && self.content.github_summary() {
            ui.label(RichText::new("Envoie la revue depuis Zed. Le site GitHub peut omettre le résumé des commentaires généraux.").size(12.).color(MUTED));
        }
    }

    fn buttons(&self, ui: &mut Ui) -> Option<Action> {
        let valid = !self.content.body.trim().is_empty();
        let published = self.content.published_body.as_ref();
        let (save_label, color) = self.content.save_label(self.review_choice);
        let save = appearance::colored_button(ui, &save_label, valid, color)
            .then(|| Action::save(self.review_choice));
        let Some(provider) = self.content.provider else {
            return save;
        };
        let (action, label, tooltip) = match (published, self.review_choice) {
            (Some(_), _) => (
                Action::Publish,
                provider.publication_label(true),
                "Modifier le commentaire existant",
            ),
            (None, Some(true))
                if self.content.grouped_on_github || self.content.github_summary() =>
            {
                (
                    Action::Finish,
                    "Envoyer la revue…".into(),
                    "Enregistrer ce brouillon privé et vérifier toute la revue GitHub avant l’envoi.",
                )
            }
            (None, Some(true)) => (
                Action::Finish,
                "Terminer la revue…".into(),
                if self.content.supports_private {
                    "Enregistrer le brouillon privé puis vérifier la revue avant l’envoi."
                } else {
                    "Enregistrer le brouillon local puis vérifier la revue avant l’envoi."
                },
            ),
            (None, _) if self.content.grouped_on_github => return save,
            _ => (
                Action::Publish,
                provider.publication_label(false),
                "Publier immédiatement ce commentaire",
            ),
        };
        let clicked = ui
            .add_enabled(
                valid && published != Some(&self.content.body),
                Button::new(label).min_size(vec2(150., 36.)),
            )
            .on_hover_text(tooltip)
            .clicked();
        if published.is_some() && ui.available_width() > 265. {
            ui.label(
                RichText::new("Mise à jour du commentaire publié")
                    .size(12.)
                    .color(MUTED),
            );
        }
        clicked.then_some(action).or(save)
    }

    fn body(&mut self, ui: &mut Ui) {
        let size = ui.available_size();
        egui::ScrollArea::vertical()
            .id_salt(("comment", self.preview))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.preview {
                    self.show_preview(ui);
                } else {
                    let mut output = egui::TextEdit::multiline(&mut self.content.body)
                        .id(editor_id())
                        .frame(Frame::NONE)
                        .font(FontId::monospace(16.))
                        .text_color(INK)
                        .hint_text("Écrire un commentaire en Markdown…")
                        .desired_width(f32::INFINITY)
                        .desired_rows(1)
                        .min_size(size)
                        .lock_focus(true)
                        .show(ui);
                    // egui collapses the selection while a toolbar button owns
                    // focus. Restore it after layout so typing replaces the placeholder.
                    if self.focus {
                        output.response.request_focus();
                        if let Some(selection) = self.selection {
                            output.state.cursor.set_char_range(Some(selection));
                            output.state.store(ui.ctx(), editor_id());
                        }
                        self.focus = false;
                    } else if output.response.has_focus() {
                        self.selection = output.state.cursor.char_range();
                    }
                }
            });
    }
}

fn show_change(ui: &mut Ui, before: Option<&str>, after: &str) {
    ui.label(
        RichText::new("Suggestion")
            .font(semibold(13.))
            .color(ACCENT),
    );
    if before == Some(after) {
        ui.colored_label(AMBER, "Le code proposé est identique à l’original.");
    }
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.;
        if let Some(code) = before {
            code_band(ui, "−", code, egui::Color32::from_rgb(63, 46, 52), WARN);
        }
        code_band(ui, "+", after, ACTIVE_BG, ACCENT);
    });
}

fn code_band(ui: &mut Ui, sign: &str, code: &str, fill: egui::Color32, accent: egui::Color32) {
    Frame::new()
        .fill(fill)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 18.;
            for line in code.split('\n') {
                ui.horizontal_top(|ui| {
                    ui.label(
                        RichText::new(sign)
                            .font(FontId::monospace(16.))
                            .color(accent),
                    );
                    ui.add_space(4.);
                    ui.add(
                        egui::Label::new(
                            RichText::new(line).font(FontId::monospace(15.)).color(INK),
                        )
                        .wrap()
                        .selectable(true),
                    );
                });
            }
        });
}

impl eframe::App for Editor {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        if self.content.read_only {
            self.reader(ui);
            return;
        }
        let mut cancel = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let save = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        let mut action = egui::Panel::bottom("actions")
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(CANVAS)
                    .inner_margin(egui::Margin::symmetric(20, 15)),
            )
            .show(ui, |ui| {
                if !self.error.is_empty() {
                    ui.colored_label(WARN, &self.error);
                }
                self.review_option(ui);
                ui.horizontal(|ui| {
                    cancel |= ui
                        .add(Button::new("Annuler").min_size(vec2(84., 36.)))
                        .clicked();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.buttons(ui))
                        .inner
                })
                .inner
            })
            .inner;
        egui::Panel::top("heading")
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(CANVAS)
                    .inner_margin(egui::Margin::symmetric(20, 14)),
            )
            .show(ui, |ui| self.header(ui));
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(CANVAS)
                    .inner_margin(egui::Margin::symmetric(20, 0)),
            )
            .show(ui, |ui| {
                Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1., BORDER))
                    .corner_radius(8)
                    .show(ui, |ui| {
                        Frame::new()
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| ui.horizontal(|ui| self.toolbar(ui)));
                        Frame::new()
                            .fill(SIDEBAR)
                            .inner_margin(16)
                            .corner_radius(egui::CornerRadius {
                                sw: 8,
                                se: 8,
                                ..Default::default()
                            })
                            .show(ui, |ui| self.body(ui));
                    });
            });
        if save {
            action = Some(Action::save(self.review_choice));
        }
        if cancel {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if let Some(action) = action
            && !self.content.body.trim().is_empty()
        {
            match self.submit(action) {
                Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self.error = format!("Enregistrement impossible. {e:#}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_new_and_already_included_comments_default_to_the_review() -> Result<()> {
        let mut content: Content = serde_json::from_value(json!({
            "creating": true, "read_only": false, "editable": true,
            "title": "Titre", "destination": "main.rs:2", "url": "", "body": "Texte"
        }))?;
        assert_eq!(content.review_choice(), None);
        for provider in [Provider::GitLab, Provider::GitHub] {
            content.provider = Some(provider);
            content.creating = true;
            content.pending_count = 0;
            content.in_review = false;
            content.published_body = None;
            assert_eq!(content.review_choice(), Some(true));
            content.pending_count = 2;
            assert_eq!(content.review_choice(), Some(true));

            content.creating = false;
            assert_eq!(content.review_choice(), Some(false));
            content.in_review = true;
            assert_eq!(content.review_choice(), Some(true));

            content.published_body = Some("Publié".into());
            assert_eq!(content.review_choice(), None);
        }
        Ok(())
    }

    #[test]
    fn saved_status_is_independent_of_the_next_private_action() -> Result<()> {
        let mut content: Content = serde_json::from_value(json!({
            "creating": false, "read_only": false, "editable": true, "provider": "GitHub",
            "title": "Titre", "destination": "main.rs:2", "url": "", "body": "Texte",
            "badge": {"label": "Brouillon local", "synced": false}
        }))?;
        assert_eq!(content.save_label(Some(true)).1, AMBER);
        assert_eq!(content.status(None), ("Brouillon local", AMBER));
        content.supports_private = true;
        for provider in [Provider::GitHub, Provider::GitLab] {
            content.provider = Some(provider);
            content.in_review = false;
            content.badge = None;
            let name = provider.name();
            assert_eq!(
                content.save_label(Some(true)),
                (format!("Enregistrer le brouillon sur {name}"), BLUE)
            );
            assert_eq!(content.status(None), ("Brouillon local", AMBER));
            content.in_review = true;
            let label = format!("Brouillon {name}");
            content.badge = Some(DraftBadge {
                label: label.clone(),
                synced: true,
                linked: true,
                general: false,
            });
            assert_eq!(
                content.save_label(Some(false)),
                ("Garder uniquement en local".into(), AMBER)
            );
            assert_eq!(content.status(Some("Texte")), (label.as_str(), BLUE));
            assert_eq!(content.status(Some("Avant")).1, AMBER);
        }

        content.badge = None;
        content.published_body = Some(content.body.clone());
        assert_eq!(content.status(None), ("Publié", ACCENT));
        content.body.push('!');
        assert_eq!(
            content.status(None),
            ("Publié · Modifications locales", AMBER)
        );
        Ok(())
    }

    #[test]
    fn saving_never_finishes_or_publishes() {
        assert_eq!(Action::save(None), Action::Draft);
        assert_eq!(Action::save(Some(false)), Action::Draft);
        assert_eq!(Action::save(Some(true)), Action::Add);
    }
}
