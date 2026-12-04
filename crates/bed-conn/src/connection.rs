//! Actor de conexión (tarea 1.3).
//!
//! [`BedConnection`] envuelve UNA [`tsclientlib::Connection`] en una tarea
//! tokio (decisión D8): todos los comandos pasan por una cola y se ejecutan
//! EN SERIE a través de un [`RateLimiter`] (token bucket, 4 cmd/s por
//! defecto, se reduce a la mitad ante flood; un flood BAN —error id
//! 3331— además PAUSA el limiter [`BAN_PENALTY`]).
//!
//! # Veredicto canónico: la línea `error` cruda
//!
//! La respuesta de un comando se espera por su `return_code`, pero el
//! VEREDICTO se construye desde la línea `error` cruda (parche 0008,
//! parseada con [`crate::codec::parse_command`]):
//!
//! * **Correlación (hallazgo 1 del review de robustez)**: la línea `error`
//!   cierra la espera SOLO si algún `return_code` de CUALQUIERA de sus
//!   partes coincide con el handle del comando en vuelo. Una línea `error`
//!   "desnuda" (sin `return_code` en ninguna parte) YA NO es veredicto: se
//!   trata como evento lateral (mitigación de flood + contador) y la espera
//!   sigue hasta la respuesta correlacionada o el plazo. Con NUESTRO código
//!   pero sin `id` en ninguna parte, el veredicto es un FALLO explícito
//!   (`TsError::Command` con id 0 y mensaje claro), nunca un `Ok` falso.
//! * TeaSpeak responde a un comando multiparte con UNA línea `error` cuyas
//!   partes `|`-separadas llevan cada una su `id`: el veredicto es el
//!   primer id no cero de CUALQUIER parte (un error en una parte posterior
//!   no puede esconderse).
//! * La línea cruda conserva `msg`/`extra_msg`/`failed_permid` completos;
//!   el error tipado de la librería se queda solo con el id (por eso es
//!   solo un respaldo, ver `StreamItem::MessageResult`).
//!
//! # Identidad de línea y topes (hallazgos 2 y 3 del review)
//!
//! [`BedConnection::exec_lines`] devuelve las líneas de respuesta CON su
//! identidad (nombre de línea + SUS partes): los extractores sensibles
//! (live.rs 2.2) ya no confunden partes de líneas distintas — una
//! `notifychanneledited` ajena no puede suplantar un
//! `notifychannelcreated`. [`BedConnection::exec`] aplana el mismo
//! resultado para los callers que no necesitan la identidad.
//!
//! El volumen que el server puede empujar a un `exec` está acotado
//! ([`EXEC_MAX_LINES`]/[`EXEC_MAX_BYTES`]): al superarlo el exec FALLA con
//! un error claro y la conexión SIGUE viva. El snapshot del Book
//! ([`BookSnapshot`]) también está acotado ([`BOOK_MAX_CHANNELS`] etc.) y
//! el refresco en idle se coalescea a UNO por lote de eventos drenados
//! (ver `DRAIN_BATCH_MAX`): un flood de notify* no puede ni inflar la
//! memoria ni multiplicar los clonados del Book.
//!
//! # Épocas de `return_code` (hallazgo 7 del review)
//!
//! El contador del fork es `u16`: envuelve tras 65536 comandos y SE REINICIA
//! a 0 en sus reconexiones internas (mismo stream). El actor extiende el
//! último código emitido a `u32` y, al detectar un salto hacia atrás (o
//! pre-ver el envolvente), "quema" [`EPOCH_SKIP_CODES`] códigos con comandos
//! fire-and-forget: ningún exec REAL correlaciona con los primeros códigos
//! de una época nueva. Defensa primaria: la correlación exacta (arriba);
//! el salto AMPLÍA la ventana mínima de colisión (≈65536 comandos de
//! retraso) — una respuesta retrasada aún más sigue siendo indistinguible
//! por protocolo (`return_code` es de 16 bits). Ver [`extend_issued_code`].
//!
//! # Reconexión
//!
//! Si el stream subyacente termina o falla (kick/ban/cierre de servidor) o
//! una desconexión temporal no se restablece, la tarea reconecta con
//! backoff exponencial 1 s → 2 s → 4 s → … (techo 30 s, intentos
//! ilimitados), reutilizando el MODO que ganó la conexión inicial y la
//! identidad ACTUALIZADA (si la librería subió el nivel durante el
//! handshake, nos quedamos la versión subida, patrón del spike 0.2). Mientras
//! reconecta, `exec` devuelve [`TsError::Disconnected`] y el llamador
//! reintenta cuando `state()` vuelve a `Connected`.
//!
//! # Higiene de secretos (hallazgo de la tarea 1.4)
//!
//! El `Debug` del `Identity` del fork imprime la clave PRIVADA en base64.
//! Por eso [`ConnectParams`] implementa `Debug` A MANO (redacta la
//! identidad) y este módulo jamás loguea material de identidad, tokens ni
//! el contenido crudo de líneas entrantes (pueden traer nicks de terceros):
//! solo nombres de comando, ids, modos y causas de error tipadas. El
//! logging de comandos del fork (`log_commands`) se deja desactivado.
//!
//! # Hardware id por sesión
//!
//! El hwid por defecto del fork es una CONSTANTE compartida: TeaSpeak limita
//! clones por hwid (`i_client_max_clones_hwid`) y nuestras propias
//! conexiones se rechazarían entre sí con `error id=521`. Cada intento de
//! conexión genera un hwid único (ver [`session_hwid`]).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tracing::{debug, info, warn};
use tsclientlib::data as book_data;
use tsclientlib::{
    ChannelType, Codec, Connection, DisconnectOptions, GroupType, MaxClients, MessageHandle,
    OutCommandExt, StreamItem, Version,
};
use tsproto_packets::packets::{Direction, Flags, OutCommand, PacketType};

use crate::codec::{CommandBuilder, ParsedCommand, Part, parse_command};
use crate::error::TsError;
use crate::ratelimit::RateLimiter;

/// Reexport del tipo del fork: Fase 1.6 (CLI) y 1.5 (perfiles) construyen la
/// identidad con `bed_conn::identity` y la pasan aquí sin depender de
/// `tsclientlib` directamente.
pub use tsclientlib::Identity;

/// Capacidad del canal de peticiones al actor (`exec`/`note_flood`/`disconnect`).
const TASK_CHANNEL_CAPACITY: usize = 128;
/// Capacidad del canal de notificaciones (broadcast). Un suscriptor lento
/// recibe [`broadcast::error::RecvError::Lagged`] y sigue: las notificaciones
/// son eventos, no datos que deban completarse.
const NOTIFY_CHANNEL_CAPACITY: usize = 256;
/// Plazo MÍNIMO de espera del handshake: la subida de nivel de identidad
/// (proof-of-work) durante `clientinitiv` puede tardar más que el plazo de
/// un comando; se usa `max(command_timeout, este valor)`.
const MIN_CONNECT_WAIT: Duration = Duration::from_secs(60);
/// Drenaje del burst inicial tras el initserver (channellist…finished):
/// drenamos para que el árbol llegue antes del primer `exec` y difundimos
/// las notificaciones (sin suscriptores aún: el burst no se repite).
const BURST_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
/// Backoff inicial de reconexión.
const RECONNECT_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
/// Techo del backoff de reconexión.
const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Plazo del drenaje de cierre limpio (tras `clientdisconnect`).
const CLEAN_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Plazo de espera del ack de [`BedConnection::disconnect`].
const SHUTDOWN_ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// Tope de LÍNEAS de respuesta por exec (hallazgo 3). Margen holgado sobre
/// lo real: las respuestas más grandes del fixture son UNA línea
/// (`permissionlist` ~36 KB con 385 partes; `permoverview` ~21 KB con 607
/// partes) y un exec normal ve 1–3 líneas.
const EXEC_MAX_LINES: usize = 512;
/// Tope de BYTES de respuesta (suma de las líneas crudas) por exec
/// (hallazgo 3): el mayor real del fixture queda ~28x por debajo.
const EXEC_MAX_BYTES: usize = 1024 * 1024;
/// Tope de canales del snapshot del Book (hallazgo 3). Sin desalojo: el
/// tope acota la memoria de ESTA copia compartida; el orden tras un
/// recorte es el de iteración interna del fork (irrelevante: el tope es de
/// memoria, no de semántica).
const BOOK_MAX_CHANNELS: usize = 4096;
/// Tope de clientes conectados visibles del snapshot (hallazgo 3).
const BOOK_MAX_CLIENTS: usize = 4096;
/// Tope de grupos del snapshot, POR kind (servidor y canal por separado;
/// hallazgo 3).
const BOOK_MAX_GROUPS: usize = 1024;
/// Eventos drenados por lote en idle (hallazgo 3): el refresco del Book se
/// coalescea a UNO por lote; el tope devuelve el turno al `select` (los
/// `exec` pendientes no se mueren de hambre bajo un flood continuo).
const DRAIN_BATCH_MAX: usize = 256;
/// Códigos que se saltan al reiniciarse el espacio de `return_code` del
/// fork (hallazgo 7): se "queman" con comandos mínimos fire-and-forget
/// para que NINGÚN exec real correlacione con los primeros códigos de la
/// época nueva (amplía la ventana mínima de colisión de una respuesta
/// tardía; ver la sección de épocas del módulo).
const EPOCH_SKIP_CODES: usize = 16;

/// `client_version` por defecto del modo TeaClient (D4; mismo valor que la
/// spike 0.2, aceptado por el fixture 1.5.6).
pub const DEFAULT_CLIENT_VERSION: &str = "TeaClient 1.5.6-2 amd64";
/// `client_platform` por defecto del modo TeaClient (D4).
pub const DEFAULT_CLIENT_PLATFORM: &str = "Linux";

/// Modo de cliente para el handshake (D4). Propio de bed-conn: el crate de
/// perfiles (1.5) mapea su configuración a este enum; aquí NO hay serde.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClientMode {
    /// Probar TeaClient y, si la conexión falla, reintentar como TS3
    /// (quien ganó queda en [`BedConnection::client_mode_used`]).
    #[default]
    Auto,
    /// Flag `-teaspeak` + versión/plataforma de TeaClient (parches 0003/0004).
    Teaspeak,
    /// Defaults de la librería (handshake/versión de TeamSpeak 3).
    Ts3,
}

/// Parámetros de una conexión EDITOR (D4/D8/D9).
///
/// Constructor [`ConnectParams::new`] + setters encadenables; los defaults
/// son timeout 15 s, 4 comandos/s, modo `Auto` y la versión/plataforma de
/// TeaClient de D4.
///
/// `Clone` para reutilizar el mismo objeto en reconexiones externas
/// (disconnect → connect); el `Debug` es MANUAL porque el `Debug` del
/// [`Identity`] del fork imprime material privado (ver la higiene del
/// módulo).
#[derive(Clone)]
pub struct ConnectParams {
    address: String,
    nickname: String,
    identity: Identity,
    client_mode: ClientMode,
    client_version: Option<String>,
    client_platform: Option<String>,
    rate_limit_cmds_per_sec: u32,
    command_timeout: Duration,
}

impl ConnectParams {
    /// Parámetros con defaults: timeout 15 s, rate 4 cmd/s, modo `Auto`,
    /// versión/plataforma TeaClient por defecto. `nickname` lo fija el
    /// llamador (D9: lo construye el crate de perfiles).
    #[must_use]
    pub fn new(
        address: impl Into<String>,
        nickname: impl Into<String>,
        identity: Identity,
    ) -> Self {
        Self {
            address: address.into(),
            nickname: nickname.into(),
            identity,
            client_mode: ClientMode::Auto,
            client_version: None,
            client_platform: None,
            rate_limit_cmds_per_sec: 4,
            command_timeout: Duration::from_secs(15),
        }
    }

    /// Modo de cliente del handshake (D4).
    #[must_use]
    pub fn client_mode(mut self, mode: ClientMode) -> Self {
        self.client_mode = mode;
        self
    }

    /// `client_version` del `clientinit` en modo TeaClient
    /// (p. ej. `TeaClient 1.5.6-2 amd64`). `None` = [`DEFAULT_CLIENT_VERSION`].
    #[must_use]
    pub fn client_version(mut self, version: impl Into<String>) -> Self {
        self.client_version = Some(version.into());
        self
    }

    /// `client_platform` del `clientinit` en modo TeaClient (p. ej. `Linux`).
    /// `None` = [`DEFAULT_CLIENT_PLATFORM`].
    #[must_use]
    pub fn client_platform(mut self, platform: impl Into<String>) -> Self {
        self.client_platform = Some(platform.into());
        self
    }

    /// Rate del limiter en comandos/s (0 se ajusta al piso de 1/s).
    #[must_use]
    pub fn rate_limit_cmds_per_sec(mut self, cmds_per_sec: u32) -> Self {
        self.rate_limit_cmds_per_sec = cmds_per_sec;
        self
    }

    /// Plazo de espera de la respuesta de cada comando (por comando).
    #[must_use]
    pub fn command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// `client_version` efectivo (el de D4 si no se configuró).
    #[must_use]
    pub fn effective_client_version(&self) -> &str {
        self.client_version
            .as_deref()
            .unwrap_or(DEFAULT_CLIENT_VERSION)
    }

    /// `client_platform` efectivo (el de D4 si no se configuró).
    #[must_use]
    pub fn effective_client_platform(&self) -> &str {
        self.client_platform
            .as_deref()
            .unwrap_or(DEFAULT_CLIENT_PLATFORM)
    }
}

/// Depuración SIN material de identidad (ver la higiene del módulo): solo
/// los campos que un log puede mostrar.
impl fmt::Debug for ConnectParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectParams")
            .field("address", &self.address)
            .field("nickname", &self.nickname)
            .field("client_mode", &self.client_mode)
            .field("client_version", &self.effective_client_version())
            .field("client_platform", &self.effective_client_platform())
            .field("rate_limit_cmds_per_sec", &self.rate_limit_cmds_per_sec)
            .field("command_timeout", &self.command_timeout)
            .field("identity", &"<identity: redacted>")
            .finish()
    }
}

/// Fallo de [`BedConnection::connect`]. Las causas son cadenas
/// (Display del error del fork: rechazos del server con id+msg, timeouts del
/// handshake…); no contienen material de identidad.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// El modo explícito falló (el rechazo del server va en `cause`).
    #[error("connection failed in {mode:?} mode: {cause}")]
    Failed { mode: ClientMode, cause: String },
    /// En modo `Auto` fallaron ambos intentos (TeaClient y TS3).
    #[error("connection failed in auto mode; teaspeak: {teaspeak}; ts3: {ts3}")]
    AutoBothFailed { teaspeak: String, ts3: String },
}

/// Fase de la conexión según la tarea interna.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnState {
    /// Conectando (handshake en curso; solo visible en reconexiones: el
    /// `connect` inicial no devuelve hasta estar `Connected`).
    #[default]
    Connecting,
    /// Conectado y con el actor atendiendo `exec`.
    Connected,
    /// El stream subyacente cayó y la tarea reintenta con backoff (durante
    /// esta fase `exec` devuelve [`TsError::Disconnected`]).
    Reconnecting,
    /// Cerrado por [`BedConnection::disconnect`]; la tarea ya no existe.
    Closed,
}

