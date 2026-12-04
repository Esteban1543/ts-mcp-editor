//! Herramientas de seguridad (tarea 5.5): `snapshot_create/list/diff/restore`,
//! `template_list`, `template_apply` y `audit_query`.
//!
//! Patrón (ver `tools/mod.rs`): cada `#[tool]` se añade DENTRO de este
//! bloque; el router `security_tools` ya está cableado en la composición.
//!
//! # Estructura (el mismo split cores/wrappers de 5.2/5.3)
//!
//! * **Cores** (`pub(crate)`, testables offline con `FakeServer`): capturan,
//!   difean, planifican y escriben ficheros; devuelven datos o
//!   `(ChangePlan, preview)`.
//! * **Wrappers** (`#[tool]`): resuelven el [`ToolCtx`], llaman al core y —
//!   sólo las destructivas — ejecutan con [`execute_with_audit`]:
//!   PRE-snapshot automático ANTES de tocar nada y ejecución INMEDIATA (sin
//!   token de confirmación: el flujo 3.5 se retiró). **NADA destructivo se
//!   ejecuta en los cores**: los guards estáticos (G1–G5) se superfician en
//!   la CONSTRUCCIÓN del plan — ANTES de ejecutar o de escribir pre-snapshot
//!   alguno (requisito del brief de 5.5, conservado).
//!
//! # Disco
//!
//! * Snapshots: `<data>/profiles/<p>/snapshots/` — `<unix-millis>-<seq>.json`
//!   (manuales) y `auto-<unix-millis>-<seq>.json` (pre-snapshots automáticos
//!   del executor y de las ops simples destructivas; el `-<seq>` por proceso
//!   evita colisiones en el mismo milisegundo, MINOR-4). Escritura ATÓMICA
//!   (tmp oculto + rename); la REGLA de contraseñas de 3.1 (el valor nunca
//!   viaja, sólo `password_set`) se conserva.
//! * Plantillas custom: `<data>/templates/*.toml`; las tres incluidas
//!   (`gamer`, `clan`, `social`) van EMBEBIDAS en el binario con
//!   `include_str!` (funcionan sin ficheros externos).
//! * Auditoría: lectura del `audit.jsonl` ACTIVO del perfil (los rotados
//!   `audit-<n>.jsonl` no se consultan; los eventos ya están redactados en
//!   disco por 3.6).
//!
//! # Restore: el flujo completo (D21)
//!
//! `snapshot_restore {snapshot}`: carga el snapshot objetivo → captura el
//! CURRENT vivo → `diff(current, objetivo)` →
//! [`bed_core::planner::plan_from_diff`] con los guards del perfil → si un
//! guard estático (G1/G2) bloquea, error VISIBLE antes de ejecutar o de
//! escribir pre-snapshot alguno → si no, [`execute_with_audit`] ejecuta con
//! pre-snapshot automático y nota bilingüe de irre recuperables. Ambos modos
//! de plantilla (merge y exact) van por el MISMO camino (uniforme y más
//! seguro que aplicar merge directo).
//!
//! # v2 T1/T2 — restore de un objetivo PARCIAL
//!
//! Cuando el objetivo es un parcial (`scope: "minimal:<op>"`, los
//! `auto-*.json` de las ops destructivas en modo minimal), el flujo cambia
//! en DOS puntos medidos (report-v2 §5.2: ~234 s → 1-4 comandos por
//! captura):
//!
//! * el CURRENT del diff es la REBANADA actual
//!   ([`bed_core::snapshot::capture_restore_slice`]) en vez del servidor
//!   entero (~466 comandos): el diff de un parcial sólo mira su rebanada y
//!   el plan sale IGUAL (fidelidad ya probada);
//! * la ejecución pasa por [`execute_partial_restore`] (réplica local del
//!   camino genérico de `changes.rs`, que no sabe llevar el scope) para que
//!   el pre-snapshot del [`bed_core::executor::Executor`] sea TAMBIÉN la
//!   rebanada ([`Executor::apply_scoped`]) — el «undo del undo» sólo
//!   necesita esa rebanada.
//!
//! T2 (4.2): la advertencia del restore parcial NO es la genérica del full
//! («todo lo creado después se BORRA», FALSA aquí): dice que restaura SOLO
//! la rebanada capturada (con su scope legible) y que no toca nada ajeno;
//! el preview y el resultado llevan el campo `"scope"`.
//!
//! # v2 T3 — diff con lados PARCIALES (4.3)
//!
//! [`snapshot_diff_core`] levanta la rebanada del lado parcial sobre el
//! lado full ([`bed_core::snapshot::restore_target`]) ANTES de difear: sin
//! eso, las secciones vacías del parcial se leen como «borrado masivo»
//! (artefacto del caso C de `docs/perf/v2/fidelidad.md`). Ambos parciales:
//! mismo scope → diff directo (la rebanada en dos momentos); scopes
//! DISTINTOS → diff directo + warning explícito («no interpretable como
//! estado del servidor»).

use std::collections::VecDeque;
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bed_core::audit::{AuditOutcome, now_unix};
use bed_core::catalog::Lang;
use bed_core::diff::{EntityDiff, diff as diff_snapshots};
use bed_core::executor::Executor;
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::live::LiveServerApi;
use bed_core::planner::{ChangePlan, plan_from_diff};
use bed_core::snapshot::{Snapshot, SnapshotSource, capture};
use bed_core::templates::{Template, TemplateMode};

