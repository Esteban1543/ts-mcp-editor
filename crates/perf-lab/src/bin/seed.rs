//! `seed`: puebla el fixture TeaSpeak LOCAL con datos sintéticos
//! `[mcp-test] bench-*` para los benchmarks de rendimiento (Fase 1 del plan
//! de rendimiento).
//!
//! EN: connects ONE admin session (privilege key of the local fixture,
//! consumed via `privilegekeyuse`), then creates the channels, server
//! groups, channel groups and throwaway CLIENTS the bench cases need. Each
//! synthetic client is a real `BedConnection` with a fresh identity that
//! connects, receives its memberships, and disconnects CLEANLY: the client
//! DB row and the memberships PERSIST (that is the point — `scope_clients`
//! of the snapshots gets realistic weight).
//!
//! ES: conecta UNA sesión admin (privilege key del fixture local, consumida
//! vía `privilegekeyuse`) y crea los canales, grupos de servidor, grupos de
//! canal y CLIENTES desechables que necesitan los casos del bench. Cada
//! cliente sintético es una `BedConnection` real con identidad nueva que
//! conecta, recibe sus membresías y se desconecta LIMPIO: la fila en la
//! base de clientes y las membresías PERSISTEN (ese es el objetivo — que
//! `scope_clients` de los snapshots tenga peso realista).
//!
//! # Regla de oro — producción prohibida
//!
//! El host (`--host`) se valida contra [`perf_lab::guard::LOCAL_HOSTS`]
//! ANTES de abrir cualquier conexión: fuera de esa lista, abort.
//!
//! # Reintentos de conexión (patrón `RealConnFactory` de bed-core)
//!
//! El fixture rechaza conexiones sucesivas con 530 (join rate) y 521
//! (clones co-IP, ~11–31 s de ventana): 8 intentos con pausas de 5 s e
//! identidad NUEVA por intento (mismo patrón que
//! `bed-core/src/probe/manager.rs`).
//!
//! # Higiene de secretos
//!
//! La privilege key NUNCA se imprime ni se loguea: sólo viaja en el
//! argumento del comando (el actor de bed-conn no loguea el contenido de
//! los comandos). Los errores citan ids del protocolo, no la key.
//!
//! # Uso
//!
//! ```text
//! cargo run -p perf-lab --bin seed -- --size m --privilege-key <key>
//! cargo run -p perf-lab --bin seed -- --clean
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use bed_conn::codec::{CommandBuilder, Part};
use bed_conn::connection::{BedConnection, ConnectParams, ExecLine};
use bed_conn::error::TsError;
use bed_conn::identity;
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;

use perf_lab::guard::ensure_local_host;

/// Prefijo OBLIGATORIO de todo lo que crea el seed (higiene `[mcp-test]`).
const PREFIX: &str = "[mcp-test] bench-";

/// Nickname de la sesión admin.
const ADMIN_NICK: &str = "[mcp-test] seed-admin";

/// Intentos de conexión (530/521 del fixture; patrón RealConnFactory).
const CONNECT_ATTEMPTS: usize = 8;
/// Pausa entre reintentos de conexión.
const CONNECT_RETRY_PAUSE: Duration = Duration::from_secs(5);
/// Plazo de espera hasta que el Book del admin vea a un cliente recién
/// conectado (el enterview llega por notificación; normalmente <1 s).
const CLIENT_VISIBLE_TIMEOUT: Duration = Duration::from_secs(15);
/// Periodo del sondeo del Book buscando al cliente por nickname.
const CLIENT_VISIBLE_POLL: Duration = Duration::from_millis(250);
/// Rate por defecto de la conexión admin (cmds/s).
const DEFAULT_RATE: u32 = 20;
/// Concurrencia por defecto de connects de clientes.
const DEFAULT_CONCURRENCY: usize = 3;
/// Permiso que se sube (best-effort) en el grupo por defecto para que los
/// clientes sintéticos puedan coexistir por IP (mismo remedio que el e2e
/// de bot-edicion contra el fixture).
const CLONES_PERM: &str = "i_client_max_clones_ip";

// ============================================================================
// Args
// ============================================================================

/// Argumentos del CLI (parse manual: sin dependencias nuevas).
#[derive(Debug, Clone)]
struct Args {
    host: String,
    port: u16,
    size: Option<String>,
    privilege_key: Option<String>,
    concurrency: usize,
    rate: u32,
    clean: bool,
    skip_clients: bool,
    help: bool,
}

const SEED_USAGE: &str = "uso: seed [--host <host>] [--port <puerto>] [--size s|m|l] \
     [--privilege-key <key>|env BOT_EDICION_PRIVILEGE_KEY] [--concurrency <n>] \
     [--rate <cmds/s>] [--clean] [--skip-clients]";

impl Args {
    /// Parse de `std::env::args` (sin `clap`): pares `--flag valor` y flags
    /// booleanos; `--help` gana sobre todo.
    fn parse(iter: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut args = Self {
            host: "teaspeak".to_owned(),
            port: 9987,
            size: None,
            privilege_key: None,
            concurrency: DEFAULT_CONCURRENCY,
            rate: DEFAULT_RATE,
            clean: false,
            skip_clients: false,
            help: false,
        };
        let mut it = iter;
        while let Some(flag) = it.next() {
            let mut value =
                |flag: &str| it.next().ok_or_else(|| format!("falta el valor de {flag}"));
            match flag.as_str() {
                "--host" => args.host = value(&flag)?,
                "--port" => {
                    args.port = value(&flag)?
                        .parse()
                        .map_err(|e| format!("--port inválido: {e}"))?;
                }
                "--size" => args.size = Some(value(&flag)?),
                "--privilege-key" => args.privilege_key = Some(value(&flag)?),
                "--concurrency" => {
                    args.concurrency = value(&flag)?
                        .parse::<usize>()
                        .map_err(|e| format!("--concurrency inválido: {e}"))?;
                }
                "--rate" => {
                    args.rate = value(&flag)?
                        .parse()
                        .map_err(|e| format!("--rate inválido: {e}"))?;
                }
                "--clean" => args.clean = true,
                "--skip-clients" => args.skip_clients = true,
                "--help" | "-h" => args.help = true,
                otro => return Err(format!("flag desconocido: {otro}")),
            }
        }
        if args.privilege_key.is_none()
            && let Ok(key) = std::env::var("BOT_EDICION_PRIVILEGE_KEY")
            && !key.trim().is_empty()
        {
            args.privilege_key = Some(key);
        }
        if !args.help {
            if !args.clean && args.size.is_none() {
                return Err(format!(
                    "falta --size (s|m|l) — o usa --clean para sólo limpiar\n{SEED_USAGE}"
                ));
            }
            if let Some(size) = &args.size
                && !matches!(size.as_str(), "s" | "m" | "l")
            {
                return Err(format!("--size inválido: {size:?} (s|m|l)"));
            }
            if args.concurrency == 0 {
                return Err("--concurrency debe ser >= 1".to_owned());
            }
            if args.rate == 0 {
                return Err("--rate debe ser >= 1".to_owned());
            }
        }
        Ok(args)
    }
}