// ============================================================================
// Snapshot del Book (tarea 2.2)
// ============================================================================
//
// El protocolo de CLIENTE no tiene `channellist`/`serverinfo` (caps A/J:
// error 256): canales, grupos, clientes conectados y propiedades del
// servidor virtual viven en el Book interno del fork
// (`tsclientlib::data::Connection`), alimentado por el burst de conexión y
// las notificaciones. El Book pertenece a la tarea del actor (vive dentro de
// su `Connection`), así que el actor mantiene ESTA copia plana compartida y
// el handle la expone con [`BedConnection::book_snapshot`].

/// Copia plana del Book del fork: canales, grupos, clientes conectados y
/// propiedades del servidor virtual, tal como los ve ESTA conexión.
///
/// # Staleness (semántica)
///
/// Eventualmente consistente. El actor la refresca:
/// * al terminar el burst de conexión (inicial y de cada reconexión);
/// * después de cada `exec` (las `notify*` de la respuesta mutan el Book del
///   fork mientras se espera la línea `error`);
/// * al llegar en idle una línea que muta el Book
///   (ver [`BOOK_MUTATING_LINES`]) — COALESCIDA a un refresco por lote de
///   eventos drenados (hallazgo 3: un flood de notify* no multiplica los
///   clonados).
///
/// La copia está RECORTADA a topes (ver [`BOOK_MAX_CHANNELS`]): un server
/// hostil que empuje miles de canales/clientes/grupos por notify* no puede
/// inflar la memoria de esta vista (las entradas por encima del tope no
/// entran y se avisa, como máximo una vez por minuto; sin desalojo).
///
/// Es la vista de un CLIENTE: correcta para el árbol de canales y para
/// "quién está conectado con qué grupos", pero puede ir por detrás de un
/// cambio hecho por OTRO cliente hace un instante. Las lecturas que DEBEN
/// ser frescas (grupos, permisos, base de clientes, tokens) van por comandos
/// explícitos, no por esta caché.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BookSnapshot {
    /// `clid` propio (del initserver; siempre conocido).
    pub own_clid: u32,
    /// `cldbid` propio, si nuestro cliente ya entró en la vista (enterview).
    pub own_cldbid: Option<u32>,
    /// uid propio (base64) si entró en la vista.
    pub own_uid: Option<String>,
    /// Propiedades del servidor virtual (initserver).
    pub server: ServerSnapshot,
    /// Canales (orden de iteración interno; ordena quien lea).
    pub channels: Vec<ChannelSnapshot>,
    /// Grupos de servidor (vía `notifyservergrouplist`).
    pub server_groups: Vec<GroupSnapshot>,
    /// Grupos de canal (vía `notifychannelgrouplist`).
    pub channel_groups: Vec<GroupSnapshot>,
    /// Clientes conectados visibles (incluye el propio).
    pub clients: Vec<ClientSnapshot>,
}

/// Propiedades del servidor virtual legibles del initserver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerSnapshot {
    /// `virtualserver_name`.
    pub name: String,
    /// `virtualserver_welcomemessage`.
    pub welcome_message: String,
    /// Plataforma del server (initserver; el comando `version` es más
    /// autoritativo para la versión).
    pub platform: String,
    /// Versión del server según initserver (p. ej. `1.5.6`).
    pub version: String,
    /// Segundos Unix de la creación del servidor virtual.
    pub created_unix: Option<i64>,
    /// `virtualserver_maxclients`.
    pub max_clients: Option<u16>,
    /// `virtualserver_hostmessage`.
    pub hostmessage: String,
    /// `virtualserver_default_servergroup`.
    pub default_server_group: Option<u32>,
    /// `virtualserver_default_channelgroup`.
    pub default_channel_group: Option<u32>,
    /// Clientes conectados visibles ahora (tamaño de la vista, no un campo).
    pub clients_online: u32,
    /// Canales existentes ahora (tamaño de la vista, no un campo).
    pub channels_online: u32,
}

/// Un canal del Book.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelSnapshot {
    pub cid: u32,
    /// `None` = canal raíz (`cpid` 0).
    pub parent: Option<u32>,
    /// cid del canal PRECEDENTE entre hermanos (0 = primero ⇒ `None`).
    pub order: Option<u64>,
    pub name: String,
    pub topic: Option<String>,
    /// Códec como número del protocolo (`channel_codec`; 4 = OpusVoice).
    pub codec: Option<u32>,
    pub codec_quality: Option<u8>,
    /// -1 = ilimitado; `None` = heredado/no informado.
    pub max_clients: Option<i64>,
    /// -1 = ilimitado; `None` = heredado/no informado.
    pub max_family_clients: Option<i64>,
    /// (permanente, semi_permanente); temporal = (false, false).
    pub flag_permanent: bool,
    pub flag_semi_permanent: bool,
    /// Canal por defecto.
    pub flag_default: bool,
    /// Tiene contraseña (el valor nunca viaja).
    pub password_set: bool,
    pub needed_talk_power: Option<i64>,
}

/// Un grupo (de servidor o de canal) del Book.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupSnapshot {
    pub id: u32,
    pub name: String,
    /// 0 plantilla · 1 normal · 2 query.
    pub type_: u32,
}

/// Un cliente conectado visible en el Book.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientSnapshot {
    pub clid: u32,
    /// `None` si el server no informó `client_database_id` (defensivo: el
    /// enterview siempre lo trae).
    pub cldbid: Option<u32>,
    pub nickname: String,
    /// uid (base64) si llegó en la vista.
    pub uid: Option<String>,
    /// Canal actual (0 ⇒ `None`).
    pub channel: Option<u32>,
    /// Grupo de canal en ese canal (0 ⇒ `None`).
    pub channel_group: Option<u32>,
    /// Grupos de servidor explícitos, ordenados.
    pub server_groups: Vec<u32>,
}

/// Nombres de línea que mutan el Book del fork. Al llegar en idle (sin `exec`
/// en vuelo) fuerzan un refresco de la copia compartida; durante un `exec` no
/// hace falta: el refresco post-`exec` ya las cubre.
const BOOK_MUTATING_LINES: &[&str] = &[
    "channellist",
    "notifychannelcreated",
    "notifychanneldeleted",
    "notifychannelmoved",
    "notifychanneledited",
    "notifycliententerview",
    "notifyclientleftview",
    "notifyclientmoved",
    "notifyclientupdated",
    "notifyservergrouplist",
    "notifychannelgrouplist",
];

/// ¿La línea entrante muta el Book? (ver [`BOOK_MUTATING_LINES`]).
fn book_mutating(name: &str) -> bool {
    BOOK_MUTATING_LINES.contains(&name)
}

impl BookSnapshot {
    /// Vuelca el Book vivo del fork a la copia plana, RECORTADA a los topes
    /// (hallazgo 3: canales/clientes/grupos acotados; un flood de notify*
    /// hostiles no puede inflar esta copia compartida — el recorte avisa
    /// como mucho una vez por minuto).
    #[must_use]
    pub fn from_book(book: &book_data::Connection) -> Self {
        let own = book.clients.get(&book.own_client);
        let channels = capped(
            book.channels
                .values()
                .map(|c| ChannelSnapshot {
                    cid: u32::try_from(c.id.0).unwrap_or_default(),
                    parent: non_zero_u32(c.parent.0),
                    order: non_zero_u64(c.order.0),
                    name: c.name.clone(),
                    topic: c.topic.clone(),
                    codec: Some(wire_codec(c.codec)),
                    codec_quality: c.codec_quality,
                    max_clients: c.max_clients.and_then(max_clients_raw),
                    max_family_clients: c.max_family_clients.and_then(max_clients_raw),
                    flag_permanent: c.channel_type == ChannelType::Permanent,
                    flag_semi_permanent: c.channel_type == ChannelType::SemiPermanent,
                    flag_default: c.is_default.unwrap_or(false),
                    password_set: c.has_password.unwrap_or(false),
                    needed_talk_power: c.needed_talk_power.map(i64::from),
                })
                .collect(),
            BOOK_MAX_CHANNELS,
            "channels",
        );
        let server_groups = capped(
            book.server_groups
                .values()
                .map(|g| GroupSnapshot {
                    id: u32::try_from(g.id.0).unwrap_or_default(),
                    name: g.name.clone(),
                    type_: group_type_id(g.group_type),
                })
                .collect(),
            BOOK_MAX_GROUPS,
            "server_groups",
        );
        let channel_groups = capped(
            book.channel_groups
                .values()
                .map(|g| GroupSnapshot {
                    id: u32::try_from(g.id.0).unwrap_or_default(),
                    name: g.name.clone(),
                    type_: group_type_id(g.group_type),
                })
                .collect(),
            BOOK_MAX_GROUPS,
            "channel_groups",
        );
        let clients = capped(
            book.clients
                .values()
                .map(|c| {
                    let mut server_groups: Vec<u32> = c
                        .server_groups
                        .iter()
                        .map(|g| u32::try_from(g.0).unwrap_or_default())
                        .collect();
                    server_groups.sort_unstable();
                    ClientSnapshot {
                        clid: u32::from(c.id.0),
                        // 0 = el server no lo informó.
                        cldbid: u32::try_from(c.database_id.0).ok().filter(|v| *v != 0),
                        nickname: c.name.clone(),
                        uid: c.uid.as_ref().map(|u| u.to_string()),
                        channel: non_zero_u32(c.channel.0),
                        channel_group: non_zero_u32(c.channel_group.0),
                        server_groups,
                    }
                })
                .collect(),
            BOOK_MAX_CLIENTS,
            "clients",
        );
        // Contadores coherentes con la copia (post-recorte).
        let channels_online = u32::try_from(channels.len()).unwrap_or(u32::MAX);
        let clients_online = u32::try_from(clients.len()).unwrap_or(u32::MAX);
        Self {
            own_clid: u32::from(book.own_client.0),
            own_cldbid: own.and_then(|c| u32::try_from(c.database_id.0).ok()),
            own_uid: own.and_then(|c| c.uid.as_ref()).map(|u| u.to_string()),
            server: ServerSnapshot {
                name: book.server.name.clone(),
                welcome_message: book.server.welcome_message.clone(),
                platform: book.server.platform.clone(),
                version: book.server.version.clone(),
                created_unix: Some(book.server.created.unix_timestamp()),
                max_clients: Some(book.server.max_clients),
                hostmessage: book.server.hostmessage.clone(),
                default_server_group: u32::try_from(book.server.default_server_group.0).ok(),
                default_channel_group: u32::try_from(book.server.default_channel_group.0).ok(),
                clients_online,
                channels_online,
            },
            channels,
            server_groups,
            channel_groups,
            clients,
        }
    }
}

/// Recorta `items` al tope (hallazgo 3), avisando (máximo un aviso por
/// minuto) si recortó. SIN desalojo: el tope basta para acotar la memoria
/// de ESTA copia — un canal/grupo/cliente legítimo que llegue por encima
/// del tope no entra al snapshot (y el aviso lo delata), pero nada se
/// expulsa de lo ya presente: el snapshot es una vista eventualmente
/// consistente, no una caché de la que haya que recuperar espacio.
fn capped<T>(mut items: Vec<T>, cap: usize, kind: &str) -> Vec<T> {
    if items.len() > cap {
        warn_book_overflow(kind, cap, items.len());
        items.truncate(cap);
    }
    items
}

/// Segundos Unix del último aviso de desbordamiento del Book (rate-limit de
/// un aviso por minuto, hallazgo 3; la carrera entre hilos solo puede
/// repetir algún aviso, nunca silenciarlo).
static BOOK_OVERFLOW_WARNED_S: AtomicU64 = AtomicU64::new(0);

fn warn_book_overflow(kind: &str, cap: usize, seen: usize) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if now.saturating_sub(BOOK_OVERFLOW_WARNED_S.load(Ordering::Relaxed)) >= 60 {
        BOOK_OVERFLOW_WARNED_S.store(now, Ordering::Relaxed);
        warn!(
            kind,
            cap, seen, "Book por encima del tope: se recorta el snapshot (sin desalojo)"
        );
    }
}

/// `MaxClients` del fork → valor crudo del protocolo: ilimitado = -1 (así
/// viaja en `channel_maxclients=-1`); heredado = `None` (se expresa con
/// flags, no con número).
fn max_clients_raw(max: MaxClients) -> Option<i64> {
    match max {
        MaxClients::Unlimited => Some(-1),
        MaxClients::Limited(n) => Some(i64::from(n)),
        MaxClients::Inherited => None,
    }
}

/// Códec del fork → número del protocolo (`channel_codec`).
fn wire_codec(codec: Codec) -> u32 {
    match codec {
        Codec::SpeexNarrowband => 0,
        Codec::SpeexWideband => 1,
        Codec::SpeexUltrawideband => 2,
        Codec::CeltMono => 3,
        Codec::OpusVoice => 4,
        Codec::OpusMusic => 5,
    }
}

/// Tipo de grupo del fork → número del protocolo (`type`).
fn group_type_id(group_type: GroupType) -> u32 {
    match group_type {
        GroupType::Template => 0,
        GroupType::Regular => 1,
        GroupType::Query => 2,
    }
}

/// 0 ⇒ `None` (raíz / primer hermano / sin grupo).
fn non_zero_u64(v: u64) -> Option<u64> {
    (v != 0).then_some(v)
}

/// 0 ⇒ `None`, recortado a `u32` (los ids del fixture son pequeños).
fn non_zero_u32(v: u64) -> Option<u32> {
    if v == 0 { None } else { u32::try_from(v).ok() }
}

