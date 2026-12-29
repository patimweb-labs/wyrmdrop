//! How fast it goes and how long it takes.
use super::*;
use std::collections::VecDeque;

/// Five minutes, one a second.
const HISTORY: usize = 300;
#[derive(Default)]
pub struct Stats {
    history: VecDeque<f32>,
    peak: f32,
    lasted: Duration,
    /// Bytes and time of the last sample.
    last: Option<(u64, Instant)>,
    /// What was there from an earlier try does not count.
    start: Option<u64>,
    moved: u64,
}
impl Stats {
    pub fn follow(&mut self, done: u64, now: Instant) {
        let start = *self.start.get_or_insert(done);
        let (before, at) = *self.last.get_or_insert((done, now));
        self.moved = done.saturating_sub(start);
        let took = now.saturating_duration_since(at);
        if took < Duration::from_secs(1) {
            return;
        }
        self.last = Some((done, now));
        self.lasted += took;
        let rate = done.saturating_sub(before) as f32 / took.as_secs_f32();
        self.peak = self.peak.max(rate);
        self.history.push_back(rate);
        if self.history.len() > HISTORY {
            self.history.pop_front();
        }
    }
    fn mean(&self, last: usize) -> f32 {
        let n = self.history.len().min(last);
        self.history.iter().rev().take(n).sum::<f32>() / n.max(1) as f32
    }
    /// From the last ten seconds, so that a pause is soon forgotten.
    fn left(&self, bytes: u64) -> Option<Duration> {
        let rate = self.mean(10);
        (rate > 1. && self.history.len() > 2)
            .then(|| Duration::from_secs_f32((bytes as f32 / rate).min(360_000.)))
    }
}
/// Checked for contrast and for colour blindness on every theme.
fn color() -> Color32 {
    let c = |r, g, b| Color32::from_rgb(r, g, b);
    match look().kind {
        theme::Kind::Wyrm => c(0x2b, 0xa3, 0x86),
        theme::Kind::Realm => c(0x3b, 0x8f, 0xe0),
        theme::Kind::Vault => c(0x1f, 0xa5, 0x57),
        theme::Kind::Pact => c(0xd9, 0x64, 0x3f),
    }
}
/// Three digits are enough for the eye.
fn number(v: f64) -> String {
    let s = match v {
        v if v >= 99.95 => format!("{v:.0}"),
        v if v >= 9.995 => format!("{v:.1}"),
        _ => format!("{v:.2}"),
    };
    if lang::decimal_point() {
        s
    } else {
        s.replace('.', ",")
    }
}
pub fn size(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let (mut v, mut unit) = (bytes, 0);
    while v >= 999.5 && unit < 4 {
        v /= 1000.;
        unit += 1;
    }
    match unit {
        0 => format!("{v:.0} B"),
        _ => format!("{} {}", number(v), UNITS[unit]),
    }
}
/// As providers write it, so it can be compared with one's own line.
fn speed(bytes: f32) -> String {
    let bits = bytes as f64 * 8.;
    match bits {
        b if b >= 999_500. => format!("{} Mbit/s", number(b / 1e6)),
        b if b >= 1. => format!("{:.0} kbit/s", (b / 1e3).max(1.)),
        _ => "0 kbit/s".into(),
    }
}
pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
fn tile(ui: &mut Ui, width: f32, label: &str, value: String, under: String) {
    let (r, resp) = ui.allocate_exact_size(vec2(width, 76.), Sense::hover());
    let said = format!("{}: {value}, {under}", t(label));
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, &said));
    let p = ui.painter();
    p.rect_filled(r, round(9), look().tile);
    let (x, w) = (r.left() + 12., width - 20.);
    let small = || FontId::proportional(12.);
    line(p, pos2(x, r.top() + 16.), w, t(label), small(), look().dim);
    line(p, pos2(x, r.top() + 38.), w, &value, bold(19.), look().text);
    line(p, pos2(x, r.top() + 60.), w, &under, small(), look().dim);
}
pub fn tiles(ui: &mut Ui, s: &Stats, v: &View, width: f32) {
    let all = v.total;
    let left = s
        .left(all.saturating_sub(v.done))
        .filter(|_| v.direct.is_some());
    let paused = v.paused.0 || v.paused.1;
    let list = [
        (
            "Geschwindigkeit",
            speed(s.history.back().copied().unwrap_or(0.)),
            tf("Spitze {}", &[&speed(s.peak)]),
        ),
        (
            "Restzeit",
            left.filter(|_| !paused).map_or("–".into(), clock),
            tf("Dauer {}", &[&clock(s.lasted)]),
        ),
        (
            "Übertragen",
            size(v.done as f64),
            tf("von {}", &[&size(all as f64)]),
        ),
        (
            "Dateien",
            v.saved.to_string(),
            tf("von {}", &[&v.files.to_string()]),
        ),
    ];
    let columns = if width < 520. { 2 } else { 4 };
    let gap = 8.;
    let each = (width - gap * (columns - 1) as f32) / columns as f32;
    for row in list.chunks(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (label, value, under) in row {
                tile(ui, each, label, value.clone(), under.clone())
            }
        });
        ui.add_space(gap - ui.spacing().item_spacing.y);
    }
}
/// The next round number above, so the scale does not jump around.
fn ceiling(v: f32) -> f32 {
    let base = 10f32.powf(v.max(1e-3).log10().floor());
    [1., 2., 5., 10.]
        .map(|k| k * base)
        .into_iter()
        .find(|c| *c >= v)
        .unwrap_or(v)
}
/// Five minutes, the newest on the right.
pub fn chart(ui: &mut Ui, s: &Stats) {
    let history = &s.history;
    // The first minute gets the whole width.
    let span = if history.len() <= 61 { 60. } else { 300. };
    ui.label(title("Geschwindigkeit", 14.));
    let size = vec2(ui.available_width(), 124.);
    let (area, resp) = ui.allocate_exact_size(size, Sense::hover());
    // In bits, as the labels are, so that the scale has round numbers.
    let bits = |v: f32| v * 8.;
    let write = |v: f32| speed(v / 8.);
    let top = ceiling(history.iter().copied().map(bits).fold(1e5, f32::max));
    let p = ui.painter();
    let small = FontId::proportional(11.5);
    let plot = Rect::from_min_max(area.min + vec2(0., 16.), area.max - vec2(6., 18.));
    let y = |v: f32| plot.bottom() - v / top * plot.height();
    for part in [0., 0.5, 1.] {
        let at = y(top * part);
        let thin = Stroke::new(1., look().edge.gamma_multiply(0.6));
        p.hline(plot.x_range(), at, thin);
        if part > 0. {
            let (at, text) = (pos2(plot.left(), at - 1.), write(top * part));
            p.text(at, Align2::LEFT_BOTTOM, text, small.clone(), look().dim);
        }
    }
    let below = area.bottom() - 7.;
    let from = if span < 100. {
        tf("vor {} s", &["60"])
    } else {
        t("vor 5 min").into()
    };
    let to = t("jetzt").to_owned();
    for (at, align, text) in [
        (plot.left(), Align2::LEFT_CENTER, &from),
        (plot.right(), Align2::RIGHT_CENTER, &to),
    ] {
        p.text(pos2(at, below), align, text, small.clone(), look().dim);
    }
    let count = history.len();
    let x = |i: usize| plot.right() - (count - 1 - i) as f32 / span * plot.width();
    let at = |i: usize| pos2(x(i), y(bits(history[i])));
    let dot = |i: usize, p: &Painter| {
        p.circle(at(i), 4., color(), Stroke::new(2., look().side));
    };
    let inside = p.with_clip_rect(plot.expand2(vec2(6., 6.)));
    if count > 1 {
        let all = (0..count).map(at).collect();
        inside.add(Shape::line(all, Stroke::new(2., color())));
    }
    if count > 0 {
        dot(count - 1, &inside)
    }
    let Some(mouse) = resp.hover_pos() else {
        return;
    };
    let back = ((plot.right() - mouse.x) / plot.width() * span).round();
    let back = back.max(0.) as usize;
    if back >= count {
        return;
    }
    let i = count - 1 - back;
    p.vline(x(i), plot.y_range(), Stroke::new(1., look().dim));
    dot(i, p);
    resp.on_hover_ui_at_pointer(|ui| {
        ui.label(RichText::new(tf("vor {} s", &[&back.to_string()])).color(look().dim));
        ui.label(speed(history[i]));
    });
}
fn row(ui: &mut Ui, name: &str, value: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.), Sense::hover());
    let p = ui.painter();
    let font = || FontId::proportional(13.);
    let g = p.layout_no_wrap(value.into(), font(), look().text);
    let w = g.size().x;
    line(
        p,
        r.left_center(),
        r.width() - w - 12.,
        t(name),
        font(),
        look().dim,
    );
    p.galley(
        pos2(r.right() - w, r.center().y - g.size().y / 2.),
        g,
        look().text,
    );
}
pub fn summary(ui: &mut Ui, s: &Stats, v: &View, sends: bool) {
    row(ui, "Dateien", &v.saved.to_string());
    if v.left_out > 0 {
        row(ui, "Ausgelassen", &v.left_out.to_string());
    }
    if v.omitted() > 0 {
        row(
            ui,
            if sends {
                "Nicht angefordert"
            } else {
                "Übersprungen"
            },
            &v.omitted().to_string(),
        );
    }
    if v.reused > 0 {
        row(ui, "Bereits geprüft", &size(v.reused as f64));
    }
    let bytes = v.done.saturating_sub(v.reused);
    row(ui, "Übertragen", &size(bytes as f64));
    if !s.lasted.is_zero() {
        row(ui, "Dauer", &clock(s.lasted));
        let mean = bytes as f32 / s.lasted.as_secs_f32();
        row(ui, "Im Mittel", &speed(mean));
        row(ui, "Spitze", &speed(s.peak));
    }
}
#[test]
fn numbers_are_short_and_right() {
    lang::set("en");
    let all = [0., 999., 1000., 1234., 99_960., 1.5e9].map(size);
    assert_eq!(
        all,
        ["0 B", "999 B", "1.00 kB", "1.23 kB", "100 kB", "1.50 GB"]
    );
    assert_eq!(
        [0., 10., 12_500., 1.25e6].map(speed),
        ["0 kbit/s", "1 kbit/s", "100 kbit/s", "10.0 Mbit/s"]
    );
    assert_eq!(
        [0.3, 7., 10., 12., 480.].map(ceiling),
        [0.5, 10., 10., 20., 500.]
    );
}
#[test]
fn the_rest_of_the_time_follows_the_speed() {
    let mut s = Stats::default();
    let t = Instant::now();
    // 50 MB were there already.
    for i in 0..20 {
        s.follow(50_000_000 + i * 2_000_000, t + Duration::from_secs(i));
    }
    assert_eq!((s.moved, s.peak), (38_000_000, 2e6));
    assert_eq!(s.left(20_000_000), Some(Duration::from_secs(10)));
    assert_eq!(s.lasted, Duration::from_secs(19));
}
