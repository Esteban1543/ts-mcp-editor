#!/usr/bin/env bash
# Mando único de un carril de laboratorio (plan v2). Uso:
#   scripts/lane.sh l1 up [--fresh]     # arranca fixture+mcp+netem
#   scripts/lane.sh l1 down | ps
#   scripts/lane.sh l1 restart-mcp [RATE]  # fija rate y reinicia (relee TOML)
#   scripts/lane.sh l1 exec <cmd…>      # corre un comando en el mcp del carril
#   scripts/lane.sh l1 logs [svc]
#   scripts/lane.sh l1 netem <ms>|off   # latencia del UDP bot→fixture
#   scripts/lane.sh l1 url              # imprime la URL del MCP (host)
#   scripts/lane.sh l1 call <tool> <json>  # tools/call verificado (isError)
#   scripts/lane.sh l1 token            # mintea T2 (editor) vía ServerQuery
# Regla fija: el copiado de datos ELIMINA el perfil `principal` (producción).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LANE="${1:?uso: lane.sh <l1|l2|l3> <comando> [args]}"; shift
CMD="${1:-}"; shift || true

case "$LANE" in
  l1) HOST_PORT=8766 ;;
  l2) HOST_PORT=8767 ;;
  l3) HOST_PORT=8768 ;;
  *) echo "carril desconocido: $LANE (l1|l2|l3)" >&2; exit 1 ;;
esac

DATA="$ROOT/.bench-data/$LANE"
COMPOSE=(docker compose -f "$ROOT/bench-lane.yml")
HTTP_TOKEN="$(grep '^BOT_EDICION_HTTP_TOKEN=' "$ROOT/.env.dev" | cut -d= -f2-)"
URL="http://127.0.0.1:$HOST_PORT/mcp"