/// Lee la copia del Book sin envenenarse si un escritor entró en pánico
/// (patrón del fake de bed-core: el estado sigue siendo válido).
fn book_read(lock: &RwLock<BookSnapshot>) -> BookSnapshot {
    lock.read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Escribe la copia del Book (solo el actor llama).
fn book_write(lock: &RwLock<BookSnapshot>, snapshot: BookSnapshot) {
    *lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
}

/// Una línea de respuesta de un `exec` CON su identidad (hallazgo 2 del
/// review de robustez): el nombre de la línea que la originó
/// (`notifychannelcreated`, `version`, …; vacío para respuestas de solo
/// campos) y SOLO las partes de ESA línea — no el aplanado de toda la
/// respuesta. [`BedConnection::exec`] la aplana para los callers que no
/// necesitan la identidad; los extractores sensibles (live.rs 2.2) usan
/// [`BedConnection::exec_lines`] para no confundir partes de líneas
/// distintas (p. ej. una `notifychanneledited` ajena no puede suplantar un
/// `notifychannelcreated`).
pub type ExecLine = (String, Vec<Part>);

/// Contador de volumen de respuesta de un exec (hallazgo 3). Puro, para
/// poder testear los topes sin conexión.
#[derive(Debug, Default)]
struct ExecVolume {
    /// Líneas de respuesta recogidas (la `error` que cierra no cuenta).
    lines: usize,
    /// Bytes de las líneas crudas recogidas.
    bytes: usize,
}

impl ExecVolume {
    /// Registra una línea de respuesta (`raw_len` = bytes del cable) y
    /// devuelve `false` si se superó algún tope (el exec debe fallar con
    /// [`response_volume_error`]; la conexión NO se tira).
    fn record(&mut self, raw_len: usize) -> bool {
        self.lines += 1;
        self.bytes += raw_len;
        self.lines <= EXEC_MAX_LINES && self.bytes <= EXEC_MAX_BYTES
    }
}

/// Fallo de tope de volumen (hallazgo 3): `Command` con id 0 (no es un id
/// del server; `from_parts` no se usa porque debug-asserta id≠0) y mensaje
/// claro. La conexión sigue viva: lo que quede en el stream se drena como
/// eventos idle.
fn response_volume_error(lines: usize, bytes: usize) -> TsError {
    TsError::Command {
        id: 0,
        msg: "response volume limit exceeded".to_owned(),
        extra_msg: Some(format!("{lines} lines, {bytes} bytes")),
    }
}

/// Petición al actor (canal de comandos, D8).
enum TaskMsg {
    /// Ejecutar un comando y responder con su resultado (con identidad de
    /// línea, hallazgo 2; [`BedConnection::exec`] aplana).
    Exec {
        cmd: CommandBuilder,
        resp: oneshot::Sender<Result<Vec<ExecLine>, TsError>>,
    },
    /// Aviso manual de flood (reduce el rate a la mitad).
    NoteFlood,
    /// Cierre limpio + parada de la tarea.
    Shutdown { ack: oneshot::Sender<()> },
}

/// Resultado del siguiente evento/petición del bucle del actor.
enum Input {
    /// Petición de un llamador.
    Msg(TaskMsg),
    /// Evento del stream (sin `exec` en vuelo).
    Event(StreamItem),
    /// El stream de eventos devolvió error (red caída): reconectar.
    StreamFailed(String),
    /// El stream de eventos terminó (kick/ban/cierre): reconectar.
    StreamEnded,
    /// Todos los handles cayeron: cierre limpio y fin de la tarea.
    ChannelClosed,
}

/// Señal de control de los bucles internos.
enum Control {
    Continue,
    Stop,
}

/// Resultado del sondeo no bloqueante del stream (drenaje de lote, hallazgo 3).
enum DrainEvent {
    /// Nada listo ahora mismo.
    Empty,
    /// Un evento listo.
    Item(StreamItem),
    /// El stream falló (red caída): reconectar.
    Failed(String),
    /// El stream terminó (kick/ban/cierre): reconectar.
    Ended,
}

/// Siguiente evento SIN esperar (drenaje de lote, hallazgo 3).
///
/// `Stream::poll_next` no tiene estado parcial (es cancel-safe), así que
/// sondear con un waker no-op y soltar el préstamo no pierde datos: el
/// próximo `select` del bucle principal re-registra el waker real.
fn try_next_event(con: &mut Connection) -> DrainEvent {
    let mut events = con.events();
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    match events.poll_next_unpin(&mut cx) {
        Poll::Ready(Some(Ok(item))) => DrainEvent::Item(item),
        Poll::Ready(Some(Err(e))) => DrainEvent::Failed(e.to_string()),
        Poll::Ready(None) => DrainEvent::Ended,
        Poll::Pending => DrainEvent::Empty,
    }
}

/// Estado interno de la tarea del actor. Posee la conexión y TODO lo que
/// la reconexión necesita (params con la identidad ACTUALIZADA y el modo
/// que ganó).
struct Actor {
    params: ConnectParams,
    cmd_rx: mpsc::Receiver<TaskMsg>,
    state_tx: watch::Sender<ConnState>,
    notify_tx: broadcast::Sender<ParsedCommand>,
    limiter: RateLimiter,
    /// Modo que ganó la conexión inicial (se reutiliza al reconectar).
    mode_used: ClientMode,
    /// Conexión viva; `None` = en reconexión.
    con: Option<Connection>,
    /// Backoff de reconexión actual.
    backoff: Duration,
    /// Copia del Book compartida con el handle (solo la escribe el actor).
    book: Arc<RwLock<BookSnapshot>>,
    /// El Book mutó en idle y espera el flush del lote (hallazgo 3: el
    /// refresco es UNO por lote de eventos drenados, no por evento).
    book_dirty: bool,
    /// Líneas `error` sin `return_code` vistas (hallazgo 1: nunca son
    /// veredicto; contador de evidencia de servidor hostil/desincronizado).
    bare_error_lines: u64,
    /// Último código emitido por `send_with_result`, extendido a `u32` a
    /// través de envolventes/resets del contador `u16` del fork (hallazgo 7).
    issued_code: Option<u32>,
    /// Códigos gastados en las quemaduras de época (hallazgo 7): sus
    /// respuestas no contaminan resultados ni notificaciones.
    epoch_burn_codes: Vec<u16>,
    /// Contadores compartidos con el handle (Fase 0 del plan de rendimiento:
    /// medir QUÉ hace lenta cada tool). Sólo el actor escribe.
    stats: Arc<StatsShared>,
    /// µs que el ÚLTIMO `exec_one` esperó al rate limiter (se publica desde
    /// `handle_msg` junto al wall time; 0 si el send falló antes de esperar).
    last_rate_wait: Duration,
}

/// Contadores atómicos de la conexión (Fase 0 del plan de rendimiento):
/// los actualiza SOLO el actor (una tarea, sin cerrojos) y los lee cualquiera
/// vía [`BedConnection::stats`]. Acumulan mientras viva el handle: el `Arc`
/// sobrevive a las reconexiones internas del actor (mismo stream lógico).
#[derive(Debug, Default)]
struct StatsShared {
    /// Comandos enviados con éxito (exec + quemaduras de época).
    commands: AtomicU64,
    /// µs acumulados esperando tokens del rate limiter.
    rate_wait_us: AtomicU64,
    /// µs acumulados esperando la respuesta del server (wall − rate).
    net_wait_us: AtomicU64,
    /// µs acumulados refrescando el Book (clonado por exec/lote idle).
    book_refresh_us: AtomicU64,
    /// Avisos de flood (cada uno reduce el rate a la mitad).
    floods: AtomicU64,
    /// Reconexiones intentadas por el actor.
    reconnects: AtomicU64,
    /// Rate actual del limiter × 1000 (el limiter vive en el actor; se
    /// republica al cambiar).
    rate_milli: AtomicU64,
    /// Líneas `error` desnudas vistas (evidencia de desincronía).
    bare_error_lines: AtomicU64,
}

impl StatsShared {
    /// Publica el resultado de UN exec (rate wait medido + wall completo).
    fn note_exec(&self, rate_wait: Duration, wall: Duration) {
        add_micros(&self.rate_wait_us, rate_wait);
        // net ≈ wall − rate: incluye el envío y el parseo (µs, despreciables).
        add_micros(&self.net_wait_us, wall.saturating_sub(rate_wait));
    }

    /// Publica el rate actual (× 1000).
    fn note_rate(&self, rate: f64) {
        self.rate_milli
            .store((rate * 1000.0).max(0.0) as u64, Ordering::Relaxed);
    }
}

/// Instantánea legible de [`StatsShared`] (para estado, logs y deltas por
/// tool: la capa bot-edicion la lee antes/después de cada llamada).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ConnStats {
    /// Comandos enviados con éxito desde la conexión.
    pub commands: u64,
    /// ms acumulados esperando tokens del rate limiter.
    pub rate_wait_ms: u64,
    /// ms acumulados esperando la respuesta del server.
    pub net_wait_ms: u64,
    /// ms acumulados refrescando el Book.
    pub book_refresh_ms: u64,
    /// Avisos de flood recibidos.
    pub floods: u64,
    /// Reconexiones intentadas.
    pub reconnects: u64,
    /// Rate actual del limiter (comandos/s; baja a la mitad por flood).
    pub current_rate: f64,
    /// Líneas `error` desnudas vistas (sin `return_code`).
    pub bare_error_lines: u64,
}

impl ConnStats {
    /// Lee los contadores atómicos al instante (ordering Relaxed: son
    /// métricas, no sincronización).
    fn from_shared(shared: &StatsShared) -> Self {
        let milli = shared.rate_milli.load(Ordering::Relaxed);
        Self {
            commands: shared.commands.load(Ordering::Relaxed),
            rate_wait_ms: micros_to_millis(shared.rate_wait_us.load(Ordering::Relaxed)),
            net_wait_ms: micros_to_millis(shared.net_wait_us.load(Ordering::Relaxed)),
            book_refresh_ms: micros_to_millis(shared.book_refresh_us.load(Ordering::Relaxed)),
            floods: shared.floods.load(Ordering::Relaxed),
            reconnects: shared.reconnects.load(Ordering::Relaxed),
            current_rate: f64::from(u32::try_from(milli).unwrap_or(0)) / 1000.0,
            bare_error_lines: shared.bare_error_lines.load(Ordering::Relaxed),
        }
    }
}

