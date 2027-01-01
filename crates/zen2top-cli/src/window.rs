#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn launch() -> anyhow::Result<()> {
    let platform = gpui_platform_windows::WindowsPlatform::new(false)?;
    zen2top_cli::run_window(gpui::Application::with_platform(std::rc::Rc::new(platform)))
}

#[cfg(not(windows))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("zen2top-window requires Windows 11 x64")
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    #[cfg(zen2top_pgo_training)]
    if std::env::var("ZEN2TOP_PGO_SCENARIO").as_deref() == Ok("window") {
        return match zen2top_cli::train_window() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("zen2top-window PGO training: {error:#}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if let Err(error) = launch() {
        zen2top_platform::win32::show_startup_error(&format!("{error:#}"));
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
