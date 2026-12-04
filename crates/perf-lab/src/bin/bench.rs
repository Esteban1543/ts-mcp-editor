//! `bench`: cliente JSON-RPC sobre HTTP/1.1 que ejecuta los casos de
//! benchmark contra el MCP local del Bot Edicion y escribe los resultados
//! en CSV (Fase 1 del plan de rendimiento).
//!
//! EN: one TCP connection per request (`Connection: close`), `Authorization:
//! Bearer` when a token is given, and a hand-rolled HTTP/1.1 response
//! framer that understands `Content-Length`, `Transfer-Encoding: chunked`
//! and close-delimited bodies (the pattern of `e2e_http`, re-implemented
//! here on purpose: the test crate is not importable from a bin).
//!
//! ES: una conexión TCP por petición (`Connection: close`), `Authorization:
//! Bearer` si hay token, y un framer HTTP/1.1 propio que entiende
//! `Content-Length`, `Transfer-Encoding: chunked` y cuerpos delimitados
//! por cierre (el patrón de `e2e_http`, re-implementado a propósito: el
//! crate de tests no es importable desde un bin).
//!
//! # Stateless + fallback de initialize
//!
//! EN: the server accepts stateless POSTs (no `initialize`), exactly like
//! `e2e_http`. As a safety net, if the FIRST call of the run fails with an
//! error that smells of "not initialized", the bench performs ONE
//! `initialize` + `notifications/initialized` handshake and retries the
//! call; the retried (second) measurement is the one recorded.
//!
//! ES: el servidor admite POSTs stateless (sin `initialize`), igual que
//! `e2e_http`. Como red de seguridad, si la PRIMERA llamada de la corrida
//! falla con un error que huele a «not initialized», el bench hace UN
//! `initialize` + `notifications/initialized` y reintenta la llamada; la
//! medición que se registra es la del reintento (la segunda).
//!
//! # Regla de oro — producción prohibida
//!
//! El host de `--url` se valida contra [`perf_lab::guard::LOCAL_HOSTS`]
//! ANTES de abrir cualquier conexión: fuera de esa lista, abort.
//!
//! # Errores NUNCA tiran la corrida
//!
//! Un error de tool (`isError: true`), un HTTP distinto de 200 o un fallo
//! de transporte se registran como `ok=false` CON su `wall_ms` y los
//! primeros 120 caracteres del texto de error en la columna `err` (el
//! setup fallido de b7/b8/b11/b12 sólo marca la fila, no pánicos).
//!
//! # Uso
//!
//! ```text
//! cargo run -p perf-lab --bin bench -- --cases quick --label rate4-lat0-sizeM
//! cargo run -p perf-lab --bin bench -- --cases full --probes --repeats 3
//! cargo run -p perf-lab --bin bench -- --cases fullv2 --label lane-minimal
//! ```

use std::io::{Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use perf_lab::guard::{ensure_local_host, host_from_url};

/// Prefijo de los datos sembrados por `seed` (los casos los referencian).
const PREFIX: &str = "[mcp-test] bench-";
/// URL por defecto del MCP del plan de rendimiento.
const DEFAULT_URL: &str = "http://127.0.0.1:8766/mcp";
/// CSV por defecto (el orquestador acumula corridas con `--label`).
const DEFAULT_OUT: &str = ".bench-data/results.csv";
/// Repeticiones por caso por defecto.
const DEFAULT_REPEATS: usize = 5;
/// Segundos de idle por defecto para b10 (el MCP desconecta tras su idle).
const DEFAULT_IDLE_SECS: u64 = 60;
/// Plazo de LECTURA por petición (probe_run con reintentos puede tardar
/// minutos: 300 s holgado).
const READ_TIMEOUT: Duration = Duration::from_secs(300);
/// Plazo de escritura por petición.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Plazo de ESTABLECIMIENTO de la conexión TCP (MAJOR 2 de la revisión de
/// LAB): `TcpStream::connect` sin timeout puede colgar la corrida minutos
/// si el host no acepta; 15 s holgados para un MCP local/en-LAN.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Cabecera del CSV (columnas del brief + `lane`/`client`/`err` añadidas
/// AL FINAL: los readers por nombre siguen funcionando con los CSV viejos,
/// que mantienen su cabecera original porque el fichero se ACUMULA).
const CSV_HEADER: &str =
    "ts_unix_ms,label,case,repeat,ok,http_status,wall_ms,resp_bytes,lane,client,err";
/// Caracteres máximo del texto de error registrado en la columna `err`.
const ERR_MAX_CHARS: usize = 120;
/// Ráfaga de flood de b19: `channel_get` SEGUIDOS sobre canales distintos.
const FLOOD_BURST_CALLS: usize = 20;

/// Set `quick` (default del `--cases`).
const QUICK_CASES: &[&str] = &["b2", "b3", "b4", "b5", "b6"];
/// Set `full`.
const FULL_CASES: &[&str] = &[
    "b1", "b2", "b3", "b4", "b5", "b6", "b6b", "b7", "b8", "b9", "b10",
];
/// Set `fullv2` = `full` + las medidas de la Fase 0 v2 (`perm_set_multi`,
/// group_delete, perm_remove, token_delete, server_edit). b18 (restore
/// REAL, muta snapshots) y b19 (ráfaga de flood) quedan FUERA: sólo
/// explícitos en `--cases`.
const FULLV2_CASES: &[&str] = &["b13", "b14", "b15", "b16", "b17"];
/// Casos de probes (`--probes`).
const PROBE_CASES: &[&str] = &["b11", "b12"];
/// Todos los casos válidos.
const ALL_CASES: &[&str] = &[
    "b1", "b2", "b3", "b4", "b5", "b6", "b6b", "b7", "b8", "b9", "b10", "b11", "b12", "b13",
    "b13s", "b13l", "b14", "b14c", "b15", "b16", "b17", "b18", "b19",
];
/// Casos "warm": lectura barata del Book; 1 llamada de calentamiento SIN
/// registrar antes del primer repeat (b2 lo pide el brief; b3/b4 son el
/// mismo perfil de lectura — misma decisión, documentada aquí).
const WARM_CASES: &[&str] = &["b2", "b3", "b4"];

// ============================================================================
// Args
// ============================================================================

/// Argumentos del CLI (parse manual: sin dependencias nuevas).
#[derive(Debug, Clone)]
struct Args {
    url: String,
    token: Option<String>,
    cases: String,
    probes: bool,
    repeats: usize,
    label: String,
    out: PathBuf,
    idle_secs: u64,
    host_teaspeak: String,
    help: bool,
}

const BENCH_USAGE: &str = "uso: bench [--url <mcp>] [--token <bearer>|env BOT_EDICION_HTTP_TOKEN] \
     [--cases quick|full|fullv2|b2,b3,…] [--probes] [--repeats <n>] [--label <texto>] \
     [--out <csv>] [--idle-secs <n>] [--host-teaspeak <host>]";

impl Args {
    fn parse(iter: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut args = Self {
            url: DEFAULT_URL.to_owned(),
            token: None,
            cases: "quick".to_owned(),
            probes: false,
            repeats: DEFAULT_REPEATS,
            label: String::new(),
            out: PathBuf::from(DEFAULT_OUT),
            idle_secs: DEFAULT_IDLE_SECS,
            host_teaspeak: "teaspeak".to_owned(),
            help: false,
        };
        let mut it = iter;
        while let Some(flag) = it.next() {
            let mut value =
                |flag: &str| it.next().ok_or_else(|| format!("falta el valor de {flag}"));
            match flag.as_str() {
                "--url" => args.url = value(&flag)?,
                "--token" => args.token = Some(value(&flag)?),
                "--cases" => args.cases = value(&flag)?,
                "--probes" => args.probes = true,
                "--repeats" => {
                    args.repeats = value(&flag)?
                        .parse::<usize>()
                        .map_err(|e| format!("--repeats inválido: {e}"))?;
                }
                "--label" => args.label = value(&flag)?,
                "--out" => args.out = PathBuf::from(value(&flag)?),
                "--idle-secs" => {
                    args.idle_secs = value(&flag)?
                        .parse()
                        .map_err(|e| format!("--idle-secs inválido: {e}"))?;
                }
                "--host-teaspeak" => args.host_teaspeak = value(&flag)?,
                "--help" | "-h" => args.help = true,
                otro => return Err(format!("flag desconocido: {otro}")),
            }
        }
        if args.token.is_none()
            && let Ok(token) = std::env::var("BOT_EDICION_HTTP_TOKEN")
            && !token.trim().is_empty()
        {
            args.token = Some(token);
        }
        if !args.help {
            if args.repeats == 0 {
                return Err("--repeats debe ser >= 1".to_owned());
            }
            // Valida los casos YA (fallar antes de tocar la red).
            resolve_cases(&args.cases, args.probes)?;
        }
        Ok(args)
    }
}

/// Resuelve `--cases` (`quick`/`full`/`fullv2`/lista) + `--probes` →
/// lista de casos en orden, validada. `--probes` AÑADE b11/b12 si no
/// estaban.
fn resolve_cases(spec: &str, probes: bool) -> Result<Vec<String>, String> {
    let mut cases: Vec<String> = match spec.trim() {
        "quick" => QUICK_CASES.iter().map(|s| (*s).to_owned()).collect(),
        "full" => FULL_CASES.iter().map(|s| (*s).to_owned()).collect(),
        "fullv2" => FULL_CASES
            .iter()
            .chain(FULLV2_CASES.iter())
            .map(|s| (*s).to_owned())
            .collect(),
        lista => {
            let mut out = Vec::new();
            for name in lista.split(',') {
                let name = name.trim();
                if name.is_empty() {
                    continue;
                }
                if !ALL_CASES.contains(&name) {
                    return Err(format!(
                        "caso desconocido {name:?}: válidos {ALL_CASES:?} \
                         (o los sets quick|full|fullv2)"
                    ));
                }
                if !out.iter().any(|c| c == name) {
                    out.push(name.to_owned());
                }
            }
            if out.is_empty() {
                return Err(format!("--cases vacío: {lista:?}"));
            }
            out
        }
    };
    if probes {
        for extra in PROBE_CASES {
            if !cases.iter().any(|c| c == extra) {
                cases.push((*extra).to_owned());
            }
        }
    }
    Ok(cases)
}

// ============================================================================
// Framing HTTP/1.1 (Content-Length / chunked / cierre)
// ============================================================================

/// Respuesta HTTP parseada: status, cuerpo (ya de-chunkeado si hacía
/// falta) y el `Mcp-Session-Id` si el server lo mandó (patrón e2e_http).
#[derive(Debug, Clone)]
struct HttpReply {
    status: u16,
    body: Vec<u8>,
    session: Option<String>,
}

/// Posición de la PRIMERA aparición de `needle` en `hay`.
fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Parse de UNA respuesta HTTP/1.1 cruda: status, cabeceras y cuerpo según
/// `Content-Length`, `Transfer-Encoding: chunked` o delimitación por
/// cierre de conexión (la petición envía `Connection: close`, así que el
/// resto del buffer ES el cuerpo).
///
/// # Errors
///
/// `Err` con mensaje claro si la respuesta no es HTTP, las cabeceras no
/// son UTF-8, o el cuerpo queda truncado respecto a lo declarado.
fn parse_http_response(raw: &[u8]) -> Result<HttpReply, String> {
    let header_end = find_sub(raw, b"\r\n\r\n").ok_or_else(|| {
        format!(
            "respuesta no HTTP: {}",
            String::from_utf8_lossy(&raw[..raw.len().min(80)])
        )
    })?;
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| "cabeceras HTTP no UTF-8".to_owned())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("respuesta vacía")?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("línea de status sin código: {status_line:?}"))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut session: Option<String> = None;
    for line in lines {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "content-length" => content_length = value.parse().ok(),
            "transfer-encoding" => {
                chunked = value.to_ascii_lowercase().contains("chunked");
            }
            "mcp-session-id" if !value.is_empty() => session = Some(value.to_owned()),
            _ => {}
        }
    }

    let body = &raw[header_end + 4..];
    let body = if chunked {
        dechunk(body)?
    } else if let Some(len) = content_length {
        if body.len() < len {
            return Err(format!(
                "cuerpo truncado: Content-Length={len}, recibidos {}",
                body.len()
            ));
        }
        body[..len].to_vec()
    } else {
        // Sin Content-Length ni chunked: delimitado por el cierre (el
        // tamaño es TODO lo que llegó).
        body.to_vec()
    };
    Ok(HttpReply {
        status,
        body,
        session,
    })
}