/// Suma `d` (µs, saturando) a un contador atómico.
fn add_micros(counter: &AtomicU64, d: Duration) {
    counter.fetch_add(
        u64::try_from(d.as_micros()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

/// µs → ms (redondeado; las métricas no necesitan sub-ms).
fn micros_to_millis(us: u64) -> u64 {
    (us + 500) / 1000
}

/// Handle de la conexión: lo usan la CLI (1.6), `LiveServerApi` (2.2) y los
/// probes (4.1). Envía peticiones por un canal a UNA tarea que posee la
/// conexión; es `Send + Sync` (guárdalo en `Arc` para compartirlo entre
/// sesiones MCP, D8).
pub struct BedConnection {
    cmd_tx: mpsc::Sender<TaskMsg>,
    state_rx: watch::Receiver<ConnState>,
    notify_tx: broadcast::Sender<ParsedCommand>,
    mode_used: ClientMode,
    /// Copia del Book (snapshot plano; ver [`BedConnection::book_snapshot`]).
    book: Arc<RwLock<BookSnapshot>>,
    /// Contadores de rendimiento (los escribe el actor; ver [`ConnStats`]).
    stats: Arc<StatsShared>,
}

impl BedConnection {
    /// Conecta al servidor y arranca la tarea interna.
    ///
    /// * `Auto`: intenta TeaClient y, ante CUALQUIER fallo de conexión
    ///   (rechazo del handshake incluido), reintenta como TS3; quien ganó
    ///   queda en [`client_mode_used`](BedConnection::client_mode_used).
    ///   OJO: un rechazo transitorio (p. ej. 521 de clones al reconectar con
    ///   la misma identidad demasiado rápido) también dispara el fallback —
    ///   es el precio de no poder distinguir "este server no habla TeaSpeak"
    ///   de "este server me rechazó" sin un server TS3 de referencia; la
    ///   RECONEXIÓN interna nunca cambia de modo (reutiliza el que ganó).
    /// * Espera el `initserver` con plazo `max(command_timeout, 60 s)` (la
    ///   subida de nivel de identidad durante el handshake puede tardar),
    ///   drena el burst inicial y devuelve con `state() == Connected`.
    /// * Cada intento usa un hwid único (ver [`session_hwid`]).
    ///
    /// # Errors
    ///
    /// [`ConnectError`] con las causas de cada intento (nunca material de
    /// identidad).
    pub async fn connect(params: ConnectParams) -> Result<Self, ConnectError> {
        let (mut con, mode_used) = match params.client_mode {
            ClientMode::Auto => match connect_once(&params, ClientMode::Teaspeak).await {
                Ok(con) => (con, ClientMode::Teaspeak),
                Err(teaspeak) => {
                    warn!(cause = %teaspeak, "Auto: TeaClient falló, reintentando como TS3");
                    match connect_once(&params, ClientMode::Ts3).await {
                        Ok(con) => (con, ClientMode::Ts3),
                        Err(ts3) => {
                            return Err(ConnectError::AutoBothFailed { teaspeak, ts3 });
                        }
                    }
                }
            },
            mode => match connect_once(&params, mode).await {
                Ok(con) => (con, mode),
                Err(cause) => return Err(ConnectError::Failed { mode, cause }),
            },
        };
        info!(mode = ?mode_used, "conexión establecida");

        // La librería puede haber subido el nivel de la identidad durante el
        // handshake: conservar la versión actualizada para reconexiones y
        // para quien recupere los params (patrón del spike 0.2).
        let mut params = params;
        if let Some(identity) = con.get_options().get_identity() {
            params.identity = identity.clone();
        }
        let rate = params.rate_limit_cmds_per_sec;

        let (cmd_tx, cmd_rx) = mpsc::channel(TASK_CHANNEL_CAPACITY);
        let (notify_tx, _) = broadcast::channel(NOTIFY_CHANNEL_CAPACITY);
        let (state_tx, state_rx) = watch::channel(ConnState::Connecting);

        drain_burst(&mut con, &notify_tx).await;
        let _ = state_tx.send(ConnState::Connected);

        // Copia inicial del Book (burst ya drenado); el actor la mantiene a
        // partir de aquí (ver BookSnapshot para la semántica de staleness).
        let book = Arc::new(RwLock::new(
            con.get_state()
                .map(BookSnapshot::from_book)
                .unwrap_or_default(),
        ));
        let stats = Arc::new(StatsShared::default());
        stats.note_rate(f64::from(rate));

        let actor = Actor {
            params,
            cmd_rx,
            state_tx,
            notify_tx: notify_tx.clone(),
            limiter: RateLimiter::new(rate),
            mode_used,
            con: Some(con),
            backoff: RECONNECT_BACKOFF_INITIAL,
            book: book.clone(),
            book_dirty: false,
            bare_error_lines: 0,
            issued_code: None,
            epoch_burn_codes: Vec::new(),
            stats: Arc::clone(&stats),
            last_rate_wait: Duration::ZERO,
        };
        tokio::spawn(actor.run());

        let handle = Self {
            cmd_tx,
            state_rx,
            notify_tx,
            mode_used,
            book,
            stats,
        };

        // Caps L: suscripción a TODOS los canales para que las notificaciones
        // de clientes/canales sigan llegando (el Book del fork — y el
        // snapshot — se mantiene fresco sin sondeos). Un rechazo no es fatal:
        // se avisa y se sigue (la vista queda menos fresca).
        if let Err(cause) = handle
            .exec(&CommandBuilder::new("channelsubscribeall"))
            .await
        {
            warn!(%cause, "channelsubscribeall falló: el snapshot del Book puede quedarse atrás");
        }

        Ok(handle)
    }

    /// Ejecuta un comando y espera su respuesta (en serie, D8).
    ///
    /// * Asigna un `return_code` (vía `send_with_result`) y espera la línea
    ///   `error` cruda correspondiente: la línea cruda es el veredicto
    ///   canónico (id + msg + failed_permid + extra_msg completos), con las
    ///   partes multiparte de TeaSpeak (primer id no cero de cualquier
    ///   parte).
    /// * Devuelve las partes de TODAS las líneas previas a la `error`,
    ///   APLANADAS: la respuesta del comando (p. ej. `notifyservergrouplist
    ///   …`) y cualquier notificación que llegue mientras se espera. Las
    ///   `notify*` también se difunden por
    ///   [`subscribe`](BedConnection::subscribe). Si el llamador necesita
    ///   saber de QUÉ línea salió cada parte, usar
    ///   [`exec_lines`](BedConnection::exec_lines).
    /// * Plazo: `command_timeout` (cubre envío + espera, NO la espera del
    ///   rate limiter) → [`TsError::Timeout`].
    /// * Conexión caída o reconectando → [`TsError::Disconnected`]: el
    ///   llamador reintenta cuando `state()` vuelva a `Connected`.
    /// * Si el error parece flood (msg/extra_msg contiene "flood"), el rate
    ///   limiter se reduce a la mitad automáticamente; si además es flood
    ///   BAN (id tipado 3331), el limiter se PAUSA [`BAN_PENALTY`]: durante
    ///   la ventana del ban todo comando falla y solo cabe esperar. También
    ///   se puede avisar a mano con [`note_flood`](BedConnection::note_flood).
    /// * Volumen acotado (hallazgo 3): más de [`EXEC_MAX_LINES`] líneas o
    ///   [`EXEC_MAX_BYTES`] bytes recogidos → fallo claro de `Command`
    ///   (id 0) SIN tirar la conexión.
    ///
    /// El `return_code` que pudiera traer el builder se IGNORA (lo asigna
    /// esta capa).
    pub async fn exec(&self, cmd: &CommandBuilder) -> Result<Vec<Part>, TsError> {
        let lines = self.exec_lines(cmd).await?;
        Ok(lines.into_iter().flat_map(|(_, parts)| parts).collect())
    }

    /// Como [`exec`](BedConnection::exec) pero conservando la IDENTIDAD de
    /// cada línea de respuesta (hallazgo 2): `(nombre_de_línea, partes)` —
    /// p. ej. `[("notifychannelcreated", [cid=6 …])]`. Los extractores que
    /// deciden qué parte es "la respuesta de mi comando" (create/token de
    /// live.rs 2.2) filtran por nombre de línea en vez de adivinarlo por la
    /// forma de las partes aplanadas: una línea ajena con los mismos campos
    /// ya no puede suplantar la respuesta.
    pub async fn exec_lines(&self, cmd: &CommandBuilder) -> Result<Vec<ExecLine>, TsError> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.cmd_tx
            .send(TaskMsg::Exec {
                cmd: cmd.clone(),
                resp: resp_tx,
            })
            .await
            .map_err(|_| TsError::Disconnected)?;
        resp_rx.await.map_err(|_| TsError::Disconnected)?
    }

    /// Suscripción a las notificaciones s2c: cada línea `notify*` entrante,
    /// parseada por el códec (las respuestas `notify*` de los propios `exec`
    /// también se difunden). El burst de conexión NO se repite: se ven los
    /// eventos desde la suscripción. Con un suscriptor lento el receptor da
    /// `Lagged` y sigue.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ParsedCommand> {
        self.notify_tx.subscribe()
    }

    /// Fase actual de la conexión (snapshot).
    #[must_use]
    pub fn state(&self) -> ConnState {
        *self.state_rx.borrow()
    }

    /// Modo de cliente que ganó la conexión (el que se reutiliza al
    /// reconectar). Siempre conocido: `connect` no devuelve sin conexión.
    #[must_use]
    pub fn client_mode_used(&self) -> ClientMode {
        self.mode_used
    }

    /// Contadores de rendimiento de la conexión (comandos, µs en rate/net,
    /// floods, reconexiones…). Barata y síncrona; los deltas alrededor de
    /// una tool dicen cuánto le costó a ESTA conexión.
    #[must_use]
    pub fn stats(&self) -> ConnStats {
        ConnStats::from_shared(&self.stats)
    }

    /// Copia del snapshot del Book (canales, grupos, clientes conectados,
    /// propiedades del servidor y datos del cliente propio). Barata y
    /// síncrona: clona la copia plana que mantiene el actor.
    ///
    /// Semántica de staleness: ver [`BookSnapshot`] — eventualmente
    /// consistente; refrescada tras el burst, tras cada `exec` y con las
    /// notificaciones que mutan el Book. Las lecturas que DEBEN ser frescas
    /// (grupos, permisos, base de clientes) usan comandos explícitos.
    #[must_use]
    pub fn book_snapshot(&self) -> BookSnapshot {
        book_read(&self.book)
    }

    /// Aviso manual de flood: reduce el rate del limiter a la mitad (piso
    /// 1/s) y vacía el cubo. Útil cuando el llamador detecta el flood por
    /// otros medios (p. ej. Fase 4 midiendo latencias de probes).
    ///
    /// # Errors
    /// [`TsError::Disconnected`] si la tarea ya no existe.
    pub async fn note_flood(&self) -> Result<(), TsError> {
        self.cmd_tx
            .send(TaskMsg::NoteFlood)
            .await
            .map_err(|_| TsError::Disconnected)
    }

    /// Cierre limpio (`clientdisconnect` + drenaje) y parada de la tarea.
    /// Idempotente: si la tarea ya terminó, `Ok(())`.
    ///
    /// # Errors
    /// [`TsError::Timeout`] si la tarea no confirma el cierre en 10 s
    /// (igualmente terminará al cerrarse el canal).
    pub async fn disconnect(&self) -> Result<(), TsError> {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(TaskMsg::Shutdown { ack: ack_tx })
            .await
            .is_err()
        {
            return Ok(()); // la tarea ya no existe: idempotente
        }
        match tokio::time::timeout(SHUTDOWN_ACK_TIMEOUT, ack_rx).await {
            // Ack recibido, o el extremo cayó sin ack (tarea terminada).
            Ok(_) => Ok(()),
            Err(_) => Err(TsError::Timeout),
        }
    }
}

impl Actor {
    /// Bucle principal: atiende peticiones y eventos mientras hay conexión;
    /// cuando no la hay, reconecta con backoff.
    async fn run(mut self) {
        loop {
            // Sacamos la conexión de self para que el select (que presta
            // cmd_rx) y los manejadores no peleen por el préstamo.
            let Some(mut con) = self.con.take() else {
                match self.reconnect_step().await {
                    Control::Continue => continue,
                    Control::Stop => break,
                }
            };
            let input = next_input(&mut con, &mut self.cmd_rx).await;
            match input {
                Input::Msg(msg) => {
                    let stop = self.handle_msg(&mut con, msg).await;
                    self.con = Some(con);
                    if stop {
                        break;
                    }
                }
                Input::Event(item) => {
                    // Lote de eventos (hallazgo 3): el evento del select MÁS
                    // los que ya estaban listos se procesan juntos y el Book
                    // se refresca UNA sola vez al final del lote (no por
                    // evento).
                    self.handle_idle_event(item);
                    let mut stream_down = false;
                    for _ in 0..DRAIN_BATCH_MAX {
                        match try_next_event(&mut con) {
                            DrainEvent::Empty => break,
                            DrainEvent::Item(item) => self.handle_idle_event(item),
                            DrainEvent::Failed(cause) => {
                                debug!(%cause, "stream de eventos falló: se reconecta");
                                self.mark_reconnecting();
                                stream_down = true;
                                break;
                            }
                            DrainEvent::Ended => {
                                info!("la conexión terminó (kick/ban/cierre): se reconecta");
                                self.mark_reconnecting();
                                stream_down = true;
                                break;
                            }
                        }
                    }
                    if !stream_down && self.book_dirty {
                        self.refresh_book(&con);
                        self.book_dirty = false;
                    }
                    if !stream_down {
                        self.con = Some(con);
                    }
                    // stream_down: `con` se suelta (drop) y la siguiente
                    // iteración reconecta, igual que Input::StreamFailed/Ended.
                }
                Input::StreamFailed(cause) => {
                    debug!(%cause, "stream de eventos falló: se reconecta");
                    self.mark_reconnecting();
                }
                Input::StreamEnded => {
                    info!("la conexión terminó (kick/ban/cierre): se reconecta");
                    self.mark_reconnecting();
                }
                Input::ChannelClosed => {
                    // Todos los handles cayeron sin disconnect(): cierre
                    // limpio y fin (la conexión no queda huérfana).
                    self.close_clean(&mut con).await;
                    break;
                }
            }
        }
        let _ = self.state_tx.send(ConnState::Closed);
        info!(mode = ?self.mode_used, "actor de conexión terminado");
    }

    /// Una petición de un llamador. Devuelve `true` para parar la tarea.
    async fn handle_msg(&mut self, con: &mut Connection, msg: TaskMsg) -> bool {
        match msg {
            TaskMsg::Exec { cmd, resp } => {
                let start = tokio::time::Instant::now();
                let result = self.exec_one(con, &cmd).await;
                let wall = start.elapsed();
                self.stats.note_exec(self.last_rate_wait, wall);
                // La respuesta (y las notificaciones que llegaron mientras)
                // ya mutaron el Book del fork: refrescar la copia compartida.
                self.refresh_book(con);
                // El llamador pudo soltar la petición (plazo exterior):
                // ignorar un canal caído no es un error del actor.
                let _ = resp.send(result);
                false
            }
            TaskMsg::NoteFlood => {
                self.flood_noted();
                false
            }
            TaskMsg::Shutdown { ack } => {
                self.close_clean(con).await;
                let _ = ack.send(());
                true
            }
        }
    }

    /// Ejecuta UN comando: rate → envío con return_code → espera de la línea
    /// `error` cruda (veredicto canónico) recogiendo las líneas previas CON
    /// su identidad (hallazgo 2).
    async fn exec_one(
        &mut self,
        con: &mut Connection,
        cmd: &CommandBuilder,
    ) -> Result<Vec<ExecLine>, TsError> {
        // El builder produce líneas válidas por construcción (roundtrip
        // probado en codec); este parseo reorganiza la línea en partes.
        let parsed = parse_command(&cmd.to_line())
            .map_err(|e| TsError::Unsupported(format!("comando no serializable: {e}")))?;
        if parsed.name.is_empty() {
            // Builders sin nombre solo tienen sentido como entradas de lote.
            return Err(TsError::Unsupported("comando sin nombre".to_owned()));
        }
        // Las respuestas de una quemadura de época anterior (retrasadas) no
        // deben filtrarse tampoco (hallazgo 7).
        self.epoch_burn_codes.clear();

        let rate_wait_start = tokio::time::Instant::now();
        self.limiter.wait_for_slot().await;
        self.last_rate_wait = rate_wait_start.elapsed();
        self.publish_recovered_rate();
        // Hallazgo 7 (pre-envolvente): si el PRÓXIMO código del fork
        // envolvería el u16, se salta ANTES un rango de códigos — el comando
        // real nunca correlaciona con los primeros códigos de la época nueva.
        if self.next_code_wraps() {
            self.burn_epoch_skip(con).await;
        }
        let out = out_command_from(&parsed);
        let handle = out.send_with_result(con).map_err(|e| {
            debug!(cause = %e, "envío falló: la conexión no está usable");
            TsError::Disconnected
        })?;
        self.stats.commands.fetch_add(1, Ordering::Relaxed);
        // Hallazgo 7 (post-facto): un salto hacia atrás NO previsto (reset
        // interno del fork tras una reconexión en el mismo stream) hace que
        // ESTE comando ya lleve un código bajo de la época nueva; se salta
        // el rango para los siguientes.
        if self.note_code(handle.0) {
            debug!(
                "espacio de return_codes reiniciado (envolvente/reset interno): se salta un rango"
            );
            self.burn_epoch_skip(con).await;
        }
        debug!(name = %parsed.name, "comando enviado");

        let deadline = tokio::time::Instant::now() + self.params.command_timeout;
        let mut lines: Vec<ExecLine> = Vec::new();
        let mut volume = ExecVolume::default();
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(TsError::Timeout);
            }
            let item = match tokio::time::timeout(remaining, con.events().next()).await {
                Err(_) => return Err(TsError::Timeout),
                Ok(None) => {
                    // El stream murió a mitad del comando: el bucle principal
                    // lo detectará en la próxima iteración y reconectará.
                    self.mark_reconnecting();
                    return Err(TsError::Disconnected);
                }
                Ok(Some(Err(e))) => {
                    debug!(cause = %e, "error de red esperando la respuesta");
                    self.mark_reconnecting();
                    return Err(TsError::Disconnected);
                }
                Ok(Some(Ok(item))) => item,
            };
            match item {
                StreamItem::RawCommand(line) => {
                    let Ok(parsed) = parse_command(&line) else {
                        debug!("línea entrante no parseable (ignorada)");
                        continue;
                    };
                    // Tope de volumen (hallazgo 3): SOLO las líneas de
                    // respuesta cuentan (la `error` es el cierre, no
                    // contenido). Al superarlo el exec falla con error
                    // claro y la conexión NO se tira: lo pendiente se drena
                    // luego como eventos idle (acotados por el Book).
                    if parsed.name != "error" && !volume.record(line.len()) {
                        warn!(
                            lines = volume.lines,
                            bytes = volume.bytes,
                            "volumen de respuesta excedido: el exec falla (conexión viva)"
                        );
                        return Err(response_volume_error(volume.lines, volume.bytes));
                    }
                    if let Some(verdict) = self.exec_raw_line(parsed, handle, &mut lines) {
                        return verdict.map(|()| lines);
                    }
                }
                StreamItem::MessageResult(h, res) if h == handle => {
                    // Respaldo si la línea cruda no llegara: veredicto tipado
                    // (SIN msg; la librería lo descarta). En la práctica la
                    // línea cruda (parche 0008) siempre llega antes. Nota: la
                    // correlación estricta de la línea cruda (hallazgo 1)
                    // descarta las desnudas — sin return_code este respaldo
                    // tampoco llega (la librería no puede correlacionar) y
                    // el exec agota plazo: nunca un veredicto falso.
                    return match res {
                        Ok(()) => Ok(lines),
                        Err(e) => Err(TsError::from_parts(
                            e.error as u32,
                            "",
                            e.missing_permission.map(|p| p.0),
                            None,
                        )),
                    };
                }
                // Resultados de comandos anteriores (p. ej. tras un Timeout).
                StreamItem::MessageResult(_, _) => {}
                StreamItem::DisconnectedTemporarily(reason) => {
                    info!(?reason, "desconexión temporal: la librería reintenta");
                    self.mark_reconnecting();
                }
                StreamItem::BookEvents(_) => {
                    // La librería restauró el estado: fin de una
                    // reconexión interna.
                    if *self.state_tx.borrow() == ConnState::Reconnecting {
                        let _ = self.state_tx.send(ConnState::Connected);
                    }
                }
                StreamItem::IdentityLevelIncreasing(level) => {
                    info!(level, "el server exige más nivel de identidad: subiendo")
                }
                StreamItem::IdentityLevelIncreased => {
                    info!("nivel de identidad subido: reintentando el handshake")
                }
                _ => {}
            }
        }
    }

    /// Procesa una línea cruda llegada durante un `exec` en vuelo.
    ///
    /// * Línea `error` correlacionada (el `return_code` de CUALQUIER parte —
    ///   hallazgo 1 — coincide con el handle): `Some(veredicto)` — cierra la
    ///   espera.
    /// * Línea `error` con OTROS `return_code`: respuesta tardía de un
    ///   comando que agotó plazo → se descarta (solo mitiga flood si el
    ///   texto lo delata).
    /// * Línea `error` "desnuda" (sin `return_code` en ninguna parte): NO es
    ///   veredicto (hallazgo 1) → canal lateral: mitigación de flood,
    ///   contador y debug; la espera SIGUE hasta la respuesta correlacionada
    ///   o el plazo.
    /// * Cualquier otra línea: se recoge CON su identidad (hallazgo 2) y las
    ///   `notify*` se difunden a los suscriptores. Las respuestas de los
    ///   comandos de quema de época se descartan (hallazgo 7).
    ///
    /// Si el error parece flood, mitiga el rate limiter aquí (la respuesta
    /// negativa ES el aviso).
    fn exec_raw_line(
        &mut self,
        parsed: ParsedCommand,
        handle: MessageHandle,
        lines: &mut Vec<ExecLine>,
    ) -> Option<Result<(), TsError>> {
        if parsed.name == "error" {
            // Correlación por return_code en TODAS las partes (hallazgo 1).
            let codes = error_line_codes(&parsed);
            if codes.is_empty() {
                self.error_line_side_channel(&parsed);
                return None;
            }
            if !codes.contains(&handle.0) {
                debug!(
                    handle = handle.0,
                    codes = ?codes,
                    "línea error tardía de otro comando (descartada)"
                );
                self.note_error_flood(&parsed);
                return None;
            }
            self.note_error_flood(&parsed);
            return Some(verdict_from(&parsed));
        }
        // Respuesta de un comando de quema de época (hallazgo 7): descartada
        // — no contamina el resultado ni el canal de notificaciones.
        if is_epoch_burn_line(&parsed, &self.epoch_burn_codes) {
            return None;
        }
        if parsed.name.starts_with("notify") {
            let _ = self.notify_tx.send(parsed.clone());
        }
        // Identidad de línea (hallazgo 2): el nombre viaja con SUS partes.
        lines.push((parsed.name.clone(), parsed.parts));
        None
    }

    /// Canal lateral de una línea `error` que NO es veredicto (hallazgo 1):
    /// llega en idle o durante un exec sin correlación. Mitiga flood si el
    /// texto lo delata (o el id 3331 lo tipa como BAN) y cuenta las
    /// "desnudas" (sin return_code en ninguna parte: servidor hostil o
    /// desincronizado; jamás cierran una espera).
    fn error_line_side_channel(&mut self, parsed: &ParsedCommand) {
        self.note_error_flood(parsed);
        if error_line_codes(parsed).is_empty() {
            self.bare_error_lines = self.bare_error_lines.saturating_add(1);
            self.stats
                .bare_error_lines
                .store(self.bare_error_lines, Ordering::Relaxed);
            debug!(
                total = self.bare_error_lines,
                "línea error sin return_code (ignorada: no es veredicto)"
            );
        }
    }

    /// Anota el código minteado por `send_with_result` (hallazgo 7) y
    /// detecta los saltos hacia atrás del contador del fork (envolvente del
    /// u16 o reset de una reconexión interna). `true` = el espacio de
    /// códigos se reinició: el llamador debe saltar un rango
    /// (ver [`Actor::burn_epoch_skip`]).
    fn note_code(&mut self, handle: u16) -> bool {
        let Some(last) = self.issued_code else {
            // Primer código de la conexión: ancla el seguimiento.
            self.issued_code = Some(u32::from(handle));
            return false;
        };
        let (extended, jumped_back) = extend_issued_code(last, handle);
        self.issued_code = Some(extended);
        jumped_back
    }

    /// ¿El PRÓXIMO minteo del fork envolvería el u16? (hallazgo 7: se salta
    /// el rango ANTES de enviar el comando real).
    fn next_code_wraps(&self) -> bool {
        self.issued_code
            .is_some_and(|code| (code & 0xffff) == u32::from(u16::MAX))
    }

    /// Quema [`EPOCH_SKIP_CODES`] códigos con comandos `version` mínimos
    /// fire-and-forget (hallazgo 7), con el pacing del limiter: las
    /// respuestas llegan como eventos idle y se descartan. Así ningún exec
    /// REAL usa los primeros códigos de una época nueva y una respuesta
    /// tardía de la época anterior con retraso ≈ 65536 comandos (el mínimo
    /// para colisionar) no puede cerrar una espera real. Es una ampliación
    /// de la ventana, no una garantía absoluta: la correlación exacta
    /// (hallazgo 1) es la defensa primaria.
    async fn burn_epoch_skip(&mut self, con: &mut Connection) {
        let Ok(parsed) = parse_command("version") else {
            return;
        };
        for _ in 0..EPOCH_SKIP_CODES {
            self.limiter.wait_for_slot().await;
            self.publish_recovered_rate();
            let out = out_command_from(&parsed);
            match out.send_with_result(con) {
                // Se anota para no desincronizar la época; la respuesta se
                // descarta en idle (igual que send_subscribe_all).
                Ok(handle) => {
                    self.stats.commands.fetch_add(1, Ordering::Relaxed);
                    let _ = self.note_code(handle.0);
                    self.epoch_burn_codes.push(handle.0);
                }
                Err(e) => {
                    debug!(cause = %e, "quema de códigos interrumpida (se re-detectará el reset)");
                    return;
                }
            }
        }
    }

    /// Evento del stream sin `exec` en vuelo: difunde notificaciones,
    /// atiende las transiciones de estado y MARCA el Book como sucio cuando
    /// la línea entrante lo muta (hallazgo 3: el refresco lo dispara el
    /// bucle UNA vez por lote de eventos drenados, no por evento). Sin
    /// parámetro de conexión: así se puede testear con ráfagas sintéticas.
    fn handle_idle_event(&mut self, item: StreamItem) {
        match item {
            StreamItem::RawCommand(line) => {
                let Ok(parsed) = parse_command(&line) else {
                    return;
                };
                if parsed.name == "error" {
                    // Respuesta tardía de un comando que agotó plazo (o línea
                    // hostil sin correlación): canal lateral, nunca veredicto
                    // (hallazgo 1).
                    self.error_line_side_channel(&parsed);
                    return;
                }
                if parsed.name.starts_with("notify") {
                    let _ = self.notify_tx.send(parsed.clone());
                }
                if book_mutating(&parsed.name) {
                    self.book_dirty = true;
                }
            }
            StreamItem::DisconnectedTemporarily(reason) => {
                info!(?reason, "desconexión temporal: la librería reintenta");
                self.mark_reconnecting();
            }
            StreamItem::BookEvents(_) => {
                if *self.state_tx.borrow() == ConnState::Reconnecting {
                    let _ = self.state_tx.send(ConnState::Connected);
                }
                // El fork restauró su Book (fin de burst o reconexión
                // interna): recoger la copia en el flush del lote.
                self.book_dirty = true;
            }
            StreamItem::IdentityLevelIncreasing(level) => {
                info!(level, "el server exige más nivel de identidad: subiendo")
            }
            StreamItem::IdentityLevelIncreased => {
                info!("nivel de identidad subido: reintentando el handshake")
            }
            _ => {}
        }
    }

    /// Refresca la copia compartida del Book desde el estado vivo (no-op si
    /// la conexión no está en fase conectada).
    fn refresh_book(&self, con: &Connection) {
        let start = tokio::time::Instant::now();
        if let Ok(book) = con.get_state() {
            book_write(&self.book, BookSnapshot::from_book(book));
        }
        add_micros(&self.stats.book_refresh_us, start.elapsed());
    }

    /// Fase de reconexión: espera el backoff respondiendo peticiones
    /// (exec → Disconnected) y luego reintenta con el modo que ganó.
    async fn reconnect_step(&mut self) -> Control {
        self.stats.reconnects.fetch_add(1, Ordering::Relaxed);
        info!(backoff = ?self.backoff, mode = ?self.mode_used, "reconectando");
        let deadline = tokio::time::Instant::now() + self.backoff;
        if !self.await_backoff(deadline).await {
            return Control::Stop;
        }
        match connect_once(&self.params, self.mode_used).await {
            Ok(mut con) => {
                if let Some(identity) = con.get_options().get_identity() {
                    self.params.identity = identity.clone();
                }
                drain_burst(&mut con, &self.notify_tx).await;
                self.refresh_book(&con);
                self.book_dirty = false;
                // Conexión NUEVA (stream y socket nuevos): el espacio de
                // return_codes del fork empieza de cero y las respuestas
                // tardías de la conexión vieja no pueden llegar por aquí →
                // se re-ancla el seguimiento de época (hallazgo 7).
                self.issued_code = None;
                self.epoch_burn_codes.clear();
                // La suscripción total no sobrevive a la reconexión:
                // reenviarla (fire-and-forget; el veredicto llega como
                // evento idle).
                if let Some(handle) = send_subscribe_all(&mut con) {
                    let _ = self.note_code(handle.0);
                }
                self.backoff = RECONNECT_BACKOFF_INITIAL;
                self.con = Some(con);
                let _ = self.state_tx.send(ConnState::Connected);
                info!(mode = ?self.mode_used, "reconexión establecida");
                Control::Continue
            }
            Err(cause) => {
                warn!(%cause, mode = ?self.mode_used, "reconexión falló: reintento con más backoff");
                self.backoff = self.backoff.saturating_mul(2).min(RECONNECT_BACKOFF_MAX);
                Control::Continue
            }
        }
    }

    /// Espera hasta `deadline` atendiendo peticiones mientras dura el
    /// backoff: `exec` responde [`TsError::Disconnected`] (documentado: el
    /// llamador reintenta) y `NoteFlood` sigue mitigando el rate. Devuelve
    /// `false` si la tarea debe parar (shutdown o canal cerrado).
    async fn await_backoff(&mut self, deadline: tokio::time::Instant) -> bool {
        loop {
            if tokio::time::Instant::now() >= deadline {
                return true;
            }
            tokio::select! {
                biased;
                msg = self.cmd_rx.recv() => {
                    match msg {
                        Some(TaskMsg::Exec { resp, .. }) => {
                            let _ = resp.send(Err(TsError::Disconnected));
                        }
                        Some(TaskMsg::NoteFlood) => self.flood_noted(),
                        Some(TaskMsg::Shutdown { ack }) => {
                            let _ = ack.send(());
                            return false;
                        }
                        None => return false,
                    }
                }
                _ = tokio::time::sleep_until(deadline) => return true,
            }
        }
    }

    /// Cierre limpio: `clientdisconnect`, drenaje acotado y estado `Closed`.
    async fn close_clean(&mut self, con: &mut Connection) {
        info!("desconectando (clientdisconnect)");
        if let Err(e) = con.disconnect(DisconnectOptions::new()) {
            debug!(cause = %e, "disconnect: la conexión ya no estaba usable");
        } else {
            // Drenar hasta el fin del stream (eco de notifyclientleftview).
            let deadline = tokio::time::Instant::now() + CLEAN_CLOSE_TIMEOUT;
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                // Se saca el item del match antes de manejarlo: el stream
                // `con.events()` mantiene el préstamo mutable durante el
                // match.
                let item = match tokio::time::timeout(remaining, con.events().next()).await {
                    Err(_) | Ok(None) | Ok(Some(Err(_))) => break,
                    Ok(Some(Ok(item))) => item,
                };
                self.handle_idle_event(item);
            }
        }
        // Último flush best-effort: el notifyclientleftview del propio eco
        // también muta el Book (hallazgo 3).
        if self.book_dirty {
            self.refresh_book(con);
            self.book_dirty = false;
        }
        let _ = self.state_tx.send(ConnState::Closed);
        info!("conexión cerrada");
    }

    /// Mitigación de flood (compartida por el veredicto y `note_flood`).
    fn flood_noted(&mut self) {
        self.limiter.notify_flood();
        self.stats.floods.fetch_add(1, Ordering::Relaxed);
        self.stats.note_rate(self.limiter.current_rate());
        debug!(
            rate = self.limiter.current_rate(),
            "flood: rate reducido a la mitad"
        );
    }

    /// Clasifica y mitiga el flood que delata una línea `error`: flood BAN
    /// tipado por id ([`error_line_is_flood_ban`], error 3331) → pausa
    /// [`BAN_PENALTY`]; flood "normal" delatado por texto → solo la mitad
    /// de rate. El id manda sobre el texto: `id=3331 msg=flood ban` es BAN
    /// aunque el texto también lo diga.
    fn note_error_flood(&mut self, parsed: &ParsedCommand) {
        if error_line_is_flood_ban(parsed) {
            self.flood_noted_ban();
        } else if error_line_is_flood(parsed) {
            self.flood_noted();
        }
    }

    /// Mitigación de flood BAN (error id 3331; compartida por el veredicto,
    /// la línea tardía y el canal lateral): la mitad de rate y el cubo
    /// vacío de [`Actor::flood_noted`] NO bastan — durante la ventana del
    /// ban TODO comando responde 3331, así que el limiter además queda EN
    /// PAUSA hasta `ahora + BAN_PENALTY` (enviar antes solo acumula errores
    /// y puede alargar el castigo del servidor). Publica floods/rate en
    /// `stats` igual que la mitad simple.
    fn flood_noted_ban(&mut self) {
        self.limiter.notify_flood_ban();
        self.stats.floods.fetch_add(1, Ordering::Relaxed);
        self.stats.note_rate(self.limiter.current_rate());
        debug!(
            rate = self.limiter.current_rate(),
            pause = ?self.limiter.ban_wait(),
            "flood BAN (3331): rate a la mitad + limiter en pausa hasta vencer la ventana del ban"
        );
    }

    /// Publica en `stats` el rate SI el limiter ACABA de subir un escalón de
    /// recuperación (ver [`RateLimiter::take_recovered_rate`]): la
    /// recuperación se evalúa dentro del limiter, que no ve los contadores,
    /// así que los dos puntos de espera del actor (`exec_one` y
    /// `burn_epoch_skip`) la republican al pasar por él — el espejo de lo que
    /// hace `flood_noted` con cada bajada.
    fn publish_recovered_rate(&mut self) {
        if let Some(rate) = self.limiter.take_recovered_rate() {
            self.stats.note_rate(rate);
            debug!(rate, "rate recuperado: sube un escalón (30 s sin floods)");
        }
    }

    /// Marca la fase como reconectando (si procede).
    fn mark_reconnecting(&mut self) {
        if *self.state_tx.borrow() != ConnState::Reconnecting {
            let _ = self.state_tx.send(ConnState::Reconnecting);
        }
    }
}

