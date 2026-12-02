#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
fn main() -> std::process::ExitCode {
    portico_app::desktop_entry(std::env::args_os().skip(1))
}
