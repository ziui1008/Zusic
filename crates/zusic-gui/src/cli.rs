//! CLI argument parsing and safe `--help` console attachment for `#![windows_subsystem = "windows"]`.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Clone, Parser, PartialEq, Eq)]
#[command(
    name = "Zusic",
    version,
    about = "Zusic Windows desktop music search and download application."
)]
pub struct CliArgs {
    /// Optional path to config.json.
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Optional directory for log output.
    #[arg(long, value_name = "PATH")]
    pub log_dir: Option<PathBuf>,

    /// Start with the main window hidden and exit cleanly after initialization (smoke-test mode).
    #[arg(long)]
    pub withdraw: bool,
}

/// Returns `true` if the CLI arguments request `--help`, `-h`, `--version`, or `-V`.
pub fn is_help_or_version_requested(args: &[OsString]) -> bool {
    args.iter().skip(1).any(|arg| {
        let s = arg.to_string_lossy();
        matches!(s.as_ref(), "--help" | "-h" | "--version" | "-V")
    })
}

/// Attach parent console unconditionally when stdout/stderr handles are null (used for CLI parse errors).
#[cfg(windows)]
pub fn attach_parent_console_if_needed() -> bool {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };

    let handle: HANDLE = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
    } else {
        false
    }
}

#[cfg(not(windows))]
pub fn attach_parent_console_if_needed() -> bool {
    false
}

/// Under `#![windows_subsystem = "windows"]`, interactive console invocations (`Zusic.exe --help`)
/// start with a null `STD_OUTPUT_HANDLE`, whereas piped test invocations (`Command::output()`) already
/// have a valid pipe handle. Attach to the parent console ONLY when `GetStdHandle(STD_OUTPUT_HANDLE)`
/// is null or `INVALID_HANDLE_VALUE` so piped stdout in tests is never clobbered.
#[cfg(windows)]
pub fn attach_console_if_needed_for_help(args: &[OsString]) -> bool {
    if !is_help_or_version_requested(args) {
        return false;
    }
    attach_parent_console_if_needed()
}

#[cfg(not(windows))]
pub fn attach_console_if_needed_for_help(_args: &[OsString]) -> bool {
    false
}

/// Parse CLI args from an explicit iterator (useful in unit tests).
pub fn parse_cli_args<I, T>(itr: I) -> Result<CliArgs, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    CliArgs::try_parse_from(itr)
}
