//! Aurora design system for the egui front-end.
//!
//! Every page is built from the helpers in this module.  Reworking these
//! primitives therefore changes the whole application at once: cards get depth
//! and accents, buttons get light and motion, inputs get focus states, and the
//! shared shell (sidebar/header) can stay focused on layout.  All helpers take
//! a palette reference so they remain borrow-checker friendly with `&mut self`
//! callbacks in `app.rs`.

use std::collections::BTreeMap;
use std::sync::Arc;

use egui::epaint::{Direction, Shape};
use egui::{pos2, vec2, Color32, Painter, Rect, RichText, Stroke, StrokeKind, Ui, UiBuilder, Vec2};

const RADIUS_CARD: f32 = 18.0;
const RADIUS_CONTROL: f32 = 11.0;

pub fn color(hex: &str) -> Color32 {
    Color32::from_hex(hex).unwrap_or(Color32::LIGHT_GRAY)
}

pub fn with_alpha(value: Color32, alpha: u8) -> Color32 {
    let [r, g, b, _] = value.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

/// Mirror Python `theme.mix(a, b, t)`.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let [ar, ag, ab, _] = a.to_srgba_unmultiplied();
    let [br, bg, bb, _] = b.to_srgba_unmultiplied();
    let blend = |x: u8, y: u8| ((x as f32 * (1.0 - t) + y as f32 * t).round() as u8).clamp(0, 255);
    Color32::from_rgb(blend(ar, br), blend(ag, bg), blend(ab, bb))
}

pub fn lighten(value: Color32, t: f32) -> Color32 {
    mix(value, Color32::WHITE, t)
}

pub fn darken(value: Color32, t: f32) -> Color32 {
    mix(value, Color32::BLACK, t)
}

pub fn fill(palette: &BTreeMap<String, String>, key: &str, fallback: &str) -> Color32 {
    color(palette.get(key).map(String::as_str).unwrap_or(fallback))
}

pub fn accent(palette: &BTreeMap<String, String>) -> Color32 {
    fill(palette, "ACCENT", "#8B7BFF")
}

pub fn cyan(palette: &BTreeMap<String, String>) -> Color32 {
    fill(palette, "CYAN", "#5CE0F0")
}

pub fn surface(palette: &BTreeMap<String, String>) -> Color32 {
    fill(palette, "SURFACE", "#12121A")
}

pub fn surface_hi(palette: &BTreeMap<String, String>) -> Color32 {
    fill(palette, "SURFACE_HI", "#1A1A26")
}

pub fn border(palette: &BTreeMap<String, String>) -> Color32 {
    fill(palette, "BORDER", "#26263A")
}

pub fn text_color(palette: &BTreeMap<String, String>, muted: bool) -> Color32 {
    fill(palette, if muted { "MUTED" } else { "TEXT" }, "#F5F5FA")
}

pub fn faint(palette: &BTreeMap<String, String>) -> Color32 {
    fill(palette, "FAINT", "#60607A")
}

pub fn tone_color(palette: &BTreeMap<String, String>, tone: &str) -> Color32 {
    match tone {
        "success" | "ok" => fill(palette, "SUCCESS", "#34E0A8"),
        "warn" | "warning" => fill(palette, "WARN", "#FFC94D"),
        "danger" | "error" => fill(palette, "DANGER", "#FF7A95"),
        "cyan" => cyan(palette),
        "accent" => accent(palette),
        _ => faint(palette),
    }
}

/// Animation clock in seconds.  egui's own clock keeps every widget in sync.
pub fn now(ui: &Ui) -> f32 {
    ui.ctx().input(|input| input.time as f32)
}

/// Smooth 0..1 breathing value, used by status dots and ambient glows.
pub fn pulse(ui: &Ui, speed: f32) -> f32 {
    0.5 + 0.5 * (now(ui) * speed).sin()
}

const PAGE_REVEAL_ID: &str = "aurora.page_reveal";

/// Page transition progress (0..1), written by the header on every tab change.
pub fn set_page_reveal(ui: &Ui, value: f32) {
    ui.ctx().memory_mut(|mem| {
        mem.data
            .insert_temp(egui::Id::unique(PAGE_REVEAL_ID), value.clamp(0.0, 1.0));
    });
}

fn page_reveal(ui: &Ui) -> f32 {
    ui.ctx()
        .memory(|mem| mem.data.get_temp::<f32>(egui::Id::unique(PAGE_REVEAL_ID)))
        .unwrap_or(1.0)
        .clamp(0.0, 1.0)
}

/// True gradient rectangle with a rounded base underneath.  The raw gradient
/// mesh has square corners, so a rounded base supplies the silhouette.
pub fn paint_gradient(p: &Painter, rect: Rect, radius: f32, from: Color32, to: Color32) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    p.rect_filled(rect, radius, mix(from, to, 0.5));
    let inset = (radius * 0.55)
        .min(rect.height() * 0.35)
        .min(rect.width() * 0.35);
    let inner = rect.shrink(inset);
    if inner.width() > 1.0 && inner.height() > 1.0 {
        p.add(Shape::gradient_rect(inner, Direction::TopDown, [from, to]));
    }
}

