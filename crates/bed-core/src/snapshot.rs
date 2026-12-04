//! Snapshot de estado completo («backup») tomado por el protocolo de CLIENTE
//! (tarea 3.1): JSON versionado (`schema_version = 1`) con los ajustes del
//! servidor, el árbol de canales con propiedades, los 5 niveles de permisos,
//! los grupos con sus permisos y miembros, y las asignaciones de grupo de
//! canal. [`Snapshot::to_json_pretty`] es el formato en disco; los tests de
//! regresión de esquema usan insta sobre ese mismo JSON.
//!
//! Esquema JSON v1 (claves en inglés):
//! - `schema_version`: 1
//! - `captured_at`: segundos Unix de la captura
//! - `scope`: OPCIONAL (Fase 5 §A): ausente = captura COMPLETA (histórico;
//!   [`capture`] jamás lo escribe); `"minimal:<op>"` = captura PARCIAL, la
//!   rebanada que basta para revertir ESA operación (ver [`CaptureScope`] y
//!   [`restore_target`]). Retrocompatible: los snapshots viejos (sin la
//!   clave) cargan como completas.
//! - `server`: [`ServerInfo`] (`version`, `platform`, `name`, `welcome`,
//!   `properties`)
//! - `channels[]`: `{cid, parent, order, name, props, perms}` — nivel 3
//! - `server_groups[]`: `{id, name, type_, perms, members[]}` — nivel 1
//! - `channel_groups[]`: `{id, name, type_, perms, members[]}` — nivel 4;
//!   `members` queda VACÍO por diseño (los miembros de grupos de canal viven
//!   en `assignments`, que trae el par canal↔cldbid que hace falta para
//!   restaurarlos)
//! - `assignments[]`: `{cid, cgid, cldbid}` (real: `channelgroupclientlist`)
//! - `client_perms[]`: `{cldbid, nickname, perms}` — nivel 2
//! - `channel_client_perms[]`: `{cid, cldbid, perms}` — nivel 5
//!
//! Regla de contraseñas (CRÍTICA): el valor nunca es legible por protocolo;
//! [`capture`] fuerza `props.password = None` y conserva el `password_set`
//! real. Así el snapshot nunca puede filtrar una contraseña a disco.
//!
//! Tokens (privilege keys) NO se capturan: son secretos de runtime que el
//! servidor consume/caduca; el snapshot cubre sólo el estado persistente.
//!
//! Ámbito de clientes (heurística documentada): la unión de
//! `{miembros de todos los grupos}` ∪ `{conectados}`. Para cada cliente del
//! ámbito se leen sus permisos de nivel 2 (los miembros que sólo traen
//! cldbid —asignaciones de grupo de canal— se enriquecen con
//! [`ServerApi::client_db_info`]). Los pares (cid, cldbid) del nivel 5 salen
//! de `assignments` más el canal actual de cada conectado. Un cliente sin
//! permisos asignados en un destino (1281/empty) NO genera entrada en ese
//! destino: las listas vacías son el caso normal, no un error.
//!
//! [`SnapshotSource`] cubre las lecturas extra que [`ServerApi`] no trae
//! (listados de miembros; el comando real sería `servergroupclientlist` /
//! `channelgroupclientlist`, NO ejercitados en caps 0.4 — la implementación
//! viva de 2.2 debe verificarlos primero). [`crate::fake::FakeServer`] la
//! implementa AQUÍ (trait local ⇒ impl permitido en este módulo) leyendo
//! sólo vía [`ServerApi`], con estas LIMITACIONES documentadas:
//! - `group_members` sólo devuelve clientes CONECTADOS: un miembro que sólo
//!   existe en la base de datos NO aparece (el real sí lo traerá).
//! - `channel_group_assignments` se deriva de `(channel_group, channel)` de
//!   los conectados; requiere ambos presentes.
//! - sgid desconocido → lista vacía (el real devolvería 2560).
//!
//! # Fase 5 §A — pre-snapshots PARCIALES (`capture_scoped`)
//!
//! Cada destructiva captura un pre-snapshot ANTES de ejecutarse; capturar
//! el servidor ENTERO ([`capture`]) cuesta O(entidades) comandos (~460 en
//! tamaño L ⇒ ~117 s a 4 cmd/s, de los cuales la op en sí son <1 s).
//! [`capture_scoped`] captura SOLO la rebanada necesaria para revertir ESA
//! operación, detrás del flag `BOT_EDICION_PRESNAPSHOT` (bot-edicion; el
//! default `full` conserva el comportamiento histórico). Comandos por op
//! (FakeServer/live: `channels()`/`clients()` salen del Book = 0 comandos):
//!
//! | Ámbito | Comandos | Sección rellena |
//! |---|---|---|
//! | `GroupRemoveClient` | 3: `serverinfo` + `permlist` + `servergroupclientlist` | `server_groups[0]` |
//! | `GroupDelete` (server) | 4: + `servergrouplist` (el `type` para recrear) | `server_groups[0]` |
//! | `GroupDelete` (channel) | 3: `serverinfo` + `channelgrouplist` + `permlist` | `channel_groups[0]` |
//! | `PermRemove` (grupo) | 3: `serverinfo` + `permlist` + grouplist (nombre) | sección del grupo |
//! | `PermRemove` (canal) | 2: `serverinfo` + `permlist` (+ Book) | `channels[0]` |
//! | `PermRemove` (cliente) | 2-3: `serverinfo` + `permlist` (+ `clientdbinfo` si offline) | `client_perms[0]` |
//! | `PermRemove` (canal-cliente) | 2: `serverinfo` + `permlist` | `channel_client_perms[0]` |
//! | `ChannelDelete` | 1 + N: `serverinfo` + N × `permlist` del subárbol | `channels` (subárbol) |
//! | `TokenDelete` | 1: `serverinfo` (contexto; nada reversible) | — |
//! | `ServerEdit` | 1: `serverinfo` | `server` |
//!
//! Las secciones masivas de ámbito de clientes (`assignments`,
//! `client_perms`/`channel_client_perms` en bloque) NO se capturan en modo
//! parcial salvo que la op lo necesite. Entidad desaparecida a mitad de
//! captura ⇒ [`ApiError::Inconsistent`] (fail-closed: la destructiva NO se
//! ejecuta sin su backup).
//!
//! **Restauración de un parcial:** un [`crate::diff::diff`] directo contra
//! un parcial vería sus secciones vacías como «todo borrado» (semántica del
//! restore exacto). [`restore_target`] sobrepone la rebanada sobre el
//! estado VIVO (`current`) para que el diff sólo vea ESA rebanada:
//! restaurar un parcial restaura la rebanada y NO toca nada más. Un restore
//! de una captura COMPLETA con secciones vacías ya se toleraba (la captura
//! las deja vacías cuando el servidor responde 1281: servidor vacío, no
//! parcial).
//!
//! # v2 T1 — el restore BARATO de un parcial ([`capture_restore_slice`])
//!
//! Restaurar un parcial costaba ~234 s porque su `current` y el pre-snapshot
//! del [`crate::executor::Executor`] capturaban el servidor ENTERO (~470
//! comandos cada uno) aunque el diff de un parcial SÓLO mira su rebanada.
//! [`capture_restore_slice`] captura el estado ACTUAL de las entidades que
//! el parcial referencia (más los ANCESTROS de canal que el diff necesita
//! para resolver rutas): 1-4 comandos, mismo plan (la fidelidad del restore
//! de rebanada ya estaba probada en `docs/perf/v2/fidelidad.md`).
//! Diferencias intencionales con [`capture_scoped`]: es LENIENTE (una
//! entidad desaparecida es lo ESPERADO — para eso se restaura: se omite, no
//! fail-closed) y añade el CONTEXTO de rutas (ancestros) porque el diff
//! empareja canales por ruta y la ruta sólo resuelve DENTRO de una captura.

use std::collections::{BTreeMap, BTreeSet};

use bed_conn::error::TsError;

use crate::api::{ApiError, ServerApi, ServerInfo};
use crate::catalog::Catalog;
use crate::fake::FakeServer;
use crate::model::{ChannelProps, ClientRef, Group, GroupKind, PermEntry, PermTarget};

/// Asignación de grupo de canal a un cliente en un canal (fila de
/// `channelgroupclientlist` en el servidor real).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelGroupAssignment {
    /// Canal donde se ejerce el grupo (`cid`).
    pub cid: u32,
    /// Grupo de canal asignado (`cgid`).
    pub cgid: u32,
    /// Cliente (de la base) que lo lleva (`cldbid`).
    pub cldbid: u32,
}

/// Lecturas extra que el snapshot necesita y que [`ServerApi`] no cubre.
///
/// [`crate::fake::FakeServer`] la implementa AQUÍ (trait local ⇒ impl
/// permitido en este módulo, con las limitaciones del doc del módulo).
/// [`crate::live`] la implementará en su tarea con los comandos reales
/// `servergroupclientlist sgid=` y `channelgroupclientlist`.
///
/// Como [`ServerApi`], usa `#[async_trait]`: futuros boxed `Send` y trait
/// dyn-compatible (la captura vive en handlers spawnables de la Fase 5).
#[async_trait::async_trait]
pub trait SnapshotSource: ServerApi {
    /// Miembros (cldbid/uid/nickname) de un grupo de servidor. Mapa real:
    /// `servergroupclientlist`. Grupo sin miembros → 1281/empty es normal
    /// (el consumidor lo tolera).
    async fn group_members(&self, sgid: u32) -> Result<Vec<ClientRef>, ApiError>;

    /// Asignaciones de grupo de canal (cid, cgid, cldbid). Mapa real:
    /// `channelgroupclientlist`. Sin asignaciones → 1281/empty es normal.
    async fn channel_group_assignments(&self) -> Result<Vec<ChannelGroupAssignment>, ApiError>;
}

/// Un canal capturado: posición en el árbol + propiedades + permisos (nivel 3).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelSnapshot {
    pub cid: u32,
    /// Padre (`None` ⇒ raíz).
    #[serde(default)]
    pub parent: Option<u32>,
    /// Posición de orden entre hermanos.
    #[serde(default)]
    pub order: Option<u64>,
    pub name: String,
    /// Tal como los devuelve `channels()`. `password` SIEMPRE `None`
    /// (nunca legible); `password_set` conserva el valor real.
    pub props: ChannelProps,
    /// Permisos asignados al canal (nivel 3).
    #[serde(default)]
    pub perms: Vec<PermEntry>,
}

/// Miembro de un grupo (tal como llega del listado de miembros).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemberEntry {
    pub cldbid: u32,
    #[serde(default)]
    pub uid: Option<String>,
    pub nickname: String,
}

/// Un grupo capturado (de servidor o de canal) con sus permisos y miembros.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GroupSnapshot {
    pub id: u32,
    pub name: String,
    /// type: 0 plantilla · 1 normal · 2 query (misma convención que
    /// [`crate::model::Group`]; clave JSON `type_` por consistencia con el
    /// modelo congelado).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_: Option<u32>,
    /// Permisos asignados: nivel 1 (grupos de servidor) o nivel 4 (canal).
    #[serde(default)]
    pub perms: Vec<PermEntry>,
    /// Miembros. Para grupos de CANAL queda vacío por diseño (ver doc del
    /// módulo): van en [`Snapshot::assignments`].
    #[serde(default)]
    pub members: Vec<MemberEntry>,
}

/// Permisos directos de un cliente (nivel 2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ClientPerms {
    pub cldbid: u32,
    pub nickname: String,
    #[serde(default)]
    pub perms: Vec<PermEntry>,
}

/// Permisos de un cliente dentro de un canal (nivel 5).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelClientPerms {
    pub cid: u32,
    pub cldbid: u32,
    #[serde(default)]
    pub perms: Vec<PermEntry>,
}

