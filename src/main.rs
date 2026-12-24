mod app;
mod audio;
mod domain;
mod eq;
mod library;
mod ui;

fn main() -> glib::ExitCode {
    app::run()
}
