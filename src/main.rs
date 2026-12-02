// No console window in release builds; --probe attaches to the caller's.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod descriptor;
mod devices;
mod drv_hidpp;
mod drv_via;
mod hid;
mod hidpp;
mod keycodes;
mod probe;
mod tray;
mod ui;
mod updates;
mod via;
mod winsys;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--probe") {
        winsys::attach_console();
        print!("{}", probe::run());
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--listen") {
        winsys::attach_console();
        let s = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(30);
        print!("{}", probe::listen(s));
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--check-updates") {
        // Validate an update list: `stipple --check-updates [url-or-file]`
        winsys::attach_console();
        let url = args.get(i + 1).cloned().unwrap_or_default();
        let url = updates::source(&url).to_string();
        println!("{url}");
        match updates::validate(&url) {
            Ok(lines) => lines.iter().for_each(|l| println!("  {l}")),
            Err(e) => println!("  {e}"),
        }
        return;
    }
    let quit = args.iter().any(|a| a == "--quit");
    if winsys::already_running() {
        winsys::signal_other_instance(if quit { tray::WM_QUIT_REQ } else { tray::WM_SHOW });
        return;
    }
    if quit {
        return;
    }
    let view = args.iter().position(|a| a == "--view").and_then(|i| args.get(i + 1)).cloned();
    ui::run(args.iter().any(|a| a == "--tray"), view);
}
