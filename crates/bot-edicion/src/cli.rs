//! CLI del Bot Edicion (tarea 1.6, clap derive) y despacho de subcommands.
//!
//! FASE 5 (tarea 5.1): `serve` arranca el servidor MCP (HTTP local por
//! defecto —D2— o `--stdio`). 0.4.0: la key Bearer (`BOT_EDICION_HTTP_TOKEN`)
//! es OBLIGATORIA para el HTTP (el arranque la valida en `server.rs`); el
//! puerto sale de `BOT_EDICION_PORT` (default 8765) y un `--bind` explícito
//! gana sobre `0.0.0.0:$PORT`. TAREA 6.1: `health` (chequeo de vida para el
//! healthcheck de compose): POST initialize con el Bearer de la env y, si
//! `BOT_EDICION_HTTPS_ONLY=true`, con la cabecera `X-Forwarded-Proto: https`
//! (corre desde el loopback del contenedor: IP de confianza); sólo un 200
//! con `result` JSON-RPC vale como sano; sin `--url` apunta a
//! `127.0.0.1:$BOT_EDICION_PORT`. El resto del despacho no cambia.
//!
//! Convención de salida: el progreso de las operaciones vivas va a stdout y
//! los errores a stderr (main los imprime). `identity export` es la
//! excepción con stdout puro (solo el valor sensible).

use bed_conn::connection::ConnectParams;
use bed_conn::secrets::AgeFileStore;
use clap::{Parser, Subcommand, ValueEnum};

use crate::data;
use crate::enroll;
use crate::error::CliError;
use crate::http_auth;
use crate::live;
use crate::profiles;
use crate::server;

/// Bot Edicion: administra servidores TeaSpeak como cliente (sin ServerQuery).
#[derive(Debug, Parser)]
#[command(name = "bot-edicion", version, about)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Enrola una identidad como admin con una privilege key.
    ///
    /// La key se lee de BOT_EDICION_PRIVILEGE_KEY o, si falta, se pide por
    /// stdin (una línea). NO existe flag para la key (decisión D7) y su valor
    /// jamás se imprime ni se guarda.
    Enroll(EnrollArgs),
    /// Gestión de perfiles (profiles.toml).
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Operaciones sobre la identidad cifrada de un perfil.
    Identity {
        #[command(subcommand)]
        command: IdentityCommand,
    },
    /// Grupos protegidos G2: solo modificables aquí, jamás por la IA.
    Protect {
        #[command(subcommand)]
        command: ProtectCommand,
    },
    /// Arranca el servidor MCP (FASE 5): HTTP local (D2) o `--stdio`.
    Serve(ServeArgs),
    /// Chequeo de vida del servidor MCP (tarea 6.1): lo usa el healthcheck de
    /// compose. Exit 0 = hay un proceso MCP sirviendo en `--url`.
    Health(HealthArgs),
}

/// Modo de handshake (decisión D4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliMode {
    /// Prueba TeaClient y cae a TS3 si falla.
    Auto,
    /// Flag -teaspeak + versión/plataforma de TeaClient.
    Teaspeak,
    /// Defaults de la librería (handshake de TeamSpeak 3).
    Ts3,
}

impl From<CliMode> for profiles::ClientMode {
    fn from(mode: CliMode) -> Self {
        match mode {
            CliMode::Auto => profiles::ClientMode::Auto,
            CliMode::Teaspeak => profiles::ClientMode::Teaspeak,
            CliMode::Ts3 => profiles::ClientMode::Ts3,
        }
    }
}

/// Argumentos de `enroll`.
#[derive(Debug, clap::Args)]
pub struct EnrollArgs {
    /// Nombre del perfil a crear o actualizar en profiles.toml.
    #[arg(long)]
    pub profile: String,
    /// Host del servidor TeaSpeak (UDP).
    #[arg(long)]
    pub host: String,
    /// Puerto UDP del servidor.
    #[arg(long)]
    pub port: u16,
    /// Modo de handshake (D4). Default: auto.
    #[arg(long, value_enum)]
    pub client_mode: Option<CliMode>,
    /// Prefijo de nickname (D9): "<prefijo> (EDITOR)". Default: "Bot Edicion".
    #[arg(long)]
    pub nickname_prefix: Option<String>,
    /// Importar una identidad existente (archivo export TS3 EN CLARO) en vez
    /// de crear una fresca; p. ej. la de un admin preexistente.
    #[arg(long)]
    pub import_identity: Option<std::path::PathBuf>,
}