use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{Json, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::data;
use crate::server::{BotServer, ConnectedProfile};
use crate::tools::changes::{
    DestructiveOutput, DestructiveRequest, EXECUTED_NOTE, PendingOp, audit_event,
    execute_with_audit, fresh_snapshot_path, non_empty_name,
};
use crate::tools::lenient::lenient_opt_bool;
use crate::tools::{ToolCtx, ToolError};

// ---------------------------------------------------------------------------
// Plantillas embebidas + constantes
// ---------------------------------------------------------------------------

/// Las tres plantillas INCLUIDAS con el producto (`data/templates/*.toml`,
/// tarea 3.7), compiladas DENTRO del binario: `template_plan` funciona sin
/// ficheros externos. La ruta relativa sube 4 niveles desde este archivo
/// (`crates/bot-edicion/src/tools/`) hasta la raíz del proyecto — misma
/// convención que `bed-core/src/templates.rs` con 3.
const EMBEDDED_TEMPLATES: [(&str, &str); 3] = [
    (
        "gamer",
        include_str!("../../../../data/templates/gamer.toml"),
    ),
    ("clan", include_str!("../../../../data/templates/clan.toml")),
    (
        "social",
        include_str!("../../../../data/templates/social.toml"),
    ),
];

/// Valor `limit` por defecto de `audit_query`.
const AUDIT_QUERY_DEFAULT_LIMIT: u32 = 50;

/// Tope de `limit` de `audit_query`.
const AUDIT_QUERY_MAX_LIMIT: u32 = 500;

/// Advertencia bilingüe de `snapshot_restore` (los irre recuperables
/// documentados — riesgo 7 del plan; la nota de estado la añade
/// [`execute_with_audit`]).
pub(crate) const RESTORE_WARNING: &str = "DESTRUCTIVE restore: the server goes BACK to the \
     snapshot — everything created after it (channels, groups, permissions, members, \
     assignments) is DELETED, except the default channel and its subtree (G1). Channel \
     passwords are NOT captured — a channel that had one is restored WITHOUT it until you \
     set it again; numeric ids, icons/files and clients deleted after the snapshot are NOT \
     recoverable. / Español: restauración DESTRUCTIVA: el servidor VUELVE al snapshot — \
     todo lo creado después (canales, grupos, permisos, miembros, asignaciones) se BORRA, \
     salvo el canal por defecto y su subtree (G1). Las contraseñas de canal NO se capturan \
     — un canal que tenía una se restaura SIN ella hasta que la fijes de nuevo; los ids \
     numéricos, iconos/archivos y clientes borrados tras el snapshot NO son recuperables.";

/// Advertencia bilingüe de `template_apply` (ambos modos ejecutan por el
/// mismo camino).
pub(crate) const TEMPLATE_WARNING: &str = "DESTRUCTIVE template apply: merge NEVER deletes \
     existing entities (it adds/overlays the template's); exact DELETES everything the \
     template does not define, except the default channel and its subtree (G1). Channel \
     passwords from the template are write-only; numeric ids, icons/files are not \
     preserved across re-creation. / Español: aplicación DESTRUCTIVA de plantilla: merge \
     JAMÁS borra entidades existentes (añade/superpone las de la plantilla); exact BORRA \
     todo lo que la plantilla no defina, salvo el canal por defecto y su subtree (G1). Las \
     contraseñas de canal de la plantilla son de solo-escritura; los ids numéricos, \
     iconos/archivos no se conservan al recrear.";

/// EN: warning for restoring a PARTIAL target (v2 T2 / 4.2). The generic
/// [`RESTORE_WARNING`] text ("everything created after it is DELETED") is
/// FALSE for a partial: its plan only touches the captured slice. This says
/// exactly that, naming the readable scope. Limitation included: slice
/// semantics cannot DELETE, so re-created entities are not removed by the
/// "undo of the undo" (re-run the original operation or restore a FULL
/// snapshot instead).
/// ES: advertencia al restaurar un objetivo PARCIAL (v2 T2 / 4.2). El texto
/// genérico de [`RESTORE_WARNING`] («todo lo creado después se BORRA») es
/// FALSO para un parcial: su plan sólo toca la rebanada capturada. Esto lo
/// dice exactamente, nombrando el scope legible. Limitación incluida: la
/// semántica de rebanada no sabe BORRAR, así que el «undo del undo» no
/// quita las entidades recreadas (repite la operación original o restaura
/// un snapshot FULL).
fn partial_restore_warning(scope_label: &str) -> String {
    format!(
        "DESTRUCTIVE but SLICE-ONLY restore: the target is a PARTIAL pre-snapshot (scope \
         \"{scope_label}\"), so this restore reverts ONLY the captured slice — nothing \
         outside the slice is created, deleted or changed. The undo note also changes: a \
         slice cannot DELETE, so what this restore re-creates stays re-created; to undo \
         that, re-run the original operation or restore a FULL snapshot. Channel passwords \
         are never captured. / Español: restauración DESTRUCTIVA pero SOLO-REBANADA: el \
         objetivo es un pre-snapshot PARCIAL (ámbito \"{scope_label}\"), así que este \
         restore revierte SOLO la rebanada capturada — nada ajeno a la rebanada se crea, \
         se borra ni se cambia. La nota del undo también cambia: una rebanada no sabe \
         BORRAR, así que lo que este restore recrea queda recreado; para deshacerlo, \
         repite la operación original o restaura un snapshot FULL. Las contraseñas de \
         canal jamás se capturan."
    )
}

/// EN: note appended to `snapshot_diff` when ONE side is partial and gets
/// lifted over the other (v2 T3 / 4.3): the diff then shows ONLY that
/// slice, and the reader must know it.
/// ES: nota que se añade a `snapshot_diff` cuando UN lado es parcial y se
/// levanta sobre el otro (v2 T3 / 4.3): el diff muestra entonces SOLO esa
/// rebanada, y quien lo lea debe saberlo.
fn lifted_side_note(side_en: &str, side_es: &str, label: &str) -> String {
    format!(
        "the {side_en} side is a PARTIAL snapshot (scope \"{label}\") and was lifted over the \
         other side: this diff shows ONLY its slice, not the whole server / el lado \
         {side_es} es un snapshot PARCIAL (ámbito \"{label}\") y se levantó sobre el otro \
         lado: este diff muestra SOLO su rebanada, no el servidor entero"
    )
}

/// EN: warning when BOTH sides of a diff are partial with DIFFERENT scopes
/// (v2 T3 / 4.3): the comparison is between two different slices and says
/// nothing about the server's state.
/// ES: advertencia cuando AMBOS lados de un diff son parciales con ámbitos
/// DISTINTOS (v2 T3 / 4.3): la comparación es entre dos rebanadas distintas
/// y no dice nada del estado del servidor.
fn mismatched_slices_warning(before: &str, after: &str) -> String {
    format!(
        "diff between DIFFERENT slices: the before side is partial (scope \"{before}\") and \
         the after side is partial (scope \"{after}\") — this is NOT interpretable as the \
         server's state; diff each one against a FULL snapshot (or the live state) instead \
         / diff entre rebanadas distintas: el lado antes es parcial (ámbito \"{before}\") y \
         el lado después es parcial (ámbito \"{after}\") — NO es interpretable como el \
         estado del servidor; difea cada uno contra un snapshot FULL (o el estado vivo)"
    )
}

// ---------------------------------------------------------------------------
// Errores: conversiones a ToolError (visibles, bilingües)
// ---------------------------------------------------------------------------

impl From<bed_core::planner::PlanError> for ToolError {
    fn from(error: bed_core::planner::PlanError) -> Self {
        ToolError::new(format!(
            "{error} / Spanish: el plan fue RECHAZADO al construirlo (guard estático G1–G5 o \
             diff inconsistente): el motivo está arriba; ajusta el snapshot o la plantilla y \
             vuelve a intentarlo — NO se emitió ningún token"
        ))
    }
}

impl From<bed_core::templates::TemplateError> for ToolError {
    fn from(error: bed_core::templates::TemplateError) -> Self {
        ToolError::new(format!(
            "{error} / Spanish: la plantilla no se pudo cargar o su plan fue rechazado: \
             revisa el mensaje de arriba (sintaxis con línea, permiso desconocido con \
             sugerencia, conflicto de merge o guard)"
        ))
    }
}

// ---------------------------------------------------------------------------
// Helpers locales
// ---------------------------------------------------------------------------

/// Idioma de los renders (`"en"` | `"es"`; ausente = `"en"`).
fn parse_lang(raw: Option<&str>) -> Result<Lang, ToolError> {
    match raw.unwrap_or("en") {
        "en" => Ok(Lang::En),
        "es" => Ok(Lang::Es),
        other => Err(ToolError::new(format!(
            "lang must be \"en\" or \"es\" (got {other:?}) / Spanish: lang debe ser \"en\" o \
             \"es\" (recibí {other:?})"
        ))),
    }
}

/// Etiqueta de modo de plantilla (salidas JSON).
fn mode_label(mode: TemplateMode) -> &'static str {
    match mode {
        TemplateMode::Merge => "merge",
        TemplateMode::Exact => "exact",
    }
}

/// Escritura ATÓMICA (tmp oculto + rename en el MISMO directorio — el rename
/// es atómico en el mismo filesystem): un snapshot jamás queda a medias por
/// espacio/crash. Copia local del helper privado de `bed-core/executor.rs`
/// (la usan aquí y `tools/changes.rs` para el pre-snapshot automático).
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "snapshot path has no file name",
        )
    })?;
    let tmp = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    let result = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Clave de orden de un fichero de snapshot: los millis del nombre
/// (`[auto-]<millis>[-<seq>].json`; el `-<seq>` por proceso lo añade
/// `fresh_snapshot_path` desde MINOR-4). `None` si el nombre no parsea. El
/// `seq` se IGNORA aquí: el millis manda y los nombres del mismo millis
/// desempatan alfabéticamente (mayor `seq` = creado después = primero en
/// el listado DESC).
pub(crate) fn millis_of_name(name: &str) -> Option<u128> {
    let stem = name.strip_suffix(".json")?;
    let digits = stem.strip_prefix("auto-").unwrap_or(stem);
    digits.split('-').next()?.parse().ok()
}

