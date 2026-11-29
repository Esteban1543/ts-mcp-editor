//! `LiveServerApi` (tarea 2.2): la implementación REAL de [`ServerApi`]
//! sobre el actor de conexión ([`BedConnection`], tarea 1.3).
//!
//! Cada método mapea a los comandos del protocolo de CLIENTE verificados en
//! `docs/capabilities.md` (TeaSpeak 1.5.6). Donde el protocolo no ofrece
//! comando (caps A/J: `channellist`/`serverinfo` → error 256) se compone
//! desde el Book del fork vía [`BedConnection::book_snapshot`]
//! (eventualmente consistente; ver su documentación).
//!
//! # Reglas transversales
//!
//! * **Veredictos**: siempre desde la línea `error` cruda que correlaciona el
//!   actor con el `return_code` (1.3). Se propagan como
//!   [`ApiError::Server`], salvo el id 256 (`command not found`) que se
//!   convierte en [`ApiError::Unsupported`] para que la Fase 5 pueda ocultar
//!   la tool.
//! * **Extracción con identidad de línea** (hallazgo 2 del review de
//!   robustez): los extractores de ids creados (create/copy de canales y
//!   grupos, tokens) usan [`BedConnection::exec_lines`] y filtran por
//!   NOMBRE de línea (`notifychannelcreated`, `notifyservergroupadded`, …) —
//!   nunca "la última parte que parezca" del aplanado — y luego VERIFICAN
//!   con una lectura independiente FRESCA (Book o listado por comando):
//!   desajuste → [`ApiError::Inconsistent`] que nombra el desajuste. Nunca
//!   un id secuestrado ni un Ok falso.
//! * **Permisos por nombre** (D6): TODAS las lecturas usan `-permsid` y las
//!   escrituras mandan `permsid`. Los nombres se normalizan con
//!   [`norm_perm`] (quita el U+0332 del modo ts3); el catálogo completo
//!   (2.3) y la validación (2.5) son de esas tareas. La caché
//!   permid→nombre se re-consulta UNA vez ante un miss (hallazgo 5) y una
//!   `permissionlist` con ids colisionantes es [`ApiError::Inconsistent`].
//! * **Lotes**: `set_permissions`/`remove_permissions` van en UN comando con
//!   partes `|` (caps B/H: lotes de 10/5 verificados). La primera parte
//!   lleva los argumentos comunes del destino.
//! * **Timeout/Disconnected**: los devuelve `exec` tal cual (1.3). Guía de
//!   reintento: `conn.state() == Connected` ⇒ reintentar UNA vez; en
//!   `Reconnecting` el actor reintenta solo y `exec` sigue dando
//!   `Disconnected` hasta que vuelva.
//! * **Higiene**: los valores de token/uid viajan por el cable pero jamás se
//!   loguean (bed-conn solo loguea nombres de comando; ver los docs de
//!   higiene de 1.3/1.4).
//!
//! # Semántica de "vacío" (1281)
//!
//! TeaSpeak responde `error id=1281` (`sql empty result set`) cuando una
//! consulta no tiene filas. Según el método (y documentado en cada uno):
//! [`ServerApi::permissions`] lo trae como `Ok(vec![])` (lo pide la
//! orquestación: "sin permisos asignados" no es un error para el dominio),
//! [`ServerApi::client_db_info`] como `Ok(None)`; [`ServerApi::tokens`] y
//! [`ServerApi::client_db_find`] lo propagan como error (igual que
//! `FakeServer`, 2.1); [`SnapshotSource::group_members`] y
//! [`SnapshotSource::channel_group_assignments`] (implementados aquí, 3.1) lo
//! tratan como "listado vacío": grupo sin miembros / sin asignaciones es el
//! caso normal y [`crate::snapshot::capture`] lo tolera igual en fake y real
//! (en `group_members` el merge del Book puede añadir key-granted conectados
//! incluso con el listado 1281 — ver [`merge_book_members`]).
//!
//! # Quirks conocidos del fixture (documentados en cada método)
//!
//! * `tokenlist` reporta `token_id1=0` aunque la key apunte a un grupo: el
//!   destino de la key NO se puede leer del listado en TeaSpeak 1.5.6
//!   (caps E). [`TokenEntry::group_id`] queda a 0.
//! * Los grupos creados con `type=1` reciben SOLOS `b_group_is_permanent=1`
//!   (comportamiento del server, no de esta capa).
//! * `servergroupadd`/`channelgroupadd` con `type=1`: nada que hacer aquí.
//! * `servergroupclientlist` puede NO listar las membresías otorgadas por
//!   `privilegekeyuse` (la ruta de enrolamiento; hallazgo live 5.2, observado
//!   con el editor): [`SnapshotSource::group_members`] las MERGEA desde el
//!   Book mientras el cliente esté conectado — ver [`merge_book_members`]
//!   para la semántica y la limitación con los desconectados.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use bed_conn::codec::{CommandBuilder, Part, parse_permid};
use bed_conn::connection::{BedConnection, BookSnapshot, ExecLine};
use bed_conn::error::TsError;

use crate::api::{ApiError, PermOverviewRow, ServerApi, ServerInfo, TokenEntry};
use crate::model::{
    Channel, ChannelProps, ClientRef, Group, GroupKind, LivePermission, PermEntry, PermTarget,
    PermValue,
};
use crate::snapshot::{ChannelGroupAssignment, SnapshotSource};

/// Mapa permid → permsid (el contenido de la caché; se comparte por `Arc`).
type PermIdMap = Arc<HashMap<u32, String>>;
/// Caché perezosa del [`PermIdMap`] (compartida entre clones de la API).
type PermIdCache = Arc<Mutex<Option<PermIdMap>>>;

/// Implementación de [`ServerApi`] contra un servidor real por el actor de
/// conexión (D8: UNA conexión EDITOR por perfil, comandos en serie).
///
/// Construcción: [`LiveServerApi::new`] sobre un `Arc<BedConnection>` ya
/// conectado (la conexión/identidad es asunto del llamador: perfiles 1.5,
/// enrolamiento 1.6).
///
/// `Clone` barato: comparte la MISMA conexión (D8) y la MISMA caché
/// permid→nombre — lo usan los probes (4.x) y las tools (5.x) para repartir
/// trabajo sobre una sola sesión EDITOR.
#[derive(Clone)]
pub struct LiveServerApi {
    /// Conexión compartida (el actor serializa los comandos).
    conn: Arc<BedConnection>,
    /// Caché perezosa permid → permsid (UNA consulta `permissionlist`):
    /// la usan [`ServerApi::perm_overview`] (resolver `p` de las filas) y el
    /// fallback permname → permid. `None` = aún no consultada. El catálogo
    /// de permisos es estable por versión de server. Se comparte entre
    /// clones (todos hablan con el mismo server).
    perm_names: PermIdCache,
}

impl LiveServerApi {
    /// Envuelve una conexión ya conectada.
    #[must_use]
    pub fn new(conn: Arc<BedConnection>) -> Self {
        Self {
            conn,
            perm_names: Arc::new(Mutex::new(None)),
        }
    }

    /// Conexión subyacente (para probes 4.x y lifecycle 5.7, que necesitan
    /// `exec` directo p. ej. para `clientmove`).
    #[must_use]
    pub fn connection(&self) -> &BedConnection {
        &self.conn
    }

    /// `exec` (partes aplanadas) con el mapeo de errores del dominio
    /// (256 → Unsupported).
    async fn exec(&self, cmd: &CommandBuilder) -> Result<Vec<Part>, ApiError> {
        let lines = self.exec_lines(cmd).await?;
        Ok(lines.into_iter().flat_map(|(_, parts)| parts).collect())
    }

    /// `exec_lines` (respuestas CON identidad de línea, hallazgo 2 del
    /// review) con el mapeo de errores del dominio (256 → Unsupported).
    /// Lo usan los extractores sensibles (create/copy/token) y los lectores
    /// que parsean LA respuesta de un comando concreto: filtran por NOMBRE
    /// de línea en vez de aplanarlo todo (una notificación concurrente con
    /// campos homónimos — p. ej. un `notifyservergroupsbyclientid` con
    /// `cldbid` durante un `servergroupclientlist` — ya no contamina el
    /// parseo).
    async fn exec_lines(&self, cmd: &CommandBuilder) -> Result<Vec<ExecLine>, ApiError> {
        self.conn.exec_lines(cmd).await.map_err(map_ts_error)
    }

    /// Caché permid → permsid (consulta `permissionlist` UNA vez; el mapa se
    /// valida contra colisiones de ids, hallazgo 5).
    async fn perm_id_map(&self) -> Result<PermIdMap, ApiError> {
        {
            let guard = self.perm_names.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(map) = guard.as_ref() {
                return Ok(map.clone());
            }
        }
        let list = self.permission_list().await?;
        let map = Arc::new(perm_id_map_of(&list)?);
        *self.perm_names.lock().unwrap_or_else(|p| p.into_inner()) = Some(map.clone());
        Ok(map)
    }

    /// Re-fetch FORZOSO de `permissionlist` (hallazgo 5): re-consulta y
    /// REEMPLAZA la caché. Se usa tras un MISS de búsqueda: la caché puede
    /// ser de antes de una actualización del server con ids nuevos.
    async fn perm_id_map_refreshed(&self) -> Result<PermIdMap, ApiError> {
        let list = self.permission_list().await?;
        let map = Arc::new(perm_id_map_of(&list)?);
        *self.perm_names.lock().unwrap_or_else(|p| p.into_inner()) = Some(map.clone());
        Ok(map)
    }
}

// ============================================================================
// Mapeo de errores y helpers de parseo
// ============================================================================

/// Veredicto crudo → error del dominio. El id 256 (`command not found`)
/// significa "este server no tiene el comando": [`ApiError::Unsupported`]
/// para que la Fase 5 oculte la operación; el resto llega tal cual en
/// [`ApiError::Server`] (conservando `failed_permid`/`extra_msg`).
fn map_ts_error(e: TsError) -> ApiError {
    match e {
        TsError::Command {
            id: 256,
            msg,
            extra_msg,
        } => {
            let detail = extra_msg.map(|x| format!(" ({x})")).unwrap_or_default();
            ApiError::Unsupported(format!(
                "comando no soportado por el server (256): {msg}{detail}"
            ))
        }
        other => ApiError::Server(other),
    }
}

