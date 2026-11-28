//! Auditoría en JSONL por perfil (tarea 3.6 del plan, §4 "Almacenamiento").
//!
//! Cada perfil escribe sus eventos en `audit.jsonl` bajo su directorio
//! (`/data/profiles/<p>/audit.jsonl`): UN evento por línea, JSON serializado
//! en una sola escritura atómica-suficiente bajo `Mutex`, para que la IA
//! (y el comprador) puedan reconstruir qué se hizo, cuándo y con qué
//! resultado. Las rutas de auditoría son la única traza permanente de
//! operaciones, así que NO pueden contener secretos.
//!
//! # Redacción (requisito central)
//!
//! TODO evento pasa por [`redact_value`] (argumentos) y [`redact_command_line`]
//! (comandos crudos enviados al servidor) ANTES de tocar disco, incluso si el
//! caller olvidó hacerlo: `log` redacta por defecto (defensa en profundidad).
//! Cualquier clave sensible (token, password, privilege key, secret, identity
//! export…) ve su VALOR sustituido por `"***"`, sin importar el tipo JSON
//! (string, número o booleano — sin excepciones). El canary test demuestra
//! que un valor-secreto colocado en cualquier posición NUNCA aparece en el
//! fichero escrito.
//!
//! Claves sensibles (comparación case-insensitive): `token`,
//! `privilege_key`, `password`, `client_password`, `key`, `secret`,
//! `master_key`, `identity`, `identity_export`. Además, toda clave cuyo
//! sufijo sea una de esas palabras sensibles (p. ej. `channel_password`)
//! se redacta también: falla hacia el lado seguro.
//!
//! # Esquema de rotación por tamaño
//!
//! Fichero activo = `path` (típicamente `audit.jsonl`); rotados = hermanos
//! `audit-<n>.jsonl` (mismo stem + `.<extensión>`, con `n` = 1 el más
//! reciente). Antes de cada escritura, si la línea NUEVA desbordaría el
//! activo (`len_actual + línea > max_bytes`):
//!
//! 1. se cierra el fichero activo (antes de renombrar, portable),
//! 2. se borra el rotado más viejo (`audit-<keep-1>`),
//! 3. se desplazan los demás (`audit-<n>` → `audit-<n+1>`, de mayor a menor),
//! 4. el activo se renombra a `audit-1.jsonl` y se reabre vacío, y SÓLO
//!    entonces se escribe la línea nueva.
//!
//! Consecuencia: el fichero activo SIEMPRE contiene el evento más reciente
//! y el total de ficheros es SIEMPRE ≤ `keep` (activo + `keep - 1`
//! rotados). Los tamaños por defecto: 10 MiB por fichero activo, 5
//! ficheros retenidos.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Prefijo de redacción escrito en el lugar del secreto.
const REDACTED: &str = "***";

/// Tamaño máximo del fichero activo por defecto: 10 MiB.
const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// Ficheros retenidos por defecto (activo + 4 rotados).
const DEFAULT_KEEP: usize = 5;

/// Claves (exactas, case-insensitive) cuyo VALOR se considera secreto.
const SENSITIVE_KEYS: [&str; 9] = [
    "token",
    "privilege_key",
    "password",
    "client_password",
    "key",
    "secret",
    "master_key",
    "identity",
    "identity_export",
];

/// Sufijos sensibles: una clave que TERMINA en cualquiera de estas palabras
/// (`channel_password`, `virtualserver_password`, `api_token`…) también se
/// redacta. `password` está prohibida por el plan (G2/D18) así que el
/// falso-positivo posible (fail-closed) es preferible a una fuga.
const SENSITIVE_SUFFIXES: [&str; 6] = [
    "token",
    "password",
    "key",
    "secret",
    "identity",
    "identity_export",
];

/// ¿Es esta clave portadora de un secreto? Case-insensitive, exacta o por
/// sufijo (ver [`SENSITIVE_KEYS`] / [`SENSITIVE_SUFFIXES`]).
fn is_sensitive_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    SENSITIVE_KEYS.iter().any(|s| k == *s) || SENSITIVE_SUFFIXES.iter().any(|s| k.ends_with(s))
}

