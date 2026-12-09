// No console window in release builds; --probe attaches to the caller's.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod descriptor;
mod dfu;
mod devices;
mod drv_hidpp;
mod drv_pad;
mod drv_via;
mod ghub;
mod hid;
mod hidpp;
mod keycodes;
mod probe;
mod replay;
mod tracelog;
mod tray;
mod ui;
mod updates;
mod via;
mod winsys;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--flash") {
        // the Logitech firmware update itself; writes to the device
        winsys::attach_console();
        if let Some(p) = args.iter().position(|a| a == "--log").and_then(|i| args.get(i + 1)) {
            tracelog::open(p);
        }
        let depot = args.iter().find(|a| a.to_lowercase().ends_with(".depot")).map(std::path::PathBuf::from);
        probe::flash(args.iter().any(|a| a == "--reinstall"), depot.as_deref());
        return;
    }
    if args.iter().any(|a| a == "--dfu") {
        // what a Logitech firmware update would do; reads only
        winsys::attach_console();
        let depot = args.iter().position(|a| a == "--dfu").and_then(|i| args.get(i + 1)).filter(|a| !a.starts_with("--")).map(std::path::PathBuf::from);
        print!("{}", probe::dfu(depot.as_deref()));
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--report") {
        // `stipple --report [file]`: the probe, without serial numbers, saved to share
        winsys::attach_console();
        let path = args.get(i + 1).filter(|a| !a.starts_with("--")).map(std::path::PathBuf::from).unwrap_or_else(probe::report_path);
        match probe::save_report(&path) {
            Ok(()) => println!("saved {}", path.display()),
            Err(e) => println!("{e}"),
        }
        return;
    }
    if args.iter().any(|a| a == "--probe") {
        winsys::attach_console();
        print!("{}", probe::run());
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--say") {
        // `stipple --say "Battery 50 percent" G733`: the battery announcement, by hand
        winsys::attach_console();
        let text = args.get(i + 1).cloned().unwrap_or_default();
        let hint = args.get(i + 2).cloned().unwrap_or_default();
        print!("{}", audio::say_now(&text, &hint));
        return;
    }
    if args.iter().any(|a| a == "--ghub") {
        // What an import from G HUB would set; changes nothing.
        winsys::attach_console();
        let mut c = config::Config::load();
        match ghub::import(&mut c) {
            Ok(lines) => {
                lines.iter().for_each(|l| println!("{l}"));
                for (k, s) in &c.profiles[0].devices {
                    println!("[{k}]");
                    s.iter().for_each(|(n, v)| println!("  {n} = {v:?}"));
                }
            }
            Err(e) => println!("{e}"),
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--mic") {
        // `stipple --mic G733`: what the headset's mute button does, without the voice
        winsys::attach_console();
        let hint = args.get(i + 1).cloned().unwrap_or_default();
        println!("{}", audio::toggle_mic_now(&hint).map(|m| if m { "muted" } else { "on" }).unwrap_or("no such microphone"));
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--voice") {
        // `stipple --voice [folder]`: list the prompts, and save them there to listen to
        winsys::attach_console();
        print!("{}", audio::clip_report(args.get(i + 1).map(std::path::Path::new)));
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--viacall") {
        winsys::attach_console();
        print!("{}", probe::via_call(&args[i + 1..]));
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--call") {
        winsys::attach_console();
        print!("{}", probe::call(&args[i + 1..]));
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
    if let Some(p) = args.iter().position(|a| a == "--log").and_then(|i| args.get(i + 1)) {
        tracelog::open(p);
    }
    if let Some(p) = args.iter().position(|a| a == "--record").and_then(|i| args.get(i + 1)) {
        // save every device's traffic, for replay tests (see replay.rs)
        let _ = replay::record_to(std::path::Path::new(p));
    }
    let view = args.iter().position(|a| a == "--view").and_then(|i| args.get(i + 1)).cloned();
    ui::run(args.iter().any(|a| a == "--tray"), view);
}
