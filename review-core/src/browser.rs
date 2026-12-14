use crate::{
    appearance::{self, ACCENT, ACTIVE_BG, AMBER, DIVIDER, INK, MUTED, SURFACE, WARN, semibold},
    catalog::{self, Item, State},
    engine,
    library::Task,
    source::Provider,
};
use eframe::egui::{
    self, Align, Align2, Button, Color32, ComboBox, FontId, Layout, RichText, ScrollArea, Stroke,
    TextEdit, Ui, vec2,
};
use std::collections::BTreeSet;
use std::process::Stdio;

struct Projects {
    origin: String,
    urls: Vec<String>,
    more: bool,
}

pub(super) struct Browser {
    pub provider: Provider,
    origin: String,
    projects: Vec<String>,
    project_page: u32,
    project_job: Option<Task<Projects>>,
    project_error: String,
    project_filter: String,
    scope: String,
    state: State,
    items: Vec<Item>,
    page: u32,
    loading: Option<Task<Vec<Item>>>,
    error: String,
    filters: Filters,
    search: String,
    oldest_first: bool,
}

#[derive(Debug, Default, Hash)]
struct Filters {
    query: String,
    author: String,
    reviewer: String,
    label: String,
    target: String,
}

fn gitlab_origin() -> String {
    // Use the CLI's non-secret host setting, independently of any repository config.
    engine::api_command("glab")
        .args(["config", "get", "host"])
        .env("GLAB_SEND_TELEMETRY", "false")
        .env("GLAB_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|host| {
            host.trim()
                .trim_start_matches("https://")
                .trim_end_matches('/')
                .to_owned()
        })
        .filter(|host| !host.contains(['/', '?', '#']) && host != "github.com")
        .and_then(|host| catalog::scope(&format!("https://{host}")).ok())
        .unwrap_or_else(|| "https://gitlab.com".into())
}

fn origin_of(address: &str) -> &str {
    address
        .strip_prefix("https://")
        .and_then(|rest| rest.find('/'))
        .map_or(address, |index| &address[.."https://".len() + index])
}

fn number_url(scope: &str, provider: Provider, value: &str) -> Option<String> {
    let (marker, separator) = match provider {
        Provider::GitLab => ('!', "/-/merge_requests/"),
        Provider::GitHub => ('#', "/pull/"),
    };
    let value = value.trim();
    let number = value.strip_prefix(marker).unwrap_or(value);
    if scope == origin_of(scope)
        || number.starts_with('0')
        || !number.bytes().all(|c| c.is_ascii_digit())
        || number.parse::<u64>().ok()? == 0
    {
        return None;
    }
    Some(format!("{scope}{separator}{number}"))
}

impl Browser {
    pub fn new(ctx: &egui::Context, provider: Provider, scope: Option<String>) -> Self {
        let origin = scope
            .as_deref()
            .map(origin_of)
            .unwrap_or(match provider {
                Provider::GitLab => "",
                Provider::GitHub => "https://github.com",
            })
            .to_owned();
        let mut browser = Self {
            provider,
            origin,
            projects: Vec::new(),
            project_page: 1,
            project_job: None,
            project_error: String::new(),
            project_filter: String::new(),
            scope: String::new(),
            state: State::Open,
            items: Vec::new(),
            page: 1,
            loading: None,
            error: String::new(),
            filters: Filters::default(),
            search: String::new(),
            oldest_first: false,
        };
        browser.fetch_projects(ctx);
        if let Some(scope) = scope
            && (provider == Provider::GitLab || scope != browser.origin)
        {
            if scope != browser.origin {
                browser.projects.push(scope.clone());
            }
            browser.select(ctx, scope);
        }
        browser
    }

    fn fetch_projects(&mut self, ctx: &egui::Context) {
        self.project_error.clear();
        let origin = self.origin.clone();
        let page = self.project_page;
        self.project_job = Some(Task::spawn(ctx, move || {
            let origin = if origin.is_empty() {
                gitlab_origin()
            } else {
                origin
            };
            let (urls, more) = catalog::projects(&origin, page)?;
            Ok(Projects { origin, urls, more })
        }));
    }

    fn select(&mut self, ctx: &egui::Context, scope: String) {
        self.scope = scope;
        self.filters = Filters::default();
        self.search.clear();
        self.fetch(ctx, true);
    }