/// Referencia de snapshot VÁLIDA como nombre de fichero: sin separadores de
/// ruta, sin ocultos y con extensión `.json` (la herramienta sólo escribe
/// `[auto-]<millis>[-<seq>].json`; evita travesías de directorio).
fn validate_snapshot_name(name: &str) -> Result<(), ToolError> {
    if name.starts_with('.') || name.contains(['/', '\\']) || !name.ends_with(".json") {
        return Err(ToolError::new(format!(
            "invalid snapshot reference {name:?}: use a file name from snapshot_list \
             (\"[auto-]<millis>[-<seq>].json\") or \"latest\" / Spanish: \
             referencia de snapshot inválida {name:?}: usa un nombre de fichero de \
             snapshot_list o \"latest\""
        )));
    }
    Ok(())
}

/// Carga un snapshot del directorio: `"latest"` = el de clave (millis)
/// mayor. Devuelve (snapshot, nombre del fichero usado).
fn load_snapshot(snapshots_dir: &Path, reference: &str) -> Result<(Snapshot, String), ToolError> {
    let reference = reference.trim();
    if reference == "latest" {
        let listing = snapshot_list_core(snapshots_dir)?;
        let Some(latest) = listing.snapshots.first() else {
            return Err(ToolError::new(format!(
                "no snapshots in {} yet / Spanish: aún no hay snapshots en {}: llama a \
                 snapshot_create primero",
                snapshots_dir.display(),
                snapshots_dir.display()
            )));
        };
        let name = latest.name.clone();
        return load_snapshot_file(snapshots_dir, &name);
    }
    load_snapshot_file(snapshots_dir, reference)
}

/// Carga un fichero de snapshot concreto (ya validado el nombre).
fn load_snapshot_file(snapshots_dir: &Path, name: &str) -> Result<(Snapshot, String), ToolError> {
    validate_snapshot_name(name)?;
    let text = std::fs::read_to_string(snapshots_dir.join(name)).map_err(|error| {
        ToolError::new(format!(
            "cannot read snapshot '{name}' ({error}) / Spanish: no se puede leer el snapshot \
             '{name}': usa snapshot_list para ver los disponibles"
        ))
    })?;
    let snapshot = Snapshot::from_json(&text).map_err(|error| {
        ToolError::new(format!(
            "snapshot '{name}' is not valid JSON ({error}) / Spanish: el snapshot '{name}' no \
             es JSON válido: crea uno nuevo con snapshot_create"
        ))
    })?;
    Ok((snapshot, name.to_owned()))
}

// ---------------------------------------------------------------------------
// Plantillas: embebidas + custom, resolución por nombre o stem
// ---------------------------------------------------------------------------

/// Origen de una plantilla resuelta.
#[derive(Debug, Clone)]
enum TemplateOrigin {
    /// Embebida en el binario (stem: `gamer`/`clan`/`social`).
    Embedded(&'static str),
    /// Fichero custom `<data>/templates/<stem>.toml`.
    Custom(PathBuf),
}

impl TemplateOrigin {
    /// Etiqueta para el preview de `template_plan`.
    fn label(&self) -> String {
        match self {
            TemplateOrigin::Embedded(stem) => format!("embedded ({stem})"),
            TemplateOrigin::Custom(path) => format!("custom ({})", path.display()),
        }
    }
}

/// Resuelve una plantilla por NOMBRE declarado (`"Social & music"`) o por
/// STEM (`"social"` / nombre de fichero custom). Orden: embebidas primero
/// (una custom no puede sombrearlas), luego las custom por orden de nombre
/// de fichero. Las custom que no parsean se saltan (template_list las
/// enseña con su error).
fn load_template(name: &str, data_dir: &Path) -> Result<(Template, TemplateOrigin), ToolError> {
    let name = name.trim();
    // 1. Embebidas por stem.
    for (stem, src) in EMBEDDED_TEMPLATES {
        if name.eq_ignore_ascii_case(stem) {
            let template = Template::from_str(src).map_err(ToolError::from)?;
            return Ok((template, TemplateOrigin::Embedded(stem)));
        }
    }
    // 2. Embebidas por nombre declarado.
    for (stem, src) in EMBEDDED_TEMPLATES {
        let template = Template::from_str(src).map_err(ToolError::from)?;
        if template.name.eq_ignore_ascii_case(name) {
            return Ok((template, TemplateOrigin::Embedded(stem)));
        }
    }
    // 3. Custom: <data>/templates/*.toml (orden de nombre de fichero).
    let dir = data::templates_dir(data_dir);
    if dir.exists() {
        for path in custom_template_files(&dir) {
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Ok(template) = Template::load(&path) else {
                continue; // corrupta: template_list la enseña con el error
            };
            if stem.eq_ignore_ascii_case(name) || template.name.eq_ignore_ascii_case(name) {
                return Ok((template, TemplateOrigin::Custom(path)));
            }
        }
    }
    Err(ToolError::new(format!(
        "template '{name}' not found / Spanish: plantilla '{name}' no encontrada: usa \
         template_list para ver las embebidas (gamer, clan, social) y las custom de \
         <data>/templates"
    )))
}

/// Ficheros `*.toml` de `<data>/templates`, ordenados por nombre (salida
/// estable de template_list y resolución de nombres).
fn custom_template_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
        })
        .collect();
    files.sort();
    files
}

// ---------------------------------------------------------------------------
// Argumentos y salidas (JSON Schema estricto, D10 bilingüe)
// ---------------------------------------------------------------------------

/// Salida de `snapshot_create`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SnapshotCreateOutput {
    /// Nombre del fichero creado (`<unix-millis>.json`).
    pub snapshot: String,
    /// Segundos Unix de la captura.
    pub captured_at: u64,
    /// Canales capturados (nivel 3).
    pub channels: usize,
    /// Grupos de servidor capturados (nivel 1).
    pub server_groups: usize,
    /// Grupos de canal capturados (nivel 4).
    pub channel_groups: usize,
    /// Clientes con permisos directos capturados (nivel 2).
    pub clients: usize,
    /// Asignaciones de grupo de canal capturadas.
    pub assignments: usize,
    /// Pares cliente-en-canal con permisos (nivel 5).
    pub channel_client_perms: usize,
    /// Bytes escritos (JSON compacto, schema v1).
    pub bytes: u64,
}

/// Un snapshot listado por `snapshot_list`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SnapshotEntry {
    /// Nombre del fichero (`<millis>.json` o `auto-<millis>.json`).
    pub name: String,
    /// Segundos Unix de la captura.
    pub captured_at: u64,
    /// Tamaño en bytes.
    pub bytes: u64,
    /// `true` = pre-snapshot automático del executor (no manual).
    pub auto: bool,
    /// `true` = el fichero no parsea como snapshot (se lista igual: el dueño
    /// decide qué hacer con él).
    pub corrupt: bool,
}

/// Salida de `snapshot_list` (orden DESC por clave de captura).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SnapshotListOutput {
    /// Nº de snapshots en el directorio del perfil.
    pub count: usize,
    /// Los snapshots, el más nuevo PRIMERO.
    pub snapshots: Vec<SnapshotEntry>,
}

/// `snapshot_diff`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotDiffArgs {
    /// Snapshot «antes»: nombre de fichero o `"latest"` (default: latest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Snapshot «después»: nombre de fichero o `"latest"` (default: captura
    /// VIVA del estado actual).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// Idioma del render: `"en"` | `"es"` (default `"en"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
}

/// Conteo de una sección de entidades del diff.
#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct EntityCounts {
    /// Entidades sólo en «después».
    pub added: usize,
    /// Emparejadas con cambios internos (props/perms/miembros).
    pub changed: usize,
    /// Entidades sólo en «antes».
    pub removed: usize,
}

