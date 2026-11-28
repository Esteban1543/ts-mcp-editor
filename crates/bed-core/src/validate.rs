//! Validación de entradas ANTES de que un comando llegue al servidor
//! (tarea 2.5 del plan).
//!
//! El gate previo al envío: las tools de la Fase 5 validan aquí nombres de
//! permisos, valores, propiedades de canal y claves de `serveredit`. Con
//! esto el servidor NUNCA ve entrada inválida y los comportamientos
//! observados en `docs/capabilities.md` que el servidor maneja mal o
//! silencia se detectan antes:
//!
//! * propiedades de canal desconocidas: el servidor las IGNORA y crea/edita
//!   igual (`bogus_property`, caps A) → aquí son error con la lista de
//!   campos válidos;
//! * claves `serveredit` desconocidas: el servidor responde 1538 con
//!   `extra_msg` (caps E/G) → aquí error listando las claves admitidas
//!   (nuestra validación SUSTITUYE al ignora-desconocidas del servidor);
//! * valores sin cambios: el servidor responde 1283 "sql no modifications"
//!   (caps A) → la capa de arriba decide si es no-op; aquí solo se valida
//!   la FORMA de cada campo;
//! * permisos desconocidos o valores inválidos: el servidor falla a mitad
//!   del lote → aquí falla ANTES, con sugerencias `did you mean`.
//!
//! API ([`Validator`], construido con [`Validator::new`] sobre una
//! [`CatalogView`]):
//!
//! * [`Validator::perm_name`]: existencia en la vista (cualquier
//!   `MergedPerm`, presente o no en el servidor; D6: se escribe por
//!   nombre) + normalización (solo U+0332 y trim, ver
//!   [`Catalog::normalize`]).
//! * [`Validator::perm_value`]: bool → 0/1 exactos; int → rango i32 del
//!   protocolo (−2³¹..=2³¹−1).
//! * [`Validator::perm_entries`]: lote completo; devuelve entradas
//!   normalizadas (nombre sin U+0332 + valor tipado) listas para
//!   [`crate::api::ServerApi::set_permissions`]. Los flags `negated`/`skip`
//!   pasan sin comprobaciones extra (TS3 los admite también en bools y
//!   combinados entre sí).
//! * [`Validator::channel_props`]: el subconjunto editable de
//!   [`ChannelProps`]; los campos READ-ONLY (`password_set`, `flag_default`)
//!   se rechazan siempre.
//! * [`Validator::server_edit_props`]: lista BLANCA de claves
//!   `virtualserver_*` ([`SERVER_EDIT_KEYS`]); la lista crece bajo demanda.
//!
//! Errores: [`InvalidInput`] con `message` + `suggestions`; el `Display`
//! los junta (`did you mean: 'x', 'y'?`) y el `From<InvalidInput> for
//! ApiError` permite usar `?` directo contra [`crate::api::ApiError`].

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use crate::api::ApiError;
use crate::catalog::{Catalog, CatalogView, MergedPerm, PermKind};
use crate::model::{ChannelProps, PermEntry, PermValue};

/// Máximo de sugerencias `did you mean` por error.
const MAX_SUGGESTIONS: usize = 3;

/// Distancia de edición máxima para considerar un nombre como sugerencia.
const MAX_EDIT_DISTANCE: usize = 3;

/// Rango del protocolo para valores `i_*`: viajan como i32 (el cable usa
/// i32; valores mayores los rechaza la validación, no el servidor).
const PERM_INT_MIN: i64 = i32::MIN as i64;
const PERM_INT_MAX: i64 = i32::MAX as i64;

/// Códecs de canal admitidos en [`ChannelProps::codec`], con su valor de
/// cable (`channel_codec=`, caps A: OpusVoice=4/OpusMusic=5 usados en vivo):
/// SpeexNarrowband=0 · SpeexWideband=1 · SpeexUltraWideband=2 · CELTMono=3 ·
/// OpusVoice=4 · OpusMusic=5. La comparación es EXACTA (sin plegado de
/// mayúsculas); el error lista los valores válidos para que la IA se
/// autocorrija.
pub const CHANNEL_CODECS: &[&str] = &[
    "SpeexNarrowband",
    "SpeexWideband",
    "SpeexUltraWideband",
    "CELTMono",
    "OpusVoice",
    "OpusMusic",
];

/// Claves admitidas por `serveredit` ([`Validator::server_edit_props`]).
///
/// Lista INICIAL mínima: solo claves con validación clara. Crece bajo
/// demanda (cada alta debe traer su regla + tests). Las claves fuera de
/// esta lista son error AQUÍ aunque el servidor las ignore — así la IA ve
/// el fallo en su propia entrada y no un silencio del servidor. Las reglas
/// G3 (p. ej. no bajar/bajar el nivel de seguridad por debajo del de
/// nuestras identidades) viven en los guards de 2.6, no aquí.
///
/// Grupos por defecto: cada clave entra en sus DOS grafías. El cable REAL
/// (TeaSpeak, tal como lo captura/emite `LiveServerApi::server_info`) va
/// SIN el segundo guión bajo (`virtualserver_default_servergroup`,
/// `virtualserver_default_channelgroup`); la forma de la documentación TS3
/// lo lleva (`…_server_group`). Ambas son la MISMA clave semántica con la
/// MISMA regla: sin las dos, los valores de grupo por defecto capturados en
/// vivo quedarían fuera de la lista blanca del diff de ajustes (ver
/// `server_setting_map`) y los restores no los restaurarían.
pub const SERVER_EDIT_KEYS: &[&str] = &[
    "virtualserver_name",
    "virtualserver_welcomemessage",
    "virtualserver_hostmessage",
    "virtualserver_maxclients",
    "virtualserver_password",
    "virtualserver_default_servergroup",
    "virtualserver_default_server_group",
    "virtualserver_default_channelgroup",
    "virtualserver_default_channel_group",
    "virtualserver_default_channeladmingroup",
    "virtualserver_default_channel_admin_group",
    "virtualserver_needed_identity_security_level",
];

