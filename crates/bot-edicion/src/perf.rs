//! Métricas de rendimiento por petición MCP (Fase 0 del plan de rendimiento).
//!
//! # Piezas (EN)
//!
//! * [`emit`]: publishes ONE `tracing` line with target `perf` (the SAME
//!   target `bed-core` uses for its `capture()` breakdown, so both can be
//!   filtered together with `RUST_LOG=perf=info`); if the env
//!   `BOT_EDICION_PERF_LOG` holds a path, the record is ALSO appended to
//!   that file as one JSON line (JSONL).
//! * [`stats_delta`]: saturating deltas between two `bed_conn::ConnStats`
//!   snapshots taken before/after a request.
//!
//! # Piezas (ES)
//!
//! * [`emit`]: publica UNA línea `tracing` con target `perf` (el MISMO
//!   target que usa el desglose de `capture()` de `bed-core`, para poder
//!   filtrarlas juntas con `RUST_LOG=perf=info`); si la env
//!   `BOT_EDICION_PERF_LOG` contiene una ruta, añade además el registro
//!   como UNA línea JSON al final de ese fichero (JSONL).
//! * [`stats_delta`]: deltas saturados entre dos capturas
//!   `bed_conn::ConnStats` (antes/después de la petición).
//!
//! # Privacidad
//!
//! NUNCA se loguean argumentos de tools, tokens ni material sensible:
//! sólo tamaños (req/resp bytes), nombres de método/tool MCP, el id de
//! sesión MCP (no es secreto: sólo identidad) y contadores de conexión.
//!
//! # Elección de implementación del JSONL
//!
//! Abrir el fichero en modo append EN CADA emisión es deliberado y
//! aceptable: el ritmo es bajo (una línea por petición MCP HTTP) y así cada
//! línea queda en disco aunque el proceso muera justo después. Todos los
//! errores son best-effort (warn y seguimos): las métricas JAMÁS rompen la
//! petición que las origina.

use bed_conn::ConnStats;

/// Env con la ruta del JSONL de métricas (ausente/vacía → sólo `tracing`).
pub(crate) const PERF_LOG_ENV: &str = "BOT_EDICION_PERF_LOG";

/// Cerrojo para tocar `PERF_LOG_ENV` desde los tests (misma receta que
/// `data.rs`): mutar la env no es thread-safe y los tests corren en
/// paralelo. Es un `tokio::sync::Mutex` a propósito: el test in-process de
/// `http_auth` lo sostiene A TRAVÉS de un `await` (un `std::sync::Mutex`
/// ahí es clippy::await_holding_lock), y los tests síncronos de este
/// módulo lo toman con `blocking_lock` (fuera de runtime: parks hasta que
/// el async lo suelte). `OnceLock` porque `Mutex::new` no es `const` en
/// esta versión de tokio.
#[cfg(test)]
pub(crate) fn perf_env_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Una petición MCP medida (Fase 0). Los campos son `pub(crate)` porque lo
/// arma `http_auth::handle_post` (medición alrededor del despacho) y lo
/// consume [`emit`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ToolCallRecord {
    /// Momento de la emisión (ms Unix): el fmt de `tracing` ya estampa su
    /// timestamp, pero el JSONL es texto plano sin cabecera.
    pub(crate) ts_unix_ms: u64,
    /// Id de sesión MCP (16 hex; no es secreto, sólo identidad).
    pub(crate) session_id: String,
    /// Método JSON-RPC ("tools/call", "tools/list", "initialize", …).
    pub(crate) method: String,
    /// Nombre de la tool SOLO cuando el método es `tools/call`; JAMÁS se
    /// copian `arguments` ni ningún otro parámetro.
    pub(crate) tool: Option<String>,
    /// Latencia total de la petición medida en `handle_post` (desde el
    /// parseo del JSON-RPC hasta la serialización de la respuesta).
    pub(crate) wall_ms: u64,
    /// Longitud del cuerpo de la petición (bytes).
    pub(crate) req_bytes: usize,
    /// Longitud del cuerpo de la respuesta (bytes; 0 si no hubo cuerpo).
    pub(crate) resp_bytes: usize,
    /// `true` si la respuesta es un error JSON-RPC de protocolo o un
    /// resultado de tool con `isError == true` (spec MCP).
    pub(crate) is_error: bool,
    /// Deltas de contadores de `ConnStats` antes→después (saturados; 0 si
    /// no hubo captura en AMBOS extremos).
    pub(crate) commands_delta: u64,
    pub(crate) rate_wait_ms_delta: u64,
    pub(crate) net_wait_ms_delta: u64,
    pub(crate) book_refresh_ms_delta: u64,
    pub(crate) floods_delta: u64,
    pub(crate) reconnects_delta: u64,
    /// Rate del limiter al FINAL de la petición (no es un delta).
    pub(crate) current_rate: f64,
    /// `true` si el peek ANTES de la petición no vio conexión viva
    /// (`ProfileManager::current_if_connected` devolvió `None`).
    pub(crate) was_disconnected: bool,
}