// ============================================================================
// Tamaños y nombres
// ============================================================================

/// Dimensiones de cada tamaño (brief de la Fase 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SizeSpec {
    /// Canales raíz `[mcp-test] bench-ch-<NN>`.
    channels: usize,
    /// Cuántos de esos canales llevan subcanal(es).
    parents_with_sub: usize,
    /// Subcanales por padre.
    subs_per_parent: usize,
    /// Grupos de servidor `[mcp-test] bench-grp-<NN>`.
    server_groups: usize,
    /// Grupos de canal `[mcp-test] bench-cg-<NN>`.
    channel_groups: usize,
    /// Clientes sintéticos `[mcp-test] bench-user-<NNN>`.
    clients: usize,
    /// Membresías (grupos de servidor) por cliente.
    memberships_per_client: usize,
    /// Asignaciones de grupo de canal totales.
    chan_group_assignments: usize,
}

/// Spec de `s`/`m`/`l` (`s` es no-op y se filtra antes de llegar aquí).
#[must_use]
fn spec(size: &str) -> SizeSpec {
    match size {
        "m" => SizeSpec {
            channels: 25,
            parents_with_sub: 5,
            subs_per_parent: 1,
            server_groups: 15,
            channel_groups: 5,
            clients: 50,
            memberships_per_client: 3,
            chan_group_assignments: 20,
        },
        // "l" (única otra grafía posible: `s` ya se filtró).
        _ => SizeSpec {
            channels: 60,
            parents_with_sub: 15,
            subs_per_parent: 1,
            server_groups: 35,
            channel_groups: 10,
            clients: 300,
            memberships_per_client: 2,
            chan_group_assignments: 60,
        },
    }
}

/// Nombre de un canal raíz: `[mcp-test] bench-ch-<NN>` (2 dígitos).
#[must_use]
fn channel_name(n: usize) -> String {
    format!("{PREFIX}ch-{n:02}")
}

/// Nombre de un subcanal: `[mcp-test] bench-ch-<NN>-sub-<k>`.
#[must_use]
fn sub_name(n: usize, k: usize) -> String {
    format!("{}ch-{n:02}-sub-{k}", PREFIX)
}

/// Nombre de un grupo de servidor: `[mcp-test] bench-grp-<NN>`.
#[must_use]
fn server_group_name(n: usize) -> String {
    format!("{PREFIX}grp-{n:02}")
}

/// Nombre de un grupo de canal: `[mcp-test] bench-cg-<NN>`.
#[must_use]
fn channel_group_name(n: usize) -> String {
    format!("{PREFIX}cg-{n:02}")
}

/// Nickname de un cliente sintético: `[mcp-test] bench-user-<NNN>`.
#[must_use]
fn user_name(n: usize) -> String {
    format!("{PREFIX}user-{n:03}")
}

/// Descripción de canal de ~200 caracteres (peso realista para el
/// snapshot): frase base + relleno, recorte por chars.
#[must_use]
fn channel_description(n: usize) -> String {
    let mut out = format!(
        "Canal sintetico {n} del laboratorio de rendimiento del Bot Edicion \
         (perf-lab seed): descripcion larga para dar peso realista al snapshot."
    );
    while out.chars().count() < 200 {
        out.push_str(" dato-de-peso-0123456789");
    }
    out.chars().take(200).collect()
}

/// Membresías del cliente i (0-based) sobre G grupos: G >= per_client
/// garantiza índices distintos (consecutivos módulo G).
#[must_use]
fn memberships_for(i: usize, groups: &[u32], per_client: usize) -> Vec<u32> {
    let g = groups.len().max(1);
    (0..per_client).map(|k| groups[(i + k) % g]).collect()
}

// ============================================================================
// Extractores de líneas de respuesta (identidad de línea, hallazgo 2)
// ============================================================================

/// Primer id (`key`) de las partes de las líneas con ese nombre.
fn first_id_of(lines: &[ExecLine], line_name: &str, key: &str) -> Option<u32> {
    lines
        .iter()
        .filter(|(name, _)| name == line_name)
        .find_map(|(_, parts)| {
            parts
                .iter()
                .find_map(|p| p.get(key).and_then(|v| v.parse::<u32>().ok()))
        })
}

/// Partes (clonadas) de TODAS las líneas con ese nombre.
fn rows_of_line(lines: &[ExecLine], line_name: &str) -> Vec<Part> {
    lines
        .iter()
        .filter(|(name, _)| name == line_name)
        .flat_map(|(_, parts)| parts.iter().cloned())
        .collect()
}

/// Parse de filas `notifyclientdbfind`/`notifyclientinfo` → (cldbid,
/// nickname): acepta ambas grafías del id (`cldbid`/`client_database_id`).
fn db_rows(lines: &[ExecLine], line_name: &str) -> Vec<(u32, String)> {
    rows_of_line(lines, line_name)
        .into_iter()
        .filter_map(|p| {
            let cldbid = ["cldbid", "client_database_id"]
                .iter()
                .find_map(|k| p.get(k).and_then(|v| v.parse::<u32>().ok()))?;
            let nick = p.get("client_nickname").unwrap_or_default().to_owned();
            Some((cldbid, nick))
        })
        .collect()
}

