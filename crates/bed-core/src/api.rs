//! `ServerApi` — frontera de dominio del Bot Edicion (tarea 2.1).
//!
//! Todo lo que el producto hace contra un servidor TeaSpeak pasa por este
//! trait: [`crate::live`] (Fase 2.2) lo implementa con comandos reales por el
//! fork de `tsclientlib`, y [`crate::fake::FakeServer`] lo implementa en
//! memoria fiel a los errores observados (`docs/capabilities.md`). Fases
//! 2.5/2.6/3/4/5 consumen el trait mediante genéricos
//! (`GuardedApi<T: ServerApi>`) y la sintaxis de llamada es la habitual
//! (`.await`). Desde la conversión a `#[async_trait]` el trait es ADEMÁS
//! dyn-compatible (`Box<dyn ServerApi>`) y sus futuros son `Send`, que es lo
//! que necesita el servidor MCP de la Fase 5 (`rmcp`: handlers con
//! `tokio::spawn` sobre `Arc<dyn ServerApi>`).
//!
//! Las firmas SON el contrato del producto: cada método documenta el
//! comando(s) real(es) a los que se mapea según `docs/capabilities.md`
//! (TeaSpeak 1.5.6, protocolo de CLIENTE por UDP — no ServerQuery).
//!
//! Nota de fondo: en el protocolo de cliente varios comandos SQ clásicos no
//! existen (`channellist`, `serverinfo` → error 256). El trait los mantiene
//! porque LiveServerApi los compone desde notificaciones (`channelsubscribeall`,
//! `notifychannelcreated/edited/moved/deleted`, `version`, `whoami`); si el
//! servidor no ofrece la pieza, la implementación devuelve [`ApiError::Unsupported`].

use std::collections::BTreeMap;

use crate::model::{
    Channel, ChannelProps, ClientRef, Group, GroupKind, LivePermission, PermEntry, PermTarget,
};

/// Error de la API de dominio (tarea 2.1).
///
/// Envuelve el error crudo del protocolo ([`bed_conn::error::TsError`], que
/// conserva ids reales: 2568+`failed_permid`, 1281, 3857…) y añade las tres
/// clases propias del dominio. `Display` siempre es legible para un operador.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// Error devuelto por el servidor, tal cual viaja por el cable
    /// (`error id=… msg=… [failed_permid=…] [extra_msg=…]`).
    #[error("server error: {0}")]
    Server(#[from] bed_conn::error::TsError),
    /// Comando no implementado/no disponible en este servidor (p. ej. id 256
    /// `command not found`). Las tools de la Fase 5 ocultan la operación.
    #[error("not supported by this server: {0}")]
    Unsupported(String),
    /// Entrada inválida detectada antes de tocar el servidor (validación 2.5,
    /// resolución 2.4): permiso desconocido, token de canal-group sin cid, …
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// El servidor devolvió una respuesta que no se puede usar (falta un
    /// campo esperado, cid de `channelcreate` ausente, orden imposible…).
    #[error("inconsistent server response: {0}")]
    Inconsistent(String),
}

/// Una privilege key tal como la devuelve `tokenlist` (tarea 0.4).
///
/// Campos reales observados: `token`, `token_type` (0 = grupo de servidor,
/// 1 = grupo de canal), `token_id1` (sgid o cgid), `token_id2` (cid para
/// tokens de grupo de canal), `tokendescription`, `token_created`.
/// El valor del token SÓLO se expone aquí; las tools de listado (Fase 5.3)
/// son la única superficie que lo muestra.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TokenEntry {
    /// Valor crudo (`token=…`); nunca se loguea ni audita en claro (3.6).
    pub token: String,
    /// Tipo de destino de la key (server group / channel group).
    pub kind: GroupKind,
    /// `token_id1`: sgid (si `kind == Server`) o cgid (si `kind == Channel`).
    pub group_id: u32,
    /// Canal de destino para tokens de grupo de canal (`token_id2`); los
    /// tokens de servidor lo traen a 0. `token_create` no permite crearlos
    /// (la key de canal-group exige cid y la firma del trait no lo lleva).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<u32>,
    /// `tokendescription`.
    #[serde(default)]
    pub description: String,
    /// `token_created` (segundos Unix) si el servidor lo devolvió.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
}

