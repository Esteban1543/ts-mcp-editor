//! Resolución de referencias → ids concretos (tarea 2.4 del plan).
//!
//! Las tools de la Fase 5 reciben de la IA cadenas libres (`"Lobby/Sub"`,
//! `"Server Admin"`, un uid base64) y necesitan ids numéricos para construir
//! [`PermTarget`](crate::model::PermTarget) y llamar a [`ServerApi`]. Este
//! módulo convierte unas en otras contra la API (genérico `impl ServerApi`,
//! nunca `dyn`):
//!
//! - [`ChannelRef`]: id numérico, nombre simple o ruta `Padre/Hijo/Nieto`.
//! - [`GroupRef`]: id numérico o nombre EXACTO (case-sensitive: los nombres
//!   de grupo de TS3/TeaSpeak distinguen mayúsculas).
//! - [`ClientLookup`]: cldbid, UID base64 o nickname exacto (nombre elegido
//!   distinto de [`crate::model::ClientRef`], que es la FILA resultante).
//!
//! UX de errores (contrato con la IA que llama):
//! - [`ResolveError::NotFound`] incluye una `hint` con las entidades que SÍ
//!   hay en el nivel consultado, para que la IA se autocorrije sin otra
//!   pasada de lectura.
//! - [`ResolveError::Ambiguous`] lista los candidatos (`cid=` / `sgid=` /
//!   `cgid=` / `cldbid=` + nombre [+ prefijo de uid]) para que elija el id
//!   concreto.
//!
//! Normalización: SOLO se elimina U+0332 (COMBINING LOW LINE, que el modo
//! ts3 inserta en algunos nombres) antes de comparar; NO hay plegado de
//! mayúsculas ni de acentos. Se reutiliza
//! [`crate::catalog::Catalog::normalize`] (tarea 2.3), que ya es pública.

use bed_conn::error::TsError;

use crate::api::{ApiError, ServerApi};
use crate::catalog::Catalog;
use crate::model::{Channel, ClientRef, Group, GroupKind};

/// Etiquetas `what` de [`ResolveError`] (estables; las tools las traducen).
const WHAT_CHANNEL: &str = "channel";
const WHAT_SERVER_GROUP: &str = "server group";
const WHAT_CHANNEL_GROUP: &str = "channel group";
const WHAT_CLIENT: &str = "client";

// ---------------------------------------------------------------- tipos ----

/// Referencia a un canal: id numérico, nombre simple o ruta `Padre/Hijo`.
///
/// Un nombre de canal que contenga `/` literal NO es referenciable por ruta
/// (el `/` siempre parte segmentos): hay que usar su id. Un nombre que sea
/// todo dígitos se parsea como id (prioridad numérica del parseo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRef {
    /// cid numérico; se verifica contra el árbol al resolver.
    Id(u32),
    /// Nombre simple o ruta `Padre/Hijo`; exacta por segmento.
    Path(String),
}

impl ChannelRef {
    /// Parsea UNA cadena de entrada: `123` → [`ChannelRef::Id`]; cualquier
    /// otra cosa (con `/`, con letras, vacía…) → [`ChannelRef::Path`]. La
    /// cadena se recorta (trim). Vacía → [`ResolveError::InvalidInput`].
    pub fn parse(input: &str) -> Result<Self, ResolveError> {
        let s = input.trim();
        if s.is_empty() {
            return Err(ResolveError::InvalidInput(
                "empty channel reference".to_owned(),
            ));
        }
        Ok(match s.parse::<u32>() {
            Ok(id) => ChannelRef::Id(id),
            Err(_) => ChannelRef::Path(s.to_owned()),
        })
    }
}

/// Referencia a un grupo: id numérico o nombre exacto.
///
/// El match por nombre es EXACTO y CASE-SENSITIVE (convención TS3: "VIP" no
/// encuentra "vip"), sin prefijos ni substrings; solo se normaliza U+0332.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupRef {
    /// sgid (Server) o cgid (Channel) numérico.
    Id(u32),
    /// Nombre exacto (case-sensitive).
    Name(String),
}

impl GroupRef {
    /// Parsea UNA cadena: `42` → [`GroupRef::Id`]; cualquier otra cosa →
    /// [`GroupRef::Name`] (trim incluido). Vacía → [`ResolveError::InvalidInput`].
    pub fn parse(input: &str) -> Result<Self, ResolveError> {
        let s = input.trim();
        if s.is_empty() {
            return Err(ResolveError::InvalidInput(
                "empty group reference".to_owned(),
            ));
        }
        Ok(match s.parse::<u32>() {
            Ok(id) => GroupRef::Id(id),
            Err(_) => GroupRef::Name(s.to_owned()),
        })
    }
}