/// Soft layered halo behind a widget.  Painted before the widget itself.
pub fn paint_glow(p: &Painter, rect: Rect, radius: f32, color: Color32, layers: u8, alpha: u8) {
    for layer in (1..=layers.max(1)).rev() {
        let expand = layer as f32 * 3.5;
        let falloff = 1.0 - layer as f32 / (layers.max(1) as f32 + 1.0);
        p.rect_filled(
            rect.expand(expand),
            radius + expand,
            with_alpha(color, (alpha as f32 * falloff) as u8),
        );
    }
}

/// Highlight line along the top edge of a card.
pub fn paint_top_line(p: &Painter, rect: Rect, color: Color32, height: f32, radius: f32) {
    let line = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.min.y + height.max(1.0)));
    p.rect_filled(line, radius, color);
}

fn pointer_over(ui: &Ui, rect: Rect) -> bool {
    ui.ctx()
        .pointer_hover_pos()
        .is_some_and(|pos| rect.contains(pos))
}

fn button_rect(ui: &mut Ui, width: f32, height: f32) -> Rect {
    ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover())
        .0
}

/// Paint the ambient background of a control: gradient base, border and glow.
fn paint_control(p: &Painter, rect: Rect, base: Color32, glow: Option<Color32>, hovered: bool) {
    if let Some(glow) = glow {
        paint_glow(
            p,
            rect,
            RADIUS_CONTROL,
            glow,
            3,
            if hovered { 74 } else { 26 },
        );
    }
    paint_gradient(
        p,
        rect,
        RADIUS_CONTROL,
        lighten(base, if hovered { 0.16 } else { 0.08 }),
        darken(base, if hovered { 0.02 } else { 0.10 }),
    );
    let stroke = if hovered {
        with_alpha(Color32::WHITE, 44)
    } else {
        with_alpha(Color32::WHITE, 18)
    };
    p.rect_stroke(
        rect,
        RADIUS_CONTROL,
        Stroke::new(1.0, stroke),
        StrokeKind::Middle,
    );
}

/// Flat, rounded button with gradient fill, hover light and accent halo.
pub fn button(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    label: &str,
    primary: bool,
    min_width: f32,
) -> bool {
    let accent_color = accent(palette);
    let width = min_width.max(label.chars().count() as f32 * 8.8 + 42.0);
    let rect = button_rect(ui, width, 38.0);
    let hovered = pointer_over(ui, rect);
    let base = if primary {
        accent_color
    } else {
        surface_hi(palette)
    };
    paint_control(ui.painter(), rect, base, Some(accent_color), hovered);
    let fg = if primary {
        lighten(accent_color, 0.92)
    } else {
        text_color(palette, false)
    };
    let text = RichText::new(label)
        .color(fg)
        .size(12.5)
        .strong()
        .line_height(Some(14.0));
    ui.put(
        rect,
        egui::Button::new(text)
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(RADIUS_CONTROL),
    )
    .clicked()
}

/// Same as [`button`], but mirrors Python's `SoftButton.set_enabled(False)`.
pub fn button_enabled(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    label: &str,
    primary: bool,
    min_width: f32,
    enabled: bool,
) -> bool {
    if enabled {
        return button(ui, palette, label, primary, min_width);
    }
    let width = min_width.max(label.chars().count() as f32 * 8.8 + 42.0);
    let rect = button_rect(ui, width, 38.0);
    let base = darken(surface_hi(palette), 0.35);
    paint_gradient(
        ui.painter(),
        rect,
        RADIUS_CONTROL,
        lighten(base, 0.05),
        base,
    );
    ui.put(
        rect,
        egui::Button::new(
            RichText::new(label)
                .color(darken(text_color(palette, true), 0.45))
                .size(12.5),
        )
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(RADIUS_CONTROL),
    )
    .clicked()
}

/// Button with explicit geometry/colour, used by dense Python panels.
pub fn sized_button(
    ui: &mut Ui,
    label: &str,
    bg: Color32,
    fg: Color32,
    width: f32,
    height: f32,
    font_size: f32,
    bold: bool,
) -> bool {
    sized_button_response(ui, label, bg, fg, width, height, font_size, bold).clicked()
}

/// Geometry-preserving button.  Used for compact segmented controls and the
/// sidebar, so it keeps the caller's explicit colours and adds only finish.
pub fn sized_button_response(
    ui: &mut Ui,
    label: &str,
    bg: Color32,
    fg: Color32,
    width: f32,
    height: f32,
    font_size: f32,
    bold: bool,
) -> egui::Response {
    let rect = button_rect(ui, width, height);
    let hovered = pointer_over(ui, rect);
    if bg != Color32::TRANSPARENT {
        paint_gradient(
            ui.painter(),
            rect,
            RADIUS_CONTROL.min(height * 0.45),
            lighten(bg, if hovered { 0.15 } else { 0.07 }),
            darken(bg, 0.08),
        );
        ui.painter().rect_stroke(
            rect,
            RADIUS_CONTROL.min(height * 0.45),
            Stroke::new(
                1.0,
                with_alpha(Color32::WHITE, if hovered { 40 } else { 16 }),
            ),
            StrokeKind::Middle,
        );
    } else if hovered {
        ui.painter()
            .rect_filled(rect, RADIUS_CONTROL, with_alpha(Color32::WHITE, 14));
    }
    let text = RichText::new(label).color(fg).size(font_size);
    let text = if bold { text.strong() } else { text };
    ui.put(
        rect,
        egui::Button::new(text)
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(RADIUS_CONTROL.min(height * 0.45)),
    )
}