/// Profundidad de un canal en el árbol (raíz = 1) para borrar hijos antes
/// que padres; `by_cid` resuelve (cid, parent) del MISMO conjunto.
fn channel_depth(parent: Option<u32>, by_cid: &dyn Fn(u32) -> Option<Option<u32>>) -> usize {
    let mut depth = 1;
    let mut cur = parent;
    while let Some(p) = cur {
        let Some(grandparent) = by_cid(p) else {
            break;
        };
        depth += 1;
        cur = grandparent;
    }
    depth
}

// ============================================================================
// Progreso y resumen
// ============================================================================

/// Contador de progreso: una línea cada 10 ítems (tracing info).
struct Progress {
    done: usize,
    total: usize,
}

impl Progress {
    fn new(total: usize) -> Self {
        Self { done: 0, total }
    }

    /// Registra un ítem terminado; imprime cada 10 (y al final).
    fn tick(&mut self, what: &str) {
        self.done += 1;
        if self.done.is_multiple_of(10) || self.done == self.total {
            tracing::info!("{what}: {}/{}", self.done, self.total);
        }
    }
}

/// Resumen final de la corrida (conteos; el wall lo añade `render`).
#[derive(Debug, Default)]
struct Summary {
    channels: usize,
    subchannels: usize,
    server_groups: usize,
    channel_groups: usize,
    clients_ok: usize,
    clients_failed: usize,
    memberships_ok: usize,
    memberships_failed: usize,
    chan_group_ok: usize,
    chan_group_failed: usize,
    warnings: usize,
}

impl Summary {
    /// Bloque legible para stdout (siempre visible, no sólo con tracing).
    fn render(&self, wall: Duration) -> String {
        format!(
            "seed resumen (wall {:.1}s):\n\
             - canales raíz:      {}\n\
             - subcanales:        {}\n\
             - grupos servidor:   {}\n\
             - grupos canal:      {}\n\
             - clientes ok/fail:  {}/{}\n\
             - membresías ok/fail: {}/{}\n\
             - grupos de canal asignados ok/fail: {}/{}\n\
             - avisos:            {}",
            wall.as_secs_f64(),
            self.channels,
            self.subchannels,
            self.server_groups,
            self.channel_groups,
            self.clients_ok,
            self.clients_failed,
            self.memberships_ok,
            self.memberships_failed,
            self.chan_group_ok,
            self.chan_group_failed,
            self.warnings,
        )
    }
}

// ============================================================================
// Conexión admin (reintentos + privilegekeyuse)
// ============================================================================

/// Conecta la sesión admin con reintentos (patrón RealConnFactory:
/// identidad NUEVA por intento) y consume la privilege key.
///
/// La key JAMÁS se loguea; un rechazo se informa con el error tipado
/// (que no contiene la key).
async fn connect_admin(
    address: &str,
    rate: u32,
    privilege_key: &str,
) -> Result<BedConnection, String> {
    let mut last = String::from("sin intentos");
    for attempt in 1..=CONNECT_ATTEMPTS {
        // Identidad nueva por intento (patrón probe: sin ventana de clones
        // por uid); el hwid único por intento lo genera el actor (1.3).
        let params = ConnectParams::new(address, ADMIN_NICK, identity::create())
            .rate_limit_cmds_per_sec(rate);
        match BedConnection::connect(params).await {
            Ok(con) => {
                use_key(&con, privilege_key).await?;
                return Ok(con);
            }
            Err(cause) => {
                last = cause.to_string();
                tracing::warn!(attempt, "conexión admin falló; se reintenta");
            }
        }
        if attempt < CONNECT_ATTEMPTS {
            tokio::time::sleep(CONNECT_RETRY_PAUSE).await;
        }
    }
    Err(format!(
        "no se pudo conectar a {address} tras {CONNECT_ATTEMPTS} intentos: {last} \
         (si el server rechaza con 521/530, espera unos segundos y reintenta)"
    ))
}

/// `privilegekeyuse token=<key>` con veredicto ok (id=0). Sin la key en
/// ningún mensaje.
async fn use_key(con: &BedConnection, key: &str) -> Result<(), String> {
    let cmd = CommandBuilder::new("privilegekeyuse").arg("token", key);
    match con.exec(&cmd).await {
        Ok(_) => Ok(()), // id=0: veredicto ok
        Err(TsError::TokenUseLimitReached) => Err(
            "la privilege key YA FUE consumida (id 3857): ejecuta scripts/ts-reset.sh \
             para regenerar el fixture y su token"
                .to_owned(),
        ),
        Err(error) => Err(format!(
            "el server rechazó la privilege key ({error}); genera una key nueva \
             (scripts/ts-token.sh) y reintenta"
        )),
    }
}

// ============================================================================
// Escrituras admin
// ============================================================================

/// `channelcreate [cpid=] channel_name= channel_topic= channel_description=
/// channel_flag_permanent=1` → cid del `notifychannelcreated` (identidad de
/// línea: una `notifychanneledited` ajena no puede suplantar la creación).
async fn create_channel(
    admin: &BedConnection,
    name: &str,
    parent: Option<u32>,
    topic: &str,
    description: &str,
) -> Result<u32, String> {
    let cmd = CommandBuilder::new("channelcreate")
        .arg("cpid", parent.unwrap_or(0))
        .arg("channel_name", name)
        .arg("channel_topic", topic)
        .arg("channel_description", description)
        .arg("channel_flag_permanent", "1");
    let lines = admin
        .exec_lines(&cmd)
        .await
        .map_err(|e| format!("channelcreate {name:?}: {e}"))?;
    first_id_of(&lines, "notifychannelcreated", "cid")
        .ok_or_else(|| format!("channelcreate {name:?} sin notifychannelcreated con cid"))
}