/// Referencia a un cliente de la base: cldbid, UID o nickname.
///
/// Nombre distinto de [`crate::model::ClientRef`] (la fila que devuelve la
/// resolución); el alias del brief era `ClientRefIn`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientLookup {
    /// cldbid numérico → `clientdbinfo`.
    DbId(u32),
    /// UID base64 → `clientdbfind -uid` (match exacto por uid).
    Uid(String),
    /// Nickname EXACTO (case-sensitive y completo; `clientdbfind` por patrón
    /// es substring/case-insensitive y el filtro exacto se aplica aquí).
    Nickname(String),
}

impl ClientLookup {
    /// Parsea UNA cadena trimada:
    /// - todo dígitos → [`ClientLookup::DbId`] (prioridad numérica);
    /// - ≥ 20 chars, sin espacios y solo alfabeto base64 (`A-Za-z0-9+/=`) →
    ///   [`ClientLookup::Uid`] (los uids de TS3 son base64 de ~27 chars);
    /// - cualquier otra cosa → [`ClientLookup::Nickname`].
    pub fn parse(input: &str) -> Result<Self, ResolveError> {
        let s = input.trim();
        if s.is_empty() {
            return Err(ResolveError::InvalidInput(
                "empty client reference".to_owned(),
            ));
        }
        if let Ok(id) = s.parse::<u32>() {
            return Ok(ClientLookup::DbId(id));
        }
        if looks_like_uid(s) {
            return Ok(ClientLookup::Uid(s.to_owned()));
        }
        Ok(ClientLookup::Nickname(s.to_owned()))
    }
}

/// Heurística de uid: base64 (≥ 20 chars, sin espacios). El filtro de
/// alfabeto ASCII descarta también cualquier nickname con unicode.
fn looks_like_uid(s: &str) -> bool {
    s.len() >= 20
        && !s.chars().any(char::is_whitespace)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
}

// --------------------------------------------------------------- errores ----

/// Error de resolución (tarea 2.4). `Display` legible en EN para la IA.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// La referencia no corresponde a ninguna entidad del servidor; `hint`
    /// lista las entidades reales del nivel consultado.
    #[error(
        "not found: {what} '{reference}'{}",
        .hint.as_deref().map(|h| format!("; {h}")).unwrap_or_default()
    )]
    NotFound {
        what: &'static str,
        reference: String,
        hint: Option<String>,
    },
    /// La referencia coincide con varias entidades; `candidates` trae cada
    /// una con su id concreto para desambiguar sin otra lectura.
    #[error(
        "ambiguous: {what} '{reference}' matches {} candidate(s): {}",
        .candidates.len(),
        .candidates.join("; ")
    )]
    Ambiguous {
        what: &'static str,
        reference: String,
        candidates: Vec<String>,
    },
    /// La referencia en sí no es válida (vacía, segmento vacío en una ruta…).
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Error de servidor/transporte, propagado tal cual ([`ApiError`]).
    #[error(transparent)]
    Api(#[from] ApiError),
}

// ------------------------------------------------------------ resolución ----

/// Resuelve [`ChannelRef`] a un cid concreto.
///
/// - `Id(cid)`: verifica la existencia en el árbol actual; inexistente →
///   [`ResolveError::NotFound`] con el id pedido.
/// - `Path`: recorre el árbol desde la raíz (`parent` nulo o 0, como viaja
///   `cpid=0` por el cable). Cada segmento coincide EXACTO (case-sensitive,
///   tras normalizar U+0332) con un nombre del nivel; sin coincidencia →
///   [`ResolveError::NotFound`] listando los canales que SÍ hay ahí;
///   varias coincidencias (duplicados entre hermanos) →
///   [`ResolveError::Ambiguous`] con los cids en conflicto. Los nombres
///   duplicados en PADRES distintos resuelven bien: la ruta desambigua por
///   niveles. Un `Path` construido a mano con segmento numérico compara por
///   NOMBRE (el parseo es quien decide Id vs Path).
pub async fn resolve_channel(api: &impl ServerApi, r: &ChannelRef) -> Result<u32, ResolveError> {
    let channels = api.channels().await?;
    match r {
        ChannelRef::Id(cid) => {
            if channels.iter().any(|c| c.cid == *cid) {
                Ok(*cid)
            } else {
                Err(ResolveError::NotFound {
                    what: WHAT_CHANNEL,
                    reference: cid.to_string(),
                    hint: Some(format!(
                        "no channel with cid={cid}; fetch the channel list to pick a valid id"
                    )),
                })
            }
        }
        ChannelRef::Path(path) => resolve_channel_path(&channels, path),
    }
}