/// Normalización MÍNIMA de un permsid (D6): quita el U+0332 (combining low
/// line) que viaja en los nombres en modo ts3 y recorta espacios. El dueño
/// de la normalización canónica y del catálogo es 2.3 (`crate::catalog`);
/// aquí solo lo imprescindible para que nombres que salen y entran coincidan.
fn norm_perm(name: &str) -> String {
    name.chars()
        .filter(|&c| c != '\u{332}')
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Interpreta un `permvalue` crudo según el nombre: `b_*` es booleano, el
/// resto entero (convención TS3; la confirmación por permiso es del catálogo
/// 2.3).
fn perm_value_of(raw: i64, name: &str) -> PermValue {
    PermValue::from_raw(raw, name.starts_with("b_"))
}

/// ¿El flag booleano del wire está activo?
fn flag_on(part: &Part, key: &str) -> bool {
    part.get(key) == Some("1")
}

/// Grupos desde las partes de `notifyservergrouplist`/`notifychannelgrouplist`
/// (caps A/B: `sgid|cgid`, `name`, `type`), ordenados por id.
fn parse_groups(parts: &[Part], kind: GroupKind, id_key: &str) -> Vec<Group> {
    let mut groups: Vec<Group> = parts
        .iter()
        .filter(|p| p.get(id_key).is_some())
        .map(|p| Group {
            kind,
            id: p
                .get(id_key)
                .and_then(|v| v.parse().ok())
                .unwrap_or_default(),
            name: p.get("name").unwrap_or_default().to_owned(),
            type_: p.get("type").and_then(|v| v.parse().ok()),
        })
        .collect();
    groups.sort_by_key(|g| g.id);
    groups
}

/// Entradas de permiso desde las partes de un `*permlist` con `-permsid`
/// (caps A/C: `permsid`, `permvalue`, `permnegated`, `permskip`).
fn parse_perm_entries(parts: &[Part]) -> Vec<PermEntry> {
    parts
        .iter()
        .filter(|p| p.get("permsid").is_some())
        .map(|p| {
            let name = norm_perm(p.get("permsid").unwrap_or_default());
            let value = p
                .get("permvalue")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or_default();
            PermEntry {
                // permid es informativo (y puede traer el bit de grant).
                id: p
                    .get("permid")
                    .and_then(|raw| parse_permid(raw).ok())
                    .map(|(id, _)| id),
                value: perm_value_of(value, &name),
                negated: flag_on(p, "permnegated"),
                skip: flag_on(p, "permskip"),
                name,
            }
        })
        .collect()
}

/// cldbid de una parte de `notifyclientdbfind`/`notifyclientdbinfo`/
/// `notifyservergroupclientlist`. La grafía estándar es `cldbid`, pero
/// `clientdbinfo` (y alguna variante de los listados) responde con
/// `client_database_id` — se usa como RESPALDO cuando `cldbid` no viene
/// (bug fix: sin él, `client_db_info` viva devolvía siempre `Ok(None)`
/// porque `parse_db_clients` filtraba la parte). Si ambas grafías
/// aparecen, gana `cldbid`.
fn db_client_id(part: &Part) -> Option<&str> {
    part.get("cldbid")
        .or_else(|| part.get("client_database_id"))
}

/// Clientes de la base desde `notifyclientdbfind`/`notifyclientdbinfo`
/// (caps F: `cldbid` O `client_database_id`, `client_unique_identifier`,
/// `client_nickname`).
fn parse_db_clients(parts: &[Part]) -> Vec<ClientRef> {
    parts
        .iter()
        .filter(|p| db_client_id(p).is_some())
        .map(|p| ClientRef {
            cldbid: db_client_id(p)
                .and_then(|v| v.parse().ok())
                .unwrap_or_default(),
            clid: None,
            nickname: p.get("client_nickname").unwrap_or_default().to_owned(),
            uid: p.get("client_unique_identifier").map(str::to_owned),
            // La base de clientes no trae membresías: se consultan aparte.
            server_groups: Vec::new(),
            channel_group: None,
            channel: None,
        })
        .collect()
}

/// Filas de `channelgroupclientlist` (asignaciones de grupo de canal):
/// cada parte con `cid`, `cgid` y `cldbid` es una asignación persistente de
/// la base. Los campos extra que el server pueda añadir (nickname/uid) se
/// ignoran: el contrato [`SnapshotSource::channel_group_assignments`] sólo
/// lleva los tres ids.
fn parse_channel_group_assignments(parts: &[Part]) -> Vec<ChannelGroupAssignment> {
    parts
        .iter()
        .filter(|p| p.get("cid").is_some() && p.get("cgid").is_some() && p.get("cldbid").is_some())
        .map(|p| ChannelGroupAssignment {
            cid: p
                .get("cid")
                .and_then(|v| v.parse().ok())
                .unwrap_or_default(),
            cgid: p
                .get("cgid")
                .and_then(|v| v.parse().ok())
                .unwrap_or_default(),
            cldbid: p
                .get("cldbid")
                .and_then(|v| v.parse().ok())
                .unwrap_or_default(),
        })
        .collect()
}

/// Filas de `notifypermoverview` (caps D/fixture 0.4): cada parte con `t` es
/// una capa; `p` puede traer el bit de grant (se conserva tal cual,
/// [`PermOverviewRow::p`]); `permname` se resuelve con el map permid→nombre.
fn parse_perm_overview(parts: &[Part], names: &HashMap<u32, String>) -> Vec<PermOverviewRow> {
    parts
        .iter()
        .filter(|p| p.get("t").is_some())
        .map(|p| {
            let raw_p = p
                .get("p")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or_default();
            PermOverviewRow {
                t: p.get("t").and_then(|v| v.parse().ok()).unwrap_or_default(),
                id1: p
                    .get("id1")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_default(),
                id2: p
                    .get("id2")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_default(),
                p: raw_p,
                v: p.get("v").and_then(|v| v.parse().ok()).unwrap_or_default(),
                n: flag_on(p, "n"),
                s: flag_on(p, "s"),
                // El nombre se resuelve SIN el bit de grant.
                permname: names.get(&(raw_p & !0x8000)).cloned(),
            }
        })
        .collect()
}

/// Comando `*permlist` del destino, siempre con `-permsid` (D6, caps A/C/D).
fn permlist_command(target: &PermTarget) -> CommandBuilder {
    let cmd = match target {
        PermTarget::ServerGroup { sgid } => {
            CommandBuilder::new("servergrouppermlist").arg("sgid", sgid)
        }
        PermTarget::Client { cldbid } => {
            CommandBuilder::new("clientpermlist").arg("cldbid", cldbid)
        }
        PermTarget::Channel { cid } => CommandBuilder::new("channelpermlist").arg("cid", cid),
        PermTarget::ChannelGroup { cgid } => {
            CommandBuilder::new("channelgrouppermlist").arg("cgid", cgid)
        }
        PermTarget::ChannelClient { cid, cldbid } => CommandBuilder::new("channelclientpermlist")
            .arg("cid", cid)
            .arg("cldbid", cldbid),
    };
    cmd.flag("-permsid")
}

/// Forma del comando `*addperm` del destino: nombre, argumentos comunes (van
/// en la primera parte del lote) y qué flags de entrada soporta el comando.
///
/// Campos por comando según caps A/B/C (verificados):
/// * `servergroupaddperm`: `permsid permvalue permnegated permskip` (todos).
/// * `clientaddperm`: `permsid permvalue permskip` (sin negated).
/// * `channeladdperm`/`channelgroupaddperm`/`channelclientaddperm`:
///   `permsid permvalue` (ni negated ni skip — el protocolo no los lleva).
fn addperm_shape(target: &PermTarget) -> (&'static str, Vec<(&'static str, u32)>, bool, bool) {
    match target {
        PermTarget::ServerGroup { sgid } => (
            "servergroupaddperm",
            vec![("sgid", *sgid)],
            true, // negated
            true, // skip
        ),
        PermTarget::Client { cldbid } => ("clientaddperm", vec![("cldbid", *cldbid)], false, true),
        PermTarget::Channel { cid } => ("channeladdperm", vec![("cid", *cid)], false, false),
        PermTarget::ChannelGroup { cgid } => {
            ("channelgroupaddperm", vec![("cgid", *cgid)], false, false)
        }
        PermTarget::ChannelClient { cid, cldbid } => (
            "channelclientaddperm",
            vec![("cid", *cid), ("cldbid", *cldbid)],
            false,
            false,
        ),
    }
}

/// Forma del comando `*delperm` del destino (caps B/H: la primera parte
/// lleva el id del destino + el primer `permsid`).
fn delperm_shape(target: &PermTarget) -> (&'static str, Vec<(&'static str, u32)>) {
    match target {
        PermTarget::ServerGroup { sgid } => ("servergroupdelperm", vec![("sgid", *sgid)]),
        PermTarget::Client { cldbid } => ("clientdelperm", vec![("cldbid", *cldbid)]),
        PermTarget::Channel { cid } => ("channeldelperm", vec![("cid", *cid)]),
        PermTarget::ChannelGroup { cgid } => ("channelgroupdelperm", vec![("cgid", *cgid)]),
        PermTarget::ChannelClient { cid, cldbid } => (
            "channelclientdelperm",
            vec![("cid", *cid), ("cldbid", *cldbid)],
        ),
    }
}

/// Añade al builder las propiedades EDITABLES de canal que estén en `Some`.
/// `password_set` y `flag_default` son de SOLO LECTURA y jamás se envían
/// (G1: el flag por defecto no se puede poner/quitar; la contraseña se
/// escribe con `channel_password` pero nunca se lee).
fn with_channel_props(
    mut cmd: CommandBuilder,
    props: &ChannelProps,
    with_name: bool,
) -> CommandBuilder {
    if with_name && let Some(name) = &props.name {
        cmd = cmd.arg("channel_name", name);
    }
    if let Some(topic) = &props.topic {
        cmd = cmd.arg("channel_topic", topic);
    }
    if let Some(description) = &props.description {
        cmd = cmd.arg("channel_description", description);
    }
    if let Some(password) = &props.password {
        cmd = cmd.arg("channel_password", password);
    }
    if let Some(codec) = &props.codec {
        cmd = cmd.arg("channel_codec", codec);
    }
    if let Some(quality) = &props.codec_quality {
        cmd = cmd.arg("channel_codec_quality", quality);
    }
    if let Some(max) = &props.max_clients {
        cmd = cmd.arg("channel_maxclients", max);
    }
    if let Some(max) = &props.max_family_clients {
        cmd = cmd.arg("channel_maxfamilyclients", max);
    }
    if let Some(flag) = &props.flag_permanent {
        cmd = cmd.arg("channel_flag_permanent", if *flag { "1" } else { "0" });
    }
    if let Some(flag) = &props.flag_semi_permanent {
        cmd = cmd.arg("channel_flag_semi_permanent", if *flag { "1" } else { "0" });
    }
    if let Some(power) = &props.needed_talk_power {
        cmd = cmd.arg("channel_needed_talk_power", power);
    }
    cmd
}

/// Partes de las líneas de respuesta con el nombre dado (hallazgo 2): la
/// respuesta de un comando llega en SU(S) notify; líneas ajenas que se cuelan
/// durante la espera (notificaciones concurrentes de otros actores o del
/// propio server) no se mezclan en el parseo. `""` = respuestas de solo
/// campos (p. ej. `version`).
fn parts_of_line(lines: &[ExecLine], name: &str) -> Vec<Part> {
    lines
        .iter()
        .filter(|(line_name, _)| line_name == name)
        .flat_map(|(_, parts)| parts.iter().cloned())
        .collect()
}

/// Nombre de la línea de respuesta del `*permlist` de cada nivel (evidencia
/// fixtures/caps): `notifyservergrouppermlist`, …
fn permlist_notify(target: &PermTarget) -> &'static str {
    match target {
        PermTarget::ServerGroup { .. } => "notifyservergrouppermlist",
        PermTarget::Client { .. } => "notifyclientpermlist",
        PermTarget::Channel { .. } => "notifychannelpermlist",
        PermTarget::ChannelGroup { .. } => "notifychannelgrouppermlist",
        PermTarget::ChannelClient { .. } => "notifychannelclientpermlist",
    }
}

/// cid del `notifychannelcreated` de ESTE comando (hallazgo 2): SOLO líneas
/// con ese nombre — una `notifychanneledited` ajena con `cid`+`channel_name`
/// (la carrera hostil que el aplanado confundía) ya no puede suplantar la
/// línea de creación. Entre ellas, la PRIMERA cuyo `channel_name` coincida
/// con el pedido; si ninguna coincide, la primera de todas (la verificación
/// independiente del método la rechazará → `ApiError::Inconsistent`).
fn created_channel_id(lines: &[ExecLine], name: &str) -> Option<u32> {
    let mut first_any = None;
    for (line_name, parts) in lines {
        if line_name != "notifychannelcreated" {
            continue;
        }
        for part in parts {
            let Some(cid) = part.get("cid").and_then(|v| v.parse().ok()) else {
                continue;
            };
            if first_any.is_none() {
                first_any = Some(cid);
            }
            if part.get("channel_name") == Some(name) {
                return Some(cid);
            }
        }
    }
    first_any
}

/// Id de grupo creado/copiado (hallazgo 2): SOLO líneas con el nombre del
/// notify de LA operación (`notifyservergroupadded`,
/// `notifyservergroupcopied`, …): el quirk real del `notify*grouplist`
/// prependedado por el server (caps B) queda fuera por construcción. La
/// PRIMERA que traiga el id.
fn created_group_id(lines: &[ExecLine], notify_name: &str, id_key: &str) -> Option<u32> {
    lines
        .iter()
        .filter(|(line_name, _)| line_name == notify_name)
        .find_map(|(_, parts)| {
            parts
                .iter()
                .find_map(|p| p.get(id_key).and_then(|v| v.parse().ok()))
        })
}