/// Una fila de `permoverview` tal como llega del cable (fixture real
/// `crates/bed-conn/tests/fixtures/permoverview.txt`, tarea 0.4).
///
/// Columnas REALES (una fila por asignación que afecta al cliente+canales
/// consultados):
/// - `t`: capa de la asignación — `0` grupo de servidor (`id1` = sgid,
///   `id2` = 0) · `1` permiso directo de cliente (`id1` = cldbid) · `2`
///   permisos del canal (`id1` = cid, `id2` = 0) · `3` grupo de canal DEL
///   cliente en ese canal (`id1` = cid, `id2` = cgid; así lo emite
///   TeaSpeak 1.5.6) · `4` cliente-en-canal (`id1` = cid, `id2` = cldbid).
/// - `p`: permid numérico, CON el bit de grant 0x8000 puesto en las filas
///   "needed/grant" (real: `p=22 v=1` viene seguido de `p=32790 v=75` =
///   `22|0x8000`, el `i_needed_modify_power_*` equivalente).
/// - `v` valor · `n` negated · `s` skip (0/1 tal como viajan).
/// - `permname`: resolución `permid → permsid` hecha por la implementación
///   desde `permissionlist` (el comando real NO trae el nombre).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PermOverviewRow {
    /// Capa (`t`): ver la documentación del tipo.
    pub t: u32,
    /// Primer id de la capa (`id1`).
    pub id1: u32,
    /// Segundo id de la capa (`id2`; 0 si la capa no lo usa).
    pub id2: u32,
    /// Permid numérico, con bit de grant 0x8000 en las filas needed/grant.
    pub p: u32,
    /// Valor crudo (`permvalue`).
    pub v: i64,
    /// Negado (`permnegated`).
    pub n: bool,
    /// Skip (`permskip`).
    pub s: bool,
    /// Nombre resuelto desde `permissionlist` (informativo; `None` si el id
    /// no está en la lista viva).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permname: Option<String>,
}

/// Información legible del servidor virtual (`server_info`).
///
/// En el protocolo de cliente `serverinfo` NO existe (caps J: error 256);
/// LiveServerApi compone esto desde `version` + `whoami` + propiedades que
/// llegan por notificaciones. `properties` conserva el subconjunto
/// `virtualserver_*` legible tal cual llegó (`server_edit` escribe sobre el
/// mismo espacio de claves).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ServerInfo {
    /// Versión del servidor (`version=1.5.6`).
    pub version: String,
    /// Plataforma del servidor (`platform=Linux`).
    pub platform: String,
    /// `virtualserver_name`.
    pub name: String,
    /// `virtualserver_welcomemessage`.
    pub welcome: String,
    /// Subconjunto `virtualserver_*` legible + defaults (ordenado).
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// Frontera de dominio: todo comando contra el servidor (real o fake).
///
/// - Fase 2.2 lo implementa contra el cable; Fase 2.6 (`GuardedApi<T>`) y
///   las Fases 3/4/5 lo consumen por genéricos. Desde la conversión a
///   `#[async_trait]` los métodos devuelven futuros BOXED y `Send`, y el
///   trait es dyn-compatible: la Fase 5 puede guardar `Arc<dyn ServerApi>`
///   y hacer `tokio::spawn` de sus handlers (la razón de la conversión).
/// - Todas las operaciones leen/escriben PERMISOS POR NOMBRE (decisión D6,
///   `-permsid`); los ids numéricos son informativos.
/// - Los lotes (`set_permissions`/`remove_permissions`) van en UN comando
///   con `|` cuando el servidor lo permite (caps B: lote de 10 verificado).
#[async_trait::async_trait]
pub trait ServerApi: Send + Sync {
    // ---------- Lecturas ----------

    /// Árbol de canales. Comando SQ `channellist`; NO existe en el protocolo
    /// de cliente (caps A: error 256) — LiveServerApi lo compone desde
    /// `channelsubscribeall`/`notifychannel*` y puede devolver
    /// [`ApiError::Unsupported`] si no puede.
    async fn channels(&self) -> Result<Vec<Channel>, ApiError>;

    /// Grupos de canal. Comando `channelgrouplist` (caps A: OK, fixture real).
    async fn channel_groups(&self) -> Result<Vec<Group>, ApiError>;

    /// Grupos de servidor. Comando `servergrouplist` (caps B: OK, fixture real).
    async fn server_groups(&self) -> Result<Vec<Group>, ApiError>;

