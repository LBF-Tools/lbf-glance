// SPDX-License-Identifier: MIT
//! LBF Glance — press Space in Explorer (or on the desktop) to preview the selected item.
#![windows_subsystem = "windows"]

mod explorer;
mod gui;
mod hook;
mod host;
mod load;
mod markdown;
mod preview;

use lbf_core::{AppPaths, CommonSettings, ToolInfo, settings as cfg, single_instance};

pub const TOOL: ToolInfo = ToolInfo { id: "glance", name: "LBF Glance", version: env!("CARGO_PKG_VERSION") };
pub const WINDOW_CLASS: &str = "LBF.Glance.Main";
const FTL: &[(&str, &str)] = &[("en", include_str!("../i18n/en/lbfglance.ftl")), ("fa", include_str!("../i18n/fa/lbfglance.ftl"))];

fn main() {
    // Names of files relative to the current folder: neither the shell nor the running instance knows that folder.
    let args: Vec<String> =
        std::env::args().skip(1).map(|a| if a.starts_with("--") { a } else { std::path::absolute(&a).map(|p| p.display().to_string()).unwrap_or(a) }).collect();
    let paths = AppPaths::new(TOOL.id);
    let mut common: CommonSettings = cfg::load(&paths.common_file);
    if let Ok(l) = std::env::var("LBF_LANG") {
        common.language = Some(l);
    }
    match std::env::var("LBF_THEME").as_deref() {
        Ok("dark") => common.theme = lbf_core::ThemePref::Dark,
        Ok("light") => common.theme = lbf_core::ThemePref::Light,
        _ => {}
    }
    lbf_i18n::init(FTL, common.language.as_deref());
    lbf_core::crash::install(TOOL, &paths);
    let instance = single_instance::SingleInstance::acquire(TOOL.id);
    if !instance.is_primary() {
        // Without any argument nothing would arrive.
        single_instance::forward_to_primary(WINDOW_CLASS, &if args.is_empty() { vec!["--hello".to_string()] } else { args });
        return;
    }
    let _com = lbf_win::com::ComGuard::sta();
    lbf_ui::init(common.theme);
    gui::run(args);
}
