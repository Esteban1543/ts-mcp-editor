//! Spike de conexión FASE 0 (tareas 0.2 y 0.3 del plan).
//!
//! Comportamiento según `--mode`:
//!
//! * `ts3` / `teaspeak` (tarea 0.2): conecta como GUEST (sin privilege key) al
//!   servidor TeaSpeak local (1.5.6), imprime el estado y se mantiene
//!   `--stay-secs` conectado imprimiendo cada evento.
//!   - `ts3`      → handshake/defaults del protocolo TeamSpeak 3, sin flag.
//!   - `teaspeak` → flag `-teaspeak` en `clientinitiv` + version/plataforma
//!     de TeaClient (parches del fork 0003/0004).
//! * `enroll` (tarea 0.3): siempre en modo TeaClient. Conecta como GUEST,
//!   consulta sus grupos (`servergroupsbyclientid cldbid=<id>`), consume la
//!   privilege key de Server Admin (`privilegekeyuse`, con fallback crudo a
//!   `tokenuse`), re-consulta los grupos, se desconecta limpio, RE-conecta
//!   con la MISMA identidad (prueba de persistencia) y escribe
//!   `./.data/phase0/enrollment.json`. Como extra, re-envía la key ya
//!   consumida SIN return_code para capturar el error exacto que Fase 1
//!   necesita tratar.
//!
//! La key se lee de `--token-file` solo dentro del programa y NUNCA se
//! loguea: el fork redacta `token=<valor>` en el log de comandos (parche
//! 0006) y este binario tampoco la imprime ni la formatea en errores.
//!
//! NO es código de producción: es evidencia para el GO/NO-GO de FASE 0.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::prelude::*;
use tsclientlib::data::Connection as Book;
use tsclientlib::events::Event;
use tsclientlib::messages::OutMessageTrait;
use tsclientlib::messages::c2s::OutClientInfoRequestPart;
use tsclientlib::messages::c2s::OutPrivilegeKeyUsePart;
use tsclientlib::messages::c2s::OutServerGroupsByClientIdRequestPart;
use tsclientlib::messages::s2c::InMessage;
use tsclientlib::{
    ChannelId, ClientDbId, ClientId, CommandError, Connection, DisconnectOptions, Identity,
    MessageHandle, OutCommandExt, StreamItem, TsError, Version,
};
use tsproto_packets::packets::{Direction, Flags, OutCommand, PacketType};

mod caps;
mod real;

/// Límite para esperar la conexión (incluye el posible upgrade de nivel).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);
/// Espera máxima de eventos concretos (initserver tras clientinit, cierre).
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// Espera máxima de la respuesta (`error id=…` / notify) de un comando.
const CMD_TIMEOUT: Duration = Duration::from_secs(15);
/// Reintentos de la re-consulta de grupos tras usar la key (propagación).
const GROUP_QUERY_TRIES: usize = 5;
/// Pausa entre re-consultas de grupos.
const GROUP_QUERY_PAUSE: Duration = Duration::from_secs(1);

/// Grupos "Server Admin" del fixture local (evidencia de 0.2: 3/9).
const ADMIN_GROUPS: [u64; 2] = [3, 9];
/// Grupo de servidor por defecto del fixture (Guest).
const GUEST_GROUP: u64 = 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Ts3,
    Teaspeak,
    Enroll,
    Caps,
    RealEnroll,
    RealCaps,
}

impl Mode {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "ts3" => Ok(Self::Ts3),
            "teaspeak" => Ok(Self::Teaspeak),
            "enroll" => Ok(Self::Enroll),
            "caps" => Ok(Self::Caps),
            "real-enroll" => Ok(Self::RealEnroll),
            "real-caps" => Ok(Self::RealCaps),
            _ => Err(format!(
                "modo desconocido: {s} \
                 (usa ts3|teaspeak|enroll|caps|real-enroll|real-caps)"
            )),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Ts3 => "ts3",
            Self::Teaspeak => "teaspeak",
            Self::Enroll => "enroll",
            Self::Caps => "caps",
            Self::RealEnroll => "real-enroll",
            Self::RealCaps => "real-caps",
        }
    }
}

/// Modo de CLIENTE (handshake/version) usado por `--mode caps`.
/// `ts3` = defaults de TeamSpeak 3; `teaspeak` = flag `-teaspeak` +
/// login de TeaSpeak + version de TeaClient (D4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientMode {
    Ts3,
    Teaspeak,
}

impl ClientMode {
    pub(crate) fn parse(s: &str) -> Result<Self, String> {
        match s {
            "ts3" => Ok(Self::Ts3),
            "teaspeak" => Ok(Self::Teaspeak),
            _ => Err(format!("client-mode desconocido: {s} (usa ts3|teaspeak)")),
        }
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ts3 => "ts3",
            Self::Teaspeak => "teaspeak",
        }
    }
}

#[derive(Clone)]
struct Args {
    mode: Mode,
    address: String,
    identity: PathBuf,
    nickname: String,
    stay_secs: u64,
    client_version: String,
    client_platform: String,
    /// Solo modo enroll: privilege key de Server Admin (nunca se loguea).
    token_file: PathBuf,
    /// Solo modo caps: modo de cliente (handshake) de la matriz.
    client_mode: ClientMode,
}

const USAGE: &str = "uso: phase0-spike [--mode ts3|teaspeak|enroll|caps|real-enroll|real-caps] \
[--address HOST:PORT] [--identity RUTA] [--nickname NICK] [--stay-secs N] [--client-version V] \
[--client-platform P] [--token-file RUTA] [--client-mode ts3|teaspeak]

--mode            ts3 | teaspeak | enroll | caps | real-enroll | real-caps (default: teaspeak)
--address         default: teaspeak:9987 (los modos real-* la toman del entorno:
                  BOT_EDICION_REAL_HOST/PORT)
--identity        default: ./.data/phase0/identity.txt (se crea si no existe, 0600;
                  los modos real-* usan SIEMPRE ./.data/phase0/real_identity.txt)