    /// Clientes CONECTADOS (`clid` presente). Comando `clientlist`; no fue
    /// ejercitado en caps — LiveServerApi puede componer desde
    /// `notifycliententerview/leftview` o devolver [`ApiError::Unsupported`].
    async fn clients(&self) -> Result<Vec<ClientRef>, ApiError>;

    /// Búsqueda en la base de clientes. Comando
    /// `clientdbfind pattern=<q> [-uid]` (caps F: OK). `by_uid` añade `-uid`
    /// (coincidencia exacta por uid); si no, substring por nickname
    /// (case-insensitive en [`crate::fake`]). Sin resultados →
    /// [`ApiError::Server`] con `TsError::Empty` (1281, observado).
    async fn client_db_find(&self, query: &str, by_uid: bool) -> Result<Vec<ClientRef>, ApiError>;

    /// Ficha de un cliente de la base. Comando `clientdbinfo cldbid=<id>`
    /// (caps F: OK). Inexistente → `Ok(None)` (la implementación viva mapea
    /// el 1281/empty a `None`).
    async fn client_db_info(&self, cldbid: u32) -> Result<Option<ClientRef>, ApiError>;

    /// Grupos de server REALES de un cldbid de la base, VIVOS o ZOMBIS.
    /// Comando `servergroupsbyclientid cldbid=<id>` (caps 853: OK; sin
    /// grupos explícitos el server responde 1281 → `Ok(vec![])`).
    ///
    /// La usa el cleanup del gestor de probes como RED DE SEGURIDAD (F0
    /// 0.7 del spike `phase1-grant`: `clientdbdelete` NO arrastra las
    /// membresías — quedan zombis invisibles para `servergroupclientlist`
    /// pero vivas para este comando, y bloquean `servergroupdel` con 4867).
    /// Default: [`ApiError::Unsupported`] — los backends que no pueden
    /// leerlo degradan a best-effort (el registro `assigned_groups` sigue
    /// cubriendo lo asignado por el gestor).
    async fn server_groups_by_client(&self, _cldbid: u32) -> Result<Vec<u32>, ApiError> {
        Err(ApiError::Unsupported(
            "server_groups_by_client is not implemented by this backend".to_owned(),
        ))
    }

    /// Permisos ASIGNADOS en un destino (los 5 niveles). Comandos reales:
    /// `servergrouppermlist sgid=` · `clientpermlist cldbid=` ·
    /// `channelpermlist cid=` · `channelgrouppermlist cgid=` ·
    /// `channelclientpermlist cid= cldbid=`, siempre con `-permsid`
    /// (caps A/C/D: OK). Sin permisos asignados el server responde 1281
    /// (observado) y las implementaciones lo entregan como `Ok(vec![])`
    /// (REAL 2.2 t11: live mapea 1281 → vacío; el fake igual).
    async fn permissions(&self, target: &PermTarget) -> Result<Vec<PermEntry>, ApiError>;

    /// Lista viva completa de permisos. Comando `permissionlist` (caps D: OK,
    /// 359 entradas TeaSpeak 1.5.6). Fuente de verdad del catálogo (2.3).
    async fn permission_list(&self) -> Result<Vec<LivePermission>, ApiError>;

    /// Vista por capas de un permiso para un cliente en un canal. Comando
    /// `permoverview cid= cldbid= permsid=` (caps D: OK, fixture real).
    /// Devuelve una fila por capa que toque (`t`/`id1`/`id2` — ver
    /// [`PermOverviewRow`]).
    async fn perm_overview(
        &self,
        cldbid: u32,
        cid: u32,
        perm_name: &str,
    ) -> Result<Vec<PermOverviewRow>, ApiError>;

    /// Privilege keys existentes. Comando `tokenlist` (alias
    /// `privilegekeylist`; caps E: OK). Sin tokens → 1281 (observado).
    async fn tokens(&self) -> Result<Vec<TokenEntry>, ApiError>;

    /// Información del servidor virtual. `serverinfo` NO existe en el
    /// protocolo de cliente (caps J: error 256); LiveServerApi compone desde
    /// `version` + `whoami` y puede devolver [`ApiError::Unsupported`].
    async fn server_info(&self) -> Result<ServerInfo, ApiError>;

    // ---------- Escrituras ----------

