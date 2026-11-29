//! Catálogo de permisos bilingüe EN/ES (tarea 2.3 del plan; decisiones D6, D10, D22).
//!
//! Dos piezas:
//!
//! * [`Catalog`]: el catálogo embebido (`data/permissions_catalog.json`,
//!   incluido con `include_str!` y parseado una sola vez). Nombres
//!   NORMALIZADOS (sin U+0332, exactamente la grafía del modo teaspeak
//!   en todo lo demás), descripciones EN del servidor y ES escritas para
//!   este proyecto, categorías por `group_id_end` con etiquetas propias
//!   (NO copiadas de TeaWeb, D22) y el flag `teaspeak_only` (nombre
//!   normalizado ausente del CSV base de TS3).
//! * [`CatalogView`]: la fusión catálogo + `permissionlist` en vivo.
//!   El servidor manda (D6): sus ids y descripciones sobrescriben el
//!   snapshot; los permisos del servidor ausentes del catálogo entran como
//!   `uncatalogued`; los del catálogo ausentes del servidor quedan con
//!   `present_on_server = false` (p. ej. la familia de vídeo en 1.4.22).
//!
//! Los ids numéricos CAMBIAN entre versiones de TeaSpeak (p. ej.
//! `b_group_is_permanent` 162→167 entre 1.4.22 y 1.5.6), por eso el catálogo
//! indexa por nombre normalizado y el id en vivo es el que manda al fusionar.
//!
//! Regeneración del snapshot: [`generate_catalog_json`] + el test
//! `#[ignore] regen_catalog_snapshot` (ver su documentación).
//!
//! Normalización: SOLO se elimina U+0332 (COMBINING LOW LINE, la grafía que
//! TeaSpeak 1.5.6 inserta en 43 nombres en modo `ts3`; ver
//! `docs/mode-comparison.md`) y se recortan espacios. NO hay plegado de
//! acentos ni de mayúsculas; la búsqueda ignora mayúsculas/minúsculas con
//! `to_lowercase`, nada más.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::model::LivePermission;

/// Catálogo embebido en el binario (fuente de verdad committed).
const EMBEDDED_CATALOG_JSON: &str = include_str!("../../../data/permissions_catalog.json");

/// El único carácter combinante que se elimina al normalizar (grafía ts3).
const COMBINING_LOW_LINE: char = '\u{0332}';

/// Versión del esquema del JSON generado.
pub const SCHEMA_VERSION: u32 = 1;

/// Tamaño de página por defecto de [`CatalogQuery`].
pub const DEFAULT_PAGE_SIZE: u32 = 50;
/// Techo del tamaño de página.
pub const MAX_PAGE_SIZE: u32 = 200;

/// `category_id_end` centinela para permisos `uncatalogued`: sin categoría
/// conocida, quedan al final del orden estable (y nunca colisionan con ids reales).
pub const UNCATALOGUED_CATEGORY: u32 = u32::MAX;

/// Tipo de un permiso según la convención TS3: `b_*` booleano, `i_*` entero.
/// Verificada sobre la lista completa 1.5.6: los 359 nombres empiezan por
/// `b_` o `i_`; no hay excepciones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermKind {
    Bool,
    Int,
}

impl PermKind {
    /// Convenio TS3 por prefijo del nombre (grafía normalizada).
    pub fn from_name(name: &str) -> PermKind {
        if name.starts_with("b_") {
            PermKind::Bool
        } else {
            PermKind::Int
        }
    }
}

/// Idioma en el que se busca texto (el nombre siempre participa).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    Both,
    En,
    Es,
}

/// Una entrada del catálogo embebido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPerm {
    /// Nombre normalizado (sin U+0332).
    pub name: String,
    /// Id del permissionlist 1.5.6 (informativo: cambia entre versiones).
    #[serde(default)]
    pub id: Option<u32>,
    pub kind: PermKind,
    /// Límite de categoría (`group_id_end`) al que pertenece.
    pub category_id_end: u32,
    /// Nombre normalizado ausente del CSV base TS3 (`Permissions.csv`).
    pub teaspeak_only: bool,
    /// Descripción EN del servidor (`permdesc`), recortada.
    #[serde(default)]
    pub desc_en: Option<String>,
    /// Descripción ES escrita para este proyecto.
    #[serde(default)]
    pub desc_es: Option<String>,
}

/// Etiqueta bilingüe de una categoría (límite `id_end`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryLabel {
    pub id_end: u32,
    pub label_en: String,
    pub label_es: String,
}

/// El catálogo embebido, ordenado por (category_id_end, name) con índice por nombre.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub schema_version: u32,
    #[serde(default)]
    pub categories: Vec<CategoryLabel>,
    /// Clave JSON `permissions` (el campo se llama `perms` en Rust).
    #[serde(default, rename = "permissions")]
    pub perms: Vec<CatalogPerm>,
    /// Normalizado → posición en `perms`; reconstruido tras parsear.
    #[serde(skip)]
    index: HashMap<String, usize>,
}

impl Catalog {
    /// Parsea y prepara un catálogo (ordena y construye el índice por nombre).
    pub(crate) fn parse(json: &str) -> Result<Catalog, serde_json::Error> {
        let mut catalog: Catalog = serde_json::from_str(json)?;
        catalog.finish();
        Ok(catalog)
    }

    /// Ordena por (category_id_end, name) y reconstruye el índice.
    fn finish(&mut self) {
        self.perms.sort_by(|a, b| {
            a.category_id_end
                .cmp(&b.category_id_end)
                .then_with(|| a.name.cmp(&b.name))
        });
        self.index = self
            .perms
            .iter()
            .enumerate()
            .map(|(i, p)| (Self::normalize(&p.name), i))
            .collect();
    }

    /// El catálogo embebido (`include_str!` del JSON committed), parseado una vez.
    pub fn embedded() -> &'static Catalog {
        static CATALOG: OnceLock<Catalog> = OnceLock::new();
        CATALOG.get_or_init(|| {
            Catalog::parse(EMBEDDED_CATALOG_JSON)
                .expect("data/permissions_catalog.json embebido debe ser JSON válido")
        })
    }

    /// Normaliza un nombre de permiso: quita U+0332 y recorta espacios.
    /// NO hay más plegado (acentos y mayúsculas se respetan; la búsqueda
    /// solo ignora mayúsculas/minúsculas).
    pub fn normalize(name: &str) -> String {
        name.chars()
            .filter(|&c| c != COMBINING_LOW_LINE)
            .collect::<String>()
            .trim()
            .to_string()
    }

    /// Busca por nombre (se normaliza antes de mirar el índice).
    pub fn get(&self, name: &str) -> Option<&CatalogPerm> {
        self.index
            .get(&Self::normalize(name))
            .map(|&i| &self.perms[i])
    }

    /// Categorías en orden: (id_end, label_en, label_es, nº de permisos).
    pub fn categories(&self) -> Vec<(u32, &str, &str, usize)> {
        self.categories
            .iter()
            .map(|c| {
                let count = self
                    .perms
                    .iter()
                    .filter(|p| p.category_id_end == c.id_end)
                    .count();
                (c.id_end, c.label_en.as_str(), c.label_es.as_str(), count)
            })
            .collect()
    }
}

/// Permiso fusionado: campos del catálogo + lo que dice el servidor conectado.
///
/// `id` es el mejor id conocido (el del servidor manda cuando está presente,
/// D6); `live_id` es exactamente lo que devolvió `permissionlist` (None si el
/// permiso no existe en el servidor conectado).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPerm {
    pub name: String,
    pub id: Option<u32>,
    pub kind: PermKind,
    pub category_id_end: u32,
    pub teaspeak_only: bool,
    pub desc_en: Option<String>,
    pub desc_es: Option<String>,
    /// Está en el `permissionlist` del servidor conectado.
    pub present_on_server: bool,
    /// Id devuelto por el servidor (None si el permiso no está en el servidor).
    pub live_id: Option<u32>,
    /// Está en el servidor pero NO en el catálogo embebido.
    pub uncatalogued: bool,
}

/// Catálogo + lista viva fusionados (orden estable por categoría y nombre).
#[derive(Debug, Clone, Default)]
pub struct CatalogView {
    perms: Vec<MergedPerm>,
    index: HashMap<String, usize>,
}

impl CatalogView {
    /// Fusiona catálogo y lista viva. El servidor manda (D6):
    /// * perms del catálogo presentes en vivo → id/desc del servidor,
    /// * perms del catálogo ausentes en vivo → `present_on_server = false`,
    /// * perms del servidor ausentes del catálogo → `uncatalogued = true`
    ///   (con [`UNCATALOGUED_CATEGORY`] como categoría centinela y `kind`
    ///   deducido del prefijo; `teaspeak_only = false` porque no hay base
    ///   para afirmarlo).
    pub fn merge(catalog: &Catalog, live: &[LivePermission]) -> CatalogView {
        let mut live_by_name: HashMap<String, &LivePermission> = HashMap::with_capacity(live.len());
        for lp in live {
            live_by_name.insert(Catalog::normalize(&lp.name), lp);
        }

        let mut perms: Vec<MergedPerm> = Vec::with_capacity(catalog.perms.len() + live.len());
        for cp in &catalog.perms {
            let name = Catalog::normalize(&cp.name);
            let base = MergedPerm {
                name: cp.name.clone(),
                id: cp.id,
                kind: cp.kind,
                category_id_end: cp.category_id_end,
                teaspeak_only: cp.teaspeak_only,
                desc_en: cp.desc_en.clone(),
                desc_es: cp.desc_es.clone(),
                present_on_server: false,
                live_id: None,
                uncatalogued: false,
            };
            match live_by_name.get(&name) {
                Some(lp) => perms.push(MergedPerm {
                    id: Some(lp.id),
                    desc_en: lp.desc.clone().or(base.desc_en),
                    present_on_server: true,
                    live_id: Some(lp.id),
                    ..base
                }),
                None => perms.push(base),
            }
        }
        for (norm, lp) in &live_by_name {
            if catalog.get(norm).is_none() {
                perms.push(MergedPerm {
                    name: norm.clone(),
                    id: None,
                    kind: PermKind::from_name(norm),
                    category_id_end: UNCATALOGUED_CATEGORY,
                    teaspeak_only: false,
                    desc_en: lp.desc.clone(),
                    desc_es: None,
                    present_on_server: true,
                    live_id: Some(lp.id),
                    uncatalogued: true,
                });
            }
        }

        perms.sort_by(|a, b| {
            a.category_id_end
                .cmp(&b.category_id_end)
                .then_with(|| a.name.cmp(&b.name))
        });
        let index = perms
            .iter()
            .enumerate()
            .map(|(i, p)| (p.name.clone(), i))
            .collect();
        CatalogView { perms, index }
    }

