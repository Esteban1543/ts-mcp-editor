//! Explicación de permisos (tarea 2.7 del plan): por qué un cliente tiene o
//! no un permiso.
//!
//! Dos caminos hacia el mismo veredicto:
//!
//! * PRIMARIO — `permoverview` del servidor ([`Method::PermOverview`]): una
//!   fila por capa con `t`/`id1`/`id2` (ver [`crate::api::PermOverviewRow`];
//!   TeaSpeak 1.5.6: `t=0` grupo de servidor, `t=1` cliente, `t=2` canal,
//!   `t=3` grupo de canal con `id1=cid` e `id2=cgid`, `t=4`
//!   cliente-en-canal). La capa del modelo es `t + 1` (1..5).
//! * RESPALDO — cálculo local ([`Method::LocalCalc`]) cuando el comando
//!   llega como [`ApiError::Unsupported`] (o vino vacío habiendo capas
//!   locales): se consulta [`ServerApi::permissions`] en los 5 destinos del
//!   cliente (grupo de servidor por grupo, cliente, canal, grupo de canal
//!   del cliente y cliente-en-canal en el canal consultado).
//!
//! Semántica del veredicto (modelo TS3; las tablas de los tests están
//! escritas a mano): se camina de la capa 5 (cliente-en-canal) a la 1
//! (grupo de servidor) y gana la capa MÁS ALTA con entrada apply. Si esa
//! entrada está negada → [`Verdict::Denied`] por esa capa, SALVO que una
//! capa inferior tenga `skip=true`: entonces el ganador pasa a ser la
//! entrada de esa capa inferior y se re-evalúa desde ella (la cadena puede
//! continuar hacia abajo). Si el ganador no está negado →
//! [`Verdict::Granted`] con su valor. Sin entradas apply →
//! [`Verdict::Absent`]. Las filas grant (bit 0x8000 en `p`) NUNCA deciden
//! el veredicto apply; se reportan con `is_grant = true`. Empate dentro de
//! una capa (p. ej. dos grupos de servidor con la misma capa): prefiere la
//! entrada no negada y, entre iguales, el valor máximo (los tests solo
//! siembran una entrada por capa; la regla solo fija el desempate).
//!
//! El texto de [`PermExplanation::render`] va dirigido a la IA: compacto y
//! sin ambigüedad. Los nombres que vienen del servidor (grupos, canales,
//! clientes) se tratan como DATOS: se copian tal cual al informe como
//! cadenas, jamás se interpretan ni se ejecuta nada con ellos.

use std::collections::HashMap;

use bed_conn::error::TsError;

use crate::api::{ApiError, PermOverviewRow, ServerApi};
use crate::catalog::{Catalog, CatalogView, Lang, MergedPerm};
use crate::model::{GroupKind, PermEntry, PermTarget};

/// Bit de grant en la columna `p` de `permoverview` (api.rs: las filas
/// needed/grant viajan con `p = permid | 0x8000`).
const GRANT_BIT: u32 = 0x8000;

/// De dónde salió la explicación.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Method {
    /// Filas de `permoverview` del servidor (camino primario).
    PermOverview,
    /// Cálculo local sobre las 5 capas (`permoverview` no disponible o vacío).
    LocalCalc,
}

/// De qué capa/objeto del servidor salió una entrada.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LayerSource {
    /// Capa del modelo 1..5: 1 grupo de servidor · 2 cliente · 3 canal ·
    /// 4 grupo de canal · 5 cliente-en-canal.
    pub layer: u8,
    /// Etiqueta legible con nombre e id, con prefijo canónico EN
    /// (`"server group Guest (11)"`, `"client [mcp-test] probe (2)"`,
    /// `"channel Default Channel (1)"`, `"channel group Guest (14)"`,
    /// `"client X (2) in channel Y (1)"`). `render` la traduce por prefijo.
    pub label: String,
}

/// Una entrada de UNA capa para el permiso explicado.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LayerFinding {
    pub source: LayerSource,
    /// Valor crudo (`permvalue`).
    pub value: i64,
    pub negated: bool,
    pub skip: bool,
    /// La fila venía con el bit de grant 0x8000 (fila needed/grant): se
    /// reporta pero nunca decide el veredicto apply.
    pub is_grant: bool,
}

/// Resultado del veredicto apply (las filas grant nunca deciden).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Verdict {
    /// La entrada ganadora no está negada.
    Granted {
        /// Valor crudo de la entrada ganadora.
        value: i64,
    },
    /// La entrada ganadora está negada y ninguna capa inferior con skip
    /// la rescata.
    Denied {
        /// Capa que porta la entrada negada ganadora.
        by: LayerSource,
    },
    /// Ninguna capa tiene entrada apply para el permiso.
    Absent,
}

/// La explicación completa para una capa de IA (tool 5.4 `perm_explain`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PermExplanation {
    /// Nombre normalizado (sin U+0332, sin espacios).
    pub perm_name: String,
    pub verdict: Verdict,
    /// TODAS las capas con entrada (grants incluidos), ordenadas 5→1.
    pub layers: Vec<LayerFinding>,
    /// `(descripción en el idioma pedido, descripción en el otro idioma)`
    /// del catálogo. `Lang::Es` → `(desc_es, desc_en)`; `En|Both` →
    /// `(desc_en, desc_es)`. El lado vacío viaja como cadena vacía.
    pub desc: Option<(String, String)>,
    pub method: Method,
}

/// Explica por qué `cldbid` tiene (o no) `perm_name` en el canal `cid`.
///
/// El nombre se normaliza y se resuelve contra `view` (catálogo + lista
/// viva): desconocido → [`ApiError::InvalidInput`] con hasta 3 sugerencias
/// "did you mean" por distancia de edición.
pub async fn explain_permission(
    api: &impl ServerApi,
    view: &CatalogView,
    cldbid: u32,
    cid: u32,
    perm_name: &str,
    lang: Lang,
) -> Result<PermExplanation, ApiError> {
    let name = Catalog::normalize(perm_name);
    let Some(merged) = view.get(&name) else {
        return Err(ApiError::InvalidInput(unknown_perm_msg(&name, view)));
    };
    let desc = desc_pair(merged, lang);

    // Camino primario; respaldo local en Unsupported o vacío-con-capas.
    let (layers, method) = match api.perm_overview(cldbid, cid, &name).await {
        Ok(rows) if !rows.is_empty() => {
            (findings_from_rows(api, &rows).await?, Method::PermOverview)
        }
        Ok(_) => {
            // El servidor respondió sin filas: contraste local. Si el local
            // encuentra capas, manda el local (el overview no cubrió todo);
            // si no, Absent confirmado. Un error del contraste no rompe una
            // respuesta válida del primario.
            match local_findings(api, cldbid, cid, &name).await {
                Ok(layers) if !layers.is_empty() => (layers, Method::LocalCalc),
                _ => (Vec::new(), Method::PermOverview),
            }
        }
        Err(ApiError::Unsupported(_)) => {
            // El comando no existe en este servidor: el cálculo local es la
            // fuente y sus errores (cliente desconocido, permisos de lectura
            // reales) sí se propagan.
            (
                local_findings(api, cldbid, cid, &name).await?,
                Method::LocalCalc,
            )
        }
        Err(e) => return Err(e),
    };

    let verdict = verdict(&layers);
    Ok(PermExplanation {
        perm_name: name,
        verdict,
        layers,
        desc,
        method,
    })
}

