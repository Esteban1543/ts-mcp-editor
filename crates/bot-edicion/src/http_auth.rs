//! Autenticación y transporte HTTP del servidor MCP (tarea 5.1, D2).
//!
//! # Piezas
//!
//! * **Token Bearer OBLIGATORIO** (env `BOT_EDICION_HTTP_TOKEN`, 0.4.0):
//!   `serve` por HTTP se NIEGA A ARRANCAR sin una key de al menos 32
//!   caracteres tras recortar (la validación vive en el ARRANQUE de
//!   `server.rs`, no aquí: los tests unitarios deben poder usar tokens
//!   cortos). Toda petición debe traer `Authorization: Bearer <ese valor>`
//!   — comparación en TIEMPO CONSTANTE (no filtramos por timing); sin
//!   cabecera o valor erróneo → **401**. El valor de la key JAMÁS aparece
//!   en logs, errores, auditoría ni banner (D7). No existe forma de
//!   desactivarla; stdio no cambia (no abre puerto, no exige key).
//! * **Modo sólo-HTTPS** (env `BOT_EDICION_HTTPS_ONLY`, 0.4.0): booleano
//!   ESTRICTO (`true`/`false`, mayúsculas da igual; cualquier otro valor →
//!   el bot NO arranca). Con `true`, cada petición debe llegar con
//!   `X-Forwarded-Proto: https` (tras recortar, case-insensitive) Y desde
//!   una IP de proxy de confianza (`BOT_EDICION_TRUSTED_PROXIES`, IPs o
//!   CIDRs IPv4/IPv6 separados por comas; default: loopback + rangos
//!   privados); si no → **403** "HTTPS required" y NADA se procesa (la key
//!   ni se evalúa). El bot NO hace TLS: lo termina el proxy del usuario
//!   (nginx/Caddy/Cloudflare), que envía la cabecera. Con `false` la
//!   cabecera se ignora por completo (comportamiento de 0.3.x).
//! * **Validación `Origin`** (especificación MCP, anti DNS-rebinding): un
//!   `Origin` PRESENTE debe ser local (loopback) o estar listado en
//!   `BOT_EDICION_ALLOWED_ORIGINS` (separado por comas); si no → **403**.
//!   Peticiones SIN `Origin` pasan (la spec lo permite: clientes MCP
//!   nativos no envían Origin).
//! * **Validación `Host`**: con bind loopback el `Host` debe ser loopback
//!   (defensa DNS-rebinding); con otro bind (p. ej. `0.0.0.0` en el
//!   contenedor) no se valida el host y la protección queda en la key
//!   Bearer obligatoria. `BOT_EDICION_ALLOWED_HOSTS` añade hosts
//!   permitidos.
//!
//! # Transporte (decisión de implementación, tarea 5.1)
//!
//! rmcp 3.11 expone su servidor Streamable HTTP como un *tower Service*
//! (`StreamableHttpService`) que exige un driver HTTP externo (axum/hyper);
//! rmcp NO re-exporta esos crates y `bot-edicion` no puede añadirlos a
//! `[dependencies]`, así que ESTE módulo implementa el transporte sobre
//! `tokio::net::TcpListener` usando sólo las piezas PÚBLICAS de rmcp:
//!
//! * `ClientJsonRpcMessage` (parseo del POST con serde_json),
//! * `OneshotTransport` + `serve_directly` (despacho stateless por petición,
//!   el MISMO patrón que usa `StreamableHttpService` en modo
//!   `json_response`), y
//! * sesiones MCP estilo `2025-03-26`: `initialize` crea sesión y devuelve
//!   `Mcp-Session-Id`; las peticiones siguientes la llevan (la auditoría
//!   por sesión se liga a ese id); `DELETE` la termina. GET (SSE)
//!   responde 405 — permitido por la spec para servidores sin push.
//!
//! Limitaciones documentadas: HTTP/1.1 sin keep-alive (se cierra la conexión
//! tras cada respuesta: correcto según RFC 7230 y suficiente para un
//! servidor local de un solo usuario), sin chunked (501), cuerpo ≤ 4 MiB
//! (413) y las notificaciones previas a la respuesta terminal de una tool
//! (p. ej. progreso) se descartan — el resultado terminal siempre llega.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bed_conn::ConnStats;
use rmcp::model::{
    ClientCapabilities, ClientJsonRpcMessage, ClientRequest, Implementation,
    InitializeRequestParams, ProtocolVersion,
};
use rmcp::transport::OneshotTransport;
use rmcp::{RoleServer, service::serve_directly};

use crate::error::CliError;
use crate::perf;
use crate::server::BotServer;

/// Ruta MCP dentro del servidor HTTP (`http://<bind>/mcp`).
pub const MCP_PATH: &str = "/mcp";
/// Hex de un id de sesión MCP: 16 caracteres (= 8 bytes aleatorios).
const SESSION_HEX_LEN: usize = 16;
/// Tope de la cabecera (línea de petición + cabeceras): 16 KiB → 431.
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// Tope del cuerpo POST: 4 MiB (mismo default que rmcp) → 413.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Plazo total de una petición POST (despacho incluido): tools lentas
/// (probes) tienen margen; el actor de conexión corta antes cada comando.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// Plazo de espera de datos en la conexión (head o cuerpo) → cierre.
const IO_TIMEOUT: Duration = Duration::from_secs(60);
/// Máximo de sesiones MCP simultáneas (se expulsa la más antigua).
const MAX_SESSIONS: usize = 128;

/// Variables de entorno de las listas extra (contenedor: nombre de servicio,
/// orígenes de un proxy, …). Separadas por comas.
pub const ALLOWED_ORIGINS_ENV: &str = "BOT_EDICION_ALLOWED_ORIGINS";
pub const ALLOWED_HOSTS_ENV: &str = "BOT_EDICION_ALLOWED_HOSTS";

// ---------------------------------------------------------------------------
// Config del arranque (0.4.0): key obligatoria, sólo-HTTPS, proxies
// ---------------------------------------------------------------------------

/// Key Bearer OBLIGATORIA del HTTP: todo cliente debe enviar
/// `Authorization: Bearer <valor>` (desde 0.4.0 NO hay forma de desactivarla;
/// la validación de longitud vive en el arranque, ver [`validate_token`]).
pub const HTTP_TOKEN_ENV: &str = "BOT_EDICION_HTTP_TOKEN";

/// Modo "sólo HTTPS detrás de proxy" (booleano ESTRICTO `true`/`false`).
pub const HTTPS_ONLY_ENV: &str = "BOT_EDICION_HTTPS_ONLY";

/// IPs/CIDRs de los proxies de confianza cuya cabecera `X-Forwarded-Proto`
/// se acepta en modo sólo-HTTPS (separados por comas).
pub const TRUSTED_PROXIES_ENV: &str = "BOT_EDICION_TRUSTED_PROXIES";

/// Default de [`TRUSTED_PROXIES_ENV`]: loopback + rangos privados (un proxy
/// en la misma máquina o en la red privada del contenedor queda cubierto).
pub const DEFAULT_TRUSTED_PROXIES: &str =
    "127.0.0.0/8, ::1, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16";

/// Longitud mínima de la key Bearer (caracteres, tras recortar).
pub const MIN_TOKEN_LEN: usize = 32;

/// Valor del token desde la env, SIN validación de longitud: lo usa `health`
/// para decidir si envía el Bearer (el arranque de `serve` usa
/// [`required_token_from_env`], que EXIGE la key completa).
#[must_use]
pub fn token_from_env() -> String {
    std::env::var(HTTP_TOKEN_ENV)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Key Bearer OBLIGATORIA desde la env (0.4.0): vacía o con menos de
/// [`MIN_TOKEN_LEN`] caracteres tras recortar → el bot NO arranca. La pista
/// de generación (`openssl rand -hex 32`) va en el error; el VALOR de la
/// key jamás aparece en ningún mensaje (D7).
pub fn required_token_from_env() -> Result<String, CliError> {
    validate_token(&std::env::var(HTTP_TOKEN_ENV).unwrap_or_default())
}

/// Parte PURA de la validación de la key (testeable sin mutar la env):
/// recorta, exige no vacía y al menos [`MIN_TOKEN_LEN`] caracteres. El error
/// de key corta NO revela la longitud exacta recibida (sólo el mínimo: cada
/// dato que sobra es superficie de información, review 0.4.0).
pub fn validate_token(raw: &str) -> Result<String, CliError> {
    let token = raw.trim();
    let len = token.chars().count();
    if len == 0 {
        return Err(CliError::Message(format!(
            "{HTTP_TOKEN_ENV} is REQUIRED since 0.4.0: `serve` (HTTP) refuses to start \
             without a bearer key of at least {MIN_TOKEN_LEN} characters — generate one \
             with `openssl rand -hex 32` / Español: {HTTP_TOKEN_ENV} es OBLIGATORIA desde \
             0.4.0: `serve` (HTTP) no arranca sin una key Bearer de al menos \
             {MIN_TOKEN_LEN} caracteres — genera una con `openssl rand -hex 32`"
        )));
    }
    if len < MIN_TOKEN_LEN {
        return Err(CliError::Message(format!(
            "{HTTP_TOKEN_ENV} is too short: at least {MIN_TOKEN_LEN} characters required — \
             generate one with `openssl rand -hex 32` / Español: \
             {HTTP_TOKEN_ENV} demasiado corta: se exigen al menos {MIN_TOKEN_LEN} \
             caracteres — genera una con `openssl rand -hex 32`"
        )));
    }
    Ok(token.to_owned())
}

/// Booleano ESTRICTO (0.4.0): sólo `true`/`false` (case-insensitive, tras
/// recortar). Ausente o vacía → `false`. CUALQUIER otro valor (`1`, `0`,
/// `yes`, typos…) → error: el bot NO arranca.
pub fn bool_estricta(raw: Option<&str>) -> Result<bool, CliError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(false);
    };
    if raw.eq_ignore_ascii_case("true") {
        return Ok(true);
    }
    if raw.eq_ignore_ascii_case("false") {
        return Ok(false);
    }
    Err(CliError::Message(format!(
        "{HTTPS_ONLY_ENV}: only `true` or `false` is accepted (case-insensitive; got \
         '{raw}') — the bot refuses to start / Español: sólo se acepta `true` o `false` \
         (mayúsculas da igual; había '{raw}') — el bot no arranca"
    )))
}

