# Imagen de PRODUCCIÓN del Bot Edicion (tarea 6.1, decisiones D16/D17/D23).
# Multi-stage: el build regenera el fork vendido con `cargo xtask vendor` (D3:
# tarball fijado + SHA-256 + parches, NUNCA se copia el árbol de dev) y compila
# release; el runtime es distroless (sin shell, sin gestor de paquetes).
# En la imagen NO va código del proyecto, NO va vendor/ y NO van datos:
# catálogo y plantillas van embebidos (include_str!) y la identidad/estado
# viven en el volumen /data (D17/D18). Sólo linux/amd64 (D23).
# Build desde el host: `docker compose up --build -d` (compose.yaml de la
# raíz, PRODUCCIÓN) — o directo:
#   docker build -f docker/Dockerfile -t bot-edicion:<ver> .

# --- Etapa 1: toolchain completo (mismo canal que dev para que rustup no
# descargue nada al ver rust-toolchain.toml).
FROM rust:1.100.0-bookworm AS build

# `cargo xtask vendor` shella a curl (descarga del tarball fijado), sha256sum
# (verificación D3), tar y patch (extracción + parches). tar y sha256sum ya
# vienen en la base (essential/coreutils); se listan por claridad junto a los
# que sí se instalan.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        patch curl ca-certificates xz-utils tar \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# El .dockerignore excluye target/ .cache/ .data/ .backups/ dist/ y .env:
# en el contexto no entra NINGÚN dato de desarrollo ni secreto.
COPY . .

# Fork vendido desde cero (D3), idempotente igual que en dev: deja
# vendor/tsclientlib listo para el build de abajo (la descarga del tarball
# ocurre aquí, dentro del build).
RUN cargo run -p xtask -- vendor

# Release SIN --features live: la imagen jamás lleva el código de pruebas en
# vivo. Tres overrides de perfil por CLI (sin tocar el Cargo.toml del
# workspace) para cumplir la aceptancia <50 MB: LTO grueso, un solo
# codegen-unit y tamaño sobre velocidad. PANIC NO se cambia a abort: la
# limpieza garantizada de probes (tarea 4.1) depende de recover/catch_unwind.
# strip (binutils ya está en la base) quita símbolos.
RUN cargo build --release -p bot-edicion \
      --config 'profile.release.lto="fat"' \
      --config 'profile.release.codegen-units=1' \
      --config 'profile.release.opt-level="z"' \
    && strip target/release/bot-edicion

# --- Etapa 2: runtime distroless (sin shell, sin gestor de paquetes).
# DESVIACIÓN MINIMA de D17, con motivo (verificada con readelf + arranque):
# el binario sólo necesita glibc (NEEDED: libm, libc, ld-linux) y libgcc_s
# (rustc la enlaza siempre en el ABI gnu; -static-libgcc NO la quita). La
# imagen cc-debian12 trae además libstdc++6+libgcc1 que no se usan y con ellos
# se pasa de 50 MB; con base-debian12 + la ÚNICA lib que falta (125 KB, copiada
# de la etapa build) queda por debajo. Mismo distroless nonroot, sin shell.
FROM gcr.io/distroless/base-debian12:nonroot

COPY --from=build /lib/x86_64-linux-gnu/libgcc_s.so.1 /lib/x86_64-linux-gnu/libgcc_s.so.1

# Versión de la imagen (ARG opcional: pásala con --build-arg en builds
# manuales); sin ella los builds quedan etiquetados como dev.
ARG BOT_EDICION_VERSION=dev
LABEL org.opencontainers.image.title="bot-edicion" \
      org.opencontainers.image.description="MCP para administrar servidores TeaSpeak como cliente (sin ServerQuery)" \
      org.opencontainers.image.version="${BOT_EDICION_VERSION}" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

COPY --from=build /app/target/release/bot-edicion /bot-edicion

# Estado del bot (D17/D18): el compose de producción (raíz) monta aquí ./.data/bot-edicion. La ENV
# la resuelve data::data_dir(), así que serve/token/health la usan todos sin
# flags extra.
ENV BOT_EDICION_DATA_DIR=/data

# El tag nonroot ya entra como USER 65532; se declara por claridad.
USER nonroot

# HTTP MCP (D2); la voz TeaSpeak es UDP saliente y no se publica.
EXPOSE 8765/tcp

ENTRYPOINT ["/bot-edicion"]
CMD ["serve"]