/// Capas que devolvió el servidor (`permoverview`).
///
/// Los nombres para las etiquetas se resuelven UNA vez; si una consulta de
/// nombres falla, la etiqueta degrada a solo-id (un nombre ausente no debe
/// tumbar una explicación válida: los nombres son datos informativos).
async fn findings_from_rows(
    api: &impl ServerApi,
    rows: &[PermOverviewRow],
) -> Result<Vec<LayerFinding>, ApiError> {
    let sg_names = group_name_map(api, GroupKind::Server).await;
    let cg_names = group_name_map(api, GroupKind::Channel).await;
    let ch_names = channel_name_map(api).await;
    // cldbids que aparecen en las filas (capa 2 y capa 5).
    let mut cl_ids: Vec<u32> = Vec::new();
    for row in rows {
        match row.t {
            1 => cl_ids.push(row.id1),
            // t=4 (capa 5): id2 es el cldbid; t=3: id2 es un cgid.
            4 => cl_ids.push(row.id2),
            _ => {}
        }
    }
    cl_ids.sort_unstable();
    cl_ids.dedup();
    let mut cl_names = HashMap::new();
    for cldbid in cl_ids {
        if let Ok(Some(c)) = api.client_db_info(cldbid).await {
            cl_names.insert(cldbid, c.nickname);
        }
    }

    let mut out: Vec<LayerFinding> = Vec::with_capacity(rows.len());
    for row in rows {
        let layer = match row.t {
            0..=4 => row.t as u8 + 1,
            other => {
                return Err(ApiError::Inconsistent(format!(
                    "permoverview: fila con capa desconocida t={other}"
                )));
            }
        };
        // TeaSpeak 1.5.6: id1/id2 por capa según PermOverviewRow (t=3 lleva
        // id1=cid id2=cgid; la etiqueta usa el cgid).
        let label = match layer {
            1 => source_label("server group", row.id1, &sg_names),
            2 => source_label("client", row.id1, &cl_names),
            3 => source_label("channel", row.id1, &ch_names),
            4 => source_label("channel group", row.id2, &cg_names),
            // source_label("channel", …) ya lleva el prefijo "channel …".
            _ => format!(
                "{} in {}",
                source_label("client", row.id2, &cl_names),
                source_label("channel", row.id1, &ch_names)
            ),
        };
        out.push(LayerFinding {
            source: LayerSource { layer, label },
            value: row.v,
            negated: row.n,
            skip: row.s,
            is_grant: row.p & GRANT_BIT != 0,
        });
    }
    sort_layers(&mut out);
    Ok(out)
}

/// Capas calculadas localmente (respaldo sin `permoverview`).
///
/// Errores por destino: 1281 "empty result set" (capa sin permisos) y
/// Unsupported cuentan como "sin entrada"; cualquier otro error real se
/// propaga (un veredicto construido con datos que faltan sería mentira).
async fn local_findings(
    api: &impl ServerApi,
    cldbid: u32,
    cid: u32,
    name: &str,
) -> Result<Vec<LayerFinding>, ApiError> {
    let client = resolve_client(api, cldbid).await?;
    let sg_names = group_name_map(api, GroupKind::Server).await;
    let cg_names = group_name_map(api, GroupKind::Channel).await;
    let ch_names = channel_name_map(api).await;
    let mut cl_names = HashMap::new();
    cl_names.insert(cldbid, client.nickname.clone());

    let mut out: Vec<LayerFinding> = Vec::new();
    for sgid in &client.server_groups {
        if let Some(e) = entry_at(api, &PermTarget::ServerGroup { sgid: *sgid }, name).await? {
            out.push(finding_from_entry(
                1,
                source_label("server group", *sgid, &sg_names),
                &e,
            ));
        }
    }
    if let Some(e) = entry_at(api, &PermTarget::Client { cldbid }, name).await? {
        out.push(finding_from_entry(
            2,
            source_label("client", cldbid, &cl_names),
            &e,
        ));
    }
    if let Some(e) = entry_at(api, &PermTarget::Channel { cid }, name).await? {
        out.push(finding_from_entry(
            3,
            source_label("channel", cid, &ch_names),
            &e,
        ));
    }
    // El grupo de canal del cliente (su cgid aplica en el canal consultado;
    // mismo criterio que el `permoverview` real/fake para la capa t=3).
    if let Some(cgid) = client.channel_group
        && let Some(e) = entry_at(api, &PermTarget::ChannelGroup { cgid }, name).await?
    {
        out.push(finding_from_entry(
            4,
            source_label("channel group", cgid, &cg_names),
            &e,
        ));
    }
    if let Some(e) = entry_at(api, &PermTarget::ChannelClient { cid, cldbid }, name).await? {
        out.push(finding_from_entry(
            5,
            // source_label("channel", …) ya lleva el prefijo "channel …".
            format!(
                "{} in {}",
                source_label("client", cldbid, &cl_names),
                source_label("channel", cid, &ch_names)
            ),
            &e,
        ));
    }
    sort_layers(&mut out);
    Ok(out)
}

/// Cliente de la base para el cálculo local (desconocido → InvalidInput).
///
/// `client_db_info` es la fuente; si no lo conoce, se busca entre los
/// conectados. Los campos de vista en vivo (`server_groups`,
/// `channel_group`) se completan desde `clients()` si la ficha de base los
/// trae vacíos; los errores de `clients()` cuentan como "sin lista en vivo".
async fn resolve_client(
    api: &impl ServerApi,
    cldbid: u32,
) -> Result<crate::model::ClientRef, ApiError> {
    let online = api.clients().await.unwrap_or_default();
    let mut client = match api.client_db_info(cldbid).await {
        Ok(Some(c)) => c,
        Ok(None) | Err(ApiError::Unsupported(_)) => {
            return online
                .iter()
                .find(|c| c.cldbid == cldbid)
                .cloned()
                .ok_or_else(|| {
                    ApiError::InvalidInput(format!("client cldbid={cldbid} not found"))
                });
        }
        Err(e) => return Err(e),
    };
    if let Some(o) = online.iter().find(|c| c.cldbid == cldbid) {
        if client.server_groups.is_empty() {
            client.server_groups = o.server_groups.clone();
        }
        if client.channel_group.is_none() {
            client.channel_group = o.channel_group;
        }
    }
    Ok(client)
}