    /// Crear canal. Comando `channelcreate [cpid=] channel_name=… [props]`
    /// (caps A: OK); el cid viene en `notifychannelcreated`. `parent == None`
    /// ⇒ raíz (`cpid=0`). El tipo (temporal/semi/permanente) sale de las
    /// flags de `props`; el servidor exige el permiso `b_channel_create_*`
    /// correspondiente (2568 con `failed_permid`, observado).
    async fn create_channel(
        &self,
        name: &str,
        parent: Option<u32>,
        props: &ChannelProps,
    ) -> Result<u32, ApiError>;

    /// Editar propiedades de canal. Comando `channeledit cid=… <props>`
    /// (caps A: OK). Sin cambios efectivos el servidor real responde 1283
    /// ("sql no modifications", observado).
    async fn edit_channel(&self, cid: u32, props: &ChannelProps) -> Result<(), ApiError>;

    /// Mover canal (y opcionalmente reordenar). Comando
    /// `channelmove cid= cpid= [order=]` (caps A: OK). `parent == None` ⇒
    /// mover a raíz (`cpid=0`).
    async fn move_channel(
        &self,
        cid: u32,
        parent: Option<u32>,
        order: Option<u64>,
    ) -> Result<(), ApiError>;

    /// Borrar canal. Comando `channeldelete cid= force=<0|1>` (caps A: OK).
    /// `force == false` falla si el canal tiene subcanales u ocupantes;
    /// `force == true` borra también los subcanales. El canal POR DEFECTO
    /// lo rechaza el propio servidor (id 773; ver [`crate::fake`]).
    async fn delete_channel(&self, cid: u32, force: bool) -> Result<(), ApiError>;

