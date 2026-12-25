use std::process::ExitCode;

fn main() -> ExitCode {
    app::services::memory::return_large_blocks();
    app::configure().run()
}
