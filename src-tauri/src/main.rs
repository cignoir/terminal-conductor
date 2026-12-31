// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Subcommands (`hook`, `mcp`, `msg`) run before any GUI or single-instance
    // setup so they return in milliseconds alongside a running Conductor window.
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("hook") => std::process::exit(terminal_conductor_lib::run_hook_client()),
        Some("mcp") => std::process::exit(terminal_conductor_lib::run_mcp_client()),
        Some("msg") => std::process::exit(terminal_conductor_lib::run_msg_client(&args[2..])),
        _ => terminal_conductor_lib::run(),
    }
}