/// `servergroupadd name= type=1` → sgid del `notifyservergroupadded`.
async fn create_server_group(admin: &BedConnection, name: &str) -> Result<u32, String> {
    let cmd = CommandBuilder::new("servergroupadd")
        .arg("name", name)
        .arg("type", 1);
    let lines = admin
        .exec_lines(&cmd)
        .await
        .map_err(|e| format!("servergroupadd {name:?}: {e}"))?;
    first_id_of(&lines, "notifyservergroupadded", "sgid")
        .ok_or_else(|| format!("servergroupadd {name:?} sin sgid"))
}

/// `channelgroupadd name= type=1` → cgid del `notifychannelgroupadded`.
async fn create_channel_group(admin: &BedConnection, name: &str) -> Result<u32, String> {
    let cmd = CommandBuilder::new("channelgroupadd")
        .arg("name", name)
        .arg("type", 1);
    let lines = admin
        .exec_lines(&cmd)
        .await
        .map_err(|e| format!("channelgroupadd {name:?}: {e}"))?;
    first_id_of(&lines, "notifychannelgroupadded", "cgid")
        .ok_or_else(|| format!("channelgroupadd {name:?} sin cgid"))
}

/// Sube (best-effort) el límite de clones por IP del grupo por defecto:
/// los clientes sintéticos coexisten desde la misma IP (mismo remedio que
/// el e2e de bot-edicion). Un fallo es AVISO, no error: la siembra sólo se
/// vuelve más lenta (los reintentos absorben el 521).
async fn raise_clone_limit(admin: &BedConnection, concurrency: usize) {
    let guest_sgid = admin
        .book_snapshot()
        .server
        .default_server_group
        .unwrap_or(11);
    let value = (concurrency + 5).max(10);
    let cmd = CommandBuilder::new("servergroupaddperm")
        .arg("sgid", guest_sgid)
        .arg("permsid", CLONES_PERM)
        .arg("permvalue", value)
        .arg("permnegated", "0")
        .arg("permskip", "0");
    match admin.exec(&cmd).await {
        Ok(_) => {
            tracing::info!(
                sgid = guest_sgid,
                value,
                "límite de clones por IP del grupo por defecto subido (best-effort)"
            );
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "no se pudo subir el límite de clones por IP; la siembra será más lenta"
            );
        }
    }
}

// ============================================================================
// Clientes sintéticos
// ============================================================================

/// Conecta un cliente sintético (identidad nueva por intento, reintentos
/// del patrón probe). El nickname único garantiza filas distintas.
async fn connect_client(address: &str, nickname: &str) -> Result<BedConnection, String> {
    let mut last = String::from("sin intentos");
    for attempt in 1..=CONNECT_ATTEMPTS {
        let params = ConnectParams::new(address, nickname, identity::create());
        match BedConnection::connect(params).await {
            Ok(con) => return Ok(con),
            Err(cause) => last = cause.to_string(),
        }
        tracing::warn!(attempt, nickname, "conexión de cliente falló; se reintenta");
        if attempt < CONNECT_ATTEMPTS {
            tokio::time::sleep(CONNECT_RETRY_PAUSE).await;
        }
    }
    Err(format!(
        "no se pudo conectar al cliente {nickname} tras {CONNECT_ATTEMPTS} intentos: {last}"
    ))
}

/// Espera a que el Book del admin vea al cliente por nickname (el enterview
/// llega por notificación y refresca el Book en idle) y devuelve su clid.
async fn wait_visible(admin: &BedConnection, nickname: &str) -> Result<u32, String> {
    let deadline = Instant::now() + CLIENT_VISIBLE_TIMEOUT;
    loop {
        let clid = admin
            .book_snapshot()
            .clients
            .iter()
            .find(|c| c.nickname == nickname)
            .map(|c| c.clid);
        if let Some(clid) = clid {
            return Ok(clid);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "el admin nunca vio al cliente {nickname:?} en el Book ({CLIENT_VISIBLE_TIMEOUT:?})"
            ));
        }
        tokio::time::sleep(CLIENT_VISIBLE_POLL).await;
    }
}

/// cldbid del cliente vía `clientinfo clid=` (patrón own_client_info: el
/// parse lee `client_database_id` de la línea `notifyclientinfo`).
async fn client_cldbid(admin: &BedConnection, clid: u32) -> Result<u32, String> {
    let cmd = CommandBuilder::new("clientinfo").arg("clid", clid);
    let lines = admin
        .exec_lines(&cmd)
        .await
        .map_err(|e| format!("clientinfo clid={clid}: {e}"))?;
    rows_of_line(&lines, "notifyclientinfo")
        .into_iter()
        .find_map(|p| {
            p.get("client_database_id")
                .and_then(|v| v.parse::<u32>().ok())
        })
        .ok_or_else(|| format!("clientinfo clid={clid} sin client_database_id en notifyclientinfo"))
}

/// Ciclo completo de UN cliente sintético: connect (con reintentos) →
/// visible en el Book del admin → cldbid → membresías → grupo de canal →
/// desconexión LIMPIA (la fila y las membresías persisten).
///
/// Los fallos de asignación se cuentan en el resumen compartido y NO tiran
/// la corrida (el bench debe poder iterar sobre lo que haya).
async fn seed_one_client(
    address: &str,
    admin: &BedConnection,
    nickname: &str,
    memberships: &[u32],
    chan_group: Option<(u32, u32)>,
    summary: &Mutex<Summary>,
) -> Result<(), String> {
    let con = connect_client(address, nickname).await?;
    let result = async {
        let clid = wait_visible(admin, nickname).await?;
        let cldbid = client_cldbid(admin, clid).await?;
        for sgid in memberships {
            let cmd = CommandBuilder::new("servergroupaddclient")
                .arg("sgid", *sgid)
                .arg("cldbid", cldbid);
            match admin.exec(&cmd).await {
                Ok(_) => summary.lock().await.memberships_ok += 1,
                Err(e) => {
                    let mut s = summary.lock().await;
                    s.memberships_failed += 1;
                    s.warnings += 1;
                    tracing::warn!("servergroupaddclient sgid={sgid} cldbid={cldbid}: {e}");
                }
            }
        }
        if let Some((cgid, cid)) = chan_group {
            let cmd = CommandBuilder::new("setclientchannelgroup")
                .arg("cgid", cgid)
                .arg("cid", cid)
                .arg("cldbid", cldbid);
            match admin.exec(&cmd).await {
                Ok(_) => summary.lock().await.chan_group_ok += 1,
                Err(e) => {
                    let mut s = summary.lock().await;
                    s.chan_group_failed += 1;
                    s.warnings += 1;
                    tracing::warn!("setclientchannelgroup cgid={cgid} cid={cid}: {e}");
                }
            }
        }
        Ok::<(), String>(())
    }
    .await;
    // Desconexión LIMPIA SIEMPRE (incluso tras error de asignación): el
    // slot de clones se libera y la fila de BD queda persistida.
    if let Err(e) = con.disconnect().await {
        tracing::warn!(nickname, "desconexión del cliente falló: {e}");
    }
    result
}