/// Selectable tab button used by the top CTkTabview-style bar.
pub fn tab_button(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    label: &str,
    selected: bool,
) -> bool {
    let bg = if selected {
        accent(palette)
    } else {
        Color32::TRANSPARENT
    };
    let fg = if selected {
        lighten(accent(palette), 0.9)
    } else {
        text_color(palette, true)
    };
    sized_button(ui, label, bg, fg, 108.0, 36.0, 13.0, selected)
}

/// Font family installed by `app::install_fonts` for numeric and hero text.
pub fn bold_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("Manager Text Bold".into()))
}

/// Bordered single-line entry with a focus halo and animated underline.
pub fn entry(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    value: &mut String,
    hint: &str,
    width: f32,
) -> egui::Response {
    entry_styled(ui, palette, value, hint, width, 11.5, false)
}

/// Numeric entry: heavier type and brighter ink for money/experience fields.
pub fn entry_bold(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    value: &mut String,
    hint: &str,
    width: f32,
) -> egui::Response {
    entry_styled(ui, palette, value, hint, width, 15.0, true)
}

fn entry_styled(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    value: &mut String,
    hint: &str,
    width: f32,
    font_size: f32,
    bold: bool,
) -> egui::Response {
    let bg = darken(surface(palette), 0.18);
    let edge = border(palette);
    let fg = if bold {
        lighten(text_color(palette, false), 0.12)
    } else {
        text_color(palette, false)
    };
    let font = if bold {
        bold_font(font_size)
    } else {
        egui::FontId::new(font_size, egui::FontFamily::Proportional)
    };
    let inner = egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, edge))
        .corner_radius(RADIUS_CONTROL)
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(width);
            ui.set_min_height(if bold { 32.0 } else { 28.0 });
            ui.visuals_mut().widgets.inactive.fg_stroke.color = fg;
            ui.add(
                egui::TextEdit::singleline(value)
                    .hint_text(RichText::new(hint).color(faint(palette)).size(font_size))
                    .frame(egui::Frame::NONE)
                    .desired_width(width.max(40.0))
                    .font(font),
            )
        });
    let response = inner.response.union(inner.inner);
    if response.has_focus() {
        let halo = accent(palette);
        paint_glow(ui.painter(), response.rect, RADIUS_CONTROL, halo, 3, 46);
        ui.painter().rect_stroke(
            response.rect,
            RADIUS_CONTROL,
            Stroke::new(1.4, halo),
            StrokeKind::Middle,
        );
    } else if response.hovered() {
        ui.painter().rect_stroke(
            response.rect,
            RADIUS_CONTROL,
            Stroke::new(1.0, lighten(edge, 0.25)),
            StrokeKind::Middle,
        );
    }
    response
}

pub fn label(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    text: impl Into<String>,
    size: f32,
    muted: bool,
) {
    ui.label(
        RichText::new(text)
            .color(text_color(palette, muted))
            .size(size),
    );
}

pub fn heading(ui: &mut Ui, palette: &BTreeMap<String, String>, text: &str) {
    ui.label(RichText::new(text).color(faint(palette)).size(9.5).strong());
}

/// Eyebrow label with an accent dot and a hairline rule, used by every card.
pub fn section_title(ui: &mut Ui, palette: &BTreeMap<String, String>, text: &str) {
    let dot = accent(palette);
    let line = with_alpha(border(palette), 150);
    ui.horizontal(|ui| {
        let top = ui.cursor().top();
        ui.painter().rect_filled(
            Rect::from_center_size(pos2(ui.cursor().min.x + 3.0, top + 7.0), vec2(6.0, 6.0)),
            3.0,
            dot,
        );
        ui.add_space(12.0);
        ui.label(
            RichText::new(text.to_uppercase())
                .color(faint(palette))
                .size(9.5)
                .strong(),
        );
        let left = ui.cursor().min.x + 10.0;
        let right = ui.available_rect_before_wrap().max.x;
        if right > left {
            ui.painter()
                .hline(left..=right, top + 7.0, Stroke::new(1.0, line));
        }
    });
}

/// Glass card with depth, gradient wash, top accent and a labelled header.
pub fn section(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    title: &str,
    add: impl FnOnce(&mut Ui),
) {
    card(ui, palette, title, None, add);
}