# Datos del carril: copia FRESCA de .data/bot-edicion SIN el perfil de
# producción (misma receta que bench-up.sh de la ronda 1). La identidad es
# la misma de siempre (cldbid enrolado vive en la BD del FIXTURE).
prepare_data() {
  [[ -d "$ROOT/.data/bot-edicion" ]] || { echo "ERROR: falta .data/bot-edicion" >&2; exit 1; }
  rm -rf "$DATA/bot-edicion"
  mkdir -p "$DATA"
  cp -a "$ROOT/.data/bot-edicion" "$DATA/bot-edicion"
  awk '
    /^\[profiles\.principal\]$/ { skip = 1; next }
    /^\[/ { skip = 0 }
    skip { next }
    { print }
  ' "$DATA/bot-edicion/profiles.toml" > "$DATA/bot-edicion/profiles.toml.tmp"
  mv "$DATA/bot-edicion/profiles.toml.tmp" "$DATA/bot-edicion/profiles.toml"
}

wait_mcp() {
  for _ in $(seq 1 300); do
    local c; c="$(curl -s -o /dev/null -w '%{http_code}' -X POST "$URL" \
      -H 'Content-Type: application/json' -d '{}' --max-time 2 2>/dev/null || true)"
    [[ -n "$c" && "$c" != "000" ]] && return 0
    sleep 1
  done
  return 1
}

# Contraseña del ServerQuery del fixture DEL CARRIL.
query_pw() {
  "${COMPOSE[@]}" logs --no-color --no-log-prefix teaspeak 2>/dev/null \
    | grep -aoE 'Password: [A-Za-z0-9]+' | tail -1 | cut -d' ' -f2
}

case "$CMD" in
  up)
    FRESH=0; [[ "${1:-}" == "--fresh" ]] && { FRESH=1; shift; }
    [[ $FRESH -eq 1 ]] && prepare_data
    # El directorio del fixture debe existir con el usuario del host ANTES del
    # up: si lo crea Docker, lo hace como ROOT y el fixture (uid 1000) no
    # puede escribir (lección de dev.compose.yml: "mkdir ./.data/teaspeak").
    mkdir -p "$DATA/teaspeak"
    LANE="$LANE" LANE_HOST_PORT=$HOST_PORT "${COMPOSE[@]}" up -d --build >/dev/null
    wait_mcp || { echo "ERROR: el mcp de $LANE no abrió $HOST_PORT" >&2; "${COMPOSE[@]}" logs --tail 30 mcp >&2 || true; exit 1; }
    echo "$LANE ARRIBA en $URL (fixture+mcp+netem)"
    ;;
  down)    LANE="$LANE" "${COMPOSE[@]}" down >/dev/null; echo "$LANE abajo" ;;
  ps)      LANE="$LANE" "${COMPOSE[@]}" ps ;;
  logs)    LANE="$LANE" "${COMPOSE[@]}" logs --tail "${1:-40}" "${2:-}" ;;
  exec)    LANE="$LANE" "${COMPOSE[@]}" exec -T mcp "$@" ;;
  url)     echo "$URL" ;;
  netem)
    # tc sobre el eth0 del mcp (UDP→fixture); igual que ronda 1 pero por carril.
    if [[ "${1:-}" == "off" ]]; then
      LANE="$LANE" "${COMPOSE[@]}" exec -T netem sh -c 'tc qdisc del dev eth0 root 2>/dev/null || true'
      echo "$LANE netem OFF"
    else
      LANE="$LANE" "${COMPOSE[@]}" exec -T netem sh -c "
        set -e
        tc qdisc replace dev eth0 root handle 1: prio bands 4
        tc qdisc replace dev eth0 parent 1:4 handle 40: netem delay ${1}ms
        tc filter replace dev eth0 protocol ip parent 1:0 prio 4 u32 match ip protocol 17 0xff flowid 1:4"
      echo "$LANE netem ON: ${1} ms (UDP del mcp)"
    fi
    ;;
  restart-mcp)
    # Fija el rate y reinicia: serve relee el TOML al arrancar.
    if [[ -n "${1:-}" ]]; then
      sed -i.bak "s/^rate_limit_cmds_per_sec = .*/rate_limit_cmds_per_sec = $1/" "$DATA/bot-edicion/profiles.toml"
    fi
    LANE="$LANE" "${COMPOSE[@]}" restart mcp netem >/dev/null
    wait_mcp || { echo "ERROR: el mcp de $LANE no volvió" >&2; exit 1; }
    echo "$LANE mcp reiniciado (rate=${1:-sin cambio})"
    ;;
  token)
    # Mintea un privilege key para el grupo Server Admin del fixture del carril.
    PW="$(query_pw)"; [[ -n "$PW" ]] || { echo "sin password de query" >&2; exit 1; }
    "${COMPOSE[@]}" exec -T mcp python3 - "$PW" <<'EOF'
import socket, sys, re
s = socket.create_connection(("teaspeak", 10101), timeout=10)
f = s.makefile("rwb")
def until():
    out = ""
    while True:
        line = f.readline().decode(errors="replace")
        if not line or line.startswith("error"): return out + line
        out += line
f.readline()
f.write(f"login serveradmin {sys.argv[1]}\n".encode()); f.flush(); until()
f.write(b"use 1\n"); f.flush(); until()
f.write(b"privilegekeyadd tokentype=0 tokenid1=9 tokenid2=0\n"); f.flush()
resp = until(); f.write(b"quit\n"); f.flush()
m = re.search(r"token=([A-Za-z0-9]{20,})", resp)
print(m.group(1) if m else "")
EOF
    ;;
  call)
    TOOL="${1:?}"; ARGS="${2:-{\}}"
    BODY="$(curl -s -X POST "$URL" -H "Authorization: Bearer $HTTP_TOKEN" \
      -H 'Content-Type: application/json' \
      -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$TOOL\",\"arguments\":$ARGS}}" \
      --max-time 600)"
    if grep -q '"isError": *true' <<<"$BODY"; then
      echo "CALL $TOOL FALLÓ: $(head -c 400 <<<"$BODY")" >&2; exit 1
    fi
    printf '%s\n' "$BODY"
    ;;
  *) echo "uso: lane.sh <l1|l2|l3> up[--fresh]|down|ps|logs|exec|netem|restart-mcp|token|call|url" >&2; exit 1 ;;
esac
