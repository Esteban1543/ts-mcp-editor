//! Plantillas declarativas del servidor (tarea 3.7 del plan): un TOML describe
//! la estructura deseada (canales, grupos, permisos, miembros y asignaciones)
//! y [`Template`] la convierte en estado deseado ([`Snapshot`]) y en un
//! [`ChangePlan`] con el MISMO motor que restore/cambios masivos (decisión
//! D21): [`crate::diff::diff`] entre el estado actual y el deseado, y
//! [`crate::planner::plan_from_diff`] sobre ese delta. Los guards estáticos
//! (G1–G5) corren en la construcción del plan y, al APLICARLO, el executor
//! (3.4) re-chequea cada op a través de [`crate::guards::GuardedApi`]: el plan
//! es el rechazo temprano, nunca la enforcement final.
//!
//! # Formato (TOML)
//!
//! Desviación aprobada por el orquestador: el plan decía YAML, pero
//! `serde_yaml` está sin mantenimiento (RUSTSEC-2024-0320) y habría hecho
//! fallar `cargo deny check advisories`; `toml` ya estaba en las deps de
//! bed-core. Esquema completo (esto es la documentación que expone la Fase 5):
//!
//! ```toml
//! [template]
//! name = "Comunidad gamer"   # obligatorio, no vacío
//! description_en = "..."     # obligatorias ambas descripciones (D10: bilingüe)
//! description_es = "..."
//!
//! [server]                   # sección opcional; única clave admitida:
//! virtualserver_name = "Mi servidor"
//!
//! [[server_group]]           # grupos de servidor (nivel 1)
//! name = "VIP"               # obligatorio, no vacío, sin duplicados
//! type_ = 1                  # 0 plantilla · 1 normal · 2 query; por defecto 1
//! perms = { b_channel_create_temporary = 1, i_channel_max_depth = 2 }
//!
//! [[channel_group]]          # grupos de canal (nivel 4); sin miembros (van
//! name = "Organizador"       # por [[assignment]])
//! perms = { i_client_talk_power = 20 }
//!
//! [[channel]]                # canales; el padre queda implícito en la ruta
//! path = "Juegos/CS2/Sala 1" # 'Padre/Hijo/Nombre' — sin '/' inicial/final ni
//!                            # segmentos vacíos; un segmento sin canal propio
//!                            # se crea como raíz permanente implícita
//! topic = "..."              # opcionales:
//! description = "..."
//! permanent = true           # por defecto true; false ⇒ semipermanente
//! max_clients = 8
//! max_family_clients = -1
//! codec = "OpusVoice"        # SpeexNarrowband|SpeexWideband|SpeexUltraWideband
//!                            # |CELTMono|OpusVoice|OpusMusic
//! codec_quality = 8          # 0..=10
//! needed_talk_power = 10
//! password = "cambia-esto"   # SOLO escritura: nunca vuelve a leerse del
//!                            # servidor (regla del snapshot 3.1)
//! perms = { i_channel_needed_join_power = 10 }
//!
//! [[member]]                 # intención de membresía (grupo de servidor):
//! group = "VIP"              # el cldbid se RESUELVE al construir el deseado
//! nickname = "Alicia"
//! uid = "..."                # opcional; si viene, manda sobre el nickname
//!
//! [[assignment]]             # asignación de grupo de canal:
//! channel = "Juegos/CS2/Sala 1"
//! group = "Organizador"
//! nickname = "Alicia"
//! ```
//!
//! Valores de permisos: `name = valor` plano (sin `negated`/`skip`: para uso
//! avanzado están las herramientas de permisos 5.3). Un permiso `b_*` admite
//! `0`/`1` (o `true`/`false`); uno `i_*` exige entero en rango i32. El nombre
//! se valida contra [`Catalog::embedded`] (normalizado con
//! [`Catalog::normalize`], D6) y el desconocido falla con sugerencia
//! `did you mean` (tarea 2.5 aplicada a plantillas).
//!
//! # Validación en [`Template::load`] / [`Template::from_str`]
//!
//! * sintaxis TOML con línea del error (`Parse { line }` a partir del `span`),
//! * claves desconocidas RECHAZADAS en todas las secciones (un typo como
//!   `max_clients` no se ignora: el servidor ignora lo desconocido y aquí
//!   eso sería un canal «casi correcto» silencioso),
//! * nombres de grupo no vacíos y sin duplicados (por sección),
//! * rutas bien formadas (sin vacíos, sin '/' inicial/final) y sin duplicados,
//! * nombres de permiso existentes en el catálogo embebido y valores válidos
//!   para su tipo,
//! * `codec` ∈ [`CHANNEL_CODECS`] y `codec_quality` 0..=10 (mismas reglas que
//!   la tarea 2.5; el servidor ignora valores desconocidos y crearía el canal
//!   con otro códec en silencio).
//!
//! # Modos ([`TemplateMode`])
//!
//! * [`TemplateMode::Merge`] NO BORRA NADA: las entidades actuales que la
//!   plantilla no menciona quedan intactas; las que coinciden (canales por
//!   RUTA, grupos por NOMBRE —mismo emparejamiento que 3.2—) reciben los
//!   campos/permisos de la plantilla SIN perder lo que ella no fija (los
//!   permisos actuales que la plantilla no trae se conservan); miembros y
//!   asignaciones de la plantilla se AÑADEN. Si el delta aún contuviera
//!   altas-bajas, [`Template::plan`] devuelve [`TemplateError::Conflict`]:
//!   una plantilla merge jamás produce borrados (defensa contra estados
//!   actuales con rutas/nombres duplicados).
//! * [`TemplateMode::Exact`] deja el servidor IGUAL a la plantilla: lo que no
//!   está en ella se borra (los borrados del plan son el punto del modo). La
//!   EXCEPCIÓN segura (G1) es el canal por defecto: se conserva TAL CUAL, con
//!   sus ancestros (si la plantilla no los cubre) y sus descendientes no
//!   cubiertos; una entrada de plantilla sobre la RUTA del canal por defecto
//!   se ignora (editarlo sí lo permitiría G1, pero una plantilla no debería
//!   poder cambiar el canal de entrada de nadie). Nótese que en un servidor
//!   real Exact intentará borrar los grupos protegidos (Server Admin) y el
//!   guard G2 lo rechazará al construir el plan
//!   ([`TemplateError::Plan`]): G2 no tiene excepciones.
//!
//! # Resolución de miembros y asignaciones
//!
//! `[[member]]`/`[[assignment]]` guardan INTENCIÓN (nickname/uid en texto);
//! los ids (`cldbid`/`cid`/`cgid`) se resuelven contra el snapshot ACTUAL en
//! [`Template::desired_snapshot`]: clientes conocidos = miembros de grupos +
//! permisos directos (uid exacto gana sobre nickname; empate → menor
//! cldbid). Lo que no se resuelve (cliente o grupo/canal inexistentes) se
//! SALTA con `tracing::warn!`: el plan resultante es la verdad visible en el
//! dry-run y las tools (5.5) lo muestran antes de aplicar.
//!
//! # Alcance
//!
//! Las plantillas gestionan estructura (niveles 1, 3 y 4 + pertenencias);
//! NUNCA tocan permisos de cliente (nivel 2) ni cliente-en-canal (nivel 5):
//! esos sobreviven intactos en el deseado en ambos modos. Los ids que fija el
//! deseado para entidades nuevas (`cid`/`sgid`/`cgid`) son PLACEHOLDERS: el
//! diff empareja por ruta/nombre y el executor (3.4) traduce nombre → id real
//! de cada `create`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use thiserror::Error;

use crate::catalog::{Catalog, PermKind};
use crate::diff::{EntityDiff, SnapshotDiff, channel_path};
use crate::guards::GuardConfig;
use crate::model::{ChannelProps, PermEntry, PermValue};
use crate::planner::{ChangePlan, PlanError, plan_from_diff_at};
use crate::snapshot::{
    ChannelGroupAssignment, ChannelSnapshot, GroupSnapshot, MemberEntry, Snapshot,
};
use crate::validate::CHANNEL_CODECS;

/// Rango del protocolo para valores `i_*` (viajan como i32); mismas reglas
/// que `validate.rs` (tarea 2.5), cuyas consts son privadas.
const PERM_INT_MIN: i64 = i32::MIN as i64;
const PERM_INT_MAX: i64 = i32::MAX as i64;

/// Distancia de edición máxima para sugerir un nombre de permiso parecido.
const MAX_SUGGEST_DISTANCE: usize = 3;

// ---------------------------------------------------------------- tipos ----