/// Same as [`section`] with an explicit accent colour along the top edge.
pub fn card(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    title: &str,
    tone: Option<Color32>,
    add: impl FnOnce(&mut Ui),
) {
    let bg = surface(palette);
    let edge = border(palette);
    let top_accent = tone.unwrap_or_else(|| with_alpha(accent(palette), 150));
    let reveal = page_reveal(ui);
    let mut card_rect = Rect::NOTHING;
    let inner = egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, edge))
        .corner_radius(RADIUS_CARD)
        .inner_margin(egui::Margin::same(18))
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(110),
        })
        .show(ui, |ui| {
            card_rect = ui.max_rect().expand2(vec2(18.0, 18.0));
            let painter = ui.painter().clone();
            paint_gradient(
                &painter,
                card_rect,
                RADIUS_CARD,
                lighten(bg, 0.045),
                darken(bg, 0.06),
            );
            let hovered = ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|pos| card_rect.contains(pos));
            if hovered {
                paint_glow(&painter, card_rect, RADIUS_CARD, top_accent, 2, 18);
            }
            paint_top_line(&painter, card_rect, top_accent, 2.0, RADIUS_CARD);

            // A light wash sweeps across each card when a page opens.  It fades
            // to nothing, so the finished state stays calm and readable.
            if reveal < 0.995 {
                let sweep_x = card_rect.min.x + card_rect.width() * reveal;
                let wash = Rect::from_min_max(card_rect.min, pos2(sweep_x, card_rect.max.y));
                painter.rect_filled(
                    wash,
                    RADIUS_CARD,
                    with_alpha(lighten(top_accent, 0.3), ((1.0 - reveal) * 24.0) as u8),
                );
                let seam = Rect::from_min_max(
                    pos2(sweep_x - 1.0, card_rect.min.y),
                    pos2(sweep_x + 1.0, card_rect.max.y),
                );
                painter.rect_filled(
                    seam,
                    1.0,
                    with_alpha(lighten(top_accent, 0.55), ((1.0 - reveal) * 52.0) as u8),
                );
            }

            // Soft reflected light along the lower edge gives the glass a base.
            let bottom =
                Rect::from_min_max(pos2(card_rect.min.x, card_rect.max.y - 3.0), card_rect.max);
            paint_gradient(
                &painter,
                bottom,
                2.0,
                with_alpha(top_accent, 0),
                with_alpha(top_accent, 46),
            );

            if !title.is_empty() {
                section_title(ui, palette, title);
                ui.add_space(14.0);
            }
            add(ui);
        });
    let _ = &inner.response;
}

/// Compact metric tile: label, large value, hint and an accent progress edge.
pub fn stat_card(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    label: &str,
    value: &str,
    hint: &str,
    tone: &str,
    width: f32,
) {
    let color = tone_color(palette, tone);
    let rect = button_rect(ui, width, 104.0);
    paint_gradient(
        ui.painter(),
        rect,
        RADIUS_CARD,
        lighten(surface(palette), 0.06),
        darken(surface_hi(palette), 0.14),
    );
    ui.painter().rect_stroke(
        rect,
        RADIUS_CARD,
        Stroke::new(1.0, with_alpha(border(palette), 210)),
        StrokeKind::Middle,
    );
    // Inset the accent so it reads as a deliberate detail instead of a loud
    // full-width progress bar across the top of every tile.
    let accent = Rect::from_min_max(
        pos2(rect.min.x + 14.0, rect.min.y),
        pos2(rect.max.x - 14.0, rect.min.y + 2.0),
    );
    paint_top_line(ui.painter(), accent, with_alpha(color, 175), 2.0, 1.0);
    let hovered = pointer_over(ui, rect);
    paint_glow(
        ui.painter(),
        rect,
        RADIUS_CARD,
        color,
        2,
        if hovered { 38 } else { 12 },
    );
    let bottom = Rect::from_min_max(
        pos2(rect.min.x, rect.max.y - 3.0),
        pos2(rect.max.x, rect.max.y),
    );
    paint_gradient(
        ui.painter(),
        bottom,
        2.0,
        with_alpha(color, 0),
        with_alpha(color, if hovered { 96 } else { 58 }),
    );
    let origin = rect.min + vec2(16.0, 14.0);
    ui.painter().text(
        origin,
        egui::Align2::LEFT_TOP,
        label.to_uppercase(),
        egui::FontId::new(9.5, egui::FontFamily::Proportional),
        faint(palette),
    );
    ui.painter().text(
        origin + vec2(0.0, 20.0),
        egui::Align2::LEFT_TOP,
        value,
        bold_font(26.0),
        text_color(palette, false),
    );
    ui.painter().text(
        origin + vec2(0.0, 62.0),
        egui::Align2::LEFT_TOP,
        hint,
        egui::FontId::new(10.5, egui::FontFamily::Proportional),
        color,
    );
}

/// Small coloured pill for statuses, counters and tags.
pub fn badge(ui: &mut Ui, palette: &BTreeMap<String, String>, text: &str, tone: &str) {
    let color = tone_color(palette, tone);
    let width = text.chars().count() as f32 * 6.6 + 22.0;
    let rect = button_rect(ui, width, 22.0);
    paint_gradient(
        ui.painter(),
        rect,
        11.0,
        with_alpha(color, 52),
        with_alpha(color, 28),
    );
    ui.painter().rect_stroke(
        rect,
        11.0,
        Stroke::new(1.0, with_alpha(color, 120)),
        StrokeKind::Middle,
    );
    ui.put(
        rect,
        egui::Label::new(
            RichText::new(text)
                .color(lighten(color, 0.35))
                .size(10.0)
                .strong(),
        )
        .selectable(false)
        .sense(egui::Sense::hover()),
    );
}

/// Track with a soft moving shimmer; `value` is expected in 0..=1.
pub fn progress(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    value: f32,
    tone: &str,
    height: f32,
) {
    let rect = ui
        .allocate_exact_size(
            Vec2::new(ui.available_width().max(40.0), height),
            egui::Sense::hover(),
        )
        .0;
    let track = darken(surface_hi(palette), 0.28);
    ui.painter().rect_filled(rect, height * 0.5, track);
    let fill_width = rect.width() * value.clamp(0.0, 1.0);
    if fill_width > 1.0 {
        let color = tone_color(palette, tone);
        let filled = Rect::from_min_size(rect.min, vec2(fill_width, rect.height()));
        paint_gradient(
            ui.painter(),
            filled,
            height * 0.5,
            lighten(color, 0.18),
            color,
        );
        let shimmer = (now(ui) * 0.35).fract();
        let x = rect.min.x + shimmer * fill_width;
        ui.painter().rect_filled(
            Rect::from_min_size(pos2(x, rect.min.y), vec2(18.0, rect.height())),
            height * 0.5,
            with_alpha(Color32::WHITE, 26),
        );
    }
}