/// `BOT_EDICION_HTTPS_ONLY` desde la env (booleano ESTRICTO).
pub fn https_only_from_env() -> Result<bool, CliError> {
    bool_estricta(std::env::var(HTTPS_ONLY_ENV).ok().as_deref())
}

/// Parte PURA del parseo de la lista de proxies de confianza (testeable sin
/// mutar la env): IPs o CIDRs IPv4/IPv6 separados por comas; cualquier
/// entrada que no parsea → error (el bot NO arranca).
pub fn parse_trusted_proxies(raw: &str) -> Result<Vec<IpNet>, CliError> {
    let mut nets = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        match IpNet::parse(entry) {
            Some(net) => nets.push(net),
            None => {
                return Err(CliError::Message(format!(
                    "{TRUSTED_PROXIES_ENV}: '{entry}' is not a valid IP or CIDR (IPv4/IPv6, \
                     e.g. 127.0.0.0/8, ::1, 10.0.0.0/8) — the bot refuses to start / \
                     Español: no es una IP o CIDR válido (IPv4/IPv6, p. ej. 127.0.0.0/8, \
                     ::1, 10.0.0.0/8) — el bot no arranca"
                )));
            }
        }
    }
    Ok(nets)
}

/// Proxies de confianza desde la env: ausente/vacía → el
/// [`DEFAULT_TRUSTED_PROXIES`] (constante conocida-buena; si algún día
/// dejara de parsear, fallamos CERRADO: lista vacía en modo sólo-HTTPS
/// rechaza todo → 403).
pub fn trusted_proxies_from_env() -> Result<Vec<IpNet>, CliError> {
    match std::env::var(TRUSTED_PROXIES_ENV) {
        Ok(raw) if !raw.trim().is_empty() => parse_trusted_proxies(&raw),
        _ => Ok(parse_trusted_proxies(DEFAULT_TRUSTED_PROXIES)
            .expect("DEFAULT_TRUSTED_PROXIES debe parsear")),
    }
}

/// Red CIDR parseada A MANO con `std::net` (0.4.0; PROHIBIDO añadir
/// dependencias tipo ipnet): dirección base + longitud de prefijo. Una IP
/// suelta (sin `/`) equivale a /32 (IPv4) o /128 (IPv6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    /// `"a.b.c.d/len"` / `"x::y/len"` / IP suelta → red; `None` si la IP o
    /// el prefijo no son válidos (prefijo > 32 en v4 / > 128 en v6).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (base, prefix) = match text.split_once('/') {
            Some((base, prefix)) => (base, prefix.parse::<u8>().ok()?),
            None => (text, 0), // marcador; abajo se fija al máximo
        };
        let addr: IpAddr = base.parse().ok()?;
        let max = match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        let prefix = if text.contains('/') { prefix } else { max };
        if prefix > max {
            return None;
        }
        Some(Self { addr, prefix })
    }

    /// ¿`ip` cae dentro de la red? Familias mezcladas → `false`. Excepción
    /// (review 0.4.0): una IP IPv6 v4-mapped (`::ffff:a.b.c.d`, típica con
    /// bind dual-stack `::`) se NORMALIZA a IPv4 antes de comparar — si no,
    /// un proxy legítimo tras un bind dual-stack no matchearía su red v4 y
    /// recibiría 403 en modo sólo-HTTPS. El IPv6 puro sigue comparándose
    /// sólo contra redes v6.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => IpAddr::V6(v6),
            },
            v4 => v4,
        };
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                // /0 → mask 0 (todo coincide); /32 → mask lleno.
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

/// `n` bytes de entropía de `/dev/urandom` (producto Linux, D23); respaldo
/// débil (tiempo+pid+semilla del hasher) si la lectura falla. Ya no se usa
/// para el token (ahora viene de la env): sólo para los ids de sesión.
fn random_bytes(n: usize) -> Vec<u8> {
    use std::hash::{BuildHasher as _, Hasher as _};
    use std::io::Read as _;
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        let mut buf = vec![0u8; n];
        if file.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    // Respaldo (no debería ocurrir en Linux): mezcla de reloj, pid y la
    // semilla aleatoria por proceso del hasher estándar.
    let mut seed = std::collections::hash_map::RandomState::new().build_hasher();
    seed.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
            ^ u64::from(std::process::id()),
    );
    (0..n).map(|_| seed.finish() as u8).collect()
}

/// Bytes → hex minúsculas.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Id de sesión MCP nuevo: 16 hex (no es secreto: sólo identidad).
#[must_use]
pub fn new_session_id() -> String {
    hex(&random_bytes(SESSION_HEX_LEN / 2))
}

/// Comparación en tiempo constante (longitud fija conocida): XOR acumulado
/// byte a byte, sin ramas sobre el contenido.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

// ---------------------------------------------------------------------------
// Validación Origin / Host (especificación MCP)
// ---------------------------------------------------------------------------

/// ¿El `Origin` (valor crudo de la cabecera) es aceptable?
///
/// Aceptado: orígenes cuyo HOST es loopback (`localhost`, `127.0.0.1`,
/// `::1`, `0.0.0.0` — `http://localhost:3000`, `http://127.0.0.1:5173`, …)
/// y cualquier entrada EXACTA de `extra` (mayúsculas/minúsculas da igual).
/// `Origin: null` sólo con `extra` explícito. Sin cabecera no se llega aquí
/// (la spec permite peticiones sin Origin).
#[must_use]
pub fn origin_allowed(origin: &str, extra: &[String]) -> bool {
    let origin = origin.trim();
    if origin.is_empty() {
        return false;
    }
    // "scheme://host[:port]" → host (IPv6 entre corchetes incluido).
    let after_scheme = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    if is_loopback_host(authority_host(after_scheme)) {
        return true;
    }
    extra
        .iter()
        .any(|allowed| allowed.trim().eq_ignore_ascii_case(origin))
}

/// "host[:puerto]" → host (soporta `[::1]:puerto`).
fn authority_host(authority: &str) -> &str {
    let authority = authority.split(['/', '?']).next().unwrap_or_default();
    if let Some(bracketed) = authority.strip_prefix('[') {
        // IPv6: "[::1]:8765" → "::1".
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    }
}

/// ¿El host es loopback?
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "0.0.0.0"
}

/// ¿El `Host` (cabecera, `host[:puerto]`) es aceptable para un bind loopback?
///
/// Con bind loopback exigimos host loopback (anti DNS-rebinding);
/// `extra` añade hosts explícitos (p. ej. el nombre del servicio compose).
#[must_use]
pub fn host_allowed(host: &str, extra: &[String]) -> bool {
    let host_part = authority_host(host);
    if is_loopback_host(host_part) {
        return true;
    }
    extra
        .iter()
        .any(|allowed| authority_host(allowed).eq_ignore_ascii_case(host_part))
}

