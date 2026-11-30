//! Diff estructurado entre dos capturas ([`Snapshot`]) — tarea 3.2 del plan:
//! «qué cambió» en forma que el planner (3.3) consume para construir un plan
//! ordenado y que [`SnapshotDiff::render`] vuelve legible para humanos/IA
//! (tools 5.4). Los ids numéricos (`cid`/`sgid`/`cgid`) son INESTABLES al
//! recrear entidades, así que el emparejamiento usa claves estables:
//!
//! # Reglas de emparejamiento (plan §3.2)
//!
//! | Sección | Clave | Notas |
//! |---|---|---|
//! | canales | ruta completa ([`channel_path`], `Padre/Hijo/Nombre`) | raíz = solo el nombre |
//! | grupos | (sección ⇒ tipo, `name`) | `sgid`/`cgid` IGNORADOS: mismos nombre+tipo con ids distintos emparejan |
//! | permisos internos | nombre normalizado ([`Catalog::normalize`]) | compara `value`/`negated`/`skip`; el `id` informativo NO cuenta |
//! | miembros | conjunto de `cldbid` | nickname/uid solo para mostrar |
//! | asignaciones | (`ruta`, `cgid`, `cldbid`) | el `cid` se mapea vía [`channel_path`] de CADA captura |
//! | client perms | `cldbid` | |
//! | client-en-canal | (`ruta`, `cldbid`) | clave compuesta `"{ruta}#{cldbid}"` |
//! | ajustes servidor | `virtualserver_name` + `virtualserver_welcomemessage` + `properties` (solo claves de [`crate::validate::SERVER_EDIT_KEYS`]) | `version`/`platform` son del binario, no ajustes; los contadores calculados se excluyen (ver abajo) |
//!
//! # Contadores calculados: excluidos del diff de ajustes
//!
//! `Snapshot.server.properties` incluye claves que el servidor CALCULA
//! (`virtualserver_clientsonline`, `virtualserver_channelsonline`,
//! `virtualserver_created`, uptime…): no son ajustes y `serveredit` no puede
//! fijarlas. El diff de ajustes del servidor solo admite las claves de la
//! lista blanca editable ([`crate::validate::SERVER_EDIT_KEYS`], comparación
//! exacta y case-sensitive tal cual se almacenan); todo lo demás se ignora
//! ANTES de difear. Sin este filtro, cualquier plan de restore intentaría
//! «restaurar» los contadores y el servidor lo rechazaría al primer paso
//! (hallazgo live 3.4, cuyo arnés los recortaba a mano antes de planificar).
//!
//! # Movimientos de canal (detección activada)
//!
//! Cuando un canal sale `Removed` en la ruta A y `Added` en la ruta B con el
//! MISMO nombre hoja y props+permisos idénticos (mapa normalizado), se emite
//! UNA sola entidad `Changed` con [`Change::ChannelMoved`] en vez de
//! remove+add: el planner la traduce a un `channelmove` barato (importa para
//! la eficiencia del plan y la lógica de ascendencia G1). Un RENOMBRE (otro
//! nombre hoja) queda como remove+add: limitación v1 del emparejamiento por
//! ruta, documentada y esperada.
//!
//! # Determinismo
//!
//! `diff(a, b)` dos veces da el mismo resultado INCLUSO si las vecs de
//! entrada vienen en otro orden (los tests revuelven la entrada y exigen
//! igualdad): entidades por (Added → Changed → Removed, luego clave),
//! cambios por rango interno (props < moved < perm añadido < perm cambiado <
//! perm eliminado < miembro añadido < miembro eliminado) y clave secundaria,
//! asignaciones por (ruta, cgid, cldbid), ajustes por clave.
//!
//! # Limitaciones v1 (a propósito, documentadas)
//!
//! - Un nombre de canal con `/` rompe la ruta (sin escape; misma convención
//!   que `resolve::ChannelRef::Path`: ese canal no es referenciable por ruta).
//! - Dos canales con la MISMA ruta en una captura se emparejan por orden de
//!   `cid`; el sobrante sale como Added/Removed con la misma clave.
//! - Cambio de nickname/uid de un mismo `cldbid` NO se reporta (solo display).
//! - Asignaciones con `cgid` distinto entre capturas → removed+added aunque
//!   el nombre del grupo coincida (la clave lleva el id, decisión del plan).
//! - `captured_at` se ignora; `schema_version` distinto solo emite un warn
//!   (decidir qué hacer con él es del restore, tarea 3.4).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::api::ServerInfo;
use crate::catalog::{Catalog, Lang};
use crate::model::{ChannelProps, PermEntry, PermValue};
use crate::snapshot::{
    ChannelClientPerms, ChannelSnapshot, ClientPerms, GroupSnapshot, MemberEntry, Snapshot,
};

// ---------------------------------------------------------------- tipos ----

/// Cambio de un ajuste del servidor (`key` = `virtualserver_*`).
/// `old`/`new` a `None` = la clave solo existía en una de las dos capturas
/// (alta/baja de una propiedad); `name`/`welcome` van siempre a Some.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SettingChange {
    pub key: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Valor de una propiedad de canal/grupo para [`Change::PropsChanged`]
/// (espejo tipado de `ChannelProps`: el planner lo convierte de vuelta al
/// campo concreto sin parsear strings).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PropValue {
    Bool(bool),
    Int(i64),
    Str(String),
}

/// Datos de un canal Added/Removed (sin `cid`: inestable). La clave de la
/// entidad es la ruta completa; `name` se repite aquí por comodidad del
/// planner (evita trocear la clave) y `parent_path` es `None` para raíz.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelData {
    pub parent_path: Option<String>,
    pub name: String,
    pub order: Option<u64>,
    pub props: ChannelProps,
    pub perms: Vec<PermEntry>,
}

/// Datos de un grupo Added/Removed (sin id: se empareja por nombre; el tipo
/// de grupo lo determina la sección `server_groups`/`channel_groups`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GroupData {
    pub type_: Option<u32>,
    pub perms: Vec<PermEntry>,
    pub members: Vec<MemberEntry>,
}

/// Datos de client-perms Added/Removed (clave = `cldbid`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ClientPermsData {
    pub nickname: String,
    pub perms: Vec<PermEntry>,
}

/// Datos de client-en-canal Added/Removed (clave = `"{ruta}#{cldbid}"`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChannelClientPermsData {
    pub cldbid: u32,
    pub perms: Vec<PermEntry>,
}

/// Entidad emparejada entre las dos capturas: alta, baja o (cuando la clave
/// coincide en ambas) conjunto de cambios internos. `key` es la clave estable
/// de la sección (ruta / nombre / `cldbid` / `ruta#cldbid`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EntityDiff<T> {
    Added { key: String, value: T },
    Removed { key: String, value: T },
    Changed { key: String, changes: Vec<Change> },
}

/// Un cambio interno dentro de una entidad emparejada. Cada variante lleva
/// suficiente contexto para actuar (nombre de permiso + entrada completa con
/// value/negated/skip; cldbid + nickname; campo + valores).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Change {
    /// Permiso presente solo en `after` (entrada completa tal cual capturada).
    PermAdded {
        name: String,
        entry: PermEntry,
    },
    /// Permiso presente solo en `before`.
    PermRemoved {
        name: String,
        entry: PermEntry,
    },
    /// Mismo nombre normalizado con `value`/`negated`/`skip` distintos
    /// (el `id` informativo no participa).
    PermChanged {
        name: String,
        old: PermEntry,
        new: PermEntry,
    },
    MemberAdded {
        cldbid: u32,
        nickname: String,
    },
    MemberRemoved {
        cldbid: u32,
        nickname: String,
    },
    /// Propiedad de canal (o `type` de grupo) cambiada; `None` = sin valor
    /// en esa captura. Para canales incluye `order` (posición entre hermanos).
    PropsChanged {
        field: String,
        old: Option<PropValue>,
        new: Option<PropValue>,
    },
    /// Solo canales: salida como `Changed` solitaria cuando hay evidencia de
    /// movimiento (mismo nombre hoja, props y permisos idénticos, otro padre).
    ChannelMoved {
        old_path: String,
        new_path: String,
    },
}

/// Alta/baja de una asignación de grupo de canal (no hay «cambiada»: la
/// identidad es la terna completa).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AssignmentChange {
    /// Ruta del canal mapeada vía [`channel_path`] de la captura correspondiente.
    pub channel_path: String,
    pub cgid: u32,
    /// Nombre del grupo si se pudo resolver en alguna de las dos capturas.
    pub group_name: Option<String>,
    pub cldbid: u32,
    /// Nickname si se pudo resolver (client_perms / miembros de grupos).
    pub nickname: Option<String>,
}

/// Sección de asignaciones: conjuntos antes−after.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AssignmentDiff {
    pub added: Vec<AssignmentChange>,
    pub removed: Vec<AssignmentChange>,
}

impl AssignmentDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// Diff completo entre dos capturas (tarea 3.2). Consumidor directo: el
/// planner (3.3); humano/IA: [`SnapshotDiff::summary`] y [`SnapshotDiff::render`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SnapshotDiff {
    /// Ajustes del servidor (`virtualserver_*`, solo claves editables de
    /// [`crate::validate::SERVER_EDIT_KEYS`]; ver el doc del módulo).
    pub server: Vec<SettingChange>,
    /// Canales emparejados por ruta.
    pub channels: Vec<EntityDiff<ChannelData>>,
    /// Grupos de servidor emparejados por nombre (ids ignorados).
    pub server_groups: Vec<EntityDiff<GroupData>>,
    /// Grupos de canal emparejados por nombre (ids ignorados).
    pub channel_groups: Vec<EntityDiff<GroupData>>,
    /// Asignaciones de grupo de canal.
    pub assignments: AssignmentDiff,
    /// Permisos directos de cliente, por `cldbid`.
    pub client_perms: Vec<EntityDiff<ClientPermsData>>,
    /// Permisos cliente-en-canal, por `"{ruta}#{cldbid}"`.
    pub channel_client_perms: Vec<EntityDiff<ChannelClientPermsData>>,
}

impl SnapshotDiff {
    /// ¿No cambió nada? (todas las secciones vacías).
    pub fn is_empty(&self) -> bool {
        self.server.is_empty()
            && self.channels.is_empty()
            && self.server_groups.is_empty()
            && self.channel_groups.is_empty()
            && self.assignments.is_empty()
            && self.client_perms.is_empty()
            && self.channel_client_perms.is_empty()
    }