/// Minimal line chart with a translucent area fill.
pub fn sparkline(
    ui: &mut Ui,
    _palette: &BTreeMap<String, String>,
    values: &[f32],
    color: Color32,
    height: f32,
) {
    let rect = ui
        .allocate_exact_size(
            Vec2::new(ui.available_width().max(40.0), height),
            egui::Sense::hover(),
        )
        .0;
    if values.len() < 2 {
        return;
    }
    let min = values.iter().copied().fold(f32::INFINITY, f32::min);
    let max = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let span = (max - min).max(1.0);
    let step_x = rect.width() / (values.len() - 1) as f32;
    let points: Vec<egui::Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            pos2(
                rect.min.x + i as f32 * step_x,
                rect.max.y - (v - min) / span * (height - 6.0) - 3.0,
            )
        })
        .collect();
    let mut area = points.clone();
    area.push(pos2(rect.max.x, rect.max.y));
    area.push(pos2(rect.min.x, rect.max.y));
    ui.painter().add(Shape::convex_polygon(
        area,
        with_alpha(color, 30),
        Stroke::NONE,
    ));
    ui.painter().line(points, Stroke::new(2.0, color));
}

/// Consistent empty placeholder instead of bare text on blank pages.
pub fn empty_state(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    symbol: &str,
    title: &str,
    hint: &str,
) {
    ui.add_space(26.0);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new(symbol)
                .color(with_alpha(faint(palette), 130))
                .size(34.0),
        );
        ui.add_space(8.0);
        ui.label(
            RichText::new(title)
                .color(text_color(palette, false))
                .size(15.0)
                .strong(),
        );
        ui.add_space(4.0);
        ui.label(RichText::new(hint).color(faint(palette)).size(11.0));
    });
    ui.add_space(26.0);
}

pub fn checkbox(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    value: &mut bool,
    text: &str,
) -> bool {
    let fg = text_color(palette, false);
    ui.add(egui::Checkbox::new(
        value,
        RichText::new(text).color(fg).size(12.0),
    ))
    .changed()
}

pub fn slider(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    text: &str,
) -> bool {
    ui.add(
        egui::Slider::new(value, range).text(
            RichText::new(text)
                .color(text_color(palette, false))
                .size(12.0),
        ),
    )
    .changed()
}

/// Styled combo box with a fixed list of choices.
pub fn combo(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    id: &str,
    selected: &mut String,
    choices: &[impl AsRef<str>],
    label: &str,
) -> bool {
    let mut changed = false;
    let fg = text_color(palette, false);
    let bg = darken(surface(palette), 0.12);
    let edge = border(palette);
    let mut style = (**ui.style()).clone();
    style.visuals.widgets.inactive.weak_bg_fill = bg;
    style.visuals.widgets.inactive.bg_fill = bg;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, edge);
    style.visuals.widgets.inactive.corner_radius = RADIUS_CONTROL.into();
    style.visuals.widgets.hovered.weak_bg_fill = lighten(bg, 0.12);
    style.visuals.widgets.hovered.bg_fill = lighten(bg, 0.12);
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, with_alpha(accent(palette), 140));
    style.visuals.widgets.hovered.corner_radius = RADIUS_CONTROL.into();
    style.visuals.widgets.inactive.fg_stroke.color = fg;
    style.visuals.widgets.hovered.fg_stroke.color = fg;
    ui.scope_builder(UiBuilder::new().style(Arc::new(style)), |ui| {
        egui::ComboBox::from_id_salt(id)
            .selected_text(RichText::new(selected.as_str()).color(fg).size(12.0))
            .height(260.0)
            .show_ui(ui, |ui| {
                for choice in choices {
                    let choice = choice.as_ref();
                    if ui
                        .selectable_label(
                            selected.as_str() == choice,
                            RichText::new(choice).color(fg).size(12.0),
                        )
                        .clicked()
                    {
                        *selected = choice.to_string();
                        changed = true;
                    }
                }
            });
    });
    if !label.is_empty() {
        ui.label(RichText::new(label).color(faint(palette)).size(11.5));
    }
    changed
}

/// A thin separator using the palette border colour instead of egui's default.
pub fn separator(ui: &mut Ui, palette: &BTreeMap<String, String>) {
    let border = with_alpha(border(palette), 150);
    let rect = ui.available_rect_before_wrap();
    ui.painter()
        .hline(rect.x_range(), ui.cursor().top(), Stroke::new(1.0, border));
    ui.add_space(8.0);
}

// ─── ETS|ATS Mod Manager reference skin ───────────────────────────────────────
//
// The original Electron application is always dark.  These values mirror its
// `style.css` exactly; themes remain supported by letting a non-default theme
// override the structural tokens in `reference_palette`.  The accent itself is
// tied to the selected game: gold for ETS2, red for ATS.