    /// Todos los permisos fusionados, en orden estable (categoría, nombre).
    pub fn perms(&self) -> &[MergedPerm] {
        &self.perms
    }

    /// Busca por nombre (se normaliza antes de mirar el índice).
    pub fn get(&self, name: &str) -> Option<&MergedPerm> {
        self.index
            .get(&Catalog::normalize(name))
            .map(|&i| &self.perms[i])
    }

    /// Búsqueda filtrada y paginada sobre [`Self::perms`] (orden estable).
    pub fn search(&self, q: &CatalogQuery) -> CatalogPage<'_> {
        let needle = q
            .text
            .as_deref()
            .map(|t| Catalog::normalize(t).to_lowercase());
        let matches = |p: &MergedPerm| -> bool {
            if !q.include_uncatalogued && p.uncatalogued {
                return false;
            }
            if !q.include_absent && !p.present_on_server {
                return false;
            }
            if q.category.is_some() && q.category != Some(p.category_id_end) {
                return false;
            }
            if q.kind.is_some() && q.kind != Some(p.kind) {
                return false;
            }
            if q.teaspeak_only.is_some() && q.teaspeak_only != Some(p.teaspeak_only) {
                return false;
            }
            match &needle {
                None => true,
                Some(needle) => matches_text(p, q.lang, needle),
            }
        };

        let filtered: Vec<usize> = self
            .perms
            .iter()
            .enumerate()
            .filter(|(_, p)| matches(p))
            .map(|(i, _)| i)
            .collect();

        let total = filtered.len();
        let page_size = q.page_size.clamp(1, MAX_PAGE_SIZE);
        // Página 0-based; se recorta a la última página con contenido.
        let last_page = total.div_ceil(page_size as usize);
        let page = (q.page as usize).min(last_page.saturating_sub(1));
        let start = page * page_size as usize;
        let items = filtered[start..]
            .iter()
            .take(page_size as usize)
            .map(|&i| &self.perms[i])
            .collect();

        CatalogPage {
            items,
            total,
            page: page as u32,
            page_size,
        }
    }
}

/// Subcadena (insensible a mayúsculas) sobre nombre + descripciones del idioma.
fn matches_text(p: &MergedPerm, lang: Lang, needle: &str) -> bool {
    if p.name.to_lowercase().contains(needle) {
        return true;
    }
    let en = p
        .desc_en
        .as_deref()
        .is_some_and(|d| d.to_lowercase().contains(needle));
    let es = p
        .desc_es
        .as_deref()
        .is_some_and(|d| d.to_lowercase().contains(needle));
    match lang {
        Lang::En => en,
        Lang::Es => es,
        Lang::Both => en || es,
    }
}

/// Consulta de búsqueda del catálogo. Ver [`CatalogView::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogQuery {
    /// Subcadena sobre nombre + descripciones (normalizada e insensible a
    /// mayúsculas; sin plegado de acentos).
    pub text: Option<String>,
    /// En qué idioma(s) de descripción se busca el texto.
    pub lang: Lang,
    /// Filtra por límite de categoría (`id_end`, ver [`Catalog::categories`]).
    pub category: Option<u32>,
    pub kind: Option<PermKind>,
    pub teaspeak_only: Option<bool>,
    /// Incluir permisos del servidor ausentes del catálogo (por defecto NO).
    pub include_uncatalogued: bool,
    /// Incluir permisos del catálogo que el servidor conectado NO tiene
    /// (por defecto NO: lo habitual es operar sobre lo que el servidor tiene).
    pub include_absent: bool,
    /// Página 0-based; se recorta a la última página con contenido.
    pub page: u32,
    /// Tamaño de página (por defecto 50, techo 200, mínimo 1).
    pub page_size: u32,
}

impl Default for CatalogQuery {
    fn default() -> Self {
        Self {
            text: None,
            lang: Lang::Both,
            category: None,
            kind: None,
            teaspeak_only: None,
            include_uncatalogued: false,
            include_absent: false,
            page: 0,
            page_size: DEFAULT_PAGE_SIZE,
        }
    }
}

/// Página de resultados; `items` son referencias en el orden estable.
#[derive(Debug, Clone)]
pub struct CatalogPage<'a> {
    pub items: Vec<&'a MergedPerm>,
    /// Resultados totales sin paginar (para el paginado del tool).
    pub total: usize,
    pub page: u32,
    pub page_size: u32,
}

// ---------------------------------------------------------------------------
// Generación del snapshot (data/permissions_catalog.json)
// ---------------------------------------------------------------------------

/// Archivo permissionlist capturado en Fase 0 (formato de los fixtures).
#[derive(Debug, Deserialize)]
struct RawLiveFile {
    captured_at: u64,
    group_boundaries: Vec<u32>,
    permissions: Vec<RawLivePerm>,
}

#[derive(Debug, Deserialize)]
struct RawLivePerm {
    name: String,
    id: u32,
    group_id_end: u32,
    #[serde(default)]
    description: Option<String>,
}

/// Ruta por defecto del permissionlist fuente (fecha de la captura: 2026-11-26).
const LIVE_JSON_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../data/live/permissionlist_1.5.6_teaspeak.json"
);
/// CSV base TS3 embebido por el parche 0001 (MIT OR Apache-2.0).
const TS3_CSV_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../vendor/tsclientlib/utils/tsproto-structs/declarations/Permissions.csv"
);
/// Salida por defecto del regenerador (solo tests).
#[cfg(test)]
const CATALOG_OUT_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../data/permissions_catalog.json"
);

/// Fuente del snapshot, documentada en el propio JSON.
const SOURCE_NOTE: &str = "Generado desde data/live/permissionlist_1.5.6_teaspeak.json \
(permissionlist en vivo de TeaSpeak 1.5.6, modo teaspeak; las desc_en son las descripciones \
del servidor, recortadas) y vendor/tsclientlib/utils/tsproto-structs/declarations/Permissions.csv \
(nombres base TS3, MIT OR Apache-2.0; teaspeak_only = nombre normalizado ausente en ese CSV, \
que es una lista TS3 parcial: sobre-aproxima los exclusivos de TeaSpeak). \
Los ids son los del permissionlist 1.5.6 y CAMBIAN entre versiones \
(p. ej. b_group_is_permanent 162->167); en ejecucion manda el id en vivo (D6). \
Nombres normalizados sin U+0332 (la grafia que el modo ts3 inserta en 43 nombres). \
Etiquetas de categoria escritas para este proyecto inspeccionando cada rango \
(NO copiadas de TeaWeb, D22). desc_es escritas para este proyecto.";

/// Glosario de semántica de valores (campo `glossary` del JSON).
const GLOSSARY_EN: &str = "Names starting with b_ are boolean permissions (0/1); names starting \
with i_ are integers (powers or limits). A value can be negated (it subtracts the grant) and can \
set skip (the channel-group skip flag). Powers follow the TS3 model: the acting side's \
i_*_power must meet or exceed the target side's i_*_needed_*_power (>= on TeaSpeak 1.5.6), so \
a 'needed' value is the threshold the other side requires. Writing a permission passes a gate \
per target: server groups need i_server_group_modify_power (175), clients need \
i_client_permission_modify_power (201) >= the target's i_client_needed_permission_modify_power \
(202) (the same gate rules servergroupaddclient/delclient), channel groups need \
i_channel_group_member_add_power (185); on server groups the VALUE written is capped by the \
writer's own i_permission_modify_power (197). Grant halves (id|0x8000) are READ-ONLY over the \
client protocol on TeaSpeak 1.5.6: visible via permoverview (perm_explain reports the \
grant/needed row, which does not decide) but never writable or deletable. \
Targets (PermTarget): 1 server group, 2 client, 3 channel, 4 channel group, 5 client in channel.";

const GLOSSARY_ES: &str = "Los nombres que empiezan por b_ son permisos booleanos (0/1); los i_ \
son enteros (poderes o limites). Un valor puede estar negado (resta la concesion) y puede \
activar skip (el flag de salto del grupo de canal). Los poderes siguen el modelo TS3: el \
i_*_power de quien actua debe alcanzar el i_*_needed_*_power del otro lado (>= en TeaSpeak \
1.5.6), asi que un valor 'necesario' es el umbral que exige la otra parte. Escribir un permiso \
cruza una compuerta segun destino: grupos de servidor exigen i_server_group_modify_power (175), \
clientes exigen i_client_permission_modify_power (201) >= el \
i_client_needed_permission_modify_power (202) del objetivo (la misma compuerta rige \
servergroupaddclient/delclient), grupos de canal exigen i_channel_group_member_add_power (185); \
en grupos de servidor el VALOR escrito queda tapado por el i_permission_modify_power (197) de \
quien escribe. Las mitades grant (id|0x8000) son de SOLO LECTURA por el protocolo de cliente \
en TeaSpeak 1.5.6: visibles via permoverview (perm_explain las reporta como la fila \
grant/needed, que no decide) pero jamas escribibles ni borrables. Destinos (PermTarget): \
1 grupo de servidor, 2 cliente, 3 canal, 4 grupo de canal, 5 cliente en canal.";

/// Etiquetas de categoría escritas para este proyecto inspeccionando los
/// permisos de cada rango (D22: NO copiadas de TeaWeb). (id_end, EN, ES).
/// El límite 0 existe en el `permissionlist` pero no agrupa permisos.
const CATEGORY_LABELS: &[(u32, &str, &str)] = &[
    (0, "Empty", "Vacía"),
    (7, "Server instance info", "Información de la instancia"),
    (
        13,
        "Virtual server lifecycle",
        "Ciclo de vida de servidores virtuales",
    ),
    (
        18,
        "Instance administration",
        "Administración de la instancia",
    ),
    (21, "Instance settings", "Ajustes de la instancia"),
    (
        33,
        "Virtual server viewing",
        "Consulta de servidores virtuales",
    ),
    (
        48,
        "Virtual server management",
        "Gestión de servidores virtuales",
    ),
    (
        81,
        "Virtual server settings",
        "Configuración del servidor virtual",
    ),
    (
        86,
        "Channel permission framework",
        "Marco de permisos de canales",
    ),
    (88, "Channel info", "Información de canales"),
    (111, "Channel creation", "Creación de canales"),
    (132, "Channel editing", "Edición de canales"),
    (139, "Channel deletion", "Eliminación de canales"),
    (156, "Channel access", "Acceso a canales"),
    (
        166,
        "Global objects (icons, playlists, groups)",
        "Objetos globales (iconos, playlists, grupos)",
    ),
    (172, "Group listing", "Listado de grupos"),
    (174, "Group creation", "Creación de grupos"),
    (
        198,
        "Group and permission powers",
        "Poderes sobre grupos y permisos",
    ),
    (200, "Group deletion", "Eliminación de grupos"),
    (
        261,
        "Client limits, music bots and playlists",
        "Límites de cliente, music bots y playlists",
    ),
    (274, "Client info", "Información de clientes"),
    (302, "Client moderation", "Moderación de clientes"),
    (
        316,
        "Client messaging and talking",
        "Mensajería y habla de clientes",
    ),
    (
        341,
        "Video, client editing and query accounts",
        "Vídeo, edición de clientes y cuentas query",
    ),
    (359, "File transfer", "Transferencia de archivos"),
];