// ============================================================================
// Limpieza (--clean)
// ============================================================================

/// Resumen de la limpieza.
#[derive(Debug, Default)]
struct CleanReport {
    channels: usize,
    memberships: usize,
    server_groups: usize,
    channel_groups: usize,
    clients: usize,
    warnings: usize,
}

impl CleanReport {
    fn render(&self, wall: Duration) -> String {
        format!(
            "seed --clean resumen (wall {:.1}s):\n\
             - membresías quitadas: {}\n\
             - canales borrados:    {}\n\
             - grupos servidor:     {}\n\
             - grupos canal:        {}\n\
             - filas de cliente:    {}\n\
             - avisos:              {}",
            wall.as_secs_f64(),
            self.memberships,
            self.channels,
            self.server_groups,
            self.channel_groups,
            self.clients,
            self.warnings,
        )
    }
}

/// Tope del barrido de clientes en `--clean`: los nicknames del seed son
/// deterministas (`[mcp-test] bench-user-<NNN>`, 300 = tamaño `l`), y el
/// QUIRK del fixture (TeaSpeak 1.5.6) es que `clientdbfind` NO hace match
/// por subcadena: exige el nickname COMPLETO. Se barre 001..300 un comando
/// por nickname; los ausentes responden 1281 (Empty) y se saltan.
const MAX_CLIENT_SWEEP: usize = 300;

/// Borra TODO lo `[mcp-test] bench-` del fixture.
///
/// ORDEN (lección 1.1.0 / manager.rs): primero las MEMBRESÍAS de los
/// clientes sembrados — mientras los grupos siguen existiendo, para que
/// `servergroupdelclient` pueda quitarlas de verdad —, luego canales
/// (hijos antes que padres), grupos de servidor, grupos de canal y por
/// último las filas de cliente (`clientdbdelete` SIEMPRE después de quitar
/// sus membresías: el server no arrastra las membresías al borrar la fila).
async fn clean(admin: &BedConnection) -> CleanReport {
    let mut report = CleanReport::default();
    let bench = |name: &str| name.starts_with(PREFIX);

    // ---- clientes sembrados: clientdbfind por nickname EXACTO (quirk
    // ---- del fixture: sin match por subcadena; ver MAX_CLIENT_SWEEP) ----
    let mut clients: Vec<(u32, String)> = Vec::new();
    let mut progress = Progress::new(MAX_CLIENT_SWEEP);
    for n in 1..=MAX_CLIENT_SWEEP {
        let pattern = user_name(n);
        let cmd = CommandBuilder::new("clientdbfind").arg("pattern", pattern.clone());
        match admin.exec_lines(&cmd).await {
            Ok(lines) => clients.extend(db_rows(&lines, "notifyclientdbfind")),
            // Ausente (nunca sembrado o ya borrado): sigue el barrido.
            Err(TsError::Empty { .. }) => {}
            Err(e) => {
                // Un fallo puntual NO tira la limpieza (best-effort, como
                // el resto de pasos).
                report.warnings += 1;
                tracing::warn!("clientdbfind {pattern:?}: {e}");
            }
        }
        progress.tick("nicknames de cliente barridos");
    }
    if !clients.is_empty() {
        tracing::info!(
            encontrados = clients.len(),
            "clientes sembrados localizados por nickname exacto"
        );
    }

    // ---- membresías ANTES de borrar grupos (red de seguridad 1.1.0) ----
    let mut progress = Progress::new(clients.len());
    for (cldbid, nick) in &clients {
        if !bench(nick) {
            continue; // defensivo: el patrón ya filtra
        }
        let groups = match admin
            .exec_lines(&CommandBuilder::new("servergroupsbyclientid").arg("cldbid", *cldbid))
            .await
        {
            Ok(lines) => rows_of_line(&lines, "notifyservergroupsbyclientid"),
            Err(TsError::Empty { .. }) => Vec::new(), // guest: sin grupos
            Err(e) => {
                tracing::warn!("servergroupsbyclientid cldbid={cldbid}: {e}");
                report.warnings += 1;
                Vec::new()
            }
        };
        for part in groups {
            let Some(sgid) = part.get("sgid").and_then(|v| v.parse::<u32>().ok()) else {
                continue;
            };
            let cmd = CommandBuilder::new("servergroupdelclient")
                .arg("sgid", sgid)
                .arg("cldbid", *cldbid);
            match admin.exec(&cmd).await {
                Ok(_) => report.memberships += 1,
                Err(e) => {
                    // Membresía zombi (1.1.0): aviso y seguimos — la fila de
                    // cliente se borra igual.
                    report.warnings += 1;
                    tracing::warn!("servergroupdelclient sgid={sgid} cldbid={cldbid}: {e}");
                }
            }
        }
        progress.tick("clientes inspeccionados");
    }

    // ---- canales: hijos antes que padres (profundidad descendente) ----
    let snapshot = admin.book_snapshot();
    let bench_channels: Vec<(u32, Option<u32>)> = snapshot
        .channels
        .iter()
        .filter(|c| bench(&c.name))
        .map(|c| (c.cid, c.parent))
        .collect();
    let by_cid = |cid: u32| {
        bench_channels
            .iter()
            .find(|(c, _)| *c == cid)
            .map(|(_, parent)| *parent)
    };
    let mut ordered: Vec<(usize, u32)> = bench_channels
        .iter()
        .map(|(cid, parent)| (channel_depth(*parent, &by_cid), *cid))
        .collect();
    ordered.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1))); // profundos primero
    let mut progress = Progress::new(ordered.len());
    for (_, cid) in ordered {
        let cmd = CommandBuilder::new("channeldelete")
            .arg("cid", cid)
            .arg("force", "1");
        match admin.exec(&cmd).await {
            Ok(_) => report.channels += 1,
            Err(e) => {
                report.warnings += 1;
                tracing::warn!("channeldelete cid={cid}: {e}");
            }
        }
        progress.tick("canales borrados");
    }

    // ---- grupos de servidor (servergrouplist FRESCO, caps B: OK) ----
    let groups: Vec<(u32, String)> = match admin
        .exec_lines(&CommandBuilder::new("servergrouplist"))
        .await
    {
        Ok(lines) => rows_of_line(&lines, "notifyservergrouplist")
            .into_iter()
            .filter_map(|p| {
                Some((
                    p.get("sgid").and_then(|v| v.parse::<u32>().ok())?,
                    p.get("name").unwrap_or_default().to_owned(),
                ))
            })
            .collect(),
        Err(e) => {
            tracing::warn!("servergrouplist falló: {e}");
            report.warnings += 1;
            Vec::new()
        }
    };
    let mut progress = Progress::new(groups.len());
    for (sgid, name) in groups {
        if bench(&name) {
            let cmd = CommandBuilder::new("servergroupdel")
                .arg("sgid", sgid)
                .arg("force", "1");
            match admin.exec(&cmd).await {
                Ok(_) => report.server_groups += 1,
                Err(e) => {
                    report.warnings += 1;
                    tracing::warn!("servergroupdel sgid={sgid}: {e}");
                }
            }
        }
        progress.tick("grupos servidor");
    }

    // ---- grupos de canal (channelgrouplist FRESCO, caps A: OK) ----
    let cgroups: Vec<(u32, String)> = match admin
        .exec_lines(&CommandBuilder::new("channelgrouplist"))
        .await
    {
        Ok(lines) => rows_of_line(&lines, "notifychannelgrouplist")
            .into_iter()
            .filter_map(|p| {
                Some((
                    p.get("cgid").and_then(|v| v.parse::<u32>().ok())?,
                    p.get("name").unwrap_or_default().to_owned(),
                ))
            })
            .collect(),
        Err(e) => {
            tracing::warn!("channelgrouplist falló: {e}");
            report.warnings += 1;
            Vec::new()
        }
    };
    let mut progress = Progress::new(cgroups.len());
    for (cgid, name) in cgroups {
        if bench(name.as_str()) {
            let cmd = CommandBuilder::new("channelgroupdel")
                .arg("cgid", cgid)
                .arg("force", "1");
            match admin.exec(&cmd).await {
                Ok(_) => report.channel_groups += 1,
                Err(e) => {
                    report.warnings += 1;
                    tracing::warn!("channelgroupdel cgid={cgid}: {e}");
                }
            }
        }
        progress.tick("grupos canal");
    }

    // ---- filas de cliente (SIEMPRE después de las membresías) ----
    let mut progress = Progress::new(clients.len());
    for (cldbid, nick) in clients {
        if !bench(&nick) {
            continue;
        }
        let cmd = CommandBuilder::new("clientdbdelete").arg("cldbid", cldbid);
        match admin.exec(&cmd).await {
            Ok(_) => report.clients += 1,
            Err(e) => {
                // 512/768 de una limpieza previa = éxito con nota (patrón
                // manager.rs): aviso, la fila ya no está.
                report.warnings += 1;
                tracing::warn!("clientdbdelete cldbid={cldbid}: {e}");
            }
        }
        progress.tick("clientes borrados");
    }

    report
}

