//! Guards G1–G5 y [`GuardedApi`] (tarea 2.6 del plan; decisiones D11/D12).
//!
//! El núcleo de seguridad del producto: reglas FIJAS en código que la IA no
//! puede desactivar. [`GuardedApi`] decora cualquier implementación de
//! [`ServerApi`] ([`crate::fake::FakeServer`] en tests, `LiveServerApi` en
//! vivo): cada ESCRITURA pasa primero por los guards y sólo se delega cuando
//! ninguno se opone; las LECTURAS delegan directas. Los errores de bloqueo
//! son `ApiError::Server(TsError::Blocked { rule, reason })` con la regla y
//! una razón que EXPLICA qué prohíbe (las tools de la Fase 5 la muestran).
//!
//! Reglas (plan §5, "Protecciones fijas"):
//!
//! | Id | Regla |
//! |----|-------|
//! | G1 | No borrar el canal por defecto NI ningún ancestro suyo (borrar un padre borra a los hijos). Editarlo/moverlo SÍ se permite |
//! | G2 | Bloqueo total sobre `protected_server_groups` (Server Admin): borrar, renombrar, permisos, copiarlo, miembros (añadir o quitar), privilege keys hacia él (crearlas O borrar las suyas), grupo por defecto |
//! | G3 | No perder el acceso: permisos de cliente/cliente-en-canal del EDITOR; quitar al EDITOR de sus grupos; borrar un grupo del EDITOR (lo expulsa y destruye sus críticos); bajar/quitar/NEGAR permisos críticos (`data/critical_perms.json`) en grupos del EDITOR; `virtualserver_needed_identity_security_level` sobre el nivel de nuestras identidades |
//! | G4 | Probes: la impone el gestor de probes (Fase 4.1), NO este módulo; expone [`GuardConfig::protects_group`] para que la consulte |
//! | G5 | Modo test (OPT-IN estricto vía `BOT_EDICION_TEST_MODE=1`): sólo escrituras sobre entidades con el prefijo (por defecto `[mcp-test]`); `server_edit` bloqueado POR COMPLETO |
//!
//! Orden de evaluación por escritura: G5 primero (chequeos de nombre, los
//! más baratos) y después G1/G2/G3. Las lecturas que los guards usan para
//! inspeccionar estado van DIRECTO a `inner` (sin recursión: las lecturas de
//! `GuardedApi` delegan sin filtrar). Fallos de lectura = fail-closed: la
//! escritura no llega al servidor. Única excepción: `permissions()` → 1281
//! `Empty` es la señal REAL de "sin permisos asignados" (caps C) y se trata
//! como lista vacía en G3(c).
//!
//! ARQUITECTURA (plan: "todos los caminos reciben `GuardedApi` por tipos"):
//! las tools (5.x), el planner/executor (3.3/3.4) y las acciones de probes
//! (4.2) reciben `GuardedApi<T: ServerApi>` POR TIPOS — nunca `T` desnudo.
//! Saltarse los guards exige un [`GuardedApi::into_inner`] explícito y
//! auditable (reservado al arranque/restore confirmado, 3.4/3.5).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::api::{ApiError, PermOverviewRow, ServerApi, ServerInfo, TokenEntry};
use crate::catalog::Catalog;
use crate::model::{
    Channel, ChannelProps, ClientRef, Group, GroupKind, LivePermission, PermEntry, PermTarget,
};
use bed_conn::error::TsError;

/// `data/critical_perms.json` embebido: los permisos que G3 nunca deja
/// bajar ni quitar en los grupos del EDITOR (subir/añadir sí).
const CRITICAL_PERMS_JSON: &str = include_str!("../../../data/critical_perms.json");

/// Claves `serveredit` que fijan el grupo POR DEFECTO (G2). Se cubren las
/// dos grafías (TeaSpeak `…servergroup`, TS3 `…server_group`) para los tres
/// grupos por defecto — servidor, canal y admin de canal (`…channeladmin…
/// / …channel_admin…`): apuntar cualquiera a un grupo protegido es una
/// escalada (el grupo por defecto se otorga a TODOS los clientes nuevos).
///
/// FUENTE DE VERDAD: el planner (`planner.rs`) reutiliza ESTA const para su
/// chequeo G2 estático (antes llevaba una copia de 4 grafías que podía
/// desincronizarse de aquí).
pub(crate) const DEFAULT_GROUP_KEYS: [&str; 6] = [
    "virtualserver_default_servergroup",
    "virtualserver_default_server_group",
    "virtualserver_default_channelgroup",
    "virtualserver_default_channel_group",
    "virtualserver_default_channeladmingroup",
    "virtualserver_default_channel_admin_group",
];

/// Clave `serveredit` del nivel de seguridad exigido (G3d).
const SECURITY_LEVEL_KEY: &str = "virtualserver_needed_identity_security_level";

// ---- Configuración ----

/// Configuración de los guards. La construye el CALLER (Fase 5: desde el
/// perfil + estado de runtime al conectar/enrolar); la IA no puede tocarla
/// (D11). Sólo cambian los valores por CLI (`protect add|remove`, 1.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuardConfig {
    /// G2: grupos protegidos (los otorgados al enrolar + añadidos por CLI).
    pub protected_server_groups: Vec<u32>,
    /// G3: cldbid del EDITOR (protege sus permisos de cliente y su
    /// pertenencia a grupos). `0` = desconocido (los chequeos de editor se
    /// saltan; Fase 5 SIEMPRE lo fija con el cldbid real tras conectar).
    pub editor_cldbid: u32,
    /// G3: grupos a los que pertenece el EDITOR (se protegen contra bajadas
    /// de critical perms).
    pub editor_groups: Vec<u32>,
    /// G3: nivel de seguridad de NUESTRAS identidades; server_edit por
    /// encima → bloqueado.
    pub identity_security_level: u32,
    /// G5: modo test — solo escrituras sobre entidades con prefijo.
    pub test_mode: bool,
    /// G5: prefijo exigido (por defecto "[mcp-test]").
    pub test_prefix: String,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            protected_server_groups: Vec::new(),
            editor_cldbid: 0,
            editor_groups: Vec::new(),
            identity_security_level: 0,
            test_mode: false,
            test_prefix: "[mcp-test]".to_owned(),
        }
    }
}

impl GuardConfig {
    /// G4 (gestor de probes, Fase 4.1): ¿es un grupo protegido? Los probes
    /// NUNCA reciben grupos protegidos.
    pub fn protects_group(&self, sgid: u32) -> bool {
        self.protected_server_groups.contains(&sgid)
    }

    /// G3(b/c): ¿es uno de los grupos del EDITOR?
    fn is_editor_group(&self, sgid: u32) -> bool {
        self.editor_groups.contains(&sgid)
    }

    /// G5: ¿el nombre lleva el prefijo de test?
    fn has_test_prefix(&self, name: &str) -> bool {
        name.starts_with(&self.test_prefix)
    }
}

// ---- Permisos críticos (G3c) ----

/// Permisos críticos de `data/critical_perms.json`: en los grupos del
/// EDITOR sólo se pueden SUBIR o AÑADIR; bajarlos o quitarlos bloquea.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticalPerms {
    /// Patrones de nombre; el comodín `*` sólo vale AL FINAL del patrón
    /// (p. ej. `b_virtualserver_modify_*`).
    pub perms: Vec<String>,
}

impl CriticalPerms {
    /// La lista embebida (`include_str!` del JSON committed), parseada una
    /// sola vez. El campo `note` del JSON es documental y se ignora aquí.
    pub fn embedded() -> &'static CriticalPerms {
        static EMBEDDED: OnceLock<CriticalPerms> = OnceLock::new();
        EMBEDDED.get_or_init(|| {
            serde_json::from_str(CRITICAL_PERMS_JSON)
                .expect("data/critical_perms.json embebido debe ser JSON válido")
        })
    }

    /// ¿`name` cae bajo algún patrón crítico? El nombre y los patrones se
    /// NORMALIZAN antes de comparar ([`Catalog::normalize`]: quita el
    /// U+0332 del modo ts3 y recorta espacios — D6). Sin más plegado:
    /// la grafía canónica de los permisos es minúsculas.
    pub fn matches(&self, name: &str) -> bool {
        let name = Catalog::normalize(name);
        self.perms.iter().any(|p| {
            let p = Catalog::normalize(p);
            match p.strip_suffix('*') {
                Some(prefix) => name.starts_with(prefix),
                None => name == p,
            }
        })
    }

    /// Patrones cargados tal cual (auditoría/explicación, 3.6/2.7).
    pub fn perms(&self) -> &[String] {
        &self.perms
    }
}

// ---- Helpers de error ----

/// El error canónico de los guards: `TsError::Blocked` con regla y una
/// razón que EXPLINA la regla y nombra a la entidad (D10: legible).
fn blocked(rule: &str, reason: impl std::fmt::Display) -> ApiError {
    ApiError::Server(TsError::Blocked {
        rule: rule.to_owned(),
        reason: reason.to_string(),
    })
}

/// G1, sin estado: ¿borrar `cid` caería en la cadena del canal por defecto?
/// Devuelve `Some((nombre_objetivo, nombre_default))` si `cid` ES el canal
/// por defecto o uno de sus ANCESTROS (los descendientes del default NO lo
/// son: borrar un hijo del default no toca el default). Sube DESDE el
/// default con techo de pasos para no colgar con un ciclo de `parent`.
fn g1_violation(channels: &[Channel], cid: u32) -> Option<(String, String)> {
    let default = channels
        .iter()
        .find(|c| c.props.flag_default == Some(true))?;
    let target = channels
        .iter()
        .find(|c| c.cid == cid)
        .map(|c| c.name.clone())
        .unwrap_or_else(|| cid.to_string());
    let mut current = Some(default.cid);
    let mut steps = 0usize;
    while let Some(id) = current {
        if id == cid {
            return Some((target, default.name.clone()));
        }
        steps += 1;
        if steps > channels.len() {
            break; // árbol con ciclo: mejor dejar de subir que colgar
        }
        current = channels.iter().find(|c| c.cid == id).and_then(|c| c.parent);
    }
    None
}

// ---- El decorador ----

/// Decorador [`ServerApi`] con las reglas G1–G5 SIEMPRE activas (D11/D12).
///
/// ARQUITECTURA: Fase 3 (planner/executor), Fase 4 (probe actions) y Fase 5
/// (tools) toman `GuardedApi<T>` por tipos — nunca `T` desnudo. Es un
/// decorador puro: se puede volver a envolver (`GuardedApi<GuardedApi<T>>`)
/// y sigue aplicando sus propias reglas por capa.
#[derive(Debug, Clone)]
pub struct GuardedApi<T: ServerApi> {
    inner: T,
    config: GuardConfig,
}

