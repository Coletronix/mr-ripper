//! The window: which page is open, and what surrounds it.
use crate::state::State;
use crate::theme;
use crate::{Args, commands, demo, pages, shell};
use eframe::egui::{self, Rect, Ui, UiBuilder, pos2, vec2};
use mrr_engine::settings::config_dir;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// The drive or image that is active in the sidebar.
    #[default]
    Disc,
    Rips,
    /// Copies of whole discs, to rip from.
    Backups,
    Settings,
}

/// Looks, kept apart from the ripping settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looks {
    /// A theme's id, or "system" to follow the desktop's light or dark mode.
    pub theme: String,
    pub accent: Option<u32>,
    pub zoom: f32,
    /// Allow themes to replace UI labels with their own wording. Off by default so the standard
    /// Mr. Ripper naming scheme never changes unless the user asks for it.
    pub theme_labels: bool,
}

impl Default for Looks {
    fn default() -> Self {
        Self { theme: "system".into(), accent: None, zoom: 1.0, theme_labels: false }
    }
}

impl Looks {
    fn load() -> Self {
        std::fs::read(config_dir().join("window.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    fn save(&self) {
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(config_dir())?;
            std::fs::write(config_dir().join("window.json"), serde_json::to_vec_pretty(self)?)
        };
        if let Err(error) = write() {
            log::warn!("window settings were not saved: {error}");
        }
    }
}

pub struct App {
    pub state: State,
    pub looks: Looks,
    saved_looks: Looks,
    pub place: Place,
    pub settings_page: pages::settings::Page,
    /// The tool whose installation is unfolded in the settings.
    pub open_part: Option<mrr_engine::setup::Part>,
    pub open_jobs: BTreeSet<u64>,
    pub show_log: bool,
    /// Album covers by release and size; `None` when a picture could not be read.
    pub covers: HashMap<(String, usize), Option<egui::TextureHandle>>,
    shot: Option<PathBuf>,
    shot_after: f64,
    shot_sent: bool,
    applied: Option<(u64, String, theme::Tokens, bool)>,
    warned_theme: Option<(u64, String)>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, args: Args) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::library::init(!args.demo);
        let mut state = State::new(&cc.egui_ctx, args.demo);
        if args.demo {
            let trouble = args.view.as_deref().filter(|v| v.starts_with("need-"));
            let film = args.view.as_deref().filter(|v| v.ends_with("film"));
            demo::fill(&mut state, trouble.is_none() && film.is_none());
            if let Some(view) = film {
                demo::film(&mut state, view == "film");
            }
            if let Some(view) = trouble {
                demo::trouble(&mut state, view);
            }
        }
        for path in &args.open {
            state.open_path(path);
        }
        if let Some(tab) = args.tab {
            state.active = tab.min(state.tabs.len().saturating_sub(1));
        }
        let mut looks = if args.demo { Looks::default() } else { Looks::load() };
        let saved_looks = looks.clone();
        if let Some(theme_arg) = args.theme {
            let as_path = std::path::Path::new(&theme_arg);
            if as_path.is_file() {
                match theme::library::import_file(as_path) {
                    Ok(ids) if !ids.is_empty() => looks.theme = ids[0].clone(),
                    Ok(_) => {}
                    Err(error) => log::warn!("could not load theme {}: {error}", as_path.display()),
                }
            } else {
                looks.theme = theme_arg;
            }
        }
        if args.theme_labels {
            looks.theme_labels = true;
        }
        if args.accent.is_some() {
            looks.accent = args.accent;
        }
        let place = match (args.view.as_deref(), &args.prefs) {
            (Some("rips"), _) => Place::Rips,
            (Some("backups"), _) => Place::Backups,
            (_, Some(_)) => Place::Settings,
            _ => Place::Disc,
        };
        let open_jobs = if args.demo && args.view.as_deref() == Some("rips") { [901].into() } else { BTreeSet::new() };
        Self {
            state,
            looks,
            saved_looks,
            place,
            settings_page: args.prefs.as_deref().map(pages::settings::Page::named).unwrap_or_default(),
            open_part: None,
            open_jobs,
            show_log: args.view.as_deref() == Some("log"),
            covers: HashMap::new(),
            shot: args.shot,
            shot_after: args.shot_after,
            shot_sent: false,
            applied: None,
            warned_theme: None,
        }
    }

    fn apply_looks(&mut self, ctx: &egui::Context) {
        if let Some(imported) = self.state.imported_theme.take() {
            self.looks.theme = imported;
        }
        let requested = match self.looks.theme.as_str() {
            "system" if ctx.input(|i| i.raw.system_theme) == Some(egui::Theme::Light) => "light",
            "system" => "dark",
            id => id,
        };
        let generation = theme::library::generation();
        let (effective_id, base_tokens, labels, decor) = match (
            theme::library::tokens(requested),
            theme::library::labels(requested),
            theme::library::decor(requested),
        ) {
            (Ok(tokens), Ok(labels), Ok(decor)) => (requested, tokens, labels, decor),
            (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => {
                let key = (generation, requested.to_owned());
                if self.warned_theme.as_ref() != Some(&key) {
                    self.warned_theme = Some(key);
                    self.state.toast(mrr_core::LogLevel::Warning, format!("Theme “{requested}” could not be used ({err}); using Dark."));
                }
                (
                    theme::library::DEFAULT,
                    theme::library::default_tokens(),
                    std::sync::Arc::new(theme::Labels::standard()),
                    None,
                )
            }
        };
        let tokens = theme::with_accent(base_tokens, self.looks.accent);
        let use_labels = self.looks.theme_labels;
        let same = self.applied.as_ref().is_some_and(|(prev_gen, prev_id, prev_tokens, prev_labels)| {
            *prev_gen == generation && prev_id == effective_id && *prev_tokens == tokens && *prev_labels == use_labels
        });
        if !same {
            theme::apply(ctx, tokens, labels, decor, use_labels);
            self.applied = Some((generation, effective_id.to_owned(), tokens, use_labels));
        }
        if (ctx.zoom_factor() - self.looks.zoom).abs() > 0.001 {
            ctx.set_zoom_factor(self.looks.zoom);
        }
        if self.looks != self.saved_looks && !self.state.demo && self.shot.is_none() {
            self.saved_looks = self.looks.clone();
            self.looks.save();
        }
    }

    fn take_picture(&mut self, ctx: &egui::Context) {
        let Some(path) = self.shot.clone().filter(|_| !self.shot_sent) else { return };
        ctx.request_repaint();
        if ctx.input(|i| i.time) <= self.shot_after {
            return;
        }
        self.shot_sent = true;
        let ctx2 = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |picture| {
            let [width, height] = picture.resolution();
            let bytes: Vec<u8> = picture.pixels().iter().flat_map(|p| p.to_array()).collect();
            if let Err(error) = image::save_buffer(&path, &bytes, width as u32, height as u32, image::ColorType::Rgba8) {
                eprintln!("mr-ripper: {}: {error}", path.display());
            }
            ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
        })));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.apply_looks(&ctx);
        self.state.update();
        commands::shortcuts(self, &ctx);
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).filter(|p| !p.as_os_str().is_empty()).collect());
        for path in dropped {
            self.state.open_path(&path);
            self.place = Place::Disc;
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0, theme::t().base);
        if theme::is_spaceballs() {
            // Subtle machined spaceship hull panel seams across the background deck.
            let seam_dark = egui::Stroke::new(1.0, egui::Color32::from_black_alpha(65));
            let seam_light = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(10));
            let mut y = full.top() + 120.0;
            while y < full.bottom() {
                ui.painter().hline(full.x_range(), y, seam_dark);
                ui.painter().hline(full.x_range(), y + 1.0, seam_light);
                y += 140.0;
            }
        }
        let side = Rect::from_min_size(full.min, vec2(shell::SIDEBAR, full.height()));
        let page = Rect::from_min_max(pos2(side.right(), full.top()), full.max);
        theme::decor::backdrop(ui.painter(), page);
        shell::sidebar(self, ui, side);
        shell::top_strip(self, ui, Rect::from_min_size(page.min, vec2(page.width(), shell::TOP)));
        let body = Rect::from_min_max(page.min + vec2(0.0, shell::TOP), page.max);
        let mut child = ui.new_child(UiBuilder::new().max_rect(body).id_salt("page"));
        child.set_clip_rect(body);
        match self.place {
            Place::Disc => pages::disc::show(self, &mut child),
            Place::Rips => pages::rips::show(self, &mut child),
            Place::Backups => pages::backups::show(self, &mut child),
            Place::Settings => pages::settings::show(self, &mut child),
        }
        pages::disc::log_window(self, &ctx);
        shell::toasts(self, ui, body);
        shell::resize_edges(ui, full);
        self.take_picture(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.state.queue.cancel_all();
        // Running tools are killed by their jobs; give them a moment to do so.
        for _ in 0..40 {
            if self.state.demo || self.state.queue.active() == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_preserves_naming_scheme_by_default_and_reads_legacy_config() {
        assert!(!Looks::default().theme_labels);
        let legacy: Looks = serde_json::from_str(r#"{"theme":"spaceballs","accent":null,"zoom":1.0}"#).unwrap();
        assert_eq!(legacy.theme, "spaceballs");
        assert!(!legacy.theme_labels, "existing window.json must default theme_labels to false");
        let opted_in: Looks = serde_json::from_str(r#"{"theme":"spaceballs","theme_labels":true}"#).unwrap();
        assert!(opted_in.theme_labels);
    }
}