    /// Crear grupo. Comandos `servergroupadd name= type=` /
    /// `channelgroupadd name= type=` (caps B/A: OK); el id llega por
    /// `notifyservergroupadded`/`notifychannelgroupadded`. `type_`:
    /// 0 plantilla · 1 normal (default) · 2 query; con 1 el servidor añade
    /// SOLO `b_group_is_permanent=1` (comportamiento real 0.4, replicado).
    async fn create_group(
        &self,
        kind: GroupKind,
        name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError>;

    /// Renombrar grupo. Comandos `servergrouprename sgid= name=` /
    /// `channelgrouprename cgid= name=` (caps B/A: OK).
    async fn rename_group(&self, kind: GroupKind, id: u32, name: &str) -> Result<(), ApiError>;

    /// Copiar grupo (permisos incluidos). Comandos
    /// `servergroupcopy ssgid= tsgid=0 name= type=` (caps B: OK) /
    /// `channelgroupcopy …`. `type_ == None` ⇒ hereda el tipo del origen.
    async fn copy_group(
        &self,
        kind: GroupKind,
        src: u32,
        new_name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError>;

    /// Borrar grupo. Comandos `servergroupdel sgid= force=` /
    /// `channelgroupdel cgid= force=` (caps B/Cleanup: OK). Los miembros
    /// quedan sin el grupo (el server re-resuelve hacia el Guest, observado).
    async fn delete_group(&self, kind: GroupKind, id: u32, force: bool) -> Result<(), ApiError>;

    /// Añadir/quitar un cliente de un grupo de servidor. Comandos
    /// `servergroupaddclient|servergroupdelclient sgid= cldbid=` (caps B: OK;
    /// `member == true` ⇒ addclient).
    async fn set_server_group_member(
        &self,
        sgid: u32,
        cldbid: u32,
        member: bool,
    ) -> Result<(), ApiError>;

    /// Asignar grupo de canal a un cliente en un canal. Comando
    /// `setclientchannelgroup cgid= cid= cldbid=` (caps A: OK).
    async fn set_channel_group_of_client(
        &self,
        cgid: u32,
        cid: u32,
        cldbid: u32,
    ) -> Result<(), ApiError>;

    /// Upsert EN LOTE de permisos en un destino (los 5 niveles; D6: por
    /// nombre). Comandos `servergroupaddperm sgid= permsid= permvalue=
    /// permnegated= permskip=|…`, `clientaddperm`, `channeladdperm`,
    /// `channelgroupaddperm`, `channelclientaddperm` — en UN comando con `|`
    /// (lote de 10 verificado en caps B). Entrada vacía es no-op.
    async fn set_permissions(
        &self,
        target: &PermTarget,
        perms: &[PermEntry],
    ) -> Result<(), ApiError>;

    /// Borrado EN LOTE de permisos por nombre. Comandos
    /// `servergroupdelperm sgid= permsid=|…`, `channeldelperm`,
    /// `clientdelperm`, `channelgroupdelperm`, `channelclientdelperm`
    /// (caps B/H: lote de 5 verificado). Entrada vacía es no-op.
    async fn remove_permissions(
        &self,
        target: &PermTarget,
        names: &[String],
    ) -> Result<(), ApiError>;

    /// Crear privilege key hacia un grupo. Comando `privilegekeyadd
    /// tokentype=0 tokenid1=<gid> tokenid2=0 tokendescription=…` — la
    /// sintaxis TS3; la TeaSpeak `tokenadd action_type=…` FALLA con 1538
    /// (observado en caps E: no usar). Sólo grupos de servidor: los tokens
    /// de grupo de canal exigen `tokenid2=cid`, que la firma no lleva
    /// (→ [`ApiError::InvalidInput`]).
    async fn token_create(
        &self,
        kind: GroupKind,
        group_id: u32,
        description: &str,
    ) -> Result<String, ApiError>;

    /// Borrar privilege key. Comando `tokendelete token=…` (alias
    /// `privilegekeydelete`; caps E: OK). Token inexistente → 1281.
    async fn token_delete(&self, token: &str) -> Result<(), ApiError>;

    /// Borrar un cliente de la base. Comando `clientdbdelete cldbid=`
    /// (caps Cleanup: OK). Si estaba conectado, el servidor lo expulsa.
    async fn client_db_delete(&self, cldbid: u32) -> Result<(), ApiError>;

    /// Editar propiedades del servidor virtual. Comando
    /// `serveredit <virtualserver_*>=<valor>` (caps G: OK). Claves
    /// desconocidas → 1538 con `extra_msg=<clave>` (patrón observado en
    /// caps E). Cada clave exige su `b_virtualserver_modify_*` (2568).
    async fn server_edit(&self, props: &BTreeMap<String, String>) -> Result<(), ApiError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeServer;
    use crate::model::{Group, GroupKind, PermTarget, PermValue};
    use bed_conn::error::TsError;

    // ---- ApiError ----

    // Display de Server incluye el mensaje legible del TsError (2568 real).
    #[test]
    fn display_server_includes_tserror_message() {
        let e = ApiError::Server(TsError::from_parts(
            2568,
            "insufficient client permissions",
            Some(92),
            None,
        ));
        let s = e.to_string();
        assert!(s.contains("server error"), "got: {s}");
        assert!(s.contains("insufficient client permissions"), "got: {s}");
        assert!(s.contains("92"), "got: {s}");
    }

    // `#[from]` convierte TsError → ApiError::Server sin ruido.
    #[test]
    fn tserror_converts_into_api_error() {
        let e: ApiError = TsError::TokenUseLimitReached.into();
        assert!(matches!(e, ApiError::Server(TsError::TokenUseLimitReached)));
    }

    #[test]
    fn display_other_variants_are_readable() {
        assert!(
            ApiError::Unsupported("channellist".into())
                .to_string()
                .contains("channellist")
        );
        assert!(
            ApiError::InvalidInput("bad perm".into())
                .to_string()
                .contains("bad perm")
        );
        assert!(
            ApiError::Inconsistent("no cid".into())
                .to_string()
                .contains("no cid")
        );
    }

    // ---- Tipos de apoyo ----

    // TokenEntry: roundtrip serde (lo usará el snapshot 3.1 y las tools 5.3).
    #[test]
    fn token_entry_serde_roundtrip() {
        let t = TokenEntry {
            token: "abc.def.ghi".into(),
            kind: GroupKind::Server,
            group_id: 9,
            channel_id: None,
            description: "[mcp-test] token".into(),
            created: Some(1_795_653_107),
        };
        let v = serde_json::to_value(&t).expect("serialize");
        // El valor del token se serializa (las tools deciden mostrarlo);
        // channel_id None se omite para mantener la salida corta.
        assert_eq!(v["token"], "abc.def.ghi");
        assert_eq!(v["kind"], "server");
        assert!(v.get("channel_id").is_none());
        let back: TokenEntry = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, t);
    }

    // PermOverviewRow: refleja una fila real del fixture permoverview.txt
    // (t=3 id1=6 id2=42 p=162 v=1 — grant de canal-group en TeaSpeak).
    #[test]
    fn perm_overview_row_matches_fixture_shape() {
        let row: PermOverviewRow = serde_json::from_str(
            r#"{"t":3,"id1":6,"id2":42,"p":162,"v":1,"n":false,"s":false,
                "permname":"b_group_is_permanent"}"#,
        )
        .expect("deserialize");
        assert_eq!(row.p, 162);
        assert_eq!(row.permname.as_deref(), Some("b_group_is_permanent"));
        assert!(serde_json::to_string(&row).is_ok());
    }

