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

use std::collections::{BTreeMap, BTreeSet};

use bed_conn::error::TsError;

use crate::api::{ApiError, ServerApi, ServerInfo};
use crate::fake::FakeServer;
use crate::model::{ChannelProps, ClientRef, PermEntry, PermTarget};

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
}

impl Snapshot {
    /// Versión actual del esquema JSON.
    pub const SCHEMA_VERSION: u32 = 1;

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
}
