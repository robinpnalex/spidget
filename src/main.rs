#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod app;
mod colors;
mod lyrics;
mod media;
mod render;
mod state;
mod text;
mod window;

fn main() -> anyhow::Result<()> {
    window::run()
}
