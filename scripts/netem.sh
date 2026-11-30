#!/usr/bin/env bash
# Latencia sintética para el banco de rendimiento (Fase 1 del plan).
# Aplica `tc netem` SOLO al UDP que sale del contenedor mcp hacia el TS
# (el TS3/TeaSpeak habla UDP; el HTTP del bench es TCP y NO se retrasa, para
# no contaminar el wall medido con la latencia del propio banco).
# Uso: scripts/netem.sh <ms>   (p. ej. 100)
#      scripts/netem.sh off    (quita la regla)
# Requiere: bench.compose.yml ARRIBA (scripts/bench-up.sh) y el sidecar netem.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMPOSE=(docker compose -f "$ROOT/bench.compose.yml")

arg="${1:-}"
if [[ -z "$arg" ]]; then
  echo "uso: $0 <ms>|off" >&2
  exit 1
fi

# qdisc prio de 4 bandas: la banda 4 lleva netem y SOLO recibe el UDP
# (protocol 17); el resto (TCP del HTTP) va sin retraso por la banda 1.
apply() {
  local delay_ms="$1"
  "${COMPOSE[@]}" exec -T netem sh -c "
    set -e
    tc qdisc replace dev eth0 root handle 1: prio bands 4
    tc qdisc replace dev eth0 parent 1:4 handle 40: netem delay ${delay_ms}ms
    tc filter replace dev eth0 protocol ip parent 1:0 prio 4 u32 \
      match ip protocol 17 0xff flowid 1:4
    tc qdisc show dev eth0
  "
}

if [[ "$arg" == "off" ]]; then
  "${COMPOSE[@]}" exec -T netem sh -c "tc qdisc del dev eth0 root 2>/dev/null || true; tc qdisc show dev eth0"
  echo "netem OFF"
elif [[ "$arg" =~ ^[0-9]+$ ]]; then
  apply "$arg"
  echo "netem ON: ${arg} ms de delay en el UDP del mcp (salida hacia el TS)"
else
  echo "uso: $0 <ms>|off (recibí: '$arg')" >&2
  exit 1
fi