    // ServerInfo: properties ordenadas y serializables (5.2 server_info).
    #[test]
    fn server_info_holds_properties() {
        let mut props = BTreeMap::new();
        props.insert("virtualserver_name".to_owned(), "TeaSpeak".to_owned());
        let info = ServerInfo {
            version: "1.5.6".into(),
            platform: "Linux".into(),
            name: "TeaSpeak".into(),
            welcome: "Welcome".into(),
            properties: props.clone(),
        };
        assert_eq!(info.properties, props);
        let v = serde_json::to_value(&info).expect("serialize");
        assert_eq!(v["version"], "1.5.6");
    }

    // ---- Consumidor "a ciegas" del trait ----
    //
    // Un consumidor genérico (como GuardedApi<T: ServerApi> en 2.6) compila
    // contra el set EXACTO de firmas. Si el trait cambia de forma, esto
    // rompe en compilación — es el contrato de las fases 2.2/2.5/3/4/5.

    /// Implementación dummy mínima (canarios de firma; sin estado).
    struct DummyApi;

    fn err() -> ApiError {
        ApiError::Unsupported("dummy".into())
    }

    #[async_trait::async_trait]
    impl ServerApi for DummyApi {
        async fn channels(&self) -> Result<Vec<Channel>, ApiError> {
            Err(err())
        }
        async fn channel_groups(&self) -> Result<Vec<Group>, ApiError> {
            Err(err())
        }
        async fn server_groups(&self) -> Result<Vec<Group>, ApiError> {
            Err(err())
        }
        async fn clients(&self) -> Result<Vec<ClientRef>, ApiError> {
            Err(err())
        }
        async fn client_db_find(&self, _q: &str, _uid: bool) -> Result<Vec<ClientRef>, ApiError> {
            Err(err())
        }
        async fn client_db_info(&self, _cldbid: u32) -> Result<Option<ClientRef>, ApiError> {
            Err(err())
        }
        async fn permissions(&self, _t: &PermTarget) -> Result<Vec<PermEntry>, ApiError> {
            Err(err())
        }
        async fn permission_list(&self) -> Result<Vec<LivePermission>, ApiError> {
            Err(err())
        }
        async fn perm_overview(
            &self,
            _c: u32,
            _cid: u32,
            _p: &str,
        ) -> Result<Vec<PermOverviewRow>, ApiError> {
            Err(err())
        }
        async fn tokens(&self) -> Result<Vec<TokenEntry>, ApiError> {
            Err(err())
        }
        async fn server_info(&self) -> Result<ServerInfo, ApiError> {
            Err(err())
        }
        async fn create_channel(
            &self,
            _n: &str,
            _p: Option<u32>,
            _props: &ChannelProps,
        ) -> Result<u32, ApiError> {
            Err(err())
        }
        async fn edit_channel(&self, _cid: u32, _props: &ChannelProps) -> Result<(), ApiError> {
            Err(err())
        }
        async fn move_channel(
            &self,
            _cid: u32,
            _parent: Option<u32>,
            _order: Option<u64>,
        ) -> Result<(), ApiError> {
            Err(err())
        }
        async fn delete_channel(&self, _cid: u32, _force: bool) -> Result<(), ApiError> {
            Err(err())
        }
        async fn create_group(
            &self,
            _k: GroupKind,
            _n: &str,
            _t: Option<u32>,
        ) -> Result<u32, ApiError> {
            Err(err())
        }
        async fn rename_group(&self, _k: GroupKind, _id: u32, _n: &str) -> Result<(), ApiError> {
            Err(err())
        }
        async fn copy_group(
            &self,
            _k: GroupKind,
            _src: u32,
            _n: &str,
            _t: Option<u32>,
        ) -> Result<u32, ApiError> {
            Err(err())
        }
        async fn delete_group(
            &self,
            _k: GroupKind,
            _id: u32,
            _force: bool,
        ) -> Result<(), ApiError> {
            Err(err())
        }
        async fn set_server_group_member(
            &self,
            _sgid: u32,
            _cldbid: u32,
            _member: bool,
        ) -> Result<(), ApiError> {
            Err(err())
        }
        async fn set_channel_group_of_client(
            &self,
            _cgid: u32,
            _cid: u32,
            _cldbid: u32,
        ) -> Result<(), ApiError> {
            Err(err())
        }
        async fn set_permissions(
            &self,
            _t: &PermTarget,
            _perms: &[PermEntry],
        ) -> Result<(), ApiError> {
            Err(err())
        }
        async fn remove_permissions(
            &self,
            _t: &PermTarget,
            _names: &[String],
        ) -> Result<(), ApiError> {
            Err(err())
        }
        async fn token_create(
            &self,
            _k: GroupKind,
            _gid: u32,
            _d: &str,
        ) -> Result<String, ApiError> {
            Err(err())
        }
        async fn token_delete(&self, _t: &str) -> Result<(), ApiError> {
            Err(err())
        }
        async fn client_db_delete(&self, _cldbid: u32) -> Result<(), ApiError> {
            Err(err())
        }
        async fn server_edit(&self, _props: &BTreeMap<String, String>) -> Result<(), ApiError> {
            Err(err())
        }
    }

