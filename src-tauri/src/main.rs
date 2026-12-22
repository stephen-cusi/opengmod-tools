// Prevents additional console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::Write;

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("OpenGMod Tools fatal panic:\n{info}\n");
        let log_path = std::env::temp_dir().join("opengmod-tools-crash.log");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let _ = file.write_all(msg.as_bytes());
        }

        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                MessageBoxW, MB_ICONERROR, MB_OK,
            };
            let body = format!(
                "{msg}\nCrash log: {}\n",
                log_path.display()
            );
            let title_w: Vec<u16> = "OpenGMod Tools - Startup Error"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let body_w: Vec<u16> = body
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    body_w.as_ptr(),
                    title_w.as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }));
}

fn main() {
    install_panic_hook();
    opengmod_tools_lib::run()
}