/// Estado completo capturado (tarea 3.1). Ver doc del módulo para el esquema.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    /// Versión del esquema ([`Snapshot::SCHEMA_VERSION`]); obligatorio.
    pub schema_version: u32,
    /// Segundos Unix de la captura (campo pub: los tests lo fijan a 0 para
    /// fotos deterministas).
    pub captured_at: u64,
    /// Ajustes del servidor (`server_info()`).
    pub server: ServerInfo,
    /// Árbol de canales con propiedades y permisos (nivel 3).
    #[serde(default)]
    pub channels: Vec<ChannelSnapshot>,
    /// Grupos de servidor con permisos (nivel 1) y miembros.
    #[serde(default)]
    pub server_groups: Vec<GroupSnapshot>,
    /// Grupos de canal con permisos (nivel 4); miembros vacíos por diseño.
    #[serde(default)]
    pub channel_groups: Vec<GroupSnapshot>,
    /// Asignaciones de grupo de canal (miembros de nivel 4 con su canal).
    #[serde(default)]
    pub assignments: Vec<ChannelGroupAssignment>,
    /// Permisos directos por cliente (nivel 2) para el ámbito capturado.
    #[serde(default)]
    pub client_perms: Vec<ClientPerms>,
    /// Permisos cliente-en-canal (nivel 5) para los pares capturados.
    #[serde(default)]
    pub channel_client_perms: Vec<ChannelClientPerms>,
    /// EN: capture scope — `None` (or `"full"`) = FULL capture (the
    /// historical behavior; [`capture`] never writes it); `Some("minimal:<op>")`
    /// = PARTIAL capture of the slice that reverts THAT operation (Fase 5
    /// §A, [`CaptureScope`]). Additive field with `#[serde(default)]`: old
    /// snapshots load unchanged.
    /// ES: ámbito de la captura — `None` (o `"full"`) = captura COMPLETA
    /// (histórico; [`capture`] jamás lo escribe); `Some("minimal:<op>")` =
    /// captura PARCIAL de la rebanada que revierte ESA operación (Fase 5
    /// §A, [`CaptureScope`]). Campo aditivo con `#[serde(default)]`: los
    /// snapshots viejos cargan igual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl Snapshot {
    /// Versión actual del esquema JSON.
    pub const SCHEMA_VERSION: u32 = 1;

    /// EN: is this a PARTIAL capture (a `minimal:<op>` slice, Fase 5 §A)?
    /// `None`/`"full"` = full capture.
    /// ES: ¿captura PARCIAL (una rebanada `minimal:<op>`, Fase 5 §A)?
    /// `None`/`"full"` = captura completa.
    pub fn is_partial(&self) -> bool {
        self.scope
            .as_deref()
            .is_some_and(|s| s.starts_with(MINIMAL_SCOPE_PREFIX))
    }

    /// JSON compacto (formato de disco).
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// JSON con sangría (legible; mismo esquema).
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Carga un snapshot desde JSON. `schema_version` desconocido se acepta
    /// tal cual: quién decide qué hacer con él es el restore/diff (3.2/3.4).
    pub fn from_json(s: &str) -> Result<Snapshot, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// Tiempos por sección de [`capture`] (Fase 0 del plan de rendimiento):
/// ms de wall de cada tramo de lecturas, más los conteos que explican el
/// coste (canales, grupos, ámbito de clientes, pares canal-cliente). Se
/// publica como UNA línea `tracing` (target `perf`, nivel `info`) al
/// terminar la captura; los ms del total incluyen todo.
#[derive(Debug, Default, Clone, Copy)]
pub struct CaptureTimings {
    /// ms de `server_info`.
    pub server_info_ms: u64,
    /// ms del árbol de canales + permisos por canal (N + 1 comandos).
    pub channels_ms: u64,
    /// ms de los grupos de servidor: permisos + miembros (2 por grupo).
    pub server_groups_ms: u64,
    /// ms de los grupos de canal: permisos (1 por grupo).
    pub channel_groups_ms: u64,
    /// ms de las asignaciones de grupo de canal.
    pub assignments_ms: u64,
    /// ms de clientes conectados + enriquecido del ámbito (clientdbinfo).
    pub scope_ms: u64,
    /// ms de los permisos directos por cliente del ámbito.
    pub client_perms_ms: u64,
    /// ms de los permisos canal-cliente (pares).
    pub channel_client_pairs_ms: u64,
    /// Canales capturados.
    pub channels: u64,
    /// Grupos de servidor capturados.
    pub server_groups: u64,
    /// Grupos de canal capturados.
    pub channel_groups: u64,
    /// Clientes del ámbito (conectados ∪ miembros ∪ asignaciones).
    pub scope_clients: u64,
    /// Pares (canal, cliente) consultados.
    pub pairs: u64,
}

impl CaptureTimings {
    /// ms redondeados de un tramo.
    fn ms(d: std::time::Duration) -> u64 {
        (d.as_micros() + 500) as u64 / 1000
    }
}

