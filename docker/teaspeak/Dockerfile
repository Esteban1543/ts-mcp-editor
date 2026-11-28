# Servidor TeaSpeak local para desarrollo (plan D15, tarea 0.0b).
# Binario cerrado descargado en build-time desde el repo oficial; JAMÁS se copia
# a ningún entregable (solo vive dentro de esta imagen dev).
# Estado mutable 100% bajo /data: el binario se ejecuta con CWD=/data y los
# únicos symlinks apuntan a assets estáticos de solo lectura (los symlinks de
# directorios hacia /data NO funcionan: el servidor hace mkdir() y se cuelga
# en la fase de logging; ver docker/teaspeak/NOTES.md).
# Ref: https://github.com/TeaSpeak/TeaDocker (server/debian.Dockerfile).
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

# Versión estable fijada (última 1.5.x del repo oficial; 1.5.3 ya no está publicado).
ARG TEASPEAK_VERSION=1.5.6
ARG TEASPEAK_SHA256=50ddd39e59c075137371ccde4c26c5930b33cc3a326230bd93d442efc57b7c9c

RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl; \
    rm -rf /var/lib/apt/lists/*; \
    \
    mkdir -p /opt/teaspeak; \
    curl -fsSL -o /tmp/teaspeak.tar.gz \
        "https://repo.teaspeak.de/server/linux/amd64_stable/TeaSpeak-${TEASPEAK_VERSION}.tar.gz"; \
    # Verificación dura del tarball contra el SHA-256 fijado arriba.
    echo "${TEASPEAK_SHA256}  /tmp/teaspeak.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/teaspeak.tar.gz -C /opt/teaspeak; \
    rm /tmp/teaspeak.tar.gz; \
    \
    # Scripts wrapper del tarball sin uso (arrancamos el binario directamente).
    rm -f /opt/teaspeak/teastart.sh /opt/teaspeak/teastart_minimal.sh \
          /opt/teaspeak/teastart_autorestart.sh /opt/teaspeak/tealoop.sh \
          /opt/teaspeak/install_music.sh; \
    \
    # Los certificados por defecto se guardan como semilla: certs/ real y mutable
    # la crea el entrypoint bajo /data (el servidor puede renovarlos en runtime).
    mkdir -p /opt/teaspeak/certs.dist; \
    mv /opt/teaspeak/certs/* /opt/teaspeak/certs.dist/; \
    rmdir /opt/teaspeak/certs; \
    \
    chown -R 1000:1000 /opt/teaspeak; \
    # curl/ca-certificates solo hacen falta en build; el runtime es autónomo (libs/ del tarball).
    apt-get purge -y curl ca-certificates; \
    apt-get autoremove -y; \
    rm -rf /var/lib/apt/lists/*

COPY docker/teaspeak/config.template.yml /opt/teaspeak/config.template.yml
COPY docker/teaspeak/entrypoint.sh /opt/teaspeak/entrypoint.sh
RUN chmod 0755 /opt/teaspeak/entrypoint.sh && chown 1000:1000 \
        /opt/teaspeak/config.template.yml /opt/teaspeak/entrypoint.sh

# El binario carga sus propias libssl/libcrypto/sqlite desde libs/ (OpenSSL 1.1).
ENV LD_LIBRARY_PATH=/opt/teaspeak/libs
WORKDIR /opt/teaspeak
USER 1000:1000

# UDP 9987 voz · TCP 10101 ServerQuery (sin uso en este proyecto) · TCP 30303 file transfer.
# TeaWeb (TCP 9987) queda desactivado en config.template.yml, por eso no se expone.
EXPOSE 9987/udp 10101/tcp 30303/tcp

ENTRYPOINT ["/opt/teaspeak/entrypoint.sh"]
