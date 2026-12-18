//! `spine`: live spec-elicitation UI and agent CLI. All logic is in the library.

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    std::process::exit(spine_spec::cli::main(&args));
}