/// Captura el estado completo del servidor (tarea 3.1). Tolerante al 1281
/// (`TsError::Empty`) en TODAS las lecturas —no tener permisos asignados es
/// el caso normal—; cualquier otro error se propaga.
///
/// Fase 0 del plan de rendimiento: mide cada sección ([`CaptureTimings`]) y
/// al terminar publica la línea `capture_sections` con los ms y conteos.
pub async fn capture(api: &impl SnapshotSource) -> Result<Snapshot, ApiError> {
    let total = std::time::Instant::now();
    let mut t = CaptureTimings::default();

    let section = std::time::Instant::now();
    let server = api.server_info().await?;
    t.server_info_ms = CaptureTimings::ms(section.elapsed());

    // Nivel 3: árbol de canales + permisos por canal.
    let section = std::time::Instant::now();
    let mut channels: Vec<ChannelSnapshot> = Vec::new();
    let mut raw_channels = match api.channels().await {
        Ok(c) => c,
        Err(e) if is_empty_result(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    raw_channels.sort_by_key(|c| c.cid);
    for ch in raw_channels {
        let perms = perms_or_empty(api, &PermTarget::Channel { cid: ch.cid }).await?;
        let mut props = ch.props;
        // REGLA CRÍTICA: la contraseña nunca se puede leer; se fuerza a None
        // antes de persistir para que ninguna implementación pueda colarla.
        props.password = None;
        channels.push(ChannelSnapshot {
            cid: ch.cid,
            parent: ch.parent,
            order: ch.order,
            name: ch.name,
            props,
            perms,
        });
    }
    t.channels_ms = CaptureTimings::ms(section.elapsed());
    t.channels = u64::try_from(channels.len()).unwrap_or(u64::MAX);

    // Nivel 1: grupos de servidor con permisos y miembros.
    let section = std::time::Instant::now();
    let mut server_groups = Vec::new();
    let mut group_members_raw: Vec<ClientRef> = Vec::new();
    for g in api.server_groups().await? {
        let perms = perms_or_empty(api, &PermTarget::ServerGroup { sgid: g.id }).await?;
        let members = match api.group_members(g.id).await {
            Ok(m) => m,
            Err(e) if is_empty_result(&e) => Vec::new(),
            Err(e) => return Err(e),
        };
        group_members_raw.extend(members.iter().cloned());
        server_groups.push(GroupSnapshot {
            id: g.id,
            name: g.name,
            type_: g.type_,
            perms,
            members: members.into_iter().map(member_of).collect(),
        });
    }
    t.server_groups_ms = CaptureTimings::ms(section.elapsed());
    t.server_groups = u64::try_from(server_groups.len()).unwrap_or(u64::MAX);

    // Nivel 4: grupos de canal con permisos (miembros → assignments).
    let section = std::time::Instant::now();
    let mut channel_groups = Vec::new();
    for g in api.channel_groups().await? {
        let perms = perms_or_empty(api, &PermTarget::ChannelGroup { cgid: g.id }).await?;
        channel_groups.push(GroupSnapshot {
            id: g.id,
            name: g.name,
            type_: g.type_,
            perms,
            members: Vec::new(),
        });
    }
    t.channel_groups_ms = CaptureTimings::ms(section.elapsed());
    t.channel_groups = u64::try_from(channel_groups.len()).unwrap_or(u64::MAX);

    // Asignaciones de grupo de canal (miembros reales del nivel 4).
    let section = std::time::Instant::now();
    let mut assignments = match api.channel_group_assignments().await {
        Ok(a) => a,
        Err(e) if is_empty_result(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    assignments.sort_by_key(|a| (a.cid, a.cgid, a.cldbid));
    t.assignments_ms = CaptureTimings::ms(section.elapsed());

    // Ámbito de clientes (heurística del doc del módulo): conectados ∪
    // miembros de grupos ∪ cldbids de asignaciones (enriquecidos con la base).
    let section = std::time::Instant::now();
    let connected = match api.clients().await {
        Ok(c) => c,
        Err(e) if is_empty_result(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    let mut scope: BTreeMap<u32, ClientRef> = BTreeMap::new();
    for c in &connected {
        scope.entry(c.cldbid).or_insert_with(|| c.clone());
    }
    for c in &group_members_raw {
        scope.entry(c.cldbid).or_insert_with(|| c.clone());
    }
    for a in &assignments {
        if !scope.contains_key(&a.cldbid)
            && let Some(c) = api.client_db_info(a.cldbid).await?
        {
            scope.insert(c.cldbid, c);
        }
    }
    t.scope_ms = CaptureTimings::ms(section.elapsed());
    t.scope_clients = u64::try_from(scope.len()).unwrap_or(u64::MAX);

    // Nivel 2: permisos directos por cliente del ámbito.
    let section = std::time::Instant::now();
    let mut client_perms = Vec::new();
    for c in scope.values() {
        let perms = perms_or_empty(api, &PermTarget::Client { cldbid: c.cldbid }).await?;
        if perms.is_empty() {
            continue; // 1281/empty: sin permisos directos → sin entrada
        }
        client_perms.push(ClientPerms {
            cldbid: c.cldbid,
            nickname: c.nickname.clone(),
            perms,
        });
    }
    t.client_perms_ms = CaptureTimings::ms(section.elapsed());

    // Nivel 5: pares (cid, cldbid) = asignaciones ∪ canal actual de conectados.
    let section = std::time::Instant::now();
    let mut pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
    for a in &assignments {
        pairs.insert((a.cid, a.cldbid));
    }
    for c in &connected {
        if let Some(cid) = c.channel {
            pairs.insert((cid, c.cldbid));
        }
    }
    let mut channel_client_perms = Vec::new();
    t.pairs = u64::try_from(pairs.len()).unwrap_or(u64::MAX);
    for (cid, cldbid) in pairs {
        let perms = perms_or_empty(api, &PermTarget::ChannelClient { cid, cldbid }).await?;
        if perms.is_empty() {
            continue; // 1281/empty: sin entrada
        }
        channel_client_perms.push(ChannelClientPerms { cid, cldbid, perms });
    }
    t.channel_client_pairs_ms = CaptureTimings::ms(section.elapsed());

    // Fase 0 del plan de rendimiento: UNA línea con el desglose completo
    // (target `perf`; la capa bot-edicion publica sus métricas con el mismo
    // target para poder filtrarlas juntas con RUST_LOG=perf=info).
    tracing::info!(
        target: "perf",
        total_ms = CaptureTimings::ms(total.elapsed()),
        server_info_ms = t.server_info_ms,
        channels_ms = t.channels_ms,
        server_groups_ms = t.server_groups_ms,
        channel_groups_ms = t.channel_groups_ms,
        assignments_ms = t.assignments_ms,
        scope_ms = t.scope_ms,
        client_perms_ms = t.client_perms_ms,
        channel_client_pairs_ms = t.channel_client_pairs_ms,
        channels = t.channels,
        server_groups = t.server_groups,
        channel_groups = t.channel_groups,
        scope_clients = t.scope_clients,
        pairs = t.pairs,
        "capture_sections"
    );

    Ok(Snapshot {
        schema_version: Snapshot::SCHEMA_VERSION,
        captured_at: unix_now(),
        server,
        // Histórico: la captura COMPLETA no escribe `scope` (el JSON de los
        // snapshots full es byte-idéntico al de antes de Fase 5 §A).
        scope: None,
        channels,
        server_groups,
        channel_groups,
        assignments,
        client_perms,
        channel_client_perms,
    })
}

/// ¿Es el error 1281/`TsError::Empty` (resultado vacío — caso normal)?
fn is_empty_result(e: &ApiError) -> bool {
    matches!(e, ApiError::Server(TsError::Empty { .. }))
}

// ------------------------------------------------ Fase 5 §A: scope ----

/// Prefijo de las etiquetas de captura PARCIAL ([`Snapshot::scope`]).
const MINIMAL_SCOPE_PREFIX: &str = "minimal:";

/// EN: what a destructive operation's AUTOMATIC pre-snapshot must capture
/// (performance plan Phase 5 §A). `Full` = the WHOLE server ([`capture`],
/// the historical behavior). Every other variant is a MINIMAL slice: just
/// enough to revert THAT operation via `snapshot_restore` (see
/// [`restore_target`]); `Snapshot::scope` records which slice. Identity
/// fields (names) come already resolved from the operation's plan so the
/// slice never re-resolves anything and the restore's diff can pair groups
/// by NAME (their stable key).
/// ES: lo que el pre-snapshot AUTOMÁTICO de una destructiva debe capturar
/// (plan de rendimiento Fase 5 §A). `Full` = el servidor ENTERO
/// ([`capture`], el comportamiento histórico). El resto son REBANADAS
/// mínimas: justo lo necesario para revertir ESA operación con
/// `snapshot_restore` (ver [`restore_target`]); `Snapshot::scope` documenta
/// cuál. Los campos de identidad (nombres) vienen ya resueltos del plan de
/// la op: la rebanada no re-resuelve nada y el diff del restore empareja
/// grupos por NOMBRE (su clave estable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureScope {
    /// Servidor entero ([`capture`]; `scope` queda `None` — histórico).
    Full,
    /// `group_remove_client`: miembros actuales + permisos del grupo →
    /// `server_groups[0]` (revertir = re-añadir la membresía quitada y
    /// reponer los permisos del grupo).
    GroupRemoveClient {
        /// Grupo afectado (sgid).
        sgid: u32,
        /// Nombre RESUELTO del grupo (clave de emparejamiento del diff).
        name: String,
    },
    /// `group_delete`: permisos + miembros del grupo → la sección de su kind
    /// (revertir = recrear el grupo con su contenido; el `type` se lee aquí
    /// porque `create_group` lo necesita). Los miembros de grupos de CANAL
    /// viven en `assignments` (por diseño) y NO se capturan.
    GroupDelete {
        kind: GroupKind,
        id: u32,
        name: String,
    },
    /// `perm_remove`: permisos ACTUALES del destino, FILTRADOS a los `names`
    /// que se van a quitar (revertir = reponer esos valores; el filtro es
    /// LOCAL — el `permlist` del destino ya trae todos).
    PermRemove {
        target: PermTarget,
        names: Vec<String>,
    },
    /// `channel_delete`: el subárbol del canal (props + permisos, hijos
    /// incluidos — el árbol `channels()` ya vive en el Book, así que los
    /// hijos son baratos: 1 `permlist` por canal).
    ChannelDelete { cid: u32 },
    /// `token_delete`: NADA reversible (los tokens son secretos de runtime
    /// que el snapshot JAMÁS captura) — `server_info` documenta el contexto;
    /// restaurarlo es un no-op.
    TokenDelete,
    /// `server_edit`: ajustes del servidor (`server_info`, 1 comando;
    /// revertir = reponer los valores viejos).
    ServerEdit,
}

impl CaptureScope {
    /// EN: scope label for [`Snapshot::scope`]: `"full"` or
    /// `"minimal:<op>"` (what [`restore_target`] reads to lift the slice).
    /// ES: etiqueta de ámbito para [`Snapshot::scope`]: `"full"` o
    /// `"minimal:<op>"` (la que lee [`restore_target`] para levantar la
    /// rebanada).
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            CaptureScope::Full => "full",
            CaptureScope::GroupRemoveClient { .. } => "minimal:group_remove_client",
            CaptureScope::GroupDelete { .. } => "minimal:group_delete",
            CaptureScope::PermRemove { .. } => "minimal:perm_remove",
            CaptureScope::ChannelDelete { .. } => "minimal:channel_delete",
            CaptureScope::TokenDelete => "minimal:token_delete",
            CaptureScope::ServerEdit => "minimal:server_edit",
        }
    }
}

/// EN: capture ONLY the slice needed to revert the operation of `scope`
/// (performance plan Phase 5 §A). Reuses [`capture`]'s section helpers and
/// its 1281 tolerance; [`Snapshot::scope`] records the slice. Never touches
/// the client-scope sections in bulk (`assignments` / `client_perms` /
/// `channel_client_perms`) unless the operation needs them.
/// ES: captura SOLO la rebanada necesaria para revertir la operación del
/// `scope` (plan de rendimiento Fase 5 §A). Reutiliza los helpers de sección
/// de [`capture`] y su tolerancia al 1281; [`Snapshot::scope`] documenta la
/// rebanada. Jamás toca en bloque las secciones de ámbito de clientes
/// (`assignments` / `client_perms` / `channel_client_perms`) salvo que la op
/// las necesite.
///
/// * `Full` → delega en [`capture`] (JSON idéntico al histórico).
/// * El resto: `server_info` (1 comando; campo requerido del esquema y
///   contexto del momento) + la sección de la rebanada. Una entidad que
///   desapareció a mitad de captura ⇒ [`ApiError::Inconsistent`]
///   (fail-closed: la destructiva NO se ejecuta sin su backup).
///
/// Comandos esperados por op: la tabla del doc del módulo.
pub async fn capture_scoped(
    api: &impl SnapshotSource,
    scope: &CaptureScope,
) -> Result<Snapshot, ApiError> {
    match scope {
        // Full: comportamiento histórico SIN tocar (mismos comandos, mismo
        // JSON — `scope` ausente).
        CaptureScope::Full => capture(api).await,
        CaptureScope::GroupRemoveClient { sgid, name } => {
            let mut snap = partial_base(api, scope.label()).await?;
            let perms = perms_or_empty(api, &PermTarget::ServerGroup { sgid: *sgid }).await?;
            let members = match api.group_members(*sgid).await {
                Ok(members) => members,
                Err(e) if is_empty_result(&e) => Vec::new(),
                Err(e) => return Err(e),
            };
            snap.server_groups.push(GroupSnapshot {
                id: *sgid,
                name: name.clone(),
                // La op no toca el type: `restore_target` conserva el vivo.
                type_: None,
                perms,
                members: members.into_iter().map(member_of).collect(),
            });
            scoped_done(scope.label());
            Ok(snap)
        }
        CaptureScope::GroupDelete { kind, id, name } => {
            let mut snap = partial_base(api, scope.label()).await?;
            // El type del grupo lo necesita el `create_group` del restore.
            let group = group_of(api, *kind, *id).await?;
            let perms = perms_or_empty(api, &group_target(*kind, *id)).await?;
            let members = match *kind {
                // Miembros de grupos de canal → assignments (por diseño).
                GroupKind::Channel => Vec::new(),
                GroupKind::Server => match api.group_members(*id).await {
                    Ok(members) => members,
                    Err(e) if is_empty_result(&e) => Vec::new(),
                    Err(e) => return Err(e),
                },
            };
            let entry = GroupSnapshot {
                id: *id,
                name: name.clone(),
                type_: group.type_,
                perms,
                members: members.into_iter().map(member_of).collect(),
            };
            match *kind {
                GroupKind::Server => snap.server_groups.push(entry),
                GroupKind::Channel => snap.channel_groups.push(entry),
            }
            scoped_done(scope.label());
            Ok(snap)
        }
        CaptureScope::PermRemove { target, names } => {
            let mut snap = partial_base(api, scope.label()).await?;
            // 1 comando: el permlist del destino trae TODOS sus permisos; el
            // filtro a `names` es local (0 comandos extra).
            let current = perms_or_empty(api, target).await?;
            let wanted: BTreeSet<String> = names.iter().map(|n| Catalog::normalize(n)).collect();
            let perms: Vec<PermEntry> = current
                .into_iter()
                .filter(|e| wanted.contains(&Catalog::normalize(&e.name)))
                .collect();
            match target {
                PermTarget::ServerGroup { sgid } => {
                    // Nombre resuelto con el grouplist (clave del diff).
                    let group = group_of(api, GroupKind::Server, *sgid).await?;
                    snap.server_groups.push(GroupSnapshot {
                        id: *sgid,
                        name: group.name,
                        type_: None,
                        perms,
                        members: Vec::new(),
                    });
                }
                PermTarget::ChannelGroup { cgid } => {
                    let group = group_of(api, GroupKind::Channel, *cgid).await?;
                    snap.channel_groups.push(GroupSnapshot {
                        id: *cgid,
                        name: group.name,
                        type_: None,
                        perms,
                        members: Vec::new(),
                    });
                }
                PermTarget::Channel { cid } => {
                    // Props/árbol del Book (0 comandos).
                    let channel = channel_of(api, *cid).await?;
                    snap.channels.push(channel_snapshot_of(&channel, perms));
                }
                PermTarget::Client { cldbid } => {
                    let nickname = nickname_of(api, *cldbid).await?;
                    snap.client_perms.push(ClientPerms {
                        cldbid: *cldbid,
                        nickname,
                        perms,
                    });
                }
                PermTarget::ChannelClient { cid, cldbid } => {
                    snap.channel_client_perms.push(ChannelClientPerms {
                        cid: *cid,
                        cldbid: *cldbid,
                        perms,
                    });
                }
            }
            scoped_done(scope.label());
            Ok(snap)
        }
        CaptureScope::ChannelDelete { cid } => {
            let mut snap = partial_base(api, scope.label()).await?;
            let channels = api.channels().await?; // Book: 0 comandos
            if !channels.iter().any(|c| c.cid == *cid) {
                return Err(vanished("channel", *cid));
            }
            // Subárbol (hijos incluidos: el árbol entero ya está en memoria).
            let mut subtree: BTreeSet<u32> = BTreeSet::from([*cid]);
            loop {
                let mut grew = false;
                for ch in &channels {
                    if let Some(parent) = ch.parent
                        && subtree.contains(&parent)
                        && subtree.insert(ch.cid)
                    {
                        grew = true;
                    }
                }
                if !grew {
                    break;
                }
            }
            let mut rows: Vec<&crate::model::Channel> = channels
                .iter()
                .filter(|c| subtree.contains(&c.cid))
                .collect();
            rows.sort_by_key(|c| c.cid);
            for ch in rows {
                let perms = perms_or_empty(api, &PermTarget::Channel { cid: ch.cid }).await?;
                snap.channels.push(channel_snapshot_of(ch, perms));
            }
            scoped_done(scope.label());
            Ok(snap)
        }
        // Nada reversible: los tokens NO se capturan (secretos de runtime);
        // server_info basta para documentar el contexto.
        CaptureScope::TokenDelete => {
            let snap = partial_base(api, scope.label()).await?;
            scoped_done(scope.label());
            Ok(snap)
        }
        // Ajustes del servidor: server_info ES la rebanada.
        CaptureScope::ServerEdit => {
            let snap = partial_base(api, scope.label()).await?;
            scoped_done(scope.label());
            Ok(snap)
        }
    }
}

/// Base de una captura PARCIAL: `server_info` (1 comando — campo requerido
/// del esquema y contexto del momento) + TODAS las secciones vacías + scope.
async fn partial_base(api: &impl SnapshotSource, label: &str) -> Result<Snapshot, ApiError> {
    let server = api.server_info().await?;
    Ok(Snapshot {
        schema_version: Snapshot::SCHEMA_VERSION,
        captured_at: unix_now(),
        server,
        scope: Some(label.to_owned()),
        channels: Vec::new(),
        server_groups: Vec::new(),
        channel_groups: Vec::new(),
        assignments: Vec::new(),
        client_perms: Vec::new(),
        channel_client_perms: Vec::new(),
    })
}

/// Línea `perf` de una rebanada (mismo target que `capture_sections`, para
/// filtrarlas juntas y medir el A/B de Fase 5).
fn scoped_done(label: &str) {
    tracing::info!(target: "perf", scope = label, "capture_scoped");
}

/// [`PermTarget`] de un grupo según su kind (mismo reparto que capture()).
fn group_target(kind: GroupKind, id: u32) -> PermTarget {
    match kind {
        GroupKind::Server => PermTarget::ServerGroup { sgid: id },
        GroupKind::Channel => PermTarget::ChannelGroup { cgid: id },
    }
}

/// Grupo por id con SU comando de lista (trae nombre + type; fail-closed si
/// desapareció a mitad de captura: la destructiva no se ejecuta sin backup).
async fn group_of(api: &impl SnapshotSource, kind: GroupKind, id: u32) -> Result<Group, ApiError> {
    let groups = match kind {
        GroupKind::Server => api.server_groups().await?,
        GroupKind::Channel => api.channel_groups().await?,
    };
    groups
        .into_iter()
        .find(|g| g.id == id)
        .ok_or_else(|| vanished("group", id))
}

/// Canal por cid desde el Book (0 comandos; fail-closed si desapareció).
async fn channel_of(
    api: &impl SnapshotSource,
    cid: u32,
) -> Result<crate::model::Channel, ApiError> {
    api.channels()
        .await?
        .into_iter()
        .find(|c| c.cid == cid)
        .ok_or_else(|| vanished("channel", cid))
}

/// Error fail-closed de entidad desaparecida a mitad de captura.
fn vanished(what: &str, id: u32) -> ApiError {
    ApiError::Inconsistent(format!(
        "capture_scoped: {what} id={id} vanished before the pre-snapshot (fail-closed: the \
         destructive operation will NOT run without its backup) / el {what} id={id} desapareció \
         antes del pre-snapshot (fail-closed: la destructiva NO se ejecuta sin su backup)"
    ))
}

/// [`crate::model::Channel`] → [`ChannelSnapshot`] con la REGLA CRÍTICA de
/// contraseñas (`password = None`, `password_set` real) y sus permisos.
fn channel_snapshot_of(ch: &crate::model::Channel, perms: Vec<PermEntry>) -> ChannelSnapshot {
    let mut props = ch.props.clone();
    props.password = None;
    ChannelSnapshot {
        cid: ch.cid,
        parent: ch.parent,
        order: ch.order,
        name: ch.name.clone(),
        props,
        perms,
    }
}

/// Nickname de un cliente: primero los CONECTADOS (Book, 0 comandos) y si
/// no, `client_db_info` (1 comando; sin fila → vacío: es sólo etiqueta del
/// diff/planner, igual que los `Changed` sin nickname).
async fn nickname_of(api: &impl SnapshotSource, cldbid: u32) -> Result<String, ApiError> {
    let connected = api.clients().await?;
    if let Some(c) = connected.iter().find(|c| c.cldbid == cldbid) {
        return Ok(c.nickname.clone());
    }
    Ok(api
        .client_db_info(cldbid)
        .await?
        .map(|c| c.nickname)
        .unwrap_or_default())
}

/// EN: compose the RESTORE target for a possibly-PARTIAL snapshot (Fase 5
/// §A). `snapshot_restore` works as `diff(current, target)` + plan; a plain
/// diff against a partial would see its empty sections as "everything
/// removed" (exact-restore semantics). This lifts the captured slice ON TOP
/// of the LIVE `current` so the diff sees ONLY that slice: restoring a
/// partial restores the slice and touches nothing else.
/// ES: compone el objetivo de RESTORE para un snapshot posiblemente PARCIAL
/// (Fase 5 §A). `snapshot_restore` funciona como `diff(current, objetivo)` +
/// plan; un diff directo contra un parcial vería sus secciones vacías como
/// «todo borrado» (semántica del restore exacto). Esto levanta la rebanada
/// capturada SOBRE el `current` VIVO para que el diff vea SOLO esa rebanada:
/// restaurar un parcial restaura la rebanada y no toca nada más.
///
/// * Objetivo FULL (`scope` ausente o sin prefijo `minimal:`) → se devuelve
///   TAL CUAL (semántica histórica del restore completo).
/// * `minimal:token_delete` → `current` (nada reversible: los tokens no se
///   capturan; el restore queda en no-op).
/// * Ámbito `minimal:` DESCONOCIDO → `current` + warn (conservador: jamás
///   destruye por una rebanada que no sabe interpretar).
/// * `minimal:group_remove_client` / `minimal:group_delete` → las entradas
///   de grupo del parcial SUSTITUYEN a las actuales (emparejadas por ID
///   primero — los nombres se duplican entre plantilla y normal —, nombre
///   como respaldo para un renombre posterior a la captura) o se AÑADEN si
///   ya no existen (grupo borrado ⇒ recrear). El `type` vivo se conserva
///   cuando la rebanada no lo trae.
/// * `minimal:perm_remove` → fusión a NIVEL DE PERMISO: los permisos
///   actuales NO capturados se conservan y los capturados se reponen (la
///   rebanada trae sólo los `names`; sustituir la entidad entera dropearía
///   el resto).
/// * `minimal:channel_delete` → el subárbol capturado se añade/sustituye
///   por cid (canal borrado ⇒ recrear; sus asignaciones de grupo de canal y
///   ocupantes NO son observables y quedan fuera, como en un restore full).
/// * `minimal:server_edit` → la sección `server` del parcial gana (reponer
///   los ajustes viejos); el resto de `current`.
#[must_use]
pub fn restore_target(current: &Snapshot, target: &Snapshot) -> Snapshot {
    // [`Snapshot::is_partial`] es la ÚNICA fuente de la regla «qué es un
    // parcial» (None/"full"/etiqueta no-minimal ⇒ objetivo completo, la
    // semántica histórica del restore).
    if !target.is_partial() {
        return target.clone();
    }
    // is_partial ⇒ Some("minimal:<op>"): el prefijo ya está verificado.
    let op = &target
        .scope
        .as_deref()
        .expect("is_partial garantiza Some(scope)")[MINIMAL_SCOPE_PREFIX.len()..];
    let mut lifted = current.clone();
    // El objetivo levantado conserva la identidad del parcial (scope y
    // captured_at): el diff los ignora, el preview los muestra.
    lifted.scope = target.scope.clone();
    lifted.captured_at = target.captured_at;
    match op {
        // Contexto puro: nada reversible.
        "token_delete" => {}
        "server_edit" => {
            lifted.server = target.server.clone();
        }
        "group_remove_client" | "group_delete" => {
            lifted.server_groups = overlay_groups(&current.server_groups, &target.server_groups);
            lifted.channel_groups = overlay_groups(&current.channel_groups, &target.channel_groups);
        }
        "perm_remove" => {
            lifted.server_groups = merge_group_perms(&current.server_groups, &target.server_groups);
            lifted.channel_groups =
                merge_group_perms(&current.channel_groups, &target.channel_groups);
            lifted.channels = merge_channel_perms(&current.channels, &target.channels);
            lifted.client_perms = merge_client_perms(&current.client_perms, &target.client_perms);
            lifted.channel_client_perms =
                merge_pair_perms(&current.channel_client_perms, &target.channel_client_perms);
        }
        "channel_delete" => {
            lifted.channels = overlay_channels(&current.channels, &target.channels);
        }
        other => {
            tracing::warn!(
                target: "perf",
                scope = other,
                "restore_target: unknown minimal scope; treated as context-only (no-op restore) \
                 / ámbito minimal desconocido; se trata como contexto (restore no-op)"
            );
        }
    }
    lifted
}

/// Sustituye/añade los grupos del parcial sobre los actuales. Emparejamiento
/// por ID primero (los nombres SE DUPLICAN entre plantilla y normal — p. ej.
/// dos "Server Admin" en el seed real), nombre sólo como red de respaldo (un
/// renombre posterior a la captura). El `type` del parcial gana; si no lo
/// trae, se conserva el vivo (evita un diff de ruido que el planner ignora).
fn overlay_groups(current: &[GroupSnapshot], partial: &[GroupSnapshot]) -> Vec<GroupSnapshot> {
    let mut out = current.to_vec();
    for p in partial {
        let idx = find_group(&out, p);
        let mut entry = p.clone();
        entry.type_ = entry.type_.or_else(|| idx.and_then(|i| out[i].type_));
        match idx {
            Some(i) => out[i] = entry,
            None => out.push(entry),
        }
    }
    out
}

/// Posición del grupo del parcial dentro de `groups`: por id primero, por
/// nombre como respaldo; `None` si no está (habría que añadirlo).
fn find_group(groups: &[GroupSnapshot], p: &GroupSnapshot) -> Option<usize> {
    groups
        .iter()
        .position(|c| c.id == p.id)
        .or_else(|| groups.iter().position(|c| c.name == p.name))
}

/// Fusiona los permisos de los grupos del parcial sobre los actuales, a
/// NIVEL DE PERMISO (semántica `perm_remove`): los actuales NO capturados
/// se conservan, los capturados se reponen; identidad (nombre/id/type) y
/// miembros quedan como los actuales. Grupo ausente hoy → se AÑADE el del
/// parcial (recrear con sus permisos). Emparejamiento id-primero (ver
/// [`overlay_groups`]).
fn merge_group_perms(current: &[GroupSnapshot], partial: &[GroupSnapshot]) -> Vec<GroupSnapshot> {
    let mut out = current.to_vec();
    for p in partial {
        let captured: BTreeSet<String> = p
            .perms
            .iter()
            .map(|e| Catalog::normalize(&e.name))
            .collect();
        match find_group(&out, p) {
            Some(i) => {
                let mut entry = out[i].clone();
                entry
                    .perms
                    .retain(|e| !captured.contains(&Catalog::normalize(&e.name)));
                entry.perms.extend(p.perms.iter().cloned());
                sort_perms(&mut entry.perms);
                out[i] = entry;
            }
            None => out.push(p.clone()),
        }
    }
    out
}

/// Igual que [`merge_group_perms`] para canales (emparejados por cid; las
/// props quedan como las actuales: la op no las tocó).
fn merge_channel_perms(
    current: &[ChannelSnapshot],
    partial: &[ChannelSnapshot],
) -> Vec<ChannelSnapshot> {
    let mut out = current.to_vec();
    for p in partial {
        let captured: BTreeSet<String> = p
            .perms
            .iter()
            .map(|e| Catalog::normalize(&e.name))
            .collect();
        match out.iter().position(|c| c.cid == p.cid) {
            Some(i) => {
                let mut entry = out[i].clone();
                entry
                    .perms
                    .retain(|e| !captured.contains(&Catalog::normalize(&e.name)));
                entry.perms.extend(p.perms.iter().cloned());
                sort_perms(&mut entry.perms);
                out[i] = entry;
            }
            None => out.push(p.clone()),
        }
    }
    out
}

/// Igual que [`merge_group_perms`] para permisos directos de cliente
/// (emparejados por cldbid; el nickname gana el actual).
fn merge_client_perms(current: &[ClientPerms], partial: &[ClientPerms]) -> Vec<ClientPerms> {
    let mut out = current.to_vec();
    for p in partial {
        let captured: BTreeSet<String> = p
            .perms
            .iter()
            .map(|e| Catalog::normalize(&e.name))
            .collect();
        match out.iter().position(|c| c.cldbid == p.cldbid) {
            Some(i) => {
                let mut entry = out[i].clone();
                entry
                    .perms
                    .retain(|e| !captured.contains(&Catalog::normalize(&e.name)));
                entry.perms.extend(p.perms.iter().cloned());
                sort_perms(&mut entry.perms);
                out[i] = entry;
            }
            None => out.push(p.clone()),
        }
    }
    out
}

/// Igual que [`merge_group_perms`] para pares canal-cliente (cid + cldbid).
fn merge_pair_perms(
    current: &[ChannelClientPerms],
    partial: &[ChannelClientPerms],
) -> Vec<ChannelClientPerms> {
    let mut out = current.to_vec();
    for p in partial {
        let captured: BTreeSet<String> = p
            .perms
            .iter()
            .map(|e| Catalog::normalize(&e.name))
            .collect();
        match out
            .iter()
            .position(|c| c.cid == p.cid && c.cldbid == p.cldbid)
        {
            Some(i) => {
                let mut entry = out[i].clone();
                entry
                    .perms
                    .retain(|e| !captured.contains(&Catalog::normalize(&e.name)));
                entry.perms.extend(p.perms.iter().cloned());
                sort_perms(&mut entry.perms);
                out[i] = entry;
            }
            None => out.push(p.clone()),
        }
    }
    out
}

/// Sustituye/añade los canales del parcial sobre los actuales (por cid:
/// subárbol completo con props + permisos).
fn overlay_channels(
    current: &[ChannelSnapshot],
    partial: &[ChannelSnapshot],
) -> Vec<ChannelSnapshot> {
    let mut out = current.to_vec();
    for p in partial {
        match out.iter().position(|c| c.cid == p.cid) {
            Some(i) => out[i] = p.clone(),
            None => out.push(p.clone()),
        }
    }
    out
}

/// EN: capture the CURRENT state of the slice a PARTIAL snapshot references
/// (performance plan v2, T1 — the cheap restore of a partial).
/// `snapshot_restore` works as `diff(current, restore_target(current,
/// partial))` + plan; when the TARGET is partial that diff only ever looks
/// at the partial's slice, so the "current" side needs ONLY the current
/// state of the entities the partial references — plus the channel
/// ANCESTORS the diff needs to resolve paths (channels pair by PATH and a
/// path only resolves INSIDE one capture). This is the lenient sibling of
/// [`capture_scoped`]: a vanished entity is EXPECTED here (that is why we
/// are restoring), so it is simply omitted instead of failing closed.
///
/// The result keeps the partial's own scope label: it is partial-SHAPED
/// (empty sections mean "not captured", never "the server is empty"), so
/// anything that later reads it (a diff, a restore) treats it as a slice.
/// The executor also uses this for the pre-snapshot of a partial restore
/// (`Executor::apply_scoped`): the "undo of the undo" needs just that
/// slice. Caveat: slice semantics cannot DELETE, so the undo is a no-op for
/// entities the restore re-created (re-run the original operation or
/// restore a FULL snapshot to undo those).
/// ES: captura el estado ACTUAL de la rebanada que referencia un snapshot
/// PARCIAL (plan de rendimiento v2, T1 — el restore barato de un parcial).
/// `snapshot_restore` funciona como `diff(current, restore_target(current,
/// parcial))` + plan; cuando el OBJETIVO es parcial ese diff sólo mira la
/// rebanada del parcial, así que el lado «current» necesita SOLO el estado
/// actual de las entidades que el parcial referencia — más los ANCESTROS de
/// canal que el diff necesita para resolver rutas (los canales se emparejan
/// por RUTA y una ruta sólo resuelve DENTRO de una captura). Es la hermana
/// LENIENTE de [`capture_scoped`]: una entidad desaparecida aquí es lo
/// ESPERADO (para eso se restaura), así que se omite en vez de fallar
/// cerrado.
///
/// El resultado conserva la MISMA etiqueta de scope del parcial: tiene
/// forma de parcial (las secciones vacías son «no capturado», jamás «el
/// servidor está vacío»), así que quien lo lea después (un diff, un
/// restore) lo trata como rebanada. El executor también la usa como
/// pre-snapshot del restore de un parcial (`Executor::apply_scoped`): el
/// «undo del undo» sólo necesita esa rebanada. Matiz: la semántica de
/// rebanada no sabe BORRAR, así que ese undo es un no-op para las entidades
/// que el restore recreó (para deshacerlas, repite la operación original o
/// restaura un snapshot FULL).
///
/// * Contrato: `partial` DEBE ser un parcial ([`Snapshot::is_partial`]);
///   los callers públicos lo garantizan (fail-safe a captura completa).
/// * Grupos: la fila actual por id primero, nombre de respaldo (mismo
///   emparejamiento que [`restore_target`]); desaparecido → se omite.
/// * Canales: las filas actuales de los cids del parcial (y de sus pares
///   canal-cliente) MÁS las cadenas de ancestros vivos (la VIVA y la
///   registrada en el parcial: el lifted del restore monta el row del
///   parcial y su ruta también debe resolver); desaparecido → se omite.
/// * `client_perms`/`channel_client_perms`: la fila actual; sin permisos →
///   sin fila (igual que [`capture`]).
pub async fn capture_restore_slice(
    api: &impl SnapshotSource,
    partial: &Snapshot,
) -> Result<Snapshot, ApiError> {
    // Misma base que capture_scoped: server_info (1 comando; campo requerido
    // del esquema y la rebanada de server_edit) + secciones vacías + scope.
    let mut snap = partial_base(api, partial.scope.as_deref().unwrap_or("full")).await?;

    // ---- Grupos de servidor: la fila ACTUAL o nada (leniente). ----
    if !partial.server_groups.is_empty() {
        let live = api.server_groups().await?;
        for g in &partial.server_groups {
            let Some(current) = find_live_group(&live, g.id, &g.name) else {
                continue; // desaparecido: para eso se restaura
            };
            let perms = perms_or_empty(api, &PermTarget::ServerGroup { sgid: current.id }).await?;
            let members = match api.group_members(current.id).await {
                Ok(members) => members,
                Err(e) if is_empty_result(&e) => Vec::new(),
                Err(e) => return Err(e),
            };
            snap.server_groups.push(GroupSnapshot {
                id: current.id,
                name: current.name.clone(),
                type_: current.type_,
                perms,
                members: members.into_iter().map(member_of).collect(),
            });
        }
    }

    // ---- Grupos de canal: igual, sin miembros (por diseño → assignments). ----
    if !partial.channel_groups.is_empty() {
        let live = api.channel_groups().await?;
        for g in &partial.channel_groups {
            let Some(current) = find_live_group(&live, g.id, &g.name) else {
                continue;
            };
            let perms = perms_or_empty(api, &PermTarget::ChannelGroup { cgid: current.id }).await?;
            snap.channel_groups.push(GroupSnapshot {
                id: current.id,
                name: current.name.clone(),
                type_: current.type_,
                perms,
                members: Vec::new(),
            });
        }
    }

    // ---- Canales: filas actuales de los cids del parcial (y de sus pares
    // canal-cliente) MÁS los ancestros vivos. ----
    if !partial.channels.is_empty() || !partial.channel_client_perms.is_empty() {
        let live = api.channels().await?; // Book: 0 comandos
        let live_parent = |cid: u32| live.iter().find(|c| c.cid == cid).and_then(|c| c.parent);
        let partial_parent = |cid: u32| {
            partial
                .channels
                .iter()
                .find(|c| c.cid == cid)
                .and_then(|c| c.parent)
        };
        let mut wanted: BTreeSet<u32> = partial.channels.iter().map(|c| c.cid).collect();
        for pair in &partial.channel_client_perms {
            wanted.insert(pair.cid);
        }
        // Expansión de ANCESTROS: por cada cid, la cadena del padre VIVO y
        // también la del padre registrado en el PARCIAL (restore_target monta
        // el row del parcial: su ruta debe resolver en el lifted), subiendo
        // hasta la raíz. `insert` repetido corta ciclos defensivos.
        let starts: Vec<u32> = wanted.iter().copied().collect();
        for cid in starts {
            for start in [live_parent(cid), partial_parent(cid)] {
                let mut cur = start;
                while let Some(p) = cur.filter(|p| *p != 0) {
                    if !wanted.insert(p) {
                        break;
                    }
                    cur = live_parent(p);
                }
            }
        }
        let mut rows: Vec<&crate::model::Channel> =
            live.iter().filter(|c| wanted.contains(&c.cid)).collect();
        rows.sort_by_key(|c| c.cid);
        for ch in rows {
            let perms = perms_or_empty(api, &PermTarget::Channel { cid: ch.cid }).await?;
            snap.channels.push(channel_snapshot_of(ch, perms));
        }
    }

    // ---- Permisos directos de cliente: la fila actual (sin perms → sin
    // fila, igual que capture()). ----
    for cp in &partial.client_perms {
        let perms = perms_or_empty(api, &PermTarget::Client { cldbid: cp.cldbid }).await?;
        if perms.is_empty() {
            continue;
        }
        let nickname = nickname_of(api, cp.cldbid).await?;
        snap.client_perms.push(ClientPerms {
            cldbid: cp.cldbid,
            nickname,
            perms,
        });
    }

    // ---- Pares canal-cliente: la fila actual (sin perms → sin fila). ----
    for pair in &partial.channel_client_perms {
        let perms = perms_or_empty(
            api,
            &PermTarget::ChannelClient {
                cid: pair.cid,
                cldbid: pair.cldbid,
            },
        )
        .await?;
        if perms.is_empty() {
            continue;
        }
        snap.channel_client_perms.push(ChannelClientPerms {
            cid: pair.cid,
            cldbid: pair.cldbid,
            perms,
        });
    }

    // Línea `perf` (mismo target que capture_sections/capture_scoped, para
    // filtrarlas juntas y medir el before/after de v2 T1).
    tracing::info!(
        target: "perf",
        scope = partial.scope.as_deref().unwrap_or("full"),
        "capture_restore_slice"
    );
    Ok(snap)
}

/// Grupo VIVO que corresponde a la entrada del parcial: por id primero, por
/// nombre de respaldo — el MISMO emparejamiento que [`restore_target`]
/// (find_group): un renombre tras la captura sigue encontrando el grupo por
/// id; un grupo borrado y recreado con otro id, por nombre. `None` =
/// desaparecido.
fn find_live_group<'a>(live: &'a [Group], id: u32, name: &str) -> Option<&'a Group> {
    live.iter()
        .find(|g| g.id == id)
        .or_else(|| live.iter().find(|g| g.name == name))
}

/// Permisos ordenados por nombre (determinismo de las fusiones, igual que
/// los devuelve el servidor).
fn sort_perms(perms: &mut [PermEntry]) {
    perms.sort_by(|a, b| a.name.cmp(&b.name));
}

/// Implementación del snapshot impl::FakeServer sin salir del archivo: apply_doc
#[async_trait::async_trait]
impl SnapshotSource for FakeServer {
    /// LIMITACIÓN del fake (doc del módulo): sólo clientes CONECTADOS — el
    /// estado se lee vía `ServerApi::clients()`, así que un miembro que sólo
    /// existe en la base de datos NO aparece. La implementación viva usará
    /// `servergroupclientlist sgid=` (membresías persistentes).
    async fn group_members(&self, sgid: u32) -> Result<Vec<ClientRef>, ApiError> {
        let mut members: Vec<ClientRef> = ServerApi::clients(self)
            .await?
            .into_iter()
            .filter(|c| c.server_groups.contains(&sgid))
            .collect();
        members.sort_by_key(|c| c.cldbid);
        Ok(members)
    }

    /// Derivada de los conectados (channel_group + channel). El real usa
    /// `channelgroupclientlist`.
    async fn channel_group_assignments(&self) -> Result<Vec<ChannelGroupAssignment>, ApiError> {
        let mut out = Vec::new();
        for c in ServerApi::clients(self).await? {
            if let (Some(cgid), Some(cid)) = (c.channel_group, c.channel) {
                out.push(ChannelGroupAssignment {
                    cid,
                    cgid,
                    cldbid: c.cldbid,
                });
            }
        }
        Ok(out)
    }
}

/// `permissions()` tolerando 1281 Empty (sin permisos asignados es normal);
/// otros errores se propagan.
async fn perms_or_empty(
    api: &impl SnapshotSource,
    target: &PermTarget,
) -> Result<Vec<PermEntry>, ApiError> {
    match api.permissions(target).await {
        Ok(perms) => Ok(perms),
        Err(ApiError::Server(TsError::Empty { .. })) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// [`ClientRef`] → [`MemberEntry`] (sólo los campos del listado de miembros).
fn member_of(c: ClientRef) -> MemberEntry {
    MemberEntry {
        cldbid: c.cldbid,
        uid: c.uid,
        nickname: c.nickname,
    }
}

/// Reloj del snapshot (std::time); reloj anterior a la época → 0.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::TokenEntry;
    use crate::model::{Channel, Group, GroupKind, PermValue};

    // ---- Ayudas de siembra ----

    fn entry_ex(name: &str, value: PermValue, negated: bool, skip: bool) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value,
            negated,
            skip,
        }
    }

    fn entry(name: &str, value: PermValue) -> PermEntry {
        entry_ex(name, value, false, false)
    }

    fn pi(name: &str, v: i64) -> PermEntry {
        entry(name, PermValue::Int(v))
    }

    /// Base de un PARCIAL hecho a mano (secciones vacías + scope).
    fn partial_snapshot(label: &str) -> Snapshot {
        Snapshot {
            schema_version: Snapshot::SCHEMA_VERSION,
            captured_at: 0,
            server: crate::api::ServerInfo {
                version: "1.5.6".into(),
                platform: "Linux".into(),
                name: "TeaSpeak Test Server".into(),
                welcome: String::new(),
                properties: BTreeMap::new(),
            },
            scope: Some(label.to_owned()),
            channels: Vec::new(),
            server_groups: Vec::new(),
            channel_groups: Vec::new(),
            assignments: Vec::new(),
            client_perms: Vec::new(),
            channel_client_perms: Vec::new(),
        }
    }

    /// Entradas con el `id` informativo descartado: el fake lo rellena al
    /// sembrar y el diff/planner lo ignoran (comparar sin él).
    fn sin_ids(perms: &[PermEntry]) -> Vec<PermEntry> {
        perms
            .iter()
            .map(|e| PermEntry {
                id: None,
                ..e.clone()
            })
            .collect()
    }

    /// Estado NO trivial: árbol de 4 canales (uno con contraseña), grupo de
    /// servidor con permisos (exclusivo TeaSpeak + negada + skip), grupo de
    /// canal con permiso, 3 clientes extra (una conectada con grupo de canal
    /// y contraseña en su canal, uno SÓLO en la base vía membresía —que el
    /// fake NO lista— y otro conectado con asignación).
    fn seeded() -> FakeServer {
        let s = FakeServer::new();

        let ch =
            |cid: u32, parent: Option<u32>, order: Option<u64>, name: &str, props: ChannelProps| {
                Channel {
                    cid,
                    parent,
                    order,
                    name: name.to_owned(),
                    props,
                }
            };
        // Raíz con dos hijos (uno con password_set) y un nieto; unicode.
        s.add_channel(ch(
            10,
            None,
            Some(0),
            "Lobby Ñ",
            ChannelProps {
                flag_permanent: Some(true),
                topic: Some("[mcp-test] tema".into()),
                ..ChannelProps::default()
            },
        ));
        s.add_channel(ch(
            11,
            Some(10),
            Some(0),
            "Privado 🔒",
            ChannelProps {
                flag_permanent: Some(true),
                password_set: Some(true),
                ..ChannelProps::default()
            },
        ));
        s.add_channel(ch(
            12,
            Some(10),
            Some(1),
            "Salón abierto",
            ChannelProps {
                flag_semi_permanent: Some(true),
                ..ChannelProps::default()
            },
        ));
        s.add_channel(ch(
            13,
            Some(12),
            None,
            "sub-canal",
            ChannelProps {
                flag_semi_permanent: Some(true),
                ..ChannelProps::default()
            },
        ));

        s.add_group(Group {
            kind: GroupKind::Server,
            id: 20,
            name: "[mcp-test] VIP".into(),
            type_: Some(1),
        });
        s.add_group(Group {
            kind: GroupKind::Channel,
            id: 21,
            name: "[mcp-test] Anfitrión".into(),
            type_: Some(1),
        });

        // Nivel 1: exclusivo TeaSpeak (caps H) + entrada con skip + negada.
        s.set_perms(
            PermTarget::ServerGroup { sgid: 20 },
            vec![
                entry("b_playlist_create", PermValue::Bool(true)),
                entry_ex("i_client_talk_power", PermValue::Int(25), false, true),
                entry_ex("b_client_query_create", PermValue::Bool(true), true, false),
            ],
        );
        // Nivel 4 y nivel 3 (en el canal con contraseña).
        s.set_perms(
            PermTarget::ChannelGroup { cgid: 21 },
            vec![pi("i_client_talk_power", 20)],
        );
        s.set_perms(
            PermTarget::Channel { cid: 11 },
            vec![pi("i_channel_needed_talk_power", 10)],
        );

        // Alicia: conectada, grupo 20, grupo de canal 21 en el canal 11.
        s.add_client(ClientRef {
            cldbid: 2,
            clid: Some(5),
            nickname: "Alicia".into(),
            uid: Some("uid==alicia".into()),
            server_groups: vec![20],
            channel_group: Some(21),
            channel: Some(11),
        });
        // Bob: SÓLO en la base (clid None) y miembro del grupo 20 — el fake
        // NO lo lista (limitación documentada); el real sí lo traería.
        s.add_client(ClientRef {
            cldbid: 3,
            clid: None,
            nickname: "Bob (sólo DB)".into(),
            uid: Some("uid==bob".into()),
            server_groups: vec![20],
            channel_group: None,
            channel: None,
        });
        // Carlos: conectado en el canal 12 con el grupo de canal 21.
        s.add_client(ClientRef {
            cldbid: 4,
            clid: Some(6),
            nickname: "Carlos".into(),
            uid: Some("uid==carlos".into()),
            server_groups: vec![],
            channel_group: Some(21),
            channel: Some(12),
        });

        // Nivel 2 (Alicia) y nivel 5 (Alicia en el canal 11 con contraseña).
        s.set_perms(
            PermTarget::Client { cldbid: 2 },
            vec![entry("b_video_screen", PermValue::Bool(true))],
        );
        s.set_perms(
            PermTarget::ChannelClient { cid: 11, cldbid: 2 },
            vec![pi("i_client_talk_power", 30)],
        );

        s
    }

    /// Mapa nombre → id real de la lista viva embebida (el fake rellena el
    /// campo `id` informativo al sembrar).
    async fn live_perm_ids(s: &FakeServer) -> BTreeMap<String, u32> {
        s.permission_list()
            .await
            .expect("permission_list")
            .into_iter()
            .map(|p| (p.name, p.id))
            .collect()
    }

    // ---- capture(): estructura completa ----

    #[tokio::test]
    async fn capture_full_state_structure() {
        let s = seeded();
        let snap = capture(&s).await.expect("capture");

        assert_eq!(snap.schema_version, Snapshot::SCHEMA_VERSION);
        assert_eq!(snap.schema_version, 1);
        assert!(snap.captured_at > 0, "captured_at del reloj real");
        assert_eq!(snap.server.version, "1.5.6");
        assert_eq!(snap.server.platform, "Linux");
        assert_eq!(snap.server.name, "TeaSpeak Test Server");

        let ids = live_perm_ids(&s).await;
        let with_ids = |mut v: Vec<PermEntry>| -> Vec<PermEntry> {
            for e in &mut v {
                e.id = ids.get(&e.name).copied();
            }
            v.sort_by(|a, b| a.name.cmp(&b.name));
            v
        };

        // Canales: default + 4 sembrados, ordenados por cid.
        let cids: Vec<u32> = snap.channels.iter().map(|c| c.cid).collect();
        assert_eq!(cids, vec![1, 10, 11, 12, 13]);

        let ch11 = snap.channels.iter().find(|c| c.cid == 11).expect("cid 11");
        assert_eq!(ch11.parent, Some(10));
        assert_eq!(ch11.order, Some(0));
        assert_eq!(ch11.name, "Privado 🔒");
        // REGLA CRÍTICA: contraseña nunca capturada; sólo el flag de lectura.
        assert_eq!(ch11.props.password, None);
        assert_eq!(ch11.props.password_set, Some(true));
        assert_eq!(
            ch11.perms,
            with_ids(vec![pi("i_channel_needed_talk_power", 10)])
        );

        // Nivel 1 exacto (round-trip de permisos, incl. negada/skip).
        let g20 = snap
            .server_groups
            .iter()
            .find(|g| g.id == 20)
            .expect("sgid 20");
        assert_eq!(g20.name, "[mcp-test] VIP");
        assert_eq!(g20.type_, Some(1));
        assert_eq!(
            g20.perms,
            with_ids(vec![
                entry("b_playlist_create", PermValue::Bool(true)), // exclusivo TeaSpeak
                entry_ex("i_client_talk_power", PermValue::Int(25), false, true),
                entry_ex("b_client_query_create", PermValue::Bool(true), true, false),
            ])
        );
        // Miembros: sólo la conectada. Bob (cldbid 3, sólo en base) NO está:
        // limitación documentada del fake.
        assert_eq!(
            g20.members,
            vec![MemberEntry {
                cldbid: 2,
                uid: Some("uid==alicia".into()),
                nickname: "Alicia".into(),
            }]
        );

        // Nivel 4: permisos exactos, miembros vacíos POR DISEÑO (→ assignments).
        let g21 = snap
            .channel_groups
            .iter()
            .find(|g| g.id == 21)
            .expect("cgid 21");
        assert_eq!(g21.perms, with_ids(vec![pi("i_client_talk_power", 20)]));
        assert!(g21.members.is_empty());

        // Asignaciones de grupo de canal (Alicia y Carlos).
        assert_eq!(
            snap.assignments,
            vec![
                ChannelGroupAssignment {
                    cid: 11,
                    cgid: 21,
                    cldbid: 2
                },
                ChannelGroupAssignment {
                    cid: 12,
                    cgid: 21,
                    cldbid: 4
                },
            ]
        );

        // Nivel 2: sólo Alicia tiene permisos directos. El caller (cldbid 1)
        // y Carlos quedan sin entrada (1281/empty → sin entrada); Bob está
        // fuera del ámbito por la limitación del fake.
        assert_eq!(
            snap.client_perms,
            vec![ClientPerms {
                cldbid: 2,
                nickname: "Alicia".into(),
                perms: with_ids(vec![entry("b_video_screen", PermValue::Bool(true))]),
            }]
        );

        // Nivel 5: pares = {(11,2), (12,4)} ∪ {(1,1), (11,2), (12,4)}; sólo
        // (11,2) tiene permisos asignados.
        assert_eq!(
            snap.channel_client_perms,
            vec![ChannelClientPerms {
                cid: 11,
                cldbid: 2,
                perms: with_ids(vec![pi("i_client_talk_power", 30)]),
            }]
        );
    }

    // ---- Servidor vacío: 1281 tolerado en todo + tokens NO capturados ----

    #[tokio::test]
    async fn capture_fresh_server_tolerates_empty_permlists() {
        let s = FakeServer::new();
        // Una privilege key sembrada NO debe entrar al snapshot (secreto de
        // runtime: caduca/consume; el snapshot sólo cubre estado persistente).
        s.add_token(TokenEntry {
            token: "faketoken-0001-sgid10".into(),
            kind: GroupKind::Server,
            group_id: 10,
            channel_id: None,
            description: "runtime secret".into(),
            created: None,
        });

        let snap = capture(&s).await.expect("capture sin error (todo 1281)");
        assert_eq!(snap.schema_version, Snapshot::SCHEMA_VERSION);
        assert!(snap.client_perms.is_empty());
        assert!(snap.channel_client_perms.is_empty());
        assert!(snap.assignments.is_empty());
        assert!(snap.channels.iter().all(|c| c.perms.is_empty()));
        assert!(snap.channel_groups.iter().all(|g| g.perms.is_empty()));
        // Nivel 1: el seed del fake deja permisos SOLO en sgid 9.
        let g9 = snap
            .server_groups
            .iter()
            .find(|g| g.id == 9)
            .expect("sgid 9");
        assert!(!g9.perms.is_empty());
        assert!(
            snap.server_groups
                .iter()
                .filter(|g| g.id != 9)
                .all(|g| g.perms.is_empty())
        );
        // Miembros: el caller (conectado) en sgid 9; el resto vacío.
        assert_eq!(g9.members.len(), 1);
        assert_eq!(g9.members[0].cldbid, s.caller_cldbid());

        let json = snap.to_json().expect("json");
        assert!(!json.contains("faketoken"), "los tokens no entran al JSON");
    }

    // ---- Limitaciones del SnapshotSource del fake (documentadas) ----

    #[tokio::test]
    async fn fake_snapshot_source_members_cover_connected_only() {
        let s = seeded();
        let members = s.group_members(20).await.expect("members");
        let ids: Vec<u32> = members.iter().map(|c| c.cldbid).collect();
        // LIMITACIÓN: Bob (cldbid 3, sólo en la base) NO aparece. La
        // implementación real (servergroupclientlist) sí lo traerá.
        assert_eq!(ids, vec![2]);

        // Grupo sin miembros conectados → vacío, NO error.
        assert!(
            s.group_members(11)
                .await
                .expect("grupo sin miembros es vacío")
                .is_empty()
        );

        // Asignaciones derivadas de los conectados (Alicia y Carlos).
        let assignments = s.channel_group_assignments().await.expect("assignments");
        assert_eq!(assignments.len(), 2);
    }

    // ---- Esquema JSON: claves en inglés y regla de contraseña ----

    #[tokio::test]
    async fn json_uses_english_schema_keys() {
        let snap = capture(&seeded()).await.expect("capture");
        let v: serde_json::Value =
            serde_json::from_str(&snap.to_json().expect("json")).expect("value");

        assert_eq!(v["schema_version"].as_u64(), Some(1));
        assert_eq!(v["captured_at"].as_u64(), Some(snap.captured_at));
        for key in [
            "server",
            "channels",
            "server_groups",
            "channel_groups",
            "assignments",
            "client_perms",
            "channel_client_perms",
        ] {
            assert!(v.get(key).is_some(), "falta la clave raíz {key}");
        }

        // Canal con contraseña: password_set=true y NUNCA la clave password.
        let ch = v["channels"]
            .as_array()
            .expect("channels array")
            .iter()
            .find(|c| c["cid"].as_u64() == Some(11))
            .expect("cid 11");
        assert_eq!(ch["props"]["password_set"], serde_json::Value::Bool(true));
        assert!(
            ch["props"].get("password").is_none(),
            "password NUNCA se serializa"
        );
        for key in ["cid", "parent", "order", "name", "props", "perms"] {
            assert!(ch.get(key).is_some(), "falta ChannelSnapshot.{key}");
        }

        // Forma de GroupSnapshot y MemberEntry.
        let g = v["server_groups"]
            .as_array()
            .expect("groups array")
            .iter()
            .find(|g| g["id"].as_u64() == Some(20))
            .expect("sgid 20");
        assert!(g["perms"].is_array());
        assert!(g["members"].is_array());
        let member = &g["members"][0];
        for key in ["cldbid", "uid", "nickname"] {
            assert!(member.get(key).is_some(), "falta MemberEntry.{key}");
        }

        // Forma de los permisos (los 5 niveles comparten PermEntry).
        let perm = &g["perms"][0];
        for key in ["name", "value", "negated", "skip"] {
            assert!(perm.get(key).is_some(), "falta PermEntry.{key}");
        }
    }

    // ---- Round-trip JSON sin pérdidas ----

    #[tokio::test]
    async fn json_roundtrip_is_lossless() {
        let snap = capture(&seeded()).await.expect("capture");

        let compact = snap.to_json().expect("compact");
        assert_eq!(Snapshot::from_json(&compact).expect("parse"), snap);

        let pretty = snap.to_json_pretty().expect("pretty");
        assert_eq!(Snapshot::from_json(&pretty).expect("parse pretty"), snap);
        assert_ne!(compact, pretty, "pretty lleva sangría");
    }

    // ---- Foto de regresión del esquema (insta sobre el JSON real) ----

    // Estado pequeño y determinista (seed del fake); captured_at fijado a 0
    // para que el reloj no entre en la foto: sólo un cambio de esquema (o de
    // contenido del seed) debe mover el .snap.
    #[tokio::test]
    async fn insta_schema_v1_is_pinned() {
        let mut snap = capture(&FakeServer::new()).await.expect("capture");
        snap.captured_at = 0;
        insta::assert_snapshot!("schema_v1", snap.to_json_pretty().expect("json"));
    }

    // ---- Fase 5 §A: capture_scoped (rebanadas por op) ----

    /// `Full` delega en `capture()`: mismo contenido y `scope` AUSENTE (el
    /// JSON de los snapshots full es byte-idéntico al histórico).
    #[tokio::test]
    async fn capture_scoped_full_delega_en_capture() {
        let s = seeded();
        let snap = capture_scoped(&s, &CaptureScope::Full).await.expect("scop");
        assert_eq!(snap.scope, None);
        assert_eq!(snap.channels.len(), 5, "default + 4 sembrados");
        assert!(!snap.server_groups.is_empty());
        assert!(!snap.client_perms.is_empty());
    }

    /// `GroupRemoveClient`: el grupo con permisos + miembros en
    /// `server_groups[0]`; TODO lo demás (incluidas las secciones masivas)
    /// vacío; `scope` = minimal:group_remove_client.
    #[tokio::test]
    async fn capture_scoped_group_remove_client() {
        let s = seeded();
        let snap = capture_scoped(
            &s,
            &CaptureScope::GroupRemoveClient {
                sgid: 20,
                name: "[mcp-test] VIP".to_owned(),
            },
        )
        .await
        .expect("scop");
        assert_eq!(snap.scope.as_deref(), Some("minimal:group_remove_client"));
        assert_eq!(snap.server.version, "1.5.6"); // contexto del momento
        assert_eq!(snap.server_groups.len(), 1);
        let g = &snap.server_groups[0];
        assert_eq!((g.id, g.name.as_str()), (20, "[mcp-test] VIP"));
        // Miembros actuales (limitación del fake: sólo conectados ⇒ Alicia;
        // Bob sólo-DB no aparece, el real sí lo traería).
        assert_eq!(
            g.members.iter().map(|m| m.cldbid).collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(g.perms.len(), 3, "los permisos del grupo van enteros");
        // Nada más se captura.
        assert!(snap.channels.is_empty());
        assert!(snap.channel_groups.is_empty());
        assert!(snap.assignments.is_empty());
        assert!(snap.client_perms.is_empty());
        assert!(snap.channel_client_perms.is_empty());
    }

    /// `GroupDelete` de un grupo de SERVIDOR: permisos + miembros + el
    /// `type` (lo necesita el `create_group` del restore); en canal, la
    /// sección de canal con miembros VACÍOS por diseño (→ assignments).
    #[tokio::test]
    async fn capture_scoped_group_delete() {
        let s = seeded();
        let server = capture_scoped(
            &s,
            &CaptureScope::GroupDelete {
                kind: GroupKind::Server,
                id: 20,
                name: "[mcp-test] VIP".to_owned(),
            },
        )
        .await
        .expect("scop server");
        assert_eq!(server.scope.as_deref(), Some("minimal:group_delete"));
        assert_eq!(server.server_groups.len(), 1);
        assert_eq!(server.server_groups[0].type_, Some(1));
        assert!(!server.server_groups[0].perms.is_empty());
        assert_eq!(
            server.server_groups[0]
                .members
                .iter()
                .map(|m| m.cldbid)
                .collect::<Vec<_>>(),
            vec![2]
        );
        assert!(server.channel_groups.is_empty());

        let channel = capture_scoped(
            &s,
            &CaptureScope::GroupDelete {
                kind: GroupKind::Channel,
                id: 21,
                name: "[mcp-test] Anfitrión".to_owned(),
            },
        )
        .await
        .expect("scop channel");
        assert_eq!(channel.channel_groups.len(), 1);
        assert_eq!(channel.channel_groups[0].id, 21);
        assert_eq!(channel.channel_groups[0].type_, Some(1));
        assert_eq!(
            sin_ids(&channel.channel_groups[0].perms),
            vec![pi("i_client_talk_power", 20)]
        );
        assert!(channel.channel_groups[0].members.is_empty());
        assert!(channel.server_groups.is_empty());
        // Grupo desaparecido a mitad de captura → fail-closed (la destructiva
        // NO se ejecuta sin su backup).
        let err = capture_scoped(
            &s,
            &CaptureScope::GroupDelete {
                kind: GroupKind::Server,
                id: 999,
                name: "vanished".to_owned(),
            },
        )
        .await
        .expect_err("fail-closed");
        assert!(matches!(err, ApiError::Inconsistent(_)), "err: {err}");
    }

    /// `PermRemove`: permisos ACTUALES del destino FILTRADOS a los `names`
    /// pedidos, en la sección que corresponde al target (5 niveles).
    #[tokio::test]
    async fn capture_scoped_perm_remove_por_target() {
        let s = seeded();
        // Grupo de servidor: sólo i_client_talk_power de los 3 sembrados; el
        // nombre se resuelve con el grouplist (clave del diff).
        let group = capture_scoped(
            &s,
            &CaptureScope::PermRemove {
                target: PermTarget::ServerGroup { sgid: 20 },
                names: vec!["i_client_talk_power".to_owned()],
            },
        )
        .await
        .expect("scop group");
        assert_eq!(group.scope.as_deref(), Some("minimal:perm_remove"));
        assert_eq!(group.server_groups.len(), 1);
        assert_eq!(group.server_groups[0].name, "[mcp-test] VIP");
        assert_eq!(
            sin_ids(&group.server_groups[0].perms),
            vec![entry_ex(
                "i_client_talk_power",
                PermValue::Int(25),
                false,
                true
            )]
        );

        // Canal: props del Book + permisos filtrados (regla de contraseñas).
        let channel = capture_scoped(
            &s,
            &CaptureScope::PermRemove {
                target: PermTarget::Channel { cid: 11 },
                names: vec!["i_channel_needed_talk_power".to_owned()],
            },
        )
        .await
        .expect("scop channel");
        assert_eq!(channel.channels.len(), 1);
        let ch = &channel.channels[0];
        assert_eq!(ch.cid, 11);
        assert_eq!(ch.name, "Privado 🔒");
        assert_eq!(ch.props.password, None, "REGLA CRÍTICA de contraseñas");
        assert_eq!(ch.props.password_set, Some(true));
        assert_eq!(
            sin_ids(&ch.perms),
            vec![pi("i_channel_needed_talk_power", 10)]
        );

        // Cliente: nickname (conectado ⇒ Book) + permisos filtrados.
        let client = capture_scoped(
            &s,
            &CaptureScope::PermRemove {
                target: PermTarget::Client { cldbid: 2 },
                names: vec!["b_video_screen".to_owned()],
            },
        )
        .await
        .expect("scop client");
        assert_eq!(client.client_perms.len(), 1);
        assert_eq!(client.client_perms[0].nickname, "Alicia");
        assert_eq!(
            sin_ids(&client.client_perms[0].perms),
            vec![entry("b_video_screen", PermValue::Bool(true))]
        );

        // Cliente-en-canal: el par con sus permisos filtrados.
        let pair = capture_scoped(
            &s,
            &CaptureScope::PermRemove {
                target: PermTarget::ChannelClient { cid: 11, cldbid: 2 },
                names: vec!["i_client_talk_power".to_owned()],
            },
        )
        .await
        .expect("scop pair");
        assert_eq!(pair.channel_client_perms.len(), 1);
        assert_eq!(pair.channel_client_perms[0].cid, 11);
        assert_eq!(pair.channel_client_perms[0].cldbid, 2);
        assert_eq!(
            sin_ids(&pair.channel_client_perms[0].perms),
            vec![pi("i_client_talk_power", 30)]
        );
    }

    /// `ChannelDelete`: el SUBÁRBOL del canal con props + permisos (hijos
    /// incluidos — el árbol ya está en el Book); cid desaparecido →
    /// fail-closed.
    #[tokio::test]
    async fn capture_scoped_channel_delete() {
        let s = seeded();
        let snap = capture_scoped(&s, &CaptureScope::ChannelDelete { cid: 12 })
            .await
            .expect("scop");
        assert_eq!(snap.scope.as_deref(), Some("minimal:channel_delete"));
        // Subárbol de 12 = {12, 13}; el hermano 11 y el padre 10 NO.
        assert_eq!(
            snap.channels.iter().map(|c| c.cid).collect::<Vec<_>>(),
            vec![12, 13]
        );
        assert_eq!(snap.channels[0].name, "Salón abierto");
        assert!(snap.channels.iter().all(|c| c.perms.is_empty()));

        // Subárbol RAÍZ: {10, 11, 12, 13} con los permisos del 11.
        let root = capture_scoped(&s, &CaptureScope::ChannelDelete { cid: 10 })
            .await
            .expect("scop raíz");
        assert_eq!(
            root.channels.iter().map(|c| c.cid).collect::<Vec<_>>(),
            vec![10, 11, 12, 13]
        );
        let ch11 = root.channels.iter().find(|c| c.cid == 11).expect("cid 11");
        assert_eq!(
            sin_ids(&ch11.perms),
            vec![pi("i_channel_needed_talk_power", 10)]
        );

        // cid desaparecido → Inconsistent (fail-closed).
        let err = capture_scoped(&s, &CaptureScope::ChannelDelete { cid: 999 })
            .await
            .expect_err("fail-closed");
        assert!(matches!(err, ApiError::Inconsistent(_)), "err: {err}");
    }

    /// `TokenDelete` y `ServerEdit`: SOLO `server_info` (contexto / la
    /// propia rebanada); nada más se captura.
    #[tokio::test]
    async fn capture_scoped_token_delete_y_server_edit() {
        let s = seeded();
        let token = capture_scoped(&s, &CaptureScope::TokenDelete)
            .await
            .expect("scop token");
        assert_eq!(token.scope.as_deref(), Some("minimal:token_delete"));
        assert_eq!(token.server.name, "TeaSpeak Test Server");
        assert!(token.channels.is_empty() && token.server_groups.is_empty());

        let edit = capture_scoped(&s, &CaptureScope::ServerEdit)
            .await
            .expect("scop edit");
        assert_eq!(edit.scope.as_deref(), Some("minimal:server_edit"));
        assert_eq!(
            edit.server.properties.get("virtualserver_maxclients"),
            Some(&"32".to_owned())
        );
        assert!(edit.channels.is_empty() && edit.server_groups.is_empty());
    }

    // ---- Fase 5 §A: serde del campo scope ----

    /// Round-trip del campo `scope` (con y sin la clave): el parcial viaja
    /// tal cual; el JSON VIEJO (sin la clave) carga con `scope = None`
    /// (retrocompatible).
    #[tokio::test]
    async fn scope_serde_roundtrip_con_y_sin_campo() {
        let s = seeded();
        let mut partial = capture_scoped(
            &s,
            &CaptureScope::GroupRemoveClient {
                sgid: 20,
                name: "[mcp-test] VIP".to_owned(),
            },
        )
        .await
        .expect("scop");
        partial.captured_at = 0; // determinista

        let json = partial.to_json().expect("json");
        assert!(json.contains("\"scope\":\"minimal:group_remove_client\""));
        assert_eq!(
            Snapshot::from_json(&json).expect("parse"),
            partial,
            "el campo scope viaja en el round-trip"
        );

        // SIN la clave (formato anterior a Fase 5 §A): scope = None, el
        // resto idéntico.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("value");
        value.as_object_mut().expect("objeto").remove("scope");
        let legacy = Snapshot::from_json(&value.to_string()).expect("parse legacy");
        assert_eq!(legacy.scope, None);
        assert_eq!(legacy.server_groups, partial.server_groups);
        assert_eq!(legacy.server, partial.server);
        assert!(!legacy.is_partial(), "el JSON legacy no es parcial");
    }

    // ---- Fase 5 §A: restore_target (levantar la rebanada) ----

    /// Objetivo FULL y ámbitos de sólo contexto: tal cual / current.
    #[tokio::test]
    async fn restore_target_full_y_contexto() {
        let s = seeded();
        let current = capture(&s).await.expect("current");
        let full = capture(&s).await.expect("full");

        // FULL (scope ausente): el objetivo se devuelve TAL CUAL.
        assert_eq!(restore_target(&current, &full), full);

        // token_delete: NADA reversible → current (con la identidad del
        // parcial: scope/captured_at).
        let mut token = full.clone();
        token.scope = Some("minimal:token_delete".to_owned());
        token.captured_at = 42;
        let mut expected = current.clone();
        expected.scope = token.scope.clone();
        expected.captured_at = token.captured_at;
        assert_eq!(restore_target(&current, &token), expected);

        // Ámbito minimal DESCONOCIDO: conservador → current (jamás destruye
        // por una rebanada que no sabe interpretar).
        let mut unknown = full.clone();
        unknown.scope = Some("minimal:future_op".to_owned());
        let mut expected = current.clone();
        expected.scope = unknown.scope.clone();
        assert_eq!(restore_target(&current, &unknown), expected);
    }

    /// `server_edit`: la sección `server` del parcial gana; el resto queda
    /// como el current (sólo ESA rebanada se restaura).
    #[tokio::test]
    async fn restore_target_server_edit_repone_ajustes() {
        let s = seeded();
        let mut current = capture(&s).await.expect("current");
        // Simula el post-op: el nombre cambió.
        current.server.name = "Nombre nuevo".to_owned();

        let mut target = capture(&s).await.expect("target");
        target.scope = Some("minimal:server_edit".to_owned());
        target.channels.clear(); // un parcial no trae canales

        let lifted = restore_target(&current, &target);
        assert_eq!(
            lifted.server.name, "TeaSpeak Test Server",
            "el ajuste viejo se repone"
        );
        assert_eq!(
            lifted.channels, current.channels,
            "el resto queda como el current"
        );
        assert_eq!(lifted.server_groups, current.server_groups);
    }

    /// `group_remove_client`: la membresía quitada vuelve; TODO lo demás
    /// queda como el current (grupos incluidos: el 9 del editor intacto).
    #[tokio::test]
    async fn restore_target_group_remove_client_repone_membresia() {
        let s = seeded();
        let partial = capture_scoped(
            &s,
            &CaptureScope::GroupRemoveClient {
                sgid: 20,
                name: "[mcp-test] VIP".to_owned(),
            },
        )
        .await
        .expect("parcial");

        // Simula el post-op: Alicia fuera del grupo 20.
        let mut current = capture(&s).await.expect("current");
        let g20 = current
            .server_groups
            .iter_mut()
            .find(|g| g.id == 20)
            .expect("grupo 20");
        g20.members.clear();

        let lifted = restore_target(&current, &partial);
        let g20 = lifted
            .server_groups
            .iter()
            .find(|g| g.id == 20)
            .expect("grupo 20");
        assert_eq!(
            g20.members.iter().map(|m| m.cldbid).collect::<Vec<_>>(),
            vec![2],
            "la membresía quitada vuelve"
        );
        // El type vivo se conserva (la rebanada no lo trae).
        assert_eq!(g20.type_, Some(1));
        // NADA más cambia: el resto de secciones queda como el current.
        assert_eq!(lifted.channels, current.channels);
        assert_eq!(lifted.channel_groups, current.channel_groups);
        assert_eq!(lifted.assignments, current.assignments);
        assert_eq!(lifted.client_perms, current.client_perms);
        assert_eq!(lifted.channel_client_perms, current.channel_client_perms);
    }

    /// `group_delete` de un grupo YA BORRADO: la rebanada lo AÑADE al
    /// objetivo (el restore lo recrea con permisos + miembros).
    #[tokio::test]
    async fn restore_target_group_delete_agnade_el_grupo_borrado() {
        let s = seeded();
        let partial = capture_scoped(
            &s,
            &CaptureScope::GroupDelete {
                kind: GroupKind::Server,
                id: 20,
                name: "[mcp-test] VIP".to_owned(),
            },
        )
        .await
        .expect("parcial");

        // Simula el post-op: el grupo 20 borrado.
        let mut current = capture(&s).await.expect("current");
        current.server_groups.retain(|g| g.id != 20);

        let lifted = restore_target(&current, &partial);
        assert!(
            lifted.server_groups.iter().any(|g| g.id == 20),
            "el grupo borrado vuelve al objetivo"
        );
        assert_eq!(lifted.server_groups.len(), current.server_groups.len() + 1);
        assert_eq!(lifted.channels, current.channels);
    }

    /// `perm_remove`: fusión a NIVEL DE PERMISO — los permisos actuales NO
    /// capturados se CONSERVAN y los capturados se REPONEN (sustituir la
    /// entidad entera dropearía el resto).
    #[tokio::test]
    async fn restore_target_perm_remove_fusiona_permisos() {
        let s = seeded();
        let partial = capture_scoped(
            &s,
            &CaptureScope::PermRemove {
                target: PermTarget::ServerGroup { sgid: 20 },
                names: vec!["i_client_talk_power".to_owned()],
            },
        )
        .await
        .expect("parcial");
        // La rebanada trae SOLO el permiso pedido (de los 3 del grupo).
        assert_eq!(
            sin_ids(&partial.server_groups[0].perms),
            vec![entry_ex(
                "i_client_talk_power",
                PermValue::Int(25),
                false,
                true
            )]
        );

        // Simula el post-op: el permiso quitado; los otros dos siguen ahí.
        let mut current = capture(&s).await.expect("current");
        let g20 = current
            .server_groups
            .iter_mut()
            .find(|g| g.id == 20)
            .expect("grupo 20");
        g20.perms.retain(|e| e.name != "i_client_talk_power");
        assert_eq!(g20.perms.len(), 2);

        let lifted = restore_target(&current, &partial);
        let g20 = lifted
            .server_groups
            .iter()
            .find(|g| g.id == 20)
            .expect("grupo 20");
        // Los NO capturados se conservan + el capturado repuesto.
        let mut names: Vec<&str> = g20.perms.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            vec![
                "b_client_query_create",
                "b_playlist_create",
                "i_client_talk_power"
            ]
        );
        assert!(
            g20.perms
                .iter()
                .any(|e| e.name == "i_client_talk_power" && e.skip),
            "el valor viejo (con skip) se repone"
        );
        // La identidad y los miembros quedan como el current (no capturados).
        assert_eq!(g20.name, "[mcp-test] VIP");
        assert_eq!(
            g20.members,
            current
                .server_groups
                .iter()
                .find(|g| g.id == 20)
                .unwrap()
                .members
        );
        assert_eq!(lifted.channels, current.channels);
    }

    // ---- v2 T1: capture_restore_slice (el current de un restore parcial) ----

    /// Un parcial con UN canal NO raíz: la rebanada trae la fila ACTUAL del
    /// canal MÁS la cadena de ANCESTROS (el diff empareja por ruta y la ruta
    /// sólo resuelve DENTRO de la captura — sin ancestros las filas se
    /// saltan). El hermano NO ancestro y las secciones ajenas quedan fuera.
    #[tokio::test]
    async fn capture_restore_slice_canal_agnade_ancestros_vivos() {
        let s = seeded();
        // Parcial de un channel_delete de cid 12 (subárbol {12, 13}).
        let mut partial = capture_scoped(&s, &CaptureScope::ChannelDelete { cid: 12 })
            .await
            .expect("parcial");
        partial.captured_at = 0;

        let slice = capture_restore_slice(&s, &partial).await.expect("slice");
        // La MISMA etiqueta del parcial: el resultado tiene forma de parcial.
        assert_eq!(slice.scope, partial.scope);
        assert_eq!(
            slice.scope.as_deref(),
            Some("minimal:channel_delete"),
            "la slice es parcial-forma, jamás full"
        );
        // Filas: {12, 13} del parcial ∪ ancestro vivo {10}. El hermano 11
        // NO es ancestro: fuera.
        assert_eq!(
            slice.channels.iter().map(|c| c.cid).collect::<Vec<_>>(),
            vec![10, 12, 13]
        );
        // Las rutas resuelven DENTRO de la slice (lo que el diff necesita).
        assert_eq!(
            crate::diff::channel_path(&slice, 12).as_deref(),
            Some("Lobby Ñ/Salón abierto")
        );
        assert_eq!(
            crate::diff::channel_path(&slice, 13).as_deref(),
            Some("Lobby Ñ/Salón abierto/sub-canal")
        );
        // Sólo la rebanada: nada de grupos ni secciones masivas.
        assert!(slice.server_groups.is_empty());
        assert!(slice.channel_groups.is_empty());
        assert!(slice.assignments.is_empty());
        assert!(slice.client_perms.is_empty());
        assert!(slice.channel_client_perms.is_empty());

        // Subárbol BORRADO (el caso normal del restore): las filas
        // desaparecidas se OMITEN (leniente) y quedan SOLO los ancestros.
        crate::api::ServerApi::delete_channel(&s, 12, true)
            .await
            .expect("borrar el subárbol");
        let slice = capture_restore_slice(&s, &partial)
            .await
            .expect("slice tras borrar");
        assert_eq!(
            slice.channels.iter().map(|c| c.cid).collect::<Vec<_>>(),
            vec![10],
            "12/13 desaparecidos: omitidos; el ancestro 10 queda (contexto de rutas)"
        );
    }

    /// Grupos: la fila ACTUAL (miembros, permisos y type vivos) cuando el
    /// grupo existe; OMITIDA cuando desapareció (leniente — para eso se
    /// restaura), JAMÁS error.
    #[tokio::test]
    async fn capture_restore_slice_grupo_presente_y_desaparecido() {
        let s = seeded();
        let partial = capture_scoped(
            &s,
            &CaptureScope::GroupRemoveClient {
                sgid: 20,
                name: "[mcp-test] VIP".to_owned(),
            },
        )
        .await
        .expect("parcial");

        // Presente: miembros (sólo conectados: Alicia), permisos enteros y
        // el type VIVO del grouplist (overlay_groups conserva el vivo).
        let slice = capture_restore_slice(&s, &partial).await.expect("slice");
        assert_eq!(slice.server_groups.len(), 1);
        let g = &slice.server_groups[0];
        assert_eq!((g.id, g.name.as_str()), (20, "[mcp-test] VIP"));
        assert_eq!(g.type_, Some(1), "el type vivo (lo conserva el overlay)");
        assert_eq!(
            g.members.iter().map(|m| m.cldbid).collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(g.perms.len(), 3, "los permisos actuales enteros");
        // Sólo la rebanada: canales y secciones masivas vacías.
        assert!(slice.channels.is_empty());
        assert!(slice.assignments.is_empty());

        // Desaparecido (group_delete): fila OMITIDA, sin error.
        crate::api::ServerApi::delete_group(&s, GroupKind::Server, 20, true)
            .await
            .expect("borrar el grupo");
        let slice = capture_restore_slice(&s, &partial)
            .await
            .expect("slice leniente");
        assert!(
            slice.server_groups.is_empty(),
            "el grupo borrado se omite (para eso se restaura)"
        );
    }

    /// `perm_remove` de un grupo: la slice trae la fila actual del grupo y
    /// `restore_target` fusiona a nivel de permiso — el diff repone SOLO el
    /// permiso capturado, igual que con current full (fidelidad T1).
    #[tokio::test]
    async fn capture_restore_slice_perm_remove_fusiona_igual_que_full() {
        let s = seeded();
        let partial = capture_scoped(
            &s,
            &CaptureScope::PermRemove {
                target: PermTarget::ServerGroup { sgid: 20 },
                names: vec!["i_client_talk_power".to_owned()],
            },
        )
        .await
        .expect("parcial");
        // Simula el post-op: el permiso quitado; los otros dos siguen.
        s.set_perms(
            PermTarget::ServerGroup { sgid: 20 },
            vec![
                entry("b_playlist_create", PermValue::Bool(true)),
                entry_ex("b_client_query_create", PermValue::Bool(true), true, false),
            ],
        );

        // Camino REBANADA: slice + restore_target + diff.
        let slice = capture_restore_slice(&s, &partial).await.expect("slice");
        let lifted = restore_target(&slice, &partial);
        let delta_scoped = crate::diff::diff(&slice, &lifted);

        // Camino FULL (histórico): capture + restore_target + diff.
        let current = capture(&s).await.expect("current full");
        let lifted_full = restore_target(&current, &partial);
        let delta_full = crate::diff::diff(&current, &lifted_full);

        // El diff de la rebanada == el del camino full (sólo el permiso).
        assert_eq!(
            delta_scoped.summary(),
            delta_full.summary(),
            "mismo diff con current de rebanada"
        );
        assert_eq!(delta_scoped.server_groups.len(), 1);
        assert_eq!(delta_full.server_groups.len(), 1);
    }

    /// `client_perms`/`channel_client_perms`: la fila actual del par
    /// referenciado; el canal del par entra (la ruta de la clave resuelve) y
    /// un cliente sin permisos hoy NO genera fila (igual que `capture`).
    #[tokio::test]
    async fn capture_restore_slice_cliente_y_par_con_canal() {
        let s = seeded();
        // Parcial hecho a mano de un perm_remove(ChannelClient{11,2}).
        let mut partial = partial_snapshot("minimal:perm_remove");
        partial.channel_client_perms.push(ChannelClientPerms {
            cid: 11,
            cldbid: 2,
            perms: vec![pi("i_client_talk_power", 30)],
        });
        partial.client_perms.push(ClientPerms {
            cldbid: 2,
            nickname: "Alicia".into(),
            perms: vec![entry("b_video_screen", PermValue::Bool(true))],
        });

        let slice = capture_restore_slice(&s, &partial).await.expect("slice");
        // El canal del par (11) y SUS ancestros (10) entran: sin ellos la
        // clave "{ruta}#cldbid" no resuelve y el diff saltaría la fila.
        assert_eq!(
            slice.channels.iter().map(|c| c.cid).collect::<Vec<_>>(),
            vec![10, 11]
        );
        assert_eq!(slice.client_perms.len(), 1);
        assert_eq!(slice.client_perms[0].cldbid, 2);
        assert_eq!(slice.client_perms[0].nickname, "Alicia");
        assert_eq!(slice.channel_client_perms.len(), 1);
        assert_eq!(
            (
                slice.channel_client_perms[0].cid,
                slice.channel_client_perms[0].cldbid
            ),
            (11, 2)
        );

        // Sin permisos hoy → sin fila (como capture()).
        s.set_perms(PermTarget::Client { cldbid: 2 }, vec![]);
        s.set_perms(PermTarget::ChannelClient { cid: 11, cldbid: 2 }, vec![]);
        let slice = capture_restore_slice(&s, &partial)
            .await
            .expect("slice vacía de perms");
        assert!(slice.client_perms.is_empty());
        assert!(slice.channel_client_perms.is_empty());
    }
}