/// Camino por niveles (`root/child/grandchild`). Los segmentos se recortan;
/// uno vacío (`A//B`, `A/`) → [`ResolveError::InvalidInput`].
fn resolve_channel_path(channels: &[Channel], path: &str) -> Result<u32, ResolveError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(ResolveError::InvalidInput("empty channel path".to_owned()));
    }
    let segments: Vec<&str> = trimmed.split('/').map(str::trim).collect();
    if let Some((idx, _)) = segments.iter().enumerate().find(|(_, s)| s.is_empty()) {
        return Err(ResolveError::InvalidInput(format!(
            "empty segment #{} in channel path '{trimmed}' (path segments cannot be empty)",
            idx + 1
        )));
    }

    let mut parent: Option<u32> = None;
    for (idx, seg) in segments.iter().enumerate() {
        let want = Catalog::normalize(seg);
        let mut matches: Vec<&Channel> = channels
            .iter()
            .filter(|c| is_at_level(c, parent) && Catalog::normalize(&c.name) == want)
            .collect();
        matches.sort_by_key(|c| c.cid);
        match matches.as_slice() {
            [] => {
                let siblings = channels
                    .iter()
                    .filter(|c| is_at_level(c, parent))
                    .map(|c| format!("'{}'(cid={})", c.name, c.cid))
                    .collect::<Vec<_>>()
                    .join(", ");
                let siblings = if siblings.is_empty() {
                    "(none)".to_owned()
                } else {
                    siblings
                };
                return Err(ResolveError::NotFound {
                    what: WHAT_CHANNEL,
                    reference: trimmed.to_owned(),
                    hint: Some(format!(
                        "no channel named '{seg}' at path level {} (under {}); channels there: {siblings}",
                        idx + 1,
                        level_of(parent),
                    )),
                });
            }
            [only] => parent = Some(only.cid),
            _ => {
                return Err(ResolveError::Ambiguous {
                    what: WHAT_CHANNEL,
                    reference: trimmed.to_owned(),
                    candidates: matches
                        .iter()
                        .map(|c| format!("cid={} '{}'", c.cid, c.name))
                        .collect(),
                });
            }
        }
    }
    Ok(parent.expect("loop runs at least once and always sets parent"))
}

/// ¿Está el canal en el nivel pedido? `None` (o `Some(0)`, la forma de
/// `cpid=0` en el cable) es la raíz.
fn is_at_level(c: &Channel, parent: Option<u32>) -> bool {
    match c.parent {
        None | Some(0) => parent.is_none(),
        Some(p) => Some(p) == parent,
    }
}

/// Etiqueta legible del nivel para los hints.
fn level_of(parent: Option<u32>) -> String {
    match parent {
        None => "the root".to_owned(),
        Some(cid) => format!("cid={cid}"),
    }
}