#[derive(Debug, Subcommand)]
enum ProfileCommand {
    /// Lista los perfiles: nombre, host:puerto, modo y nº de grupos protegidos.
    List,
    /// Elimina un perfil de profiles.toml (la identidad cifrada se conserva).
    Remove {
        /// Nombre del perfil.
        name: String,
    },
    /// Conecta con la identidad enrolada y verifica los grupos protegidos (G2).
    Test {
        /// Nombre del perfil.
        name: String,
    },
    /// Cambia el prefijo de nickname (D9) del perfil en profiles.toml.
    ///
    /// El nickname vivo del EDITOR es "<prefijo> (EDITOR)" y se lee cuando el
    /// servicio conecta: tras el cambio hay que reiniciar el servicio (docker
    /// restart) para que el bot lo use; no hace falta re-enrolar.
    SetNickname {
        /// Nombre del perfil.
        profile: String,
        /// Nuevo prefijo (1..=20 caracteres; el sufijo " (EDITOR)" añade 9).
        prefix: String,
    },
}

#[derive(Debug, Subcommand)]
enum IdentityCommand {
    /// Imprime la export string de la identidad del perfil (¡SENSIBLE!).
    ///
    /// La export string contiene la clave privada: imprimir es filtrar. Se
    /// escribe SOLA en stdout para que
    /// `bot-edicion identity export --profile p > identidad.txt` produzca un
    /// archivo importable directamente en un cliente TS3/TeaSpeak.
    Export {
        /// Nombre del perfil.
        #[arg(long)]
        profile: String,
    },
}

#[derive(Debug, Subcommand)]
enum ProtectCommand {
    /// Añade sgids a los grupos protegidos (G2) del perfil.
    Add {
        /// Nombre del perfil.
        profile: String,
        /// Ids de grupo de servidor (sgid).
        #[arg(value_name = "SGID")]
        sgids: Vec<u32>,
    },
    /// Quita sgids de los grupos protegidos (G2) del perfil.
    ///
    /// IMPORTANTE (hallazgo 4 del review de seguridad): el arranque de
    /// `serve` vuelve a proteger AUTOMÁTICAMENTE todo grupo de servidor cuyo
    /// nombre contenga "admin" (unión G2). Este comando sólo quita ids
    /// añadidos a mano; los grupos de nombre "admin" se re-protegen en cada
    /// arranque — renombra el grupo en el servidor si no debe estar.
    Remove {
        /// Nombre del perfil.
        profile: String,
        /// Ids de grupo de servidor (sgid).
        #[arg(value_name = "SGID")]
        sgids: Vec<u32>,
    },
    /// Lista los grupos protegidos (G2) del perfil.
    ///
    /// La lista del perfil es la base; `serve` añade en runtime los grupos
    /// de nombre "admin" (hallazgo 4, ver `serve`).
    List {
        /// Nombre del perfil.
        profile: String,
    },
}

/// Argumentos de `serve` (tarea 5.1, D2).
#[derive(Debug, clap::Args)]
pub struct ServeArgs {
    /// Perfil de profiles.toml a pre-seleccionar como ACTUAL (default: el
    /// único que exista; 0.3.0: con 0 o varios perfiles y sin este flag el
    /// servidor ARRANCA IGUAL y el perfil se elige en caliente con la tool
    /// `server_connect`).
    #[arg(long)]
    pub profile: Option<String>,
    /// Dirección HTTP de escucha (0.4.0): un valor EXPLÍCITO gana; si no se
    /// pasa, el servidor escucha en `0.0.0.0:<BOT_EDICION_PORT>` (default
    /// 8765 — el contenedor mapea el puerto). Quien corra el binario en el
    /// HOST y quiera quedarse en loopback debe usar `--bind 127.0.0.1:8765`.
    /// `BOT_EDICION_BIND_IP` NO la lee este binario: es cosa del compose de
    /// entrega (interfaz del host donde Docker publica el puerto).
    #[arg(long)]
    pub bind: Option<String>,
    /// Transporte stdio (para clientes MCP sin HTTP): el protocolo MCP va
    /// por stdin/stdout y no se arranca el servidor HTTP.
    #[arg(long)]
    pub stdio: bool,
    /// Directorio de datos (default: BOT_EDICION_DATA_DIR o
    /// ./.data/bot-edicion).
    #[arg(long, value_name = "PATH")]
    pub data_dir: Option<std::path::PathBuf>,
}

