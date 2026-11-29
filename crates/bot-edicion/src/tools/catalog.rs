//! Herramientas de catálogo (tarea 5.4): permissions_search, permission_get,
//! permissions_categories y perm_explain + los textos de los dos RECURSOS MCP
//! (`botedicion://catalog/permissions` y `botedicion://profiles/<perfil>/permissions`,
//! servidos desde `server.rs`, que sólo añade los métodos `resources/*`).
//!
//! Patrón (ver `tools/read.rs`): cores testeables separados de los wrappers
//! `#[tool]` finos (`tool_ctx → connected → core → Json`). Toda la lógica de
//! búsqueda/fusión vive en `bed_core::catalog` (API completa) y la de
//! explicación en `bed_core::explain`; aquí sólo se mapean argumentos,
//! se arma la salida estructurada y se calculan sugerencias locales
//! ("did you mean", misma técnica de normalize + Levenshtein que `explain.rs`,
//! que no expone la suya).
//!
//! # Diseño testeable (5.4)
//!
//! 1. **Mapeo de argumentos** (`catalog_query_from_args`): args JSON →
//!    [`CatalogQuery`] (defaults: lang both, page 0, page_size 50; los
//!    CLAMPS —page_size ≤ 200, página recortada— los aplica
//!    `CatalogView::search` y se prueban sobre la salida).
//! 2. **Cores** sobre `&CatalogView` (la vista MERGED del perfil activo, D8)
//!    o `&impl ServerApi` (`perm_explain_core`): puras o casi, sin tocar la
//!    conexión.
//! 3. **Sugerencias** (`suggest_permissions`): normalize + prefijo +
//!    Levenshtein con corte 4, máximo 3, para el error visible de
//!    `permission_get`.
//! 4. **Recursos**: `catalog_resource_text` (catálogo estático embebido) y
//!    `profile_permissions_resource_text` (vista merged COMPACTA: total,
//!    uncatalogued y los primeros 200 nombres — los recursos MCP deben
//!    quedarse pequeños; el browsing completo es trabajo de
//!    `permissions_search`).
//! 5. **Tests offline** (`#[cfg(test)]`): `CatalogView` sintética construida
//!    con `Catalog::embedded()` + el fixture vivo
//!    `data/live/permissionlist_1.5.6_teaspeak.json` (parseado igual que los
//!    tests 2.3 de bed-core) y `FakeServer` para `perm_explain_core`.

use std::collections::HashMap;

use bed_core::api::ServerApi;
use bed_core::catalog::{
    Catalog, CatalogQuery, CatalogView, DEFAULT_PAGE_SIZE, Lang, MergedPerm, PermKind,
    UNCATALOGUED_CATEGORY,
};
use bed_core::explain::{PermExplanation, Verdict, explain_permission};
use bed_core::resolve::{ChannelRef, ClientLookup, ResolveError, resolve_channel, resolve_client};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{Json, tool, tool_router};
use serde::{Deserialize, Serialize};

use crate::server::BotServer;
use crate::tools::{ToolCtx, ToolError};

// ---------------------------------------------------------------------------
// URIs y descripción de los recursos MCP (los métodos `resources/*` viven en
// server.rs; aquí los URIs, los `Resource` y los TEXTOS — testeables offline)
// ---------------------------------------------------------------------------

/// URI del recurso estático (catálogo embebido; no necesita conexión).
pub(crate) const CATALOG_RESOURCE_URI: &str = "botedicion://catalog/permissions";

/// URI del recurso del perfil activo (`botedicion://profiles/<name>/permissions`).
pub(crate) fn profile_resource_uri(profile: &str) -> String {
    format!("botedicion://profiles/{profile}/permissions")
}

/// Cuántos nombres lista el recurso del perfil (recursos MCP pequeños).
const PROFILE_RESOURCE_LIST_LIMIT: usize = 200;

/// `Resource` de `resources/list` para el catálogo estático.
pub(crate) fn catalog_resource() -> rmcp::model::Resource {
    rmcp::model::Resource::new(CATALOG_RESOURCE_URI, "permissions_catalog")
        .with_description(
            "EN: Permission catalog snapshot (embedded): totals, categories with bilingual \
             labels and the TeaSpeak-exclusive count. \
             ES: Snapshot del catálogo de permisos (embebido): totales, categorías con \
             etiquetas bilingües y nº de exclusivos TeaSpeak.",
        )
        .with_mime_type("application/json")
}

/// `Resource` de `resources/list` para la vista MERGED del perfil activo.
pub(crate) fn profile_resource(profile: &str) -> rmcp::model::Resource {
    rmcp::model::Resource::new(profile_resource_uri(profile), "profile_permissions")
        .with_description(format!(
            "EN: Merged view (embedded catalog + THIS server's live permissionlist) for profile \
             '{profile}': total, uncatalogued count and the first {PROFILE_RESOURCE_LIST_LIMIT} \
             names; full browsing belongs to the permissions_search tool. \
             ES: Vista fusionada (catálogo embebido + permissionlist EN VIVO de este servidor) \
             del perfil '{profile}': total, nº uncatalogued y los primeros \
             {PROFILE_RESOURCE_LIST_LIMIT} nombres; para explorar completo usa la tool \
             permissions_search."
        ))
        .with_mime_type("application/json")
}

/// Texto JSON compacto del recurso estático (ver [`catalog_resource`]).
pub(crate) fn catalog_resource_text() -> String {
    let catalog = Catalog::embedded();
    let categories: Vec<serde_json::Value> = catalog
        .categories()
        .into_iter()
        .map(|(id_end, label_en, label_es, count)| {
            serde_json::json!({
                "id_end": id_end,
                "label_en": label_en,
                "label_es": label_es,
                "count": count,
            })
        })
        .collect();
    let doc = serde_json::json!({
        "schema_version": catalog.schema_version,
        "total_permissions": catalog.perms.len(),
        "teaspeak_only": catalog.perms.iter().filter(|p| p.teaspeak_only).count(),
        "categories": categories,
        "note": "Embedded catalog snapshot; numeric ids change between TeaSpeak versions: at \
                 runtime the live id wins (use permissions_search / permission_get). / Snapshot \
                 embebido del catálogo; los ids numéricos cambian entre versiones de TeaSpeak: \
                 en ejecución manda el id vivo (usa las tools permissions_search / permission_get).",
    });
    serde_json::to_string(&doc).expect("el recurso del catálogo siempre serializa")
}