// ------------------------------------------------------------- el evento ----

/// Resultado de la operación auditada.
///
/// `Ok` se serializa como la cadena `"Ok"`; `Err` como
/// `{"Err": {"code": …, "message": …}}` (claves en inglés).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AuditOutcome {
    /// La operación terminó bien.
    Ok,
    /// Falló: código del error (p. ej. `1281`, `blocked:G1`) y mensaje.
    Err { code: String, message: String },
}

/// Un evento de auditoría: UNA operación pedida por una sesión MCP.
///
/// Los campos `arguments` y `commands` llegan SIN redactar del caller;
/// [`AuditLog::log`] los redacta antes de escribir (ver módulo).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AuditEvent {
    /// Unix seconds (caller lo fija con [`now_unix`]; tests usan fijo).
    pub timestamp: u64,
    /// Nombre del perfil sobre el que se operó.
    pub profile: String,
    /// Sesión MCP que pidió la operación.
    pub session_id: String,
    /// Tool MCP o comando CLI invocado.
    pub tool: String,
    /// Argumentos de la tool (se redactan al escribir).
    pub arguments: serde_json::Value,
    /// Líneas de comando crudas enviadas al servidor (se redactan al escribir).
    pub commands: Vec<String>,
    /// Resultado de la operación.
    pub outcome: AuditOutcome,
    /// `plan_id` si la operación venía de un dry-run confirmado (3.5).
    pub plan_id: Option<String>,
}

// --------------------------------------------------------------- el error ----

/// Error de auditoría (tarea 3.6). `Display` legible para logs del proceso.
#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    /// Fallo de filesystem sobre `path` (crear dirs, escribir, rotar).
    #[error("audit io error on {}: {source}", .path.display())]
    Io {
        /// Fichero involucrado en la operación fallida.
        path: PathBuf,
        /// Causa de sistema.
        #[source]
        source: std::io::Error,
    },
    /// El evento no se pudo (de)serializar a JSON.
    #[error("audit serialization error: {0}")]
    Serde(String),
}

// ----------------------------------------------------------------- helpers ----

/// Unix seconds AHORA (los tests fijan timestamps explícitos en su lugar).
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Redacta `v` EN SITIO: recorrido recursivo de objetos y arrays; toda clave
/// sensible (ver [`is_sensitive_key`]) ve su valor sustituido por `"***"`,
/// SIN importar el tipo del valor (string, número, booleano, null —
/// ciego al tipo). Las claves no sensibles se conservan y sus valores se
/// recorren igualmente (un secreto puede estar anidado dentro).
pub fn redact_value(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_sensitive_key(key) {
                    *val = serde_json::Value::String(REDACTED.to_owned());
                } else {
                    redact_value(val);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_value(item);
            }
        }
        _ => {}
    }
}

/// Redacta UNA línea de comando cruda del protocolo TS3/TeaSpeak.
///
/// El protocolo escapa los espacios reales dentro de un valor (`\s`), así
/// que partir por espacios es seguro. Por cada token con `=`: si la parte
/// clave (antes del primer `=`) es sensible (case-insensitive) se escribe
/// `clave=***`; el resto sale VERBATIM. Además se redacta el estilo
/// `token <valor>`: el valor desnudo tras una palabra `token` aislada.
pub fn redact_command_line(cmd: &str) -> String {
    let tokens: Vec<&str> = cmd.split(' ').collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut redact_next_bare = false;
    for tok in tokens {
        if redact_next_bare && !tok.contains('=') {
            // Valor desnudo tras una palabra `token` aislada.
            out.push(REDACTED.to_owned());
            redact_next_bare = false;
            continue;
        }
        redact_next_bare = false;
        if let Some((key, _)) = tok.split_once('=') {
            if is_sensitive_key(key) {
                out.push(format!("{key}={REDACTED}"));
                continue;
            }
        } else if tok.eq_ignore_ascii_case("token") {
            redact_next_bare = true;
        }
        out.push(tok.to_owned());
    }
    // split(' ') + join(' ') reproduce el original tal cual (los vacíos
    // restauran los espacios dobles).
    out.join(" ")
}

// ------------------------------------------------------------- el fichero ----