/// Modo de aplicación (plan 3.7). `merge` NO borra nada; `exact` deja el
/// servidor igual a la plantilla (salvo el canal por defecto y su subtree,
/// siempre preservados —G1—; ver el doc del módulo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TemplateMode {
    /// Conserva lo actual y añade/sobrescribe lo que fija la plantilla.
    Merge,
    /// Elimina lo que la plantilla no define (el canal por defecto y su
    /// subtree no cubierto sobreviven: G1).
    Exact,
}

/// Error de carga/validación/planificación de una plantilla.
#[derive(Debug, Error)]
pub enum TemplateError {
    /// El fichero no se pudo leer ([`Template::load`]).
    Io(#[source] std::io::Error),
    /// TOML inválido. `line` sale del `span` del parser (1-based); `None`
    /// cuando el error es estructural sin posición (p. ej. nombre vacío).
    Parse {
        line: Option<usize>,
        message: String,
    },
    /// Permiso inexistente en el catálogo embebido (nombre ya normalizado).
    InvalidPerm {
        name: String,
        /// Nombre más cercano por distancia de edición, si hay alguno ≤ 3.
        suggestion: Option<String>,
    },
    /// Valor inválido para el tipo del permiso (o para `codec`/`codec_quality`).
    InvalidValue {
        name: String,
        value: String,
        reason: String,
    },
    /// Ruta de canal mal formada (segmento vacío, '/' inicial o final).
    BadPath(String),
    /// Colisión semántica: nombre/ruta duplicados en la plantilla, o delta
    /// merge que contendría borrados (una plantilla merge jamás borra).
    Conflict(String),
    /// El planner (o un guard estático G1–G5) rechazó el plan
    /// ([`PlanError::Blocked`]: p. ej. exact contra un grupo protegido).
    Plan(#[source] PlanError),
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "cannot read template file: {e}"),
            Self::Parse {
                line: Some(line),
                message,
            } => write!(f, "invalid template syntax at line {line}: {message}"),
            Self::Parse {
                line: None,
                message,
            } => write!(f, "invalid template: {message}"),
            Self::InvalidPerm {
                name,
                suggestion: Some(s),
            } => write!(f, "unknown permission '{name}' (did you mean '{s}'?)"),
            Self::InvalidPerm {
                name,
                suggestion: None,
            } => {
                write!(f, "unknown permission '{name}'")
            }
            Self::InvalidValue {
                name,
                value,
                reason,
            } => {
                write!(f, "invalid value for '{name}': {value} ({reason})")
            }
            Self::BadPath(path) => write!(
                f,
                "invalid channel path '{path}' (use 'Parent/Child/Name' with no empty \
                 segments and no leading or trailing '/')"
            ),
            Self::Conflict(msg) => write!(f, "template conflict: {msg}"),
            Self::Plan(e) => write!(f, "plan rejected: {e}"),
        }
    }
}

/// Un grupo de la plantilla (servidor o canal) ya validado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateGroup {
    pub name: String,
    /// 0 plantilla · 1 normal · 2 query (por defecto 1).
    pub type_: u32,
    /// Entradas normalizadas y tipadas (`negated`/`skip` siempre `false`).
    pub perms: Vec<PermEntry>,
}

/// Un canal de la plantilla ya validado: ruta completa + props + permisos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateChannel {
    /// Ruta completa `Padre/Hijo/Nombre` (raíz = solo el nombre).
    pub path: String,
    /// Props construidas del TOML. `password` viaja aquí (solo escritura);
    /// el «hay contraseña» se deriva de `password.is_some()`.
    pub props: ChannelProps,
    /// Entradas normalizadas y tipadas.
    pub perms: Vec<PermEntry>,
}

/// Intención de membresía de grupo de servidor (se resuelve al planificar).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateMember {
    /// Nombre del grupo de servidor (de la plantilla o ya existente).
    pub group: String,
    pub nickname: String,
    /// Si viene, manda sobre `nickname` para localizar al cliente.
    pub uid: Option<String>,
}

/// Intención de asignación de grupo de canal (se resuelve al planificar).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateAssignment {
    /// Ruta del canal (de la plantilla o ya existente).
    pub channel: String,
    /// Nombre del grupo de canal (de la plantilla o ya existente).
    pub group: String,
    pub nickname: String,
}

/// Plantilla declarativa validada. Constrúyela con [`Template::load`] o
/// [`Template::from_str`];úsela con [`Template::desired_snapshot`] o
/// [`Template::plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub name: String,
    pub description_en: String,
    pub description_es: String,
    /// `virtualserver_name` de `[server]`, si vino.
    pub server_name: Option<String>,
    pub server_groups: Vec<TemplateGroup>,
    pub channel_groups: Vec<TemplateGroup>,
    pub channels: Vec<TemplateChannel>,
    pub members: Vec<TemplateMember>,
    pub assignments: Vec<TemplateAssignment>,
}

// ------------------------------------------------------------ TOML crudo ----

/// Valor crudo de un permiso en el TOML: entero (0/1 incluidos) o booleano
/// (aceptado sólo para permisos `b_*`, igual que [`PermValue`] del modelo).
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum PermValueSpec {
    Int(i64),
    Bool(bool),
}

