//! `ruelle-shell` binary entry point (runs on ARMv7 Kobo hardware or smoke mode).

use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};
use ruelle_shell::{FontPack, Shell};

struct HeadlessBuffer {
    spec: DisplaySpec,
    pixels: Vec<u8>,
    flushes: usize,
}

impl HeadlessBuffer {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
            flushes: 0,
        }
    }
}

impl Display for HeadlessBuffer {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {
        self.flushes += 1;
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("ruelle-shell {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.iter().any(|a| a == "--smoke") {
        let fonts = FontPack::load_default().expect("load system fonts");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut buf = HeadlessBuffer::new(DeviceProfile::ClaraBw);
        shell.render(&mut buf, RefreshMode::Full);
        assert_eq!(buf.flushes, 1);
        println!(
            "ruelle-shell smoke ok ({}x{}, {} flush)",
            buf.spec.width, buf.spec.height, buf.flushes
        );
        return;
    }

    println!(
        "ruelle-shell {} — run via ruelle-sim on desktop, or pass --smoke / --version",
        env!("CARGO_PKG_VERSION")
    );
}
