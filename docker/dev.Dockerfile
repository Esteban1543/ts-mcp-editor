# Imagen de desarrollo "Bot Edicion" (plan tarea 0.0).
# Todo el toolchain vive aquí; el código se monta en runtime (/work), jamás se copia a la imagen.
# Uso: docker compose -f compose.dev.yaml run --rm dev <cmd>
FROM rust:1.100.0-bookworm

ARG CARGO_DENY_VERSION=0.22.1
ARG CARGO_INSTA_VERSION=1.49.0

# patch: para los parches del fork vendido (FASE 1).
# curl + ca-certificates: descargas de releases y crates.io.
# xz-utils: el tarball de cargo-insta es .tar.xz.
# nodejs (18 en bookworm): npx @modelcontextprotocol/inspector.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        patch curl ca-certificates xz-utils nodejs \
    && rm -rf /var/lib/apt/lists/*

# La base no incluye clippy/rustfmt: los añade rustup (se guardan en RUSTUP_HOME).
RUN rustup component add clippy rustfmt

# cargo-deny y cargo-insta como binarios precompilados (musl, estáticos) para
# evitar `cargo install` (compilaría durante muchos minutos).
# Cada tarball se verifica contra el .sha256 publicado junto al release.
RUN set -eux; \
    arch=x86_64-unknown-linux-musl; \
    \
    curl -fsSL -o /tmp/deny.tar.gz \
        "https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}/cargo-deny-${CARGO_DENY_VERSION}-${arch}.tar.gz"; \
    curl -fsSL -o /tmp/deny.sha256 \
        "https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}/cargo-deny-${CARGO_DENY_VERSION}-${arch}.tar.gz.sha256"; \
    echo "$(awk '{print $1}' /tmp/deny.sha256)  /tmp/deny.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/deny.tar.gz -C /tmp; \
    install -m 0755 "/tmp/cargo-deny-${CARGO_DENY_VERSION}-${arch}/cargo-deny" /usr/local/bin/cargo-deny; \
    rm -rf /tmp/deny.tar.gz /tmp/deny.sha256 "/tmp/cargo-deny-${CARGO_DENY_VERSION}-${arch}"; \
    \
    curl -fsSL -o /tmp/insta.tar.xz \
        "https://github.com/mitsuhiko/insta/releases/download/${CARGO_INSTA_VERSION}/cargo-insta-${arch}.tar.xz"; \
    curl -fsSL -o /tmp/insta.sha256 \
        "https://github.com/mitsuhiko/insta/releases/download/${CARGO_INSTA_VERSION}/cargo-insta-${arch}.tar.xz.sha256"; \
    echo "$(awk '{print $1}' /tmp/insta.sha256)  /tmp/insta.tar.xz" | sha256sum -c -; \
    tar -xJf /tmp/insta.tar.xz -C /tmp; \
    install -m 0755 "/tmp/cargo-insta-${arch}/cargo-insta" /usr/local/bin/cargo-insta; \
    rm -rf /tmp/insta.tar.xz /tmp/insta.sha256 "/tmp/cargo-insta-${arch}"