    /// Resumen compacto EN: cuenta por sección (0 explícito) con desglose
    /// added/changed/removed cuando la sección trae entidades. Vacío →
    /// exactamente `no changes`.
    pub fn summary(&self) -> String {
        if self.is_empty() {
            return "no changes".to_owned();
        }
        let mut parts = Vec::new();
        parts.push(format!("server settings={}", self.server.len()));
        let channels = section_count(self.channels.len(), &entity_kinds(&self.channels));
        parts.push(format!("channels={channels}"));
        let sg = section_count(self.server_groups.len(), &entity_kinds(&self.server_groups));
        parts.push(format!("server groups={sg}"));
        let cg = section_count(
            self.channel_groups.len(),
            &entity_kinds(&self.channel_groups),
        );
        parts.push(format!("channel groups={cg}"));
        let asg = section_count(
            self.assignments.added.len() + self.assignments.removed.len(),
            &assignment_kinds(&self.assignments),
        );
        parts.push(format!("assignments={asg}"));
        let cp = section_count(self.client_perms.len(), &entity_kinds(&self.client_perms));
        parts.push(format!("client perms={cp}"));
        let ccp = section_count(
            self.channel_client_perms.len(),
            &entity_kinds(&self.channel_client_perms),
        );
        parts.push(format!("channel-client perms={ccp}"));
        parts.join("; ")
    }

    /// Detalle EN/ES: una línea por cambio, con rutas/nombres/valores.
    /// `Lang::Es` → etiquetas ES; `En|Both` → EN. Cada línea termina en `\n`.
    pub fn render(&self, lang: Lang) -> String {
        let es = matches!(lang, Lang::Es);
        let mut out = String::new();
        if self.is_empty() {
            out.push_str(if es { "sin cambios\n" } else { "no changes\n" });
            return out;
        }

        // Ajustes del servidor.
        if !self.server.is_empty() {
            out.push_str(if es {
                "Ajustes del servidor:\n"
            } else {
                "Server settings:\n"
            });
            for c in &self.server {
                match (&c.old, &c.new) {
                    (Some(old), Some(new)) => {
                        let _ = writeln!(out, "- {}: {old} -> {new}", c.key);
                    }
                    (None, Some(new)) => {
                        let _ = writeln!(
                            out,
                            "+ {}: {} = {new}",
                            if es {
                                "ajuste añadido"
                            } else {
                                "setting added"
                            },
                            c.key
                        );
                    }
                    (Some(old), None) => {
                        let _ = writeln!(
                            out,
                            "- {}: {} ({} {old})",
                            if es {
                                "ajuste eliminado"
                            } else {
                                "setting removed"
                            },
                            c.key,
                            if es { "era" } else { "was" }
                        );
                    }
                    (None, None) => {}
                }
            }
        }

        // Canales.
        if !self.channels.is_empty() {
            out.push_str(if es { "Canales:\n" } else { "Channels:\n" });
            let perms_word = if es { "permisos" } else { "perms" };
            for e in &self.channels {
                match e {
                    EntityDiff::Added { key, value } => {
                        let _ = writeln!(
                            out,
                            "+ {}: {key} ({} {perms_word})",
                            if es { "creado" } else { "created" },
                            value.perms.len()
                        );
                    }
                    EntityDiff::Removed { key, value } => {
                        let _ = writeln!(
                            out,
                            "- {}: {key} ({} {perms_word})",
                            if es { "eliminado" } else { "removed" },
                            value.perms.len()
                        );
                    }
                    EntityDiff::Changed { key, changes } => {
                        if let [Change::ChannelMoved { old_path, new_path }] = changes.as_slice() {
                            let _ = writeln!(
                                out,
                                "~ {}: {old_path} -> {new_path}",
                                if es { "movido" } else { "moved" }
                            );
                        } else {
                            let _ = writeln!(
                                out,
                                "~ {}: {key}",
                                if es { "cambiado" } else { "changed" }
                            );
                            for c in changes {
                                out.push_str("    - ");
                                push_change_line(&mut out, c, es);
                                out.push('\n');
                            }
                        }
                    }
                }
            }
        }

        // Grupos (server y canal comparten forma).
        let group_sections = [
            (
                if es {
                    "Grupos de servidor:"
                } else {
                    "Server groups:"
                },
                &self.server_groups,
            ),
            (
                if es {
                    "Grupos de canal:"
                } else {
                    "Channel groups:"
                },
                &self.channel_groups,
            ),
        ];
        for (header, section) in group_sections {
            if section.is_empty() {
                continue;
            }
            out.push_str(header);
            out.push('\n');
            for e in section {
                match e {
                    EntityDiff::Added { key, value } => {
                        let _ = writeln!(
                            out,
                            "+ {}: {key} ({})",
                            if es { "creado" } else { "created" },
                            group_suffix(value, es)
                        );
                    }
                    EntityDiff::Removed { key, value } => {
                        let _ = writeln!(
                            out,
                            "- {}: {key} ({})",
                            if es { "eliminado" } else { "removed" },
                            group_suffix(value, es)
                        );
                    }
                    EntityDiff::Changed { key, changes } => {
                        let _ =
                            writeln!(out, "~ {}: {key}", if es { "cambiado" } else { "changed" });
                        for c in changes {
                            out.push_str("    - ");
                            push_change_line(&mut out, c, es);
                            out.push('\n');
                        }
                    }
                }
            }
        }

        // Asignaciones de grupo de canal.
        if !self.assignments.is_empty() {
            out.push_str(if es {
                "Asignaciones:\n"
            } else {
                "Assignments:\n"
            });
            let added = self.assignments.added.iter().map(|c| {
                (
                    "+",
                    if es {
                        "asignación añadida"
                    } else {
                        "assignment added"
                    },
                    c,
                )
            });
            let removed = self.assignments.removed.iter().map(|c| {
                (
                    "-",
                    if es {
                        "asignación eliminada"
                    } else {
                        "assignment removed"
                    },
                    c,
                )
            });
            for (prefix, verb, c) in added.chain(removed) {
                let _ = writeln!(
                    out,
                    "{prefix} {verb}: {}: cgid {}{} -> cldbid {}{}",
                    c.channel_path,
                    c.cgid,
                    opt_paren(&c.group_name),
                    c.cldbid,
                    opt_paren(&c.nickname),
                );
            }
        }

        // Permisos directos de cliente (nivel 2).
        if !self.client_perms.is_empty() {
            out.push_str(if es {
                "Permisos de cliente:\n"
            } else {
                "Client perms:\n"
            });
            let perms_word = if es { "permisos" } else { "perms" };
            for e in &self.client_perms {
                match e {
                    EntityDiff::Added { key, value } => {
                        let _ = writeln!(
                            out,
                            "+ {}: {key}{} ({} {perms_word})",
                            if es { "creado" } else { "created" },
                            opt_nickname(&value.nickname),
                            value.perms.len()
                        );
                    }
                    EntityDiff::Removed { key, value } => {
                        let _ = writeln!(
                            out,
                            "- {}: {key}{} ({} {perms_word})",
                            if es { "eliminado" } else { "removed" },
                            opt_nickname(&value.nickname),
                            value.perms.len()
                        );
                    }
                    EntityDiff::Changed { key, changes } => {
                        let _ =
                            writeln!(out, "~ {}: {key}", if es { "cambiado" } else { "changed" });
                        for c in changes {
                            out.push_str("    - ");
                            push_change_line(&mut out, c, es);
                            out.push('\n');
                        }
                    }
                }
            }
        }

        // Permisos cliente-en-canal (nivel 5).
        if !self.channel_client_perms.is_empty() {
            out.push_str(if es {
                "Permisos cliente-en-canal:\n"
            } else {
                "Channel-client perms:\n"
            });
            let perms_word = if es { "permisos" } else { "perms" };
            for e in &self.channel_client_perms {
                let display = match e {
                    EntityDiff::Added { key, value } | EntityDiff::Removed { key, value } => {
                        format!(
                            "{} ({} {perms_word})",
                            entity_pair_display(key),
                            value.perms.len()
                        )
                    }
                    EntityDiff::Changed { key, changes } => {
                        format!("{} ({} cambios)", entity_pair_display(key), changes.len())
                    }
                };
                let verb = match e {
                    EntityDiff::Added { .. } => {
                        if es {
                            "creado"
                        } else {
                            "created"
                        }
                    }
                    EntityDiff::Removed { .. } => {
                        if es {
                            "eliminado"
                        } else {
                            "removed"
                        }
                    }
                    EntityDiff::Changed { .. } => {
                        if es {
                            "cambiado"
                        } else {
                            "changed"
                        }
                    }
                };
                let sign = match e {
                    EntityDiff::Added { .. } => '+',
                    EntityDiff::Removed { .. } => '-',
                    EntityDiff::Changed { .. } => '~',
                };
                let _ = writeln!(out, "{sign} {verb}: {display}");
                if let EntityDiff::Changed { changes, .. } = e {
                    for c in changes {
                        out.push_str("    - ");
                        push_change_line(&mut out, c, es);
                        out.push('\n');
                    }
                }
            }
        }

        out
    }
}

// ------------------------------------------------------------- rutas ------

/// Ruta canónica de un canal en la captura: `Padre/Hijo/Nombre` (raíz = solo
/// su nombre; misma convención que `resolve::ChannelRef::Path`). El `/` no se
/// escapa: un nombre con `/` produce rutas ambiguas (limitación v1 del doc
/// del módulo). Ciclo de padres o cid ausente → `None` con nota en el log:
/// quien diffea salta esas filas como inconsistentes.
pub fn channel_path(snapshot: &Snapshot, cid: u32) -> Option<String> {
    let by_cid: BTreeMap<u32, &ChannelSnapshot> =
        snapshot.channels.iter().map(|c| (c.cid, c)).collect();
    let mut parts: Vec<&str> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cur = cid;
    loop {
        if !seen.insert(cur) {
            tracing::warn!(cid, cur, "channel parent cycle in snapshot; row skipped");
            return None;
        }
        let ch = by_cid.get(&cur)?;
        parts.push(ch.name.as_str());
        match ch.parent {
            None => break,
            Some(p) => cur = p,
        }
    }
    parts.reverse();
    Some(parts.join("/"))
}

/// Último segmento de una ruta (nombre hoja).
fn leaf_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Ruta del padre (`None` para canales de raíz).
fn parent_of(path: &str) -> Option<String> {
    path.rsplit_once('/').map(|(parent, _)| parent.to_owned())
}

// --------------------------------------------------------------- diff -----

