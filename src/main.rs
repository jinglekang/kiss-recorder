#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui_platform::application;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    application().run(kiss_recorder::run_app);
}