/// Siguiente entrada del actor: una petición de llamador o el siguiente
/// evento del stream (lo que ocurra antes; las peticiones tienen prioridad).
async fn next_input(con: &mut Connection, cmd_rx: &mut mpsc::Receiver<TaskMsg>) -> Input {
    // El stream se liga a una local: el futuro de `next()` lo toma prestado
    // durante todo el select (una expresión suelta sería un temporal).
    let mut events = con.events();
    tokio::select! {
        biased;
        msg = cmd_rx.recv() => match msg {
            Some(msg) => Input::Msg(msg),
            None => Input::ChannelClosed,
        },
        ev = events.next() => match ev {
            Some(Ok(item)) => Input::Event(item),
            Some(Err(e)) => Input::StreamFailed(e.to_string()),
            None => Input::StreamEnded,
        },
    }
}

/// Conecta en un modo concreto y espera el `initserver` (plazo
/// `max(command_timeout, 60 s)`; incluye la subida de nivel de identidad).
/// Genera un hwid único para el intento. Devuelve la causa como cadena (el
/// Display del fork trae id+msg de los rechazos; nunca material privado).
async fn connect_once(params: &ConnectParams, mode: ClientMode) -> Result<Connection, String> {
    let mut options = Connection::build(params.address.as_str())
        .identity(params.identity.clone())
        .name(params.nickname.clone())
        .hardware_id(session_hwid(&params.nickname))
        .raw_command_events(true);
    if mode == ClientMode::Teaspeak {
        // D4: versión/plataforma configurables, sin firma de versión.
        options = options
            .version(Version::Custom {
                platform: params.effective_client_platform().to_owned(),
                version: params.effective_client_version().to_owned(),
                signature: Vec::new(),
            })
            .teaspeak_client(true);
    }

    let mut con = options.connect().map_err(|e| format!("connect: {e}"))?;
    let wait = params.command_timeout.max(MIN_CONNECT_WAIT);
    wait_connected(&mut con, wait).await?;
    Ok(con)
}

