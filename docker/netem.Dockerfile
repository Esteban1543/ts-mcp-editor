# Sidecar de latencia para el banco de rendimiento (Fase 1 del plan).
# Se une al network namespace del servicio `mcp` de bench.compose.yml
# (network_mode: "service:mcp") con NET_ADMIN para aplicar `tc netem`
# SOLO al tráfico UDP (protocolo 17) que sale del bot hacia el TS: el
# HTTP del benchmark (TCP) no se retrasa, así el wall medido atribuye la
# latencia a la red del TS y no al transporte del propio banco.
# Uso (desde la raíz): scripts/netem.sh <ms>|off
FROM alpine:3.20
RUN apk add --no-cache iproute2
# Sin comando: lo maneja compose (sleep infinity) y las reglas las aplica
# scripts/netem.sh vía `docker compose exec`.
CMD ["sleep", "infinity"]