/// Conteo de la sección de asignaciones (sin «cambiadas»: la identidad es
/// la terna completa).
#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct AssignmentCounts {
    /// Asignaciones nuevas.
    pub added: usize,
    /// Asignaciones quitadas.
    pub removed: usize,
}

/// Conteos por sección del diff.
#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct DiffCounts {
    /// Ajustes del servidor (`virtualserver_*` editables).
    pub server_settings: usize,
    /// Canales (emparejados por ruta).
    pub channels: EntityCounts,
    /// Grupos de servidor (por nombre).
    pub server_groups: EntityCounts,
    /// Grupos de canal (por nombre).
    pub channel_groups: EntityCounts,
    /// Asignaciones de grupo de canal.
    pub assignments: AssignmentCounts,
    /// Permisos directos de cliente.
    pub client_perms: EntityCounts,
    /// Permisos cliente-en-canal.
    pub channel_client_perms: EntityCounts,
}

/// Salida de `snapshot_diff`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SnapshotDiffOutput {
    /// Resumen EN de una línea (cuentas por sección).
    pub summary: String,
    /// Cuentas estructuradas por sección.
    pub counts: DiffCounts,
    /// Detalle legible (una línea por cambio; EN o ES según `lang`).
    pub rendered: String,
    /// Qué fue el lado «antes» (nombre de fichero).
    pub before: String,
    /// Qué fue el lado «después» (nombre de fichero o `"live"`).
    pub after: String,
    /// Avisos de ÁMBITO (v2 T3): un lado parcial levantado sobre el otro
    /// (el diff muestra sólo su rebanada) o dos parciales con scopes
    /// distintos (no interpretable como estado del servidor). Vacío en un
    /// diff full↔full (o full↔live).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// `snapshot_restore`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotRestoreArgs {
    /// Snapshot a restaurar: nombre de fichero o `"latest"`.
    pub snapshot: String,
    /// Idioma del render del preview: `"en"` | `"es"` (default `"en"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// `true` = sólo el preview (plan + diff): NADA se ejecuta ni se
    /// escribe snapshot (por defecto `false`: se ejecuta YA, con
    /// pre-snapshot automático).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

/// Modo de aplicación de plantilla como argumento (TemplateMode de bed-core
/// no deriva JsonSchema; misma convención que GroupKindArg en 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TemplateModeArg {
    /// Conserva lo actual; añade/sobrescribe lo que fija la plantilla.
    Merge,
    /// Deja el servidor igual a la plantilla (borra lo que no define).
    Exact,
}

impl TemplateModeArg {
    /// El tipo del dominio de plantillas.
    #[must_use]
    pub fn to_core(self) -> TemplateMode {
        match self {
            TemplateModeArg::Merge => TemplateMode::Merge,
            TemplateModeArg::Exact => TemplateMode::Exact,
        }
    }
}

/// Una plantilla listada por `template_list`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TemplateSummary {
    /// Nombre declarado en `[template] name`.
    pub name: String,
    /// Descripción EN.
    pub description_en: String,
    /// Descripción ES.
    pub description_es: String,
    /// `embedded` (incluida con el producto) o `custom` (`<data>/templates`).
    pub source: String,
    /// Sólo si el fichero no parsea (se lista con el error; el nombre pasa a
    /// ser el stem del fichero).
    pub parse_error: Option<String>,
}

/// Salida de `template_list`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TemplateListOutput {
    /// Nº de plantillas (embebidas + custom).
    pub count: usize,
    /// Embebidas primero (gamer, clan, social), luego custom por nombre.
    pub templates: Vec<TemplateSummary>,
}

/// `template_apply`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TemplateApplyArgs {
    /// Plantilla: nombre declarado (`"Social & music"`) o stem
    /// (`"social"` / nombre de fichero custom) — ver template_list.
    pub template: String,
    /// `merge` (jamás borra) | `exact` (borra lo que la plantilla no define).
    pub mode: TemplateModeArg,
    /// Idioma del render del preview: `"en"` | `"es"` (default `"en"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// `true` = sólo el preview (plan + diff): NADA se ejecuta ni se
    /// escribe snapshot (por defecto `false`: se ejecuta YA, con
    /// pre-snapshot automático).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

/// `audit_query`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct AuditQueryArgs {
    /// Filtra por nombre EXACTO de tool (`"channel_delete"`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Sólo eventos con `timestamp >= since` (segundos Unix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// Máx. eventos devueltos (1..=500; default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Salida de `audit_query`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AuditQueryOutput {
    /// Resumen EN: cuántos se devuelven, líneas leídas y corruptas saltadas.
    pub summary: String,
    /// Eventos devueltos (= `events.len()`).
    pub count: usize,
    /// Los eventos (más nuevo primero), tal cual están en disco (los
    /// secretos ya fueron redactados por 3.6 al escribirlos).
    pub events: Vec<Value>,
}

// ---------------------------------------------------------------------------
// CORES (pure: api + args → salida; tests con FakeServer)
// ---------------------------------------------------------------------------

/// Núcleo de `snapshot_create`: captura el estado COMPLETO y lo escribe
/// ATÓMICAMENTE como `<snapshots_dir>/<unix-millis>-<seq>.json` (el `seq`
/// por proceso evita colisiones, MINOR-4). La regla de contraseñas de 3.1
/// la aplica [`capture`] (el valor nunca viaja).
pub async fn snapshot_create_core(
    api: &impl SnapshotSource,
    snapshots_dir: &Path,
) -> Result<SnapshotCreateOutput, ToolError> {
    let snapshot = capture(api).await.map_err(ToolError::from)?;
    let text = snapshot.to_json().map_err(|error| {
        ToolError::new(format!(
            "serializing the snapshot: {error} / Spanish: no se pudo serializar el snapshot"
        ))
    })?;
    let path = fresh_snapshot_path(snapshots_dir, "");
    atomic_write(&path, text.as_bytes())?;
    Ok(SnapshotCreateOutput {
        snapshot: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        captured_at: snapshot.captured_at,
        channels: snapshot.channels.len(),
        server_groups: snapshot.server_groups.len(),
        channel_groups: snapshot.channel_groups.len(),
        clients: snapshot.client_perms.len(),
        assignments: snapshot.assignments.len(),
        channel_client_perms: snapshot.channel_client_perms.len(),
        bytes: text.len() as u64,
    })
}

/// Núcleo de `snapshot_list`: el listado del directorio (orden DESC por
/// clave de captura). `captured_at` sale del JSON de cada fichero; si no
/// parsea, del nombre (millis/1000) y se marca `corrupt`.
pub fn snapshot_list_core(snapshots_dir: &Path) -> Result<SnapshotListOutput, ToolError> {
    let mut snapshots: Vec<SnapshotEntry> = Vec::new();
    if snapshots_dir.exists() {
        for entry in std::fs::read_dir(snapshots_dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name.starts_with('.') {
                continue; // tmp del atomic_write y otros no-snapshots
            }
            let metadata = entry.metadata()?;
            if !metadata.is_file() {
                continue;
            }
            let (captured_at, corrupt) = match std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| Snapshot::from_json(&text).ok())
            {
                Some(snapshot) => (snapshot.captured_at, false),
                None => (
                    millis_of_name(&name)
                        .map(|millis| (millis / 1000) as u64)
                        .unwrap_or(0),
                    true,
                ),
            };
            snapshots.push(SnapshotEntry {
                auto: name.starts_with("auto-"),
                captured_at,
                bytes: metadata.len(),
                corrupt,
                name,
            });
        }
    }
    // DESC por (millis del nombre; captured_at de respaldo), luego nombre.
    snapshots.sort_by(|a, b| {
        let key = |entry: &SnapshotEntry| {
            millis_of_name(&entry.name).unwrap_or(u128::from(entry.captured_at) * 1000)
        };
        key(b).cmp(&key(a)).then_with(|| b.name.cmp(&a.name))
    });
    let count = snapshots.len();
    Ok(SnapshotListOutput { count, snapshots })
}

