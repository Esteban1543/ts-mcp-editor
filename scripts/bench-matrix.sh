#!/usr/bin/env bash
# Matriz de benchmarks — Fase 3 del plan de rendimiento.
# Por cada TAMAÑO {m,l}: reset del fixture → seed → recuperación del enrolamiento;
# luego por cada RATE {4,10,20} × LATENCIA {0,100}: configura rate+netem y corre
# bench (suite completa) con --label rate<N>-lat<M>-size<S>. El CSV acumula.
#
# La latencia se aplica SOLO al UDP del bot (scripts/netem.sh); el rate vive en
# .bench-data/bot-edicion/profiles.toml (un restart del mcp lo recarga); el
# tamaño se siembra UNA vez por tamaño (los datos persisten entre rates/lats).
#
# Uso: scripts/bench-matrix.sh [--sizes m,l] [--rates 4,10,20] [--lats 0,100] \
#                              [--repeats 3] [--keep-bank]
# Log: .bench-data/matrix.log
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BENCH_DIR="$ROOT/.bench-data"
PROFILES_TOML="$BENCH_DIR/bot-edicion/profiles.toml"
LOG="$BENCH_DIR/matrix.log"
# OJO: el CSV lo escribe el bin DENTRO del contenedor dev (repo = /work):
# ruta RELATIVA al CWD del contenedor, no la absoluta del host.
CSV=".bench-data/results.csv"
DEV=(docker compose -f "$ROOT/dev.compose.yml" run --rm --no-deps dev)
IDLE_SECS=15

SIZES="m,l"; RATES="4,10,20"; LATS="0,100"; REPEATS=3; KEEP_BANK=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --sizes) SIZES="$2"; shift 2 ;;
    --rates) RATES="$2"; shift 2 ;;
    --lats) LATS="$2"; shift 2 ;;
    --repeats) REPEATS="$2"; shift 2 ;;
    --keep-bank) KEEP_BANK=1; shift ;;
    *) echo "arg desconocido: $1" >&2; exit 1 ;;
  esac
done

HTTP_TOKEN="$(grep '^BOT_EDICION_HTTP_TOKEN=' "$ROOT/.env.dev" | cut -d= -f2-)"

log() { printf '[%s] %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$LOG"; }

# ---- helpers --------------------------------------------------------------

# Contraseña del ServerQuery del fixture (se regenera en cada reset).
query_pw() {
  docker compose -f "$ROOT/dev.compose.yml" logs --no-color --no-log-prefix teaspeak 2>/dev/null \
    | grep -aoE 'Password: [A-Za-z0-9]+' | tail -1 | cut -d' ' -f2
}

# Mintea un token para el grupo Server Admin (sgid 9) vía ServerQuery.
mint_editor_token() {
  local pw; pw="$(query_pw)"
  [[ -n "$pw" ]] || { echo "sin password de query" >&2; return 1; }
  "${DEV[@]}" python3 - "$pw" <<'EOF'
import socket, sys, re
s = socket.create_connection(("teaspeak", 10101), timeout=10)
f = s.makefile("rwb")
def until():
    out = ""
    while True:
        line = f.readline().decode(errors="replace")
        if not line or line.startswith("error"):
            return out + line
        out += line
f.readline()
f.write(f"login serveradmin {sys.argv[1]}\n".encode()); f.flush(); until()
f.write(b"use 1\n"); f.flush(); until()
f.write(b"privilegekeyadd tokentype=0 tokenid1=9 tokenid2=0\n"); f.flush()
resp = until()
f.write(b"quit\n"); f.flush()
m = re.search(r"token=([A-Za-z0-9]{20,})", resp)
print(m.group(1) if m else "")
EOF
}

# Una llamada tools/call al MCP del banco (por el host). VERIFICA el
# resultado: falla (exit != 0) si la respuesta trae isError=true — sin esto
# una recuperación fallida pasa en silencio (incidente matriz 2026-11-29).
mcp_call() {
  local name="$1" args="$2" body
  body="$(curl -s -X POST http://127.0.0.1:8766/mcp \
    -H "Authorization: Bearer $HTTP_TOKEN" -H 'Content-Type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$name\",\"arguments\":$args}}" \
    --max-time 600)" || return 1
  [[ -n "$body" ]] || return 1
  if grep -q '"isError": *true' <<<"$body"; then
    log "    mcp_call $name FALLÓ: $(head -c 300 <<<"$body")"
    return 1
  fi
  return 0
}

# Espera a que el mcp del banco responda HTTP.
wait_mcp() {
  for _ in $(seq 1 240); do
    local c; c="$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:8766/mcp \
      -H 'Content-Type: application/json' -d '{}' --max-time 2 2>/dev/null || true)"
    [[ -n "$c" && "$c" != "000" ]] && return 0
    sleep 1
  done
  return 1
}

