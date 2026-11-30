#!/usr/bin/env bash
# Siembra ÚNICA del tamaño L + replicación a los 3 carriles (plan v2, Fase 0):
#   1. arranca SOLO el carril l1 (fixture nuevo + mcp);
#   2. seed --size l contra el fixture de l1 (usa el token serveradmin que
#      imprime ts-reset del propio carril);
#   3. re-enrola el editor de l1 (token minteado por query);
#   4. para el fixture de l1 y REPLICA su BD (tar) a l2/l3 (servidor parado =
#      copia fría consistente), junto con el data del bot;
#   5. arranca los 3 carriles y los verifica.
# La replicación arrastral el enrolamiento del editor (mismo UID de identidad
# + misma BD) → l2/l3 quedan operativos sin mintar nada.
# Uso: scripts/lane-seed.sh [--size l] [--lanes l1,l2,l3]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LANES="l1,l2,l3"; SIZE="l"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --size) SIZE="$2"; shift 2 ;;
    --lanes) LANES="$2"; shift 2 ;;
    *) echo "arg desconocido: $1" >&2; exit 1 ;;
  esac
done
IFS=',' read -r -a LANES_A <<<"$LANES"
L1="${LANES_A[0]}"

# 1) Carril sembrador fresco.
"$ROOT/scripts/lane.sh" "$L1" down >/dev/null 2>&1 || true
rm -rf "$ROOT/.bench-data/$L1"
"$ROOT/scripts/lane.sh" "$L1" up --fresh

# 2) Token serveradmin del fixture del carril: sólo lo imprime el PRIMER
#    arranque (en los logs); se extrae igual que scripts/ts-token.sh pero
#    contra el fixture del carril. Guarda admin_token.txt para reuso.
PW_T1_FILE="$ROOT/.bench-data/$L1/teaspeak/admin_token.txt"
T1=""
for _ in $(seq 1 30); do
  T1="$(LANE="$L1" docker compose -f "$ROOT/bench-lane.yml" \
    logs --no-color --no-log-prefix teaspeak 2>/dev/null \
    | tr -d '\r' | sed 's/\x1b\[[0-9;]*[A-Za-z]//g; s/\x1b\[K//g' \
    | awk '/serveradmin token/{getline; for (i = 1; i <= NF; i++) if ($i ~ /^[A-Za-z0-9]{32}$/) {print $i; exit}}' || true)"
  if [[ -n "$T1" ]]; then break; fi
  sleep 2
done
[[ -n "$T1" ]] || { echo "ERROR: el fixture de $L1 no imprimió el token serveradmin" >&2; exit 1; }
mkdir -p "$(dirname "$PW_T1_FILE")"; umask 077; printf '%s\n' "$T1" > "$PW_T1_FILE"

# 3) Seed del tamaño (corre DENTRO del mcp del carril: red del carril).
"$ROOT/scripts/lane.sh" "$L1" exec \
  env BOT_EDICION_PRIVILEGE_KEY="$T1" \
  cargo run -q -p perf-lab --bin seed -- --size "$SIZE" --host teaspeak

# 4) Re-enrolamiento del editor de l1.
T2="$("$ROOT/scripts/lane.sh" "$L1" token)"
[[ -n "$T2" ]] || { echo "ERROR: mint del token del editor" >&2; exit 1; }
"$ROOT/scripts/lane.sh" "$L1" call server_connect \
  "{\"host\":\"teaspeak\",\"port\":9987,\"privilege_key\":\"$T2\"}" >/dev/null
echo "$L1 sembrado (size $SIZE) y editor enrolado"

# 5) Replica a los demás carriles: fixture de l1 PARADO (copia fría de la
#    sqlite) + data del bot replicado con el enrolamiento dentro.
LANE="$L1" docker compose -f "$ROOT/bench-lane.yml" stop teaspeak >/dev/null 2>&1 || true
for L in "${LANES_A[@]:1}"; do
  "$ROOT/scripts/lane.sh" "$L" down >/dev/null 2>&1 || true
  rm -rf "$ROOT/.bench-data/$L"
  mkdir -p "$ROOT/.bench-data/$L"
  cp -a "$ROOT/.bench-data/$L1/teaspeak" "$ROOT/.bench-data/$L/teaspeak"
  cp -a "$ROOT/.bench-data/$L1/bot-edicion" "$ROOT/.bench-data/$L/bot-edicion"
done

# 6) Los 3 carriles arriba (up sin --fresh: los datos ya existen).
for L in "${LANES_A[@]}"; do
  "$ROOT/scripts/lane.sh" "$L" up
done
echo "=== sembrado y replicado a: $LANES ==="
