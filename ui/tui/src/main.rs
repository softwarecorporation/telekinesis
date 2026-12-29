fn main() {
    if let Err(e) = telekinesis::run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}
