use crate::{
    appearance::{self, ACCENT, BORDER, CANVAS, INK, MUTED, SURFACE, WARN, semibold},
    launcher, source,
};
use anyhow::Result;
use eframe::egui::{
    self, Align, Button, Frame, Layout, RichText, ScrollArea, Stroke, TextEdit, Ui, vec2,
};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default)]
struct Library {
    input: String,
    base: String,
    head: String,
    entries: Vec<launcher::Entry>,
    error: String,
    pending: Option<Receiver<Result<()>>>,
    copied: Option<String>,
    focused: bool,
}

pub(crate) fn show() -> Result<()> {
    eframe::run_native(
        "Zed Review",
        eframe::NativeOptions {
            centered: true,
            viewport: egui::ViewportBuilder::default()
                .with_app_id("io.github.roukmoute.ZedReview")
                .with_inner_size(vec2(790., 590.))
                .with_min_inner_size(vec2(650., 480.)),
            ..Default::default()
        },
        Box::new(|cc| {
            appearance::install(&cc.egui_ctx);
            let mut library = Library::default();
            match launcher::list() {
                Ok(entries) => library.entries = entries,
                Err(error) => library.error = format!("{error:#}"),
            }
            Ok(Box::new(library))
        }),
    )
    .map_err(|error| anyhow::anyhow!("Ouverture impossible. {error}"))
}

impl Library {
    fn launch(&mut self, ui: &Ui, action: impl FnOnce() -> Result<()> + Send + 'static) {
        self.error.clear();
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        let context = ui.ctx().clone();
        std::thread::spawn(move || {
            if sender.send(action()).is_ok() {
                context.request_repaint();
            }
        });
    }

    fn form(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            appearance::title(ui, "Zed Review", 25.);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Essayer la démo").clicked() {
                    self.launch(ui, || launcher::open(&launcher::demo()?));
                }
            });
        });
        ui.add_space(12.);
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1., BORDER))
            .corner_radius(10)
            .inner_margin(18)
            .show(ui, |ui| {
                appearance::title(ui, "Nouvelle revue", 17.);
                ui.add_space(2.);
                ui.horizontal(|ui| {
                    let response = ui.add(
                        TextEdit::singleline(&mut self.input)
                            .hint_text(
                                "Chemin Git, URL de merge request GitLab ou de pull request GitHub",
                            )
                            .margin(9.)
                            .desired_width(ui.available_width() - 113.),
                    );
                    if !self.focused {
                        response.request_focus();
                        self.focused = true;
                    }
                    if ui
                        .add_sized([98., 34.], Button::new("Parcourir…"))
                        .clicked()
                        && let Some(path) = rfd::FileDialog::new().pick_folder()
                    {
                        self.input = path.display().to_string();
                    }
                });
                let remote = self.input.trim().contains("://");
                if !remote {
                    ui.horizontal(|ui| {
                        ui.label("Base");
                        ui.add(
                            TextEdit::singleline(&mut self.base)
                                .hint_text("Parent")
                                .desired_width(140.)
                                .margin(6.),
                        );
                        ui.label("Révision");
                        ui.add(
                            TextEdit::singleline(&mut self.head)
                                .hint_text("HEAD")
                                .desired_width(140.)
                                .margin(6.),
                        );
                    });
                }
                ui.add_space(4.);
                ui.horizontal(|ui| {
                    let hint = match source::provider(self.input.trim()) {
                        Some(provider) => {
                            format!("{} · Envoi sur action explicite", provider.name())
                        }
                        None => "Brouillons locaux · Export Markdown".to_owned(),
                    };
                    ui.label(RichText::new(hint).color(MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let ready = !self.input.trim().is_empty();
                        if appearance::primary(ui, "Ouvrir la revue", ready)
                            || (ready && ui.input(|input| input.key_pressed(egui::Key::Enter)))
                        {
                            let input = self.input.trim().to_owned();
                            let optional = |s: &str| {
                                (!remote && !s.trim().is_empty()).then(|| s.trim().to_owned())
                            };
                            let base = optional(&self.base);
                            let head = optional(&self.head);
                            self.launch(ui, move || {
                                let folder =
                                    source::prepare(&input, base.as_deref(), head.as_deref())?;
                                launcher::open(&folder)
                            });
                        }
                    });
                });
            });
    }

    fn recent(&mut self, ui: &mut Ui) {
        ui.add_space(16.);
        appearance::title(ui, "Revues récentes", 16.);
        if self.entries.is_empty() {
            ui.add_space(12.);
            ui.colored_label(
                MUTED,
                "Tes revues apparaîtront ici. La démo fonctionne hors ligne.",
            );
            return;
        }
        let mut selected = None;
        ScrollArea::vertical().show(ui, |ui| {
            for entry in &self.entries {
                Frame::new()
                    .fill(SURFACE)
                    .inner_margin(12)
                    .corner_radius(8)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.allocate_ui(vec2(ui.available_width() - 277., 44.), |ui| {
                                ui.vertical(|ui| {
                                    let name = entry
                                        .source
                                        .strip_prefix("https://")
                                        .unwrap_or(&entry.source);
                                    let label = if name.starts_with('/') {
                                        name.rsplit('/').next().unwrap_or(name)
                                    } else {
                                        name
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(label).font(semibold(14.)).color(INK),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&entry.source);
                                    ui.label(
                                        RichText::new(format!(
                                            "{}    ·    {} commentaire{}",
                                            &entry.head[..8],
                                            entry.count,
                                            if entry.count == 1 { "" } else { "s" }
                                        ))
                                        .color(MUTED)
                                        .size(12.),
                                    );
                                });
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.button(RichText::new("Rouvrir").color(ACCENT)).clicked() {
                                    selected = Some(entry.id.clone());
                                }
                                let copy = if self.copied.as_ref() == Some(&entry.id) {
                                    "Copié"
                                } else {
                                    "Copier en Markdown"
                                };
                                if ui.button(copy).clicked() {
                                    match launcher::export(&entry.id) {
                                        Ok(text) => {
                                            ui.ctx().copy_text(text);
                                            self.copied = Some(entry.id.clone());
                                        }
                                        Err(error) => self.error = format!("{error:#}"),
                                    }
                                }
                            });
                        });
                    });
            }
        });
        if let Some(id) = selected {
            self.launch(ui, move || launcher::run(&["--open".into(), id.into()]));
        }
    }
}

impl eframe::App for Library {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(Ok(())) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                Err(TryRecvError::Empty) => (),
                failure => {
                    self.error = match failure {
                        Ok(Err(error)) => format!("{error:#}"),
                        _ => "Ouverture interrompue.".into(),
                    };
                    self.pending = None;
                }
            }
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(CANVAS).inner_margin(24))
            .show(ui, |ui| {
                ui.add_enabled_ui(self.pending.is_none(), |ui| self.form(ui));
                if let Some(_pending) = &self.pending {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Préparation de la revue…");
                    });
                }
                if !self.error.is_empty() {
                    ui.colored_label(WARN, &self.error);
                }
                ui.add_enabled_ui(self.pending.is_none(), |ui| self.recent(ui));
            });
    }
}