/// Plazo TOTAL del chequeo (conectar + responder): el healthcheck de compose
/// usa `timeout: 5s`, dejando margen sobre estos 3 s.
const HEALTH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Argumentos de `health` (tarea 6.1).
#[derive(Debug, clap::Args)]
pub struct HealthArgs {
    /// URL del endpoint MCP a sondear. Sin este flag (0.4.0) apunta a
    /// `http://127.0.0.1:<BOT_EDICION_PORT>/mcp` (default 8765): la MISMA
    /// resolución de puerto que `serve`.
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Directorio de datos del proceso servido: SOLO informativo en la línea
    /// de éxito (el chequeo es de red y no toca ese directorio). Default:
    /// BOT_EDICION_DATA_DIR o ./.data/bot-edicion; en la imagen de entrega la
    /// ENV fija /data.
    #[arg(long, value_name = "PATH")]
    pub data_dir: Option<std::path::PathBuf>,
}

impl Cli {
    /// Despacha el subcommand (FASE 5: `serve`).
    pub async fn run(self) -> Result<(), CliError> {
        match self.command {
            Command::Enroll(args) => enroll::run(args).await,
            Command::Profile { command } => match command {
                ProfileCommand::List => profile_list(),
                ProfileCommand::Remove { name } => profile_remove(&name),
                ProfileCommand::Test { name } => profile_test(&name).await,
                ProfileCommand::SetNickname { profile, prefix } => {
                    profile_set_nickname(&profile, &prefix)
                }
            },
            Command::Identity { command } => match command {
                IdentityCommand::Export { profile } => identity_export(&profile),
            },
            Command::Protect { command } => match command {
                ProtectCommand::Add { profile, sgids } => protect_edit(&profile, &sgids, true),
                ProtectCommand::Remove { profile, sgids } => protect_edit(&profile, &sgids, false),
                ProtectCommand::List { profile } => protect_list(&profile),
            },
            Command::Serve(args) => server::run_serve(&args).await,
            Command::Health(args) => health(&args),
        }
    }
}

/// `health`: chequeo de vida para el healthcheck de compose (tarea 6.1).
///
/// Semántica deliberadamente MÍNIMA: un POST HTTP/1.1 artesano sobre
/// TcpStream (sin dependencias nuevas; el servidor también habla HTTP/1.1 a
/// mano, ver `http_auth.rs`) con un JSON-RPC `initialize` que lleva la
/// cabecera `Authorization: Bearer` con el valor de la env
/// `BOT_EDICION_HTTP_TOKEN` cuando existe — la MISMA env que lee `serve`
/// (MAJOR-1 del review; desde 0.4.0 esa key es OBLIGATORIA, así que el
/// sondeo la lleva siempre en los despliegues reales). 0.4.0: con
/// `BOT_EDICION_HTTPS_ONLY=true` añade `X-Forwarded-Proto: https` (el
/// sondeo corre desde el loopback del contenedor: IP de confianza en el
/// default de proxies). Sin `--url` apunta a `127.0.0.1:$BOT_EDICION_PORT`.
/// El valor del token jamás se imprime. Sólo vale como sano un **200 con
/// `result` JSON-RPC**: un initialize completo demuestra que el proceso MCP
/// está SIRVIENDO, que es lo único que un healthcheck debe decidir. NO
/// comprueba la conexión TeaSpeak (es perezosa, D8) ni el contenido del
/// data dir.
///
/// Fallo → `CliError` (stderr + exit 1, que Docker interpreta como unhealthy):
/// URL malformada, DNS, conexión rechazada, timeout (3 s), respuesta que no
/// empieza por `HTTP/`, estado ≠ 200 o cuerpo sin `result`.
fn health(args: &HealthArgs) -> Result<(), CliError> {
    // 0.4.0: sin `--url` el sondeo apunta a 127.0.0.1:<BOT_EDICION_PORT>
    // (default 8765) — la MISMA resolución de puerto que `serve`.
    let url = match &args.url {
        Some(url) => url.clone(),
        None => format!("http://127.0.0.1:{}/mcp", server::port_from_env()?),
    };
    let (host, port, path) = parse_http_url(&url)?;
    // 0.4.0: booleano ESTRICTO; inválido → el sondeo falla igual que
    // fallaría el arranque de `serve` con esa env.
    let https_only = http_auth::https_only_from_env()?;
    health_probe(&host, port, &path, https_only)?;
    let dir = data::data_dir_with(args.data_dir.clone());
    println!(
        "health: ok — initialize 200 con result en {} (data dir: {})",
        url,
        dir.display()
    );
    Ok(())
}