pub const REF_BG_APP: &str = "#0d1015";
pub const REF_BG_SIDEBAR: &str = "#121519";
pub const REF_BG_PANEL: &str = "#14171c";
pub const REF_BG_CARD: &str = "#171a20";
pub const REF_BG_SUNKEN: &str = "#121519";
pub const REF_BG_RAISED: &str = "#15181d";
pub const REF_BG_HOVER: &str = "#1c2027";
pub const REF_BG_MENU: &str = "#1a1e24";
pub const REF_BG_FOOTER: &str = "#0f1216";
pub const REF_BORDER: &str = "#23272e";
pub const REF_BORDER_STRONG: &str = "#30353e";
pub const REF_TEXT: &str = "#e9ebee";
pub const REF_TEXT_STRONG: &str = "#ffffff";
pub const REF_TEXT_SOFT: &str = "#c4c8ce";
pub const REF_MUTED: &str = "#858c97";
pub const REF_FAINT: &str = "#6d7580";
pub const REF_ICON: &str = "#aeb4bd";
pub const REF_ACCENT_INK: &str = "#17130a";
pub const REF_GREEN: &str = "#5f9f6a";
pub const REF_GREEN_BRIGHT: &str = "#4cae5c";
pub const REF_WARN: &str = "#e0a030";
pub const REF_DANGER: &str = "#c0614f";

pub fn game_accent(game: &str) -> Color32 {
    if game == "ats" {
        color("#e5483f")
    } else {
        color("#e8b23a")
    }
}

fn hex(color: Color32) -> String {
    let [r, g, b, _] = color.to_srgba_unmultiplied();
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Build the palette used by the reference-style shell.
///
/// `preserve_theme` is true for any theme other than the built-in default or a
/// custom palette.  That keeps all twenty shipped themes and custom colours
/// working while the default remains a pixel-faithful dark clone.
pub fn reference_palette(
    base: &BTreeMap<String, String>,
    game: &str,
    preserve_theme: bool,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let accent = game_accent(game);
    let pairs = [
        ("BG", REF_BG_APP),
        ("SIDE", REF_BG_SIDEBAR),
        ("SURFACE", REF_BG_PANEL),
        ("SURFACE_HI", REF_BG_RAISED),
        ("BORDER", REF_BORDER),
        ("TEXT", REF_TEXT),
        ("MUTED", REF_MUTED),
        ("FAINT", REF_MUTED),
        ("ACCENT", "#e8b23a"),
        ("ACCENT_SOFT", "#3a2d13"),
        ("SUCCESS", REF_GREEN),
        ("WARN", REF_WARN),
        ("DANGER", REF_DANGER),
        ("CYAN", "#5ce0f0"),
    ];
    for (key, value) in pairs {
        out.insert(key.to_string(), value.to_string());
    }
    out.insert("ACCENT".into(), hex(accent));
    out.insert(
        "ACCENT_SOFT".into(),
        hex(mix(accent, color(REF_BG_PANEL), 0.72)),
    );
    if preserve_theme {
        for key in [
            "BG",
            "SIDE",
            "SURFACE",
            "SURFACE_HI",
            "BORDER",
            "TEXT",
            "MUTED",
            "FAINT",
            "SUCCESS",
            "WARN",
            "DANGER",
            "CYAN",
        ] {
            if let Some(value) = base.get(key) {
                out.insert(key.to_string(), value.clone());
            }
        }
    }
    out
}

/// Unbounded face used by reference headings and large numbers.
pub fn display_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("Manager Display".into()))
}

/// Primary/outline button from `style.css`: 42px accent or 46px raised panel.
pub fn ref_button(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    label: &str,
    primary: bool,
    width: f32,
) -> bool {
    let height = if primary { 42.0 } else { 46.0 };
    let rect = ui
        .allocate_exact_size(Vec2::new(width, height), egui::Sense::click())
        .0;
    let hovered = pointer_over(ui, rect);
    let accent = accent(palette);
    let bg = if primary {
        if hovered {
            lighten(accent, 0.10)
        } else {
            accent
        }
    } else if hovered {
        color(REF_BG_HOVER)
    } else {
        color(REF_BG_RAISED)
    };
    ui.painter().rect_filled(rect, 8.0, bg);
    if !primary {
        ui.painter().rect_stroke(
            rect,
            8.0,
            Stroke::new(1.0, color(REF_BORDER_STRONG)),
            StrokeKind::Middle,
        );
    }
    let fg = if primary {
        color(REF_ACCENT_INK)
    } else {
        text_color(palette, false)
    };
    ui.put(
        rect,
        egui::Button::new(
            RichText::new(label)
                .color(fg)
                .size(if primary { 13.5 } else { 12.5 })
                .strong(),
        )
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(8.0),
    )
    .clicked()
}

/// 30px toolbar button from `style.css` (small icon actions).
pub fn ref_compact_button(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    label: &str,
    width: f32,
) -> bool {
    let rect = ui
        .allocate_exact_size(Vec2::new(width, 30.0), egui::Sense::click())
        .0;
    ref_compact_button_at(ui, palette, label, rect)
}

/// Same toolbar button painted into an already allocated rectangle.  Used by
/// dense panes where the button position is fixed by a surrounding card.
pub fn ref_compact_button_at(
    ui: &mut Ui,
    _palette: &BTreeMap<String, String>,
    label: &str,
    rect: Rect,
) -> bool {
    let hovered = pointer_over(ui, rect);
    ui.painter().rect_filled(
        rect,
        8.0,
        if hovered {
            color(REF_BG_HOVER)
        } else {
            color(REF_BG_PANEL)
        },
    );
    ui.painter().rect_stroke(
        rect,
        8.0,
        Stroke::new(1.0, color(REF_BORDER)),
        StrokeKind::Middle,
    );
    ui.put(
        rect,
        egui::Button::new(RichText::new(label).color(color(REF_TEXT_SOFT)).size(11.5))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(8.0),
    )
    .clicked()
}

