//! FakeServer (tarea 2.1): servidor TeaSpeak en memoria, fiel a los errores
//! y comportamientos REALES observados en `docs/capabilities.md` (0.4) y en
//! los fixtures de `crates/bed-conn/tests/fixtures/`.
//!
//! Punto clave: Fase 3/5 prueban sus guards/planners/tools contra este fake,
//! así que los errores NO son inventados — cada caso de fidelidad lleva el
//! id y el formato del cable:
//!
//! | Comportamiento | Error reproducido | Fuente |
//! |---|---|---|
//! | Operación sin el permiso requerido | 2568 `insufficient client permissions` + `failed_permid` = id REAL del permiso (tabla abajo) | fixture `error_2568_*` + caps I |
//! | Lectura sin resultados (`tokens` vacío, `client_db_find` sin match, token desconocido) | 1281 `sql empty result set` | caps C/E/F (reales) |
//! | `permissions` de un destino sin permisos asignados | lista VACÍA `Ok(vec![])` (el server manda 1281 y live lo mapea a vacío) | REAL 2.2 (live t11) |
//! | Reúso de una privilege key consumida | 3857 `TokenUseLimitReached` | fixture `error_3857_*` + caps E |
//! | `delete_channel` sobre el canal POR DEFECTO | 773 `can not delete default channel` | tabla TS3 vendida (`Errors.csv` 0x0305); caps no lo ejercitó (G1 lo prohíbe) |
//! | `delete_channel force=false` con hijos/ocupantes | 772 `channel not empty` | `Errors.csv` 0x0304 |
//! | cid inexistente (edit/move/delete/permisos de canal) | 768 `invalid channelID` | `Errors.csv` 0x0300 |
//! | cldbid inexistente en escrituras / `client_db_delete` | 512 `invalid clientID` | `Errors.csv` 0x0200 |
//! | sgid/cgid inexistente | 4864 `Invalid group id` | REAL 2.2 (live t11: `rename sgid=999999` → 4864, NO 2560) |
//! | Nombre de grupo duplicado (dentro de su kind) | 4865 `Group name is already in use` | REAL 2.2 (live t11; NO 1282) |
//! | Nombre de permiso desconocido en set/remove | 2562 `invalid permission ID` | `Errors.csv` 0x0a02 (inferido) |
//! | `delete_group force=false` con miembros | 2567 `group is not empty` | `Errors.csv` 0x0a07 (inferido) |
//! | Editar sin cambios efectivos (`channeledit`/`serveredit` vacíos) | 1283 `sql no modifications` | caps A (REAL: `error id=1283`) |
//! | Propiedad/clave desconocida en `server_edit` | 1538 `invalid parameter` + `extra_msg=<clave>` | caps E (REAL: patrón `extra_msg=action_type`) |
//! | Nombre de canal duplicado entre hermanos | 771 `channel name is already in use` | `Errors.csv` 0x0303 |
//! | `create_group`/`copy_group` con `type_=1` | añade SOLO `b_group_is_permanent=1` al grupo nuevo | caps B (REAL: permid 162 aparece tras `servergroupadd type=1`) |
//! | Miembros de un grupo borrado | pierden el sgid (re-resuelven al Guest) | caps B (REAL: `notifyclientupdated client_servergroups=11`) |
//! | `client_db_delete` de un miembro | sus filas de MEMBRESÍA sobreviven como zombis: el grupo sigue "no vacío" para `delete_group force=false` aunque `group_members` no liste a nadie (el cldbid ya no resuelve) | e2e Fase 7 (REAL: `servergroupdel` → 4867 "the target group isn't empty" con listado vacío); `force=1` sí lo borra |
//! | Key consumida | desaparece de `tokens()` | caps E (REAL: `tokenlist` → 1281 tras consumo/borrado) |
//!
//! Permisos del CALLER: el fake resuelve el permiso efectivo del autor de
//! la llamada (máximo entre sus grupos de servidor + sus permisos de
//! cliente, sin negados/skip) y cada escritura exige el permiso de su tabla
//! `op → permiso` (ver `REQUIRED` en cada método). Modelo simplificado del
//! sistema de poderes real: el server real comprueba cadenas de poderes en
//! orden definido (caps I: el guest falló en `i_channel_max_depth`=83 antes
//! de llegar a `b_channel_create_temporary`=92); el fake exige UN permiso
//! por operación, con el id real en `failed_permid`.
//!
//! `permission_list()` sirve la lista viva embebida con `include_str!` desde
//! `data/live/permissionlist_1.5.6_teaspeak.json` (359 entradas, sin
//! dependencia de ficheros en runtime).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use bed_conn::error::TsError;

use crate::api::{ApiError, PermOverviewRow, ServerApi, ServerInfo, TokenEntry};
use crate::model::{
    Channel, ChannelProps, ClientRef, Group, GroupKind, LivePermission, PermEntry, PermTarget,
    PermValue,
};

/// Lista viva embebida (tarea 0.4); ruta relativa a este fichero.
const PERMLIST_JSON: &str = include_str!("../../../data/live/permissionlist_1.5.6_teaspeak.json");

// ---- Formatos de error verificados en fixtures/caps ----

const MSG_EMPTY: &str = "sql empty result set";
const MSG_DENIED: &str = "insufficient client permissions";

const E_INVALID_CLIENT: u32 = 512; // Errors.csv 0x0200
const E_CHANNEL_NAME_INUSE: u32 = 771; // 0x0303
const E_CHANNEL_NOT_EMPTY: u32 = 772; // 0x0304
const E_DEFAULT_CHANNEL: u32 = 773; // 0x0305
const E_INVALID_CHANNEL: u32 = 768; // 0x0300
const E_NO_MODIFICATIONS: u32 = 1283; // 0x0503 — REAL en caps
const E_INVALID_PARAM: u32 = 1538; // 0x0602 — REAL en caps
const E_INVALID_GROUP: u32 = 4864; // REAL 2.2 (live t11): sgid/cgid inexistente
const E_GROUP_NAME_INUSE: u32 = 4865; // REAL 2.2 (live t11): nombre duplicado
const E_INVALID_PERM: u32 = 2562; // 0x0a02
const E_GROUP_NOT_EMPTY: u32 = 2567; // 0x0a07

// ---- Tabla op → permiso requerido (nombres; el id sale de la lista viva) ----

const P_CREATE_TEMPORARY: &str = "b_channel_create_temporary"; // id 92
const P_CREATE_PERMANENT: &str = "b_channel_create_permanent"; // id 90
const P_CREATE_SEMI_PERMANENT: &str = "b_channel_create_semi_permanent"; // id 91
const P_CHANNEL_MODIFY: &str = "i_channel_modify_power"; // id 129
const P_CHANNEL_DELETE: &str = "i_channel_delete_power"; // id 138
const P_SGROUP_CREATE: &str = "b_virtualserver_servergroup_create"; // id 173
const P_CGROUP_CREATE: &str = "b_virtualserver_channelgroup_create"; // id 174
const P_SGROUP_MODIFY: &str = "i_server_group_modify_power"; // id 175 — REAL: guest → 2568/175 (caps I)
const P_CGROUP_MODIFY: &str = "i_channel_group_modify_power"; // id 183
const P_SGROUP_DELETE: &str = "b_virtualserver_servergroup_delete"; // id 199
const P_CGROUP_DELETE: &str = "b_virtualserver_channelgroup_delete"; // id 200
const P_SGROUP_MEMBER_ADD: &str = "i_server_group_member_add_power"; // id 177
const P_SGROUP_MEMBER_REMOVE: &str = "i_server_group_member_remove_power"; // id 180
const P_CGROUP_MEMBER_ADD: &str = "i_group_member_add_power"; // id 191
const P_CLIENT_PERM_MODIFY: &str = "i_client_permission_modify_power"; // id 201
const P_CHANNEL_PERM_MODIFY: &str = "i_channel_permission_modify_power"; // id 85
const P_TOKEN_EDIT: &str = "b_virtualserver_token_edit_all"; // id 38
const P_TOKEN_DELETE: &str = "b_virtualserver_token_delete_all"; // id 40
const P_CLIENT_DB_DELETE: &str = "b_client_delete_dbproperties"; // id 329

/// Claves `serveredit` admitidas → su `b_virtualserver_modify_*` (ids reales
/// de la lista viva 1.5.6). Cualquier otra clave → 1538 + `extra_msg`.
///
/// Grupo por defecto: cada clave entra en sus DOS grafías — la del cable
/// (sin el segundo guión bajo, como `b_virtualserver_modify_default_*` de la
/// lista viva) y la de los docs TS3 (con él) — mapeando al MISMO permiso:
/// ambas formas son claves conocidas con el mismo gate, para que el
/// pipeline (validate → diff → planner → executor) funcione igual envíe la
/// grafía que envíe.
const SERVER_EDIT_KEYS: &[(&str, &str)] = &[
    ("virtualserver_name", "b_virtualserver_modify_name"), // 49
    (
        "virtualserver_welcomemessage",
        "b_virtualserver_modify_welcomemessage",
    ), // 50
    (
        "virtualserver_maxchannels",
        "b_virtualserver_modify_maxchannels",
    ), // 51
    (
        "virtualserver_maxclients",
        "b_virtualserver_modify_maxclients",
    ), // 52
    (
        "virtualserver_default_servergroup",
        "b_virtualserver_modify_default_servergroup",
    ), // 55
    (
        "virtualserver_default_server_group",
        "b_virtualserver_modify_default_servergroup",
    ), // 55 (grafía TS3-docs, mismo permiso)
    (
        "virtualserver_default_channelgroup",
        "b_virtualserver_modify_default_channelgroup",
    ), // 57
    (
        "virtualserver_default_channel_group",
        "b_virtualserver_modify_default_channelgroup",
    ), // 57 (grafía TS3-docs, mismo permiso)
    (
        "virtualserver_default_channeladmingroup",
        "b_virtualserver_modify_default_channeladmingroup",
    ), // 58
    (
        "virtualserver_default_channel_admin_group",
        "b_virtualserver_modify_default_channeladmingroup",
    ), // 58 (grafía TS3-docs, mismo permiso)
    (
        "virtualserver_hostmessage",
        "b_virtualserver_modify_hostmessage",
    ), // 64
    (
        "virtualserver_needed_identity_security_level",
        "b_virtualserver_modify_needed_identity_security_level",
    ), // 71
];

const PERM_PERMANENT: &str = "b_group_is_permanent"; // id 162 (1.5.6); auto en grupos type=1

/// Normaliza un nombre de permiso (D6): quita el U+0332 que viaja en modo
/// ts3 y recorta espacios.
fn norm_perm(name: &str) -> String {
    name.chars()
        .filter(|&c| c != '\u{332}')
        .collect::<String>()
        .trim()
        .to_owned()
}

fn srv(e: TsError) -> ApiError {
    ApiError::Server(e)
}

fn empty_result() -> ApiError {
    srv(TsError::Empty {
        msg: MSG_EMPTY.to_owned(),
    })
}

fn denied(failed_permid: u32) -> ApiError {
    srv(TsError::InsufficientPermissions {
        id: 2568,
        failed_permid: Some(failed_permid),
        msg: MSG_DENIED.to_owned(),
    })
}

fn cmd(id: u32, msg: &str) -> ApiError {
    srv(TsError::Command {
        id,
        msg: msg.to_owned(),
        extra_msg: None,
    })
}

fn cmd_extra(id: u32, msg: &str, extra: &str) -> ApiError {
    srv(TsError::Command {
        id,
        msg: msg.to_owned(),
        extra_msg: Some(extra.to_owned()),
    })
}

// Formatos de error del cable (tabla TS3 vendida; ver doc del módulo).
fn err_invalid_client() -> ApiError {
    cmd(E_INVALID_CLIENT, "invalid clientID")
}
fn err_invalid_channel() -> ApiError {
    cmd(E_INVALID_CHANNEL, "invalid channelID")
}
fn err_invalid_group() -> ApiError {
    // REAL 2.2 (live t11): `rename sgid=999999` → 4864 "Invalid group id"
    // (NO el 2560 de la tabla TS3 clásica).
    cmd(E_INVALID_GROUP, "Invalid group id")
}
fn err_group_name_in_use() -> ApiError {
    // REAL 2.2 (live t11): nombre duplicado → 4865 "Group name is already
    // in use" (NO 1282 "duplicate entry").
    cmd(E_GROUP_NAME_INUSE, "Group name is already in use")
}

#[derive(serde::Deserialize)]
struct RawPermList {
    #[serde(default)]
    permissions: Vec<RawPerm>,
}

#[derive(serde::Deserialize)]
struct RawPerm {
    name: String,
    id: u32,
    #[serde(default)]
    desc: Option<String>,
}