/// Sondeo MCP: POST initialize con el Bearer de la env (MAJOR-1) y, si
/// `https_only`, con `X-Forwarded-Proto: https` (0.4.0); sano sólo con
/// 200 + `result` JSON-RPC. Cualquier otro estado o cuerpo falla con el
/// motivo exacto.
fn health_probe(host: &str, port: u16, path: &str, https_only: bool) -> Result<(), CliError> {
    use std::io::{Read as _, Write as _};
    use std::net::ToSocketAddrs as _;

    let addresses: Vec<std::net::SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|error| CliError::Message(format!("health: no pude resolver {host}: {error}")))?
        .collect();
    if addresses.is_empty() {
        return Err(CliError::Message(format!(
            "health: {host} no resolvió a ninguna dirección"
        )));
    }

    // Presupuesto único de 3 s para TODO el chequeo (DNS incluido): el
    // healthcheck de compose corta a los 5 s y reporta timeout.
    let deadline = std::time::Instant::now() + HEALTH_TIMEOUT;
    let restante = || -> Result<std::time::Duration, CliError> {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            Err(CliError::Message(format!(
                "health: el chequeo superó el plazo de {HEALTH_TIMEOUT:?}"
            )))
        } else {
            Ok(left)
        }
    };

    // Conectar probando cada dirección resuelta dentro del mismo presupuesto.
    let mut ultimo: Option<std::io::Error> = None;
    let mut stream = None;
    for address in addresses {
        match std::net::TcpStream::connect_timeout(&address, restante()?) {
            Ok(con) => {
                stream = Some(con);
                break;
            }
            Err(error) => ultimo = Some(error),
        }
    }
    let mut stream = stream.ok_or_else(|| {
        CliError::Message(format!(
            "health: no pude conectar a {host}:{port} en {HEALTH_TIMEOUT:?}: {}",
            ultimo
                .map(|error| error.to_string())
                .unwrap_or_else(|| "se agotó el plazo".to_owned())
        ))
    })?;

    stream
        .set_write_timeout(Some(restante()?))
        .map_err(|error| CliError::Message(format!("health: {error}")))?;
    // initialize con auth (MAJOR-1): si la env `BOT_EDICION_HTTP_TOKEN`
    // trae una key (la MISMA que lee `serve`), se envía como Bearer — un
    // servidor sano con auth exigida responde 200 en vez de 401. Sin env la
    // petición no lleva la cabecera. El valor de la key JAMÁS se imprime.
    // 0.4.0: con `BOT_EDICION_HTTPS_ONLY=true` se añade la cabecera
    // `X-Forwarded-Proto: https` que ese modo exige (el sondeo corre desde
    // el loopback del contenedor: IP de confianza en el default).
    let token = http_auth::token_from_env();
    let authorization = if token.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    let xfp = if https_only {
        "X-Forwarded-Proto: https\r\n"
    } else {
        ""
    };
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"bot-edicion-health","version":"0.0.1"}}}"#;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\n\
         User-Agent: bot-edicion-health\r\n{authorization}{xfp}Content-Type: application/json\r\n\
         Accept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).map_err(|error| {
        CliError::Message(format!(
            "health: no pude enviar el POST a {host}:{port}: {error}"
        ))
    })?;

    stream
        .set_read_timeout(Some(restante()?))
        .map_err(|error| CliError::Message(format!("health: {error}")))?;
    // Se lee el head hasta el doble CRLF y LUEGO el cuerpo según
    // Content-Length: no se depende del cierre del peer (un RST del
    // mini-servidor tras responder no debe romper el chequeo).
    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = http_auth::find_subslice(&raw, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).map_err(|error| {
            CliError::Message(format!(
                "health: sin respuesta HTTP de {host}:{port} en {HEALTH_TIMEOUT:?}: {error}"
            ))
        })?;
        if n == 0 {
            return Err(CliError::Message(format!(
                "health: {host}:{port} cerró la conexión sin respuesta HTTP completa"
            )));
        }
        raw.extend_from_slice(&chunk[..n]);
    };
    let (head, body_part) = raw.split_at(head_end);
    let head_text = String::from_utf8_lossy(head);
    let Some(linea) = head_text
        .lines()
        .next()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    else {
        return Err(CliError::Message(format!(
            "health: {host}:{port} cerró la conexión sin enviar respuesta HTTP"
        )));
    };
    if !linea.starts_with("HTTP/") {
        return Err(CliError::Message(format!(
            "health: la respuesta de {host}:{port} no es HTTP: {linea:?}"
        )));
    }
    let status: u16 = linea
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| {
            CliError::Message(format!(
                "health: línea de estado ilegible de {host}:{port}: {linea:?}"
            ))
        })?;
    if status != 200 {
        return Err(CliError::Message(format!(
            "health: {host}:{port} respondió {status} al initialize (se esperaba 200)"
        )));
    }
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
    let mut body = body_part.to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut chunk).map_err(|error| {
            CliError::Message(format!(
                "health: sin cuerpo HTTP completo de {host}:{port} en {HEALTH_TIMEOUT:?}: {error}"
            ))
        })?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let cuerpo = String::from_utf8_lossy(&body);
    let parsed: serde_json::Value = serde_json::from_str(cuerpo.trim()).map_err(|error| {
        CliError::Message(format!(
            "health: el cuerpo de {host}:{port} no es JSON válido: {error}"
        ))
    })?;
    if parsed.get("result").is_none() {
        return Err(CliError::Message(format!(
            "health: la respuesta de {host}:{port} no es un result JSON-RPC: {}",
            cuerpo.get(..cuerpo.len().min(120)).unwrap_or("?")
        )));
    }
    Ok(())
}