/// Tope de caracteres para textos libres (`welcomemessage`/`hostmessage`):
/// 8 KB, mismo orden que el buffer del servidor; sobra para mensajes.
const FREE_TEXT_CAP: usize = 8192;

/// Tope de caracteres del nombre del servidor virtual.
const SERVER_NAME_CAP: usize = 64;

/// Tope de caracteres del nombre de canal (1..=40, el límite clásico TS3).
const CHANNEL_NAME_CAP: usize = 40;

/// Tope de calidad de códec (`channel_codec_quality`, caps A: 7–8 en vivo).
const CODEC_QUALITY_MAX: i64 = 10;

// ------------------------------------------------------------- el error ----

/// Entrada inválida detectada antes de tocar el servidor (tarea 2.5).
///
/// `message` es legible y menciona el campo/permiso culpable;
/// `suggestions` trae hasta [`MAX_SUGGESTIONS`] nombres parecidos para
/// errores de permiso desconocido. El `Display` junta ambos:
/// `invalid input: <message> (did you mean: 'a', 'b'?)`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct InvalidInput {
    pub message: String,
    pub suggestions: Vec<String>,
}

impl InvalidInput {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            suggestions: Vec::new(),
        }
    }
}

impl fmt::Display for InvalidInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid input: {}", self.message)?;
        if !self.suggestions.is_empty() {
            let list = self
                .suggestions
                .iter()
                .map(|s| format!("'{s}'"))
                .collect::<Vec<_>>()
                .join(", ");
            write!(f, " (did you mean: {list}?)")?;
        }
        Ok(())
    }
}

/// Conversión al error de dominio: las sugerencias quedan horneadas en el
/// mensaje de [`ApiError::InvalidInput`] (nada se pierde en el `?`).
impl From<InvalidInput> for ApiError {
    fn from(e: InvalidInput) -> ApiError {
        ApiError::InvalidInput(e.to_string())
    }
}

// ---------------------------------------------------------- el validador ----

/// Validador de entradas contra una vista de catálogo (tarea 2.5).
///
/// Barato de construir (`&CatalogView`); las tools de la Fase 5 lo crean
/// por petición sobre la vista fusionada catálogo+permissionlist.
pub struct Validator<'a> {
    view: &'a CatalogView,
}

impl<'a> Validator<'a> {
    /// Validador sobre una vista fusionada (tarea 2.3).
    pub fn new(view: &'a CatalogView) -> Self {
        Self { view }
    }

    /// Resuelve y verifica la existencia de un nombre de permiso.
    ///
    /// Normaliza ([`Catalog::normalize`]: solo U+0332 + trim) y busca en la
    /// vista ([`CatalogView::get`]: cualquier permiso del catálogo, esté o
    /// no presente en el servidor conectado). Desconocido → error con
    /// hasta [`MAX_SUGGESTIONS`] sugerencias. Devuelve el nombre
    /// NORMALIZADO (la forma que viaja por el cable, D6).
    pub fn perm_name(&self, name: &str) -> Result<String, InvalidInput> {
        self.resolve_name(name).map(|(normalized, _)| normalized)
    }

    /// Valida el valor crudo de un permiso según su tipo y lo tipa.
    ///
    /// * `Bool` (nombres `b_*`): solo 0 o 1 → [`PermValue::Bool`].
    /// * `Int` (nombres `i_*`): rango i32 del protocolo →
    ///   [`PermValue::Int`].
    ///
    /// Permiso desconocido → error con sugerencias (misma vía que
    /// [`Self::perm_name`]). Valor fuera de tipo/rango → error que nombra
    /// el permiso, el tipo y la forma válida.
    pub fn perm_value(&self, name: &str, raw: i64) -> Result<PermValue, InvalidInput> {
        let (normalized, perm) = self.resolve_name(name)?;
        match perm.kind {
            PermKind::Bool => match raw {
                0 => Ok(PermValue::Bool(false)),
                1 => Ok(PermValue::Bool(true)),
                _ => Err(InvalidInput::new(format!(
                    "permission '{normalized}' is a bool (PermKind::Bool): \
                     value must be 0 or 1 (got {raw})"
                ))),
            },
            PermKind::Int => {
                if (PERM_INT_MIN..=PERM_INT_MAX).contains(&raw) {
                    Ok(PermValue::Int(raw))
                } else {
                    Err(InvalidInput::new(format!(
                        "permission '{normalized}' is an integer (PermKind::Int): \
                         value must fit i32 ({PERM_INT_MIN}..={PERM_INT_MAX}) (got {raw})"
                    )))
                }
            }
        }
    }

