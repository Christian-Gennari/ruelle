# Ruelle dev container: Rust stable, ARMv7 Kobo cross-toolchain, qemu-arm, and fonts.
FROM debian:trixie
ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential pkg-config \
      gcc-arm-linux-gnueabihf libc6-dev-armhf-cross \
      qemu-user \
      fonts-ebgaramond fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal \
      --default-toolchain stable -c rustfmt,clippy \
    && rustup target add arm-unknown-linux-gnueabihf \
    && chmod -R a+rwX /opt/rustup /opt/cargo

RUN echo 'export PATH=/opt/cargo/bin:$PATH' > /etc/profile.d/rust.sh \
    && mkdir -p /opt/cargo/registry /opt/cargo/git \
    && chmod -R a+rwX /opt/cargo

WORKDIR /work