/// `http://host[:puerto][/ruta]` → (host, puerto, ruta+query).
///
/// Sólo http (sin TLS): el chequeo va siempre por red local dentro del
/// contenedor o del propio host. Puerto por defecto 80; los literales IPv6
/// van entre corchetes.
fn parse_http_url(url: &str) -> Result<(String, u16, String), CliError> {
    let Some(rest) = url.strip_prefix("http://") else {
        return Err(CliError::Message(format!(
            "health: la URL debe empezar por http:// (el chequeo no usa TLS): {url}"
        )));
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    if authority.is_empty() {
        return Err(CliError::Message(format!(
            "health: la URL no tiene host: {url}"
        )));
    }
    let (host, port) = if let Some(within) = authority.strip_prefix('[') {
        let Some((ipv6, after)) = within.split_once(']') else {
            return Err(CliError::Message(format!(
                "health: literal IPv6 sin cerrar (usa http://[::1]:8765/mcp): {url}"
            )));
        };
        let port = match after.strip_prefix(':') {
            Some(port) => parse_port(port, url)?,
            None => 80,
        };
        if ipv6.is_empty() {
            return Err(CliError::Message(format!(
                "health: la URL no tiene host: {url}"
            )));
        }
        (format!("[{ipv6}]"), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_owned(), parse_port(port, url)?),
            None => (authority.to_owned(), 80),
        }
    };
    if host.is_empty() || (!host.starts_with('[') && host.contains(':')) {
        return Err(CliError::Message(format!(
            "health: host inválido en la URL (IPv6 sólo entre corchetes): {url}"
        )));
    }
    Ok((host, port, path))
}