# Fija el rate del perfil local y REINICIA el mcp (el serve relee el TOML al
# arrancar: un `up -d` sin cambios de config NO recrea y el rate viejo se
# queda — incidente matriz: rate4 == rate20). El netem se reinicia DESPUÉS
# para re-anclarse al netns NUEVO del mcp (las reglas tc se pierden con el
# netns; el bucle las re-aplica tras cada set_rate).
set_rate() {
  local rate="$1"
  sed -i.bak "s/^rate_limit_cmds_per_sec = .*/rate_limit_cmds_per_sec = $rate/" "$PROFILES_TOML"
  docker compose -f "$ROOT/bench.compose.yml" restart mcp >/dev/null
  docker compose -f "$ROOT/bench.compose.yml" restart netem >/dev/null
  wait_mcp || { log "ERROR: el mcp no volvió tras fijar rate=$rate"; return 1; }
}

# ---- preparación ----------------------------------------------------------

mkdir -p "$BENCH_DIR"
: > "$LOG"

if [[ $KEEP_BANK -eq 0 ]]; then
  # Banco fresco (copia de datos SIN el perfil de producción) + netem off.
  "$ROOT/scripts/netem.sh" off >/dev/null 2>&1 || true
  BOT_EDICION_BENCH_IDLE_SECS=$IDLE_SECS "$ROOT/scripts/bench-up.sh" >>"$LOG" 2>&1
else
  set_rate 4
fi

errores=0
for size in ${SIZES//,/ }; do
  # 1) Reset + seed del tamaño (token T1 = el serveradmin que imprime ts-reset).
  log "=== TAMAÑO $size: reset + seed ==="
  t1="$("$ROOT/scripts/ts-reset.sh")" || { log "ERROR: ts-reset"; errores=$((errores+1)); continue; }
  "${DEV[@]}" env BOT_EDICION_PRIVILEGE_KEY="$t1" \
    cargo run -q -p perf-lab --bin seed -- --size "$size" >>"$LOG" 2>&1 \
    || { log "ERROR: seed --size $size"; errores=$((errores+1)); continue; }

  # 2) Recuperación del editor: token minteado por query + server_connect.
  t2="$(mint_editor_token)"
  if [[ -z "$t2" ]]; then
    log "ERROR: mint del token del editor (size $size)"; errores=$((errores+1)); continue
  fi
  mcp_call server_connect "{\"host\":\"teaspeak\",\"port\":9987,\"privilege_key\":\"$t2\"}" \
    || { log "ERROR: server_connect del editor (size $size)"; errores=$((errores+1)); continue; }
  log "size $size listo (editor re-enrolado)"

  # 3) Combos rate × latencia.
  for rate in ${RATES//,/ }; do
    set_rate "$rate" || { errores=$((errores+1)); continue; }
    for lat in ${LATS//,/ }; do
      if [[ "$lat" == "0" ]]; then
        "$ROOT/scripts/netem.sh" off >/dev/null
      else
        "$ROOT/scripts/netem.sh" "$lat" >/dev/null
      fi
      label="rate${rate}-lat${lat}-size${size^^}"
      log ">>> bench $label (repeats=$REPEATS)"
      if "${DEV[@]}" env BOT_EDICION_HTTP_TOKEN="$HTTP_TOKEN" \
        cargo run -q -p perf-lab --bin bench -- \
          --url http://mcp:8766/mcp --cases full --repeats "$REPEATS" \
          --label "$label" --idle-secs "$IDLE_SECS" --out "$CSV" >>"$LOG" 2>&1
      then
        log "    $label OK"
      else
        log "ERROR: bench $label"; errores=$((errores+1))
      fi
    done
  done

  # 4) Probes una vez por tamaño (rate 4, sin latencia): el desglose lo da
  #    la línea probe_case del binario.
  set_rate 4 || true
  "$ROOT/scripts/netem.sh" off >/dev/null
  label="rate4-lat0-size${size^^}"
  log ">>> bench probes $label"
  if "${DEV[@]}" env BOT_EDICION_HTTP_TOKEN="$HTTP_TOKEN" \
    cargo run -q -p perf-lab --bin bench -- \
      --url http://mcp:8766/mcp --cases b11,b12 --repeats 1 \
      --label "$label" --idle-secs "$IDLE_SECS" --out "$CSV" >>"$LOG" 2>&1
  then
    log "    probes $label OK"
  else
    log "ERROR: bench probes $label"; errores=$((errores+1))
  fi
done

"$ROOT/scripts/netem.sh" off >/dev/null 2>&1 || true
log "=== MATRIZ COMPLETA: $errores error(es) — CSV en $CSV ==="
exit $(( errores > 0 ? 1 : 0 ))