    /// Valida un LOTE de entradas de permisos y devuelve las copias
    /// normalizadas (nombre sin U+0332 + valor tipado), en el mismo orden,
    /// listas para [`crate::api::ServerApi::set_permissions`].
    ///
    /// Por cada entrada: nombre válido (con sugerencias si falla) y valor
    /// válido para su tipo. Nombres duplicados dentro del lote (tras
    /// normalizar) → error. Un fallo aborta el lote nombrando la entrada
    /// (`entry #<índice>: …`). Los flags `negated`/`skip` pasan tal cual:
    /// TS3 los admite sobre bools y combinados entre sí, así que aquí no se
    /// prohíben combinaciones. Lote vacío → `Ok(vec![])` (no-op, igual que
    /// la API).
    pub fn perm_entries(&self, entries: &[PermEntry]) -> Result<Vec<PermEntry>, InvalidInput> {
        let mut out = Vec::with_capacity(entries.len());
        let mut seen = HashSet::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            let (normalized, _) = self
                .resolve_name(&entry.name)
                .map_err(|e| in_batch(e, idx))?;
            let value = self
                .perm_value(&entry.name, entry.value.raw())
                .map_err(|e| in_batch(e, idx))?;
            if !seen.insert(normalized.clone()) {
                return Err(InvalidInput::new(format!(
                    "entry #{idx}: duplicate permission '{normalized}' \
                     (each permission may appear once per batch)"
                )));
            }
            out.push(PermEntry {
                name: normalized,
                id: entry.id,
                value,
                negated: entry.negated,
                skip: entry.skip,
            });
        }
        Ok(out)
    }

    /// Resuelve el nombre y devuelve (normalizado, permiso fusionado).
    fn resolve_name(&self, name: &str) -> Result<(String, &MergedPerm), InvalidInput> {
        let normalized = Catalog::normalize(name);
        if normalized.is_empty() {
            return Err(InvalidInput::new("empty permission name"));
        }
        match self.view.get(&normalized) {
            Some(perm) => Ok((normalized, perm)),
            None => Err(InvalidInput {
                message: format!("unknown permission '{name}'"),
                suggestions: self.suggestions_for(&normalized),
            }),
        }
    }

    /// Hasta [`MAX_SUGGESTIONS`] nombres cercanos a `want` (ya normalizado).
    ///
    /// Ranking: (a) longitud del prefijo común (mayor primero), (b) tapping
    /// como desempate la distancia de Levenshtein (menor primero), y (c) el
    /// nombre alfabéticamente para que el orden sea determinista. Solo
    /// entran candidatos con distancia ≤ [`MAX_EDIT_DISTANCE`]: un nombre
    /// lejano no genera sugerencias (mejor un mensaje claro que ruido).
    fn suggestions_for(&self, want: &str) -> Vec<String> {
        let want_chars: Vec<char> = want.to_lowercase().chars().collect();
        let mut scored: Vec<(usize, usize, &str)> = Vec::new();
        for perm in self.view.perms() {
            let cand_chars: Vec<char> = perm.name.to_lowercase().chars().collect();
            let Some(dist) = bounded_edit_distance(&want_chars, &cand_chars, MAX_EDIT_DISTANCE)
            else {
                continue;
            };
            scored.push((
                common_prefix_len(&want_chars, &cand_chars),
                MAX_EDIT_DISTANCE - dist,
                perm.name.as_str(),
            ));
        }
        scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2)));
        scored.truncate(MAX_SUGGESTIONS);
        scored
            .into_iter()
            .map(|(_, _, name)| name.to_owned())
            .collect()
    }

    // ------------------------------------------------------ canal ----

    /// Valida el subconjunto editable de propiedades de canal.
    ///
    /// Reglas por campo (solo se validan los campos `Some`; ver
    /// [`ChannelProps`]):
    ///
    /// * `name`: 1..=40 chars.
    /// * `topic` / `description`: no vacíos y sin caracteres de control
    ///   salvo `\n` (TS3 admite textos largos; no se recorta aquí).
    /// * `password`: nunca vacía (o contraseña real, o `None`).
    /// * `codec`: uno de [`CHANNEL_CODECS`] (comparación exacta).
    /// * `codec_quality`: 0..=10 · `max_clients`/`max_family_clients`:
    ///   ≥ −1 (−1 = ilimitado) · `needed_talk_power`: ≥ 0.
    /// * `flag_permanent` y `flag_semi_permanent` juntos a `true` → error.
    /// * READ-ONLY (siempre error): `password_set` (el servidor solo dice
    ///   si hay contraseña) y `flag_default` (G1: no se puede poner ni
    ///   quitar por esta vía).
    /// * Sin ningún campo `Some` → error (el servidor respondería 1283
    ///   "sql no modifications", caps A).
    ///
    /// Se rechaza el PRIMER campo inválido en el orden de arriba.
    pub fn channel_props(&self, props: &ChannelProps) -> Result<(), InvalidInput> {
        // Campos de solo lectura: jamás deben viajar al servidor.
        if props.password_set.is_some() {
            return Err(InvalidInput::new(
                "password_set is read-only: the server only reports whether a \
                 channel has a password; do not send it",
            ));
        }
        if props.flag_default.is_some() {
            return Err(InvalidInput::new(
                "flag_default is read-only (G1): the default-channel flag \
                 cannot be set or unset via channel edits",
            ));
        }

        let mut any = false;
        if let Some(name) = &props.name {
            any = true;
            let chars = name.chars().count();
            if chars == 0 {
                return Err(InvalidInput::new("channel name cannot be empty"));
            }
            if chars > CHANNEL_NAME_CAP {
                return Err(InvalidInput::new(format!(
                    "channel name is {chars} chars; limit is {CHANNEL_NAME_CAP}"
                )));
            }
        }
        if let Some(topic) = &props.topic {
            any = true;
            check_channel_text(topic, "channel topic")?;
        }
        if let Some(description) = &props.description {
            any = true;
            check_channel_text(description, "channel description")?;
        }
        if let Some(password) = &props.password {
            any = true;
            if password.is_empty() {
                return Err(InvalidInput::new(
                    "channel password cannot be empty: set a real password or \
                     omit the field",
                ));
            }
        }
        if let Some(codec) = &props.codec {
            any = true;
            if !CHANNEL_CODECS.contains(&codec.as_str()) {
                return Err(InvalidInput::new(format!(
                    "unknown channel codec '{codec}'; valid codecs: {}",
                    CHANNEL_CODECS.join(", ")
                )));
            }
        }
        if let Some(quality) = props.codec_quality {
            any = true;
            if !(0..=CODEC_QUALITY_MAX).contains(&quality) {
                return Err(InvalidInput::new(format!(
                    "channel codec_quality must be in 0..={CODEC_QUALITY_MAX} (got {quality})"
                )));
            }
        }
        if let Some(v) = props.max_clients {
            any = true;
            if v < -1 {
                return Err(InvalidInput::new(format!(
                    "channel max_clients must be >= -1 (-1 = unlimited; got {v})"
                )));
            }
        }
        if let Some(v) = props.max_family_clients {
            any = true;
            if v < -1 {
                return Err(InvalidInput::new(format!(
                    "channel max_family_clients must be >= -1 (-1 = unlimited; got {v})"
                )));
            }
        }
        if let Some(v) = props.needed_talk_power {
            any = true;
            if v < 0 {
                return Err(InvalidInput::new(format!(
                    "channel needed_talk_power must be >= 0 (got {v})"
                )));
            }
        }
        if props.flag_permanent == Some(true) && props.flag_semi_permanent == Some(true) {
            return Err(InvalidInput::new(
                "channel cannot be flag_permanent and flag_semi_permanent at \
                 once: pick one type",
            ));
        }
        if !any {
            return Err(InvalidInput::new(
                "no fields to edit (all channel properties are None)",
            ));
        }
        Ok(())
    }

    // ---------------------------------------------------- servidor ----

    /// Valida las claves de `serveredit` contra la lista blanca
    /// ([`SERVER_EDIT_KEYS`]) y sus reglas por clave.
    ///
    /// Reglas:
    ///
    /// | clave | regla |
    /// |---|---|
    /// | `virtualserver_name` | no vacío, ≤ 64 chars |
    /// | `virtualserver_welcomemessage` | ≤ 8192 chars (texto libre) |
    /// | `virtualserver_hostmessage` | ≤ 8192 chars (texto libre) |
    /// | `virtualserver_maxclients` | entero ≥ 0 |
    /// | `virtualserver_password` | no vacía (quitarla no está soportado aquí) |
    /// | `virtualserver_default_servergroup` / `virtualserver_default_server_group` | entero ≥ 1 |
    /// | `virtualserver_default_channelgroup` / `virtualserver_default_channel_group` | entero ≥ 1 |
    /// | `virtualserver_default_channeladmingroup` / `virtualserver_default_channel_admin_group` | entero ≥ 1 |
    /// | `virtualserver_needed_identity_security_level` | entero 1..=30 |
    ///
    /// El techo 30 del nivel de seguridad es de VALIDACIÓN (valores altos
    /// impiden entrar a cualquiera); que el EDITOR no se deje fuera es
    /// política G3 de los guards (2.6). Mapa vacío → error (1283 seguro).
    /// Clave desconocida → error listando las admitidas.
    pub fn server_edit_props(&self, props: &BTreeMap<String, String>) -> Result<(), InvalidInput> {
        if props.is_empty() {
            return Err(InvalidInput::new(
                "empty server_edit properties: nothing to edit",
            ));
        }
        for (key, value) in props {
            match key.as_str() {
                "virtualserver_name" => {
                    let chars = value.chars().count();
                    if chars == 0 {
                        return Err(InvalidInput::new(format!("{key} cannot be empty")));
                    }
                    if chars > SERVER_NAME_CAP {
                        return Err(InvalidInput::new(format!(
                            "{key} is {chars} chars; limit is {SERVER_NAME_CAP}"
                        )));
                    }
                }
                "virtualserver_welcomemessage" | "virtualserver_hostmessage" => {
                    let chars = value.chars().count();
                    if chars > FREE_TEXT_CAP {
                        return Err(InvalidInput::new(format!(
                            "{key} is {chars} chars; limit is {FREE_TEXT_CAP}"
                        )));
                    }
                }
                "virtualserver_maxclients" => {
                    let n = parse_number(key, value)?;
                    if n < 0 {
                        return Err(InvalidInput::new(format!(
                            "{key} must be an integer >= 0 (got '{value}')"
                        )));
                    }
                }
                "virtualserver_password" => {
                    if value.is_empty() {
                        return Err(InvalidInput::new(format!(
                            "{key} cannot be empty: send a real password \
                             (removing the server password is not supported here)"
                        )));
                    }
                }
                "virtualserver_default_servergroup"
                | "virtualserver_default_server_group"
                | "virtualserver_default_channelgroup"
                | "virtualserver_default_channel_group"
                | "virtualserver_default_channeladmingroup"
                | "virtualserver_default_channel_admin_group" => {
                    let n = parse_number(key, value)?;
                    if n < 1 {
                        return Err(InvalidInput::new(format!(
                            "{key} must be an integer >= 1 (got '{value}')"
                        )));
                    }
                }
                "virtualserver_needed_identity_security_level" => {
                    let n = parse_number(key, value)?;
                    if !(1..=30).contains(&n) {
                        return Err(InvalidInput::new(format!(
                            "{key} must be an integer in 1..=30 (got '{value}'); \
                             validation caps at 30 (G3 policy lives in the guards)"
                        )));
                    }
                }
                other => {
                    return Err(InvalidInput::new(format!(
                        "unknown server_edit key '{other}'; supported keys: {}",
                        SERVER_EDIT_KEYS.join(", ")
                    )));
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------- helpers ----

/// Prefija el índice del lote al mensaje de un error de entrada.
fn in_batch(mut e: InvalidInput, idx: usize) -> InvalidInput {
    e.message = format!("entry #{idx}: {}", e.message);
    e
}

/// Texto de canal: no vacío y sin caracteres de control salvo `\n`.
fn check_channel_text(value: &str, what: &str) -> Result<(), InvalidInput> {
    if value.is_empty() {
        return Err(InvalidInput::new(format!("{what} cannot be empty")));
    }
    if let Some(c) = value.chars().find(|&c| c.is_control() && c != '\n') {
        return Err(InvalidInput::new(format!(
            "{what} contains control character U+{:04X} (only \\n is allowed)",
            c as u32
        )));
    }
    Ok(())
}

/// Parsea un valor numérico de `serveredit` (trim incluido).
fn parse_number(key: &str, value: &str) -> Result<i64, InvalidInput> {
    value
        .trim()
        .parse::<i64>()
        .map_err(|_| InvalidInput::new(format!("{key} must be an integer (got '{value}')")))
}

/// Prefijo común de chars (para el ranking de sugerencias).
fn common_prefix_len(a: &[char], b: &[char]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

/// Distancia de Levenshtein (inserción/borrado/sustitución, coste 1) sobre
/// chars, con corte temprano: `None` si seguro que supera `max` (diferencia
/// de longitudes o una fila entera ya por encima). Sin dependencias: los
/// nombres de permiso miden < 100 chars, el DP de dos filas sobra.
fn bounded_edit_distance(a: &[char], b: &[char], max: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr: Vec<usize> = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            row_min = row_min.min(curr[j + 1]);
        }
        if row_min > max {
            return None;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev[b.len()];
    (dist <= max).then_some(dist)
}

// --------------------------------------------------------------- tests ----

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LivePermission;

    /// permissionlist 1.5.6 real (fuente del catálogo) para la vista realista.
    const LIVE_156_JSON: &str =
        include_str!("../../../data/live/permissionlist_1.5.6_teaspeak.json");

    #[derive(serde::Deserialize)]
    struct LiveFile {
        permissions: Vec<LivePermission>,
    }

    /// Vista realista: catálogo embebido + permissionlist 1.5.6 (359 perms).
    fn real_view() -> CatalogView {
        let live: LiveFile = serde_json::from_str(LIVE_156_JSON).expect("live json parses");
        CatalogView::merge(Catalog::embedded(), &live.permissions)
    }

    /// Vista sintética mínima con nombres controlados (sugerencias y
    /// semántica include-absent de `view.get()`).
    fn tiny_view() -> CatalogView {
        let json = r#"{
            "schema_version": 1,
            "permissions": [
                {"name": "i_power_a", "kind": "int", "category_id_end": 0, "teaspeak_only": false},
                {"name": "i_power_b", "kind": "int", "category_id_end": 0, "teaspeak_only": false},
                {"name": "i_power_c", "kind": "int", "category_id_end": 0, "teaspeak_only": false},
                {"name": "i_power_d", "kind": "int", "category_id_end": 0, "teaspeak_only": false}
            ]
        }"#;
        let catalog = Catalog::parse(json).expect("tiny catalog parses");
        CatalogView::merge(&catalog, &[])
    }

    /// Entrada de prueba: el valor viaja como Int(raw); `perm_entries`
    /// re-deriva el tipo desde el catálogo (lo que se valida es el raw).
    fn entry(name: &str, raw: i64) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value: PermValue::Int(raw),
            negated: false,
            skip: false,
        }
    }

    // ---- perm_name ----

    #[test]
    fn perm_name_valid_exact() {
        let v = real_view();
        assert_eq!(
            Validator::new(&v)
                .perm_name("b_channel_create_temporary")
                .expect("valid"),
            "b_channel_create_temporary"
        );
    }

    #[test]
    fn perm_name_combining_low_line_resolves() {
        let v = real_view();
        assert_eq!(
            Validator::new(&v)
                .perm_name("b\u{0332}_channel_create_temporary")
                .expect("U+0332 normalizes away"),
            "b_channel_create_temporary"
        );
    }

    #[test]
    fn perm_name_typo_gets_suggestion() {
        let v = real_view();
        let err = Validator::new(&v)
            .perm_name("b_channel_create_temporar")
            .expect_err("typo");
        assert!(
            err.suggestions
                .iter()
                .any(|s| s == "b_channel_create_temporary"),
            "suggestions: {:?}",
            err.suggestions
        );
        assert!(err.message.contains("b_channel_create_temporar"));
    }

    #[test]
    fn perm_name_far_off_has_no_suggestions() {
        let v = real_view();
        let err = Validator::new(&v)
            .perm_name("xyzzy_plugh_xyzzy_plugh")
            .expect_err("far off");
        assert!(err.suggestions.is_empty(), "got: {:?}", err.suggestions);
        assert!(err.message.contains("xyzzy_plugh_xyzzy_plugh"));
    }

    #[test]
    fn perm_name_empty_is_rejected() {
        let v = real_view();
        let err = Validator::new(&v).perm_name("   ").expect_err("empty");
        assert!(err.message.contains("empty permission name"));
        assert!(err.suggestions.is_empty());
    }

    #[test]
    fn perm_name_absent_from_server_but_catalogued_resolves() {
        // Vista sin lista viva: los permisos del catálogo siguen existiendo
        // en la vista (semántica `view.get()` del brief).
        let v = tiny_view();
        assert_eq!(
            Validator::new(&v)
                .perm_name("i_power_a")
                .expect("exists in view"),
            "i_power_a"
        );
    }

    // ---- sugerencias (algoritmo, con vista controlada) ----

    #[test]
    fn suggestions_rank_prefix_then_distance_then_name() {
        // "i_power_x" está a distancia 1 de los 4 nombres y comparte prefijo
        // con todos: el desempate alfabético da a, b, c (tope de 3).
        let v = tiny_view();
        let err = Validator::new(&v).perm_name("i_power_x").expect_err("typo");
        assert_eq!(err.suggestions, vec!["i_power_a", "i_power_b", "i_power_c"]);
    }

    #[test]
    fn suggestions_need_distance_within_three() {
        let v = tiny_view();
        let err = Validator::new(&v)
            .perm_name("totally_different_thing")
            .expect_err("far off");
        assert!(err.suggestions.is_empty(), "got: {:?}", err.suggestions);
    }

    // ---- perm_value ----

    #[test]
    fn bool_accepts_zero_and_one() {
        let v = real_view();
        let val = Validator::new(&v);
        assert_eq!(
            val.perm_value("b_channel_create_temporary", 0).expect("0"),
            PermValue::Bool(false)
        );
        assert_eq!(
            val.perm_value("b_channel_create_temporary", 1).expect("1"),
            PermValue::Bool(true)
        );
    }

    #[test]
    fn bool_rejects_other_values() {
        let v = real_view();
        let val = Validator::new(&v);
        for raw in [2, -1] {
            let err = val
                .perm_value("b_channel_create_temporary", raw)
                .expect_err("not 0/1");
            assert!(
                err.message.contains("PermKind::Bool"),
                "got: {}",
                err.message
            );
            assert!(err.message.contains("0 or 1"), "got: {}", err.message);
            assert!(err.message.contains("b_channel_create_temporary"));
        }
    }

    #[test]
    fn int_accepts_i32_bounds() {
        let v = real_view();
        let val = Validator::new(&v);
        let name = "i_channel_create_modify_with_codec_maxquality";
        assert_eq!(
            val.perm_value(name, i32::MIN as i64).expect("i32::MIN"),
            PermValue::Int(i32::MIN as i64)
        );
        assert_eq!(
            val.perm_value(name, i32::MAX as i64).expect("i32::MAX"),
            PermValue::Int(i32::MAX as i64)
        );
    }

    #[test]
    fn int_rejects_beyond_i32() {
        let v = real_view();
        let val = Validator::new(&v);
        let name = "i_channel_create_modify_with_codec_maxquality";
        for raw in [(1i64 << 31), -(1i64 << 31) - 1] {
            let err = val.perm_value(name, raw).expect_err("out of i32");
            assert!(
                err.message.contains("PermKind::Int"),
                "got: {}",
                err.message
            );
            assert!(err.message.contains("i32"), "got: {}", err.message);
        }
    }

    #[test]
    fn value_unknown_name_errors_with_suggestions() {
        let v = real_view();
        let err = Validator::new(&v)
            .perm_value("b_channel_create_temporar", 1)
            .expect_err("typo");
        assert!(
            err.suggestions
                .iter()
                .any(|s| s == "b_channel_create_temporary"),
            "suggestions: {:?}",
            err.suggestions
        );
    }

    // ---- perm_entries ----

    #[test]
    fn batch_ok_returns_normalized_typed_entries() {
        let v = real_view();
        let out = Validator::new(&v)
            .perm_entries(&[
                entry("b_channel_create_temporary", 1),
                entry("i\u{0332}_channel_modify_power", 75),
            ])
            .expect("valid batch");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name, "b_channel_create_temporary");
        assert_eq!(out[0].value, PermValue::Bool(true));
        // El U+0332 del input sale normalizado; el valor queda tipado Int.
        assert_eq!(out[1].name, "i_channel_modify_power");
        assert_eq!(out[1].value, PermValue::Int(75));
        assert!(!out[0].negated && !out[0].skip);
    }

    #[test]
    fn batch_preserves_negated_and_skip() {
        let v = real_view();
        let mut e = entry("i_channel_modify_power", 75);
        e.negated = true;
        e.skip = true;
        let out = Validator::new(&v).perm_entries(&[e]).expect("valid");
        assert!(out[0].negated && out[0].skip);
    }

    #[test]
    fn batch_rejects_duplicates_after_normalization() {
        let v = real_view();
        let err = Validator::new(&v)
            .perm_entries(&[
                entry("b_channel_create_temporary", 1),
                entry("b\u{0332}_channel_create_temporary", 0),
            ])
            .expect_err("duplicate");
        assert!(err.message.contains("duplicate"), "got: {}", err.message);
        assert!(err.message.contains("b_channel_create_temporary"));
    }

    #[test]
    fn batch_fails_naming_the_bad_entry() {
        let v = real_view();
        let err = Validator::new(&v)
            .perm_entries(&[
                entry("i_channel_modify_power", 75),
                entry("b_channel_create_temporary", 2),
            ])
            .expect_err("bad value in second entry");
        assert!(err.message.contains("entry #1"), "got: {}", err.message);
        assert!(
            err.message.contains("b_channel_create_temporary"),
            "got: {}",
            err.message
        );
    }

    #[test]
    fn batch_fails_naming_the_unknown_entry() {
        let v = real_view();
        let err = Validator::new(&v)
            .perm_entries(&[entry("b_permission_that_does_not_exist", 1)])
            .expect_err("unknown name");
        assert!(err.message.contains("entry #0"), "got: {}", err.message);
        assert!(
            err.message.contains("unknown permission"),
            "got: {}",
            err.message
        );
    }

    #[test]
    fn batch_empty_is_ok_noop() {
        let v = real_view();
        let out = Validator::new(&v).perm_entries(&[]).expect("empty batch");
        assert!(out.is_empty());
    }

    // ---- channel_props ----

    fn full_props() -> ChannelProps {
        ChannelProps {
            name: Some("[mcp-test] lobby".into()),
            topic: Some("line1\nline2".into()),
            description: Some("a nice room".into()),
            password: Some("pw".into()),
            codec: Some("OpusVoice".into()),
            codec_quality: Some(8),
            // −1 = ilimitado (valor real del servidor, caps A).
            max_clients: Some(-1),
            max_family_clients: Some(-1),
            flag_permanent: Some(true),
            needed_talk_power: Some(0),
            ..ChannelProps::default()
        }
    }

    #[test]
    fn channel_props_happy_path() {
        let v = real_view();
        Validator::new(&v)
            .channel_props(&full_props())
            .expect("valid props");
    }

    #[test]
    fn channel_name_bounds() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut empty = full_props();
        empty.name = Some(String::new());
        assert!(val.channel_props(&empty).is_err());
        let mut long = full_props();
        long.name = Some("a".repeat(41));
        let err = val.channel_props(&long).expect_err("41 chars");
        assert!(err.message.contains("40"), "got: {}", err.message);
        let mut exact = full_props();
        exact.name = Some("a".repeat(40));
        val.channel_props(&exact).expect("40 chars fits");
    }

    #[test]
    fn channel_topic_and_description_text_rules() {
        let v = real_view();
        let val = Validator::new(&v);
        // vacíos
        let mut p = full_props();
        p.topic = Some(String::new());
        assert!(val.channel_props(&p).is_err());
        let mut p = full_props();
        p.description = Some(String::new());
        assert!(val.channel_props(&p).is_err());
        // control chars (el \r es control: solo \n pasa)
        let mut p = full_props();
        p.topic = Some("bad\u{1}char".into());
        let err = val.channel_props(&p).expect_err("control char in topic");
        assert!(err.message.contains("control"), "got: {}", err.message);
        let mut p = full_props();
        p.description = Some("bad\rchar".into());
        assert!(val.channel_props(&p).is_err());
    }

    #[test]
    fn channel_limits_accept_minus_one_reject_below() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = full_props();
        p.max_clients = Some(-2);
        let err = val.channel_props(&p).expect_err("max_clients");
        assert!(err.message.contains("max_clients"), "got: {}", err.message);
        let mut p = full_props();
        p.max_family_clients = Some(-2);
        assert!(val.channel_props(&p).is_err());
    }

    #[test]
    fn channel_codec_quality_bounds() {
        let v = real_view();
        let val = Validator::new(&v);
        for bad in [-1, 11] {
            let mut p = full_props();
            p.codec_quality = Some(bad);
            let err = val.channel_props(&p).expect_err("quality");
            assert!(
                err.message.contains("codec_quality"),
                "got: {}",
                err.message
            );
        }
        let mut p = full_props();
        p.codec_quality = Some(0);
        val.channel_props(&p).expect("0 fits");
        let mut p = full_props();
        p.codec_quality = Some(10);
        val.channel_props(&p).expect("10 fits");
    }

    #[test]
    fn channel_codec_must_be_known() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = full_props();
        p.codec = Some("OpusHifi".into());
        let err = val.channel_props(&p).expect_err("unknown codec");
        assert!(err.message.contains("OpusVoice"), "got: {}", err.message);
        // Cada códec válido pasa.
        for codec in CHANNEL_CODECS {
            let mut p = full_props();
            p.codec = Some((*codec).into());
            val.channel_props(&p)
                .unwrap_or_else(|e| panic!("{codec}: {e}"));
        }
    }

    #[test]
    fn channel_needed_talk_power_non_negative() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = full_props();
        p.needed_talk_power = Some(-1);
        let err = val.channel_props(&p).expect_err("negative talk power");
        assert!(
            err.message.contains("needed_talk_power"),
            "got: {}",
            err.message
        );
    }

    #[test]
    fn channel_permanent_and_semi_exclusive() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = full_props();
        p.flag_semi_permanent = Some(true);
        let err = val.channel_props(&p).expect_err("both flags");
        assert!(
            err.message.contains("semi_permanent"),
            "got: {}",
            err.message
        );
    }

    #[test]
    fn channel_password_empty_rejected() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = full_props();
        p.password = Some(String::new());
        let err = val.channel_props(&p).expect_err("empty password");
        assert!(err.message.contains("password"), "got: {}", err.message);
    }

    #[test]
    fn channel_readonly_fields_rejected() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = full_props();
        p.password_set = Some(true);
        let err = val.channel_props(&p).expect_err("password_set");
        assert!(err.message.contains("read-only"), "got: {}", err.message);
        let mut p = full_props();
        p.flag_default = Some(false);
        let err = val.channel_props(&p).expect_err("flag_default");
        assert!(err.message.contains("read-only"), "got: {}", err.message);
        assert!(err.message.contains("G1"), "got: {}", err.message);
    }

    #[test]
    fn channel_no_fields_rejected() {
        let v = real_view();
        let val = Validator::new(&v);
        let err = val
            .channel_props(&ChannelProps::default())
            .expect_err("empty");
        assert!(
            err.message.contains("no fields to edit"),
            "got: {}",
            err.message
        );
    }

    // ---- server_edit_props ----

    fn all_server_keys() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("virtualserver_name".into(), "My Server".into()),
            ("virtualserver_welcomemessage".into(), "hola".into()),
            ("virtualserver_hostmessage".into(), "msg".into()),
            ("virtualserver_maxclients".into(), "32".into()),
            ("virtualserver_password".into(), "s3cret".into()),
            ("virtualserver_default_server_group".into(), "1".into()),
            ("virtualserver_default_channel_group".into(), "4".into()),
            (
                "virtualserver_default_channel_admin_group".into(),
                "5".into(),
            ),
            (
                "virtualserver_needed_identity_security_level".into(),
                "8".into(),
            ),
        ])
    }

    #[test]
    fn server_edit_happy_path_all_keys() {
        let v = real_view();
        Validator::new(&v)
            .server_edit_props(&all_server_keys())
            .expect("all keys valid");
    }

    #[test]
    fn server_edit_empty_map_rejected() {
        let v = real_view();
        let err = Validator::new(&v)
            .server_edit_props(&BTreeMap::new())
            .expect_err("empty");
        assert!(
            err.message.contains("nothing to edit"),
            "got: {}",
            err.message
        );
    }

    #[test]
    fn server_edit_unknown_key_lists_supported() {
        let v = real_view();
        let mut props = all_server_keys();
        props.insert("virtualserver_bogus_key".into(), "1".into());
        let err = Validator::new(&v)
            .server_edit_props(&props)
            .expect_err("unknown key");
        assert!(
            err.message.contains("virtualserver_bogus_key"),
            "got: {}",
            err.message
        );
        assert!(
            err.message.contains("supported keys"),
            "got: {}",
            err.message
        );
        assert!(
            err.message.contains("virtualserver_name"),
            "got: {}",
            err.message
        );
        assert!(err.suggestions.is_empty());
    }

    #[test]
    fn server_edit_name_rules() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = all_server_keys();
        p.insert("virtualserver_name".into(), String::new());
        assert!(val.server_edit_props(&p).is_err());
        let mut p = all_server_keys();
        p.insert("virtualserver_name".into(), "a".repeat(65));
        let err = val.server_edit_props(&p).expect_err("65 chars");
        assert!(err.message.contains("64"), "got: {}", err.message);
        let mut p = all_server_keys();
        p.insert("virtualserver_name".into(), "a".repeat(64));
        val.server_edit_props(&p).expect("64 chars fits");
    }

    #[test]
    fn server_edit_free_text_cap() {
        let v = real_view();
        let val = Validator::new(&v);
        for key in ["virtualserver_welcomemessage", "virtualserver_hostmessage"] {
            let mut p = all_server_keys();
            p.insert(key.into(), "x".repeat(8193));
            let err = val.server_edit_props(&p).expect_err("over cap");
            assert!(err.message.contains(key), "got: {}", err.message);
            assert!(err.message.contains("8192"), "got: {}", err.message);
            let mut p = all_server_keys();
            p.insert(key.into(), "x".repeat(8192));
            val.server_edit_props(&p)
                .unwrap_or_else(|e| panic!("{key}: {e}"));
        }
    }

    #[test]
    fn server_edit_maxclients_rules() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = all_server_keys();
        p.insert("virtualserver_maxclients".into(), "0".into());
        val.server_edit_props(&p).expect("0 fits");
        for bad in ["-1", "abc", ""] {
            let mut p = all_server_keys();
            p.insert("virtualserver_maxclients".into(), bad.into());
            let err = val.server_edit_props(&p).expect_err("bad maxclients");
            assert!(
                err.message.contains("virtualserver_maxclients"),
                "got: {}",
                err.message
            );
        }
    }

    #[test]
    fn server_edit_password_empty_rejected() {
        let v = real_view();
        let val = Validator::new(&v);
        let mut p = all_server_keys();
        p.insert("virtualserver_password".into(), String::new());
        let err = val.server_edit_props(&p).expect_err("empty password");
        assert!(
            err.message.contains("virtualserver_password"),
            "got: {}",
            err.message
        );
    }

    #[test]
    fn server_edit_default_groups_need_at_least_one() {
        let v = real_view();
        let val = Validator::new(&v);
        for key in [
            "virtualserver_default_servergroup",
            "virtualserver_default_server_group",
            "virtualserver_default_channelgroup",
            "virtualserver_default_channel_group",
            "virtualserver_default_channeladmingroup",
            "virtualserver_default_channel_admin_group",
        ] {
            let mut p = all_server_keys();
            p.insert(key.into(), "0".into());
            let err = val.server_edit_props(&p).expect_err("0 is invalid");
            assert!(err.message.contains(key), "got: {}", err.message);
            assert!(err.message.contains(">= 1"), "got: {}", err.message);
        }
    }

    #[test]
    fn server_edit_default_group_keys_both_spellings_accepted() {
        // Cada clave de grupo por defecto en sus DOS grafías — la del cable
        // REAL (TeaSpeak, sin el segundo guión bajo, tal como la emite
        // `LiveServerApi::server_info`) y la de los docs TS3 (con él) — es
        // una clave CONOCIDA de la lista blanca (la misma regla para las
        // dos; sin esto, el diff de ajustes descarta la grafía del cable).
        let v = real_view();
        let val = Validator::new(&v);
        for key in [
            "virtualserver_default_servergroup",
            "virtualserver_default_server_group",
            "virtualserver_default_channelgroup",
            "virtualserver_default_channel_group",
            "virtualserver_default_channeladmingroup",
            "virtualserver_default_channel_admin_group",
        ] {
            let mut p = all_server_keys();
            p.insert(key.into(), "2".into());
            val.server_edit_props(&p)
                .unwrap_or_else(|e| panic!("{key}: {e}"));
        }
    }

    #[test]
    fn server_edit_security_level_bounds() {
        let v = real_view();
        let val = Validator::new(&v);
        let key = "virtualserver_needed_identity_security_level";
        for ok in ["1", "30"] {
            let mut p = all_server_keys();
            p.insert(key.into(), ok.into());
            val.server_edit_props(&p)
                .unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in ["0", "31"] {
            let mut p = all_server_keys();
            p.insert(key.into(), bad.into());
            let err = val.server_edit_props(&p).expect_err("out of 1..=30");
            assert!(err.message.contains("1..=30"), "got: {}", err.message);
        }
        // No numérico: error de parseo (nombra clave y valor recibido).
        let mut p = all_server_keys();
        p.insert(key.into(), "abc".into());
        let err = val.server_edit_props(&p).expect_err("non numeric");
        assert!(
            err.message.contains("must be an integer (got 'abc')"),
            "got: {}",
            err.message
        );
    }

    // ---- InvalidInput: Display + From ----

    #[test]
    fn display_appends_did_you_mean() {
        let e = InvalidInput {
            message: "unknown permission 'b_channel_create_temporar'".into(),
            suggestions: vec!["b_channel_create_temporary".into()],
        };
        let s = e.to_string();
        assert!(
            s.starts_with("invalid input: unknown permission"),
            "got: {s}"
        );
        assert!(
            s.contains("did you mean: 'b_channel_create_temporary'"),
            "got: {s}"
        );
        // Varias sugerencias van separadas por coma.
        let e = InvalidInput {
            message: "unknown permission 'i_power_x'".into(),
            suggestions: vec!["i_power_a".into(), "i_power_b".into()],
        };
        assert!(
            e.to_string()
                .contains("did you mean: 'i_power_a', 'i_power_b'"),
            "got: {}",
            e
        );
    }

    #[test]
    fn display_without_suggestions_has_no_did_you_mean() {
        let e = InvalidInput::new("channel name cannot be empty");
        let s = e.to_string();
        assert!(!s.contains("did you mean"), "got: {s}");
        assert_eq!(s, "invalid input: channel name cannot be empty");
    }

    #[test]
    fn invalid_input_converts_into_api_error() {
        let e = InvalidInput {
            message: "unknown permission 'nope'".into(),
            suggestions: vec!["i_power_a".into()],
        };
        let api: ApiError = e.into();
        match api {
            ApiError::InvalidInput(m) => {
                assert!(m.contains("unknown permission 'nope'"), "got: {m}");
                assert!(m.contains("did you mean: 'i_power_a'"), "got: {m}");
            }
            other => panic!("expected ApiError::InvalidInput, got {other:?}"),
        }
    }

    #[test]
    fn question_operator_flows_into_api_error() {
        fn caller(v: &Validator<'_>) -> Result<String, ApiError> {
            Ok(v.perm_name("b_channel_create_temporary")?)
        }
        let v = real_view();
        let result = caller(&Validator::new(&v));
        assert_eq!(
            result.expect("ok flows with ?"),
            "b_channel_create_temporary"
        );
    }
}