/// Puerto de una URL `health`; error claro si no es u16.
fn parse_port(text: &str, url: &str) -> Result<u16, CliError> {
    text.parse::<u16>()
        .map_err(|_| CliError::Message(format!("health: puerto inválido en {url}: {text:?}")))
}

/// `profile list`: tabla nombre / host:puerto / modo / protegidos.
fn profile_list() -> Result<(), CliError> {
    let dir = data::data_dir();
    let all = data::load_profiles(&dir)?;
    all.validate()?;
    println!(
        "{:<14} {:<26} {:<10} protegidos",
        "nombre", "host:puerto", "modo"
    );
    if all.profiles.is_empty() {
        println!("(sin perfiles: crea uno con `bot-edicion enroll`)");
        return Ok(());
    }
    for (name, profile) in &all.profiles {
        println!(
            "{:<14} {:<26} {:<10} {}",
            name,
            format!("{}:{}", profile.host, profile.port),
            mode_label(profile.client_mode),
            profile.protected_server_groups.len()
        );
    }
    Ok(())
}

/// `profile remove`: borra la entrada (la identidad cifrada se conserva).
fn profile_remove(name: &str) -> Result<(), CliError> {
    let name = data::validate_profile_name(name)?;
    let dir = data::data_dir();
    // Edición ATÓMICA (MAJOR 2 del review 0.3.0): load + remove + validate +
    // save bajo el cerrojo de persistencia; si el perfil no existe, el
    // fallo de la edición NADA escribe.
    data::update_profiles(&dir, |all| {
        if all.profiles.remove(&name).is_none() {
            return Err(perfil_no_existe(&name, &dir));
        }
        Ok(())
    })?;
    println!(
        "perfil '{name}' eliminado de {}; la identidad cifrada se conserva en {}",
        data::profiles_toml(&dir).display(),
        data::identity_file(&dir, &name).display()
    );
    Ok(())
}

/// `profile set-nickname`: cambia `nickname_prefix` (D9) del perfil en
/// profiles.toml, conservando el resto de campos y perfiles. El nickname vivo
/// "<prefijo> (EDITOR)" se lee al conectar (ver `live::editor_nickname`), así
/// que el cambio exige reiniciar el servicio para aplicarse.
fn profile_set_nickname(profile: &str, prefix: &str) -> Result<(), CliError> {
    let name = data::validate_profile_name(profile)?;
    if prefix.trim().is_empty() {
        return Err(CliError::Message(
            "el prefijo de nickname no puede estar vacío (de 1 a 20 caracteres)".to_owned(),
        ));
    }
    let dir = data::data_dir();
    // Edición ATÓMICA (MAJOR 2 del review 0.3.0): load + cambio + validate +
    // save bajo el cerrojo de persistencia; si el perfil no existe, nada se
    // escribe.
    data::update_profiles(&dir, |all| {
        let Some(entry) = all.profiles.get_mut(&name) else {
            return Err(perfil_no_existe(&name, &dir));
        };
        entry.nickname_prefix = prefix.to_owned();
        Ok(())
    })?;
    println!(
        "perfil '{name}': nickname_prefix = '{prefix}' (nickname resultante: '{}')",
        live::editor_nickname(prefix)
    );
    println!(
        "nota: reinicia el servicio (docker restart) para aplicarlo / \
         note: restart the service (docker restart) to apply"
    );
    Ok(())
}

