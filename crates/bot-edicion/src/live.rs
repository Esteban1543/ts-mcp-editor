//! Helpers de conexión para las operaciones EN VIVO de la CLI (tarea 1.6):
//! reintentos de conexión, localización del cliente propio y consulta de
//! grupos de servidor. Los usan `enroll` y `profile test`.
//!
//! # Por qué `clientupdate` + `clientinfo`
//!
//! `BedConnection` (1.3) drena el burst de conexión internamente y NO expone
//! el Book del fork: no hay acceso directo al `cldbid` propio. La vía
//! soportada por el protocolo de cliente es:
//!
//! 1. `clientupdate client_away_message=<sonda única>` → el server difunde
//!    `notifyclientupdated clid=<nuestro clid> client_away_message=…` (eco
//!    unicast; la sonda es SIEMPRE un cambio, así que el eco llega incluso
//!    en reconexiones del mismo cliente). El `exec` devuelve las partes de
//!    las notificaciones previas a la línea `error` (contrato de 1.3) y,
//!    como respaldo, el eco también se difunde por `subscribe()`.
//! 2. `clientinfo clid=<clid>` → TeaSpeak responde `notifyclientinfo` (parche
//!    0008: llega cruda y bed-conn la parsea con su códec) con
//!    `client_database_id`, `client_servergroups` y `client_unique_identifier`;
//!    este último se compara con el UID de NUESTRA identidad para confirmar
//!    que el cliente es el nuestro.
//!
//! # Reintentos de conexión (hallazgos live del spike 0.4 y de 1.3)
//!
//! Conexiones sucesivas desde una IP chocan con el `error id=530` del fixture
//! (join rate limit) y la ventana de clones `error id=521` (~11–31 s) si la
//! identidad anterior no cerró limpio. [`connect_with_retries`] reintenta
//! [`BedConnection::connect`] 3 veces con pausas de 3 s y 8 s.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;

use bed_conn::codec::{CommandBuilder, ParsedCommand, Part};
use bed_conn::connection::{BedConnection, ClientMode as ConnClientMode, ConnectParams};
use bed_conn::error::TsError;
use bed_conn::identity::Identity;

use crate::error::CliError;
use crate::profiles;

/// Intentos de conexión (530/521 del fixture: ver los docs del módulo).
pub const CONNECT_ATTEMPTS: usize = 3;
/// Pausa tras el intento N (la última no aplica).
pub const CONNECT_PAUSES: [Duration; CONNECT_ATTEMPTS - 1] =
    [Duration::from_secs(3), Duration::from_secs(8)];
/// Ventana de sondeo del broadcast por si el eco de `clientupdate` llega
/// después de la línea `error`.
const CLID_POLL_WINDOW: Duration = Duration::from_secs(2);
/// Reintentos de la re-consulta de grupos tras usar la key (la asignación
/// puede tardar un instante en verse; patrón del spike 0.3).
const GROUP_QUERY_TRIES: usize = 5;
/// Pausa entre esas re-consultas.
const GROUP_QUERY_PAUSE: Duration = Duration::from_millis(500);

/// Mapeo del modo del perfil (tarea 1.5) al modo de conexión (tarea 1.3).
impl From<profiles::ClientMode> for ConnClientMode {
    fn from(mode: profiles::ClientMode) -> Self {
        match mode {
            profiles::ClientMode::Auto => ConnClientMode::Auto,
            profiles::ClientMode::Teaspeak => ConnClientMode::Teaspeak,
            profiles::ClientMode::Ts3 => ConnClientMode::Ts3,
        }
    }
}

/// Nickname del EDITOR (D9): "<prefijo> (EDITOR)".
#[must_use]
pub fn editor_nickname(prefix: &str) -> String {
    format!("{prefix} (EDITOR)")
}

/// Conecta con reintentos y progreso en pantalla (530/521 del fixture).
///
/// El fallo final se mapea a un mensaje claro con la causa del último intento.
pub async fn connect_with_retries(
    params: &ConnectParams,
    what: &str,
) -> Result<BedConnection, CliError> {
    let mut last = String::from("sin intentos");
    for attempt in 1..=CONNECT_ATTEMPTS {
        if attempt > 1 {
            println!("  reintento {attempt}/{CONNECT_ATTEMPTS} de conexión ({what})…");
        }
        match BedConnection::connect(params.clone()).await {
            Ok(con) => return Ok(con),
            Err(error) => {
                last = error.to_string();
                println!("  intento {attempt}/{CONNECT_ATTEMPTS} falló: {last}");
            }
        }
        if attempt < CONNECT_ATTEMPTS {
            let pause = CONNECT_PAUSES[attempt - 1];
            println!("  esperando {pause:?} antes del siguiente intento (ventana 530/521)…");
            tokio::time::sleep(pause).await;
        }
    }
    Err(CliError::Message(format!(
        "no se pudo conectar ({what}) tras {CONNECT_ATTEMPTS} intentos: {last} \
         (si el server rechaza con 521/530, espera unos segundos y reintenta)"
    )))
}