/// Lista separada por comas de una variable de entorno (vacía → `vec![]`).
fn env_list(name: &str) -> Vec<String> {
    std::env::var(name)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Configuración de auth validada por petición.
#[derive(Debug, Clone)]
pub struct HttpAuth {
    /// Key Bearer exigida; VACÍO = sin auth (SÓLO en tests unitarios: desde
    /// 0.4.0 el arranque de `serve` exige una key de [`MIN_TOKEN_LEN`]+).
    token: String,
    /// Orígenes extra permitidos (env `BOT_EDICION_ALLOWED_ORIGINS`).
    allowed_origins: Vec<String>,
    /// Hosts extra permitidos (env `BOT_EDICION_ALLOWED_HOSTS`).
    allowed_hosts: Vec<String>,
    /// El bind es loopback → se valida el `Host` de cada petición.
    validate_host: bool,
    /// 0.4.0: modo "sólo HTTPS detrás de proxy" (env
    /// `BOT_EDICION_HTTPS_ONLY`): exige `X-Forwarded-Proto: https` desde una
    /// IP de [`trusted_proxies`] en CADA petición.
    https_only: bool,
    /// 0.4.0: IPs/CIDRs de los proxies de confianza (env
    /// `BOT_EDICION_TRUSTED_PROXIES`; default loopback + privados).
    trusted_proxies: Vec<IpNet>,
}

/// Resultado del chequeo de auth de una petición.
#[derive(Debug, PartialEq, Eq)]
pub enum AuthError {
    /// Token ausente o incorrecto → 401.
    Unauthorized,
    /// 0.4.0: sin HTTPS de verdad (falta `X-Forwarded-Proto: https` o el
    /// peer no es un proxy de confianza) → 403 y NADA se procesa.
    ForbiddenHttps,
    /// `Origin` cruzado → 403.
    ForbiddenOrigin(String),
    /// `Host` no válido (bind loopback) → 403.
    ForbiddenHost(String),
}

impl AuthError {
    /// Estado HTTP asociado (401/403).
    fn status(&self) -> u16 {
        match self {
            AuthError::Unauthorized => 401,
            AuthError::ForbiddenHttps
            | AuthError::ForbiddenOrigin(_)
            | AuthError::ForbiddenHost(_) => 403,
        }
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Unauthorized => write!(f, "missing or invalid bearer token"),
            AuthError::ForbiddenHttps => write!(
                f,
                "HTTPS required / se requiere HTTPS (X-Forwarded-Proto: https desde un \
                 proxy de confianza)"
            ),
            AuthError::ForbiddenOrigin(origin) => {
                write!(f, "cross-origin request rejected (Origin: {origin})")
            }
            AuthError::ForbiddenHost(host) => {
                write!(f, "host not allowed for a loopback bind (Host: {host})")
            }
        }
    }
}

impl HttpAuth {
    /// Auth con la key Bearer y las listas extra del entorno; `bind_loopback`
    /// activa la validación de `Host`. Un `token` vacío (tras recortar) =
    /// SIN auth — SOLO para los tests unitarios: el arranque de `serve`
    /// (0.4.0) exige una key de [`MIN_TOKEN_LEN`]+ caracteres vía
    /// [`required_token_from_env`] y jamás llega aquí vacía.
    #[must_use]
    pub fn new(token: String, bind_loopback: bool) -> Self {
        Self {
            token: token.trim().to_owned(),
            allowed_origins: env_list(ALLOWED_ORIGINS_ENV),
            allowed_hosts: env_list(ALLOWED_HOSTS_ENV),
            validate_host: bind_loopback,
            https_only: false,
            trusted_proxies: Vec::new(),
        }
    }

    /// 0.4.0: activa el modo "sólo HTTPS detrás de proxy" con su lista de
    /// proxies de confianza (encadenado tras [`HttpAuth::new`]).
    #[must_use]
    pub fn con_https(mut self, https_only: bool, trusted_proxies: Vec<IpNet>) -> Self {
        self.https_only = https_only;
        self.trusted_proxies = trusted_proxies;
        self
    }

    /// ¿El modo sólo-HTTPS está activo? (banner de arranque).
    #[must_use]
    pub fn https_only(&self) -> bool {
        self.https_only
    }

    /// Chequeo completo de una petición (0.4.0, en este orden):
    /// sólo-HTTPS (peer IP + `X-Forwarded-Proto`) → Bearer (tiempo
    /// constante) → Origin → Host. Con key, el `Authorization` se acepta
    /// como `Bearer <key>` exacto. `peer` es la IP del socket aceptado (el
    /// accept loop del transporte la pasa); `forwarded_proto` es la
    /// cabecera `X-Forwarded-Proto` cruda.
    pub fn check(
        &self,
        peer: IpAddr,
        forwarded_proto: Option<&str>,
        authorization: Option<&str>,
        origin: Option<&str>,
        host: &str,
    ) -> Result<(), AuthError> {
        // Sólo-HTTPS ANTES del token: una petición que no llegó por el
        // proxy de confianza NO se procesa (la key ni se evalúa → 403 seco).
        if self.https_only && !self.forwarded_https(peer, forwarded_proto) {
            return Err(AuthError::ForbiddenHttps);
        }
        if !self.token.is_empty() {
            // El scheme NO distingue mayúsculas (RFC 7235): se divide en el
            // PRIMER espacio y se compara `Bearer` sin caso; el resto
            // (recortado) es el token (review 0.4.0: `bearer <key>` era
            // rechazado a pesar de ser válido).
            let presented = authorization.and_then(|value| {
                let (scheme, token) = value.trim().split_once(' ')?;
                scheme
                    .eq_ignore_ascii_case("Bearer")
                    .then_some(token.trim())
            });
            match presented {
                Some(token) if constant_time_eq(token.as_bytes(), self.token.as_bytes()) => {}
                _ => return Err(AuthError::Unauthorized),
            }
        }
        if let Some(origin) = origin
            && !origin_allowed(origin, &self.allowed_origins)
        {
            return Err(AuthError::ForbiddenOrigin(origin.to_owned()));
        }
        if self.validate_host && !host_allowed(host, &self.allowed_hosts) {
            return Err(AuthError::ForbiddenHost(host.to_owned()));
        }
        Ok(())
    }

    /// ¿La petición llegó por HTTPS de verdad? Dos condiciones EN AND: el
    /// peer es un proxy de confianza (su IP cae en [`HttpAuth::trusted_proxies`])
    /// y la cabecera `X-Forwarded-Proto` dice exactamente `https` (tras
    /// recortar, case-insensitive). Un peer NO confiable con cabecera
    /// `https` se trata como falsificada → `false`.
    fn forwarded_https(&self, peer: IpAddr, forwarded_proto: Option<&str>) -> bool {
        let proxy_de_confianza = self.trusted_proxies.iter().any(|net| net.contains(peer));
        let dice_https = forwarded_proto
            .map(str::trim)
            .is_some_and(|value| value.eq_ignore_ascii_case("https"));
        proxy_de_confianza && dice_https
    }
}

// ---------------------------------------------------------------------------
// HTTP/1.1 mínimo + despacho MCP
// ---------------------------------------------------------------------------

/// Petición HTTP/1.1 parseada (sólo lo que el servidor MCP necesita).
#[derive(Debug)]
struct HttpRequest {
    method: String,
    target: String,
    /// Cabeceras (nombre en minúsculas, valor recortado).
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpRequest {
    /// Primera cabecera con ese nombre (minúsculas).
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// `X-Forwarded-Proto` de la petición. FAIL-CLOSED ante ambigüedad
    /// (review 0.4.0): si la cabecera aparece MÁS de una vez —p. ej. un
    /// cliente malicioso enviando `https` + `http` para confundir al
    /// parser— se trata como AUSENTE, con lo que en modo sólo-HTTPS la
    /// petición recibe 403. Un proxy legítimo nunca la duplica. El resto
    /// de cabeceras (incluida `Authorization`) sigue aceptando la primera
    /// aparición: el endurecimiento es SOLO de esta cabecera.
    fn forwarded_proto(&self) -> Option<&str> {
        let mut coincidencias = self
            .headers
            .iter()
            .filter(|(name, _)| name == "x-forwarded-proto");
        let valor = coincidencias.next()?.1.as_str();
        coincidencias.next().is_none().then_some(valor)
    }
}

/// Respuesta HTTP (el `reason` se deriva del estado).
struct HttpResponse {
    status: u16,
    /// Cabeceras extra (nombre, valor).
    headers: Vec<(&'static str, String)>,
    body: Option<Vec<u8>>,
}

impl std::fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

impl HttpResponse {
    fn new(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: None,
        }
    }

    fn reason(&self) -> &'static str {
        match self.status {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            413 => "Payload Too Large",
            415 => "Unsupported Media Type",
            431 => "Request Header Fields Too Large",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            _ => "Error",
        }
    }

    fn with_header(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }

    fn with_json(mut self, body: Vec<u8>) -> Self {
        self.headers
            .push(("Content-Type", "application/json".to_owned()));
        self.body = Some(body);
        self
    }

    /// Cuerpo de texto plano (p. ej. el 403 "HTTPS required" de 0.4.0).
    fn with_text(mut self, body: &str) -> Self {
        self.headers
            .push(("Content-Type", "text/plain; charset=utf-8".to_owned()));
        self.body = Some(body.as_bytes().to_vec());
        self
    }
}

/// Registro de sesiones MCP (id → parámetros del initialize).
struct SessionRegistry {
    sessions: Mutex<std::collections::HashMap<String, InitializeRequestParams>>,
    order: Mutex<std::collections::VecDeque<String>>,
}

impl SessionRegistry {
    fn new() -> Self {
        Self {
            sessions: Mutex::new(std::collections::HashMap::new()),
            order: Mutex::new(std::collections::VecDeque::new()),
        }
    }