    /// Consumidor por genéricos (no `dyn`): exige `T: ServerApi` y `Send`.
    async fn generic_consumer<T: ServerApi>(api: &T) -> ApiError {
        let _ = api.channels().await;
        api.token_create(GroupKind::Server, 9, "d")
            .await
            .expect_err("dummy always errors")
    }

    #[tokio::test]
    async fn trait_is_usable_through_generics() {
        let api = DummyApi;
        // El futuro es Send (el trait exige Self: Send + Sync): se puede
        // spawnear en otro hilo, como hará el actor de conexión en 2.2.
        let h = tokio::spawn(async move {
            let api = api;
            generic_consumer(&api).await
        });
        let e = h.await.expect("task joins");
        assert!(matches!(e, ApiError::Unsupported(_)));
    }

    // ---- dyn-compatibilidad y Send (fruto de la conversión a async_trait) ----
    //
    // El servidor MCP de la Fase 5 (rmcp) necesita handler futures que se
    // puedan `tokio::spawn`ear (Send) y guardar la API como `Arc<dyn
    // ServerApi>`. Antes de la conversión (async fn nativos en el trait) los
    // futuros eran `!Send` y el trait NO era dyn-compatible (4.1 tuvo que
    // construir un puente ad hoc). Estos tests congelan ambas propiedades.

    /// Compila `Box<dyn ServerApi>` y responde a una llamada: el trait ES
    /// dyn-compatible con `#[async_trait]`.
    #[tokio::test]
    async fn dyn_compat() {
        let api: Box<dyn ServerApi> = Box::new(FakeServer::new());
        let groups = api.server_groups().await.expect("server_groups vía dyn");
        assert!(!groups.is_empty(), "el fake siempre trae grupos");
    }

    /// La Fase 5 exacta: `Arc<dyn ServerApi>` dentro de un `tokio::spawn`
    /// (el handler se ejecuta en otra tarea y devuelve su resultado).
    #[tokio::test]
    async fn dyn_api_is_spawnable() {
        let api: std::sync::Arc<dyn ServerApi> = std::sync::Arc::new(FakeServer::new());
        let h = tokio::spawn(async move { api.server_groups().await.map(|g| g.len()) });
        let n = h.await.expect("task joins").expect("server_groups");
        assert!(n > 0, "la llamada corrió en otra tarea");
    }

    /// El futuro de un método del trait es `Send` (boxed por `#[async_trait]`):
    /// se puede MOVER a otra tarea antes de hacer `.await`.
    #[test]
    fn futures_are_send() {
        fn assert_send<T: Send>(_: T) {}
        let api = FakeServer::new();
        let fut = api.channels();
        assert_send(fut);
    }

    // Los tipos del modelo que el trait mueve son Serialize/Deserialize
    // (contrato congelado del que dependen snapshot 3.1 y tools 5.x).
    #[test]
    fn model_types_flow_through_api_types() {
        let entry = PermEntry {
            name: "b_channel_create_temporary".into(),
            id: Some(92),
            value: PermValue::Bool(true),
            negated: false,
            skip: false,
        };
        let v = serde_json::to_string(&entry).expect("entry serde");
        assert!(v.contains("b_channel_create_temporary"));
    }
}