/// `profile test`: conecta con la identidad enrolada (descifrada con
/// BOT_EDICION_MASTER_KEY) y verifica que los grupos protegidos (G2) siguen
/// presentes. Con reintentos de conexión (530/521 del fixture).
async fn profile_test(name: &str) -> Result<(), CliError> {
    let name = data::validate_profile_name(name)?;
    let dir = data::data_dir();
    let all = data::load_profiles(&dir)?;
    let profile = all
        .get(&name)
        .ok_or_else(|| perfil_no_existe(&name, &dir))?;
    let identity_path = data::identity_file(&dir, &name);
    if !identity_path.exists() {
        return Err(CliError::Message(format!(
            "el perfil '{name}' no tiene identidad enrolada: falta {} (ejecuta `bot-edicion enroll`)",
            identity_path.display()
        )));
    }
    // Master key resuelta (env → archivo → auto-generada): sin .env también.
    let master_key = data::master_key_resolved(&dir)?;
    let plaintext = AgeFileStore
        .load(&identity_path, &master_key)
        .map_err(data::identity_decrypt_error)?;
    let export = std::str::from_utf8(&plaintext).map_err(|_| {
        CliError::Message(format!(
            "la identidad descifrada de '{name}' no es UTF-8 válido"
        ))
    })?;
    let identity = bed_conn::identity::from_export_string(export)?;

    let nickname = live::editor_nickname(&profile.nickname_prefix);
    let address = format!("{}:{}", profile.host, profile.port);
    let params = ConnectParams::new(&address, &nickname, identity.clone())
        .client_mode(profile.client_mode.into())
        .rate_limit_cmds_per_sec(profile.rate_limit_cmds_per_sec);
    println!("probando el perfil '{name}' → {address}");
    let con = live::connect_with_retries(&params, &format!("profile test '{name}'")).await?;
    let mode_used = con.client_mode_used();
    let state = con.state();
    let own = live::own_client_info(&con, &nickname, &identity).await?;
    let groups = match own.cldbid {
        Some(cldbid) => match live::query_server_groups(&con, cldbid).await {
            Ok(groups) if !groups.is_empty() => groups,
            Ok(_) | Err(bed_conn::error::TsError::Empty { .. }) => {
                live::groups_without_names(&own.server_groups)
            }
            Err(error) => {
                let _ = con.disconnect().await;
                return Err(CliError::Message(format!(
                    "servergroupsbyclientid: {error}"
                )));
            }
        },
        None => Vec::new(),
    };
    con.disconnect()
        .await
        .map_err(|error| CliError::Message(format!("cierre: {error}")))?;

    let presentes: Vec<u32> = groups.iter().map(|(sgid, _)| *sgid).collect();
    let missing: Vec<u32> = profile
        .protected_server_groups
        .iter()
        .filter(|sgid| !presentes.contains(sgid))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(CliError::Message(format!(
            "la identidad del perfil '{name}' PERDIÓ los grupos protegidos {missing:?} \
             (grupos vistos: {presentes:?}); re-enrola con `bot-edicion enroll`"
        )));
    }
    println!("  modo usado:    {mode_used:?}");
    println!("  estado:        {state:?}");
    println!("  cldbid:        {:?}", own.cldbid);
    println!("  grupos:        {}", live::fmt_groups(&groups));
    if profile.protected_server_groups.is_empty() {
        println!("  protegidos G2: (ninguno configurado)");
    } else {
        println!(
            "  protegidos G2: {:?} presentes ✓",
            profile.protected_server_groups
        );
    }
    println!("perfil '{name}': OK");
    Ok(())
}

/// `identity export`: stdout con SOLO la export string (sensible; ver la
/// ayuda del subcommand). Cualquier error va a stderr con exit ≠ 0.
fn identity_export(profile: &str) -> Result<(), CliError> {
    let name = data::validate_profile_name(profile)?;
    let dir = data::data_dir();
    let all = data::load_profiles(&dir)?;
    if all.get(&name).is_none() {
        return Err(perfil_no_existe(&name, &dir));
    }
    let identity_path = data::identity_file(&dir, &name);
    if !identity_path.exists() {
        return Err(CliError::Message(format!(
            "el perfil '{name}' no tiene identidad enrolada: falta {}",
            identity_path.display()
        )));
    }
    // Master key resuelta (env → archivo → auto-generada): sin .env también.
    let master_key = data::master_key_resolved(&dir)?;
    let plaintext = AgeFileStore
        .load(&identity_path, &master_key)
        .map_err(data::identity_decrypt_error)?;
    let export = std::str::from_utf8(&plaintext).map_err(|_| {
        CliError::Message(format!(
            "la identidad descifrada de '{name}' no es UTF-8 válido"
        ))
    })?;
    println!("{export}");
    Ok(())
}