type PermTable = BTreeMap<String, PermValueSpec>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateFile {
    template: TemplateMeta,
    #[serde(default)]
    server: Option<ServerSection>,
    #[serde(default)]
    server_group: Vec<GroupSpec>,
    #[serde(default)]
    channel_group: Vec<GroupSpec>,
    #[serde(default)]
    channel: Vec<ChannelSpec>,
    #[serde(default)]
    member: Vec<MemberSpec>,
    #[serde(default)]
    assignment: Vec<AssignmentSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateMeta {
    name: String,
    description_en: String,
    description_es: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerSection {
    #[serde(default)]
    virtualserver_name: Option<String>,
}

/// Sección común de `[[server_group]]` y `[[channel_group]]` (el `type_`
/// aceptado en ambas es una liberalización documentada: por defecto 1).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSpec {
    name: String,
    #[serde(default = "default_group_type")]
    type_: u32,
    #[serde(default)]
    perms: PermTable,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelSpec {
    path: String,
    #[serde(default)]
    topic: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default = "default_true")]
    permanent: bool,
    #[serde(default)]
    max_clients: Option<i64>,
    #[serde(default)]
    max_family_clients: Option<i64>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    codec_quality: Option<i64>,
    #[serde(default)]
    needed_talk_power: Option<i64>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    perms: PermTable,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberSpec {
    group: String,
    nickname: String,
    #[serde(default)]
    uid: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignmentSpec {
    channel: String,
    group: String,
    nickname: String,
}

fn default_true() -> bool {
    true
}

fn default_group_type() -> u32 {
    1
}

// --------------------------------------------------------------- carga ----

impl Template {
    /// Lee y VALIDA un fichero de plantilla. Ver las reglas en el doc del
    /// módulo y [`Self::from_str`] para el texto en memoria.
    pub fn load(path: &Path) -> Result<Template, TemplateError> {
        let src = std::fs::read_to_string(path).map_err(TemplateError::Io)?;
        Self::from_str(&src)
    }

    /// Valida el texto TOML de una plantilla (las tres incluidas en
    /// `data/templates/` pasan esta validación; es la misma que la tarea 2.5
    /// aplica a permisos, ahora con el catálogo embebido como fuente).
    // Método INHERENTE por contrato de la tarea (la firma del brief); el lint
    // sugiere el trait `FromStr`, que exigiría importarlo en cada caller.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(src: &str) -> Result<Template, TemplateError> {
        let file: TemplateFile = toml::from_str(src).map_err(|e| parse_error(src, &e))?;
        build(file)
    }

    /// Estado deseado derivado de `current` + las entidades de la plantilla
    /// (infalible: lo que no se resuelve se salta con warn; ver el doc del
    /// módulo). `current` no se muta.
    pub fn desired_snapshot(&self, current: &Snapshot, mode: TemplateMode) -> Snapshot {
        let mut desired = current.clone();
        if let Some(name) = &self.server_name {
            desired.server.name = name.clone();
        }

        let rows = self.desired_channel_rows(current, mode);
        let (server_groups, channel_groups) = self.desired_groups(current, mode);

        // Asignaciones: cid/cgid de los mapas del DESEADO, cldbid del actual.
        let assignments = {
            let cid_by_path: BTreeMap<&str, u32> = rows
                .iter()
                .map(|(path, ch)| (path.as_str(), ch.cid))
                .collect();
            let cgid_by_name: BTreeMap<&str, u32> = channel_groups
                .iter()
                .map(|g| (g.name.as_str(), g.id))
                .collect();
            let clients = ClientIndex::of(current);
            let mut assignments = match mode {
                TemplateMode::Merge => current.assignments.clone(),
                TemplateMode::Exact => Vec::new(),
            };
            for a in &self.assignments {
                let Some(&cid) = cid_by_path.get(a.channel.as_str()) else {
                    tracing::warn!(
                        assignment_channel = %a.channel,
                        "template assignment skipped: channel not in the desired state"
                    );
                    continue;
                };
                let Some(&cgid) = cgid_by_name.get(a.group.as_str()) else {
                    tracing::warn!(
                        assignment_group = %a.group,
                        "template assignment skipped: channel group not in the desired state"
                    );
                    continue;
                };
                let Some((cldbid, ..)) = clients.resolve(&a.nickname, None) else {
                    tracing::warn!(
                        assignment_nickname = %a.nickname,
                        "template assignment skipped: client not found in the current server"
                    );
                    continue;
                };
                let entry = ChannelGroupAssignment { cid, cgid, cldbid };
                if !assignments.contains(&entry) {
                    assignments.push(entry);
                }
            }
            assignments.sort_by_key(|a| (a.cid, a.cgid, a.cldbid));
            assignments
        };

        desired.channels = rows.into_iter().map(|(_, ch)| ch).collect();
        desired.server_groups = server_groups;
        desired.channel_groups = channel_groups;
        desired.assignments = assignments;
        desired
    }

    /// El plan (D21): `diff(current, deseado)` → `plan_from_diff` con los
    /// guards estáticos de la tarea 3.3. En Merge el delta NO puede contener
    /// bajas: si las contiene (colisión con rutas/nombres duplicados del
    /// servidor actual) devuelve [`TemplateError::Conflict`]; en Exact las
    /// bajas SON el modo. Aplicar el plan sigue pasando por
    /// [`crate::guards::GuardedApi`], que re-chequea G1–G5 en vivo.
    pub fn plan(
        &self,
        current: &Snapshot,
        guard: &GuardConfig,
        mode: TemplateMode,
        created_at: u64,
    ) -> Result<ChangePlan, TemplateError> {
        let desired = self.desired_snapshot(current, mode);
        let delta = crate::diff::diff(current, &desired);
        if mode == TemplateMode::Merge {
            let removals = removals_of(&delta);
            if !removals.is_empty() {
                return Err(TemplateError::Conflict(format!(
                    "merge mode never removes entities, but this template would delete: {}. \
                     That means the template collides with duplicate paths or names in the \
                     current server.",
                    removals.join(", ")
                )));
            }
        }
        plan_from_diff_at(&delta, current, guard, created_at).map_err(TemplateError::Plan)
    }

    // ---- construcción del deseado ----

    /// Mapa ruta → canal de plantilla, con los ANCESTROS implícitos de cada
    /// ruta (`A/B/C` implica `A` y `A/B` si nadie los define: raíces
    /// permanentes sin props ni permisos).
    fn template_channel_map(&self) -> BTreeMap<String, TemplateChannel> {
        let mut map = BTreeMap::new();
        for ch in &self.channels {
            let segments: Vec<&str> = ch.path.split('/').collect();
            for depth in 1..segments.len() {
                let prefix = segments[..depth].join("/");
                if !map.contains_key(&prefix) {
                    map.insert(
                        prefix.clone(),
                        TemplateChannel {
                            path: prefix,
                            props: ChannelProps {
                                flag_permanent: Some(true),
                                flag_semi_permanent: Some(false),
                                ..ChannelProps::default()
                            },
                            perms: Vec::new(),
                        },
                    );
                }
            }
            map.insert(ch.path.clone(), ch.clone());
        }
        map
    }

    /// Filas `(ruta, canal)` del deseado, con cids de árbol ya consistentes.
    fn desired_channel_rows(
        &self,
        current: &Snapshot,
        mode: TemplateMode,
    ) -> Vec<(String, ChannelSnapshot)> {
        let tpl = self.template_channel_map();

        // Estado actual como filas por ruta (dedupe: primera por cid gana).
        let mut current_rows: Vec<(String, &ChannelSnapshot)> = current
            .channels
            .iter()
            .filter_map(|ch| channel_path(current, ch.cid).map(|p| (p, ch)))
            .collect();
        current_rows.sort_by_key(|a| a.1.cid);
        let mut seen = BTreeSet::new();
        current_rows.retain(|(path, _)| seen.insert(path.clone()));

        let default_path: Option<String> = current
            .channels
            .iter()
            .find(|ch| ch.props.flag_default == Some(true))
            .and_then(|ch| channel_path(current, ch.cid));

        let mut rows: Vec<(String, ChannelSnapshot)> = match mode {
            TemplateMode::Merge => {
                let mut rows: Vec<(String, ChannelSnapshot)> = current_rows
                    .into_iter()
                    .map(|(path, ch)| (path, ch.clone()))
                    .collect();
                let mut next_cid = fresh_cid(current);
                for (path, tch) in &tpl {
                    match rows.iter_mut().find(|(p, _)| p == path) {
                        // Colisión: la plantilla GANA (overlay sin limpiar).
                        Some(row) => {
                            overlay_props(&mut row.1.props, &tch.props);
                            row.1.perms = merge_perms(&row.1.perms, &tch.perms);
                        }
                        None => {
                            rows.push((path.clone(), new_channel(tch, next_cid)));
                            next_cid += 1;
                        }
                    }
                }
                rows
            }
            TemplateMode::Exact => {
                // Conservado (G1): el canal por defecto TAL CUAL, sus
                // ancestros no cubiertos y sus descendientes no cubiertos.
                // (Los ancestros/descendientes cubiertos los gana la
                // plantilla; la única ruta que puede estar a la vez en el
                // conservado y en el mapa de plantilla es la del propio
                // default, y ese caso se salta abajo.)
                let keep = |path: &str| -> bool {
                    let Some(default) = default_path.as_deref() else {
                        return false;
                    };
                    if path == default {
                        return true;
                    }
                    if is_ancestor_path(path, default) || is_ancestor_path(default, path) {
                        return !tpl.contains_key(path);
                    }
                    false
                };
                let mut rows: Vec<(String, ChannelSnapshot)> = current_rows
                    .into_iter()
                    .filter(|(path, _)| keep(path))
                    .map(|(path, ch)| (path, ch.clone()))
                    .collect();
                let mut next_cid = fresh_cid(current);
                for (path, tch) in &tpl {
                    if Some(path.as_str()) == default_path.as_deref() {
                        tracing::warn!(
                            channel_path = %path,
                            "template channel ignored: the default channel is preserved \
                             as-is (G1)"
                        );
                        continue;
                    }
                    rows.push((path.clone(), new_channel(tch, next_cid)));
                    next_cid += 1;
                }
                rows
            }
        };

        // Los padres se re-resuelven SIEMPRE por ruta contra el mapa final:
        // repara hijos de canales sustituidos por la plantilla (cid nuevo)
        // y enlaza el subtree preservado con los cids nuevos.
        let cid_by_path: BTreeMap<String, u32> = rows
            .iter()
            .map(|(path, ch)| (path.clone(), ch.cid))
            .collect();
        for (path, ch) in &mut rows {
            ch.parent = path
                .rsplit_once('/')
                .and_then(|(parent, _)| cid_by_path.get(parent).copied());
        }
        rows
    }

    /// Grupos del deseado (servidor y canal) con miembros resueltos.
    fn desired_groups(
        &self,
        current: &Snapshot,
        mode: TemplateMode,
    ) -> (Vec<GroupSnapshot>, Vec<GroupSnapshot>) {
        let mut next_sgid = current
            .server_groups
            .iter()
            .map(|g| g.id)
            .max()
            .unwrap_or(0)
            + 1;
        let mut next_cgid = current
            .channel_groups
            .iter()
            .map(|g| g.id)
            .max()
            .unwrap_or(0)
            + 1;

        let (mut server_groups, mut channel_groups) = match mode {
            TemplateMode::Merge => (
                current.server_groups.clone(),
                current.channel_groups.clone(),
            ),
            TemplateMode::Exact => (Vec::new(), Vec::new()),
        };

        for spec in &self.server_groups {
            upsert_group(&mut server_groups, spec, &mut next_sgid);
        }
        for spec in &self.channel_groups {
            upsert_group(&mut channel_groups, spec, &mut next_cgid);
        }

        // [[member]] → miembros del grupo de servidor del DESEADO.
        let clients = ClientIndex::of(current);
        for m in &self.members {
            let Some((cldbid, uid, nickname)) = clients.resolve(&m.nickname, m.uid.as_deref())
            else {
                tracing::warn!(
                    member_nickname = %m.nickname,
                    "template member skipped: client not found in the current server"
                );
                continue;
            };
            let Some(group) = server_groups.iter_mut().find(|g| g.name == m.group) else {
                tracing::warn!(
                    member_group = %m.group,
                    "template member skipped: server group not in the desired state"
                );
                continue;
            };
            if group.members.iter().all(|mem| mem.cldbid != cldbid) {
                group.members.push(MemberEntry {
                    cldbid,
                    uid,
                    nickname,
                });
            }
        }
        (server_groups, channel_groups)
    }
}

/// Construye y valida la plantilla desde el TOML ya parseado.
fn build(file: TemplateFile) -> Result<Template, TemplateError> {
    let server_groups = build_groups(&file.server_group, "server group")?;
    let channel_groups = build_groups(&file.channel_group, "channel group")?;

    let mut seen_paths = BTreeSet::new();
    let mut channels = Vec::with_capacity(file.channel.len());
    for ch in &file.channel {
        validate_path(&ch.path)?;
        if !seen_paths.insert(ch.path.clone()) {
            return Err(TemplateError::Conflict(format!(
                "duplicate channel path '{}' in template",
                ch.path
            )));
        }
        channels.push(build_channel(ch)?);
    }

    let mut members = Vec::with_capacity(file.member.len());
    for m in &file.member {
        require_non_empty(&m.group, "member group name")?;
        require_non_empty(&m.nickname, "member nickname")?;
        members.push(TemplateMember {
            group: m.group.clone(),
            nickname: m.nickname.clone(),
            uid: m.uid.clone(),
        });
    }

    let mut assignments = Vec::with_capacity(file.assignment.len());
    for a in &file.assignment {
        validate_path(&a.channel)?;
        require_non_empty(&a.group, "assignment group name")?;
        require_non_empty(&a.nickname, "assignment nickname")?;
        assignments.push(TemplateAssignment {
            channel: a.channel.clone(),
            group: a.group.clone(),
            nickname: a.nickname.clone(),
        });
    }

    Ok(Template {
        name: file.template.name,
        description_en: file.template.description_en,
        description_es: file.template.description_es,
        server_name: file.server.and_then(|s| s.virtualserver_name),
        server_groups,
        channel_groups,
        channels,
        members,
        assignments,
    })
}

fn require_non_empty(value: &str, what: &str) -> Result<(), TemplateError> {
    if value.trim().is_empty() {
        Err(TemplateError::Parse {
            line: None,
            message: format!("{what} must not be empty"),
        })
    } else {
        Ok(())
    }
}

fn build_groups(specs: &[GroupSpec], what: &str) -> Result<Vec<TemplateGroup>, TemplateError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        require_non_empty(&spec.name, &format!("{what} name"))?;
        if !seen.insert(spec.name.clone()) {
            return Err(TemplateError::Conflict(format!(
                "duplicate {what} name '{}' in template",
                spec.name
            )));
        }
        out.push(TemplateGroup {
            name: spec.name.clone(),
            type_: spec.type_,
            perms: validate_perms(&spec.perms)?,
        });
    }
    Ok(out)
}