--nickname        default: [mcp-test] phase0-spike
--stay-secs       segundos conectado antes de desconectar (default: 60;
                  solo modos ts3/teaspeak)
--client-version  modo teaspeak/enroll/caps: client_version de clientinit
                  (default: TeaClient 1.5.6-2 amd64)
--client-platform modo teaspeak/enroll/caps: client_platform de clientinit
                  (default: Linux)
--token-file      solo modo enroll: privilege key de Server Admin
                  (default: ./.data/teaspeak/admin_token.txt; se lee solo
                  dentro del programa y jamás se loguea)
--client-mode     solo modo caps: modo de cliente de la matriz
                  (ts3 | teaspeak; default: teaspeak)

--mode real-enroll (tarea 0.3R): enrola una identidad FRESCA como Server Admin
                  en el servidor REAL del usuario (coordenadas y key del
                  entorno; la key se consume UNA sola vez). Escribe
                  ./.data/phase0/real_enrollment.json.
--mode real-caps (tarea 0.4R): permissionlist del real en AMBOS modos de
                  cliente (data/live/permissionlist_<ver>_<modo>.json),
                  comparación vs el local 1.5.6 (docs/mode-comparison.md,
                  sección «Servidor real») y smoke de escritura [mcp-test]
                  con el guard activo. Requiere real-enroll previo.";

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        mode: Mode::Teaspeak,
        address: "teaspeak:9987".into(),
        identity: "./.data/phase0/identity.txt".into(),
        nickname: "[mcp-test] phase0-spike".into(),
        stay_secs: 60,
        client_version: "TeaClient 1.5.6-2 amd64".into(),
        client_platform: "Linux".into(),
        token_file: "./.data/teaspeak/admin_token.txt".into(),
        client_mode: ClientMode::Teaspeak,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("el argumento {arg} necesita un valor"))
        };
        match arg.as_str() {
            "--mode" => args.mode = Mode::parse(&value()?)?,
            "--address" => args.address = value()?,
            "--identity" => args.identity = PathBuf::from(value()?),
            "--nickname" => args.nickname = value()?,
            "--stay-secs" => {
                args.stay_secs = value()?
                    .parse()
                    .map_err(|e| format!("--stay-secs inválido: {e}"))?
            }
            "--client-version" => args.client_version = value()?,
            "--client-platform" => args.client_platform = value()?,
            "--token-file" => args.token_file = PathBuf::from(value()?),
            "--client-mode" => args.client_mode = ClientMode::parse(&value()?)?,
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            _ => return Err(format!("argumento desconocido: {arg}\n{USAGE}")),
        }
    }
    Ok(args)
}

