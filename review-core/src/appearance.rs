use eframe::egui::{self, Color32, FontFamily, FontId, RichText, Stroke, Ui, vec2};

pub const CANVAS: Color32 = Color32::from_rgb(22, 26, 33);
pub const SIDEBAR: Color32 = Color32::from_rgb(16, 19, 25);
pub const SURFACE: Color32 = Color32::from_rgb(31, 37, 46);
pub const RAISED: Color32 = Color32::from_rgb(40, 47, 58);
pub const BORDER: Color32 = Color32::from_rgb(54, 63, 75);
pub const DIVIDER: Color32 = Color32::from_rgb(45, 53, 65);
pub const INK: Color32 = Color32::from_rgb(239, 243, 248);
pub const MUTED: Color32 = Color32::from_rgb(165, 177, 191);
pub const ACCENT: Color32 = Color32::from_rgb(128, 227, 186);
pub const ON_ACCENT: Color32 = Color32::from_rgb(17, 47, 37);
pub const ACTIVE_BG: Color32 = Color32::from_rgb(31, 54, 49);
pub const AMBER: Color32 = Color32::from_rgb(241, 196, 127);
pub const BLUE: Color32 = Color32::from_rgb(143, 201, 255);
pub const WARN: Color32 = Color32::from_rgb(251, 158, 144);

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Inter Semibold".into()))
}

pub fn install(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, TextStyle};
    let mut fonts = FontDefinitions::default();
    let regular = FontData::from_static(include_bytes!("../assets/Inter-Regular.otf"));
    let bold = FontData::from_static(include_bytes!("../assets/Inter-SemiBold.otf"));
    fonts.font_data.insert("Inter".into(), regular.into());
    fonts.font_data.insert("Inter Semibold".into(), bold.into());
    let body = fonts.families.entry(FontFamily::Proportional).or_default();
    body.insert(0, "Inter".into());
    let mut titles = body.clone();
    titles.insert(0, "Inter Semibold".into());
    fonts.families.insert(semibold(14.).family, titles);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = CANVAS;
    v.window_fill = SURFACE;
    v.extreme_bg_color = SIDEBAR;
    v.faint_bg_color = RAISED;
    v.code_bg_color = RAISED;
    v.hyperlink_color = ACCENT;
    v.weak_text_color = Some(MUTED);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1., INK);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1., DIVIDER);
    v.widgets.noninteractive.bg_fill = SURFACE;
    v.widgets.inactive.bg_fill = RAISED;
    v.widgets.inactive.weak_bg_fill = RAISED;
    v.widgets.inactive.bg_stroke = Stroke::new(1., BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.3, INK);
    v.widgets.hovered.bg_fill = Color32::from_rgb(54, 65, 77);
    v.widgets.hovered.weak_bg_fill = v.widgets.hovered.bg_fill;
    v.widgets.hovered.bg_stroke = Stroke::new(1., MUTED);
    v.widgets.active.bg_fill = ACTIVE_BG;
    v.widgets.active.weak_bg_fill = ACTIVE_BG;
    v.widgets.active.bg_stroke = Stroke::new(1., ACCENT);
    v.selection.bg_fill = Color32::from_rgb(43, 83, 69);
    v.selection.stroke = Stroke::new(1.5, ACCENT);
    v.text_cursor.stroke = Stroke::new(1.5, ACCENT);
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = 6.into();
        w.expansion = 0.;
    }
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(14.));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(13.));
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(12.));
        s.text_styles.insert(TextStyle::Heading, semibold(24.));
        s.spacing.item_spacing = vec2(8., 8.);
        s.spacing.button_padding = vec2(11., 7.);
        s.spacing.interact_size.y = 30.;
    });
}

pub fn primary(ui: &mut Ui, name: &str, enabled: bool) -> bool {
    colored_button(ui, name, enabled, ACCENT)
}

pub fn colored_button(ui: &mut Ui, name: &str, enabled: bool, fill: Color32) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(name).font(semibold(13.)).color(ON_ACCENT))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(7)
            .min_size(vec2(135., 36.)),
    )
    .clicked()
}

pub fn title(ui: &mut Ui, value: &str, size: f32) -> egui::Response {
    ui.label(RichText::new(value).font(semibold(size)).color(INK))
}
