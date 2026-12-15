use crate::{
    appearance::{self, ACCENT, ACTIVE_BG, CANVAS, INK, MUTED, SIDEBAR, SURFACE, WARN, semibold},
    browser::Browser,
    catalog, launcher,
    source::{self, Provider},
};
use anyhow::Result;
use eframe::egui::{
    self, Align, Button, Frame, Layout, RichText, ScrollArea, Stroke, TextEdit, Ui, vec2,
};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Page {
    #[default]
    Recent,
    Remote(Provider),
    Local,
}

#[derive(Default)]
struct Library {
    page: Page,
    browser: Option<Browser>,
    current: Option<String>,
    input: String,
    path: String,
    base: String,
    head: String,
    entries: Vec<launcher::Entry>,
    error: String,
    opening: Option<Task<()>>,
    copied: Option<String>,
    focused: bool,
}

pub(super) struct Task<T>(Receiver<Result<T>>);

impl<T: Send + 'static> Task<T> {
    pub fn spawn(ctx: &egui::Context, work: impl FnOnce() -> Result<T> + Send + 'static) -> Self {
        let (sender, receiver) = mpsc::channel();
        let context = ctx.clone();
        std::thread::spawn(move || {
            if sender.send(work()).is_ok() {
                context.request_repaint();
            }
        });
        Self(receiver)
    }

    pub fn poll(&self) -> Option<Result<T>> {
        match self.0.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("Opération interrompue."))),
        }
    }
}

pub(crate) enum Start {
    Recent,
    Browse,
    Current(String),
}

pub(crate) fn show(start: Start) -> Result<()> {
    let _window = crate::ReviewWindow::register().inspect_err(|error| {
        eprintln!("Zed Review · Suivi des fenêtres indisponible. {error:#}");
    });
    eframe::run_native(
        "Zed Review",
        eframe::NativeOptions {
            centered: true,
            viewport: egui::ViewportBuilder::default()
                .with_app_id("io.github.roukmoute.ZedReview")
                .with_inner_size(vec2(1110., 730.))
                .with_min_inner_size(vec2(820., 510.)),
            ..Default::default()
        },
        Box::new(move |cc| {
            appearance::install(&cc.egui_ctx);
            let mut library = Library::default();
            match launcher::list() {
                Ok(entries) => library.entries = entries,
                Err(error) => library.error = format!("{error:#}"),
            }
            if !matches!(start, Start::Recent) {
                if let Start::Current(source) = start
                    && source::provider(&source).is_some()
                {
                    library.current = Some(source);
                }
                let current = library.current.as_deref().or_else(|| {
                    library
                        .entries
                        .iter()
                        .find(|e| source::provider(&e.source).is_some())
                        .map(|e| e.source.as_str())
                });
                let provider = current
                    .and_then(source::provider)
                    .unwrap_or(Provider::GitLab);
                library.browse(
                    &cc.egui_ctx,
                    provider,
                    current.and_then(|url| catalog::scope(url).ok()),
                );
            }
            Ok(Box::new(library))
        }),
    )
    .map_err(|error| anyhow::anyhow!("Ouverture impossible. {error}"))
}

fn brand(ui: &mut Ui) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(30., 30.), egui::Sense::hover());
        let painter = ui.painter();
        let at = |x, y| rect.min + vec2(x, y);
        painter.rect_filled(
            egui::Rect::from_min_max(at(0., 2.), at(30., 23.)),
            5.,
            ACCENT,
        );
        painter.add(egui::Shape::convex_polygon(
            vec![at(6., 22.), at(6., 29.), at(15., 22.)],
            ACCENT,
            Stroke::NONE,
        ));
        for points in [
            vec![at(9., 8.), at(5., 12.), at(9., 16.)],
            vec![at(13., 16.), at(16., 8.)],
            vec![at(19., 12.), at(22., 15.), at(26., 9.)],
        ] {
            painter.add(egui::Shape::line(points, Stroke::new(2., SIDEBAR)));
        }
        appearance::title(ui, "Zed Review", 19.);
    });
}

fn navigation(ui: &mut Ui, title: &str, active: bool) -> bool {
    let text = RichText::new(title)
        .font(semibold(14.))
        .color(if active { ACCENT } else { INK });
    let button = Button::new(text)
        .frame_when_inactive(active)
        .fill(if active { ACTIVE_BG } else { SIDEBAR })
        .stroke(Stroke::NONE)
        .min_size(vec2(ui.available_width(), 36.))
        .right_text("");
    ui.add(button).clicked()
}

