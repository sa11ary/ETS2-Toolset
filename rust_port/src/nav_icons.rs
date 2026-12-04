//! Sidebar icons drawn with egui painter primitives.
//!
//! The Python UI used Unicode symbols in the sidebar.  Most of those code
//! points are missing from the bundled font and render as empty squares, so the
//! Rust port draws the same *meaning* as small vector shapes instead.  Nothing
//! here depends on font glyph coverage or on the system font provider.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2};

/// One icon per sidebar entry; the order is kept in `app::TABS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavIcon {
    Mods,
    Repair,
    Trailers,
    Plugins,
    Tuner,
    Alt,
    BuyShop,
    Graphics,
    Features,
    Easter,
    Settings,
    Map,
    Sound,
    Play,
    Heart,
    Search,
    Folder,
    Chevron,
    Star,
    Camera,
    Radio,
    More,
    Plus,
    Save,
    Sort,
    Trash,
    Refresh,
    Pulse,
    Steam,
    Info,
    Back,
    Check,
    Close,
}

impl NavIcon {
    /// Draw into `rect`, sized to the smaller side.  `color` is chosen by the
    /// caller so the active icon can contrast with an accent-filled tab.
    pub fn draw(self, painter: &Painter, rect: Rect, color: Color32) {
        let scale = rect.width().min(rect.height()) / 20.0;
        if scale <= 0.0 {
            return;
        }
        let origin = rect.center() - Vec2::splat(10.0 * scale);
        let mut ctx = IconCtx {
            painter,
            color,
            stroke_width: 1.7,
            origin,
            scale,
        };
        ctx.stroke_width = 1.35 * scale;
        match self {
            Self::Mods => ctx.mods(),
            Self::Repair => ctx.repair(),
            Self::Trailers => ctx.trailers(),
            Self::Plugins => ctx.plugins(),
            Self::Tuner => ctx.tuner(),
            Self::Alt => ctx.alt(),
            Self::BuyShop => ctx.buy_shop(),
            Self::Graphics => ctx.graphics(),
            Self::Features => ctx.features(),
            Self::Easter => ctx.easter(),
            Self::Settings => ctx.settings(),
            Self::Map => ctx.map(),
            Self::Sound => ctx.sound(),
            Self::Play => ctx.play(),
            Self::Heart => ctx.heart(),
            Self::Search => ctx.search(),
            Self::Folder => ctx.folder(),
            Self::Chevron => ctx.chevron(),
            Self::Star => ctx.star(),
            Self::Camera => ctx.camera(),
            Self::Radio => ctx.radio(),
            Self::More => ctx.more(),
            Self::Plus => ctx.plus(),
            Self::Save => ctx.save(),
            Self::Sort => ctx.sort(),
            Self::Trash => ctx.trash(),
            Self::Refresh => ctx.refresh(),
            Self::Pulse => ctx.pulse(),
            Self::Steam => ctx.steam(),
            Self::Info => ctx.info(),
            Self::Back => ctx.back(),
            Self::Check => ctx.check(),
            Self::Close => ctx.close(),
        }
    }
}

struct IconCtx<'a> {
    painter: &'a Painter,
    color: Color32,
    origin: Pos2,
    scale: f32,
    stroke_width: f32,
}

