// Desktop entry point, for working on the UI with `cargo tauri dev`. Health Connect calls fail
// there; the Android build starts from `rpg_mobile_lib::run` instead.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    rpg_mobile_lib::run()
}