/// Espera el primer `BookEvents` (= initserver recibido y Book creado).
/// Tolera la subida de nivel de identidad (eventos, la librería reintenta
/// el handshake sola). `false`/error si el stream acaba antes.
async fn wait_connected(con: &mut Connection, timeout: Duration) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(format!("timeout ({timeout:?}) esperando el initserver"));
        }
        let item = match tokio::time::timeout(remaining, con.events().next()).await {
            Err(_) => return Err(format!("timeout ({timeout:?}) esperando el initserver")),
            Ok(None) => return Err("la conexión terminó antes del initserver".to_owned()),
            Ok(Some(Err(e))) => return Err(format!("durante la conexión: {e}")),
            Ok(Some(Ok(item))) => item,
        };
        match item {
            StreamItem::BookEvents(_) => return Ok(()),
            StreamItem::IdentityLevelIncreasing(level) => {
                info!(level, "el server exige más nivel de identidad: subiendo")
            }
            StreamItem::IdentityLevelIncreased => {
                info!("nivel de identidad subido: reintentando el handshake")
            }
            _ => {}
        }
    }
}

/// Envía `channelsubscribeall` SIN esperar veredicto (caps L): se usa tras
/// una reconexión interna; la respuesta y su línea `error` llegan después y
/// las procesa el bucle como eventos idle (sin exec en vuelo que las
/// reclame). El envío solo progresa mientras se sondea el stream, cosa que
/// el bucle principal hace en cada iteración. Devuelve el handle minteado
/// para que el llamador mantenga el seguimiento de época (hallazgo 7).
fn send_subscribe_all(con: &mut Connection) -> Option<MessageHandle> {
    let Ok(parsed) = parse_command("channelsubscribeall") else {
        return None;
    };
    let out = out_command_from(&parsed);
    match out.send_with_result(con) {
        Ok(handle) => {
            debug!("channelsubscribeall reenviado tras reconectar");
            Some(handle)
        }
        Err(e) => {
            debug!(cause = %e, "channelsubscribeall no se pudo reenviar");
            None
        }
    }
}

/// Drena el burst posterior al initserver (hasta `channellistfinished` o el
/// plazo), difundiendo las notificaciones al canal broadcast.
async fn drain_burst(con: &mut Connection, notify_tx: &broadcast::Sender<ParsedCommand>) {
    let deadline = tokio::time::Instant::now() + BURST_DRAIN_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            debug!("drenaje del burst por plazo (sin channellistfinished)");
            return;
        }
        let item = match tokio::time::timeout(remaining, con.events().next()).await {
            Err(_) | Ok(None) | Ok(Some(Err(_))) => return,
            Ok(Some(Ok(item))) => item,
        };
        if let StreamItem::RawCommand(line) = item
            && let Ok(parsed) = parse_command(&line)
        {
            if parsed.name == "channellistfinished" {
                return;
            }
            if parsed.name.starts_with("notify") {
                let _ = notify_tx.send(parsed);
            }
        }
    }
}

/// Construye el `OutCommand` del cable desde el comando parseado. Omite los
/// `return_code` (los asigna `send_with_result`) y las partes vacías.
fn out_command_from(parsed: &ParsedCommand) -> OutCommand {
    let mut out = OutCommand::new(
        Direction::C2S,
        Flags::empty(),
        PacketType::Command,
        &parsed.name,
    );
    let mut first = true;
    for part in parsed
        .parts
        .iter()
        .filter(|p| !p.fields.is_empty() || !p.flags.is_empty())
    {
        if !first {
            out.start_new_part();
        }
        first = false;
        for (key, value) in &part.fields {
            if key == "return_code" {
                continue;
            }
            // write_arg escapa el valor otra vez: el parseo del builder ya
            // lo desescapó, así que el roundtrip es exacto (probado en codec).
            out.write_arg(key, value);
        }
        // Un flag viaja como nombre sin `=` (el patrón `-teaspeak` del parche
        // 0003); el codec guarda el flag con su `-` inicial.
        for flag in &part.flags {
            out.write_arg(flag, &"");
        }
    }
    out
}

/// Veredicto puro desde la línea `error` cruda: primer id no cero de
/// CUALQUIER parte (TeaSpeak responde a un comando multiparte con UNA línea
/// `error` con una parte por cada parte del comando: un error en una parte
/// posterior no puede esconderse); todas cero = ok.
///
/// Sin `id` en NINGUNA parte (hallazgo 1) no hay veredicto construible y un
/// `Ok` sería FALSO → fallo explícito `Command { id: 0 }` con mensaje claro
/// (id 0 no es un id del server: marca "veredicto imposible"). Un id no
/// numérico cuenta como ausente (mismo tratamiento conservador).
fn verdict_from(error_cmd: &ParsedCommand) -> Result<(), TsError> {
    let mut saw_id = false;
    for part in &error_cmd.parts {
        let Some(id) = part.get("id").and_then(|v| v.parse::<u32>().ok()) else {
            continue;
        };
        saw_id = true;
        if TsError::is_ok(id) {
            continue;
        }
        let msg = part.get("msg").unwrap_or_default().to_owned();
        let failed_permid = part
            .get("failed_permid")
            .and_then(|v| v.parse::<u32>().ok());
        let extra_msg = part.get("extra_msg").map(str::to_owned);
        debug!(id, %msg, "respuesta de error del server");
        return Err(TsError::from_parts(id, &msg, failed_permid, extra_msg));
    }
    if !saw_id {
        // Directo (NO via from_parts: debug-asserta id != 0).
        return Err(TsError::Command {
            id: 0,
            msg: "error line without id field".to_owned(),
            extra_msg: None,
        });
    }
    Ok(())
}

/// `return_code`s presentes en una línea `error`, buscados en TODAS sus
/// partes (hallazgo 1: el fixture los trae en la primera, pero la
/// correlación no depende de eso). Vacío = línea "desnuda": sin
/// correlación posible. Un `return_code` no numérico no cuenta (no puede
/// coincidir con ningún handle).
fn error_line_codes(error_cmd: &ParsedCommand) -> Vec<u16> {
    error_cmd
        .parts
        .iter()
        .filter_map(|p| p.get("return_code"))
        .filter_map(|v| v.parse::<u16>().ok())
        .collect()
}

/// Extiende el código `u16` del handle a `u32` a través de los reinicios del
/// contador del fork (hallazgo 7). El contador del fork es `u16` y:
/// * envuelve en silencio tras 65536 minteos (en release);
/// * se REINICIA a 0 en las reconexiones INTERNAS del fork (mismo stream:
///   `DisconnectedTemporarily` → `BookEvents`).
///
/// Un salto hacia atrás del `u16` señaliza cualquiera de los dos: se abre
/// una época nueva (el código extendido suma 65536) y el llamador salta un
/// rango de códigos. Devuelve `(código extendido, saltó hacia atrás)`.
fn extend_issued_code(last: u32, handle: u16) -> (u32, bool) {
    let last_low = (last & 0xffff) as u16;
    if handle >= last_low {
        (last + u32::from(handle - last_low), false)
    } else {
        ((((last >> 16) + 1) << 16) | u32::from(handle), true)
    }
}

/// ¿La línea es respuesta de un comando de quema de época (hallazgo 7)?
/// (Algún `return_code` de sus partes está en el conjunto de códigos
/// quemados.)
fn is_epoch_burn_line(parsed: &ParsedCommand, burned: &[u16]) -> bool {
    parsed.parts.iter().any(|p| {
        p.get("return_code")
            .and_then(|v| v.parse::<u16>().ok())
            .is_some_and(|code| burned.contains(&code))
    })
}

/// ¿La línea `error` parece un error de flood? Los ids de flood de TeaSpeak
/// SA no están tipados en el fork: la heurística es el texto (msg/extra_msg
/// contiene "flood", sin distinguir mayúsculas). La excepción tipada es el
/// flood BAN ([`error_line_is_flood_ban`], por id). [`BedConnection::note_flood`]
/// cubre los casos que el texto no delate.
fn error_line_is_flood(error_cmd: &ParsedCommand) -> bool {
    error_cmd.parts.iter().any(|part| {
        ["msg", "extra_msg"].iter().any(|key| {
            part.get(key)
                .is_some_and(|value| value.to_ascii_lowercase().contains("flood"))
        })
    })
}

/// `id` numérico de una línea `error`, buscado en CUALQUIERA de sus partes
/// (el patrón de [`error_line_codes`] y de [`verdict_from`]: las partes
/// `|`-separadas llevan cada una su id).
fn error_line_id(error_cmd: &ParsedCommand) -> Option<u32> {
    error_cmd
        .parts
        .iter()
        .find_map(|p| p.get("id").and_then(|v| v.parse::<u32>().ok()))
}

/// Id de error TeaSpeak/TS3 del flood BAN (0x0d03, `flood ban`): el
/// antiflood del servidor baneó esta IP y durante SU ventana (duración que
/// fija el servidor, no anunciada por protocolo) TODOS los comandos fallan
/// con este id. Es la razón de la pausa [`BAN_PENALTY`] del limiter.
const FLOOD_BAN_ERROR_ID: u32 = 3331;

/// ¿La línea `error` es un flood BAN? Id tipado [`FLOOD_BAN_ERROR_ID`]
/// (3331): a diferencia del flood "normal" (el servidor pide frenar y
/// basta bajar el rate), el ban CUELA todo comando hasta vencer su ventana
/// — hay que PAUSAR el limiter, no solo espaciar (evidencia en vivo,
/// docs/perf/report-v2.md §3.4: con el rate ya a la mitad, todo comando
/// siguió fallando con 3331). Variantes contiguas del protocolo, NO tratadas
/// aquí:
/// * 3329 (`connect_failed_banned`): el mismo ban visto en la CONEXIÓN
///   ("connection failed, you are banned") — llega en el handshake, nunca
///   por `exec`; lo cubre el backoff de reconexión, no el limiter.
/// * 3330 (`rename_failed_banned`): "rename failed" — comparte bloque de
///   ids pero NO es antiflood (rechaza un rename por nombre baneado).
fn error_line_is_flood_ban(error_cmd: &ParsedCommand) -> bool {
    error_line_id(error_cmd) == Some(FLOOD_BAN_ERROR_ID)
}

/// Hardware id único por intento de conexión.
///
/// El hwid por defecto del fork es una CONSTANTE para todo el proceso y
/// TeaSpeak limita clones por hwid (`i_client_max_clones_hwid`): sin esto,
/// dos conexiones del mismo proceso se rechazan entre sí con `error id=521`
/// (evidencia 0.4/K). No es cripto (FNV-1a, patrón del spike): solo necesita
/// unicidad, y distinto hwid por intento evita heredar rechazos de clones
/// de un intento anterior. Formato del default del fork: 32hex,32hex.
fn session_hwid(nickname: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seed = format!("{seq}/{nanos}/{nickname}");
    format!(
        "{:016x}{:016x},{:016x}{:016x}",
        fnv64(&format!("{seed}/0")),
        fnv64(&format!("{seed}/1")),
        fnv64(&format!("{seed}/2")),
        fnv64(&format!("{seed}/3")),
    )
}