/// Deltas saturados de [`ConnStats`] (antes→después). Con las DOS capturas:
/// resta saturada. FRÍA (`antes = None` porque la petición conectó): el
/// snapshot "después" se toma ENTERO (todo ocurrió dentro de la llamada).
/// Si la conexión murió a mitad (`después = `None`): deltas a cero.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct StatsDelta {
    pub(crate) commands: u64,
    pub(crate) rate_wait_ms: u64,
    pub(crate) net_wait_ms: u64,
    pub(crate) book_refresh_ms: u64,
    pub(crate) floods: u64,
    pub(crate) reconnects: u64,
    /// Rate del FINAL de la petición (valor absoluto, no delta).
    pub(crate) current_rate: f64,
}

/// Deltas entre dos capturas (antes/después) con `saturating_sub`: un
/// contador que retrocede (reconexión que reinicia los atómicos) delta 0,
/// nunca underflow.
///
/// Llamada FRÍA (`before = None`, `after = Some`): la conexión se creó
/// DENTRO de esta petición, así que el snapshot "después" es TODO atribuible
/// a la llamada (handshake, catálogo, comandos) — se toma como delta entero
/// (antes implícito a cero). Eso es justo lo que el benchmark necesita para
/// atribuir el coste de conexión. Si la conexión MURIÓ a mitad (`after =
/// None`), deltas a cero: nada medible sobrevivió.
#[must_use]
pub(crate) fn stats_delta(before: Option<ConnStats>, after: Option<ConnStats>) -> StatsDelta {
    // "Antes" implícito a cero cuando la petición conectó ella misma.
    let before = before.unwrap_or_default();
    match after {
        Some(after) => StatsDelta {
            commands: after.commands.saturating_sub(before.commands),
            rate_wait_ms: after.rate_wait_ms.saturating_sub(before.rate_wait_ms),
            net_wait_ms: after.net_wait_ms.saturating_sub(before.net_wait_ms),
            book_refresh_ms: after.book_refresh_ms.saturating_sub(before.book_refresh_ms),
            floods: after.floods.saturating_sub(before.floods),
            reconnects: after.reconnects.saturating_sub(before.reconnects),
            current_rate: after.current_rate,
        },
        None => StatsDelta::default(),
    }
}

/// Reloj del proceso en ms Unix (`0` si el reloj está antes de la época;
/// no puede ocurrir en la práctica).
#[must_use]
pub(crate) fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Publica el registro: (1) UNA línea `tracing` target `perf` con el
/// desglose completo, (2) si `PERF_LOG_ENV` contiene una ruta, el mismo
/// registro como UNA línea JSON al final del fichero. Best-effort: los
/// fallos del JSONL son un warn, jamás un error para la petición.
pub(crate) fn emit(record: &ToolCallRecord) {
    tracing::info!(
        target: "perf",
        ts_unix_ms = record.ts_unix_ms,
        session_id = %record.session_id,
        method = %record.method,
        tool = record.tool.as_deref().unwrap_or(""),
        wall_ms = record.wall_ms,
        req_bytes = record.req_bytes,
        resp_bytes = record.resp_bytes,
        is_error = record.is_error,
        commands_delta = record.commands_delta,
        rate_wait_ms_delta = record.rate_wait_ms_delta,
        net_wait_ms_delta = record.net_wait_ms_delta,
        book_refresh_ms_delta = record.book_refresh_ms_delta,
        floods_delta = record.floods_delta,
        reconnects_delta = record.reconnects_delta,
        current_rate = record.current_rate,
        was_disconnected = record.was_disconnected,
        "tool_call"
    );
    append_jsonl(record);
}

