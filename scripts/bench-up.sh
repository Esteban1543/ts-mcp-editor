#!/usr/bin/env bash
# Prepara y arranca el BANCO de rendimiento local (Fase 1 del plan):
#   1. fixture `teaspeak` arriba (compose de dev; NO se resetea: el perfil
#      `local` enrolado en .data/bot-edicion debe conservar su Server Admin);
#   2. copia FRESCA de .data/bot-edicion → .bench-data/bot-edicion (con el
#      perfil `principal` —el servidor de PRODUCCIÓN— ELIMINADO de la copia:
#      el banco no puede tocar producción ni por accidente);
#   3. docker compose -f bench.compose.yml up -d (mcp en 127.0.0.1:8766 con
#      TEST MODE + JSONL de métricas, y sidecar netem);
#   4. espera a que el puerto 8766 acepte TCP (el binario compila al arrancar).
#
# Variables opcionales:
#   BOT_EDICION_BENCH_IDLE_SECS  idle del bot (default 60; 0 = desactivado)
#   BOT_EDICION_BENCH_RUST_LOG   filtro RUST_LOG del mcp (default del binario)
#
# Uso: scripts/bench-up.sh [--keep-data]   (--keep-data: NO recopia .bench-data)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="$ROOT/.data/bot-edicion"
DST="$ROOT/.bench-data/bot-edicion"
PORT=8766

keep=0
[[ "${1:-}" == "--keep-data" ]] && keep=1

# 1) fixture arriba (idempotente).
docker compose -f "$ROOT/dev.compose.yml" up -d teaspeak >/dev/null

# 2) copia fresca de los datos (perfil local enrolado + master.key) SIN el
#    perfil de producción. awk salta la sección [profiles.principal] entera.
if [[ $keep -eq 0 ]]; then
  [[ -d "$SRC" ]] || { echo "ERROR: no existe $SRC (enrola primero el perfil local)" >&2; exit 1; }
  rm -rf "$ROOT/.bench-data"
  mkdir -p "$ROOT/.bench-data"
  cp -a "$SRC" "$DST"
  awk '
    /^\[profiles\.principal\]$/ { skip = 1; next }
    /^\[/ { skip = 0 }
    skip { next }
    { print }
  ' "$DST/profiles.toml" > "$DST/profiles.toml.tmp"
  mv "$DST/profiles.toml.tmp" "$DST/profiles.toml"
  echo "datos del banco listos (.bench-data/bot-edicion; perfil principal ELIMINADO)"
fi

# 3) banco arriba. --force-recreate OBLIGATORIO: el paso 2 borra y recopia
#    .bench-data (inode NUEVO); sin recreate, el contenedor seguiría montando
#    el árbol VIEJO desenlazado y vería /bench-data vacío (incidente matriz
#    2026-11-29: identity.age "missing" y tools fallando al instante).
docker compose -f "$ROOT/bench.compose.yml" up -d --build --force-recreate >/dev/null

# 4) espera una RESPUESTA HTTP real (la primera arranque compila el binario:
#    el proxy de docker acepta TCP aunque nada escuche dentro aún; hasta 300 s).
echo "esperando respuesta HTTP en 127.0.0.1:$PORT (compila al arrancar; hasta 300 s)…"
for _ in $(seq 1 300); do
  codigo="$(curl -s -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$PORT/mcp" \
    -H 'Content-Type: application/json' -d '{}' --max-time 2 || true)"
  if [[ -n "$codigo" && "$codigo" != "000" ]]; then
    echo "MCP del banco ARRIBA en http://127.0.0.1:$PORT/mcp (HTTP $codigo a la petición vacía)"
    echo "  token: el de .env.dev (BOT_EDICION_HTTP_TOKEN)"
    echo "  latencia: scripts/netem.sh <ms>|off"
    echo "  logs:     docker compose -f bench.compose.yml logs -f mcp"
    exit 0
  fi
  sleep 1
done
echo "ERROR: el mcp del banco no abrió el puerto $PORT en 300 s" >&2
docker compose -f "$ROOT/bench.compose.yml" logs --tail 50 mcp || true
exit 1
