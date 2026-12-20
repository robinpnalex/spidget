#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod winit_host;

pub fn run() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::run()
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        winit_host::run()
    }
}
