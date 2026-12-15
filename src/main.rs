#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod collector;
mod gpu;
mod history;
mod icons;
mod ops;
mod settings;
mod tools;

fn main() {
    app::run();
}
