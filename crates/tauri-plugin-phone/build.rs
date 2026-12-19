// No JS commands: the app's Rust code calls the Kotlin side directly (see `mobile.rs`).
const COMMANDS: &[&str] = &[];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).android_path("android").build();
}