    fn fetch(&mut self, ctx: &egui::Context, reset: bool) {
        if reset {
            self.page = 1;
            self.items.clear();
        }
        self.error.clear();
        let scope = self.scope.clone();
        let state = self.state;
        let page = self.page;
        let query = self.search.clone();
        // Replacing the receiver prevents a late response from populating a different repository.
        self.loading = Some(Task::spawn(ctx, move || {
            catalog::list(&scope, state, page, &query)
        }));
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.project_job.as_ref().and_then(Task::poll) {
            self.project_job = None;
            match result {
                Ok(projects) => {
                    self.origin = projects.origin;
                    self.project_page = if projects.more {
                        self.project_page + 1
                    } else {
                        0
                    };
                    for project in projects.urls {
                        if !self.projects.contains(&project) {
                            self.projects.push(project);
                        }
                    }
                    if self.scope.is_empty()
                        && let Some(project) = self.projects.first()
                    {
                        self.select(ctx, project.clone());
                    }
                }
                Err(error) => self.project_error = format!("{error:#}"),
            }
        }
        if let Some(result) = self.loading.as_ref().and_then(Task::poll) {
            self.loading = None;
            match result {
                Ok(items) => {
                    self.page = if items.len() == catalog::PAGE_SIZE {
                        self.page + 1
                    } else {
                        0
                    };
                    let mut known = self
                        .items
                        .iter()
                        .map(|item| item.url.clone())
                        .collect::<BTreeSet<_>>();
                    self.items.extend(
                        items
                            .into_iter()
                            .filter(|item| known.insert(item.url.clone())),
                    );
                }
                Err(error) => self.error = format!("{error:#}"),
            }
        }
    }