/// Núcleo de `snapshot_diff` (sólo lectura): diff estructurado entre dos
/// snapshots, o entre un snapshot y el estado VIVO (`after: None`).
///
/// v2 T3 (4.3) — semántica con lados PARCIALES (un diff directo leería las
/// secciones vacías del parcial como «borrado masivo», artefacto del caso C
/// de `docs/perf/v2/fidelidad.md`):
///
/// * exactamente UN lado parcial → se LEVANTA sobre el lado full
///   ([`bed_core::snapshot::restore_target`]) ANTES de difear: el diff ve
///   SÓLO la rebanada de ese parcial sobre el estado del otro lado (con una
///   nota en `warnings` para que nadie lo lea como un diff del servidor
///   entero). La dirección se conserva: el lado parcial sigue siendo el
///   «antes» o el «después» que se pidió.
/// * AMBOS parciales, MISMO scope → diff directo: la misma rebanada en dos
///   momentos (secciones vacías a ambos lados = no capturado, no borrado).
///   Matiz de canales: el diff empareja por RUTA y un parcial de
///   `channel_delete` no trae los ANCESTROS, así que las filas de un
///   subárbol no raíz pueden saltarse (limitación documentada).
/// * AMBOS parciales, scopes DISTINTOS → diff directo + warning explícito
///   («no interpretable como estado del servidor»): dos rebanadas distintas
///   no describen el servidor, y callarlo sería el artefacto disfrazado.
pub async fn snapshot_diff_core(
    api: &impl SnapshotSource,
    snapshots_dir: &Path,
    before: Option<&str>,
    after: Option<&str>,
    lang: Lang,
) -> Result<SnapshotDiffOutput, ToolError> {
    let (before_snapshot, before_name) = load_snapshot(snapshots_dir, before.unwrap_or("latest"))?;
    let (after_snapshot, after_name) = match after {
        Some(reference) => load_snapshot(snapshots_dir, reference)?,
        None => (
            capture(api).await.map_err(ToolError::from)?,
            "live".to_owned(),
        ),
    };
    let before_partial = before_snapshot.is_partial();
    let after_partial = after_snapshot.is_partial();
    let mut warnings: Vec<String> = Vec::new();
    // Lados EFECTIVOS: el parcial se monta sobre el lado full (el full y el
    // diff directo pasan tal cual).
    let lifted_before = if before_partial && !after_partial {
        let label = before_snapshot.scope.as_deref().unwrap_or("full");
        warnings.push(lifted_side_note("before", "«antes»", label));
        Some(bed_core::snapshot::restore_target(
            &after_snapshot,
            &before_snapshot,
        ))
    } else {
        None
    };
    let lifted_after = if after_partial && !before_partial {
        let label = after_snapshot.scope.as_deref().unwrap_or("full");
        warnings.push(lifted_side_note("after", "«después»", label));
        Some(bed_core::snapshot::restore_target(
            &before_snapshot,
            &after_snapshot,
        ))
    } else {
        None
    };
    if before_partial && after_partial && before_snapshot.scope != after_snapshot.scope {
        warnings.push(mismatched_slices_warning(
            before_snapshot.scope.as_deref().unwrap_or("full"),
            after_snapshot.scope.as_deref().unwrap_or("full"),
        ));
    }
    let before_ref = lifted_before.as_ref().unwrap_or(&before_snapshot);
    let after_ref = lifted_after.as_ref().unwrap_or(&after_snapshot);
    let delta = diff_snapshots(before_ref, after_ref);
    Ok(SnapshotDiffOutput {
        summary: delta.summary(),
        counts: DiffCounts {
            server_settings: delta.server.len(),
            channels: entity_counts(&delta.channels),
            server_groups: entity_counts(&delta.server_groups),
            channel_groups: entity_counts(&delta.channel_groups),
            assignments: AssignmentCounts {
                added: delta.assignments.added.len(),
                removed: delta.assignments.removed.len(),
            },
            client_perms: entity_counts(&delta.client_perms),
            channel_client_perms: entity_counts(&delta.channel_client_perms),
        },
        rendered: delta.render(lang),
        before: before_name,
        after: after_name,
        warnings,
    })
}

/// Núcleo de `snapshot_restore`: carga el objetivo, captura el CURRENT vivo,
/// difea y CONSTRUYE EL PLAN (guards estáticos G1–G5 en la construcción: un
/// plan bloqueado es error visible ANTES de ejecutar o de escribir
/// pre-snapshot alguno — requisito conservado del brief de 5.5). Devuelve
/// (plan, preview, objetivo parcial) — la wrapper ejecuta con
/// [`execute_with_audit`] (full) o [`execute_partial_restore`] (parcial).
///
/// v2 T1: cuando el objetivo es PARCIAL (`scope: "minimal:<op>"`), el
/// CURRENT es la REBANADA actual ([`capture_restore_slice`]) en vez del
/// servidor entero (~466 → 1-4 comandos): el diff de un parcial sólo mira
/// su rebanada y el plan sale IGUAL que con current full (fidelidad probada
/// en `docs/perf/v2/fidelidad.md`; los tests lo verifican comparando ambos
/// caminos). FULL: todo como hoy.
///
/// v2 T2: el preview lleva el campo `"scope"` (legible: `"full"` o
/// `"minimal:<op>"`) y, para parciales, una advertencia que dice que se
/// restaura SOLO la rebanada (la genérica del full sería FALSA aquí).
pub async fn snapshot_restore_core(
    api: &impl SnapshotSource,
    guard: &GuardConfig,
    snapshots_dir: &Path,
    snapshot: &str,
    lang: Lang,
) -> Result<(ChangePlan, Value, Option<Snapshot>), ToolError> {
    let (target, name) = load_snapshot(snapshots_dir, snapshot)?;
    // v2 T1: objetivo parcial → current de REBANADA (mismo plan, ~466
    // comandos menos). El tercer valor devuelto es el objetivo parcial:
    // la wrapper lo pasa al Executor para que SU pre-snapshot también sea
    // la rebanada.
    let partial_target = target.is_partial().then(|| target.clone());
    let current = match &partial_target {
        Some(partial) => bed_core::snapshot::capture_restore_slice(api, partial)
            .await
            .map_err(ToolError::from)?,
        None => capture(api).await.map_err(ToolError::from)?,
    };
    // Fase 5.A: si el objetivo es un PARCIAL (pre-snapshot minimal), se
    // levanta su rebanada sobre el estado vivo ANTES de difear — sin esto,
    // las secciones vacías del parcial se leen como «borrar todo». Un
    // snapshot full (scope None) pasa por `restore_target` sin cambios.
    let target = bed_core::snapshot::restore_target(&current, &target);
    let delta = diff_snapshots(&current, &target);
    // Guards estáticos AQUÍ: un Blocked sale como error visible y NO se
    // ejecuta ni se escribe pre-snapshot alguno (requisito del brief 5.5).
    let plan = plan_from_diff(&delta, &current, guard).map_err(ToolError::from)?;
    let mut warnings = plan.warnings.clone();
    if target.schema_version != Snapshot::SCHEMA_VERSION {
        warnings.push(format!(
            "snapshot schema_version {} != current {} — restored with the older schema",
            target.schema_version,
            Snapshot::SCHEMA_VERSION
        ));
    }
    let (safe, destructive) = step_split(&plan);
    // El ámbito legible del objetivo: el crudo del fichero ("full" si no
    // trae scope). OJO: la DECISIÓN de parcial la toma `is_partial()`
    // (None/"full"/etiqueta no-minimal ⇒ objetivo completo) — el warning
    // sigue esa MISMA regla, no el texto crudo.
    let scope_label = target.scope.clone().unwrap_or_else(|| "full".to_owned());
    // v2 T2: advertencia CORRECTA por ámbito — la genérica describe
    // semántica full y resulta engañosa para un parcial (cuyo plan real es
    // mínimo y no borra nada ajeno a su rebanada).
    let warning = if target.is_partial() {
        partial_restore_warning(&scope_label)
    } else {
        "restore DELETES everything not in the snapshot except the default channel \
             and its subtree (G1); channel passwords are not captured, ids/icons/files and \
             deleted clients are not recoverable / restaurar BORRA todo lo que no esté en el \
             snapshot salvo el canal por defecto y su subtree (G1); las contraseñas de canal \
             no se capturan y los ids/iconos/archivos y clientes borrados no son recuperables"
            .to_owned()
    };
    let preview = json!({
        "op": "snapshot_restore",
        "snapshot": name,
        // v2 T2: el ámbito del objetivo, legible ("full" | "minimal:<op>").
        "scope": scope_label,
        "captured_at": target.captured_at,
        "steps": plan.steps.len(),
        "safe_steps": safe,
        "destructive_steps": destructive,
        "plan_summary": plan.summary(),
        "diff_summary": delta.summary(),
        "rendered": delta.render(lang),
        "warnings": warnings,
        "warning": warning,
    });
    Ok((plan, preview, partial_target))
}