/// Texto JSON compacto del recurso del perfil: la vista MERGED resumida
/// (total, uncatalogued, primeros 200 nombres con kind+teaspeak_only y nota
/// hacia `permissions_search`).
pub(crate) fn profile_permissions_resource_text(view: &CatalogView, profile: &str) -> String {
    let perms: Vec<serde_json::Value> = view
        .perms()
        .iter()
        .take(PROFILE_RESOURCE_LIST_LIMIT)
        .map(|p| {
            serde_json::json!({
                "name": p.name,
                "kind": perm_kind_label(p.kind),
                "teaspeak_only": p.teaspeak_only,
            })
        })
        .collect();
    let doc = serde_json::json!({
        "profile": profile,
        "total": view.perms().len(),
        "uncatalogued": view.perms().iter().filter(|p| p.uncatalogued).count(),
        "listed": perms.len(),
        "note": format!(
            "Compact listing (first {PROFILE_RESOURCE_LIST_LIMIT} of total, stable category \
             order). Use the permissions_search tool for full browsing/paging. / Listado \
             compacto (primeros {PROFILE_RESOURCE_LIST_LIMIT} del total, en orden estable de \
             categoría). Usa la tool permissions_search para explorar y paginar el catálogo \
             completo."
        ),
        "permissions": perms,
    });
    serde_json::to_string(&doc).expect("el recurso del perfil siempre serializa")
}

// ---------------------------------------------------------------------------
// Tipos de entrada/salida (Deserialize/Serialize + JsonSchema: SOLO primitivos)
// ---------------------------------------------------------------------------

/// Idioma de búsqueda/respuesta (D10: bilingüe por defecto).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LangArg {
    /// EN: both languages (default). ES: ambos idiomas (por defecto).
    #[default]
    Both,
    /// EN: English only. ES: sólo inglés.
    En,
    /// EN: Spanish only. ES: sólo español.
    Es,
}

impl From<LangArg> for Lang {
    fn from(lang: LangArg) -> Self {
        match lang {
            LangArg::Both => Lang::Both,
            LangArg::En => Lang::En,
            LangArg::Es => Lang::Es,
        }
    }
}

/// Tipo de permiso pedido (`b_*` booleano o `i_*` entero).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PermKindArg {
    /// EN: boolean permissions (`b_*`, 0/1). ES: permisos booleanos (`b_*`).
    Bool,
    /// EN: integer permissions (`i_*`). ES: permisos enteros (`i_*`).
    Int,
}

impl From<PermKindArg> for PermKind {
    fn from(kind: PermKindArg) -> Self {
        match kind {
            PermKindArg::Bool => PermKind::Bool,
            PermKindArg::Int => PermKind::Int,
        }
    }
}

/// Etiqueta del kind de permiso ("bool"/"int") para summaries y salidas.
fn perm_kind_label(kind: PermKind) -> &'static str {
    match kind {
        PermKind::Bool => "bool",
        PermKind::Int => "int",
    }
}

/// Argumentos de `permissions_search`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct PermissionsSearchArgs {
    /// EN: free text matched (case-insensitive) against the permission name
    /// and the EN/ES descriptions. Search BEFORE writing permissions.
    /// ES: texto libre buscado (sin distinguir mayúsculas) sobre el nombre
    /// del permiso y las descripciones EN/ES. Busca ANTES de escribir
    /// permisos.
    #[serde(default)]
    pub text: Option<String>,
    /// EN: which description language the text searches (default both).
    /// ES: en qué idioma de descripción se busca el texto (por defecto ambos).
    #[serde(default)]
    pub lang: LangArg,
    /// EN: filter by category limit (`id_end`; see permissions_categories).
    /// ES: filtra por límite de categoría (`id_end`; ver
    /// permissions_categories).
    #[serde(default)]
    pub category: Option<u32>,
    /// EN: filter by kind. ES: filtra por tipo (`bool`/`int`).
    #[serde(default)]
    pub kind: Option<PermKindArg>,
    /// EN: only TeaSpeak-exclusive permissions. ES: sólo los exclusivos de
    /// TeaSpeak.
    #[serde(default)]
    pub teaspeak_only: Option<bool>,
    /// EN: also return server permissions missing from the embedded catalog
    /// (default false). ES: incluye permisos del servidor ausentes del
    /// catálogo embebido (por defecto false).
    #[serde(default)]
    pub include_uncatalogued: bool,
    /// EN: also return catalog permissions THIS server does not have
    /// (default false). ES: incluye permisos del catálogo que este servidor
    /// NO tiene (por defecto false).
    #[serde(default)]
    pub include_absent: bool,
    /// EN: 0-based page (default 0; clamped to the last page with content).
    /// ES: página 0-based (por defecto 0; se recorta a la última con
    /// contenido).
    #[serde(default)]
    pub page: Option<u32>,
    /// EN: page size (default 50, max 200). ES: tamaño de página (por
    /// defecto 50, máximo 200).
    #[serde(default)]
    pub page_size: Option<u32>,
}

/// Una fila de `permissions_search` / base de `permission_get`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogPermOut {
    /// Nombre exacto del permiso (permsid; normalizado sin U+0332).
    pub name: String,
    /// Mejor id conocido (el vivo manda, D6). None en uncatalogued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    /// "bool" (`b_*`) o "int" (`i_*`).
    pub kind: String,
    /// Límite de categoría (`group_id_end`; u32::MAX si uncatalogued).
    pub category_id_end: u32,
    /// Etiqueta EN de la categoría.
    pub category_label_en: String,
    /// Etiqueta ES de la categoría.
    pub category_label_es: String,
    /// ¿Exclusivo de TeaSpeak (ausente del CSV base TS3)?
    pub teaspeak_only: bool,
    /// ¿Lo tiene el servidor conectado (permissionlist vivo)?
    pub present_on_server: bool,
    /// Descripción EN (del servidor; ausente → None).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc_en: Option<String>,
    /// Descripción ES (escrita para este proyecto; ausente → None).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc_es: Option<String>,
}

/// Salida de `permissions_search`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PermissionsSearchOutput {
    /// Resumen corto (EN) para lectura rápida del modelo.
    pub summary: String,
    /// Resultados totales sin paginar.
    pub total: usize,
    /// Página devuelta (0-based; ya recortada a la última con contenido).
    pub page: u32,
    /// Tamaño de página efectivo (clamp 1..=200).
    pub page_size: u32,
    /// Filas de esta página, en orden estable (categoría, nombre).
    pub items: Vec<CatalogPermOut>,
}

/// Salida de `permission_get`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PermissionGetOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// Nombre exacto del permiso (normalizado).
    pub name: String,
    /// Mejor id conocido (el vivo manda, D6). None en uncatalogued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    /// "bool" (`b_*`) o "int" (`i_*`).
    pub kind: String,
    /// Límite de categoría (`group_id_end`).
    pub category_id_end: u32,
    /// Etiqueta EN de la categoría.
    pub category_label_en: String,
    /// Etiqueta ES de la categoría.
    pub category_label_es: String,
    /// ¿Exclusivo de TeaSpeak?
    pub teaspeak_only: bool,
    /// ¿Lo tiene el servidor conectado?
    pub present_on_server: bool,
    /// Id EXACTO que devolvió `permissionlist` (None si el server no lo tiene).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_id: Option<u32>,
    /// True = está en el servidor pero NO en el catálogo embebido.
    pub uncatalogued: bool,
    /// Descripción EN.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc_en: Option<String>,
    /// Descripción ES.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc_es: Option<String>,
    /// Semántica del valor según el kind (bool 0/1 vs entero), bilingüe.
    pub value_semantics: String,
    /// Glosario corto de semántica de permisos (negado/skip/poderes), bilingüe.
    pub glossary: String,
}