fn build_channel(spec: &ChannelSpec) -> Result<TemplateChannel, TemplateError> {
    if let Some(codec) = &spec.codec
        && !CHANNEL_CODECS.contains(&codec.as_str())
    {
        return Err(TemplateError::InvalidValue {
            name: "codec".to_owned(),
            value: codec.clone(),
            reason: format!("must be one of: {}", CHANNEL_CODECS.join(", ")),
        });
    }
    if let Some(q) = spec.codec_quality
        && !(0..=10).contains(&q)
    {
        return Err(TemplateError::InvalidValue {
            name: "codec_quality".to_owned(),
            value: q.to_string(),
            reason: "must be within 0..=10".to_owned(),
        });
    }
    let props = ChannelProps {
        topic: spec.topic.clone(),
        description: spec.description.clone(),
        password: spec.password.clone(),
        codec: spec.codec.clone(),
        codec_quality: spec.codec_quality,
        max_clients: spec.max_clients,
        max_family_clients: spec.max_family_clients,
        flag_permanent: Some(spec.permanent),
        flag_semi_permanent: Some(!spec.permanent),
        needed_talk_power: spec.needed_talk_power,
        ..ChannelProps::default()
    };
    Ok(TemplateChannel {
        path: spec.path.clone(),
        props,
        perms: validate_perms(&spec.perms)?,
    })
}

/// Ruta bien formada: no vacía, sin '/' inicial/final y sin segmentos vacíos.
fn validate_path(path: &str) -> Result<(), TemplateError> {
    let bad = || TemplateError::BadPath(path.to_owned());
    if path.is_empty() || path.starts_with('/') || path.ends_with('/') {
        return Err(bad());
    }
    if path.split('/').any(str::is_empty) {
        return Err(bad());
    }
    Ok(())
}

/// Valida la tabla `perms` contra el catálogo embebido y la tipa
/// (`b_*` → 0/1/true/false; `i_*` → i32). La iteración de `BTreeMap` es
/// ordenada: los errores de validación salen siempre en el mismo orden.
fn validate_perms(table: &PermTable) -> Result<Vec<PermEntry>, TemplateError> {
    let mut out = Vec::with_capacity(table.len());
    for (raw_name, spec) in table {
        let name = Catalog::normalize(raw_name);
        let Some(perm) = Catalog::embedded().get(&name) else {
            return Err(TemplateError::InvalidPerm {
                suggestion: closest_perm_name(&name),
                name,
            });
        };
        let value = match (perm.kind, spec) {
            (PermKind::Bool, PermValueSpec::Bool(b)) => PermValue::Bool(*b),
            (PermKind::Bool, PermValueSpec::Int(0)) => PermValue::Bool(false),
            (PermKind::Bool, PermValueSpec::Int(1)) => PermValue::Bool(true),
            (PermKind::Bool, PermValueSpec::Int(n)) => {
                return Err(TemplateError::InvalidValue {
                    value: n.to_string(),
                    reason: "bool permission: value must be 0 or 1".to_owned(),
                    name: name.clone(),
                });
            }
            (PermKind::Int, PermValueSpec::Bool(_)) => {
                return Err(TemplateError::InvalidValue {
                    value: spec_value_text(spec),
                    reason: "integer permission: booleans are not accepted".to_owned(),
                    name: name.clone(),
                });
            }
            (PermKind::Int, PermValueSpec::Int(n)) if (PERM_INT_MIN..=PERM_INT_MAX).contains(n) => {
                PermValue::Int(*n)
            }
            (PermKind::Int, PermValueSpec::Int(n)) => {
                return Err(TemplateError::InvalidValue {
                    value: n.to_string(),
                    reason: format!(
                        "integer permission: value must fit i32 ({PERM_INT_MIN}..={PERM_INT_MAX})"
                    ),
                    name: name.clone(),
                });
            }
        };
        out.push(PermEntry {
            name,
            id: None,
            value,
            negated: false,
            skip: false,
        });
    }
    Ok(out)
}

fn spec_value_text(spec: &PermValueSpec) -> String {
    match spec {
        PermValueSpec::Int(n) => n.to_string(),
        PermValueSpec::Bool(b) => b.to_string(),
    }
}

/// TOML inválido → [`TemplateError::Parse`] con línea (1-based) derivada del
/// `span` del parser; sin span → `line = None`.
fn parse_error(src: &str, err: &toml::de::Error) -> TemplateError {
    let line = err.span().map(|span| {
        let end = span.start.min(src.len());
        src.as_bytes()[..end]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1
    });
    TemplateError::Parse {
        line,
        message: err.message().to_owned(),
    }
}

/// El nombre de catálogo más cercano a `want` (distancia ≤
/// [`MAX_SUGGEST_DISTANCE`]; ranking: prefijo común, distancia, nombre) para
/// el `did you mean` de [`TemplateError::InvalidPerm`].
fn closest_perm_name(want: &str) -> Option<String> {
    let want_chars: Vec<char> = want.to_lowercase().chars().collect();
    let mut best: Option<(usize, usize, &str)> = None;
    for perm in &Catalog::embedded().perms {
        let cand_chars: Vec<char> = perm.name.to_lowercase().chars().collect();
        let Some(dist) = bounded_edit_distance(&want_chars, &cand_chars, MAX_SUGGEST_DISTANCE)
        else {
            continue;
        };
        let score = (
            common_prefix_len(&want_chars, &cand_chars),
            MAX_SUGGEST_DISTANCE - dist,
            perm.name.as_str(),
        );
        if best.is_none_or(|b| (score.0, score.1, &score.2) > (b.0, b.1, &b.2)) {
            best = Some(score);
        }
    }
    best.map(|(_, _, name)| name.to_owned())
}

/// Levenshtein acotado: `None` si la distancia excede `max` (corte temprano
/// por fila, misma técnica que `validate.rs`).
fn bounded_edit_distance(a: &[char], b: &[char], max: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur: Vec<usize> = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        let mut row_min = cur[0];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
            row_min = row_min.min(cur[j + 1]);
        }
        if row_min > max {
            return None;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    (prev[b.len()] <= max).then_some(prev[b.len()])
}