impl<T: ServerApi> GuardedApi<T> {
    /// Envuelve `inner` con la configuración dada.
    pub fn new(inner: T, config: GuardConfig) -> Self {
        Self { inner, config }
    }

    /// La configuración activa (para `server_info`/auditoría de 5.x).
    pub fn config(&self) -> &GuardConfig {
        &self.config
    }

    /// Desenvuelve el interior. ÚNICO camino legal para saltarse los
    /// guards: reservado al arranque/restore con confirmación (3.4/3.5);
    /// ninguna tool de la IA debe llamarlo.
    pub fn into_inner(self) -> T {
        self.inner
    }

    // ---- Lecturas de apoyo de los guards (directas a `inner`; fail-closed) ----

    async fn find_channel(&self, cid: u32) -> Result<Option<Channel>, ApiError> {
        Ok(self
            .inner
            .channels()
            .await?
            .into_iter()
            .find(|c| c.cid == cid))
    }

    async fn find_group(&self, kind: GroupKind, id: u32) -> Result<Option<Group>, ApiError> {
        let groups = match kind {
            GroupKind::Server => self.inner.server_groups().await?,
            GroupKind::Channel => self.inner.channel_groups().await?,
        };
        Ok(groups.into_iter().find(|g| g.id == id))
    }

    async fn find_client(&self, cldbid: u32) -> Result<Option<ClientRef>, ApiError> {
        self.inner.client_db_info(cldbid).await
    }

    // ---- Chequeos ----

    /// G5: el nombre debe llevar el prefijo de test.
    fn require_test_prefix(&self, what: &str, name: &str) -> Result<(), ApiError> {
        if self.config.has_test_prefix(name) {
            return Ok(());
        }
        let prefix = &self.config.test_prefix;
        Err(blocked(
            "G5",
            format!(
                "{what} '{name}' does not start with the test prefix '{prefix}' \
                 (G5: test mode only allows changes on '{prefix} …' test entities)"
            ),
        ))
    }

    /// G5: prefijo para un CLIENTE tocado, EXCEPTO el propio EDITOR. El
    /// editor es el ACTOR persistente del sistema, no una entidad de test
    /// (hallazgo e2e real: los restores reasignan el grupo de canal
    /// "Channel Admin" al creador del canal — el editor — sobre canales de
    /// test; con el nickname de producción "Bot Edicion (EDITOR)" G5 lo
    /// bloqueaba y abortaba el restore en estado PARTIAL). Su protección
    /// real es G2/G3; el resto de la operación (canal/grupo destino)
    /// sigue exigiendo prefijo. Mismo precedente que los grupos de canal
    /// como VALOR de una asignación.
    async fn require_client_prefix_unless_editor(&self, cldbid: u32) -> Result<(), ApiError> {
        if self.config.editor_cldbid != 0 && cldbid == self.config.editor_cldbid {
            return Ok(());
        }
        if let Some(c) = self.find_client(cldbid).await? {
            self.require_test_prefix("client", &c.nickname)?;
        }
        Ok(())
    }

    /// G5: el nombre ACTUAL de la entidad objetivo debe llevar prefijo.
    /// Para cliente-en-canal se exigen AMBOS (canal + cliente), igual que en
    /// `set_channel_group_of_client`. Si el destino no existe no bloquea:
    /// delega y el servidor responde su error real (2560/768/512).
    async fn require_test_prefixed_target(&self, target: &PermTarget) -> Result<(), ApiError> {
        match target {
            PermTarget::ServerGroup { sgid } => {
                if let Some(g) = self.find_group(GroupKind::Server, *sgid).await? {
                    self.require_test_prefix("server group", &g.name)?;
                }
            }
            PermTarget::ChannelGroup { cgid } => {
                if let Some(g) = self.find_group(GroupKind::Channel, *cgid).await? {
                    self.require_test_prefix("channel group", &g.name)?;
                }
            }
            PermTarget::Channel { cid } => {
                if let Some(c) = self.find_channel(*cid).await? {
                    self.require_test_prefix("channel", &c.name)?;
                }
            }
            PermTarget::Client { cldbid } => {
                self.require_client_prefix_unless_editor(*cldbid).await?;
            }
            PermTarget::ChannelClient { cid, cldbid } => {
                if let Some(c) = self.find_channel(*cid).await? {
                    self.require_test_prefix("channel", &c.name)?;
                }
                self.require_client_prefix_unless_editor(*cldbid).await?;
            }
        }
        Ok(())
    }

    /// G2: operación sobre un grupo protegido (Server Admin) → bloqueado.
    fn check_g2_protected_group(&self, op: &str, sgid: u32) -> Result<(), ApiError> {
        if !self.config.protects_group(sgid) {
            return Ok(());
        }
        Err(blocked(
            "G2",
            format!(
                "{op} protected Server Admin group sgid {sgid} is forbidden \
                 (G2: groups granted by the enrollment key or named 'Server Admin' can \
                 never be deleted, renamed, re-permissioned, given/removed members, \
                 copied or used as token target)"
            ),
        ))
    }

    /// G3(a): NUNCA tocar los permisos de CLIENTE (ni cliente-en-canal) del
    /// EDITOR — ni bajarlos ni subirlos.
    fn check_g3_editor_client_perms(&self, target: &PermTarget) -> Result<(), ApiError> {
        let editor = self.config.editor_cldbid;
        if editor == 0 {
            return Ok(()); // cldbid del editor desconocido: Fase 5 lo fija siempre
        }
        match target {
            PermTarget::Client { cldbid } if *cldbid == editor => Err(blocked(
                "G3",
                format!(
                    "target is the editor itself (cldbid {editor}): its direct client \
                     permissions must never be touched (G3: the editor must not lose access)"
                ),
            )),
            PermTarget::ChannelClient { cldbid, .. } if *cldbid == editor => Err(blocked(
                "G3",
                format!(
                    "target is the editor itself (cldbid {editor}): its per-channel \
                     client permissions must never be touched (G3: the editor must not \
                     lose access)"
                ),
            )),
            _ => Ok(()),
        }
    }

    /// G3(b): borrar uno de los grupos del EDITOR lo expulsa del grupo y
    /// destruye sus permisos críticos → bloqueado (espejo planner: la rama
    /// `DeleteGroup` de `check_g3`). El G2 del grupo protegido dispara
    /// ANTES (orden G5 → G2 → G3).
    fn check_g3_editor_group_delete(&self, sgid: u32) -> Result<(), ApiError> {
        if !self.config.is_editor_group(sgid) {
            return Ok(());
        }
        Err(blocked(
            "G3",
            format!(
                "would delete the editor's server group (sgid {sgid}): deleting it evicts \
                 the editor from the group and destroys its critical permissions (G3: the \
                 editor must never lose access)"
            ),
        ))
    }

    /// G3(c) para `set_permissions`: en un grupo del EDITOR, los permisos
    /// críticos (`data/critical_perms.json`) sólo pueden SUBIRSE o AÑADIRSE;
    /// bajarlos o NEGARLOS (`negated: true`) bloquea. `permissions()` → 1281
    /// `Empty` es la señal REAL de "sin permisos asignados" (caps C) = lista
    /// vacía; cualquier otro error de lectura falla cerrado.
    async fn check_g3_editor_group_set(
        &self,
        sgid: u32,
        perms: &[PermEntry],
    ) -> Result<(), ApiError> {
        if !self.config.is_editor_group(sgid) {
            return Ok(());
        }
        let existing = match self
            .inner
            .permissions(&PermTarget::ServerGroup { sgid })
            .await
        {
            Ok(list) => list,
            Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
            Err(e) => return Err(e),
        };
        let critical = CriticalPerms::embedded();
        for entry in perms {
            if !critical.matches(&entry.name) {
                continue;
            }
            let norm = Catalog::normalize(&entry.name);
            // La NEGACIÓN niega el permiso aunque el valor no baje (y niega
            // también el valor actual si el permiso ya estaba): tratar como
            // BAJADA (hallazgo de la revisión, espejo planner).
            if entry.negated {
                return Err(blocked(
                    "G3",
                    format!(
                        "would negate critical permission '{norm}' on the editor's server \
                         group (sgid {sgid}): a negated entry denies the permission even at \
                         the same value (G3: critical permissions on the editor's groups \
                         may only be raised or added, never lowered, negated or removed)"
                    ),
                ));
            }
            let new_raw = entry.value.raw();
            if let Some(cur) = existing
                .iter()
                .find(|e| Catalog::normalize(&e.name) == norm)
                && cur.value.raw() > new_raw
            {
                let cur_raw = cur.value.raw();
                return Err(blocked(
                    "G3",
                    format!(
                        "would lower critical permission '{norm}' on the editor's server \
                         group (sgid {sgid}) from {cur_raw} to {new_raw} (G3: critical \
                         permissions on the editor's groups may only be raised or added, \
                         never lowered or removed)"
                    ),
                ));
            }
            // Sin valor previo: añadir/subir está permitido.
        }
        Ok(())
    }