/// Category chip from `style.css`: 34px pill, accent tint when selected.
pub fn ref_chip(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    label: &str,
    selected: bool,
) -> bool {
    let width = (label.chars().count() as f32 * 7.4 + 26.0).max(58.0);
    let rect = ui
        .allocate_exact_size(Vec2::new(width, 34.0), egui::Sense::click())
        .0;
    let hovered = pointer_over(ui, rect);
    let accent = accent(palette);
    let bg = if selected {
        with_alpha(accent, 34)
    } else if hovered {
        color(REF_BG_HOVER)
    } else {
        color(REF_BG_PANEL)
    };
    ui.painter().rect_filled(rect, 17.0, bg);
    if selected {
        ui.painter().rect_stroke(
            rect,
            17.0,
            Stroke::new(1.0, with_alpha(accent, 115)),
            StrokeKind::Middle,
        );
    }
    ui.put(
        rect,
        egui::Button::new(
            RichText::new(label)
                .color(if selected {
                    lighten(accent, 0.48)
                } else {
                    color(REF_TEXT_SOFT)
                })
                .size(11.5),
        )
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(17.0),
    )
    .clicked()
}

/// Segmented control thumb.  Returns the clicked index when one is selected.
pub fn ref_segment(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    labels: &[&str],
    selected: usize,
    id: &str,
) -> Option<usize> {
    let width = ui.available_width().max(160.0);
    let rect = ui
        .allocate_exact_size(Vec2::new(width, 34.0), egui::Sense::hover())
        .0;
    ui.painter().rect_filled(rect, 8.0, color(REF_BG_PANEL));
    ui.painter().rect_stroke(
        rect,
        8.0,
        Stroke::new(1.0, color(REF_BORDER)),
        StrokeKind::Middle,
    );
    let cell = width / labels.len() as f32;
    let accent = accent(palette);
    let mut clicked = None;
    for (index, label) in labels.iter().enumerate() {
        let cell_rect = Rect::from_min_size(
            pos2(rect.min.x + index as f32 * cell + 2.0, rect.min.y + 2.0),
            vec2(cell - 4.0, 30.0),
        );
        if index == selected {
            ui.painter()
                .rect_filled(cell_rect, 6.0, with_alpha(accent, 38));
        }
        ui.painter().text(
            cell_rect.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            egui::FontId::new(9.5, egui::FontFamily::Proportional),
            if index == selected {
                lighten(accent, 0.55)
            } else {
                color(REF_TEXT_SOFT)
            },
        );
        if ui
            .interact(
                cell_rect,
                ui.scope_id().with((id, index)),
                egui::Sense::click(),
            )
            .clicked()
        {
            clicked = Some(index);
        }
    }
    clicked
}

/// Compact panel used by every reference screen.
pub fn ref_card(ui: &mut Ui, palette: &BTreeMap<String, String>, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(color(REF_BG_CARD))
        .stroke(Stroke::new(1.0, color(REF_BORDER)))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::same(12))
        .shadow(egui::epaint::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(64),
        })
        .show(ui, add);
    let _ = palette;
}

/// Search field from `style.css`: 36px panel with a quiet icon and focus edge.
pub fn ref_search(
    ui: &mut Ui,
    palette: &BTreeMap<String, String>,
    value: &mut String,
    hint: &str,
    width: f32,
) -> egui::Response {
    let rect = ui
        .allocate_exact_size(Vec2::new(width, 36.0), egui::Sense::hover())
        .0;
    ui.painter().rect_filled(rect, 8.0, color(REF_BG_PANEL));
    ui.painter().rect_stroke(
        rect,
        8.0,
        Stroke::new(1.0, color(REF_BORDER)),
        StrokeKind::Middle,
    );
    let icon_rect = Rect::from_min_size(rect.min + vec2(11.0, 8.0), vec2(18.0, 18.0));
    ui.painter().text(
        icon_rect.center(),
        egui::Align2::CENTER_CENTER,
        "⌕",
        egui::FontId::new(19.0, egui::FontFamily::Proportional),
        color(REF_MUTED),
    );
    let input_rect = Rect::from_min_max(
        pos2(rect.min.x + 34.0, rect.min.y + 3.0),
        pos2(rect.max.x - 8.0, rect.max.y - 3.0),
    );
    let response = ui.put(
        input_rect,
        egui::TextEdit::singleline(value)
            .hint_text(RichText::new(hint).color(color(REF_MUTED)).size(12.5))
            .font(egui::FontId::new(12.5, egui::FontFamily::Proportional))
            .frame(egui::Frame::NONE),
    );
    let _ = palette;
    response
}