/// De-chunkea un cuerpo `Transfer-Encoding: chunked`: líneas de tamaño en
/// hex (con extensiones tras `;` ignoradas), datos, CRLF; el chunk de
/// tamaño 0 cierra (los trailers finales se ignoran).
///
/// # Errors
///
/// `Err` si falta la línea de tamaño, el hex no parsea o un chunk queda
/// truncado.
fn dechunk(body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let Some(rel) = find_sub(&body[pos..], b"\r\n") else {
            return Err("chunked sin línea de tamaño".to_owned());
        };
        let size_line = std::str::from_utf8(&body[pos..pos + rel])
            .map_err(|_| "tamaño de chunk no UTF-8".to_owned())?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("tamaño de chunk inválido: {size_hex:?}"))?;
        pos += rel + 2;
        if size == 0 {
            break; // último chunk: trailers (si los hay) se ignoran
        }
        if pos + size > body.len() {
            return Err(format!(
                "chunk truncado: declara {size}, quedan {}",
                body.len() - pos
            ));
        }
        out.extend_from_slice(&body[pos..pos + size]);
        pos += size;
        if body[pos..].starts_with(b"\r\n") {
            pos += 2; // CRLF tras los datos del chunk
        }
    }
    Ok(out)
}

// ============================================================================
// Cliente JSON-RPC MCP sobre HTTP
// ============================================================================

/// Cliente MCP: una conexión TCP por petición, Bearer si hay token, y
/// contador de ids JSON-RPC. Re-implementación del patrón `McpHttp` de
/// `e2e_http` (con framing propio y medición).
struct McpHttp {
    host: String,
    port: u16,
    path: String,
    /// Bearer token (NUNCA se loguea).
    token: Option<String>,
    session: Option<String>,
    next_id: u64,
    /// `true` tras el fallback de initialize (sólo una vez por corrida).
    initialized: bool,
}

/// Resultado medido de UNA llamada a una tool: veredicto + métricas.
#[derive(Debug, Clone)]
struct ToolReply {
    /// HTTP 200 + JSON sin `error` + `isError != true`.
    ok: bool,
    /// 0 = fallo de transporte (connect/write/read).
    status: u16,
    wall: Duration,
    resp_bytes: usize,
    /// Salida estructurada (structuredContent o content[0].text JSON).
    result: Option<Value>,
    error: Option<String>,
}

/// Conexión TCP con PLAZO de establecimiento ([`CONNECT_TIMEOUT`]):
/// `TcpStream::connect` sin timeout puede colgar la corrida minutos si el
/// host no acepta la conexión. EN: resolve with `ToSocketAddrs` and try
/// every address with `TcpStream::connect_timeout` (IPv4/IPv6 literals
/// included). ES: resuelve con `ToSocketAddrs` y prueba cada dirección con
/// `TcpStream::connect_timeout`.
///
/// # Errors
///
/// `Err` si la resolución no da direcciones o todas fallan dentro del
/// plazo (el último error de E/S viaja en el mensaje).
fn connect_with_timeout(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolver {host}:{port}: {e}"))?
        .collect();
    let mut last: Option<std::io::Error> = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some(error),
        }
    }
    Err(format!(
        "connect {host}:{port}: {}",
        last.map_or_else(
            || "sin direcciones tras resolver".to_owned(),
            |e| e.to_string()
        )
    ))
}