/// Descripciones ES escritas para este proyecto (D10), una por permiso.
/// Terminología: "poder" (power), "necesario del X" (needed_*_power del
/// objetivo), "límite", "ignorar", "ver/listar", "crear/borrar".
const DESC_ES: &[(&str, &str)] = &[
    // --- Instancia (ids 1..21) ---
    (
        "b_serverinstance_help_view",
        "Ver la ayuda de los comandos de ServerQuery",
    ),
    (
        "b_serverinstance_version_view",
        "Ver la versión global del servidor (plataforma y build)",
    ),
    (
        "b_serverinstance_info_view",
        "Ver la información global de la instancia",
    ),
    (
        "b_serverinstance_virtualserver_list",
        "Listar los servidores virtuales almacenados",
    ),
    (
        "b_serverinstance_binding_list",
        "Ver las IPs activas de la instancia (bindings)",
    ),
    (
        "b_serverinstance_permission_list",
        "Listar los permisos disponibles en la instancia",
    ),
    (
        "b_serverinstance_permission_find",
        "Buscar asignaciones de permisos por nombre o id",
    ),
    ("b_virtualserver_create", "Crear servidores virtuales"),
    ("b_virtualserver_delete", "Borrar servidores virtuales"),
    (
        "b_virtualserver_start_any",
        "Arrancar cualquier servidor virtual de la instancia",
    ),
    (
        "b_virtualserver_stop_any",
        "Parar cualquier servidor virtual de la instancia",
    ),
    (
        "b_virtualserver_change_machine_id",
        "Cambiar el id de máquina de un servidor virtual",
    ),
    (
        "b_virtualserver_change_template",
        "Editar los valores de plantilla por defecto",
    ),
    ("b_serverquery_login", "Iniciar sesión en ServerQuery"),
    (
        "b_serverinstance_textmessage_send",
        "Enviar mensajes de texto a todos los servidores virtuales a la vez",
    ),
    (
        "b_serverinstance_log_view",
        "Ver el log global del servidor",
    ),
    (
        "b_serverinstance_log_add",
        "Escribir entradas en el log global del servidor",
    ),
    ("b_serverinstance_stop", "Apagar el proceso del servidor"),
    (
        "b_serverinstance_modify_settings",
        "Modificar ajustes globales de la instancia",
    ),
    (
        "b_serverinstance_modify_querygroup",
        "Modificar los grupos por defecto de ServerQuery",
    ),
    (
        "b_serverinstance_modify_templates",
        "Modificar las plantillas por defecto de la instancia",
    ),
    // --- Servidor virtual: consulta y gestión (ids 22..48) ---
    (
        "b_virtualserver_select",
        "Seleccionar (entrar en) un servidor virtual",
    ),
    (
        "b_virtualserver_info_view",
        "Ver la información del servidor virtual",
    ),
    (
        "b_virtualserver_connectioninfo_view",
        "Ver la información de conexión del servidor virtual",
    ),
    (
        "b_virtualserver_channel_list",
        "Listar los canales del servidor virtual",
    ),
    (
        "b_virtualserver_channel_search",
        "Buscar canales por nombre",
    ),
    (
        "b_virtualserver_client_list",
        "Listar los clientes conectados",
    ),
    (
        "b_virtualserver_client_search",
        "Buscar clientes conectados por nombre",
    ),
    (
        "b_virtualserver_client_dblist",
        "Listar los clientes de la base de datos",
    ),
    (
        "b_virtualserver_client_dbsearch",
        "Buscar clientes en la base de datos",
    ),
    (
        "b_virtualserver_client_dbinfo",
        "Ver la información de base de datos de un cliente",
    ),
    (
        "b_virtualserver_permission_find",
        "Buscar permisos asignados en el servidor virtual",
    ),
    (
        "b_virtualserver_custom_search",
        "Buscar propiedades personalizadas de clientes",
    ),
    ("b_virtualserver_start", "Arrancar este servidor virtual"),
    ("b_virtualserver_stop", "Parar este servidor virtual"),
    (
        "b_virtualserver_token_list_all",
        "Listar todos los privilege keys (tokens)",
    ),
    (
        "i_virtualserver_token_limit",
        "Límite de privilege keys (tokens) del servidor",
    ),
    (
        "b_virtualserver_token_edit_all",
        "Editar privilege keys (tokens) de cualquier cliente",
    ),
    (
        "b_virtualserver_token_use",
        "Usar privilege keys (tokens) para obtener grupos",
    ),
    (
        "b_virtualserver_token_delete_all",
        "Borrar privilege keys (tokens) de cualquier cliente",
    ),
    (
        "b_virtualserver_log_view",
        "Ver el log del servidor virtual",
    ),
    (
        "b_virtualserver_log_add",
        "Escribir entradas en el log del servidor virtual",
    ),
    (
        "b_virtualserver_join_ignore_password",
        "Entrar al servidor sin conocer la contraseña",
    ),
    (
        "b_virtualserver_notify_register",
        "Registrarse para recibir notificaciones del servidor",
    ),
    (
        "b_virtualserver_notify_unregister",
        "Anular el registro de notificaciones del servidor",
    ),
    (
        "b_virtualserver_snapshot_create",
        "Crear snapshots del servidor virtual",
    ),
    (
        "b_virtualserver_snapshot_deploy",
        "Restaurar (desplegar) snapshots del servidor virtual",
    ),
    (
        "b_virtualserver_permission_reset",
        "Resetear los permisos del servidor a sus valores por defecto",
    ),
    // --- Configuración del servidor virtual (ids 49..81) ---
    (
        "b_virtualserver_modify_name",
        "Cambiar el nombre del servidor virtual",
    ),
    (
        "b_virtualserver_modify_welcomemessage",
        "Cambiar el mensaje de bienvenida",
    ),
    (
        "b_virtualserver_modify_maxchannels",
        "Cambiar el número máximo de canales",
    ),
    (
        "b_virtualserver_modify_maxclients",
        "Cambiar el número máximo de clientes (slots)",
    ),
    (
        "b_virtualserver_modify_reserved_slots",
        "Cambiar los slots reservados del servidor",
    ),
    (
        "b_virtualserver_modify_password",
        "Cambiar la contraseña del servidor virtual",
    ),
    (
        "b_virtualserver_modify_default_servergroup",
        "Cambiar el grupo de servidor por defecto",
    ),
    (
        "b_virtualserver_modify_default_musicgroup",
        "Cambiar el grupo por defecto de music bots",
    ),
    (
        "b_virtualserver_modify_default_channelgroup",
        "Cambiar el grupo de canal por defecto",
    ),
    (
        "b_virtualserver_modify_default_channeladmingroup",
        "Cambiar el grupo de admin de canal por defecto",
    ),
    (
        "b_virtualserver_modify_channel_forced_silence",
        "Cambiar los segundos de silencio forzado al entrar",
    ),
    (
        "b_virtualserver_modify_complain",
        "Cambiar los ajustes de quejas (complains)",
    ),
    (
        "b_virtualserver_modify_antiflood",
        "Cambiar los ajustes antiflood",
    ),
    (
        "b_virtualserver_modify_ft_settings",
        "Cambiar los ajustes de transferencia de archivos",
    ),
    (
        "b_virtualserver_modify_ft_quotas",
        "Cambiar las cuotas de transferencia de archivos",
    ),
    (
        "b_virtualserver_modify_hostmessage",
        "Cambiar el mensaje del host",
    ),
    (
        "b_virtualserver_modify_hostbanner",
        "Cambiar el banner del host",
    ),
    (
        "b_virtualserver_modify_hostbutton",
        "Cambiar el botón del host",
    ),
    (
        "b_virtualserver_modify_port",
        "Cambiar el puerto del servidor virtual",
    ),
    (
        "b_virtualserver_modify_host",
        "Cambiar el host (IP/dirección) del servidor virtual",
    ),
    (
        "b_virtualserver_modify_default_messages",
        "Cambiar los mensajes por defecto del servidor",
    ),
    (
        "b_virtualserver_modify_autostart",
        "Cambiar el autoarranque del servidor virtual",
    ),
    (
        "b_virtualserver_modify_needed_identity_security_level",
        "Cambiar el nivel de seguridad de identidad requerido",
    ),
    (
        "b_virtualserver_modify_priority_speaker_dimm_modificator",
        "Cambiar la atenuación aplicada a los demás cuando habla un priority speaker",
    ),
    (
        "b_virtualserver_modify_log_settings",
        "Cambiar qué se registra en el log",
    ),
    (
        "b_virtualserver_modify_min_client_version",
        "Cambiar la versión mínima de cliente aceptada",
    ),
    (
        "b_virtualserver_modify_icon_id",
        "Cambiar el icono del servidor virtual",
    ),
    (
        "b_virtualserver_modify_country_code",
        "Cambiar el código de país del servidor",
    ),
    (
        "b_virtualserver_modify_codec_encryption_mode",
        "Cambiar el modo de cifrado del canal de voz",
    ),
    (
        "b_virtualserver_modify_temporary_passwords",
        "Gestionar las contraseñas temporales del servidor",
    ),
    (
        "b_virtualserver_modify_temporary_passwords_own",
        "Gestionar las contraseñas temporales propias",
    ),
    (
        "b_virtualserver_modify_channel_temp_delete_delay_default",
        "Cambiar el retardo por defecto de borrado de canales temporales",
    ),
    (
        "b_virtualserver_modify_music_bot_limit",
        "Cambiar el límite de music bots del servidor",
    ),
    // --- Marco de permisos de canal e info (ids 82..88) ---
    (
        "i_channel_min_depth",
        "Profundidad mínima al crear subcanales en la jerarquía",
    ),
    (
        "i_channel_max_depth",
        "Profundidad máxima al crear subcanales en la jerarquía",
    ),
    (
        "b_channel_group_inheritance_end",
        "Cortar en este canal la herencia de permisos de grupos de canal",
    ),
    (
        "i_channel_permission_modify_power",
        "Poder para modificar los permisos de canales",
    ),
    (
        "i_channel_needed_permission_modify_power",
        "Poder de modificación de permisos necesario del canal",
    ),
    (
        "b_channel_info_view",
        "Ver información detallada de los canales",
    ),
    (
        "b_virtualserver_channel_permission_list",
        "Ver la lista completa de permisos de canales",
    ),
    // --- Creación de canales (ids 89..111) ---
    ("b_channel_create_child", "Crear subcanales"),
    ("b_channel_create_permanent", "Crear canales permanentes"),
    (
        "b_channel_create_semi_permanent",
        "Crear canales semipermanentes",
    ),
    ("b_channel_create_temporary", "Crear canales temporales"),
    (
        "b_channel_create_with_topic",
        "Crear canales con tema (topic)",
    ),
    (
        "b_channel_create_with_description",
        "Crear canales con descripción",
    ),
    (
        "b_channel_create_with_password",
        "Crear canales con contraseña",
    ),
    (
        "b_channel_create_modify_with_codec_opusvoice",
        "Crear/editar canales con códec Opus voz",
    ),
    (
        "b_channel_create_modify_with_codec_opusmusic",
        "Crear/editar canales con códec Opus música",
    ),
    (
        "i_channel_create_modify_with_codec_maxquality",
        "Calidad máxima de códec al crear/editar canales",
    ),
    (
        "i_channel_create_modify_with_codec_latency_factor_min",
        "Factor de latencia mínimo al crear/editar canales",
    ),
    (
        "b_channel_create_with_maxclients",
        "Crear canales con límite de clientes",
    ),
    (
        "b_channel_create_with_maxfamilyclients",
        "Crear canales con límite de clientes por familia",
    ),
    (
        "b_channel_create_with_sortorder",
        "Crear canales con orden personalizado",
    ),
    (
        "b_channel_create_with_default",
        "Crear canales y marcar uno como canal por defecto",
    ),
    (
        "b_channel_create_with_needed_talk_power",
        "Crear canales con poder de habla requerido",
    ),
    (
        "b_channel_create_modify_with_force_password",
        "Forzar contraseña al crear/editar canales",
    ),
    (
        "i_channel_create_modify_with_temp_delete_delay",
        "Retardo de borrado al crear/editar canales temporales",
    ),
    (
        "i_channel_create_modify_conversation_history_length",
        "Tamaño del historial de conversación al crear/editar canales",
    ),
    (
        "b_channel_create_modify_conversation_history_unlimited",
        "Historial de conversación ilimitado al crear/editar canales",
    ),
    (
        "b_channel_create_modify_conversation_mode_private",
        "Crear/editar canales con conversación privada",
    ),
    (
        "b_channel_create_modify_conversation_mode_public",
        "Crear/editar canales con conversación pública",
    ),
    (
        "b_channel_create_modify_conversation_mode_none",
        "Crear/editar canales sin conversación",
    ),
    // --- Edición de canales (ids 112..132) ---
    (
        "b_channel_create_modify_sidebar_mode",
        "Crear/editar el modo de barra lateral del canal",
    ),
    (
        "b_channel_modify_parent",
        "Mover canales (cambiar su canal padre)",
    ),
    (
        "b_channel_modify_make_default",
        "Marcar un canal como canal por defecto",
    ),
    (
        "b_channel_modify_make_permanent",
        "Convertir canales en permanentes",
    ),
    (
        "b_channel_modify_make_semi_permanent",
        "Convertir canales en semipermanentes",
    ),
    (
        "b_channel_modify_make_temporary",
        "Convertir canales en temporales",
    ),
    ("b_channel_modify_name", "Renombrar canales"),
    (
        "b_channel_modify_topic",
        "Cambiar el tema (topic) de los canales",
    ),
    (
        "b_channel_modify_description",
        "Cambiar la descripción de los canales",
    ),
    (
        "b_channel_modify_password",
        "Cambiar la contraseña de los canales",
    ),
    ("b_channel_modify_codec", "Cambiar el códec de los canales"),
    (
        "b_channel_modify_codec_quality",
        "Cambiar la calidad del códec",
    ),
    (
        "b_channel_modify_codec_latency_factor",
        "Cambiar el factor de latencia del códec",
    ),
    (
        "b_channel_modify_maxclients",
        "Cambiar el límite de clientes del canal",
    ),
    (
        "b_channel_modify_maxfamilyclients",
        "Cambiar el límite de clientes por familia del canal",
    ),
    (
        "b_channel_modify_sortorder",
        "Cambiar el orden del canal entre sus hermanos",
    ),
    (
        "b_channel_modify_needed_talk_power",
        "Cambiar el poder de habla requerido del canal",
    ),
    ("i_channel_modify_power", "Poder para editar canales"),
    (
        "i_channel_needed_modify_power",
        "Poder de edición necesario del canal",
    ),
    (
        "b_channel_modify_make_codec_encrypted",
        "Activar el cifrado de voz del canal",
    ),
    (
        "b_channel_modify_temp_delete_delay",
        "Cambiar el retardo de borrado de canales temporales",
    ),
    // --- Eliminación de canales (ids 133..139) ---
    (
        "b_channel_conversation_message_delete",
        "Borrar mensajes de la conversación del canal",
    ),
    ("b_channel_delete_permanent", "Borrar canales permanentes"),
    (
        "b_channel_delete_semi_permanent",
        "Borrar canales semipermanentes",
    ),
    ("b_channel_delete_temporary", "Borrar canales temporales"),
    (
        "b_channel_delete_flag_force",
        "Forzar el borrado de canales que tienen subcanales",
    ),
    ("i_channel_delete_power", "Poder para borrar canales"),
    (
        "i_channel_needed_delete_power",
        "Poder de borrado necesario del canal",
    ),
    // --- Acceso a canales (ids 140..156) ---
    ("b_channel_join_permanent", "Entrar en canales permanentes"),
    (
        "b_channel_join_semi_permanent",
        "Entrar en canales semipermanentes",
    ),
    ("b_channel_join_temporary", "Entrar en canales temporales"),
    (
        "b_channel_join_ignore_password",
        "Entrar en canales con contraseña sin conocerla",
    ),
    (
        "b_channel_join_ignore_maxclients",
        "Entrar en canales llenos (ignorar su límite)",
    ),
    ("i_channel_join_power", "Poder para entrar en canales"),
    (
        "i_channel_needed_join_power",
        "Poder de entrada necesario del canal",
    ),
    (
        "b_channel_ignore_join_power",
        "Ignorar el poder de entrada de los canales",
    ),
    ("i_channel_view_power", "Poder para ver canales en el árbol"),
    (
        "i_channel_needed_view_power",
        "Poder de visualización necesario del canal",
    ),
    (
        "b_channel_ignore_view_power",
        "Ignorar el poder de visualización de los canales",
    ),
    (
        "i_channel_subscribe_power",
        "Poder para suscribirse a canales (recibir su contenido)",
    ),
    (
        "i_channel_needed_subscribe_power",
        "Poder de suscripción necesario del canal",
    ),
    (
        "b_channel_ignore_subscribe_power",
        "Ignorar el poder de suscripción de los canales",
    ),
    (
        "i_channel_description_view_power",
        "Poder para ver descripciones de canales",
    ),
    (
        "i_channel_needed_description_view_power",
        "Poder de visualización de descripción necesario del canal",
    ),
    (
        "b_channel_ignore_description_view_power",
        "Ignorar el poder de ver descripciones de canales",
    ),
    // --- Objetos globales (ids 157..166) ---
    ("i_icon_id", "Id del icono asignado (a grupos o clientes)"),
    ("i_max_icon_filesize", "Tamaño máximo de subida de iconos"),
    (
        "i_max_playlist_size",
        "Número máximo de canciones por playlist",
    ),
    ("i_max_playlists", "Número máximo de playlists"),
    ("b_icon_manage", "Gestionar iconos (subir y borrar)"),
    (
        "b_group_is_permanent",
        "Marca el grupo como permanente (uso interno del servidor)",
    ),
    (
        "i_group_auto_update_type",
        "Tipo de auto-asignación de grupos por versión de cliente",
    ),
    (
        "i_group_auto_update_max_value",
        "Valor máximo del tipo de auto-asignación de grupos",
    ),
    ("i_group_sort_id", "Orden del grupo en la lista del cliente"),
    (
        "i_group_show_name_in_tree",
        "Mostrar el nombre del grupo junto al nick en el árbol",
    ),
    // --- Grupos: listado, creación, poderes, borrado (ids 167..200) ---
    (
        "b_virtualserver_servergroup_list",
        "Listar los grupos de servidor",
    ),
    (
        "b_virtualserver_servergroup_permission_list",
        "Ver los permisos de los grupos de servidor",
    ),
    (
        "b_virtualserver_servergroup_client_list",
        "Ver los miembros de los grupos de servidor",
    ),
    (
        "b_virtualserver_channelgroup_list",
        "Listar los grupos de canal",
    ),
    (
        "b_virtualserver_channelgroup_permission_list",
        "Ver los permisos de los grupos de canal",
    ),
    (
        "b_virtualserver_channelgroup_client_list",
        "Ver los miembros de los grupos de canal",
    ),
    (
        "b_virtualserver_servergroup_create",
        "Crear grupos de servidor",
    ),
    (
        "b_virtualserver_channelgroup_create",
        "Crear grupos de canal",
    ),
    (
        "i_server_group_modify_power",
        "Poder para editar grupos de servidor",
    ),
    (
        "i_server_group_needed_modify_power",
        "Poder de edición necesario del grupo de servidor",
    ),
    (
        "i_server_group_member_add_power",
        "Poder para añadir clientes a grupos de servidor",
    ),
    (
        "i_server_group_self_add_power",
        "Poder para añadirse a sí mismo a grupos de servidor",
    ),
    (
        "i_server_group_needed_member_add_power",
        "Poder de alta necesario del grupo de servidor",
    ),
    (
        "i_server_group_member_remove_power",
        "Poder para quitar clientes de grupos de servidor",
    ),
    (
        "i_server_group_self_remove_power",
        "Poder para quitarse a sí mismo de grupos de servidor",
    ),
    (
        "i_server_group_needed_member_remove_power",
        "Poder de baja necesario del grupo de servidor",
    ),
    (
        "i_channel_group_modify_power",
        "Poder para editar grupos de canal",
    ),
    (
        "i_channel_group_needed_modify_power",
        "Poder de edición necesario del grupo de canal",
    ),
    (
        "i_channel_group_member_add_power",
        "Poder para asignar grupos de canal a clientes",
    ),
    (
        "i_channel_group_self_add_power",
        "Poder para asignarse a sí mismo grupos de canal",
    ),
    (
        "i_channel_group_needed_member_add_power",
        "Poder de alta necesario del grupo de canal",
    ),
    (
        "i_channel_group_member_remove_power",
        "Poder para quitar grupos de canal a clientes",
    ),
    (
        "i_channel_group_self_remove_power",
        "Poder para quitarse a sí mismo grupos de canal",
    ),
    (
        "i_channel_group_needed_member_remove_power",
        "Poder de baja necesario del grupo de canal",
    ),
    (
        "i_group_member_add_power",
        "Poder genérico para añadir miembros a grupos",
    ),
    (
        "i_group_needed_member_add_power",
        "Poder de alta necesario del grupo",
    ),
    (
        "i_group_member_remove_power",
        "Poder genérico para quitar miembros de grupos",
    ),
    (
        "i_group_needed_member_remove_power",
        "Poder de baja necesario del grupo",
    ),
    ("i_group_modify_power", "Poder genérico para editar grupos"),
    (
        "i_group_needed_modify_power",
        "Poder de edición necesario del grupo",
    ),
    ("i_permission_modify_power", "Poder para modificar permisos"),
    (
        "b_permission_modify_power_ignore",
        "Ignorar los poderes ajenos al modificar permisos",
    ),
    (
        "b_virtualserver_servergroup_delete",
        "Borrar grupos de servidor",
    ),
    (
        "b_virtualserver_channelgroup_delete",
        "Borrar grupos de canal",
    ),
    // --- Cliente: límites, music bots, playlists (ids 201..261) ---
    (
        "i_client_permission_modify_power",
        "Poder para modificar permisos de clientes",
    ),
    (
        "i_client_needed_permission_modify_power",
        "Poder de modificación de permisos necesario del cliente",
    ),
    (
        "i_client_max_clones_uid",
        "Límite de clones por identidad (uid)",
    ),
    (
        "i_client_max_clones_ip",
        "Límite de conexiones simultáneas por IP",
    ),
    (
        "i_client_max_clones_hwid",
        "Límite de conexiones simultáneas por hwid",
    ),
    (
        "i_client_max_idletime",
        "Tiempo máximo de inactividad permitido (segundos)",
    ),
    ("i_client_max_avatar_filesize", "Tamaño máximo del avatar"),
    (
        "i_client_max_channel_subscriptions",
        "Límite de suscripciones a canales por cliente",
    ),
    (
        "i_client_max_channels",
        "Límite de canales que puede crear el cliente",
    ),
    (
        "i_client_max_temporary_channels",
        "Límite de canales temporales que puede crear el cliente",
    ),
    (
        "i_client_max_semi_channels",
        "Límite de canales semipermanentes que puede crear el cliente",
    ),
    (
        "i_client_max_permanent_channels",
        "Límite de canales permanentes que puede crear el cliente",
    ),
    (
        "b_client_use_priority_speaker",
        "Usar el modo priority speaker (atenua a los demás)",
    ),
    (
        "b_client_is_priority_speaker",
        "Marca al cliente como priority speaker (uso interno)",
    ),
    (
        "b_client_skip_channelgroup_permissions",
        "Saltarse los permisos del grupo de canal",
    ),
    (
        "b_client_force_push_to_talk",
        "Obligar al cliente a usar push-to-talk",
    ),
    (
        "b_client_ignore_bans",
        "Ignorar los bans (entrar aunque esté baneado)",
    ),
    ("b_client_ignore_vpn", "Ignorar el bloqueo de VPN"),
    ("b_client_ignore_antiflood", "Ignorar el antiflood"),
    (
        "b_client_enforce_valid_hwid",
        "Exigir hwid válido a los clientes",
    ),
    (
        "b_client_allow_invalid_packet",
        "Permitir al cliente enviar paquetes inválidos",
    ),
    (
        "b_client_allow_invalid_badges",
        "Permitir al cliente usar badges inválidos",
    ),
    (
        "b_client_issue_client_query_command",
        "Enviar comandos de ServerQuery desde el cliente",
    ),
    ("b_client_use_reserved_slot", "Ocupar slots reservados"),
    (
        "b_client_use_channel_commander",
        "Usar el modo channel commander",
    ),
    (
        "b_client_request_talker",
        "Pedir permiso para hablar (status talker)",
    ),
    (
        "b_client_avatar_delete_other",
        "Borrar avatares de otros clientes",
    ),
    (
        "b_client_is_sticky",
        "Marca al cliente como sticky (fijado a su canal)",
    ),
    (
        "b_client_ignore_sticky",
        "Ignorar sticky (permitir salir del canal fijado)",
    ),
    (
        "b_client_music_create_permanent",
        "Crear music bots permanentes",
    ),
    (
        "b_client_music_create_semi_permanent",
        "Crear music bots semipermanentes",
    ),
    (
        "b_client_music_create_temporary",
        "Crear music bots temporales",
    ),
    (
        "b_client_music_modify_permanent",
        "Editar music bots permanentes de otros",
    ),
    (
        "b_client_music_modify_semi_permanent",
        "Editar music bots semipermanentes de otros",
    ),
    (
        "b_client_music_modify_temporary",
        "Editar music bots temporales de otros",
    ),
    (
        "i_client_music_create_modify_max_volume",
        "Volumen máximo de los music bots que crea/edita",
    ),
    ("i_client_music_limit", "Límite de music bots del cliente"),
    (
        "i_client_music_needed_delete_power",
        "Poder de borrado necesario del music bot",
    ),
    (
        "i_client_music_delete_power",
        "Poder para borrar music bots de otros",
    ),
    (
        "i_client_music_play_power",
        "Poder para reproducir audio con music bots",
    ),
    (
        "i_client_music_needed_play_power",
        "Poder de reproducción necesario del music bot",
    ),
    (
        "i_client_music_modify_power",
        "Poder para editar music bots de otros",
    ),
    (
        "i_client_music_needed_modify_power",
        "Poder de edición necesario del music bot",
    ),
    (
        "i_client_music_rename_power",
        "Poder para renombrar music bots de otros",
    ),
    (
        "i_client_music_needed_rename_power",
        "Poder de renombrado necesario del music bot",
    ),
    (
        "b_virtualserver_playlist_permission_list",
        "Ver la lista de permisos de playlists",
    ),
    ("b_playlist_create", "Crear playlists"),
    ("i_playlist_view_power", "Poder para ver playlists"),
    (
        "i_playlist_needed_view_power",
        "Poder de visualización necesario de la playlist",
    ),
    ("i_playlist_modify_power", "Poder para editar playlists"),
    (
        "i_playlist_needed_modify_power",
        "Poder de edición necesario de la playlist",
    ),
    (
        "i_playlist_permission_modify_power",
        "Poder para editar los permisos de playlists",
    ),
    (
        "i_playlist_needed_permission_modify_power",
        "Poder de modificación de permisos necesario de la playlist",
    ),
    ("i_playlist_delete_power", "Poder para borrar playlists"),
    (
        "i_playlist_needed_delete_power",
        "Poder de borrado necesario de la playlist",
    ),
    (
        "i_playlist_song_add_power",
        "Poder para añadir canciones a playlists",
    ),
    (
        "i_playlist_song_needed_add_power",
        "Poder de adición necesario de la playlist",
    ),
    (
        "i_playlist_song_remove_power",
        "Poder para quitar canciones de playlists",
    ),
    (
        "i_playlist_song_needed_remove_power",
        "Poder de eliminación necesario de la playlist",
    ),
    (
        "i_playlist_song_move_power",
        "Poder para reordenar canciones de playlists",
    ),
    (
        "i_playlist_song_needed_move_power",
        "Poder de reordenación necesario de la playlist",
    ),
    // --- Info de clientes (ids 262..274) ---
    (
        "b_client_info_view",
        "Ver información detallada de los clientes",
    ),
    (
        "b_client_permissionoverview_view",
        "Ver el resumen de permisos de cualquier cliente",
    ),
    (
        "b_client_permissionoverview_own",
        "Ver el resumen de permisos propio",
    ),
    ("b_client_remoteaddress_view", "Ver la IP de los clientes"),
    (
        "i_client_serverquery_view_power",
        "Poder para ver clientes de ServerQuery",
    ),
    (
        "i_client_needed_serverquery_view_power",
        "Poder de visualización necesario del cliente query",
    ),
    (
        "b_client_custom_info_view",
        "Ver propiedades personalizadas de clientes",
    ),
    (
        "b_client_music_channel_list",
        "Ver los music bots de un canal",
    ),
    (
        "b_client_music_server_list",
        "Ver todos los music bots del servidor",
    ),
    (
        "i_client_music_info",
        "Poder para ver información de music bots",
    ),
    (
        "i_client_music_needed_info",
        "Poder de información necesario del music bot",
    ),
    (
        "b_virtualserver_channelclient_permission_list",
        "Ver los permisos de cliente-en-canal del servidor",
    ),
    (
        "b_virtualserver_client_permission_list",
        "Ver los permisos directos de clientes del servidor",
    ),
    // --- Moderación de clientes (ids 275..302) ---
    (
        "i_client_kick_from_server_power",
        "Poder para expulsar clientes del servidor",
    ),
    (
        "i_client_needed_kick_from_server_power",
        "Poder de expulsión necesario del cliente",
    ),
    (
        "i_client_kick_from_channel_power",
        "Poder para expulsar clientes del canal",
    ),
    (
        "i_client_needed_kick_from_channel_power",
        "Poder de expulsión de canal necesario del cliente",
    ),
    ("i_client_ban_power", "Poder para banear clientes"),
    (
        "i_client_needed_ban_power",
        "Poder de baneo necesario del cliente",
    ),
    (
        "i_client_move_power",
        "Poder para mover clientes entre canales",
    ),
    (
        "i_client_needed_move_power",
        "Poder de movimiento necesario del cliente",
    ),
    (
        "i_client_complain_power",
        "Poder para presentar quejas (complains)",
    ),
    (
        "i_client_needed_complain_power",
        "Poder de quejas necesario del cliente",
    ),
    ("b_client_complain_list", "Ver las quejas recibidas"),
    (
        "b_client_complain_delete_own",
        "Borrar las quejas que uno mismo envió",
    ),
    (
        "b_client_complain_delete",
        "Borrar quejas de cualquier cliente",
    ),
    ("b_client_ban_list", "Ver los bans del servidor"),
    (
        "b_client_ban_list_global",
        "Ver los bans globales de la instancia",
    ),
    (
        "b_client_ban_trigger_list",
        "Ver la lista de bans automáticos por triggers",
    ),
    ("b_client_ban_create", "Banear clientes en este servidor"),
    (
        "b_client_ban_create_global",
        "Banear clientes en toda la instancia",
    ),
    ("b_client_ban_name", "Banear por nombre de cliente"),
    ("b_client_ban_ip", "Banear por IP"),
    (
        "b_client_ban_hwid",
        "Banear por hwid (identidad de máquina)",
    ),
    ("b_client_ban_edit", "Editar bans de este servidor"),
    (
        "b_client_ban_edit_global",
        "Editar bans globales de la instancia",
    ),
    (
        "b_client_ban_delete_own",
        "Borrar los bans creados por uno mismo",
    ),
    ("b_client_ban_delete", "Borrar bans de este servidor"),
    (
        "b_client_ban_delete_own_global",
        "Borrar los bans globales creados por uno mismo",
    ),
    (
        "b_client_ban_delete_global",
        "Borrar bans globales de la instancia",
    ),
    (
        "i_client_ban_max_bantime",
        "Duración máxima de ban (segundos)",
    ),
    // --- Mensajería y habla (ids 303..316) ---
    (
        "i_client_private_textmessage_power",
        "Poder para enviar mensajes privados",
    ),
    (
        "i_client_needed_private_textmessage_power",
        "Poder de mensajería privada necesario del cliente",
    ),
    (
        "b_client_even_textmessage_send",
        "Enviarse mensajes de texto a sí mismo",
    ),
    (
        "b_client_server_textmessage_send",
        "Enviar mensajes a todo el servidor",
    ),
    (
        "b_client_channel_textmessage_send",
        "Enviar mensajes al canal",
    ),
    (
        "b_client_offline_textmessage_send",
        "Enviar mensajes offline",
    ),
    ("i_client_talk_power", "Poder de habla del cliente"),
    (
        "i_client_needed_talk_power",
        "Poder de habla necesario del canal",
    ),
    ("i_client_poke_power", "Poder para hacer pokes"),
    (
        "i_client_needed_poke_power",
        "Poder de poke necesario del cliente",
    ),
    (
        "i_client_poke_max_clients",
        "Límite de clientes a los que se puede pokear a la vez",
    ),
    (
        "b_client_set_flag_talker",
        "Conceder o quitar el flag de talker",
    ),
    (
        "i_client_whisper_power",
        "Poder para hacer whisper (susurro)",
    ),
    (
        "i_client_needed_whisper_power",
        "Poder de whisper necesario del cliente",
    ),
    // --- Vídeo, edición de cliente, cuentas query (ids 317..341) ---
    ("b_video_screen", "Compartir su pantalla (vídeo)"),
    ("b_video_camera", "Compartir su cámara (vídeo)"),
    ("i_video_max_kbps", "Ancho de banda máximo de vídeo (kbps)"),
    ("i_video_max_streams", "Límite total de streams de vídeo"),
    (
        "i_video_max_screen_streams",
        "Límite de streams de pantalla",
    ),
    ("i_video_max_camera_streams", "Límite de streams de cámara"),
    (
        "b_client_modify_description",
        "Cambiar la descripción de otros clientes",
    ),
    (
        "b_client_modify_own_description",
        "Cambiar la descripción propia",
    ),
    (
        "b_client_use_bbcode_any",
        "Usar cualquier BBCode en mensajes",
    ),
    ("b_client_use_bbcode_url", "Usar BBCode de enlaces (url)"),
    ("b_client_use_bbcode_image", "Usar BBCode de imágenes"),
    (
        "b_client_modify_dbproperties",
        "Editar propiedades de base de datos de clientes",
    ),
    (
        "b_client_delete_dbproperties",
        "Borrar propiedades de base de datos de clientes",
    ),
    (
        "b_client_create_modify_serverquery_login",
        "Crear y editar cuentas de ServerQuery",
    ),
    (
        "b_client_query_create",
        "Crear cuentas de ServerQuery de cualquier usuario",
    ),
    (
        "b_client_query_create_own",
        "Crear su propia cuenta de ServerQuery",
    ),
    (
        "b_client_query_list",
        "Listar todas las cuentas de ServerQuery",
    ),
    (
        "b_client_query_list_own",
        "Listar sus propias cuentas de ServerQuery",
    ),
    (
        "b_client_query_rename",
        "Renombrar cuentas de ServerQuery de otros",
    ),
    (
        "b_client_query_rename_own",
        "Renombrar sus propias cuentas de ServerQuery",
    ),
    (
        "b_client_query_change_password",
        "Cambiar la contraseña de cuentas query de otros",
    ),
    (
        "b_client_query_change_own_password",
        "Cambiar la contraseña de sus propias cuentas query",
    ),
    (
        "b_client_query_change_password_global",
        "Cambiar la contraseña de cuentas query globalmente",
    ),
    (
        "b_client_query_delete",
        "Borrar cuentas de ServerQuery de otros",
    ),
    (
        "b_client_query_delete_own",
        "Borrar sus propias cuentas de ServerQuery",
    ),
    // --- Transferencia de archivos (ids 342..359) ---
    (
        "b_ft_ignore_password",
        "Transferir archivos de canales con contraseña sin conocerla",
    ),
    (
        "b_ft_transfer_list",
        "Ver la lista de transferencias activas",
    ),
    ("i_ft_file_upload_power", "Poder para subir archivos"),
    (
        "i_ft_needed_file_upload_power",
        "Poder de subida necesario del canal",
    ),
    ("i_ft_file_download_power", "Poder para descargar archivos"),
    (
        "i_ft_needed_file_download_power",
        "Poder de descarga necesario del canal",
    ),
    ("i_ft_file_delete_power", "Poder para borrar archivos"),
    (
        "i_ft_needed_file_delete_power",
        "Poder de borrado necesario del canal",
    ),
    ("i_ft_file_rename_power", "Poder para renombrar archivos"),
    (
        "i_ft_needed_file_rename_power",
        "Poder de renombrado necesario del canal",
    ),
    (
        "i_ft_file_browse_power",
        "Poder para explorar los archivos de los canales",
    ),
    (
        "i_ft_needed_file_browse_power",
        "Poder de exploración necesario del canal",
    ),
    (
        "i_ft_directory_create_power",
        "Poder para crear directorios",
    ),
    (
        "i_ft_needed_directory_create_power",
        "Poder de creación de directorios necesario del canal",
    ),
    (
        "i_ft_quota_mb_download_per_client",
        "Cuota de descarga por cliente (MB)",
    ),
    (
        "i_ft_quota_mb_upload_per_client",
        "Cuota de subida por cliente (MB)",
    ),
    (
        "i_ft_max_bandwidth_download",
        "Ancho de banda máximo de descarga",
    ),
    (
        "i_ft_max_bandwidth_upload",
        "Ancho de banda máximo de subida",
    ),
];