/// Nombre del hermano rotado número `n` de `path`:
/// `audit.jsonl` → `audit-1.jsonl` (stem + `-<n>` + extensión).
fn rotated_name(path: &Path, n: u32) -> PathBuf {
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) => path.with_file_name(format!(
            "{}-{n}.{}",
            stem.to_string_lossy(),
            ext.to_string_lossy()
        )),
        (Some(stem), None) => path.with_file_name(format!("{}-{n}", stem.to_string_lossy())),
        // `file_stem` es None sólo en rutas degeneradas (".."): prefijo fijo.
        _ => path.with_file_name(format!("audit-{n}.jsonl")),
    }
}

/// Abre (creándolo) el fichero activo en modo append.
fn open_append(path: &Path) -> Result<File, AuditError> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| AuditError::Io {
            path: path.to_path_buf(),
            source,
        })
}

/// Borra `path` si existe; un `NotFound` concurrente no es error.
fn remove_if_exists(path: &Path) -> Result<(), AuditError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(AuditError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Desplaza los rotados y mueve el activo (ya CERRADO) a `audit-1`.
fn rotate_active(path: &Path, keep: usize) -> Result<(), AuditError> {
    let slots = keep.saturating_sub(1); // rotados retenidos
    if slots == 0 {
        // keep <= 1: no se retiene NINGÚN rotado; el activo se trunca.
        remove_if_exists(path)?;
        return Ok(());
    }
    remove_if_exists(&rotated_name(path, slots as u32))?;
    for n in (1..slots).rev() {
        let from = rotated_name(path, n as u32);
        if !from.exists() {
            continue;
        }
        let to = rotated_name(path, (n + 1) as u32);
        std::fs::rename(&from, &to).map_err(|source| AuditError::Io { path: from, source })?;
    }
    let to = rotated_name(path, 1);
    std::fs::rename(path, &to).map_err(|source| AuditError::Io { path: to, source })?;
    Ok(())
}

/// Log de auditoría JSONL por perfil (`audit.jsonl` + rotados `audit-<n>`).
///
/// Todas las escrituras pasan por un [`Mutex`] y se hacen en UN solo
/// `write_all` de `línea + "\n"`: con escritores concurrentes cada línea
/// queda íntegra (atomicidad suficiente para JSONL; ver test de
/// concurrencia). Tras cada escritura se rota si se superó `max_bytes`.
pub struct AuditLog {
    /// Fichero activo (típicamente `<dir perfil>/audit.jsonl`).
    path: PathBuf,
    /// Umbral de rotación del fichero activo.
    max_bytes: u64,
    /// Máximo de ficheros totales (activo + `keep - 1` rotados).
    keep: usize,
    /// Handle del fichero activo (se reemplaza al rotar).
    inner: Mutex<File>,
}

impl AuditLog {
    /// Abre (creando directorios padre y fichero) con límites por defecto:
    /// 10 MiB por fichero, 5 ficheros.
    pub fn open(path: &Path) -> Result<Self, AuditError> {
        Self::with_limits(path, DEFAULT_MAX_BYTES, DEFAULT_KEEP)
    }

    /// Igual que [`AuditLog::open`] con límites explícitos (tests de rotación).
    pub fn with_limits(path: &Path, max_bytes: u64, keep: usize) -> Result<Self, AuditError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| AuditError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        Ok(Self {
            path: path.to_path_buf(),
            max_bytes,
            keep,
            inner: Mutex::new(open_append(path)?),
        })
    }

    /// Serializa el evento a UNA línea JSON, redactando antes `arguments`
    /// ([`redact_value`]) y `commands` ([`redact_command_line`]) — el caller
    /// NO necesita pre-redactar —, la escribe bajo el Mutex y rota si el
    /// fichero activo superó `max_bytes`.
    pub fn log(&self, event: &AuditEvent) -> Result<(), AuditError> {
        let mut value =
            serde_json::to_value(event).map_err(|e| AuditError::Serde(e.to_string()))?;
        redact_value(&mut value);
        if let Some(serde_json::Value::Array(commands)) = value.get_mut("commands") {
            for cmd in commands.iter_mut() {
                if let serde_json::Value::String(line) = cmd {
                    *line = redact_command_line(line);
                }
            }
        }
        let mut line =
            serde_json::to_string(&value).map_err(|e| AuditError::Serde(e.to_string()))?;
        line.push('\n');

        let mut guard = self.inner.lock().expect("audit log mutex poisoned");
        // Rotación ANTES de escribir si esta línea desbordaría el activo
        // (len_actual + línea > max_bytes): así el fichero activo SIEMPRE
        // contiene el evento más reciente y nunca se rota una línea recién
        // escrita (umbral sobre el tamaño real en disco; std::fs::File no
        // bufferiza en userspace).
        let cur = guard
            .metadata()
            .map_err(|source| AuditError::Io {
                path: self.path.clone(),
                source,
            })?
            .len();
        if cur > 0 && cur + line.len() as u64 > self.max_bytes {
            // Cerrar antes de renombrar (portable): se saca el handle real
            // y se suelta; en su sitio queda la reapertura del fichero
            // (aún lleno: append NO trunca) por si la rotación falla.
            let closed = std::mem::replace(&mut *guard, open_append(&self.path)?);
            drop(closed);
            rotate_active(&self.path, self.keep)?;
            *guard = open_append(&self.path)?;
        }
        let file = &mut *guard;
        file.write_all(line.as_bytes())
            .map_err(|source| AuditError::Io {
                path: self.path.clone(),
                source,
            })?;
        Ok(())
    }
}