impl McpHttp {
    /// A partir de `http://host:port/path` (grafías laxas aceptadas).
    fn from_url(url: &str, token: Option<String>) -> Self {
        let rest = url.strip_prefix("http://").unwrap_or(url);
        let (authority, path) = rest.split_once('/').unwrap_or((rest, "mcp"));
        let authority = authority.trim_start_matches('[');
        let (host, port) = match authority.rsplit_once(']') {
            // `[::1]:8766` → IPv6 literal + puerto.
            Some((host, tail)) => (
                host.to_owned(),
                tail.strip_prefix(':')
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(80),
            ),
            None => match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_owned(), p.parse().unwrap_or(80)),
                None => (authority.to_owned(), 80),
            },
        };
        Self {
            host,
            port,
            path: format!("/{path}"),
            token,
            session: None,
            next_id: 1,
            initialized: false,
        }
    }

    /// UNA petición POST (conexión TCP nueva, `Connection: close`).
    fn post(&mut self, body: &str) -> Result<HttpReply, String> {
        let mut stream = connect_with_timeout(&self.host, self.port)?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
        let mut req = format!(
            "POST {} HTTP/1.1\r\nHost: {}:{}\r\n\
             Content-Type: application/json\r\nAccept: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n",
            self.path,
            self.host,
            self.port,
            body.len()
        );
        // El bearer NUNCA se loguea: sólo viaja en la cabecera.
        if let Some(token) = &self.token {
            req.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if let Some(session) = &self.session {
            req.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
        }
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.write_all(body.as_bytes()))
            .map_err(|e| format!("write: {e}"))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("read: {e}"))?;
        let reply = parse_http_response(&raw)?;
        if let Some(session) = reply.session.as_ref() {
            self.session = Some(session.clone());
        }
        Ok(reply)
    }

    /// UNA llamada a una tool, MEDIDA (wall + resp_bytes + status).
    fn call_tool_once(&mut self, name: &str, args: &Value) -> ToolReply {
        let id = self.next_id;
        self.next_id += 1;
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": args}
        })
        .to_string();
        let t0 = Instant::now();
        let posted = self.post(&body);
        let wall = t0.elapsed();
        match posted {
            Err(error) => ToolReply {
                ok: false,
                status: 0,
                wall,
                resp_bytes: 0,
                result: None,
                error: Some(error),
            },
            Ok(reply) => Self::classify(reply, wall, name),
        }
    }

    /// Clasifica una respuesta de `tools/call` (patrón e2e: HTTP 200, JSON
    /// sin `error`, `isError != true`; el resultado sale de
    /// `structuredContent` o de `content[0].text` parseado como JSON).
    fn classify(reply: HttpReply, wall: Duration, what: &str) -> ToolReply {
        let resp_bytes = reply.body.len();
        let status = reply.status;
        if status != 200 {
            return ToolReply {
                ok: false,
                status,
                wall,
                resp_bytes,
                result: None,
                error: Some(format!(
                    "{what} → HTTP {status}: {}",
                    String::from_utf8_lossy(&reply.body)
                )),
            };
        }
        let parsed: Value = match serde_json::from_slice(&reply.body) {
            Ok(v) => v,
            Err(e) => {
                return ToolReply {
                    ok: false,
                    status,
                    wall,
                    resp_bytes,
                    result: None,
                    error: Some(format!("{what} → JSON inválido: {e}")),
                };
            }
        };
        if let Some(err) = parsed.get("error") {
            return ToolReply {
                ok: false,
                status,
                wall,
                resp_bytes,
                result: None,
                error: Some(format!("{what} → error del protocolo: {err}")),
            };
        }
        let Some(result) = parsed.get("result").cloned() else {
            return ToolReply {
                ok: false,
                status,
                wall,
                resp_bytes,
                result: None,
                error: Some(format!("{what} → falta result")),
            };
        };
        if let Some(true) = result.get("isError").and_then(Value::as_bool) {
            // Error de tool: ok=false PERO el wall ya quedó medido.
            let text = result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or("(sin texto)");
            return ToolReply {
                ok: false,
                status,
                wall,
                resp_bytes,
                result: None,
                error: Some(format!("{what} → isError: {text}")),
            };
        }
        let structured = if let Some(sc) = result.get("structuredContent") {
            Some(sc.clone())
        } else {
            result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .and_then(|t| serde_json::from_str(t).ok())
        };
        ToolReply {
            ok: true,
            status,
            wall,
            resp_bytes,
            result: structured,
            error: None,
        }
    }

    /// Llama una tool con el fallback de initialize: si la llamada falla
    /// con un error que huele a «not initialized» y aún no hemos hecho el
    /// handshake, se hace UN `initialize` + `notifications/initialized` y
    /// se reintenta; la medición registrada es la del REINTENTO.
    fn call_tool(&mut self, name: &str, args: &Value) -> ToolReply {
        let mut reply = self.call_tool_once(name, args);
        if !reply.ok
            && !self.initialized
            && reply
                .error
                .as_deref()
                .is_some_and(|e| e.to_lowercase().contains("initial"))
        {
            self.initialize();
            reply = self.call_tool_once(name, args);
        }
        reply
    }

    /// Handshake MCP completo (sólo como fallback del stateless).
    fn initialize(&mut self) -> bool {
        let id = self.next_id;
        self.next_id += 1;
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "perf-lab-bench", "version": "1.1.0"}
            }
        })
        .to_string();
        match self.post(&body) {
            Ok(reply) if reply.status == 200 => {
                self.initialized = true;
                // Notificación de inicializado (best effort, sin id).
                let notify =
                    json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string();
                let _ = self.post(&notify);
                true
            }
            _ => false,
        }
    }
}

// ============================================================================
// Filas de resultados y CSV
// ============================================================================

/// UNA fila del CSV (columnas del brief + `lane`/`client`/`err` añadidas
/// AL FINAL: cabecera retrocompatible con los CSV viejos, que siguen
/// siendo legibles por nombre).
#[derive(Debug, Clone)]
struct Row {
    ts_unix_ms: u64,
    label: String,
    case: String,
    repeat: usize,
    ok: bool,
    http_status: u16,
    wall_ms: u64,
    resp_bytes: usize,
    /// Carril del orquestador (env `LANE`; cadena vacía si no está).
    lane: String,
    /// Hostname corto del contenedor que midió (`hostname -s` portable,
    /// para distinguir carriles en un CSV acumulado).
    client: String,
    /// Primeros [`ERR_MAX_CHARS`] caracteres del texto de error
    /// ("" si la fila fue ok).
    err: String,
}

/// Escapa UN campo CSV (comillas si lleva coma, comillas o saltos; las
/// comillas internas se doblan).
fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

/// Recorta el texto de error a [`ERR_MAX_CHARS`] caracteres (respetando
/// límites de `char`: nunca parte un multibyte por la mitad).
fn clip_err(text: &str) -> String {
    text.chars().take(ERR_MAX_CHARS).collect()
}

/// Primer error no vacío de VARIAS llamadas ("" si todas fueron ok): para
/// las filas combinadas (b1_connect_cold, b6b, b19) se registra el fallo
/// que antes se perdía.
fn first_error<'a>(replies: impl IntoIterator<Item = &'a ToolReply>) -> String {
    replies
        .into_iter()
        .find_map(|reply| reply.error.as_deref())
        .map(clip_err)
        .unwrap_or_default()
}

/// Valor de la columna `lane`: env `LANE` ("" si no está).
fn lane_from_env() -> String {
    std::env::var("LANE").unwrap_or_default()
}

/// Valor de la columna `client`: hostname corto del contenedor (equivalente
/// portable de `hostname -s` sin dependencias nuevas): env `HOSTNAME` o
/// `/etc/hostname`, recortado y sin dominio; "" si nada está disponible.
fn short_hostname() -> String {
    let from_env = std::env::var("HOSTNAME").ok();
    let from_file = std::fs::read_to_string("/etc/hostname").ok();
    from_env
        .or(from_file)
        .and_then(|host| short_of(&host))
        .unwrap_or_default()
}

/// Parte corta de un hostname: recorta espacios y el dominio
/// (`mcp-lane-1.red.local` → `mcp-lane-1`); `None` si queda vacío.
fn short_of(host: &str) -> Option<String> {
    let host = host.trim();
    let short = host.split('.').next().unwrap_or(host);
    (!short.is_empty()).then(|| short.to_owned())
}

impl Row {
    /// Línea CSV (sin `\n` final).
    fn to_csv(&self) -> String {
        format!(
            "{},{},{},{},{},{},{},{},{},{},{}",
            self.ts_unix_ms,
            csv_escape(&self.label),
            csv_escape(&self.case),
            self.repeat,
            if self.ok { "true" } else { "false" },
            self.http_status,
            self.wall_ms,
            self.resp_bytes,
            csv_escape(&self.lane),
            csv_escape(&self.client),
            csv_escape(&self.err)
        )
    }
}

/// Añade filas al CSV: crea directorios, escribe la cabecera SOLO si el
/// fichero es nuevo/vacío (las corridas se ACUMULAN, el `--label` las
/// distingue).
///
/// # Errors
///
/// `std::io::Error` envuelto en contexto.
fn append_rows(path: &Path, rows: &[Row]) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("crear directorio {}: {e}", parent.display()))?;
    }
    let exists = path.metadata().map(|m| m.len() > 0).unwrap_or(false);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("abrir {}: {e}", path.display()))?;
    use std::io::Write as _;
    if !exists {
        writeln!(file, "{CSV_HEADER}").map_err(|e| format!("escribir cabecera: {e}"))?;
    }
    for row in rows {
        writeln!(file, "{}", row.to_csv()).map_err(|e| format!("escribir fila: {e}"))?;
    }
    Ok(())
}

// ============================================================================
// Estadísticas del resumen
// ============================================================================

/// Estadísticas de UN caso (walls de TODAS las filas — los errores también
/// registran wall — más el conteo de ok).
#[derive(Debug, Clone)]
struct CaseStat {
    case: String,
    rows: usize,
    ok: usize,
    min_ms: u64,
    median_ms: f64,
    p90_ms: f64,
    max_ms: u64,
}

/// Mediana de una muestra ORDENADA (par: media de los dos centrales).
fn median(sorted: &[u64]) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 1 {
        sorted[n / 2] as f64
    } else {
        (sorted[n / 2 - 1] as f64 + sorted[n / 2] as f64) / 2.0
    }
}

/// Percentil por rango más cercano sobre una muestra ORDENADA.
fn percentile(sorted: &[u64], p: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    let idx = (p * (n - 1) as f64).round() as usize;
    sorted[idx.min(n - 1)] as f64
}

