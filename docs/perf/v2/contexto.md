# Fase 4 · T4.1 — Peso del CONTEXTO del modelo (41 tools)

Fecha: 2026-11-30 · MCP local `http://127.0.0.1:8766/mcp` (carril l1), binario nuevo (v1.1.0).
Método: `initialize` + `tools/list` únicamente (sin `tools/call`, el fixture del carril no se tocó).
Todos los tamaños en **bytes UTF-8**. Los JSON se miden en forma compacta (separadores `,`/`:`), que
coincide con el wire format real del servidor (raw file ≈ compacto + envoltorio jsonrpc).

## 1. `initialize`

| Métrica | Bytes |
|---|---|
| Respuesta total (raw) | 5.039 |
| Resultado compacto | 5.005 |
| Campo `instructions` | **4.814** |

## 2. `tools/list`

| Métrica | Valor |
|---|---|
| Respuesta total (raw) | **108.470** |
| Resultado compacto | 108.436 |
| Nº de tools | **41** |
| Suma de los 41 objetos tool (compactos) | 108.328 |

Los objetos `tool` contienen `name`, `description`, `inputSchema`, `outputSchema` y `annotations`
(presente en las tools de solo lectura). Desglose por componente, sumado sobre las 41:

- `inputSchema`: domina en la mayoría; `outputSchema` suma ~24 KB en las tools de lectura.

### Top 10 por tamaño total (name + desc + inSchema + outSchema + annot)

| # | Tool | Total | name | desc | inSchema | outSchema | annot |
|---|---|---|---|---|---|---|---|
| 1 | probe_run | 18.807 | 9 | 2.055 | 14.404 | 2.339 | 0 |
| 2 | server_connect | 6.578 | 14 | 1.444 | 1.947 | 3.173 | 0 |
| 3 | **perm_set_multi** | **6.033** | 14 | 1.296 | 3.248 | 1.475 | 0 |
| 4 | permissions_search | 5.089 | 18 | 349 | 2.492 | 2.208 | 22 |
| 5 | perm_explain | 4.313 | 12 | 512 | 907 | 2.860 | 22 |
| 6 | perm_set | 3.487 | 8 | 467 | 2.145 | 867 | 0 |
| 7 | snapshot_diff | 3.439 | 13 | 401 | 406 | 2.597 | 22 |
| 8 | perm_list | 3.185 | 9 | 282 | 1.339 | 1.533 | 22 |
| 9 | perm_remove | 3.138 | 11 | 440 | 1.819 | 868 | 0 |
| 10 | channel_get | 3.044 | 11 | 174 | 198 | 2.639 | 22 |

Suma del top 10: **57.113 bytes (52,1%** del total tools/list).

## 3. Duplicación EN/ES en descripciones

Las descripciones son "EN: … ES: …" (o "Español:"). Separando por el marcador `ES:`:

| Parte | Bytes | Fracción |
|---|---|---|
| EN (hasta `ES:`) | 8.318 | 48,3% |
| ES (desde `ES:`) | 8.896 | **51,7%** |
| Total descripciones | 17.214 | |

La parte ES duplica ~**51,7%** de los bytes de descripciones (~2.224 tokens aprox. por la regla /4).

## 4. Estimación de TOKENS (aprox. 1 token ≈ 4 bytes)

Regla: bytes/4. Es una aproximación gruesa: el texto EN/ES con tecnicismos suele dar entre /3.5 y /4.5.
Se documenta como orden de magnitud, no como recuento exacto.

| Concepto | Bytes | Tokens (≈ /4) |
|---|---|---|
| `tools/list` (raw) | 108.470 | ≈ 27.118 |
| `instructions` | 4.814 | ≈ 1.204 |
| **Total contexto de turno** | **113.284** | **≈ 28.321** |

## 5. `perm_set_multi` (tool nueva)

| Componente | Bytes |
|---|---|
| name | 14 |
| description | 1.296 |
| inputSchema | 3.248 |
| outputSchema | 1.475 |
| **Total** | **6.033** |

Es la 3ª tool más pesada; ~5,6% de todo tools/list.

## 6. Comparativa con la ronda 1 (40 tools)

| Métrica | Ronda 1 | Ronda 2 (esta) | Delta |
|---|---|---|---|
| Nº tools | 40 | 41 | +1 |
| `tools/list` bytes | 102.481 | 108.470 | **+5.989 (+5,85%)** |
| `instructions` bytes | 4.749 | 4.814 | +65 (+1,4%) |
| Tokens totales (≈) | ≈ 26.808 | ≈ 28.321 | +1.513 (+5,6%) |

El incremento se explica casi por completo por `perm_set_multi` (6.033 B) menos el encaje en la tabla;
los 5.989 B netos son consistentes con esa adición.

## Observaciones para el plan

1. `probe_run` sola pesa 18,8 KB (17% del total), casi todo en su `inputSchema` (14,4 KB, el espejo
   recursivo de `ScenarioAction`/`ScenarioCase` con `oneOf` de 13 variantes).
2. Los `outputSchema` de las tools de lectura suman ~24 KB: candidatas a recorte o esquemas más laxos.
3. La duplicación ES (~52% de las descripciones) es ~2,2 K tokens; externalizarla (o quitarla de
   tools/list) reduciría el contexto en ese orden.

## Script de reproducción

```bash
TOKEN=$(grep '^BOT_EDICION_HTTP_TOKEN=' .env.dev | cut -d= -f2- | tr -d '"')
curl -s -X POST http://127.0.0.1:8766/mcp \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"perf-probe","version":"0"}}}' \
  -o /tmp/opencode/init41.raw
curl -s -X POST http://127.0.0.1:8766/mcp \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
  -o /tmp/opencode/tools41.json
```

```python
# analiza_tools.py — análisis de contexto (initialize + tools/list), 41 tools
import json

def enc(x):  # bytes UTF-8 en forma compacta (como el wire format)
    return len(json.dumps(x, ensure_ascii=False, separators=(',', ':')).encode())

init = json.load(open('/tmp/opencode/init41.raw'))['result']
ins = init.get('instructions', '')
print('init total:', enc(init), '| instructions:', len(ins.encode()))

tl = json.load(open('/tmp/opencode/tools41.json'))['result']
tools = tl['tools']
print('tools/list total:', enc(tl), '| n tools:', len(tools))

rows, en_tot, es_tot = [], 0, 0
for t in tools:
    d = t.get('description', '') or ''
    dsz = len(d.encode())
    idx = d.find('ES:')
    if idx == -1: idx = d.find('Español:')
    if idx >= 0: en_tot += idx; es_tot += dsz - idx
    else:        en_tot += dsz
    out = t.get('outputSchema'); ann = t.get('annotations')
    tot = len(t['name'].encode()) + dsz + enc(t.get('inputSchema', {})) \
        + (enc(out) if out else 0) + (enc(ann) if ann else 0)
    rows.append((tot, t['name'], dsz, enc(t.get('inputSchema', {})),
                 enc(out) if out else 0, enc(ann) if ann else 0))

rows.sort(reverse=True)
print('EN:', en_tot, 'ES:', es_tot, 'fraccion ES:', round(es_tot/(en_tot+es_tot), 3))
for r in rows[:10]:
    print(f'  {r[1]:22s} tot={r[0]:6d} desc={r[2]:5d} in={r[3]:5d} out={r[4]:5d} annot={r[5]}')
print('perm_set_multi:', [r for r in rows if r[1] == 'perm_set_multi'])
print('tokens aprox:', (enc(tl) + len(ins.encode())) // 4)
```