    pub fn sidebar(&mut self, ui: &mut Ui) {
        let mut chosen = None;
        ui.add(
            egui::Label::new(
                RichText::new(self.origin.trim_start_matches("https://"))
                    .font(semibold(13.))
                    .color(MUTED),
            )
            .truncate(),
        )
        .on_hover_text("Pour changer de serveur, colle son adresse HTTPS dans le champ du haut.");
        ui.add(
            TextEdit::singleline(&mut self.project_filter)
                .hint_text("Filtrer les dépôts")
                .margin(7.)
                .desired_width(f32::INFINITY),
        );
        let query = self.project_filter.trim().to_lowercase();
        ScrollArea::vertical()
            .id_salt(("projects", &self.origin, &self.project_filter))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.;
                if self.provider == Provider::GitLab
                    && !self.origin.is_empty()
                    && project_button(
                        ui,
                        "Tous les projets",
                        &self.origin,
                        self.scope == self.origin,
                    )
                {
                    chosen = Some(self.origin.clone());
                }
                for project in &self.projects {
                    let name = project
                        .strip_prefix(&self.origin)
                        .unwrap_or(project)
                        .trim_start_matches('/');
                    if name.to_lowercase().contains(&query)
                        && project_button(ui, name, project, project == &self.scope)
                    {
                        chosen = Some(project.clone());
                    }
                }
                if self.project_job.is_some() {
                    ui.spinner();
                } else if !self.project_error.is_empty() {
                    ui.colored_label(WARN, &self.project_error);
                    if ui.button("Réessayer").clicked() {
                        self.fetch_projects(ui.ctx());
                    }
                } else if self.project_page > 0 && ui.button("Plus de dépôts").clicked() {
                    self.fetch_projects(ui.ctx());
                }
            });
        if let Some(scope) = chosen {
            self.select(ui.ctx(), scope);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, current: Option<&str>) -> Option<String> {
        let gitlab = self.provider == Provider::GitLab;
        let heading = if gitlab {
            "Merge requests"
        } else {
            "Pull requests"
        };
        let global = self.origin == self.scope;
        ui.horizontal(|ui| {
            appearance::title(ui, heading, 22.);
            if !self.scope.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(self.loading.is_none(), Button::new("Actualiser"))
                        .clicked()
                    {
                        self.fetch(ui.ctx(), true);
                    }
                    let order = if self.oldest_first {
                        "Anciennes d’abord"
                    } else {
                        "Activité récente"
                    };
                    if ui
                        .button(order)
                        .on_hover_text("Inverser le tri des résultats chargés")
                        .clicked()
                    {
                        self.oldest_first = !self.oldest_first;
                    }
                });
            }
        });
        if self.scope.is_empty() {
            if self.project_job.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Chargement de tes dépôts…");
                });
            } else {
                ui.label("Choisis un dépôt à gauche ou colle son URL dans le champ du haut.");
                let login = if gitlab {
                    "glab auth login"
                } else {
                    "gh auth login"
                };
                ui.colored_label(
                    MUTED,
                    format!("Si nécessaire, connecte ton compte avec « {login} »."),
                );
            }
            return None;
        }
        let project = self
            .scope
            .strip_prefix(&self.origin)
            .unwrap_or_default()
            .trim_start_matches('/');
        let subtitle = if global { "Tous les projets" } else { project };
        ui.add(egui::Label::new(RichText::new(subtitle).color(ACCENT).size(14.)).truncate())
            .on_hover_text(&self.scope);
        ui.add_space(2.);
        let mut open = self.search_bar(ui);
        self.filters.controls(ui, &self.items);
        if self.filters.query.is_empty() && !self.search.is_empty() {
            self.search.clear();
            self.fetch(ui.ctx(), true);
        }
        let mut visible = self
            .items
            .iter()
            .filter(|item| {
                (self.state == State::All || item.state == self.state)
                    && self.filters.matches(item, !self.search.is_empty())
            })
            .collect::<Vec<_>>();
        if self.oldest_first {
            visible.reverse();
        }
        let mut next = false;
        ui.horizontal_wrapped(|ui| {
            let count = visible.len();
            let loaded = self.items.len();
            let label = if count == loaded {
                format!(
                    "{count} {} chargée{}",
                    self.provider.noun(),
                    if count > 1 { "s" } else { "" }
                )
            } else {
                format!("{count} sur {loaded} {}", self.provider.noun())
            };
            ui.label(RichText::new(label).size(12.).color(MUTED));
            if self.loading.is_some() {
                ui.spinner();
            } else if self.page > 0 && self.error.is_empty() {
                next = ui.link("Charger la suite").clicked();
            }
            if self.state != State::Open {
                ui.label(
                    RichText::new("·  Notes locales pour les revues fermées ou fusionnées")
                        .size(12.)
                        .color(MUTED),
                );
            }
        });
        if !self.error.is_empty() {
            ui.colored_label(WARN, &self.error);
        }
        ScrollArea::vertical()
            .id_salt((
                "reviews",
                &self.scope,
                &self.filters,
                state_name(self.state),
            ))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.;
                if visible.is_empty() && self.loading.is_none() && self.error.is_empty() {
                    ui.add_space(24.);
                    ui.colored_label(MUTED, "Aucun résultat dans les revues chargées.");
                }
                for item in visible {
                    if item_row(ui, item, self.provider, global, current == Some(&item.url)) {
                        open = Some(item.url.clone());
                    }
                }
                ui.add_space(10.);
                if self.loading.is_none()
                    && self.page > 0
                    && (!self.error.is_empty() || !self.items.is_empty())
                {
                    let label = if self.error.is_empty() {
                        "Charger la suite"
                    } else {
                        "Réessayer"
                    };
                    next |= ui.button(label).clicked();
                }
            });
        if next {
            self.fetch(ui.ctx(), false);
        }
        open
    }

    fn search_bar(&mut self, ui: &mut Ui) -> Option<String> {
        let gitlab = self.provider == Provider::GitLab;
        let mut open = None;
        let previous = self.state;
        ui.horizontal(|ui| {
            ComboBox::from_id_salt("state")
                .width(134.)
                .selected_text(state_name(self.state))
                .show_ui(ui, |ui| {
                    for state in [State::Open, State::Merged, State::Closed, State::All] {
                        ui.selectable_value(&mut self.state, state, state_name(state));
                    }
                });
            let reserve = if gitlab { 107. } else { 7. };
            let response = ui.add(
                TextEdit::singleline(&mut self.filters.query)
                    .hint_text("Titre, numéro, branche, personne…")
                    .desired_width(ui.available_width() - reserve)
                    .margin(7.),
            );
            if response.changed() && !self.search.is_empty() {
                self.search.clear();
                self.fetch(ui.ctx(), true);
            }
            let enter =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let direct = number_url(&self.scope, self.provider, &self.filters.query);
            let label = if direct.is_some() {
                "Ouvrir"
            } else {
                "Rechercher"
            };
            let search = gitlab
                && ui
                    .add_enabled(!self.filters.query.trim().is_empty(), Button::new(label))
                    .on_hover_text("Chercher sur GitLab ou ouvrir une MR par son numéro.")
                    .clicked();
            if enter || search {
                if direct.is_some() {
                    open = direct;
                } else if gitlab {
                    self.search = self.filters.query.trim().to_owned();
                    self.fetch(ui.ctx(), true);
                }
            }
        });
        if previous != self.state {
            self.filters = Filters {
                query: self.filters.query.clone(),
                ..Default::default()
            };
            self.fetch(ui.ctx(), true);
        }
        open
    }
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Open => "Ouvertes",
        State::Merged => "Fusionnées",
        State::Closed => "Fermées",
        State::All => "Tous les états",
    }
}

