# vendor/ — fork de `tsclientlib` (decisión D3)

Este directorio fija el fork de [ReSpeak/tsclientlib](https://github.com/ReSpeak/tsclientlib)
que usa el Bot Edicion para hablar el protocolo TS3/TeaSpeak por UDP.

## Qué es fuente de verdad

- **`VENDOR.lock`**: el commit exacto (`commit`) y su tarball (`url` + `sha256`).
- **`patches/*.patch`**: los cambios sobre el upstream (flag `-teaspeak`,
  versión/plataforma configurables, tolerancia a campos ausentes/orden distinto,
  comandos crudos con `return_code`). **Los parches son la fuente de la verdad**:
  para cambiar el fork, edita o añade un parche aquí.
- **`PATCHES.md`**: documento por parche — propósito, qué ficheros del fork
  toca, evidencia (TeaSpeak / upstream / Fase 0) y riesgo de mantenimiento para
  futuras actualizaciones del commit fijado. Empieza por ahí antes de tocar
  cualquier parche.
- **`NOTICE`**: atribución de terceros (tsclientlib, tsdeclarations, TeaWeb) y
  límites legales del fork (D22). No borrar ni editar sin revisar licencias.

Parches actuales (orden léxico = orden de aplicación): `0001` datos de
tsdeclarations · `0002` handshake pre-3.1 (`initivexpand`) · `0003` flag
`-teaspeak` · `0004` login TeaSpeak · `0005` tolerar comandos s2c desconocidos
· `0006` redactar `token=` en logs · `0007` código de error TeaSpeak 3857 ·
`0008` comandos crudos entrantes · `0009` `extra_msg` en `Error::ConnectTs` ·
`0010` código de error TeaSpeak 530 (join rate limit).
Conductas testables offline viven en
`crates/bed-conn/tests/vendor_compat.rs` (tarea 1.0); lo que exige servidor
está probado en vivo por el spike de Fase 0 (`spikes/phase0/`).

## Qué es generado (NO editar a mano)

- **`tsclientlib/`**: árbol reconstruido por `cargo run -p xtask -- vendor`
  a partir de `VENDOR.lock` + `patches/`. Cada ejecución lo borra y regenera,
  así que **cualquier edición manual se pierde**.

## Flujo de trabajo

1. Editar/añadir `patches/NNNN-descripcion.patch` (orden léxico = orden de aplicación).
2. `cargo run -p xtask -- vendor` — descarga el tarball fijado, verifica el
   SHA-256 contra `VENDOR.lock`, extrae en `vendor/tsclientlib/` y aplica los
   parches con `patch -p1`. Es idempotente: se puede repetir sin efectos
   (el árbol regenerado debe quedar byte-idéntico; vérificalo con
   `find vendor/tsclientlib -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum`
   antes y después, como hace la tarea 1.0).
3. Si se necesita actualizar el upstream: fijar el nuevo `commit`/`url`/`sha256`
   en `VENDOR.lock` (los hashes se obtienen con la API de GitHub + `sha256sum`)
   y regenerar. Antes: relee `PATCHES.md` — cada parche documenta qué re-portar
   y qué re-verificar (el 0001 exige re-capturar los datos del submódulo
   tsdeclarations de la revisión que use el nuevo commit; el 0007 exige
   re-aplicar las filas de error añadidas sobre el CSV nuevo).
4. Tras regenerar: `cargo fmt --all -- --check` (diferencias dentro de `vendor/`
   son estilo upstream preexistente, fuera de alcance),
   `cargo test -p bed-conn --test vendor_compat` y, si se tocó el handshake,
   los spikes live de Fase 0.

## Licencias

Ver `NOTICE` para la atribución completa: `tsclientlib` upstream y los datos
embebidos de `tsdeclarations` son MIT OR Apache-2.0 (compatibles con
`deny.toml`). Respetar D22: no copiar código/textos de TeaWeb (MPL-2.0, solo
consultado como referencia de protocolo, nada copiado) ni de `tsdeclarations`
sin verificar licencias. Los binarios del servidor TeaSpeak son cerrados y
jamás se redistribuyen.