// ============================================================================
// Siembra
// ============================================================================

/// Siembra el tamaño pedido sobre la conexión admin.
async fn seed(admin: &Arc<BedConnection>, args: &Args, s: &SizeSpec) -> Summary {
    let mut summary = Summary::default();
    let address = format!("{}:{}", args.host, args.port);

    // ---- canales raíz ----
    let mut channel_cids: Vec<u32> = Vec::with_capacity(s.channels);
    let mut progress = Progress::new(s.channels);
    for n in 1..=s.channels {
        match create_channel(
            admin,
            &channel_name(n),
            None,
            &format!("topic sintético del canal {n} (perf-lab seed)"),
            &channel_description(n),
        )
        .await
        {
            Ok(cid) => {
                channel_cids.push(cid);
                summary.channels += 1;
            }
            Err(e) => {
                summary.warnings += 1;
                tracing::warn!("{e}");
            }
        }
        progress.tick("canales raíz creados");
    }

    // ---- subcanales (bajo los primeros N canales) ----
    let mut progress = Progress::new(s.parents_with_sub * s.subs_per_parent);
    for n in 1..=s.parents_with_sub {
        let Some(&parent_cid) = channel_cids.get(n - 1) else {
            continue; // el padre falló: se salta su subcanal
        };
        for k in 1..=s.subs_per_parent {
            match create_channel(
                admin,
                &sub_name(n, k),
                Some(parent_cid),
                &format!("topic sintético del subcanal {n}-{k} (perf-lab seed)"),
                &channel_description(n * 100 + k),
            )
            .await
            {
                Ok(_) => summary.subchannels += 1,
                Err(e) => {
                    summary.warnings += 1;
                    tracing::warn!("{e}");
                }
            }
            progress.tick("subcanales creados");
        }
    }

    // ---- grupos de servidor ----
    let mut group_sgids: Vec<u32> = Vec::with_capacity(s.server_groups);
    let mut progress = Progress::new(s.server_groups);
    for n in 1..=s.server_groups {
        match create_server_group(admin, &server_group_name(n)).await {
            Ok(sgid) => {
                group_sgids.push(sgid);
                summary.server_groups += 1;
            }
            Err(e) => {
                summary.warnings += 1;
                tracing::warn!("{e}");
            }
        }
        progress.tick("grupos de servidor creados");
    }

    // ---- grupos de canal ----
    let mut cg_ids: Vec<u32> = Vec::with_capacity(s.channel_groups);
    let mut progress = Progress::new(s.channel_groups);
    for n in 1..=s.channel_groups {
        match create_channel_group(admin, &channel_group_name(n)).await {
            Ok(cgid) => {
                cg_ids.push(cgid);
                summary.channel_groups += 1;
            }
            Err(e) => {
                summary.warnings += 1;
                tracing::warn!("{e}");
            }
        }
        progress.tick("grupos de canal creados");
    }

    // ---- clientes sintéticos (el corazón del tamaño del snapshot) ----
    if !args.skip_clients && !group_sgids.is_empty() {
        // Best-effort: subir el límite de clones del grupo por defecto para
        // que la concurrencia sea real (mismo remedio que el e2e).
        raise_clone_limit(admin, args.concurrency).await;

        let semaphore = Arc::new(Semaphore::new(args.concurrency));
        let shared = Arc::new(Mutex::new(Summary::default()));
        let mut set: JoinSet<()> = JoinSet::new();
        for i in 0..s.clients {
            let n = i + 1;
            let nickname = user_name(n);
            let memberships = memberships_for(i, &group_sgids, s.memberships_per_client);
            // Asignación de grupo de canal para los primeros <assignments>
            // clientes: cgid y cid repartidos por índice (determinista). Si
            // falló la creación de canales o grupos, la asignación se salta
            // (contará como cliente sin canal, no como pánico).
            let chan_group = if n <= s.chan_group_assignments
                && !cg_ids.is_empty()
                && !channel_cids.is_empty()
            {
                let cgid = cg_ids[(n - 1) % cg_ids.len()];
                let cid = channel_cids[(n - 1) % channel_cids.len()];
                Some((cgid, cid))
            } else {
                None
            };
            // El permit se libera al terminar la tarea (vida de la conexión).
            let permit = match semaphore.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => continue, // cierre del semáforo: inalcanzable aquí
            };
            let address = address.clone();
            let admin = Arc::clone(admin);
            let shared = Arc::clone(&shared);
            set.spawn(async move {
                let _permit = permit;
                let result = seed_one_client(
                    &address,
                    &admin,
                    &nickname,
                    &memberships,
                    chan_group,
                    &shared,
                )
                .await;
                let mut s = shared.lock().await;
                match result {
                    Ok(()) => s.clients_ok += 1,
                    Err(e) => {
                        s.clients_failed += 1;
                        s.warnings += 1;
                        tracing::warn!("{e}");
                    }
                }
            });
        }
        let mut progress = Progress::new(s.clients);
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(()) => {}
                Err(e) => {
                    shared.lock().await.clients_failed += 1;
                    tracing::warn!("tarea de cliente falló al esperarla: {e}");
                }
            }
            progress.tick("clientes sembrados");
        }
        let s2 = shared.lock().await;
        summary.clients_ok = s2.clients_ok;
        summary.clients_failed = s2.clients_failed;
        summary.memberships_ok = s2.memberships_ok;
        summary.memberships_failed = s2.memberships_failed;
        summary.chan_group_ok = s2.chan_group_ok;
        summary.chan_group_failed = s2.chan_group_failed;
        summary.warnings += s2.warnings;
    }

    summary
}