    /// Crea una sesión para `params` y devuelve su id (expulsa la más
    /// antigua si se supera [`MAX_SESSIONS`]).
    fn create(&self, params: InitializeRequestParams) -> String {
        let id = new_session_id();
        {
            let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let mut order = self.order.lock().unwrap_or_else(|p| p.into_inner());
            sessions.insert(id.clone(), params);
            order.push_back(id.clone());
            while order.len() > MAX_SESSIONS
                && let Some(oldest) = order.pop_front()
            {
                sessions.remove(&oldest);
            }
        }
        id
    }

    /// Parámetros de una sesión viva (clonados).
    fn get(&self, id: &str) -> Option<InitializeRequestParams> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
    }

    /// Termina una sesión; `true` si existía.
    fn remove(&self, id: &str) -> bool {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id)
            .is_some();
        if removed {
            self.order
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|entry| entry != id);
        }
        removed
    }
}

/// Estado compartido del servidor HTTP (autenticación, sesiones y prototipo
/// del servidor MCP que se clona por petición).
struct HttpMcpState {
    auth: HttpAuth,
    sessions: SessionRegistry,
    prototype: BotServer,
}

/// Sirve MCP por HTTP/1.1 hasta que `shutdown` se cierra (SIGTERM/SIGINT).
///
/// Cada conexión aceptada se atiende en su PROPIA tarea (un cliente lento no
/// bloquea al resto) y se cierra tras responder (sin keep-alive).
pub async fn serve_http<S>(
    listener: tokio::net::TcpListener,
    prototype: BotServer,
    auth: HttpAuth,
    shutdown: S,
) -> Result<(), CliError>
where
    S: Future<Output = ()> + Send,
{
    let state = std::sync::Arc::new(HttpMcpState {
        auth,
        sessions: SessionRegistry::new(),
        prototype,
    });
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        tokio::select! {
            _ = shutdown.as_mut() => return Ok(()),
            accepted = listener.accept() => {
                let (stream, peer) = accepted.map_err(CliError::Io)?;
                let state = state.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve_connection(stream, peer, &state).await {
                        tracing::warn!(%error, "conexión HTTP MCP terminó con error");
                    }
                });
            }
        }
    }
}

/// Una conexión TCP completa: UNA petición HTTP/1.1, respuesta y cierre.
/// `peer` es la dirección del cliente (el accept loop la entrega): el
/// chequeo sólo-HTTPS la necesita para evaluar los proxies de confianza.
async fn serve_connection(
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    state: &HttpMcpState,
) -> Result<(), std::io::Error> {
    use tokio::io::BufReader;
    let mut reader = BufReader::new(stream);
    match read_request(&mut reader).await? {
        ReadOutcome::Closed => Ok(()), // EOF antes de la petición: cliente muerto
        ReadOutcome::Overload(status) => {
            write_response(reader.get_mut(), HttpResponse::new(status)).await
        }
        ReadOutcome::Request { head, body } => {
            let request = match parse_request(head, body) {
                Ok(request) => request,
                Err(response) => {
                    write_response(reader.get_mut(), response).await?;
                    return Ok(());
                }
            };
            let response = handle_request(request, peer, state).await;
            write_response(reader.get_mut(), response).await
        }
    }
}

/// Resultado de leer una petición de la conexión.
enum ReadOutcome {
    /// EOF limpio antes de cualquier byte.
    Closed,
    /// Petición demasiado grande (431 head / 413 cuerpo).
    Overload(u16),
    /// Petición completa: head crudo + cuerpo.
    Request { head: Vec<u8>, body: Vec<u8> },
}

/// Lee head + cuerpo de una petición con plazos de E/S.
async fn read_request<R>(reader: &mut R) -> Result<ReadOutcome, std::io::Error>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt as _;
    let mut head: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = find_subslice(&head, b"\r\n\r\n") {
            break pos + 4;
        }
        if head.len() + chunk.len() > MAX_HEAD_BYTES {
            return Ok(ReadOutcome::Overload(431));
        }
        let n = match tokio::time::timeout(IO_TIMEOUT, reader.read(&mut chunk)).await {
            Ok(result) => result?,
            Err(_) => return Err(std::io::Error::other("timeout leyendo la cabecera")),
        };
        if n == 0 {
            return if head.is_empty() {
                Ok(ReadOutcome::Closed)
            } else {
                Err(std::io::Error::other("EOF a mitad de la cabecera"))
            };
        }
        head.extend_from_slice(&chunk[..n]);
    };
    let body_start = head.split_off(head_end);

    // Content-Length del head (parse_request valida la sintaxis completa).
    let head_text = String::from_utf8_lossy(&head).to_string();
    let content_length = head_text
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        return Ok(ReadOutcome::Overload(413));
    }
    let mut body = body_start;
    while body.len() < content_length {
        let want = (content_length - body.len()).min(chunk.len());
        let n = match tokio::time::timeout(IO_TIMEOUT, reader.read(&mut chunk[..want])).await {
            Ok(result) => result?,
            Err(_) => return Err(std::io::Error::other("timeout leyendo el cuerpo")),
        };
        if n == 0 {
            return Err(std::io::Error::other("EOF a mitad del cuerpo"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Ok(ReadOutcome::Request { head, body })
}

/// Parsea head+body; error → respuesta HTTP inmediata (400/501).
fn parse_request(head: Vec<u8>, body: Vec<u8>) -> Result<HttpRequest, HttpResponse> {
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_ascii_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpResponse::new(400));
    };
    if version != "HTTP/1.1" {
        // HTTP/2 (prefacio binario) u otra versión: no soportado aquí.
        return Err(HttpResponse::new(501));
    }
    let headers: Vec<(String, String)> = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            let name = name.trim().to_ascii_lowercase();
            if name.is_empty() || name.contains(' ') {
                return None;
            }
            Some((name, value.trim().to_owned()))
        })
        .collect();
    if headers.is_empty() {
        return Err(HttpResponse::new(400));
    }
    if headers.iter().any(|(name, _)| name == "transfer-encoding") {
        return Err(HttpResponse::new(501));
    }
    Ok(HttpRequest {
        method: method.to_ascii_uppercase(),
        target: target.to_owned(),
        headers,
        body,
    })
}

/// Enruta una petición ya parseada: auth (peer IP + XFP → key → Origin →
/// Host) → método → despacho MCP.
async fn handle_request(
    request: HttpRequest,
    peer: SocketAddr,
    state: &HttpMcpState,
) -> HttpResponse {
    // Auth primero: 401/403 antes de revelar nada del transporte.
    // `forwarded_proto` (no `header`) para el fail-closed ante XFP duplicada.
    let forwarded_proto = request.forwarded_proto();
    let authorization = request.header("authorization");
    let origin = request.header("origin");
    let host = request.header("host").unwrap_or("");
    if let Err(error) = state
        .auth
        .check(peer.ip(), forwarded_proto, authorization, origin, host)
    {
        let mut response = HttpResponse::new(error.status());
        if matches!(error, AuthError::Unauthorized) {
            response = response.with_header(
                "WWW-Authenticate",
                "Bearer realm=\"bot-edicion\"".to_owned(),
            );
        }
        if matches!(error, AuthError::ForbiddenHttps) {
            // 0.4.0: el 403 del modo sólo-HTTPS lleva cuerpo explicativo
            // (bilingüe, sin detalles del transporte).
            response = response.with_text("HTTPS required / se requiere HTTPS");
        }
        return response;
    }

    if request.target != MCP_PATH {
        return HttpResponse::new(404);
    }

    match request.method.as_str() {
        "POST" => handle_post(request, state).await,
        "DELETE" => {
            let id = request.header("mcp-session-id").unwrap_or_default();
            if id.is_empty() {
                HttpResponse::new(400)
            } else if state.sessions.remove(id) {
                HttpResponse::new(200)
            } else {
                HttpResponse::new(404)
            }
        }
        // GET (SSE de servidor→cliente): este servidor no hace push; la
        // spec permite responder 405.
        _ => HttpResponse::new(405).with_header("Allow", "POST, DELETE".to_owned()),
    }
}