/// FNV-1a 64 (suficiente para ids únicos; no cripto — patrón del spike).
fn fnv64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in s.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    // Solo los tests de BAN usan la constante; la lib la enlaza por
    // intra-doc ([`BAN_PENALTY`]) sin importarla.
    use crate::ratelimit::BAN_PENALTY;

    fn test_params() -> ConnectParams {
        ConnectParams::new("teaspeak:9987", "[mcp-test] unit", Identity::create())
    }

    /// Contadores de rendimiento ([`ConnStats`]): nota_exec reparte wall
    /// entre rate y net, note_rate publica el rate con precisión de milésimas
    /// y flood/reconnect/bare se leen desde el handle compartido.
    #[test]
    fn conn_stats_reparte_y_publica() {
        let shared = StatsShared::default();
        shared.note_rate(4.0);
        // 250 ms esperando el limiter + 100 ms de red = 350 ms de wall.
        shared.note_exec(Duration::from_millis(250), Duration::from_millis(350));
        shared.floods.fetch_add(1, Ordering::Relaxed);
        shared.reconnects.fetch_add(2, Ordering::Relaxed);
        shared.commands.fetch_add(7, Ordering::Relaxed);

        let stats = ConnStats::from_shared(&shared);
        assert_eq!(stats.rate_wait_ms, 250);
        assert_eq!(stats.net_wait_ms, 100);
        assert_eq!(stats.current_rate, 4.0);
        assert_eq!(stats.floods, 1);
        assert_eq!(stats.reconnects, 2);
        assert_eq!(stats.commands, 7);
        assert_eq!(stats.book_refresh_ms, 0);
    }

    /// El rate fraccionario (p. ej. 1 tras dos floods desde 4) viaja entero
    /// por rate_milli (× 1000).
    #[test]
    fn conn_stats_rate_fraccionario() {
        let shared = StatsShared::default();
        shared.note_rate(0.5);
        assert_eq!(ConnStats::from_shared(&shared).current_rate, 0.5);
        shared.note_rate(2.5);
        assert_eq!(ConnStats::from_shared(&shared).current_rate, 2.5);
    }

    /// flood_noted actualiza floods + rate de una vez (el actor real lo
    /// llama; aquí con el mismo camino para no desincronizar la métrica).
    #[test]
    fn flood_noted_actualiza_los_contadores() {
        let mut actor = test_actor();
        actor.flood_noted(); // 4 → 2
        actor.flood_noted(); // 2 → 1
        let stats = ConnStats::from_shared(&actor.stats);
        // test_actor no publica el rate inicial (no pasa por connect), pero
        // flood_noted sí republica el rate tras cada mitigación.
        assert_eq!(stats.current_rate, 1.0);
        assert_eq!(stats.floods, 2);
    }

    /// bare_error_lines se sincroniza con el atómico al contar.
    #[test]
    fn bare_error_lines_se_sincroniza_con_stats() {
        let mut actor = test_actor();
        let bare = parse_command("error id=0 msg=ok").unwrap();
        actor.error_line_side_channel(&bare);
        actor.error_line_side_channel(&bare);
        assert_eq!(actor.bare_error_lines, 2);
        assert_eq!(ConnStats::from_shared(&actor.stats).bare_error_lines, 2);
    }

    fn test_actor() -> Actor {
        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        drop(cmd_tx);
        let (state_tx, _) = watch::channel(ConnState::Connecting);
        let (notify_tx, _) = broadcast::channel(8);
        Actor {
            params: test_params(),
            cmd_rx,
            state_tx,
            notify_tx,
            limiter: RateLimiter::new(4),
            mode_used: ClientMode::Teaspeak,
            con: None,
            backoff: RECONNECT_BACKOFF_INITIAL,
            book: Arc::new(RwLock::new(BookSnapshot::default())),
            book_dirty: false,
            bare_error_lines: 0,
            issued_code: None,
            epoch_burn_codes: Vec::new(),
            stats: Arc::new(StatsShared::default()),
            last_rate_wait: Duration::ZERO,
        }
    }

    #[test]
    fn connect_params_defaults_y_setters() {
        let params = test_params();
        assert_eq!(params.client_mode, ClientMode::Auto);
        assert_eq!(params.command_timeout, Duration::from_secs(15));
        assert_eq!(params.rate_limit_cmds_per_sec, 4);
        assert_eq!(params.effective_client_version(), DEFAULT_CLIENT_VERSION);
        assert_eq!(params.effective_client_platform(), DEFAULT_CLIENT_PLATFORM);

        let params = ConnectParams::new("h:1", "n", Identity::create())
            .client_mode(ClientMode::Teaspeak)
            .client_version("TeaClient 9.9 x86")
            .client_platform("Windows")
            .rate_limit_cmds_per_sec(2)
            .command_timeout(Duration::from_secs(3));
        assert_eq!(params.client_mode, ClientMode::Teaspeak);
        assert_eq!(params.effective_client_version(), "TeaClient 9.9 x86");
        assert_eq!(params.effective_client_platform(), "Windows");
        assert_eq!(params.rate_limit_cmds_per_sec, 2);
        assert_eq!(params.command_timeout, Duration::from_secs(3));
    }

    #[test]
    fn connect_params_debug_redacta_la_identidad() {
        // Hallazgo de la tarea 1.4: el Debug del Identity del fork imprime
        // la clave privada (EccKeyPrivP256 + base64 de to_short). Nuestro
        // Debug manual no puede contenerla.
        let params = test_params();
        let debug = format!("{params:?}");
        assert!(
            debug.contains("teaspeak:9987") && debug.contains("[mcp-test] unit"),
            "la Debug sí lleva los campos útiles: {debug}"
        );
        assert!(
            debug.contains("<identity: redacted>"),
            "la identidad va redactada: {debug}"
        );
        assert!(!debug.contains("EccKey"), "fuga de material de identidad");
        // Documenta por qué el Debug es manual: si upstream arregla su
        // Debug, este assert salta y se puede derivar.
        assert!(
            format!("{:?}", params.identity).contains("EccKey"),
            "el Debug del Identity del fork debe seguir considerándose inseguro"
        );
    }

    #[test]
    fn session_hwid_unico_y_formato_del_fork() {
        let a = session_hwid("[mcp-test] a");
        let b = session_hwid("[mcp-test] a"); // mismo nickname: igualmente único
        assert_ne!(a, b);
        for hwid in [a, b] {
            let (left, right) = hwid.split_once(',').expect("coma separadora");
            assert_eq!(left.len(), 32, "bloque izquierdo de 32 hex: {hwid}");
            assert_eq!(right.len(), 32, "bloque derecho de 32 hex: {hwid}");
            assert!(
                left.chars()
                    .chain(right.chars())
                    .all(|c| c.is_ascii_hexdigit()),
                "solo dígitos hex: {hwid}"
            );
        }
    }

    #[test]
    fn out_command_wire_escapa_y_quita_return_code() {
        // El builder con return_code y valores que necesitan escape completo.
        let builder = CommandBuilder::new("channelcreate")
            .arg("channel_name", "[mcp-test] root niño")
            .arg("channel_topic", "a|b/c")
            .return_code(9);
        let parsed = parse_command(&builder.to_line()).unwrap();
        let out = out_command_from(&parsed);
        let wire = String::from_utf8(out.into_packet().content().to_vec()).unwrap();
        // Sin return_code (lo asigna send_with_result) y con los escapes TS3
        // exactos del cable (espacio, |, /; la ñ viaja cruda UTF-8).
        assert_eq!(
            wire,
            "channelcreate channel_name=[mcp-test]\\sroot\\sniño channel_topic=a\\pb\\/c"
        );
    }

    #[test]
    fn out_command_flags_y_lotes_como_en_el_cable() {
        let entries = ["b_playlist_create", "b_video_screen"].map(|permsid| {
            CommandBuilder::new("")
                .arg("permsid", permsid)
                .arg("permvalue", "1")
                .flag("permskip")
        });
        let builder = CommandBuilder::new("servergroupaddperm")
            .arg("sgid", "43")
            .batch(entries);
        let parsed = parse_command(&builder.to_line()).unwrap();
        let out = out_command_from(&parsed);
        let wire = String::from_utf8(out.into_packet().content().to_vec()).unwrap();
        assert_eq!(
            wire,
            "servergroupaddperm sgid=43 permsid=b_playlist_create permvalue=1 -permskip\
             |permsid=b_video_screen permvalue=1 -permskip"
        );
        // Comando sin argumentos: solo el nombre (el return_code lo añade
        // send_with_result).
        let parsed = parse_command("servergrouplist").unwrap();
        let out = out_command_from(&parsed);
        let wire = String::from_utf8(out.into_packet().content().to_vec()).unwrap();
        assert_eq!(wire, "servergrouplist");
    }

    #[test]
    fn verdict_ok_y_error_en_parte_posterior() {
        let mut actor = test_actor();
        let mut lines: Vec<ExecLine> = vec![(
            "notifyservergrouplist".to_owned(),
            vec![Part {
                fields: vec![("sgid".to_owned(), "1".to_owned())],
                flags: Vec::new(),
            }],
        )];

        // Ok simple con return_code ecoado: devuelve Ok y conserva las
        // líneas recogidas de la respuesta.
        let ok = parse_command("error id=0 msg=ok return_code=7").unwrap();
        let verdict = actor.exec_raw_line(ok, MessageHandle(7), &mut lines);
        assert!(matches!(verdict, Some(Ok(()))), "id=0 es ok: {verdict:?}");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].1[0].get("sgid"), Some("1"));

        // TeaSpeak multiparte: la primera parte ok, el error en una parte
        // POSTERIOR (evidencia del spike: una línea error por comando).
        let line = parse_command(
            "error id=0 msg=ok return_code=7|id=2568 \
             msg=insufficient\\sclient\\spermissions failed_permid=83",
        )
        .unwrap();
        let err = actor
            .exec_raw_line(line, MessageHandle(7), &mut lines)
            .expect("la línea error cierra la espera")
            .expect_err("la parte posterior manda");
        assert!(
            matches!(
                err,
                TsError::InsufficientPermissions {
                    failed_permid: Some(83),
                    ..
                }
            ),
            "veredicto inesperado: {err:?}"
        );
    }

    #[test]
    fn verdict_descarta_linea_tardia_y_la_bare_no_cierra() {
        // (1) Respuesta tardía de un comando que agotó plazo: el return_code
        // NO es del comando en vuelo → se descarta (None) y no se tocan las
        // líneas recogidas.
        let mut actor = test_actor();
        let mut lines: Vec<ExecLine> = Vec::new();
        let stale = parse_command("error id=0 msg=ok return_code=99").unwrap();
        assert!(
            actor
                .exec_raw_line(stale, MessageHandle(7), &mut lines)
                .is_none(),
            "la línea de otro comando se descarta"
        );
        assert!(lines.is_empty());

        // (2) Línea error "desnuda" (sin return_code en NINGUNA parte,
        // hallazgo 1): ya NO es veredicto — NO cierra la espera, se cuenta
        // como bare y su texto de flood SÍ mitiga el rate. (El código viejo
        // la aceptaba como veredicto por los comandos en serie.)
        assert_eq!(actor.limiter.current_rate(), 4.0);
        let bare = parse_command("error id=524 msg=client\\sis\\sflooding").unwrap();
        assert!(
            actor
                .exec_raw_line(bare, MessageHandle(7), &mut lines)
                .is_none(),
            "la línea desnuda no cierra la espera"
        );
        assert_eq!(actor.bare_error_lines, 1, "la línea desnuda se cuenta");
        assert!(lines.is_empty(), "no se recogió nada");
        assert_eq!(
            actor.limiter.current_rate(),
            2.0,
            "el flood del texto mitiga"
        );

        // (3) La espera sigue abierta: la respuesta REAL correlacionada la
        // cierra con Ok y con las líneas recogidas intactas (en vivo, entre
        // (2) y (3) el bucle de exec_one simplemente sigue sondeando el
        // stream: el diseño interno no permite inyectar eventos, pero el
        // flujo por exec_raw_line es idéntico).
        let notify = parse_command("notifychannelcreated cid=6 channel_name=x").unwrap();
        assert!(
            actor
                .exec_raw_line(notify, MessageHandle(7), &mut lines)
                .is_none()
        );
        let coded = parse_command("error id=0 msg=ok return_code=7").unwrap();
        let verdict = actor.exec_raw_line(coded, MessageHandle(7), &mut lines);
        assert!(
            matches!(verdict, Some(Ok(()))),
            "la respuesta real cierra la espera: {verdict:?}"
        );
        assert_eq!(lines.len(), 1, "la notify recogida está en el resultado");
    }

    #[test]
    fn verdict_nuestro_codigo_sin_id_es_fallo() {
        // Línea error con NUESTRO return_code pero sin `id` en NINGUNA parte
        // (hallazgo 1): sin id no hay veredicto construible y un Ok sería
        // FALSO → fallo explícito Command{id: 0} con mensaje claro.
        let mut actor = test_actor();
        let mut lines: Vec<ExecLine> = Vec::new();
        let line = parse_command("error msg=weird return_code=7").unwrap();
        let verdict = actor
            .exec_raw_line(line, MessageHandle(7), &mut lines)
            .expect("con nuestro código la línea cierra la espera");
        match verdict {
            Err(TsError::Command { id: 0, msg, .. }) => {
                assert!(!msg.is_empty(), "mensaje claro: {msg}");
            }
            other => panic!("esperaba Command{{id: 0}}, llegó {other:?}"),
        }
        // id presente pero no numérico en todas las partes = ausente →
        // mismo fallo conservador.
        let line = parse_command("error id=xx msg=raro return_code=7").unwrap();
        let verdict = actor
            .exec_raw_line(line, MessageHandle(7), &mut lines)
            .expect("cierra la espera");
        assert!(
            matches!(verdict, Err(TsError::Command { id: 0, .. })),
            "id no numérico cuenta como ausente: {verdict:?}"
        );
    }

    #[test]
    fn verdict_return_code_en_cualquier_parte_cierra() {
        // La correlación busca el return_code en TODAS las partes (hallazgo
        // 1): el fixture lo trae en la primera, pero una parte posterior
        // también correlaciona.
        let mut actor = test_actor();
        let mut lines: Vec<ExecLine> = Vec::new();
        let line = parse_command("error id=0 msg=ok|id=0 msg=ok return_code=7").unwrap();
        let verdict = actor.exec_raw_line(line, MessageHandle(7), &mut lines);
        assert!(
            matches!(verdict, Some(Ok(()))),
            "correlación por cualquier parte: {verdict:?}"
        );
        // Un código ajeno en una parte NO descarta la línea si OTRA parte
        // trae el nuestro.
        let line = parse_command("error id=0 return_code=99|id=0 return_code=7").unwrap();
        let verdict = actor.exec_raw_line(line, MessageHandle(7), &mut lines);
        assert!(
            matches!(verdict, Some(Ok(()))),
            "nuestro código en una parte posterior manda: {verdict:?}"
        );
    }

    #[test]
    fn error_line_codes_busca_en_todas_las_partes() {
        // Caso real del fixture: return_code en la primera parte.
        let line = parse_command("error id=0 msg=ok return_code=7").unwrap();
        assert_eq!(error_line_codes(&line), vec![7]);
        // En una parte posterior (defensa, hallazgo 1).
        let line = parse_command("error id=0 msg=ok|id=0 msg=ok return_code=7").unwrap();
        assert_eq!(error_line_codes(&line), vec![7]);
        // Varias partes con códigos distintos: todos.
        let line = parse_command("error id=0 return_code=3|id=0 return_code=7").unwrap();
        assert_eq!(error_line_codes(&line), vec![3, 7]);
        // Desnuda: sin return_code en ninguna parte → vacío (no correlaciona).
        let line = parse_command("error id=521 msg=too\\smany\\sclones").unwrap();
        assert!(error_line_codes(&line).is_empty());
        // return_code no numérico: no correlaciona.
        let line = parse_command("error id=0 return_code=zzz").unwrap();
        assert!(error_line_codes(&line).is_empty());
    }

    #[test]
    fn verdict_mapas_ids_conocidos() {
        let mut actor = test_actor();
        let mut lines: Vec<ExecLine> = Vec::new();
        // 1281 → Empty.
        let line =
            parse_command("error id=1281 msg=sql\\sempty\\sresult\\sset return_code=2").unwrap();
        let err = actor
            .exec_raw_line(line, MessageHandle(2), &mut lines)
            .expect("cierra la espera")
            .expect_err("1281 es error");
        assert!(matches!(err, TsError::Empty { .. }));
        // Id desconocido → Command con extra_msg.
        let line =
            parse_command("error id=9999 msg=mystery extra_msg=detail return_code=3").unwrap();
        let err = actor
            .exec_raw_line(line, MessageHandle(3), &mut lines)
            .expect("cierra la espera")
            .expect_err("9999 es error");
        assert!(
            matches!(err, TsError::Command { id: 9999, ref extra_msg, .. }
            if extra_msg.as_deref() == Some("detail"))
        );
    }

    #[test]
    fn verdict_flood_mitiga_el_rate() {
        let mut actor = test_actor();
        let mut lines: Vec<ExecLine> = Vec::new();
        assert_eq!(actor.limiter.current_rate(), 4.0);
        // El id tipado 3331 (flood ban) además PAUSA el limiter (ver
        // verdict_flood_ban_mitiga_y_deja_el_limiter_en_pausa); aquí solo
        // se mira el rate.
        let line = parse_command("error id=3331 msg=flood\\sban return_code=2").unwrap();
        let err = actor
            .exec_raw_line(line, MessageHandle(2), &mut lines)
            .expect("cierra la espera")
            .expect_err("3331 es error");
        assert!(matches!(err, TsError::Command { id: 3331, .. }));
        assert_eq!(
            actor.limiter.current_rate(),
            2.0,
            "el rate se reduce a la mitad"
        );
        // extra_msg también dispara la heurística.
        let line =
            parse_command("error id=521 msg=too\\smany\\sclones extra_msg=flooded return_code=4")
                .unwrap();
        let _ = actor
            .exec_raw_line(line, MessageHandle(4), &mut lines)
            .expect("cierra la espera")
            .expect_err("521 es error");
        assert_eq!(actor.limiter.current_rate(), 1.0, "piso de 1/s");
    }

    #[test]
    fn error_line_is_flood_ban_distingue_el_id() {
        // Id tipado 3331 → ban, haya o no texto de flood: el id manda.
        let ban = parse_command("error id=3331 msg=flood\\sban return_code=2").unwrap();
        assert!(error_line_is_flood_ban(&ban));
        let silencioso = parse_command("error id=3331 msg=mystery return_code=2").unwrap();
        assert!(
            error_line_is_flood_ban(&silencioso),
            "el id basta para tipar el BAN"
        );
        // Familia contigua pero NO flood ban por exec: 3329 =
        // connect_failed_banned (solo en el handshake; lo cubre el backoff
        // de reconexión) y 3330 = rename_failed_banned (rename rechazado,
        // no antiflood). El flood textual 524 tampoco es ban.
        for line in [
            "error id=3329 msg=connection\\sfailed\\syou\\sare\\sbanned return_code=1",
            "error id=3330 msg=rename\\sfailed return_code=1",
            "error id=524 msg=client\\sis\\sflooding return_code=1",
        ] {
            let parsed = parse_command(line).unwrap();
            assert!(!error_line_is_flood_ban(&parsed), "{line}");
        }
    }

    #[test]
    fn verdict_flood_ban_mitiga_y_deja_el_limiter_en_pausa() {
        let mut actor = test_actor();
        let mut lines: Vec<ExecLine> = Vec::new();
        assert_eq!(actor.limiter.current_rate(), 4.0);
        let line = parse_command("error id=3331 msg=flood\\sban return_code=2").unwrap();
        let err = actor
            .exec_raw_line(line, MessageHandle(2), &mut lines)
            .expect("cierra la espera")
            .expect_err("3331 es error");
        assert!(matches!(err, TsError::Command { id: 3331, .. }));
        // Mitigación publicada en stats, igual que la mitad simple…
        let stats = ConnStats::from_shared(&actor.stats);
        assert_eq!(stats.current_rate, 2.0);
        assert_eq!(stats.floods, 1);
        // …y ADEMÁS la pausa: la ventana del ban queda activa ~BAN_PENALTY
        // (tiempo real con cotas amplias: el aviso acaba de anclarse).
        let wait = actor
            .limiter
            .ban_wait()
            .expect("el ban deja la ventana activa");
        assert!(wait <= BAN_PENALTY, "acaba de anclarse: {wait:?}");
        assert!(
            wait > Duration::from_secs(55),
            "queda ~60 s de ventana: {wait:?}"
        );

        // El flood textual SIN ban (524) sigue siendo la mitad simple: sin
        // ventana de pausa.
        let mut actor = test_actor();
        let line = parse_command("error id=524 msg=client\\sis\\sflooding return_code=3").unwrap();
        let _ = actor
            .exec_raw_line(line, MessageHandle(3), &mut lines)
            .expect("cierra la espera")
            .expect_err("524 es error");
        assert_eq!(actor.limiter.current_rate(), 2.0);
        assert!(actor.limiter.ban_wait().is_none(), "sin ban no hay pausa");
    }

    #[test]
    fn error_line_is_flood_distingue_texto() {
        let flood = parse_command("error id=10 msg=Flood\\sprotection return_code=1").unwrap();
        assert!(error_line_is_flood(&flood), "mayúsculas también cuentan");
        let other =
            parse_command("error id=2568 msg=insufficient\\spermissions return_code=1").unwrap();
        assert!(!error_line_is_flood(&other));
        // Sin msg en ninguna parte: no es flood.
        let bare = parse_command("error id=1 return_code=1").unwrap();
        assert!(!error_line_is_flood(&bare));
    }

    #[test]
    fn builder_vacio_no_produce_linea_enviable() {
        // Un builder sin nombre/args produce una línea vacía: no parsea, y
        // exec_one lo rechaza con Unsupported antes de tocar la red.
        let empty = CommandBuilder::new("");
        assert!(parse_command(&empty.to_line()).is_err());
        // Con nombre pero sin args sí (el return_code lo añade la capa).
        let parsed = parse_command(&CommandBuilder::new("servergrouplist").to_line()).unwrap();
        assert_eq!(parsed.name, "servergrouplist");
    }

    #[test]
    fn backoff_duplica_con_techo() {
        let mut actor = test_actor();
        assert_eq!(actor.backoff, RECONNECT_BACKOFF_INITIAL);
        actor.backoff = actor.backoff.saturating_mul(2).min(RECONNECT_BACKOFF_MAX);
        assert_eq!(actor.backoff, Duration::from_secs(2));
        actor.backoff = actor
            .backoff
            .saturating_mul(2)
            .min(RECONNECT_BACKOFF_MAX)
            .saturating_mul(2)
            .min(RECONNECT_BACKOFF_MAX)
            .saturating_mul(2)
            .min(RECONNECT_BACKOFF_MAX);
        assert_eq!(actor.backoff, Duration::from_secs(16));
        // Techo.
        let mut backoff = Duration::from_secs(16);
        for _ in 0..10 {
            backoff = backoff.saturating_mul(2).min(RECONNECT_BACKOFF_MAX);
        }
        assert_eq!(backoff, RECONNECT_BACKOFF_MAX);
    }

    // ---- Épocas de return_code (hallazgo 7) ----

    #[test]
    fn extend_issued_code_avance_envolvente_y_reset() {
        // Avance normal: misma época, el u16 crece.
        assert_eq!(extend_issued_code(0, 1), (1, false));
        assert_eq!(extend_issued_code(4213, 4214), (4214, false));
        assert_eq!(extend_issued_code(5, 5), (5, false));
        // Envolvente del u16 del fork (65535 → 0): época nueva.
        assert_eq!(extend_issued_code(u32::from(u16::MAX), 0), (0x1_0000, true));
        // Reset interno del fork (va hacia atrás sin envolvente): época nueva.
        assert_eq!(extend_issued_code(4213, 0), (0x1_0000, true));
        // Épocas posteriores: el envolvente suma de nuevo.
        assert_eq!(extend_issued_code(0x1_0000 + 5, 7), (0x1_0007, false));
        assert_eq!(extend_issued_code(0x2_0000 + 4213, 0), (0x3_0000, true));
    }

    #[test]
    fn note_code_ancla_avanza_y_detecta_el_reset() {
        let mut actor = test_actor();
        // Primer código de la conexión: ancla el seguimiento, sin reset.
        assert!(!actor.note_code(0));
        assert_eq!(actor.issued_code, Some(0));
        assert!(!actor.note_code(1));
        assert_eq!(actor.issued_code, Some(1));
        // Pre-envolvente: el PRÓXIMO minteo envolvería el u16.
        actor.issued_code = Some(u32::from(u16::MAX));
        assert!(actor.next_code_wraps());
        actor.issued_code = Some(5);
        assert!(!actor.next_code_wraps());
        actor.issued_code = None;
        assert!(!actor.next_code_wraps());
        // Reset detectado a posteriori (salto hacia atrás): época nueva.
        actor.issued_code = Some(5);
        assert!(actor.note_code(0));
        assert_eq!(actor.issued_code, Some(0x1_0000));
    }

    #[test]
    fn is_epoch_burn_line_filtra_respuestas_de_quema() {
        let burned = [0u16, 1, 2];
        let line = parse_command("version=1.5.6 build=1 return_code=1").unwrap();
        assert!(is_epoch_burn_line(&line, &burned));
        let line = parse_command("version=1.5.6 build=1 return_code=9").unwrap();
        assert!(!is_epoch_burn_line(&line, &burned));
        // Sin return_code: no es de una quema.
        let line = parse_command("version=1.5.6 build=1").unwrap();
        assert!(!is_epoch_burn_line(&line, &burned));
        // Y en exec_raw_line: la respuesta de la quema no contamina.
        let mut actor = test_actor();
        actor.epoch_burn_codes = vec![1];
        let mut lines: Vec<ExecLine> = Vec::new();
        let burn = parse_command("version=1.5.6 return_code=1").unwrap();
        assert!(
            actor
                .exec_raw_line(burn, MessageHandle(7), &mut lines)
                .is_none()
        );
        assert!(lines.is_empty(), "la respuesta de la quema se descarta");
    }

    // ---- Topes de volumen del exec (hallazgo 3) ----

    #[test]
    fn exec_volume_topes_lineas_y_bytes() {
        // Líneas: hasta EXEC_MAX_LINES vale, la siguiente falla.
        let mut volume = ExecVolume::default();
        for i in 0..EXEC_MAX_LINES {
            assert!(volume.record(1), "línea {i} dentro del tope");
        }
        assert!(
            !volume.record(1),
            "la línea {} excede el tope",
            EXEC_MAX_LINES + 1
        );
        assert_eq!(volume.lines, EXEC_MAX_LINES + 1);
        // Bytes: una sola línea por encima de 1 MiB falla.
        let mut volume = ExecVolume::default();
        assert!(!volume.record(EXEC_MAX_BYTES + 1));
        // Acumulado: 512 líneas de 2 KiB = 1 MiB exacto al borde.
        let mut volume = ExecVolume::default();
        for _ in 0..EXEC_MAX_LINES {
            assert!(volume.record(EXEC_MAX_BYTES / EXEC_MAX_LINES));
        }
        assert!(!volume.record(1), "un byte más supera el total");
    }

    #[test]
    fn response_volume_error_es_command_id_cero() {
        let e = response_volume_error(600, 2_000_000);
        match &e {
            TsError::Command { id, msg, extra_msg } => {
                assert_eq!(*id, 0, "id 0 = no es un id del server");
                assert_eq!(msg, "response volume limit exceeded");
                let extra = extra_msg
                    .as_deref()
                    .expect("el extra_msg lleva las cuentas");
                assert!(
                    extra.contains("600") && extra.contains("2000000"),
                    "{extra}"
                );
            }
            other => panic!("esperaba Command, llegó {other:?}"),
        }
    }

    // ---- Topes del Book y coalescing del refresco (hallazgo 3) ----

    #[test]
    fn capped_recorta_al_tope_y_deja_pasar_lo_menor() {
        let big: Vec<u32> = (0..(BOOK_MAX_CHANNELS + 7) as u32).collect();
        let cut = capped(big, BOOK_MAX_CHANNELS, "channels");
        assert_eq!(cut.len(), BOOK_MAX_CHANNELS, "recorte exacto al tope");
        assert_eq!(cut.first(), Some(&0), "conserva desde el principio");
        let small = capped(vec![1u32, 2], BOOK_MAX_CHANNELS, "channels");
        assert_eq!(small, vec![1, 2], "por debajo del tope pasa entero");
    }

    #[test]
    fn flood_de_notify_en_idle_marca_sucio_y_sobrevive() {
        // Ráfaga sintética de notifychannelcreated (hallazgo 3): el Book
        // queda MARCADO sucio (un solo flush por lote lo recogerá, no uno
        // por evento) y el actor sobrevive; sin flush, la copia compartida
        // NO crece (memoria acotada aunque el fork haya envenenado su Book
        // interno). Con conexión real no se puede inyectar en el stream:
        // este es el seam interno (handle_idle_event sin conexión).
        let mut actor = test_actor();
        for i in 0..5000u32 {
            let line = format!("notifychannelcreated cid={i} cpid=0 channel_name=flood\\s{i}");
            actor.handle_idle_event(StreamItem::RawCommand(line));
        }
        assert!(actor.book_dirty, "la ráfaga marcó el Book sucio");
        assert_eq!(
            book_read(&actor.book).channels.len(),
            0,
            "sin flush la copia no crece"
        );
        // Una línea que NO muta el Book no lo marca.
        let mut actor = test_actor();
        actor.handle_idle_event(StreamItem::RawCommand(
            "notifytextmessage targetmode=1 msg=hola".to_owned(),
        ));
        assert!(!actor.book_dirty);
    }

    #[test]
    fn lineas_error_idle_van_al_canal_lateral() {
        let mut actor = test_actor();
        // Desnudas en idle (hallazgo 1): se cuentan, no son veredicto y no
        // tocan el Book.
        actor.handle_idle_event(StreamItem::RawCommand(
            "error id=530 msg=join\\srate".to_owned(),
        ));
        actor.handle_idle_event(StreamItem::RawCommand("error id=0 msg=ok".to_owned()));
        assert_eq!(actor.bare_error_lines, 2);
        assert!(!actor.book_dirty);
        // Con return_code (tardía real): solo flood-check, no cuenta.
        actor.handle_idle_event(StreamItem::RawCommand(
            "error id=0 msg=ok return_code=9".to_owned(),
        ));
        assert_eq!(actor.bare_error_lines, 2);
        // Flood BAN (id tipado 3331) en idle: mitiga el rate Y deja el
        // limiter en pausa (ventana del ban activa).
        assert_eq!(actor.limiter.current_rate(), 4.0);
        actor.handle_idle_event(StreamItem::RawCommand("error id=3331 msg=flood".to_owned()));
        assert_eq!(actor.limiter.current_rate(), 2.0);
        assert!(
            actor.limiter.ban_wait().is_some(),
            "el ban (3331) deja la ventana del limiter activa"
        );
    }

    // ---- Snapshot del Book (tarea 2.2) ----

    #[test]
    fn book_mutating_distingue_las_lineas() {
        // Notificaciones que mutan el Book del fork…
        for name in [
            "channellist",
            "notifychannelcreated",
            "notifychanneldeleted",
            "notifychannelmoved",
            "notifychanneledited",
            "notifycliententerview",
            "notifyclientleftview",
            "notifyclientmoved",
            "notifyclientupdated",
            "notifyservergrouplist",
            "notifychannelgrouplist",
        ] {
            assert!(book_mutating(name), "{name} debe mutar el Book");
        }
        // …y las que no (respuestas de lectura, chats, tokenlist…).
        for name in [
            "notifyclientneededpermissions",
            "notifytokenlist",
            "notifypermissionlist",
            "notifytextmessage",
            "notifychannelsubscribed",
            "error",
        ] {
            assert!(!book_mutating(name), "{name} no muta el Book");
        }
    }

    #[test]
    fn max_clients_raw_mapea_ilimitado_y_heredado() {
        // El cable viaja con -1 para ilimitado (caps A: channel_maxclients=-1
        // con channel_flag_maxclients_unlimited=1).
        assert_eq!(max_clients_raw(MaxClients::Unlimited), Some(-1));
        assert_eq!(max_clients_raw(MaxClients::Limited(24)), Some(24));
        // Heredado se expresa con flags, no con número.
        assert_eq!(max_clients_raw(MaxClients::Inherited), None);
    }

    #[test]
    fn wire_codec_y_group_type_siguen_el_protocolo() {
        // Códec: el fixture crea canales con channel_codec=4 (OpusVoice).
        assert_eq!(wire_codec(Codec::CeltMono), 3);
        assert_eq!(wire_codec(Codec::OpusVoice), 4);
        assert_eq!(wire_codec(Codec::OpusMusic), 5);
        // type: 0 plantilla · 1 normal · 2 query (caps A/B).
        assert_eq!(group_type_id(GroupType::Template), 0);
        assert_eq!(group_type_id(GroupType::Regular), 1);
        assert_eq!(group_type_id(GroupType::Query), 2);
    }

    #[test]
    fn non_zero_mapea_raiz_y_orden_cero() {
        // cpid=0 es raíz; order=0 es "primero de sus hermanos"; ambos None
        // en el snapshot (patrón del spike 0.2/0.4).
        assert_eq!(non_zero_u32(0), None);
        assert_eq!(non_zero_u32(6), Some(6));
        assert_eq!(non_zero_u64(0), None);
        assert_eq!(non_zero_u64(5), Some(5));
    }

    #[test]
    fn book_read_write_sobre_copia_default() {
        // El handle lee una copia clonada; el escritor la sustituye entera.
        let lock = RwLock::new(BookSnapshot::default());
        assert_eq!(book_read(&lock), BookSnapshot::default());
        let snapshot = BookSnapshot {
            own_clid: 7,
            channels: vec![ChannelSnapshot {
                cid: 1,
                name: "Default Channel".into(),
                flag_default: true,
                ..ChannelSnapshot::default()
            }],
            ..BookSnapshot::default()
        };
        book_write(&lock, snapshot.clone());
        assert_eq!(book_read(&lock), snapshot);
        assert_eq!(book_read(&lock).channels.len(), 1);
    }
}
