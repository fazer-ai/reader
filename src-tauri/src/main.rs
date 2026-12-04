// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(target_os = "linux")]
    {
        // DMABUF renderer causes crashes on various GPU/display server configurations
        // See: https://github.com/tauri-apps/tauri/issues/9394
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    // Release smoke test: read one sentence headlessly and exit
    // (src-tauri/src/smoke.rs).
    if let Some(code) = fazer_ai_reader_lib::smoke::from_env() {
        std::process::exit(code);
    }

    fazer_ai_reader_lib::run()
}