fn project_button(ui: &mut Ui, name: &str, url: &str, active: bool) -> bool {
    let text = RichText::new(name)
        .color(if active { ACCENT } else { INK })
        .size(13.);
    let button = Button::new(text)
        .right_text("")
        .min_size(vec2(ui.available_width(), 32.))
        .truncate()
        .frame_when_inactive(active)
        .stroke(Stroke::NONE);
    let button = if active {
        button.fill(ACTIVE_BG)
    } else {
        button
    };
    ui.add(button).on_hover_text(url).clicked()
}

impl Filters {
    fn controls(&mut self, ui: &mut Ui, items: &[Item]) {
        ui.horizontal(|ui| {
            let width = ((ui.available_width() - 75.) / 4.).max(95.);
            let mut select = |name: &str, current: &mut String, options: BTreeSet<&str>| {
                let active = !current.is_empty();
                let label = if active { current.as_str() } else { name };
                ComboBox::from_id_salt(name)
                    .selected_text(RichText::new(label).color(if active { ACCENT } else { INK }))
                    .width(width)
                    .truncate()
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(!active, name).clicked() {
                            current.clear();
                        }
                        for value in options {
                            if !value.is_empty()
                                && ui.selectable_label(current == value, value).clicked()
                            {
                                *current = value.to_owned();
                            }
                        }
                    });
            };
            select(
                "Auteur",
                &mut self.author,
                items.iter().map(|item| item.author.as_str()).collect(),
            );
            select(
                "Relecteur",
                &mut self.reviewer,
                items
                    .iter()
                    .flat_map(|item| &item.reviewers)
                    .map(String::as_str)
                    .collect(),
            );
            select(
                "Label",
                &mut self.label,
                items
                    .iter()
                    .flat_map(|item| &item.labels)
                    .map(String::as_str)
                    .collect(),
            );
            select(
                "Branche cible",
                &mut self.target,
                items.iter().map(|item| item.target.as_str()).collect(),
            );
            if ui
                .button("×")
                .on_hover_text("Effacer les filtres")
                .clicked()
            {
                *self = Self::default();
            }
        });
    }

    fn matches(&self, item: &Item, server_search: bool) -> bool {
        if (!self.author.is_empty() && item.author != self.author)
            || (!self.reviewer.is_empty() && !item.reviewers.contains(&self.reviewer))
            || (!self.label.is_empty() && !item.labels.contains(&self.label))
            || (!self.target.is_empty() && item.target != self.target)
        {
            return false;
        }
        let query = self.query.trim();
        if query.is_empty() || server_search {
            return true;
        }
        if let Some(number) = query.strip_prefix(['!', '#']) {
            return number.parse::<u64>().ok() == Some(item.number);
        }
        let query = query.to_lowercase();
        item.number.to_string().contains(&query)
            || [
                &item.title,
                &item.project,
                &item.author,
                &item.source,
                &item.target,
            ]
            .into_iter()
            .chain(&item.reviewers)
            .chain(&item.labels)
            .any(|value| value.to_lowercase().contains(&query))
    }
}