// ============================================================================
// main
// ============================================================================

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
}

#[tokio::main]
async fn main() {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("seed: {error}\n{SEED_USAGE}");
            std::process::exit(2);
        }
    };
    if args.help {
        println!(
            "{SEED_USAGE}\n\n\
             Puebla el fixture TeaSpeak LOCAL con datos [mcp-test] bench-* \
             (Fase 1 del plan de rendimiento).\n\
             Tamaños: s = no-op · m = 25 canales/15 grupos/50 clientes · \
             l = 60 canales/35 grupos/300 clientes.\n\
             --clean borra todo lo sembrado y sale. --skip-clients siembra \
             sólo canales y grupos.\n\
             Privilege key: --privilege-key o env BOT_EDICION_PRIVILEGE_KEY \
             (scripts/ts-token.sh la extrae del fixture)."
        );
        return;
    }
    init_tracing();

    // Regla de oro: PRODUCCIÓN PROHIBIDA (guard ANTES de tocar la red).
    if let Err(error) = ensure_local_host(&args.host, "seed") {
        eprintln!("seed: {error}");
        std::process::exit(1);
    }

    let started = Instant::now();
    if let Err(error) = run(&args).await {
        eprintln!("seed: {error}");
        std::process::exit(1);
    }
    tracing::info!(wall_s = started.elapsed().as_secs_f64(), "seed terminó");
}

async fn run(args: &Args) -> Result<(), String> {
    let address = format!("{}:{}", args.host, args.port);
    let started = Instant::now();

    // Tamaño s: no-op explícito (el fixture queda tal cual, sin conectar).
    if let Some(size) = &args.size
        && size == "s"
        && !args.clean
    {
        println!("seed: --size s es un no-op (no se siembra nada); usa --size m|l o --clean");
        return Ok(());
    }

    let key = args.privilege_key.as_deref().ok_or_else(|| {
        "falta la privilege key: --privilege-key <key> o env BOT_EDICION_PRIVILEGE_KEY \
         (scripts/ts-token.sh la extrae del fixture)"
            .to_owned()
    })?;

    let admin = Arc::new(connect_admin(&address, args.rate, key).await?);
    tracing::info!(address = %address, "sesión admin establecida (privilege key consumida)");

    if args.clean {
        let report = clean(&admin).await;
        println!("{}", report.render(started.elapsed()));
    } else {
        let size = args.size.as_deref().unwrap_or("l");
        let summary = seed(&admin, args, &spec(size)).await;
        println!("{}", summary.render(started.elapsed()));
    }

    admin
        .disconnect()
        .await
        .map_err(|e| format!("cierre de la sesión admin: {e}"))
}