/// Formato del JSON generado (orden de campos estable con serde).
#[derive(Serialize)]
struct CatalogFile {
    schema_version: u32,
    source: String,
    generated_at: String,
    glossary: GlossaryFile,
    categories: Vec<CategoryFile>,
    permissions: Vec<PermFile>,
}

#[derive(Serialize)]
struct GlossaryFile {
    en: String,
    es: String,
}

#[derive(Serialize)]
struct CategoryFile {
    id_end: u32,
    label_en: String,
    label_es: String,
}

#[derive(Serialize)]
struct PermFile {
    name: String,
    id: u32,
    kind: PermKind,
    category_id_end: u32,
    teaspeak_only: bool,
    desc_en: String,
    desc_es: String,
}

/// Genera el JSON del catálogo a partir de las fuentes factuales del repo:
///
/// * `permissionlist` en vivo 1.5.6 (modo teaspeak) — nombres, ids,
///   límites de categoría y descripciones EN del servidor (por defecto
///   `LIVE_JSON_PATH`, overridable con `CATALOG_LIVE_JSON`).
/// * `Permissions.csv` base TS3 — para `teaspeak_only` (por defecto
///   `TS3_CSV_PATH`, overridable con `CATALOG_TS3_CSV`).
/// * [`CATEGORY_LABELS`] y [`DESC_ES`] — contenido propio del proyecto.
///
/// `generated_at` es la fecha (UTC) de la captura fuente; se puede fijar con
/// `CATALOG_GENERATED_AT` (YYYY-MM-DD). La salida es determinista: regenerar
/// reproduce el archivo committed byte a byte. Solo sirve para regenerar el
/// snapshot; el binario normal usa [`Catalog::embedded`].
///
/// Falla ruidosamente si falta una desc ES, si hay nombres duplicados o si
/// los límites no tienen etiqueta: nunca genera un catálogo incompleto.
pub fn generate_catalog_json() -> String {
    let live_path = env_or("CATALOG_LIVE_JSON", LIVE_JSON_PATH);
    let csv_path = env_or("CATALOG_TS3_CSV", TS3_CSV_PATH);
    let raw: RawLiveFile =
        serde_json::from_str(&std::fs::read_to_string(&live_path).unwrap_or_else(|e| {
            panic!("no se pudo leer {live_path} (override: CATALOG_LIVE_JSON): {e}")
        }))
        .unwrap_or_else(|e| panic!("{live_path} no es un permissionlist válido: {e}"));

    let ts3_names = read_ts3_csv_names(&csv_path);

    let generated_at =
        std::env::var("CATALOG_GENERATED_AT").unwrap_or_else(|_| date_from_unix(raw.captured_at));

    // Nombres normalizados únicos (regresión: un duplicado rompe el índice).
    let mut seen = HashSet::new();
    let mut perms: Vec<PermFile> = Vec::with_capacity(raw.permissions.len());
    for p in &raw.permissions {
        let name = Catalog::normalize(&p.name);
        if !seen.insert(name.clone()) {
            panic!("nombre de permiso duplicado tras normalizar: {name}");
        }
        let desc_en = clean_desc(p.description.as_deref())
            .unwrap_or_else(|| panic!("{name} sin descripción del servidor: escríbela a mano"));
        let desc_es = desc_es_for(&name)
            .unwrap_or_else(|| panic!("falta desc_es para {name}: añádela a DESC_ES"));
        perms.push(PermFile {
            id: p.id,
            kind: PermKind::from_name(&name),
            category_id_end: p.group_id_end,
            teaspeak_only: !ts3_names.contains(&name),
            name,
            desc_en,
            desc_es,
        });
    }
    perms.sort_by(|a, b| {
        a.category_id_end
            .cmp(&b.category_id_end)
            .then_with(|| a.name.cmp(&b.name))
    });

    // Límites de categoría: fusionar duplicados consecutivos, mantener orden.
    let mut categories: Vec<CategoryFile> = Vec::new();
    for b in &raw.group_boundaries {
        if categories.last().map(|c| c.id_end) == Some(*b) {
            continue;
        }
        let (label_en, label_es) = CATEGORY_LABELS
            .iter()
            .find(|(id, _, _)| id == b)
            .map(|(_, en, es)| ((*en).to_string(), (*es).to_string()))
            .unwrap_or_else(|| panic!("límite de categoría {b} sin etiqueta en CATEGORY_LABELS"));
        categories.push(CategoryFile {
            id_end: *b,
            label_en,
            label_es,
        });
    }

    let file = CatalogFile {
        schema_version: SCHEMA_VERSION,
        source: SOURCE_NOTE.to_string(),
        generated_at,
        glossary: GlossaryFile {
            en: GLOSSARY_EN.to_string(),
            es: GLOSSARY_ES.to_string(),
        },
        categories,
        permissions: perms,
    };
    let mut json = serde_json::to_string_pretty(&file).expect("el catálogo siempre serializa");
    json.push('\n');
    json
}

