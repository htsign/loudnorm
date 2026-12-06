//! egui front end.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::epaint::text::{FallbackRequest, FontProvider};
use eframe::egui::{self, Color32, RichText, Stroke};
use egui_extras::{Column, TableBuilder};
use egui_system_font_provider::SystemFontProvider;
use rayon::prelude::*;

use crate::apply::{self, ApplyOptions, Mp3Encode, Output};
use crate::core::{self, Action, Method, PlanOptions, Stats, Target, Track};
use crate::ffmpeg::Ffmpeg;
use crate::settings::Settings;
use crate::update::{self, Outcome, Version};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Analyzing,
    Applying,
}

/// Where the check for a newer release stands. `outcome` is what the last finished check found and
/// stays while the next one runs, so the dialog does not swap its result for a "checking" text.
#[derive(Clone, Debug)]
struct UpdateStatus {
    checking: bool,
    outcome: Outcome,
}

/// Where installing the new version stands.
#[derive(Clone, Debug)]
enum Install {
    Idle,
    Running,
    /// What went wrong, as text for the user; another try is allowed.
    Failed(String),
    /// The new version is in place; this is what to start. The UI thread starts it and closes the app.
    Installed(PathBuf, Vec<OsString>),
    /// The new version was started and the app is closing (`None`), or it could not be started (a message for the user).
    Done(Option<String>),
}

impl Install {
    /// Whether a new install may start: not while one runs or has finished.
    fn can_start(&self) -> bool {
        matches!(self, Install::Idle | Install::Failed(_))
    }

    /// Whether the install keeps everything else from starting: while it runs, and also once it has finished until the UI
    /// thread has started the new version (the worker may store `Installed` after that thread has looked this frame).
    /// After a failed start (`Done(Some(_))`) the app goes on and may do things again.
    fn blocks_others(&self) -> bool {
        matches!(self, Install::Running | Install::Installed(..))
    }

    /// The program and arguments to start when the install has finished; the state goes back to `Idle` then. Any other state is kept.
    fn take_installed(&mut self) -> Option<(PathBuf, Vec<OsString>)> {
        match std::mem::replace(self, Install::Idle) {
            Install::Installed(path, args) => Some((path, args)),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// Whether the 更新 button is enabled: nothing else is running, removing what the last update left has finished, and an
/// install may start.
fn can_install(install: &Install, working: bool, backup_removed: bool) -> bool {
    !working && backup_removed && install.can_start()
}

/// Whether the 更新を確認 button is enabled: no check is running and no install is under way.
fn can_check(checking: bool, install: &Install) -> bool {
    !checking && !install.blocks_others()
}

struct Shared {
    tracks: Vec<Track>,
    done: usize,
    total: usize,
    phase: Phase,
    analyzed: bool,
    applied: bool,
    log: Vec<String>,
}

pub struct App {
    sh: Arc<Mutex<Shared>>,
    cancel: Arc<AtomicBool>,
    root: String,
    ff_hint: String,
    /// The trimmed hint that `ff` was detected with; differs from `ff_hint` while a typed location is not yet applied.
    ff_located_hint: String,
    ff: Result<Ffmpeg, String>,
    po: PlanOptions,
    mp3: Mp3Encode,
    aac_kbps: u32,
    vorbis_q: u32,
    in_place: bool,
    out_dir: String,
    keep_mtime: bool,
    check_updates: bool,
    jobs: usize,
    true_peak: bool,
    last_folder: String,
    saved: Settings,
    last_save: std::time::Instant,
    save_error_logged: bool,
    win_w: f32,
    win_h: f32,
    win_max: bool,
    log_h: f32,
    col_w: Vec<f32>,
    only_changes: bool,
    confirm: bool,
    stats: Option<Stats>,
    graph: GraphView,
    density_cache: DensityCache,
    auto_start: bool,
    show_prefs: bool,
    show_about: bool,
    /// Written by the update-check thread, read by the UI.
    update: Arc<Mutex<UpdateStatus>>,
    /// Written by the install thread, read by the UI.
    install: Arc<Mutex<Install>>,
    /// Set when the thread that removes what the last update left has finished; an update waits for it.
    backup_removed: Arc<AtomicBool>,
    /// Set once the new version is installed: the settings are saved for the last time, so that this process cannot
    /// overwrite what the new version saves.
    saving_stopped: bool,
    /// Frame number (`Context::cumulative_frame_nr`) from which the folder picker chosen in the menu may open.
    open_folder_at: Option<u64>,
}

const ACCENT: Color32 = Color32::from_rgb(64, 120, 242);
const WARN: Color32 = Color32::from_rgb(226, 122, 40);
const BAD: Color32 = Color32::from_rgb(214, 64, 64);

/// Pick a Japanese UI font from the OS and make it the *primary* font, so Latin and Japanese text share one set of
/// metrics (mixing a separate Latin font with a CJK fallback misaligns baselines, notably with Yu Gothic).
/// Falls back to the font the OS picks for Japanese when none of the known files exists.
/// Returns a description of the chosen face, or `None` (leaving the fonts as they are) when no Japanese font is found.
fn install_fonts(ctx: &egui::Context) -> Option<String> {
    // (file, family to look for), in order of preference. Faces with a non-regular weight or italics are skipped,
    // e.g. YuGothR.ttc also holds "Yu Gothic UI Semilight".
    let cands: &[(&str, &str)] = &[
        ("C:\\Windows\\Fonts\\YuGothM.ttc", "Yu Gothic UI"),
        ("C:\\Windows\\Fonts\\YuGothR.ttc", "Yu Gothic UI"),
        ("C:\\Windows\\Fonts\\meiryo.ttc", "Meiryo UI"),
        ("C:\\Windows\\Fonts\\msgothic.ttc", "MS UI Gothic"),
        ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", "Hiragino"),
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", "Noto Sans CJK JP"),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", "Noto Sans CJK JP"),
    ];
    const NOT_REGULAR: [&str; 9] = ["Light", "Semilight", "Bold", "Semibold", "Black", "Heavy", "Thin", "Italic", "Oblique"];
    let names = |data: &[u8], i: u32| -> Vec<String> {
        ttf_parser::Face::parse(data, i)
            .map(|f| {
                f.names()
                    .into_iter()
                    .filter(|n| n.name_id == ttf_parser::name_id::FULL_NAME || n.name_id == ttf_parser::name_id::FAMILY)
                    .filter_map(|n| n.to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut chosen: Option<(Vec<u8>, u32, String)> = None;
    'files: for (path, family) in cands {
        let Ok(data) = std::fs::read(path) else { continue };
        let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
        for i in 0..count {
            let ns = names(&data, i);
            if ns.iter().any(|n| n.contains(family)) && !ns.iter().any(|n| NOT_REGULAR.iter().any(|w| n.contains(w))) {
                let label = format!("{} (#{i}, {path})", ns.iter().find(|n| n.contains(family)).unwrap());
                chosen = Some((data, i, label));
                break 'files;
            }
        }
    }
    let (data, label) = match chosen {
        Some((data, index, label)) => (egui::FontData::from_blob(Arc::new(data), index), label),
        None => {
            let request = FallbackRequest { cluster: "あ", family: &egui::FontFamily::Proportional };
            let found = SystemFontProvider::new().with_locale(Some("ja")).font_for(&request)?;
            (found.data, found.name)
        }
    };
    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert("jp".into(), Arc::new(data));
    fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "jp".into());
    fonts.families.entry(egui::FontFamily::Monospace).or_default().push("jp".into());
    ctx.set_fonts(fonts);
    Some(label)
}

/// Shorten `text` to the cell width by cutting the middle: "abcde…vwxyz".
fn elide_middle(ui: &egui::Ui, text: &str) -> String {
    let max = ui.available_width() - 2.0;
    let font = egui::TextStyle::Body.resolve(ui.style());
    let chars: Vec<char> = text.chars().collect();
    let (widths, ell) = ui.ctx().fonts_mut(|f| {
        (chars.iter().map(|&c| f.glyph_width(&font, c)).collect::<Vec<f32>>(), f.glyph_width(&font, '…'))
    });
    if widths.iter().sum::<f32>() <= max || chars.len() < 3 {
        return text.to_string();
    }
    let budget = (max - ell).max(0.0);
    // Head gets up to half the budget, the tail gets the rest (file names keep their ending and extension).
    let (mut head, mut used) = (0usize, 0.0f32);
    while head < chars.len() && used + widths[head] <= budget / 2.0 {
        used += widths[head];
        head += 1;
    }
    let mut tail = chars.len();
    while tail > head && used + widths[tail - 1] <= budget {
        used += widths[tail - 1];
        tail -= 1;
    }
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[tail..]);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GraphView {
    Dots,
    Density,
}

fn short_label(t: Target) -> &'static str {
    match t {
        Target::TrimmedMean => "トリム平均",
        Target::MinChange => "変更最少",
        _ => t.label(),
    }
}

/// The kernel density curve kept between frames: the O(tracks x width) estimate is redone only when the loudness
/// values or the plot range / width change, not on every repaint (hover, progress updates).
#[derive(Default)]
struct DensityCache {
    /// Loudness values in track order; the key for `sorted` and `h`.
    raw: Vec<f64>,
    sorted: Vec<f64>,
    /// Silverman bandwidth of `sorted`.
    h: f64,
    /// (lo, hi, steps) that `grid` was computed for.
    grid_key: (f64, f64, usize),
    /// Densities at the `steps + 1` evenly spaced points of [lo, hi] (see `grid_x`).
    grid: Vec<f64>,
}

/// The i-th of `steps + 1` evenly spaced points of [lo, hi]; the last one is exactly `hi`.
fn grid_x(lo: f64, hi: f64, steps: usize, i: usize) -> f64 {
    if i == steps { hi } else { lo + (hi - lo) * i as f64 / steps as f64 }
}

impl DensityCache {
    /// Takes the values to draw (non-empty) and returns their Silverman bandwidth.
    fn set_values(&mut self, vals: impl Iterator<Item = f64> + Clone) -> f64 {
        if !vals.clone().eq(self.raw.iter().copied()) {
            self.raw = vals.collect();
            self.sorted = self.raw.clone();
            self.sorted.sort_by(f64::total_cmp);
            self.h = core::silverman_bandwidth(&self.sorted);
            self.grid.clear();
        }
        self.h
    }

    /// Densities at the `steps + 1` grid points of [lo, hi], estimated with a bandwidth no narrower than the grid spacing.
    fn grid(&mut self, lo: f64, hi: f64, steps: usize) -> &[f64] {
        if self.grid.is_empty() || self.grid_key != (lo, hi, steps) {
            let bw = core::display_bandwidth(self.h, lo, hi, steps);
            self.grid = (0..=steps).map(|i| core::kde_density(&self.sorted, bw, grid_x(lo, hi, steps, i))).collect();
            self.grid_key = (lo, hi, steps);
        }
        &self.grid
    }
}

/// Loudness graph: one dot per track (with its planned move) or a kernel density curve, the target line and the
/// tolerance band, and a Q1–median–Q3 box. Returns the LUFS value the user clicked, if any.
fn loudness_graph(
    ui: &mut egui::Ui,
    tracks: &[Track],
    st: Option<&Stats>,
    po: &PlanOptions,
    view: GraphView,
    cache: &mut DensityCache,
) -> Option<f64> {
    let pts: Vec<(f64, f64, Action, bool)> = tracks
        .iter()
        .filter(|t| t.include)
        .filter_map(|t| t.loudness.map(|l| (l, t.gain, t.action, t.error.is_some())))
        .collect();
    let density = view == GraphView::Density;
    let h = if density { 140.0 } else { 84.0 };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), egui::Sense::click());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);
    let (Some(st), false) = (st, pts.is_empty()) else { return None };
    let weak = ui.visuals().weak_text_color();
    let tags = po.method == Method::Tags;
    let h = if density { cache.set_values(pts.iter().map(|q| q.0)) } else { 0.0 };
    let lo = pts.iter().map(|x| x.0.min(x.0 + x.1)).fold(st.target, f64::min).min(st.min) - 1.0;
    let hi = pts.iter().map(|x| x.0.max(x.0 + x.1)).fold(st.target, f64::max).max(st.max) + 1.0;
    let (lo, hi) = if tags { (st.min - 1.0, st.max + 1.0) } else { (lo, hi) };
    let (lo, hi) = if density {
        // Leave room for the curve's tails beyond the extreme tracks.
        let tail = (3.0 * h).max(1.0);
        (lo.min(st.min - tail), hi.max(st.max + tail))
    } else {
        (lo, hi)
    };
    let pad = 14.0;
    let w = rect.width() - 2.0 * pad;
    let x = |v: f64| rect.left() + pad + ((v - lo) / (hi - lo).max(1e-6)) as f32 * w;
    let inv = |px: f32| lo + ((px - rect.left() - pad) / w) as f64 * (hi - lo);
    let top = rect.top() + 6.0;
    let axis_y = rect.bottom() - 18.0;
    let box_y = axis_y - 8.0;
    let plot_bottom = box_y - 8.0;

