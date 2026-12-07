.PHONY: fmt clippy test screenshots arm-build arm-smoke dev-agent-pkg kobo-package kobo-deploy kobo-shot kobo-logs kobo-hil-smoke gate

fmt:
	dev/run.sh cargo fmt --all -- --check

clippy:
	dev/run.sh cargo clippy --workspace --all-targets -- -D warnings

test:
	dev/run.sh cargo test --workspace

screenshots:
	dev/run.sh dev/screenshot.sh out/screens

arm-build:
	dev/run.sh cargo build --release --target arm-unknown-linux-gnueabihf -p ruelle-shell -p ruelled -p ruelle-hil-tool

arm-smoke: arm-build
	dev/run.sh qemu-arm -L /usr/arm-linux-gnueabihf target/arm-unknown-linux-gnueabihf/release/ruelle-shell --version
	dev/run.sh qemu-arm -L /usr/arm-linux-gnueabihf target/arm-unknown-linux-gnueabihf/release/ruelle-shell --smoke
	dev/run.sh qemu-arm -L /usr/arm-linux-gnueabihf target/arm-unknown-linux-gnueabihf/release/ruelled --version
	dev/run.sh qemu-arm -L /usr/arm-linux-gnueabihf target/arm-unknown-linux-gnueabihf/release/ruelle-hil-tool --version

dev-agent-pkg: arm-build
	kobo/dev-agent/build-dev-agent.sh out/dev-agent

kobo-package: arm-build
	dev/run.sh kobo/os-pkg/build-os-pkg.sh out/ruelle-os

kobo-deploy:
	kobo/dev-agent/hil.sh deploy

kobo-shot:
	kobo/dev-agent/hil.sh shot out/kobo/shot.png

kobo-logs:
	kobo/dev-agent/hil.sh logs

kobo-hil-smoke:
	kobo/dev-agent/hil.sh smoke

gate: fmt clippy test screenshots arm-smoke dev-agent-pkg kobo-package