/// Token del `notifytokenadd` de ESTE comando (hallazgo 2): SOLO líneas con
/// ese nombre — otro notify ajeno no puede colar un token distinto.
fn created_token(lines: &[ExecLine]) -> Option<&str> {
    lines
        .iter()
        .filter(|(line_name, _)| line_name == "notifytokenadd")
        .find_map(|(_, parts)| parts.iter().find_map(|p| p.get("token")))
}

/// Verificación independiente de una creación (hallazgo 2): el id creado
/// existe en una lectura FRESCA y con el nombre pedido. Si no, el
/// [`ApiError::Inconsistent`] NOMBRA el desajuste (nunca un id dudoso ni un
/// Ok falso).
fn verify_created_fresh(
    command: &str,
    id: u32,
    requested: &str,
    found: Option<&str>,
) -> Result<u32, ApiError> {
    match found {
        Some(name) if name == requested => Ok(id),
        Some(name) => Err(ApiError::Inconsistent(format!(
            "{command}: el id {id} existe con el nombre {name:?} (se pidió {requested:?})"
        ))),
        None => Err(ApiError::Inconsistent(format!(
            "{command}: el id {id} no aparece en la lectura fresca de verificación"
        ))),
    }
}

/// Construye el mapa permid→permsid desde una lista viva (hallazgo 5):
/// ids duplicados con nombres normalizados DISTINTOS = lista que no es de
/// fiar → [`ApiError::Inconsistent`] (no se enmascara con un last-wins
/// silencioso); entradas repetidas idénticas se deduplican. Ids 0 (permid
/// ausente o no numérico en el wire) no entran al mapa: 0 no es un permid
/// real y un lookup de 0 debe fallar.
fn perm_id_map_of(list: &[LivePermission]) -> Result<HashMap<u32, String>, ApiError> {
    let mut map = HashMap::with_capacity(list.len());
    for perm in list {
        if perm.id == 0 {
            continue;
        }
        let name = norm_perm(&perm.name);
        if let Some(existing) = map.insert(perm.id, name.clone())
            && existing != name
        {
            return Err(ApiError::Inconsistent(format!(
                "permissionlist: el permid {} aparece como {existing:?} y como {name:?}",
                perm.id
            )));
        }
    }
    Ok(map)
}

#[async_trait::async_trait]
impl ServerApi for LiveServerApi {
    // ---------------- Lecturas ----------------

    /// Vista del Book del fork (caps A: `channellist` NO existe en el
    /// protocolo de cliente → 256). Eventualmente consistente: el actor
    /// refresca la copia tras el burst, tras cada `exec` y con las
    /// notificaciones que mutan el Book (suscripciones totales al conectar).
    async fn channels(&self) -> Result<Vec<Channel>, ApiError> {
        let snapshot = self.conn.book_snapshot();
        let mut channels: Vec<Channel> = snapshot
            .channels
            .iter()
            .map(|c| Channel {
                cid: c.cid,
                parent: c.parent,
                order: c.order,
                name: c.name.clone(),
                props: ChannelProps {
                    name: Some(c.name.clone()),
                    topic: c.topic.clone(),
                    // No viaja en el burst (llega por notifychanneledited).
                    description: None,
                    password: None,
                    password_set: Some(c.password_set),
                    codec: c.codec.map(|n| n.to_string()),
                    codec_quality: c.codec_quality.map(i64::from),
                    max_clients: c.max_clients,
                    max_family_clients: c.max_family_clients,
                    flag_permanent: Some(c.flag_permanent),
                    flag_semi_permanent: Some(c.flag_semi_permanent),
                    flag_default: Some(c.flag_default),
                    needed_talk_power: c.needed_talk_power,
                },
            })
            .collect();
        channels.sort_by_key(|c| c.cid);
        Ok(channels)
    }

    /// `channelgrouplist` (caps A: OK). Lectura FRESCA por comando explícito.
    async fn channel_groups(&self) -> Result<Vec<Group>, ApiError> {
        let lines = self
            .exec_lines(&CommandBuilder::new("channelgrouplist"))
            .await?;
        Ok(parse_groups(
            &parts_of_line(&lines, "notifychannelgrouplist"),
            GroupKind::Channel,
            "cgid",
        ))
    }

    /// `servergrouplist` (caps B: OK). Lectura FRESCA por comando explícito.
    async fn server_groups(&self) -> Result<Vec<Group>, ApiError> {
        let lines = self
            .exec_lines(&CommandBuilder::new("servergrouplist"))
            .await?;
        Ok(parse_groups(
            &parts_of_line(&lines, "notifyservergrouplist"),
            GroupKind::Server,
            "sgid",
        ))
    }

    /// Clientes CONECTADOS desde el Book (mismas reglas de staleness que
    /// [`ServerApi::channels`]; la suscripción total mantiene la vista al
    /// día). Los clientes sin `cldbid` informado se omiten (defensivo: el
    /// enterview siempre lo trae).
    async fn clients(&self) -> Result<Vec<ClientRef>, ApiError> {
        let snapshot = self.conn.book_snapshot();
        let mut clients: Vec<ClientRef> = snapshot
            .clients
            .iter()
            .filter_map(|c| {
                let cldbid = c.cldbid?;
                Some(ClientRef {
                    cldbid,
                    clid: Some(c.clid),
                    nickname: c.nickname.clone(),
                    uid: c.uid.clone(),
                    server_groups: c.server_groups.clone(),
                    channel_group: c.channel_group,
                    channel: c.channel,
                })
            })
            .collect();
        clients.sort_by_key(|c| c.clid);
        Ok(clients)
    }

    /// `clientdbfind pattern=<q> [-uid]` (caps F: OK). Sin resultados →
    /// [`ApiError::Server`] con `TsError::Empty` (1281), igual que el fake.
    async fn client_db_find(&self, query: &str, by_uid: bool) -> Result<Vec<ClientRef>, ApiError> {
        let mut cmd = CommandBuilder::new("clientdbfind").arg("pattern", query);
        if by_uid {
            cmd = cmd.flag("-uid");
        }
        let lines = self.exec_lines(&cmd).await?;
        Ok(parse_db_clients(&parts_of_line(
            &lines,
            "notifyclientdbfind",
        )))
    }

