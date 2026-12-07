.PHONY: fmt clippy test screenshots arm-build arm-smoke gate

fmt:
	dev/run.sh cargo fmt --all -- --check

clippy:
	dev/run.sh cargo clippy --workspace --all-targets -- -D warnings

test:
	dev/run.sh cargo test --workspace

screenshots:
	dev/run.sh dev/screenshot.sh out/screens

arm-build:
	dev/run.sh cargo build --release --target arm-unknown-linux-gnueabihf -p ruelle-shell -p ruelled

arm-smoke: arm-build
	dev/run.sh qemu-arm -L /usr/arm-linux-gnueabihf target/arm-unknown-linux-gnueabihf/release/ruelle-shell --version
	dev/run.sh qemu-arm -L /usr/arm-linux-gnueabihf target/arm-unknown-linux-gnueabihf/release/ruelle-shell --smoke
	dev/run.sh qemu-arm -L /usr/arm-linux-gnueabihf target/arm-unknown-linux-gnueabihf/release/ruelled --version

gate: fmt clippy test screenshots arm-smoke
