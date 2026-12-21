mod app;
mod audio;
mod domain;
mod library;

fn main() -> glib::ExitCode {
    app::run()
}