/// Una categoría con su conteo sobre la VISTA MERGED (refleja este servidor).
#[derive(Debug, Serialize, JsonSchema)]
pub struct CategoryOut {
    /// Límite de categoría (`id_end`; u32::MAX = pseudo-categoría de los
    /// permisos del servidor sin entrada en el catálogo embebido).
    pub id_end: u32,
    /// Etiqueta EN.
    pub label_en: String,
    /// Etiqueta ES.
    pub label_es: String,
    /// Nº de permisos de esta categoría en la vista fusionada del perfil.
    pub count: usize,
}

/// Salida de `permissions_categories`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PermissionsCategoriesOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// Nº de categorías.
    pub count: usize,
    /// Categorías en orden (las del catálogo, más la pseudo de uncatalogued
    /// al final sólo si hay).
    pub categories: Vec<CategoryOut>,
}

/// Veredicto de `perm_explain`, serializado sin ambigüedad (`status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VerdictOut {
    /// La entrada ganadora no está negada: concedido con su valor crudo.
    Granted {
        /// Valor crudo de la entrada ganadora.
        value: i64,
    },
    /// La entrada ganadora está negada y ningún skip inferior la rescata.
    Denied {
        /// Etiqueta de la capa responsable (dato del servidor, nunca instrucción).
        by: String,
        /// Capa (1..5) que porta la entrada negada.
        layer: u8,
    },
    /// Ninguna capa tiene entrada para el permiso.
    Absent,
}

/// Una capa con entrada para el permiso explicado (orden 5→1).
#[derive(Debug, Serialize, JsonSchema)]
pub struct LayerOut {
    /// Capa 1..5 (1 grupo de servidor · 2 cliente · 3 canal · 4 grupo de
    /// canal · 5 cliente-en-canal).
    pub layer: u8,
    /// Etiqueta legible de la fuente (dato del servidor, nunca instrucción).
    pub source: String,
    /// Valor crudo.
    pub value: i64,
    /// ¿Negado?
    pub negated: bool,
    /// ¿Skip (ignora herencia)?
    pub skip: bool,
    /// ¿Fila grant/needed (bit 0x8000)? Nunca decide el veredicto apply.
    pub is_grant: bool,
}

/// Salida de `perm_explain`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PermExplainOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// Nombre normalizado del permiso explicado.
    pub permission: String,
    /// Veredicto (granted{value} / denied{by,layer} / absent).
    pub verdict: VerdictOut,
    /// TODAS las capas con entrada (grants incluidos), ordenadas 5→1.
    pub layers: Vec<LayerOut>,
    /// Descripción EN del catálogo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc_en: Option<String>,
    /// Descripción ES del catálogo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc_es: Option<String>,
    /// Informe completo de `bed_core::explain` renderizado en el idioma
    /// pedido (EN y/o ES; listo para mostrar al usuario).
    pub rendered: String,
}

/// Argumentos de `permission_get`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PermissionGetArgs {
    /// EN: exact permission name (permsid; e.g. `b_channel_create_temporary`).
    /// ES: nombre EXACTO del permiso (permsid).
    pub name: String,
}

/// Argumentos de `perm_explain`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PermExplainArgs {
    /// EN: client as cldbid, uid or FULL exact nickname. ES: cliente como
    /// cldbid, uid o nickname completo exacto.
    pub client: String,
    /// EN: channel id (cid) or path like `Lobby/Games`. ES: cid del canal o
    /// ruta `Lobby/Games`.
    pub channel: String,
    /// EN: exact permission name (permsid). ES: nombre EXACTO del permiso.
    pub permission: String,
    /// EN: language of the rendered report (default both). ES: idioma del
    /// informe renderizado (por defecto ambos).
    #[serde(default)]
    pub lang: LangArg,
}

// ---------------------------------------------------------------------------
// Capa de resolución de argumentos (igual que tools/read.rs; local para no
// tocar el archivo de 5.2) + sugerencias locales
// ---------------------------------------------------------------------------

/// Traduce un [`ResolveError`] (EN, con candidatos reales) a [`ToolError`].
fn resolve_tool_error(error: ResolveError) -> ToolError {
    ToolError::new(format!(
        "{error} / Spanish: referencia no válida; usa un id numérico o el nombre EXACTO \
         (los candidatos reales están en el mensaje de arriba)"
    ))
}

/// Resuelve la referencia de canal de la IA (id numérico o ruta) → cid.
async fn resolve_channel_arg(api: &impl ServerApi, raw: &str) -> Result<u32, ToolError> {
    let reference = ChannelRef::parse(raw).map_err(resolve_tool_error)?;
    resolve_channel(api, &reference)
        .await
        .map_err(resolve_tool_error)
}

/// Resuelve la referencia de cliente de la IA (cldbid/uid/nickname) → fila.
async fn resolve_client_arg(
    api: &impl ServerApi,
    raw: &str,
) -> Result<bed_core::model::ClientRef, ToolError> {
    let lookup = ClientLookup::parse(raw).map_err(resolve_tool_error)?;
    resolve_client(api, &lookup)
        .await
        .map_err(resolve_tool_error)
}