/// Ejecuta el restore de un objetivo PARCIAL (v2 T1): RÉPLICA local del
/// camino `execute_with_audit` → `execute_plan_op` de `tools/changes.rs`
/// (que NO se toca: su `PendingOp::Plan` no sabe llevar el scope al
/// executor) con el ÚNICO delta de comportamiento: el pre-snapshot del
/// [`Executor`] es la REBANADA actual del objetivo
/// ([`Executor::apply_scoped`]) y no el servidor entero (el segundo
/// cuello de botella de ~470 comandos). Auditoría con la MISMA semántica
/// que el camino genérico: el fallo deja evento `Err` (best-effort), el
/// éxito exige el evento `Ok` (fail-closed) y la parada en el primer paso
/// produce el MISMO error visible (la run quedó PARCIAL y el pre-snapshot
/// YA ESCRITO es el camino de vuelta).
async fn execute_partial_restore(
    ctx: &ToolCtx,
    state: &Arc<ConnectedProfile>,
    arguments: Value,
    plan: ChangePlan,
    partial: Snapshot,
    preview: Value,
    warning: String,
) -> Result<DestructiveOutput, ToolError> {
    const TOOL: &str = "snapshot_restore";
    let snapshots_dir = data::snapshots_dir(ctx.profiles.data_dir(), state.name());
    // Las DOS vistas del MISMO servidor, igual que execute_plan_op: `inner`
    // (GuardedApi en Arc) captura el pre-snapshot — sus lecturas delegan
    // directas — y `admin` re-envuelve guardada con la MISMA configuración:
    // TODA escritura pasa G1–G5 por capa.
    let api = state.api();
    let inner: Arc<GuardedApi<LiveServerApi>> = Arc::new(api.clone());
    let admin: Arc<GuardedApi<GuardedApi<LiveServerApi>>> =
        Arc::new(GuardedApi::new(api.clone(), api.config().clone()));
    let executor: Executor<GuardedApi<LiveServerApi>> = Executor::new(inner, admin);
    let snapshot_path = fresh_snapshot_path(&snapshots_dir, "auto-");
    let report = executor
        .apply_scoped(&plan, Some(&snapshot_path), Some(&partial))
        .await
        .map_err(ToolError::from)?;
    let auto_snapshot = report.pre_snapshot.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    // Parada en el primer paso: MISMO error visible que execute_plan_op.
    if let Some(failed) = &report.failed {
        let total = report.applied.len() + report.pending.len() + 1;
        let message = format!(
            "multi-step plan '{}' stopped at step #{} ({} {}): {}. {} of {} step(s) applied, \
             {} left pending — the server is in a PARTIAL state: the automatic pre-snapshot \
             '{}' is the way back (snapshot_restore), or capture a fresh snapshot \
             (snapshot_create) and re-plan",
            report.plan_id,
            failed.id,
            failed.op,
            failed.entity,
            failed.error,
            report.applied.len(),
            total,
            report.pending.len(),
            auto_snapshot.as_deref().unwrap_or("auto-?.json"),
        );
        // Auditoría del fallo (best-effort, como el camino genérico).
        let _ = audit_event(
            state,
            ctx.session_id(),
            TOOL,
            arguments,
            AuditOutcome::Err {
                code: "tool_error".to_owned(),
                message: message.clone(),
            },
        );
        return Err(ToolError::new(format!(
            "{message} / Spanish: el plan multi-paso quedó PARCIAL (ver arriba): el \
             pre-snapshot automático '{}' es el camino de vuelta",
            auto_snapshot.as_deref().unwrap_or("auto-?.json")
        )));
    }
    let mut result = serde_json::to_value(&report).map_err(|error| {
        ToolError::new(format!(
            "serializing the apply report: {error} / Spanish: no se pudo serializar el \
             reporte de ejecución"
        ))
    })?;
    // v2 T2: el ámbito del objetivo, legible también en el resultado.
    if let Some(label) = &partial.scope {
        result["scope"] = json!(label);
    }
    // Auditoría del éxito: fail-closed como execute_with_audit (la op YA
    // está hecha; el error lo dice explícitamente).
    if let Err(error) = audit_event(state, ctx.session_id(), TOOL, arguments, AuditOutcome::Ok) {
        return Err(ToolError::new(format!(
            "{error} / Spanish: la operación SÍ se ejecutó, pero la auditoría no se pudo \
             escribir; revisa el directorio de datos del perfil"
        )));
    }
    Ok(DestructiveOutput {
        preview,
        executed: true,
        result: Some(result),
        auto_snapshot,
        warning,
        note: EXECUTED_NOTE.to_owned(),
    })
}

/// Núcleo de `template_list`: las tres embebidas + las custom del dueño.
pub fn template_list_core(data_dir: &Path) -> Result<TemplateListOutput, ToolError> {
    let mut templates = Vec::new();
    for (stem, src) in EMBEDDED_TEMPLATES {
        match Template::from_str(src) {
            Ok(template) => templates.push(TemplateSummary {
                name: template.name,
                description_en: template.description_en,
                description_es: template.description_es,
                source: "embedded".to_owned(),
                parse_error: None,
            }),
            Err(error) => templates.push(TemplateSummary {
                name: stem.to_owned(),
                description_en: String::new(),
                description_es: String::new(),
                source: "embedded".to_owned(),
                parse_error: Some(error.to_string()),
            }),
        }
    }
    for path in custom_template_files(&data::templates_dir(data_dir)) {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        match Template::load(&path) {
            Ok(template) => templates.push(TemplateSummary {
                name: template.name,
                description_en: template.description_en,
                description_es: template.description_es,
                source: "custom".to_owned(),
                parse_error: None,
            }),
            Err(error) => templates.push(TemplateSummary {
                name: stem,
                description_en: String::new(),
                description_es: String::new(),
                source: "custom".to_owned(),
                parse_error: Some(error.to_string()),
            }),
        }
    }
    let count = templates.len();
    Ok(TemplateListOutput { count, templates })
}