/// Añade el registro como UNA línea JSON al fichero de `PERF_LOG_ENV`
/// (abrir en append en cada emisión: ver la doc del módulo). Sin env o con
/// ruta vacía no hace nada; ruta imposible de abrir → warn y seguimos.
fn append_jsonl(record: &ToolCallRecord) {
    let Ok(raw) = std::env::var(PERF_LOG_ENV) else {
        return;
    };
    let path = raw.trim();
    if path.is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        tracing::warn!(target: "perf", path, "no se pudo abrir el JSONL de métricas (best-effort)");
        return;
    };
    use std::io::Write as _;
    let line = match serde_json::to_string(record) {
        Ok(line) => line,
        Err(error) => {
            tracing::warn!(target: "perf", %error, "serializando la métrica para el JSONL");
            return;
        }
    };
    if let Err(error) = writeln!(file, "{line}") {
        tracing::warn!(target: "perf", %error, "escribiendo el JSONL de métricas");
    }
}

// Tests: delta math, roundtrip serde_json y el JSONL best-effort.
#[cfg(test)]
mod tests {
    use super::*;

    /// Directorio temporal único, borrado al soltarlo.
    struct DirTemporal(std::path::PathBuf);

    impl DirTemporal {
        fn nuevo(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("el reloj avanza")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bot-edicion-perf-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("crear directorio temporal");
            Self(dir)
        }