/// desc ES de un nombre normalizado (None si falta en [`DESC_ES`]).
fn desc_es_for(normalized: &str) -> Option<String> {
    DESC_ES
        .iter()
        .find(|(n, _)| *n == normalized)
        .map(|(_, es)| (*es).to_string())
}

/// Descripción EN limpia: trim (los fixtures verificados están limpios de
/// artefactos de codificación; se conservan tal cual, son datos del servidor).
fn clean_desc(desc: Option<&str>) -> Option<String> {
    desc.map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_string)
}

/// Nombres (normalizados) del CSV base TS3; solo importa la primera columna.
fn read_ts3_csv_names(path: &str) -> HashSet<String> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("no se pudo leer {path} (override: CATALOG_TS3_CSV): {e}"));
    text.lines()
        .skip(1) // cabecera name,doc
        .filter_map(|line| line.split(',').next())
        .filter(|name| !name.is_empty())
        .map(Catalog::normalize)
        .collect()
}

/// Fecha UTC (YYYY-MM-DD) de un instante epoch, sin dependencias externas
/// (algoritmo civil de Howard Hinnant, dominio público).
fn date_from_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Variable de entorno con valor por defecto (ignora vacías).
fn env_or(var: &str, default: &str) -> String {
    match std::env::var(var) {
        Ok(v) if !v.trim().is_empty() => v,
        _ => default.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Ruta absoluta a un archivo del workspace desde el manifest del crate.
    fn workspace_file(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(rel)
    }

    /// Los perms de un fixture permissionlist de data/live/.
    fn read_live_perms(rel: &str) -> Vec<LivePermission> {
        let path = workspace_file(rel);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "no se pudo leer {}: {e} (fases 0.x deben haber corrido)",
                path.display()
            )
        });
        let raw: RawLiveFile = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{rel} no es un permissionlist válido: {e}"));
        raw.permissions
            .into_iter()
            .map(|p| LivePermission {
                name: p.name,
                id: p.id,
                desc: p.description,
            })
            .collect()
    }

    /// View fusionado con el permissionlist 1.5.6 (todo presente).
    fn view_156() -> CatalogView {
        CatalogView::merge(
            Catalog::embedded(),
            &read_live_perms("data/live/permissionlist_1.5.6_teaspeak.json"),
        )
    }

    /// View fusionado con el servidor REAL 1.4.22 (sin familia de vídeo).
    fn view_1422() -> CatalogView {
        CatalogView::merge(
            Catalog::embedded(),
            &read_live_perms("data/live/permissionlist_1.4.22-beta-1601831390_teaspeak.json"),
        )
    }

    /// Nombres exactos que llegan con U+0332 en modo ts3 (documentados en
    /// docs/mode-comparison.md; el fixture los trae).
    fn ts3_list_with_graphemes(rel: &str) -> Vec<(String, String)> {
        let path = workspace_file(rel);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "no se pudo leer {}: {e} (fases 0.x deben haber corrido)",
                path.display()
            )
        });
        let raw: RawLiveFile = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{rel} no es un permissionlist válido: {e}"));
        raw.permissions
            .into_iter()
            .map(|p| {
                let norm = Catalog::normalize(&p.name);
                (p.name, norm)
            })
            .collect()
    }

    #[test]
    fn embedded_parses_with_expected_counts() {
        let cat = Catalog::embedded();
        assert_eq!(cat.schema_version, 1);
        // El conteo coincide con el JSON crudo embebido.
        let raw: serde_json::Value =
            serde_json::from_str(EMBEDDED_CATALOG_JSON).expect("el JSON embebido es válido");
        let raw_count = raw["permissions"]
            .as_array()
            .expect("permissions es array")
            .len();
        assert_eq!(cat.perms.len(), raw_count);
        assert_eq!(cat.perms.len(), 359, "359 perms del permissionlist 1.5.6");
        // 26 límites del servidor con el 21 duplicado → 25 categorías.
        assert_eq!(cat.categories.len(), 25);
        // La suma de conteos por categoría cubre todo el catálogo.
        let total: usize = cat.categories().iter().map(|(_, _, _, n)| n).sum();
        assert_eq!(total, cat.perms.len());
    }

    #[test]
    fn all_perms_have_both_descriptions_and_clean_names() {
        for p in &Catalog::embedded().perms {
            assert!(
                !p.name.contains(COMBINING_LOW_LINE),
                "{} trae U+0332",
                p.name
            );
            assert!(
                p.desc_en.as_deref().is_some_and(|d| !d.trim().is_empty()),
                "{} sin desc_en",
                p.name
            );
            assert!(
                p.desc_es.as_deref().is_some_and(|d| !d.trim().is_empty()),
                "{} sin desc_es",
                p.name
            );
        }
    }

    /// Regresión permanente (aceptación 2.3): los 5 exclusivos de Fase 0
    /// existen con desc EN y ES y teaspeak_only = true.
    #[test]
    fn regression_fase0_teaspeak_exclusives() {
        let cat = Catalog::embedded();
        for name in [
            "b_client_music_create_temporary",
            "b_playlist_create",
            "b_video_screen",
            "i_client_max_channels",
            "b_client_query_create",
        ] {
            let p = cat
                .get(name)
                .unwrap_or_else(|| panic!("{name} falta en el catálogo"));
            assert!(p.teaspeak_only, "{name} debería ser teaspeak_only");
            assert!(
                p.desc_en.as_deref().is_some_and(|d| !d.trim().is_empty()),
                "{name} sin desc_en"
            );
            assert!(
                p.desc_es.as_deref().is_some_and(|d| !d.trim().is_empty()),
                "{name} sin desc_es"
            );
        }
    }

    /// Convenio de tipos TS3 sobre TODA la lista: ningún b_* Int, ningún i_* Bool.
    #[test]
    fn kind_convention_holds_for_whole_list() {
        for p in &Catalog::embedded().perms {
            match p.kind {
                PermKind::Bool => {
                    assert!(p.name.starts_with("b_"), "{} es Bool pero no b_*", p.name)
                }
                PermKind::Int => assert!(p.name.starts_with("i_"), "{} es Int pero no i_*", p.name),
            }
        }
    }

    #[test]
    fn normalize_strips_only_combining_low_line() {
        assert_eq!(
            Catalog::normalize("b_virtualserver_modify_default_music\u{0332}group"),
            "b_virtualserver_modify_default_musicgroup"
        );
        assert_eq!(
            Catalog::normalize("  i_max_playlists\u{0332} "),
            "i_max_playlists"
        );
        // No hay plegado de acentos: solo U+0332 y trim.
        assert_eq!(Catalog::normalize("i_áccent"), "i_áccent");
        assert_eq!(Catalog::normalize("B_upper"), "B_upper");
    }

    /// Los 43 nombres con U+0332 del modo ts3 normalizan a perms del catálogo:
    /// TODO nombre del fixture ts3 (normalizado) existe en el catálogo.
    #[test]
    fn ts3_grapheme_names_map_to_catalog() {
        let cat = Catalog::embedded();
        let pairs = ts3_list_with_graphemes("data/live/permissionlist_1.5.6_ts3.json");
        assert_eq!(pairs.len(), 359);
        let with_grapheme = pairs
            .iter()
            .filter(|(raw, _)| raw.contains(COMBINING_LOW_LINE))
            .count();
        assert_eq!(
            with_grapheme, 43,
            "deben ser los 43 nombres con U+0332 documentados"
        );
        for (raw, norm) in &pairs {
            assert!(
                cat.get(norm).is_some(),
                "el nombre ts3 {raw:?} normaliza a {norm:?} que NO está en el catálogo"
            );
        }
    }

    /// Con el permissionlist 1.5.6 (la fuente del catálogo): 100 % presente,
    /// 0 uncatalogued, y el id en vivo manda en cada entrada.
    #[test]
    fn merge_covers_whole_live_list_156() {
        let live = read_live_perms("data/live/permissionlist_1.5.6_teaspeak.json");
        let view = view_156();
        assert_eq!(view.perms().len(), 359);
        assert!(view.perms().iter().all(|p| p.present_on_server));
        assert_eq!(view.perms().iter().filter(|p| p.uncatalogued).count(), 0);
        assert_eq!(
            view.perms().iter().filter(|p| !p.present_on_server).count(),
            0
        );
        // Orden estable: categoría ascendente y nombre dentro de categoría.
        assert!(
            view.perms()
                .windows(2)
                .all(|w| (w[0].category_id_end, w[0].name.as_str())
                    <= (w[1].category_id_end, w[1].name.as_str()))
        );
        // El vivo manda: cada permiso fusionado lleva el id del permissionlist.
        for lp in &live {
            let merged = view
                .get(&lp.name)
                .unwrap_or_else(|| panic!("{} falta tras fusionar", lp.name));
            assert_eq!(merged.live_id, Some(lp.id));
            assert_eq!(merged.id, Some(lp.id));
        }
    }

    /// Con el servidor REAL 1.4.22: los 11 permisos solo-locales (familia de
    /// vídeo incluida) quedan present_on_server = false, y los 10 permisos
    /// solo-del-real (documentados en docs/mode-comparison.md) entran como
    /// uncatalogued porque el catálogo 1.5.6 no los conoce. Nada rompe.
    #[test]
    fn merge_marks_video_family_absent_on_1422() {
        let view = view_1422();
        // 359 del catálogo + 10 del real que el catálogo no conoce.
        assert_eq!(view.perms().len(), 369);
        assert_eq!(
            view.perms().iter().filter(|p| p.present_on_server).count(),
            358 // todo el permissionlist real (uncatalogued también está presente)
        );
        assert_eq!(view.perms().iter().filter(|p| p.uncatalogued).count(), 10);
        for name in [
            "b_video_screen",
            "b_video_camera",
            "i_video_max_kbps",
            "i_video_max_streams",
            "i_video_max_screen_streams",
            "i_video_max_camera_streams",
        ] {
            let p = view
                .get(name)
                .unwrap_or_else(|| panic!("{name} falta en el catálogo"));
            assert!(!p.present_on_server, "{name} no existe en 1.4.22");
            assert_eq!(p.live_id, None);
            assert!(p.desc_es.is_some(), "el catálogo sigue describiendo {name}");
        }
        // Los 10 solo-del-real son exactamente uncatalogued y presentes.
        for name in [
            "b_virtualserver_select_godmode",
            "b_virtualserver_token_list",
            "b_virtualserver_token_add",
            "b_virtualserver_token_delete",
            "b_virtualserver_modify_weblist",
            "b_channel_create_private",
            "b_channel_create_modify_with_codec_speex8",
            "b_channel_create_modify_with_codec_speex16",
            "b_channel_create_modify_with_codec_speex32",
            "b_channel_create_modify_with_codec_celtmono48",
        ] {
            let p = view
                .get(name)
                .unwrap_or_else(|| panic!("{name} debería estar en el view"));
            assert!(
                p.uncatalogued && p.present_on_server,
                "{name} debería ser uncatalogued"
            );
            assert_eq!(p.category_id_end, UNCATALOGUED_CATEGORY);
            assert!(p.live_id.is_some());
        }
    }

    /// Permiso del servidor desconocido para el catálogo: uncatalogued = true,
    /// excluido por defecto en la búsqueda, incluido con include_uncatalogued.
    #[test]
    fn merge_flags_uncatalogued_from_synthetic_list() {
        let live = vec![
            LivePermission {
                name: "b_channel_create_temporary".into(),
                id: 777,
                desc: Some("id del vivo que manda".into()),
            },
            LivePermission {
                name: "b_fake_totally_unknown".into(),
                id: 999,
                desc: None,
            },
        ];
        let view = CatalogView::merge(Catalog::embedded(), &live);
        assert_eq!(view.perms().len(), 360);

        let fake = view
            .get("b_fake_totally_unknown")
            .expect("el desconocido entra al view");
        assert!(fake.uncatalogued && fake.present_on_server);
        assert_eq!(fake.category_id_end, UNCATALOGUED_CATEGORY);
        assert_eq!(fake.kind, PermKind::Bool);
        assert_eq!(fake.live_id, Some(999));
        assert_eq!(fake.id, None);

        // El vivo manda también en descs e ids de permisos conocidos.
        let known = view.get("b_channel_create_temporary").expect("conocido");
        assert_eq!(known.id, Some(777));
        assert_eq!(known.desc_en.as_deref(), Some("id del vivo que manda"));

        let q_all = CatalogQuery {
            text: Some("totally_unknown".into()),
            ..CatalogQuery::default()
        };
        assert_eq!(
            view.search(&q_all).total,
            0,
            "uncatalogued excluido por defecto"
        );
        let q_uncat = CatalogQuery {
            text: Some("totally_unknown".into()),
            include_uncatalogued: true,
            ..Default::default()
        };
        let page = view.search(&q_uncat);
        assert_eq!(page.total, 1);
        assert!(
            page.items
                .iter()
                .any(|p| p.name == "b_fake_totally_unknown")
        );
    }

    /// El mismo permiso se encuentra por texto EN y por texto ES.
    #[test]
    fn search_finds_by_english_and_spanish() {
        let view = view_156();
        let en = CatalogQuery {
            text: Some("SHOW HIS SCREEN".into()),
            lang: Lang::En,
            ..Default::default()
        };
        let es = CatalogQuery {
            text: Some("compartir su pantalla".into()),
            lang: Lang::Es,
            ..Default::default()
        };
        let en_page = view.search(&en);
        let es_page = view.search(&es);
        assert!(
            en_page.items.iter().any(|p| p.name == "b_video_screen"),
            "EN: {:?}",
            en_page
                .items
                .iter()
                .map(|p| p.name.clone())
                .collect::<Vec<_>>()
        );
        assert!(
            es_page.items.iter().any(|p| p.name == "b_video_screen"),
            "ES: {:?}",
            es_page
                .items
                .iter()
                .map(|p| p.name.clone())
                .collect::<Vec<_>>()
        );
        // El idioma también restringe: ES no encuentra por la desc EN sola.
        let en_only_word = CatalogQuery {
            text: Some("permdesc_en_marker".into()),
            lang: Lang::Es,
            ..Default::default()
        };
        assert_eq!(view.search(&en_only_word).total, 0);
    }

    #[test]
    fn search_filters_kind_category_teaspeak_only() {
        let view = view_156();
        // kind
        let bools = view.search(&CatalogQuery {
            kind: Some(PermKind::Bool),
            page_size: 200,
            ..Default::default()
        });
        assert!(bools.total > 100);
        assert!(bools.items.iter().all(|p| p.kind == PermKind::Bool));
        let ints = view.search(&CatalogQuery {
            kind: Some(PermKind::Int),
            page_size: 200,
            ..Default::default()
        });
        assert!(ints.items.iter().all(|p| p.kind == PermKind::Int));
        assert_eq!(bools.total + ints.total, 359);
        // category 261: 61 perms según el permissionlist
        let cat261 = view.search(&CatalogQuery {
            category: Some(261),
            page_size: 200,
            ..Default::default()
        });
        assert_eq!(cat261.total, 61);
        assert!(cat261.items.iter().all(|p| p.category_id_end == 261));
        // teaspeak_only
        let tea = view.search(&CatalogQuery {
            teaspeak_only: Some(true),
            page_size: 200,
            ..Default::default()
        });
        assert_eq!(tea.total, 122, "teaspeak_only vs Permissions.csv");
        assert!(tea.items.iter().all(|p| p.teaspeak_only));
        let base = view.search(&CatalogQuery {
            teaspeak_only: Some(false),
            page_size: 200,
            ..Default::default()
        });
        assert_eq!(base.total, 359 - 122);
        // combinado
        let combo = view.search(&CatalogQuery {
            category: Some(261),
            teaspeak_only: Some(true),
            page_size: 200,
            ..Default::default()
        });
        assert!(
            combo
                .items
                .iter()
                .all(|p| p.category_id_end == 261 && p.teaspeak_only)
        );
    }

    /// Paginación estable y recorte de página.
    #[test]
    fn search_pagination_is_stable_and_clamps() {
        let view = view_156();
        let q = |page| CatalogQuery {
            page,
            page_size: 7,
            ..Default::default()
        };
        let page0 = view.search(&q(0));
        let page1 = view.search(&q(1));
        assert_eq!(page0.total, 359);
        assert_eq!(page0.items.len(), 7);
        // La página 1 empieza exactamente donde acabó la 0.
        let all = view.perms();
        assert_eq!(page0.items[0].name, all[0].name);
        assert_eq!(page0.items[6].name, all[6].name);
        assert_eq!(page1.items[0].name, all[7].name);
        // Página lejana: se recorta a la última con contenido (359/7 → 52 páginas).
        let last = view.search(&q(9999));
        assert_eq!(last.page, 51);
        assert_eq!(last.items.len(), 359 - 51 * 7);
        assert_eq!(last.total, 359);
        // Página sin resultados si total == 0: no entra en pánico.
        let empty = view.search(&CatalogQuery {
            text: Some("inexistente_xyz".into()),
            ..Default::default()
        });
        assert_eq!(empty.total, 0);
        assert!(empty.items.is_empty());
    }

    /// Por defecto la búsqueda excluye ausentes (1.4.22 no tiene vídeo);
    /// con include_absent se ven los 359.
    #[test]
    fn search_excludes_absent_by_default() {
        let view = view_1422();
        let present = view.search(&CatalogQuery::default());
        assert_eq!(present.total, 348);
        let everything = view.search(&CatalogQuery {
            include_absent: true,
            ..Default::default()
        });
        assert_eq!(everything.total, 359);
    }

    #[test]
    fn categories_labels_and_counts() {
        let cat = Catalog::embedded();
        let cats = cat.categories();
        assert_eq!(cats.len(), 25);
        assert_eq!(
            cats[0],
            (0, "Empty", "Vacía", 0),
            "el límite 0 no agrupa permisos"
        );
        assert_eq!(cats.last().copied().map(|(id, _, _, _)| id), Some(359));
        assert!(
            cats.iter()
                .all(|(_, en, es, _)| !en.is_empty() && !es.is_empty())
        );
        let counts: Vec<(u32, usize)> = cats.iter().map(|(id, _, _, n)| (*id, *n)).collect();
        assert!(
            counts.contains(&(261, 61)),
            "categoría 261 = 61 perms: {counts:?}"
        );
        assert!(counts.contains(&(7, 7)));
        let total: usize = cats.iter().map(|(_, _, _, n)| n).sum();
        assert_eq!(total, 359);
    }

    /// Regenera `data/permissions_catalog.json`.
    ///
    /// Ejecutar UNA vez tras editar fuentes (por ejemplo DESC_ES o las
    /// etiquetas) dentro del dev container:
    ///
    /// ```sh
    /// docker compose -f dev.compose.yml run --rm dev bash -lc \
    ///   'BOT_EDICION_CATALOG_OUT=/work/data/permissions_catalog.json \
    ///    cargo test -p bed-core --lib regen_catalog_snapshot -- --ignored'
    /// ```
    ///
    /// La salida es determinista (generated_at sale de la fecha de captura),
    /// así que regenerar sin cambios reproduce el archivo committed byte a
    /// byte. Overridables: `BOT_EDICION_CATALOG_OUT` (esta ruta),
    /// `CATALOG_LIVE_JSON`, `CATALOG_TS3_CSV`, `CATALOG_GENERATED_AT`.
    #[test]
    #[ignore = "regenera data/permissions_catalog.json; correr con --ignored"]
    fn regen_catalog_snapshot() {
        let out = env_or("BOT_EDICION_CATALOG_OUT", CATALOG_OUT_PATH);
        let json = generate_catalog_json();
        std::fs::write(&out, json).unwrap_or_else(|e| panic!("no se pudo escribir {out}: {e}"));
        println!("catálogo regenerado en {out}");
    }
}