    if !tags && !density {
        let band = egui::Rect::from_x_y_ranges(x(st.target - po.tolerance)..=x(st.target + po.tolerance), top..=plot_bottom);
        p.rect_filled(band, 3.0, ACCENT.gamma_multiply(0.15));
    }
    match view {
        GraphView::Dots => {
            let mid_y = (top + plot_bottom) / 2.0;
            let n = pts.len().max(1);
            for (i, (l, g, a, err)) in pts.iter().enumerate() {
                let y = mid_y + ((i * 7919) % 17) as f32 - 8.0; // light jitter so dots don't stack
                let c = if *err || *a == Action::Skip {
                    BAD
                } else if a.changes_file() {
                    WARN
                } else {
                    weak
                };
                if a.changes_file() && *a != Action::ReplayGainTag {
                    p.line_segment([egui::pos2(x(*l), y), egui::pos2(x(l + g), y)], Stroke::new(1.0, c.gamma_multiply(0.6)));
                }
                p.circle_filled(egui::pos2(x(*l), y), if n > 400 { 2.0 } else { 3.0 }, c);
            }
        }
        GraphView::Density => {
            // About one point per 2 px.
            let steps = ((w / 2.0).ceil() as usize).clamp(2, 2000);
            let mut xs: Vec<f64> = (0..=steps).map(|i| grid_x(lo, hi, steps, i)).collect();
            let mut ds: Vec<f64> = cache.grid(lo, hi, steps).to_vec();
            let edges = [st.target - po.tolerance, st.target + po.tolerance];
            if !tags {
                // Add the tolerance band edges (density interpolated along the curve) so the fill splits exactly there.
                for e in edges.into_iter().filter(|e| *e > lo && *e < hi) {
                    let i = xs.partition_point(|v| *v < e);
                    let d = ds[i - 1] + (e - xs[i - 1]) / (xs[i] - xs[i - 1]) * (ds[i] - ds[i - 1]);
                    xs.insert(i, e);
                    ds.insert(i, d);
                }
            }
            let unit = (plot_bottom - top - 6.0) / ds.iter().copied().fold(1e-12, f64::max) as f32;
            let (outside, inside) = if ui.visuals().dark_mode {
                (Color32::from_rgba_unmultiplied(250, 135, 43, 230), Color32::from_rgba_unmultiplied(160, 160, 160, 230))
            } else {
                (Color32::from_rgba_unmultiplied(226, 122, 40, 230), Color32::from_rgba_unmultiplied(140, 140, 140, 230))
            };
            let curve = |i: usize| egui::pos2(x(xs[i]), plot_bottom - ds[i] as f32 * unit);
            let mut mesh = egui::Mesh::default();
            for i in 0..xs.len() - 1 {
                let in_band = tags || ((xs[i] + xs[i + 1]) / 2.0 - st.target).abs() <= po.tolerance;
                let c = if in_band { inside } else { outside };
                let (a, b) = (curve(i), curve(i + 1));
                let base = mesh.vertices.len() as u32;
                for q in [a, b, egui::pos2(b.x, plot_bottom), egui::pos2(a.x, plot_bottom)] {
                    mesh.colored_vertex(q, c);
                }
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            p.add(egui::Shape::mesh(mesh));
            if !tags {
                for e in edges.into_iter().filter(|e| *e > lo && *e < hi) {
                    p.line_segment([egui::pos2(x(e), top), egui::pos2(x(e), plot_bottom)], Stroke::new(1.0, ACCENT.gamma_multiply(0.7)));
                }
            }
        }
    }
    // Box: Q1–Q3 with the median tick, and the mean as a small diamond.
    let bstroke = Stroke::new(1.0, weak);
    p.line_segment([egui::pos2(x(st.min), box_y), egui::pos2(x(st.max), box_y)], bstroke);
    p.rect_stroke(egui::Rect::from_x_y_ranges(x(st.q1)..=x(st.q3), box_y - 4.0..=box_y + 4.0), 1.0, bstroke, egui::StrokeKind::Middle);
    p.line_segment([egui::pos2(x(st.median), box_y - 4.0), egui::pos2(x(st.median), box_y + 4.0)], Stroke::new(2.0, weak));
    let m = egui::pos2(x(st.mean), box_y);
    p.add(egui::Shape::convex_polygon(
        vec![m + egui::vec2(0.0, -3.5), m + egui::vec2(3.5, 0.0), m + egui::vec2(0.0, 3.5), m + egui::vec2(-3.5, 0.0)],
        ui.visuals().text_color(),
        Stroke::NONE,
    ));
    if !tags {
        p.line_segment([egui::pos2(x(st.target), top - 2.0), egui::pos2(x(st.target), plot_bottom)], Stroke::new(1.5, ACCENT));
    }
    // Axis labels.
    let font = egui::FontId::proportional(11.0);
    let step = if hi - lo > 24.0 { 6.0 } else if hi - lo > 10.0 { 2.0 } else { 1.0 };
    let mut v = (lo / step).ceil() * step;
    while v <= hi {
        p.text(egui::pos2(x(v), rect.bottom() - 3.0), egui::Align2::CENTER_BOTTOM, format!("{v:.0}"), font.clone(), weak);
        v += step;
    }
    p.text(egui::pos2(rect.right() - 6.0, rect.top() + 4.0), egui::Align2::RIGHT_TOP, "LUFS", font, weak);
    // Hover guide and click-to-set.
    if tags {
        return None;
    }
    if let Some(pos) = resp.hover_pos() {
        let v = inv(pos.x);
        p.line_segment([egui::pos2(pos.x, top), egui::pos2(pos.x, plot_bottom)], Stroke::new(1.0, ui.visuals().text_color().gamma_multiply(0.4)));
        let kept = pts.iter().filter(|q| (q.0 - v).abs() <= po.tolerance).count();
        resp.clone().on_hover_text(format!("{v:.1} LUFS を目標にする（変更なし {kept} / {} 曲）", pts.len()));
    }
    if resp.clicked() {
        resp.interact_pointer_pos().map(|pos| inv(pos.x))
    } else {
        None
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, st: Settings, settings_msg: String) -> Self {
        let font = install_fonts(&cc.egui_ctx);
        let ff_hint = st.ffmpeg.clone();
        let graph = if st.density { GraphView::Density } else { GraphView::Dots };
        let ff = if ff_hint.trim().is_empty() {
            Ffmpeg::locate(None)
        } else {
            Ffmpeg::locate(Some(std::path::Path::new(ff_hint.trim())))
        }
        .map_err(|e| e.to_string());
        // A folder passed on the command line (or dropped on the exe) is analysed right away.
        let arg = std::env::args().nth(1).filter(|a| std::path::Path::new(a).is_dir());
        let app = App {
            auto_start: arg.is_some(),
            sh: Arc::new(Mutex::new(Shared {
                tracks: Vec::new(),
                done: 0,
                total: 0,
                phase: Phase::Idle,
                analyzed: false,
                applied: false,
                log: vec![
                    match font {
                        Some(f) => format!("フォント: {f}"),
                        None => "日本語フォントが見つかりません".into(),
                    },
                    settings_msg,
                ],
            })),
            cancel: Arc::new(AtomicBool::new(false)),
            root: arg.unwrap_or_else(|| st.last_folder.clone()),
            ff_located_hint: ff_hint.trim().to_string(),
            ff_hint,
            ff,
            po: PlanOptions {
                method: st.method,
                tolerance: st.tolerance,
                peak_ceiling: st.peak_ceiling,
                limit_peak: st.limit_peak,
                lossless_fallback_reencode: st.lossless_fallback_reencode,
                target: st.target,
                custom_target: st.custom_target,
            },
            mp3: st.mp3,
            aac_kbps: st.aac_kbps,
            vorbis_q: st.vorbis_q,
            in_place: st.in_place,
            out_dir: st.output_folder.clone(),
            keep_mtime: st.keep_mtime,
            check_updates: st.check_updates,
            jobs: st.jobs,
            true_peak: st.true_peak,
            last_folder: st.last_folder.clone(),
            last_save: std::time::Instant::now(),
            save_error_logged: false,
            win_w: st.window_width,
            win_h: st.window_height,
            win_max: st.window_maximized,
            log_h: st.log_height,
            col_w: st.column_widths.clone(),
            saved: st,
            only_changes: false,
            confirm: false,
            stats: None,
            graph,
            density_cache: DensityCache::default(),
            show_prefs: false,
            show_about: false,
            update: Arc::new(Mutex::new(UpdateStatus { checking: false, outcome: Outcome::NotChecked })),
            install: Arc::new(Mutex::new(Install::Idle)),
            backup_removed: Arc::new(AtomicBool::new(false)),
            saving_stopped: false,
            open_folder_at: None,
        };
        if app.check_updates {
            app.start_update_check(&cc.egui_ctx);
        }
        // Done only once the window is up, so that the old version is still there when this one fails to start. It runs on a
        // thread of its own, because reading a folder on a network drive can take a while.
        let (removed, ctx) = (app.backup_removed.clone(), cc.egui_ctx.clone());
        std::thread::spawn(move || {
            crate::self_update::remove_previous_backup();
            removed.store(true, Ordering::SeqCst);
            ctx.request_repaint();
        });
        app
    }

    fn installing(&self) -> bool {
        self.install.lock().unwrap().blocks_others()
    }

    /// Download and install `release` on a background thread; does nothing unless no install is running or done.
    fn start_install(&self, ctx: &egui::Context, release: update::Release) {
        {
            let mut st = self.install.lock().unwrap();
            if !st.can_start() {
                return;
            }
            *st = Install::Running;
        }
        let (install, sh, ctx) = (self.install.clone(), self.sh.clone(), ctx.clone());
        std::thread::spawn(move || {
            // A panic must not leave the state at Running: that would keep the app busy for good.
            let result = std::panic::catch_unwind(|| -> anyhow::Result<(PathBuf, Vec<OsString>)> {
                let cur = crate::self_update::current_env()?;
                let env = cur.env();
                let target = crate::self_update::install_release(&release, &env, update::download)?;
                Ok(crate::self_update::launch_command(&env, &target))
            })
            .unwrap_or_else(|_| Err(anyhow::anyhow!("予期しないエラーが起きました")));
            *install.lock().unwrap() = match result {
                Ok((path, args)) => Install::Installed(path, args),
                Err(e) => {
                    let msg = crate::self_update::without_verbatim_prefix(&format!("{e:#}"));
                    // The dialog may be closed by now, so the failure also goes where it stays visible.
                    sh.lock().unwrap().log.push(format!("更新できませんでした: {msg}"));
                    Install::Failed(msg)
                }
            };
            ctx.request_repaint();
        });
    }

    /// Once the new version is installed: save the settings for the last time, start it and close this app.
    fn launch_installed(&mut self, ctx: &egui::Context) {
        let Some((path, args)) = self.install.lock().unwrap().take_installed() else {
            return;
        };
        if let Err(e) = self.current_settings().save() {
            self.log(format!("設定を保存できません: {e}"));
        }
        let note = match std::process::Command::new(&path).args(&args).spawn() {
            Ok(_) => {
                // Only once the new version runs: when it could not be started, this app goes on and keeps saving.
                self.saving_stopped = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                None
            }
            Err(e) => {
                let note = format!("更新しました。アプリを起動し直してください: {}", crate::self_update::without_verbatim_prefix(&e.to_string()));
                self.log(note.clone());
                Some(note)
            }
        };
        *self.install.lock().unwrap() = Install::Done(note);
    }

    /// Look for a newer release on a background thread; does nothing while a check is already running.
    fn start_update_check(&self, ctx: &egui::Context) {
        {
            let mut st = self.update.lock().unwrap();
            if st.checking {
                return;
            }
            st.checking = true;
        }
        let (status, ctx) = (self.update.clone(), ctx.clone());
        std::thread::spawn(move || {
            let fetched = Version::parse(env!("CARGO_PKG_VERSION"))
                .map(|current| (current, update::fetch_latest().map_err(|e| format!("{e:#}"))));
            let mut st = status.lock().unwrap();
            st.outcome = match fetched {
                None => Outcome::Failed("現在のバージョンを読み取れません".into()),
                Some((current, result)) => update::next_outcome(&st.outcome, &current, result),
            };
            st.checking = false;
            drop(st);
            ctx.request_repaint();
        });
    }

    fn current_settings(&self) -> Settings {
        Settings {
            ffmpeg: self.ff_hint.trim().to_string(),
            last_folder: self.last_folder.clone(),
            method: self.po.method,
            tolerance: self.po.tolerance,
            limit_peak: self.po.limit_peak,
            peak_ceiling: self.po.peak_ceiling,
            lossless_fallback_reencode: self.po.lossless_fallback_reencode,
            target: self.po.target,
            custom_target: self.po.custom_target,
            density: self.graph == GraphView::Density,
            mp3: self.mp3,
            aac_kbps: self.aac_kbps,
            vorbis_q: self.vorbis_q,
            jobs: self.jobs,
            true_peak: self.true_peak,
            in_place: self.in_place,
            output_folder: self.out_dir.trim().to_string(),
            keep_mtime: self.keep_mtime,
            check_updates: self.check_updates,
            window_width: self.win_w,
            window_height: self.win_h,
            window_maximized: self.win_max,
            log_height: self.log_h,
            column_widths: self.col_w.clone(),
        }
    }

    /// Write the settings file when something changed (at most once a second).
    fn autosave(&mut self, ctx: &egui::Context) {
        if self.saving_stopped {
            return;
        }
        let cur = self.current_settings();
        if cur == self.saved {
            return;
        }
        let wait = std::time::Duration::from_secs(1);
        if self.last_save.elapsed() < wait {
            ctx.request_repaint_after(wait);
            return;
        }
        self.last_save = std::time::Instant::now();
        match cur.save() {
            Ok(()) => self.saved = cur,
            Err(e) => {
                if !self.save_error_logged {
                    self.log(format!("設定を保存できません: {e}"));
                    self.save_error_logged = true;
                }
                self.saved = cur;
            }
        }
    }

    fn log(&self, s: impl Into<String>) {
        self.sh.lock().unwrap().log.push(s.into());
    }

    fn start_analyze(&mut self, ctx: &egui::Context) {
        let root = PathBuf::from(self.root.trim());
        if !root.is_dir() {
            self.log("フォルダが見つかりません");
            return;
        }
        self.last_folder = root.display().to_string();
        let (sh, cancel, ctx) = (self.sh.clone(), self.cancel.clone(), ctx.clone());
        let ff = self.ff.as_ref().ok().cloned();
        let (jobs, true_peak) = (self.jobs, self.true_peak);
        cancel.store(false, Ordering::SeqCst);
        {
            let mut s = sh.lock().unwrap();
            s.phase = Phase::Analyzing;
            s.tracks.clear();
            s.done = 0;
            s.total = 0;
            s.analyzed = false;
            s.applied = false;
            s.log.push(format!("走査: {}", root.display()));
        }
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build().expect("thread pool");
            let tracks = core::scan(&root);
            let n = tracks.len();
            {
                let mut s = sh.lock().unwrap();
                s.tracks = tracks;
                s.total = n;
            }
            ctx.request_repaint();
            pool.install(|| (0..n).into_par_iter().for_each(|i| {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let path = sh.lock().unwrap().tracks[i].path.clone();
                let r = core::analyze(&path, ff.as_ref(), true_peak);
                let rg = core::has_replaygain(&path);
                let mut s = sh.lock().unwrap();
                let t = &mut s.tracks[i];
                match r {
                    Ok((l, p)) => {
                        t.loudness = Some(l);
                        t.peak_db = Some(p);
                    }
                    Err(e) => t.error = Some(format!("{e:#}")),
                }
                t.has_rg = rg;
                s.done += 1;
                drop(s);
                ctx.request_repaint();
            }));
            let mut s = sh.lock().unwrap();
            let errs = s.tracks.iter().filter(|t| t.error.is_some()).count();
            let msg = if cancel.load(Ordering::SeqCst) {
                "解析を中止しました".to_string()
            } else {
                format!("解析完了: {} 曲（エラー {} 曲）、{:.1} 秒、{jobs} 並列", s.done, errs, t0.elapsed().as_secs_f64())
            };
            s.log.push(msg);
            s.phase = Phase::Idle;
            s.analyzed = true;
            ctx.request_repaint();
        });
    }

    fn apply_options(&self) -> ApplyOptions {
        let root = PathBuf::from(self.root.trim());
        ApplyOptions {
            output: if self.in_place {
                Output::InPlace { backup: root.join(core::BACKUP_DIR) }
            } else {
                Output::Folder(PathBuf::from(self.out_dir.trim()))
            },
            keep_mtime: self.keep_mtime,
            mp3: self.mp3,
            aac_kbps: self.aac_kbps,
            vorbis_q: self.vorbis_q,
        }
    }

    fn start_apply(&mut self, ctx: &egui::Context) {
        let (sh, cancel, ctx) = (self.sh.clone(), self.cancel.clone(), ctx.clone());
        let ff = self.ff.as_ref().ok().cloned();
        let ao = self.apply_options();
        let jobs = self.jobs;
        cancel.store(false, Ordering::SeqCst);
        let idx: Vec<usize> = {
            let mut s = sh.lock().unwrap();
            s.phase = Phase::Applying;
            let idx: Vec<usize> =
                s.tracks.iter().enumerate().filter(|(_, t)| t.include && t.action.changes_file()).map(|(i, _)| i).collect();
            s.done = 0;
            s.total = idx.len();
            for &i in &idx {
                s.tracks[i].status = "待機中".into();
            }
            s.log.push(format!("適用開始: {} 曲", idx.len()));
            idx
        };
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build().expect("thread pool");
            pool.install(|| idx.par_iter().for_each(|&i| {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let t = sh.lock().unwrap().tracks[i].clone();
                let r = apply::apply(&t, ff.as_ref(), &ao);
                let mut s = sh.lock().unwrap();
                s.tracks[i].status = match &r {
                    Ok(m) => format!("✔ {m}"),
                    Err(e) => format!("✖ {e:#}"),
                };
                if let Err(e) = r {
                    let line = format!("失敗: {} — {e:#}", t.rel.display());
                    s.log.push(line);
                }
                s.done += 1;
                drop(s);
                ctx.request_repaint();
            }));
            let mut s = sh.lock().unwrap();
            let ok = s.tracks.iter().filter(|t| t.status.starts_with('✔')).count();
            let ng = s.tracks.iter().filter(|t| t.status.starts_with('✖')).count();
            s.log.push(format!("適用完了: 成功 {ok} 曲、失敗 {ng} 曲、{:.1} 秒、{jobs} 並列。結果を確かめるには再解析してください。", t0.elapsed().as_secs_f64()));
            s.phase = Phase::Idle;
            s.applied = true;
            ctx.request_repaint();
        });
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui, busy: bool) {
        ui.add_enabled_ui(!busy, |ui| {
            ui.heading("調整方法");
            ui.radio_value(&mut self.po.method, Method::Reencode, "再エンコード（精密）")
                .on_hover_text("ずれた曲だけを 0.01 dB 単位で補正して再エンコード。タグ・歌詞・ジャケットは元ファイルから引き継ぐ");
            ui.radio_value(&mut self.po.method, Method::Lossless, "無劣化を優先")
                .on_hover_text("MP3 はフレームのゲイン値を 1.5 dB 単位で書き換え（再エンコードなし・タグ無変更）。FLAC/WAV は可逆なので再エンコード");
            ui.radio_value(&mut self.po.method, Method::Tags, "ReplayGain タグだけ書く")
                .on_hover_text("音声は変えず、全曲に ReplayGain 2.0（基準 −18 LUFS）のトラックゲインを書き込む。再生側の対応が必要");
            if self.po.method == Method::Lossless {
                ui.checkbox(&mut self.po.lossless_fallback_reencode, "AAC / Vorbis は再エンコードで補正");
            }
            ui.add_space(8.0);
            ui.heading("揃え方");
            ui.add_enabled_ui(self.po.method != Method::Tags, |ui| {
                ui.horizontal(|ui| {
                    ui.label("許容幅 ±");
                    ui.add(egui::DragValue::new(&mut self.po.tolerance).range(0.0..=10.0).speed(0.05).suffix(" dB"));
                });
                ui.label(RichText::new("目標からこの幅に収まる曲は変更しません").small().weak());
                ui.label("目標");
                let prev = self.po.target;
                for t in Target::ALL {
                    let val = self.stats.as_ref().map(|st| match t {
                        Target::Median => st.median,
                        Target::Mean => st.mean,
                        Target::TrimmedMean => st.trimmed_mean,
                        Target::MinChange => st.min_change,
                        Target::Custom => self.po.custom_target,
                    });
                    let text = match val {
                        Some(v) if t != Target::Custom => format!("{}：{:.1}", t.label(), v),
                        _ => t.label().to_string(),
                    };
                    let r = ui.radio_value(&mut self.po.target, t, text);
                    if t == Target::MinChange {
                        if let Some(st) = &self.stats {
                            r.on_hover_text(format!("許容幅に収まる曲が最も多くなる値（{} / {} 曲がそのまま）。候補が複数あるときは中央値に近いもの", st.min_change_kept, st.n));
                        }
                    }
                }
                if self.po.target == Target::Custom && prev != Target::Custom {
                    // Start from the target in use so switching to custom does not jump.
                    if let Some(st) = &self.stats {
                        self.po.custom_target = (st.target * 10.0).round() / 10.0;
                    }
                }
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    let r = ui.add(egui::DragValue::new(&mut self.po.custom_target).range(-60.0..=0.0).speed(0.05).fixed_decimals(1).suffix(" LUFS"));
                    if r.changed() {
                        self.po.target = Target::Custom;
                    }
                });
                ui.checkbox(&mut self.po.limit_peak, "上げるときはピークを制限");
                ui.add_enabled_ui(self.po.limit_peak, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("上限");
                        ui.add(egui::DragValue::new(&mut self.po.peak_ceiling).range(-6.0..=0.0).speed(0.05).suffix(" dBTP"));
                    });
                });
            });
            ui.add_space(8.0);
            ui.heading("再エンコード設定");
            egui::ComboBox::from_label("MP3")
                .selected_text(self.mp3.label())
                .show_ui(ui, |ui| {
                    for m in [Mp3Encode::Cbr320, Mp3Encode::Cbr256, Mp3Encode::V0] {
                        ui.selectable_value(&mut self.mp3, m, m.label());
                    }
                });
            egui::ComboBox::from_label("AAC（最低）")
                .selected_text(format!("{} kbps", self.aac_kbps))
                .show_ui(ui, |ui| {
                    for k in [192, 256, 320] {
                        ui.selectable_value(&mut self.aac_kbps, k, format!("{k} kbps"));
                    }
                });
            ui.add(egui::Slider::new(&mut self.vorbis_q, 3..=10).text("Vorbis 品質"));
            ui.label(RichText::new("FLAC / ALAC / WAV は元のビット深度のまま可逆で書き出し").small().weak());
            ui.add_space(8.0);
            ui.heading("処理");
            ui.horizontal(|ui| {
                ui.label("同時に処理する曲数");
                ui.add(egui::DragValue::new(&mut self.jobs).range(1..=256));
            })
            .response
            .on_hover_text("解析も適用も、曲単位で並列に処理します。既定は CPU の論理コア数");
            ui.checkbox(&mut self.true_peak, "真のピークを測る（解析が遅くなる）")
                .on_hover_text("オフにするとサンプルピークで代用し、解析が速くなります。変更後は再解析が必要です");
            ui.add_space(8.0);
            ui.heading("出力");
            ui.radio_value(&mut self.in_place, true, "上書き（元ファイルはバックアップへ）");
            ui.label(RichText::new(format!("バックアップ先: 対象フォルダ\\{}", core::BACKUP_DIR)).small().weak());
            ui.radio_value(&mut self.in_place, false, "変更した曲だけ別フォルダへ");
            if !self.in_place {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.out_dir).desired_width(170.0).hint_text("出力フォルダ"));
                    if ui.button("選択…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            self.out_dir = p.display().to_string();
                        }
                    }
                });
            }
            ui.checkbox(&mut self.keep_mtime, "更新日時を元のまま保つ");
        });
    }

    /// Ask for a folder and analyse it.
    fn pick_folder_and_analyze(&mut self, ctx: &egui::Context) {
        if let Some(p) = rfd::FileDialog::new().pick_folder() {
            self.root = p.display().to_string();
            self.start_analyze(ctx);
        }
    }

    /// ffmpeg location: status, hint field, folder / file pickers and re-detection.
    fn ffmpeg_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            match &self.ff {
                Ok(f) => ui.label(RichText::new(format!("ffmpeg: {}", f.ffmpeg.display())).small().weak()).on_hover_text(&f.version),
                Err(e) => ui.label(RichText::new(format!("⚠ {e}")).small().color(WARN)),
            };
        });
        // The pickers block the UI thread, which would hold back starting the new version once an update has installed.
        let enabled = !self.installing();
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.ff_hint).desired_width(260.0).hint_text("ffmpeg の場所（任意）"));
            let mut relocate = false;
            if ui.add_enabled(enabled, egui::Button::new("フォルダ…").small()).on_hover_text("ffmpeg と ffprobe があるフォルダを選ぶ").clicked() {
                if let Some(p) = rfd::FileDialog::new().set_title("ffmpeg のあるフォルダ").pick_folder() {
                    self.ff_hint = p.display().to_string();
                    relocate = true;
                }
            }
            if ui.add_enabled(enabled, egui::Button::new("ファイル…").small()).on_hover_text("ffmpeg の実行ファイルを選ぶ").clicked() {
                let mut d = rfd::FileDialog::new().set_title("ffmpeg の実行ファイル");
                if cfg!(windows) {
                    d = d.add_filter("ffmpeg.exe", &["exe"]);
                }
                if let Some(p) = d.pick_file() {
                    self.ff_hint = p.display().to_string();
                    relocate = true;
                }
            }
            if ui.add_enabled(enabled, egui::Button::new("再検出").small()).clicked() || relocate {
                self.relocate_ffmpeg();
            }
        });
    }

    /// Detect ffmpeg again from the current hint (an empty hint falls back to the default search).
    fn relocate_ffmpeg(&mut self) {
        let hint = self.ff_hint.trim().to_string();
        self.ff = Ffmpeg::locate(Some(std::path::Path::new(&hint))).map_err(|e| e.to_string());
        self.ff_located_hint = hint;
        let msg = match &self.ff {
            Ok(f) => format!("ffmpeg: {}", f.ffmpeg.display()),
            Err(e) => e.clone(),
        };
        self.log(msg);
    }

    /// Draws the menu bar; returns true when フォルダを開く… was chosen (the blocking picker is opened by the caller after the menu is drawn).
    fn menu_bar_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool, installing: bool) -> bool {
        let mut open_folder = false;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("ファイル", |ui| {
                if ui.add_enabled(!busy, egui::Button::new("フォルダを開く…")).clicked() {
                    ui.close();
                    open_folder = true;
                }
                ui.separator();
                if ui.add_enabled(!busy, egui::Button::new("終了")).clicked() {
                    ui.close();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("設定", |ui| {
                if ui.add_enabled(!installing, egui::Button::new("環境設定…")).clicked() {
                    ui.close();
                    self.show_prefs = true;
                }
            });
            ui.menu_button("ヘルプ", |ui| {
                if ui.button("バージョン情報…").clicked() {
                    ui.close();
                    self.show_about = true;
                }
            });
            let available = match &self.update.lock().unwrap().outcome {
                Outcome::Available(r) => Some(r.version),
                _ => None,
            };
            if let Some(v) = available {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.link(RichText::new(format!("新しいバージョン v{v} があります")).color(ACCENT)).clicked() {
                        self.show_about = true;
                    }
                });
            }
        });
        open_folder
    }

    fn dialogs_ui(&mut self, ctx: &egui::Context) {
        if self.show_prefs {
            let resp = egui::Modal::new(egui::Id::unique("loudnorm-prefs")).show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.heading("環境設定");
                ui.add_space(4.0);
                ui.label("ffmpeg");
                self.ffmpeg_ui(ui);
                ui.add_space(8.0);
                ui.label("更新");
                ui.checkbox(&mut self.check_updates, "起動時に更新を確認する");
                ui.add_space(8.0);
                if ui.button("閉じる").clicked() {
                    ui.close();
                }
            });
            if resp.should_close() {
                self.show_prefs = false;
                // Whichever way the dialog is closed, a typed location must not stay saved but unused this session.
                if self.ff_hint.trim() != self.ff_located_hint {
                    self.relocate_ffmpeg();
                }
            }
        }
        if self.show_about {
            let resp = egui::Modal::new(egui::Id::unique("loudnorm-about")).show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.heading("loudnorm");
                ui.label(format!("現在のバージョン v{}", env!("CARGO_PKG_VERSION")));
                ui.add_space(8.0);
                let status = self.update.lock().unwrap().clone();
                let install = self.install.lock().unwrap().clone();
                match &status.outcome {
                    Outcome::NotChecked => {}
                    Outcome::UpToDate => {
                        ui.label("最新版です");
                    }
                    Outcome::Available(r) => {
                        ui.label(RichText::new(format!("現在 v{} → 最新 v{}", env!("CARGO_PKG_VERSION"), r.version)).strong().color(ACCENT));
                        ui.hyperlink_to("リリースページを開く", &r.url);
                        let working = self.sh.lock().unwrap().phase != Phase::Idle;
                        let enabled = can_install(&install, working, self.backup_removed.load(Ordering::SeqCst));
                        ui.horizontal(|ui| {
                            if ui.add_enabled(enabled, egui::Button::new("更新")).clicked() {
                                self.start_install(ctx, r.clone());
                            }
                            ui.add_visible(matches!(install, Install::Running), egui::Label::new("更新中…"));
                        });
                    }
                    Outcome::Failed(e) => {
                        ui.label(RichText::new(format!("確認できませんでした: {e}")).color(WARN));
                    }
                }
                // Shown whatever the last check found: a new check may have replaced the release this install was for.
                match &install {
                    Install::Failed(e) => {
                        ui.label(RichText::new(format!("更新できませんでした: {e}")).color(WARN));
                    }
                    Install::Done(Some(note)) => {
                        ui.label(RichText::new(note).color(WARN));
                    }
                    _ => {}
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(can_check(status.checking, &install), egui::Button::new("更新を確認")).clicked() {
                        self.start_update_check(ctx);
                    }
                    ui.add_visible(status.checking, egui::Label::new("確認中…"));
                });
                ui.add_space(8.0);
                if ui.button("閉じる").clicked() {
                    ui.close();
                }
            });
            if resp.should_close() {
                self.show_about = false;
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Track the window size; while maximized or minimized keep the last normal size.
        let (rect, maxd, mind) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().maximized, i.viewport().minimized));
        if mind != Some(true) {
            if let Some(m) = maxd {
                self.win_max = m;
            }
            if let (Some(r), false) = (rect, self.win_max) {
                self.win_w = r.width().round();
                self.win_h = r.height().round();
            }
        }
        self.launch_installed(&ctx);
        self.autosave(&ctx);
        // The picker blocks the UI thread, so open it only after the menu has been painted closed; otherwise the open menu stays frozen on screen.
        // Count painted frames, not ui() calls: a frame may run ui() more than once (request_discard).
        if let Some(at) = self.open_folder_at {
            if ctx.cumulative_frame_nr() >= at {
                self.open_folder_at = None;
                // Something may have started in the frame in between (e.g. 解析 was clicked); do not open the picker while busy.
                let idle = self.sh.lock().unwrap().phase == Phase::Idle;
                if idle && !self.installing() {
                    self.pick_folder_and_analyze(&ctx);
                }
            } else {
                ctx.request_repaint();
            }
        }
        if std::mem::take(&mut self.auto_start) {
            self.start_analyze(&ctx);
        }
        let (phase, analyzed, applied, done, total) = {
            let s = self.sh.lock().unwrap();
            (s.phase, s.analyzed, s.applied, s.done, s.total)
        };
        // Analysis or apply running; `busy` also holds while an update installs, so that nothing else starts meanwhile.
        let working = phase != Phase::Idle;
        let installing = self.installing();
        let busy = working || installing;
        if !busy && analyzed {
            let mut s = self.sh.lock().unwrap();
            self.stats = core::plan(&mut s.tracks, &self.po);
        }

        egui::Panel::top("menubar").show(ui, |ui| {
            if self.menu_bar_ui(ui, &ctx, busy, installing) {
                self.open_folder_at = Some(ctx.cumulative_frame_nr() + 2);
                ctx.request_repaint();
            }
        });

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("フォルダ");
                ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.root).desired_width(ui.available_width() - 260.0).hint_text("曲が入ったフォルダ（サブフォルダも対象）"),
                );
                if ui.add_enabled(!busy, egui::Button::new("選択…")).clicked() {
                    self.pick_folder_and_analyze(&ctx);
                }
                if ui.add_enabled(!busy && !self.root.trim().is_empty(), egui::Button::new(RichText::new("解析").strong())).clicked() {
                    self.start_analyze(&ctx);
                }
                if working && ui.button("中止").clicked() {
                    self.cancel.store(true, Ordering::SeqCst);
                }
            });
            if let Err(e) = &self.ff {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("⚠ {e}")).small().color(WARN));
                    if ui.add_enabled(!installing, egui::Link::new(RichText::new("環境設定を開く").small())).clicked() {
                        self.show_prefs = true;
                    }
                });
            }
            if working {
                let label = if phase == Phase::Analyzing { "解析中" } else { "適用中" };
                ui.add(egui::ProgressBar::new(if total > 0 { done as f32 / total as f32 } else { 0.0 }).text(format!("{label} {done} / {total}")));
            }
            // The update's dialog may be closed while it downloads, and the rest of the window is disabled meanwhile.
            if installing {
                ui.label("更新中…");
            }
            ui.add_space(4.0);
        });

        egui::Panel::left("settings").resizable(false).default_size(290.0).show(ui, |ui| {
            // The apply button stays visible at the bottom; the settings above scroll.
            egui::Panel::bottom("apply_bar").show_separator_line(false).show(ui, |ui| {
                ui.add_space(8.0);
                let s = self.sh.lock().unwrap();
                let n_change = s.tracks.iter().filter(|t| t.include && t.action.changes_file()).count();
                drop(s);
                let out_ok = self.in_place || !self.out_dir.trim().is_empty();
                let can = !busy && analyzed && !applied && n_change > 0 && out_ok;
                let btn = egui::Button::new(RichText::new(format!("{n_change} 曲に適用…")).strong().size(16.0)).min_size(egui::vec2(260.0, 40.0));
                if ui.add_enabled(can, btn).clicked() {
                    self.confirm = true;
                }
                if applied {
                    ui.label(RichText::new("適用済みです。続けるには再解析してください。").small().color(WARN));
                } else if !out_ok {
                    ui.label(RichText::new("出力フォルダを指定してください").small().color(WARN));
                }
                ui.add_space(6.0);
            });
            egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                ui.add_space(6.0);
                self.settings_ui(ui, busy);
                ui.add_space(12.0);
            });
        });

        // The pane's size range is its outer size, so the lowest height is two log lines plus the panel frame's margins
        // and the separator line that egui reserves along the edge facing the other panels.
        let line = ui.text_style_height(&egui::TextStyle::Small);
        let frame_h = egui::Frame::side_top_panel(ui.style()).total_margin().sum().y + ui.visuals().widgets.noninteractive.bg_stroke.width.round();
        let min_log = line * 2.0 + ui.spacing().item_spacing.y + frame_h;
        // min_size comes after default_size: default_size lowers the minimum to the default when the default is smaller.
        let log_pane = egui::Panel::bottom("log").resizable(true).default_size(self.log_h).min_size(min_log).show(ui, |ui| {
            // Do not shrink to fit the log lines: the pane keeps the height the user dragged it to, and the scrollbar stays at its right edge.
            // The scroll area's own minimum height is 64 px, so lower it to let the pane go down to its two-line minimum.
            egui::ScrollArea::vertical().auto_shrink(false).min_scrolled_height(0.0).stick_to_bottom(true).show(ui, |ui| {
                for l in &self.sh.lock().unwrap().log {
                    ui.label(RichText::new(l).small());
                }
            });
        });
        // A pane squeezed by a small window is saved as it is, down to the pane's minimum, because egui itself keeps that height.
        // Like win_w / win_h, not recorded while the window reports itself minimized.
        if mind != Some(true) {
            self.log_h = log_pane.response.rect.height().round();
        }

        egui::CentralPanel::default().show(ui, |ui| {
            let mut s = self.sh.lock().unwrap();
            if s.tracks.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("フォルダを選ぶと、サブフォルダまで含めて MP3 / FLAC / M4A / Ogg / Opus / WAV を解析します。\n解析だけではファイルは変更されません。").weak());
                });
                return;
            }
            let ok: Vec<&Track> = s.tracks.iter().filter(|t| t.include && t.loudness.is_some()).collect();
            let changed = ok.iter().filter(|t| t.action.changes_file()).count();
            let skipped = s.tracks.iter().filter(|t| t.include && t.action == Action::Skip && t.error.is_none()).count();
            let errs = s.tracks.iter().filter(|t| t.error.is_some()).count();
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(match &self.stats {
                    _ if self.po.method == Method::Tags => "ReplayGain 基準 −18 LUFS".to_string(),
                    Some(st) => format!("目標 {:.1} LUFS（{}）", st.target, short_label(self.po.target)),
                    None => "目標 —".into(),
                }).strong().size(18.0).color(ACCENT));
                ui.label(format!("解析済み {} 曲", ok.len()));
                ui.label(format!("変更なし {} 曲", ok.len() - changed));
                ui.label(RichText::new(format!("変更 {changed} 曲")).color(WARN));
                if skipped > 0 {
                    ui.label(RichText::new(format!("スキップ {skipped} 曲")).color(BAD));
                }
                if errs > 0 {
                    ui.label(RichText::new(format!("エラー {errs} 曲")).color(BAD));
                }
                ui.checkbox(&mut self.only_changes, "変更する曲だけ表示");
            });
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.graph, GraphView::Dots, "分布（各曲）");
                ui.selectable_value(&mut self.graph, GraphView::Density, "分布曲線");
                if let Some(st) = &self.stats {
                    ui.label(RichText::new(format!(
                        "n={}　平均 {:.1}　中央値 {:.1}　Q1 {:.1}　Q3 {:.1}　σ {:.1}　範囲 {:.1}〜{:.1}　（クリックで目標を設定）",
                        st.n, st.mean, st.median, st.q1, st.q3, st.stdev, st.min, st.max
                    )).small().weak());
                }
            });
            let pick = loudness_graph(ui, &s.tracks, self.stats.as_ref(), &self.po, self.graph, &mut self.density_cache);
            if let Some(v) = pick {
                if self.po.method != Method::Tags {
                    self.po.target = Target::Custom;
                    self.po.custom_target = (v * 10.0).round() / 10.0;
                }
            }
            ui.add_space(6.0);

            let vis: Vec<usize> = (0..s.tracks.len())
                .filter(|&i| !self.only_changes || s.tracks[i].action.changes_file() || s.tracks[i].action == Action::Skip)
                .collect();
            let target = self.stats.as_ref().map(|st| st.target);
            let tol = self.po.tolerance;
            const MIN_W: [f32; 8] = [60.0, 80.0, 40.0, 48.0, 48.0, 48.0, 48.0, 60.0];
            let mut measured = self.col_w.clone();
            let mut tb = TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::exact(22.0).resizable(false));
            for (w, min) in self.col_w.iter().zip(MIN_W) {
                tb = tb.column(Column::initial(w.max(min)).at_least(min).clip(true));
            }
            tb.column(Column::remainder().clip(true))
                .header(22.0, |mut h| {
                    let titles = ["", "フォルダ", "ファイル名", "形式", "LUFS", "目標差", "ピーク", "補正", "処理", "備考 / 結果"];
                    for (i, t) in titles.into_iter().enumerate() {
                        h.col(|ui| {
                            // Remember the current width of each resizable column (saved to the settings file).
                            if (1..=measured.len()).contains(&i) {
                                measured[i - 1] = ui.max_rect().width().round();
                            }
                            ui.strong(t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, vis.len(), |mut row| {
                        let t = &mut s.tracks[vis[row.index()]];
                        row.col(|ui| {
                            ui.add_enabled(!busy, egui::Checkbox::without_text(&mut t.include)).on_hover_text("対象に含める");
                        });
                        let dir = t.rel.parent().map(|p| p.display().to_string()).filter(|d| !d.is_empty()).unwrap_or_else(|| ".".into());
                        let name = t.rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        row.col(|ui| {
                            let shown = elide_middle(ui, &dir);
                            ui.add(egui::Label::new(RichText::new(shown).weak()).truncate()).on_hover_text(&dir);
                        });
                        row.col(|ui| {
                            let shown = elide_middle(ui, &name);
                            ui.add(egui::Label::new(shown).truncate()).on_hover_text(&name);
                        });
                        row.col(|ui| {
                            ui.label(t.format.label());
                        });
                        row.col(|ui| {
                            ui.label(t.loudness.map(|l| format!("{l:.1}")).unwrap_or_else(|| if t.error.is_some() { "—".into() } else { "…".into() }));
                        });
                        row.col(|ui| {
                            if let (Some(l), Some(m)) = (t.loudness, target) {
                                let d = l - m;
                                let txt = RichText::new(format!("{d:+.1}"));
                                ui.label(if d.abs() > tol { txt.color(WARN) } else { txt.weak() });
                            }
                        });
                        row.col(|ui| {
                            if let Some(p) = t.peak_db {
                                let txt = RichText::new(format!("{p:.1}"));
                                ui.label(if p > 0.0 { txt.color(BAD) } else { txt });
                            }
                        });
                        row.col(|ui| {
                            if t.action.changes_file() {
                                ui.label(RichText::new(format!("{:+.2}", t.gain)).strong());
                            }
                        });
                        row.col(|ui| {
                            let txt = RichText::new(t.action.label());
                            ui.label(match t.action {
                                Action::None => txt.weak(),
                                Action::Skip => txt.color(BAD),
                                _ => txt.color(WARN),
                            });
                        });
                        row.col(|ui| {
                            let mut parts: Vec<String> = Vec::new();
                            if !t.status.is_empty() {
                                parts.push(t.status.clone());
                            }
                            if let Some(e) = &t.error {
                                parts.push(format!("解析エラー: {e}"));
                            }
                            if !t.note.is_empty() {
                                parts.push(t.note.clone());
                            }
                            let joined = parts.join(" ／ ");
                            ui.label(RichText::new(&joined).small()).on_hover_text(&joined);
                        });
                    });
                });
            if measured.iter().all(|w| *w > 0.0) {
                self.col_w = measured;
            }
        });

        self.dialogs_ui(&ctx);

        if self.confirm {
            let (n, dest) = {
                let s = self.sh.lock().unwrap();
                let n = s.tracks.iter().filter(|t| t.include && t.action.changes_file()).count();
                let dest = if self.in_place {
                    format!("元のファイルを置き換えます（元は {} に移動）", PathBuf::from(self.root.trim()).join(core::BACKUP_DIR).display())
                } else {
                    format!("{} に書き出します（元のファイルは変更しません）", self.out_dir.trim())
                };
                (n, dest)
            };
            let resp = egui::Modal::new(egui::Id::unique("loudnorm-confirm")).show(&ctx, |ui| {
                ui.set_max_width(460.0);
                ui.heading(format!("{n} 曲に適用します"));
                ui.label(dest);
                ui.label(match self.po.method {
                    Method::Reencode => format!("方法: 再エンコード（MP3 は {}）", self.mp3.label()),
                    Method::Lossless => "方法: 無劣化を優先".into(),
                    Method::Tags => "方法: ReplayGain タグのみ".into(),
                });
                ui.add_space(8.0);
                let mut r = None;
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("実行").strong()).clicked() {
                        r = Some(true);
                    }
                    if ui.button("キャンセル").clicked() {
                        r = Some(false);
                    }
                });
                r
            });
            match resp.inner {
                Some(true) => {
                    self.confirm = false;
                    self.start_apply(&ctx);
                }
                Some(false) => self.confirm = false,
                None if resp.should_close() => self.confirm = false,
                None => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed() -> Install {
        Install::Installed(PathBuf::from("/apps/loudnorm"), vec![OsString::from("--appimage-extract-and-run")])
    }

    #[test]
    fn an_install_can_start_from_idle() {
        assert!(Install::Idle.can_start());
    }

    #[test]
    fn an_install_can_start_again_after_a_failure() {
        assert!(Install::Failed("x".into()).can_start());
    }

    #[test]
    fn an_install_cannot_start_while_running() {
        assert!(!Install::Running.can_start());
    }

    #[test]
    fn an_install_cannot_start_once_installed() {
        assert!(!installed().can_start());
    }

    #[test]
    fn an_install_cannot_start_once_done() {
        assert!(!Install::Done(None).can_start());
        assert!(!Install::Done(Some("x".into())).can_start());
    }

    #[test]
    fn take_installed_returns_the_path_and_arguments_and_goes_back_to_idle() {
        let mut st = installed();

        assert_eq!(st.take_installed(), Some((PathBuf::from("/apps/loudnorm"), vec![OsString::from("--appimage-extract-and-run")])));
        assert!(matches!(st, Install::Idle));
    }

    #[test]
    fn take_installed_keeps_every_other_state() {
        for mut st in [Install::Idle, Install::Running, Install::Failed("x".into()), Install::Done(Some("y".into()))] {
            let before = format!("{st:?}");

            assert_eq!(st.take_installed(), None, "{before}");
            assert_eq!(format!("{st:?}"), before);
        }
    }

    #[test]
    fn the_update_button_is_enabled_when_idle_and_the_old_backup_is_gone() {
        assert!(can_install(&Install::Idle, false, true));
        assert!(can_install(&Install::Failed("x".into()), false, true));
    }

    #[test]
    fn the_update_button_is_disabled_while_analyzing_or_applying() {
        assert!(!can_install(&Install::Idle, true, true));
    }

    #[test]
    fn the_update_button_is_disabled_until_the_old_backup_is_removed() {
        assert!(!can_install(&Install::Idle, false, false));
    }

    #[test]
    fn the_update_button_is_disabled_while_an_install_runs_or_has_finished() {
        for st in [Install::Running, installed(), Install::Done(None)] {
            assert!(!can_install(&st, false, true), "{st:?}");
        }
    }

    #[test]
    fn an_install_blocks_other_operations_while_running_or_installed() {
        for st in [Install::Running, installed()] {
            assert!(st.blocks_others(), "{st:?}");
        }
    }

    #[test]
    fn an_install_does_not_block_other_operations_when_idle_failed_or_done() {
        for st in [Install::Idle, Install::Failed("x".into()), Install::Done(None), Install::Done(Some("x".into()))] {
            assert!(!st.blocks_others(), "{st:?}");
        }
    }

    #[test]
    fn the_check_button_is_enabled_when_nothing_checks_and_no_install_blocks() {
        for st in [Install::Idle, Install::Failed("x".into()), Install::Done(Some("x".into()))] {
            assert!(can_check(false, &st), "{st:?}");
        }
    }

    #[test]
    fn the_check_button_is_disabled_while_a_check_runs() {
        assert!(!can_check(true, &Install::Idle));
    }

    #[test]
    fn the_check_button_is_disabled_while_an_install_runs_or_is_installed() {
        for st in [Install::Running, installed()] {
            assert!(!can_check(false, &st), "{st:?}");
        }
    }

    #[test]
    fn no_egui_builtin_font_is_embedded_in_the_executable() {
        let embedded: &[&str] = egui::FontDefinitions::builtin_font_names();

        assert_eq!(embedded, &[] as &[&str], "egui's default fonts are embedded in the executable");
    }
}