        fn ruta(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for DirTemporal {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Registro de prueba con valores inventados (sin datos reales).
    fn record_de_prueba() -> ToolCallRecord {
        ToolCallRecord {
            ts_unix_ms: 1_700_000_000_000,
            session_id: "0123456789abcdef".to_owned(),
            method: "tools/call".to_owned(),
            tool: Some("channel_list".to_owned()),
            wall_ms: 42,
            req_bytes: 128,
            resp_bytes: 4096,
            is_error: false,
            commands_delta: 7,
            rate_wait_ms_delta: 3,
            net_wait_ms_delta: 31,
            book_refresh_ms_delta: 0,
            floods_delta: 0,
            reconnects_delta: 0,
            current_rate: 4.5,
            was_disconnected: false,
        }
    }

    #[test]
    fn stats_delta_resta_saturando_cuando_hay_antes_y_despues() {
        let before = ConnStats {
            commands: 10,
            rate_wait_ms: 20,
            net_wait_ms: 100,
            book_refresh_ms: 5,
            floods: 1,
            reconnects: 0,
            current_rate: 8.0,
            bare_error_lines: 0,
        };
        let after = ConnStats {
            commands: 13,
            rate_wait_ms: 21,
            net_wait_ms: 150,
            book_refresh_ms: 5,
            floods: 1,
            reconnects: 1,
            current_rate: 4.0,
            bare_error_lines: 2,
        };
        let delta = stats_delta(Some(before), Some(after));
        assert_eq!(delta.commands, 3);
        assert_eq!(delta.rate_wait_ms, 1);
        assert_eq!(delta.net_wait_ms, 50);
        assert_eq!(delta.book_refresh_ms, 0);
        assert_eq!(delta.floods, 0);
        assert_eq!(delta.reconnects, 1);
        assert!((delta.current_rate - 4.0).abs() < f64::EPSILON);

        // Contador que RETROCEDE (reconexión con atómicos nuevos): satura a
        // 0, nunca hace underflow.
        let reset = ConnStats {
            commands: 1,
            rate_wait_ms: 0,
            net_wait_ms: 10,
            ..before
        };
        let delta = stats_delta(Some(before), Some(reset));
        assert_eq!(delta.commands, 0, "saturating_sub");
        assert_eq!(delta.rate_wait_ms, 0, "saturating_sub");
        assert_eq!(delta.net_wait_ms, 0, "saturating_sub");
    }

    #[test]
    fn stats_delta_sin_par_completo() {
        let stats = ConnStats {
            commands: 5,
            current_rate: 9.0,
            ..ConnStats::default()
        };
        // Llamada FRÍA (sin conexión antes): la conexión nació DENTRO de la
        // petición → el snapshot "después" se atribuye ENTERO a la llamada
        // (handshake, catálogo, comandos): es lo que el benchmark mide.
        let fria = stats_delta(None, Some(stats));
        assert_eq!(fria.commands, 5);
        assert_eq!(fria.current_rate, 9.0);
        // Conexión muerta a mitad de petición: ceros (nada medible sobrevivió).
        assert_eq!(stats_delta(Some(stats), None), StatsDelta::default());
        assert_eq!(stats_delta(None, None), StatsDelta::default());
    }

    #[test]
    fn tool_call_record_roundtrip_serde_json() {
        let record = record_de_prueba();
        let texto = serde_json::to_string(&record).expect("serializar");
        assert!(texto.contains("\"tool\":\"channel_list\""), "{texto}");
        assert!(
            !texto.contains("arguments"),
            "jamás argumentos de tools: {texto}"
        );
        let de_vuelta: ToolCallRecord = serde_json::from_str(&texto).expect("deserializar");
        assert_eq!(de_vuelta, record);

        // tool = None también sobrevive el roundtrip (null en el JSON).
        let mut sin_tool = record_de_prueba();
        sin_tool.tool = None;
        let texto = serde_json::to_string(&sin_tool).expect("serializar");
        assert!(texto.contains("\"tool\":null"), "{texto}");
        let de_vuelta: ToolCallRecord = serde_json::from_str(&texto).expect("deserializar");
        assert_eq!(de_vuelta, sin_tool);
    }

    #[test]
    fn emit_escribe_una_linea_jsonl_por_llamada() {
        let _guard = perf_env_lock().blocking_lock();
        let tmp = DirTemporal::nuevo("jsonl");
        let path = tmp.ruta().join("perf.jsonl");
        let previo = std::env::var(PERF_LOG_ENV).ok();
        unsafe { std::env::set_var(PERF_LOG_ENV, &path) };
        emit(&record_de_prueba());
        emit(&record_de_prueba());
        match previo {
            Some(valor) => unsafe { std::env::set_var(PERF_LOG_ENV, valor) },
            None => unsafe { std::env::remove_var(PERF_LOG_ENV) },
        }

        let contenido = std::fs::read_to_string(&path).expect("el JSONL debe existir");
        let lineas: Vec<&str> = contenido.lines().collect();
        assert_eq!(lineas.len(), 2, "UNA línea por emit: {contenido}");
        let de_vuelta: ToolCallRecord =
            serde_json::from_str(lineas[0]).expect("línea JSONL válida");
        assert_eq!(de_vuelta, record_de_prueba());
    }

    #[test]
    fn emit_sin_env_o_con_ruta_imposible_no_roma_nada() {
        let _guard = perf_env_lock().blocking_lock();
        let previo = std::env::var(PERF_LOG_ENV).ok();
        unsafe { std::env::set_var(PERF_LOG_ENV, "") };
        emit(&record_de_prueba()); // vacía → sin fichero, sin pánico
        unsafe { std::env::set_var(PERF_LOG_ENV, "/no/existe/este/dir/perf.jsonl") };
        emit(&record_de_prueba()); // ruta imposible → warn best-effort
        match previo {
            Some(valor) => unsafe { std::env::set_var(PERF_LOG_ENV, valor) },
            None => unsafe { std::env::remove_var(PERF_LOG_ENV) },
        }
    }
}