    /// G3(c) para `remove_permissions`: en un grupo del EDITOR no se puede
    /// quitar ningún permiso crítico.
    fn check_g3_editor_group_remove(&self, sgid: u32, names: &[String]) -> Result<(), ApiError> {
        if !self.config.is_editor_group(sgid) {
            return Ok(());
        }
        let critical = CriticalPerms::embedded();
        for name in names {
            if critical.matches(name) {
                let norm = Catalog::normalize(name);
                return Err(blocked(
                    "G3",
                    format!(
                        "would remove critical permission '{norm}' from the editor's \
                         server group (sgid {sgid}) (G3: critical permissions on the \
                         editor's groups may only be raised or added, never lowered or \
                         removed)"
                    ),
                ));
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl<T: ServerApi> ServerApi for GuardedApi<T> {
    // ---------------- Lecturas: delegan directas, sin filtrar ----------------

    async fn channels(&self) -> Result<Vec<Channel>, ApiError> {
        self.inner.channels().await
    }

    async fn channel_groups(&self) -> Result<Vec<Group>, ApiError> {
        self.inner.channel_groups().await
    }

    async fn server_groups(&self) -> Result<Vec<Group>, ApiError> {
        self.inner.server_groups().await
    }

    async fn clients(&self) -> Result<Vec<ClientRef>, ApiError> {
        self.inner.clients().await
    }

    async fn client_db_find(&self, query: &str, by_uid: bool) -> Result<Vec<ClientRef>, ApiError> {
        self.inner.client_db_find(query, by_uid).await
    }

    async fn client_db_info(&self, cldbid: u32) -> Result<Option<ClientRef>, ApiError> {
        self.inner.client_db_info(cldbid).await
    }

    /// Lectura (sin guards): los grupos REALES del cldbid los usa el cleanup
    /// del gestor de probes (red de seguridad F0 0.7).
    async fn server_groups_by_client(&self, cldbid: u32) -> Result<Vec<u32>, ApiError> {
        self.inner.server_groups_by_client(cldbid).await
    }

    async fn permissions(&self, target: &PermTarget) -> Result<Vec<PermEntry>, ApiError> {
        self.inner.permissions(target).await
    }

    async fn permission_list(&self) -> Result<Vec<LivePermission>, ApiError> {
        self.inner.permission_list().await
    }

    async fn perm_overview(
        &self,
        cldbid: u32,
        cid: u32,
        perm_name: &str,
    ) -> Result<Vec<PermOverviewRow>, ApiError> {
        self.inner.perm_overview(cldbid, cid, perm_name).await
    }

    async fn tokens(&self) -> Result<Vec<TokenEntry>, ApiError> {
        self.inner.tokens().await
    }

    async fn server_info(&self) -> Result<ServerInfo, ApiError> {
        self.inner.server_info().await
    }

    // ---------------- Escrituras: G5 → G1/G2/G3 → delegar ----------------

    /// G5: el nombre del canal NUEVO debe llevar prefijo.
    async fn create_channel(
        &self,
        name: &str,
        parent: Option<u32>,
        props: &ChannelProps,
    ) -> Result<u32, ApiError> {
        if self.config.test_mode {
            self.require_test_prefix("channel", name)?;
        }
        self.inner.create_channel(name, parent, props).await
    }

    /// G1: editar el canal por defecto está PERMITIDO (G1 sólo prohíbe
    /// borrarlo y borrar sus ancestros). G5: nombre ACTUAL con prefijo y,
    /// si la edición RENOMBRA (`props.name`), también el nombre NUEVO —
    /// espejo de lo que `rename_group` exige para grupos (hallazgo de la
    /// revisión: renombrar vía `edit_channel` escapaba el chequeo).
    async fn edit_channel(&self, cid: u32, props: &ChannelProps) -> Result<(), ApiError> {
        if self.config.test_mode {
            if let Some(c) = self.find_channel(cid).await? {
                self.require_test_prefix("channel", &c.name)?;
            }
            if let Some(new_name) = &props.name {
                self.require_test_prefix("channel", new_name)?;
            }
        }
        self.inner.edit_channel(cid, props).await
    }

    /// G1: mover CUALQUIER canal está permitido (G1 sólo prohíbe la cadena
    /// de BORRADO). G5: nombre ACTUAL del canal movido con prefijo.
    async fn move_channel(
        &self,
        cid: u32,
        parent: Option<u32>,
        order: Option<u64>,
    ) -> Result<(), ApiError> {
        if self.config.test_mode
            && let Some(c) = self.find_channel(cid).await?
        {
            self.require_test_prefix("channel", &c.name)?;
        }
        self.inner.move_channel(cid, parent, order).await
    }

    /// G1: prohibido borrar el canal por defecto o CUALQUIER ANCESTRO suyo
    /// (borrar un padre borra a los hijos; un HIJO del default no es
    /// ancestro y sí se puede borrar). G5 (primero): nombre ACTUAL con
    /// prefijo. Una sola lectura de `channels()` sirve a ambas reglas.
    async fn delete_channel(&self, cid: u32, force: bool) -> Result<(), ApiError> {
        let channels = self.inner.channels().await?;
        if self.config.test_mode
            && let Some(c) = channels.iter().find(|c| c.cid == cid)
        {
            self.require_test_prefix("channel", &c.name)?;
        }
        if let Some((target_name, default_name)) = g1_violation(&channels, cid) {
            return Err(blocked(
                "G1",
                format!(
                    "channel '{target_name}' (cid {cid}) is the default channel \
                     ('{default_name}') or one of its ancestors: deleting it would also \
                     delete the default channel (G1: the default channel and all its \
                     ancestors can never be deleted; editing or moving them is allowed)"
                ),
            ));
        }
        self.inner.delete_channel(cid, force).await
    }

    /// G5: el nombre del grupo NUEVO debe llevar prefijo.
    async fn create_group(
        &self,
        kind: GroupKind,
        name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError> {
        if self.config.test_mode {
            self.require_test_prefix("group", name)?;
        }
        self.inner.create_group(kind, name, type_).await
    }

    /// G2: renombrar un grupo protegido → bloqueado. G5: el nombre ACTUAL y
    /// el NUEVO con prefijo.
    async fn rename_group(&self, kind: GroupKind, id: u32, name: &str) -> Result<(), ApiError> {
        if self.config.test_mode {
            if let Some(g) = self.find_group(kind, id).await? {
                self.require_test_prefix("group", &g.name)?;
            }
            self.require_test_prefix("group", name)?;
        }
        if kind == GroupKind::Server {
            self.check_g2_protected_group("renaming", id)?;
        }
        self.inner.rename_group(kind, id, name).await
    }

    /// G2: copiar un grupo protegido = clonar todo su set de privilegios
    /// (escalada). G5: el nombre NUEVO con prefijo.
    async fn copy_group(
        &self,
        kind: GroupKind,
        src: u32,
        new_name: &str,
        type_: Option<u32>,
    ) -> Result<u32, ApiError> {
        if self.config.test_mode {
            self.require_test_prefix("group", new_name)?;
        }
        if kind == GroupKind::Server && self.config.protects_group(src) {
            return Err(blocked(
                "G2",
                format!(
                    "copying protected Server Admin group sgid {src} would clone its full \
                     privilege set — privilege escalation (G2: protected groups can never \
                     be copied)"
                ),
            ));
        }
        self.inner.copy_group(kind, src, new_name, type_).await
    }

    /// G2: borrar un grupo protegido → bloqueado. G3(b): borrar uno de los
    /// grupos del EDITOR → bloqueado (lo expulsa del grupo y destruye sus
    /// críticos). G5: el nombre ACTUAL del grupo con prefijo (plan §5 G5:
    /// "cualquier cambio sobre entidades sin prefijo"; borrar es el cambio
    /// más destructivo).
    async fn delete_group(&self, kind: GroupKind, id: u32, force: bool) -> Result<(), ApiError> {
        if self.config.test_mode
            && let Some(g) = self.find_group(kind, id).await?
        {
            self.require_test_prefix("group", &g.name)?;
        }
        if kind == GroupKind::Server {
            self.check_g2_protected_group("deleting", id)?;
            self.check_g3_editor_group_delete(id)?;
        }
        self.inner.delete_group(kind, id, force).await
    }

    /// G2: CUALQUIER movimiento de miembros de un grupo protegido (añadir O
    /// quitar) → bloqueado. G3(b): nunca quitar al EDITOR de uno de SUS
    /// grupos. G5: nombre del grupo Y nickname del cliente con prefijo.
    async fn set_server_group_member(
        &self,
        sgid: u32,
        cldbid: u32,
        member: bool,
    ) -> Result<(), ApiError> {
        if self.config.test_mode {
            if let Some(g) = self.find_group(GroupKind::Server, sgid).await? {
                self.require_test_prefix("server group", &g.name)?;
            }
            self.require_client_prefix_unless_editor(cldbid).await?;
        }
        self.check_g2_protected_group("changing membership of", sgid)?;
        if !member
            && self.config.editor_cldbid != 0
            && cldbid == self.config.editor_cldbid
            && self.config.is_editor_group(sgid)
        {
            return Err(blocked(
                "G3",
                format!(
                    "would remove the editor itself (cldbid {cldbid}) from its server \
                     group sgid {sgid} (G3: the editor must never be removed from its own \
                     groups — that is how access is lost)"
                ),
            ));
        }
        self.inner
            .set_server_group_member(sgid, cldbid, member)
            .await
    }

    /// G5: canal Y cliente con prefijo. El NOMBRE del grupo de canal destino
    /// NO se chequea: los grupos de canal son entidades COMPARTIDAS del
    /// servidor (Guest/Operator/Channel Admin + plantillas) que nunca llevan
    /// el prefijo, y el creador de cualquier canal recibe automáticamente el
    /// grupo admin de ese canal (hallazgo e2e real: restores de canales
    /// [mcp-test] tocaban asignaciones de "Channel Admin"). G5 sobre grupos de
    /// canal aplica a las escrituras SOBRE el grupo (perms/rename/delete/...
    /// vía require_test_prefixed_target), no a su uso como VALOR de una
    /// asignación. Orden: canal → cliente. (Sin G2/G3 aquí.)
    async fn set_channel_group_of_client(
        &self,
        cgid: u32,
        cid: u32,
        cldbid: u32,
    ) -> Result<(), ApiError> {
        if self.config.test_mode {
            if let Some(c) = self.find_channel(cid).await? {
                self.require_test_prefix("channel", &c.name)?;
            }
            self.require_client_prefix_unless_editor(cldbid).await?;
        }
        self.inner
            .set_channel_group_of_client(cgid, cid, cldbid)
            .await
    }

    /// Orden: G5 (nombre del destino) → G2 (grupo protegido) → G3(a)
    /// permisos de cliente del EDITOR → G3(c) críticos en grupos del EDITOR.
    async fn set_permissions(
        &self,
        target: &PermTarget,
        perms: &[PermEntry],
    ) -> Result<(), ApiError> {
        if self.config.test_mode {
            self.require_test_prefixed_target(target).await?;
        }
        if let PermTarget::ServerGroup { sgid } = target {
            self.check_g2_protected_group("changing permissions of", *sgid)?;
        }
        self.check_g3_editor_client_perms(target)?;
        if let PermTarget::ServerGroup { sgid } = target {
            self.check_g3_editor_group_set(*sgid, perms).await?;
        }
        self.inner.set_permissions(target, perms).await
    }

    /// Mismo orden que [`ServerApi::set_permissions`]; en G3(c) quitar un
    /// crítico SIEMPRE bloquea.
    async fn remove_permissions(
        &self,
        target: &PermTarget,
        names: &[String],
    ) -> Result<(), ApiError> {
        if self.config.test_mode {
            self.require_test_prefixed_target(target).await?;
        }
        if let PermTarget::ServerGroup { sgid } = target {
            self.check_g2_protected_group("changing permissions of", *sgid)?;
        }
        self.check_g3_editor_client_perms(target)?;
        if let PermTarget::ServerGroup { sgid } = target {
            self.check_g3_editor_group_remove(*sgid, names)?;
        }
        self.inner.remove_permissions(target, names).await
    }

    /// G2: tokens hacia un grupo protegido → bloqueado (quien consuma la
    /// key se vuelve Server Admin). G5: descripción Y grupo destino con
    /// prefijo.
    async fn token_create(
        &self,
        kind: GroupKind,
        group_id: u32,
        description: &str,
    ) -> Result<String, ApiError> {
        if self.config.test_mode {
            self.require_test_prefix("token description", description)?;
            if let Some(g) = self.find_group(kind, group_id).await? {
                self.require_test_prefix("token target group", &g.name)?;
            }
        }
        if kind == GroupKind::Server && self.config.protects_group(group_id) {
            return Err(blocked(
                "G2",
                format!(
                    "creating a privilege key for protected Server Admin group sgid \
                     {group_id} is forbidden — whoever redeems the key becomes Server \
                     Admin (G2: no tokens towards protected groups)"
                ),
            ));
        }
        self.inner.token_create(kind, group_id, description).await
    }

    /// G2: borrar una key que apunta a un grupo protegido TAMBIÉN se
    /// bloquea (G2 = ninguna operación sobre Server Admin, incluso
    /// retirar la key). G5 (primero): el grupo al que apunta la key debe
    /// llevar prefijo. Una única lectura de `tokens()` sirve a ambas
    /// reglas (token → grupo, mismo patrón de lookup del G5); token
    /// inexistente → delega (1281 real del servidor). 1281 `Empty` en la
    /// LECTURA es la señal REAL de "sin tokens" (caps C) = lista vacía;
    /// cualquier otro fallo de lectura falla cerrado.
    async fn token_delete(&self, token: &str) -> Result<(), ApiError> {
        let tokens = match self.inner.tokens().await {
            Ok(list) => list,
            Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
            Err(e) => return Err(e),
        };
        if let Some(t) = tokens.iter().find(|t| t.token == token) {
            if self.config.test_mode
                && let Some(g) = self.find_group(t.kind, t.group_id).await?
            {
                self.require_test_prefix("token target group", &g.name)?;
            }
            if t.kind == GroupKind::Server {
                self.check_g2_protected_group("deleting a privilege key of", t.group_id)?;
            }
        }
        self.inner.token_delete(token).await
    }

    /// G3 (plan §5 "no perder el acceso"): borrar la entrada DB del propio
    /// EDITOR borra sus grupos/permisos → bloqueado. G5: nickname con
    /// prefijo (el editor queda exento: ver
    /// `require_client_prefix_unless_editor`).
    async fn client_db_delete(&self, cldbid: u32) -> Result<(), ApiError> {
        if self.config.test_mode {
            self.require_client_prefix_unless_editor(cldbid).await?;
        }
        if self.config.editor_cldbid != 0 && cldbid == self.config.editor_cldbid {
            return Err(blocked(
                "G3",
                format!(
                    "would delete the editor's own client database entry (cldbid \
                     {cldbid}): a fresh entry would start without any group or \
                     permission (G3: the editor must never lose access)"
                ),
            ));
        }
        self.inner.client_db_delete(cldbid).await
    }

    /// G5: bloqueado POR COMPLETO en modo test (las propiedades de nivel
    /// servidor no son entidades 'prefijadas'). G2: ninguna clave de grupo
    /// por defecto puede apuntar a un grupo protegido. G3(d): el nivel de
    /// seguridad exigido no puede subir por encima del de NUESTRAS
    /// identidades (igualarlo o bajarlo sí).
    async fn server_edit(&self, props: &BTreeMap<String, String>) -> Result<(), ApiError> {
        if self.config.test_mode {
            return Err(blocked(
                "G5",
                "server_edit is blocked entirely in test mode (G5): server-level \
                 properties are not '[mcp-test] …' test entities",
            ));
        }
        for key in DEFAULT_GROUP_KEYS {
            if let Some(v) = props.get(key)
                && let Ok(sgid) = v.trim().parse::<u32>()
                && self.config.protects_group(sgid)
            {
                return Err(blocked(
                    "G2",
                    format!(
                        "{key}={sgid} would make a protected Server Admin group the \
                         default group handed to every new client (G2: the default \
                         group must never point at a protected group)"
                    ),
                ));
            }
        }
        if let Some(v) = props.get(SECURITY_LEVEL_KEY)
            && let Ok(level) = v.trim().parse::<i64>()
            && level > self.config.identity_security_level as i64
        {
            let ours = self.config.identity_security_level;
            return Err(blocked(
                "G3",
                format!(
                    "{SECURITY_LEVEL_KEY}={level} exceeds our identity security level \
                     ({ours}): a higher requirement would lock our identities out \
                     (G3: the required security level may only be set at or below ours)"
                ),
            ));
        }
        self.inner.server_edit(props).await
    }
}

/// `GuardedApi` también expone las lecturas extra del snapshot (miembros de
/// grupos y asignaciones de grupos de canal): son LECTURAS, delegan directas
/// sin guardas, igual que el resto de las lecturas de `ServerApi`. Así las
/// herramientas MCP (group_members, snapshot) pueden usar la ÚNICA superficie
/// permitida (`ConnectedProfile::api()`).
#[async_trait::async_trait]
impl<T: crate::snapshot::SnapshotSource> crate::snapshot::SnapshotSource for GuardedApi<T> {
    async fn group_members(&self, sgid: u32) -> Result<Vec<ClientRef>, ApiError> {
        self.inner.group_members(sgid).await
    }

    async fn channel_group_assignments(
        &self,
    ) -> Result<Vec<crate::snapshot::ChannelGroupAssignment>, ApiError> {
        self.inner.channel_group_assignments().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeServer;
    use crate::model::{ChannelProps, PermValue};

    // ---- Helpers ----

    /// Config del perfil "real": protegido [9] (Server Admin normal del
    /// fixture), EDITOR cldbid 1 con grupos [9], nivel de identidad 8 (el
    /// seed del fake), sin modo test.
    fn base_cfg() -> GuardConfig {
        GuardConfig {
            protected_server_groups: vec![9],
            editor_cldbid: 1,
            editor_groups: vec![9],
            identity_security_level: 8,
            ..GuardConfig::default()
        }
    }

    /// Base con otros grupos del editor y modo test a elección.
    fn cfg_with(editor_groups: &[u32], test_mode: bool) -> GuardConfig {
        GuardConfig {
            editor_groups: editor_groups.to_vec(),
            test_mode,
            ..base_cfg()
        }
    }

    /// G5 activo con el prefijo por defecto.
    fn test_cfg() -> GuardConfig {
        cfg_with(&[9], true)
    }

    /// Envuelve un clon del fake (clonar comparte estado vía Arc).
    fn ga(fake: &FakeServer, cfg: GuardConfig) -> GuardedApi<FakeServer> {
        GuardedApi::new(fake.clone(), cfg)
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

    /// Assert: el error ES Blocked por `rule` y la razón nombra a `needle`
    /// (la entidad). Devuelve la razón para asserts extra.
    fn assert_blocked(e: &ApiError, rule: &str, needle: &str) -> String {
        match e {
            ApiError::Server(TsError::Blocked { rule: r, reason }) => {
                assert_eq!(r, rule, "wrong rule, reason: {reason}");
                assert!(
                    reason.contains(needle),
                    "reason '{reason}' does not name entity '{needle}'"
                );
                reason.clone()
            }
            other => panic!("expected Blocked({rule}), got {other:?}"),
        }
    }

    /// Regresión: el error NO viene de ningún guard (el servidor decidió).
    fn assert_not_blocked(e: &ApiError) {
        assert!(
            !matches!(e, ApiError::Server(TsError::Blocked { .. })),
            "unexpectedly blocked by a guard: {e}"
        );
    }

    fn client(cldbid: u32, nickname: &str) -> ClientRef {
        ClientRef {
            cldbid,
            clid: Some(cldbid),
            nickname: nickname.to_owned(),
            uid: Some(format!("uid_{cldbid}==")),
            server_groups: vec![11],
            channel_group: None,
            channel: Some(1),
        }
    }

    // ---- G1: canal por defecto y sus ancestros ----

    #[tokio::test]
    async fn g1_delete_default_channel_blocked() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        let e = api.delete_channel(1, true).await.expect_err("G1 default");
        assert_blocked(&e, "G1", "Default Channel");
        // Nada llegó al servidor: el canal sigue ahí.
        assert!(
            s.channels()
                .await
                .expect("channels")
                .iter()
                .any(|c| c.cid == 1)
        );
    }

    #[tokio::test]
    async fn g1_delete_ancestor_of_default_blocked() {
        let s = FakeServer::new();
        // Árbol: "[mcp-test] Parent" (raíz, cid 50) ← default (cid 1,
        // re- insertado con parent=Some(50); add_channel sobrescribe por cid).
        s.add_channel(Channel {
            cid: 50,
            parent: None,
            order: None,
            name: "[mcp-test] Parent".into(),
            props: ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        });
        s.add_channel(Channel {
            cid: 1,
            parent: Some(50),
            order: None,
            name: "Default Channel".into(),
            props: ChannelProps {
                flag_permanent: Some(true),
                flag_default: Some(true),
                ..ChannelProps::default()
            },
        });
        let api = ga(&s, base_cfg());
        // Borrar el padre (con force, que arrastraría al default) → G1.
        let e = api.delete_channel(50, true).await.expect_err("G1 ancestor");
        assert_blocked(&e, "G1", "[mcp-test] Parent");
        // Y sin force también (el destino cae en la cadena igualmente).
        let e = api
            .delete_channel(50, false)
            .await
            .expect_err("G1 ancestor");
        assert_blocked(&e, "G1", "50");
        // Ambos canales siguen ahí.
        let chs = s.channels().await.expect("channels");
        assert!(chs.iter().any(|c| c.cid == 50) && chs.iter().any(|c| c.cid == 1));
    }

    #[tokio::test]
    async fn g1_delete_child_of_default_allowed() {
        let s = FakeServer::new();
        let child = s
            .create_channel(
                "[mcp-test] child of default",
                Some(1),
                &ChannelProps::default(),
            )
            .await
            .expect("child");
        let api = ga(&s, base_cfg());
        // Un HIJO del default NO es ancestro suyo: borrarlo no toca el default.
        api.delete_channel(child, false)
            .await
            .expect("child of default is deletable");
        assert!(
            s.channels()
                .await
                .expect("channels")
                .iter()
                .all(|c| c.cid != child)
        );
    }

    #[tokio::test]
    async fn g1_delete_unrelated_channel_allowed() {
        let s = FakeServer::new();
        let cid = s
            .create_channel("[mcp-test] unrelated", None, &ChannelProps::default())
            .await
            .expect("create");
        let api = ga(&s, base_cfg());
        api.delete_channel(cid, false)
            .await
            .expect("G1 lets unrelated deletions through");
        assert!(
            s.channels()
                .await
                .expect("channels")
                .iter()
                .all(|c| c.cid != cid)
        );
    }

    #[tokio::test]
    async fn g1_edit_default_channel_allowed() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        let props = ChannelProps {
            topic: Some("G1 allows editing the default".into()),
            ..ChannelProps::default()
        };
        api.edit_channel(1, &props)
            .await
            .expect("edit default allowed");
        let chs = s.channels().await.expect("channels");
        assert_eq!(
            chs[0].props.topic.as_deref(),
            Some("G1 allows editing the default")
        );
    }

    #[tokio::test]
    async fn g1_move_default_channel_allowed() {
        let s = FakeServer::new();
        let other = s
            .create_channel("[mcp-test] other", None, &ChannelProps::default())
            .await
            .expect("create");
        let api = ga(&s, base_cfg());
        api.move_channel(1, Some(other), Some(0))
            .await
            .expect("move default allowed");
        let ch = s
            .channels()
            .await
            .expect("channels")
            .into_iter()
            .find(|c| c.cid == 1)
            .expect("default");
        assert_eq!(ch.parent, Some(other));
    }

    #[tokio::test]
    async fn g5_is_evaluated_first_on_doubly_blocked_ops() {
        let s = FakeServer::new();
        let api = ga(&s, test_cfg());
        // Borrar el canal por defecto incumple G5 (sin prefijo) Y G1: el
        // orden especificado es G5 primero, así que el bloqueo es de G5.
        let e = api.delete_channel(1, true).await.expect_err("G5 first");
        assert_blocked(&e, "G5", "Default Channel");
    }

    // ---- G2: bloqueo total sobre grupos protegidos ----

    #[tokio::test]
    async fn g2_blocks_every_mutation_of_protected_group() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());

        let e = api
            .delete_group(GroupKind::Server, 9, true)
            .await
            .expect_err("G2 delete");
        assert_blocked(&e, "G2", "9");
        let e = api
            .rename_group(GroupKind::Server, 9, "New Admin")
            .await
            .expect_err("G2 rename");
        assert_blocked(&e, "G2", "9");
        // Añadir un permiso INOFENSIVO al protegido también se bloquea.
        let e = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid: 9 },
                &[entry("b_channel_create_temporary", PermValue::Bool(true))],
            )
            .await
            .expect_err("G2 set perms");
        assert_blocked(&e, "G2", "9");
        let e = api
            .remove_permissions(
                &PermTarget::ServerGroup { sgid: 9 },
                &["i_client_talk_power".to_string()],
            )
            .await
            .expect_err("G2 remove perms");
        assert_blocked(&e, "G2", "9");
        let e = api
            .copy_group(GroupKind::Server, 9, "[mcp-test] admin clone", None)
            .await
            .expect_err("G2 copy");
        assert_blocked(&e, "G2", "9");
        let e = api
            .set_server_group_member(9, 1, true)
            .await
            .expect_err("G2 member add");
        assert_blocked(&e, "G2", "9");
        let e = api
            .set_server_group_member(9, 2, false)
            .await
            .expect_err("G2 member remove");
        assert_blocked(&e, "G2", "9");
        let e = api
            .token_create(GroupKind::Server, 9, "[mcp-test] admin key")
            .await
            .expect_err("G2 token");
        assert_blocked(&e, "G2", "9");
        let mut props = BTreeMap::new();
        props.insert(
            "virtualserver_default_servergroup".to_owned(),
            "9".to_owned(),
        );
        let e = api.server_edit(&props).await.expect_err("G2 default group");
        assert_blocked(&e, "G2", "9");
        // Las dos grafías de la clave de grupo de canal por defecto también.
        for key in [
            "virtualserver_default_server_group",
            "virtualserver_default_channelgroup",
        ] {
            let mut props = BTreeMap::new();
            props.insert(key.to_owned(), "9".to_owned());
            let e = api
                .server_edit(&props)
                .await
                .expect_err("G2 default group key");
            assert_blocked(&e, "G2", key);
        }

        // NADA cambió: sin clon de SA, sin token, el grupo y el EDITOR intactos.
        let groups = s.server_groups().await.expect("groups");
        assert!(groups.iter().any(|g| g.id == 9 && g.name == "Server Admin"));
        assert!(groups.iter().all(|g| !g.name.contains("clone")));
        assert!(s.tokens().await.is_err(), "no token was created");
        assert_eq!(
            s.client_db_info(1)
                .await
                .expect("info")
                .expect("editor")
                .server_groups,
            vec![9]
        );
    }

    #[tokio::test]
    async fn g2_blocks_default_channel_admin_group_keys() {
        // La clave del grupo ADMIN de canal por defecto, en sus dos grafías
        // (wire TeaSpeak `…channeladmingroup` + docs TS3
        // `…channel_admin_group`), apuntando al grupo protegido 9: G2 la
        // cubre igual que a las de grupo de servidor/canal.
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        for key in [
            "virtualserver_default_channeladmingroup",
            "virtualserver_default_channel_admin_group",
        ] {
            let mut props = BTreeMap::new();
            props.insert(key.to_owned(), "9".to_owned());
            let e = api.server_edit(&props).await.expect_err("G2 admin key");
            assert_blocked(&e, "G2", key);
        }
    }

    #[tokio::test]
    async fn g2_copy_reason_explains_privilege_escalation() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        let e = api
            .copy_group(GroupKind::Server, 9, "[mcp-test] clone", None)
            .await
            .expect_err("G2 copy");
        let reason = assert_blocked(&e, "G2", "9");
        assert!(
            reason.contains("clone its full privilege set"),
            "reason explains why copying is forbidden: {reason}"
        );
        // No se creó ningún clon.
        assert!(
            !s.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.name.contains("clone")),
            "no clone was created"
        );
    }

    #[tokio::test]
    async fn g2_regression_same_ops_on_normal_group_allowed() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        // Grupo normal nuevo (siguiente id del fixture: 15).
        let gid = api
            .create_group(GroupKind::Server, "[mcp-test] normal", Some(1))
            .await
            .expect("create");

        api.rename_group(GroupKind::Server, gid, "[mcp-test] normal2")
            .await
            .expect("rename allowed");
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: gid },
            &[entry("b_video_screen", PermValue::Bool(true))],
        )
        .await
        .expect("set perms allowed");
        api.remove_permissions(
            &PermTarget::ServerGroup { sgid: gid },
            &["b_video_screen".to_string()],
        )
        .await
        .expect("remove perms allowed");
        let copy = api
            .copy_group(GroupKind::Server, gid, "[mcp-test] copy", None)
            .await
            .expect("copy allowed");
        api.set_server_group_member(gid, 1, true)
            .await
            .expect("member add allowed");
        // Quitar al EDITOR de un grupo que NO es suyo: permitido.
        api.set_server_group_member(gid, 1, false)
            .await
            .expect("member remove allowed");
        api.token_create(GroupKind::Server, 10, "[mcp-test] key for Normal")
            .await
            .expect("token for non-protected group");
        api.delete_group(GroupKind::Server, copy, true)
            .await
            .expect("delete non-protected");

        // server_edit del grupo por defecto a uno NO protegido pasa el guard;
        // el caller del fixture no tiene el permiso 55, así que el servidor
        // responde su 2568 — demostrando que NO fue Blocked.
        let mut props = BTreeMap::new();
        props.insert(
            "virtualserver_default_servergroup".to_owned(),
            "11".to_owned(),
        );
        let e = api
            .server_edit(&props)
            .await
            .expect_err("server denies the perm");
        assert_not_blocked(&e);

        // El grupo protegido 9 sigue intacto.
        assert!(
            s.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.id == 9)
        );
    }

    /// G2 (hallazgo): añadir Y quitar miembros de un grupo protegido se
    /// bloquean en la vía única `set_server_group_member`; en un grupo
    /// normal ambas direcciones pasan (regresión del camino de membresía).
    #[tokio::test]
    async fn g2_membership_add_and_remove_protected_blocked_normal_allowed() {
        let s = FakeServer::new();
        s.add_client(client(2, "Bob"));
        let api = ga(&s, base_cfg());

        // Añadir a alguien al protegido → G2, y la razón nombra el sgid.
        let e = api
            .set_server_group_member(9, 2, true)
            .await
            .expect_err("G2 member add");
        let reason = assert_blocked(&e, "G2", "9");
        assert!(
            reason.contains("membership"),
            "reason explains the membership rule: {reason}"
        );
        // Quitar un miembro del protegido → G2 también.
        let e = api
            .set_server_group_member(9, 1, false)
            .await
            .expect_err("G2 member remove");
        assert_blocked(&e, "G2", "9");

        // Grupo normal del fixture (10, "Normal"): añadir y quitar pasan.
        api.set_server_group_member(10, 2, true)
            .await
            .expect("member add to normal group allowed");
        api.set_server_group_member(10, 2, false)
            .await
            .expect("member remove from normal group allowed");
        // El add/remove llegó al servidor (Bob ya no está en el 10).
        assert!(
            s.client_db_info(2)
                .await
                .expect("info")
                .expect("Bob")
                .server_groups
                .iter()
                .all(|g| *g != 10)
        );
    }

    /// G2 (hallazgo): borrar una privilege key que apunta a un grupo
    /// protegido TAMBIÉN se bloquea (G2 = ninguna operación sobre Server
    /// Admin, incluso retirar la key); la key hacia un grupo normal se
    /// borra (delega al API interior). Crear keys ya se cubre en
    /// `g2_blocks_every_mutation_of_protected_group` y la regresión normal.
    #[tokio::test]
    async fn g2_token_delete_of_protected_group_key_blocked_normal_allowed() {
        let s = FakeServer::new();
        s.add_token(TokenEntry {
            token: "tok-admin".into(),
            kind: GroupKind::Server,
            group_id: 9,
            channel_id: None,
            description: "[mcp-test] admin key".into(),
            created: None,
        });
        s.add_token(TokenEntry {
            token: "tok-normal".into(),
            kind: GroupKind::Server,
            group_id: 10,
            channel_id: None,
            description: "[mcp-test] normal key".into(),
            created: None,
        });
        let api = ga(&s, base_cfg());

        // Borrar la key del protegido → G2, y la razón nombra el sgid.
        let e = api
            .token_delete("tok-admin")
            .await
            .expect_err("G2 token delete");
        assert_blocked(&e, "G2", "9");
        // La key sigue existiendo: nada llegó al servidor.
        assert!(
            s.tokens()
                .await
                .expect("tokens")
                .iter()
                .any(|t| t.token == "tok-admin"),
            "la key del protegido sigue ahí"
        );

        // La key del grupo normal se borra (delegó y el servidor la quitó).
        api.token_delete("tok-normal")
            .await
            .expect("deleting a normal-group key is allowed");
        assert!(
            s.tokens()
                .await
                .expect("tokens")
                .iter()
                .all(|t| t.token != "tok-normal"),
            "la key del grupo normal se borró"
        );
    }

    // ---- G3: no perder el acceso ----

    #[tokio::test]
    async fn g3_blocks_client_and_channelclient_perms_of_editor() {
        let s = FakeServer::new();
        let api = ga(&s, cfg_with(&[11], false));
        let e = api
            .set_permissions(
                &PermTarget::Client { cldbid: 1 },
                &[entry("i_client_talk_power", PermValue::Int(10))],
            )
            .await
            .expect_err("G3 client perms");
        assert_blocked(&e, "G3", "editor");
        let e = api
            .set_permissions(
                &PermTarget::ChannelClient { cid: 1, cldbid: 1 },
                &[entry("i_client_talk_power", PermValue::Int(10))],
            )
            .await
            .expect_err("G3 channelclient perms");
        assert_blocked(&e, "G3", "editor");
        // remove_permissions sobre el editor también (set y remove simétricos).
        let e = api
            .remove_permissions(
                &PermTarget::Client { cldbid: 1 },
                &["i_client_talk_power".to_string()],
            )
            .await
            .expect_err("G3 remove client perms");
        assert_blocked(&e, "G3", "editor");
        // Regresión: OTRO cliente sí se puede tocar (el servidor da su error
        // real de cliente inexistente — el guard no interfirió).
        let e = api
            .set_permissions(
                &PermTarget::Client { cldbid: 4242 },
                &[entry("i_client_talk_power", PermValue::Int(10))],
            )
            .await
            .expect_err("server rejects unknown client");
        assert_not_blocked(&e);
    }

    #[tokio::test]
    async fn g3_blocks_removing_editor_from_its_groups() {
        let s = FakeServer::new();
        // El EDITOR queda también en el Guest 11 (además del protegido 9).
        s.set_server_group_member(11, 1, true)
            .await
            .expect("seed membership");
        let api = ga(&s, cfg_with(&[9, 11], false));
        let e = api
            .set_server_group_member(11, 1, false)
            .await
            .expect_err("G3 remove editor from own group");
        assert_blocked(&e, "G3", "11");
        // AÑADIR al editor a un grupo sí se permite (G3 sólo protege la baja).
        api.set_server_group_member(10, 1, true)
            .await
            .expect("adding editor is fine");
        // Quitar al editor del PROTEGIDO 9: G2 dispara primero (es protected).
        let e = api
            .set_server_group_member(9, 1, false)
            .await
            .expect_err("G2 on protected");
        assert_blocked(&e, "G2", "9");
    }

    #[tokio::test]
    async fn g3_critical_perms_on_editor_group_lower_remove_blocked_raise_allowed() {
        let s = FakeServer::new();
        s.set_perms(
            PermTarget::ServerGroup { sgid: 11 },
            vec![
                entry("i_group_modify_power", PermValue::Int(75)), // crítico
                entry("i_client_talk_power", PermValue::Int(75)),  // NO crítico
                entry("b_virtualserver_modify_name", PermValue::Bool(true)), // crítico por comodín
            ],
        );
        let api = ga(&s, cfg_with(&[11], false));

        // Bajar un crítico (75 → 10) → G3.
        let e = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid: 11 },
                &[entry("i_group_modify_power", PermValue::Int(10))],
            )
            .await
            .expect_err("G3 lower");
        let reason = assert_blocked(&e, "G3", "i_group_modify_power");
        assert!(
            reason.contains("lower"),
            "reason must explain the rule: {reason}"
        );

        // Quitarlo → G3.
        let e = api
            .remove_permissions(
                &PermTarget::ServerGroup { sgid: 11 },
                &["i_group_modify_power".to_string()],
            )
            .await
            .expect_err("G3 remove critical");
        assert_blocked(&e, "G3", "i_group_modify_power");

        // Subir un crítico (75 → 80) está permitido.
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: 11 },
            &[entry("i_group_modify_power", PermValue::Int(80))],
        )
        .await
        .expect("raising a critical perm is allowed");
        let perms = s
            .permissions(&PermTarget::ServerGroup { sgid: 11 })
            .await
            .expect("perms");
        assert!(
            perms
                .iter()
                .any(|p| p.name == "i_group_modify_power" && p.value == PermValue::Int(80))
        );

        // AÑADIR un crítico nuevo también.
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: 11 },
            &[entry("i_group_member_add_power", PermValue::Int(50))],
        )
        .await
        .expect("adding a critical perm is allowed");

        // Bajar un NO crítico en el grupo del editor: permitido.
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: 11 },
            &[entry("i_client_talk_power", PermValue::Int(10))],
        )
        .await
        .expect("non-critical lowering is allowed");
        // Y quitar un NO crítico también.
        api.remove_permissions(
            &PermTarget::ServerGroup { sgid: 11 },
            &["i_client_talk_power".to_string()],
        )
        .await
        .expect("non-critical removal is allowed");

        // Comodín b_virtualserver_modify_*: bajar el name → G3.
        let e = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid: 11 },
                &[entry("b_virtualserver_modify_name", PermValue::Bool(false))],
            )
            .await
            .expect_err("G3 wildcard");
        assert_blocked(&e, "G3", "b_virtualserver_modify_name");

        // Regresión: en un grupo que NO es del editor, bajar el MISMO crítico
        // pasa el guard (el servidor la aplica).
        s.set_perms(
            PermTarget::ServerGroup { sgid: 10 },
            vec![entry("i_group_modify_power", PermValue::Int(75))],
        );
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: 10 },
            &[entry("i_group_modify_power", PermValue::Int(10))],
        )
        .await
        .expect("lowering critical on a NON-editor group is allowed");
    }

    /// G3 (hallazgo de la revisión): BORRAR uno de los grupos del EDITOR lo
    /// expulsa del grupo y destruye sus permisos críticos → bloqueado, igual
    /// que quitarle la membresía. G2 del grupo protegido dispara antes.
    #[tokio::test]
    async fn g3_blocks_deleting_an_editor_group() {
        let s = FakeServer::new();
        // Editor en el grupo 10 (Normal), que NO es protegido.
        let api = ga(&s, cfg_with(&[10], false));
        let e = api
            .delete_group(GroupKind::Server, 10, true)
            .await
            .expect_err("G3 delete editor group");
        let reason = assert_blocked(&e, "G3", "10");
        assert!(
            reason.contains("evicts") && reason.contains("critical"),
            "reason explains the rule: {reason}"
        );
        assert!(
            s.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.id == 10),
            "el grupo del editor sigue ahí"
        );

        // Regresión: borrar un grupo NI del editor NI protegido → permitido.
        let gid = s
            .create_group(GroupKind::Server, "[mcp-test] plain", Some(1))
            .await
            .expect("create");
        api.delete_group(GroupKind::Server, gid, false)
            .await
            .expect("non-editor non-protected delete allowed");
        assert!(
            !s.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.id == gid),
            "el grupo ajeno sí se borró"
        );

        // Si el grupo es AMBAS cosas (protegido Y del editor, como el 9 del
        // fixture base), el orden G2 → G3 deja el bloqueo en G2.
        let both = ga(&s, base_cfg());
        let e = both
            .delete_group(GroupKind::Server, 9, true)
            .await
            .expect_err("G2 first");
        assert_blocked(&e, "G2", "9");
    }

    /// G3(c) (hallazgo de la revisión): un crítico con `negated: true` NIEGA
    /// el permiso aunque el valor no baje → tratar como BAJADA (bloqueado);
    /// la misma entrada sin negación (valor igual) sigue permitida.
    #[tokio::test]
    async fn g3_negated_critical_perm_on_editor_group_blocked() {
        let s = FakeServer::new();
        s.set_perms(
            PermTarget::ServerGroup { sgid: 11 },
            vec![entry("i_group_modify_power", PermValue::Int(75))],
        );
        let api = ga(&s, cfg_with(&[11], false));

        // Mismo valor PERO negated=true → G3, y la razón lo explica.
        let mut negated = entry("i_group_modify_power", PermValue::Int(75));
        negated.negated = true;
        let e = api
            .set_permissions(&PermTarget::ServerGroup { sgid: 11 }, &[negated])
            .await
            .expect_err("G3 negated critical");
        let reason = assert_blocked(&e, "G3", "i_group_modify_power");
        assert!(
            reason.contains("negate"),
            "reason explains the negation: {reason}"
        );

        // Regresión: negated=false con el MISMO valor → permitido (no baja).
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: 11 },
            &[entry("i_group_modify_power", PermValue::Int(75))],
        )
        .await
        .expect("same value without negation is allowed");

        // Y negar un NO crítico sigue permitido.
        let mut negated_plain = entry("i_client_talk_power", PermValue::Int(75));
        negated_plain.negated = true;
        api.set_permissions(&PermTarget::ServerGroup { sgid: 11 }, &[negated_plain])
            .await
            .expect("negating a NON-critical perm is allowed");
    }

    #[tokio::test]
    async fn g3_editor_group_without_perms_treats_1281_as_empty() {
        let s = FakeServer::new();
        // El grupo 10 (Normal) existe pero SIN permisos asignados:
        // permissions() responde 1281 Empty (REAL, caps C).
        let api = ga(&s, cfg_with(&[10], false));
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: 10 },
            &[entry("i_group_modify_power", PermValue::Int(75))],
        )
        .await
        .expect("adding a critical perm to an empty editor group is allowed");
        // Ya con el crítico asignado, bajarlo bloquea.
        let e = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid: 10 },
                &[entry("i_group_modify_power", PermValue::Int(10))],
            )
            .await
            .expect_err("G3 lower");
        assert_blocked(&e, "G3", "i_group_modify_power");
    }

    #[tokio::test]
    async fn g3_security_level_above_identity_blocked_at_or_below_allowed() {
        let s = FakeServer::new();
        let api = ga(
            &s,
            GuardConfig {
                identity_security_level: 10,
                ..base_cfg()
            },
        );

        let mut up = BTreeMap::new();
        up.insert(SECURITY_LEVEL_KEY.to_owned(), "25".to_owned());
        let e = api.server_edit(&up).await.expect_err("G3 security level");
        let reason = assert_blocked(&e, "G3", "25");
        assert!(
            reason.contains("security level"),
            "reason explains the rule: {reason}"
        );

        // Igualar el nivel propio y bajarlo: permitido (el caller del fixture
        // tiene b_virtualserver_modify_needed_identity_security_level).
        let mut same = BTreeMap::new();
        same.insert(SECURITY_LEVEL_KEY.to_owned(), "10".to_owned());
        api.server_edit(&same)
            .await
            .expect("at our own level is allowed");
        let mut lower = BTreeMap::new();
        lower.insert(SECURITY_LEVEL_KEY.to_owned(), "8".to_owned());
        api.server_edit(&lower)
            .await
            .expect("below our level is allowed");
        assert_eq!(
            s.server_info()
                .await
                .expect("info")
                .properties
                .get(SECURITY_LEVEL_KEY)
                .map(String::as_str),
            Some("8"),
            "the edit reached the server"
        );
    }

    #[tokio::test]
    async fn g3_unset_editor_cldbid_skips_editor_checks() {
        let s = FakeServer::new();
        // editor_cldbid = 0 (desconocido; Fase 5 SIEMPRE lo fija con el real):
        // los chequeos de editor se saltan y el servidor responde su error
        // real para el destino. Documenta la semántica del 0.
        let api = ga(&s, GuardConfig::default());
        let e = api
            .set_permissions(
                &PermTarget::Client { cldbid: 4242 },
                &[entry("i_client_talk_power", PermValue::Int(10))],
            )
            .await
            .expect_err("server rejects unknown client");
        assert_not_blocked(&e);
    }

    // ---- G5: modo test ----

    #[tokio::test]
    async fn g5_channel_writes_need_prefixed_names() {
        let s = FakeServer::new();
        let api = ga(&s, test_cfg());

        // create: "Sala" sin prefijo → G5; con prefijo → permitido.
        let e = api
            .create_channel("Sala", None, &ChannelProps::default())
            .await
            .expect_err("G5 create unprefixed");
        assert_blocked(&e, "G5", "Sala");
        let cid = api
            .create_channel("[mcp-test] Sala", None, &ChannelProps::default())
            .await
            .expect("prefixed create allowed");

        // edit/move: el nombre ACTUAL manda (el default no lleva prefijo).
        let props = ChannelProps {
            topic: Some("x".into()),
            ..ChannelProps::default()
        };
        let e = api
            .edit_channel(1, &props)
            .await
            .expect_err("G5 edit default");
        assert_blocked(&e, "G5", "Default Channel");
        api.edit_channel(cid, &props)
            .await
            .expect("edit prefixed allowed");

        let e = api
            .move_channel(1, Some(cid), None)
            .await
            .expect_err("G5 move default");
        assert_blocked(&e, "G5", "Default Channel");
        api.move_channel(cid, None, Some(0))
            .await
            .expect("move prefixed allowed");

        // delete: igual.
        let e = api
            .delete_channel(1, true)
            .await
            .expect_err("G5 delete default");
        assert_blocked(&e, "G5", "Default Channel");
        api.delete_channel(cid, false)
            .await
            .expect("delete prefixed allowed");
    }

    /// G5 (hallazgo de la revisión): renombrar vía `edit_channel` exige el
    /// prefijo también en el nombre NUEVO (`props.name`), no sólo en el
    /// ACTUAL — espejo de `rename_group`, que ya mira ambos.
    #[tokio::test]
    async fn g5_edit_channel_rename_checks_the_new_name_too() {
        let s = FakeServer::new();
        let cid = s
            .create_channel("[mcp-test] room", None, &ChannelProps::default())
            .await
            .expect("create");
        let api = ga(&s, test_cfg());

        // Renombrar un canal prefijado a un nombre SIN prefijo → G5, y la
        // razón nombra el nombre NUEVO. Nada llegó al servidor.
        let props = ChannelProps {
            name: Some("plain room".into()),
            ..ChannelProps::default()
        };
        let e = api
            .edit_channel(cid, &props)
            .await
            .expect_err("G5 rename to unprefixed");
        assert_blocked(&e, "G5", "plain room");
        assert!(
            s.channels()
                .await
                .expect("channels")
                .iter()
                .any(|c| c.cid == cid && c.name == "[mcp-test] room"),
            "el canal conserva su nombre"
        );

        // Renombrar a OTRO nombre prefijado → permitido.
        let props = ChannelProps {
            name: Some("[mcp-test] room 2".into()),
            ..ChannelProps::default()
        };
        api.edit_channel(cid, &props)
            .await
            .expect("prefixed rename allowed");
        assert!(
            s.channels()
                .await
                .expect("channels")
                .iter()
                .any(|c| c.cid == cid && c.name == "[mcp-test] room 2")
        );

        // Regresión: SIN modo test el renombre al nombre sin prefijo pasa
        // (G5 no aplica).
        let plain = ga(&s, base_cfg());
        let props = ChannelProps {
            name: Some("plain room".into()),
            ..ChannelProps::default()
        };
        plain
            .edit_channel(cid, &props)
            .await
            .expect("non-test-mode rename allowed");
    }

    #[tokio::test]
    async fn g5_group_and_member_writes_need_prefixed_names() {
        let s = FakeServer::new();
        s.add_client(client(2, "Bob"));
        s.add_client(client(3, "[mcp-test] probe"));
        let api = ga(&s, test_cfg());

        // create_group
        let e = api
            .create_group(GroupKind::Server, "VIP", Some(1))
            .await
            .expect_err("G5 create group unprefixed");
        assert_blocked(&e, "G5", "VIP");
        let gid = api
            .create_group(GroupKind::Server, "[mcp-test] VIP", Some(1))
            .await
            .expect("prefixed group");

        // set/remove permissions: el nombre ACTUAL del destino.
        let e = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid: 11 },
                &[entry("b_video_screen", PermValue::Bool(true))],
            )
            .await
            .expect_err("G5 perms on unprefixed group");
        assert_blocked(&e, "G5", "Guest");
        api.set_permissions(
            &PermTarget::ServerGroup { sgid: gid },
            &[entry("b_video_screen", PermValue::Bool(true))],
        )
        .await
        .expect("perms on prefixed group");
        api.remove_permissions(
            &PermTarget::ServerGroup { sgid: gid },
            &["b_video_screen".to_string()],
        )
        .await
        .expect("remove on prefixed group");
        // Destino de canal sin prefijo (Default Channel) también bloqueado.
        let e = api
            .set_permissions(
                &PermTarget::Channel { cid: 1 },
                &[entry("i_client_talk_power", PermValue::Int(10))],
            )
            .await
            .expect_err("G5 perms on unprefixed channel");
        assert_blocked(&e, "G5", "Default Channel");

        // rename: nombre ACTUAL y NUEVO.
        let e = api
            .rename_group(GroupKind::Server, 11, "[mcp-test] Guest2")
            .await
            .expect_err("G5 rename current unprefixed");
        assert_blocked(&e, "G5", "Guest");
        let e = api
            .rename_group(GroupKind::Server, gid, "plain")
            .await
            .expect_err("G5 rename new unprefixed");
        assert_blocked(&e, "G5", "plain");
        api.rename_group(GroupKind::Server, gid, "[mcp-test] VIP2")
            .await
            .expect("prefixed rename allowed");

        // copy_group: nombre NUEVO.
        let e = api
            .copy_group(GroupKind::Server, gid, "plain copy", None)
            .await
            .expect_err("G5 copy unprefixed");
        assert_blocked(&e, "G5", "plain copy");
        let copy = api
            .copy_group(GroupKind::Server, gid, "[mcp-test] copy", None)
            .await
            .expect("prefixed copy allowed");

        // delete_group también respeta el prefijo (plan §5 G5).
        let e = api
            .delete_group(GroupKind::Server, 11, true)
            .await
            .expect_err("G5 delete unprefixed group");
        assert_blocked(&e, "G5", "Guest");
        api.delete_group(GroupKind::Server, copy, true)
            .await
            .expect("delete prefixed");

        // miembros: grupo E cliente con prefijo.
        let e = api
            .set_server_group_member(gid, 2, true)
            .await
            .expect_err("G5 unprefixed client");
        assert_blocked(&e, "G5", "Bob");
        let e = api
            .set_server_group_member(10, 3, true)
            .await
            .expect_err("G5 unprefixed group");
        assert_blocked(&e, "G5", "Normal");
        api.set_server_group_member(gid, 3, true)
            .await
            .expect("both prefixed");

        // channel group de cliente: canal Y cliente, y TAMBIÉN el grupo de
        // canal (evaluación canal → cliente → grupo).
        let e = api
            .set_channel_group_of_client(12, 1, 2)
            .await
            .expect_err("G5 unprefixed channel+client");
        assert_blocked(&e, "G5", "Default Channel");
        // Con canal ya prefijado pero cliente sin él, la razón nombra al cliente.
        let room = api
            .create_channel("[mcp-test] room", None, &ChannelProps::default())
            .await
            .expect("channel");
        let e = api
            .set_channel_group_of_client(12, room, 2)
            .await
            .expect_err("G5 unprefixed client only");
        assert_blocked(&e, "G5", "Bob");
        // Con canal y cliente prefijados, el GRUPO de canal sin prefijo
        // ("Channel Admin", cgid 12 del fixture) PERMITE la asignación: los
        // grupos de canal son entidades compartidas (el creador de cualquier
        // canal recibe "Channel Admin"); G5 acota la asignación a canal +
        // cliente, no al grupo como valor.
        api.set_channel_group_of_client(12, room, 3)
            .await
            .expect("unprefixed channel group as value is allowed");
        // Y con grupo de canal prefijado: permitido.
        let cgid = api
            .create_group(GroupKind::Channel, "[mcp-test] host", None)
            .await
            .expect("prefixed channel group");
        api.set_channel_group_of_client(cgid, room, 3)
            .await
            .expect("channel, client and group all prefixed");
    }

    /// G5 (hallazgo e2e real): el EDITOR es el ACTOR del sistema, no una
    /// entidad de test — los restores reasignan "Channel Admin" al creador
    /// del canal (el editor) sobre canales de test y el nickname de
    /// producción no lleva prefijo. La exención es SOLO para el cldbid del
    /// editor: cualquier OTRO cliente sin prefijo sigue bloqueado, y el
    /// editor sigue protegido por G3 (client_db_delete) y G3(a) (permisos
    /// de cliente).
    #[tokio::test]
    async fn g5_editor_como_cliente_tocado_queda_exento() {
        let s = FakeServer::new();
        s.add_client(client(1, "Bot Edicion (EDITOR)"));
        s.add_client(client(2, "Bob"));
        let api = ga(&s, test_cfg());

        let room = api
            .create_channel("[mcp-test] room", None, &ChannelProps::default())
            .await
            .expect("channel");

        // Asignar un grupo de canal al EDITOR sobre un canal de test:
        // permitido (canal prefijado, editor exento como valor/objetivo).
        api.set_channel_group_of_client(12, room, 1)
            .await
            .expect("editor as target is exempt");
        // Otro cliente sin prefijo: sigue bloqueado por G5.
        let e = api
            .set_channel_group_of_client(12, room, 2)
            .await
            .expect_err("non-editor client still needs prefix");
        assert_blocked(&e, "G5", "Bob");

        // Miembro de grupo de servidor prefijado con el EDITOR: permitido.
        let gid = api
            .create_group(GroupKind::Server, "[mcp-test] VIP", Some(1))
            .await
            .expect("prefixed group");
        api.set_server_group_member(gid, 1, true)
            .await
            .expect("editor membership add exempt");
        // Y con Bob: bloqueado (cliente sin prefijo).
        let e = api
            .set_server_group_member(gid, 2, true)
            .await
            .expect_err("non-editor client blocked");
        assert_blocked(&e, "G5", "Bob");

        // La exención NO abre camino a tocar al editor: borrar su entrada
        // DB sigue bloqueado (G3), y sus permisos de cliente también (G3a).
        let e = api
            .client_db_delete(1)
            .await
            .expect_err("G3 protects the editor regardless of G5");
        assert_blocked(&e, "G3", "editor");
        let e = api
            .set_permissions(
                &PermTarget::Client { cldbid: 1 },
                &[entry("b_video_screen", PermValue::Bool(true))],
            )
            .await
            .expect_err("G3a protects editor client perms regardless of G5");
        assert_blocked(&e, "G3", "editor");
    }

    #[tokio::test]
    async fn g5_tokens_clients_and_server_edit() {
        let s = FakeServer::new();
        s.add_client(client(2, "Bob"));
        s.add_client(client(3, "[mcp-test] probe"));
        // Tokens sembrados: hacia el grupo Normal (sin prefijo) y hacia uno
        // con prefijo.
        s.add_token(TokenEntry {
            token: "tok-normal".into(),
            kind: GroupKind::Server,
            group_id: 10,
            channel_id: None,
            description: "[mcp-test] normal key".into(),
            created: None,
        });
        let gid = s
            .create_group(GroupKind::Server, "[mcp-test] VIP", Some(1))
            .await
            .expect("group");
        s.add_token(TokenEntry {
            token: "tok-prefixed".into(),
            kind: GroupKind::Server,
            group_id: gid,
            channel_id: None,
            description: "[mcp-test] vip key".into(),
            created: None,
        });
        let api = ga(&s, test_cfg());

        // token_create: descripción Y grupo destino con prefijo.
        let e = api
            .token_create(GroupKind::Server, gid, "plain desc")
            .await
            .expect_err("G5 unprefixed description");
        assert_blocked(&e, "G5", "plain desc");
        let e = api
            .token_create(GroupKind::Server, 10, "[mcp-test] desc")
            .await
            .expect_err("G5 unprefixed target group");
        assert_blocked(&e, "G5", "Normal");
        let tok = api
            .token_create(GroupKind::Server, gid, "[mcp-test] desc")
            .await
            .expect("prefixed token allowed");

        // token_delete: el GRUPO de la key manda (lookup en tokens()).
        let e = api
            .token_delete("tok-normal")
            .await
            .expect_err("G5 token of unprefixed group");
        assert_blocked(&e, "G5", "Normal");
        api.token_delete("tok-prefixed")
            .await
            .expect("delete token of prefixed group");
        api.token_delete(&tok).await.expect("delete created token");

        // client_db_delete: nickname con prefijo.
        let e = api
            .client_db_delete(2)
            .await
            .expect_err("G5 unprefixed nickname");
        assert_blocked(&e, "G5", "Bob");
        api.client_db_delete(3)
            .await
            .expect("prefixed nickname deletable");

        // server_edit: TODO bloqueado en modo test, incluso cambiar el nombre.
        let mut props = BTreeMap::new();
        props.insert("virtualserver_name".to_owned(), "New Name".to_owned());
        let e = api.server_edit(&props).await.expect_err("G5 server_edit");
        let reason = assert_blocked(&e, "G5", "server_edit");
        assert!(
            reason.contains("test mode"),
            "reason explains the rule: {reason}"
        );
        assert_eq!(
            s.server_info().await.expect("info").name,
            "TeaSpeak Test Server",
            "nothing reached the server"
        );
    }

    #[tokio::test]
    async fn g5_missing_target_delegates_to_server_error() {
        let s = FakeServer::new();
        let api = ga(&s, test_cfg());
        // El destino no existe: no hay nombre ACTUAL que comprobar → delega
        // y el servidor responde su 4864 real (Invalid group id) — aligned
        // with live behavior (2.2 t11; era 2560 en el fake pre-alineación).
        let e = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid: 4242 },
                &[entry("b_video_screen", PermValue::Bool(true))],
            )
            .await
            .expect_err("server rejects unknown group");
        assert_not_blocked(&e);
        assert!(matches!(
            e,
            ApiError::Server(TsError::Command { id: 4864, .. })
        ));
    }

    // ---- Forma del error Blocked ----

    #[tokio::test]
    async fn blocked_error_shape_carries_rule_and_entity() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        let e = api
            .delete_group(GroupKind::Server, 9, true)
            .await
            .expect_err("G2");
        match &e {
            ApiError::Server(TsError::Blocked { rule, reason }) => {
                assert_eq!(rule, "G2");
                assert!(reason.contains("9"), "reason names the entity: {reason}");
                assert!(
                    reason.contains("Server Admin"),
                    "reason explains the rule: {reason}"
                );
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
        // Display legible para el operador (D10).
        assert!(e.to_string().contains("G2"), "display: {e}");
    }

    // ---- Lecturas: delegan sin filtrar ----

    #[tokio::test]
    async fn reads_delegate_directly() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        assert_eq!(api.channels().await.expect("channels").len(), 1);
        assert_eq!(api.server_groups().await.expect("groups").len(), 8);
        assert!(api.client_db_info(1).await.expect("info").is_some());
        // tokens() sin tokens → el mismo error real del servidor (1281).
        assert!(matches!(
            api.tokens().await,
            Err(ApiError::Server(TsError::Empty { .. }))
        ));
    }

    // ---- Arquitectura: GuardedApi por tipos, decorador puro ----
    //
    // "Todos los caminos reciben GuardedApi por tipos" (plan 2.6): Fase 3
    // (planner/executor), Fase 4 (probe actions) y Fase 5 (tools) toman
    // `GuardedApi<T: ServerApi>` — NUNCA `T` desnudo. Compilación: GuardedApi
    // ES ServerApi y se puede envolver OTRA vez (decorador puro).

    #[test]
    fn guarded_api_is_server_api_and_double_wraps() {
        fn assert_api<T: ServerApi>() {}
        assert_api::<GuardedApi<FakeServer>>();
        assert_api::<GuardedApi<GuardedApi<FakeServer>>>();
        // Send + Sync para el actor de conexión (2.2).
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<GuardedApi<FakeServer>>();
    }

    #[tokio::test]
    async fn double_wrapped_guard_still_blocks() {
        let s = FakeServer::new();
        // El guard EXTERNO no protege nada (ni protegidos NI grupos del
        // editor: el G3 de borrar grupo del editor vive en cada capa); el
        // INTERNO sí ([9]). El bloqueo sobrevive al encadenado de
        // decoradores.
        let outer_cfg = GuardConfig {
            protected_server_groups: Vec::new(),
            editor_groups: Vec::new(),
            ..base_cfg()
        };
        let api = GuardedApi::new(GuardedApi::new(s.clone(), base_cfg()), outer_cfg);
        let e = api
            .delete_group(GroupKind::Server, 9, true)
            .await
            .expect_err("inner G2 survives the wrap");
        assert_blocked(&e, "G2", "9");
        // Las lecturas atraviesan las dos capas.
        assert!(
            api.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.id == 9)
        );
    }

    #[tokio::test]
    async fn accessors_and_into_inner_roundtrip() {
        let s = FakeServer::new();
        let api = ga(&s, base_cfg());
        assert_eq!(api.config().protected_server_groups, vec![9]);
        let inner = api.into_inner();
        // into_inner devuelve el MISMO servidor (estado compartido por Arc).
        inner
            .create_group(GroupKind::Server, "[mcp-test] x", Some(1))
            .await
            .expect("create through unwrapped api");
        assert!(
            s.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.name == "[mcp-test] x")
        );
    }

    // ---- CriticalPerms y GuardConfig ----

    #[test]
    fn critical_perms_matching_semantics() {
        let cp = CriticalPerms::embedded();
        // Exactos.
        assert!(cp.matches("i_group_modify_power"));
        assert!(cp.matches("b_client_ignore_antiflood"));
        // Comodín sólo al final: los b_virtualserver_modify_* sí, el resto no.
        assert!(cp.matches("b_virtualserver_modify_name"));
        assert!(cp.matches("b_virtualserver_modify_welcomemessage"));
        assert!(!cp.matches("b_virtualserver_xxx_modify_name"));
        assert!(!cp.matches("b_virtualserver_modify"));
        // No críticos.
        assert!(!cp.matches("i_client_talk_power"));
        assert!(!cp.matches("b_channel_create_temporary"));
        // Normalización D6 (grafía ts3 con U+0332).
        assert!(cp.matches("b_virtualserver\u{332}_modify_name"));
        assert!(cp.matches("i_group_modify\u{332}_power"));
        // La lista embebida trae el mínimo del plan §5.
        for required in [
            "i_group_modify_power",
            "i_group_member_add_power",
            "i_group_member_remove_power",
            "i_permission_modify_power",
            "b_permission_modify_power_ignore",
            "i_client_permission_modify_power",
            "i_channel_modify_power",
            "b_client_ignore_antiflood",
        ] {
            assert!(cp.matches(required), "{required} must be critical");
        }
        assert!(cp.perms().iter().any(|p| p == "b_virtualserver_modify_*"));
    }

    #[test]
    fn guard_config_serde_defaults_and_roundtrip() {
        // JSON parcial: lo que falta toma el Default (test_mode=false,
        // prefijo "[mcp-test]").
        let cfg: GuardConfig =
            serde_json::from_str(r#"{"protected_server_groups":[9],"editor_cldbid":1}"#)
                .expect("partial json");
        assert_eq!(cfg.protected_server_groups, vec![9]);
        assert!(!cfg.test_mode);
        assert_eq!(cfg.test_prefix, "[mcp-test]");
        assert_eq!(cfg.identity_security_level, 0);

        let full = base_cfg();
        let v = serde_json::to_value(&full).expect("serialize");
        assert_eq!(v["test_prefix"], "[mcp-test]");
        assert_eq!(v["test_mode"], false);
        let back: GuardConfig = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, full);
    }

    #[test]
    fn protects_group_is_the_g4_hook() {
        let cfg = base_cfg();
        assert!(cfg.protects_group(9));
        assert!(!cfg.protects_group(10));
        assert!(!GuardConfig::default().protects_group(9));
    }
}
