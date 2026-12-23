# Ruelle dev container: Rust stable, ARMv7 Kobo cross-toolchain, qemu-arm, and fonts.
FROM debian:trixie
ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential pkg-config file binutils \
      qemu-user shellcheck busybox python3 \
      fonts-ebgaramond fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*

# Static ARMv7 hard-float musl cross-toolchain so Kobo binaries have zero host glibc dependency
RUN mkdir -p /opt/cross \
    && curl -sSfL https://musl.cc/armv7l-linux-musleabihf-cross.tgz \
      | tar -xz -C /opt/cross \
    && chmod -R a+rX /opt/cross

ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:/opt/cross/armv7l-linux-musleabihf-cross/bin:$PATH \
    CC_armv7_unknown_linux_musleabihf=armv7l-linux-musleabihf-gcc \
    AR_armv7_unknown_linux_musleabihf=armv7l-linux-musleabihf-ar \
    CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=armv7l-linux-musleabihf-gcc

RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal \
      --default-toolchain stable -c rustfmt,clippy \
    && rustup target add armv7-unknown-linux-musleabihf \
    && chmod -R a+rwX /opt/rustup /opt/cargo

RUN echo 'export PATH=/opt/cargo/bin:/opt/cross/armv7l-linux-musleabihf-cross/bin:$PATH' > /etc/profile.d/rust.sh \
    && mkdir -p /opt/cargo/registry /opt/cargo/git \
    && chmod -R a+rwX /opt/cargo

WORKDIR /work