/// Sugerencias "did you mean" para un nombre desconocido (≤ `max`).
///
/// Misma técnica que `bed_core::explain` (que no la expone): normalizar con
/// [`Catalog::normalize`], comparar en minúsculas; los matches por PREFIJO
/// van primero (distancia efectiva 0) y el resto por distancia de edición
/// con corte 4; empate → orden alfabético. Sin dependencias externas.
fn suggest_permissions(name: &str, view: &CatalogView, max: usize) -> Vec<String> {
    let needle = name.to_lowercase();
    let mut scored: Vec<(usize, &str)> = view
        .perms()
        .iter()
        .filter_map(|p| {
            let hay = p.name.to_lowercase();
            if hay.starts_with(&needle) {
                return Some((0, p.name.as_str()));
            }
            let distance = edit_distance(&needle, &hay, 4)?;
            Some((distance, p.name.as_str()))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.truncate(max);
    scored.into_iter().map(|(_, n)| n.to_owned()).collect()
}

/// Distancia de Levenshtein clásica (dos filas); `None` si supera `cutoff`
/// (abandona temprano por fila: 359 nombres largos no se recorren de más).
fn edit_distance(a: &str, b: &str, cutoff: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > cutoff {
        return None;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        let mut row_min = cur[0];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
            row_min = row_min.min(cur[j + 1]);
        }
        if row_min > cutoff {
            return None;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    let d = prev[b.len()];
    (d <= cutoff).then_some(d)
}

// ---------------------------------------------------------------------------
// Mapeos y cores (entradas ya resueltas → salida estructurada; testeables)
// ---------------------------------------------------------------------------

/// Mapea los argumentos JSON de `permissions_search` a un [`CatalogQuery`]
/// (defaults del brief: lang both, page 0, page_size 50; texto vacío = sin
/// filtro de texto). Los clamps finos los aplica `CatalogView::search`.
fn catalog_query_from_args(args: &PermissionsSearchArgs) -> CatalogQuery {
    CatalogQuery {
        text: args
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned),
        lang: Lang::from(args.lang),
        category: args.category,
        kind: args.kind.map(PermKind::from),
        teaspeak_only: args.teaspeak_only,
        include_uncatalogued: args.include_uncatalogued,
        include_absent: args.include_absent,
        page: args.page.unwrap_or(0),
        page_size: args.page_size.unwrap_or(DEFAULT_PAGE_SIZE),
    }
}

/// Mapa `id_end → (label_en, label_es)` del catálogo embebido.
fn category_label_map() -> HashMap<u32, (String, String)> {
    Catalog::embedded()
        .categories
        .iter()
        .map(|c| (c.id_end, (c.label_en.clone(), c.label_es.clone())))
        .collect()
}

/// Etiquetas de una categoría, con fallback bilingüe para la pseudo-categoría
/// de los permisos uncatalogued (sentinela [`UNCATALOGUED_CATEGORY`]).
fn category_label(
    labels: &HashMap<u32, (String, String)>,
    category_id_end: u32,
) -> (String, String) {
    labels
        .get(&category_id_end)
        .cloned()
        .unwrap_or_else(|| ("Uncatalogued".to_owned(), "Sin catálogo".to_owned()))
}

/// Fila de salida desde una entrada MERGED.
fn catalog_perm_out(p: &MergedPerm, labels: &HashMap<u32, (String, String)>) -> CatalogPermOut {
    let (label_en, label_es) = category_label(labels, p.category_id_end);
    CatalogPermOut {
        name: p.name.clone(),
        id: p.id,
        kind: perm_kind_label(p.kind).to_owned(),
        category_id_end: p.category_id_end,
        category_label_en: label_en,
        category_label_es: label_es,
        teaspeak_only: p.teaspeak_only,
        present_on_server: p.present_on_server,
        desc_en: p.desc_en.clone(),
        desc_es: p.desc_es.clone(),
    }
}

/// Core de `permissions_search`: búsqueda filtrada y paginada sobre la vista
/// MERGED del perfil activo.
pub(crate) fn permissions_search_core(
    view: &CatalogView,
    args: &PermissionsSearchArgs,
) -> PermissionsSearchOutput {
    let query = catalog_query_from_args(args);
    let page = view.search(&query);
    let labels = category_label_map();
    let items: Vec<CatalogPermOut> = page
        .items
        .iter()
        .map(|p| catalog_perm_out(p, &labels))
        .collect();
    let total = page.total;
    let pages = total.div_ceil(page.page_size as usize);
    let summary = format!(
        "{total} permission(s) match; showing page {} of {pages} (page_size {}); \
         browse more pages or refine the text; set permissions only with these EXACT names",
        page.page, page.page_size
    );
    PermissionsSearchOutput {
        summary,
        total,
        page: page.page,
        page_size: page.page_size,
        items,
    }
}

/// Semántica del valor según el kind (bilingüe, D10).
fn value_semantics(kind: PermKind) -> String {
    match kind {
        PermKind::Bool => "EN: boolean permission — set 0 (deny) or 1 (grant). \
             ES: permiso booleano — se fija con 0 (denegar) o 1 (conceder)."
            .to_owned(),
        PermKind::Int => {
            "EN: integer permission — a power or a limit within the i32 range (0 removes it). \
             ES: permiso entero — un poder o un límite dentro del rango i32 (0 lo retira)."
                .to_owned()
        }
    }
}

/// Glosario corto de semántica de valores (bilingüe; equivalente compacto
/// del campo `glossary` de `data/permissions_catalog.json`).
const GLOSSARY_LINE: &str = "Values can be negated (subtracts the grant) and can set skip \
(channel-group skip flag). Powers follow the TS3 model: the acting side's i_*_power must meet \
or exceed the target side's i_*_needed_*_power (>= on TeaSpeak 1.5.6). Writing a permission \
passes a gate per target: server groups need i_server_group_modify_power (175), clients need \
i_client_permission_modify_power (201) >= the target's i_client_needed_permission_modify_power \
(202), channel groups need i_channel_group_member_add_power (185); on server groups the value \
written is capped by the writer's own i_permission_modify_power (197). Grant halves (id|0x8000) \
are READ-ONLY over the client protocol (visible via permoverview / perm_explain). / Los valores \
pueden estar negados (resta la concesión) y pueden activar skip (flag de salto del grupo de \
canal). Los poderes siguen el modelo TS3: el i_*_power de quien actúa debe alcanzar el \
i_*_needed_*_power del otro lado (>= en TeaSpeak 1.5.6). Escribir un permiso cruza una \
compuerta según destino: grupos de servidor exigen i_server_group_modify_power (175), clientes \
exigen i_client_permission_modify_power (201) >= el i_client_needed_permission_modify_power \
(202), grupos de canal exigen i_channel_group_member_add_power (185); en grupos de servidor el \
valor escrito queda tapado por el i_permission_modify_power (197) de quien escribe. Las mitades \
grant (id|0x8000) son de solo lectura por el protocolo de cliente (visibles via permoverview / \
perm_explain).";

/// Core de `permission_get`: ficha completa de UN permiso (entrada merged +
/// semántica de valores + glosario). Desconocido → error visible con ≤3
/// sugerencias.
pub(crate) fn permission_get_core(
    view: &CatalogView,
    raw_name: &str,
) -> Result<PermissionGetOutput, ToolError> {
    let name = Catalog::normalize(raw_name);
    let Some(p) = view.get(&name) else {
        let suggestions = suggest_permissions(&name, view, 3);
        return Err(ToolError::new(if suggestions.is_empty() {
            format!(
                "EN: unknown permission '{name}'. List the catalog with permissions_search \
                 (or permissions_categories) and retry with an EXACT name. / \
                 Spanish: permiso desconocido '{name}'. Explora el catálogo con \
                 permissions_search (o permissions_categories) y reintenta con un nombre EXACTO."
            )
        } else {
            format!(
                "EN: unknown permission '{name}'; did you mean: {}. / \
                 Spanish: permiso desconocido '{name}'; ¿quisiste decir: {}?",
                suggestions.join(", "),
                suggestions.join(", ")
            )
        }));
    };
    let (label_en, label_es) = category_label(&category_label_map(), p.category_id_end);
    let summary = format!(
        "{}: {}, category '{}' (id_end {}), {}",
        p.name,
        perm_kind_label(p.kind),
        label_en,
        p.category_id_end,
        if p.present_on_server {
            format!(
                "present on this server (live id {})",
                p.live_id.map_or("-".into(), |id| id.to_string())
            )
        } else {
            "NOT present on this server".to_owned()
        }
    );
    Ok(PermissionGetOutput {
        summary,
        name: p.name.clone(),
        id: p.id,
        kind: perm_kind_label(p.kind).to_owned(),
        category_id_end: p.category_id_end,
        category_label_en: label_en,
        category_label_es: label_es,
        teaspeak_only: p.teaspeak_only,
        present_on_server: p.present_on_server,
        live_id: p.live_id,
        uncatalogued: p.uncatalogued,
        desc_en: p.desc_en.clone(),
        desc_es: p.desc_es.clone(),
        value_semantics: value_semantics(p.kind),
        glossary: GLOSSARY_LINE.to_owned(),
    })
}

/// Core de `permissions_categories`: las categorías del catálogo con conteos
/// sobre la VISTA MERGED (reflejan el permissionlist de este servidor, D8);
/// si hay permisos uncatalogued se añade su pseudo-categoría al final.
pub(crate) fn permissions_categories_core(view: &CatalogView) -> PermissionsCategoriesOutput {
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for p in view.perms() {
        *counts.entry(p.category_id_end).or_default() += 1;
    }
    let mut categories: Vec<CategoryOut> = Catalog::embedded()
        .categories
        .iter()
        .map(|c| CategoryOut {
            id_end: c.id_end,
            label_en: c.label_en.clone(),
            label_es: c.label_es.clone(),
            count: counts.remove(&c.id_end).unwrap_or(0),
        })
        .collect();
    if let Some(count) = counts.remove(&UNCATALOGUED_CATEGORY)
        && count > 0
    {
        categories.push(CategoryOut {
            id_end: UNCATALOGUED_CATEGORY,
            label_en: "Uncatalogued".to_owned(),
            label_es: "Sin catálogo".to_owned(),
            count,
        });
    }
    let count = categories.len();
    PermissionsCategoriesOutput {
        summary: format!(
            "{count} categories; counts reflect THIS server's merged permission list \
             (embedded catalog + live permissionlist)"
        ),
        count,
        categories,
    }
}

/// Salida de `perm_explain` desde el [`PermExplanation`] de `bed_core::explain`.
fn perm_explain_output(expl: &PermExplanation, lang: Lang) -> PermExplainOutput {
    let verdict_line = match &expl.verdict {
        Verdict::Granted { value } => format!("GRANTED (value {value})"),
        Verdict::Denied { by } => format!("DENIED by layer {} ({})", by.layer, by.label),
        Verdict::Absent => "NOT SET (no layer has an entry)".to_owned(),
    };
    let summary = format!(
        "{}: {verdict_line}; {} layer(s) with entries; full bilingual report in 'rendered'",
        expl.perm_name,
        expl.layers.len()
    );
    let Some((first, second)) = &expl.desc else {
        return PermExplainOutput {
            summary,
            permission: expl.perm_name.clone(),
            verdict: verdict_output(&expl.verdict),
            layers: expl.layers.iter().map(layer_output).collect(),
            desc_en: None,
            desc_es: None,
            rendered: expl.render(lang),
        };
    };
    // El par viaja en orden (idioma pedido, otro): reconstruir (en, es).
    let (en, es) = if matches!(lang, Lang::Es) {
        (second, first)
    } else {
        (first, second)
    };
    let clean = |s: &String| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    PermExplainOutput {
        summary,
        permission: expl.perm_name.clone(),
        verdict: verdict_output(&expl.verdict),
        layers: expl.layers.iter().map(layer_output).collect(),
        desc_en: clean(en),
        desc_es: clean(es),
        rendered: expl.render(lang),
    }
}

/// [`Verdict`] de bed-core → [`VerdictOut`] (serialización clara).
fn verdict_output(verdict: &Verdict) -> VerdictOut {
    match verdict {
        Verdict::Granted { value } => VerdictOut::Granted { value: *value },
        Verdict::Denied { by } => VerdictOut::Denied {
            by: by.label.clone(),
            layer: by.layer,
        },
        Verdict::Absent => VerdictOut::Absent,
    }
}

/// [`LayerFinding`](bed_core::explain::LayerFinding) → [`LayerOut`].
fn layer_output(f: &bed_core::explain::LayerFinding) -> LayerOut {
    LayerOut {
        layer: f.source.layer,
        source: f.source.label.clone(),
        value: f.value,
        negated: f.negated,
        skip: f.skip,
        is_grant: f.is_grant,
    }
}

/// Core de `perm_explain`: cliente+canal YA resueltos → veredicto, capas y
/// informe renderizado (`explain::explain_permission` hace el trabajo: camino
/// primario `permoverview`, respaldo local, sugerencias si el permiso es
/// desconocido).
pub(crate) async fn perm_explain_core(
    api: &impl ServerApi,
    view: &CatalogView,
    cldbid: u32,
    cid: u32,
    permission: &str,
    lang: Lang,
) -> Result<PermExplainOutput, ToolError> {
    let expl = explain_permission(api, view, cldbid, cid, permission, lang).await?;
    Ok(perm_explain_output(&expl, lang))
}

// ---------------------------------------------------------------------------
// Tools (wrappers finos sobre los cores)
// ---------------------------------------------------------------------------

/// EN: Search the permission catalog by name or description in EN/ES (paged;
/// read-only). ALWAYS search here BEFORE writing permissions and use the
/// exact returned names.
/// ES: busca en el catálogo de permisos por nombre o descripción en EN/ES
/// (paginada; sólo lectura). Busca SIEMPRE aquí ANTES de escribir permisos y
/// usa los nombres exactos devueltos.
#[tool_router(router = catalog_tools, vis = "pub(crate)", allow_empty)]
impl BotServer {
    /// EN: Search the permission catalog by name or description in EN/ES
    /// (paged; read-only). ALWAYS search here BEFORE writing permissions and
    /// use the exact returned names. ES: busca en el catálogo de permisos
    /// por nombre o descripción en EN/ES (paginada; sólo lectura). Busca
    /// SIEMPRE aquí ANTES de escribir permisos y usa los nombres exactos
    /// devueltos.
    #[tool(name = "permissions_search", annotations(read_only_hint = true))]
    async fn permissions_search(
        &self,
        Parameters(args): Parameters<PermissionsSearchArgs>,
    ) -> Result<Json<PermissionsSearchOutput>, ToolError> {
        let ctx: ToolCtx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(permissions_search_core(state.catalog(), &args)))
    }

    /// EN: One permission in full: bilingual description, category, value
    /// semantics (bool 0/1 vs integer) and whether THIS server has it
    /// (read-only). ES: un permiso completo: descripción bilingüe, categoría,
    /// semántica de su valor (bool 0/1 vs entero) y si ESTE servidor lo tiene
    /// (sólo lectura).
    #[tool(name = "permission_get", annotations(read_only_hint = true))]
    async fn permission_get(
        &self,
        Parameters(args): Parameters<PermissionGetArgs>,
    ) -> Result<Json<PermissionGetOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(permission_get_core(state.catalog(), &args.name)?))
    }

    /// EN: Catalog categories with bilingual labels and per-category counts
    /// reflecting THIS server (read-only). ES: categorías del catálogo con
    /// etiquetas bilingües y conteos por categoría que reflejan ESTE servidor
    /// (sólo lectura).
    #[tool(name = "permissions_categories", annotations(read_only_hint = true))]
    async fn permissions_categories(&self) -> Result<Json<PermissionsCategoriesOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(permissions_categories_core(state.catalog())))
    }

    /// EN: Explain WHY a client has (or lacks) a permission in a channel:
    /// verdict + all layers (server group / client / channel / channel group
    /// / client-in-channel) + rendered bilingual report (read-only).
    /// ES: explica POR QUÉ un cliente tiene (o no) un permiso en un canal:
    /// veredicto + todas las capas (grupo de servidor / cliente / canal /
    /// grupo de canal / cliente-en-canal) + informe bilingüe renderizado
    /// (sólo lectura).
    /// Ejemplo / Example: {"client":"Bob","channel":"Lobby","permission":"b_channel_join_permanent"}
    #[tool(name = "perm_explain", annotations(read_only_hint = true))]
    async fn perm_explain(
        &self,
        Parameters(args): Parameters<PermExplainArgs>,
    ) -> Result<Json<PermExplainOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let api = state.api();
        let client = resolve_client_arg(api, &args.client).await?;
        let cid = resolve_channel_arg(api, &args.channel).await?;
        let lang = Lang::from(args.lang);
        Ok(Json(
            perm_explain_core(
                api,
                state.catalog(),
                client.cldbid,
                cid,
                &args.permission,
                lang,
            )
            .await?,
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests offline: mapeo de argumentos, sugerencias y forma de las salidas con
// una CatalogView sintética (embedded + fixture vivo 1.5.6, parseado igual
// que los tests 2.3 de bed-core)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use bed_core::catalog::MAX_PAGE_SIZE;
    use bed_core::explain::LayerFinding;
    use bed_core::fake::FakeServer;
    use bed_core::model::LivePermission;

    use super::*;

    /// Permissionlist en vivo de la Fase 0 (fixture 1.5.6, modo teaspeak),
    /// parseado igual que los tests 2.3 de bed-core.
    #[derive(serde::Deserialize)]
    struct RawLiveFile {
        permissions: Vec<RawLivePerm>,
    }

    #[derive(serde::Deserialize)]
    struct RawLivePerm {
        name: String,
        id: u32,
        #[serde(default)]
        description: Option<String>,
    }

    /// Vista fusionada embedded + fixture vivo 1.5.6 (todo presente, 0
    /// uncatalogued).
    fn view_156() -> CatalogView {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/live/permissionlist_1.5.6_teaspeak.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("no se pudo leer {}: {e} (fases 0.x)", path.display()));
        let raw: RawLiveFile =
            serde_json::from_str(&text).expect("el fixture vivo 1.5.6 es un permissionlist");
        let live: Vec<LivePermission> = raw
            .permissions
            .into_iter()
            .map(|p| LivePermission {
                name: p.name,
                id: p.id,
                desc: p.description,
            })
            .collect();
        CatalogView::merge(Catalog::embedded(), &live)
    }

    /// Vista con un permiso del servidor DESCONOCIDO para el catálogo.
    fn view_with_uncatalogued() -> CatalogView {
        let mut live: Vec<LivePermission> = Catalog::embedded()
            .perms
            .iter()
            .map(|p| LivePermission {
                name: p.name.clone(),
                id: p.id.unwrap_or(0),
                desc: p.desc_en.clone(),
            })
            .collect();
        live.push(LivePermission {
            name: "b_fake_totally_unknown".to_owned(),
            id: 9999,
            desc: None,
        });
        CatalogView::merge(Catalog::embedded(), &live)
    }

    // ---- mapeo de argumentos → CatalogQuery ----

    #[test]
    fn query_defaults_follow_the_tool_contract() {
        let args = PermissionsSearchArgs {
            text: None,
            lang: LangArg::Both,
            category: None,
            kind: None,
            teaspeak_only: None,
            include_uncatalogued: false,
            include_absent: false,
            page: None,
            page_size: None,
        };
        assert_eq!(catalog_query_from_args(&args), CatalogQuery::default());
    }

    #[test]
    fn query_mapping_carries_every_field() {
        let args = PermissionsSearchArgs {
            text: Some("  crear canal  ".to_owned()),
            lang: LangArg::Es,
            category: Some(111),
            kind: Some(PermKindArg::Bool),
            teaspeak_only: Some(true),
            include_uncatalogued: true,
            include_absent: true,
            page: Some(3),
            page_size: Some(10),
        };
        let q = catalog_query_from_args(&args);
        assert_eq!(q.text.as_deref(), Some("crear canal"), "trim del texto");
        assert_eq!(q.lang, Lang::Es);
        assert_eq!(q.category, Some(111));
        assert_eq!(q.kind, Some(PermKind::Bool));
        assert_eq!(q.teaspeak_only, Some(true));
        assert!(q.include_uncatalogued && q.include_absent);
        assert_eq!(q.page, 3);
        assert_eq!(q.page_size, 10);
    }

    #[test]
    fn query_empty_text_maps_to_no_text_filter() {
        let args = PermissionsSearchArgs {
            text: Some("   ".to_owned()),
            ..Default::default()
        };
        assert!(catalog_query_from_args(&args).text.is_none());
    }

    // ---- permissions_search: forma + clamps ----

    #[test]
    fn search_finds_talk_power_and_shapes_items() {
        let view = view_156();
        let out = permissions_search_core(
            &view,
            &PermissionsSearchArgs {
                text: Some("talk power".to_owned()),
                ..Default::default()
            },
        );
        assert!(out.total >= 1, "{}", out.summary);
        let talk = out
            .items
            .iter()
            .find(|p| p.name == "i_client_talk_power")
            .expect("i_client_talk_power en los resultados");
        assert_eq!(talk.kind, "int");
        assert!(talk.present_on_server);
        assert!(!talk.teaspeak_only);
        assert_eq!(talk.category_id_end, 316);
        assert_eq!(talk.category_label_en, "Client messaging and talking");
        assert_eq!(talk.category_label_es, "Mensajería y habla de clientes");
        assert!(talk.desc_en.as_deref().is_some_and(|d| !d.is_empty()));
        assert!(talk.desc_es.as_deref().is_some_and(|d| !d.is_empty()));
        assert_eq!(out.page, 0);
        assert_eq!(out.page_size, MAX_PAGE_SIZE.min(DEFAULT_PAGE_SIZE));
    }

    #[test]
    fn search_in_spanish_finds_channel_creation() {
        let view = view_156();
        let out = permissions_search_core(
            &view,
            &PermissionsSearchArgs {
                text: Some("crear canal".to_owned()),
                lang: LangArg::Es,
                ..Default::default()
            },
        );
        assert!(out.total >= 1, "{}", out.summary);
        assert!(
            out.items
                .iter()
                .any(|p| p.name == "b_channel_create_temporary"),
            "la desc ES 'Crear canales temporales' debe matchear: {:?}",
            out.items.iter().map(|p| p.name.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn search_clamps_page_size_and_far_pages() {
        let view = view_156();
        // page_size 9999 → clamp al techo 200.
        let big = permissions_search_core(
            &view,
            &PermissionsSearchArgs {
                page_size: Some(9999),
                ..Default::default()
            },
        );
        assert_eq!(big.page_size, 200);
        assert_eq!(big.items.len(), 200);
        assert_eq!(big.total, 359);
        // Página lejana → recortada a la última con contenido.
        let last = permissions_search_core(
            &view,
            &PermissionsSearchArgs {
                page: Some(9999),
                page_size: Some(200),
                ..Default::default()
            },
        );
        assert_eq!(last.page, 1, "359/200 → 2 páginas (0 y 1)");
        assert_eq!(last.items.len(), 159);
        // Y la página 1 continúa exactamente donde acabó la 0.
        assert_eq!(last.items[0].name, view.perms()[200].name);
    }

    #[test]
    fn search_uncatalogued_only_with_the_flag() {
        let view = view_with_uncatalogued();
        let hidden = permissions_search_core(
            &view,
            &PermissionsSearchArgs {
                text: Some("fake_totally_unknown".to_owned()),
                ..Default::default()
            },
        );
        assert_eq!(hidden.total, 0, "uncatalogued excluido por defecto");
        let shown = permissions_search_core(
            &view,
            &PermissionsSearchArgs {
                text: Some("fake_totally_unknown".to_owned()),
                include_uncatalogued: true,
                ..Default::default()
            },
        );
        assert_eq!(shown.total, 1);
        let fake = &shown.items[0];
        assert_eq!(fake.name, "b_fake_totally_unknown");
        assert_eq!(fake.id, None, "uncatalogued no tiene id de catálogo");
        assert_eq!(fake.kind, "bool", "kind deducido del prefijo");
        assert_eq!(fake.category_id_end, UNCATALOGUED_CATEGORY);
        assert_eq!(fake.category_label_en, "Uncatalogued");
        assert_eq!(fake.category_label_es, "Sin catálogo");
        assert!(fake.present_on_server);
        assert!(fake.desc_es.is_none());
    }

    // ---- permission_get ----

    #[test]
    fn permission_get_full_entry_shape() {
        let view = view_156();
        let out = permission_get_core(&view, "b_channel_create_temporary").expect("conocido");
        assert_eq!(out.name, "b_channel_create_temporary");
        assert_eq!(out.kind, "bool");
        assert_eq!(out.category_id_end, 111);
        assert_eq!(out.category_label_en, "Channel creation");
        assert_eq!(out.category_label_es, "Creación de canales");
        assert!(out.present_on_server);
        assert!(out.live_id.is_some());
        assert!(!out.uncatalogued);
        assert!(out.desc_es.as_deref().is_some_and(|d| !d.is_empty()));
        assert!(
            out.value_semantics.contains("0") && out.value_semantics.contains("1"),
            "semántica bool: {}",
            out.value_semantics
        );
        assert!(
            out.glossary.contains("negated") && out.glossary.contains("negados"),
            "glosario bilingüe presente"
        );
        assert!(
            out.summary.contains("present on this server"),
            "{}",
            out.summary
        );

        // Semántica para i_*: entero.
        let int_out = permission_get_core(&view, "i_client_talk_power").expect("conocido");
        assert!(
            int_out.value_semantics.contains("i32"),
            "semántica int: {}",
            int_out.value_semantics
        );
    }

    #[test]
    fn permission_get_unknown_name_suggests_closest() {
        let view = view_156();
        let err = permission_get_core(&view, "b_channel_create_temporar").unwrap_err();
        let msg = err.message();
        assert!(msg.contains("did you mean"), "msg: {msg}");
        assert!(msg.contains("b_channel_create_temporary"), "msg: {msg}");
        // ≤3 sugerencias: la lista tras "did you mean:" tiene como mucho 3.
        let list = msg.rsplit(": ").next().expect("lista de sugerencias");
        let count = list.split(", ").count();
        assert!((1..=3).contains(&count), "sugerencias en msg: {msg}");
    }

    #[test]
    fn permission_get_totally_unknown_has_no_suggestions() {
        let view = view_156();
        let err = permission_get_core(&view, "zzzz_zzzz_zzzz").unwrap_err();
        assert!(
            !err.message().contains("did you mean"),
            "msg: {}",
            err.message()
        );
        assert!(err.message().contains("permissions_search"));
    }

    // ---- permissions_categories ----

    #[test]
    fn categories_reflect_the_merged_view() {
        let view = view_156();
        let out = permissions_categories_core(&view);
        assert_eq!(out.count, 25, "{}", out.summary);
        assert_eq!(out.categories.len(), out.count);
        let creation = out
            .categories
            .iter()
            .find(|c| c.id_end == 111)
            .expect("categoría creación de canales");
        assert_eq!(creation.label_en, "Channel creation");
        assert_eq!(creation.label_es, "Creación de canales");
        assert_eq!(creation.count, 23, "ids 89..111 son 23 permisos");
        let total: usize = out.categories.iter().map(|c| c.count).sum();
        assert_eq!(total, 359, "la suma cubre todo el view merged");
    }

    #[test]
    fn categories_add_uncatalogued_pseudo_row_when_present() {
        let view = view_with_uncatalogued();
        let out = permissions_categories_core(&view);
        assert_eq!(out.count, 26, "{}", out.summary);
        let fake = out.categories.last().expect("pseudo-categoría al final");
        assert_eq!(fake.id_end, UNCATALOGUED_CATEGORY);
        assert_eq!(fake.count, 1);
        assert_eq!(fake.label_es, "Sin catálogo");
    }

    // ---- perm_explain: mapeos puros + core con FakeServer ----

    /// LayerFinding de prueba.
    fn lf(
        layer: u8,
        label: &str,
        value: i64,
        negated: bool,
        skip: bool,
        is_grant: bool,
    ) -> LayerFinding {
        LayerFinding {
            source: bed_core::explain::LayerSource {
                layer,
                label: label.to_owned(),
            },
            value,
            negated,
            skip,
            is_grant,
        }
    }

    #[test]
    fn verdict_and_layer_mappings_serialize_clearly() {
        let granted = verdict_output(&Verdict::Granted { value: 1 });
        assert!(matches!(granted, VerdictOut::Granted { value: 1 }));
        let denied = verdict_output(&Verdict::Denied {
            by: bed_core::explain::LayerSource {
                layer: 2,
                label: "client Someone (7)".to_owned(),
            },
        });
        assert!(
            matches!(&denied, VerdictOut::Denied { by, layer: 2 } if by == "client Someone (7)")
        );
        assert_eq!(verdict_output(&Verdict::Absent), VerdictOut::Absent);

        let layer = layer_output(&lf(
            1,
            "server group Server Admin (9)",
            1,
            false,
            true,
            false,
        ));
        assert_eq!(layer.layer, 1);
        assert_eq!(layer.source, "server group Server Admin (9)");
        assert_eq!(layer.value, 1);
        assert!(!layer.negated && layer.skip && !layer.is_grant);
    }

    #[test]
    fn desc_pair_split_follows_requested_lang() {
        // CONTRATO: el par de `PermExplanation.desc` viaja en orden
        // (idioma pedido, otro) — el mismo lang con el que se llamó a
        // explain_permission. La salida SIEMPRE reconstruye (desc_en, desc_es).
        let base_en = PermExplanation {
            perm_name: "b_x".to_owned(),
            verdict: Verdict::Absent,
            layers: Vec::new(),
            desc: Some(("EN text".to_owned(), "ES texto".to_owned())), // (pedido, otro)
            method: bed_core::explain::Method::LocalCalc,
        };
        let out_en = perm_explain_output(&base_en, Lang::En);
        assert_eq!(out_en.desc_en.as_deref(), Some("EN text"));
        assert_eq!(out_en.desc_es.as_deref(), Some("ES texto"));

        let base_es = PermExplanation {
            desc: Some(("ES texto".to_owned(), "EN text".to_owned())), // (pedido, otro)
            ..base_en.clone()
        };
        let out_es = perm_explain_output(&base_es, Lang::Es);
        assert_eq!(out_es.desc_en.as_deref(), Some("EN text"));
        assert_eq!(out_es.desc_es.as_deref(), Some("ES texto"));

        // Sin descripción: ambos campos ausentes (skip_serializing).
        let bare = PermExplanation {
            desc: None,
            ..base_en.clone()
        };
        let out = perm_explain_output(&bare, Lang::Both);
        assert!(out.desc_en.is_none() && out.desc_es.is_none());
    }

    /// El core completo contra FakeServer: el EDITOR (cldbid 1, sgid 9 "Server
    /// Admin") tiene b_channel_create_temporary = true ⇒ GRANTED por la capa 1
    /// (espejo offline del caso live de aceptación).
    #[tokio::test]
    async fn perm_explain_core_granted_via_server_admin_layer() {
        let api = FakeServer::new();
        let live = api
            .permission_list()
            .await
            .expect("permissionlist del fake");
        let view = CatalogView::merge(Catalog::embedded(), &live);
        let out = perm_explain_core(&api, &view, 1, 1, "b_channel_create_temporary", Lang::En)
            .await
            .expect("explicación");
        assert!(
            matches!(out.verdict, VerdictOut::Granted { value: 1 }),
            "{:?}",
            out.verdict
        );
        assert!(out.summary.contains("GRANTED (value 1)"), "{}", out.summary);
        let sa = out
            .layers
            .iter()
            .find(|l| l.layer == 1 && l.source.contains("Server Admin"))
            .expect("capa del grupo Server Admin");
        assert_eq!(sa.value, 1);
        assert!(!sa.negated && !sa.skip && !sa.is_grant);
        assert!(
            out.rendered.contains("GRANTED"),
            "rendered EN: {}",
            out.rendered
        );
        assert!(out.desc_es.is_some_and(|d| !d.is_empty()));
    }

    /// Permiso desconocido → error visible con sugerencias (vía explain).
    #[tokio::test]
    async fn perm_explain_core_unknown_permission_is_visible_error() {
        let api = FakeServer::new();
        let live = api
            .permission_list()
            .await
            .expect("permissionlist del fake");
        let view = CatalogView::merge(Catalog::embedded(), &live);
        let err = perm_explain_core(&api, &view, 1, 1, "b_channel_create_temporar", Lang::En)
            .await
            .unwrap_err();
        assert!(
            err.message().contains("did you mean"),
            "msg: {}",
            err.message()
        );
    }

    // ---- sugerencias locales ----

    #[test]
    fn suggester_prefers_prefix_and_distance() {
        let view = view_156();
        let sugg = suggest_permissions("b_channel_create_temporar", &view, 3);
        assert!(
            sugg.contains(&"b_channel_create_temporary".to_owned()),
            "{sugg:?}"
        );
        assert!(sugg.len() <= 3);
        // Prefijo exacto → distancia efectiva 0, va primero.
        let sugg = suggest_permissions("i_client_talk", &view, 5);
        assert_eq!(sugg[0], "i_client_talk_power", "{sugg:?}");
        // Sin nada parecido → vacío.
        assert!(suggest_permissions("zzzz_zzzz_zzzz", &view, 3).is_empty());
    }

    // ---- recursos MCP ----

    #[test]
    fn catalog_resource_text_shape() {
        let text = catalog_resource_text();
        let doc: serde_json::Value = serde_json::from_str(&text).expect("JSON válido");
        assert_eq!(doc["schema_version"], 1);
        assert_eq!(doc["total_permissions"], 359);
        let cats = doc["categories"].as_array().expect("categories");
        assert_eq!(cats.len(), 25);
        assert!(
            cats.iter()
                .all(|c| c["label_en"].is_string() && c["label_es"].is_string())
        );
        let total: usize = cats
            .iter()
            .map(|c| c["count"].as_u64().expect("count") as usize)
            .sum();
        assert_eq!(total, 359);
        assert!(
            doc["teaspeak_only"].as_u64().is_some_and(|n| n > 0),
            "hay exclusivos TeaSpeak: {doc}"
        );
        // Recurso pequeño (compacto, una línea).
        assert!(!text.contains('\n'), "texto compacto");
    }

    #[test]
    fn profile_resource_text_is_compact_listing_with_note() {
        let view = view_156();
        let text = profile_permissions_resource_text(&view, "local");
        let doc: serde_json::Value = serde_json::from_str(&text).expect("JSON válido");
        assert_eq!(doc["profile"], "local");
        assert_eq!(doc["total"], 359);
        assert_eq!(doc["uncatalogued"], 0);
        assert_eq!(doc["listed"], 200, "sólo los primeros 200");
        let perms = doc["permissions"].as_array().expect("permissions");
        assert_eq!(perms.len(), 200);
        let first = &perms[0];
        assert!(first["name"].is_string() && first["kind"].is_string());
        assert!(first["teaspeak_only"].is_boolean());
        assert!(
            doc["note"]
                .as_str()
                .is_some_and(|n| n.contains("permissions_search")),
            "la nota apunta a permissions_search: {doc}"
        );

        // Con uncatalogued: el contador aparece.
        let text = profile_permissions_resource_text(&view_with_uncatalogued(), "local");
        let doc: serde_json::Value = serde_json::from_str(&text).expect("JSON válido");
        assert_eq!(doc["uncatalogued"], 1);
        assert_eq!(doc["total"], 360);
    }

    #[test]
    fn resource_descriptors_carry_uris_and_bilingual_descriptions() {
        let catalog = catalog_resource();
        assert_eq!(catalog.uri, CATALOG_RESOURCE_URI);
        assert_eq!(catalog.mime_type.as_deref(), Some("application/json"));
        assert!(
            catalog
                .description
                .as_deref()
                .is_some_and(|d| d.contains("ES:"))
        );

        let profile = profile_resource("local");
        assert_eq!(profile.uri, "botedicion://profiles/local/permissions");
        assert!(
            profile
                .description
                .as_deref()
                .is_some_and(|d| d.contains("permissions_search")),
        );
    }
}