/// Token interno (el valor vive en [`TokenEntry`]; `used` NO existe en el
/// modelo porque una key consumida desaparece de `tokenlist` — el fake la
/// recuerda aparte para devolver 3857 en el reúso).
#[derive(Debug, Clone)]
struct FakeToken {
    entry: TokenEntry,
}

#[derive(Debug)]
struct Inner {
    version: String,
    platform: String,
    /// Propiedades `virtualserver_*` (incluye name/welcomemessage).
    props: BTreeMap<String, String>,
    next_cid: u32,
    /// TeaSpeak asigna sgid/cgid en un espacio compartido (caps: sgids 1–11,
    /// cgids 12–14; el siguiente id del fixture sería 15).
    next_group_id: u32,
    channels: BTreeMap<u32, Channel>,
    groups: HashMap<u32, Group>,
    perms: HashMap<PermTarget, Vec<PermEntry>>,
    clients: Vec<ClientRef>,
    /// Membresías ZOMBIS (sgid → cldbids) de clientes cuya fila de DB ya fue
    /// borrada: en el server REAL `clientdbdelete` NO arrastra las filas de
    /// membresía (e2e Fase 7) — el cldbid deja de resolver pero la fila
    /// queda. Se guardan aparte porque el modelo del fake lleva las
    /// membresías DENTRO de la fila del cliente; `delete_group` las cuenta
    /// como miembros para reproducir el "not empty" real.
    orphan_memberships: BTreeMap<u32, Vec<u32>>,
    /// cldbid del autor de la llamada (el EDITOR tras enrolar).
    caller: u32,
    tokens: Vec<FakeToken>,
    /// Keys ya consumidas: 2º uso → 3857 (REAL, caps E / 0.3).
    used_tokens: Vec<String>,
    token_seq: u64,
    /// Lista viva embebida (permname → id/desc).
    perm_list: Vec<LivePermission>,
}

impl Inner {
    fn perm_id(&self, name: &str) -> Option<u32> {
        let want = norm_perm(name);
        self.perm_list.iter().find(|p| p.name == want).map(|p| p.id)
    }

    fn known_perm(&self, name: &str) -> Result<String, ApiError> {
        let n = norm_perm(name);
        if self.perm_id(&n).is_some() {
            Ok(n)
        } else {
            Err(cmd_extra(E_INVALID_PERM, "invalid permission ID", &n))
        }
    }

    fn group(&self, kind: GroupKind, id: u32) -> Option<&Group> {
        self.groups.get(&id).filter(|g| g.kind == kind)
    }

    fn client(&self, cldbid: u32) -> Option<&ClientRef> {
        self.clients.iter().find(|c| c.cldbid == cldbid)
    }

    fn client_mut(&mut self, cldbid: u32) -> Option<&mut ClientRef> {
        self.clients.iter_mut().find(|c| c.cldbid == cldbid)
    }

    fn default_cid(&self) -> Option<u32> {
        self.channels
            .values()
            .find(|c| c.props.flag_default == Some(true))
            .map(|c| c.cid)
    }

    fn group_name_taken(&self, kind: GroupKind, name: &str, skip_id: Option<u32>) -> bool {
        self.groups
            .values()
            .any(|g| g.kind == kind && Some(g.id) != skip_id && g.name == name)
    }

    /// Nombre de canal duplicado entre HERMANOS (misma capa; simplificación
    /// documentada: TS3/TeaSpeak restringen por padre).
    fn channel_name_taken(&self, parent: Option<u32>, name: &str, skip_cid: Option<u32>) -> bool {
        self.channels
            .values()
            .any(|c| c.parent == parent && Some(c.cid) != skip_cid && c.name == name)
    }

    fn perms_of(&self, target: &PermTarget) -> Option<&Vec<PermEntry>> {
        self.perms.get(target)
    }

    fn upsert_perm(&mut self, target: PermTarget, mut entry: PermEntry) {
        entry.name = norm_perm(&entry.name);
        entry.id = entry.id.or_else(|| self.perm_id(&entry.name));
        let list = self.perms.entry(target).or_default();
        match list.iter_mut().find(|p| p.name == entry.name) {
            Some(stored) => *stored = entry,
            None => list.push(entry),
        }
    }

    fn remove_perm(&mut self, target: &PermTarget, name: &str) {
        if let Some(list) = self.perms.get_mut(target) {
            list.retain(|p| p.name != name);
            if list.is_empty() {
                self.perms.remove(target);
            }
        }
    }

    /// Grupos de servidor del caller (fuente única: su `ClientRef`).
    fn caller_groups(&self) -> Vec<u32> {
        self.client(self.caller)
            .map(|c| c.server_groups.clone())
            .unwrap_or_default()
    }

    /// Valor crudo efectivo del caller para un permiso: máximo entre sus
    /// grupos de servidor y sus permisos de cliente directos. Los
    /// negados/skip no se modelan (ver doc del módulo).
    fn caller_raw(&self, perm: &str) -> Option<i64> {
        let mut best: Option<i64> = None;
        let mut consider = |entries: Option<&Vec<PermEntry>>| {
            if let Some(list) = entries {
                for p in list {
                    if p.name == perm {
                        let v = p.value.raw();
                        best = Some(best.map_or(v, |b| b.max(v)));
                    }
                }
            }
        };
        for sgid in self.caller_groups() {
            consider(self.perms_of(&PermTarget::ServerGroup { sgid }));
        }
        consider(self.perms_of(&PermTarget::Client {
            cldbid: self.caller,
        }));
        best
    }

    fn caller_has(&self, perm: &str) -> bool {
        self.caller_raw(perm).is_some_and(|v| v > 0)
    }

    /// Gate del caller: sin el permiso → 2568 con el id REAL del permiso.
    fn require(&self, perm: &str) -> Result<(), ApiError> {
        if self.caller_has(perm) {
            return Ok(());
        }
        // Todos los nombres de la tabla existen en la lista viva; si no,
        // es un bug de la tabla y se surfacea como Inconsistent.
        let id = self
            .perm_id(perm)
            .ok_or_else(|| ApiError::Inconsistent(format!("unknown gate perm: {perm}")))?;
        Err(denied(id))
    }
}

/// Servidor TeaSpeak en memoria (implementación de [`ServerApi`]).
///
/// `Send + Sync + Clone` (clonar comparte el mismo estado vía `Arc`), pensado
/// para tests de Fase 3/5: se siembra con los mutadores [`FakeServer::add_channel`],
/// [`FakeServer::add_group`], [`FakeServer::set_perms`], [`FakeServer::add_client`],
/// [`FakeServer::set_caller`], [`FakeServer::add_token`] y se consume como
/// cualquier otra implementación de [`ServerApi`].
#[derive(Debug, Clone)]
pub struct FakeServer {
    inner: Arc<Mutex<Inner>>,
}