impl IconCtx<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.origin + Vec2::new(x * self.scale, y * self.scale)
    }

    fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32) {
        self.painter.line_segment(
            [self.at(x0, y0), self.at(x1, y1)],
            Stroke::new(self.stroke_width, self.color),
        );
    }

    fn polyline(&self, points: &[(f32, f32)]) {
        for pair in points.windows(2) {
            self.line(pair[0].0, pair[0].1, pair[1].0, pair[1].1);
        }
    }

    fn circle(&self, x: f32, y: f32, radius: f32, filled: bool) {
        if filled {
            self.painter
                .circle_filled(self.at(x, y), radius * self.scale, self.color);
        } else {
            self.painter.circle_stroke(
                self.at(x, y),
                radius * self.scale,
                Stroke::new(self.stroke_width, self.color),
            );
        }
    }

    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32, filled: bool) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        if filled {
            self.painter.rect_filled(rect, 1.0 * self.scale, self.color);
        } else {
            self.painter.rect_stroke(
                rect,
                1.0 * self.scale,
                Stroke::new(self.stroke_width, self.color),
                egui::StrokeKind::Inside,
            );
        }
    }

    fn triangle(&self, points: [(f32, f32); 3]) {
        let vertices = points
            .iter()
            .map(|(x, y)| self.at(*x, *y))
            .collect::<Vec<_>>();
        self.painter
            .add(Shape::convex_polygon(vertices, self.color, Stroke::NONE));
    }

    /// Stacked boxes: two overlapping parcels with a visible top face.
    fn mods(&self) {
        self.rect(2.5, 3.0, 10.5, 9.0, false);
        self.line(2.5, 6.0, 10.5, 6.0);
        self.rect(7.5, 9.0, 17.5, 16.5, false);
        self.line(7.5, 12.5, 17.5, 12.5);
        self.line(12.5, 9.0, 12.5, 16.5);
    }

    /// Wrench crossed with a small repair plus.
    fn repair(&self) {
        self.line(4.0, 16.0, 12.5, 7.5);
        self.circle(14.0, 6.0, 3.1, false);
        self.line(15.0, 3.0, 18.0, 4.8);
        self.line(4.0, 8.0, 4.0, 12.0);
        self.line(2.0, 10.0, 6.0, 10.0);
    }

    /// Box trailer with a drawbar and two wheels.
    fn trailers(&self) {
        self.rect(5.0, 4.0, 18.0, 13.5, false);
        self.line(5.0, 8.5, 18.0, 8.5);
        self.line(2.0, 14.0, 5.0, 14.0);
        self.line(2.0, 14.0, 2.0, 12.0);
        self.circle(8.0, 16.0, 1.8, true);
        self.circle(15.0, 16.0, 1.8, true);
    }

    /// Plug with two prongs and a short cable.
    fn plugins(&self) {
        self.rect(6.5, 7.0, 16.5, 14.5, false);
        self.line(8.5, 7.0, 8.5, 3.0);
        self.line(14.5, 7.0, 14.5, 3.0);
        self.line(16.5, 10.5, 19.0, 10.5);
        self.line(19.0, 10.5, 19.0, 16.0);
        self.line(6.5, 10.5, 4.0, 10.5);
    }

    /// Five-point tuner star.
    fn tuner(&self) {
        let mut outer = Vec::new();
        let mut inner = Vec::new();
        for index in 0..10 {
            let angle = -std::f32::consts::FRAC_PI_2 + index as f32 * std::f32::consts::PI / 5.0;
            let radius = if index % 2 == 0 { 8.2 } else { 3.6 };
            let point = (
                10.0 + angle.cos() * radius,
                10.4 + angle.sin() * radius,
            );
            if index % 2 == 0 {
                outer.push(point);
            } else {
                inner.push(point);
            }
        }
        for (index, point) in outer.iter().enumerate() {
            let next = inner[index];
            let previous = inner[(index + inner.len() - 1) % inner.len()];
            self.line(previous.0, previous.1, point.0, point.1);
            self.line(point.0, point.1, next.0, next.1);
        }
    }

    /// Compact car silhouette with two wheels.
    fn alt(&self) {
        self.polyline(&[
            (2.0, 12.5),
            (4.5, 8.5),
            (8.0, 7.0),
            (12.0, 7.0),
            (16.0, 10.0),
            (18.0, 12.5),
        ]);
        self.line(2.0, 12.5, 18.0, 12.5);
        self.line(8.0, 7.0, 8.5, 12.5);
        self.line(12.0, 7.0, 12.5, 12.5);
        self.circle(6.0, 14.0, 2.0, true);
        self.circle(14.5, 14.0, 2.0, true);
    }

    /// Semi truck: separate cab and box, three wheels.
    fn buy_shop(&self) {
        self.rect(2.0, 6.5, 8.0, 13.5, false);
        self.rect(8.5, 4.0, 18.0, 13.5, false);
        self.line(9.0, 7.0, 17.5, 7.0);
        self.line(3.0, 8.5, 7.0, 8.5);
        self.circle(4.5, 15.0, 1.8, true);
        self.circle(10.5, 15.0, 1.8, true);
        self.circle(16.0, 15.0, 1.8, true);
    }

    /// Monitor with stand and a three-dot palette.
    fn graphics(&self) {
        self.rect(1.5, 3.5, 18.5, 13.5, false);
        self.line(10.0, 13.5, 10.0, 17.0);
        self.line(6.0, 17.5, 14.0, 17.5);
        self.circle(5.5, 8.5, 1.5, true);
        self.circle(10.0, 7.0, 1.5, true);
        self.circle(14.5, 9.5, 1.5, true);
    }

    /// Three four-point sparkles.
    fn features(&self) {
        self.sparkle(9.0, 6.0, 4.5);
        self.sparkle(16.0, 13.0, 3.5);
        self.sparkle(4.0, 15.0, 2.6);
    }

    fn sparkle(&self, x: f32, y: f32, radius: f32) {
        self.polyline(&[
            (x, y - radius),
            (x + radius * 0.28, y - radius * 0.28),
            (x + radius, y),
            (x + radius * 0.28, y + radius * 0.28),
            (x, y + radius),
            (x - radius * 0.28, y + radius * 0.28),
            (x - radius, y),
            (x - radius * 0.28, y - radius * 0.28),
            (x, y - radius),
        ]);
    }

    /// Heart built from two lobes and a pointed base.
    fn easter(&self) {
        self.circle(7.0, 7.5, 3.5, true);
        self.circle(13.0, 7.5, 3.5, true);
        self.triangle([(3.8, 9.0), (16.2, 9.0), (10.0, 18.0)]);
    }

    /// Gear: a ring with eight radial teeth.
    fn settings(&self) {
        self.circle(10.0, 10.0, 5.2, false);
        self.circle(10.0, 10.0, 2.1, false);
        for index in 0..8 {
            let angle = index as f32 * std::f32::consts::FRAC_PI_4;
            let (sin, cos) = angle.sin_cos();
            self.line(
                10.0 + cos * 5.0,
                10.0 + sin * 5.0,
                10.0 + cos * 8.2,
                10.0 + sin * 8.2,
            );
        }
    }

    fn map(&self) {
        self.polyline(&[(2.0, 5.5), (7.5, 3.5), (12.5, 5.5), (18.0, 3.5)]);
        self.polyline(&[(2.0, 5.5), (2.0, 16.5), (7.5, 14.5)]);
        self.polyline(&[(7.5, 3.5), (7.5, 14.5), (12.5, 16.5)]);
        self.polyline(&[(12.5, 5.5), (12.5, 16.5), (18.0, 14.5)]);
        self.line(18.0, 3.5, 18.0, 14.5);
    }

    fn sound(&self) {
        self.polyline(&[(3.0, 8.0), (6.5, 8.0), (10.5, 4.5), (10.5, 15.5), (6.5, 12.0), (3.0, 12.0), (3.0, 8.0)]);
        self.circle(13.5, 10.0, 3.8, false);
        self.circle(13.5, 10.0, 1.4, false);
    }

    fn play(&self) {
        self.triangle([(6.0, 3.5), (6.0, 16.5), (17.0, 10.0)]);
    }

    fn heart(&self) {
        self.circle(7.0, 7.5, 3.6, true);
        self.circle(13.0, 7.5, 3.6, true);
        self.triangle([(3.7, 9.0), (16.3, 9.0), (10.0, 18.0)]);
    }

    fn search(&self) {
        self.circle(8.8, 8.8, 5.4, false);
        self.line(12.8, 12.8, 18.0, 18.0);
    }

    fn folder(&self) {
        self.polyline(&[(2.0, 5.0), (8.0, 5.0), (10.0, 7.5), (18.0, 7.5)]);
        self.polyline(&[(2.0, 5.0), (2.0, 16.0), (18.0, 16.0), (18.0, 7.5)]);
    }

    fn chevron(&self) {
        self.polyline(&[(6.0, 8.0), (10.0, 12.0), (14.0, 8.0)]);
    }

    fn star(&self) {
        let mut points = Vec::new();
        for index in 0..10 {
            let angle = -std::f32::consts::FRAC_PI_2 + index as f32 * std::f32::consts::PI / 5.0;
            let radius = if index % 2 == 0 { 8.0 } else { 3.6 };
            points.push((10.0 + angle.cos() * radius, 10.0 + angle.sin() * radius));
        }
        self.polyline(&points);
        self.line(points[9].0, points[9].1, points[0].0, points[0].1);
    }

    fn camera(&self) {
        self.rect(2.0, 6.0, 18.0, 16.5, false);
        self.polyline(&[(7.0, 6.0), (8.5, 3.5), (11.5, 3.5), (13.0, 6.0)]);
        self.circle(10.0, 11.2, 3.4, false);
    }

    fn radio(&self) {
        self.rect(2.0, 7.0, 18.0, 16.0, false);
        self.circle(6.0, 11.5, 1.6, true);
        self.line(9.0, 11.5, 16.0, 11.5);
        self.line(15.0, 7.0, 18.5, 3.5);
    }

    fn more(&self) {
        self.circle(4.0, 10.0, 1.4, true);
        self.circle(10.0, 10.0, 1.4, true);
        self.circle(16.0, 10.0, 1.4, true);
    }

    fn plus(&self) {
        self.line(10.0, 3.0, 10.0, 17.0);
        self.line(3.0, 10.0, 17.0, 10.0);
    }

    fn save(&self) {
        self.polyline(&[(3.0, 3.0), (14.0, 3.0), (17.0, 6.0), (17.0, 17.0), (3.0, 17.0), (3.0, 3.0)]);
        self.rect(6.5, 3.0, 14.0, 9.0, false);
        self.rect(6.5, 11.0, 14.5, 17.0, false);
    }

    fn sort(&self) {
        self.line(3.0, 5.0, 17.0, 5.0);
        self.line(3.0, 10.0, 13.0, 10.0);
        self.line(3.0, 15.0, 9.0, 15.0);
        self.polyline(&[(14.0, 12.0), (17.0, 15.0), (20.0, 12.0)]);
    }

    fn trash(&self) {
        self.line(4.0, 6.0, 16.0, 6.0);
        self.line(8.0, 6.0, 8.0, 3.0);
        self.line(12.0, 6.0, 12.0, 3.0);
        self.polyline(&[(5.0, 6.0), (6.0, 18.0), (14.0, 18.0), (15.0, 6.0)]);
        self.line(8.5, 9.0, 8.5, 15.0);
        self.line(11.5, 9.0, 11.5, 15.0);
    }

    fn refresh(&self) {
        self.circle(10.0, 10.0, 6.6, false);
        self.polyline(&[(15.5, 4.0), (17.5, 9.0), (12.5, 9.0)]);
        self.polyline(&[(4.5, 16.0), (2.5, 11.0), (7.5, 11.0)]);
    }

    fn pulse(&self) {
        self.polyline(&[(2.0, 10.0), (6.0, 10.0), (8.5, 4.0), (11.5, 16.0), (14.0, 10.0), (18.0, 10.0)]);
    }

    fn steam(&self) {
        self.circle(7.0, 12.5, 4.5, false);
        self.circle(15.0, 7.5, 3.2, false);
        self.circle(7.0, 12.5, 1.8, true);
        self.circle(15.0, 7.5, 1.2, true);
    }

    fn info(&self) {
        self.circle(10.0, 10.0, 8.0, false);
        self.circle(10.0, 6.0, 1.1, true);
        self.line(10.0, 9.0, 10.0, 15.0);
    }

    fn back(&self) {
        self.polyline(&[(12.0, 4.0), (6.0, 10.0), (12.0, 16.0)]);
    }

    fn check(&self) {
        self.polyline(&[(3.0, 10.5), (8.0, 15.5), (17.0, 5.0)]);
    }

    fn close(&self) {
        self.line(4.0, 4.0, 16.0, 16.0);
        self.line(16.0, 4.0, 4.0, 16.0);
    }
}