fn main() -> ExitCode {
    // Evidencia en stderr; RUST_LOG permite afinar el filtro.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "tsclientlib=debug,tsproto=debug".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: no se pudo crear el runtime tokio: {e}");
            return ExitCode::FAILURE;
        }
    };

    let result = match args.mode {
        Mode::Enroll => runtime.block_on(run_enroll(&args)),
        Mode::Ts3 | Mode::Teaspeak => runtime.block_on(run_stay(&args)),
        Mode::Caps => runtime.block_on(caps::run_caps(&args)),
        Mode::RealEnroll => runtime.block_on(real::run_real_enroll(&args)),
        Mode::RealCaps => runtime.block_on(real::run_real_caps(&args)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

// ---------- modos ts3/teaspeak (tarea 0.2) ----------

async fn run_stay(args: &Args) -> Result<(), String> {
    eprintln!(
        "[spike] modo={} address={} nickname={} stay={}s",
        args.mode.name(),
        args.address,
        args.nickname,
        args.stay_secs
    );

    // Identidad: la MISMA para ambos modos (mismo UID); nunca imprimir
    // material privado, solo el prefijo del UID (público).
    let identity = load_or_create_identity(&args.identity)?;
    log_identity(&args.identity, &identity);

    let mut con = connect_guest(args, identity).await?;

    print_state(&con, args)?;

    // Quedarse conectado imprimiendo todo lo que llega (una línea por evento).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.stay_secs);
    let mut events = 0usize;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let next = tokio::time::timeout(remaining, con.events().next()).await;
        match next {
            Err(_) => break, // plazo agotado
            Ok(None) => return Err("la conexión se cerró durante la estancia".into()),
            Ok(Some(Err(e))) => return Err(format!("error de conexión durante la estancia: {e}")),
            Ok(Some(Ok(item))) => {
                events += 1;
                log_stream_item(&item);
                if let StreamItem::DisconnectedTemporarily(reason) = &item {
                    eprintln!("[spike] WARN desconexión temporal ({reason:?}), reconectando");
                }
            }
        }
    }
    eprintln!(
        "[spike] {} eventos recibidos en {} s",
        events, args.stay_secs
    );
    if events == 0 {
        return Err("sin tráfico durante la estancia: la conexión no está viva".into());
    }

    disconnect_clean(&mut con).await?;

    // Por si la librería subió el nivel de la identidad: persistirla.
    if let Some(id) = con.get_options().get_identity() {
        save_identity(&args.identity, id)?;
    }
    Ok(())
}

// ---------- modo enroll (tarea 0.3) ----------

/// Error `error id=… msg=… [extra_msg=…] [failed_permid=…]` de un comando.
#[derive(Debug)]
struct CmdErrorInfo {
    id: TsError,
    /// `msg=` del server (None si la respuesta llegó correlada por
    /// return_code: la librería se queda solo con el id).
    msg: Option<String>,
    extra: Option<String>,
    missing_permission: Option<u32>,
}

impl CmdErrorInfo {
    /// Desde el `CommandError` de tsclientlib (respuesta correlada por
    /// return_code): sin `msg` (la librería lo descarta).
    fn from_cmd_error(e: &CommandError) -> Self {
        Self {
            id: e.error,
            msg: None,
            extra: None,
            missing_permission: e.missing_permission.map(|p| p.0),
        }
    }

    fn id_num(&self) -> u64 {
        self.id as u64
    }

    /// Descripción corta para logs (nunca contenido sensible).
    fn brief(&self) -> String {
        let perm = self
            .missing_permission
            .map(|p| format!(" failed_permid={p}"))
            .unwrap_or_default();
        let msg = self
            .msg
            .as_deref()
            .map(|m| format!(" msg={m:?}"))
            .unwrap_or_default();
        let extra = self
            .extra
            .as_deref()
            .map(|x| format!(" extra_msg={x:?}"))
            .unwrap_or_default();
        format!("id={} ({:?}){msg}{extra}{perm}", self.id_num(), self.id)
    }
}

/// Resultado de un comando enviado al server.
#[derive(Debug)]
enum Outcome {
    /// `error id=0 msg=ok`.
    Ok,
    /// `error id=… msg=…`.
    Error(CmdErrorInfo),
    /// Sin respuesta dentro del plazo.
    Timeout,
}

/// Respuesta de `servergroupsbyclientid cldbid=<id>`: un notify con los
/// grupos + el `error` que lo cierra.
struct GroupsQuery {
    /// (sgid, name) por grupo, ordenado por sgid.
    groups: Vec<(u64, String)>,
    outcome: Outcome,
}

impl GroupsQuery {
    fn ids(&self) -> Vec<u64> {
        self.groups.iter().map(|(g, _)| *g).collect()
    }
    fn ok(&self) -> bool {
        matches!(self.outcome, Outcome::Ok) && !self.groups.is_empty()
    }
    fn print(&self, label: &str) {
        let groups: Vec<String> = self
            .groups
            .iter()
            .map(|(g, n)| format!("{g} ({n})"))
            .collect();
        let outcome = match &self.outcome {
            Outcome::Ok => "ok".into(),
            Outcome::Error(e) => format!("error {}", e.brief()),
            Outcome::Timeout => "sin respuesta".into(),
        };
        println!("  {label}: [{}]  ({outcome})", groups.join(", "));
    }
}

/// Resultado del enrolamiento, volcado a enrollment.json.
struct Enrollment {
    nickname: String,
    uid_prefix: String,
    cldbid: u64,
    groups_before: Vec<u64>,
    groups_after: Vec<u64>,
    groups_after_reconnect: Vec<u64>,
    token_command: String,
    token_reuse_error: Option<CmdErrorInfo>,
    timestamp: u64,
}

async fn run_enroll(args: &Args) -> Result<(), String> {
    eprintln!(
        "[enroll] modo={} address={} nickname={}",
        args.mode.name(),
        args.address,
        args.nickname
    );

    let identity = load_or_create_identity(&args.identity)?;
    log_identity(&args.identity, &identity);
    let uid = identity.key().to_pub().get_uid();
    let uid_prefix: String = uid.chars().take(10).collect();

    // ---------- sesión 1: GUEST + consumo de la key ----------
    eprintln!("[enroll] sesión 1: conectando como GUEST…");
    let mut con = connect_guest(args, identity).await?;

    let (cldbid, clid, book_groups, channel_group) = own_client_summary(&con)?;
    println!("== enrolamiento (tarea 0.3) ==");
    println!("  nickname:      {}", args.nickname);
    println!("  uid:           {uid_prefix}…");
    println!("  cldbid:        {}", cldbid.0);
    println!("  clid:          {}", clid.0);
    println!("  grupos (Book): {book_groups:?}");
    println!("  canal-grupo (Book): {channel_group}");

    // BEFORE: grupos por `servergroupsbyclientid` (equivalente disponible en
    // el protocolo de cliente; el whoami de ServerQuery NO existe aquí).
    let mut groups_before = book_groups.clone();
    let q = query_groups(&mut con, cldbid, "servergroupsbyclientid (antes)").await?;
    if q.ok() {
        groups_before = q.ids();
    } else {
        eprintln!(
            "[enroll] WARN servergroupsbyclientid falló como guest ({}); grupos ANTES tomados del Book",
            match &q.outcome {
                Outcome::Error(e) => e.brief(),
                Outcome::Timeout => "sin respuesta".into(),
                Outcome::Ok => "ok sin datos".into(),
            }
        );
    }
    q.print("grupos antes ");

    // whoami-equivalente: `clientinfo clid=<propio>`. La respuesta cruda
    // (con client_servergroups) queda en el log de comandos; el fork aún no
    // parsea `clientinfo` como mensaje (ver README 0.3).
    let ci = OutClientInfoRequestPart { client_id: clid };
    let ci_outcome = send_cmd_and_wait(&mut con, ci, "clientinfo (whoami)").await?;
    eprintln!(
        "[enroll] clientinfo propio: {}",
        match ci_outcome {
            Outcome::Ok => "error id=0 (respuesta cruda en el log)".into(),
            Outcome::Error(e) => format!("{} (respuesta cruda en el log)", e.brief()),
            Outcome::Timeout => "sin respuesta".into(),
        }
    );

    // privilegekeyuse (fallback crudo a tokenuse si el server no lo conoce).
    // La key se lee AQUÍ, solo para enviarla; jamás se loguea.
    let token = read_token(&args.token_file)?;
    let (token_command, outcome) = use_privilege_key(&mut con, &token).await?;
    match &outcome {
        Outcome::Ok => eprintln!("[enroll] {token_command} aceptada por el server (error id=0)"),
        Outcome::Error(e) => {
            eprintln!("[enroll] {token_command} devolvió error: {}", e.brief());
            // Si la identidad ya era admin (key consumida en un intento
            // anterior), el enrolamiento sigue siendo válido: continuamos y
            // lo verifica la re-consulta.
            eprintln!("[enroll] continuando: la re-consulta decide si ya éramos admin");
        }
        Outcome::Timeout => eprintln!("[enroll] {token_command} sin respuesta"),
    }

    // AFTER: re-consulta con reintentos (la asignación puede tardar en verse).
    let after = query_groups_until_changed(&mut con, cldbid, &groups_before).await?;
    after.print("grupos después");
    let groups_after = after.ids();
    let added: Vec<u64> = groups_after
        .iter()
        .filter(|g| !groups_before.contains(g))
        .copied()
        .collect();
    println!("  añadidos:      {added:?}");

    // client_servergroups-style: la vista viva del Book (notifyclientupdated
    // actualiza server_groups tras el cambio de grupos).
    if let Ok(book) = con.get_state()
        && let Some(me) = book.clients.get(&book.own_client)
    {
        let mut live: Vec<u64> = me.server_groups.iter().map(|g| g.0).collect();
        live.sort_unstable();
        println!("  client_servergroups (Book, después): {live:?}");
    }

    // Cierre limpio de la sesión 1 (el enrolamiento vive en el server: un
    // fallo aquí es un WARN, no un fallo del enrolamiento).
    if let Err(e) = disconnect_clean(&mut con).await {
        eprintln!("[enroll] WARN cierre sesión 1: {e}");
    }
    // Por si la librería subió el nivel de la identidad: persistirla y
    // reutilizar la versión actualizada en la reconexión.
    let identity = con
        .get_options()
        .get_identity()
        .cloned()
        .ok_or("sin identidad tras la sesión 1")?;
    save_identity(&args.identity, &identity)?;

    // ---------- sesión 2: RECONEXIÓN con la misma identidad ----------
    eprintln!("[enroll] sesión 2: reconectando con la MISMA identidad (persistencia)…");
    let mut con2 = connect_guest(args, identity).await?;

    let (cldbid2, clid2, book_groups2, _cg2) = own_client_summary(&con2)?;
    if cldbid2 != cldbid {
        eprintln!(
            "[enroll] WARN cldbid cambió tras reconectar ({} → {}): fixture reiniciado entre sesiones",
            cldbid.0, cldbid2.0
        );
    }
    println!(
        "  reconexión:    cldbid={} clid={} grupos (Book)={book_groups2:?}",
        cldbid2.0, clid2.0
    );

    let q2 = query_groups(&mut con2, cldbid2, "servergroupsbyclientid (reconexión)").await?;
    q2.print("grupos tras reconectar");
    let groups_after_reconnect = if q2.ok() {
        q2.ids()
    } else {
        eprintln!("[enroll] WARN la consulta tras reconectar falló: grupos del Book");
        book_groups2.clone()
    };

    // Extra para Fase 1: re-uso de la key YA consumida, enviado SIN
    // return_code para que el error llegue como MessageEvent con id+msg
    // completos. Se hace DESPUÉS de la prueba de persistencia: si el server
    // expulsara al cliente por la key inválida, ya tenemos toda la evidencia.
    let reuse = probe_token_reuse(&mut con2, &token).await?;

    if let Err(e) = disconnect_clean(&mut con2).await {
        eprintln!("[enroll] WARN cierre sesión 2: {e}");
    }
    if let Some(id) = con2.get_options().get_identity() {
        save_identity(&args.identity, id)?;
    }

    // ---------- verificación + JSON ----------
    let admin_of = |groups: &[u64]| groups.iter().any(|g| ADMIN_GROUPS.contains(g));
    let ok_after = admin_of(&groups_after);
    let ok_reconnect = admin_of(&groups_after_reconnect);
    if !ok_after || !ok_reconnect {
        return Err(format!(
            "enrolamiento NO verificado: Server Admin ({ADMIN_GROUPS:?}) tras la key={ok_after}, \
             tras reconectar={ok_reconnect}; grupos antes={groups_before:?} después={groups_after:?} \
             reconexión={groups_after_reconnect:?}. Si la key ya estaba consumida, ejecuta \
             scripts/ts-reset.sh (fixture nuevo + key nueva) y reintenta"
        ));
    }
    if !groups_before.contains(&GUEST_GROUP) && groups_before != groups_after {
        eprintln!("[enroll] WARN los grupos ANTES no contienen el grupo guest {GUEST_GROUP}");
    }

    let enrollment = Enrollment {
        nickname: args.nickname.clone(),
        uid_prefix,
        cldbid: cldbid.0,
        groups_before,
        groups_after,
        groups_after_reconnect,
        token_command,
        token_reuse_error: reuse,
        timestamp: unix_now(),
    };
    let json_path = Path::new("./.data/phase0/enrollment.json");
    write_enrollment_json(json_path, &enrollment)?;
    println!("== enrolamiento OK: admin persistente tras reconexión ==");
    println!("  resultado:     {}", json_path.display());
    Ok(())
}

/// Identidad propia desde el Book (tras el burst de conexión).
fn own_client_summary(con: &Connection) -> Result<(ClientDbId, ClientId, Vec<u64>, u64), String> {
    let book = con.get_state().map_err(|e| format!("get_state: {e}"))?;
    let me = book
        .clients
        .get(&book.own_client)
        .ok_or("sin cliententerview propio: no hay cldbid (quirk TeaSpeak issue #12)")?;
    let mut groups: Vec<u64> = me.server_groups.iter().map(|g| g.0).collect();
    groups.sort_unstable();
    Ok((me.database_id, me.id, groups, me.channel_group.0))
}

/// Lee la privilege key del archivo. Solo imprime la RUTA y la LONGITUD:
/// el valor jamás llega a un log ni a un mensaje de error.
fn read_token(path: &Path) -> Result<String, String> {
    let data = fs::read_to_string(path).map_err(|e| format!("leyendo {}: {e}", path.display()))?;
    let token = data.trim();
    if token.is_empty() {
        return Err(format!(
            "{} está vacío: ejecuta scripts/ts-token.sh (o scripts/ts-reset.sh para un \
             fixture nuevo)",
            path.display()
        ));
    }
    if token.contains(char::is_whitespace) {
        return Err(format!(
            "{} contiene espacios/saltos inesperados: formato de token inválido",
            path.display()
        ));
    }
    eprintln!(
        "[enroll] privilege key leída de {} ({} caracteres, valor no se loguea)",
        path.display(),
        token.chars().count()
    );
    Ok(token.to_string())
}

/// Envía `privilegekeyuse token=<key>` (declarado en tsdeclarations) y, si el
/// server responde `command not found`, reintenta con el nombre crudo
/// `tokenuse`. Devuelve el nombre aceptado y su resultado.
async fn use_privilege_key(con: &mut Connection, token: &str) -> Result<(String, Outcome), String> {
    let part = OutPrivilegeKeyUsePart {
        token: Cow::Borrowed(token),
    };
    let handle = part
        .send_with_result(con)
        .map_err(|e| format!("enviando privilegekeyuse: {e}"))?;
    let outcome = wait_for_outcome(con, Some(handle), "privilegekeyuse", CMD_TIMEOUT).await?;
    if let Outcome::Error(info) = &outcome
        && info.id == TsError::CommandNotFound
    {
        eprintln!("[enroll] privilegekeyuse → command_not_found; probando tokenuse…");
        let mut cmd = OutCommand::new(
            Direction::C2S,
            Flags::empty(),
            PacketType::Command,
            "tokenuse",
        );
        cmd.write_arg("token", &token);
        let handle = cmd
            .send_with_result(con)
            .map_err(|e| format!("enviando tokenuse: {e}"))?;
        let outcome = wait_for_outcome(con, Some(handle), "tokenuse", CMD_TIMEOUT).await?;
        return Ok(("tokenuse".into(), outcome));
    }
    Ok(("privilegekeyuse".into(), outcome))
}

/// Segundo uso de la MISMA key (ya consumida) para capturar el error exacto
/// que devuelve el server (Fase 1 lo necesita tratar). Se envía SIN
/// return_code: así la respuesta `error` llega como MessageEvent con el
/// `msg` completo (con return_code, tsclientlib se queda solo con el id).
async fn probe_token_reuse(
    con: &mut Connection,
    token: &str,
) -> Result<Option<CmdErrorInfo>, String> {
    let part = OutPrivilegeKeyUsePart {
        token: Cow::Borrowed(token),
    };
    part.send(con)
        .map_err(|e| format!("reenviando privilegekeyuse: {e}"))?;
    let outcome = wait_for_outcome(con, None, "privilegekeyuse (reúso)", CMD_TIMEOUT).await?;
    Ok(match outcome {
        Outcome::Error(info) => {
            eprintln!("[enroll] reúso de la key consumida → {}", info.brief());
            Some(info)
        }
        Outcome::Ok => {
            eprintln!("[enroll] WARN el server aceptó la key YA usada (¿sin idempotencia?)");
            None
        }
        Outcome::Timeout => {
            eprintln!("[enroll] WARN sin respuesta al reúso de la key");
            None
        }
    })
}

/// Envía un comando tipado con return_code y espera su `error id=…`.
async fn send_cmd_and_wait<T: OutMessageTrait>(
    con: &mut Connection,
    cmd: T,
    what: &str,
) -> Result<Outcome, String> {
    let handle = cmd
        .send_with_result(con)
        .map_err(|e| format!("enviando {what}: {e}"))?;
    wait_for_outcome(con, Some(handle), what, CMD_TIMEOUT).await
}

/// Espera la respuesta `error` de un comando.
///
/// * `handle = Some`: comando enviado con `send_with_result`; la respuesta
///   correlada llega como `MessageResult(handle, …)`. Si el server NO ecoa
///   el return_code, llega como `MessageEvent(CommandError)` sin
///   return_code (los comandos van en serie: es la nuestra) y se acepta
///   como respuesta, conservando el msg completo.
/// * `handle = None`: comando enviado sin return_code; la respuesta solo
///   puede llegar como `MessageEvent(CommandError)`.
async fn wait_for_outcome(
    con: &mut Connection,
    handle: Option<MessageHandle>,
    what: &str,
    timeout: Duration,
) -> Result<Outcome, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(Outcome::Timeout);
        }
        let next = match tokio::time::timeout(remaining, con.events().next()).await {
            Err(_) => return Ok(Outcome::Timeout),
            Ok(None) => {
                return Err(format!(
                    "la conexión se cerró esperando la respuesta de {what}"
                ));
            }
            Ok(Some(Err(e))) => return Err(format!("error de red esperando {what}: {e}")),
            Ok(Some(Ok(item))) => item,
        };
        log_stream_item(&next);
        match next {
            StreamItem::MessageResult(h, res) if Some(h) == handle => {
                return Ok(match res {
                    Ok(()) => Outcome::Ok,
                    Err(e) => Outcome::Error(CmdErrorInfo::from_cmd_error(&e)),
                });
            }
            StreamItem::MessageEvent(InMessage::CommandError(msg)) => {
                // Tomamos el primer part; el server envía un error por comando.
                if let Some(part) = msg.iter().next() {
                    let is_ours = match handle {
                        Some(_) => part.return_code.is_none(),
                        None => true,
                    };
                    if is_ours {
                        return Ok(if part.id == TsError::Ok {
                            Outcome::Ok
                        } else {
                            Outcome::Error(CmdErrorInfo {
                                id: part.id,
                                msg: Some(part.message.clone()),
                                extra: part.extra_message.clone(),
                                missing_permission: part.missing_permission_id.map(|p| p.0),
                            })
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

/// `servergroupsbyclientid cldbid=<id>`: espera el notify
/// (`notifyservergroupsbyclientid name=… sgid=… cldbid=…`) y su `error`.
async fn query_groups(
    con: &mut Connection,
    cldbid: ClientDbId,
    what: &str,
) -> Result<GroupsQuery, String> {
    let part = OutServerGroupsByClientIdRequestPart {
        client_db_id: cldbid,
    };
    let handle = part
        .send_with_result(con)
        .map_err(|e| format!("enviando {what}: {e}"))?;
    let deadline = tokio::time::Instant::now() + CMD_TIMEOUT;
    let mut groups: Vec<(u64, String)> = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(GroupsQuery {
                groups,
                outcome: Outcome::Timeout,
            });
        }
        let next = match tokio::time::timeout(remaining, con.events().next()).await {
            Err(_) => {
                return Ok(GroupsQuery {
                    groups,
                    outcome: Outcome::Timeout,
                });
            }
            Ok(None) => {
                return Err(format!(
                    "la conexión se cerró esperando la respuesta de {what}"
                ));
            }
            Ok(Some(Err(e))) => return Err(format!("error de red esperando {what}: {e}")),
            Ok(Some(Ok(item))) => item,
        };
        log_stream_item(&next);
        match next {
            StreamItem::MessageResult(h, res) if h == handle => {
                let outcome = match res {
                    Ok(()) => Outcome::Ok,
                    Err(e) => Outcome::Error(CmdErrorInfo::from_cmd_error(&e)),
                };
                groups.sort_by_key(|(g, _)| *g);
                return Ok(GroupsQuery { groups, outcome });
            }
            StreamItem::MessageEvent(InMessage::ServerGroupsByClientId(msg)) => {
                for part in msg.iter() {
                    if part.client_db_id == cldbid {
                        groups.push((part.server_group_id.0, part.name.clone()));
                    }
                }
                // El `error id=0` que cierra la respuesta llega justo después;
                // seguimos en el bucle hasta él.
            }
            StreamItem::MessageEvent(InMessage::CommandError(msg)) => {
                if let Some(part) = msg.iter().next()
                    && part.return_code.is_none()
                {
                    let outcome = if part.id == TsError::Ok {
                        Outcome::Ok
                    } else {
                        Outcome::Error(CmdErrorInfo {
                            id: part.id,
                            msg: Some(part.message.clone()),
                            extra: part.extra_message.clone(),
                            missing_permission: part.missing_permission_id.map(|p| p.0),
                        })
                    };
                    groups.sort_by_key(|(g, _)| *g);
                    return Ok(GroupsQuery { groups, outcome });
                }
            }
            _ => {}
        }
    }
}

/// Re-consulta de grupos tras usar la key: reintenta (con pausa) mientras la
/// respuesta falle o siga igual que `not_this` (la asignación puede tardar
/// un instante en propagarse). Devuelve la última consulta.
async fn query_groups_until_changed(
    con: &mut Connection,
    cldbid: ClientDbId,
    not_this: &[u64],
) -> Result<GroupsQuery, String> {
    let mut last = None;
    for attempt in 1..=GROUP_QUERY_TRIES {
        if attempt > 1 {
            tokio::time::sleep(GROUP_QUERY_PAUSE).await;
        }
        let q = query_groups(con, cldbid, "servergroupsbyclientid (después)").await?;
        let changed = q.ok() && q.ids().as_slice() != not_this;
        last = Some(q);
        if changed {
            break;
        }
        eprintln!("[enroll] grupos sin cambiar aún (intento {attempt}/{GROUP_QUERY_TRIES})");
    }
    Ok(last.expect("al menos un intento"))
}

/// Desconecta limpio (`clientdisconnect`) y drena el stream hasta el final.
pub(crate) async fn disconnect_clean(con: &mut Connection) -> Result<(), String> {
    con.disconnect(DisconnectOptions::new())
        .map_err(|e| format!("disconnect: {e}"))?;
    eprintln!("[spike] desconectando…");
    while let Some(item) = tokio::time::timeout(STEP_TIMEOUT, con.events().next())
        .await
        .map_err(|_| "timeout esperando el cierre".to_string())?
    {
        match item {
            Ok(i) => log_stream_item(&i),
            Err(e) => return Err(format!("error al cerrar: {e}")),
        }
    }
    eprintln!("[spike] conexión cerrada limpio");
    Ok(())
}

// ---------- conexión ----------

/// Conecta como GUEST (teaspeak/ts3 según el modo) y espera el burst inicial
/// (initserver → channellist…finished → cliententerview → grupos por defecto).
async fn connect_guest(args: &Args, identity: Identity) -> Result<Connection, String> {
    eprintln!("[spike] conectando…");
    let mut options = Connection::build(args.address.as_str())
        .identity(identity)
        .name(args.nickname.clone())
        // Evidencia: log de comandos crudos IN/OUT (clientinitiv, handshake,
        // notificaciones s2c) a stderr. El fork redacta `token=<valor>`
        // (parche 0006): la privilege key nunca llega al log.
        .log_commands(true)
        .log_packets(true);

    match args.mode {
        Mode::Ts3 | Mode::Caps | Mode::RealEnroll | Mode::RealCaps => {
            // Defaults de la librería: version/plataforma de un cliente TS3.
            // (Caps y real-* nunca pasan por aquí: usan Session::connect,
            // que trae su propio connector; rama defensiva.)
        }
        Mode::Teaspeak | Mode::Enroll => {
            // Modo TeaClient (D4): version/plataforma configurables, sin firma
            // de versión (TeaClient no envía client_version_sign), flag
            // -teaspeak en clientinitiv y login handshake de TeaSpeak
            // (parches 0003/0004 del fork).
            options = options
                .version(Version::Custom {
                    platform: args.client_platform.clone(),
                    version: args.client_version.clone(),
                    signature: Vec::new(),
                })
                .teaspeak_client(true);
        }
    }

    let mut con = options.connect().map_err(|e| format!("connect: {e}"))?;

    // Esperar el primer BookEvents (= initserver recibido y estado creado).
    let connected = tokio::time::timeout(CONNECT_TIMEOUT, wait_connected(&mut con))
        .await
        .map_err(|_| "timeout esperando la conexión".to_string())?
        .map_err(|e| format!("durante la conexión: {e}"))?;
    if !connected {
        return Err("la conexión terminó antes del initserver".into());
    }

    // Esperar a que llegue el árbol (channellist…channellistfinished), el
    // cliententerview propio y la asignación de grupos por defecto.
    wait_channel_list(&mut con).await;
    wait_own_groups(&mut con).await;
    Ok(con)
}

/// Espera el primer `BookEvents` (conectado). `false` si el stream acaba antes.
/// El error se devuelve TIPADO (boxed: el enum de tsclientlib es grande):
/// los rechazos del server durante el handshake (`Error::ConnectTs`, p.
/// ej. el 521 del límite de clones) llevan id+msg que la matriz registra.
pub(crate) async fn wait_connected(con: &mut Connection) -> Result<bool, Box<tsclientlib::Error>> {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        let item = tokio::time::timeout_at(deadline, con.events().next())
            .await
            .map_err(|_| Box::new(tsclientlib::Error::InitserverTimeout))?
            .ok_or_else(|| Box::new(tsclientlib::Error::ConnectionGone))?;
        match item {
            Err(e) => return Err(Box::new(e)),
            Ok(StreamItem::BookEvents(_)) => return Ok(true),
            Ok(StreamItem::IdentityLevelIncreasing(level)) => {
                eprintln!("[spike] el server exige nivel {level}; subiendo la identidad…");
            }
            Ok(StreamItem::IdentityLevelIncreased) => {
                eprintln!("[spike] nivel subido; reintentando la conexión");
            }
            Ok(item) => log_stream_item(&item),
        }
    }
}

/// Consume eventos hasta `channellistfinished` (máx 10 s): el servidor manda
/// el árbol y el cliententerview propio justo después del initserver.
pub(crate) async fn wait_channel_list(con: &mut Connection) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            eprintln!("[spike] WARN timeout esperando channellistfinished");
            return;
        }
        let next = match tokio::time::timeout(remaining, con.events().next()).await {
            Err(_) => return,
            Ok(None) => return,
            Ok(Some(Err(_))) => return,
            Ok(Some(Ok(item))) => item,
        };
        log_stream_item(&next);
        if let StreamItem::MessageEvent(msg) = &next
            && matches!(
                format!("{msg:?}").split('(').next(),
                Some("ChannelListFinished")
            )
        {
            return;
        }
    }
}