/// Cliente propio según el server (`clientupdate` + `clientinfo`).
#[derive(Debug)]
pub struct OwnClient {
    /// cldbid propio (`client_database_id` de `clientinfo`).
    pub cldbid: Option<u64>,
    /// Grupos de servidor según la vista viva (`client_servergroups`).
    pub server_groups: Vec<u32>,
}

/// Localiza el cliente propio y su cldbid + grupos (ver los docs del módulo).
///
/// Verifica el UID contra NUESTRA identidad para no confundirnos con otro
/// cliente visible; si ningún candidato matchea, se acepta el primero con
/// `client_database_id` (los comandos van en serie: el eco es nuestro).
pub async fn own_client_info(
    con: &BedConnection,
    nickname: &str,
    identity: &Identity,
) -> Result<OwnClient, CliError> {
    let uid = identity.key().to_pub().get_uid();
    let mut notify = con.subscribe();

    // 1) clid propio: eco de `clientupdate`. Sonda 1: away_message único
    //    (siempre es un cambio → siempre hay difusión). Sonda 2: el nickname.
    let mut candidates =
        clientupdate_echo_clids(con, &[("client_away_message", probe_message())]).await?;
    if candidates.is_empty() {
        candidates =
            clientupdate_echo_clids(con, &[("client_nickname", nickname.to_owned())]).await?;
    }
    if candidates.is_empty() {
        // Última red: el eco pudo llegar justo tras la línea `error`; el
        // actor lo difunde por el broadcast y lo capturamos aquí.
        candidates = poll_clid(&mut notify, CLID_POLL_WINDOW).await;
    }
    if !candidates.is_empty() {
        // Dejar la sonda limpia (best effort; el valor ya cumplió su función).
        let _ = con
            .exec(&CommandBuilder::new("clientupdate").arg("client_away_message", ""))
            .await;
    }
    candidates.sort_unstable();
    candidates.dedup();
    if candidates.is_empty() {
        return Err(CliError::Message(
            "no se pudo determinar el clid propio: sin eco de clientupdate".to_owned(),
        ));
    }

    // 2) `clientinfo` de cada candidato; el nuestro matchea el UID.
    let mut fallback: Option<OwnClient> = None;
    for clid in candidates {
        let cmd = CommandBuilder::new("clientinfo").arg("clid", clid);
        let parts = match con.exec(&cmd).await {
            Ok(parts) => parts,
            Err(error) => {
                println!("  aviso: clientinfo de clid={clid} falló: {error}");
                continue;
            }
        };
        for part in &parts {
            let Some(cldbid) = part
                .get("client_database_id")
                .and_then(|value| value.parse::<u64>().ok())
            else {
                continue;
            };
            let own = OwnClient {
                cldbid: Some(cldbid),
                server_groups: parse_group_list(part.get("client_servergroups").unwrap_or("")),
            };
            if part
                .get("client_unique_identifier")
                .map(|candidate_uid| candidate_uid == uid)
                .unwrap_or(false)
            {
                return Ok(own);
            }
            if fallback.is_none() {
                fallback = Some(own);
            }
        }
    }
    fallback.ok_or_else(|| {
        CliError::Message(
            "clientinfo no devolvió client_database_id para ningún clid candidato".to_owned(),
        )
    })
}

/// `servergroupsbyclientid cldbid=<id>` → (sgid, nombre), ordenado por sgid.
///
/// Como guest el grupo por defecto es IMPLÍCITO y el server responde
/// `error id=1281 (Empty)`: el llamador lo trata como "sin grupos explícitos".
pub async fn query_server_groups(
    con: &BedConnection,
    cldbid: u64,
) -> Result<Vec<(u32, String)>, TsError> {
    let cmd = CommandBuilder::new("servergroupsbyclientid").arg("cldbid", cldbid);
    let parts = con.exec(&cmd).await?;
    let mut groups: Vec<(u32, String)> = Vec::new();
    for part in &parts {
        let Some(sgid) = part.get("sgid").and_then(|value| value.parse::<u32>().ok()) else {
            continue;
        };
        if let Some(value) = part.get("cldbid")
            && value != cldbid.to_string()
        {
            continue;
        }
        let name = part.get("name").unwrap_or("").to_owned();
        groups.push((sgid, name));
    }
    groups.sort_by_key(|grupo| grupo.0);
    groups.dedup_by(|a, b| a.0 == b.0);
    Ok(groups)
}