/// POST: valida contenido, parsea el JSON-RPC y despacha. FASE 0
/// (rendimiento): alrededor del despacho se mide la petición y se emite
/// UNA línea de métricas (target `perf` + JSONL si la env lo pide). Las
/// salidas ANTES del despacho (415 de Content-Type, JSON inválido) no
/// emiten, ni tampoco las que cortan dentro del Request antes de tocar el
/// servicio (400 de versión MCP, 404 de sesión desconocida): no ejecutan
/// nada medible.
async fn handle_post(request: HttpRequest, state: &HttpMcpState) -> HttpResponse {
    let content_type = request.header("content-type").unwrap_or_default();
    if !content_type.is_empty()
        && !content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/json")
    {
        return HttpResponse::new(415);
    }
    let message: ClientJsonRpcMessage = match serde_json::from_slice(&request.body) {
        Ok(message) => message,
        Err(error) => return bad_request(format!("cuerpo JSON-RPC inválido: {error}")),
    };

    // FASE 0: el chequeo de auth YA terminó en `handle_request` — aquí SOLO
    // se añade el medidor, sin reordenar ni tocar la lógica. method/tool
    // salen del JSON GENÉRICO del cuerpo (ya en memoria): el body es el
    // JSON-RPC canónico, así que no dependemos del serde de rmcp ni
    // re-codificamos el mensaje tipado ya parseado.
    let t0 = Instant::now();
    let req_bytes = request.body.len();
    let (rpc_method, tool) = metodo_y_tool(&request.body);
    // Peek que NO conecta (D8): stats sólo si la conexión YA está viva.
    let before_stats = peek_stats(&state.prototype);

    match message {
        ClientJsonRpcMessage::Request(jsonrpc_request) => {
            let is_initialize =
                matches!(jsonrpc_request.request, ClientRequest::InitializeRequest(_));
            // Versión de protocolo declarada en cabecera (spec 2025-06-18):
            // presente pero no soportada → 400.
            if let Some(version) = request.header("mcp-protocol-version")
                && !is_supported_version(version)
            {
                return bad_request(format!("MCP-Protocol-Version no soportada: {version}"));
            }

            // Sesión: por cabecera, o nueva en el initialize, o efímera
            // (cliente stateless: su sesión efímera no cruza peticiones
            // — documentado en el módulo).
            let session_header = request.header("mcp-session-id");
            let (session_id, peer_info, new_session) = if let Some(id) = session_header {
                match state.sessions.get(id) {
                    Some(params) => (id.to_owned(), Some(params), false),
                    None => return HttpResponse::new(404),
                }
            } else if is_initialize {
                let ClientRequest::InitializeRequest(ref init) = jsonrpc_request.request else {
                    unreachable!("is_initialize implica InitializeRequest")
                };
                let params = init.params.clone();
                let id = state.sessions.create(params.clone());
                (id, Some(params), true)
            } else {
                (
                    new_session_id(),
                    Some(stateless_peer_info(request.header("mcp-protocol-version"))),
                    false,
                )
            };

            // FASE 0: identidad para la métrica (sólo nombres, jamás
            // argumentos). Se mueve al primer brazo que la consuma.
            let ident = PerfIdent {
                session_id: &session_id,
                method: rpc_method.as_deref().unwrap_or_default(),
                tool: tool.as_deref(),
            };

            let server = state.prototype.clone().with_session(session_id.clone());
            let (transport, mut receiver) =
                OneshotTransport::<RoleServer>::new(ClientJsonRpcMessage::Request(jsonrpc_request));
            // Mismo patrón que rmcp en modo stateless: el loop vive en su
            // tarea y la respuesta llega por el canal del OneshotTransport.
            let service = serve_directly(server, transport, peer_info);
            tokio::spawn(async move {
                let _ = service.waiting().await;
            });

            let response = tokio::time::timeout(REQUEST_TIMEOUT, async {
                loop {
                    match receiver.recv().await {
                        Some(rmcp::model::ServerJsonRpcMessage::Response(response)) => {
                            return Some(rmcp::model::ServerJsonRpcMessage::Response(response));
                        }
                        Some(rmcp::model::ServerJsonRpcMessage::Error(error)) => {
                            return Some(rmcp::model::ServerJsonRpcMessage::Error(error));
                        }
                        // Notificaciones previas a la respuesta (progreso):
                        // se descartan (documentado en el módulo).
                        Some(_) => continue,
                        None => return None,
                    }
                }
            })
            .await;

            match response {
                Ok(Some(message)) => match serde_json::to_vec(&message) {
                    Ok(body) => {
                        // FASE 0: el brazo feliz emite SIEMPRE una línea
                        // (wall incluye la serialización; deltas entre el
                        // peek de stats antes y después del despacho).
                        let wall_ms = ms_desde(t0);
                        let after_stats = peek_stats(&state.prototype);
                        emit_metric(
                            ident,
                            wall_ms,
                            req_bytes,
                            body.len(),
                            respuesta_es_error(&body),
                            before_stats,
                            after_stats,
                        );
                        let mut response = HttpResponse::new(200).with_json(body);
                        if new_session {
                            response = response.with_header("Mcp-Session-Id", session_id);
                        }
                        response
                    }
                    Err(error) => {
                        tracing::error!(%error, "serializando respuesta MCP");
                        fallo_metric(ident, t0, req_bytes, before_stats);
                        HttpResponse::new(500)
                    }
                },
                Ok(None) => {
                    tracing::error!("el servicio MCP cerró sin respuesta terminal");
                    fallo_metric(ident, t0, req_bytes, before_stats);
                    HttpResponse::new(500)
                }
                Err(_) => {
                    // Timeout: best-effort (is_error=true, resp_bytes=0 y
                    // sin deltas: la petición falló).
                    fallo_metric(ident, t0, req_bytes, before_stats);
                    HttpResponse::new(500)
                }
            }
        }
        // Notificaciones (p. ej. notifications/initialized): aceptadas.
        ClientJsonRpcMessage::Notification(_) => HttpResponse::new(202),
        // Un servidor stateless no tiene peticiones server→cliente vivas.
        ClientJsonRpcMessage::Response(_) | ClientJsonRpcMessage::Error(_) => {
            bad_request("un servidor MCP sin push no acepta respuestas JSON-RPC".to_owned())
        }
    }
}

// ---------------------------------------------------------------------------
// FASE 0: métricas por petición (perf.rs)
// ---------------------------------------------------------------------------

/// Identidad de la petición para el registro de métricas: SOLO nombres
/// (método JSON-RPC, tool) y el id de sesión — jamás argumentos.
struct PerfIdent<'a> {
    session_id: &'a str,
    method: &'a str,
    tool: Option<&'a str>,
}

/// Arma el `ToolCallRecord` con los deltas antes→después y lo emite
/// ([`perf::emit`]: tracing target `perf` + JSONL si la env lo pide).
/// Best-effort: jamás afecta a la petición.
fn emit_metric(
    ident: PerfIdent<'_>,
    wall_ms: u64,
    req_bytes: usize,
    resp_bytes: usize,
    is_error: bool,
    before: Option<ConnStats>,
    after: Option<ConnStats>,
) {
    let delta = perf::stats_delta(before, after);
    let record = perf::ToolCallRecord {
        ts_unix_ms: perf::unix_now_ms(),
        session_id: ident.session_id.to_owned(),
        method: ident.method.to_owned(),
        tool: ident.tool.map(str::to_owned),
        wall_ms,
        req_bytes,
        resp_bytes,
        is_error,
        commands_delta: delta.commands,
        rate_wait_ms_delta: delta.rate_wait_ms,
        net_wait_ms_delta: delta.net_wait_ms,
        book_refresh_ms_delta: delta.book_refresh_ms,
        floods_delta: delta.floods,
        reconnects_delta: delta.reconnects,
        current_rate: delta.current_rate,
        was_disconnected: before.is_none(),
    };
    perf::emit(&record);
}

/// Brazo de error (500/timeout): best-effort con `is_error = true`,
/// `resp_bytes = 0` y SIN deltas (`after = None`: la petición falló).
fn fallo_metric(ident: PerfIdent<'_>, t0: Instant, req_bytes: usize, before: Option<ConnStats>) {
    emit_metric(ident, ms_desde(t0), req_bytes, 0, true, before, None);
}

/// Stats de la conexión viva SIN conectar nada (peek perezoso D8): `None`
/// si no hay perfil actual, la celda está vacía o hay una conexión EN
/// CURSO. `None` también marca `was_disconnected` en el registro.
fn peek_stats(server: &BotServer) -> Option<ConnStats> {
    server
        .profiles()
        .current_if_connected()
        .map(|perfil| perfil.connection().stats())
}