/// Núcleo de `template_apply`: carga la plantilla, captura el CURRENT y
/// construye el plan con [`Template::plan`] (que ya aplica el check
/// «merge jamás borra» y los guards estáticos — un Blocked es error visible
/// ANTES de ejecutar o de escribir pre-snapshot alguno). Devuelve
/// (plan, preview) — la wrapper ejecuta con [`execute_with_audit`] (AMBOS
/// modos por el mismo camino).
pub async fn template_apply_core(
    api: &impl SnapshotSource,
    guard: &GuardConfig,
    data_dir: &Path,
    template: &str,
    mode: TemplateMode,
    lang: Lang,
) -> Result<(ChangePlan, Value), ToolError> {
    let (template, origin) = load_template(template, data_dir)?;
    let current = capture(api).await.map_err(ToolError::from)?;
    let plan = template
        .plan(&current, guard, mode, now_unix())
        .map_err(ToolError::from)?;
    // El delta para el preview (cómputo puro sobre el snapshot ya capturado).
    let delta = diff_snapshots(&current, &template.desired_snapshot(&current, mode));
    let (safe, destructive) = step_split(&plan);
    let preview = json!({
        "op": "template_apply",
        "template": template.name,
        "source": origin.label(),
        "mode": mode_label(mode),
        "steps": plan.steps.len(),
        "safe_steps": safe,
        "destructive_steps": destructive,
        "plan_summary": plan.summary(),
        "diff_summary": delta.summary(),
        "rendered": delta.render(lang),
        "warnings": plan.warnings,
        "warning": "merge never deletes; exact DELETES everything the template does not \
             define (default channel subtree preserved, G1); a rename appears as \
             delete+create (ids/perms are re-created) / merge jamás borra; exact BORRA todo \
             lo que la plantilla no defina (el subtree del canal por defecto se conserva, \
             G1); un renombrado aparece como delete+create (los ids/permisos se recrean)",
    });
    Ok((plan, preview))
}

/// Núcleo de `audit_query` (sólo lectura): recorre el `audit.jsonl` ACTIVO
/// del perfil y devuelve los ÚLTIMOS `limit` eventos que matchean
/// (`tool`/`since`), los más nuevos primero. Lectura de cola: búfer acotado
/// por `limit` aunque el fichero activo llegue a 10 MiB. Las líneas que no
/// parsean (p. ej. un corte de escritura al final) se saltan contándose en
/// el resumen.
pub fn audit_query_core(
    path: &Path,
    tool: Option<&str>,
    since: Option<u64>,
    limit: usize,
) -> Result<AuditQueryOutput, ToolError> {
    let mut events: VecDeque<Value> = VecDeque::with_capacity(limit + 1);
    let mut lines = 0usize;
    let mut corrupt = 0usize;
    let exists = path.exists();
    if exists {
        let reader = std::io::BufReader::new(std::fs::File::open(path)?);
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            lines += 1;
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                corrupt += 1;
                continue;
            };
            if let Some(tool) = tool
                && value.get("tool").and_then(Value::as_str) != Some(tool)
            {
                continue;
            }
            if let Some(since) = since
                && value.get("timestamp").and_then(Value::as_u64).unwrap_or(0) < since
            {
                continue;
            }
            events.push_back(value);
            if events.len() > limit {
                events.pop_front();
            }
        }
    }
    let count = events.len();
    let events: Vec<Value> = events.into_iter().rev().collect();
    let summary = if exists {
        format!(
            "{count} event(s) returned (newest first) of {lines} line(s) read; {corrupt} \
             corrupt line(s) skipped"
        )
    } else {
        "audit log not created yet (0 events): destructive tools and token creation \
         (token_create) write audit events; safe create/assign tools do not / Español: \
         registro de auditoría aún no creado (0 eventos): las tools destructivas y la \
         creación de tokens (token_create) escriben eventos; las seguras de \
         creación/asignación no"
            .to_owned()
    };
    Ok(AuditQueryOutput {
        summary,
        count,
        events,
    })
}

/// (safe, destructive) de un plan.
fn step_split(plan: &ChangePlan) -> (usize, usize) {
    let safe = plan.steps.iter().filter(|step| !step.destructive).count();
    (safe, plan.steps.len() - safe)
}

/// Conteo de una sección de entidades del diff.
fn entity_counts<T>(section: &[EntityDiff<T>]) -> EntityCounts {
    let mut counts = EntityCounts::default();
    for entity in section {
        match entity {
            EntityDiff::Added { .. } => counts.added += 1,
            EntityDiff::Removed { .. } => counts.removed += 1,
            EntityDiff::Changed { .. } => counts.changed += 1,
        }
    }
    counts
}

// ---------------------------------------------------------------------------
// Tools (wrappers rmcp: ctx + audit + emisión de planes)
// ---------------------------------------------------------------------------