// ------------------------------------------------------------------- tests ----

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Contador global para nombres de directorio temporal únicos aunque dos
    /// tests arranquen en el mismo nanosegundo.
    fn temp_counter() -> u64 {
        static COUNTER: OnceLock<AtomicU64> = OnceLock::new();
        COUNTER
            .get_or_init(|| AtomicU64::new(0))
            .fetch_add(1, Ordering::Relaxed)
    }

    /// Directorio temporal único; se borra entero al salir (Drop).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "bed-audit-{tag}-{}-{}-{nanos}",
                std::process::id(),
                temp_counter()
            ));
            std::fs::create_dir_all(&dir).expect("crear temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Evento de prueba con timestamp fijo y outcome Ok.
    fn ok_event(
        session: &str,
        tool: &str,
        arguments: serde_json::Value,
        commands: &[&str],
    ) -> AuditEvent {
        AuditEvent {
            timestamp: 1_700_000_000,
            profile: "local".to_owned(),
            session_id: session.to_owned(),
            tool: tool.to_owned(),
            arguments,
            commands: commands.iter().map(|c| (*c).to_owned()).collect(),
            outcome: AuditOutcome::Ok,
            plan_id: None,
        }
    }

    /// Valor canario: si aparece en el fichero escrito, el test FALLA.
    const CANARY: &str = "CANARY-9f1c";

    /// 1. Redacción de claves: cada tipo de secreto del conjunto exacto →
    ///    `"***"`; claves ajenas intactas (y sus valores recorridos).
    #[test]
    fn redacts_every_sensitive_key_type() {
        let mut v = serde_json::json!({
            "token": CANARY,
            "privilege_key": CANARY,
            "password": CANARY,
            "client_password": CANARY,
            "key": CANARY,
            "secret": CANARY,
            "master_key": CANARY,
            "identity": CANARY,
            "identity_export": "counterV0lv0i4Na1S",
            "cid": 12,
            "name": "[mcp-test] lobby",
        });
        redact_value(&mut v);
        let obj = v.as_object().expect("objeto");
        for key in [
            "token",
            "privilege_key",
            "password",
            "client_password",
            "key",
            "secret",
            "master_key",
            "identity",
            "identity_export",
        ] {
            assert_eq!(obj[key], "***", "clave '{key}' debía redactarse");
        }
        assert_eq!(obj["cid"], 12);
        assert_eq!(obj["name"], "[mcp-test] lobby");
        let dump = v.to_string();
        assert!(!dump.contains(CANARY));
        assert!(
            !dump.contains("counterV"),
            "material de identidad debía salir"
        );
    }

    /// 2. Redacción case-insensitive, anidada, en arrays y CIEGA AL TIPO
    ///    (booleanos/números también se sustituyen por la cadena "***").
    #[test]
    fn redacts_case_insensitive_nested_and_type_blind() {
        let mut v = serde_json::json!({
            "Token": CANARY,
            "PASSWORD": true,
            "Privilege_Key": 42,
            "nested": { "SECRET": CANARY, "deep": [{ "Identity": CANARY }] },
            "channel_password": CANARY,
            "note": "sin secreto",
        });
        redact_value(&mut v);
        assert_eq!(v["Token"], "***");
        assert_eq!(v["PASSWORD"], "***");
        assert_eq!(v["Privilege_Key"], "***");
        assert_eq!(v["nested"]["SECRET"], "***");
        assert_eq!(v["nested"]["deep"][0]["Identity"], "***");
        assert_eq!(v["channel_password"], "***", "sufijo 'password' también");
        assert_eq!(v["note"], "sin secreto");
    }

    /// 3. Líneas de comando: `token=<valor>` con clave sensible → `token=***`;
    ///    el resto del comando sale verbatim.
    #[test]
    fn redacts_command_token_equals() {
        let redacted =
            redact_command_line(&format!("privilegekeyuse token={CANARY} return_code=1"));
        assert_eq!(redacted, "privilegekeyuse token=*** return_code=1");
        assert!(!redacted.contains(CANARY));
    }

    /// 4. `channel_password` (sufijo sensible) se redacta; `name` queda intacto.
    #[test]
    fn redacts_command_channel_password_keeps_name() {
        let redacted = redact_command_line(&format!(
            "channelcreate cid=1 channel_password={CANARY} name=[mcp-test]\\sA"
        ));
        assert_eq!(
            redacted,
            "channelcreate cid=1 channel_password=*** name=[mcp-test]\\sA"
        );
        assert!(!redacted.contains(CANARY));
    }

    /// 5. Estilo `token <valor>` (valor desnudo tras la palabra `token`) y
    ///    `identity=<material>`: ambos redactados.
    #[test]
    fn redacts_bare_token_and_identity() {
        let redacted = redact_command_line(&format!("privilegekeyuse token {CANARY}"));
        assert_eq!(redacted, "privilegekeyuse token ***");
        let redacted = redact_command_line(&format!("clientedit client_identity={CANARY}"));
        assert_eq!(redacted, "clientedit client_identity=***");
    }

    /// 6. Un evento → exactamente UNA línea JSON válida; los campos hacen
    ///    round-trip al reparsearla.
    #[test]
    fn log_writes_one_parseable_line_roundtrip() {
        let tmp = TempDir::new("roundtrip");
        let path = tmp.path().join("audit.jsonl");
        let log = AuditLog::open(&path).expect("open");
        let event = AuditEvent {
            timestamp: 1_700_000_123,
            profile: "principal".to_owned(),
            session_id: "ses-abc".to_owned(),
            tool: "channel_delete".to_owned(),
            arguments: serde_json::json!({ "cid": 7, "reason": "limpieza [mcp-test]" }),
            commands: vec!["channeldelete cid=7".to_owned()],
            outcome: AuditOutcome::Ok,
            plan_id: Some("plan-1".to_owned()),
        };
        log.log(&event).expect("log");

        let raw = std::fs::read_to_string(&path).expect("leer");
        assert!(raw.ends_with('\n'), "la línea termina en \\n");
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 1, "exactamente una línea");

        let parsed: AuditEvent = serde_json::from_str(lines[0]).expect("JSON válido");
        assert_eq!(parsed, event, "round-trip completo del evento");
    }

    /// 7. EL canary test: el canario en TODAS las posiciones sensibles —
    ///    claves de argumentos (nivel y anidadas, incluida dentro de un
    ///    array), claves por sufijo (`channel_password`) y cuatro estilos de
    ///    línea de comando — NUNCA aparece en el fichero escrito. (La
    ///    redacción es POR CLAVE: un valor bajo una clave benigna, p. ej.
    ///    `tokendescription`, se conserva — spec: "Keys not matching are
    ///    kept".)
    #[test]
    fn canary_never_reaches_the_file() {
        let tmp = TempDir::new("canary");
        let path = tmp.path().join("audit.jsonl");
        let log = AuditLog::open(&path).expect("open");
        let event = AuditEvent {
            timestamp: 1_700_000_000,
            profile: "local".to_owned(),
            session_id: "ses-canary".to_owned(),
            tool: "token_create".to_owned(),
            arguments: serde_json::json!({
                "sgid": 6,
                "token": CANARY,
                "password": CANARY,
                "privilege_key": CANARY,
                "nested": { "secret": CANARY, "list": ["ok", { "identity": CANARY }] },
                "flag": true,
            }),
            commands: vec![
                format!("privilegekeyadd token={CANARY} sgid=6"),
                format!("privilegekeyuse token {CANARY}"),
                format!("channelcreate cid=1 channel_password={CANARY} name=A"),
                format!("clientedit client_identity={CANARY}"),
            ],
            outcome: AuditOutcome::Ok,
            plan_id: None,
        };
        log.log(&event).expect("log");

        let raw = std::fs::read_to_string(&path).expect("leer");
        assert!(!raw.contains(CANARY), "¡el canario llegó al fichero! {raw}");
        // Los valores benignos sobreviven: la línea sigue siendo información
        // útil (y JSON válido) tras la redacción.
        for line in raw.lines() {
            let parsed: serde_json::Value = serde_json::from_str(line).expect("línea parseable");
            assert_eq!(parsed["arguments"]["sgid"], 6);
            assert_eq!(parsed["arguments"]["flag"], true);
            assert_eq!(parsed["arguments"]["nested"]["list"][0], "ok");
            assert_eq!(parsed["arguments"]["nested"]["list"][1]["identity"], "***");
        }
    }

    /// 8. Concurrencia: 8 tareas tokio × 25 eventos → 200 líneas, TODAS
    ///    parseables (ninguna entrelazada/corrupta).
    #[test]
    fn concurrent_writes_produce_intact_lines() {
        let tmp = TempDir::new("concurrent");
        let path = tmp.path().join("audit.jsonl");
        let log = std::sync::Arc::new(AuditLog::open(&path).expect("open"));

        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime")
            .block_on(async {
                let mut handles = Vec::new();
                for task in 0..8u32 {
                    let log = log.clone();
                    handles.push(tokio::spawn(async move {
                        for i in 0..25u32 {
                            let event = ok_event(
                                &format!("ses-{task}-{i}"),
                                "perm_set",
                                serde_json::json!({ "permsid": "b_channel_create_temporary", "value": i }),
                                &["clientupdate client_input_muted=0"],
                            );
                            log.log(&event).expect("log concurrente");
                        }
                    }));
                }
                for h in handles {
                    h.await.expect("tarea");
                }
            });

        let raw = std::fs::read_to_string(&path).expect("leer");
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 200, "200 eventos → 200 líneas íntegras");
        let mut sessions = std::collections::BTreeSet::new();
        for line in &lines {
            let parsed: AuditEvent = serde_json::from_str(line).expect("línea parseable");
            sessions.insert(parsed.session_id);
        }
        assert_eq!(sessions.len(), 200, "cada evento conservó su identidad");
    }

    /// 9. Rotación: con `max_bytes` ≈ 1 evento y `keep = 3`, seis eventos
    ///    dejan EXACTAMENTE `keep` ficheros (activo + 2 rotados); el activo
    ///    guarda el último evento y cada rotado se parsea línea a línea.
    #[test]
    fn rotation_keeps_at_most_keep_files() {
        let tmp = TempDir::new("rotation");
        let path = tmp.path().join("audit.jsonl");

        // Tamaño de 1 evento + unos bytes de margen.
        let probe = ok_event("ses-r", "noop", serde_json::json!({ "i": 999 }), &[]);
        let one = serde_json::to_string(&probe).expect("serialize").len() as u64 + 4;
        let log = AuditLog::with_limits(&path, one, 3).expect("open con límites");

        for i in 0..6u32 {
            let event = ok_event(
                &format!("ses-r-{i}"),
                "noop",
                serde_json::json!({ "i": i }),
                &[],
            );
            log.log(&event).expect("log con rotación");
        }

        // Ficheros presentes: activo + audit-1.jsonl + audit-2.jsonl (≤ keep).
        let mut rotated: Vec<PathBuf> = std::fs::read_dir(tmp.path())
            .expect("leer dir")
            .map(|e| e.expect("entrada").path())
            .collect();
        assert_eq!(rotated.len(), 3, "total de ficheros = keep");
        rotated.sort();

        let active = rotated
            .iter()
            .find(|p| p.file_name().unwrap() == "audit.jsonl")
            .expect("activo");
        let r1 = tmp.path().join("audit-1.jsonl");
        let r2 = tmp.path().join("audit-2.jsonl");
        assert!(r1.exists() && r2.exists(), "esquema audit-<n>.jsonl");

        // Activo: el evento más reciente (i = 5).
        let raw = std::fs::read_to_string(active).expect("leer activo");
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 1, "el activo recién rotado tiene 1 evento");
        let last: AuditEvent = serde_json::from_str(lines[0]).expect("parse");
        assert_eq!(last.session_id, "ses-r-5");

        // Rotados: se parsean línea a línea (audit-2 = más viejo).
        for (file, expected) in [(r1, "ses-r-4"), (r2, "ses-r-3")] {
            let raw = std::fs::read_to_string(&file).expect("leer rotado");
            for line in raw.lines() {
                let parsed: AuditEvent = serde_json::from_str(line).expect("parse");
                assert_eq!(parsed.session_id, expected, "orden de rotación");
            }
        }
    }

    /// 10. Abrir sobre un directorio anidado inexistente LO CREA.
    #[test]
    fn open_creates_nested_dirs() {
        let tmp = TempDir::new("mkdirs");
        let path = tmp.path().join("profiles/local/deep/audit.jsonl");
        assert!(!path.exists());
        AuditLog::open(&path).expect("open crea dirs");
        assert!(path.exists(), "el fichero activo quedó creado");
    }

    /// 11. Un outcome `Err` serializa sus claves `code` y `message`.
    #[test]
    fn err_outcome_serializes_code_and_message() {
        let event = AuditEvent {
            timestamp: 1_700_000_000,
            profile: "local".to_owned(),
            session_id: "ses-e".to_owned(),
            tool: "perm_set".to_owned(),
            arguments: serde_json::json!({}),
            commands: vec![],
            outcome: AuditOutcome::Err {
                code: "1281".to_owned(),
                message: "permission denied".to_owned(),
            },
            plan_id: None,
        };
        let v = serde_json::to_value(&event).expect("serialize");
        let outcome = &v["outcome"];
        assert_eq!(outcome["Err"]["code"], "1281");
        assert_eq!(outcome["Err"]["message"], "permission denied");
        // Y round-trip como tipo.
        let back: AuditEvent = serde_json::from_value(v).expect("deserialize");
        assert_eq!(
            back.outcome,
            AuditOutcome::Err {
                code: "1281".to_owned(),
                message: "permission denied".to_owned(),
            }
        );
    }

    /// 12. `now_unix` devuelve segundos razonables de esta época.
    #[test]
    fn now_unix_is_plausible() {
        assert!(now_unix() > 1_700_000_000, "epoch 2023+: {}", now_unix());
    }

    /// 13. `log` redacta AUNQUE el caller envíe el evento sin pre-redactar
    ///     (defensa en profundidad del camino de escritura completo).
    #[test]
    fn log_redacts_defensively() {
        let tmp = TempDir::new("defense");
        let path = tmp.path().join("audit.jsonl");
        let log = AuditLog::open(&path).expect("open");
        let event = ok_event(
            "ses-d",
            "channel_create",
            serde_json::json!({ "password": CANARY, "channel_password": CANARY }),
            &[format!("channelcreate cid=1 channel_password={CANARY}").as_str()],
        );
        log.log(&event).expect("log");
        let raw = std::fs::read_to_string(&path).expect("leer");
        assert!(!raw.contains(CANARY));
        let parsed: AuditEvent = serde_json::from_str(raw.trim_end()).expect("parse");
        assert_eq!(parsed.arguments["password"], "***");
        assert_eq!(
            parsed.commands[0],
            "channelcreate cid=1 channel_password=***"
        );
    }
}
