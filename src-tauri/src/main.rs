// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Uninstall-only cleanup (`--volt-cleanup <install folder>`), run by the
    // NSIS uninstaller before it deletes the app. Must exit before any GUI
    // or Tauri state starts; see `cleanup.rs`.
    let args: Vec<String> = std::env::args().collect();
    if volt_lib::cleanup::handle(&args) {
        return;
    }
    volt_lib::run()
}