/// Estadísticas por caso, en el ORDEN de primera aparición de las filas.
fn case_stats(rows: &[Row]) -> Vec<CaseStat> {
    let mut out: Vec<(String, usize, Vec<u64>)> = Vec::new();
    for row in rows {
        match out.iter_mut().find(|(case, _, _)| *case == row.case) {
            Some((_, ok, walls)) => {
                if row.ok {
                    *ok += 1;
                }
                walls.push(row.wall_ms);
            }
            None => out.push((row.case.clone(), usize::from(row.ok), vec![row.wall_ms])),
        }
    }
    out.into_iter()
        .map(|(case, ok, mut walls)| {
            walls.sort_unstable();
            CaseStat {
                case,
                rows: walls.len(),
                ok,
                min_ms: walls.first().copied().unwrap_or(0),
                median_ms: median(&walls),
                p90_ms: percentile(&walls, 0.9),
                max_ms: walls.last().copied().unwrap_or(0),
            }
        })
        .collect()
}

// ============================================================================
// Runner de casos
// ============================================================================

/// Estado de la corrida: cliente MCP, parámetros y filas acumuladas.
struct Bench {
    mcp: McpHttp,
    label: String,
    repeats: usize,
    idle_secs: u64,
    host_teaspeak: String,
    /// Columna `lane` de cada fila (env `LANE`).
    lane: String,
    /// Columna `client` de cada fila (hostname corto).
    client: String,
    rows: Vec<Row>,
    /// Contador global para nombres desechables únicos por corrida
    /// (`[mcp-test] bench-del-<n>` de b8, `bench-delgrp-<n>`/
    /// `bench-delgrpc-<n>` de b14; evita colisiones si un delete medido
    /// falló).
    del_counter: usize,
}

