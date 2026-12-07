//! `ruelled` — local daemon for Nostos sync, Wi-Fi radio gating, and device control.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("ruelled {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let seeds = ruelle_protocol::TopicKindDto::built_in_seeds();
    println!(
        "ruelled {} ready ({} Nostos topic kinds configured, Wi-Fi gated off)",
        env!("CARGO_PKG_VERSION"),
        seeds.len()
    );
}