// ============================================================================
// Tests de unidad (puros, sin red)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use bed_conn::codec::parse_command;

    fn line(raw: &str) -> ExecLine {
        let parsed = parse_command(raw).expect("línea válida");
        (parsed.name, parsed.parts)
    }

    #[test]
    fn nombres_llevan_prefijo_y_formato() {
        assert_eq!(channel_name(1), "[mcp-test] bench-ch-01");
        assert_eq!(channel_name(60), "[mcp-test] bench-ch-60");
        assert_eq!(sub_name(3, 1), "[mcp-test] bench-ch-03-sub-1");
        assert_eq!(server_group_name(7), "[mcp-test] bench-grp-07");
        assert_eq!(channel_group_name(4), "[mcp-test] bench-cg-04");
        assert_eq!(user_name(1), "[mcp-test] bench-user-001");
        assert_eq!(user_name(300), "[mcp-test] bench-user-300");
        for name in [
            channel_name(1),
            sub_name(1, 1),
            server_group_name(1),
            channel_group_name(1),
            user_name(1),
        ] {
            assert!(name.starts_with("[mcp-test] bench-"), "{name} sin prefijo");
        }
    }

    #[test]
    fn specs_m_y_l_casan_con_el_brief() {
        let m = spec("m");
        assert_eq!(
            (
                m.channels,
                m.parents_with_sub,
                m.server_groups,
                m.channel_groups,
                m.clients
            ),
            (25, 5, 15, 5, 50)
        );
        assert_eq!(
            (m.memberships_per_client, m.chan_group_assignments),
            (3, 20)
        );
        let l = spec("l");
        assert_eq!(
            (
                l.channels,
                l.parents_with_sub,
                l.server_groups,
                l.channel_groups,
                l.clients
            ),
            (60, 15, 35, 10, 300)
        );
        assert_eq!(
            (l.memberships_per_client, l.chan_group_assignments),
            (2, 60)
        );
        // El barrido de --clean cubre HASTA el tamaño máximo: cualquier
        // nickname que el seed pueda crear es alcanzable por el sweep
        // (quirk clientdbfind: match por nickname EXACTO).
        assert!(
            MAX_CLIENT_SWEEP >= spec("l").clients && MAX_CLIENT_SWEEP >= spec("m").clients,
            "el sweep de clean debe cubrir los dos tamaños"
        );
        assert_eq!(user_name(MAX_CLIENT_SWEEP), format!("{PREFIX}user-300"));
    }

    #[test]
    fn descripcion_de_canal_es_de_200_caracteres() {
        let d = channel_description(1);
        assert_eq!(d.chars().count(), 200, "la descripción debe ser de ~200");
        assert!(d.contains("laboratorio de rendimiento"));
    }

    #[test]
    fn membresias_son_distintas_y_dentro_del_rango() {
        let groups: Vec<u32> = (100..115).collect(); // 15 grupos (size m)
        for i in 0..50 {
            let m = memberships_for(i, &groups, 3);
            assert_eq!(m.len(), 3);
            let mut sorted = m.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), 3, "sin repetidos para el cliente {i}: {m:?}");
            assert!(m.iter().all(|g| groups.contains(g)));
        }
        // Con 2 por cliente (size l) igual de sanas.
        for i in 0..7 {
            let m = memberships_for(i, &groups, 2);
            assert_ne!(m[0], m[1]);
        }
    }

    #[test]
    fn first_id_of_filtra_por_nombre_de_linea() {
        let lines = vec![
            line("notifychannelcreated cid=6 cpid=0 channel_name=uno"),
            line("notifychanneledited cid=99 channel_name=ajena"),
            line("notifychannelcreated cid=7 cpid=6 channel_name=dos"),
        ];
        assert_eq!(first_id_of(&lines, "notifychannelcreated", "cid"), Some(6));
        assert_eq!(first_id_of(&lines, "notifyservergroupadded", "sgid"), None);
    }

    #[test]
    fn db_rows_acepta_ambas_grafias_del_id() {
        let lines = vec![
            line("notifyclientdbfind cldbid=4 client_nickname=Ana"),
            line("notifyclientinfo client_database_id=9 client_nickname=Bob"),
        ];
        assert_eq!(
            db_rows(&lines, "notifyclientdbfind"),
            vec![(4, "Ana".to_owned())]
        );
        assert_eq!(
            db_rows(&lines, "notifyclientinfo"),
            vec![(9, "Bob".to_owned())]
        );
    }

    #[test]
    fn profundidad_ordena_hijos_antes_que_padres() {
        // ch-01 (raíz) → sub (padre 1) → sub-sub (padre 2): 1, 2, 3.
        let channels: Vec<Option<u32>> = vec![None, Some(1), Some(2)];
        let by_cid = |cid: u32| channels.get((cid - 1) as usize).copied();
        assert_eq!(channel_depth(None, &by_cid), 1);
        assert_eq!(channel_depth(Some(1), &by_cid), 2);
        assert_eq!(channel_depth(Some(2), &by_cid), 3);
    }

    #[test]
    fn args_por_defecto_y_errores() {
        let vacio: Vec<String> = Vec::new();
        let err = Args::parse(vacio.into_iter()).unwrap_err();
        assert!(err.contains("--size"), "sin --size debe fallar: {err}");

        let clean: Vec<String> = vec!["--clean".to_owned()];
        assert!(Args::parse(clean.into_iter()).unwrap().clean);

        let full: Vec<String> = vec![
            "--host".to_owned(),
            "teaspeak".to_owned(),
            "--size".to_owned(),
            "m".to_owned(),
            "--privilege-key".to_owned(),
            "SECRET".to_owned(),
        ];
        let args = Args::parse(full.into_iter()).unwrap();
        assert_eq!(
            (args.host.as_str(), args.size.as_deref()),
            ("teaspeak", Some("m"))
        );
        assert_eq!(args.rate, DEFAULT_RATE);
        assert_eq!(args.concurrency, DEFAULT_CONCURRENCY);

        let mal = vec!["--size".to_owned(), "gigante".to_owned()];
        assert!(Args::parse(mal.into_iter()).unwrap_err().contains("s|m|l"));
        let sin_valor = vec!["--host".to_owned()];
        assert!(
            Args::parse(sin_valor.into_iter())
                .unwrap_err()
                .contains("falta el valor")
        );
    }
}