/// Resuelve [`GroupRef`] a sgid/cgid dentro de `kind`.
///
/// `Name` compara EXACTO y case-sensitive (normalizando solo U+0332).
/// Duplicados DENTRO del mismo kind (p. ej. plantilla + normal con el mismo
/// nombre) → [`ResolveError::Ambiguous`] con los ids; el mismo nombre en
/// kinds distintos resuelve bien porque `kind` acota la lista.
pub async fn resolve_group(
    api: &impl ServerApi,
    kind: GroupKind,
    r: &GroupRef,
) -> Result<u32, ResolveError> {
    let groups: Vec<Group> = match kind {
        GroupKind::Server => api.server_groups().await?,
        GroupKind::Channel => api.channel_groups().await?,
    };
    let (what, id_label) = match kind {
        GroupKind::Server => (WHAT_SERVER_GROUP, "sgid"),
        GroupKind::Channel => (WHAT_CHANNEL_GROUP, "cgid"),
    };
    match r {
        GroupRef::Id(id) => {
            if groups.iter().any(|g| g.id == *id) {
                Ok(*id)
            } else {
                let existing = groups
                    .iter()
                    .map(|g| g.id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(ResolveError::NotFound {
                    what,
                    reference: id.to_string(),
                    hint: Some(format!(
                        "no {what} with {id_label}={id}; existing ids: {existing}"
                    )),
                })
            }
        }
        GroupRef::Name(name) => {
            let want = Catalog::normalize(name);
            let mut matches: Vec<&Group> = groups
                .iter()
                .filter(|g| Catalog::normalize(&g.name) == want)
                .collect();
            matches.sort_by_key(|g| g.id);
            match matches.as_slice() {
                [] => {
                    let existing = groups
                        .iter()
                        .map(|g| format!("'{}'({id_label}={})", g.name, g.id))
                        .collect::<Vec<_>>()
                        .join(", ");
                    Err(ResolveError::NotFound {
                        what,
                        reference: name.clone(),
                        hint: Some(format!(
                            "group names match EXACTLY and are case-sensitive; existing {what}s: {existing}"
                        )),
                    })
                }
                [only] => Ok(only.id),
                _ => Err(ResolveError::Ambiguous {
                    what,
                    reference: name.clone(),
                    candidates: matches
                        .iter()
                        .map(|g| format!("{id_label}={} '{}'", g.id, g.name))
                        .collect(),
                }),
            }
        }
    }
}

/// Resuelve [`ClientLookup`] a la fila [`ClientRef`] de la base de clientes.
///
/// - `DbId` → `clientdbinfo`; inexistente (`Ok(None)`) → NotFound.
/// - `Uid` → `clientdbfind -uid` (exacto). El "sin resultados" del cable
///   (1281 `sql empty result set`) se traduce a NotFound; >1 resultado no
///   debería ocurrir para un uid, pero se maneja como Ambiguous.
/// - `Nickname` → `clientdbfind` por patrón + filtro EXACTO local (el
///   comando real es substring/case-insensitive; el contrato del producto es
///   nickname exacto). 0 → NotFound con hint; >1 → Ambiguous con
///   cldbid + nickname + prefijo de uid por candidato.
pub async fn resolve_client(
    api: &impl ServerApi,
    r: &ClientLookup,
) -> Result<ClientRef, ResolveError> {
    match r {
        ClientLookup::DbId(cldbid) => {
            let client = api.client_db_info(*cldbid).await?;
            client.ok_or_else(|| ResolveError::NotFound {
                what: WHAT_CLIENT,
                reference: cldbid.to_string(),
                hint: Some(format!("no database client with cldbid={cldbid}")),
            })
        }
        ClientLookup::Uid(uid) => {
            let found = find_or_empty(api, uid, true).await?;
            match found.as_slice() {
                [] => Err(ResolveError::NotFound {
                    what: WHAT_CLIENT,
                    reference: uid.clone(),
                    hint: Some("uids match exactly (base64); check the uid for typos".to_owned()),
                }),
                [only] => Ok(only.clone()),
                many => Err(ResolveError::Ambiguous {
                    what: WHAT_CLIENT,
                    reference: uid.clone(),
                    candidates: many.iter().map(candidate_label).collect(),
                }),
            }
        }
        ClientLookup::Nickname(nick) => {
            let all = find_or_empty(api, nick, false).await?;
            let mut exact: Vec<ClientRef> = all
                .iter()
                .filter(|c| Catalog::normalize(&c.nickname) == Catalog::normalize(nick))
                .map(ClientRef::clone)
                .collect();
            exact.sort_by_key(|c| c.cldbid);
            match exact.as_slice() {
                [] => Err(ResolveError::NotFound {
                    what: WHAT_CLIENT,
                    reference: nick.clone(),
                    hint: Some(
                        "lookup by nickname needs the FULL exact nickname (case-sensitive); \
                         list the connected clients or use the cldbid/uid instead"
                            .to_owned(),
                    ),
                }),
                [only] => Ok(only.clone()),
                many => Err(ResolveError::Ambiguous {
                    what: WHAT_CLIENT,
                    reference: nick.clone(),
                    candidates: many.iter().map(candidate_label).collect(),
                }),
            }
        }
    }
}

/// `clientdbfind` traduciendo el "sin resultados" del cable (1281
/// `sql empty result set`) a un vec vacío; el resto de errores suben tal cual.
async fn find_or_empty(
    api: &impl ServerApi,
    query: &str,
    by_uid: bool,
) -> Result<Vec<ClientRef>, ApiError> {
    match api.client_db_find(query, by_uid).await {
        Ok(found) => Ok(found),
        Err(ApiError::Server(TsError::Empty { .. })) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Etiqueta de candidato para errores ambiguos de cliente: cldbid + nickname
/// + prefijo de uid (el uid completo no hace falta para desambiguar).
fn candidate_label(c: &ClientRef) -> String {
    format!(
        "cldbid={} nickname='{}' uid_prefix={}",
        c.cldbid,
        c.nickname,
        uid_prefix(c.uid.as_deref())
    )
}

/// Prefijo corto de un uid (8 chars + `…`); `none` si no tiene uid.
fn uid_prefix(uid: Option<&str>) -> String {
    match uid {
        None => "none".to_owned(),
        Some(u) => {
            let head: String = u.chars().take(8).collect();
            if u.chars().count() > 8 {
                format!("{head}…")
            } else {
                head
            }
        }
    }
}

// ---------------------------------------------------------------- tests ----

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeServer;
    use crate::model::{ChannelProps, Group};

    /// Canal rápido para sembrar (props por defecto; la resolución solo lee
    /// cid/parent/name).
    fn ch(cid: u32, parent: Option<u32>, name: &str) -> Channel {
        Channel {
            cid,
            parent,
            order: None,
            name: name.to_owned(),
            props: ChannelProps::default(),
        }
    }

    /// Cliente rápido para sembrar (con `clid` ⇒ conectado).
    fn cl(cldbid: u32, nickname: &str, uid: Option<&str>) -> ClientRef {
        ClientRef {
            cldbid,
            clid: Some(cldbid),
            nickname: nickname.to_owned(),
            uid: uid.map(str::to_owned),
            server_groups: Vec::new(),
            channel_group: None,
            channel: None,
        }
    }

    /// Árbol sobre el fake base (que ya trae cid=1 "Default Channel"):
    ///
    /// ```text
    /// raíz: 1 "Default Channel" · 10 "Lobby" · 11 "Games" · 30 "🎮 Zona Ñ"
    ///       · 32 "Low̲line" (con U+0332) · 40 "A/B" · 41 "12345"
    ///   10 ── 20 "Sub" · 23 "Twin" · 24 "Twin"  (Twin duplicado ENTRE HERMANOS)
    ///   11 ── 21 "Sub" ── 22 "Deep"             (Sub duplicado en OTRO padre)
    ///   30 ── 31 "Café"
    /// ```
    fn seeded_channels() -> FakeServer {
        let api = FakeServer::new();
        api.add_channel(ch(10, None, "Lobby"))
            .add_channel(ch(11, None, "Games"))
            .add_channel(ch(20, Some(10), "Sub"))
            .add_channel(ch(21, Some(11), "Sub"))
            .add_channel(ch(22, Some(21), "Deep"))
            .add_channel(ch(23, Some(10), "Twin"))
            .add_channel(ch(24, Some(10), "Twin"))
            .add_channel(ch(30, None, "🎮 Zona Ñ"))
            .add_channel(ch(31, Some(30), "Café"))
            .add_channel(ch(32, None, "Low\u{0332}line"))
            .add_channel(ch(40, None, "A/B"))
            .add_channel(ch(41, None, "12345"));
        api
    }

    /// Clientes sobre el fake base (que ya trae al EDITOR cldbid=1).
    fn seeded_clients() -> FakeServer {
        let api = FakeServer::new();
        api.add_client(cl(5, "[mcp-test] Probe", Some("abcdefghij1234567890==")))
            .add_client(cl(6, "Twin Nick", Some("duplicateduid000000000==")))
            .add_client(cl(7, "Twin Nick", Some("duplicateduid000000000==")))
            .add_client(cl(8, "Exacto Nick", Some("exact0nick000000000000==")));
        api
    }

    // ---- Parseo ----

    #[test]
    fn parse_channel_ref_rules() {
        assert_eq!(ChannelRef::parse("123").unwrap(), ChannelRef::Id(123));
        assert_eq!(ChannelRef::parse(" 123 ").unwrap(), ChannelRef::Id(123));
        assert_eq!(
            ChannelRef::parse("Lobby/Sub").unwrap(),
            ChannelRef::Path("Lobby/Sub".into())
        );
        assert_eq!(
            ChannelRef::parse("  Lobby  ").unwrap(),
            ChannelRef::Path("Lobby".into())
        );
        // Dígitos mezclados con otra cosa → Path ("12x" no es un id).
        assert_eq!(
            ChannelRef::parse("12x").unwrap(),
            ChannelRef::Path("12x".into())
        );
    }

    #[test]
    fn parse_group_ref_rules() {
        assert_eq!(GroupRef::parse("42").unwrap(), GroupRef::Id(42));
        assert_eq!(
            GroupRef::parse(" VIP ").unwrap(),
            GroupRef::Name("VIP".into())
        );
        assert_eq!(
            GroupRef::parse("42x").unwrap(),
            GroupRef::Name("42x".into())
        );
    }

    #[test]
    fn parse_client_lookup_rules() {
        assert_eq!(ClientLookup::parse("42").unwrap(), ClientLookup::DbId(42));
        // UID base64 (≥ 20 chars, sin espacios): alfanuméricos + '+' '/' '='.
        assert_eq!(
            ClientLookup::parse("abcdefghij1234567890==").unwrap(),
            ClientLookup::Uid("abcdefghij1234567890==".into())
        );
        // 18 chars → demasiado corto para uid → nickname.
        assert_eq!(
            ClientLookup::parse("shortuid123456789").unwrap(),
            ClientLookup::Nickname("shortuid123456789".into())
        );
        // Largo pero con espacio → nickname.
        assert_eq!(
            ClientLookup::parse("long nickname with spaces 0000000").unwrap(),
            ClientLookup::Nickname("long nickname with spaces 0000000".into())
        );
        // Carácter fuera del alfabeto base64 (unicode) → nickname.
        assert_eq!(
            ClientLookup::parse("ñickname_con_unicode_000000000").unwrap(),
            ClientLookup::Nickname("ñickname_con_unicode_000000000".into())
        );
    }

    #[test]
    fn parse_empty_input_invalid_for_all_refs() {
        assert!(matches!(
            ChannelRef::parse("   "),
            Err(ResolveError::InvalidInput(_))
        ));
        assert!(matches!(
            GroupRef::parse(""),
            Err(ResolveError::InvalidInput(_))
        ));
        assert!(matches!(
            ClientLookup::parse(" "),
            Err(ResolveError::InvalidInput(_))
        ));
    }

    // ---- Canales ----

    #[tokio::test]
    async fn channel_by_id_happy_and_not_found() {
        let api = seeded_channels();
        assert_eq!(
            resolve_channel(&api, &ChannelRef::Id(10)).await.unwrap(),
            10
        );
        // El canal por defecto sembrado por el fake también es alcanzable.
        assert_eq!(resolve_channel(&api, &ChannelRef::Id(1)).await.unwrap(), 1);
        let err = resolve_channel(&api, &ChannelRef::Id(999))
            .await
            .unwrap_err();
        let ResolveError::NotFound { reference, .. } = err else {
            panic!("expected NotFound, got {err:?}")
        };
        assert_eq!(reference, "999");
    }

    #[tokio::test]
    async fn channel_numeric_name_only_reachable_as_id() {
        // El canal 41 se llama "12345": el parseo SIEMPRE lo interpreta como
        // id (prioridad numérica), así que un nombre todo dígitos solo es
        // referenciable por id — decisión documentada en ChannelRef.
        let api = seeded_channels();
        assert_eq!(ChannelRef::parse("12345").unwrap(), ChannelRef::Id(12345));
        let err = resolve_channel(&api, &ChannelRef::Id(12345))
            .await
            .unwrap_err();
        assert!(matches!(&err, ResolveError::NotFound { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn channel_simple_name_happy() {
        let api = seeded_channels();
        let r = ChannelRef::parse("Games").unwrap();
        assert_eq!(resolve_channel(&api, &r).await.unwrap(), 11);
    }

    #[tokio::test]
    async fn channel_deep_path_happy() {
        let api = seeded_channels();
        let r = ChannelRef::parse("Games/Sub/Deep").unwrap();
        assert_eq!(resolve_channel(&api, &r).await.unwrap(), 22);
    }

    #[tokio::test]
    async fn channel_duplicate_names_in_different_parents() {
        let api = seeded_channels();
        let a = ChannelRef::parse("Lobby/Sub").unwrap();
        assert_eq!(resolve_channel(&api, &a).await.unwrap(), 20);
        let b = ChannelRef::parse("Games/Sub").unwrap();
        assert_eq!(resolve_channel(&api, &b).await.unwrap(), 21);
    }

    #[tokio::test]
    async fn channel_wrong_segment_lists_siblings() {
        let api = seeded_channels();
        let err = resolve_channel(&api, &ChannelRef::parse("Games/Nope/Sub").unwrap())
            .await
            .unwrap_err();
        let ResolveError::NotFound {
            hint: Some(hint), ..
        } = err
        else {
            panic!("expected NotFound with hint, got {err:?}")
        };
        // Hermanos del nivel donde falló: bajo "Games" solo está "Sub".
        assert!(hint.contains("'Sub'(cid=21)"), "hint: {hint}");
        assert!(hint.contains("level 2"), "hint: {hint}");

        // Fallo en la raíz: lista los canales top-level.
        let err = resolve_channel(&api, &ChannelRef::Path("Ghost".into()))
            .await
            .unwrap_err();
        let ResolveError::NotFound {
            hint: Some(hint), ..
        } = err
        else {
            panic!("expected NotFound with hint, got {err:?}")
        };
        assert!(hint.contains("'Lobby'(cid=10)"), "hint: {hint}");
    }

    #[tokio::test]
    async fn channel_ambiguous_siblings_lists_cids() {
        let api = seeded_channels();
        let err = resolve_channel(&api, &ChannelRef::parse("Lobby/Twin").unwrap())
            .await
            .unwrap_err();
        let ResolveError::Ambiguous { candidates, .. } = err else {
            panic!("expected Ambiguous, got {err:?}")
        };
        assert!(
            candidates.iter().any(|c| c.contains("cid=23")),
            "candidates: {candidates:?}"
        );
        assert!(
            candidates.iter().any(|c| c.contains("cid=24")),
            "candidates: {candidates:?}"
        );
    }

    #[tokio::test]
    async fn channel_empty_segment_invalid() {
        let api = seeded_channels();
        for path in ["Games//Deep", "Games/", "/Games"] {
            let err = resolve_channel(&api, &ChannelRef::Path(path.into()))
                .await
                .unwrap_err();
            assert!(
                matches!(&err, ResolveError::InvalidInput(m) if m.contains("empty segment")),
                "path '{path}': got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn channel_unicode_names_exact_match() {
        let api = seeded_channels();
        let r = ChannelRef::parse("🎮 Zona Ñ").unwrap();
        assert_eq!(resolve_channel(&api, &r).await.unwrap(), 30);
        let r = ChannelRef::parse("🎮 Zona Ñ/Café").unwrap();
        assert_eq!(resolve_channel(&api, &r).await.unwrap(), 31);
    }

    #[tokio::test]
    async fn channel_u0332_normalization_matches_clean_name() {
        // El fake guarda el canal 32 como "Low\u{0332}line" (quirk ts3); la
        // referencia funciona con y sin el combining low line.
        let api = seeded_channels();
        let clean = ChannelRef::parse("Lowline").unwrap();
        assert_eq!(resolve_channel(&api, &clean).await.unwrap(), 32);
        let marked = ChannelRef::parse("Low\u{0332}line").unwrap();
        assert_eq!(resolve_channel(&api, &marked).await.unwrap(), 32);
    }

    #[tokio::test]
    async fn channel_name_with_slash_only_by_id() {
        // "A/B" (cid 40) contiene una barra: por ruta se parsea como dos
        // segmentos y NO puede alcanzar el canal — solo por id (documentado
        // en ChannelRef::parse).
        let api = seeded_channels();
        assert_eq!(
            resolve_channel(&api, &ChannelRef::Id(40)).await.unwrap(),
            40
        );
        let err = resolve_channel(&api, &ChannelRef::parse("A/B").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(&err, ResolveError::NotFound { .. }), "got {err:?}");
    }

    // ---- Grupos ----

    #[tokio::test]
    async fn group_by_id_happy_and_not_found() {
        // Semilla del fake: sgid 1–5, 9–11 · cgid 6–8, 12–14.
        let api = FakeServer::new();
        assert_eq!(
            resolve_group(&api, GroupKind::Server, &GroupRef::Id(2))
                .await
                .unwrap(),
            2
        );
        let err = resolve_group(&api, GroupKind::Channel, &GroupRef::Id(999))
            .await
            .unwrap_err();
        let ResolveError::NotFound {
            what, reference, ..
        } = err
        else {
            panic!("expected NotFound, got {err:?}")
        };
        assert_eq!(what, "channel group");
        assert_eq!(reference, "999");
    }

    #[tokio::test]
    async fn group_by_name_happy_case_sensitive() {
        let api = FakeServer::new();
        // "Admin Server Query" (sgid 2) es único dentro de Server.
        let r = GroupRef::parse("Admin Server Query").unwrap();
        assert_eq!(resolve_group(&api, GroupKind::Server, &r).await.unwrap(), 2);
        // Case-sensitive (convención TS3, documentada): la variante en
        // minúsculas NO encuentra nada.
        let r = GroupRef::parse("admin server query").unwrap();
        let err = resolve_group(&api, GroupKind::Server, &r)
            .await
            .unwrap_err();
        assert!(matches!(&err, ResolveError::NotFound { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn group_not_found_lists_existing() {
        let api = FakeServer::new();
        let r = GroupRef::parse("Nope").unwrap();
        let err = resolve_group(&api, GroupKind::Server, &r)
            .await
            .unwrap_err();
        let ResolveError::NotFound {
            hint: Some(hint), ..
        } = err
        else {
            panic!("expected NotFound with hint, got {err:?}")
        };
        assert!(hint.contains("Server Admin"), "hint: {hint}");
        assert!(hint.contains("case-sensitive"), "hint: {hint}");
    }

    #[tokio::test]
    async fn group_ambiguous_same_kind_lists_both_ids() {
        // La semilla del fake trae "Server Admin" dos veces en Server:
        // sgid=3 (plantilla) y sgid=9 (normal).
        let api = FakeServer::new();
        let r = GroupRef::parse("Server Admin").unwrap();
        let err = resolve_group(&api, GroupKind::Server, &r)
            .await
            .unwrap_err();
        let ResolveError::Ambiguous { candidates, .. } = err else {
            panic!("expected Ambiguous, got {err:?}")
        };
        assert!(
            candidates.iter().any(|c| c.contains("sgid=3")),
            "candidates: {candidates:?}"
        );
        assert!(
            candidates.iter().any(|c| c.contains("sgid=9")),
            "candidates: {candidates:?}"
        );
    }

    #[tokio::test]
    async fn group_same_name_across_kinds_resolves_per_kind() {
        let api = FakeServer::new();
        api.add_group(Group {
            kind: GroupKind::Server,
            id: 100,
            name: "VIP".into(),
            type_: Some(1),
        });
        api.add_group(Group {
            kind: GroupKind::Channel,
            id: 101,
            name: "VIP".into(),
            type_: Some(1),
        });
        let r = GroupRef::parse("VIP").unwrap();
        assert_eq!(
            resolve_group(&api, GroupKind::Server, &r).await.unwrap(),
            100
        );
        assert_eq!(
            resolve_group(&api, GroupKind::Channel, &r).await.unwrap(),
            101
        );
    }

    // ---- Clientes ----

    #[tokio::test]
    async fn client_by_dbid_happy_and_not_found() {
        let api = seeded_clients();
        let c = resolve_client(&api, &ClientLookup::DbId(5)).await.unwrap();
        assert_eq!(c.cldbid, 5);
        let err = resolve_client(&api, &ClientLookup::DbId(999))
            .await
            .unwrap_err();
        let ResolveError::NotFound { reference, .. } = err else {
            panic!("expected NotFound, got {err:?}")
        };
        assert_eq!(reference, "999");
    }

    #[tokio::test]
    async fn client_by_uid_happy_not_found_and_ambiguous() {
        let api = seeded_clients();
        let c = resolve_client(&api, &ClientLookup::Uid("abcdefghij1234567890==".into()))
            .await
            .unwrap();
        assert_eq!(c.cldbid, 5);

        // Sin resultados: el fake responde 1281 "sql empty result set" y la
        // resolución lo traduce a NotFound.
        let err = resolve_client(&api, &ClientLookup::Uid("ZZZZZZZZZZZZZZZZZZZZ==".into()))
            .await
            .unwrap_err();
        assert!(matches!(&err, ResolveError::NotFound { .. }), "got {err:?}");

        // >1 con el mismo uid no debería ocurrir, pero se maneja como
        // Ambiguous con candidatos.
        let err = resolve_client(&api, &ClientLookup::Uid("duplicateduid000000000==".into()))
            .await
            .unwrap_err();
        let ResolveError::Ambiguous { candidates, .. } = err else {
            panic!("expected Ambiguous, got {err:?}")
        };
        assert!(
            candidates.iter().any(|c| c.contains("cldbid=6")),
            "candidates: {candidates:?}"
        );
        assert!(
            candidates.iter().any(|c| c.contains("cldbid=7")),
            "candidates: {candidates:?}"
        );
    }

    #[tokio::test]
    async fn client_by_nickname_exact_rejects_substring_and_case() {
        let api = seeded_clients();
        let c = resolve_client(&api, &ClientLookup::Nickname("Exacto Nick".into()))
            .await
            .unwrap();
        assert_eq!(c.cldbid, 8);
        // El comando real busca substring/case-insensitive: el filtro exacto
        // rechaza parciales y diferencias de caja.
        for bad in ["Exacto", "Exacto Nic", "exacto nick"] {
            let err = resolve_client(&api, &ClientLookup::Nickname(bad.into()))
                .await
                .unwrap_err();
            assert!(
                matches!(&err, ResolveError::NotFound { .. }),
                "'{bad}': got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn client_by_nickname_not_found_has_hint() {
        let api = seeded_clients();
        let err = resolve_client(&api, &ClientLookup::Nickname("Ghost Nick".into()))
            .await
            .unwrap_err();
        let ResolveError::NotFound {
            hint: Some(hint), ..
        } = err
        else {
            panic!("expected NotFound with hint, got {err:?}")
        };
        assert!(hint.contains("exact"), "hint: {hint}");
        assert!(hint.contains("case-sensitive"), "hint: {hint}");
    }

    #[tokio::test]
    async fn client_by_nickname_ambiguous_lists_cldbid_nickname_uid_prefix() {
        let api = seeded_clients();
        let err = resolve_client(&api, &ClientLookup::Nickname("Twin Nick".into()))
            .await
            .unwrap_err();
        let ResolveError::Ambiguous { candidates, .. } = err else {
            panic!("expected Ambiguous, got {err:?}")
        };
        assert!(
            candidates.iter().any(|c| c.contains("cldbid=6")
                && c.contains("Twin Nick")
                && c.contains("duplicat")),
            "candidates: {candidates:?}"
        );
        assert!(
            candidates.iter().any(|c| c.contains("cldbid=7")),
            "candidates: {candidates:?}"
        );
    }

    // ---- Display del error ----

    #[test]
    fn resolve_error_display_includes_reference_and_candidates() {
        let nf = ResolveError::NotFound {
            what: "channel",
            reference: "Lobby/Sub".into(),
            hint: Some("channels there: 'Sub'(cid=20)".into()),
        };
        let s = nf.to_string();
        assert!(s.contains("channel"), "got: {s}");
        assert!(s.contains("Lobby/Sub"), "got: {s}");
        assert!(s.contains("'Sub'(cid=20)"), "got: {s}");

        let amb = ResolveError::Ambiguous {
            what: "server group",
            reference: "VIP".into(),
            candidates: vec!["sgid=100 'VIP'".into(), "sgid=101 'VIP2'".into()],
        };
        let s = amb.to_string();
        assert!(s.contains("VIP"), "got: {s}");
        assert!(s.contains("sgid=100 'VIP'"), "got: {s}");
        assert!(s.contains("sgid=101 'VIP2'"), "got: {s}");

        assert!(
            ResolveError::InvalidInput("empty segment".into())
                .to_string()
                .contains("empty segment")
        );

        // La variante Api envuelve el error de la API tal cual.
        let wrapped: ResolveError = ApiError::Unsupported("clientlist".into()).into();
        assert!(wrapped.to_string().contains("clientlist"), "got: {wrapped}");
    }
}