impl Bench {
    /// Registra UNA fila.
    // Los 7 parámetros son exactamente los campos medibles de la fila
    // (lane/client vienen del estado): explícito > struct ad-hoc.
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        case: &str,
        repeat: usize,
        ok: bool,
        status: u16,
        wall: Duration,
        resp_bytes: usize,
        err: &str,
    ) {
        self.rows.push(Row {
            ts_unix_ms: now_unix_ms(),
            label: self.label.clone(),
            case: case.to_owned(),
            repeat,
            ok,
            http_status: status,
            wall_ms: millis(wall),
            resp_bytes,
            lane: self.lane.clone(),
            client: self.client.clone(),
            err: err.to_owned(),
        });
    }

    /// Registra UNA fila desde un `ToolReply` (ok/status/wall/bytes y el
    /// texto de error recortado).
    fn record_reply(&mut self, case: &str, repeat: usize, reply: &ToolReply) {
        self.record(
            case,
            repeat,
            reply.ok,
            reply.status,
            reply.wall,
            reply.resp_bytes,
            &reply.error.as_deref().map(clip_err).unwrap_or_default(),
        );
    }

    /// Patrón de los casos setup+medido (b7/b15/b18): la fila refleja
    /// AMBAS llamadas (ok conjunto), las métricas del MEDIDO y el primer
    /// error disponible (el del setup si falló, si no el del medido).
    fn record_pair(&mut self, case: &str, repeat: usize, setup: &ToolReply, measured: &ToolReply) {
        let err = first_error([setup, measured]);
        self.record(
            case,
            repeat,
            setup.ok && measured.ok,
            measured.status,
            measured.wall,
            measured.resp_bytes,
            &err,
        );
    }

    /// Llama una tool SOLO por su resultado estructurado (descubrimientos,
    /// no medidos).
    fn tool_json(&mut self, name: &str, args: &Value) -> Option<Value> {
        self.mcp.call_tool(name, args).result
    }

    /// Primer canal `[mcp-test] bench-ch-*` de `channel_list` (para b3).
    fn discover_bench_channel(&mut self) -> Option<String> {
        let channels = self
            .tool_json("channel_list", &json!({}))?
            .get("channels")?
            .as_array()?
            .clone();
        channels
            .iter()
            .filter_map(|c| c.get("name").and_then(Value::as_str))
            .find(|name| name.starts_with(&format!("{PREFIX}ch-")))
            .map(str::to_owned)
    }

    /// Primeros N grupos `[mcp-test] bench-grp-*` por id (para b6b).
    fn discover_bench_groups(&mut self, limit: usize) -> Option<Vec<String>> {
        let groups = self
            .tool_json("group_list", &json!({"kind": "server"}))?
            .get("groups")?
            .as_array()?
            .clone();
        let mut bench: Vec<(u64, String)> = groups
            .iter()
            .filter_map(|g| {
                let name = g.get("name").and_then(Value::as_str)?;
                name.starts_with(&format!("{PREFIX}grp-"))
                    .then(|| g.get("id").and_then(Value::as_u64))
                    .flatten()
                    .map(|id| (id, name.to_owned()))
            })
            .collect();
        bench.sort_by_key(|(id, _)| *id);
        Some(
            bench
                .into_iter()
                .take(limit)
                .map(|(_, name)| name)
                .collect(),
        )
    }

    /// Hasta `limit` grupos `[mcp-test] bench-grp-*` por id; sin datos
    /// sembrados, los nombres canónicos (patrón de case_b6b: las llamadas
    /// fallarán con isError → ok=false, sin pánico).
    fn bench_groups_or_canonical(&mut self, limit: usize) -> Vec<String> {
        let mut groups = self.discover_bench_groups(limit).unwrap_or_default();
        if groups.is_empty() {
            groups = (1..=limit).map(|n| format!("{PREFIX}grp-{n:02}")).collect();
        }
        groups
    }

    /// Hasta `limit` canales `[mcp-test] bench-ch-*` por cid, como ruta o
    /// nombre (para b19; incluye los `-sub-`: sirven igual para la ráfaga).
    /// Vacío si el channel_list falla (el caso cae a los nombres canónicos).
    fn discover_bench_channels(&mut self, limit: usize) -> Vec<String> {
        let channels = self
            .tool_json("channel_list", &json!({}))
            .and_then(|v| v.get("channels").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        let mut bench: Vec<(u64, String)> = channels
            .iter()
            .filter_map(|c| {
                let name = c.get("name").and_then(Value::as_str)?;
                if !name.starts_with(&format!("{PREFIX}ch-")) {
                    return None;
                }
                let target = c
                    .get("path")
                    .or_else(|| c.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)?;
                Some((c.get("cid").and_then(Value::as_u64).unwrap_or(0), target))
            })
            .collect();
        bench.sort_by_key(|(cid, _)| *cid);
        bench
            .into_iter()
            .take(limit)
            .map(|(_, target)| target)
            .collect()
    }

    /// Ruta del canal por defecto (`default_channel: true`) para b11.
    fn discover_default_channel(&mut self) -> Option<String> {
        let channels = self
            .tool_json("channel_list", &json!({}))?
            .get("channels")?
            .as_array()?
            .clone();
        channels
            .iter()
            .find(|c| c.get("default_channel").and_then(Value::as_bool) == Some(true))
            .and_then(|c| {
                c.get("path")
                    .or_else(|| c.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
    }

    /// Caso de lectura simple: opcional warm-up SIN registrar + N repeats.
    fn case_read_tool(&mut self, case: &str, tool: &str, args: Value) {
        if WARM_CASES.contains(&case) {
            // 1 llamada de calentamiento (no registrada).
            let _ = self.mcp.call_tool(tool, &args);
        }
        for repeat in 1..=self.repeats {
            let reply = self.mcp.call_tool(tool, &args);
            self.record_reply(case, repeat, &reply);
        }
    }

    /// b1: disconnect → connect → info; registra b1_connect (sólo el
    /// server_connect) y b1_connect_cold (el wall CONJUNTO).
    fn case_b1(&mut self) {
        for repeat in 1..=self.repeats {
            let t0 = Instant::now();
            // El resultado del disconnect se ignora (brief).
            let disc = self.mcp.call_tool("server_disconnect", &json!({}));
            let connect = self.mcp.call_tool(
                "server_connect",
                &json!({"host": self.host_teaspeak.clone(), "port": 9987}),
            );
            let connect_wall = connect.wall;
            let info = self.mcp.call_tool("server_info", &json!({}));
            let total = t0.elapsed();
            let all = [&disc, &connect, &info];
            let ok = connect.ok && info.ok;
            let status = combined_status(all);
            let resp_total: usize = all.iter().map(|r| r.resp_bytes).sum();
            self.record(
                "b1_connect",
                repeat,
                connect.ok,
                connect.status,
                connect_wall,
                connect.resp_bytes,
                &connect.error.as_deref().map(clip_err).unwrap_or_default(),
            );
            self.record(
                "b1_connect_cold",
                repeat,
                ok,
                status,
                total,
                resp_total,
                &first_error(all),
            );
        }
    }

    /// b6b: 14 perm_set (uno por grupo), UNA fila con el wall TOTAL.
    fn case_b6b(&mut self) {
        let groups = self.bench_groups_or_canonical(14);
        for repeat in 1..=self.repeats {
            let t0 = Instant::now();
            let mut replies = Vec::with_capacity(groups.len());
            for group in &groups {
                let reply = self.mcp.call_tool(
                    "perm_set",
                    &json!({
                        "target_type": "server_group",
                        "group": group,
                        "perms": [{"name": "i_channel_join_power", "value": 10}]
                    }),
                );
                replies.push(reply);
            }
            let total = t0.elapsed();
            let ok = replies.iter().all(|r| r.ok);
            let status = combined_status(replies.iter());
            let resp: usize = replies.iter().map(|r| r.resp_bytes).sum();
            let err = first_error(replies.iter());
            self.record("b6b", repeat, ok, status, total, resp, &err);
        }
    }

    /// b7: setup NO registrado (group_add_client re-agrega) + MEDIDO
    /// group_remove_client.
    ///
    /// HIPÓTESIS del fallo histórico de rep1 (matriz rate4-lat0: ok=false
    /// en b7 rep1 de sizeM y sizeL, reps 2-3 ok en las MISMAS condiciones):
    /// el seed deja a `bench-user-001` YA MIEMBRO de `bench-grp-02`
    /// (seed.rs `memberships_for(1, groups, per_client)` asigna
    /// `groups[(1+k) % g]` → grp-02, grp-03, … con per_client 2 y 3), y el
    /// TeaSpeak REAL responde con error a un `servergroupaddclient`
    /// duplicado — el fake, en cambio, es idempotente (`if !contains
    /// { push }`, sin error). Entonces rep1 = setup fallido → ok=false
    /// (el remove medido sí funciona); el remove de rep1 deja al usuario
    /// FUERA del grupo, así que reps 2-3 = add ok + remove ok → true. Es
    /// el único patrón que explica «falla exactamente rep1 y sólo en b7»:
    /// no hay warm-up de b7 (no está en WARM_CASES) ni rate nuevo en rep1
    /// (b6b, justo antes, ya mandó 14 llamadas seguidas con éxito). La
    /// columna `err` nueva confirma/descarta esto en la próxima corrida
    /// sin tocar el caso.
    fn case_b7(&mut self) {
        let group = format!("{PREFIX}grp-02");
        let client = format!("{PREFIX}user-001");
        for repeat in 1..=self.repeats {
            let setup = self.mcp.call_tool(
                "group_add_client",
                &json!({"group": group.clone(), "client": client.clone()}),
            );
            let measured = self.mcp.call_tool(
                "group_remove_client",
                &json!({"client": client.clone(), "group": group.clone()}),
            );
            self.record_pair("b7", repeat, &setup, &measured);
        }
    }

    /// b8: setup NO registrado (channel_create + 3 subcanales) + MEDIDO
    /// channel_delete force.
    fn case_b8(&mut self) {
        for repeat in 1..=self.repeats {
            self.del_counter += 1;
            // Nombre EXACTO del brief: "[mcp-test] bench-del-<n>" (sin el
            // sufijo `ch-` del PREFIX: aquí se compone a mano). El contador
            // es global por corrida para no chocar con deletes fallidos.
            let name = format!("[mcp-test] bench-del-{}", self.del_counter);
            let main = self.mcp.call_tool(
                "channel_create",
                &json!({"name": name.clone(), "permanent": true}),
            );
            let mut setup = vec![main];
            for k in 1..=3 {
                let sub = self.mcp.call_tool(
                    "channel_create",
                    &json!({
                        "name": format!("{name}-sub-{k}"),
                        "parent": name.clone(),
                        "permanent": true
                    }),
                );
                setup.push(sub);
            }
            let measured = self.mcp.call_tool(
                "channel_delete",
                &json!({"channel": name.clone(), "force": true}),
            );
            let ok = setup.iter().all(|r| r.ok) && measured.ok;
            let err = first_error(setup.iter().chain(std::iter::once(&measured)));
            self.record(
                "b8",
                repeat,
                ok,
                measured.status,
                measured.wall,
                measured.resp_bytes,
                &err,
            );
        }
    }

    /// b10: espera idle-secs + 10 SIN actividad y mide el channel_list
    /// (coste de la reconexión por idle).
    fn case_b10(&mut self) {
        for repeat in 1..=self.repeats {
            std::thread::sleep(Duration::from_secs(self.idle_secs.saturating_add(10)));
            let reply = self.mcp.call_tool("channel_list", &json!({}));
            self.record_reply("b10", repeat, &reply);
        }
    }

    /// b11: probe_run con UN caso simple (as_server_groups vacío + JoinChannel
    /// al canal por defecto). Schema exacto de `tools/probes.rs`.
    fn case_b11(&mut self) {
        let path = self.discover_default_channel().unwrap_or_default();
        let args = json!({
            "cases": [{
                "name": "b11",
                "as_server_groups": [],
                "actions": [{"JoinChannel": {"path": path, "password": null}}],
                "expect": "any"
            }],
            "lang": "en"
        });
        for repeat in 1..=self.repeats {
            let reply = self.mcp.call_tool("probe_run", &args);
            self.record_reply("b11", repeat, &reply);
        }
    }

    /// b12: probe_run con target + scratch_group + SetGroupPermission
    /// (patrón del caso "moderador" de tests/probe_scenario_live.rs, sin
    /// sus grupos externos: el scratch lo crea y borra el runner).
    fn case_b12(&mut self) {
        let args = json!({
            "cases": [{
                "name": "b12",
                "as_server_groups": [],
                "target": {"as_server_groups": []},
                "scratch_group": {},
                "actions": [{"SetGroupPermission": {"name": "b_channel_create_temporary", "value": 1}}],
                "expect": "any"
            }],
            "lang": "en"
        });
        for repeat in 1..=self.repeats {
            let reply = self.mcp.call_tool("probe_run", &args);
            self.record_reply("b12", repeat, &reply);
        }
    }

    /// b13/b13s/b13l: UNA llamada `perm_set_multi` con N entradas (una por
    /// grupo `[mcp-test] bench-grp-*`, descubiertos como en b6b):
    /// b13 = 14 fijo · b13s = 1 · b13l = todos los disponibles hasta 100.
    /// EN: ONE measured POST regardless of N — that is the whole point of
    /// the batch tool; wall per CALL + resp_bytes.
    /// ES: un ÚNICO POST medido sea cual sea N — ése es el punto del lote;
    /// wall por LLAMADA + resp_bytes. Si hay menos grupos de los pedidos
    /// (b13l) se mandan los disponibles y se anota por stdout.
    fn case_b13(&mut self, case: &'static str, wanted: usize) {
        let groups = self.bench_groups_or_canonical(wanted);
        if groups.len() < wanted {
            eprintln!(
                "bench: {case}: {} entradas (pedidas {wanted}; se mandan las disponibles)",
                groups.len()
            );
        }
        let entries: Vec<Value> = groups
            .iter()
            .map(|group| {
                json!({
                    "target_type": "server_group",
                    "group": group,
                    "perms": [{"name": "i_channel_join_power", "value": 10}]
                })
            })
            .collect();
        let args = json!({"entries": entries});
        for repeat in 1..=self.repeats {
            let reply = self.mcp.call_tool("perm_set_multi", &args);
            self.record_reply(case, repeat, &reply);
        }
    }

    /// b14/b14c: setup NO registrado (group_create normal + UN permiso
    /// asignado) + MEDIDO group_delete con force=false. b14 = grupo de
    /// SERVIDOR, b14c = grupo de CANAL.
    ///
    /// EN: the destructive delete is ONE measured call; the throwaway
    /// group (and its perm) is priced OUTSIDE the measured window.
    /// ES: el borrado destructivo es UNA llamada medida; el grupo
    /// desechable (y su permiso) se paga FUERA de la ventana medida.
    fn case_b14(&mut self, case: &'static str, kind: &'static str) {
        let target_type = format!("{kind}_group"); // "server_group" | "channel_group"
        for repeat in 1..=self.repeats {
            self.del_counter += 1;
            let infix = if kind == "server" {
                "delgrp"
            } else {
                "delgrpc"
            };
            let name = format!("[mcp-test] bench-{infix}-{}", self.del_counter);
            let create = self.mcp.call_tool(
                "group_create",
                &json!({"kind": kind, "name": name.clone(), "type_": 1}),
            );
            let perm = if create.ok {
                self.mcp.call_tool(
                    "perm_set",
                    &json!({
                        "target_type": target_type.clone(),
                        "group": name.clone(),
                        "perms": [{"name": "i_channel_join_power", "value": 10}]
                    }),
                )
            } else {
                // El create falló: no insistir con el perm_set (la fila
                // sale fallida igualmente y el err explica el create).
                create.clone()
            };
            let measured = self.mcp.call_tool(
                "group_delete",
                &json!({"group": name, "kind": kind, "force": false}),
            );
            let ok = create.ok && perm.ok && measured.ok;
            let err = first_error([&create, &perm, &measured]);
            self.record(
                case,
                repeat,
                ok,
                measured.status,
                measured.wall,
                measured.resp_bytes,
                &err,
            );
        }
    }

    /// b15: setup NO registrado (perm_set de `i_channel_join_power` sobre
    /// `bench-grp-02`) + MEDIDO perm_remove del mismo permiso sobre el
    /// mismo destino.
    fn case_b15(&mut self) {
        let group = format!("{PREFIX}grp-02");
        for repeat in 1..=self.repeats {
            let setup = self.mcp.call_tool(
                "perm_set",
                &json!({
                    "target_type": "server_group",
                    "group": group.clone(),
                    "perms": [{"name": "i_channel_join_power", "value": 10}]
                }),
            );
            let measured = self.mcp.call_tool(
                "perm_remove",
                &json!({
                    "target_type": "server_group",
                    "group": group,
                    "names": ["i_channel_join_power"]
                }),
            );
            self.record_pair("b15", repeat, &setup, &measured);
        }
    }

    /// b16: setup NO registrado (token_create de una privilege key sobre
    /// `bench-grp-01` — G2 sólo protege los Server Admin y el sembrado NO
    /// lo es) + MEDIDO token_delete con el valor `token` devuelto.
    fn case_b16(&mut self) {
        let group = format!("{PREFIX}grp-01");
        for repeat in 1..=self.repeats {
            let setup = self.mcp.call_tool(
                "token_create",
                &json!({"kind": "server", "group": group.clone(), "description": "[mcp-test] bench"}),
            );
            let token = setup
                .result
                .as_ref()
                .and_then(|r| r.get("token"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let Some(token) = token else {
                // Sin `token` en la respuesta no hay nada que borrar: fila
                // fallida con las métricas del setup y el porqué en `err`.
                let err = setup
                    .error
                    .clone()
                    .unwrap_or_else(|| "token_create no devolvió el campo token".to_owned());
                self.record(
                    "b16",
                    repeat,
                    false,
                    setup.status,
                    setup.wall,
                    setup.resp_bytes,
                    &clip_err(&err),
                );
                continue;
            };
            let measured = self.mcp.call_tool("token_delete", &json!({"token": token}));
            self.record_pair("b16", repeat, &setup, &measured);
        }
    }

    /// b17: MEDIDO server_edit de una clave inofensiva (el banner del
    /// host). DESTRUCTIVA con pre-snapshot automático del server: una
    /// llamada por repeat, sin setup.
    fn case_b17(&mut self) {
        let args = json!({"settings": {"virtualserver_hostbanner_url": "bench"}});
        for repeat in 1..=self.repeats {
            let reply = self.mcp.call_tool("server_edit", &args);
            self.record_reply("b17", repeat, &reply);
        }
    }

    /// b18: setup NO registrado = group_remove_client (DESTRUCTIVA: si el
    /// server corre `BOT_EDICION_PRESNAPSHOT=minimal` deja un auto-
    /// snapshot PARCIAL; si corre `full` el restore funciona igual) +
    /// MEDIDO snapshot_restore del snapshot `latest` SIN dry_run.
    ///
    /// SOLO EXPLÍCITO (nunca en quick/full/fullv2): el restore REAL puede
    /// devolver el server a un estado previo (borra lo que no esté en el
    /// snapshot salvo el canal por defecto). El nombre del auto-snapshot
    /// escrito por el setup (campo `auto_snapshot` de la respuesta) se
    /// imprime por stdout si viene.
    fn case_b18(&mut self) {
        let group = format!("{PREFIX}grp-02");
        let client = format!("{PREFIX}user-001");
        for repeat in 1..=self.repeats {
            let setup = self.mcp.call_tool(
                "group_remove_client",
                &json!({"client": client.clone(), "group": group.clone()}),
            );
            let measured = self.mcp.call_tool(
                "snapshot_restore",
                &json!({"snapshot": "latest", "dry_run": false, "lang": "en"}),
            );
            if let Some(auto) = measured
                .result
                .as_ref()
                .and_then(|r| r.get("auto_snapshot"))
                .and_then(Value::as_str)
            {
                println!("bench: b18 rep{repeat}: auto_snapshot={auto}");
            }
            self.record_pair("b18", repeat, &setup, &measured);
        }
    }

    /// b19: ráfaga de flood — [`FLOOD_BURST_CALLS`] `channel_get` SEGUIDOS
    /// (sin espera) sobre canales `[mcp-test] bench-ch-*` DISTINTOS (si
    /// hay menos de 20 sembrados, se cicla sobre los disponibles). UNA
    /// fila por repeat con el wall TOTAL y los bytes sumados: el veredicto
    /// (¿el server reporta flood y baja el rate?) se cruza con el
    /// `floods_delta` del perf.jsonl del server. SOLO EXPLÍCITO.
    fn case_b19(&mut self) {
        let mut channels = self.discover_bench_channels(FLOOD_BURST_CALLS);
        if channels.is_empty() {
            // Sin datos sembrados: nombres canónicos (ok=false esperable,
            // sin pánico — mismo patrón que b6b).
            channels = (1..=FLOOD_BURST_CALLS)
                .map(|n| format!("{PREFIX}ch-{n:02}"))
                .collect();
        }
        for repeat in 1..=self.repeats {
            let t0 = Instant::now();
            let mut replies = Vec::with_capacity(FLOOD_BURST_CALLS);
            for i in 0..FLOOD_BURST_CALLS {
                let channel = channels[i % channels.len()].clone();
                replies.push(
                    self.mcp
                        .call_tool("channel_get", &json!({"channel": channel})),
                );
            }
            let total = t0.elapsed();
            let ok = replies.iter().all(|r| r.ok);
            let status = combined_status(replies.iter());
            let resp: usize = replies.iter().map(|r| r.resp_bytes).sum();
            let err = first_error(replies.iter());
            self.record("b19", repeat, ok, status, total, resp, &err);
        }
    }

    /// Ejecuta un caso (todos los errores se registran, nunca pánicos).
    fn run_case(&mut self, case: &str) {
        match case {
            "b1" => self.case_b1(),
            "b2" => self.case_read_tool("b2", "channel_list", json!({})),
            "b3" => {
                // UN channel_list (no registrado) para elegir el canal.
                let channel = self
                    .discover_bench_channel()
                    .unwrap_or_else(|| format!("{PREFIX}ch-01"));
                self.case_read_tool("b3", "channel_get", json!({"channel": channel}));
            }
            "b4" => self.case_read_tool("b4", "group_list", json!({"kind": "server"})),
            "b5" => self.case_read_tool("b5", "snapshot_create", json!({})),
            "b6" => {
                let group = format!("{PREFIX}grp-01");
                self.case_read_tool(
                    "b6",
                    "perm_set",
                    json!({
                        "target_type": "server_group",
                        "group": group,
                        "perms": [{"name": "i_channel_join_power", "value": 10}]
                    }),
                );
            }
            "b6b" => self.case_b6b(),
            "b7" => self.case_b7(),
            "b8" => self.case_b8(),
            "b9" => {
                self.case_read_tool(
                    "b9",
                    "snapshot_restore",
                    json!({"snapshot": "latest", "dry_run": true}),
                );
            }
            "b10" => self.case_b10(),
            "b11" => self.case_b11(),
            "b12" => self.case_b12(),
            "b13" => self.case_b13("b13", 14),
            "b13s" => self.case_b13("b13s", 1),
            "b13l" => self.case_b13("b13l", 100),
            "b14" => self.case_b14("b14", "server"),
            "b14c" => self.case_b14("b14c", "channel"),
            "b15" => self.case_b15(),
            "b16" => self.case_b16(),
            "b17" => self.case_b17(),
            "b18" => self.case_b18(),
            "b19" => self.case_b19(),
            otro => eprintln!("bench: aviso: caso desconocido {otro:?} (ignorado)"),
        }
    }
}

/// Status combinado de varias llamadas: 0 si alguna falló de transporte;
/// el primer HTTP != 200; 200 si todas fueron 200.
fn combined_status<'a>(replies: impl IntoIterator<Item = &'a ToolReply>) -> u16 {
    let mut status = 200;
    for reply in replies {
        if reply.status == 0 {
            return 0;
        }
        if reply.status != 200 && status == 200 {
            status = reply.status;
        }
    }
    status
}

/// Wall en ms (saturando).
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Marca de tiempo Unix en ms.
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

// ============================================================================
// main
// ============================================================================

fn main() {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("bench: {error}\n{BENCH_USAGE}");
            std::process::exit(2);
        }
    };
    if args.help {
        println!(
            "{BENCH_USAGE}\n\n\
             Mide por HTTP las tools del MCP local (plan de rendimiento).\n\
             Casos: b1 connect frío · b2 channel_list · b3 channel_get · \
             b4 group_list · b5 snapshot_create · b6 perm_set · b6b perm_set x14 · \
             b7 group_remove_client · b8 channel_delete · b9 snapshot_restore(dry) · \
             b10 reconexión por idle · b11 probe_run simple · b12 probe_run \
             target+scratch · b13 perm_set_multi x14 (b13s x1, b13l hasta x100) · \
             b14/b14c group_delete (server/canal) · b15 perm_remove · \
             b16 token_delete · b17 server_edit · \
             b18 snapshot_restore REAL (sólo explícito: muta snapshots) · \
             b19 ráfaga de 20 channel_get (sólo explícito: flood).\n\
             --cases: quick (b2..b6) | full (b1..b10) | \
             fullv2 (full + b13,b14,b15,b16,b17) | lista propia (b2,b3,…). \
             --probes añade b11,b12. --repeats N por caso. --label etiqueta cada fila.\n\
             CSV (--out): {DEFAULT_OUT} (se ACUMULA entre corridas; la cabecera \
             sólo se escribe si el fichero es nuevo). Columnas: las originales \
             + lane (env LANE), client (hostname corto) y err (120 caracteres \
             del error), SIEMPRE al final para no romper los CSV viejos.\n\
             Token: --token o env BOT_EDICION_HTTP_TOKEN (sin él se avisa y se \
             llama SIN Authorization; el token jamás se loguea)."
        );
        return;
    }

    // Regla de oro: PRODUCCIÓN PROHIBIDA (guard ANTES de tocar la red).
    // OJO: el host del --url (endpoint MCP) Y el --host-teaspeak (el TS al
    // que server_connect conectará en b1) AMBOS pasan el guard: el segundo
    // viaja como argumento de la tool y sin este check sería un bypass.
    let host = host_from_url(&args.url);
    if let Err(error) = ensure_local_host(&host, "bench") {
        eprintln!("bench: {error}");
        std::process::exit(1);
    }
    if let Err(error) = ensure_local_host(&args.host_teaspeak, "bench") {
        eprintln!("bench: {error}");
        std::process::exit(1);
    }

    let mcp = McpHttp::from_url(&args.url, args.token.clone());
    if mcp.token.is_none() {
        eprintln!(
            "bench: aviso: sin --token ni BOT_EDICION_HTTP_TOKEN: se llama SIN \
             Authorization (el server puede responder 401)"
        );
    }

    let cases = resolve_cases(&args.cases, args.probes).expect("validado en el parse de args");
    let mut bench = Bench {
        mcp,
        label: args.label.clone(),
        repeats: args.repeats,
        idle_secs: args.idle_secs,
        host_teaspeak: args.host_teaspeak.clone(),
        lane: lane_from_env(),
        client: short_hostname(),
        rows: Vec::new(),
        del_counter: 0,
    };

    let started = Instant::now();
    for case in &cases {
        let case_started = bench.rows.len();
        bench.run_case(case);
        let fresh = &bench.rows[case_started..];
        // CSV incremental (por caso): una corrida interrumpida conserva lo
        // medido hasta entonces.
        if let Err(error) = append_rows(&args.out, fresh) {
            eprintln!("bench: no se pudo escribir el CSV: {error}");
            std::process::exit(1);
        }
        let ok_count = fresh.iter().filter(|r| r.ok).count();
        println!(
            "bench: caso {case}: {} filas ({} ok) → {}",
            fresh.len(),
            ok_count,
            args.out.display()
        );
    }

    // Resumen final por caso: mediana/p90/min/max de wall_ms + conteo ok.
    println!(
        "\n==== resumen por caso (label={:?}, repeats={}, wall {:.1}s) ====",
        args.label,
        args.repeats,
        started.elapsed().as_secs_f64()
    );
    println!(
        "{:<16} {:>5} {:>5} {:>9} {:>9} {:>9} {:>9}",
        "case", "n", "ok", "min_ms", "median", "p90", "max_ms"
    );
    for stat in case_stats(&bench.rows) {
        println!(
            "{:<16} {:>5} {:>5} {:>9} {:>9.1} {:>9.1} {:>9}",
            stat.case, stat.rows, stat.ok, stat.min_ms, stat.median_ms, stat.p90_ms, stat.max_ms
        );
    }
}

// ============================================================================
// Tests de unidad (puros, sin red)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ---- framing HTTP ----

    #[test]
    fn parsea_respuesta_con_content_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                    Content-Length: 11\r\n\r\n{\"ok\":true}!!extra";
        let reply = parse_http_response(raw).expect("parse");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, b"{\"ok\":true}");
        assert!(reply.session.is_none());
    }

    #[test]
    fn parsea_respuesta_chunked() {
        // 3 chunks (5, 6 y el cierre), con extensión en el tamaño.
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
                    5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let reply = parse_http_response(raw).expect("parse");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, b"hello world");
    }

    #[test]
    fn parsea_respuesta_delimitada_por_cierre() {
        let raw = b"HTTP/1.1 202 Accepted\r\n\r\nsin body declarado";
        let reply = parse_http_response(raw).expect("parse");
        assert_eq!(reply.status, 202);
        assert_eq!(reply.body, b"sin body declarado");
    }

    #[test]
    fn captura_session_id_y_status_error() {
        let raw = b"HTTP/1.1 401 Unauthorized\r\nMcp-Session-Id: abc123\r\n\r\nnope";
        let reply = parse_http_response(raw).expect("parse");
        assert_eq!(reply.status, 401);
        assert_eq!(reply.session.as_deref(), Some("abc123"));
    }

    #[test]
    fn respuestas_rotas_se_rechazan_con_mensaje_claro() {
        assert!(parse_http_response(b"no http").is_err());
        assert!(parse_http_response(b"HTTP/1.1\r\n\r\n").is_err());
        // Content-Length mayor que lo recibido.
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\ncorto";
        let err = parse_http_response(raw).unwrap_err();
        assert!(err.contains("truncado"), "{err}");
        // chunked truncado.
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nabc";
        assert!(parse_http_response(raw).is_err());
    }

    #[test]
    fn dechunk_ignora_extensiones_y_trailers() {
        let body = b"a\r\n0123456789\r\n0\r\nTrailer: x\r\n\r\n";
        assert_eq!(dechunk(body).unwrap(), b"0123456789".to_vec());
    }

    // ---- CSV ----

    #[test]
    fn csv_escapa_comas_comillas_y_saltos() {
        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("dijo \"hola\""), "\"dijo \"\"hola\"\"\"");
        assert_eq!(csv_escape("linea\nnueva"), "\"linea\nnueva\"");
    }

    #[test]
    fn fila_csv_columnas_en_orden_del_brief() {
        let row = Row {
            ts_unix_ms: 1_700_000_000_000,
            label: "rate4-lat0".to_owned(),
            case: "b2".to_owned(),
            repeat: 3,
            ok: true,
            http_status: 200,
            wall_ms: 42,
            resp_bytes: 1234,
            lane: String::new(),
            client: String::new(),
            err: String::new(),
        };
        // Las columnas nuevas (lane/client/err vacías) van SIEMPRE al
        // final: las 8 originales quedan intactas para los readers viejos.
        assert_eq!(
            row.to_csv(),
            "1700000000000,rate4-lat0,b2,3,true,200,42,1234,,,"
        );
    }

    #[test]
    fn fila_csv_lane_client_y_err_se_anaden_al_final_escapados() {
        let row = Row {
            ts_unix_ms: 1,
            label: "lab".to_owned(),
            case: "b16".to_owned(),
            repeat: 1,
            ok: false,
            http_status: 200,
            wall_ms: 9,
            resp_bytes: 5,
            lane: "minimal,carril-1".to_owned(),
            client: "mcp-lane-1".to_owned(),
            err: "token_delete → isError: ya \"borrada\", con coma".to_owned(),
        };
        assert_eq!(
            row.to_csv(),
            "1,lab,b16,1,false,200,9,5,\"minimal,carril-1\",mcp-lane-1,\
             \"token_delete → isError: ya \"\"borrada\"\", con coma\""
        );
    }

    #[test]
    fn append_rows_escribe_cabecera_solo_una_vez() {
        let path = std::env::temp_dir().join(format!("perf-lab-bench-{}.csv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let row = |ok: bool| Row {
            ts_unix_ms: 1,
            label: "lab,el".to_owned(),
            case: "b2".to_owned(),
            repeat: 1,
            ok,
            http_status: 200,
            wall_ms: 7,
            resp_bytes: 9,
            lane: String::new(),
            client: String::new(),
            err: String::new(),
        };
        append_rows(&path, &[row(true)]).expect("primera escritura");
        append_rows(&path, &[row(false)]).expect("segunda escritura");
        let content = std::fs::read_to_string(&path).expect("leer");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 3, "cabecera + 2 filas: {content}");
        assert_eq!(lines[0], CSV_HEADER);
        let fila = lines[1];
        assert!(fila.contains("\"lab,el\""), "etiqueta escapada: {fila}");
        // Las 8 columnas originales intactas ANTES de lane/client/err.
        assert!(
            fila.starts_with("1,\"lab,el\",b2,1,true,200,7,9,"),
            "{fila}"
        );
        assert!(lines[2].starts_with("1,\"lab,el\",b2,1,false,200,7,9,"));
        let _ = std::fs::remove_file(&path);
    }

    // ---- estadísticas ----

    #[test]
    fn mediana_y_p90() {
        assert_eq!(median(&[1, 2, 3]), 2.0);
        assert_eq!(median(&[1, 2, 3, 4]), 2.5);
        assert_eq!(median(&[]), 0.0);
        assert_eq!(percentile(&[10, 20, 30, 40, 100], 0.9), 100.0);
        assert_eq!(percentile(&[10, 20, 30, 40], 0.9), 40.0);
        assert_eq!(percentile(&[10, 20, 30, 40], 0.0), 10.0);
        assert_eq!(percentile(&[], 0.9), 0.0);
    }

    #[test]
    fn stats_por_caso_agrupan_en_orden_de_aparicion() {
        let row = |case: &str, ok: bool, wall: u64| Row {
            ts_unix_ms: 0,
            label: String::new(),
            case: case.to_owned(),
            repeat: 1,
            ok,
            http_status: 200,
            wall_ms: wall,
            resp_bytes: 0,
            lane: String::new(),
            client: String::new(),
            err: String::new(),
        };
        let rows = vec![
            row("b2", true, 10),
            row("b2", true, 30),
            row("b6b", false, 500),
            row("b2", false, 20),
        ];
        let stats = case_stats(&rows);
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].case, "b2");
        assert_eq!(
            (stats[0].rows, stats[0].ok, stats[0].min_ms, stats[0].max_ms),
            (3, 2, 10, 30)
        );
        assert_eq!(stats[0].median_ms, 20.0);
        assert_eq!(stats[1].case, "b6b");
        assert_eq!((stats[1].rows, stats[1].ok), (1, 0));
    }

    // ---- casos y args ----

    #[test]
    fn resuelve_quick_full_y_listas() {
        let owned = |set: &[&str]| set.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(resolve_cases("quick", false).unwrap(), owned(QUICK_CASES));
        assert_eq!(resolve_cases("full", false).unwrap(), owned(FULL_CASES));
        assert_eq!(
            resolve_cases("b2,b3", false).unwrap(),
            vec!["b2".to_owned(), "b3".to_owned()]
        );
        // Duplicados fuera, --probes añade b11/b12.
        assert_eq!(
            resolve_cases("b2, b2,b3", false).unwrap(),
            vec!["b2".to_owned(), "b3".to_owned()]
        );
        assert_eq!(
            resolve_cases("quick", true).unwrap(),
            ["b2", "b3", "b4", "b5", "b6", "b11", "b12"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
        );
        // --probes no duplica.
        let ya = resolve_cases("b11,b12", true).unwrap();
        assert_eq!(ya, vec!["b11".to_owned(), "b12".to_owned()]);
        assert!(resolve_cases("b99", false).is_err());
        assert!(resolve_cases("", false).is_err());
    }

    #[test]
    fn args_por_defecto_y_errores() {
        let base: Vec<String> = Vec::new();
        let args = Args::parse(base.into_iter()).unwrap();
        assert_eq!(args.url, DEFAULT_URL);
        assert_eq!(args.out, PathBuf::from(DEFAULT_OUT));
        assert_eq!(args.repeats, DEFAULT_REPEATS);
        assert_eq!(args.idle_secs, DEFAULT_IDLE_SECS);
        assert_eq!(args.host_teaspeak, "teaspeak");
        assert_eq!(args.cases, "quick");

        let full = vec![
            "--url".to_owned(),
            "http://127.0.0.1:8766/mcp".to_owned(),
            "--repeats".to_owned(),
            "3".to_owned(),
            "--label".to_owned(),
            "rate4-lat100-sizeL".to_owned(),
            "--token".to_owned(),
            "SECRETO".to_owned(),
        ];
        let args = Args::parse(full.into_iter()).unwrap();
        assert_eq!(args.repeats, 3);
        assert_eq!(args.label, "rate4-lat100-sizeL");

        let mal = vec!["--repeats".to_owned(), "0".to_owned()];
        assert!(Args::parse(mal.into_iter()).is_err());
        let desconocido = vec!["--cases".to_owned(), "b1,b99".to_owned()];
        assert!(Args::parse(desconocido.into_iter()).is_err());
        let sin_valor = vec!["--label".to_owned()];
        assert!(
            Args::parse(sin_valor.into_iter())
                .unwrap_err()
                .contains("falta el valor")
        );
    }

    #[test]
    fn mcp_http_parsea_url_y_defaults() {
        let mcp = McpHttp::from_url("http://127.0.0.1:8766/mcp", None);
        assert_eq!(
            (mcp.host.as_str(), mcp.port, mcp.path.as_str()),
            ("127.0.0.1", 8766, "/mcp")
        );
        let mcp = McpHttp::from_url("http://mcp:8766", None);
        assert_eq!((mcp.host.as_str(), mcp.port), ("mcp", 8766));
        // IPv6 literal entre corchetes.
        let mcp = McpHttp::from_url("http://[::1]:8766/mcp", None);
        assert_eq!((mcp.host.as_str(), mcp.port), ("::1", 8766));
    }

    // ---- set fullv2 y casos sólo-explícitos ----

    #[test]
    fn fullv2_es_full_mas_b13_a_b17_sin_b18_b19() {
        let fullv2 = resolve_cases("fullv2", false).unwrap();
        let full = resolve_cases("full", false).unwrap();
        assert_eq!(fullv2.len(), full.len() + FULLV2_CASES.len());
        assert!(fullv2.starts_with(&full), "fullv2 = full + los nuevos");
        for extra in FULLV2_CASES {
            assert!(fullv2.iter().any(|c| c == extra), "falta {extra}");
        }
        // b18 (restore REAL) y b19 (flood) NUNCA van en un set.
        assert!(!fullv2.iter().any(|c| c == "b18" || c == "b19"));
        // ...pero sí se aceptan explícitos en una lista.
        let explicitos = resolve_cases("b18,b19,b13s,b13l,b14c", false).unwrap();
        assert_eq!(
            explicitos,
            ["b18", "b19", "b13s", "b13l", "b14c"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
        );
    }

    // ---- columna err (recorte y primer fallo) ----

    #[test]
    fn clip_err_recorta_a_120_y_no_parte_multibyte() {
        let largo = "x".repeat(300);
        assert_eq!(clip_err(&largo).chars().count(), ERR_MAX_CHARS);
        // 120 caracteres NO es 120 bytes: los multibyte no se parten.
        let acentos = "á".repeat(200);
        let cortado = clip_err(&acentos);
        assert_eq!(cortado.chars().count(), 120);
        assert_eq!(cortado.len(), 240);
    }

    #[test]
    fn primer_error_elige_la_primera_llamada_fallida() {
        let reply = |error: Option<&str>| ToolReply {
            ok: error.is_none(),
            status: if error.is_none() { 200 } else { 500 },
            wall: Duration::from_millis(1),
            resp_bytes: 0,
            result: None,
            error: error.map(str::to_owned),
        };
        let setup = reply(Some("perm_set → isError: no existe"));
        let measured = reply(None);
        assert_eq!(
            first_error([&setup, &measured]),
            "perm_set → isError: no existe"
        );
        // Todas ok → cadena vacía.
        assert_eq!(first_error([&measured, &measured]), "");
        // Recorta al registrar.
        let mut largo = "e".repeat(500);
        largo.push_str(",coma");
        let mal = reply(Some(&largo));
        assert_eq!(first_error([&mal]).chars().count(), ERR_MAX_CHARS);
    }

    // ---- columna client (hostname corto) ----

    #[test]
    fn short_of_recorta_dominio_y_rechaza_vacio() {
        assert_eq!(short_of("mcp-lane-1"), Some("mcp-lane-1".to_owned()));
        assert_eq!(
            short_of("mcp-lane-1.red.local"),
            Some("mcp-lane-1".to_owned())
        );
        assert_eq!(short_of("  host7 \n"), Some("host7".to_owned()));
        assert_eq!(short_of(""), None);
        assert_eq!(short_of("   "), None);
        // short_hostname no pánico y devuelve algo razonable (env o fichero
        // o vacío en entornos raros).
        let _ = short_hostname();
    }

    // ---- connect con timeout (MAJOR 2) ----

    #[test]
    fn connect_con_timeout_falla_rapido_en_puerto_cerrado() {
        let t0 = Instant::now();
        let error = connect_with_timeout("127.0.0.1", 1).expect_err("puerto 1 cerrado");
        assert!(error.contains("connect 127.0.0.1:1"), "{error}");
        // Rechazo de loopback: inmediato (muy por debajo del plazo de 15 s).
        assert!(t0.elapsed() < CONNECT_TIMEOUT);
    }
}