/// Fixed-size, animated toggle with a unique `id_source` for stable egui state.
pub fn draw_toggle_switch(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    checked: &mut bool,
) -> egui::Response {
    let desired_size = egui::vec2(40.0, 22.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }

    let id = ui.make_persistent_id(id_source);
    let t = ui.ctx().animate_bool_with_time(id, *checked, 0.14);

    if ui.is_rect_visible(rect) {
        let bg_color = if *checked {
            egui::Color32::from_rgb(214, 162, 84)
        } else {
            egui::Color32::from_rgb(46, 39, 31)
        };
        let border_color = egui::Color32::from_rgb(92, 76, 56);
        let knob_color = egui::Color32::from_rgb(245, 240, 232);

        let painter = ui.painter();
        painter.rect(
            rect,
            11.0,
            bg_color,
            egui::Stroke::new(1.0, border_color),
            egui::StrokeKind::Inside,
        );

        let radius = 8.0;
        let min_x = rect.left() + 3.0 + radius;
        let max_x = rect.right() - 3.0 - radius;
        let knob_x = egui::lerp(min_x..=max_x, t);
        painter.circle_filled(egui::pos2(knob_x, rect.center().y), radius, knob_color);
    }

    response
}

/// 36×20 toggle from `style.css`; the thumb slides when animations are on.
pub fn ref_switch(ui: &mut Ui, value: &mut bool) -> bool {
    let rect = ui
        .allocate_exact_size(Vec2::new(36.0, 20.0), egui::Sense::click())
        .0;
    ref_switch_at(ui, rect, value)
}

/// Toggle at a fixed rectangle, with a stable id derived from `rect`.
pub fn ref_switch_at(ui: &mut Ui, rect: Rect, value: &mut bool) -> bool {
    let bg = if *value {
        color(REF_GREEN)
    } else {
        color("#2d323a")
    };
    ui.painter().rect_filled(rect, 10.0, bg);
    let thumb_x = if *value {
        rect.max.x - 17.0
    } else {
        rect.min.x + 3.0
    };
    ui.painter()
        .circle_filled(pos2(thumb_x, rect.center().y), 7.0, Color32::from_gray(255));
    let id = ui
        .scope_id()
        .with(("ref_switch_at", rect.min.x as u32, rect.min.y as u32));
    let response = ui.interact(rect, id, egui::Sense::click());
    if response.clicked() {
        *value = !*value;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for (key, value) in [
            ("BG", "#07070B"),
            ("SURFACE", "#12121A"),
            ("SURFACE_HI", "#1A1A26"),
            ("BORDER", "#26263A"),
            ("TEXT", "#F5F5FA"),
            ("MUTED", "#9A9AB0"),
            ("FAINT", "#60607A"),
            ("ACCENT", "#8B7BFF"),
            ("CYAN", "#5CE0F0"),
            ("SUCCESS", "#34E0A8"),
            ("WARN", "#FFC94D"),
            ("DANGER", "#FF7A95"),
        ] {
            map.insert(key.to_string(), value.to_string());
        }
        map
    }

    #[test]
    fn mix_endpoints_are_exact() {
        let black = color("#000000");
        let white = color("#FFFFFF");
        assert_eq!(mix(black, white, 0.0), black);
        assert_eq!(mix(black, white, 1.0), white);
        assert_eq!(mix(black, white, 0.5), color("#808080"));
    }

    #[test]
    fn lighten_and_darken_move_towards_the_right_end() {
        let base = color("#808080");
        assert_eq!(lighten(base, 1.0), Color32::WHITE);
        assert_eq!(darken(base, 1.0), Color32::BLACK);
    }

    #[test]
    fn with_alpha_preserves_rgb() {
        let tinted = with_alpha(color("#8B7BFF"), 64);
        let [r, g, b, a] = tinted.to_srgba_unmultiplied();
        // egui stores colours premultiplied, so a round-trip can shift a
        // channel by one step.
        assert!((r as i32 - 0x8B).abs() <= 1);
        assert!((g as i32 - 0x7B).abs() <= 1);
        assert!((b as i32 - 0xFF).abs() <= 1);
        assert_eq!(a, 64);
    }

    #[test]
    fn tone_colors_resolve_from_palette() {
        let p = palette();
        assert_eq!(tone_color(&p, "success"), color("#34E0A8"));
        assert_eq!(tone_color(&p, "warn"), color("#FFC94D"));
        assert_eq!(tone_color(&p, "danger"), color("#FF7A95"));
        assert_eq!(tone_color(&p, "cyan"), color("#5CE0F0"));
        assert_eq!(tone_color(&p, "accent"), color("#8B7BFF"));
        assert_eq!(tone_color(&p, "unknown"), faint(&p));
    }

    #[test]
    fn fill_falls_back_for_missing_keys() {
        let p = palette();
        assert_eq!(fill(&p, "MISSING", "#123456"), color("#123456"));
        assert_eq!(accent(&p), color("#8B7BFF"));
    }

    #[test]
    fn pulse_stays_in_unit_range() {
        for value in [-3.0_f32, -1.0, 0.0, 1.0, 3.0] {
            let result = 0.5 + 0.5 * value.sin();
            assert!((0.0..=1.0).contains(&result));
        }
    }

    #[test]
    fn reference_palette_matches_manager_and_follows_game() {
        let base = palette();
        let ets2 = reference_palette(&base, "ets2", false);
        assert_eq!(ets2["BG"], REF_BG_APP);
        assert_eq!(ets2["ACCENT"], "#e8b23a");
        assert_eq!(ets2["TEXT"], REF_TEXT);
        assert_eq!(ets2["SUCCESS"], REF_GREEN);
        let ats = reference_palette(&base, "ats", false);
        assert_eq!(ats["ACCENT"], "#e5483f");
        let themed = reference_palette(&base, "ats", true);
        assert_eq!(themed["BG"], "#07070B");
        assert_eq!(themed["ACCENT"], "#e5483f");
    }
}
