.PHONY: dictionary fmt clippy test screenshots arm-build arm-smoke dev-agent-pkg kobo-package kobo-deploy kobo-shot kobo-logs kobo-hil-smoke gate

fmt:
	dev/run.sh cargo fmt --all -- --check

clippy:
	dev/run.sh cargo clippy --workspace --all-targets -- -D warnings

test:
	dev/run.sh cargo test --workspace

screenshots:
	dev/run.sh dev/screenshot.sh out/screens

arm-build:
	dev/run.sh cargo build --release --target armv7-unknown-linux-musleabihf -p ruelle-shell -p ruelled -p ruelle-hil-tool

arm-smoke: arm-build
	dev/run.sh qemu-arm target/armv7-unknown-linux-musleabihf/release/ruelle-shell --version
	dev/run.sh qemu-arm target/armv7-unknown-linux-musleabihf/release/ruelle-shell --smoke
	dev/run.sh qemu-arm target/armv7-unknown-linux-musleabihf/release/ruelled --version
	dev/run.sh qemu-arm target/armv7-unknown-linux-musleabihf/release/ruelle-hil-tool --version

dev-agent-pkg: arm-build
	dev/run.sh kobo/dev-agent/build-dropbear.sh
	kobo/dev-agent/build-dev-agent.sh out/dev-agent

dictionary:
	dev/run.sh scripts/build-dictionary.sh

kobo-package: arm-build dictionary
	dev/run.sh kobo/os-pkg/build-os-pkg.sh out/ruelle-os

kobo-deploy:
	scripts/kobo/deploy.sh

kobo-shot:
	scripts/kobo/screenshot.sh out/kobo/shot.png

kobo-logs:
	scripts/kobo/logs.sh

kobo-hil-smoke:
	scripts/kobo/kobo.sh smoke

gate: fmt clippy test screenshots arm-smoke dev-agent-pkg kobo-package