fn review_address(input: &str) -> &str {
    let address = input
        .split(['?', '#'])
        .next()
        .unwrap_or(input)
        .trim_end_matches('/');
    if let Some((review, tab)) = address.rsplit_once('/') {
        match (source::provider(review), tab) {
            (Some(Provider::GitLab), "diffs" | "commits" | "pipelines")
            | (Some(Provider::GitHub), "files" | "commits" | "checks") => return review,
            _ => {}
        }
    }
    input
}

impl Library {
    fn launch(&mut self, ui: &Ui, action: impl FnOnce() -> Result<()> + Send + 'static) {
        self.error.clear();
        self.opening = Some(Task::spawn(ui.ctx(), action));
    }

    fn browse(&mut self, ctx: &egui::Context, provider: Provider, scope: Option<String>) {
        self.page = Page::Remote(provider);
        self.browser = Some(Browser::new(ctx, provider, scope));
        self.error.clear();
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        brand(ui);
        ui.add_space(19.);
        for (page, label) in [
            (Page::Recent, "Revues récentes"),
            (Page::Remote(Provider::GitLab), "GitLab"),
            (Page::Remote(Provider::GitHub), "GitHub"),
            (Page::Local, "Dépôt local"),
        ] {
            if navigation(ui, label, self.page == page) && self.page != page {
                self.page = page;
                self.error.clear();
                if let Page::Remote(provider) = page {
                    if self.browser.as_ref().is_none_or(|b| b.provider != provider) {
                        let scope = self
                            .entries
                            .iter()
                            .find(|e| source::provider(&e.source) == Some(provider))
                            .and_then(|e| catalog::scope(&e.source).ok());
                        self.browse(ui.ctx(), provider, scope);
                    }
                } else if page == Page::Recent {
                    match launcher::list() {
                        Ok(entries) => self.entries = entries,
                        Err(error) => self.error = format!("{error:#}"),
                    }
                }
            }
        }
        ui.add_space(6.);
        ui.separator();
        if let Page::Remote(_) = self.page
            && let Some(browser) = self.browser.as_mut()
        {
            browser.sidebar(ui);
            return;
        }

        let mut projects = Vec::new();
        for entry in &self.entries {
            if let Ok(scope) = catalog::scope(&entry.source)
                && let Some(provider) = source::provider(&entry.source)
                && !projects.contains(&(provider, scope.clone()))
            {
                projects.push((provider, scope));
            }
        }
        if !projects.is_empty() {
            ui.label(
                RichText::new("Dépôts récents")
                    .color(MUTED)
                    .font(semibold(12.)),
            );
            ScrollArea::vertical()
                .max_height((ui.available_height() - 66.).max(60.))
                .show(ui, |ui| {
                    for (provider, scope) in projects {
                        let name = scope.rsplit('/').next().unwrap_or(&scope);
                        let label = format!("{} · {name}", provider.name());
                        if ui
                            .add(
                                Button::new(label)
                                    .truncate()
                                    .frame_when_inactive(false)
                                    .min_size(vec2(ui.available_width(), 30.))
                                    .right_text(""),
                            )
                            .on_hover_text(&scope)
                            .clicked()
                        {
                            self.browse(ui.ctx(), provider, Some(scope));
                        }
                    }
                });
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if ui.button("Essayer la démo").clicked() {
                self.launch(ui, || launcher::open(&launcher::demo()?));
            }
        });
    }

    fn address(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let response = ui.add(
                TextEdit::singleline(&mut self.input)
                    .hint_text("URL d’une MR, d’une PR, d’un dépôt ou d’un serveur GitLab")
                    .margin(9.)
                    .desired_width(ui.available_width() - 144.),
            );
            if !self.focused {
                response.request_focus();
                self.focused = true;
            }
            let ready = !self.input.trim().is_empty();
            if appearance::primary(ui, "Ouvrir", ready)
                || (ready
                    && response.lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter)))
            {
                let input = review_address(self.input.trim()).to_owned();
                if input.contains("://") && source::provider(&input).is_none() {
                    match catalog::scope(&input) {
                        Ok(scope) => {
                            let provider = if scope == "https://github.com"
                                || scope.starts_with("https://github.com/")
                            {
                                Provider::GitHub
                            } else {
                                Provider::GitLab
                            };
                            self.browse(ui.ctx(), provider, Some(scope));
                            self.input.clear();
                        }
                        Err(error) => self.error = format!("{error:#}"),
                    }
                } else {
                    self.open_url(ui, input);
                }
            }
        });
    }

    fn open_url(&mut self, ui: &Ui, input: String) {
        self.launch(ui, move || {
            launcher::open(&source::prepare(&input, None, None)?)
        });
    }

    fn local(&mut self, ui: &mut Ui) {
        appearance::title(ui, "Dépôt local", 21.);
        ui.label(
            RichText::new(
                "Compare deux révisions et conserve tes commentaires sur cet ordinateur.",
            )
            .color(MUTED),
        );
        ui.add_space(12.);
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.path)
                    .hint_text("Chemin du dépôt Git")
                    .margin(8.)
                    .desired_width(ui.available_width() - 140.),
            );
            if ui.button("Parcourir…").clicked()
                && let Some(path) = rfd::FileDialog::new().pick_folder()
            {
                self.path = path.display().to_string();
            }
        });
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
        ui.add_space(6.);
        if appearance::primary(ui, "Ouvrir la revue", !self.path.trim().is_empty()) {
            let optional = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
            let path = self.path.trim().to_owned();
            let base = optional(&self.base);
            let head = optional(&self.head);
            self.launch(ui, move || {
                launcher::open(&source::prepare(&path, base.as_deref(), head.as_deref())?)
            });
        }
    }

    fn recent(&mut self, ui: &mut Ui) {
        appearance::title(ui, "Revues récentes", 21.);
        if self.entries.is_empty() {
            ui.add_space(12.);
            ui.colored_label(
                MUTED,
                "Choisis GitLab ou GitHub à gauche pour parcourir tes dépôts.",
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
                                    let label = if let Some(provider) =
                                        source::provider(&entry.source)
                                        && let Ok(remote) = source::Remote::parse(&entry.source)
                                    {
                                        format!(
                                            "{}  ·  {}",
                                            provider.label(&entry.source),
                                            remote.project
                                        )
                                    } else {
                                        entry
                                            .source
                                            .rsplit(['/', '\\'])
                                            .next()
                                            .unwrap_or(&entry.source)
                                            .to_owned()
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(label).font(semibold(14.)).color(INK),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&entry.source);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{}    ·    {} commentaire{}{}",
                                                &entry.head[..8],
                                                entry.count,
                                                if entry.count <= 1 { "" } else { "s" },
                                                if entry.archived {
                                                    "    ·    Notes locales"
                                                } else {
                                                    ""
                                                },
                                            ))
                                            .color(MUTED)
                                            .size(12.),
                                        )
                                        .truncate(),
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
    // The editor can cover the entire picker before the launch command returns.
    // eframe still calls logic when the window is occluded.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(result) = self.opening.as_ref().and_then(Task::poll) {
            match result {
                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(error) => {
                    self.error = format!("{error:#}");
                    self.opening = None;
                }
            }
        }
        if let Page::Remote(_) = self.page
            && let Some(browser) = self.browser.as_mut()
        {
            browser.update(ctx);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        if self.opening.is_some() {
            ui.disable();
        }
        egui::Panel::left("sources")
            .exact_size(223.)
            .resizable(false)
            .frame(Frame::new().fill(SIDEBAR).inner_margin(16))
            .show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default()
            .frame(Frame::new().fill(CANVAS).inner_margin(21))
            .show(ui, |ui| {
                self.address(ui);
                ui.add_space(5.);
                ui.separator();
                ui.add_space(4.);
                if self.opening.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Préparation de la revue…");
                    });
                }
                if !self.error.is_empty() {
                    ui.colored_label(WARN, &self.error);
                }
                match self.page {
                    Page::Recent => self.recent(ui),
                    Page::Local => self.local(ui),
                    Page::Remote(_) => {
                        if let Some(browser) = self.browser.as_mut()
                            && let Some(url) = browser.show(ui, self.current.as_deref())
                        {
                            self.open_url(ui, url);
                        }
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::review_address;

    #[test]
    fn direct_links_accept_diff_tabs_and_keep_local_paths() {
        assert_eq!(
            review_address(
                "https://gitlab.example/team/space/repo/-/merge_requests/7/diffs?view=inline#note_321"
            ),
            "https://gitlab.example/team/space/repo/-/merge_requests/7"
        );
        assert_eq!(
            review_address("https://github.com/team/app/pull/42/files#diff-a"),
            "https://github.com/team/app/pull/42"
        );
        for unmodified in [
            "/tmp/app/commits",
            "https://github.com/team/files",
            "https://gitlab.example/team/diffs",
        ] {
            assert_eq!(review_address(unmodified), unmodified);
        }
    }
}