/// Entrada apply del permiso en un destino (`None` si la capa no la tiene).
async fn entry_at(
    api: &impl ServerApi,
    target: &PermTarget,
    name: &str,
) -> Result<Option<PermEntry>, ApiError> {
    match api.permissions(target).await {
        Ok(list) => Ok(list.into_iter().find(|e| e.name == name)),
        // 1281 (sin permisos asignados en la capa, REAL en caps C) y
        // Unsupported: la capa simplemente no aporta datos.
        Err(ApiError::Server(TsError::Empty { .. })) | Err(ApiError::Unsupported(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn finding_from_entry(layer: u8, label: String, entry: &PermEntry) -> LayerFinding {
    LayerFinding {
        source: LayerSource { layer, label },
        value: entry.value.raw(),
        negated: entry.negated,
        skip: entry.skip,
        is_grant: false, // `permissions()` solo devuelve entradas apply
    }
}

/// Orden presentacional 5→1 (por capa, etiqueta ascendente: determinista).
fn sort_layers(layers: &mut [LayerFinding]) {
    layers.sort_by(|a, b| {
        b.source
            .layer
            .cmp(&a.source.layer)
            .then_with(|| a.source.label.cmp(&b.source.label))
    });
}

/// El veredicto apply sobre las capas (semántica TS3 del doc del módulo).
///
/// Pure: no mira la red; las tablas de `verdict_walk_hand_computed` están
/// escritas a mano y no se derivan de aquí.
fn verdict(findings: &[LayerFinding]) -> Verdict {
    // Solo entradas apply (grants nunca deciden); orden: capa desc (5→1),
    // no-negada primero, valor máximo primero (desempate intra-capa).
    let mut apply: Vec<&LayerFinding> = findings.iter().filter(|f| !f.is_grant).collect();
    if apply.is_empty() {
        return Verdict::Absent;
    }
    apply.sort_by(|a, b| {
        b.source
            .layer
            .cmp(&a.source.layer)
            .then_with(|| a.negated.cmp(&b.negated))
            .then_with(|| b.value.cmp(&a.value))
    });

    // Camina: el ganador es la capa más alta; si está negada, una capa
    // inferior con skip la reemplaza y se re-evalúa desde ahí.
    let mut idx = 0usize;
    loop {
        let cur = apply[idx];
        if !cur.negated {
            return Verdict::Granted { value: cur.value };
        }
        // Las entradas posteriores a idx son de capas iguales (solo si todas
        // negadas, ya filtrado por el orden) o inferiores: la primera con
        // skip es la capa inferior más alta con skip.
        match apply[idx + 1..].iter().position(|f| f.skip) {
            Some(off) => idx += off + 1,
            None => {
                return Verdict::Denied {
                    by: cur.source.clone(),
                };
            }
        }
    }
}

/// Etiqueta legible `"kind Name (id)"` (o `"kind (id)"` sin nombre).
fn source_label(kind: &str, id: u32, names: &HashMap<u32, String>) -> String {
    match names.get(&id) {
        Some(n) => format!("{kind} {n} ({id})"),
        None => format!("{kind} ({id})"),
    }
}

/// Mapa id → nombre de grupos (errores = sin nombres; solo etiquetas).
async fn group_name_map(api: &impl ServerApi, kind: GroupKind) -> HashMap<u32, String> {
    let groups = match kind {
        GroupKind::Server => api.server_groups().await,
        GroupKind::Channel => api.channel_groups().await,
    };
    groups
        .unwrap_or_default()
        .into_iter()
        .map(|g| (g.id, g.name))
        .collect()
}

/// Mapa cid → nombre de canales (errores = sin nombres; solo etiquetas).
async fn channel_name_map(api: &impl ServerApi) -> HashMap<u32, String> {
    api.channels()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c.cid, c.name))
        .collect()
}

/// Par de descripciones del catálogo en el orden `(pedido, otro)`.
fn desc_pair(merged: &MergedPerm, lang: Lang) -> Option<(String, String)> {
    let en = merged.desc_en.clone().unwrap_or_default();
    let es = merged.desc_es.clone().unwrap_or_default();
    if en.is_empty() && es.is_empty() {
        return None;
    }
    Some(match lang {
        Lang::Es => (es, en),
        Lang::En | Lang::Both => (en, es),
    })
}

/// Mensaje de InvalidInput para un permiso desconocido, con hasta `max`
/// sugerencias "did you mean" (distancia de edición, muy distintas fuera).
fn unknown_perm_msg(name: &str, view: &CatalogView) -> String {
    let sugg = suggestions(name, view, 3);
    if sugg.is_empty() {
        format!("unknown permission '{name}'")
    } else {
        format!(
            "unknown permission '{name}'; did you mean: {}",
            sugg.join(", ")
        )
    }
}

/// Nombres más cercanos del view por Levenshtein (corte 4), ordenados por
/// distancia y nombre; sin dependencias externas.
fn suggestions(name: &str, view: &CatalogView, max: usize) -> Vec<String> {
    let needle = name.to_lowercase();
    let mut scored: Vec<(usize, &str)> = view
        .perms()
        .iter()
        .filter_map(|p| {
            let d = edit_distance(&needle, &p.name.to_lowercase(), 4)?;
            Some((d, p.name.as_str()))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.truncate(max);
    scored.into_iter().map(|(_, n)| n.to_owned()).collect()
}

/// Distancia de Levenshtein clásica (dos filas); `None` si supera `cutoff`
/// (abandona temprano por fila para no recorrer 359 nombres largos de más).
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

/// "capa N" / "layer N" según el idioma del bloque.
fn layer_word(n: u8, es: bool) -> String {
    if es {
        format!("capa {n}")
    } else {
        format!("layer {n}")
    }
}

/// Prefijo canónico EN → ES de una etiqueta (ver [`LayerSource::label`] y
/// [`source_label`]). Los labels se generan aquí con prefijos exactos, así
/// que el cambio de idioma es un reemplazo de prefijo fiable; si no casa,
/// queda EN.
fn relabel(layer: u8, label: &str, es: bool) -> String {
    if !es {
        return label.to_owned();
    }
    match layer {
        1 => label
            .strip_prefix("server group ")
            .map(|r| format!("grupo de servidor {r}")),
        2 => label
            .strip_prefix("client ")
            .map(|r| format!("cliente {r}")),
        3 => label.strip_prefix("channel ").map(|r| format!("canal {r}")),
        4 => label
            .strip_prefix("channel group ")
            .map(|r| format!("grupo de canal {r}")),
        5 => label
            .strip_prefix("client ")
            .map(|r| format!("cliente {}", r.replace(" in channel ", " en canal "))),
        _ => None,
    }
    .unwrap_or_else(|| label.to_owned())
}

impl PermExplanation {
    /// Informe multi-línea para la IA (EN y/o ES según `lang`; `Both`
    /// imprime el bloque EN, un separador y el bloque ES). Los nombres del
    /// servidor van como datos literales: solo son cadenas del informe.
    ///
    /// Contrato: pasar el MISMO `lang` con el que se llamó a
    /// [`explain_permission`] — el orden del par `desc` es
    /// `(idioma pedido, otro)` y `render` lo interpreta con ese lang.
    pub fn render(&self, lang: Lang) -> String {
        let en_block = matches!(lang, Lang::En | Lang::Both);
        let es_block = matches!(lang, Lang::Es | Lang::Both);
        let mut out = String::new();
        if en_block {
            out.push_str(&self.render_block(lang, false));
        }
        if en_block && es_block {
            out.push_str("---\n");
        }
        if es_block {
            out.push_str(&self.render_block(lang, true));
        }
        out
    }

    /// Un bloque de idioma: cabecera, veredicto, capas, descripciones y
    /// nota de método.
    fn render_block(&self, lang: Lang, es: bool) -> String {
        let mut out = String::new();
        if es {
            out.push_str(&format!("Permiso {}\n", self.perm_name));
        } else {
            out.push_str(&format!("Permission {}\n", self.perm_name));
        }
        out.push_str(&self.verdict_line(es));
        out.push_str(&self.layers_block(es));
        out.push_str(&self.desc_lines(lang, es));
        out.push_str(match self.method {
            Method::PermOverview => {
                if es {
                    "Fuente: permoverview del servidor\n"
                } else {
                    "Source: server permoverview\n"
                }
            }
            Method::LocalCalc => {
                if es {
                    "Fuente: calculado localmente (permoverview no disponible)\n"
                } else {
                    "Source: computed locally (permoverview unavailable)\n"
                }
            }
        });
        out
    }

    /// Línea de veredicto (con la capa negada responsable, si la hay).
    fn verdict_line(&self, es: bool) -> String {
        match &self.verdict {
            Verdict::Granted { value } => {
                if es {
                    format!("Veredicto: CONCEDIDO (valor {value})\n")
                } else {
                    format!("Verdict: GRANTED (value {value})\n")
                }
            }
            Verdict::Denied { by } => {
                let label = relabel(by.layer, &by.label, es);
                if es {
                    format!(
                        "Veredicto: DENEGADO por {} {label} (entrada negada)\n",
                        layer_word(by.layer, es)
                    )
                } else {
                    format!(
                        "Verdict: DENIED by {} {label} (negated entry)\n",
                        layer_word(by.layer, es)
                    )
                }
            }
            Verdict::Absent => {
                if es {
                    "Veredicto: SIN ASIGNAR (ninguna capa tiene entrada)\n".to_owned()
                } else {
                    "Verdict: NOT SET (no layer has an entry)\n".to_owned()
                }
            }
        }
    }

    /// Las capas con entrada, 5→1, con flags y marca de grant.
    fn layers_block(&self, es: bool) -> String {
        if self.layers.is_empty() {
            return if es {
                "Capas (5→1): ninguna\n".to_owned()
            } else {
                "Layers (5→1): none\n".to_owned()
            };
        }
        let mut out = String::new();
        out.push_str(if es {
            "Capas (5→1):\n"
        } else {
            "Layers (5→1):\n"
        });
        for f in &self.layers {
            let label = relabel(f.source.layer, &f.source.label, es);
            let negated = if es { ", negado" } else { ", negated" };
            let flags = match (f.negated, f.skip) {
                (true, true) => format!("{negated}, skip"),
                (true, false) => negated.to_owned(),
                (false, true) => ", skip".to_owned(),
                (false, false) => String::new(),
            };
            let mut line = format!(
                "- {} {label}: {} {}{flags}",
                layer_word(f.source.layer, es),
                if es { "valor" } else { "value" },
                f.value
            );
            if f.is_grant {
                line.push_str(if es {
                    " [fila grant/needed: no decide]"
                } else {
                    " [grant/needed row: does not decide]"
                });
            }
            out.push_str(&line);
            out.push('\n');
        }
        out
    }

    /// Líneas de descripción EN/ES del catálogo (omitidas si no hay ninguna).
    fn desc_lines(&self, lang: Lang, es: bool) -> String {
        let Some((a, b)) = &self.desc else {
            return String::new();
        };
        // El par es (pedido, otro): reconstruir (en, es) según el lang.
        let (en, es_d) = if matches!(lang, Lang::Es) {
            (b.as_str(), a.as_str())
        } else {
            (a.as_str(), b.as_str())
        };
        let none = if es {
            "(sin descripción)"
        } else {
            "(no description)"
        };
        let (label_en, label_es) = if es {
            ("Descripción EN", "Descripción ES")
        } else {
            ("Description EN", "Description ES")
        };
        format!(
            "{label_en}: {}\n{label_es}: {}\n",
            if en.is_empty() { none } else { en },
            if es_d.is_empty() { none } else { es_d }
        )
    }
}

// ---------------------------------------------------------------------------
// Tests (tablas de veredicto ESCRITAS A MANO; no se derivan del motor)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeServer;
    use crate::model::{Channel, ChannelProps, ClientRef, PermValue};

    /// Permiso bajo prueba: bool exclusivo TeaSpeak que NO está en las
    /// SERVER_ADMIN_PERMS del seed del fake (así la capa 1 arranca limpia),
    /// con desc EN y ES en el catálogo.
    const P: &str = "b_video_screen";

    // ---- helpers de siembra ----

    fn entry(name: &str, value: i64, negated: bool, skip: bool) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value: PermValue::Int(value),
            negated,
            skip,
        }
    }

    fn sg11() -> PermTarget {
        PermTarget::ServerGroup { sgid: 11 }
    }
    fn cg14() -> PermTarget {
        PermTarget::ChannelGroup { cgid: 14 }
    }
    fn cl2() -> PermTarget {
        PermTarget::Client { cldbid: 2 }
    }
    fn ch1() -> PermTarget {
        PermTarget::Channel { cid: 1 }
    }
    fn cc12() -> PermTarget {
        PermTarget::ChannelClient { cid: 1, cldbid: 2 }
    }

    /// Cliente de prueba: grupos [11 Guest, 9 Server Admin], en el canal 1
    /// (por defecto) con el grupo de canal 14 (Guest). Los VALORES de cada
    /// escenario son DISTINTOS por capa: así el valor del Granted identifica
    /// sin ambigüedad desde qué capa se concedió (tabla escrita a mano).
    fn client2() -> ClientRef {
        ClientRef {
            cldbid: 2,
            clid: Some(5),
            nickname: "[mcp-test] probe".into(),
            uid: Some("fakeuid_probe==".into()),
            server_groups: vec![11, 9],
            channel_group: Some(14),
            channel: Some(1),
        }
    }

    async fn seeded(seeds: &[(PermTarget, Vec<PermEntry>)]) -> (FakeServer, CatalogView) {
        let s = FakeServer::new();
        s.add_client(client2());
        for (target, perms) in seeds {
            s.set_perms(target.clone(), perms.clone());
        }
        let live = s.permission_list().await.expect("permissionlist");
        let view = CatalogView::merge(Catalog::embedded(), &live);
        (s, view)
    }

    /// El mismo escenario por los DOS caminos: fake con permoverview
    /// (primario) y wrapper que devuelve Unsupported (respaldo local).
    async fn run_both(
        seeds: &[(PermTarget, Vec<PermEntry>)],
    ) -> (PermExplanation, PermExplanation) {
        let (s, view) = seeded(seeds).await;
        let primary = explain_permission(&s, &view, 2, 1, P, Lang::En)
            .await
            .expect("primary explain");
        let wrap = Wrap {
            inner: s,
            mode: Mode::Unsupported,
        };
        let fallback = explain_permission(&wrap, &view, 2, 1, P, Lang::En)
            .await
            .expect("fallback explain");
        (primary, fallback)
    }

    fn granted(expl: &PermExplanation, value: i64) {
        assert!(
            matches!(expl.verdict, Verdict::Granted { value: v } if v == value),
            "expected Granted({value}), got {:?}",
            expl.verdict
        );
    }

    fn denied_by_layer(expl: &PermExplanation, layer: u8) {
        match &expl.verdict {
            Verdict::Denied { by } => assert_eq!(by.layer, layer, "got {:?}", expl.verdict),
            other => panic!("expected Denied by {layer}, got {other:?}"),
        }
    }

    // ---- tablas de veredicto puras (hand-computed) ----

    fn lf(layer: u8, value: i64, negated: bool, skip: bool, is_grant: bool) -> LayerFinding {
        LayerFinding {
            source: LayerSource {
                layer,
                label: format!("test ({layer})"),
            },
            value,
            negated,
            skip,
            is_grant,
        }
    }

    #[test]
    fn verdict_walk_hand_computed() {
        // (a) solo grupo de servidor.
        assert!(matches!(
            verdict(&[lf(1, 1, false, false, false)]),
            Verdict::Granted { value: 1 }
        ));
        // (b) canal-grupo pisa al grupo servidor (capa superior gana).
        assert!(matches!(
            verdict(&[lf(4, 1, false, false, false), lf(1, 1, false, false, false)]),
            Verdict::Granted { value: 1 }
        ));
        // (c) negado en capa 2, valor en capa 1 SIN skip → Denied por 2.
        match verdict(&[lf(2, 1, true, false, false), lf(1, 1, false, false, false)]) {
            Verdict::Denied { by } => assert_eq!(by.layer, 2),
            other => panic!("expected Denied by 2, got {other:?}"),
        }
        // (d) negado en capa 2, skip+valor en capa 1 → Granted desde 1.
        assert!(matches!(
            verdict(&[lf(2, 1, true, false, false), lf(1, 1, false, true, false)]),
            Verdict::Granted { value: 1 }
        ));
        // (e) sin entradas → Absent; y SOLO grants tampoco deciden → Absent.
        assert_eq!(verdict(&[]), Verdict::Absent);
        assert_eq!(verdict(&[lf(1, 1, false, false, true)]), Verdict::Absent);
        // (f) negado en capa 4, skip+valor en capa 1 → Granted desde 1.
        assert!(matches!(
            verdict(&[lf(4, 1, true, false, false), lf(1, 1, false, true, false)]),
            Verdict::Granted { value: 1 }
        ));
        // (g) grant en capa 1 + apply en capa 3 → decide la 3.
        assert!(matches!(
            verdict(&[lf(1, 1, false, false, true), lf(3, 1, false, false, false)]),
            Verdict::Granted { value: 1 }
        ));
        // (h) capa 5 pisa a la 4.
        assert!(matches!(
            verdict(&[lf(5, 1, false, false, false), lf(4, 1, false, false, false)]),
            Verdict::Granted { value: 1 }
        ));
        // Negado en la capa más específica sin skip inferior → Denied por 5.
        match verdict(&[lf(5, 1, true, false, false)]) {
            Verdict::Denied { by } => assert_eq!(by.layer, 5),
            other => panic!("expected Denied by 5, got {other:?}"),
        }
        // Cadena: negado en 4 → skip (valor) en 2 gana sobre el 1 sin skip.
        assert!(matches!(
            verdict(&[
                lf(4, 1, true, false, false),
                lf(2, 1, false, true, false),
                lf(1, 1, false, false, false)
            ]),
            Verdict::Granted { value: 1 }
        ));
        // Cadena doble: negado en 4 → skip NEGADO en 2 → skip valor en 1.
        assert!(matches!(
            verdict(&[
                lf(4, 1, true, false, false),
                lf(2, 1, true, true, false),
                lf(1, 1, false, true, false)
            ]),
            Verdict::Granted { value: 1 }
        ));
        // Desempate intra-capa: no-negada pisa a la negada; luego valor máximo.
        assert!(matches!(
            verdict(&[lf(1, 2, true, false, false), lf(1, 1, false, false, false)]),
            Verdict::Granted { value: 1 }
        ));
        assert!(matches!(
            verdict(&[lf(1, 5, false, false, false), lf(1, 2, false, false, false)]),
            Verdict::Granted { value: 5 }
        ));
    }

    // ---- escenarios (a)-(h) por los DOS caminos ----

    #[tokio::test]
    async fn scenario_a_value_only_on_server_group() {
        let (p, f) = run_both(&[(sg11(), vec![entry(P, 3, false, false)])]).await;
        for x in [&p, &f] {
            granted(x, 3);
            assert_eq!(x.layers.len(), 1);
            assert_eq!(x.layers[0].source.layer, 1);
            assert_eq!(x.layers[0].source.label, "server group Guest (11)");
            assert!(!x.layers[0].is_grant);
        }
        assert_eq!(p.method, Method::PermOverview);
        assert_eq!(f.method, Method::LocalCalc);
    }

    #[tokio::test]
    async fn scenario_b_channel_group_beats_server_group() {
        let (p, f) = run_both(&[
            (sg11(), vec![entry(P, 3, false, false)]),
            (cg14(), vec![entry(P, 7, false, false)]),
        ])
        .await;
        for x in [&p, &f] {
            granted(x, 7); // capa 4 gana (la 1 se ignora)
            assert_eq!(x.layers.len(), 2);
            assert_eq!(x.layers[0].source.layer, 4);
            assert_eq!(x.layers[1].source.layer, 1);
            assert_eq!(x.layers[0].source.label, "channel group Guest (14)");
        }
        assert_eq!(p.method, Method::PermOverview);
        assert_eq!(f.method, Method::LocalCalc);
    }

    #[tokio::test]
    async fn scenario_c_negated_client_layer_denies() {
        let (p, f) = run_both(&[
            (cl2(), vec![entry(P, 1, true, false)]),
            (sg11(), vec![entry(P, 3, false, false)]),
        ])
        .await;
        for x in [&p, &f] {
            denied_by_layer(x, 2);
            assert_eq!(x.layers.len(), 2);
            assert_eq!(x.layers[0].source.layer, 2);
            assert!(x.layers[0].negated);
            assert_eq!(x.layers[1].source.layer, 1);
            assert!(!x.layers[1].negated);
        }
        // La etiqueta del DENIED lleva la identidad del cliente.
        let Verdict::Denied { by } = &p.verdict else {
            panic!("expected Denied, got {:?}", p.verdict)
        };
        assert!(
            by.label.contains("[mcp-test] probe (2)"),
            "label: {}",
            by.label
        );
    }

    #[tokio::test]
    async fn scenario_d_skip_on_server_group_rescues() {
        let (p, f) = run_both(&[
            (cl2(), vec![entry(P, 1, true, false)]),
            (sg11(), vec![entry(P, 4, false, true)]),
        ])
        .await;
        for x in [&p, &f] {
            granted(x, 4); // re-evaluado desde la capa 1
            assert_eq!(x.layers[0].source.layer, 2);
            assert_eq!(x.layers[1].source.layer, 1);
            assert!(x.layers[1].skip);
        }
    }

    #[tokio::test]
    async fn scenario_e_nothing_anywhere_is_absent() {
        let (p, f) = run_both(&[]).await;
        for x in [&p, &f] {
            assert_eq!(x.verdict, Verdict::Absent);
            assert!(x.layers.is_empty());
        }
        assert_eq!(p.method, Method::PermOverview);
        assert_eq!(f.method, Method::LocalCalc);
    }

    #[tokio::test]
    async fn scenario_f_negated_channel_group_rescued_by_skip() {
        let (p, f) = run_both(&[
            (cg14(), vec![entry(P, 8, true, false)]),
            (sg11(), vec![entry(P, 4, false, true)]),
        ])
        .await;
        for x in [&p, &f] {
            granted(x, 4); // capa 4 negada → skip en capa 1 → Granted desde 1
            assert_eq!(x.layers[0].source.layer, 4);
            assert!(x.layers[0].negated);
            assert_eq!(x.layers[1].source.layer, 1);
            assert!(x.layers[1].skip);
        }
    }

    #[tokio::test]
    async fn scenario_h_channel_client_beats_channel_group() {
        let (p, f) = run_both(&[
            (cg14(), vec![entry(P, 7, false, false)]),
            (cc12(), vec![entry(P, 9, false, false)]),
        ])
        .await;
        for x in [&p, &f] {
            granted(x, 9); // capa 5 gana
            assert_eq!(x.layers[0].source.layer, 5);
            assert_eq!(
                x.layers[0].source.label,
                "client [mcp-test] probe (2) in channel Default Channel (1)"
            );
            assert_eq!(x.layers[1].source.layer, 4);
        }
    }

    // ---- (g): filas grant (bit 0x8000) se reportan y NUNCA deciden ----

    #[tokio::test]
    async fn scenario_g_grant_rows_reported_never_decide() {
        let (s, view) = seeded(&[(ch1(), vec![entry(P, 5, false, false)])]).await;
        let wrap = Wrap {
            inner: s,
            mode: Mode::GrantOnLayer1,
        };
        let x = explain_permission(&wrap, &view, 2, 1, P, Lang::En)
            .await
            .expect("grant explain");
        granted(&x, 5); // el grant (valor 1) no decide; gana la capa 3 (valor 5)
        assert_eq!(x.method, Method::PermOverview);
        assert_eq!(x.layers.len(), 2);
        assert_eq!(x.layers[0].source.layer, 3);
        assert!(!x.layers[0].is_grant);
        assert_eq!(x.layers[1].source.layer, 1);
        assert!(x.layers[1].is_grant);
        assert!(x.render(Lang::En).contains("grant/needed row"));
    }

    // ---- permoverview vacío con capas locales → manda el local ----

    #[tokio::test]
    async fn empty_overview_falls_back_to_local_when_layers_exist() {
        let (s, view) = seeded(&[(sg11(), vec![entry(P, 3, false, false)])]).await;
        let wrap = Wrap {
            inner: s,
            mode: Mode::HideRows,
        };
        let x = explain_permission(&wrap, &view, 2, 1, P, Lang::En)
            .await
            .expect("local calc");
        granted(&x, 3);
        assert_eq!(x.method, Method::LocalCalc);

        // Sin capas locales TAMPOCO: Absent confirmado por ambos (el primario
        // respondió, método PermOverview).
        let (s2, view2) = seeded(&[]).await;
        let wrap2 = Wrap {
            inner: s2,
            mode: Mode::HideRows,
        };
        let x2 = explain_permission(&wrap2, &view2, 2, 1, P, Lang::En)
            .await
            .expect("absent");
        assert_eq!(x2.verdict, Verdict::Absent);
        assert_eq!(x2.method, Method::PermOverview);
    }

    // ---- permiso desconocido: InvalidInput con sugerencias ----

    #[tokio::test]
    async fn unknown_perm_suggests_closest_names() {
        let (s, view) = seeded(&[]).await;
        let err = explain_permission(&s, &view, 2, 1, "b_channel_create_temporar", Lang::En)
            .await
            .expect_err("unknown perm");
        let ApiError::InvalidInput(msg) = &err else {
            panic!("expected InvalidInput, got {err:?}")
        };
        assert!(msg.contains("b_channel_create_temporar"), "msg: {msg}");
        assert!(msg.contains("b_channel_create_temporary"), "msg: {msg}");
        assert!(msg.contains("did you mean"), "msg: {msg}");
        // ≤3 sugerencias: la lista tras "did you mean:" tiene como mucho 3.
        let list = msg.rsplit(": ").next().expect("suggestion list");
        let count = list.split(", ").count();
        assert!((1..=3).contains(&count), "suggestions in msg: {msg}");

        // Nada parecido en todo el catálogo → sin sugerencias.
        let err = explain_permission(&s, &view, 2, 1, "zzzz_zzzz_zzzz", Lang::En)
            .await
            .expect_err("bogus perm");
        let ApiError::InvalidInput(msg) = &err else {
            panic!("expected InvalidInput, got {err:?}")
        };
        assert!(!msg.contains("did you mean"), "msg: {msg}");
    }

    // ---- normalización del nombre de entrada (U+0332 + espacios) ----

    #[tokio::test]
    async fn input_name_normalizes_combining_low_line() {
        let (s, view) = seeded(&[(sg11(), vec![entry(P, 3, false, false)])]).await;
        let x = explain_permission(&s, &view, 2, 1, "b_video\u{0332}_screen ", Lang::En)
            .await
            .expect("normalized input");
        assert_eq!(x.perm_name, "b_video_screen");
        granted(&x, 3);
        assert_eq!(x.method, Method::PermOverview);
    }

    // ---- descripciones del catálogo en el idioma pedido ----

    #[tokio::test]
    async fn desc_pair_follows_requested_lang() {
        let (s, view) = seeded(&[]).await;
        let es = explain_permission(&s, &view, 2, 1, P, Lang::Es)
            .await
            .expect("explain es");
        let (first, second) = es.desc.expect("desc from catalog");
        assert_eq!(first, "Compartir su pantalla (vídeo)", "desc_es primero");
        assert!(!second.is_empty(), "desc_en del servidor presente");

        let en = explain_permission(&s, &view, 2, 1, P, Lang::En)
            .await
            .expect("explain en");
        let (first, second) = en.desc.expect("desc from catalog");
        assert!(!first.is_empty(), "desc_en primero");
        assert_eq!(second, "Compartir su pantalla (vídeo)");
    }

    // ---- errores: cliente/canal desconocidos por camino ----

    #[tokio::test]
    async fn unknown_client_and_channel_errors() {
        let (s, view) = seeded(&[]).await;
        // Primario: el fake responde 512/768 reales y se propagan tal cual.
        let err = explain_permission(&s, &view, 4242, 1, P, Lang::En)
            .await
            .expect_err("512");
        assert!(
            matches!(err, ApiError::Server(TsError::Command { id: 512, .. })),
            "got: {err:?}"
        );
        let err = explain_permission(&s, &view, 2, 4242, P, Lang::En)
            .await
            .expect_err("768");
        assert!(
            matches!(err, ApiError::Server(TsError::Command { id: 768, .. })),
            "got: {err:?}"
        );
        // Respaldo local (sin permoverview): cliente desconocido → InvalidInput.
        let wrap = Wrap {
            inner: s,
            mode: Mode::Unsupported,
        };
        let err = explain_permission(&wrap, &view, 4242, 1, P, Lang::En)
            .await
            .expect_err("invalid input");
        assert!(matches!(err, ApiError::InvalidInput(_)), "got: {err:?}");
    }

    // ---- render EN/ES/Both ----

    #[tokio::test]
    async fn render_en_es_contains_verdict_and_labels() {
        let (s, view) = seeded(&[
            (sg11(), vec![entry(P, 3, false, false)]),
            (cg14(), vec![entry(P, 7, false, false)]),
        ])
        .await;
        // Contrato de render: el lang del render debe ser el MISMO con el que
        // se explicó (el orden del par desc es (pedido, otro)).
        let x = explain_permission(&s, &view, 2, 1, P, Lang::Both)
            .await
            .expect("explain");

        let en = x.render(Lang::En);
        assert!(en.contains("Permission b_video_screen"), "en: {en}");
        assert!(en.contains("GRANTED (value 7)"), "en: {en}");
        assert!(en.contains("server group Guest (11)"), "en: {en}");
        assert!(en.contains("channel group Guest (14)"), "en: {en}");
        assert!(en.contains("Source: server permoverview"), "en: {en}");
        assert!(en.contains("Description EN:"), "en: {en}");
        assert!(!en.contains("Veredicto"), "en no debe tener ES: {en}");

        let both = x.render(Lang::Both);
        assert!(
            both.contains("GRANTED") && both.contains("CONCEDIDO"),
            "both: {both}"
        );
        assert!(both.contains("---"), "both separa bloques: {both}");
        // En el bloque EN (pedido Both → (en, es)) las líneas van bien.
        assert!(
            both.contains("Description ES: Compartir su pantalla"),
            "both: {both}"
        );

        // Bloque ES: explicar con Es y renderizar con Es.
        let x_es = explain_permission(&s, &view, 2, 1, P, Lang::Es)
            .await
            .expect("explain es");
        let es = x_es.render(Lang::Es);
        assert!(es.contains("Permiso b_video_screen"), "es: {es}");
        assert!(es.contains("CONCEDIDO (valor 7)"), "es: {es}");
        assert!(es.contains("capa 4 grupo de canal Guest (14)"), "es: {es}");
        assert!(
            es.contains("capa 1 grupo de servidor Guest (11)"),
            "es: {es}"
        );
        assert!(es.contains("Fuente: permoverview del servidor"), "es: {es}");
        assert!(!es.contains("GRANTED"), "es no debe tener EN: {es}");
        // Par desc en orden (pedido, otro) = (es, en): ES primero.
        assert!(
            es.contains("Descripción ES: Compartir su pantalla (vídeo)"),
            "es: {es}"
        );
        assert!(es.contains("Descripción EN: Client can show"), "es: {es}");
    }

    #[tokio::test]
    async fn render_denied_and_absent_both_langs() {
        // Denied (escenario c) con lang Es: etiqueta traducida por prefijo.
        let (s, view) = seeded(&[
            (cl2(), vec![entry(P, 1, true, false)]),
            (sg11(), vec![entry(P, 3, false, false)]),
        ])
        .await;
        let x = explain_permission(&s, &view, 2, 1, P, Lang::Both)
            .await
            .expect("denied");
        let en = x.render(Lang::En);
        assert!(
            en.contains("DENIED by layer 2 client [mcp-test] probe (2) (negated entry)"),
            "en: {en}"
        );
        let es = x.render(Lang::Es);
        assert!(
            es.contains("DENEGADO por capa 2 cliente [mcp-test] probe (2) (entrada negada)"),
            "es: {es}"
        );

        // Absent.
        let (s, view) = seeded(&[]).await;
        let x = explain_permission(&s, &view, 2, 1, P, Lang::Both)
            .await
            .expect("absent");
        assert!(
            x.render(Lang::En)
                .contains("NOT SET (no layer has an entry)")
        );
        assert!(
            x.render(Lang::Es)
                .contains("SIN ASIGNAR (ninguna capa tiene entrada)")
        );
        assert!(x.render(Lang::Es).contains("Capas (5→1): ninguna"));
    }

    // ---- wrapper de pruebas sobre FakeServer ----

    /// Modo del wrapper: cómo responde `perm_overview`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Mode {
        /// `permoverview` no soportado (respaldo local).
        Unsupported,
        /// Filas del fake + una fila grant sintética en la capa 1
        /// (`p` solo conserva el bit 0x8000; el fake real nunca pone grants).
        GrantOnLayer1,
        /// Siempre `Ok(vec![])` (obliga al camino "vacío con capas locales").
        HideRows,
    }

    /// Delega TODO en [`FakeServer`] salvo `perm_overview` (según `Mode`).
    struct Wrap {
        inner: FakeServer,
        mode: Mode,
    }

    // Nota: atributo añadido por la conversión de ServerApi a
    // `#[async_trait]` (misma razón que el resto de impls del crate);
    // única adaptación necesaria en este archivo.
    #[async_trait::async_trait]
    impl ServerApi for Wrap {
        async fn channels(&self) -> Result<Vec<Channel>, ApiError> {
            self.inner.channels().await
        }
        async fn channel_groups(&self) -> Result<Vec<crate::model::Group>, ApiError> {
            self.inner.channel_groups().await
        }
        async fn server_groups(&self) -> Result<Vec<crate::model::Group>, ApiError> {
            self.inner.server_groups().await
        }
        async fn clients(&self) -> Result<Vec<ClientRef>, ApiError> {
            self.inner.clients().await
        }
        async fn client_db_find(&self, q: &str, by_uid: bool) -> Result<Vec<ClientRef>, ApiError> {
            self.inner.client_db_find(q, by_uid).await
        }
        async fn client_db_info(&self, cldbid: u32) -> Result<Option<ClientRef>, ApiError> {
            self.inner.client_db_info(cldbid).await
        }
        async fn permissions(&self, target: &PermTarget) -> Result<Vec<PermEntry>, ApiError> {
            self.inner.permissions(target).await
        }
        async fn permission_list(&self) -> Result<Vec<crate::model::LivePermission>, ApiError> {
            self.inner.permission_list().await
        }
        async fn perm_overview(
            &self,
            cldbid: u32,
            cid: u32,
            perm_name: &str,
        ) -> Result<Vec<PermOverviewRow>, ApiError> {
            match self.mode {
                // permoverview no soportado (camino de respaldo local).
                Mode::Unsupported => Err(ApiError::Unsupported("permoverview".into())),
                Mode::HideRows => Ok(Vec::new()),
                Mode::GrantOnLayer1 => {
                    let mut rows = self.inner.perm_overview(cldbid, cid, perm_name).await?;
                    // Fila grant sintética (p solo conserva el bit 0x8000).
                    rows.push(PermOverviewRow {
                        t: 0,
                        id1: 11,
                        id2: 0,
                        p: 1 | GRANT_BIT,
                        v: 1,
                        n: false,
                        s: false,
                        permname: Some(perm_name.to_owned()),
                    });
                    Ok(rows)
                }
            }
        }
        async fn tokens(&self) -> Result<Vec<crate::api::TokenEntry>, ApiError> {
            self.inner.tokens().await
        }
        async fn server_info(&self) -> Result<crate::api::ServerInfo, ApiError> {
            self.inner.server_info().await
        }
        async fn create_channel(
            &self,
            name: &str,
            parent: Option<u32>,
            props: &ChannelProps,
        ) -> Result<u32, ApiError> {
            self.inner.create_channel(name, parent, props).await
        }
        async fn edit_channel(&self, cid: u32, props: &ChannelProps) -> Result<(), ApiError> {
            self.inner.edit_channel(cid, props).await
        }
        async fn move_channel(
            &self,
            cid: u32,
            parent: Option<u32>,
            order: Option<u64>,
        ) -> Result<(), ApiError> {
            self.inner.move_channel(cid, parent, order).await
        }
        async fn delete_channel(&self, cid: u32, force: bool) -> Result<(), ApiError> {
            self.inner.delete_channel(cid, force).await
        }
        async fn create_group(
            &self,
            kind: crate::model::GroupKind,
            name: &str,
            type_: Option<u32>,
        ) -> Result<u32, ApiError> {
            self.inner.create_group(kind, name, type_).await
        }
        async fn rename_group(
            &self,
            kind: crate::model::GroupKind,
            id: u32,
            name: &str,
        ) -> Result<(), ApiError> {
            self.inner.rename_group(kind, id, name).await
        }
        async fn copy_group(
            &self,
            kind: crate::model::GroupKind,
            src: u32,
            new_name: &str,
            type_: Option<u32>,
        ) -> Result<u32, ApiError> {
            self.inner.copy_group(kind, src, new_name, type_).await
        }
        async fn delete_group(
            &self,
            kind: crate::model::GroupKind,
            id: u32,
            force: bool,
        ) -> Result<(), ApiError> {
            self.inner.delete_group(kind, id, force).await
        }
        async fn set_server_group_member(
            &self,
            sgid: u32,
            cldbid: u32,
            member: bool,
        ) -> Result<(), ApiError> {
            self.inner
                .set_server_group_member(sgid, cldbid, member)
                .await
        }
        async fn set_channel_group_of_client(
            &self,
            cgid: u32,
            cid: u32,
            cldbid: u32,
        ) -> Result<(), ApiError> {
            self.inner
                .set_channel_group_of_client(cgid, cid, cldbid)
                .await
        }
        async fn set_permissions(
            &self,
            target: &PermTarget,
            perms: &[PermEntry],
        ) -> Result<(), ApiError> {
            self.inner.set_permissions(target, perms).await
        }
        async fn remove_permissions(
            &self,
            target: &PermTarget,
            names: &[String],
        ) -> Result<(), ApiError> {
            self.inner.remove_permissions(target, names).await
        }
        async fn token_create(
            &self,
            kind: crate::model::GroupKind,
            group_id: u32,
            description: &str,
        ) -> Result<String, ApiError> {
            self.inner.token_create(kind, group_id, description).await
        }
        async fn token_delete(&self, token: &str) -> Result<(), ApiError> {
            self.inner.token_delete(token).await
        }
        async fn client_db_delete(&self, cldbid: u32) -> Result<(), ApiError> {
            self.inner.client_db_delete(cldbid).await
        }
        async fn server_edit(
            &self,
            props: &std::collections::BTreeMap<String, String>,
        ) -> Result<(), ApiError> {
            self.inner.server_edit(props).await
        }
    }
}
