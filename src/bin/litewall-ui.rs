//! On-demand native controller. All UI state belongs to the main message loop;
//! no renderer resources, background service or persistent UI thread.
#![windows_subsystem = "windows"]
#[path = "ui/library.rs"]
mod library;
#[cfg(windows)]
#[path = "ui/startup.rs"]
mod startup;

#[cfg(windows)]
fn main() {
    app::main()
}

/// The same controller as GTK 4 window on Linux.
#[cfg(not(windows))]
#[path = "ui/gtk.rs"]
mod gtk_app;

#[cfg(not(windows))]
fn main() {
    gtk_app::main()
}

#[cfg(windows)]
#[path = "ui/windows_app.rs"]
mod app;