fn common_prefix_len(a: &[char], b: &[char]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

// ------------------------------------------------- helpers del deseado ----

/// Primer cid libre sobre el máximo actual (los ids del deseado son
/// placeholders; el diff empareja por ruta).
fn fresh_cid(current: &Snapshot) -> u32 {
    current.channels.iter().map(|c| c.cid).max().unwrap_or(0) + 1
}

/// [`ChannelSnapshot`] nuevo desde una entrada de plantilla (props clonadas;
/// `password_set` refleja la intención de contraseña del TOML).
fn new_channel(tch: &TemplateChannel, cid: u32) -> ChannelSnapshot {
    let mut props = tch.props.clone();
    if props.password.is_some() {
        props.password_set = Some(true);
    }
    ChannelSnapshot {
        cid,
        parent: None, // lo fija el pase final por ruta
        order: None,
        name: tch.path.rsplit('/').next().unwrap_or(&tch.path).to_owned(),
        props,
        perms: tch.perms.clone(),
    }
}

/// Overlay Merge de props: la plantilla SÓLO fija lo que trae (no limpia);
/// `password` implica `password_set = true`.
fn overlay_props(current: &mut ChannelProps, tpl: &ChannelProps) {
    if tpl.topic.is_some() {
        current.topic = tpl.topic.clone();
    }
    if tpl.description.is_some() {
        current.description = tpl.description.clone();
    }
    if tpl.codec.is_some() {
        current.codec = tpl.codec.clone();
    }
    if tpl.codec_quality.is_some() {
        current.codec_quality = tpl.codec_quality;
    }
    if tpl.max_clients.is_some() {
        current.max_clients = tpl.max_clients;
    }
    if tpl.max_family_clients.is_some() {
        current.max_family_clients = tpl.max_family_clients;
    }
    if tpl.needed_talk_power.is_some() {
        current.needed_talk_power = tpl.needed_talk_power;
    }
    if tpl.password.is_some() {
        current.password = tpl.password.clone();
        current.password_set = Some(true);
    }
    current.flag_permanent = tpl.flag_permanent;
    current.flag_semi_permanent = tpl.flag_semi_permanent;
}

/// Unión por nombre normalizado: la plantilla SOBREESCRIBE las entradas que
/// trae y conserva las actuales que no menciona (merge jamás quita permisos).
fn merge_perms(current: &[PermEntry], tpl: &[PermEntry]) -> Vec<PermEntry> {
    let mut by_name: BTreeMap<String, PermEntry> = current
        .iter()
        .map(|e| (Catalog::normalize(&e.name), e.clone()))
        .collect();
    for e in tpl {
        by_name.insert(Catalog::normalize(&e.name), e.clone());
    }
    by_name.into_values().collect()
}

/// ¿Es `ancestor` ancestro PROPIO de `descendant` por componentes? (`"A"` lo
/// es de `"A/B"` pero no de `"AB"`; misma convención que el planner.)
fn is_ancestor_path(ancestor: &str, descendant: &str) -> bool {
    descendant.len() > ancestor.len()
        && descendant.starts_with(ancestor)
        && descendant[ancestor.len()..].starts_with('/')
}

/// Clientes conocidos del snapshot actual (miembros de grupos + permisos
/// directos), indexados por cldbid para resolver nickname/uid.
struct ClientIndex {
    by_cldbid: BTreeMap<u32, (Option<String>, String)>,
}

impl ClientIndex {
    fn of(current: &Snapshot) -> Self {
        let mut by_cldbid: BTreeMap<u32, (Option<String>, String)> = BTreeMap::new();
        for group in &current.server_groups {
            for m in &group.members {
                by_cldbid
                    .entry(m.cldbid)
                    .or_insert_with(|| (m.uid.clone(), m.nickname.clone()));
            }
        }
        for c in &current.client_perms {
            by_cldbid
                .entry(c.cldbid)
                .or_insert_with(|| (None, c.nickname.clone()));
        }
        Self { by_cldbid }
    }

    /// Resuelve a (cldbid, uid, nickname canónico del snapshot). El uid exacto
    /// manda sobre el nickname; a igual criterio gana el menor cldbid.
    fn resolve(&self, nickname: &str, uid: Option<&str>) -> Option<(u32, Option<String>, String)> {
        if let Some(want_uid) = uid
            && let Some((cldbid, (found_uid, found_nick))) = self
                .by_cldbid
                .iter()
                .find(|(_, (u, _))| u.as_deref() == Some(want_uid))
        {
            return Some((*cldbid, found_uid.clone(), found_nick.clone()));
        }
        self.by_cldbid
            .iter()
            .find(|(_, (_, n))| n == nickname)
            .map(|(cldbid, (u, n))| (*cldbid, u.clone(), n.clone()))
    }
}

/// Alta o overlay de un grupo del deseado. Colisión en Merge: la plantilla
/// gana por permiso SIN borrar los permisos actuales que ella no trae; el
/// `type_` actual se conserva (un cambio de tipo no es planificable).
fn upsert_group(groups: &mut Vec<GroupSnapshot>, spec: &TemplateGroup, next_id: &mut u32) {
    if let Some(existing) = groups.iter_mut().find(|g| g.name == spec.name) {
        existing.perms = merge_perms(&existing.perms, &spec.perms);
    } else {
        groups.push(GroupSnapshot {
            id: *next_id,
            name: spec.name.clone(),
            type_: Some(spec.type_),
            perms: spec.perms.clone(),
            members: Vec::new(),
        });
        *next_id += 1;
    }
}

/// Claves del delta que son BAJAS (para el assert «merge jamás borra»).
fn removals_of(delta: &SnapshotDiff) -> Vec<String> {
    fn section<T>(out: &mut Vec<String>, what: &str, items: &[EntityDiff<T>]) {
        for e in items {
            if let EntityDiff::Removed { key, .. } = e {
                out.push(format!("{what} '{key}'"));
            }
        }
    }
    let mut out = Vec::new();
    section(&mut out, "channel", &delta.channels);
    section(&mut out, "server group", &delta.server_groups);
    section(&mut out, "channel group", &delta.channel_groups);
    section(&mut out, "client perms of cldbid", &delta.client_perms);
    section(
        &mut out,
        "channel-client perms",
        &delta.channel_client_perms,
    );
    for a in &delta.assignments.removed {
        out.push(format!(
            "channel-group assignment on '{}' of cldbid {}",
            a.channel_path, a.cldbid
        ));
    }
    out
}

// -------------------------------------------------------------- tests ----

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ServerInfo;
    use crate::model::GroupKind;
    use crate::planner::PlanOp;
    use crate::snapshot::ClientPerms;
    use std::collections::BTreeMap as Map;

    /// Las tres plantillas INCLUIDAS con el producto: la validación y el plan
    /// se ejercitan sobre los ficheros reales de `data/templates/`.
    const GAMER_TOML: &str = include_str!("../../../data/templates/gamer.toml");
    const CLAN_TOML: &str = include_str!("../../../data/templates/clan.toml");
    const SOCIAL_TOML: &str = include_str!("../../../data/templates/social.toml");

    // ---- ayudas de siembra ----

    fn server_info(name: &str) -> ServerInfo {
        ServerInfo {
            version: "1.5.6".into(),
            platform: "Linux".into(),
            name: name.to_owned(),
            welcome: "hello".into(),
            properties: Map::new(),
        }
    }

    fn snap() -> Snapshot {
        Snapshot {
            schema_version: Snapshot::SCHEMA_VERSION,
            captured_at: 0,
            // Fase 5 §A: ámbito de captura (None = completa, histórico).
            scope: None,
            server: server_info("Test"),
            channels: Vec::new(),
            server_groups: Vec::new(),
            channel_groups: Vec::new(),
            assignments: Vec::new(),
            client_perms: Vec::new(),
            channel_client_perms: Vec::new(),
        }
    }

    fn chan(cid: u32, parent: Option<u32>, name: &str) -> ChannelSnapshot {
        ChannelSnapshot {
            cid,
            parent,
            order: None,
            name: name.to_owned(),
            props: ChannelProps {
                flag_permanent: Some(true),
                flag_semi_permanent: Some(false),
                ..ChannelProps::default()
            },
            perms: Vec::new(),
        }
    }

    fn chan_default(cid: u32, parent: Option<u32>, name: &str) -> ChannelSnapshot {
        let mut c = chan(cid, parent, name);
        c.props.flag_default = Some(true);
        c
    }

    fn with_topic(mut c: ChannelSnapshot, topic: &str) -> ChannelSnapshot {
        c.props.topic = Some(topic.to_owned());
        c
    }

    fn with_perm(mut c: ChannelSnapshot, name: &str, value: i64) -> ChannelSnapshot {
        c.perms.push(PermEntry {
            name: name.to_owned(),
            id: None,
            value: PermValue::Int(value),
            negated: false,
            skip: false,
        });
        c
    }

    fn grp(id: u32, name: &str) -> GroupSnapshot {
        GroupSnapshot {
            id,
            name: name.to_owned(),
            type_: Some(1),
            perms: Vec::new(),
            members: Vec::new(),
        }
    }

    fn member(cldbid: u32, nickname: &str) -> MemberEntry {
        MemberEntry {
            cldbid,
            uid: None,
            nickname: nickname.to_owned(),
        }
    }

    fn guard() -> GuardConfig {
        GuardConfig::default()
    }

    /// Estado actual «realista» para los tests: canal por defecto + un grupo
    /// de servidor y uno de canal existentes.
    fn base_current() -> Snapshot {
        let mut s = snap();
        s.channels = vec![chan_default(1, None, "Default")];
        s.server_groups = vec![grp(9, "Server Admin"), grp(11, "Guest")];
        s.channel_groups = vec![grp(4, "Channel Admin")];
        s
    }

    /// Plantilla de pruebas con TODAS las secciones: colisiona con un canal
    /// existente (`Lobby`), crea raíz + hijo y trae miembro y asignación.
    fn full_template_src() -> String {
        [
            "[template]",
            "name = \"Test template\"",
            "description_en = \"test\"",
            "description_es = \"prueba\"",
            "",
            "[[server_group]]",
            "name = \"VIP\"",
            "perms = { b_channel_create_temporary = 1 }",
            "",
            "[[channel_group]]",
            "name = \"Ops\"",
            "perms = { i_client_talk_power = 20 }",
            "",
            "[[channel]]",
            "path = \"Lobby\"",
            "topic = \"new lobby topic\"",
            "perms = { i_channel_needed_join_power = 15 }",
            "",
            "[[channel]]",
            "path = \"Arena\"",
            "topic = \"arena\"",
            "max_clients = 10",
            "",
            "[[channel]]",
            "path = \"Arena/Sub\"",
            "permanent = false",
            "",
            "[[member]]",
            "group = \"VIP\"",
            "nickname = \"Alicia\"",
            "",
            "[[assignment]]",
            "channel = \"Arena/Sub\"",
            "group = \"Ops\"",
            "nickname = \"Alicia\"",
            "",
        ]
        .join("\n")
    }

    /// Estado actual para `full_template_src`: `Lobby` ya existe (otro topic y
    /// otros permisos), más un canal y un grupo «extra» que la plantilla no
    /// menciona, y la cliente Alicia (sólo en la base, vía permisos directos).
    fn seeded_current() -> Snapshot {
        let mut s = base_current();
        s.channels.push(with_perm(
            with_topic(chan(2, None, "Lobby"), "old lobby"),
            "i_channel_needed_delete_power",
            10,
        ));
        s.channels[1].perms.push(PermEntry {
            name: "i_channel_needed_join_power".into(),
            id: None,
            value: PermValue::Int(5),
            negated: false,
            skip: false,
        });
        s.channels.push(chan(3, None, "Extra"));
        s.server_groups.push(GroupSnapshot {
            members: vec![member(7, "Old Hand")],
            ..grp(30, "Old Crew")
        });
        s.client_perms.push(ClientPerms {
            cldbid: 2,
            nickname: "Alicia".into(),
            perms: Vec::new(),
        });
        s
    }

    fn path_of(s: &Snapshot, cid: u32) -> String {
        channel_path(s, cid).unwrap_or_else(|| panic!("path of cid {cid}"))
    }

    fn cid_of(s: &Snapshot, path: &str) -> u32 {
        s.channels
            .iter()
            .find(|c| channel_path(s, c.cid).as_deref() == Some(path))
            .map(|c| c.cid)
            .unwrap_or_else(|| panic!("channel '{path}' missing in desired snapshot"))
    }

    /// Canal del deseado por cid (jamás indexar la vec por cid: son ids, no
    /// posiciones).
    fn chan_by_cid(s: &Snapshot, cid: u32) -> &ChannelSnapshot {
        s.channels
            .iter()
            .find(|c| c.cid == cid)
            .unwrap_or_else(|| panic!("cid {cid} missing in desired snapshot"))
    }

    // ---- carga de las plantillas incluidas ----

    #[test]
    fn shipped_templates_load_and_plan() {
        let current = base_current();
        for (name, src, min_steps) in [
            ("gamer", GAMER_TOML, 15),
            ("clan", CLAN_TOML, 5),
            ("social", SOCIAL_TOML, 5),
        ] {
            let tpl = Template::from_str(src).unwrap_or_else(|e| panic!("{name}: {e}"));
            let merged = tpl
                .plan(&current, &guard(), TemplateMode::Merge, 1_700_000_000)
                .unwrap_or_else(|e| panic!("{name} merge: {e}"));
            assert!(
                merged.steps.len() >= min_steps,
                "{name}: expected >= {min_steps} merge steps, got {}",
                merged.steps.len()
            );
            let exact = tpl
                .plan(&current, &guard(), TemplateMode::Exact, 1_700_000_000)
                .unwrap_or_else(|e| panic!("{name} exact: {e}"));
            assert!(
                exact.steps.len() > merged.steps.len(),
                "{name}: exact ({}) should delete the seeded extra groups/channels that \
                 merge ({}) keeps",
                exact.steps.len(),
                merged.steps.len()
            );
            // Evidencia para el informe (cargo test -- --nocapture).
            println!("{name} merge: {}", merged.summary());
            println!("{name} exact: {}", exact.summary());
        }
    }

    #[test]
    fn load_reads_from_disk() {
        let path = std::env::temp_dir().join(format!(
            "bed-core-templates-test-{}.toml",
            std::process::id()
        ));
        std::fs::write(&path, GAMER_TOML).expect("write temp template");
        let tpl = Template::load(&path);
        let _ = std::fs::remove_file(&path);
        let tpl = tpl.expect("load from disk");
        assert!(!tpl.channels.is_empty());
    }

    // ---- errores de parseo y validación ----

    #[test]
    fn bad_toml_reports_line() {
        let src = "[template]\nname = \"x\"\nthis is not valid toml\n";
        let err = Template::from_str(src).expect_err("must fail");
        match err {
            TemplateError::Parse { line, message } => {
                assert_eq!(line, Some(3), "message: {message}");
                assert!(!message.is_empty());
            }
            other => panic!("expected Parse, got {other:?}"),
        }
    }

    #[test]
    fn unknown_perm_gets_did_you_mean() {
        let src = full_template_src().replace(
            "perms = { b_channel_create_temporary = 1 }",
            "perms = { b_channel_create_temporrary = 1 }",
        );
        let err = Template::from_str(&src).expect_err("must fail");
        match err {
            TemplateError::InvalidPerm { name, suggestion } => {
                assert_eq!(name, "b_channel_create_temporrary");
                assert_eq!(suggestion.as_deref(), Some("b_channel_create_temporary"));
            }
            other => panic!("expected InvalidPerm, got {other:?}"),
        }
    }

    #[test]
    fn perm_value_rules_bool_and_int() {
        // bool = 2 → inválido; int fuera de i32 → inválido; int con true →
        // inválido; bool con true → válido (PermValue::Bool(true)).
        let cases: [(&str, bool, Option<&str>); 4] = [
            ("b_channel_create_temporary = 2", false, Some("0 or 1")),
            ("i_channel_max_depth = 99999999999", false, Some("i32")),
            (
                "i_channel_max_depth = true",
                false,
                Some("integer permission"),
            ),
            ("b_channel_create_temporary = true", true, None),
        ];
        for (perm_line, ok, reason_contains) in cases {
            let src = full_template_src().replace(
                "perms = { b_channel_create_temporary = 1 }",
                &format!("perms = {{ {perm_line} }}"),
            );
            match Template::from_str(&src) {
                Ok(tpl) => {
                    assert!(ok, "'{perm_line}' must fail");
                    let entry = tpl.server_groups[0]
                        .perms
                        .iter()
                        .find(|p| p.name == "b_channel_create_temporary")
                        .expect("entry present");
                    assert_eq!(entry.value, PermValue::Bool(true));
                }
                Err(TemplateError::InvalidValue { name, reason, .. }) => {
                    assert!(!ok, "'{perm_line}' must load");
                    assert!(name.contains("_"), "error names the perm: {name}");
                    let reason_contains = reason_contains.expect("must have a reason hint");
                    assert!(
                        reason.contains(reason_contains),
                        "'{perm_line}': reason '{reason}' mentions '{reason_contains}'"
                    );
                }
                Err(other) => panic!("'{perm_line}': unexpected error {other:?}"),
            }
        }
    }

    #[test]
    fn bad_paths_are_rejected() {
        for bad in ["", "/Top", "Top/", "A//B"] {
            let src = full_template_src().replace("path = \"Arena\"", &format!("path = \"{bad}\""));
            let err = Template::from_str(&src).expect_err(bad);
            assert!(
                matches!(err, TemplateError::BadPath(ref p) if p == bad),
                "'{bad}': got {err}"
            );
        }
    }

    #[test]
    fn duplicate_group_names_conflict() {
        let mut dup = full_template_src();
        dup.push_str("[[server_group]]\nname = \"VIP\"\n");
        let err = Template::from_str(&dup).expect_err("must fail");
        assert!(
            matches!(err, TemplateError::Conflict(ref m) if m.contains("duplicate server group name 'VIP'")),
            "got {err}"
        );
    }

    #[test]
    fn duplicate_channel_paths_conflict() {
        let mut dup = full_template_src();
        dup.push_str("[[channel]]\npath = \"Arena\"\n");
        let err = Template::from_str(&dup).expect_err("must fail");
        assert!(
            matches!(err, TemplateError::Conflict(ref m) if m.contains("duplicate channel path 'Arena'")),
            "got {err}"
        );
    }

    #[test]
    fn invalid_codec_is_rejected() {
        let src = full_template_src().replace(
            "path = \"Arena/Sub\"",
            "path = \"Arena/Sub\"\ncodec = \"WMA\"",
        );
        let err = Template::from_str(&src).expect_err("must fail");
        match err {
            TemplateError::InvalidValue { name, value, .. } => {
                assert_eq!(name, "codec");
                assert_eq!(value, "WMA");
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }

    // ---- desired_snapshot en Merge ----

    #[test]
    fn merge_desired_keeps_current_entities_and_overwrites() {
        let tpl = Template::from_str(&full_template_src()).expect("template");
        let desired = tpl.desired_snapshot(&seeded_current(), TemplateMode::Merge);
        let paths: Vec<String> = desired
            .channels
            .iter()
            .filter_map(|c| channel_path(&desired, c.cid))
            .collect();

        // Entidades SOLO actuales permanecen…
        assert!(paths.contains(&"Extra".to_owned()), "paths: {paths:?}");
        assert!(paths.contains(&"Default".to_owned()));
        assert!(
            desired
                .server_groups
                .iter()
                .any(|g| g.name == "Old Crew" && g.members.len() == 1),
            "current-only group with its members survives"
        );

        // …y las de la plantilla están (padre implícito incluido).
        for expected in ["Lobby", "Arena", "Arena/Sub"] {
            assert!(paths.contains(&expected.to_owned()), "paths: {paths:?}");
        }

        // Colisión por ruta: la plantilla gana en lo que fija…
        let lobby = chan_by_cid(&desired, cid_of(&desired, "Lobby"));
        assert_eq!(lobby.props.topic.as_deref(), Some("new lobby topic"));
        // …y conserva el permiso actual que la plantilla no trae…
        assert!(
            lobby
                .perms
                .iter()
                .any(|p| p.name == "i_channel_needed_delete_power")
        );
        // …y sobrescribe el que sí trae (5 → 15), sin borrarlo.
        let join = lobby
            .perms
            .iter()
            .find(|p| p.name == "i_channel_needed_join_power")
            .expect("perm kept");
        assert_eq!(join.value, PermValue::Int(15));

        // Miembro resuelto contra el snapshot actual (Alicia, cldbid 2).
        let vip = desired
            .server_groups
            .iter()
            .find(|g| g.name == "VIP")
            .expect("VIP created");
        assert_eq!(vip.members, vec![member(2, "Alicia")]);

        // Asignación resuelta con cid/cgid del DESEADO.
        let expected = ChannelGroupAssignment {
            cid: cid_of(&desired, "Arena/Sub"),
            cgid: desired
                .channel_groups
                .iter()
                .find(|g| g.name == "Ops")
                .expect("Ops created")
                .id,
            cldbid: 2,
        };
        assert_eq!(desired.assignments, vec![expected]);

        // Los niveles 2/5 sobreviven intactos en ambos modos.
        assert_eq!(
            desired.client_perms,
            seeded_current().client_perms,
            "client perms are not template territory"
        );
    }

    // ---- desired_snapshot en Exact ----

    #[test]
    fn exact_desired_is_template_plus_default_subtree() {
        let mut current = seeded_current();
        // Descendiente del default NO cubierto por la plantilla: sobrevive.
        current.channels.push(chan(5, Some(1), "Lobby Kid"));

        let src = [
            "[template]",
            "name = \"Exact\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[channel]]",
            "path = \"Home\"",
            "[[channel]]",
            "path = \"Home/Room\"",
            "[[server_group]]",
            "name = \"Fresh\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let desired = tpl.desired_snapshot(&current, TemplateMode::Exact);
        let mut paths: Vec<String> = desired
            .channels
            .iter()
            .filter_map(|c| channel_path(&desired, c.cid))
            .collect();
        paths.sort();

        // Sólo plantilla + default + su descendiente no cubierto; el resto
        // («Extra», «Lobby») desaparece del deseado (= borrados del plan).
        assert_eq!(
            paths,
            vec![
                "Default".to_owned(),
                "Default/Lobby Kid".to_owned(),
                "Home".to_owned(),
                "Home/Room".to_owned()
            ]
        );
        let default_ch = desired
            .channels
            .iter()
            .find(|c| c.props.flag_default == Some(true))
            .expect("default survives");
        assert_eq!(default_ch.name, "Default");

        // Grupos: SOLO los de la plantilla (los actuales se borran).
        assert_eq!(
            desired
                .server_groups
                .iter()
                .map(|g| g.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Fresh"]
        );
        assert!(desired.channel_groups.is_empty());
        assert!(desired.assignments.is_empty());
    }

    #[test]
    fn exact_template_entry_on_default_path_is_ignored() {
        let mut current = base_current();
        current.channels[0] = with_topic(chan_default(1, None, "Default"), "keep me");
        let src = [
            "[template]",
            "name = \"Exact\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[channel]]",
            "path = \"Default\"",
            "topic = \"changed by template\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let desired = tpl.desired_snapshot(&current, TemplateMode::Exact);
        assert_eq!(desired.channels.len(), 1);
        assert_eq!(
            desired.channels[0].props.topic.as_deref(),
            Some("keep me"),
            "the default channel is preserved as-is (G1-safe)"
        );
    }

    #[test]
    fn exact_ancestor_overwrite_relinks_default_parent() {
        // Sin base_current(): aquí el default ES «Base/General» (cid propio).
        let mut current = snap();
        current.channels.push(chan(5, None, "Base")); // ancestro del default
        current.channels.push(chan_default(6, Some(5), "General"));
        current.channels.push(chan(3, None, "Extra"));

        let src = [
            "[template]",
            "name = \"Exact\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[channel]]",
            "path = \"Base\"",
            "topic = \"tpl topic\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let desired = tpl.desired_snapshot(&current, TemplateMode::Exact);

        // El ancestro cubierto lo gana la plantilla; el default (hijo suyo)
        // queda con props intactas pero RE-ENLAZADO al cid nuevo del padre.
        let mut paths: Vec<String> = desired
            .channels
            .iter()
            .filter_map(|c| channel_path(&desired, c.cid))
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["Base".to_owned(), "Base/General".to_owned()]);
        let base = chan_by_cid(&desired, cid_of(&desired, "Base"));
        assert_eq!(base.props.topic.as_deref(), Some("tpl topic"));
        let general = desired
            .channels
            .iter()
            .find(|c| c.props.flag_default == Some(true))
            .expect("default survives");
        assert_eq!(general.parent, Some(base.cid), "parent re-linked");
        assert_eq!(general.name, "General");
    }

    // ---- plan(): merge / exact / G2 / idempotencia ----

    #[test]
    fn plan_merge_never_has_destructive_steps() {
        let tpl = Template::from_str(&full_template_src()).expect("template");
        let plan = tpl
            .plan(
                &seeded_current(),
                &guard(),
                TemplateMode::Merge,
                1_700_000_000,
            )
            .expect("merge plan builds");
        assert!(!plan.steps.is_empty());
        for step in &plan.steps {
            assert!(
                !step.destructive,
                "merge plan step #{} must be safe: {}",
                step.id, step.entity
            );
        }
        let banned = plan.steps.iter().any(|s| {
            matches!(
                s.op,
                PlanOp::DeleteChannel { .. }
                    | PlanOp::DeleteGroup { .. }
                    | PlanOp::RemoveChannelPerms { .. }
                    | PlanOp::RemoveGroupPerms { .. }
                    | PlanOp::RemoveClientPerms { .. }
                    | PlanOp::RemoveChannelClientPerms { .. }
                    | PlanOp::RemoveGroupMember { .. }
            )
        });
        assert!(!banned, "no Delete*/Remove* ops in a merge plan");
        assert!(
            plan.steps.iter().any(
                |s| matches!(&s.op, PlanOp::CreateChannel { path, .. } if path == "Arena/Sub")
            ),
            "creates present: {}",
            plan.render()
        );
        // El cambio de la colisión es un edit, no un delete+create.
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::EditChannel { path, .. } if path == "Lobby")),
            "{}",
            plan.render()
        );
    }

    #[test]
    fn plan_exact_deletes_extras_and_keeps_default() {
        let tpl = Template::from_str(&full_template_src()).expect("template");
        let plan = tpl
            .plan(
                &seeded_current(),
                &guard(),
                TemplateMode::Exact,
                1_700_000_000,
            )
            .expect("exact plan builds");
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::DeleteChannel { path, .. } if path == "Extra")),
            "{}",
            plan.render()
        );
        assert!(
            plan.steps.iter().any(
                |s| matches!(&s.op, PlanOp::DeleteGroup { name, kind: GroupKind::Server, .. }
                    if name == "Old Crew")
            ),
            "{}",
            plan.render()
        );
        assert!(
            plan.steps
                .iter()
                .all(|s| !matches!(&s.op, PlanOp::DeleteChannel { path, .. } if path == "Default")),
            "the default channel is never deleted (G1): {}",
            plan.render()
        );
        assert!(
            plan.steps.iter().any(|s| s.destructive),
            "exact mode plans deletions"
        );
    }

    #[test]
    fn plan_merge_conflicts_if_delta_would_delete() {
        // Estado actual patológico: DOS canales con la misma ruta. El deseado
        // sólo puede contener uno → delta con baja → Conflict (merge jamás
        // borra).
        let mut current = base_current();
        current.channels.push(chan(5, None, "Dup"));
        current.channels.push(chan(6, None, "Dup"));
        let src = [
            "[template]",
            "name = \"Tiny\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[channel]]",
            "path = \"Home\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let err = tpl
            .plan(&current, &guard(), TemplateMode::Merge, 0)
            .expect_err("merge must conflict");
        match err {
            TemplateError::Conflict(msg) => {
                assert!(msg.contains("channel 'Dup'"), "{msg}");
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[test]
    fn plan_g2_blocks_member_of_protected_group() {
        let mut current = base_current();
        current.server_groups.push(GroupSnapshot {
            members: vec![member(2, "Alicia")],
            ..grp(10, "Regulars")
        });
        let src = [
            "[template]",
            "name = \"G2\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[member]]",
            "group = \"Server Admin\"",
            "nickname = \"Alicia\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let g2 = GuardConfig {
            protected_server_groups: vec![9],
            ..GuardConfig::default()
        };
        let err = tpl
            .plan(&current, &g2, TemplateMode::Merge, 0)
            .expect_err("G2 must block at plan build");
        match err {
            TemplateError::Plan(PlanError::Blocked { rule, .. }) => assert_eq!(rule, "G2"),
            other => panic!("expected Blocked(G2), got {other:?}"),
        }
    }

    #[test]
    fn plan_merge_is_idempotent_after_simulated_apply() {
        // current = deseado(fresh, merge) → diff vacío → 0 pasos. Ejercita
        // que el árbol del deseado es consistente (paths ↔ parents).
        let tpl = Template::from_str(GAMER_TOML).expect("gamer loads");
        let fresh = base_current();
        let applied = tpl.desired_snapshot(&fresh, TemplateMode::Merge);
        let plan = tpl
            .plan(&applied, &guard(), TemplateMode::Merge, 0)
            .expect("second plan builds");
        assert!(
            plan.steps.is_empty(),
            "re-planning the desired state must be a no-op: {}",
            plan.render()
        );
    }

    // ---- resolución de miembros/asignaciones ----

    #[test]
    fn unresolvable_members_and_assignments_are_skipped() {
        let src = [
            "[template]",
            "name = \"Resolve\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[server_group]]",
            "name = \"VIP\"",
            "[[channel_group]]",
            "name = \"Ops\"",
            "[[channel]]",
            "path = \"Arena/Sub\"",
            "[[member]]",
            "group = \"VIP\"",
            "nickname = \"Alicia\"",
            "[[member]]",
            "group = \"VIP\"",
            "nickname = \"Nobody\"",
            "[[member]]",
            "group = \"Ghost group\"",
            "nickname = \"Alicia\"",
            "[[assignment]]",
            "channel = \"Arena/Sub\"",
            "group = \"Ghost cg\"",
            "nickname = \"Alicia\"",
            "[[assignment]]",
            "channel = \"Arena/Sub\"",
            "group = \"Ops\"",
            "nickname = \"Alicia\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let mut current = base_current();
        current.client_perms.push(ClientPerms {
            cldbid: 2,
            nickname: "Alicia".into(),
            perms: Vec::new(),
        });
        let desired = tpl.desired_snapshot(&current, TemplateMode::Merge);

        let vip = desired
            .server_groups
            .iter()
            .find(|g| g.name == "VIP")
            .expect("VIP in desired");
        assert_eq!(
            vip.members,
            vec![member(2, "Alicia")],
            "only the resolvable member is attached"
        );

        let cgid_ops = desired
            .channel_groups
            .iter()
            .find(|g| g.name == "Ops")
            .expect("Ops in desired")
            .id;
        assert_eq!(
            desired.assignments,
            vec![ChannelGroupAssignment {
                cid: cid_of(&desired, "Arena/Sub"),
                cgid: cgid_ops,
                cldbid: 2,
            }],
            "only the resolvable assignment lands"
        );
    }

    #[test]
    fn uid_resolution_wins_over_nickname() {
        let src = [
            "[template]",
            "name = \"Uid\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[server_group]]",
            "name = \"VIP\"",
            "[[member]]",
            "group = \"VIP\"",
            "nickname = \"Alicia\"",
            "uid = \"uid==bob\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let mut current = base_current();
        current.client_perms.push(ClientPerms {
            cldbid: 2,
            nickname: "Alicia".into(),
            perms: Vec::new(),
        });
        current.server_groups.push(GroupSnapshot {
            members: vec![MemberEntry {
                cldbid: 8,
                uid: Some("uid==bob".into()),
                nickname: "Alicia (renamed)".into(),
            }],
            ..grp(10, "Regulars")
        });
        let desired = tpl.desired_snapshot(&current, TemplateMode::Merge);
        let vip = desired
            .server_groups
            .iter()
            .find(|g| g.name == "VIP")
            .expect("VIP");
        // El uid manda aunque el nickname no coincida: resuelve a cldbid 8
        // con el nickname CANÓNICO del snapshot.
        assert_eq!(
            vip.members,
            vec![MemberEntry {
                cldbid: 8,
                uid: Some("uid==bob".into()),
                nickname: "Alicia (renamed)".into(),
            }]
        );
    }

    // ---- unidad de las rutas y sugerencias ----

    #[test]
    fn ancestor_path_detection_is_component_wise() {
        assert!(is_ancestor_path("A", "A/B"));
        assert!(is_ancestor_path("A/B", "A/B/C"));
        assert!(!is_ancestor_path("A", "AB"));
        assert!(!is_ancestor_path("A/B", "A/B"));
        assert!(!is_ancestor_path("A/B", "A"));
    }

    #[test]
    fn implicit_parents_are_created_as_permanent_roots() {
        let src = [
            "[template]",
            "name = \"Implicit\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[[channel]]",
            "path = \"Games/CS2/Sala 1\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let desired = tpl.desired_snapshot(&base_current(), TemplateMode::Merge);
        assert_eq!(
            path_of(&desired, cid_of(&desired, "Games/CS2/Sala 1")),
            "Games/CS2/Sala 1"
        );
        let games = chan_by_cid(&desired, cid_of(&desired, "Games"));
        assert_eq!(games.props.flag_permanent, Some(true));
        assert!(games.perms.is_empty());
        let cs2 = chan_by_cid(&desired, cid_of(&desired, "Games/CS2"));
        assert_eq!(cs2.parent, Some(games.cid));
    }

    #[test]
    fn server_name_setting_flows_into_desired() {
        let src = [
            "[template]",
            "name = \"Named\"",
            "description_en = \"e\"",
            "description_es = \"e\"",
            "[server]",
            "virtualserver_name = \"My Server\"",
            "",
        ]
        .join("\n");
        let tpl = Template::from_str(&src).expect("template");
        let desired = tpl.desired_snapshot(&base_current(), TemplateMode::Merge);
        assert_eq!(desired.server.name, "My Server");
    }
}
