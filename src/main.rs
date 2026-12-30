fn main() {
    if let Err(e) = klid::cli::main() {
        eprintln!("klid: {e:#}");
        std::process::exit(1);
    }
}
