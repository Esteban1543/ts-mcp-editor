# T4.2 — Órdenes con IA real (O1–O4 × 3, carril l1)

> 12 órdenes ejecutadas con `opencode run` (sesiones aisladas: config de
> proyecto con `ts-bot-edicion` DESACTIVADO — verificado con sonda — y solo
> `bot-edicion-local` en 127.0.0.1:8766). Wall medido por orden + tiempo de
> tools reconstruido de `perf.jsonl` por ventanas de tiempo exactas.
> Modelo: el del usuario (con razonamiento). Datos crudos:
> `docs/perf/raw/o-orders.tsv`.

## Resultado por orden (medianas)

| Orden | Wall | Tools | **Modelo** | Llamadas | ¿Qué hizo? |
|---|---|---|---|---|---|
| O1 topic de un canal | 49 s | 1,7 s | **47 s** | 5-6 | connection_status → channel_list → channel_edit → verificar |
| O2 2 perms × 5 grupos | 83 s | 36 s | ~46 s | 10 | **`perm_set_multi` en las 3 reps** + perm_list×5 de verificación |
| O3 grupo + 3 canales + perms | 206 s | 37-84 s | 93-170 s | 10-16 | flujo completo; rep2/3 detectan lo ya creado y sólo leen |
| O4 pregunta de permisos (probe) | 328 s | 36-80 s | **196-360 s** | 8-12 | flujo rico (audit_query, probe_run, cleanup); rep3: 6 min pensando con 1 llamada |

## Lecturas

1. **El modelo es el 60-95 % del wall de una orden** (47-190 s típico;
   rep3 de O4: 360 s con una sola llamada de 0 ms — turno patológico).
   Razonamiento: 1,5-16,7 K tokens por orden (según complejidad).
2. **`perm_set_multi` se adoptó sola**: el modelo la eligió en las 3
   repeticiones de O2 y en O3 — sin pedírselo. El patrón de 437
   `perm_set` individuales del audit de producción queda obsoleto con la
   tool nueva.
3. El flujo de las instrucciones (status → estado → ejecutar → verificar →
   disconnect) añade ~2 llamadas por orden: es correcto pero suma turnos.
4. La verificación pos-escritura (perm_list×N) es costumbre del modelo:
   en O2 son 5 llamadas de verificación (~6 s). Barata, pero son turnos.
5. **Tokens de contexto real**: una pregunta trivial consumió 5.845 tokens
   de entrada (las 41 tools) — el contexto fijo es ~6 K tokens (no los
   ~28 K estimados por bytes en la ronda 1: el JSON tokeniza ~19 B/token).
6. Herramientas dominantes dentro del tiempo de tool: `group_list`
   (19 s, 87 cmds de descubrimiento) — optimizable (cache/omitir conteos).

## Implicación para los arreglos

- La palanca D (recortar contexto) vale ~6 K tokens/turno, no ~28 K: el
  ahorro proporcional del wall del modelo es menor de lo estimado, pero
  sigue reduciendo latencia de primer token y coste.
- La palanca mayor del lado del modelo no es el contexto sino el NÚMERO de
  turnos y el nivel de razonamiento: instrucciones más cortas y flows
  guiados (menos pasos prescriptos) o batch de verificación.

## Nota de método

El `session_id` del `perf.jsonl` es efímero por petición (MCP stateless):
las ventanas se reconstruyeron con las marcas de tiempo del log de
corridas (fin − wall). El coste reportado por el proveedor es 0 (plan).