/// Herramientas de seguridad (tarea 5.5): snapshots (crear/listar/difear/
/// restaurar), plantillas y consulta de auditoría.
///
/// English: security tools — full snapshots with atomic writes, structural
/// diffs, DESTRUCTIVE restore (executes IMMEDIATELY with an automatic
/// pre-snapshot; static guard blocks surface BEFORE anything runs),
/// declarative templates (merge/exact, both via the same path) and audit
/// log queries. Channel passwords are never written to disk.
/// Español: herramientas de seguridad — snapshots completos con escritura
/// atómica, diffs estructurales, restauración DESTRUCTIVA (se ejecuta YA
/// con pre-snapshot automático; los bloqueos de guards estáticos saltan
/// ANTES de ejecutar nada), plantillas declarativas (merge/exact, ambas por
/// el mismo camino) y consultas de auditoría. Las contraseñas de canal
/// jamás se escriben a disco.
#[tool_router(router = security_tools, vis = "pub(crate)", allow_empty)]
impl BotServer {
    /// English: capture a FULL snapshot of the server (channels, groups, 5 permission levels, members, assignments) to the profile's snapshots dir — atomic write, channel passwords are NEVER written. Do this before any large change.
    /// Español: captura un snapshot COMPLETO del servidor (canales, grupos, 5 niveles de permisos, miembros, asignaciones) al directorio de snapshots del perfil — escritura atómica, las contraseñas de canal NUNCA se escriben. Hazlo antes de cualquier cambio grande.
    #[tool(name = "snapshot_create")]
    async fn snapshot_create(&self) -> Result<Json<SnapshotCreateOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let snapshots_dir = data::snapshots_dir(ctx.profiles.data_dir(), state.name());
        let output = snapshot_create_core(state.api(), &snapshots_dir).await?;
        // Auditoría (fail-closed en emisión, como 5.3): si no se puede
        // escribir, el error lo dice EXPLÍCITAMENTE (el snapshot YA está).
        if let Err(error) = audit_event(
            &state,
            ctx.session_id(),
            "snapshot_create",
            json!({ "snapshot": output.snapshot }),
            bed_core::audit::AuditOutcome::Ok,
        ) {
            return Err(ToolError::new(format!(
                "{error} / Spanish: el snapshot SÍ se escribió ({}), pero la auditoría no se \
                 pudo escribir; revisa el directorio de datos del perfil",
                output.snapshot
            )));
        }
        Ok(Json(output))
    }

    /// English: list the profile's saved snapshots (name, captured_at, size), newest first; `auto-*.json` are the executor's automatic pre-snapshots.
    /// Español: lista los snapshots guardados del perfil (nombre, captured_at, tamaño), los más nuevos primero; los `auto-*.json` son los pre-snapshots automáticos del executor.
    #[tool(name = "snapshot_list", annotations(read_only_hint = true))]
    async fn snapshot_list(&self) -> Result<Json<SnapshotListOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let snapshots_dir = data::snapshots_dir(ctx.profiles.data_dir(), &ctx.profile);
        Ok(Json(snapshot_list_core(&snapshots_dir)?))
    }

    /// English: structural diff between two snapshots or between a snapshot and the CURRENT live state (before defaults to "latest", after to live); summary + per-section counts + rendered detail. A diff involving a PARTIAL (minimal auto-) snapshot shows only its slice (lifted over the other side; see "warnings"). Read-only.
    /// Español: diff estructural entre dos snapshots o entre un snapshot y el estado VIVO actual (before por defecto "latest", after el vivo); resumen + cuentas por sección + detalle legible. Un diff con un snapshot PARCIAL (auto minimal) muestra sólo su rebanada (levantada sobre el otro lado; mira "warnings"). Solo lectura.
    #[tool(name = "snapshot_diff", annotations(read_only_hint = true))]
    async fn snapshot_diff(
        &self,
        Parameters(args): Parameters<SnapshotDiffArgs>,
    ) -> Result<Json<SnapshotDiffOutput>, ToolError> {
        let lang = parse_lang(args.lang.as_deref())?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let snapshots_dir = data::snapshots_dir(ctx.profiles.data_dir(), state.name());
        Ok(Json(
            snapshot_diff_core(
                state.api(),
                &snapshots_dir,
                args.before.as_deref(),
                args.after.as_deref(),
                lang,
            )
            .await?,
        ))
    }

    /// English: DESTRUCTIVE restore the server back to a snapshot (file name or "latest") — EXECUTES IMMEDIATELY with an automatic pre-snapshot first. A FULL snapshot deletes everything not in it except the default channel (G1); a PARTIAL (minimal) auto-snapshot restores ONLY its captured slice — see the "scope" field in the preview. Static guard blocks surface BEFORE anything runs; dry_run=true previews.
    /// Español: restauración DESTRUCTIVA del servidor a un snapshot (nombre de fichero o "latest") — se ejecuta YA con pre-snapshot automático antes. Un snapshot FULL borra todo lo que no esté en él salvo el canal por defecto (G1); un auto-snapshot PARCIAL (minimal) restaura SOLO su rebanada capturada — mira el campo "scope" del preview. Los bloqueos de guards estáticos saltan ANTES de ejecutar nada; dry_run=true sólo muestra el preview.
    #[tool(name = "snapshot_restore")]
    async fn snapshot_restore(
        &self,
        Parameters(args): Parameters<SnapshotRestoreArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        let snapshot = non_empty_name(&args.snapshot, "snapshot")?;
        let lang = parse_lang(args.lang.as_deref())?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let snapshots_dir = data::snapshots_dir(ctx.profiles.data_dir(), state.name());
        // Guards estáticos en la CONSTRUCCIÓN del plan: un Blocked es error
        // visible ANTES de ejecutar o de escribir pre-snapshot alguno.
        let (plan, preview, partial_target) =
            snapshot_restore_core(state.api(), state.guard(), &snapshots_dir, &snapshot, lang)
                .await?;
        let arguments = json!({ "snapshot": args.snapshot, "dry_run": args.dry_run });
        // v2 T2: la advertencia CORRECTA por ámbito — el texto genérico del
        // restore full es FALSO para un parcial (su plan sólo toca la
        // rebanada). El preview ya lleva la suya (misma regla) dentro.
        let warning = match &partial_target {
            Some(partial) => partial_restore_warning(partial.scope.as_deref().unwrap_or("full")),
            None => RESTORE_WARNING.to_owned(),
        };
        let dry_run = args.dry_run.unwrap_or(false);
        // v2 T1: un parcial EJECUTADO va por el camino local (el pre-snapshot
        // del executor es la REBANADA); el dry-run (cero efectos, sin
        // executor ni snapshot) y los objetivos FULL siguen por el motor
        // genérico de changes.rs (pre-snapshot completo, histórico).
        let output = match (partial_target, dry_run) {
            (Some(partial), false) => {
                execute_partial_restore(&ctx, &state, arguments, plan, partial, preview, warning)
                    .await?
            }
            (_, dry_run) => {
                execute_with_audit(
                    &ctx,
                    &state,
                    "snapshot_restore",
                    arguments,
                    DestructiveRequest {
                        op: PendingOp::Plan { plan },
                        preview,
                        warning,
                    },
                    dry_run,
                )
                .await?
            }
        };
        Ok(Json(output))
    }

    /// English: list available templates — the three embedded (gamer, clan, social) plus the owner's custom <data>/templates/*.toml.
    /// Español: lista las plantillas disponibles — las tres embebidas (gamer, clan, social) más las custom del dueño en <data>/templates/*.toml.
    #[tool(name = "template_list", annotations(read_only_hint = true))]
    async fn template_list(&self) -> Result<Json<TemplateListOutput>, ToolError> {
        let ctx = self.tool_ctx();
        Ok(Json(template_list_core(ctx.profiles.data_dir())?))
    }

    /// English: DESTRUCTIVE apply a template (by name or file stem) in merge (never deletes) or exact (deletes everything not in the template; default channel subtree preserved, G1) mode — EXECUTES IMMEDIATELY with an automatic pre-snapshot first; dry_run=true previews. Both modes go through the same path.
    /// Español: aplicación DESTRUCTIVA de una plantilla (por nombre o stem de fichero) en modo merge (jamás borra) o exact (borra lo que la plantilla no defina; el subtree del canal por defecto se conserva, G1) — se ejecuta YA con pre-snapshot automático antes; dry_run=true sólo muestra el preview. Ambos modos van por el mismo camino.
    /// Ejemplo / Example: {"template":"social","mode":"merge"}
    #[tool(name = "template_apply")]
    async fn template_apply(
        &self,
        Parameters(args): Parameters<TemplateApplyArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        let template = non_empty_name(&args.template, "template")?;
        let mode = args.mode.to_core();
        let lang = parse_lang(args.lang.as_deref())?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        // Guards estáticos en la CONSTRUCCIÓN del plan: un Blocked es error
        // visible ANTES de ejecutar o de escribir pre-snapshot alguno.
        let (plan, preview) = template_apply_core(
            state.api(),
            state.guard(),
            ctx.profiles.data_dir(),
            &template,
            mode,
            lang,
        )
        .await?;
        let arguments =
            json!({ "template": args.template, "mode": args.mode, "dry_run": args.dry_run });
        let output = execute_with_audit(
            &ctx,
            &state,
            "template_apply",
            arguments,
            DestructiveRequest {
                op: PendingOp::Plan { plan },
                preview,
                warning: TEMPLATE_WARNING.to_owned(),
            },
            args.dry_run.unwrap_or(false),
        )
        .await?;
        Ok(Json(output))
    }

    /// English: query the profile's audit log (audit.jsonl) — filter by tool and/or since (unix secs), newest first, limit 1..=500 (default 50); secrets were already redacted when written; corrupt trailing lines are skipped with a note.
    /// Español: consulta la auditoría del perfil (audit.jsonl) — filtra por tool y/o since (segundos unix), los más nuevos primero, limit 1..=500 (por defecto 50); los secretos ya se redactaron al escribir; las líneas corruptas del final se saltan con nota.
    #[tool(name = "audit_query", annotations(read_only_hint = true))]
    async fn audit_query(
        &self,
        Parameters(args): Parameters<AuditQueryArgs>,
    ) -> Result<Json<AuditQueryOutput>, ToolError> {
        let limit = args.limit.unwrap_or(AUDIT_QUERY_DEFAULT_LIMIT);
        if !(1..=AUDIT_QUERY_MAX_LIMIT).contains(&limit) {
            return Err(ToolError::new(format!(
                "limit must be between 1 and {AUDIT_QUERY_MAX_LIMIT} (got {limit}) / Spanish: \
                 limit debe estar entre 1 y {AUDIT_QUERY_MAX_LIMIT} (recibí {limit})"
            )));
        }
        let ctx = self.tool_ctx();
        let path = data::audit_file(ctx.profiles.data_dir(), &ctx.profile);
        Ok(Json(audit_query_core(
            &path,
            args.tool.as_deref(),
            args.since,
            limit as usize,
        )?))
    }
}