/// Tras el cliententerview, el server asigna los grupos por defecto con
/// `notifyclientupdated` (hasta 3 s): esperamos a que llegue para imprimir
/// los grupos reales de nuestro cliente.
pub(crate) async fn wait_own_groups(con: &mut Connection) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let groups_ready = |con: &Connection| {
            con.get_state()
                .ok()
                .and_then(|b| b.clients.get(&b.own_client))
                .is_some_and(|c| c.server_groups.iter().any(|g| g.0 != 0) || c.channel_group.0 != 0)
        };
        if groups_ready(con) || deadline <= tokio::time::Instant::now() {
            return;
        }
        let next = match tokio::time::timeout(Duration::from_millis(200), con.events().next()).await
        {
            Err(_) => continue,
            Ok(None) => return,
            Ok(Some(Err(_))) => return,
            Ok(Some(Ok(item))) => item,
        };
        log_stream_item(&next);
    }
}

fn print_state(con: &Connection, args: &Args) -> Result<(), String> {
    let book = con.get_state().map_err(|e| format!("get_state: {e}"))?;
    let server = &book.server;
    println!("== servidor ==");
    println!("  nombre:     {}", server.name);
    println!("  versión:    {}", server.version);
    println!("  plataforma: {}", server.platform);
    println!("  welcome:    {}", server.welcome_message);

    println!("== árbol de canales (channellist: parent/order) ==");
    for line in channel_tree(book) {
        println!("{line}");
    }

    println!("== nuestro cliente ==");
    if let Some(me) = book.clients.get(&book.own_client) {
        let uid = me
            .uid
            .as_ref()
            .map(|u| u.to_string())
            .unwrap_or_else(|| "<sin uid>".into());
        println!("  clid:        {}", me.id.0);
        println!("  uid:         {}…", &uid[..uid.len().min(10)]);
        println!("  nickname:    {}", me.name);
        println!("  cldbid:      {}", me.database_id.0);
        println!("  canal:       {}", me.channel.0);
        let groups: Vec<String> = me.server_groups.iter().map(|g| g.0.to_string()).collect();
        println!("  grupos:      [{}]", groups.join(", "));
        println!("  canal-grupo: {}", me.channel_group.0);
    } else {
        // Quirk conocido de TeaSpeak (issue #12): puede no enviar el
        // cliententerview propio.
        println!(
            "  (sin cliententerview propio: clid={}, server-group default={})",
            book.own_client.0, server.default_server_group.0
        );
    }
    println!("== modo {} == ok", args.mode.name());
    Ok(())
}