/// Compara dos capturas (tarea 3.2). Ver reglas de emparejamiento y
/// determinismo en el doc del módulo. Nomut ni `before` ni `after`.
pub fn diff(before: &Snapshot, after: &Snapshot) -> SnapshotDiff {
    if before.schema_version != after.schema_version {
        tracing::warn!(
            before = before.schema_version,
            after = after.schema_version,
            "diffing snapshots with different schema_version"
        );
    }
    SnapshotDiff {
        server: diff_server_settings(&before.server, &after.server),
        channels: diff_channels(before, after),
        server_groups: diff_groups(&before.server_groups, &after.server_groups),
        channel_groups: diff_groups(&before.channel_groups, &after.channel_groups),
        assignments: diff_assignments(before, after),
        client_perms: diff_client_perms(before, after),
        channel_client_perms: diff_channel_client_perms(before, after),
    }
}

/// Mapa de ajustes del servidor: `properties` FILTRADAS a la lista blanca
/// editable ([`crate::validate::SERVER_EDIT_KEYS`]; comparación EXACTA,
/// case-sensitive, de la clave tal cual está almacenada) con `name`/`welcome`
/// puestos por ENCIMA (las claves compuestas ganan: los campos tipados son
/// la verdad).
///
/// El filtro existe porque `properties` también trae claves CALCULADAS por
/// el servidor que NO son ajustes (`virtualserver_clientsonline`,
/// `virtualserver_channelsonline`, `virtualserver_created`, uptime…): si se
/// difearan, el planner las convertiría en `SetServerSetting` y el restore
/// fallaría al primer `serveredit` (hallazgo live 3.4, que recortaba estos
/// contadores a mano antes de planificar).
fn server_setting_map(s: &ServerInfo) -> BTreeMap<String, String> {
    let mut m: BTreeMap<String, String> = s
        .properties
        .iter()
        .filter(|(key, _)| crate::validate::SERVER_EDIT_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    m.insert("virtualserver_name".to_owned(), s.name.clone());
    m.insert("virtualserver_welcomemessage".to_owned(), s.welcome.clone());
    m
}

fn diff_server_settings(before: &ServerInfo, after: &ServerInfo) -> Vec<SettingChange> {
    let mb = server_setting_map(before);
    let ma = server_setting_map(after);
    let mut out = Vec::new();
    for key in mb.keys().chain(ma.keys()).collect::<BTreeSet<_>>() {
        let (old, new) = (mb.get(key), ma.get(key));
        if old == new {
            continue;
        }
        out.push(SettingChange {
            key: key.clone(),
            old: old.cloned(),
            new: new.cloned(),
        });
    }
    out // BTreeSet ⇒ ya ordenado por clave
}

/// Resultado de [`pair_entities`]: `(pares, solo_before, solo_after)` con
/// `(clave, entidad)` en los sobrantes y `(clave, before, after)` en pares.
type EntityGroups<'a, T> = (
    Vec<(String, &'a T, &'a T)>,
    Vec<(String, &'a T)>,
    Vec<(String, &'a T)>,
);

/// Empareja entidades por clave estable; dentro de una clave con duplicados
/// se empareja por orden de id (determinista). Devuelve
/// `(pares, solo_before, solo_after)`, todo ordenado por clave.
fn pair_entities<'a, T>(
    before: impl IntoIterator<Item = (String, u32, &'a T)>,
    after: impl IntoIterator<Item = (String, u32, &'a T)>,
) -> EntityGroups<'a, T> {
    // Agrupar por clave; dentro de una clave, orden por id (determinista).
    fn group_by_key<'x, T: 'x>(
        iter: impl IntoIterator<Item = (String, u32, &'x T)>,
    ) -> BTreeMap<String, Vec<(u32, &'x T)>> {
        let mut m: BTreeMap<String, Vec<(u32, &T)>> = BTreeMap::new();
        for (key, id, t) in iter {
            m.entry(key).or_default().push((id, t));
        }
        for v in m.values_mut() {
            v.sort_by_key(|(id, _)| *id);
        }
        m
    }
    let mb = group_by_key(before);
    let ma = group_by_key(after);

    let mut pairs = Vec::new();
    let mut only_before = Vec::new();
    let mut only_after = Vec::new();
    let keys: BTreeSet<&String> = mb.keys().chain(ma.keys()).collect();
    for key in keys {
        let empty: Vec<(u32, &T)> = Vec::new();
        let b = mb.get(key).unwrap_or(&empty);
        let a = ma.get(key).unwrap_or(&empty);
        let n = b.len().min(a.len());
        for ((_, tb), (_, ta)) in b[..n].iter().zip(a[..n].iter()) {
            pairs.push(((*key).clone(), *tb, *ta));
        }
        for &(_, t) in &b[n..] {
            only_before.push(((*key).clone(), t));
        }
        for &(_, t) in &a[n..] {
            only_after.push(((*key).clone(), t));
        }
    }
    (pairs, only_before, only_after)
}

/// Filas de canal con su ruta (las de ruta rota —ciclo/ancestro ausente— se
/// saltan con warn desde [`channel_path`]).
fn channel_rows(snap: &Snapshot) -> Vec<(String, u32, &ChannelSnapshot)> {
    snap.channels
        .iter()
        .filter_map(|c| channel_path(snap, c.cid).map(|p| (p, c.cid, c)))
        .collect()
}

fn diff_channels(before: &Snapshot, after: &Snapshot) -> Vec<EntityDiff<ChannelData>> {
    let (pairs, mut removed_left, mut added_left) =
        pair_entities(channel_rows(before), channel_rows(after));

    let mut out: Vec<EntityDiff<ChannelData>> = pairs
        .iter()
        .filter_map(|(key, b, a)| {
            let changes = diff_channel(b, a);
            (!changes.is_empty()).then(|| EntityDiff::Changed {
                key: key.clone(),
                changes,
            })
        })
        .collect();

    // Detección de movimientos sobre los sobrantes: mismo nombre hoja +
    // props/permisos idénticos → una sola entidad `Changed` con ChannelMoved.
    // added_left ya viene ordenado por ruta ⇒ el primer candidato es el de
    // ruta menor (emparejamiento determinista).
    removed_left.sort_by(|a, b| a.0.cmp(&b.0));
    for (old_path, b_ch) in &removed_left {
        let leaf = leaf_of(old_path);
        let found = added_left
            .iter()
            .position(|(p, a_ch)| leaf_of(p) == leaf && channel_movable(b_ch, a_ch));
        match found {
            Some(idx) => {
                let (new_path, _) = added_left.remove(idx);
                out.push(EntityDiff::Changed {
                    key: new_path.clone(),
                    changes: vec![Change::ChannelMoved {
                        old_path: old_path.clone(),
                        new_path,
                    }],
                });
            }
            None => out.push(EntityDiff::Removed {
                key: old_path.clone(),
                value: channel_data(b_ch, old_path),
            }),
        }
    }
    for (path, a_ch) in added_left {
        out.push(EntityDiff::Added {
            key: path.clone(),
            value: channel_data(a_ch, &path),
        });
    }

    sort_entities(&mut out);
    out
}

/// ¿Evidencia de movimiento entre `b` y `a`? Mismo nombre hoja se comprueba
/// fuera; aquí: props idénticas (ignorando `props.name`, que es identidad, y
/// `password`, que siempre es `None` en capturas) y permisos idénticos como
/// mapa normalizado. `order` no cuenta (un traslado suele reordenar hermanos).
fn channel_movable(b: &ChannelSnapshot, a: &ChannelSnapshot) -> bool {
    let mut pb = b.props.clone();
    pb.name = None;
    let mut pa = a.props.clone();
    pa.name = None;
    pb == pa && perms_semantic_eq(&b.perms, &a.perms)
}

fn channel_data(ch: &ChannelSnapshot, path: &str) -> ChannelData {
    ChannelData {
        parent_path: parent_of(path),
        name: ch.name.clone(),
        order: ch.order,
        props: ch.props.clone(),
        perms: ch.perms.clone(),
    }
}

/// Cambios internos de un canal emparejado: props (+ `order`) y permisos.
fn diff_channel(b: &ChannelSnapshot, a: &ChannelSnapshot) -> Vec<Change> {
    let mut changes = channel_props_changes(b, a);
    changes.extend(diff_perms(&b.perms, &a.perms));
    sort_changes(&mut changes);
    changes
}

/// Diff de props de un canal emparejado. `name` NO se difea (es parte de la
/// clave de emparejamiento) ni `password` (siempre `None` en capturas).
/// `order` sí: el planner puede querer reposicionar.
fn channel_props_changes(b: &ChannelSnapshot, a: &ChannelSnapshot) -> Vec<Change> {
    let mut out = Vec::new();
    if b.order != a.order {
        out.push(Change::PropsChanged {
            field: "order".to_owned(),
            old: b.order.map(|o| PropValue::Int(o as i64)),
            new: a.order.map(|o| PropValue::Int(o as i64)),
        });
    }
    let (pb, pa) = (&b.props, &a.props);
    let mut diff_field = |field: &str, old: Option<PropValue>, new: Option<PropValue>| {
        if old != new {
            out.push(Change::PropsChanged {
                field: field.to_owned(),
                old,
                new,
            });
        }
    };
    diff_field(
        "topic",
        pb.topic.clone().map(PropValue::Str),
        pa.topic.clone().map(PropValue::Str),
    );
    diff_field(
        "description",
        pb.description.clone().map(PropValue::Str),
        pa.description.clone().map(PropValue::Str),
    );
    diff_field(
        "codec",
        pb.codec.clone().map(PropValue::Str),
        pa.codec.clone().map(PropValue::Str),
    );
    diff_field(
        "password_set",
        pb.password_set.map(PropValue::Bool),
        pa.password_set.map(PropValue::Bool),
    );
    diff_field(
        "flag_permanent",
        pb.flag_permanent.map(PropValue::Bool),
        pa.flag_permanent.map(PropValue::Bool),
    );
    diff_field(
        "flag_semi_permanent",
        pb.flag_semi_permanent.map(PropValue::Bool),
        pa.flag_semi_permanent.map(PropValue::Bool),
    );
    diff_field(
        "flag_default",
        pb.flag_default.map(PropValue::Bool),
        pa.flag_default.map(PropValue::Bool),
    );
    diff_field(
        "codec_quality",
        pb.codec_quality.map(PropValue::Int),
        pa.codec_quality.map(PropValue::Int),
    );
    diff_field(
        "max_clients",
        pb.max_clients.map(PropValue::Int),
        pa.max_clients.map(PropValue::Int),
    );
    diff_field(
        "max_family_clients",
        pb.max_family_clients.map(PropValue::Int),
        pa.max_family_clients.map(PropValue::Int),
    );
    diff_field(
        "needed_talk_power",
        pb.needed_talk_power.map(PropValue::Int),
        pa.needed_talk_power.map(PropValue::Int),
    );
    out
}

fn diff_groups(before: &[GroupSnapshot], after: &[GroupSnapshot]) -> Vec<EntityDiff<GroupData>> {
    // Emparejamiento por (sección ⇒ tipo, NOMBRE); el id NO participa.
    let (pairs, only_before, only_after) = pair_entities(
        before.iter().map(|g| (g.name.clone(), g.id, g)),
        after.iter().map(|g| (g.name.clone(), g.id, g)),
    );
    let mut out: Vec<EntityDiff<GroupData>> = pairs
        .iter()
        .filter_map(|(key, b, a)| {
            let mut changes = group_type_changes(b, a);
            changes.extend(diff_perms(&b.perms, &a.perms));
            changes.extend(diff_members(&b.members, &a.members));
            sort_changes(&mut changes);
            (!changes.is_empty()).then(|| EntityDiff::Changed {
                key: key.clone(),
                changes,
            })
        })
        .collect();
    for (key, g) in only_before {
        out.push(EntityDiff::Removed {
            key,
            value: group_data(g),
        });
    }
    for (key, g) in only_after {
        out.push(EntityDiff::Added {
            key,
            value: group_data(g),
        });
    }
    sort_entities(&mut out);
    out
}

fn group_type_changes(b: &GroupSnapshot, a: &GroupSnapshot) -> Vec<Change> {
    (b.type_ != a.type_)
        .then(|| Change::PropsChanged {
            field: "type".to_owned(),
            old: b.type_.map(|t| PropValue::Int(i64::from(t))),
            new: a.type_.map(|t| PropValue::Int(i64::from(t))),
        })
        .into_iter()
        .collect()
}

fn group_data(g: &GroupSnapshot) -> GroupData {
    GroupData {
        type_: g.type_,
        perms: g.perms.clone(),
        members: g.members.clone(),
    }
}

/// Miembros como conjunto de `cldbid` (uid/nickname solo para mostrar: un
/// cambio de nickname del mismo cldbid NO se reporta).
fn diff_members(before: &[MemberEntry], after: &[MemberEntry]) -> Vec<Change> {
    let mb: BTreeMap<u32, &MemberEntry> = before.iter().map(|m| (m.cldbid, m)).collect();
    let ma: BTreeMap<u32, &MemberEntry> = after.iter().map(|m| (m.cldbid, m)).collect();
    let mut out = Vec::new();
    for cldbid in mb.keys().chain(ma.keys()).collect::<BTreeSet<_>>() {
        match (mb.get(cldbid), ma.get(cldbid)) {
            (Some(_), Some(_)) => {}
            (Some(m), None) => out.push(Change::MemberRemoved {
                cldbid: *cldbid,
                nickname: m.nickname.clone(),
            }),
            (None, Some(m)) => out.push(Change::MemberAdded {
                cldbid: *cldbid,
                nickname: m.nickname.clone(),
            }),
            (None, None) => {}
        }
    }
    sort_changes(&mut out);
    out
}

fn diff_assignments(before: &Snapshot, after: &Snapshot) -> AssignmentDiff {
    let group_names = group_name_map(before, after);
    let nicknames = nickname_map(before, after);
    // Identidad: (ruta del canal EN SU captura, cgid, cldbid).
    let mut before_set = BTreeSet::new();
    for a in &before.assignments {
        if let Some(path) = channel_path(before, a.cid) {
            before_set.insert((path, a.cgid, a.cldbid));
        }
    }
    let mut after_set = BTreeSet::new();
    for a in &after.assignments {
        if let Some(path) = channel_path(after, a.cid) {
            after_set.insert((path, a.cgid, a.cldbid));
        }
    }
    let build = |set: BTreeSet<(String, u32, u32)>| {
        set.into_iter()
            .map(|(channel_path, cgid, cldbid)| AssignmentChange {
                channel_path,
                cgid,
                group_name: group_names.get(&cgid).cloned(),
                cldbid,
                nickname: nicknames.get(&cldbid).cloned(),
            })
            .collect::<Vec<_>>()
    };
    let removed = build(before_set.difference(&after_set).cloned().collect());
    let added = build(after_set.difference(&before_set).cloned().collect());
    AssignmentDiff { added, removed } // BTreeSet ⇒ ya ordenado por (ruta, cgid, cldbid)
}

/// cgid → nombre (para mostrar): manda `after`; `before` de respaldo.
fn group_name_map(before: &Snapshot, after: &Snapshot) -> BTreeMap<u32, String> {
    let mut m = BTreeMap::new();
    for g in before
        .channel_groups
        .iter()
        .chain(after.channel_groups.iter())
    {
        m.insert(g.id, g.name.clone());
    }
    m
}

/// cldbid → nickname (para mostrar) desde client_perms y miembros de grupos;
/// `after` gana en duplicados.
fn nickname_map(before: &Snapshot, after: &Snapshot) -> BTreeMap<u32, String> {
    let mut m = BTreeMap::new();
    for snap in [before, after] {
        for cp in &snap.client_perms {
            m.insert(cp.cldbid, cp.nickname.clone());
        }
        for g in &snap.server_groups {
            for mem in &g.members {
                m.insert(mem.cldbid, mem.nickname.clone());
            }
        }
    }
    m
}

fn diff_client_perms(before: &Snapshot, after: &Snapshot) -> Vec<EntityDiff<ClientPermsData>> {
    let mb: BTreeMap<u32, &ClientPerms> =
        before.client_perms.iter().map(|c| (c.cldbid, c)).collect();
    let ma: BTreeMap<u32, &ClientPerms> =
        after.client_perms.iter().map(|c| (c.cldbid, c)).collect();
    let mut out = Vec::new();
    for cldbid in mb.keys().chain(ma.keys()).collect::<BTreeSet<_>>() {
        match (mb.get(cldbid), ma.get(cldbid)) {
            (Some(cb), Some(ca)) => {
                let changes = diff_perms(&cb.perms, &ca.perms);
                if !changes.is_empty() {
                    out.push(EntityDiff::Changed {
                        key: cldbid.to_string(),
                        changes,
                    });
                }
            }
            (Some(c), None) => out.push(EntityDiff::Removed {
                key: cldbid.to_string(),
                value: ClientPermsData {
                    nickname: c.nickname.clone(),
                    perms: c.perms.clone(),
                },
            }),
            (None, Some(c)) => out.push(EntityDiff::Added {
                key: cldbid.to_string(),
                value: ClientPermsData {
                    nickname: c.nickname.clone(),
                    perms: c.perms.clone(),
                },
            }),
            (None, None) => {}
        }
    }
    sort_entities(&mut out);
    out
}

fn diff_channel_client_perms(
    before: &Snapshot,
    after: &Snapshot,
) -> Vec<EntityDiff<ChannelClientPermsData>> {
    // cid → ruta EN SU captura (filas con ruta rota se saltan).
    fn keyed_rows(snap: &Snapshot) -> Vec<(String, u32, &ChannelClientPerms)> {
        snap.channel_client_perms
            .iter()
            .filter_map(|c| channel_path(snap, c.cid).map(|p| (p, c.cldbid, c)))
            .collect()
    }
    let mb: BTreeMap<(String, u32), &ChannelClientPerms> = keyed_rows(before)
        .into_iter()
        .map(|(p, cldbid, c)| ((p, cldbid), c))
        .collect();
    let ma: BTreeMap<(String, u32), &ChannelClientPerms> = keyed_rows(after)
        .into_iter()
        .map(|(p, cldbid, c)| ((p, cldbid), c))
        .collect();
    let mut out = Vec::new();
    for key in mb.keys().chain(ma.keys()).collect::<BTreeSet<_>>() {
        let display_key = format!("{}#{}", key.0, key.1);
        match (mb.get(key), ma.get(key)) {
            (Some(cb), Some(ca)) => {
                let changes = diff_perms(&cb.perms, &ca.perms);
                if !changes.is_empty() {
                    out.push(EntityDiff::Changed {
                        key: display_key,
                        changes,
                    });
                }
            }
            (Some(c), None) => out.push(EntityDiff::Removed {
                key: display_key,
                value: ChannelClientPermsData {
                    cldbid: c.cldbid,
                    perms: c.perms.clone(),
                },
            }),
            (None, Some(c)) => out.push(EntityDiff::Added {
                key: display_key,
                value: ChannelClientPermsData {
                    cldbid: c.cldbid,
                    perms: c.perms.clone(),
                },
            }),
            (None, None) => {}
        }
    }
    sort_entities(&mut out);
    out
}

// ------------------------------------------------------- permisos (mapa) --

/// Mapa nombre normalizado → entrada. Si hubiese duplicados tras normalizar
/// (patológico), gana el de clave semántica menor: resultado independiente
/// del orden de la vec de entrada.
fn perm_map(perms: &[PermEntry]) -> BTreeMap<String, &PermEntry> {
    let mut sorted: Vec<&PermEntry> = perms.iter().collect();
    sorted.sort_by(|a, b| {
        Catalog::normalize(&a.name)
            .cmp(&Catalog::normalize(&b.name))
            .then_with(|| semantic_key(a).cmp(&semantic_key(b)))
    });
    sorted
        .into_iter()
        .map(|e| (Catalog::normalize(&e.name), e))
        .collect()
}

/// Firma semántica de una entrada: lo que el diff considera (el `id`
/// informativo NO participa).
fn semantic_key(e: &PermEntry) -> (i64, bool, bool, String, Option<u32>) {
    (e.value.raw(), e.negated, e.skip, e.name.clone(), e.id)
}

fn entry_semantic_eq(a: &PermEntry, b: &PermEntry) -> bool {
    a.value == b.value && a.negated == b.negated && a.skip == b.skip
}

/// ¿Mismo conjunto de permisos (como mapa normalizado-semántico)?
fn perms_semantic_eq(before: &[PermEntry], after: &[PermEntry]) -> bool {
    let kb: BTreeMap<String, (i64, bool, bool)> = perm_map(before)
        .into_iter()
        .map(|(k, e)| (k, (e.value.raw(), e.negated, e.skip)))
        .collect();
    let ka: BTreeMap<String, (i64, bool, bool)> = perm_map(after)
        .into_iter()
        .map(|(k, e)| (k, (e.value.raw(), e.negated, e.skip)))
        .collect();
    kb == ka
}

/// Diff de permisos como MAPA por nombre normalizado: altas, bajas y cambios
/// de value/negated/skip. Salida ordenada por nombre.
fn diff_perms(before: &[PermEntry], after: &[PermEntry]) -> Vec<Change> {
    let mb = perm_map(before);
    let ma = perm_map(after);
    let mut out = Vec::new();
    for name in mb.keys().chain(ma.keys()).collect::<BTreeSet<_>>() {
        match (mb.get(name), ma.get(name)) {
            (Some(e), None) => out.push(Change::PermRemoved {
                name: name.clone(),
                entry: (*e).clone(),
            }),
            (None, Some(e)) => out.push(Change::PermAdded {
                name: name.clone(),
                entry: (*e).clone(),
            }),
            (Some(eb), Some(ea)) if !entry_semantic_eq(eb, ea) => out.push(Change::PermChanged {
                name: name.clone(),
                old: (*eb).clone(),
                new: (*ea).clone(),
            }),
            _ => {}
        }
    }
    sort_changes(&mut out);
    out
}

// ------------------------------------------------------- orden estable ----

/// Rango de una entidad en su sección: altas → cambios → bajas (y clave).
fn entity_rank<T>(e: &EntityDiff<T>) -> u8 {
    match e {
        EntityDiff::Added { .. } => 0,
        EntityDiff::Changed { .. } => 1,
        EntityDiff::Removed { .. } => 2,
    }
}

fn entity_key<T>(e: &EntityDiff<T>) -> &String {
    match e {
        EntityDiff::Added { key, .. }
        | EntityDiff::Removed { key, .. }
        | EntityDiff::Changed { key, .. } => key,
    }
}

fn sort_entities<T>(v: &mut [EntityDiff<T>]) {
    v.sort_by(|a, b| {
        entity_rank(a)
            .cmp(&entity_rank(b))
            .then_with(|| entity_key(a).cmp(entity_key(b)))
    });
}

/// Rango y clave secundaria de un cambio interno (determinismo del doc).
fn change_sort_key(c: &Change) -> (u8, String, u32) {
    match c {
        Change::PropsChanged { field, .. } => (0, field.clone(), 0),
        Change::ChannelMoved { new_path, .. } => (1, new_path.clone(), 0),
        Change::PermAdded { name, .. } => (2, name.clone(), 0),
        Change::PermChanged { name, .. } => (3, name.clone(), 0),
        Change::PermRemoved { name, .. } => (4, name.clone(), 0),
        Change::MemberAdded { cldbid, .. } => (5, String::new(), *cldbid),
        Change::MemberRemoved { cldbid, .. } => (6, String::new(), *cldbid),
    }
}

fn sort_changes(v: &mut [Change]) {
    v.sort_by_key(change_sort_key);
}

// ------------------------------------------------------------- render -----

/// Línea de detalle para un [`Change`] (sin `\n` final; `es` = etiquetas ES).
fn push_change_line(out: &mut String, c: &Change, es: bool) {
    match c {
        Change::PropsChanged { field, old, new } => {
            let _ = write!(
                out,
                "{field}: {} -> {}",
                prop_str(old, es),
                prop_str(new, es)
            );
        }
        Change::ChannelMoved { old_path, new_path } => {
            let _ = write!(
                out,
                "{}: {old_path} -> {new_path}",
                if es { "movido" } else { "moved" }
            );
        }
        Change::PermAdded { name, entry } => {
            let _ = write!(
                out,
                "{} {}",
                if es { "permiso añadido" } else { "perm added" },
                perm_str(name, entry, es)
            );
        }
        Change::PermRemoved { name, entry } => {
            let _ = write!(
                out,
                "{} {}",
                if es {
                    "permiso eliminado"
                } else {
                    "perm removed"
                },
                perm_str(name, entry, es)
            );
        }
        Change::PermChanged { name, old, new } => {
            let _ = write!(
                out,
                "{} {name}: {} -> {}",
                if es {
                    "permiso cambiado"
                } else {
                    "perm changed"
                },
                perm_str(name, old, es),
                perm_str(name, new, es)
            );
        }
        Change::MemberAdded { cldbid, nickname } => {
            let _ = write!(
                out,
                "{} {cldbid} ({nickname})",
                if es {
                    "miembro añadido"
                } else {
                    "member added"
                }
            );
        }
        Change::MemberRemoved { cldbid, nickname } => {
            let _ = write!(
                out,
                "{} {cldbid} ({nickname})",
                if es {
                    "miembro eliminado"
                } else {
                    "member removed"
                }
            );
        }
    }
}

/// `name=value` con flags (` (negado)` / ` (skip)`) para el render.
fn perm_str(name: &str, e: &PermEntry, es: bool) -> String {
    let mut s = format!("{name}={}", value_str(e.value));
    if e.negated {
        s.push_str(if es { " (negado)" } else { " (negated)" });
    }
    if e.skip {
        s.push_str(" (skip)");
    }
    s
}

fn value_str(v: PermValue) -> String {
    match v {
        PermValue::Bool(true) => "true".to_owned(),
        PermValue::Bool(false) => "false".to_owned(),
        PermValue::Int(i) => i.to_string(),
    }
}

/// Valor de [`PropValue`] para el render; `None` → `(unset)`/`(sin valor)`.
fn prop_str(v: &Option<PropValue>, es: bool) -> String {
    match v {
        None => (if es { "(sin valor)" } else { "(unset)" }).to_owned(),
        Some(PropValue::Bool(b)) => b.to_string(),
        Some(PropValue::Int(i)) => i.to_string(),
        Some(PropValue::Str(s)) => format!("\"{s}\""),
    }
}

/// `(nombre)` si hay, cadena vacía si no (render de asignaciones).
fn opt_paren(s: &Option<String>) -> String {
    s.as_ref().map(|n| format!(" ({n})")).unwrap_or_default()
}

/// `(nickname)` si no es vacío (render de client perms).
fn opt_nickname(n: &str) -> String {
    if n.is_empty() {
        String::new()
    } else {
        format!(" ({n})")
    }
}

/// Clave compuesta `"{ruta}#{cldbid}"` → `"ruta #cldbid"` (render).
fn entity_pair_display(key: &str) -> String {
    match key.rsplit_once('#') {
        Some((path, cldbid)) => format!("{path} #{cldbid}"),
        None => key.to_owned(),
    }
}

/// `(type N, P permisos, M miembros)` para el render de grupos.
fn group_suffix(g: &GroupData, es: bool) -> String {
    let mut parts = Vec::new();
    if let Some(t) = g.type_ {
        parts.push(format!("type {t}"));
    }
    parts.push(format!(
        "{} {}",
        g.perms.len(),
        if es { "permisos" } else { "perms" }
    ));
    parts.push(format!(
        "{} {}",
        g.members.len(),
        if es { "miembros" } else { "members" }
    ));
    parts.join(", ")
}

/// `N (desglose)` o solo `N` si la sección está vacía (summary compacto).
fn section_count(total: usize, breakdown: &str) -> String {
    if breakdown.is_empty() {
        total.to_string()
    } else {
        format!("{total} ({breakdown})")
    }
}

/// Desglose added/changed/removed (omitimos los ceros) para [`SnapshotDiff::summary`].
fn entity_kinds<T>(v: &[EntityDiff<T>]) -> String {
    let (a, c, r) = v.iter().fold((0usize, 0, 0), |(a, c, r), e| match e {
        EntityDiff::Added { .. } => (a + 1, c, r),
        EntityDiff::Changed { .. } => (a, c + 1, r),
        EntityDiff::Removed { .. } => (a, c, r + 1),
    });
    let mut parts = Vec::new();
    if a > 0 {
        parts.push(format!("added={a}"));
    }
    if c > 0 {
        parts.push(format!("changed={c}"));
    }
    if r > 0 {
        parts.push(format!("removed={r}"));
    }
    parts.join(", ")
}

fn assignment_kinds(d: &AssignmentDiff) -> String {
    let mut parts = Vec::new();
    if !d.added.is_empty() {
        parts.push(format!("added={}", d.added.len()));
    }
    if !d.removed.is_empty() {
        parts.push(format!("removed={}", d.removed.len()));
    }
    parts.join(", ")
}

// -------------------------------------------------------------- tests -----

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::ChannelGroupAssignment;

    // ---- siembra ----

    fn entry(name: &str, value: PermValue) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value,
            negated: false,
            skip: false,
        }
    }

    fn pi(name: &str, v: i64) -> PermEntry {
        entry(name, PermValue::Int(v))
    }

    fn pb(name: &str, v: bool) -> PermEntry {
        entry(name, PermValue::Bool(v))
    }

    fn entry_ex(name: &str, value: PermValue, negated: bool, skip: bool) -> PermEntry {
        PermEntry {
            negated,
            skip,
            ..entry(name, value)
        }
    }

    fn member(cldbid: u32, nickname: &str) -> MemberEntry {
        MemberEntry {
            cldbid,
            uid: None,
            nickname: nickname.to_owned(),
        }
    }

    fn ch(
        cid: u32,
        parent: Option<u32>,
        order: Option<u64>,
        name: &str,
        topic: Option<&str>,
        perms: Vec<PermEntry>,
    ) -> ChannelSnapshot {
        ChannelSnapshot {
            cid,
            parent,
            order,
            name: name.to_owned(),
            props: ChannelProps {
                flag_permanent: Some(true),
                topic: topic.map(str::to_owned),
                ..ChannelProps::default()
            },
            perms,
        }
    }

    fn grp(
        id: u32,
        name: &str,
        type_: Option<u32>,
        perms: Vec<PermEntry>,
        members: Vec<MemberEntry>,
    ) -> GroupSnapshot {
        GroupSnapshot {
            id,
            name: name.to_owned(),
            type_,
            perms,
            members,
        }
    }

    /// Captura mínima determinista (captured_at = 0; sin entidades).
    fn base() -> Snapshot {
        Snapshot {
            schema_version: Snapshot::SCHEMA_VERSION,
            captured_at: 0,
            // Fase 5 §A: ámbito de captura (None = completa, histórico).
            scope: None,
            server: ServerInfo {
                version: "1.5.6".to_owned(),
                platform: "Linux".to_owned(),
                name: "Servidor Test".to_owned(),
                welcome: "Hola".to_owned(),
                properties: BTreeMap::from([(
                    "virtualserver_maxclients".to_owned(),
                    "32".to_owned(),
                )]),
            },
            channels: Vec::new(),
            server_groups: Vec::new(),
            channel_groups: Vec::new(),
            assignments: Vec::new(),
            client_perms: Vec::new(),
            channel_client_perms: Vec::new(),
        }
    }

    /// Revuelve TODAS las vecs (nivel superior e internas): el diff debe dar
    /// igual pese al orden de entrada (doc «Determinismo»).
    fn scramble(s: &mut Snapshot) {
        s.channels.reverse();
        for c in &mut s.channels {
            c.perms.reverse();
        }
        s.server_groups.reverse();
        for g in &mut s.server_groups {
            g.perms.reverse();
            g.members.reverse();
        }
        s.channel_groups.reverse();
        for g in &mut s.channel_groups {
            g.perms.reverse();
        }
        s.assignments.reverse();
        s.client_perms.reverse();
        for c in &mut s.client_perms {
            c.perms.reverse();
        }
        s.channel_client_perms.reverse();
        for c in &mut s.channel_client_perms {
            c.perms.reverse();
        }
    }

    // ---- idénticas ----

    #[test]
    fn identical_snapshots_are_empty() {
        let s = base();
        let d = diff(&s, &s.clone());
        assert!(d.is_empty());
        assert_eq!(d.summary(), "no changes");
        assert!(d.render(Lang::En).contains("no changes"));
        assert_eq!(d.render(Lang::Es), "sin cambios\n");
    }

    // ---- canal creado / borrado ----

    #[test]
    fn channel_created_is_added_with_path() {
        let mut before = base();
        before.channels = vec![ch(10, None, Some(0), "Lobby", None, vec![])];
        let mut after = base();
        after.channels = vec![
            ch(10, None, Some(0), "Lobby", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Juegos",
                None,
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
        ];
        let d = diff(&before, &after);
        assert!(!d.is_empty());
        assert_eq!(
            d.channels,
            vec![EntityDiff::Added {
                key: "Lobby/Juegos".to_owned(),
                value: ChannelData {
                    parent_path: Some("Lobby".to_owned()),
                    name: "Juegos".to_owned(),
                    order: None,
                    props: after.channels[1].props.clone(),
                    perms: vec![pi("i_channel_needed_talk_power", 10)],
                },
            }]
        );
    }

    #[test]
    fn channel_deleted_is_removed_with_path_and_full_data() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, Some(0), "Lobby", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Viejo",
                None,
                vec![pi("i_channel_needed_subscribe_power", 5)],
            ),
        ];
        let after = base();
        let d = diff(&before, &after);
        // El árbol entero baja: raíz ("Lobby", padre None) e hijo; la ruta
        // del padre ordena antes que la del hijo (sort canónico).
        assert_eq!(d.channels.len(), 2);
        assert!(matches!(&d.channels[0], EntityDiff::Removed { key, .. } if key == "Lobby"));
        assert_eq!(
            d.channels[1],
            EntityDiff::Removed {
                key: "Lobby/Viejo".to_owned(),
                value: ChannelData {
                    parent_path: Some("Lobby".to_owned()),
                    name: "Viejo".to_owned(),
                    order: None,
                    props: before.channels[1].props.clone(),
                    perms: vec![pi("i_channel_needed_subscribe_power", 5)],
                },
            }
        );
    }

    // ---- renombrar: remove + add (limitación v1 documentada) ----

    #[test]
    fn channel_rename_is_removed_plus_added() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Sala 1",
                None,
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
        ];
        let mut after = base();
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(
                12,
                Some(10),
                None,
                "Sala 2",
                None,
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
        ];
        let d = diff(&before, &after);
        // Orden canónico: Added(0) antes que Removed(2).
        assert_eq!(
            d.channels,
            vec![
                EntityDiff::Added {
                    key: "Lobby/Sala 2".to_owned(),
                    value: ChannelData {
                        parent_path: Some("Lobby".to_owned()),
                        name: "Sala 2".to_owned(),
                        order: None,
                        props: after.channels[1].props.clone(),
                        perms: vec![pi("i_channel_needed_talk_power", 10)],
                    },
                },
                EntityDiff::Removed {
                    key: "Lobby/Sala 1".to_owned(),
                    value: ChannelData {
                        parent_path: Some("Lobby".to_owned()),
                        name: "Sala 1".to_owned(),
                        order: None,
                        props: before.channels[1].props.clone(),
                        perms: vec![pi("i_channel_needed_talk_power", 10)],
                    },
                },
            ]
        );
        // Ningún ChannelMoved: el nombre hoja cambió.
        assert!(
            d.channels
                .iter()
                .all(|e| matches!(e, EntityDiff::Added { .. } | EntityDiff::Removed { .. }))
        );
    }

    // ---- mover: mismo nombre hoja + props/permisos idénticos ----

    #[test]
    fn channel_move_same_name_same_state_is_channel_moved() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(20, None, None, "Juegos", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Sala 1",
                Some("x"),
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
        ];
        let mut after = base();
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(20, None, None, "Juegos", None, vec![]),
            // Otra cid (recreación) y otro orden entre hermanos: no importa.
            ch(
                30,
                Some(20),
                Some(1),
                "Sala 1",
                Some("x"),
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
        ];
        let d = diff(&before, &after);
        assert_eq!(
            d.channels,
            vec![EntityDiff::Changed {
                key: "Juegos/Sala 1".to_owned(),
                changes: vec![Change::ChannelMoved {
                    old_path: "Lobby/Sala 1".to_owned(),
                    new_path: "Juegos/Sala 1".to_owned(),
                }],
            }]
        );
    }

    #[test]
    fn channel_move_with_changed_perms_falls_back_to_remove_add() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(20, None, None, "Juegos", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Sala 3",
                Some("t"),
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
        ];
        let mut after = base();
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(20, None, None, "Juegos", None, vec![]),
            ch(
                31,
                Some(20),
                None,
                "Sala 3",
                Some("otro"),
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
        ];
        let d = diff(&before, &after);
        // El topic cambió: NO hay evidencia de movimiento puro → remove+add.
        assert_eq!(d.channels.len(), 2);
        assert!(
            d.channels
                .iter()
                .all(|e| matches!(e, EntityDiff::Added { .. } | EntityDiff::Removed { .. }))
        );
        // Orden canónico: Added(0) antes que Removed(2).
        let EntityDiff::Added { key: added_key, .. } = &d.channels[0] else {
            panic!("se esperaba Added");
        };
        let EntityDiff::Removed {
            key: removed_key, ..
        } = &d.channels[1]
        else {
            panic!("se esperaba Removed");
        };
        assert_eq!(added_key, "Juegos/Sala 3");
        assert_eq!(removed_key, "Lobby/Sala 3");
    }

    // ---- props de canal ----

    #[test]
    fn channel_props_topic_and_order_change() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(11, Some(10), Some(0), "Sala 1", Some("a"), vec![]),
        ];
        let mut after = base();
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(11, Some(10), Some(1), "Sala 1", Some("b"), vec![]),
        ];
        let d = diff(&before, &after);
        assert_eq!(d.channels.len(), 1);
        let EntityDiff::Changed { key, changes } = &d.channels[0] else {
            panic!("se esperaba Changed, {:?}", d.channels[0]);
        };
        assert_eq!(key, "Lobby/Sala 1");
        // Rango interno: props por nombre de campo ("order" < "topic").
        assert_eq!(
            changes,
            &vec![
                Change::PropsChanged {
                    field: "order".to_owned(),
                    old: Some(PropValue::Int(0)),
                    new: Some(PropValue::Int(1)),
                },
                Change::PropsChanged {
                    field: "topic".to_owned(),
                    old: Some(PropValue::Str("a".to_owned())),
                    new: Some(PropValue::Str("b".to_owned())),
                },
            ]
        );
        assert_eq!(
            d.summary(),
            "server settings=0; channels=1 (changed=1); server groups=0; channel groups=0; assignments=0; client perms=0; channel-client perms=0"
        );
    }

    // ---- permisos de canal: alta/baja/cambio de valor/negación ----

    #[test]
    fn channel_perms_added_removed_changed_value_and_negated() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Sala 1",
                None,
                vec![
                    pi("i_channel_needed_talk_power", 10),
                    entry_ex(
                        "i_channel_needed_modify_power",
                        PermValue::Bool(true),
                        false,
                        false,
                    ),
                    pi("i_channel_needed_subscribe_power", 5),
                ],
            ),
        ];
        let mut after = base();
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Sala 1",
                None,
                vec![
                    pi("i_channel_needed_talk_power", 20),
                    entry_ex(
                        "i_channel_needed_modify_power",
                        PermValue::Bool(true),
                        true,
                        false,
                    ),
                    pi("i_channel_needed_delete_power", 30),
                ],
            ),
        ];
        let d = diff(&before, &after);
        let EntityDiff::Changed { key, changes } = &d.channels[0] else {
            panic!("se esperaba Changed");
        };
        assert_eq!(key, "Lobby/Sala 1");
        // Orden estable: added(2) < changed(3) < removed(4); changed por nombre.
        assert_eq!(
            changes,
            &vec![
                Change::PermAdded {
                    name: "i_channel_needed_delete_power".to_owned(),
                    entry: pi("i_channel_needed_delete_power", 30),
                },
                Change::PermChanged {
                    name: "i_channel_needed_modify_power".to_owned(),
                    old: entry_ex(
                        "i_channel_needed_modify_power",
                        PermValue::Bool(true),
                        false,
                        false
                    ),
                    new: entry_ex(
                        "i_channel_needed_modify_power",
                        PermValue::Bool(true),
                        true,
                        false
                    ),
                },
                Change::PermChanged {
                    name: "i_channel_needed_talk_power".to_owned(),
                    old: pi("i_channel_needed_talk_power", 10),
                    new: pi("i_channel_needed_talk_power", 20),
                },
                Change::PermRemoved {
                    name: "i_channel_needed_subscribe_power".to_owned(),
                    entry: pi("i_channel_needed_subscribe_power", 5),
                },
            ]
        );
    }

    // ---- grupos de servidor ----

    #[test]
    fn server_group_created_with_perms_is_added() {
        let before = base();
        let mut after = base();
        after.server_groups = vec![grp(
            30,
            "VIP",
            Some(1),
            vec![pb("b_playlist_create", true), pi("i_client_talk_power", 25)],
            vec![],
        )];
        let d = diff(&before, &after);
        assert_eq!(
            d.server_groups,
            vec![EntityDiff::Added {
                key: "VIP".to_owned(),
                value: GroupData {
                    type_: Some(1),
                    perms: vec![pb("b_playlist_create", true), pi("i_client_talk_power", 25)],
                    members: vec![],
                },
            }]
        );
    }

    #[test]
    fn server_group_deleted_is_removed() {
        let mut before = base();
        before.server_groups = vec![grp(
            30,
            "VIP",
            Some(1),
            vec![pb("b_playlist_create", true)],
            vec![],
        )];
        let after = base();
        let d = diff(&before, &after);
        assert_eq!(
            d.server_groups,
            vec![EntityDiff::Removed {
                key: "VIP".to_owned(),
                value: GroupData {
                    type_: Some(1),
                    perms: vec![pb("b_playlist_create", true)],
                    members: vec![],
                },
            }]
        );
    }

    #[test]
    fn server_group_same_name_different_sgid_matches_with_perm_changes() {
        let mut before = base();
        before.server_groups = vec![grp(
            20,
            "VIP",
            Some(1),
            vec![pb("b_playlist_create", true), pi("i_client_talk_power", 25)],
            vec![],
        )];
        let mut after = base();
        // sgid DISTINTO (99): el emparejamiento lo ignora a propósito.
        after.server_groups = vec![grp(
            99,
            "VIP",
            Some(1),
            vec![pb("b_playlist_create", true), pi("i_client_talk_power", 30)],
            vec![],
        )];
        let d = diff(&before, &after);
        assert_eq!(
            d.server_groups,
            vec![EntityDiff::Changed {
                key: "VIP".to_owned(),
                changes: vec![Change::PermChanged {
                    name: "i_client_talk_power".to_owned(),
                    old: pi("i_client_talk_power", 25),
                    new: pi("i_client_talk_power", 30),
                }],
            }]
        );
    }

    // ---- mismo nombre, tipo de grupo distinto: secciones independientes ----

    #[test]
    fn same_name_different_group_kind_is_not_matched() {
        let mut before = base();
        before.server_groups = vec![grp(
            10,
            "Plantilla",
            Some(0),
            vec![pb("b_group_is_permanent", true)],
            vec![],
        )];
        before.channel_groups = vec![grp(
            30,
            "Plantilla",
            Some(1),
            vec![pi("i_client_talk_power", 20)],
            vec![],
        )];
        let mut after = base();
        after.server_groups = vec![grp(
            10,
            "Plantilla",
            Some(0),
            vec![pb("b_group_is_permanent", true)],
            vec![],
        )];
        // Sólo el grupo de CANAL cambia (aunque el nombre coincide con el de
        // servidor): cada sección empareja por su lado.
        after.channel_groups = vec![grp(
            31,
            "Plantilla",
            Some(1),
            vec![pi("i_client_talk_power", 25)],
            vec![],
        )];
        let d = diff(&before, &after);
        assert!(d.server_groups.is_empty());
        assert_eq!(
            d.channel_groups,
            vec![EntityDiff::Changed {
                key: "Plantilla".to_owned(),
                changes: vec![Change::PermChanged {
                    name: "i_client_talk_power".to_owned(),
                    old: pi("i_client_talk_power", 20),
                    new: pi("i_client_talk_power", 25),
                }],
            }]
        );
    }

    // ---- miembros ----

    #[test]
    fn group_members_added_and_removed() {
        let mut before = base();
        before.server_groups = vec![grp(
            20,
            "VIP",
            Some(1),
            vec![],
            vec![member(2, "Alicia"), member(3, "Bob")],
        )];
        let mut after = base();
        after.server_groups = vec![grp(
            20,
            "VIP",
            Some(1),
            vec![],
            vec![member(2, "Alicia"), member(4, "Carlos")],
        )];
        let d = diff(&before, &after);
        let EntityDiff::Changed { key, changes } = &d.server_groups[0] else {
            panic!("se esperaba Changed");
        };
        assert_eq!(key, "VIP");
        // Orden estable: added(5) antes que removed(6).
        assert_eq!(
            changes,
            &vec![
                Change::MemberAdded {
                    cldbid: 4,
                    nickname: "Carlos".to_owned(),
                },
                Change::MemberRemoved {
                    cldbid: 3,
                    nickname: "Bob".to_owned(),
                },
            ]
        );
    }

    // ---- asignaciones (cid mapeado vía ruta de CADA captura) ----

    #[test]
    fn assignments_added_and_removed_with_path_mapping() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(11, Some(10), None, "Sala 1", None, vec![]),
        ];
        before.channel_groups = vec![grp(21, "Anfitrión", Some(1), vec![], vec![])];
        before.assignments = vec![
            ChannelGroupAssignment {
                cid: 11,
                cgid: 21,
                cldbid: 2,
            },
            ChannelGroupAssignment {
                cid: 11,
                cgid: 21,
                cldbid: 3,
            },
        ];
        before.client_perms = vec![ClientPerms {
            cldbid: 3,
            nickname: "Bob".to_owned(),
            perms: vec![pb("b_video_screen", true)],
        }];
        let mut after = base();
        // El canal se RECREA (otro cid) pero la ruta coincide: el par mapea.
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(30, Some(10), None, "Sala 1", None, vec![]),
        ];
        after.channel_groups = before.channel_groups.clone();
        after.assignments = vec![
            ChannelGroupAssignment {
                cid: 30,
                cgid: 21,
                cldbid: 2,
            },
            ChannelGroupAssignment {
                cid: 30,
                cgid: 21,
                cldbid: 4,
            },
        ];
        after.client_perms = vec![ClientPerms {
            cldbid: 4,
            nickname: "Carlos".to_owned(),
            perms: vec![pb("b_video_screen", true)],
        }];
        let d = diff(&before, &after);
        assert_eq!(d.assignments.removed.len(), 1);
        assert_eq!(d.assignments.added.len(), 1);
        let removed = &d.assignments.removed[0];
        assert_eq!(removed.channel_path, "Lobby/Sala 1");
        assert_eq!(removed.cgid, 21);
        assert_eq!(removed.cldbid, 3);
        assert_eq!(removed.group_name.as_deref(), Some("Anfitrión"));
        assert_eq!(removed.nickname.as_deref(), Some("Bob"));
        let added = &d.assignments.added[0];
        assert_eq!(added.channel_path, "Lobby/Sala 1");
        assert_eq!(added.cldbid, 4);
        assert_eq!(added.nickname.as_deref(), Some("Carlos"));
    }

    // ---- permisos de cliente (nivel 2) ----

    #[test]
    fn client_perms_change_is_detected_by_cldbid() {
        let mut before = base();
        before.client_perms = vec![ClientPerms {
            cldbid: 2,
            nickname: "Alicia".to_owned(),
            perms: vec![pb("b_video_screen", true)],
        }];
        let mut after = base();
        after.client_perms = vec![ClientPerms {
            cldbid: 2,
            nickname: "Alicia".to_owned(),
            perms: vec![
                pb("b_video_screen", true),
                pb("b_client_ignore_antiflood", true),
            ],
        }];
        let d = diff(&before, &after);
        assert_eq!(
            d.client_perms,
            vec![EntityDiff::Changed {
                key: "2".to_owned(),
                changes: vec![Change::PermAdded {
                    name: "b_client_ignore_antiflood".to_owned(),
                    entry: pb("b_client_ignore_antiflood", true),
                }],
            }]
        );
    }

    // ---- permisos cliente-en-canal (nivel 5) ----

    #[test]
    fn channel_client_perms_change_with_cid_remap() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(11, Some(10), None, "Sala 1", None, vec![]),
        ];
        before.channel_client_perms = vec![crate::snapshot::ChannelClientPerms {
            cid: 11,
            cldbid: 2,
            perms: vec![pi("i_client_talk_power", 30)],
        }];
        let mut after = base();
        after.channels = before.channels.clone();
        after.channel_client_perms = vec![
            crate::snapshot::ChannelClientPerms {
                cid: 11,
                cldbid: 2,
                perms: vec![pi("i_client_talk_power", 35)],
            },
            crate::snapshot::ChannelClientPerms {
                cid: 11,
                cldbid: 4,
                perms: vec![pi("i_client_talk_power", 50)],
            },
        ];
        let d = diff(&before, &after);
        assert_eq!(d.channel_client_perms.len(), 2);
        // Orden canónico: Added(0) antes que Changed(1).
        assert_eq!(
            d.channel_client_perms[0],
            EntityDiff::Added {
                key: "Lobby/Sala 1#4".to_owned(),
                value: ChannelClientPermsData {
                    cldbid: 4,
                    perms: vec![pi("i_client_talk_power", 50)],
                },
            }
        );
        assert_eq!(
            d.channel_client_perms[1],
            EntityDiff::Changed {
                key: "Lobby/Sala 1#2".to_owned(),
                changes: vec![Change::PermChanged {
                    name: "i_client_talk_power".to_owned(),
                    old: pi("i_client_talk_power", 30),
                    new: pi("i_client_talk_power", 35),
                }],
            }
        );
    }

    // ---- ajustes del servidor ----

    #[test]
    fn server_settings_view_counters_are_not_settings() {
        // Contadores CALCULADOS de la vista y claves no editables: aunque
        // difieran entre capturas, el diff de ajustes debe quedar VACÍO
        // (serveredit no puede fijarlos; un plan que los lleve falla).
        let mut before = base();
        before.server.properties = BTreeMap::from([
            ("virtualserver_clientsonline".to_owned(), "3".to_owned()),
            ("virtualserver_channelsonline".to_owned(), "7".to_owned()),
            ("virtualserver_created".to_owned(), "1700000000".to_owned()),
        ]);
        let mut after = base();
        after.server.properties = BTreeMap::from([
            ("virtualserver_clientsonline".to_owned(), "1".to_owned()),
            ("virtualserver_channelsonline".to_owned(), "5".to_owned()),
            ("virtualserver_created".to_owned(), "1600000000".to_owned()),
        ]);
        let d = diff(&before, &after);
        assert!(d.server.is_empty(), "got: {:?}", d.server);
    }

    #[test]
    fn server_settings_name_change_is_a_single_setting_change() {
        // Diferir SOLO en virtualserver_name (los contadores cambian a la
        // vez, como en una captura viva): exactamente UN SettingChange.
        let mut before = base();
        before.server.properties = BTreeMap::from([
            ("virtualserver_clientsonline".to_owned(), "3".to_owned()),
            ("virtualserver_maxclients".to_owned(), "32".to_owned()),
        ]);
        let mut after = before.clone();
        after.server.name = "Otro Nombre".to_owned();
        after
            .server
            .properties
            .insert("virtualserver_clientsonline".to_owned(), "4".to_owned());
        let d = diff(&before, &after);
        assert_eq!(
            d.server,
            vec![SettingChange {
                key: "virtualserver_name".to_owned(),
                old: Some("Servidor Test".to_owned()),
                new: Some("Otro Nombre".to_owned()),
            }]
        );
    }

    #[test]
    fn server_settings_name_welcome_and_property_changes() {
        let before = base();
        let mut after = base();
        after.server.name = "Otro Nombre".to_owned();
        after.server.welcome = "Adiós".to_owned();
        after.server.properties = BTreeMap::from([
            (
                "virtualserver_hostmessage".to_owned(),
                "bienvenido".to_owned(),
            ),
            ("virtualserver_maxclients".to_owned(), "64".to_owned()),
        ]);
        let d = diff(&before, &after);
        // Orden por clave (BTreeSet).
        assert_eq!(
            d.server,
            vec![
                SettingChange {
                    key: "virtualserver_hostmessage".to_owned(),
                    old: None,
                    new: Some("bienvenido".to_owned()),
                },
                SettingChange {
                    key: "virtualserver_maxclients".to_owned(),
                    old: Some("32".to_owned()),
                    new: Some("64".to_owned()),
                },
                SettingChange {
                    key: "virtualserver_name".to_owned(),
                    old: Some("Servidor Test".to_owned()),
                    new: Some("Otro Nombre".to_owned()),
                },
                SettingChange {
                    key: "virtualserver_welcomemessage".to_owned(),
                    old: Some("Hola".to_owned()),
                    new: Some("Adiós".to_owned()),
                },
            ]
        );
        assert!(!d.is_empty());
    }

    #[test]
    fn server_settings_default_servergroup_wire_spelling_is_diffed() {
        // La grafía del cable REAL (TeaSpeak, tal como la emite
        // `LiveServerApi::server_info`): SIN el segundo guión bajo. Si la
        // lista blanca `SERVER_EDIT_KEYS` sólo tuviera la grafía TS3-docs
        // (`virtualserver_default_server_group`), el filtro de
        // `server_setting_map` la descartaría y los restores jamás
        // restaurarían el grupo por defecto.
        let mut before = base();
        before.server.properties = BTreeMap::from([
            ("virtualserver_maxclients".to_owned(), "32".to_owned()),
            (
                "virtualserver_default_servergroup".to_owned(),
                "11".to_owned(),
            ),
        ]);
        let mut after = before.clone();
        after.server.properties.insert(
            "virtualserver_default_servergroup".to_owned(),
            "6".to_owned(),
        );
        let d = diff(&before, &after);
        assert_eq!(
            d.server,
            vec![SettingChange {
                key: "virtualserver_default_servergroup".to_owned(),
                old: Some("11".to_owned()),
                new: Some("6".to_owned()),
            }]
        );
    }

    // ---- determinismo ----

    #[test]
    fn diff_is_deterministic_regardless_of_input_order() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Sala 1",
                Some("x"),
                vec![pi("b_zz", 2), pi("a_y", 1)],
            ),
        ];
        before.server_groups = vec![grp(
            20,
            "VIP",
            Some(1),
            vec![pi("b_zz", 2), pi("a_y", 1)],
            vec![member(5, "Eve"), member(3, "Bob"), member(4, "Carlos")],
        )];
        before.channel_groups = vec![grp(21, "Anfitrión", Some(1), vec![pi("a_y", 1)], vec![])];
        before.assignments = vec![
            ChannelGroupAssignment {
                cid: 11,
                cgid: 21,
                cldbid: 9,
            },
            ChannelGroupAssignment {
                cid: 11,
                cgid: 21,
                cldbid: 7,
            },
        ];
        before.client_perms = vec![ClientPerms {
            cldbid: 2,
            nickname: "Alicia".to_owned(),
            perms: vec![pi("b_zz", 2), pi("a_y", 1)],
        }];
        before.channel_client_perms = vec![crate::snapshot::ChannelClientPerms {
            cid: 11,
            cldbid: 2,
            perms: vec![pi("a_y", 1)],
        }];

        let mut after = before.clone();
        after.server.name = "Otro".to_owned();
        after.channels[1].perms = vec![pi("a_y", 1), pi("b_zz", 9)];
        after.server_groups[0].perms = vec![pi("a_y", 1)];
        after.server_groups[0].members = vec![member(5, "Eve"), member(4, "Carlos")];
        after.assignments = vec![ChannelGroupAssignment {
            cid: 11,
            cgid: 21,
            cldbid: 7,
        }];
        after.client_perms[0].perms = vec![pi("a_y", 1)];
        after.channel_client_perms[0].perms = vec![pi("a_y", 2)];

        let d1 = diff(&before, &after);
        assert!(!d1.is_empty(), "el diff de prueba no puede ser vacío");

        // Misma semántica, distinto ORDEN de entrada en todas las vecs.
        let mut before_r = before.clone();
        scramble(&mut before_r);
        let mut after_r = after.clone();
        scramble(&mut after_r);
        let d2 = diff(&before_r, &after_r);
        assert_eq!(d1, d2, "el diff no debe depender del orden de entrada");

        // Y dos pasadas sobre la misma entrada, obviamente iguales.
        assert_eq!(d1, diff(&before, &after));
    }

    // ---- render EN/ES ----

    #[test]
    fn render_en_and_es_contain_names_paths_and_values() {
        let mut before = base();
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(20, None, None, "Juegos", None, vec![]),
            ch(
                11,
                Some(10),
                None,
                "Sala 1",
                None,
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
            ch(12, Some(10), None, "Viejo", None, vec![]),
        ];
        before.server_groups = vec![grp(20, "VIP", Some(1), vec![], vec![member(2, "Alicia")])];
        before.channel_groups = vec![grp(5, "Anfitrión", Some(1), vec![], vec![])];
        before.client_perms = vec![ClientPerms {
            cldbid: 4,
            nickname: "Carlos".to_owned(),
            perms: vec![pb("b_video_screen", true)],
        }];

        let mut after = base();
        after.server.name = "Nuevo Nombre".to_owned();
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(20, None, None, "Juegos", None, vec![]),
            // Movido: mismo nombre hoja, mismo estado.
            ch(
                30,
                Some(20),
                None,
                "Sala 1",
                None,
                vec![pi("i_channel_needed_talk_power", 10)],
            ),
            // Creado.
            ch(21, Some(10), None, "Juegos", None, vec![]),
            // Borrado: "Lobby/Viejo".
        ];
        after.server_groups = vec![grp(
            20,
            "VIP",
            Some(1),
            vec![],
            vec![member(2, "Alicia"), member(4, "Carlos")],
        )];
        after.channel_groups = before.channel_groups.clone();
        after.assignments = vec![ChannelGroupAssignment {
            cid: 21,
            cgid: 5,
            cldbid: 4,
        }];
        after.client_perms = vec![ClientPerms {
            cldbid: 4,
            nickname: "Carlos".to_owned(),
            perms: vec![
                pb("b_video_screen", true),
                pb("b_client_ignore_antiflood", true),
            ],
        }];

        let d = diff(&before, &after);
        let en = d.render(Lang::En);
        for needle in [
            "Server settings:",
            "virtualserver_name: Servidor Test -> Nuevo Nombre",
            "Channels:",
            "created: Lobby/Juegos",
            "removed: Lobby/Viejo",
            "moved: Lobby/Sala 1 -> Juegos/Sala 1",
            "Server groups:",
            "member added 4 (Carlos)",
            "Assignments:",
            "assignment added: Lobby/Juegos: cgid 5 (Anfitrión) -> cldbid 4 (Carlos)",
            "Client perms:",
            "perm added b_client_ignore_antiflood=true",
        ] {
            assert!(en.contains(needle), "render EN sin «{needle}»:\n{en}");
        }
        assert!(!en.contains("no changes"));

        let es = d.render(Lang::Es);
        for needle in [
            "Ajustes del servidor:",
            "creado: Lobby/Juegos",
            "eliminado: Lobby/Viejo",
            "movido: Lobby/Sala 1 -> Juegos/Sala 1",
            "miembro añadido 4 (Carlos)",
            "asignación añadida: Lobby/Juegos: cgid 5 (Anfitrión) -> cldbid 4 (Carlos)",
            "permiso añadido b_client_ignore_antiflood=true",
        ] {
            assert!(es.contains(needle), "render ES sin «{needle}»:\n{es}");
        }
    }

    // ---- summary: cuentas por sección ----

    #[test]
    fn summary_counts_match_section_lengths() {
        let mut before = base();
        before.server.properties =
            BTreeMap::from([("virtualserver_maxclients".to_owned(), "32".to_owned())]);
        before.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(12, Some(10), None, "Viejo", None, vec![]),
        ];
        before.server_groups = vec![grp(
            20,
            "VIP",
            Some(1),
            vec![pi("i_client_talk_power", 25)],
            vec![],
        )];
        before.assignments = vec![
            ChannelGroupAssignment {
                cid: 12,
                cgid: 5,
                cldbid: 3,
            },
            ChannelGroupAssignment {
                cid: 12,
                cgid: 5,
                cldbid: 4,
            },
        ];
        before.channel_groups = vec![grp(5, "Anfitrión", Some(1), vec![], vec![])];

        let mut after = base();
        after.server.properties =
            BTreeMap::from([("virtualserver_maxclients".to_owned(), "64".to_owned())]);
        after.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(11, Some(10), None, "Nuevo", None, vec![]),
        ];
        after.server_groups = vec![grp(
            20,
            "VIP",
            Some(1),
            vec![pi("i_client_talk_power", 30)],
            vec![],
        )];
        after.channel_groups = before.channel_groups.clone();
        after.assignments = vec![ChannelGroupAssignment {
            cid: 11,
            cgid: 5,
            cldbid: 3,
        }];

        let d = diff(&before, &after);
        assert_eq!(d.server.len(), 1);
        assert_eq!(d.channels.len(), 2); // removed "Lobby/Viejo" + added "Lobby/Nuevo"
        assert_eq!(d.server_groups.len(), 1);
        // El canal cambió de ruta (Viejo → Nuevo): las asignaciones que lo
        // referenciaban salen como removed (ambas) y queda added la que
        // apunta a la ruta nueva (mapeada vía channel_path de cada captura).
        assert_eq!(d.assignments.added.len(), 1);
        assert_eq!(d.assignments.removed.len(), 2);

        let s = d.summary();
        for expected in [
            format!("server settings={}", d.server.len()),
            format!("channels={} ", d.channels.len()),
            format!("server groups={}", d.server_groups.len()),
            "channel groups=0".to_owned(),
            format!(
                "assignments={} (added={}, removed={})",
                d.assignments.added.len() + d.assignments.removed.len(),
                d.assignments.added.len(),
                d.assignments.removed.len()
            ),
            "client perms=0".to_owned(),
            "channel-client perms=0".to_owned(),
            "channels=2 (added=1, removed=1)".to_owned(),
        ] {
            assert!(s.contains(&expected), "summary sin «{expected}»: {s}");
        }
    }

    // ---- channel_path: rutas, ciclos y cid ausentes ----

    #[test]
    fn channel_path_walks_parents_and_rejects_cycles() {
        let mut s = base();
        s.channels = vec![
            ch(10, None, None, "Lobby", None, vec![]),
            ch(11, Some(10), None, "Sala 1", None, vec![]),
            ch(30, Some(31), None, "A", None, vec![]),
            ch(31, Some(30), None, "B", None, vec![]),
            ch(40, Some(99), None, "Huérfano", None, vec![]),
        ];
        assert_eq!(channel_path(&s, 10).as_deref(), Some("Lobby"));
        assert_eq!(channel_path(&s, 11).as_deref(), Some("Lobby/Sala 1"));
        assert_eq!(channel_path(&s, 30), None, "ciclo de padres → None");
        assert_eq!(channel_path(&s, 40), None, "padre ausente → None");
        assert_eq!(channel_path(&s, 999), None, "cid inexistente → None");
    }
}