/// ms transcurridos desde `t0` (saturado a u64).
fn ms_desde(t0: Instant) -> u64 {
    u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Extrae (método JSON-RPC, nombre de tool) del CUERPO crudo de la
/// petición. Vía deliberada: parsear el body a `serde_json::Value`
/// genérico — el cuerpo YA es el JSON-RPC canónico, así que no dependemos
/// del serde de rmcp ni re-codificamos el mensaje tipado ya parseado.
/// `tool` SOLO para `tools/call` (`params.name`); jamás se mira
/// `arguments` (privacidad del módulo).
fn metodo_y_tool(body: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return (None, None);
    };
    let method = value
        .get("method")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let tool = if method.as_deref() == Some("tools/call") {
        value
            .get("params")
            .and_then(|params| params.get("name"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    } else {
        None
    };
    (method, tool)
}

/// ¿La respuesta es un error? Error JSON-RPC de protocolo (campo `error` a
/// nivel superior) o resultado de tool marcado `isError: true` (spec MCP).
/// Body no-JSON → tratamos como error (no debería ocurrir: se acaba de
/// serializar).
fn respuesta_es_error(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return true;
    };
    if value.get("error").is_some() {
        return true;
    }
    value
        .get("result")
        .and_then(|result| result.get("isError"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// `peer_info` sintetizado para peticiones stateless sin sesión: la versión
/// de la cabecera (default `2025-03-26`), mismo criterio que rmcp.
fn stateless_peer_info(protocol_version: Option<&str>) -> InitializeRequestParams {
    let version: ProtocolVersion = protocol_version
        .and_then(|value| {
            serde_json::from_value(serde_json::Value::String(value.trim().to_owned())).ok()
        })
        .unwrap_or_default();
    InitializeRequestParams::new(ClientCapabilities::default(), Implementation::default())
        .with_protocol_version(version)
}

/// ¿La versión de la cabecera está entre las conocidas por rmcp?
fn is_supported_version(version: &str) -> bool {
    let parsed: Option<ProtocolVersion> =
        serde_json::from_value(serde_json::Value::String(version.trim().to_owned())).ok();
    parsed.is_some_and(|parsed| {
        ProtocolVersion::KNOWN_VERSIONS
            .iter()
            .any(|known| known.as_str() == parsed.as_str())
    })
}

/// 400 con cuerpo JSON corto (mensajes de protocolo, no de tools).
fn bad_request(message: String) -> HttpResponse {
    let body = format!(
        "{{\"error\":{}}}",
        serde_json::to_string(&message).unwrap_or_else(|_| "\"?\"".to_owned())
    );
    HttpResponse::new(400).with_json(body.into_bytes())
}

/// Escribe la respuesta y cierra (sin keep-alive; documentado arriba).
async fn write_response<W>(writer: &mut W, response: HttpResponse) -> Result<(), std::io::Error>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt as _;
    let reason = response.reason();
    let HttpResponse {
        status,
        headers,
        body,
    } = response;
    let body = body.unwrap_or_default();
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Connection: close\r\n\r\n");
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

/// Búsqueda de subsecuencia (std no la trae para `&[u8]`).
pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- token_from_env / constant_time_eq ----

    #[test]
    fn constant_time_eq_acepta_iguales_y_rechaza_distintos() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeX"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn new_session_id_es_16_hex() {
        let id = new_session_id();
        assert_eq!(id.len(), SESSION_HEX_LEN);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(new_session_id(), id);
    }

    // ---- Origin / Host ----

    #[test]
    fn origin_loopback_aceptado_y_cruzado_rechazado() {
        let extra = vec!["https://panel.example.com".to_owned()];
        for origin in [
            "http://localhost:3000",
            "http://127.0.0.1:5173",
            "https://localhost",
            "http://[::1]:8080",
            "http://0.0.0.0:8765",
            "https://panel.example.com",
        ] {
            assert!(origin_allowed(origin, &extra), "debe pasar: {origin}");
        }
        for origin in [
            "https://evil.example.com",
            "http://192.168.1.4:8080",
            "null",
            "",
            "https://panel.example.com.evil.io",
        ] {
            assert!(!origin_allowed(origin, &extra), "debe RECHAZARSE: {origin}");
        }
        // "null" sólo con permiso explícito.
        assert!(origin_allowed("null", &["null".to_owned()]));
    }

    #[test]
    fn host_permitido_para_bind_loopback() {
        let extra = vec!["bot-edicion:8765".to_owned()];
        for host in [
            "127.0.0.1:8765",
            "localhost:8765",
            "[::1]:8765",
            "bot-edicion:8765",
        ] {
            assert!(host_allowed(host, &extra), "debe pasar: {host}");
        }
        for host in ["evil.example.com:8765", "192.168.1.4", "attacker.invalid"] {
            assert!(!host_allowed(host, &extra), "debe RECHAZARSE: {host}");
        }
    }

    // ---- HttpAuth.check ----

    /// Longitud fija de los tokens de prueba (antes era el hex generado).
    const TEST_TOKEN_LEN: usize = 64;

    /// IP del peer en los tests: loopback (confiable en el default).
    fn peer_loopback() -> IpAddr {
        "127.0.0.1".parse().expect("ip de loopback")
    }

    /// IP externa de prueba (TEST-NET-3, jamás confiable en el default).
    fn peer_externa() -> IpAddr {
        "203.0.113.9".parse().expect("ip externa")
    }

    /// Proxies de confianza por defecto (loopback + rangos privados).
    fn proxies_default() -> Vec<IpNet> {
        parse_trusted_proxies(DEFAULT_TRUSTED_PROXIES).expect("default de proxies")
    }

    /// Auth SIN token (sólo tests: el arranque exige key desde 0.4.0).
    fn auth() -> HttpAuth {
        HttpAuth::new(String::new(), true)
    }

    /// Auth CON token configurado por la env.
    fn auth_con_token() -> HttpAuth {
        HttpAuth::new("a".repeat(TEST_TOKEN_LEN), true)
    }

    #[test]
    fn auth_sin_token_acepta_y_origin_sigue_bloqueando() {
        // Sin `Authorization` → 200 (el initialize completa su round-trip).
        assert!(
            auth()
                .check(peer_loopback(), None, None, None, "127.0.0.1:8765")
                .is_ok()
        );
        // Una cabecera Authorization sobrante se IGNORA (sigue siendo 200).
        assert!(
            auth()
                .check(
                    peer_loopback(),
                    None,
                    Some("Bearer lo-que-sea"),
                    None,
                    "127.0.0.1:8765"
                )
                .is_ok()
        );
        // Origin extranjero → 403, igual que siempre.
        let error = auth()
            .check(
                peer_loopback(),
                None,
                None,
                Some("https://evil.example.com"),
                "127.0.0.1:8765",
            )
            .expect_err("origin cruzado");
        assert!(matches!(error, AuthError::ForbiddenOrigin(_)));
        // Host no-loopback con bind loopback → 403, igual que siempre.
        let error = auth()
            .check(peer_loopback(), None, None, None, "evil.example.com:8765")
            .expect_err("host cruzado");
        assert!(matches!(error, AuthError::ForbiddenHost(_)));
    }

    #[test]
    fn auth_token_configurado_exige_bearer_exacto() {
        let token = "a".repeat(TEST_TOKEN_LEN);
        let bearer = format!("Bearer {token}");

        // Env con token + cabecera ausente → 401.
        let error = auth_con_token()
            .check(peer_loopback(), None, None, None, "127.0.0.1:8765")
            .expect_err("sin token");
        assert_eq!(error, AuthError::Unauthorized);
        // Env con token + valor erróneo → 401.
        let error = auth_con_token()
            .check(
                peer_loopback(),
                None,
                Some("Bearer no-es-el-token"),
                None,
                "127.0.0.1:8765",
            )
            .expect_err("token malo");
        assert_eq!(error, AuthError::Unauthorized);
        // Esquema que no es Bearer → 401.
        let error = auth_con_token()
            .check(
                peer_loopback(),
                None,
                Some("Basic dXNlcjpwYXNz"),
                None,
                "127.0.0.1:8765",
            )
            .expect_err("esquema malo");
        assert_eq!(error, AuthError::Unauthorized);
        // Env con token + valor exacto → 200.
        assert!(
            auth_con_token()
                .check(peer_loopback(), None, Some(&bearer), None, "127.0.0.1:8765")
                .is_ok()
        );
        // Origin cruzado CON token válido → 403 (la spec manda sobre el token).
        let error = auth_con_token()
            .check(
                peer_loopback(),
                None,
                Some(&bearer),
                Some("https://evil.example.com"),
                "127.0.0.1:8765",
            )
            .expect_err("origin cruzado");
        assert!(matches!(error, AuthError::ForbiddenOrigin(_)));
    }

    #[test]
    fn auth_bearer_esquema_case_insensitive() {
        // Review 0.4.0 (M1): el scheme no distingue mayúsculas (RFC 7235);
        // `bearer`/`BEARER` deben valer lo mismo que `Bearer`.
        let token = "a".repeat(TEST_TOKEN_LEN);
        let auth = auth_con_token();
        for esquema in ["Bearer", "bearer", "BEARER", "bEaReR"] {
            let cabecera = format!("{esquema} {token}");
            assert!(
                auth.check(
                    peer_loopback(),
                    None,
                    Some(&cabecera),
                    None,
                    "127.0.0.1:8765"
                )
                .is_ok(),
                "scheme {esquema} debe aceptarse"
            );
        }
        // Un scheme distinto sigue → 401, aunque el token sea el correcto.
        let error = auth
            .check(
                peer_loopback(),
                None,
                Some(&format!("Basic {token}")),
                None,
                "127.0.0.1:8765",
            )
            .expect_err("scheme Basic");
        assert_eq!(error, AuthError::Unauthorized);
        // "Bearer" sin token detrás (sin espacio) también → 401.
        let error = auth
            .check(
                peer_loopback(),
                None,
                Some("Bearer"),
                None,
                "127.0.0.1:8765",
            )
            .expect_err("bearer sin token");
        assert_eq!(error, AuthError::Unauthorized);
    }

    #[test]
    fn auth_token_solo_espacios_equivale_a_sin_auth() {
        let relaxed = HttpAuth::new("   ".to_owned(), false);
        assert!(
            relaxed
                .check(peer_loopback(), None, None, None, "bot-edicion:8765")
                .is_ok()
        );
        // El token se recorta en `new`: valores con espacios en los bordes
        // comparan igual que su forma recortada.
        let padded = HttpAuth::new(format!("  {0}  ", "b".repeat(32)), false);
        let bearer = format!("Bearer {}", "b".repeat(32));
        assert!(
            padded
                .check(
                    peer_loopback(),
                    None,
                    Some(&bearer),
                    None,
                    "bot-edicion:8765"
                )
                .is_ok()
        );
    }

    // ---- Validación de arranque (0.4.0) ----

    #[test]
    fn validate_token_exige_longitud_y_da_pista_sin_valor() {
        // Vacía y ausente → error con la pista de generación.
        for vacia in ["", "   "] {
            let error = validate_token(vacia).expect_err("key vacía");
            let texto = error.to_string();
            assert!(
                texto.contains("openssl rand -hex 32"),
                "pista ausente: {texto}"
            );
            assert!(texto.contains(HTTP_TOKEN_ENV), "env ausente: {texto}");
        }
        // 31 caracteres → error; 32 exactos → Ok (el límite es inclusivo).
        // Review 0.4.0: el error de key corta NO revela la longitud recibida
        // (sólo el mínimo y la pista de generación).
        let error = validate_token(&"x".repeat(31)).expect_err("key corta");
        let texto = error.to_string();
        assert!(
            texto.contains("openssl rand -hex 32"),
            "pista ausente: {texto}"
        );
        assert!(
            !texto.contains("31"),
            "longitud filtrada en el error: {texto}"
        );
        assert!(validate_token(&"x".repeat(32)).is_ok());
        assert!(validate_token(&"y".repeat(64)).is_ok());
        // Se recorta antes de medir.
        assert!(validate_token(&format!("  {}  ", "z".repeat(32))).is_ok());
    }

    #[test]
    fn bool_estricta_solo_true_false() {
        // Ausente/vacía → false (sin error).
        assert!(!bool_estricta(None).expect("ausente"));
        assert!(!bool_estricta(Some("")).expect("vacía"));
        assert!(!bool_estricta(Some("   ")).expect("sólo espacios"));
        // true/false case-insensitive, con y sin espacios.
        assert!(bool_estricta(Some("true")).expect("true"));
        assert!(bool_estricta(Some("TRUE")).expect("TRUE"));
        assert!(bool_estricta(Some(" True ")).expect("con espacios"));
        assert!(!bool_estricta(Some("false")).expect("false"));
        assert!(!bool_estricta(Some("False")).expect("False"));
        // Cualquier otro valor → error (el bot no arranca).
        for malo in ["1", "0", "yes", "no", "si", "on", "verdadero"] {
            let error = bool_estricta(Some(malo)).expect_err(malo);
            assert!(
                error.to_string().contains("true") && error.to_string().contains("false"),
                "el error debe decir que sólo vale true/false: {error}"
            );
        }
    }

    // ---- CIDR a mano (IpNet) ----

    #[test]
    fn cidr_ipv4_contiene_dentro_y_fuera() {
        let net = IpNet::parse("10.0.0.0/8").expect("cidr v4");
        assert!(net.contains("10.1.2.3".parse().expect("ip")));
        assert!(net.contains("10.0.0.0".parse().expect("ip")));
        assert!(!net.contains("11.0.0.1".parse().expect("ip")));
        assert!(!net.contains("192.168.1.4".parse().expect("ip")));
        // Prefijos intermedios y /0.
        let net = IpNet::parse("192.168.0.0/16").expect("cidr v4 /16");
        assert!(net.contains("192.168.255.254".parse().expect("ip")));
        assert!(!net.contains("192.169.0.0".parse().expect("ip")));
        let todo = IpNet::parse("0.0.0.0/0").expect("cidr v4 /0");
        assert!(todo.contains("203.0.113.9".parse().expect("ip")));
        // IP suelta = /32: sólo ella misma.
        let solo = IpNet::parse("::1").expect("ip suelta");
        assert!(solo.contains("::1".parse().expect("ip")));
        assert!(!solo.contains("::2".parse().expect("ip")));
        // Familias mezcladas → false.
        let v4 = IpNet::parse("127.0.0.0/8").expect("v4");
        assert!(!v4.contains("::1".parse().expect("ip")));
        let v6 = IpNet::parse("::1").expect("v6");
        assert!(!v6.contains("127.0.0.1".parse().expect("ip")));
    }

    #[test]
    fn cidr_ipv6_mapeado_de_ipv4_matchea_la_red_v4() {
        // Review 0.4.0 (M2): un peer `::ffff:a.b.c.d` (v4-mapped, típico con
        // bind dual-stack `::`) se normaliza a IPv4 antes de comparar.
        let net = IpNet::parse("172.16.0.0/12").expect("cidr v4");
        assert!(
            net.contains("::ffff:172.17.0.1".parse().expect("ip")),
            "v4-mapped dentro de la red v4 debe matchear"
        );
        assert!(net.contains("::ffff:172.31.255.254".parse().expect("ip")));
        assert!(
            !net.contains("::ffff:8.8.8.8".parse().expect("ip")),
            "v4-mapped fuera de la red v4 NO debe matchear"
        );
        // IPv6 puro no cambia: sigue comparándose sólo contra redes v6
        // (el mapeo sólo afecta al formato `::ffff:x.x.x.x`).
        assert!(!net.contains("::1".parse().expect("ip")));
        let v6 = IpNet::parse("fd00::/8").expect("cidr v6");
        assert!(!v6.contains("::ffff:172.17.0.1".parse().expect("ip")));
        assert!(v6.contains("fdab::1".parse().expect("ip")));
    }

    #[test]
    fn cidr_ipv6_y_rangos_de_confianza_del_default() {
        let net = IpNet::parse("fd00::/8").expect("cidr v6");
        assert!(net.contains("fdab:1234::5".parse().expect("ip")));
        assert!(!net.contains("fe80::1".parse().expect("ip")));
        let solo = IpNet::parse("2001:db8::1/128").expect("cidr v6 /128");
        assert!(solo.contains("2001:db8::1".parse().expect("ip")));
        assert!(!solo.contains("2001:db8::2".parse().expect("ip")));
        // El default del producto: loopback + privados, v4 y v6.
        let default = parse_trusted_proxies(DEFAULT_TRUSTED_PROXIES).expect("default");
        let dentro = [
            "127.0.0.1",
            "::1",
            "10.20.30.40",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.4",
        ];
        let fuera = ["203.0.113.9", "8.8.8.8", "172.32.0.1", "9.9.9.9"];
        for ip in dentro {
            let ip: IpAddr = ip.parse().expect("ip");
            assert!(
                default.iter().any(|net| net.contains(ip)),
                "{ip} debe ser proxy de confianza por defecto"
            );
        }
        for ip in fuera {
            let ip: IpAddr = ip.parse().expect("ip");
            assert!(
                !default.iter().any(|net| net.contains(ip)),
                "{ip} NO debe ser proxy de confianza por defecto"
            );
        }
    }

    #[test]
    fn parse_trusted_proxies_rechaza_basura_y_acepta_espacios() {
        // Espacios y entradas vacías se toleran.
        assert!(
            parse_trusted_proxies("  10.0.0.0/8 , , ::1  ")
                .expect("lista válida")
                .len()
                == 2
        );
        for mala in [
            "no-es-una-ip",
            "10.0.0.0/33",
            "::1/129",
            "10.0.0.0/-1",
            "10.0.0.0/x",
            "300.1.2.3",
            "10.0.0.0/8/ocho",
        ] {
            let error = parse_trusted_proxies(mala).expect_err(mala);
            assert!(
                error.to_string().contains(TRUSTED_PROXIES_ENV),
                "el error nombra la env: {error}"
            );
        }
    }

    // ---- Modo sólo-HTTPS en `check` (0.4.0) ----

    /// Auth con token + modo sólo-HTTPS activo (proxies por defecto).
    fn auth_https_only() -> HttpAuth {
        auth_con_token().con_https(true, proxies_default())
    }

    #[test]
    fn https_only_exige_xfp_desde_proxy_de_confianza() {
        let bearer = format!("Bearer {}", "a".repeat(TEST_TOKEN_LEN));

        // Peer confiable (loopback) + XFP: https → Ok (trim y mayúsculas da igual).
        assert!(
            auth_https_only()
                .check(
                    peer_loopback(),
                    Some("https"),
                    Some(&bearer),
                    None,
                    "127.0.0.1:8765"
                )
                .is_ok()
        );
        assert!(
            auth_https_only()
                .check(
                    peer_loopback(),
                    Some(" HTTPS "),
                    Some(&bearer),
                    None,
                    "127.0.0.1:8765"
                )
                .is_ok()
        );
        // Peer confiable SIN cabecera → 403 https.
        assert_eq!(
            auth_https_only()
                .check(peer_loopback(), None, Some(&bearer), None, "127.0.0.1:8765")
                .expect_err("sin XFP"),
            AuthError::ForbiddenHttps
        );
        // Peer confiable con XFP: http → 403 https (el proxy declara HTTP claro).
        assert_eq!(
            auth_https_only()
                .check(
                    peer_loopback(),
                    Some("http"),
                    Some(&bearer),
                    None,
                    "127.0.0.1:8765"
                )
                .expect_err("XFP http"),
            AuthError::ForbiddenHttps
        );
        // Peer NO confiable CON XFP: https → 403 (cabecera falsificada: ignorada).
        assert_eq!(
            auth_https_only()
                .check(
                    peer_externa(),
                    Some("https"),
                    Some(&bearer),
                    None,
                    "127.0.0.1:8765"
                )
                .expect_err("peer externo"),
            AuthError::ForbiddenHttps
        );
        // El chequeo https va ANTES del token: sin cabecera de auth Y sin
        // XFP se responde 403 https (no 401 — nada se procesa).
        assert_eq!(
            auth_https_only()
                .check(peer_loopback(), None, None, None, "127.0.0.1:8765")
                .expect_err("sin nada"),
            AuthError::ForbiddenHttps
        );
        // Una vez pasado el chequeo https, el token sigue mandando (401).
        assert_eq!(
            auth_https_only()
                .check(peer_loopback(), Some("https"), None, None, "127.0.0.1:8765")
                .expect_err("sin bearer"),
            AuthError::Unauthorized
        );
    }

    #[test]
    fn sin_https_only_la_cabecera_xfp_se_ignora() {
        let bearer = format!("Bearer {}", "a".repeat(TEST_TOKEN_LEN));
        let relax = auth_con_token().con_https(false, proxies_default());
        // XFP http / ausente / https falsificada desde peer externo: da igual,
        // la cabecera NO se mira (comportamiento exacto de 0.3.x).
        for xfp in [None, Some("http"), Some("https")] {
            assert!(
                relax
                    .check(peer_externa(), xfp, Some(&bearer), None, "127.0.0.1:8765")
                    .is_ok(),
                "con https_only=false la XFP {xfp:?} se ignora"
            );
        }
    }

    /// Canario (D7): el valor de la key JAMÁS aparece en los textos de error
    /// de auth ni en los mensajes de validación de arranque.
    #[test]
    fn la_key_jamas_aparece_en_errores_ni_banner() {
        let secreto = "SECRETO-canario-0_4";
        let auth = HttpAuth::new(secreto.to_owned(), false);
        // Token malo → 401 cuyo Display no contiene la key.
        let error = auth
            .check(peer_loopback(), None, Some("Bearer otro"), None, "h:1")
            .expect_err("token malo");
        assert!(
            !error.to_string().contains(secreto),
            "la key filtró en el error 401: {error}"
        );
        // 403 https tampoco (no depende de la key).
        let https = auth.con_https(true, proxies_default());
        let error = https
            .check(
                peer_loopback(),
                None,
                Some(&format!("Bearer {secreto}")),
                None,
                "h:1",
            )
            .expect_err("sin XFP");
        assert!(
            !error.to_string().contains(secreto),
            "la key filtró en el error 403 https: {error}"
        );
        // Validación de arranque: error de key corta sin revelar el valor.
        let error = validate_token(secreto).expect_err("key corta");
        assert!(
            !error.to_string().contains(secreto),
            "la key filtró en el error de arranque: {error}"
        );
    }

    // ---- parse_request ----

    #[test]
    fn parse_una_peticion_post_completa() {
        let head =
            b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nAuthorization: Bearer x\r\nContent-Length: 2\r\n\r\n"
                .to_vec();
        let request = parse_request(head, b"{}".to_vec()).expect("petición válida");
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "/mcp");
        assert_eq!(request.header("host"), Some("127.0.0.1:8765"));
        assert_eq!(request.header("authorization"), Some("Bearer x"));
        assert_eq!(request.body, b"{}");
    }

    #[test]
    fn parse_rechaza_basura_y_chunked() {
        assert!(parse_request(b"basura\r\n\r\n".to_vec(), vec![]).is_err());
        let head = b"POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        let error = parse_request(head, vec![]).expect_err("chunked");
        assert_eq!(error.status, 501);
    }

    #[test]
    fn parse_xfp_duplicada_se_trata_como_ausente_y_da_403_https() {
        // Review 0.4.0 (M3): `X-Forwarded-Proto` duplicada → ambigua → se
        // trata como AUSENTE (fail-closed); en modo sólo-HTTPS eso es 403,
        // aunque el peer sea un proxy de confianza y el token sea válido.
        let duplicada = b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n\
             X-Forwarded-Proto: https\r\nX-Forwarded-Proto: http\r\nContent-Length: 2\r\n\r\n"
            .to_vec();
        let request = parse_request(duplicada, b"{}".to_vec()).expect("petición válida");
        assert_eq!(request.forwarded_proto(), None, "duplicada = ausente");
        // La ambigüedad basta: dos veces el MISMO valor también se rechaza.
        let doble_https = b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n\
             X-Forwarded-Proto: https\r\nX-Forwarded-Proto: https\r\nContent-Length: 2\r\n\r\n"
            .to_vec();
        let request = parse_request(doble_https, b"{}".to_vec()).expect("petición válida");
        assert_eq!(request.forwarded_proto(), None);
        // Una sola vez sigue funcionando (trim del parser intacto).
        let simple = b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n\
             X-Forwarded-Proto: https\r\nContent-Length: 2\r\n\r\n"
            .to_vec();
        let request = parse_request(simple, b"{}".to_vec()).expect("petición válida");
        assert_eq!(request.forwarded_proto(), Some("https"));
        // Efecto completo en `check`: peer confiable + token válido + XFP
        // duplicada → 403 https (y no 401: nada se procesa).
        let bearer = format!("Bearer {}", "a".repeat(TEST_TOKEN_LEN));
        assert_eq!(
            auth_https_only()
                .check(peer_loopback(), None, Some(&bearer), None, "127.0.0.1:8765")
                .expect_err("XFP duplicada"),
            AuthError::ForbiddenHttps
        );
    }

    // ---- FASE 0: métricas por petición (handle_post) ----

    /// Directorio temporal único, borrado al soltarlo (misma receta que los
    /// tests de integración).
    struct DirTemporal(std::path::PathBuf);

    impl DirTemporal {
        fn nuevo(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("el reloj avanza")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bot-edicion-http-auth-{tag}-{}-{nanos}",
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

    /// POST `tools/list` IN-PROCESS (sin socket): `handle_post` emite UNA
    /// línea al JSONL apuntado por la env, con method/tamaños correctos,
    /// `was_disconnected` (perfil offline, peek sin conexión) y SIN nada
    /// sensible (arguments/Bearer jamás).
    #[tokio::test]
    async fn handle_post_tools_list_emite_una_linea_perf() {
        // Tokio Mutex a propósito: el guard CRUZA el await de handle_post
        // (ver la doc del lock en perf.rs).
        let _guard = crate::perf::perf_env_lock().lock().await;
        let tmp = DirTemporal::nuevo("perf-tools-list");
        let jsonl = tmp.ruta().join("perf.jsonl");
        // Data dir OFFLINE: el perfil `local` nunca se conecta (D8: el peek
        // no fuerza la conexión).
        std::fs::write(
            tmp.ruta().join("profiles.toml"),
            "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n",
        )
        .expect("escribir profiles.toml");
        let manager = std::sync::Arc::new(
            crate::server::ProfileManager::open(tmp.ruta()).expect("abrir perfiles"),
        );
        let state = HttpMcpState {
            auth: HttpAuth::new(String::new(), true),
            sessions: SessionRegistry::new(),
            prototype: BotServer::new("local".to_owned(), manager),
        };

        let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_vec();
        let head = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let request = parse_request(head.into_bytes(), body).expect("petición válida");

        // Con la env apuntando al JSONL temporal: UNA línea. La env se
        // restaura siempre (cerrojo compartido con los tests de perf.rs).
        let previo = std::env::var(crate::perf::PERF_LOG_ENV).ok();
        unsafe { std::env::set_var(crate::perf::PERF_LOG_ENV, &jsonl) };
        let response = handle_post(request, &state).await;
        match previo {
            Some(valor) => unsafe { std::env::set_var(crate::perf::PERF_LOG_ENV, valor) },
            None => unsafe { std::env::remove_var(crate::perf::PERF_LOG_ENV) },
        }

        assert_eq!(response.status, 200, "tools/list debe responder 200");
        let contenido = std::fs::read_to_string(&jsonl).expect("el JSONL debe existir");
        let lineas: Vec<&str> = contenido.lines().collect();
        assert_eq!(lineas.len(), 1, "UNA línea por petición: {contenido}");
        let record: crate::perf::ToolCallRecord =
            serde_json::from_str(lineas[0]).expect("línea JSONL válida");
        assert_eq!(record.method, "tools/list");
        assert_eq!(record.tool, None, "tools/list no lleva tool");
        assert!(!record.is_error, "tools/list OK no es error");
        assert!(record.resp_bytes > 0, "hubo cuerpo de respuesta");
        assert!(record.wall_ms < 60_000, "offline: respuesta inmediata");
        assert!(record.was_disconnected, "peek sin conexión viva → true");
        assert_eq!(record.commands_delta, 0, "sin conexión: deltas a cero");
        // Privacidad: sin argumentos ni material sensible en la línea.
        assert!(!contenido.contains("arguments"));
        assert!(!contenido.contains("Bearer"));
    }
}