    /// `clientdbinfo cldbid=` (caps F: OK). 1281/empty → `Ok(None)`.
    /// QUIRK real: la respuesta lleva el id como `client_database_id=` (NO
    /// `cldbid=`); [`parse_db_clients`] acepta ambas grafías.
    async fn client_db_info(&self, cldbid: u32) -> Result<Option<ClientRef>, ApiError> {
        let cmd = CommandBuilder::new("clientdbinfo").arg("cldbid", cldbid);
        match self.exec_lines(&cmd).await {
            Ok(lines) => Ok(
                parse_db_clients(&parts_of_line(&lines, "notifyclientdbinfo"))
                    .into_iter()
                    .next(),
            ),
            Err(ApiError::Server(TsError::Empty { .. })) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `servergroupsbyclientid cldbid=` (caps 853: OK). Mapeo de
    /// `query_server_groups` de la CLI: filas `notifyservergroupsbyclientid`
    /// con `sgid` (se descartan partes cuyo `cldbid` no coincida); sin
    /// grupos explícitos el server responde 1281 → `Ok(vec![])` (guest).
    /// VEO ZOMBIS: tras un `clientdbdelete` el comando SIGUE listando las
    /// membresías (F0 0.7 del spike `phase1-grant`) — exactamente lo que la
    /// red de seguridad del cleanup necesita.
    async fn server_groups_by_client(&self, cldbid: u32) -> Result<Vec<u32>, ApiError> {
        let cmd = CommandBuilder::new("servergroupsbyclientid").arg("cldbid", cldbid);
        let lines = match self.exec_lines(&cmd).await {
            Ok(lines) => lines,
            Err(ApiError::Server(TsError::Empty { .. })) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for part in parts_of_line(&lines, "notifyservergroupsbyclientid") {
            let Some(sgid) = part.get("sgid").and_then(|v| v.parse::<u32>().ok()) else {
                continue;
            };
            if let Some(value) = part.get("cldbid")
                && value != cldbid.to_string()
            {
                continue;
            }
            if !out.contains(&sgid) {
                out.push(sgid);
            }
        }
        out.sort_unstable();
        Ok(out)
    }

    /// `*permlist` del destino con `-permsid` (caps A/C: OK). Sin permisos
    /// asignados el server responde 1281 → `Ok(vec![])` (semántica pedida
    /// por la orquestación: "sin asignaciones" no es error).
    async fn permissions(&self, target: &PermTarget) -> Result<Vec<PermEntry>, ApiError> {
        let cmd = permlist_command(target);
        let lines = match self.exec_lines(&cmd).await {
            Ok(lines) => lines,
            Err(ApiError::Server(TsError::Empty { .. })) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(parse_perm_entries(&parts_of_line(
            &lines,
            permlist_notify(target),
        )))
    }

    /// `permissionlist` (caps D: OK; 359 entradas en TeaSpeak 1.5.6).
    /// Las partes `group_id_end=N` (límites de categoría) se omiten; los
    /// nombres se normalizan (sin U+0332).
    async fn permission_list(&self) -> Result<Vec<LivePermission>, ApiError> {
        let lines = self
            .exec_lines(&CommandBuilder::new("permissionlist"))
            .await?;
        let parts = parts_of_line(&lines, "notifypermissionlist");
        let mut out = Vec::new();
        for p in &parts {
            let Some(name) = p.get("permname") else {
                continue;
            };
            out.push(LivePermission {
                name: norm_perm(name),
                id: p
                    .get("permid")
                    .and_then(|raw| parse_permid(raw).ok())
                    .map(|(id, _)| id)
                    .unwrap_or_default(),
                desc: p.get("permdesc").map(str::to_owned),
            });
        }
        Ok(out)
    }

    /// `permoverview cid= cldbid= permsid=` (caps D: TeaSpeak 1.5.6 acepta
    /// `permsid` directamente). Si el server rechazara el parámetro con
    /// 1538 (TS3 clásico pide `permid`), se resuelve nombre→id con un
    /// `permissionlist` fresco y se reintenta con `permid=`.
    ///
    /// `permname` de cada fila se resuelve desde esa misma lista (el comando
    /// NO trae nombres). Hallazgo 5: si un id buscado NO está en la caché,
    /// se re-consulta `permissionlist` UNA vez y se re-resuelve (la caché
    /// puede ser de antes de una actualización del server); si sigue sin
    /// estar, se conserva el fallback actual (`permname: None`).
    ///
    /// QUIRK real (fixture `permoverview.txt`): TeaSpeak 1.5.6 IGNORA el
    /// filtro `permsid` y devuelve TODAS las asignaciones que afectan al
    /// cliente en ese canal (una fila por capa×permiso, incluidas las
    /// mitades "grant" con el bit 0x8000). Aquí se reduce a las filas del
    /// permiso pedido (contrato del trait: "vista por capas de un permiso").
    async fn perm_overview(
        &self,
        cldbid: u32,
        cid: u32,
        perm_name: &str,
    ) -> Result<Vec<PermOverviewRow>, ApiError> {
        let name = norm_perm(perm_name);
        let cmd = CommandBuilder::new("permoverview")
            .arg("cid", cid)
            .arg("cldbid", cldbid)
            .arg("permsid", name.clone());
        let parts = match self.exec_lines(&cmd).await {
            Ok(lines) => parts_of_line(&lines, "notifypermoverview"),
            Err(ApiError::Server(TsError::Command { id: 1538, .. })) => {
                // Fallback permid (el nombre debe existir en la lista viva).
                // Hallazgo 5: un MISS del nombre re-consulta UNA vez antes
                // de fallar (la caché puede traer ids de más).
                let map = self.perm_id_map().await?;
                let mut permid = map
                    .iter()
                    .find(|(_, n)| n.as_str() == name)
                    .map(|(id, _)| *id);
                if permid.is_none() {
                    let refreshed = self.perm_id_map_refreshed().await?;
                    permid = refreshed
                        .iter()
                        .find(|(_, n)| n.as_str() == name)
                        .map(|(id, _)| *id);
                }
                let Some(permid) = permid else {
                    return Err(ApiError::InvalidInput(format!(
                        "permiso desconocido: {name}"
                    )));
                };
                let cmd = CommandBuilder::new("permoverview")
                    .arg("cid", cid)
                    .arg("cldbid", cldbid)
                    .arg("permid", permid);
                let lines = self.exec_lines(&cmd).await?;
                parts_of_line(&lines, "notifypermoverview")
            }
            Err(e) => return Err(e),
        };
        let names = self.perm_id_map().await?;
        let mut rows = parse_perm_overview(&parts, &names);
        // Hallazgo 5: id con p legítimo (≠ 0) sin nombre → la caché puede
        // estar vieja: UN re-fetch y re-resolución; si sigue sin estar, el
        // fallback es el actual (permname None).
        if rows.iter().any(|r| r.permname.is_none() && r.p != 0) {
            let refreshed = self.perm_id_map_refreshed().await?;
            rows = parse_perm_overview(&parts, &refreshed);
        }
        Ok(rows
            .into_iter()
            .filter(|row| row.permname.as_deref() == Some(name.as_str()))
            .collect())
    }

    /// `tokenlist` (alias `privilegekeylist`; caps E: OK). Sin tokens →
    /// `TsError::Empty` (1281) propagado, igual que el fake.
    ///
    /// Quirk real: TeaSpeak 1.5.6 reporta `token_id1=0` en el listado aunque
    /// la key apunte a un grupo (caps E) — el destino de la key NO es
    /// legible; `TokenEntry::group_id` queda a 0.
    async fn tokens(&self) -> Result<Vec<TokenEntry>, ApiError> {
        let lines = self.exec_lines(&CommandBuilder::new("tokenlist")).await?;
        let parts = parts_of_line(&lines, "notifytokenlist");
        let mut out = Vec::new();
        for p in &parts {
            let Some(token) = p.get("token") else {
                continue;
            };
            // token_type: 0 grupo de servidor · 1 grupo de canal.
            let kind = if p.get("token_type").and_then(|v| v.parse::<u32>().ok()) == Some(1) {
                GroupKind::Channel
            } else {
                GroupKind::Server
            };
            out.push(TokenEntry {
                token: token.to_owned(),
                kind,
                group_id: p.get("token_id1").and_then(|v| v.parse().ok()).unwrap_or(0),
                channel_id: p
                    .get("token_id2")
                    .and_then(|v| v.parse::<u32>().ok())
                    .filter(|v| *v != 0),
                description: p.get("token_description").unwrap_or_default().to_owned(),
                created: p.get("token_created").and_then(|v| v.parse().ok()),
            });
        }
        Ok(out)
    }

    /// Composición (caps J: `serverinfo` NO existe → 256): comando `version`
    /// (autoritativo para versión/plataforma) + propiedades del initserver
    /// que guarda el Book (`virtualserver_*`), incluidos los contadores
    /// online calculados del tamaño de la vista.
    async fn server_info(&self) -> Result<ServerInfo, ApiError> {
        // `version` responde en una línea SIN nombre (solo campos): se filtra
        // por nombre vacío para no mezclar otras líneas de la espera.
        let lines = self.exec_lines(&CommandBuilder::new("version")).await?;
        let version_parts = parts_of_line(&lines, "");
        let version = version_parts
            .iter()
            .find_map(|p| p.get("version"))
            .unwrap_or_default()
            .to_owned();
        let platform = version_parts
            .iter()
            .find_map(|p| p.get("platform"))
            .unwrap_or_default()
            .to_owned();

        let book = self.conn.book_snapshot();
        let server = &book.server;
        let mut properties = BTreeMap::new();
        properties.insert("virtualserver_name".to_owned(), server.name.clone());
        properties.insert(
            "virtualserver_welcomemessage".to_owned(),
            server.welcome_message.clone(),
        );
        if let Some(max) = server.max_clients {
            properties.insert("virtualserver_maxclients".to_owned(), max.to_string());
        }
        if !server.hostmessage.is_empty() {
            properties.insert(
                "virtualserver_hostmessage".to_owned(),
                server.hostmessage.clone(),
            );
        }
        if let Some(sgid) = server.default_server_group {
            properties.insert(
                "virtualserver_default_servergroup".to_owned(),
                sgid.to_string(),
            );
        }
        if let Some(cgid) = server.default_channel_group {
            properties.insert(
                "virtualserver_default_channelgroup".to_owned(),
                cgid.to_string(),
            );
        }
        if let Some(created) = server.created_unix {
            properties.insert("virtualserver_created".to_owned(), created.to_string());
        }
        properties.insert(
            "virtualserver_clientsonline".to_owned(),
            server.clients_online.to_string(),
        );
        properties.insert(
            "virtualserver_channelsonline".to_owned(),
            server.channels_online.to_string(),
        );

        Ok(ServerInfo {
            version,
            platform,
            name: server.name.clone(),
            welcome: server.welcome_message.clone(),
            properties,
        })
    }

    // ---------------- Escrituras ----------------

    /// `channelcreate [cpid=] channel_name= [props]` (caps A: OK). El cid
    /// llega en el `notifychannelcreated` de ESTE comando — extraído CON
    /// identidad de línea (hallazgo 2: solo cuentan las líneas
    /// `notifychannelcreated`; una `notifychanneledited` ajena con
    /// cid+channel_name ya no puede suplantar la creación) — y se VERIFICA
    /// con una lectura fresca del Book: el cid existe y con el nombre
    /// pedido, si no → [`ApiError::Inconsistent`].
    /// `props.name` se ignora (manda el parámetro `name`, como en el fake);
    /// sin flags de tipo el server crea un canal temporal.
    async fn create_channel(
        &self,
        name: &str,
        parent: Option<u32>,
        props: &ChannelProps,
    ) -> Result<u32, ApiError> {
        if name.trim().is_empty() {
            return Err(ApiError::InvalidInput("channel name is empty".into()));
        }
        let cmd = CommandBuilder::new("channelcreate")
            .arg("cpid", parent.unwrap_or(0))
            .arg("channel_name", name);
        let cmd = with_channel_props(cmd, props, false);
        let lines = self.exec_lines(&cmd).await?;
        let cid = created_channel_id(&lines, name).ok_or_else(|| {
            ApiError::Inconsistent(format!(
                "channelcreate sin notifychannelcreated con cid (pedido {name:?})"
            ))
        })?;
        // Verificación independiente (hallazgo 2): lectura FRESCA del Book
        // (el actor refresca la copia ANTES de resolver el exec): el cid
        // existe y su nombre es el pedido.
        let fresh = self.conn.book_snapshot();
        let found = fresh
            .channels
            .iter()
            .find(|c| c.cid == cid)
            .map(|c| c.name.as_str());
        verify_created_fresh("channelcreate", cid, name, found)
    }

    /// `channeledit cid= <props Some>` (caps A: OK). Con todo-None se envía
    /// `channeledit cid=N` a secas y el server real responde 1283
    /// ("sql no modifications") — MISMA semántica que el fake (2.1).
    async fn edit_channel(&self, cid: u32, props: &ChannelProps) -> Result<(), ApiError> {
        let cmd = CommandBuilder::new("channeledit").arg("cid", cid);
        let cmd = with_channel_props(cmd, props, true);
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `channelmove cid= cpid= [order=]` (caps A: OK). `parent == None` ⇒
    /// raíz (`cpid=0`); `order` es el cid del canal precedente.
    async fn move_channel(
        &self,
        cid: u32,
        parent: Option<u32>,
        order: Option<u64>,
    ) -> Result<(), ApiError> {
        let mut cmd = CommandBuilder::new("channelmove")
            .arg("cid", cid)
            .arg("cpid", parent.unwrap_or(0));
        if let Some(order) = order {
            cmd = cmd.arg("order", order);
        }
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `channeldelete cid= force=<0|1>` (caps A: OK).
    async fn delete_channel(&self, cid: u32, force: bool) -> Result<(), ApiError> {
        let cmd = CommandBuilder::new("channeldelete")
            .arg("cid", cid)
            .arg("force", if force { "1" } else { "0" });
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `servergroupadd name= type=` / `channelgroupadd …` (caps B/A: OK). El
    /// id llega por `notifyservergroupadded`/`notifychannelgroupadded` —
    /// extraído CON identidad de línea (hallazgo 2: el quirk del
    /// `notify*grouplist` prependedado queda fuera por construcción) — y se
    /// VERIFICA con un listado fresco: el id existe y con el nombre pedido.
    /// El quirk `b_group_is_permanent` automático en type=1 es comportamiento
    /// del SERVER (nada que hacer aquí).
    async fn create_group(
        &self,
        kind: GroupKind,
        name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError> {
        if name.trim().is_empty() {
            return Err(ApiError::InvalidInput("group name is empty".into()));
        }
        let type_ = type_.unwrap_or(1); // 1 = normal (default del trait)
        let (command, id_key, notify_name) = match kind {
            GroupKind::Server => ("servergroupadd", "sgid", "notifyservergroupadded"),
            GroupKind::Channel => ("channelgroupadd", "cgid", "notifychannelgroupadded"),
        };
        let cmd = CommandBuilder::new(command)
            .arg("name", name)
            .arg("type", type_);
        let lines = self.exec_lines(&cmd).await?;
        let id = created_group_id(&lines, notify_name, id_key)
            .ok_or_else(|| ApiError::Inconsistent(format!("{command} sin {notify_name}")))?;
        // Verificación independiente (hallazgo 2): listado FRESCO por
        // comando explícito con el id y el nombre pedidos.
        let groups = match kind {
            GroupKind::Server => self.server_groups().await?,
            GroupKind::Channel => self.channel_groups().await?,
        };
        let found = groups.iter().find(|g| g.id == id).map(|g| g.name.as_str());
        verify_created_fresh(command, id, name, found)
    }

    /// `servergrouprename sgid= name=` / `channelgrouprename …` (caps B/A).
    async fn rename_group(&self, kind: GroupKind, id: u32, name: &str) -> Result<(), ApiError> {
        if name.trim().is_empty() {
            return Err(ApiError::InvalidInput("group name is empty".into()));
        }
        let cmd = match kind {
            GroupKind::Server => CommandBuilder::new("servergrouprename")
                .arg("sgid", id)
                .arg("name", name),
            GroupKind::Channel => CommandBuilder::new("channelgrouprename")
                .arg("cgid", id)
                .arg("name", name),
        };
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `servergroupcopy ssgid= tsgid=0 name= type=` / `channelgroupcopy …`
    /// (caps B: OK). El comando EXIGE `type`: `None` ⇒ heredar el del origen
    /// (se lee del listado fresco); si el origen no es visible se manda
    /// `type=1` y el server rechaza él con 2560 si el grupo no existe. El id
    /// de la copia llega por `notifyservergroupcopied` (identidad de línea,
    /// hallazgo 2; el nombre del notify de channelgroupcopy es el simétrico
    /// `notifychannelgroupcopied` — asunción por simetría con la evidencia
    /// de caps B, sin cobertura live) y se VERIFICA con un listado fresco.
    async fn copy_group(
        &self,
        kind: GroupKind,
        src: u32,
        new_name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError> {
        if new_name.trim().is_empty() {
            return Err(ApiError::InvalidInput("group name is empty".into()));
        }
        let type_ = match type_ {
            Some(t) => t,
            None => {
                let groups = match kind {
                    GroupKind::Server => self.server_groups().await?,
                    GroupKind::Channel => self.channel_groups().await?,
                };
                groups
                    .iter()
                    .find(|g| g.id == src)
                    .and_then(|g| g.type_)
                    .unwrap_or(1)
            }
        };
        let (command, id_key, src_key, notify_name) = match kind {
            GroupKind::Server => (
                "servergroupcopy",
                "sgid",
                "ssgid",
                "notifyservergroupcopied",
            ),
            GroupKind::Channel => (
                "channelgroupcopy",
                "cgid",
                "csgid",
                "notifychannelgroupcopied",
            ),
        };
        let cmd = CommandBuilder::new(command)
            .arg(src_key, src)
            .arg(format!("t{id_key}"), 0)
            .arg("name", new_name)
            .arg("type", type_);
        let lines = self.exec_lines(&cmd).await?;
        let id = created_group_id(&lines, notify_name, id_key)
            .ok_or_else(|| ApiError::Inconsistent(format!("{command} sin {notify_name}")))?;
        // Verificación independiente (hallazgo 2): listado FRESCO con el id
        // y el nombre pedidos.
        let groups = match kind {
            GroupKind::Server => self.server_groups().await?,
            GroupKind::Channel => self.channel_groups().await?,
        };
        let found = groups.iter().find(|g| g.id == id).map(|g| g.name.as_str());
        verify_created_fresh(command, id, new_name, found)
    }

    /// `servergroupdel sgid= force=` / `channelgroupdel …` (caps B/Cleanup).
    async fn delete_group(&self, kind: GroupKind, id: u32, force: bool) -> Result<(), ApiError> {
        let cmd = match kind {
            GroupKind::Server => CommandBuilder::new("servergroupdel")
                .arg("sgid", id)
                .arg("force", if force { "1" } else { "0" }),
            GroupKind::Channel => CommandBuilder::new("channelgroupdel")
                .arg("cgid", id)
                .arg("force", if force { "1" } else { "0" }),
        };
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `servergroupaddclient`/`servergroupdelclient sgid= cldbid=` (caps B).
    async fn set_server_group_member(
        &self,
        sgid: u32,
        cldbid: u32,
        member: bool,
    ) -> Result<(), ApiError> {
        let cmd = if member {
            CommandBuilder::new("servergroupaddclient")
                .arg("sgid", sgid)
                .arg("cldbid", cldbid)
        } else {
            CommandBuilder::new("servergroupdelclient")
                .arg("sgid", sgid)
                .arg("cldbid", cldbid)
        };
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `setclientchannelgroup cgid= cid= cldbid=` (caps A: OK).
    async fn set_channel_group_of_client(
        &self,
        cgid: u32,
        cid: u32,
        cldbid: u32,
    ) -> Result<(), ApiError> {
        let cmd = CommandBuilder::new("setclientchannelgroup")
            .arg("cgid", cgid)
            .arg("cid", cid)
            .arg("cldbid", cldbid);
        self.exec(&cmd).await?;
        Ok(())
    }

    /// UN comando `*addperm` con partes `|` (caps B: lote de 10 verificado).
    /// La primera parte lleva el id del destino junto a la primera entrada.
    ///
    /// Los comandos del protocolo NO aceptan `permnegated`/`permskip` en
    /// todos los niveles (ver [`addperm_shape`]): pedir `negated`/`skip` en
    /// un nivel que no los soporta es [`ApiError::InvalidInput`] ANTES de
    /// tocar el server (no se escribe un valor distinto del pedido).
    async fn set_permissions(
        &self,
        target: &PermTarget,
        perms: &[PermEntry],
    ) -> Result<(), ApiError> {
        if perms.is_empty() {
            return Ok(()); // lote vacío: no-op (contrato del trait)
        }
        let (command, common, supports_negated, supports_skip) = addperm_shape(target);
        for entry in perms {
            if entry.negated && !supports_negated {
                return Err(ApiError::InvalidInput(format!(
                    "permnegated no es soportado por {command} (nivel {target:?})"
                )));
            }
            if entry.skip && !supports_skip {
                return Err(ApiError::InvalidInput(format!(
                    "permskip no es soportado por {command} (nivel {target:?})"
                )));
            }
        }
        let mut cmd = CommandBuilder::new(command);
        for (key, value) in common {
            cmd = cmd.arg(key, value);
        }
        let entries = perms.iter().map(|e| {
            let mut entry = CommandBuilder::new("").arg("permsid", norm_perm(&e.name));
            entry = entry.arg("permvalue", e.value.raw());
            if supports_negated {
                entry = entry.arg("permnegated", if e.negated { "1" } else { "0" });
            }
            if supports_skip {
                entry = entry.arg("permskip", if e.skip { "1" } else { "0" });
            }
            entry
        });
        let cmd = cmd.batch(entries);
        self.exec(&cmd).await?;
        Ok(())
    }

    /// UN comando `*delperm` con partes `|` (caps B/H: lote de 5 verificado);
    /// la primera parte lleva el id del destino + el primer `permsid`.
    async fn remove_permissions(
        &self,
        target: &PermTarget,
        names: &[String],
    ) -> Result<(), ApiError> {
        if names.is_empty() {
            return Ok(());
        }
        let (command, common) = delperm_shape(target);
        let mut cmd = CommandBuilder::new(command);
        for (key, value) in common {
            cmd = cmd.arg(key, value);
        }
        let entries = names
            .iter()
            .map(|n| CommandBuilder::new("").arg("permsid", norm_perm(n)));
        let cmd = cmd.batch(entries);
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `privilegekeyadd tokentype=0 tokenid1=<sgid> tokenid2=0
    /// tokendescription=` — la sintaxis TS3, la ÚNICA que funciona (caps E:
    /// la variante TeaSpeak `tokenadd action_type=…` falla con 1538). El
    /// valor de la key llega en `notifytokenadd token=…` (identidad de
    /// línea, hallazgo 2) y se VERIFICA con un tokenlist FRESCO: la key
    /// aparece con la descripción pedida y tipo grupo de servidor antes de
    /// devolverse. El GRUPO no es verificable (quirk real del fixture:
    /// tokenlist reporta token_id1=0 aunque la key apunte al grupo, caps E).
    /// Los tokens de grupo de canal exigen `tokenid2=cid` que la firma no
    /// lleva → [`ApiError::InvalidInput`] (contrato del trait). El VALOR de
    /// la key jamás se imprime.
    async fn token_create(
        &self,
        kind: GroupKind,
        group_id: u32,
        description: &str,
    ) -> Result<String, ApiError> {
        if kind != GroupKind::Server {
            return Err(ApiError::InvalidInput(
                "channel-group tokens need a target channel; not supported by token_create".into(),
            ));
        }
        let cmd = CommandBuilder::new("privilegekeyadd")
            .arg("tokentype", 0)
            .arg("tokenid1", group_id)
            .arg("tokenid2", 0)
            .arg("tokendescription", description);
        let lines = self.exec_lines(&cmd).await?;
        let token = created_token(&lines).map(str::to_owned).ok_or_else(|| {
            ApiError::Inconsistent("privilegekeyadd sin notifytokenadd (token ausente)".into())
        })?;
        // Verificación independiente (hallazgo 2): tokenlist FRESCO; la key
        // está, con la descripción y el tipo pedidos (el valor NUNCA se
        // loguea ni viaja en los mensajes de error).
        let listed = match self.tokens().await {
            Ok(list) => list,
            // Lista vacía (1281): la verificación falla igual.
            Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
            Err(e) => return Err(e),
        };
        match listed.iter().find(|t| t.token == token) {
            Some(t) if t.kind == GroupKind::Server && t.description == description => Ok(token),
            Some(_) => Err(ApiError::Inconsistent(
                "privilegekeyadd: la key listada no coincide con lo pedido (descripción/tipo)"
                    .into(),
            )),
            None => Err(ApiError::Inconsistent(
                "privilegekeyadd: la key no aparece en el tokenlist de verificación".into(),
            )),
        }
    }

    /// `privilegekeydelete token=` (alias `tokendelete`; caps E: ambos OK).
    /// Token inexistente → 1281 (Empty) tal cual del server.
    async fn token_delete(&self, token: &str) -> Result<(), ApiError> {
        let cmd = CommandBuilder::new("privilegekeydelete").arg("token", token);
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `clientdbdelete cldbid=` (caps Cleanup: OK). Si el cliente estaba
    /// conectado, el server lo expulsa.
    async fn client_db_delete(&self, cldbid: u32) -> Result<(), ApiError> {
        let cmd = CommandBuilder::new("clientdbdelete").arg("cldbid", cldbid);
        self.exec(&cmd).await?;
        Ok(())
    }

    /// `serveredit k=v…` (caps G: OK). Las claves viajan tal cual: la
    /// validación del subconjunto permitido es de 2.5 y el server rechaza
    /// desconocidas con 1538 + `extra_msg=<clave>`. Mapa vacío → `serveredit`
    /// a secas y el server responde 1283 (sql no modifications).
    async fn server_edit(&self, props: &BTreeMap<String, String>) -> Result<(), ApiError> {
        let mut cmd = CommandBuilder::new("serveredit");
        for (key, value) in props {
            cmd = cmd.arg(key, value);
        }
        self.exec(&cmd).await?;
        Ok(())
    }
}

// ============================================================================
// SnapshotSource (tarea 3.1): lecturas extra que el snapshot necesita y que
// `ServerApi` no cubre — membresías PERSISTENTES de la base de clientes.
// Comandos verificados EN VIVO contra TeaSpeak 1.5.6 en
// `tests/snapshot_live.rs` (0.4 nunca los ejercitó).
// ============================================================================

#[async_trait::async_trait]
impl SnapshotSource for LiveServerApi {
    /// `servergroupclientlist sgid=<id>` + MERGE del Book (hallazgo live
    /// 5.2): el listado trae las membresías PERSISTIDAS — a diferencia de
    /// [`crate::fake::FakeServer`] (que sólo ve conectados), aquí aparece
    /// TODO miembro así sea desconectado (verificado en
    /// `tests/snapshot_live.rs`) — PERO puede NO traer las escritas por
    /// `privilegekeyuse` (la ruta de ENROLAMIENTO: la membresía del editor
    /// nace así y así se observó en vivo — el listing vacío para su sgid
    /// mientras el Book lo mostraba con el grupo). Esas SÍ las ve el Book
    /// cuando el cliente está CONECTADO (enterview/las notificaciones las
    /// reportan): [`merge_book_members`] las fusiona, de modo que el
    /// snapshot no pierde la membresía del editor (G3: un plan de restore
    /// la re-añadiría).
    ///
    /// Grupo sin miembros → 1281 → el listing queda vacío (MISMA semántica
    /// que el fake: `Ok(vec![])` si tampoco hay key-granted conectados).
    /// Se parsea SOLO la línea `notifyservergroupclientlist` (hallazgo 2):
    /// una notificación concurrente con `cldbid` (p. ej.
    /// `notifyservergroupsbyclientid` del propio server al cambiar las
    /// membresías del cliente) ya no genera miembros fantasma.
    ///
    /// LIMITACIÓN (server): un miembro key-granted DESCONECTADO sigue
    /// invisible — no está en el listing ni en el Book. Existe
    /// `servergroupsbyclientid` por cldbid, pero enumerar TODOS los cldbids
    /// de la base es impracticable; los conectados quedan cubiertos.
    async fn group_members(&self, sgid: u32) -> Result<Vec<ClientRef>, ApiError> {
        let cmd = CommandBuilder::new("servergroupclientlist").arg("sgid", sgid);
        let members = match self.exec_lines(&cmd).await {
            Ok(lines) => parse_db_clients(&parts_of_line(&lines, "notifyservergroupclientlist")),
            // 1281: sin membresías PERSISTENTES (servergroupaddclient): el
            // merge del Book puede traer aún key-granted conectados.
            Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(merge_book_members(
            members,
            &self.conn.book_snapshot(),
            sgid,
        ))
    }

    /// `channelgroupclientlist` global (sin filtros): filas `cid/cgid/cldbid`
    /// de la base. Sin asignaciones → 1281 → `Ok(vec![])`: misma semántica
    /// que el fake ([`crate::snapshot::capture`] ordena el resultado).
    ///
    /// HALLAZGO LIVE (TeaSpeak 1.5.6, `tests/snapshot_live.rs`): el comando
    /// EXISTE (no hay 256) pero responde 1281 SIEMPRE — incluso con
    /// asignaciones persistidas y verificables en la capa `t=3` de
    /// `permoverview` (sobreviven reconexiones). Su ruta de datos no comparte
    /// la tabla donde `setclientchannelgroup` escribe. En ese caso se degrada
    /// al fallback del Book (asignaciones de los CONECTADOS — misma limitación
    /// y misma semántica que [`crate::fake::FakeServer`]); un server que
    /// liste de verdad obtiene la cobertura OFFLINE completa por el comando.
    async fn channel_group_assignments(&self) -> Result<Vec<ChannelGroupAssignment>, ApiError> {
        let cmd = CommandBuilder::new("channelgroupclientlist");
        match self.exec_lines(&cmd).await {
            Ok(lines) => Ok(parse_channel_group_assignments(&parts_of_line(
                &lines,
                "notifychannelgroupclientlist",
            ))),
            Err(ApiError::Server(TsError::Empty { .. })) => {
                Ok(assignments_from_book(&self.conn.book_snapshot()))
            }
            Err(e) => Err(e),
        }
    }
}

/// Miembros del Book fusionados al listado de `servergroupclientlist` —
/// HALLAZGO LIVE 5.2 (TeaSpeak 1.5.6): el listado puede NO traer las
/// membresías otorgadas por `privilegekeyuse` (la ruta de ENROLAMIENTO del
/// editor — así se observó en vivo con el sgid "Server Admin" del fixture)
/// aunque el cliente CONECTADO las luzca (el enterview/las notificaciones
/// las reportan y el Book las tiene). Sin el merge, el snapshot PIERDE esa
/// membresía (G3: el plan de restore no la re-añadiría).
///
/// Semántica: se añaden los conectados del Book cuyo `server_groups`
/// contenga el sgid y cuyo cldbid NO esté ya en el listado — dedup por
/// cldbid (el dato del LISTADO manda cuando existe; los añadidos rellenan
/// nickname/uid del Book y llevan la forma de una fila del listado: sin
/// clid ni membresías, el contrato del trait es cldbid/uid/nickname). Un
/// mismo cldbid con varias conexiones (clones) se añade UNA vez. Orden
/// final por cldbid (contrato existente).
///
/// El grupo de servidor POR DEFECTO se EXCLUYE del merge (mismo criterio
/// live que [`assignments_from_book`] con el de canal): el Book lo reporta
/// para todo cliente SIN grupos explícitos y NO es una membresía
/// explícita — el listing del grupo default va vacío y fusionar ahí sería
/// ruido (miembros fantasma que un plan de restore intentaría re-añadir).
///
/// LIMITACIÓN documentada: los miembros key-granted DESCONECTADOS siguen
/// invisibles al [`SnapshotSource::group_members`] completo (no están ni en
/// el listado ni en el Book).
fn merge_book_members(listed: Vec<ClientRef>, book: &BookSnapshot, sgid: u32) -> Vec<ClientRef> {
    // Grupo default: implícito, no membresía (criterio de assignments_from_book).
    let is_default = book.server.default_server_group == Some(sgid);
    let mut members = listed;
    let mut seen: BTreeSet<u32> = members.iter().map(|c| c.cldbid).collect();
    for c in &book.clients {
        let Some(cldbid) = c.cldbid else { continue };
        if is_default || !c.server_groups.contains(&sgid) || !seen.insert(cldbid) {
            continue;
        }
        members.push(ClientRef {
            cldbid,
            // Forma de fila del listado: sin clid y sin membresías (el
            // contrato del trait es cldbid/uid/nickname).
            clid: None,
            nickname: c.nickname.clone(),
            uid: c.uid.clone(),
            server_groups: Vec::new(),
            channel_group: None,
            channel: None,
        });
    }
    members.sort_by_key(|c| c.cldbid);
    members
}

/// Asignaciones de grupo de canal derivadas del Book — fallback DEGRADADO de
/// [`SnapshotSource::channel_group_assignments`] (sólo CONECTADOS; la
/// asignación offline no es derivable sin un listado que funcione). El grupo
/// de canal POR DEFECTO del server no cuenta: el Book lo reporta para todo
/// cliente y NO es una asignación explícita (verificado live: la capa `t=3`
/// de `permoverview` no existe para el grupo por defecto).
fn assignments_from_book(book: &BookSnapshot) -> Vec<ChannelGroupAssignment> {
    let default_cgid = book.server.default_channel_group;
    let mut out: Vec<ChannelGroupAssignment> = book
        .clients
        .iter()
        .filter_map(|c| {
            let cldbid = c.cldbid?;
            let cid = c.channel?;
            let cgid = c.channel_group?;
            if Some(cgid) == default_cgid {
                return None;
            }
            Some(ChannelGroupAssignment { cid, cgid, cldbid })
        })
        .collect();
    out.sort_by_key(|a| (a.cid, a.cgid, a.cldbid));
    out
}

#[cfg(test)]
mod tests {
    //! Unit tests de los parsers (sin red): entradas son líneas REALES del
    //! cable (caps 0.4 y fixtures). Los tests vivos están en
    //! `tests/live_api.rs` (feature `live`).

    use super::*;
    use bed_conn::codec::parse_command;

    /// Parts de una línea cruda del cable.
    fn parts_of(line: &str) -> Vec<Part> {
        parse_command(line).expect("línea válida").parts
    }

    /// Líneas con identidad de línea (como las devuelve `exec_lines`) desde
    /// líneas crudas del cable.
    fn exec_lines_of(raw: &[&str]) -> Vec<ExecLine> {
        raw.iter()
            .map(|l| {
                let parsed = parse_command(l).expect("línea válida");
                (parsed.name.clone(), parsed.parts)
            })
            .collect()
    }

    #[test]
    fn map_ts_error_convierte_256_en_unsupported() {
        let e = map_ts_error(TsError::from_parts(256, "command not found", None, None));
        assert!(matches!(e, ApiError::Unsupported(ref msg) if msg.contains("command not found")));
        // El resto llega como Server (conserva failed_permid).
        let e = map_ts_error(TsError::from_parts(
            2568,
            "insufficient client permissions",
            Some(92),
            None,
        ));
        match e {
            ApiError::Server(TsError::InsufficientPermissions { failed_permid, .. }) => {
                assert_eq!(failed_permid, Some(92));
            }
            other => panic!("esperaba Server, llegó {other:?}"),
        }
        assert!(matches!(
            map_ts_error(TsError::Timeout),
            ApiError::Server(TsError::Timeout)
        ));
    }

    #[test]
    fn norm_perm_quita_u0332_y_espacios() {
        assert_eq!(
            norm_perm("b_channel_create\u{332}_temporary"),
            "b_channel_create_temporary"
        );
        assert_eq!(norm_perm(" b_playlist_create "), "b_playlist_create");
        assert_eq!(norm_perm("i_client_talk_power"), "i_client_talk_power");
    }

    #[test]
    fn perm_value_of_bool_por_prefijo() {
        assert_eq!(
            perm_value_of(1, "b_channel_create_temporary"),
            PermValue::Bool(true)
        );
        assert_eq!(perm_value_of(0, "b_video_screen"), PermValue::Bool(false));
        assert_eq!(perm_value_of(25, "i_client_talk_power"), PermValue::Int(25));
        assert_eq!(perm_value_of(-1, "i_client_max_clones"), PermValue::Int(-1));
    }

    #[test]
    fn parse_groups_desde_wire_real() {
        // Línea real de caps B (servergrouplist, recortada).
        let parts = parts_of(
            "notifyservergrouplist sgid=1 type=2 name=Guest\\sServer\\sQuery sortid=0 savedb=0 \
             namemode=0 iconid=0|sgid=3 type=0 name=Server\\sAdmin sortid=0 savedb=1",
        );
        let groups = parse_groups(&parts, GroupKind::Server, "sgid");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].id, 1);
        assert_eq!(groups[0].name, "Guest Server Query");
        assert_eq!(groups[0].type_, Some(2));
        assert_eq!(groups[1].name, "Server Admin");
        assert_eq!(groups[1].type_, Some(0));
        assert_eq!(groups[1].kind, GroupKind::Server);

        let parts = parts_of("notifychannelgrouplist cgid=8 type=0 name=Guest sortid=0 savedb=0");
        let groups = parse_groups(&parts, GroupKind::Channel, "cgid");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].id, 8);
        assert_eq!(groups[0].kind, GroupKind::Channel);
    }

    #[test]
    fn parse_perm_entries_con_permsid_y_permid() {
        // -permsid (caps A: channelpermlist).
        let parts = parts_of(
            "notifychannelpermlist cid=6 permsid=i_channel_needed_join_power permvalue=10 \
             permnegated=0 permskip=0|permsid=b_group_is_permanent permvalue=1 permnegated=0 \
             permskip=0",
        );
        let entries = parse_perm_entries(&parts);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "i_channel_needed_join_power");
        assert_eq!(entries[0].value, PermValue::Int(10));
        assert_eq!(entries[1].name, "b_group_is_permanent");
        assert_eq!(entries[1].value, PermValue::Bool(true));
        assert!(!entries[1].negated && !entries[1].skip);

        // permid con bit de grant (32860 = 92|0x8000): id informativo sin el bit.
        let parts = parts_of(
            "notifyclientpermlist cldbid=4 permid=32860 permvalue=-1 permnegated=0 permskip=1",
        );
        let entries = parse_perm_entries(&parts);
        assert_eq!(
            entries.len(),
            0,
            "sin permsid la parte no es una entrada -permsid"
        );
    }

    #[test]
    fn parse_db_clients_desde_wire_real() {
        // Línea real de caps F (clientdbfind).
        let parts = parts_of(
            "notifyclientdbfind cldbid=4 client_unique_identifier=tDfzrFwtOs... client_nickname=Bot\\sEdicion\\s(EDITOR) client_lastconnected=1795653106 client_totalconnections=92",
        );
        let clients = parse_db_clients(&parts);
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].cldbid, 4);
        assert_eq!(clients[0].nickname, "Bot Edicion (EDITOR)");
        assert!(clients[0].uid.is_some());
        assert_eq!(clients[0].clid, None);
    }

    // BUG FIX: `clientdbinfo` responde con `client_database_id=` (NO
    // `cldbid=`); sin el respaldo, `client_db_info` viva devolvía SIEMPRE
    // `Ok(None)` porque parse_db_clients filtraba la parte.
    #[test]
    fn parse_db_clients_acepta_client_database_id() {
        // Parte literal con client_database_id y SIN cldbid (forma real de
        // notifyclientdbinfo en TeaSpeak 1.5.6).
        let parts = parts_of(
            "notifyclientdbinfo client_database_id=44016 \
             client_unique_identifier=tDfzrFwtOs... \
             client_nickname=Bot\\sEdicion\\s(EDITOR) \
             client_lastconnected=1795653106 client_totalconnections=92",
        );
        let clients = parse_db_clients(&parts);
        assert_eq!(clients.len(), 1, "la parte con client_database_id cuenta");
        assert_eq!(clients[0].cldbid, 44016);
        assert_eq!(clients[0].nickname, "Bot Edicion (EDITOR)");
        assert!(clients[0].uid.is_some());
        assert_eq!(clients[0].clid, None);

        // Con AMBAS grafías, gana `cldbid` (la estándar).
        let parts = parts_of(
            "notifyclientdbinfo cldbid=7 client_database_id=44016 \
             client_nickname=Doble\\sGrafía",
        );
        let clients = parse_db_clients(&parts);
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].cldbid, 7, "cldbid tiene prioridad");

        // Sin ninguna de las dos, la parte NO es un cliente de la base.
        let parts = parts_of("notifyclientdbinfo client_nickname=Sin\\sid");
        assert!(parse_db_clients(&parts).is_empty());
    }

    // ---- Parsers de SnapshotSource (tarea 3.1, verificados en vivo) ----

    #[test]
    fn group_members_desde_wire_real_incluye_desconectados() {
        // servergroupclientlist: una fila por MEMBRESÍA de la base (persistentes,
        // incluye offline). Forma del wire real TeaSpeak 1.5.6 (caps live 3.x).
        let parts = parts_of(
            "notifyservergroupclientlist cldbid=4 client_unique_identifier=tDfzrFwtOs... \
             client_nickname=Bot\\sEdicion\\s(EDITOR)|cldbid=7 \
             client_unique_identifier=ThrowawayUid== \
             client_nickname=[mcp-test]\\s31\\ssnap-guest",
        );
        let members = parse_db_clients(&parts);
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].cldbid, 4);
        assert_eq!(members[0].nickname, "Bot Edicion (EDITOR)");
        assert_eq!(
            members[1].cldbid, 7,
            "el miembro SÓLO en base (desconectado) aparece"
        );
        assert_eq!(members[1].nickname, "[mcp-test] 31 snap-guest");
        assert_eq!(members[1].clid, None, "desconectado: sin clid");
        assert_eq!(
            members[1].server_groups,
            Vec::<u32>::new(),
            "el listado no trae membresías: se consulta aparte"
        );
        // Parte sin cldbid no es una membresía (defensivo, como parse_db_clients).
        let parts = parts_of("notifyservergroupclientlist cldbid=4|client_nickname=sin\\sid");
        assert_eq!(parse_db_clients(&parts).len(), 1);
    }

    // HALLAZGO LIVE 5.2 (TeaSpeak 1.5.6): servergroupclientlist NO lista las
    // membresías escritas por privilegekeyuse (la ruta de ENROLAMIENTO); el
    // merge con el Book las cubre mientras el cliente esté conectado.
    #[test]
    fn merge_book_members_cubre_key_granted_conectados_sin_duplicar() {
        use bed_conn::connection::{BookSnapshot, ClientSnapshot, ServerSnapshot};

        // Wire real (con la carrera del notify ajeno del hallazgo 2): el
        // listing persistente trae SOLO al guest añadido con
        // servergroupaddclient; el editor (membresía key-granted) NO viene.
        let lines = exec_lines_of(&[
            "notifyservergroupsbyclientid name=[mcp-test]\\sgrp sgid=186 cldbid=4",
            "notifyservergroupclientlist cldbid=7 client_unique_identifier=ThrowawayUid== \
             client_nickname=[mcp-test]\\s31\\ssnap-guest",
        ]);
        let listed = parse_db_clients(&parts_of_line(&lines, "notifyservergroupclientlist"));
        assert_eq!(listed.len(), 1, "solo el persistido (hallazgo 2)");

        let book = BookSnapshot {
            clients: vec![
                // El editor: CONECTADO con el grupo por key (el Book lo ve),
                // AUSENTE del listing → se fusiona con nickname/uid del Book.
                ClientSnapshot {
                    clid: 2,
                    cldbid: Some(4),
                    nickname: "Bot Edicion (EDITOR)".into(),
                    uid: Some("uid==editor".into()),
                    server_groups: vec![9],
                    ..ClientSnapshot::default()
                },
                // CLON del mismo editor (mismo cldbid, otro clid): el merge
                // lo deduplica (una sola fila por cldbid).
                ClientSnapshot {
                    clid: 3,
                    cldbid: Some(4),
                    nickname: "Bot Edicion (EDITOR)".into(),
                    uid: Some("uid==editor".into()),
                    server_groups: vec![9],
                    ..ClientSnapshot::default()
                },
                // El guest DEL LISTADO también está conectado: NO se
                // duplica y su dato es el del LISTADO (uid/nickname del
                // wire, no el del Book).
                ClientSnapshot {
                    clid: 5,
                    cldbid: Some(7),
                    nickname: "guest (vista Book)".into(),
                    uid: Some("uid==book".into()),
                    server_groups: vec![9],
                    ..ClientSnapshot::default()
                },
                // Conectado SIN el grupo: fuera.
                ClientSnapshot {
                    clid: 6,
                    cldbid: Some(5),
                    nickname: "Otro".into(),
                    server_groups: vec![11],
                    ..ClientSnapshot::default()
                },
                // Conectado con el grupo pero SIN cldbid (defensivo): fuera.
                ClientSnapshot {
                    clid: 7,
                    cldbid: None,
                    nickname: "Sin id".into(),
                    server_groups: vec![9],
                    ..ClientSnapshot::default()
                },
            ],
            ..BookSnapshot::default()
        };

        let merged = merge_book_members(listed, &book, 9);
        assert_eq!(
            merged.iter().map(|c| c.cldbid).collect::<Vec<_>>(),
            vec![4, 7],
            "editor key-granted fusionado + persistido, sin duplicados, orden por cldbid"
        );
        // El fusionado rellena nickname/uid del Book y lleva la forma de una
        // fila del listado (sin clid ni membresías: contrato del trait).
        let editor = &merged[0];
        assert_eq!(editor.nickname, "Bot Edicion (EDITOR)");
        assert_eq!(editor.uid.as_deref(), Some("uid==editor"));
        assert_eq!(editor.clid, None);
        assert_eq!(editor.server_groups, Vec::<u32>::new());
        // El ya listado conserva el dato del LISTADO (uid del wire).
        assert_eq!(merged[1].uid.as_deref(), Some("ThrowawayUid=="));
        assert_eq!(merged[1].nickname, "[mcp-test] 31 snap-guest");
        assert_eq!(merged[1].clid, None);

        // Sin key-granted conectados: el merge no toca el listado.
        let lines = exec_lines_of(&[
            "notifyservergroupclientlist cldbid=7 client_unique_identifier=ThrowawayUid== \
             client_nickname=[mcp-test]\\s31\\ssnap-guest",
        ]);
        let listed = parse_db_clients(&parts_of_line(&lines, "notifyservergroupclientlist"));
        let only_offline = BookSnapshot {
            clients: vec![ClientSnapshot {
                clid: 2,
                cldbid: Some(4),
                nickname: "Editor".into(),
                uid: None,
                server_groups: vec![8], // otro grupo: fuera del merge
                ..ClientSnapshot::default()
            }],
            ..BookSnapshot::default()
        };
        let merged = merge_book_members(listed, &only_offline, 9);
        assert_eq!(
            merged.iter().map(|c| c.cldbid).collect::<Vec<_>>(),
            vec![7],
            "sin conectados con el grupo: sólo el listado"
        );

        // El grupo POR DEFECTO queda fuera del merge (criterio live de
        // assignments_from_book): el Book lo reporta para todo cliente sin
        // grupos explícitos y NO es una membresía.
        let default_book = BookSnapshot {
            server: ServerSnapshot {
                default_server_group: Some(9),
                ..ServerSnapshot::default()
            },
            clients: vec![ClientSnapshot {
                clid: 2,
                cldbid: Some(3),
                nickname: "Bot de música".into(),
                uid: Some("uid==bot".into()),
                server_groups: vec![9],
                ..ClientSnapshot::default()
            }],
            ..BookSnapshot::default()
        };
        let merged = merge_book_members(Vec::new(), &default_book, 9);
        assert!(
            merged.is_empty(),
            "el grupo default es implícito: el conectado sin grupos explícitos NO se fusiona"
        );
    }

    #[test]
    fn channel_group_assignments_desde_wire_real() {
        // channelgroupclientlist: fila por asignación persistente (cid, cgid,
        // cldbid). El server puede añadir nickname/uid: se ignoran.
        let parts = parts_of(
            "notifychannelgroupclientlist cid=6 cgid=42 cldbid=4 \
             client_nickname=Bot\\sEdicion\\s(EDITOR)|cid=1 cgid=8 cldbid=7|cgid=8 cldbid=9",
        );
        assert_eq!(
            parse_channel_group_assignments(&parts),
            vec![
                ChannelGroupAssignment {
                    cid: 6,
                    cgid: 42,
                    cldbid: 4
                },
                ChannelGroupAssignment {
                    cid: 1,
                    cgid: 8,
                    cldbid: 7
                },
            ],
            "la parte sin cid no es una asignación"
        );
        // Sin partes → vacío (el 1281 del server llega ANTES, como
        // TsError::Empty, y se convierte en Ok(vec![]) en el método, misma
        // semántica que el fake de snapshot.rs).
        assert!(parse_channel_group_assignments(&[]).is_empty());
    }

    #[test]
    fn assignments_from_book_excluye_default_y_filas_incompletas() {
        // Vía degradada (hallazgo live 1.5.6: channelgroupclientlist siempre
        // 1281): sólo conectados con cldbid+canal+grupo explícito ≠ default.
        use bed_conn::connection::{BookSnapshot, ClientSnapshot};
        let mut book = BookSnapshot::default();
        book.server.default_channel_group = Some(14);
        book.clients = vec![
            // Asignación explícita: la única que sale.
            ClientSnapshot {
                cldbid: Some(4),
                channel: Some(6),
                channel_group: Some(12),
                ..ClientSnapshot::default()
            },
            // Grupo POR DEFECTO: no es asignación (todo cliente lo reporta).
            ClientSnapshot {
                cldbid: Some(3),
                channel: Some(1),
                channel_group: Some(14),
                ..ClientSnapshot::default()
            },
            // Sin grupo de canal / sin cldbid / sin canal: incompletas.
            ClientSnapshot {
                cldbid: Some(5),
                channel: Some(2),
                channel_group: None,
                ..ClientSnapshot::default()
            },
            ClientSnapshot {
                cldbid: None,
                channel: Some(6),
                channel_group: Some(12),
                ..ClientSnapshot::default()
            },
            ClientSnapshot {
                cldbid: Some(7),
                channel: None,
                channel_group: Some(12),
                ..ClientSnapshot::default()
            },
        ];
        assert_eq!(
            assignments_from_book(&book),
            vec![ChannelGroupAssignment {
                cid: 6,
                cgid: 12,
                cldbid: 4
            }]
        );
        // Sin default informado, el grupo 14 sí contaría (server sin quirk).
        book.server.default_channel_group = None;
        assert_eq!(assignments_from_book(&book).len(), 2);
    }

    #[test]
    fn parse_perm_overview_filtra_y_resuelve_nombres() {
        // Filas reales del fixture permoverview (t=0 grupo de server;
        // p=32790 = 22|0x8000 es la mitad grant del permiso 22).
        let parts = parts_of(
            "notifypermoverview cldbid=4 cid=6 t=0 id1=9 id2=0 p=22 v=1 n=0 s=0|t=0 id1=9 id2=0 \
             p=32790 v=75 n=0 s=0|t=3 id1=6 id2=42 p=162 v=1 n=0 s=0",
        );
        let mut names = HashMap::new();
        names.insert(22u32, "b_serverinstance_help_view".to_owned());
        names.insert(162u32, "b_group_is_permanent".to_owned());
        let rows = parse_perm_overview(&parts, &names);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].t, 0);
        assert_eq!(rows[0].id1, 9);
        assert_eq!(rows[0].p, 22);
        assert_eq!(
            rows[0].permname.as_deref(),
            Some("b_serverinstance_help_view")
        );
        // El bit de grant se conserva en p (contrato del modelo)…
        assert_eq!(rows[1].p, 32790);
        // …pero el nombre se resuelve sin él (22).
        assert_eq!(
            rows[1].permname.as_deref(),
            Some("b_serverinstance_help_view")
        );
        assert_eq!(rows[2].t, 3);
        assert_eq!(rows[2].id1, 6);
        assert_eq!(rows[2].id2, 42);
        assert_eq!(rows[2].permname.as_deref(), Some("b_group_is_permanent"));
    }

    #[test]
    fn permlist_command_por_nivel_con_permsid() {
        let cases = [
            (
                PermTarget::ServerGroup { sgid: 43 },
                "servergrouppermlist sgid=43 -permsid",
            ),
            (
                PermTarget::Client { cldbid: 4 },
                "clientpermlist cldbid=4 -permsid",
            ),
            (
                PermTarget::Channel { cid: 6 },
                "channelpermlist cid=6 -permsid",
            ),
            (
                PermTarget::ChannelGroup { cgid: 42 },
                "channelgrouppermlist cgid=42 -permsid",
            ),
            (
                PermTarget::ChannelClient { cid: 6, cldbid: 4 },
                "channelclientpermlist cid=6 cldbid=4 -permsid",
            ),
        ];
        for (target, expected) in cases {
            assert_eq!(permlist_command(&target).to_line(), expected);
        }
    }

    #[test]
    fn addperm_y_delperm_shapes_por_nivel() {
        assert_eq!(
            addperm_shape(&PermTarget::ServerGroup { sgid: 43 }),
            ("servergroupaddperm", vec![("sgid", 43)], true, true)
        );
        assert_eq!(
            addperm_shape(&PermTarget::Client { cldbid: 4 }),
            ("clientaddperm", vec![("cldbid", 4)], false, true)
        );
        assert_eq!(
            addperm_shape(&PermTarget::Channel { cid: 6 }),
            ("channeladdperm", vec![("cid", 6)], false, false)
        );
        assert_eq!(
            addperm_shape(&PermTarget::ChannelGroup { cgid: 42 }),
            ("channelgroupaddperm", vec![("cgid", 42)], false, false)
        );
        assert_eq!(
            addperm_shape(&PermTarget::ChannelClient { cid: 6, cldbid: 4 }),
            (
                "channelclientaddperm",
                vec![("cid", 6), ("cldbid", 4)],
                false,
                false
            )
        );
        assert_eq!(
            delperm_shape(&PermTarget::ServerGroup { sgid: 43 }),
            ("servergroupdelperm", vec![("sgid", 43)])
        );
        assert_eq!(
            delperm_shape(&PermTarget::ChannelClient { cid: 6, cldbid: 4 }),
            ("channelclientdelperm", vec![("cid", 6), ("cldbid", 4)])
        );
    }

    #[test]
    fn set_permissions_batch_es_un_comando_con_pipe() {
        // El lote EXACTO de caps B (recortado) construido desde el trait.
        let target = PermTarget::ServerGroup { sgid: 43 };
        let (command, common, negated, skip) = addperm_shape(&target);
        assert!(negated && skip);
        let mut cmd = CommandBuilder::new(command);
        for (key, value) in common {
            cmd = cmd.arg(key, value);
        }
        let entries = ["b_client_music_create_temporary", "i_client_max_channels"].map(|name| {
            let mut e = CommandBuilder::new("").arg("permsid", name);
            e = e
                .arg("permvalue", "1")
                .arg("permnegated", "0")
                .arg("permskip", "0");
            e
        });
        let line = cmd.batch(entries).to_line();
        assert_eq!(
            line,
            "servergroupaddperm sgid=43 permsid=b_client_music_create_temporary permvalue=1 \
             permnegated=0 permskip=0|permsid=i_client_max_channels permvalue=1 permnegated=0 \
             permskip=0"
        );
    }

    #[test]
    fn with_channel_props_solo_campos_some_y_nunca_los_de_solo_lectura() {
        let props = ChannelProps {
            name: Some("[mcp-test] 22".into()),
            topic: Some("topic".into()),
            password_set: Some(true),  // solo lectura: NO se envía
            flag_default: Some(false), // solo lectura: NO se envía
            flag_permanent: Some(true),
            codec_quality: Some(8),
            max_clients: Some(24),
            ..ChannelProps::default()
        };
        let cmd = with_channel_props(CommandBuilder::new("channelcreate"), &props, true);
        let line = cmd.to_line();
        assert!(line.contains("channel_name=[mcp-test]\\s22"));
        assert!(line.contains("channel_topic=topic"));
        assert!(line.contains("channel_flag_permanent=1"));
        assert!(line.contains("channel_codec_quality=8"));
        assert!(line.contains("channel_maxclients=24"));
        assert!(!line.contains("channel_flag_default"));
        assert!(!line.contains("password_set"));

        // Todo-None: solo queda el canal/cid que pusiera el llamador.
        let cmd = with_channel_props(
            CommandBuilder::new("channeledit").arg("cid", 6),
            &ChannelProps::default(),
            true,
        );
        assert_eq!(cmd.to_line(), "channeledit cid=6");
    }

    #[test]
    fn created_id_con_identidad_de_linea_no_se_secuestra() {
        // Carrera hostil: una notifychanneledited ajena con cid+channel_name
        // ya NO puede suplantar la línea de creación (el aplanado la
        // confundía: misma "forma" de partes).
        let lines = exec_lines_of(&[
            "notifychanneledited cid=99 channel_name=[mcp-test]\\sroot reason=edittedby",
            "notifychannelcreated cid=6 cpid=0 channel_name=[mcp-test]\\sroot channel_flag_permanent=1",
        ]);
        assert_eq!(created_channel_id(&lines, "[mcp-test] root"), Some(6));
        // Al revés también: solo cuentan las notifychannelcreated.
        let lines = exec_lines_of(&[
            "notifychannelcreated cid=6 cpid=0 channel_name=[mcp-test]\\sroot",
            "notifychanneledited cid=99 channel_name=otra",
        ]);
        assert_eq!(created_channel_id(&lines, "[mcp-test] root"), Some(6));
        // Entre varias creaciones (concurrente de otro actor): la PRIMERA
        // con el nombre pedido.
        let lines = exec_lines_of(&[
            "notifychannelcreated cid=99 cpid=0 channel_name=ajena",
            "notifychannelcreated cid=6 cpid=0 channel_name=[mcp-test]\\sroot",
        ]);
        assert_eq!(created_channel_id(&lines, "[mcp-test] root"), Some(6));
        // Ninguna con el nombre pedido: la primera de todas (la
        // verificación independiente del método la rechazará).
        assert_eq!(created_channel_id(&lines, "la nuestra"), Some(99));
        // Sin línea de creación en absoluto → None (el código viejo habría
        // devuelto 99 de la notifychanneledited).
        let lines = exec_lines_of(&["notifychanneledited cid=99 channel_name=x"]);
        assert_eq!(created_channel_id(&lines, "x"), None);

        // Grupos: quirk real (caps B) del notify*grouplist prependedado —
        // fuera por construcción; SOLO el notify*added/copied.
        let lines = exec_lines_of(&[
            "notifyservergrouplist sgid=1 type=2 name=Guest\\sServer\\sQuery|sgid=2 type=2 name=Admin",
            "notifyservergroupadded sgid=43",
        ]);
        assert_eq!(
            created_group_id(&lines, "notifyservergroupadded", "sgid"),
            Some(43)
        );
        assert_eq!(
            created_group_id(&lines[..1], "notifyservergroupadded", "sgid"),
            None,
            "el grouplist prependedado no cuenta"
        );
        // Copia (evidencia caps B: notifyservergroupcopied).
        let lines = exec_lines_of(&["notifyservergroupcopied sgid=44"]);
        assert_eq!(
            created_group_id(&lines, "notifyservergroupcopied", "sgid"),
            Some(44)
        );

        // Tokens: SOLO notifytokenadd (otro notify no cuela su token).
        let lines = exec_lines_of(&["notifytokenadd action_id=22 token=REDACTED token_id=22"]);
        assert_eq!(created_token(&lines), Some("REDACTED"));
        let lines = exec_lines_of(&[
            "notifytokenlist token=otro\\stoken token_id1=0",
            "notifytokenadd action_id=23 token=EL\\sBUENO",
        ]);
        assert_eq!(created_token(&lines), Some("EL BUENO"));
        let lines = exec_lines_of(&["notifytokenlist token=otro"]);
        assert_eq!(created_token(&lines), None);
    }

    #[test]
    fn created_de_otro_actor_no_pasa_la_verificacion() {
        // Una notifychannelcreated de la creación CONCURRENTE de otro actor
        // con otro nombre: el extractor la devuelve, pero la verificación
        // independiente la RECHAZA → Inconsistent nombrando el desajuste
        // (hallazgo 2).
        let err =
            verify_created_fresh("channelcreate", 99, "la nuestra", Some("ajena")).unwrap_err();
        match err {
            ApiError::Inconsistent(msg) => {
                assert!(msg.contains("ajena") && msg.contains("la nuestra"), "{msg}");
            }
            other => panic!("esperaba Inconsistent, llegó {other:?}"),
        }
        // Sin aparecer en la lectura fresca: Inconsistent.
        assert!(matches!(
            verify_created_fresh("channelcreate", 6, "la nuestra", None).unwrap_err(),
            ApiError::Inconsistent(_)
        ));
        // Coincidencia: Ok con el id verificado.
        assert_eq!(
            verify_created_fresh("channelcreate", 6, "la nuestra", Some("la nuestra")).unwrap(),
            6
        );
    }

    #[test]
    fn parts_of_line_filtra_notificaciones_concurrentes() {
        // Escenario REAL (flake observado en executor_live_r1): durante la
        // espera del servergroupclientlist llegó un
        // notifyservergroupsbyclientid del propio server (cuando cambian las
        // membresías del cliente) — con el aplanado su `cldbid` generaba un
        // miembro FANTASMA y el plan de restore duplicaba el
        // remove_group_member (531 al aplicar el segundo).
        let lines = exec_lines_of(&[
            "notifyservergroupsbyclientid name=[mcp-test]\\sgrp sgid=186 cldbid=4",
            "notifyservergroupclientlist cldbid=4 client_unique_identifier=tDfz... \
             client_nickname=Bot\\sEdicion\\s(EDITOR)",
        ]);
        let members = parse_db_clients(&parts_of_line(&lines, "notifyservergroupclientlist"));
        assert_eq!(
            members.len(),
            1,
            "el notify ajeno no genera miembro fantasma"
        );
        assert_eq!(members[0].cldbid, 4);
        // El filtro también aísla la línea ajena cuando se la pide.
        assert_eq!(
            parts_of_line(&lines, "notifyservergroupsbyclientid").len(),
            1
        );
        // Líneas sin nombre (respuesta de `version`) y nombres ausentes.
        let lines = exec_lines_of(&["version=1.5.6 build=1622030009 platform=Linux"]);
        assert_eq!(parts_of_line(&lines, "").len(), 1);
        assert!(parts_of_line(&lines, "notifytokenlist").is_empty());
        // Igual para los listados: un notifyservergroupsbyclientid no añade
        // grupos a un servergrouplist.
        let lines = exec_lines_of(&[
            "notifyservergroupsbyclientid name=Server\\sAdmin sgid=9 cldbid=4",
            "notifyservergrouplist sgid=1 type=2 name=Guest\\sServer\\sQuery",
        ]);
        assert_eq!(
            parse_groups(
                &parts_of_line(&lines, "notifyservergrouplist"),
                GroupKind::Server,
                "sgid"
            )
            .len(),
            1
        );
    }

    #[test]
    fn permlist_notify_por_nivel() {
        // Nombres de línea de respuesta reales (fixtures/caps).
        assert_eq!(
            permlist_notify(&PermTarget::ServerGroup { sgid: 43 }),
            "notifyservergrouppermlist"
        );
        assert_eq!(
            permlist_notify(&PermTarget::Client { cldbid: 4 }),
            "notifyclientpermlist"
        );
        assert_eq!(
            permlist_notify(&PermTarget::Channel { cid: 6 }),
            "notifychannelpermlist"
        );
        assert_eq!(
            permlist_notify(&PermTarget::ChannelGroup { cgid: 42 }),
            "notifychannelgrouppermlist"
        );
        assert_eq!(
            permlist_notify(&PermTarget::ChannelClient { cid: 6, cldbid: 4 }),
            "notifychannelclientpermlist"
        );
    }

    #[test]
    fn perm_id_map_of_rechaza_colisiones_de_ids() {
        // Dos entradas con el MISMO id y nombres normalizados distintos: la
        // lista no es de fiar → Inconsistent (hallazgo 5; un last-wins
        // silencioso enmascararía un server roto/hostil).
        let list = vec![
            LivePermission {
                name: "b_channel_create_temporary".into(),
                id: 92,
                desc: None,
            },
            LivePermission {
                name: "b_playlist_create".into(),
                id: 92,
                desc: None,
            },
        ];
        match perm_id_map_of(&list) {
            Err(ApiError::Inconsistent(msg)) => assert!(msg.contains('9'), "{msg}"),
            other => panic!("esperaba Inconsistent, llegó {other:?}"),
        }
        // Entrada repetida idéntica: dedup sin error.
        let list = vec![
            LivePermission {
                name: "b_channel_create_temporary".into(),
                id: 92,
                desc: None,
            },
            LivePermission {
                name: "b_channel_create_temporary".into(),
                id: 92,
                desc: None,
            },
        ];
        let map = perm_id_map_of(&list).expect("dedup ok");
        assert_eq!(
            map.get(&92).map(String::as_str),
            Some("b_channel_create_temporary")
        );
        // Id 0 (permid ausente/no numérico): NO entra al mapa.
        let list = vec![
            LivePermission {
                name: "sin_id".into(),
                id: 0,
                desc: None,
            },
            LivePermission {
                name: "con_id".into(),
                id: 1,
                desc: None,
            },
        ];
        let map = perm_id_map_of(&list).expect("ok");
        assert!(!map.contains_key(&0), "0 no es un permid real");
        assert_eq!(map.len(), 1);
        // Nombres que se normalizan al mismo valor (U+0332): sin colisión.
        let list = vec![
            LivePermission {
                name: "b_x".into(),
                id: 5,
                desc: None,
            },
            LivePermission {
                name: "b_x\u{332}".into(),
                id: 5,
                desc: None,
            },
        ];
        let map = perm_id_map_of(&list).expect("la normalización los iguala");
        assert_eq!(map.len(), 1);
    }
}
