#!/usr/bin/env bash
# Entrypoint del servidor TeaSpeak dev (tarea 0.0b).
#
# El servidor se ejecuta con CWD=/data: TODO estado mutable (config, sqlite+WAL,
# logs, files, certs, query_ip_*.txt) cae de forma natural en el volumen.
# Los symlinks que crea aquí apuntan SOLO a assets estáticos de solo lectura;
# nunca al revés (un symlink "logs -> /data/logs" hace que el servidor se cuelgue
# en "Setting up logging" porque intenta mkdir() sobre la ruta enlazada).
set -euo pipefail

DATA=/data
TS=/opt/teaspeak

mkdir -p "$DATA/certs"

# Assets estáticos del tarball, visibles desde el CWD del servidor (solo lectura).
for asset in libs providers commanddocs geoloc resources TeaSpeakServer buildVersion.txt; do
    ln -sfn "$TS/$asset" "$DATA/$asset"
done

# Config: copiar la plantilla (TeaWeb off, límites IP altos) solo el primer arranque.
if [ ! -f "$DATA/config.yml" ]; then
    cp "$TS/config.template.yml" "$DATA/config.yml"
fi

# Listas de acceso del ServerQuery: replicar los seeds por defecto del servidor.
if [ ! -e "$DATA/query_ip_blacklist.txt" ]; then
    printf '#A new line separated address blacklist\n#\n#For example if we dont want google:\n8.8.8.8\n' \
        > "$DATA/query_ip_blacklist.txt"
fi
if [ ! -e "$DATA/query_ip_whitelist.txt" ]; then
    printf '#A new line separated address whitelist\n#Every ip have no flood and login attempt limit!\n127.0.0.1/8\n::1\n' \
        > "$DATA/query_ip_whitelist.txt"
fi

# Certificados por defecto del tarball: sembrarlos en /data si aún no existen.
if [ -z "$(ls -A "$DATA/certs" 2>/dev/null || true)" ]; then
    cp -a "$TS/certs.dist/." "$DATA/certs/"
fi

export LD_LIBRARY_PATH="$TS/libs${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
cd "$DATA"
exec ./TeaSpeakServer