/// Re-consulta de grupos hasta que la respuesta cambie respecto a `not_this`
/// (la asignación puede tardar un instante en verse). Devuelve la última
/// lista vista aunque no cambie (el llamador decide si es válida).
pub async fn wait_groups_changed(
    con: &BedConnection,
    cldbid: u64,
    not_this: &[u32],
) -> Result<Vec<(u32, String)>, CliError> {
    let mut last = Vec::new();
    for attempt in 1..=GROUP_QUERY_TRIES {
        if attempt > 1 {
            tokio::time::sleep(GROUP_QUERY_PAUSE).await;
        }
        last = match query_server_groups(con, cldbid).await {
            Ok(groups) => groups,
            Err(TsError::Empty { .. }) => Vec::new(),
            Err(error) => {
                return Err(CliError::Message(format!(
                    "servergroupsbyclientid falló tras la key: {error}"
                )));
            }
        };
        let ids: Vec<u32> = last.iter().map(|(sgid, _)| *sgid).collect();
        if ids != not_this {
            return Ok(last);
        }
        println!("  grupos sin cambiar aún (intento {attempt}/{GROUP_QUERY_TRIES})…");
    }
    Ok(last)
}

/// Grupos sin nombres (vista `client_servergroups` del cliente propio).
#[must_use]
pub fn groups_without_names(sgids: &[u32]) -> Vec<(u32, String)> {
    sgids.iter().map(|sgid| (*sgid, String::new())).collect()
}

/// Formato legible de una lista de grupos: "9 (Server Admin), 43 (x)".
#[must_use]
pub fn fmt_groups(groups: &[(u32, String)]) -> String {
    if groups.is_empty() {
        return "(ninguno)".to_owned();
    }
    groups
        .iter()
        .map(|(sgid, name)| {
            if name.is_empty() {
                sgid.to_string()
            } else {
                format!("{sgid} ({name})")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// "Parece admin": algún grupo con "admin" en el nombre (insensible a
/// mayúsculas; el del fixture es "Server Admin"). Error claro si no.
pub fn ensure_admin_like(groups: &[(u32, String)], context: &str) -> Result<(), CliError> {
    if groups
        .iter()
        .any(|(_, name)| name.to_lowercase().contains("admin"))
    {
        return Ok(());
    }
    Err(CliError::Message(format!(
        "{context}: grupos vistos: {}; sin una privilege key no se puede enrolar",
        fmt_groups(groups)
    )))
}

/// Envia un `clientupdate` y devuelve los clid vistos en su eco
/// (partes del `exec` + nada más: el broadcast lo cubre `poll_clid`).
async fn clientupdate_echo_clids(
    con: &BedConnection,
    args: &[(&str, String)],
) -> Result<Vec<u64>, CliError> {
    let mut cmd = CommandBuilder::new("clientupdate");
    for (key, value) in args {
        cmd = cmd.arg(*key, value);
    }
    let parts = con
        .exec(&cmd)
        .await
        .map_err(|error| CliError::Message(format!("clientupdate no respondió: {error}")))?;
    Ok(clids_from_parts(&parts))
}

/// Sondea el canal de notificaciones buscando `notifyclientupdated` con clid.
async fn poll_clid(notify: &mut broadcast::Receiver<ParsedCommand>, window: Duration) -> Vec<u64> {
    let deadline = tokio::time::Instant::now() + window;
    let mut found: Vec<u64> = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, notify.recv()).await {
            Ok(Ok(parsed)) => {
                if parsed.name == "notifyclientupdated" {
                    found.extend(clids_from_parts(&parsed.parts));
                    if !found.is_empty() {
                        return found;
                    }
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => break,
        }
    }
    found
}

/// Mensaje de sonda ÚNICO por llamada (siempre es un cambio para el server).
fn probe_message() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("bot-edicion clid-probe {nanos}")
}

/// clid de cada parte que lo traiga.
fn clids_from_parts(parts: &[Part]) -> Vec<u64> {
    parts
        .iter()
        .filter_map(|part| part.get("clid").and_then(|value| value.parse::<u64>().ok()))
        .collect()
}

/// "9,43" (client_servergroups) → [9, 43]; tolera vacíos y basura.
fn parse_group_list(raw: &str) -> Vec<u32> {
    raw.split(',')
        .filter_map(|value| value.trim().parse::<u32>().ok())
        .collect()
}