impl FakeServer {
    /// Siembra el estado del fixture real (caps/0.4):
    /// - canal por defecto `cid=1` "Default Channel" (`flag_default=true`);
    /// - grupos de servidor `1,2` (query), `3/4/5` (plantillas Server
    ///   Admin/Normal/Guest), `9/10/11` (normales Server Admin/Normal/Guest);
    /// - grupos de canal `6/7/8` (plantillas) y `12/13/14` (normales
    ///   Channel Admin/Operator/Guest);
    /// - caller `cldbid=1` (EDITOR) con el grupo Server Admin normal `9` y
    ///   sus permisos (el estado real tras enrolar con la privilege key);
    /// - sin tokens ni permisos extra; siguiente id de grupo: 15.
    pub fn new() -> Self {
        let perm_list = serde_json::from_str::<RawPermList>(PERMLIST_JSON)
            .expect("embedded permissionlist parses")
            .permissions
            .into_iter()
            .map(|p| LivePermission {
                name: p.name,
                id: p.id,
                desc: p.desc,
            })
            .collect::<Vec<_>>();

        let mut props = BTreeMap::new();
        props.insert(
            "virtualserver_name".to_owned(),
            "TeaSpeak Test Server".to_owned(),
        );
        props.insert(
            "virtualserver_welcomemessage".to_owned(),
            "Welcome on another TeaSpeak server".to_owned(),
        );
        props.insert("virtualserver_maxclients".to_owned(), "32".to_owned());
        props.insert("virtualserver_clientsonline".to_owned(), "1".to_owned());
        props.insert("virtualserver_channelsonline".to_owned(), "1".to_owned());
        props.insert("virtualserver_flag_password".to_owned(), "0".to_owned());
        props.insert(
            "virtualserver_needed_identity_security_level".to_owned(),
            "8".to_owned(),
        );

        let mut channels = BTreeMap::new();
        channels.insert(
            1,
            Channel {
                cid: 1,
                parent: None,
                order: None,
                name: "Default Channel".to_owned(),
                props: ChannelProps {
                    flag_permanent: Some(true),
                    flag_default: Some(true),
                    ..ChannelProps::default()
                },
            },
        );

        let mut groups = HashMap::new();
        let mut put = |kind: GroupKind, id: u32, name: &str, type_: Option<u32>| {
            groups.insert(
                id,
                Group {
                    kind,
                    id,
                    name: name.to_owned(),
                    type_,
                },
            );
        };
        put(GroupKind::Server, 1, "Guest Server Query", Some(2));
        put(GroupKind::Server, 2, "Admin Server Query", Some(2));
        put(GroupKind::Server, 3, "Server Admin", Some(0));
        put(GroupKind::Server, 4, "Normal", Some(0));
        put(GroupKind::Server, 5, "Guest", Some(0));
        put(GroupKind::Server, 9, "Server Admin", Some(1));
        put(GroupKind::Server, 10, "Normal", Some(1));
        put(GroupKind::Server, 11, "Guest", Some(1));
        put(GroupKind::Channel, 6, "Channel Admin", Some(0));
        put(GroupKind::Channel, 7, "Operator", Some(0));
        put(GroupKind::Channel, 8, "Guest", Some(0));
        put(GroupKind::Channel, 12, "Channel Admin", Some(1));
        put(GroupKind::Channel, 13, "Operator", Some(1));
        put(GroupKind::Channel, 14, "Guest", Some(1));

        let mut perms = HashMap::new();
        perms.insert(
            PermTarget::ServerGroup { sgid: 9 },
            SERVER_ADMIN_PERMS
                .iter()
                .map(|(n, v)| pe(n, *v))
                .collect::<Vec<_>>(),
        );

        let caller = ClientRef {
            cldbid: 1,
            clid: Some(1),
            nickname: "Bot Edicion (EDITOR)".to_owned(),
            uid: Some("fakeuid_editor==".to_owned()),
            server_groups: vec![9],
            channel_group: None,
            channel: Some(1),
        };

        Self {
            inner: Arc::new(Mutex::new(Inner {
                version: "1.5.6".to_owned(),
                platform: "Linux".to_owned(),
                props,
                next_cid: 2,
                next_group_id: 15,
                channels,
                groups,
                perms,
                clients: vec![caller],
                orphan_memberships: BTreeMap::new(),
                caller: 1,
                tokens: Vec::new(),
                used_tokens: Vec::new(),
                token_seq: 0,
                perm_list,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // ---- API de siembra para tests (mutadores `&self`, comparten estado) ----

    /// Añade un canal tal cual (útil para montar árboles con ids fijos).
    pub fn add_channel(&self, channel: Channel) -> &Self {
        let mut st = self.lock();
        st.next_cid = st.next_cid.max(channel.cid + 1);
        st.channels.insert(channel.cid, channel);
        drop(st);
        self
    }

    /// Añade un grupo (con o sin permisos ya sembrados vía [`FakeServer::set_perms`]).
    pub fn add_group(&self, group: Group) -> &Self {
        let mut st = self.lock();
        st.next_group_id = st.next_group_id.max(group.id + 1);
        st.groups.insert(group.id, group);
        drop(st);
        self
    }

    /// Añade un cliente de la base (`clid: Some(_)` ⇒ conectado).
    pub fn add_client(&self, client: ClientRef) -> &Self {
        let mut st = self.lock();
        st.clients.push(client);
        drop(st);
        self
    }

    /// Siembra/reescribe los permisos ASIGNADOS de un destino (tal como los
    /// devolvería [`ServerApi::permissions`]).
    pub fn set_perms(&self, target: PermTarget, perms: Vec<PermEntry>) -> &Self {
        let mut st = self.lock();
        let mut cleaned = perms;
        for p in &mut cleaned {
            p.name = norm_perm(&p.name);
            p.id = p.id.or_else(|| st.perm_id(&p.name));
        }
        st.perms.insert(target, cleaned);
        drop(st);
        self
    }

    /// Cambia la identidad del caller (p. ej. grupos `[11]` = Guest para los
    /// tests negativos de 2568). Si el cldbid no existe, se crea conectado
    /// en el canal por defecto.
    pub fn set_caller(&self, cldbid: u32, server_groups: Vec<u32>) -> &Self {
        let mut st = self.lock();
        st.caller = cldbid;
        let default_cid = st.default_cid();
        match st.client_mut(cldbid) {
            Some(c) => c.server_groups = server_groups,
            None => st.clients.push(ClientRef {
                cldbid,
                clid: Some(cldbid),
                nickname: format!("Bot Edicion (caller {cldbid})"),
                uid: Some(format!("fakeuid_{cldbid}==")),
                server_groups,
                channel_group: None,
                channel: default_cid,
            }),
        }
        drop(st);
        self
    }

    /// Inserta una token ya hecha (para sembrar `tokens()` en tests).
    pub fn add_token(&self, entry: TokenEntry) -> &Self {
        let mut st = self.lock();
        st.tokens.push(FakeToken { entry });
        drop(st);
        self
    }

    /// Consume una privilege key como haría el cliente que se enrola
    /// (`privilegekeyuse`, REAL en caps E): asigna el grupo y la elimina.
    /// Reúso → 3857; token desconocida → 1281; cldbid desconocido → 512.
    pub fn use_token(&self, token: &str, cldbid: u32) -> Result<(), ApiError> {
        let mut st = self.lock();
        let idx = st.tokens.iter().position(|t| t.entry.token == token);
        let Some(idx) = idx else {
            return Err(if st.used_tokens.iter().any(|t| t == token) {
                srv(TsError::TokenUseLimitReached)
            } else {
                empty_result()
            });
        };
        let entry = st.tokens.remove(idx);
        st.used_tokens.push(entry.entry.token.clone());
        let (kind, group_id) = (entry.entry.kind, entry.entry.group_id);
        let Some(client) = st.client_mut(cldbid) else {
            return Err(err_invalid_client());
        };
        if kind == GroupKind::Server && !client.server_groups.contains(&group_id) {
            client.server_groups.push(group_id);
        }
        Ok(())
    }

    /// cldbid del caller actual (utilidad de tests).
    pub fn caller_cldbid(&self) -> u32 {
        self.lock().caller
    }

    /// cid del canal por defecto (utilidad de tests para G1).
    pub fn default_cid(&self) -> Option<u32> {
        self.lock().default_cid()
    }
}

impl Default for FakeServer {
    fn default() -> Self {
        Self::new()
    }
}

/// Entrada de permiso rápida (siembra y tests).
fn pe(name: &str, value: PermValue) -> PermEntry {
    PermEntry {
        name: norm_perm(name),
        id: None,
        value,
        negated: false,
        skip: false,
    }
}

/// Permiso booleano (`b_*` → `PermValue::Bool(true)`).
fn pb(name: &str) -> PermEntry {
    pe(name, PermValue::Bool(true))
}

/// El set de Server Admin normal (sgid 9) que deja operar al EDITOR: los
/// permisos de la tabla de gates con los valores típicos del fixture
/// (poderes 75, booleanos 1; caps: admin con i_client_talk_power=75).
const SERVER_ADMIN_PERMS: &[(&str, PermValue)] = &[
    (P_CREATE_TEMPORARY, PermValue::Bool(true)),
    (P_CREATE_PERMANENT, PermValue::Bool(true)),
    (P_CREATE_SEMI_PERMANENT, PermValue::Bool(true)),
    ("b_channel_create_child", PermValue::Bool(true)),
    (P_CHANNEL_MODIFY, PermValue::Int(75)),
    (P_CHANNEL_DELETE, PermValue::Int(75)),
    (P_SGROUP_CREATE, PermValue::Bool(true)),
    (P_CGROUP_CREATE, PermValue::Bool(true)),
    (P_SGROUP_DELETE, PermValue::Bool(true)),
    (P_CGROUP_DELETE, PermValue::Bool(true)),
    (P_SGROUP_MODIFY, PermValue::Int(75)),
    (P_CGROUP_MODIFY, PermValue::Int(75)),
    (P_SGROUP_MEMBER_ADD, PermValue::Int(75)),
    (P_SGROUP_MEMBER_REMOVE, PermValue::Int(75)),
    (P_CGROUP_MEMBER_ADD, PermValue::Int(75)),
    ("i_permission_modify_power", PermValue::Int(75)),
    ("b_permission_modify_power_ignore", PermValue::Bool(true)),
    (P_TOKEN_EDIT, PermValue::Bool(true)),
    (P_TOKEN_DELETE, PermValue::Bool(true)),
    (P_CLIENT_DB_DELETE, PermValue::Bool(true)),
    (P_CLIENT_PERM_MODIFY, PermValue::Int(75)),
    (P_CHANNEL_PERM_MODIFY, PermValue::Int(75)),
    ("b_virtualserver_modify_name", PermValue::Bool(true)),
    (
        "b_virtualserver_modify_welcomemessage",
        PermValue::Bool(true),
    ),
    ("b_virtualserver_modify_maxclients", PermValue::Bool(true)),
    (
        "b_virtualserver_modify_needed_identity_security_level",
        PermValue::Bool(true),
    ),
    ("i_client_talk_power", PermValue::Int(75)),
];

impl FakeServer {
    /// Tipo de canal pedido por las flags de `ChannelProps` → permiso de
    /// creación (`b_channel_create_*`, ids 90/91/92 en la lista viva).
    fn create_gate_perm(props: &ChannelProps) -> &'static str {
        if props.flag_permanent == Some(true) {
            P_CREATE_PERMANENT
        } else if props.flag_semi_permanent == Some(true) {
            P_CREATE_SEMI_PERMANENT
        } else {
            P_CREATE_TEMPORARY
        }
    }

    /// Gate por destino para set/remove de permisos. ServerGroup usa el
    /// poder de MODIFICAR el grupo (175) — es exactamente lo que falló en
    /// el server real: guest + `servergroupaddperm sgid=9` → 2568/175.
    fn perm_write_gate(kind: &PermTarget) -> &'static str {
        match kind {
            PermTarget::ServerGroup { .. } => P_SGROUP_MODIFY,
            PermTarget::ChannelGroup { .. } => P_CGROUP_MODIFY,
            PermTarget::Client { .. } => P_CLIENT_PERM_MODIFY,
            PermTarget::Channel { .. } | PermTarget::ChannelClient { .. } => P_CHANNEL_PERM_MODIFY,
        }
    }

    /// Existencia del destino para escrituras de permisos (ids reales:
    /// grupo 4864, canal 768, cliente 512).
    fn ensure_target_writable(st: &Inner, target: &PermTarget) -> Result<(), ApiError> {
        match target {
            PermTarget::ServerGroup { sgid } | PermTarget::ChannelGroup { cgid: sgid } => {
                if st.groups.contains_key(sgid) {
                    Ok(())
                } else {
                    Err(err_invalid_group())
                }
            }
            PermTarget::Channel { cid } => {
                if st.channels.contains_key(cid) {
                    Ok(())
                } else {
                    Err(err_invalid_channel())
                }
            }
            PermTarget::Client { cldbid } => {
                if st.client(*cldbid).is_some() {
                    Ok(())
                } else {
                    Err(err_invalid_client())
                }
            }
            PermTarget::ChannelClient { cid, cldbid } => {
                if !st.channels.contains_key(cid) {
                    Err(err_invalid_channel())
                } else if st.client(*cldbid).is_none() {
                    Err(err_invalid_client())
                } else {
                    Ok(())
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl ServerApi for FakeServer {
    // ---------------- Lecturas ----------------

    async fn channels(&self) -> Result<Vec<Channel>, ApiError> {
        let st = self.lock();
        Ok(st.channels.values().cloned().collect())
    }

    async fn channel_groups(&self) -> Result<Vec<Group>, ApiError> {
        let st = self.lock();
        let mut out: Vec<Group> = st
            .groups
            .values()
            .filter(|g| g.kind == GroupKind::Channel)
            .cloned()
            .collect();
        out.sort_by_key(|g| g.id);
        Ok(out)
    }

    async fn server_groups(&self) -> Result<Vec<Group>, ApiError> {
        let st = self.lock();
        let mut out: Vec<Group> = st
            .groups
            .values()
            .filter(|g| g.kind == GroupKind::Server)
            .cloned()
            .collect();
        out.sort_by_key(|g| g.id);
        Ok(out)
    }

    async fn clients(&self) -> Result<Vec<ClientRef>, ApiError> {
        let st = self.lock();
        Ok(st
            .clients
            .iter()
            .filter(|c| c.clid.is_some())
            .cloned()
            .collect())
    }

    async fn client_db_find(&self, query: &str, by_uid: bool) -> Result<Vec<ClientRef>, ApiError> {
        let st = self.lock();
        let q = query.trim();
        let found: Vec<ClientRef> = st
            .clients
            .iter()
            .filter(|c| match (by_uid, &c.uid) {
                (true, Some(uid)) => uid == q,
                (true, None) => false,
                (false, _) => c.nickname.to_lowercase().contains(&q.to_lowercase()),
            })
            .cloned()
            .collect();
        if found.is_empty() {
            Err(empty_result())
        } else {
            Ok(found)
        }
    }

    async fn client_db_info(&self, cldbid: u32) -> Result<Option<ClientRef>, ApiError> {
        let st = self.lock();
        Ok(st.client(cldbid).cloned())
    }

    /// Grupos REALES del cldbid: los de su fila viva + los ZOMBIS de
    /// `orphan_memberships` (el comando real los sigue viendo tras el
    /// `clientdbdelete` — F0 0.7 del spike `phase1-grant`, evidencia
    /// `notifyservergroupsbyclientid` con fila para un cldbid ya borrado).
    async fn server_groups_by_client(&self, cldbid: u32) -> Result<Vec<u32>, ApiError> {
        let st = self.lock();
        let mut out = st
            .client(cldbid)
            .map(|c| c.server_groups.clone())
            .unwrap_or_default();
        for (sgid, members) in &st.orphan_memberships {
            if members.contains(&cldbid) && !out.contains(sgid) {
                out.push(*sgid);
            }
        }
        out.sort_unstable();
        Ok(out)
    }

    async fn permissions(&self, target: &PermTarget) -> Result<Vec<PermEntry>, ApiError> {
        let st = self.lock();
        // Existencia del destino (formatos reales por familia).
        match target {
            PermTarget::ServerGroup { sgid } | PermTarget::ChannelGroup { cgid: sgid } => {
                if !st.groups.contains_key(sgid) {
                    return Err(err_invalid_group());
                }
            }
            PermTarget::Channel { cid } => {
                if !st.channels.contains_key(cid) {
                    return Err(err_invalid_channel());
                }
            }
            // La base de clientes responde "empty result set" también para
            // cldbids que nunca existieron (semántica SQL del server real).
            PermTarget::Client { .. } | PermTarget::ChannelClient { .. } => {}
        }
        // Sin permisos asignados → lista VACÍA (aligned with live behavior,
        // 2.2 t11: el server manda 1281 y `permissions` de live lo entrega
        // como Ok(vec![]); el fake ya no inventa el Empty).
        let mut out = st.perms_of(target).cloned().unwrap_or_default();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn permission_list(&self) -> Result<Vec<LivePermission>, ApiError> {
        Ok(self.lock().perm_list.clone())
    }

    async fn perm_overview(
        &self,
        cldbid: u32,
        cid: u32,
        perm_name: &str,
    ) -> Result<Vec<PermOverviewRow>, ApiError> {
        let st = self.lock();
        let name = st.known_perm(perm_name)?;
        let pid = st.perm_id(&name).unwrap_or_default();
        let Some(client) = st.client(cldbid) else {
            return Err(err_invalid_client());
        };
        if !st.channels.contains_key(&cid) {
            return Err(err_invalid_channel());
        }

        let mut rows: Vec<PermOverviewRow> = Vec::new();
        let mut push = |t: u32, id1: u32, id2: u32, entry: &PermEntry| {
            if entry.name == name {
                rows.push(PermOverviewRow {
                    t,
                    id1,
                    id2,
                    p: entry.id.unwrap_or(pid),
                    v: entry.value.raw(),
                    n: entry.negated,
                    s: entry.skip,
                    permname: Some(name.clone()),
                });
            }
        };

        // t=0: grupos de servidor del cliente.
        for sgid in &client.server_groups {
            if let Some(list) = st.perms_of(&PermTarget::ServerGroup { sgid: *sgid }) {
                for e in list {
                    push(0, *sgid, 0, e);
                }
            }
        }
        // t=1: permisos directos de cliente.
        if let Some(list) = st.perms_of(&PermTarget::Client { cldbid }) {
            for e in list {
                push(1, cldbid, 0, e);
            }
        }
        // t=2: permisos del canal.
        if let Some(list) = st.perms_of(&PermTarget::Channel { cid }) {
            for e in list {
                push(2, cid, 0, e);
            }
        }
        // t=3: grupo de canal DEL cliente en ese canal (id1=cid, id2=cgid —
        // así lo emite TeaSpeak 1.5.6, fixture permoverview.txt).
        if let Some(cgid) = client.channel_group
            && let Some(list) = st.perms_of(&PermTarget::ChannelGroup { cgid })
        {
            for e in list {
                push(3, cid, cgid, e);
            }
        }
        // t=4: cliente-en-canal.
        if let Some(list) = st.perms_of(&PermTarget::ChannelClient { cid, cldbid }) {
            for e in list {
                push(4, cid, cldbid, e);
            }
        }
        rows.sort_by_key(|r| (r.t, r.id1, r.id2, r.p));
        Ok(rows)
    }

    async fn tokens(&self) -> Result<Vec<TokenEntry>, ApiError> {
        let st = self.lock();
        if st.tokens.is_empty() {
            Err(empty_result())
        } else {
            Ok(st.tokens.iter().map(|t| t.entry.clone()).collect())
        }
    }

    async fn server_info(&self) -> Result<ServerInfo, ApiError> {
        let st = self.lock();
        Ok(ServerInfo {
            version: st.version.clone(),
            platform: st.platform.clone(),
            name: st
                .props
                .get("virtualserver_name")
                .cloned()
                .unwrap_or_default(),
            welcome: st
                .props
                .get("virtualserver_welcomemessage")
                .cloned()
                .unwrap_or_default(),
            properties: st.props.clone(),
        })
    }

    // ---------------- Escrituras ----------------

    async fn create_channel(
        &self,
        name: &str,
        parent: Option<u32>,
        props: &ChannelProps,
    ) -> Result<u32, ApiError> {
        let mut st = self.lock();
        if name.trim().is_empty() {
            return Err(ApiError::InvalidInput("channel name is empty".into()));
        }
        if let Some(p) = parent
            && !st.channels.contains_key(&p)
        {
            return Err(err_invalid_channel());
        }
        if st.channel_name_taken(parent, name, None) {
            return Err(cmd(E_CHANNEL_NAME_INUSE, "channel name is already in use"));
        }
        st.require(Self::create_gate_perm(props))?;

        let cid = st.next_cid;
        st.next_cid += 1;
        let mut stored = props.clone();
        stored.name = Some(name.to_owned());
        stored.password_set = props.password.as_ref().map(|_| true);
        st.channels.insert(
            cid,
            Channel {
                cid,
                parent,
                order: None,
                name: name.to_owned(),
                props: stored,
            },
        );
        Ok(cid)
    }

    async fn edit_channel(&self, cid: u32, props: &ChannelProps) -> Result<(), ApiError> {
        let mut st = self.lock();
        let Some(channel) = st.channels.get(&cid) else {
            return Err(err_invalid_channel());
        };
        st.require(P_CHANNEL_MODIFY)?;

        // Comando real con todo-None → 1283 "sql no modifications" (REAL caps).
        if *props == ChannelProps::default() {
            return Err(cmd(E_NO_MODIFICATIONS, "sql no modifications"));
        }
        if let Some(new_name) = &props.name
            && st.channel_name_taken(channel.parent, new_name, Some(cid))
        {
            return Err(cmd(E_CHANNEL_NAME_INUSE, "channel name is already in use"));
        }

        let channel = st.channels.get_mut(&cid).expect("checked above");
        if let Some(v) = &props.name {
            channel.name = v.clone();
            channel.props.name = Some(v.clone());
        }
        macro_rules! copy_opt {
            ($field:ident) => {
                if let Some(v) = &props.$field {
                    channel.props.$field = Some(v.clone());
                }
            };
        }
        copy_opt!(topic);
        copy_opt!(description);
        copy_opt!(codec);
        copy_opt!(codec_quality);
        copy_opt!(max_clients);
        copy_opt!(max_family_clients);
        copy_opt!(flag_permanent);
        copy_opt!(flag_semi_permanent);
        copy_opt!(needed_talk_power);
        copy_opt!(password_set);
        // flag_default NO se escribe (G1: sólo lectura en el modelo).
        // `password` es sólo escritura y no se puede leer: si llega, se
        // marca `password_set` (el server real nunca devuelve el valor).
        if props.password.is_some() {
            channel.props.password_set = Some(true);
        }
        Ok(())
    }

    async fn move_channel(
        &self,
        cid: u32,
        parent: Option<u32>,
        order: Option<u64>,
    ) -> Result<(), ApiError> {
        let mut st = self.lock();
        if !st.channels.contains_key(&cid) {
            return Err(err_invalid_channel());
        }
        if let Some(p) = parent
            && !st.channels.contains_key(&p)
        {
            return Err(err_invalid_channel());
        }
        st.require(P_CHANNEL_MODIFY)?;
        let channel = st.channels.get_mut(&cid).expect("checked above");
        channel.parent = parent;
        channel.order = order;
        Ok(())
    }

    async fn delete_channel(&self, cid: u32, force: bool) -> Result<(), ApiError> {
        let mut st = self.lock();
        if !st.channels.contains_key(&cid) {
            return Err(err_invalid_channel());
        }
        st.require(P_CHANNEL_DELETE)?;
        // El server RECHAZA borrar el canal por defecto (id 773 de la tabla
        // TS3; el fake lo modela porque G1 puede saltarse en tests que usan
        // FakeServer sin guards).
        if st.default_cid() == Some(cid) {
            return Err(cmd(E_DEFAULT_CHANNEL, "can not delete default channel"));
        }

        // Descendientes (force=true los borra también; REAL: caps A).
        let mut doomed: Vec<u32> = vec![cid];
        loop {
            let mut more: Vec<u32> = st
                .channels
                .values()
                .filter(|c| doomed.contains(&c.parent.unwrap_or(0)) && !doomed.contains(&c.cid))
                .map(|c| c.cid)
                .collect();
            if more.is_empty() {
                break;
            }
            doomed.append(&mut more);
        }
        if !force {
            let has_children = doomed.len() > 1;
            let has_clients = st
                .clients
                .iter()
                .any(|c| c.channel.is_some_and(|cc| doomed.contains(&cc)));
            if has_children || has_clients {
                return Err(cmd(E_CHANNEL_NOT_EMPTY, "channel not empty"));
            }
        }
        let default_cid = st.default_cid();
        for c in st.clients.iter_mut() {
            if c.channel.is_some_and(|cc| doomed.contains(&cc)) {
                c.channel = default_cid;
            }
        }
        let targets: Vec<PermTarget> = st
            .perms
            .keys()
            .filter(|t| match t {
                PermTarget::Channel { cid } => doomed.contains(cid),
                PermTarget::ChannelClient { cid, .. } => doomed.contains(cid),
                _ => false,
            })
            .cloned()
            .collect();
        for t in targets {
            st.perms.remove(&t);
        }
        for c in doomed {
            st.channels.remove(&c);
        }
        Ok(())
    }

    async fn create_group(
        &self,
        kind: GroupKind,
        name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError> {
        let mut st = self.lock();
        if name.trim().is_empty() {
            return Err(ApiError::InvalidInput("group name is empty".into()));
        }
        if st.group_name_taken(kind, name, None) {
            return Err(err_group_name_in_use());
        }
        st.require(match kind {
            GroupKind::Server => P_SGROUP_CREATE,
            GroupKind::Channel => P_CGROUP_CREATE,
        })?;
        let id = st.next_group_id;
        st.next_group_id += 1;
        let type_ = type_.unwrap_or(1);
        st.groups.insert(
            id,
            Group {
                kind,
                id,
                name: name.to_owned(),
                type_: Some(type_),
            },
        );
        // REAL (caps B/A): servergroupadd/channelgroupadd con type=1 deja en
        // el grupo nuevo EXACTAMENTE b_group_is_permanent=1.
        if type_ == 1 {
            st.upsert_perm(
                match kind {
                    GroupKind::Server => PermTarget::ServerGroup { sgid: id },
                    GroupKind::Channel => PermTarget::ChannelGroup { cgid: id },
                },
                pb(PERM_PERMANENT),
            );
        }
        Ok(id)
    }

    async fn rename_group(&self, kind: GroupKind, id: u32, name: &str) -> Result<(), ApiError> {
        let mut st = self.lock();
        if st.group(kind, id).is_none() {
            return Err(err_invalid_group());
        }
        if name.trim().is_empty() {
            return Err(ApiError::InvalidInput("group name is empty".into()));
        }
        if st.group_name_taken(kind, name, Some(id)) {
            return Err(err_group_name_in_use());
        }
        st.require(match kind {
            GroupKind::Server => P_SGROUP_MODIFY,
            GroupKind::Channel => P_CGROUP_MODIFY,
        })?;
        st.groups.get_mut(&id).expect("checked above").name = name.to_owned();
        Ok(())
    }

    async fn copy_group(
        &self,
        kind: GroupKind,
        src: u32,
        new_name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError> {
        let mut st = self.lock();
        let Some(src_group) = st.group(kind, src).cloned() else {
            return Err(err_invalid_group());
        };
        if new_name.trim().is_empty() {
            return Err(ApiError::InvalidInput("group name is empty".into()));
        }
        if st.group_name_taken(kind, new_name, None) {
            return Err(err_group_name_in_use());
        }
        st.require(match kind {
            GroupKind::Server => P_SGROUP_MODIFY,
            GroupKind::Channel => P_CGROUP_MODIFY,
        })?;
        let id = st.next_group_id;
        st.next_group_id += 1;
        let type_ = type_.or(src_group.type_);
        st.groups.insert(
            id,
            Group {
                kind,
                id,
                name: new_name.to_owned(),
                type_,
            },
        );
        // Copia los permisos asignados del origen (REAL: caps B, la copia
        // hereda la lista de permisos).
        let src_target = PermTarget::from_group(kind, src);
        let new_target = PermTarget::from_group(kind, id);
        if let Some(list) = st.perms_of(&src_target).cloned() {
            st.perms.insert(new_target, list);
        }
        // Grupos type=1 llevan b_group_is_permanent (REAL, caps B/A).
        if type_ == Some(1) {
            st.upsert_perm(PermTarget::from_group(kind, id), pb(PERM_PERMANENT));
        }
        Ok(id)
    }

    async fn delete_group(&self, kind: GroupKind, id: u32, force: bool) -> Result<(), ApiError> {
        let mut st = self.lock();
        if st.group(kind, id).is_none() {
            return Err(err_invalid_group());
        }
        st.require(match kind {
            GroupKind::Server => P_SGROUP_DELETE,
            GroupKind::Channel => P_CGROUP_DELETE,
        })?;
        let mut members: Vec<u32> = st
            .clients
            .iter()
            .filter(|c| kind == GroupKind::Server && c.server_groups.contains(&id))
            .map(|c| c.cldbid)
            .collect();
        // Zombis: membresías de clientes cuya fila de DB ya se borró (el
        // server real NO las arrastra — e2e Fase 7): cuentan para el "not
        // empty" igual que las vivas.
        if kind == GroupKind::Server {
            members.extend(st.orphan_memberships.get(&id).cloned().unwrap_or_default());
        }
        if !members.is_empty() && !force {
            return Err(cmd(E_GROUP_NOT_EMPTY, "group is not empty"));
        }
        // REAL (caps B): al borrar el grupo, los miembros re-resuelven sus
        // servergroups (notifyclientupdated client_servergroups=11).
        for cldbid in members {
            if let Some(c) = st.client_mut(cldbid) {
                c.server_groups.retain(|g| *g != id);
            }
        }
        // Las filas de membresía del grupo (vivas y zombis) se van CON el
        // grupo (force=1 del e2e borra el grupo zombi).
        st.orphan_memberships.remove(&id);
        st.groups.remove(&id);
        st.perms.remove(&PermTarget::from_group(kind, id));
        Ok(())
    }

    async fn set_server_group_member(
        &self,
        sgid: u32,
        cldbid: u32,
        member: bool,
    ) -> Result<(), ApiError> {
        let mut st = self.lock();
        if st.group(GroupKind::Server, sgid).is_none() {
            return Err(err_invalid_group());
        }
        if st.client(cldbid).is_none() {
            return Err(err_invalid_client());
        }
        st.require(if member {
            P_SGROUP_MEMBER_ADD
        } else {
            P_SGROUP_MEMBER_REMOVE
        })?;
        let Some(c) = st.client_mut(cldbid) else {
            return Err(err_invalid_client());
        };
        if member {
            if !c.server_groups.contains(&sgid) {
                c.server_groups.push(sgid);
            }
        } else {
            c.server_groups.retain(|g| *g != sgid);
        }
        Ok(())
    }

    async fn set_channel_group_of_client(
        &self,
        cgid: u32,
        cid: u32,
        cldbid: u32,
    ) -> Result<(), ApiError> {
        let mut st = self.lock();
        if st.group(GroupKind::Channel, cgid).is_none() {
            return Err(err_invalid_group());
        }
        if !st.channels.contains_key(&cid) {
            return Err(err_invalid_channel());
        }
        if st.client(cldbid).is_none() {
            return Err(err_invalid_client());
        }
        st.require(P_CGROUP_MEMBER_ADD)?;
        let Some(c) = st.client_mut(cldbid) else {
            return Err(err_invalid_client());
        };
        c.channel_group = Some(cgid);
        Ok(())
    }

    async fn set_permissions(
        &self,
        target: &PermTarget,
        perms: &[PermEntry],
    ) -> Result<(), ApiError> {
        let mut st = self.lock();
        // Validación ANTES del gate (el server valida params primero: 1538
        // llegó antes que 2568 en caps). Permiso desconocido → 2562.
        let mut normalized: Vec<PermEntry> = Vec::with_capacity(perms.len());
        for p in perms {
            let name = st.known_perm(&p.name)?;
            let mut e = p.clone();
            e.name = name;
            e.id = e.id.or_else(|| st.perm_id(&e.name));
            normalized.push(e);
        }
        Self::ensure_target_writable(&st, target)?;
        st.require(Self::perm_write_gate(target))?;
        if perms.is_empty() {
            return Ok(()); // lote vacío: no-op (sin 1283 — el comando no se envía)
        }
        let target = target.clone();
        for e in normalized {
            st.upsert_perm(target.clone(), e);
        }
        Ok(())
    }

    async fn remove_permissions(
        &self,
        target: &PermTarget,
        names: &[String],
    ) -> Result<(), ApiError> {
        let mut st = self.lock();
        let mut normalized: Vec<String> = Vec::with_capacity(names.len());
        for n in names {
            normalized.push(st.known_perm(n)?);
        }
        Self::ensure_target_writable(&st, target)?;
        st.require(Self::perm_write_gate(target))?;
        for name in normalized {
            st.remove_perm(target, &name);
        }
        Ok(())
    }

    async fn token_create(
        &self,
        kind: GroupKind,
        group_id: u32,
        description: &str,
    ) -> Result<String, ApiError> {
        let mut st = self.lock();
        // Los tokens de grupo de canal exigen tokenid2=cid y la firma del
        // trait no lo lleva (ver TokenEntry.channel_id).
        if kind != GroupKind::Server {
            return Err(ApiError::InvalidInput(
                "channel-group tokens need a target channel; not supported by token_create".into(),
            ));
        }
        if st.group(GroupKind::Server, group_id).is_none() {
            return Err(err_invalid_group());
        }
        st.require(P_TOKEN_EDIT)?;
        st.token_seq += 1;
        let token = format!("faketoken-{:04}-sgid{}", st.token_seq, group_id);
        let created = 1_700_000_000 + st.token_seq;
        st.tokens.push(FakeToken {
            entry: TokenEntry {
                token: token.clone(),
                kind: GroupKind::Server,
                group_id,
                channel_id: None,
                description: description.to_owned(),
                created: Some(created),
            },
        });
        Ok(token)
    }

    async fn token_delete(&self, token: &str) -> Result<(), ApiError> {
        let mut st = self.lock();
        st.require(P_TOKEN_DELETE)?;
        match st.tokens.iter().position(|t| t.entry.token == token) {
            Some(idx) => {
                st.tokens.remove(idx);
                Ok(())
            }
            None => Err(empty_result()),
        }
    }

    async fn client_db_delete(&self, cldbid: u32) -> Result<(), ApiError> {
        let mut st = self.lock();
        st.require(P_CLIENT_DB_DELETE)?;
        if st.client(cldbid).is_none() {
            return Err(err_invalid_client());
        }
        // REAL (e2e Fase 7 y F0 0.7 del spike `phase1-grant`, TeaSpeak
        // 1.5.6): el borrado de la fila NO arrastra las membresías de
        // grupos — quedan como filas zombis (el cldbid ya no resuelve,
        // pero el grupo sigue "no vacío" para servergroupdel y SIGUEN
        // visibles para `servergroupsbyclientid`). El fake las conserva
        // aparte (`orphan_memberships`) para reproducirlo.
        let memberships: Vec<u32> = st
            .client(cldbid)
            .map(|c| c.server_groups.clone())
            .unwrap_or_default();
        st.clients.retain(|c| c.cldbid != cldbid);
        for sgid in memberships {
            let entry = st.orphan_memberships.entry(sgid).or_default();
            if !entry.contains(&cldbid) {
                entry.push(cldbid);
            }
        }
        // El borrado de DB SÍ arrastra sus permisos de cliente y de canal-cliente.
        let doomed: Vec<PermTarget> = st
            .perms
            .keys()
            .filter(|t| match t {
                PermTarget::Client { cldbid: c } => *c == cldbid,
                PermTarget::ChannelClient { cldbid: c, .. } => *c == cldbid,
                _ => false,
            })
            .cloned()
            .collect();
        for t in doomed {
            st.perms.remove(&t);
        }
        Ok(())
    }

    async fn server_edit(&self, props: &BTreeMap<String, String>) -> Result<(), ApiError> {
        let mut st = self.lock();
        if props.is_empty() {
            return Err(cmd(E_NO_MODIFICATIONS, "sql no modifications"));
        }
        // Validación de claves primero (REAL: 1538 + extra_msg=<clave>).
        let mut gated: Vec<(&str, &str)> = Vec::new();
        for (k, v) in props {
            match SERVER_EDIT_KEYS.iter().find(|(known, _)| known == k) {
                Some((_, perm)) => gated.push((k, perm)),
                None => return Err(cmd_extra(E_INVALID_PARAM, "invalid parameter", k)),
            }
            let _ = v;
        }
        // Cada clave exige su b_virtualserver_modify_* (2568 + failed_permid).
        for (_, perm) in &gated {
            st.require(perm)?;
        }
        for (k, v) in props {
            st.props.insert(k.clone(), v.clone());
        }
        Ok(())
    }
}

impl PermTarget {
    /// Par `(kind, id)` → `PermTarget` de grupo (ayuda interna del fake).
    fn from_group(kind: GroupKind, id: u32) -> PermTarget {
        match kind {
            GroupKind::Server => PermTarget::ServerGroup { sgid: id },
            GroupKind::Channel => PermTarget::ChannelGroup { cgid: id },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Group, GroupKind, PermTarget, PermValue};

    // Helper: extrae el failed_permid de un ApiError::Server(2568).
    fn failed_permid(e: &ApiError) -> Option<u32> {
        match e {
            ApiError::Server(TsError::InsufficientPermissions { failed_permid, .. }) => {
                *failed_permid
            }
            other => panic!("expected 2568, got {other:?}"),
        }
    }

    // Helper: extrae el id crudo de un ApiError::Server(Command).
    fn raw_id(e: &ApiError) -> u32 {
        match e {
            ApiError::Server(TsError::Command { id, .. }) => *id,
            other => panic!("expected Command, got {other:?}"),
        }
    }

    fn guest() -> FakeServer {
        let s = FakeServer::new();
        s.set_caller(2, vec![11]); // Guest normal (sgid 11), sin permisos
        s
    }

    fn entry(name: &str, value: PermValue) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value,
            negated: false,
            skip: false,
        }
    }

    /// Permiso de poder/entero (`i_*` → `PermValue::Int(v)`).
    fn pi(name: &str, v: i64) -> PermEntry {
        entry(name, PermValue::Int(v))
    }

    fn blocking() -> tokio::runtime::Runtime {
        tokio::runtime::Runtime::new().expect("runtime")
    }

    // El fake se comparte/clona barato y es Send+Sync (Fase 3/5 lo meten en
    // guards y actors).
    #[test]
    fn fake_server_is_send_sync_and_cheap_clone() {
        fn assert_bounds<T: Send + Sync + Clone + 'static>() {}
        assert_bounds::<FakeServer>();
        let s = FakeServer::new();
        let c = s.clone();
        s.add_group(Group {
            kind: GroupKind::Server,
            id: 99,
            name: "shared".into(),
            type_: Some(1),
        });
        let rt = blocking();
        let seen = rt.block_on(async { c.server_groups().await.expect("groups") });
        assert!(seen.iter().any(|g| g.id == 99), "clone shares state");
    }

    // ---- Siembra ----

    #[tokio::test]
    async fn seed_matches_real_fixture() {
        let s = FakeServer::new();
        let chs = s.channels().await.expect("channels");
        assert_eq!(chs.len(), 1);
        assert_eq!(chs[0].cid, 1);
        assert_eq!(chs[0].name, "Default Channel");
        assert_eq!(chs[0].props.flag_default, Some(true));

        let sgs = s.server_groups().await.expect("sgids");
        let ids: Vec<u32> = sgs.iter().map(|g| g.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 9, 10, 11]);
        assert!(
            sgs.iter()
                .any(|g| g.id == 9 && g.name == "Server Admin" && g.type_ == Some(1))
        );

        let cgs = s.channel_groups().await.expect("cgids");
        let ids: Vec<u32> = cgs.iter().map(|g| g.id).collect();
        assert_eq!(ids, vec![6, 7, 8, 12, 13, 14]);

        let clients = s.clients().await.expect("clients");
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].cldbid, s.caller_cldbid());
        assert_eq!(clients[0].server_groups, vec![9]);
    }

    #[tokio::test]
    async fn permission_list_serves_embedded_live_list() {
        let s = FakeServer::new();
        let list = s.permission_list().await.expect("permissionlist");
        assert_eq!(
            list.len(),
            359,
            "TeaSpeak 1.5.6 tiene 359 permisos (caps D)"
        );
        let t = list
            .iter()
            .find(|p| p.name == "b_channel_create_temporary")
            .expect("perm");
        assert_eq!(t.id, 92);
        assert!(
            list.iter()
                .any(|p| p.name == "b_group_is_permanent" && p.id == 162)
        );
    }

    // ---- create_channel ----

    #[tokio::test]
    async fn create_channel_happy_root_and_sub() {
        let s = FakeServer::new();
        let props = ChannelProps {
            flag_permanent: Some(true),
            topic: Some("[mcp-test] topic".into()),
            ..ChannelProps::default()
        };
        let root = s
            .create_channel("[mcp-test] root", None, &props)
            .await
            .expect("root");
        assert_eq!(root, 2);
        let sub = s
            .create_channel("[mcp-test] sub", Some(root), &ChannelProps::default())
            .await
            .expect("sub");
        assert_eq!(sub, 3);
        let chs = s.channels().await.expect("list");
        let sub_ch = chs.iter().find(|c| c.cid == sub).expect("sub channel");
        assert_eq!(sub_ch.parent, Some(root));
        assert_eq!(sub_ch.name, "[mcp-test] sub");
    }

    #[tokio::test]
    async fn create_channel_parent_missing_is_768() {
        let s = FakeServer::new();
        let e = s
            .create_channel("[mcp-test] x", Some(999), &ChannelProps::default())
            .await
            .expect_err("768");
        assert_eq!(raw_id(&e), 768);
    }

    #[tokio::test]
    async fn create_channel_duplicate_sibling_name_is_771() {
        let s = FakeServer::new();
        s.create_channel("[mcp-test] dup", None, &ChannelProps::default())
            .await
            .expect("first");
        let e = s
            .create_channel("[mcp-test] dup", None, &ChannelProps::default())
            .await
            .expect_err("771");
        assert_eq!(raw_id(&e), 771);
    }

    #[tokio::test]
    async fn create_channel_denied_2568_with_real_permid() {
        // REAL (caps I): guest sin permisos → 2568 con failed_permid del
        // permiso de creación (aquí la tabla del fake: 92 temporal).
        let s = guest();
        let e = s
            .create_channel("[mcp-test] neg", None, &ChannelProps::default())
            .await
            .expect_err("2568");
        assert_eq!(failed_permid(&e), Some(92));
        let msg = e.to_string();
        assert!(
            msg.contains("insufficient client permissions"),
            "got: {msg}"
        );

        // Permanente exige el 90 (b_channel_create_permanent).
        let props = ChannelProps {
            flag_permanent: Some(true),
            ..ChannelProps::default()
        };
        let e = s
            .create_channel("[mcp-test] perm", None, &props)
            .await
            .expect_err("2568/90");
        assert_eq!(failed_permid(&e), Some(90));
    }

    // ---- edit_channel ----

    #[tokio::test]
    async fn edit_channel_happy_and_default_channel_is_editable() {
        let s = FakeServer::new();
        let props = ChannelProps {
            topic: Some("edited".into()),
            ..ChannelProps::default()
        };
        // G1: editar el canal por defecto SÍ se permite.
        s.edit_channel(1, &props).await.expect("edit default");
        let chs = s.channels().await.expect("list");
        assert_eq!(chs[0].props.topic.as_deref(), Some("edited"));

        let pwd = ChannelProps {
            password: Some("secret".into()),
            ..ChannelProps::default()
        };
        s.edit_channel(1, &pwd).await.expect("password");
        let chs = s.channels().await.expect("list");
        assert_eq!(chs[0].props.password_set, Some(true));
        // La contraseña nunca se puede leer de vuelta.
        assert_eq!(chs[0].props.password, None);
    }

    #[tokio::test]
    async fn edit_channel_noop_is_1283_and_missing_cid_is_768() {
        let s = FakeServer::new();
        // REAL (caps A): channeledit sin cambios → 1283 sql no modifications.
        let e = s
            .edit_channel(1, &ChannelProps::default())
            .await
            .expect_err("1283");
        assert_eq!(raw_id(&e), 1283);
        let e = s
            .edit_channel(999, &ChannelProps::default())
            .await
            .expect_err("768");
        assert_eq!(raw_id(&e), 768);
    }

    #[tokio::test]
    async fn edit_channel_denied_2568_with_129() {
        let s = guest();
        let props = ChannelProps {
            topic: Some("x".into()),
            ..ChannelProps::default()
        };
        let e = s.edit_channel(1, &props).await.expect_err("2568");
        assert_eq!(failed_permid(&e), Some(129)); // i_channel_modify_power
    }

    // ---- move_channel / delete_channel ----

    #[tokio::test]
    async fn move_channel_happy_and_parent_missing() {
        let s = FakeServer::new();
        let cid = s
            .create_channel("[mcp-test] a", None, &ChannelProps::default())
            .await
            .expect("a");
        let b = s
            .create_channel("[mcp-test] b", None, &ChannelProps::default())
            .await
            .expect("b");
        s.move_channel(cid, Some(b), Some(1)).await.expect("move");
        let chs = s.channels().await.expect("list");
        let moved = chs.iter().find(|c| c.cid == cid).expect("moved");
        assert_eq!(moved.parent, Some(b));
        assert_eq!(moved.order, Some(1));

        let e = s.move_channel(cid, Some(999), None).await.expect_err("768");
        assert_eq!(raw_id(&e), 768);
        let e = s.move_channel(999, None, None).await.expect_err("768");
        assert_eq!(raw_id(&e), 768);
    }

    #[tokio::test]
    async fn delete_default_channel_is_773() {
        let s = FakeServer::new();
        let default_cid = s.default_cid().expect("default cid");
        let e = s.delete_channel(default_cid, true).await.expect_err("773");
        assert_eq!(raw_id(&e), 773);
        assert!(
            e.to_string().contains("can not delete default channel"),
            "got: {e}"
        );
        // El canal sigue ahí.
        assert!(
            s.channels()
                .await
                .expect("list")
                .iter()
                .any(|c| c.cid == default_cid)
        );
    }

    #[tokio::test]
    async fn delete_channel_with_children_needs_force() {
        let s = FakeServer::new();
        let root = s
            .create_channel("[mcp-test] root", None, &ChannelProps::default())
            .await
            .expect("root");
        s.create_channel("[mcp-test] leaf", Some(root), &ChannelProps::default())
            .await
            .expect("leaf");

        let e = s.delete_channel(root, false).await.expect_err("772");
        assert_eq!(raw_id(&e), 772);
        assert!(e.to_string().contains("channel not empty"));

        s.delete_channel(root, true).await.expect("force delete");
        let chs = s.channels().await.expect("list");
        assert!(
            !chs.iter()
                .any(|c| c.cid == root || c.name.contains("[mcp-test] leaf"))
        );
    }

    #[tokio::test]
    async fn delete_channel_happy_and_missing_cid() {
        let s = FakeServer::new();
        let cid = s
            .create_channel("[mcp-test] tmp", None, &ChannelProps::default())
            .await
            .expect("cid");
        s.delete_channel(cid, false).await.expect("delete");
        assert!(
            !s.channels()
                .await
                .expect("list")
                .iter()
                .any(|c| c.cid == cid)
        );
        let e = s.delete_channel(4242, true).await.expect_err("768");
        assert_eq!(raw_id(&e), 768);
    }

    #[tokio::test]
    async fn delete_channel_denied_2568_with_138() {
        let s = guest();
        let cid = {
            // El guest no puede crear; siembra el canal directamente.
            s.add_channel(Channel {
                cid: 50,
                parent: None,
                order: None,
                name: "[mcp-test] victim".into(),
                props: ChannelProps::default(),
            });
            50
        };
        let e = s.delete_channel(cid, true).await.expect_err("2568");
        assert_eq!(failed_permid(&e), Some(138)); // i_channel_delete_power
    }

    // ---- Grupos ----

    #[tokio::test]
    async fn create_group_happy_auto_permanent_for_type_1() {
        // REAL (0.4): servergroupadd type=1 deja SOLO b_group_is_permanent.
        let s = FakeServer::new();
        let sgid = s
            .create_group(GroupKind::Server, "[mcp-test] grp", Some(1))
            .await
            .expect("sgid");
        assert_eq!(sgid, 15); // espacio de ids compartido: siguiente del fixture
        let perms = s
            .permissions(&PermTarget::ServerGroup { sgid })
            .await
            .expect("perms");
        // El id se rellena desde la lista viva (informativo, 162 en 1.5.6).
        assert_eq!(
            perms,
            vec![PermEntry {
                name: "b_group_is_permanent".to_owned(),
                id: Some(162),
                value: PermValue::Bool(true),
                negated: false,
                skip: false,
            }]
        );

        // type=0 (plantilla): SIN el permiso automático. aligned with live
        // behavior (2.2 t11): sin permisos → lista vacía (no 1281).
        let tpl = s
            .create_group(GroupKind::Server, "[mcp-test] tpl", Some(0))
            .await
            .expect("tpl");
        let perms = s
            .permissions(&PermTarget::ServerGroup { sgid: tpl })
            .await
            .expect("perms");
        assert!(perms.is_empty());

        // Grupo de canal: mismo comportamiento.
        let cgid = s
            .create_group(GroupKind::Channel, "[mcp-test] cgrp", Some(1))
            .await
            .expect("cgid");
        let perms = s
            .permissions(&PermTarget::ChannelGroup { cgid })
            .await
            .expect("perms");
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].name, "b_group_is_permanent");
        assert_eq!(perms[0].id, Some(162));
    }

    #[tokio::test]
    async fn create_group_duplicate_name_is_4865_per_kind() {
        // aligned with live behavior (2.2 t11): nombre duplicado → 4865
        // "Group name is already in use" (NO 1282).
        let s = FakeServer::new();
        let e = s
            .create_group(GroupKind::Server, "Server Admin", Some(1))
            .await
            .expect_err("4865");
        assert_eq!(raw_id(&e), 4865);
        assert!(
            e.to_string().contains("Group name is already in use"),
            "got: {e}"
        );
        // Mismo nombre en el OTRO kind está permitido (espacios separados).
        s.create_group(GroupKind::Channel, "Server Admin", Some(1))
            .await
            .expect("other kind");
    }

    #[tokio::test]
    async fn create_group_denied_2568_with_173_or_174() {
        let s = guest();
        let e = s
            .create_group(GroupKind::Server, "[mcp-test] g", Some(1))
            .await
            .expect_err("2568");
        assert_eq!(failed_permid(&e), Some(173)); // b_virtualserver_servergroup_create
        let e = s
            .create_group(GroupKind::Channel, "[mcp-test] c", Some(1))
            .await
            .expect_err("2568");
        assert_eq!(failed_permid(&e), Some(174)); // b_virtualserver_channelgroup_create
    }

    #[tokio::test]
    async fn rename_group_happy_missing_and_dup() {
        let s = FakeServer::new();
        let sgid = s
            .create_group(GroupKind::Server, "[mcp-test] a", Some(1))
            .await
            .expect("a");
        s.rename_group(GroupKind::Server, sgid, "[mcp-test] b")
            .await
            .expect("rename");
        let sgs = s.server_groups().await.expect("list");
        assert!(sgs.iter().any(|g| g.id == sgid && g.name == "[mcp-test] b"));

        // aligned with live behavior (2.2 t11): sgid desconocido → 4864.
        let e = s
            .rename_group(GroupKind::Server, 4242, "x")
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
        // aligned with live behavior (2.2 t11): nombre duplicado → 4865.
        let e = s
            .rename_group(GroupKind::Server, sgid, "Normal")
            .await
            .expect_err("4865");
        assert_eq!(raw_id(&e), 4865);
    }

    // REAL 2.2 (live t11): `rename sgid=999999` → 4864 "Invalid group id".
    #[tokio::test]
    async fn rename_group_unknown_sgid_is_4864() {
        let s = FakeServer::new();
        let e = s
            .rename_group(GroupKind::Server, 999_999, "[mcp-test] nunca")
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
        assert!(e.to_string().contains("Invalid group id"), "got: {e}");
    }

    // REAL 2.2 (live t11): nombre duplicado → 4865 "Group name is already in use".
    #[tokio::test]
    async fn rename_group_duplicate_name_is_4865() {
        let s = FakeServer::new();
        let e = s
            .rename_group(GroupKind::Server, 9, "Normal")
            .await
            .expect_err("4865");
        assert_eq!(raw_id(&e), 4865);
        assert!(
            e.to_string().contains("Group name is already in use"),
            "got: {e}"
        );
    }

    #[tokio::test]
    async fn copy_group_copies_perms_and_type() {
        // REAL (caps B): servergroupcopy hereda nombre nuevo, tipo y permisos.
        let s = FakeServer::new();
        let sgid = s
            .create_group(GroupKind::Server, "[mcp-test] src", Some(1))
            .await
            .expect("src");
        s.set_perms(
            PermTarget::ServerGroup { sgid },
            vec![
                entry("b_channel_create_temporary", PermValue::Bool(true)),
                pi("i_client_max_channels", 10),
            ],
        );
        let copy = s
            .copy_group(GroupKind::Server, sgid, "[mcp-test] src copy", None)
            .await
            .expect("copy");
        assert_eq!(copy, sgid + 1);
        let orig = s
            .permissions(&PermTarget::ServerGroup { sgid })
            .await
            .expect("orig");
        let copied = s
            .permissions(&PermTarget::ServerGroup { sgid: copy })
            .await
            .expect("copy");
        // Copia + b_group_is_permanent automático de type=1.
        assert_eq!(copied.len(), orig.len() + 1);
        assert!(
            copied
                .iter()
                .any(|e| e.name == "b_channel_create_temporary")
        );
        assert!(
            copied
                .iter()
                .any(|e| e.name == "i_client_max_channels" && e.value == PermValue::Int(10))
        );
        let sgs = s.server_groups().await.expect("list");
        assert_eq!(
            sgs.iter().find(|g| g.id == copy).expect("group").type_,
            Some(1),
            "type heredado del origen"
        );

        // aligned with live behavior (2.2 t11): origen desconocido → 4864.
        let e = s
            .copy_group(GroupKind::Server, 4242, "x", None)
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
        // aligned with live behavior (2.2 t11): nombre duplicado → 4865.
        let e = s
            .copy_group(GroupKind::Server, sgid, "Server Admin", None)
            .await
            .expect_err("4865");
        assert_eq!(raw_id(&e), 4865);
    }

    #[tokio::test]
    async fn delete_group_removes_perms_and_members_fall_back() {
        // REAL (caps B): tras servergroupdel, el miembro queda con sus otros
        // grupos (notifyclientupdated client_servergroups=11).
        let s = FakeServer::new();
        let sgid = s
            .create_group(GroupKind::Server, "[mcp-test] doomed", Some(1))
            .await
            .expect("g");
        s.set_server_group_member(sgid, 1, true)
            .await
            .expect("add member");
        s.delete_group(GroupKind::Server, sgid, true)
            .await
            .expect("delete");
        assert!(
            !s.server_groups()
                .await
                .expect("list")
                .iter()
                .any(|g| g.id == sgid)
        );
        let caller = s.client_db_info(1).await.expect("info").expect("caller");
        assert_eq!(caller.server_groups, vec![9]);

        // aligned with live behavior (2.2 t11): grupo ya borrado → 4864.
        let e = s
            .delete_group(GroupKind::Server, sgid, true)
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
    }

    #[tokio::test]
    async fn delete_group_with_members_without_force_is_2567() {
        let s = FakeServer::new();
        let sgid = s
            .create_group(GroupKind::Server, "[mcp-test] occupied", Some(1))
            .await
            .expect("g");
        s.set_server_group_member(sgid, 1, true)
            .await
            .expect("member");
        let e = s
            .delete_group(GroupKind::Server, sgid, false)
            .await
            .expect_err("2567");
        assert_eq!(raw_id(&e), 2567);
        assert!(e.to_string().contains("group is not empty"));
        s.delete_group(GroupKind::Server, sgid, true)
            .await
            .expect("force");
    }

    // ---- Membresías ----

    #[tokio::test]
    async fn set_server_group_member_happy_add_remove() {
        let s = FakeServer::new();
        s.set_server_group_member(10, 1, true).await.expect("add");
        let c = s.client_db_info(1).await.expect("info").expect("caller");
        assert!(c.server_groups.contains(&10));
        s.set_server_group_member(10, 1, false)
            .await
            .expect("remove");
        let c = s.client_db_info(1).await.expect("info").expect("caller");
        assert!(!c.server_groups.contains(&10));

        // aligned with live behavior (2.2 t11): sgid desconocido → 4864.
        let e = s
            .set_server_group_member(4242, 1, true)
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
        let e = s
            .set_server_group_member(10, 4242, true)
            .await
            .expect_err("512");
        assert_eq!(raw_id(&e), 512);
    }

    #[tokio::test]
    async fn set_server_group_member_denied_2568_with_177_or_180() {
        let s = guest();
        let e = s
            .set_server_group_member(10, 1, true)
            .await
            .expect_err("2568");
        assert_eq!(failed_permid(&e), Some(177)); // i_server_group_member_add_power
        let e = s
            .set_server_group_member(10, 1, false)
            .await
            .expect_err("2568");
        assert_eq!(failed_permid(&e), Some(180)); // i_server_group_member_remove_power
    }

    #[tokio::test]
    async fn set_channel_group_of_client_happy_and_checks() {
        let s = FakeServer::new();
        s.set_channel_group_of_client(12, 1, 1)
            .await
            .expect("assign");
        let c = s.client_db_info(1).await.expect("info").expect("caller");
        assert_eq!(c.channel_group, Some(12));

        // aligned with live behavior (2.2 t11): cgid desconocido → 4864.
        let e = s
            .set_channel_group_of_client(4242, 1, 1)
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
        let e = s
            .set_channel_group_of_client(12, 999, 1)
            .await
            .expect_err("768");
        assert_eq!(raw_id(&e), 768);
        let e = s
            .set_channel_group_of_client(12, 1, 999)
            .await
            .expect_err("512");
        assert_eq!(raw_id(&e), 512);
    }

    // ---- Permisos (lectura y lotes) ----

    #[tokio::test]
    async fn permissions_empty_returns_empty_list() {
        // aligned with live behavior (2.2 t11): sin permisos asignados el
        // server responde 1281 y permissions() lo entrega como Ok(vec![]).
        let s = FakeServer::new();
        let perms = s
            .permissions(&PermTarget::Client { cldbid: 1 })
            .await
            .expect("perms");
        assert!(perms.is_empty());
    }

    #[tokio::test]
    async fn set_and_remove_permissions_batches_apply_all() {
        let s = FakeServer::new();
        let sgid = s
            .create_group(GroupKind::Server, "[mcp-test] batch", Some(1))
            .await
            .expect("g");
        let target = PermTarget::ServerGroup { sgid };
        // Lote de 5 (REAL: servergroupaddperm con `|` aplica todos).
        let batch = vec![
            entry("b_channel_create_temporary", PermValue::Bool(true)),
            entry("b_playlist_create", PermValue::Bool(true)),
            pi("i_client_talk_power", 25),
            pi("i_client_max_channels", 10),
            entry("b_video_screen", PermValue::Bool(true)),
        ];
        s.set_permissions(&target, &batch).await.expect("batch");
        let stored = s.permissions(&target).await.expect("perms");
        assert_eq!(stored.len(), 5 + 1); // + b_group_is_permanent del type=1
        for name in [
            "b_channel_create_temporary",
            "b_playlist_create",
            "b_video_screen",
        ] {
            assert!(
                stored
                    .iter()
                    .any(|e| e.name == name && e.value == PermValue::Bool(true))
            );
        }
        assert!(
            stored
                .iter()
                .any(|e| e.name == "i_client_talk_power" && e.value == PermValue::Int(25))
        );
        // Upsert sobrescribe por nombre y rellena el id real (informativo).
        s.set_permissions(&target, &[pi("i_client_talk_power", 50)])
            .await
            .expect("upsert");
        let stored = s.permissions(&target).await.expect("perms");
        assert_eq!(stored.len(), 6);
        assert!(
            stored
                .iter()
                .any(|e| e.name == "i_client_talk_power" && e.value == PermValue::Int(50))
        );

        // remove_permissions EN LOTE (REAL: servergroupdelperm con `|`).
        let names: Vec<String> = vec![
            "b_channel_create_temporary".into(),
            "b_playlist_create".into(),
            "b_video_screen".into(),
            "i_client_talk_power".into(),
            "i_client_max_channels".into(),
        ];
        s.remove_permissions(&target, &names)
            .await
            .expect("batch remove");
        let stored = s.permissions(&target).await.expect("perms");
        assert_eq!(
            stored,
            vec![PermEntry {
                name: "b_group_is_permanent".to_owned(),
                id: Some(162),
                value: PermValue::Bool(true),
                negated: false,
                skip: false,
            }]
        );
    }

    #[tokio::test]
    async fn permissions_per_target_layers() {
        let s = FakeServer::new();
        let cid = s
            .create_channel("[mcp-test] layer", None, &ChannelProps::default())
            .await
            .expect("cid");
        let cases = [
            PermTarget::Channel { cid },
            PermTarget::Client { cldbid: 1 },
            PermTarget::ChannelClient { cid, cldbid: 1 },
        ];
        for t in &cases {
            // aligned with live behavior (2.2 t11): vacío antes de asignar.
            let before = s.permissions(t).await.expect("perms before");
            assert!(before.is_empty());
            s.set_permissions(t, &[entry("i_client_talk_power", PermValue::Int(42))])
                .await
                .expect("set");
            let perms = s.permissions(t).await.expect("after");
            assert_eq!(perms.len(), 1);
            assert_eq!(perms[0].value, PermValue::Int(42));
        }
    }

    #[tokio::test]
    async fn permissions_unknown_group_is_4864_unknown_channel_768() {
        // aligned with live behavior (2.2 t11): grupo desconocido → 4864.
        let s = FakeServer::new();
        let e = s
            .permissions(&PermTarget::ServerGroup { sgid: 4242 })
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
        let e = s
            .permissions(&PermTarget::Channel { cid: 4242 })
            .await
            .expect_err("768");
        assert_eq!(raw_id(&e), 768);
    }

    #[tokio::test]
    async fn set_permissions_unknown_perm_is_2562() {
        let s = FakeServer::new();
        let e = s
            .set_permissions(
                &PermTarget::ServerGroup { sgid: 9 },
                &[entry("b_permission_inexistente", PermValue::Bool(true))],
            )
            .await
            .expect_err("2562");
        match e {
            ApiError::Server(TsError::Command {
                id: 2562,
                extra_msg,
                ..
            }) => {
                assert_eq!(extra_msg.as_deref(), Some("b_permission_inexistente"));
            }
            other => panic!("expected 2562, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn set_permissions_denied_mirrors_real_caps_case() {
        // REAL (caps I): guest + servergroupaddperm sgid=<grupo> → 2568/175
        // (i_server_group_modify_power). El fake replica el failed_permid.
        let s = guest();
        // Objetivo: el grupo Guest (sgid 11), sin permisos sembrados.
        let target = PermTarget::ServerGroup { sgid: 11 };
        let e = s
            .set_permissions(
                &target,
                &[entry("b_channel_create_temporary", PermValue::Bool(true))],
            )
            .await
            .expect_err("2568");
        assert_eq!(failed_permid(&e), Some(175));

        // Y nada cambió en el grupo objetivo (sigue vacío — aligned with
        // live behavior, 2.2 t11).
        let perms = s.permissions(&target).await.expect("perms");
        assert!(perms.is_empty());
    }

    #[tokio::test]
    async fn perm_names_are_normalized_from_ts3_mode() {
        // D6: en modo ts3 los nombres viajan con U+0332; el fake normaliza.
        let s = FakeServer::new();
        let weird = "b_channel_create\u{332}_temporary";
        s.set_permissions(
            &PermTarget::ServerGroup { sgid: 9 },
            &[entry(weird, PermValue::Bool(true))],
        )
        .await
        .expect("normalized");
        let perms = s
            .permissions(&PermTarget::ServerGroup { sgid: 9 })
            .await
            .expect("perms");
        assert!(perms.iter().any(|e| e.name == "b_channel_create_temporary"));
        assert!(!perms.iter().any(|e| e.name.contains('\u{332}')));
        s.remove_permissions(
            &PermTarget::ServerGroup { sgid: 9 },
            &["b_channel_create\u{332}_temporary".to_string()],
        )
        .await
        .expect("remove normalized");
    }

    // ---- perm_overview ----

    #[tokio::test]
    async fn perm_overview_layers_and_filtering() {
        let s = FakeServer::new();
        let cid = s
            .create_channel("[mcp-test] view", None, &ChannelProps::default())
            .await
            .expect("cid");
        s.set_channel_group_of_client(12, cid, 1)
            .await
            .expect("assign cgid");
        // Capas: grupo del caller (t=0), cliente (t=1), canal (t=2),
        // grupo de canal (t=3) y cliente-en-canal (t=4).
        s.set_perms(
            PermTarget::ServerGroup { sgid: 9 },
            vec![entry("i_client_talk_power", PermValue::Int(75))],
        );
        s.set_perms(
            PermTarget::Client { cldbid: 1 },
            vec![pi("i_client_talk_power", 10)],
        );
        s.set_perms(
            PermTarget::Channel { cid },
            vec![pi("i_client_talk_power", 5)],
        );
        s.set_perms(
            PermTarget::ChannelGroup { cgid: 12 },
            vec![pi("i_client_talk_power", 20)],
        );
        s.set_perms(
            PermTarget::ChannelClient { cid, cldbid: 1 },
            vec![pi("i_client_talk_power", 30)],
        );

        let rows = s
            .perm_overview(1, cid, "i_client_talk_power")
            .await
            .expect("rows");
        let layers: Vec<(u32, u32, u32)> = rows.iter().map(|r| (r.t, r.id1, r.id2)).collect();
        assert_eq!(
            layers,
            vec![(0, 9, 0), (1, 1, 0), (2, cid, 0), (3, cid, 12), (4, cid, 1)],
            "una fila por capa con los ids del fixture real"
        );
        assert!(
            rows.iter()
                .all(|r| r.permname.as_deref() == Some("i_client_talk_power"))
        );
        assert!(rows.iter().all(|r| r.p == 309)); // id REAL de i_client_talk_power
        assert_eq!(
            rows.iter().map(|r| r.v).collect::<Vec<_>>(),
            vec![75, 10, 5, 20, 30]
        );
        // Filtrado: otro permiso sin asignaciones → sin filas.
        let none = s
            .perm_overview(1, cid, "b_video_screen")
            .await
            .expect("empty");
        assert!(none.is_empty());
    }

    #[tokio::test]
    async fn perm_overview_input_checks() {
        let s = FakeServer::new();
        // Permiso desconocido → 2562 invalid permission ID (mismo criterio
        // que set/remove_permissions).
        let e = s
            .perm_overview(1, 1, "b_no_existe")
            .await
            .expect_err("2562");
        assert_eq!(raw_id(&e), 2562);
        let e = s
            .perm_overview(4242, 1, "b_video_screen")
            .await
            .expect_err("512");
        assert_eq!(raw_id(&e), 512);
        let e = s
            .perm_overview(1, 4242, "b_video_screen")
            .await
            .expect_err("768");
        assert_eq!(raw_id(&e), 768);
    }

    // ---- Tokens ----

    #[tokio::test]
    async fn tokens_empty_is_1281() {
        // REAL (caps E): tokenlist sin keys → 1281.
        let s = FakeServer::new();
        let e = s.tokens().await.expect_err("1281");
        assert!(matches!(e, ApiError::Server(TsError::Empty { .. })));
    }

    #[tokio::test]
    async fn token_create_list_delete_lifecycle() {
        let s = FakeServer::new();
        let token = s
            .token_create(GroupKind::Server, 10, "[mcp-test] key")
            .await
            .expect("token");
        let list = s.tokens().await.expect("tokenlist");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].token, token); // el valor sólo se ve vía listing
        assert_eq!(list[0].kind, GroupKind::Server);
        assert_eq!(list[0].group_id, 10);
        assert_eq!(list[0].description, "[mcp-test] key");
        assert!(list[0].created.is_some());

        s.token_delete(&token).await.expect("delete");
        let e = s.tokens().await.expect_err("1281");
        assert!(matches!(e, ApiError::Server(TsError::Empty { .. })));

        // Borrar una key que no existe → 1281 (semántica SQL).
        let e = s.token_delete(&token).await.expect_err("1281");
        assert!(matches!(e, ApiError::Server(TsError::Empty { .. })));
    }

    #[tokio::test]
    async fn token_create_checks() {
        let s = FakeServer::new();
        // aligned with live behavior (2.2 t11): grupo desconocido → 4864.
        let e = s
            .token_create(GroupKind::Server, 4242, "d")
            .await
            .expect_err("4864");
        assert_eq!(raw_id(&e), 4864);
        // Tokens de grupo de canal exigen cid que la firma no lleva.
        let e = s
            .token_create(GroupKind::Channel, 12, "d")
            .await
            .expect_err("invalid");
        assert!(matches!(e, ApiError::InvalidInput(_)));
        // Sin permiso → 2568/38 (b_virtualserver_token_edit_all).
        let g = guest();
        let e = g
            .token_create(GroupKind::Server, 10, "d")
            .await
            .expect_err("2568");
        assert_eq!(failed_permid(&e), Some(38));
    }

    #[tokio::test]
    async fn token_single_use_and_reuse_3857() {
        // REAL (caps E / 0.3): privilegekeyuse consume la key; el reúso da
        // 3857 "token has reached its use limit".
        let s = FakeServer::new();
        let token = s
            .token_create(GroupKind::Server, 10, "key")
            .await
            .expect("token");
        s.add_client(ClientRef {
            cldbid: 2,
            clid: Some(3),
            nickname: "key user".into(),
            uid: Some("fakeuid_2==".into()),
            server_groups: vec![11],
            channel_group: None,
            channel: Some(1),
        });
        s.use_token(&token, 2).expect("first use");
        let c = s.client_db_info(2).await.expect("info").expect("client");
        assert!(c.server_groups.contains(&10));
        // Consumida: ya no se lista (REAL: tokenlist → 1281 tras consumo).
        let e = s.tokens().await.expect_err("1281");
        assert!(matches!(e, ApiError::Server(TsError::Empty { .. })));
        // Reúso → 3857 exacto.
        let e = s.use_token(&token, 3).expect_err("3857");
        assert!(matches!(e, ApiError::Server(TsError::TokenUseLimitReached)));
        assert!(e.to_string().contains("3857"));
        // Token desconocida → 1281.
        let e = s.use_token("never-existed", 3).expect_err("1281");
        assert!(matches!(e, ApiError::Server(TsError::Empty { .. })));
    }

    // ---- Clients ----

    #[tokio::test]
    async fn clients_lists_connected_only() {
        let s = FakeServer::new();
        s.add_client(ClientRef {
            cldbid: 7,
            clid: None, // en la base pero desconectado
            nickname: "offline".into(),
            uid: Some("uid7==".into()),
            server_groups: vec![11],
            channel_group: None,
            channel: None,
        });
        let online = s.clients().await.expect("clients");
        assert_eq!(online.len(), 1);
        assert_eq!(online[0].cldbid, 1);

        let found = s.client_db_find("offline", false).await.expect("find");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].cldbid, 7);
    }

    #[tokio::test]
    async fn client_db_find_substring_uid_and_miss_1281() {
        // REAL (caps F): clientdbfind por substring de nickname y por -uid.
        let s = FakeServer::new();
        let hits = s.client_db_find("EDITOR", false).await.expect("find");
        assert_eq!(hits.len(), 1);
        let hits = s
            .client_db_find(
                s.client_db_info(1)
                    .await
                    .expect("i")
                    .expect("c")
                    .uid
                    .as_deref()
                    .expect("uid"),
                true,
            )
            .await
            .expect("by uid");
        assert_eq!(hits.len(), 1);
        let e = s.client_db_find("nadie", false).await.expect_err("1281");
        assert!(matches!(e, ApiError::Server(TsError::Empty { .. })));
    }

    #[tokio::test]
    async fn client_db_info_none_for_unknown() {
        let s = FakeServer::new();
        assert!(s.client_db_info(4242).await.expect("none").is_none());
        assert!(s.client_db_info(1).await.expect("some").is_some());
    }

    #[tokio::test]
    async fn client_db_delete_happy_and_missing() {
        let s = FakeServer::new();
        s.add_client(ClientRef {
            cldbid: 9,
            clid: Some(2),
            nickname: "probe".into(),
            uid: Some("uid9==".into()),
            server_groups: vec![10],
            channel_group: None,
            channel: Some(1),
        });
        s.client_db_delete(9).await.expect("delete");
        assert!(s.client_db_info(9).await.expect("gone").is_none());
        assert_eq!(s.clients().await.expect("online").len(), 1, "expulsado");

        let e = s.client_db_delete(4242).await.expect_err("512");
        assert_eq!(raw_id(&e), 512);

        // Sin permiso → 2568/329 (b_client_delete_dbproperties).
        let g = guest();
        let e = g.client_db_delete(1).await.expect_err("2568");
        assert_eq!(failed_permid(&e), Some(329));
    }

    /// REAL (e2e Fase 7, TeaSpeak 1.5.6): `clientdbdelete` NO arrastra las
    /// filas de membresía — el grupo queda "no vacío" para
    /// `delete_group force=false` aunque `group_members` (servergroupclientlist)
    /// no liste a NADIE (el cldbid zombi ya no resuelve). `force=1` sí lo
    /// borra (el e2e lo confirma con un plan_apply force=true Ok). Este es
    /// el modo de fallo que motivó que el cleanup de probes quite las
    /// membresías ANTES del borrado de la fila.
    #[tokio::test]
    async fn client_db_delete_deja_membresias_zombi_como_el_real() {
        use crate::snapshot::SnapshotSource;

        let s = FakeServer::new();
        let sgid = s
            .create_group(GroupKind::Server, "[mcp-test] zombi", Some(1))
            .await
            .expect("g");
        s.add_client(ClientRef {
            cldbid: 9,
            clid: Some(2),
            nickname: "probe".into(),
            uid: Some("uid9==".into()),
            server_groups: vec![sgid],
            channel_group: None,
            channel: Some(1),
        });
        s.client_db_delete(9).await.expect("delete");
        assert!(
            s.client_db_info(9).await.expect("info").is_none(),
            "fila fuera"
        );

        // group_members: CERO (el zombi no resuelve — mismo síntoma del e2e).
        let members = s.group_members(sgid).await.expect("members");
        assert!(members.is_empty(), "zombi invisible: {members:?}");

        // servergroupdel force=0 → "not empty" SIN miembros visibles (el
        // real responde 4867 "the target group isn't empty"; el fake carga
        // su 2567 equivalente documentado).
        let e = s
            .delete_group(GroupKind::Server, sgid, false)
            .await
            .expect_err("not empty con zombi");
        assert!(e.to_string().contains("group is not empty"), "got: {e}");

        // force=1 lo borra y se lleva las filas de membresía zombis.
        s.delete_group(GroupKind::Server, sgid, true)
            .await
            .expect("force");
        assert!(
            s.server_groups()
                .await
                .expect("list")
                .iter()
                .all(|g| g.id != sgid)
        );
    }

    // ---- server_edit / server_info ----

    #[tokio::test]
    async fn server_edit_happy_updates_info() {
        let s = FakeServer::new();
        let mut props = BTreeMap::new();
        props.insert("virtualserver_name".to_owned(), "Mi Server".to_owned());
        props.insert(
            "virtualserver_needed_identity_security_level".to_owned(),
            "24".to_owned(),
        );
        s.server_edit(&props).await.expect("edit");
        let info = s.server_info().await.expect("info");
        assert_eq!(info.name, "Mi Server");
        assert_eq!(
            info.properties
                .get("virtualserver_needed_identity_security_level")
                .unwrap(),
            "24"
        );
        assert_eq!(info.version, "1.5.6");
        assert_eq!(info.platform, "Linux");
    }

    #[tokio::test]
    async fn server_edit_unknown_key_is_1538_with_extra_msg() {
        // REAL (caps E): parámetro inválido → 1538 con extra_msg=<parámetro>.
        let s = FakeServer::new();
        let mut props = BTreeMap::new();
        props.insert("virtualserver_action_type".to_owned(), "1".to_owned());
        let e = s.server_edit(&props).await.expect_err("1538");
        match e {
            ApiError::Server(TsError::Command {
                id: 1538,
                extra_msg,
                ..
            }) => {
                assert_eq!(extra_msg.as_deref(), Some("virtualserver_action_type"));
            }
            other => panic!("expected 1538, got {other:?}"),
        }
        // Mapa vacío → 1283 (sin modificaciones).
        let e = s.server_edit(&BTreeMap::new()).await.expect_err("1283");
        assert_eq!(raw_id(&e), 1283);
    }

    #[tokio::test]
    async fn server_edit_denied_2568_with_49() {
        let g = guest();
        let mut props = BTreeMap::new();
        props.insert("virtualserver_name".to_owned(), "x".to_owned());
        let e = g.server_edit(&props).await.expect_err("2568");
        assert_eq!(failed_permid(&e), Some(49)); // b_virtualserver_modify_name
    }

    #[tokio::test]
    async fn server_edit_default_group_keys_both_spellings_accepted() {
        // Las 6 grafías de grupo por defecto (cable sin el segundo guión
        // bajo + docs TS3 con él) son claves CONOCIDAS: cada una exige su
        // b_virtualserver_modify_default_* (55/57/58) y el par aterriza en
        // properties tal cual — el restore puede enviar cualquiera de las
        // dos formas sin comerse un 1538.
        let s = FakeServer::new();
        s.set_perms(
            PermTarget::ServerGroup { sgid: 9 },
            vec![
                entry(
                    "b_virtualserver_modify_default_servergroup",
                    PermValue::Bool(true),
                ),
                entry(
                    "b_virtualserver_modify_default_channelgroup",
                    PermValue::Bool(true),
                ),
                entry(
                    "b_virtualserver_modify_default_channeladmingroup",
                    PermValue::Bool(true),
                ),
            ],
        );
        let props = BTreeMap::from([
            (
                "virtualserver_default_servergroup".to_owned(),
                "11".to_owned(),
            ),
            (
                "virtualserver_default_server_group".to_owned(),
                "11".to_owned(),
            ),
            (
                "virtualserver_default_channelgroup".to_owned(),
                "14".to_owned(),
            ),
            (
                "virtualserver_default_channel_group".to_owned(),
                "14".to_owned(),
            ),
            (
                "virtualserver_default_channeladmingroup".to_owned(),
                "12".to_owned(),
            ),
            (
                "virtualserver_default_channel_admin_group".to_owned(),
                "12".to_owned(),
            ),
        ]);
        s.server_edit(&props).await.expect("edit");
        let info = s.server_info().await.expect("info");
        for (key, value) in &props {
            assert_eq!(
                info.properties.get(key),
                Some(value),
                "la clave {key} no quedó en properties"
            );
        }
    }

    // ---- Concurrencia ----

    // Dos tareas usan el mismo FakeServer a la vez (los guards G1–G5 de la
    // Fase 2.6 y los actors de la Fase 3 comparten la conexión).
    #[tokio::test]
    async fn concurrent_use_is_safe() {
        let s = Arc::new(FakeServer::new());
        let mut handles = Vec::new();
        for i in 0..4u32 {
            let s = s.clone();
            handles.push(tokio::spawn(async move {
                let cid = s
                    .create_channel(&format!("[mcp-test] c{i}"), None, &ChannelProps::default())
                    .await
                    .expect("create");
                s.create_group(GroupKind::Server, &format!("[mcp-test] g{i}"), Some(1))
                    .await
                    .expect("group");
                cid
            }));
        }
        let mut cids = Vec::new();
        for h in handles {
            cids.push(h.await.expect("join"));
        }
        cids.sort();
        assert_eq!(cids, vec![2, 3, 4, 5], "ids únicos sin carrera");
        assert_eq!(s.channels().await.expect("list").len(), 5);
        assert_eq!(s.server_groups().await.expect("groups").len(), 12);
    }
}
