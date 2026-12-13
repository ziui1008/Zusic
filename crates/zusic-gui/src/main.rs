#![windows_subsystem = "windows"]

use std::ffi::OsString;
use std::sync::Arc;

use clap::Parser;
use zusic_app::ZusicAppService;
use zusic_core::{default_config_path, setup_logging, EventBus, LoggingConfig};
use zusic_gui::cli::{attach_console_if_needed_for_help, attach_parent_console_if_needed, CliArgs};
use zusic_gui::theme::{apply_theme_mode, configure_fonts, load_app_icon, set_app_user_model_id};
use zusic_gui::GuiApp;

fn main() -> std::process::ExitCode {
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    attach_console_if_needed_for_help(&raw_args);

    let cli = match CliArgs::try_parse_from(&raw_args) {
        Ok(args) => args,
        Err(err) => {
            attach_parent_console_if_needed();
            let is_info = matches!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            );
            let _ = err.print();
            return if is_info {
                std::process::ExitCode::SUCCESS
            } else {
                std::process::ExitCode::from(2)
            };
        }
    };

    set_app_user_model_id("Zusic.Desktop");

    let event_bus = Arc::new(EventBus::new());
    let log_cfg = LoggingConfig {
        log_dir: cli.log_dir.clone(),
        enable_file: true,
        enable_stream: true,
        ..Default::default()
    };
    let log_ring = match setup_logging(&log_cfg, Some(Arc::clone(&event_bus))) {
        Ok(handle) => Some(handle.ring),
        Err(_) => None,
    };

    let resolved_config_path = cli.config.clone().unwrap_or_else(default_config_path);
    tracing::info!(
        "Zusic v{} starting (config: {}, withdraw: {})",
        env!("CARGO_PKG_VERSION"),
        resolved_config_path.display(),
        cli.withdraw
    );
    let mut builder = ZusicAppService::builder()
        .config_path(resolved_config_path)
        .event_bus(Arc::clone(&event_bus));
    if let Some(ring) = log_ring {
        builder = builder.log_ring(ring);
    }
    let service = Arc::new(builder.build());

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Zusic")
        .with_inner_size([1200.0, 760.0])
        .with_min_inner_size([1000.0, 660.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    if cli.withdraw {
        viewport = viewport.with_visible(false);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let withdraw_mode = cli.withdraw;
    let service_for_ui = Arc::clone(&service);
    let run_res = eframe::run_native(
        "Zusic",
        native_options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            let initial_theme = service_for_ui.config().theme_mode;
            apply_theme_mode(&cc.egui_ctx, initial_theme);
            let mut app = GuiApp::new(Arc::clone(&service_for_ui), withdraw_mode);
            app.attach_egui_wakeup(&cc.egui_ctx);
            if withdraw_mode {
                cc.egui_ctx.request_repaint();
            } else {
                app.attach_desktop_shell(&cc.egui_ctx);
                app.trigger_startup_env_check();
            }
            Ok(Box::new(app))
        }),
    );

    service.shutdown(true);

    match run_res {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("eframe exited with error: {}", err);
            std::process::ExitCode::FAILURE
        }
    }
}
