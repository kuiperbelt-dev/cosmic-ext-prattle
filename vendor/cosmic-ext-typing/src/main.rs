//! `typing`: the service itself. Apps start it, nobody calls it by hand.

fn main() {
    if let Err(e) = cosmic_ext_typing::service::serve() {
        eprintln!("typing: {e}");
        std::process::exit(1);
    }
}
