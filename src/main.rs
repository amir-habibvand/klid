fn main() {
    if let Err(e) = klid::cli::main() {
        eprintln!("klid: {e:#}");
        std::process::exit(e.downcast_ref::<klid::agent::Refusal>().map_or(1, |r| r.exit_code().into()));
    }
}
