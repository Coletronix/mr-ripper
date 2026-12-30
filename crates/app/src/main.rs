#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Mr. Ripper's window.

mod app;
mod commands;
mod demo;
mod disc_view;
mod icons;
mod kit;
mod pages;
mod setup;
mod shell;
mod state;
mod theme;

use eframe::egui;
use std::path::PathBuf;

#[derive(Default)]
pub struct Args {
    demo: bool,
    /// Save a picture of the window here and quit; for documentation and tests.
    shot: Option<PathBuf>,
    /// Seconds to wait before that picture.
    shot_after: f64,
    theme: Option<String>,
    theme_labels: bool,
    accent: Option<u32>,
    tab: Option<usize>,
    view: Option<String>,
    prefs: Option<String>,
    size: Option<[f32; 2]>,
    open: Vec<PathBuf>,
}

fn args() -> Result<Args, String> {
    let mut parsed = Args { shot_after: 1.0, ..Default::default() };
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        let mut value = || args.next().map(|v| v.to_string_lossy().into_owned()).ok_or(format!("{text} needs a value"));
        match text.as_str() {
            "--demo" => parsed.demo = true,
            "--shot" => parsed.shot = Some(value()?.into()),
            "--shot-after" => parsed.shot_after = value()?.parse().map_err(|_| "--shot-after takes seconds")?,
            "--theme" => parsed.theme = Some(value()?),
            "--theme-labels" => parsed.theme_labels = true,
            "--accent" => parsed.accent = Some(u32::from_str_radix(value()?.trim_start_matches('#'), 16).map_err(|_| "--accent takes rrggbb")?),
            "--tab" => parsed.tab = value()?.parse().ok(),
            "--view" => parsed.view = Some(value()?),
            "--prefs" => parsed.prefs = Some(value()?),
            "--size" => {
                let size = value()?;
                let (w, h) = size.split_once('x').ok_or("--size takes WIDTHxHEIGHT")?;
                parsed.size = Some([w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?]);
            }
            "--help" | "-h" => {
                println!("mr-ripper [--theme ID|FILE] [--theme-labels] [--demo] [ISO or folder...]");
                std::process::exit(0);
            }
            "--version" => {
                println!("mr-ripper {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other if other.starts_with("--") => return Err(format!("unknown option {other}")),
            _ => parsed.open.push(arg.into()),
        }
    }
    Ok(parsed)
}

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let args = args().unwrap_or_else(|error| {
        eprintln!("mr-ripper: {error}");
        std::process::exit(2);
    });
    let icon = image::load_from_memory(include_bytes!("../../../assets/icon-256.png")).map(|i| i.to_rgba8()).ok();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Mr. Ripper")
        .with_app_id("mr-ripper")
        .with_inner_size(args.size.unwrap_or([1240.0, 820.0]))
        .with_min_inner_size([860.0, 560.0]);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(egui::IconData { width: icon.width(), height: icon.height(), rgba: icon.into_raw() });
    }
    // macOS keeps its own window buttons over the sidebar; elsewhere the page's top strip draws them.
    viewport = if cfg!(target_os = "macos") {
        viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false)
    } else {
        viewport.with_decorations(false)
    };
    let options = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Glow, ..Default::default() };
    eframe::run_native("mr-ripper", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, args)))))
}
