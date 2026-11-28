#!/usr/bin/env bash
# Extrae el privilege key de Server Admin que TeaSpeak imprime solo en el
# PRIMER arranque (banner "serveradmin token") y lo guarda en
# ./.data/teaspeak/admin_token.txt (0600). Si ya hay token guardado, lo imprime.
# Uso (desde la raíz del proyecto): scripts/ts-token.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMPOSE=(docker compose -f "$ROOT/compose.dev.yaml")
DATA_DIR="$ROOT/.data/teaspeak"
TOKEN_FILE="$DATA_DIR/admin_token.txt"

mkdir -p "$DATA_DIR"

# Si ya existe, imprimir el guardado (idempotente).
if [[ -s "$TOKEN_FILE" ]]; then
    cat "$TOKEN_FILE"
    exit 0
fi

# Logs del servicio (contenedor actual), sin ANSI del servidor ni prefijo de compose.
logs="$("${COMPOSE[@]}" logs --no-color --no-log-prefix teaspeak 2>/dev/null || true)"

# El token va en la línea siguiente a "serveradmin token:"; p.ej.:
#   The server's serveradmin token:
#          EjemploDeTokenDe32CaracteresXXXX
token="$(printf '%s' "$logs" \
    | tr -d '\r' \
    | sed 's/\x1b\[[0-9;]*[A-Za-z]//g; s/\x1b\[K//g' \
    | awk '/serveradmin token/{getline; for (i = 1; i <= NF; i++) if ($i ~ /^[A-Za-z0-9]{32}$/) {print $i; exit}}')"

if [[ -z "$token" ]]; then
    echo "ERROR: no se encontró ningún serveradmin token en los logs de teaspeak." >&2
    echo "Si el servidor ya arrancó antes sin capturar el token, ejecuta: scripts/ts-reset.sh" >&2
    exit 1
fi

umask 077
printf '%s\n' "$token" > "$TOKEN_FILE"
chmod 0600 "$TOKEN_FILE"
printf '%s\n' "$token"
