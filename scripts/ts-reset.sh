#!/usr/bin/env bash
# Reinicio limpio del fixture TeaSpeak local (plan tarea 0.0b):
# para el servicio, borra TODO ./.data/teaspeak, lo vuelve a arrancar, espera a
# que el servidor esté listo y extrae el token NUEVO con ts-token.sh.
# Debe completarse en <60 s una vez construida la imagen.
# Uso (desde la raíz del proyecto): scripts/ts-reset.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMPOSE=(docker compose -f "$ROOT/compose.dev.yaml")
DATA_DIR="$ROOT/.data/teaspeak"

# 1. Parar y eliminar el contenedor (los logs con el token viejo mueren con él).
"${COMPOSE[@]}" stop teaspeak >/dev/null 2>&1 || true
"${COMPOSE[@]}" rm -f teaspeak >/dev/null 2>&1 || true

# 2. Wipe total del estado mutable (D14: todo vive bajo ./.data/teaspeak).
rm -rf "$DATA_DIR"
mkdir -p "$DATA_DIR"

# 3. Arrancar de nuevo (primera instancia => el servidor imprime un token nuevo).
# El progreso de compose va a stderr; el token se imprime por stdout.
"${COMPOSE[@]}" up -d teaspeak >/dev/null 2>/dev/null

# 4. Poll: ts-token.sh extrae el token de los logs y lo guarda; falla (exit 1)
#    mientras el servidor aún no ha creado el virtual server por defecto.
deadline=$((SECONDS + 50))
until token="$("$ROOT/scripts/ts-token.sh" 2>/dev/null)"; do
    if (( SECONDS >= deadline )); then
        echo "ERROR: el servidor no imprimió ningún token en 50 s." >&2
        "${COMPOSE[@]}" logs --tail 40 teaspeak >&2 || true
        exit 1
    fi
    sleep 2
done

printf '%s\n' "$token"