/// `protect add|remove`: edita `protected_server_groups` (G2) del perfil.
fn protect_edit(profile: &str, sgids: &[u32], add: bool) -> Result<(), CliError> {
    let name = data::validate_profile_name(profile)?;
    let dir = data::data_dir();
    // Edición ATÓMICA (MAJOR 2 del review 0.3.0): load + cambio + validate +
    // save bajo el cerrojo de persistencia; si el perfil no existe, nada se
    // escribe.
    let nuevos = data::update_profiles(&dir, |all| {
        let Some(entry) = all.profiles.get_mut(&name) else {
            return Err(perfil_no_existe(&name, &dir));
        };
        let mut set = entry.protected_server_groups.clone();
        if add {
            for sgid in sgids {
                if !set.contains(sgid) {
                    set.push(*sgid);
                }
            }
        } else {
            for sgid in sgids {
                set.retain(|actual| actual != sgid);
            }
        }
        set.sort_unstable();
        entry.protected_server_groups = set.clone();
        Ok(set)
    })?;
    println!("protegidos G2 de '{name}': {nuevos:?}");
    Ok(())
}

/// `protect list`: los sgids protegidos del perfil.
fn protect_list(profile: &str) -> Result<(), CliError> {
    let name = data::validate_profile_name(profile)?;
    let dir = data::data_dir();
    let all = data::load_profiles(&dir)?;
    let entry = all
        .get(&name)
        .ok_or_else(|| perfil_no_existe(&name, &dir))?;
    if entry.protected_server_groups.is_empty() {
        println!("protegidos G2 de '{name}': (ninguno)");
    } else {
        println!(
            "protegidos G2 de '{name}': {:?}",
            entry.protected_server_groups
        );
    }
    Ok(())
}

/// "Auto" → "auto" para la tabla de perfiles.
fn mode_label(mode: profiles::ClientMode) -> String {
    format!("{mode:?}").to_lowercase()
}

/// Error estándar de perfil inexistente.
fn perfil_no_existe(name: &str, dir: &std::path::Path) -> CliError {
    CliError::Message(format!(
        "el perfil '{name}' no existe en {} (mira los disponibles con `bot-edicion profile list`)",
        data::profiles_toml(dir).display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- parse_http_url (parser del chequeo `health`, tarea 6.1) ----

    #[test]
    fn parse_http_url_casos_validos() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:8765/mcp").expect("url estándar"),
            ("127.0.0.1".to_owned(), 8765, "/mcp".to_owned())
        );
        assert_eq!(
            parse_http_url("http://localhost").expect("sin puerto ni ruta"),
            ("localhost".to_owned(), 80, "/".to_owned())
        );
        assert_eq!(
            parse_http_url("http://[::1]:9999/mcp").expect("ipv6 entre corchetes"),
            ("[::1]".to_owned(), 9999, "/mcp".to_owned())
        );
        assert_eq!(
            parse_http_url("http://bot-edicion:8765/mcp?sesion=1").expect("con query"),
            ("bot-edicion".to_owned(), 8765, "/mcp?sesion=1".to_owned())
        );
    }

    #[test]
    fn parse_http_url_rechaza_lo_raro() {
        for url in [
            "https://127.0.0.1:8765/mcp", // el chequeo no usa TLS
            "127.0.0.1:8765/mcp",         // sin esquema
            "http:///mcp",                // sin host
            "http://127.0.0.1:chico/mcp", // puerto no numérico
            "http://127.0.0.1:99999/mcp", // puerto fuera de rango
            "http://[::1/mcp",            // ipv6 sin cerrar
            "http://::1/mcp",             // ipv6 sin corchetes
        ] {
            assert!(parse_http_url(url).is_err(), "debe rechazar: {url}");
        }
    }
}