fn item_row(ui: &mut Ui, item: &Item, provider: Provider, global: bool, current: bool) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 73.), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let painter = ui.painter();
    let hover = response.hovered() || response.has_focus();
    if current {
        painter.rect_filled(rect, 7., ACTIVE_BG);
    } else if hover {
        painter.rect_filled(rect, 7., SURFACE);
    }
    painter.hline(rect.x_range(), rect.bottom(), Stroke::new(1., DIVIDER));
    let (status, color) = match item.state {
        State::Merged => ("Fusionnée", Color32::from_rgb(193, 162, 255)),
        State::Closed => ("Fermée", WARN),
        _ if item.draft => ("Brouillon", AMBER),
        _ => ("Ouverte", ACCENT),
    };
    let text = |x: f32, y: f32, width: f32, text: String, font: FontId, color: Color32| {
        let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.));
        let galley = painter.layout_job(job);
        let size = galley.size();
        painter.galley(rect.min + vec2(x, y - size.y / 2.), galley, color);
        size.x
    };
    let marker = if provider == Provider::GitLab {
        '!'
    } else {
        '#'
    };
    let number = format!("{marker}{}", item.number);
    let at = |x: f32, y: f32| rect.min + vec2(x, y);
    let line = Stroke::new(1.6, color);
    for point in [at(12., 18.), at(12., 30.), at(23., 30.)] {
        painter.circle_stroke(point, 2.4, line);
    }
    painter.line_segment([at(12., 21.), at(12., 27.)], line);
    painter.add(egui::Shape::line(
        vec![at(23., 27.), at(23., 19.), at(18., 19.)],
        line,
    ));
    painter.add(egui::Shape::line(
        vec![at(20., 16.), at(17., 19.), at(20., 22.)],
        line,
    ));
    let title_start = 39. + text(37., 23., 98., number.clone(), semibold(13.), color) + 7.;
    let right = rect.width() - 13.;
    let badge = current || item.state != State::Open || item.draft;
    let title_end = if badge { right - 100. } else { right - 28. };
    text(
        title_start,
        23.,
        title_end - title_start,
        item.title
            .strip_prefix("Draft: ")
            .filter(|_| item.draft)
            .unwrap_or(&item.title)
            .to_owned(),
        semibold(15.),
        INK,
    );
    if badge {
        painter.text(
            at(right, 23.),
            Align2::RIGHT_CENTER,
            if current { "Dans l’éditeur" } else { status },
            semibold(12.),
            color,
        );
    } else if hover {
        painter.text(
            at(right, 23.),
            Align2::RIGHT_CENTER,
            "→",
            semibold(16.),
            ACCENT,
        );
    }
    let date = item.updated.get(..10).unwrap_or_default();
    let info = match (date.get(8..), date.get(5..7), date.get(..4)) {
        (Some(day), Some(month), Some(year)) => format!("{day}/{month}/{year}"),
        _ => String::new(),
    };
    let info_rect = painter.text(
        at(right, 49.),
        Align2::RIGHT_CENTER,
        info,
        FontId::proportional(12.),
        MUTED,
    );
    let left = 37.;
    let mut end = info_rect.left() - rect.min.x - 12.;
    if let Some(count) = item.comments.filter(|&n| n > 0) {
        let count_rect = painter.text(
            at(end, 49.),
            Align2::RIGHT_CENTER,
            count.to_string(),
            FontId::proportional(12.),
            MUTED,
        );
        let x = count_rect.left() - rect.min.x - 5.;
        painter.add(egui::Shape::line(
            vec![
                at(x, 44.),
                at(x, 53.),
                at(x - 7., 53.),
                at(x - 10., 56.),
                at(x - 10., 53.),
                at(x - 12., 53.),
                at(x - 12., 44.),
                at(x, 44.),
            ],
            Stroke::new(1.2, MUTED),
        ));
        end = x - 25.;
    }
    let repo = if global {
        format!("{}   ·   ", item.project)
    } else {
        String::new()
    };
    let author = format!("{repo}@{}", item.author);
    let label = item.labels.first();
    let author_width = text(
        left,
        49.,
        (end - left) * 0.43,
        author,
        FontId::proportional(12.5),
        MUTED,
    );
    let mut branch_end = end;
    if let Some(label) = label
        && end - left > 395.
    {
        let (bg, fg) = if label.len().is_multiple_of(2) {
            (
                Color32::from_rgb(47, 54, 78),
                Color32::from_rgb(181, 196, 255),
            )
        } else {
            (ACTIVE_BG, ACCENT)
        };
        let caption = if item.labels.len() == 1 {
            label.clone()
        } else {
            format!("{label} +{}", item.labels.len() - 1)
        };
        let mut job = egui::text::LayoutJob::simple_singleline(caption, semibold(11.), fg);
        job.wrap = egui::text::TextWrapping::truncate_at_width(106.);
        let galley = painter.layout_job(job);
        branch_end = end - galley.size().x - 25.;
        painter.rect_filled(
            egui::Rect::from_min_max(at(branch_end + 9., 39.), at(end, 59.)),
            5.,
            bg,
        );
        painter.galley(at(branch_end + 17., 49. - galley.size().y / 2.), galley, fg);
    }
    let start = left + author_width + 16.;
    let target_size = painter
        .layout_no_wrap(item.target.clone(), FontId::proportional(12.5), MUTED)
        .size()
        .x
        .min((branch_end - start).max(0.) * 0.4);
    let source_width = text(
        start,
        49.,
        branch_end - start - target_size - 22.,
        item.source.clone(),
        FontId::proportional(12.5),
        MUTED,
    );
    text(
        start + source_width + 3.,
        49.,
        target_size + 19.,
        format!(" → {}", item.target),
        FontId::proportional(12.5),
        MUTED,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_ui(|ui| {
            ui.strong(&item.title);
            ui.label(format!("{} {number} · {status}", item.project));
            ui.label(format!("{} → {}", item.source, item.target));
            if !item.reviewers.is_empty() {
                ui.label(format!("Relecture · {}", item.reviewers.join(", ")));
            }
            if !item.labels.is_empty() {
                ui.label(item.labels.join("  ·  "));
            }
            ui.colored_label(MUTED, &item.url);
        })
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Remote;

    #[test]
    fn numbers_are_relative_to_a_single_repository() -> anyhow::Result<()> {
        for (provider, scope, query) in [
            (
                Provider::GitLab,
                "https://gitlab.example:8443/group/sub/repo",
                "!123",
            ),
            (Provider::GitHub, "https://github.com/group/repo", "#123"),
        ] {
            let url = number_url(scope, provider, query)
                .ok_or_else(|| anyhow::anyhow!("Missing number"))?;
            let parsed = Remote::parse(&url)?;
            assert_eq!(parsed.number, 123);
            assert_eq!(catalog::scope(&url)?, scope);
            assert_eq!(number_url(scope, provider, " 123 "), Some(url));
            assert!(number_url(origin_of(scope), provider, query).is_none());
            for invalid in [
                "",
                "0",
                "0123",
                "123/changes",
                "123?user",
                "+123",
                "99999999999999999999999",
            ] {
                assert!(number_url(scope, provider, invalid).is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn filters_combine_with_text_and_remote_search() {
        let item = Item {
            url: "https://gitlab.example/team/app/-/merge_requests/124".into(),
            project: "team/app".into(),
            number: 124,
            title: "Éviter le double envoi".into(),
            author: "lea".into(),
            source: "fix/mail".into(),
            target: "main".into(),
            labels: vec!["Correctif".into()],
            reviewers: vec!["yanis".into(), "zoe".into()],
            updated: String::new(),
            state: State::Open,
            draft: false,
            comments: Some(2),
        };
        let mut filters = Filters {
            query: String::new(),
            author: item.author.clone(),
            reviewer: "zoe".into(),
            label: "Correctif".into(),
            target: "main".into(),
        };
        for query in [
            "!124",
            "éVITER",
            "MAIL",
            "lea",
            "yanis",
            "correctif",
            "TEAM/app",
        ] {
            filters.query = query.into();
            assert!(filters.matches(&item, false));
        }
        filters.query = "!12".into();
        assert!(!filters.matches(&item, false));
        filters.query = "word in description".into();
        assert!(filters.matches(&item, true));
        filters.reviewer = "lea".into();
        assert!(!filters.matches(&item, true));
        filters = Filters::default();
        assert!(filters.matches(&item, false));
    }
}