// ---------- salida del enrolamiento (JSON) ----------

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_enrollment_json(path: &Path, e: &Enrollment) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("creando {}: {e}", parent.display()))?;
    }
    let ids = |v: &[u64]| -> String {
        v.iter()
            .map(|g| g.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let reuse = match &e.token_reuse_error {
        Some(r) => format!(
            "{{ \"id\": {}, \"msg\": \"{}\" }}",
            r.id_num(),
            json_escape(r.msg.as_deref().unwrap_or(""))
        ),
        None => "null".to_string(),
    };
    let json = format!(
        "{{\n  \"nickname\": \"{}\",\n  \"uid_prefix\": \"{}\",\n  \"cldbid\": {},\n  \
         \"groups_before\": [{}],\n  \"groups_after\": [{}],\n  \
         \"groups_after_reconnect\": [{}],\n  \"token_command\": \"{}\",\n  \
         \"token_reuse_error\": {},\n  \"timestamp\": {}\n}}\n",
        json_escape(&e.nickname),
        json_escape(&e.uid_prefix),
        e.cldbid,
        ids(&e.groups_before),
        ids(&e.groups_after),
        ids(&e.groups_after_reconnect),
        json_escape(&e.token_command),
        reuse,
        e.timestamp,
    );
    fs::write(path, json).map_err(|e| format!("escribiendo {}: {e}", path.display()))?;
    Ok(())
}

/// Escapado JSON mínimo para cadenas cortas y controladas (sin dependencias
/// en el spike). Cubre comillas, barra, controles y codepoints < 0x20.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

// ---------- helpers comunes ----------

pub(crate) fn log_identity(path: &Path, identity: &Identity) {
    let uid = identity.key().to_pub().get_uid();
    eprintln!(
        "[spike] identidad {} (uid {}…, nivel {})",
        path.display(),
        &uid[..10],
        identity.level()
    );
}

/// Árbol de canales siguiendo el campo `order` (cid del canal precedente,
/// 0 = primero de sus hermanos).
fn channel_tree(book: &Book) -> Vec<String> {
    let mut children: HashMap<ChannelId, Vec<&tsclientlib::data::Channel>> = HashMap::new();
    for ch in book.channels.values() {
        children.entry(ch.parent).or_default().push(ch);
    }
    let mut lines = Vec::new();
    print_channel_level(&children, ChannelId(0), 0, &mut lines);
    lines
}

fn print_channel_level(
    children: &HashMap<ChannelId, Vec<&tsclientlib::data::Channel>>,
    parent: ChannelId,
    depth: usize,
    lines: &mut Vec<String>,
) {
    let Some(siblings) = children.get(&parent) else {
        return;
    };
    let mut rest: Vec<&tsclientlib::data::Channel> = siblings.clone();
    rest.sort_by_key(|c| c.id.0);
    // Cadena protocolo: order=0 abre, luego order=<cid anterior>.
    let mut ordered: Vec<&tsclientlib::data::Channel> = Vec::with_capacity(rest.len());
    if let Some(idx) = rest.iter().position(|c| c.order.0 == 0) {
        ordered.push(rest.remove(idx));
        while let Some(last) = ordered.last() {
            if let Some(next) = rest.iter().position(|c| c.order == last.id) {
                ordered.push(rest.remove(next));
            } else {
                break;
            }
        }
    }
    ordered.extend(rest);
    for ch in ordered {
        let indent = "  ".repeat(depth + 1);
        let default = if ch.is_default.unwrap_or(false) {
            " [default]"
        } else {
            ""
        };
        lines.push(format!(
            "{indent}cid={:<4} order={:<4} parent={:<4} {}{default}",
            ch.id.0, ch.order.0, ch.parent.0, ch.name
        ));
        print_channel_level(children, ch.id, depth + 1, lines);
    }
}

/// Una línea por evento s2c (stderr), como pide la tarea.
/// Cuidado con secretos: solo imprime el NOMBRE del mensaje, nunca su
/// contenido (por si el server ecoa la key en un error).
pub(crate) fn log_stream_item(item: &StreamItem) {
    match item {
        StreamItem::BookEvents(events) => {
            for ev in events {
                log_event(ev);
            }
        }
        StreamItem::MessageEvent(msg) => {
            let name = format!("{msg:?}");
            let name = name.split('(').next().unwrap_or(&name);
            eprintln!("[event] Message {name}");
        }
        StreamItem::NetworkStatsUpdated => eprintln!("[event] NetworkStatsUpdated"),
        StreamItem::MessageResult(handle, res) => {
            eprintln!("[event] MessageResult({handle:?}) {res:?}");
        }
        other => eprintln!("[event] {other:?}"),
    }
}

fn log_event(ev: &Event) {
    eprintln!("[event] Book {ev:?}");
}

// ---------- identidad ----------

pub(crate) fn load_or_create_identity(path: &Path) -> Result<Identity, String> {
    if path.exists() {
        let data =
            fs::read_to_string(path).map_err(|e| format!("leyendo {}: {e}", path.display()))?;
        let id = Identity::new_from_ts_str(data.trim())
            .map_err(|e| format!("parseando la identidad de {}: {e:?}", path.display()))?;
        eprintln!("[spike] identidad cargada de {}", path.display());
        Ok(id)
    } else {
        // Nivel 8: default habitual de virtualserver_needed_identity_security_level;
        // si el server pide más, tsclientlib sube el nivel y reconecta solo.
        let id = Identity::create();
        save_identity(path, &id)?;
        eprintln!("[spike] identidad nueva creada en {}", path.display());
        Ok(id)
    }
}

/// Guarda la identidad en formato export de TS3 (`counterV<clave ofuscada>`),
/// modo 0600 (contiene material privado; jamás loguear el contenido).
pub(crate) fn save_identity(path: &Path, id: &Identity) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("creando {}: {e}", parent.display()))?;
    }
    let export = format!("{}V{}", id.counter(), id.key().to_ts_obfuscated());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .and_then(|mut f| f.write_all(export.as_bytes()))
            .map_err(|e| format!("escribiendo {}: {e}", path.display()))?;
        // Por si el archivo existía antes con permisos más laxos.
        let mut perms = fs::metadata(path)
            .map_err(|e| format!("stat {}: {e}", path.display()))?
            .permissions();
        perms.set_mode(0o600);
        fs::set_permissions(path, perms).map_err(|e| format!("chmod {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, export.as_bytes())
            .map_err(|e| format!("escribiendo {}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::json_escape;

    #[test]
    fn json_escape_cadenas_sin_especiales() {
        assert_eq!(json_escape(""), "");
        assert_eq!(
            json_escape("[mcp-test] phase0-spike"),
            "[mcp-test] phase0-spike"
        );
        assert_eq!(json_escape("tDfzrFwtOs"), "tDfzrFwtOs");
    }

    #[test]
    fn json_escape_escapa_comillas_y_barra() {
        assert_eq!(json_escape(r#"a "b" c"#), r#"a \"b\" c"#);
        assert_eq!(json_escape(r"a\b"), r"a\\b");
    }

    #[test]
    fn json_escape_escapa_controles() {
        assert_eq!(json_escape("a\nb"), r"a\nb");
        assert_eq!(json_escape("\r\t"), r"\r\t");
        assert_eq!(json_escape("\u{1}"), r"\u0001");
    }

    #[test]
    fn json_escape_mantiene_unicode() {
        assert_eq!(json_escape("cañón ┗╋━"), "cañón ┗╋━");
    }
}
