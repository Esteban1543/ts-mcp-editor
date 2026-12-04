//! Herramienta de LOTE `perm_set_multi` (Fase 5 §C del plan de rendimiento:
//! `docs/perf/fase5-design.md`).
//!
//! # Problema medido
//!
//! El audit de producción acumuló 437 `perm_set` de UN permiso cada uno
//! (p. ej. el mismo permiso × 40 grupos). Cada llamada individual cuesta 1
//! turno del modelo (~40 s p50) + 1-2 comandos: repetir el patrón decenas
//! de veces domina el wall de la orden.
//!
//! # Diseño
//!
//! * UNA tool nueva, `perm_set_multi`; `perm_set` NO cambia. Cada entrada
//!   tiene la MISMA forma que los args de `perm_set` ([`PermSetArgs`],
//!   reutilizado tal cual —incluida su resolución de destino
//!   `resolved_target`: forma plana `target_type` + campos del nivel, o
//!   `target` anidado legado— y su espejo de esquema que oculta el legado).
//! * Ejecución: las entradas corren el MISMO camino core que `perm_set`
//!   ([`perm_set_core_in`]: validación de catálogo + guards vía la api
//!   GUARDADA (G1–G5, D11) + salida estructurada) COMPARTIENDO la
//!   resolución de destinos: UNA sola lectura de
//!   servergrouplist/channelgrouplist por LLAMADA (cache local en
//!   [`GroupResolver`]; ola 2 — el coste baja a `1 + 2×N` comandos para N
//!   entradas: 1 lectura de lista + lectura previa y escritura por
//!   entrada). Cada fila OK trae `perms`, el estado RESULTANTE del destino
//!   (lectura previa + lo escrito): el modelo ya no necesita un
//!   `perm_list` de verificación por destino (medido en O2: 5 llamadas
//!   extra). Una entrada que falla NO aborta el lote: su error queda en
//!   `results` y el resto sigue (mismo contrato que `probe_run` con sus
//!   casos).
//! * Auditoría: UN evento RESUMIDO por llamada ([`audit_event`] con
//!   conteos y destinos acotados a [`AUDIT_ROWS_LIMIT`]) — parte del
//!   ahorro: 40 llamadas → 1 evento en el audit.
//! * Límite SUAVE documentado: más de [`SOFT_LIMIT_ENTRIES`] entradas
//!   avisa en la `note` (NO bloquea: el lote aplica TODAS).
//! * G5 (modo test): igual que `perm_set` — los guards ya exigen el
//!   prefijo en cada escritura, entrada por entrada.
//! * Núcleo puro testeable offline: [`perm_set_multi_core`] (tests con
//!   FakeServer + GuardedApi, mismo patrón que `tests/tools_changes_core.rs`).

use bed_core::api::ServerApi;
use bed_core::audit::AuditOutcome;
use bed_core::catalog::CatalogView;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{Json, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::BotServer;
use crate::tools::changes::{
    GroupResolver, PermSetArgs, PermStateRow, PermTargetArg, audit_event, perm_set_core_in,
};
use crate::tools::{ToolCtx, ToolError};

// ---------------------------------------------------------------------------
// Constantes
// ---------------------------------------------------------------------------

/// Límite SUAVE de entradas por llamada (documentado, no bloquea): por
/// encima, la `note` de la salida avisa. El lote sigue aplicando TODAS las
/// entradas; el aviso sólo pide considerar dividirlo.
const SOFT_LIMIT_ENTRIES: usize = 50;

/// Tope de filas por entrada en el evento de auditoría resumido (mismo
/// espíritu que `AUDIT_PERM_NAMES_LIMIT` de changes.rs, MINOR-8: el evento
/// no debe crecer sin límite; los destinos no son secretos).
const AUDIT_ROWS_LIMIT: usize = 100;

// ---------------------------------------------------------------------------
// Argumentos y salidas (JSON Schema estricto, D10 bilingüe)
// ---------------------------------------------------------------------------

/// Argumentos de `perm_set_multi`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PermSetMultiArgs {
    /// EN: entries to apply, ONE per target — SAME shape as `perm_set` per
    /// entry (flat form: target_type + the fields of that level, or legacy
    /// nested `target`, plus `perms`). A FAILED entry does NOT abort the
    /// batch. Soft limit: >50 entries only adds a warning to the note.
    /// ES: entradas a aplicar, UNA por destino — la MISMA forma que
    /// `perm_set` por entrada (forma plana: target_type + los campos de
    /// ese nivel, o `target` anidado legado, más `perms`). Una entrada que
    /// falla NO aborta el lote. Límite suave: >50 entradas sólo añade un
    /// aviso a la nota.
    pub entries: Vec<PermSetArgs>,
}

/// Resultado de UNA entrada del lote.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PermSetMultiEntryOutput {
    /// Destino pedido en forma legible (`server_group 'VIP'`,
    /// `channel 'Lobby'`, …); `"<invalid target>"` si la forma del destino
    /// ya era inválida (el `error` de la fila lo explica).
    pub target: String,
    /// Entradas de permiso aplicadas (0 si la entrada falló).
    pub applied: usize,
    /// EN: resulting permission state of the target AFTER applying this
    /// entry (pre-write read + what was written, upsert by name) — same as
    /// `perm_set`; verify with THIS, no extra perm_list calls. Absent when
    /// the entry failed.
    /// ES: estado resultante de los permisos del destino TRAS aplicar esta
    /// entrada (lectura previa + lo escrito, upsert por nombre) — igual que
    /// `perm_set`; verifica con ESTO, sin llamadas extra a perm_list.
    /// Ausente si la entrada falló.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perms: Option<Vec<PermStateRow>>,
    /// Error visible de la entrada (bilingüe, con causa y arreglo);
    /// ausente = la entrada se aplicó.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Salida de `perm_set_multi`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PermSetMultiOutput {
    /// Resumen corto (EN): N entradas, X aplicadas, Y fallaron.
    pub summary: String,
    /// Entradas aplicadas sin error.
    pub count_ok: usize,
    /// Entradas que fallaron (el resto del lote siguió).
    pub count_failed: usize,
    /// Una fila por entrada, EN EL MISMO ORDEN que la entrada.
    pub results: Vec<PermSetMultiEntryOutput>,
    /// Nota bilingüe: qué hacer con los fallos + aviso de lote grande.
    pub note: String,
}

// ---------------------------------------------------------------------------
// Helpers puros
// ---------------------------------------------------------------------------

/// Etiqueta legible del destino pedido por una entrada (puro): reutiliza la
/// resolución de [`PermSetArgs`] (`resolved_target`, sin conexión). Si la
/// forma del destino ya es inválida devuelve `"<invalid target>"` — el
/// `error` de la fila trae la causa exacta con ejemplos.
fn entry_target_label(entry: &PermSetArgs) -> String {
    match entry.resolved_target() {
        Ok(arg) => match arg {
            PermTargetArg::ServerGroup { group } => format!("server_group '{group}'"),
            PermTargetArg::ChannelGroup { group } => format!("channel_group '{group}'"),
            PermTargetArg::Channel { channel } => format!("channel '{channel}'"),
            PermTargetArg::Client { client } => format!("client '{client}'"),
            PermTargetArg::ChannelClient { channel, client } => {
                format!("channel_client '{channel}'/'{client}'")
            }
        },
        Err(_) => "<invalid target>".to_owned(),
    }
}

/// Nota bilingüe de la salida (puro): qué hacer con los fallos y, si el
/// lote supera [`SOFT_LIMIT_ENTRIES`], el aviso de lote grande.
fn build_note(total: usize, count_failed: usize) -> String {
    let mut note = if count_failed == 0 {
        "All entries applied. / Español: todas las entradas se aplicaron.".to_owned()
    } else {
        "The failed entries did NOT abort the batch: each 'error' names the cause — fix \
         and re-run ONLY those targets (with perm_set or this tool). / Español: las \
         entradas con error NO abortaron el lote: cada 'error' nombra la causa — \
         corrige y relanza SÓLO esos destinos (con perm_set o esta tool)."
            .to_owned()
    };
    if total > SOFT_LIMIT_ENTRIES {
        note.push_str(&format!(
            " Large batch warning: {total} entries > {SOFT_LIMIT_ENTRIES} (soft limit); \
             consider splitting into several calls. / Español: aviso de lote grande: \
             {total} entradas > {SOFT_LIMIT_ENTRIES} (límite suave); considera dividirlo \
             en varias llamadas."
        ));
    }
    note
}

/// Argumentos del evento de auditoría RESUMIDO (uno por llamada): conteos
/// del lote + una fila `target`/`perms` (nº de permisos, NO sus valores)
/// por entrada, ACOTADA a las primeras [`AUDIT_ROWS_LIMIT`] con un marcador
/// `"… (+N more)"`.
fn perm_set_multi_audit_arguments(entries: &[PermSetArgs], output: &PermSetMultiOutput) -> Value {
    let mut rows: Vec<Value> = entries
        .iter()
        .take(AUDIT_ROWS_LIMIT)
        .map(|entry| {
            json!({
                "target": entry_target_label(entry),
                "perms": entry.perms.len(),
            })
        })
        .collect();
    if entries.len() > AUDIT_ROWS_LIMIT {
        rows.push(json!(format!(
            "… (+{} more)",
            entries.len() - AUDIT_ROWS_LIMIT
        )));
    }
    json!({
        "entries": entries.len(),
        "ok": output.count_ok,
        "failed": output.count_failed,
        "rows": rows,
    })
}

// ---------------------------------------------------------------------------
// Núcleo puro (offline-testeable)
// ---------------------------------------------------------------------------

/// Núcleo de `perm_set_multi` (puro: api + args → salida): las entradas
/// corren el MISMO camino core que `perm_set`
/// ([`perm_set_core_in`]; la api llega GUARDADA —G1–G5 por entrada— y el
/// catálogo valida los nombres) COMPARTIENDO UN [`GroupResolver`]: UNA
/// sola lectura de servergrouplist/channelgrouplist por LLAMADA (no una
/// por entrada; ola 2). Una entrada que falla NO aborta el lote: su error
/// queda en la fila y el resto sigue.
///
/// Devuelve `Err` sólo si `entries` está vacía (misma regla que `perm_set`
/// con `perms` vacía); los fallos REALES de cada entrada viajan en
/// `results[i].error` (la salida es el resultado del lote, no un error de
/// tool).
pub async fn perm_set_multi_core(
    api: &impl ServerApi,
    view: &CatalogView,
    entries: &[PermSetArgs],
) -> Result<PermSetMultiOutput, ToolError> {
    if entries.is_empty() {
        return Err(ToolError::new(
            "entries cannot be empty / Spanish: la lista de entradas no puede quedar vacía"
                .to_owned(),
        ));
    }
    let mut groups = GroupResolver::default();
    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        let target = entry_target_label(entry);
        match perm_set_core_in(api, view, &mut groups, entry).await {
            Ok(output) => results.push(PermSetMultiEntryOutput {
                target,
                applied: output.applied,
                perms: Some(output.perms),
                error: None,
            }),
            Err(error) => results.push(PermSetMultiEntryOutput {
                target,
                applied: 0,
                perms: None,
                error: Some(error.message().to_owned()),
            }),
        }
    }
    let count_ok = results.iter().filter(|r| r.error.is_none()).count();
    let count_failed = results.len() - count_ok;
    Ok(PermSetMultiOutput {
        summary: format!(
            "{} entries: {count_ok} applied, {count_failed} failed",
            results.len()
        ),
        count_ok,
        count_failed,
        results,
        note: build_note(entries.len(), count_failed),
    })
}

// ---------------------------------------------------------------------------
// La tool
// ---------------------------------------------------------------------------

#[tool_router(router = batch_tools, vis = "pub(crate)", allow_empty)]
impl BotServer {
    /// EN: BATCH set permissions on SEVERAL targets in ONE call — each
    /// entry has the SAME shape as `perm_set` (flat form: target_type + the
    /// fields of that level, or legacy nested `target`, plus `perms`). Use
    /// it instead of N `perm_set` calls: one model turn instead of N, and
    /// ONE group-list read for the whole call (not one per entry). Every
    /// entry runs the SAME core path as perm_set (catalog validation +
    /// guards G1–G5 + audit); a FAILED entry does NOT abort the batch —
    /// its error lands in `results` and the rest continues. Each OK row
    /// carries `perms`: the target's resulting permission state — verify
    /// with it, no extra perm_list calls. Soft limit: more than 50 entries
    /// only adds a warning to the note.
    /// ES: LOTE fija permisos en VARIOS destinos en UNA llamada — cada
    /// entrada tiene la MISMA forma que `perm_set` (forma plana:
    /// target_type + los campos de ese nivel, o `target` anidado legado,
    /// más `perms`). Úsala en vez de N llamadas a `perm_set`: un turno del
    /// modelo en lugar de N, y UNA sola lectura de lista de grupos para
    /// toda la llamada (no una por entrada). Cada entrada corre el MISMO
    /// camino core que perm_set (validación de catálogo + guards G1–G5 +
    /// auditoría); una entrada que falla NO aborta el lote — su error queda
    /// en `results` y el resto sigue. Cada fila OK trae `perms`: el estado
    /// resultante de los permisos del destino — verifica con él, sin
    /// llamadas extra a perm_list. Límite suave: más de 50 entradas sólo
    /// añade un aviso a la nota.
    /// Ejemplo / Example: {"entries":[{"target_type":"server_group","group":"VIP","perms":[{"name":"i_group_sort_id","value":10}]},{"target_type":"server_group","group":"Member","perms":[{"name":"i_group_sort_id","value":20}]}]}
    #[tool(name = "perm_set_multi")]
    async fn perm_set_multi(
        &self,
        Parameters(args): Parameters<PermSetMultiArgs>,
    ) -> Result<Json<PermSetMultiOutput>, ToolError> {
        // Vacío: error PRE-conexión (los errores de argumentos no conectan).
        if args.entries.is_empty() {
            return Err(ToolError::new(
                "entries cannot be empty / Spanish: la lista de entradas no puede quedar vacía"
                    .to_owned(),
            ));
        }
        let ctx: ToolCtx = self.tool_ctx();
        let state = ctx.connected().await?;
        let total = args.entries.len();
        let output = perm_set_multi_core(state.api(), state.catalog(), &args.entries).await?;

        // Auditoría RESUMIDA: UN evento por LOTE (es parte del ahorro de la
        // §C: 40 llamadas → 1 evento). Con fallos parciales el outcome lo
        // dice (`batch_partial`); los detalles por entrada viven en la
        // salida de la tool.
        let arguments = perm_set_multi_audit_arguments(&args.entries, &output);
        let outcome = if output.count_failed == 0 {
            AuditOutcome::Ok
        } else {
            AuditOutcome::Err {
                code: "batch_partial".to_owned(),
                message: format!("{total} entradas: {} fallaron", output.count_failed),
            }
        };
        if let Err(error) = audit_event(
            &state,
            ctx.session_id(),
            "perm_set_multi",
            arguments,
            outcome,
        ) {
            // Las entradas correctas YA están aplicadas: el error lo dice
            // explícitamente (fail-closed como en changes.rs).
            return Err(ToolError::new(format!(
                "{error} / Spanish: las entradas correctas SÍ se aplicaron \
                 ({}/{}), pero la auditoría no se pudo escribir; revisa el \
                 directorio de datos del perfil",
                output.count_ok, total
            )));
        }
        Ok(Json(output))
    }
}

// ---------------------------------------------------------------------------
// Tests offline: args, etiquetas, nota, auditoría y core con FakeServer
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use bed_core::catalog::{Catalog, CatalogView};
    use bed_core::fake::FakeServer;
    use bed_core::guards::{GuardConfig, GuardedApi};
    use bed_core::model::PermTarget;

    use crate::tools::changes::{PermEntryArg, TargetType, counting::CountingApi};

    /// GuardConfig del perfil "real" (espejo de `tests/tools_changes_core.rs`):
    /// protegido [9] (Server Admin normal), EDITOR cldbid 1 con grupos [9],
    /// nivel de identidad 8, SIN modo test.
    fn guard_config() -> GuardConfig {
        GuardConfig {
            protected_server_groups: vec![9],
            editor_cldbid: 1,
            editor_groups: vec![9],
            identity_security_level: 8,
            test_mode: false,
            test_prefix: "[mcp-test]".to_owned(),
        }
    }

    /// Fixture + API guardada (G1–G5 SIEMPRE, como en producción).
    fn guarded() -> (FakeServer, GuardedApi<FakeServer>) {
        let fake = FakeServer::new();
        let api = GuardedApi::new(fake.clone(), guard_config());
        (fake, api)
    }

    /// Vista de catálogo realista (embebido + permissionlist del fake: 359).
    async fn view(api: &impl ServerApi) -> CatalogView {
        let live = api.permission_list().await.expect("permissionlist");
        CatalogView::merge(Catalog::embedded(), &live)
    }

    /// Entrada de permiso rápida para las entradas del lote.
    fn perm(name: &str, value: i64) -> PermEntryArg {
        PermEntryArg {
            name: name.to_owned(),
            value,
            negated: false,
            skip: false,
        }
    }

    /// Entrada del lote hacia un grupo de servidor (forma plana).
    fn entrada_sgid(sgid: u32, perms: Vec<PermEntryArg>) -> PermSetArgs {
        PermSetArgs {
            target_type: Some(TargetType::ServerGroup),
            group: Some(sgid.to_string()),
            perms,
            ..PermSetArgs::default()
        }
    }

    /// El lote SIGUE cuando una entrada bloquea un guard (G2) y cuando otra
    /// pide un permiso desconocido: las OK se aplican y cada fallo queda en
    /// su fila con la causa (G2 nombra la regla; el desconocido sugiere).
    #[tokio::test]
    async fn el_lote_sigue_tras_entradas_con_error() {
        let (_fake, api) = guarded();
        let view = view(&api).await;

        // Fixture (FakeServer::new): sgid 10 "Normal" y 11 "Guest" existen;
        // sgid 9 es Server Admin PROTEGIDO por guard_config().
        let entries = vec![
            entrada_sgid(10, vec![perm("b_channel_create_temporary", 1)]),
            // G2: grupo protegido → la entrada falla, el lote sigue.
            entrada_sgid(9, vec![perm("b_playlist_create", 1)]),
            entrada_sgid(11, vec![perm("i_channel_modify_power", 75)]),
            // Catálogo: nombre desconocido → otra entrada fallida.
            entrada_sgid(10, vec![perm("b_channel_create_temporar", 1)]),
        ];
        let out = perm_set_multi_core(&api, &view, &entries)
            .await
            .expect("el lote no es error aunque haya fallos por entrada");

        assert_eq!(out.count_ok, 2);
        assert_eq!(out.count_failed, 2);
        assert_eq!(out.results.len(), 4, "una fila por entrada, en orden");
        assert!(out.results[0].error.is_none());
        assert_eq!(out.results[0].applied, 1);
        assert_eq!(out.results[0].target, "server_group '10'");
        // Estado resultante en la fila OK (ola 2): contiene lo aplicado.
        let perms = out.results[0].perms.as_ref().expect("fila OK con estado");
        assert!(
            perms
                .iter()
                .any(|p| p.name == "b_channel_create_temporary" && p.value == 1),
            "estado resultante: {perms:?}"
        );
        // Fila fallida: SIN estado (ausente en el JSON).
        assert!(out.results[1].perms.is_none(), "fila fallida sin estado");
        let g2 = out.results[1]
            .error
            .as_deref()
            .expect("la entrada protegida falla");
        assert!(g2.contains("G2"), "el error nombra la regla: {g2}");
        assert!(out.results[2].error.is_none());
        assert_eq!(out.results[2].applied, 1);
        let desconocido = out.results[3]
            .error
            .as_deref()
            .expect("el permiso desconocido falla");
        assert!(
            desconocido.contains("did you mean: 'b_channel_create_temporary'"),
            "sugerencia del catálogo: {desconocido}"
        );
        assert!(out.summary.contains("2 applied"), "{}", out.summary);
        assert!(out.summary.contains("2 failed"), "{}", out.summary);
        assert!(out.note.contains("did NOT abort"), "{}", out.note);

        // Read-back: las dos OK quedaron aplicadas; la protegida quedó
        // INTACTA (b_playlist_create no estaba sembrada en el 9).
        let g10 = api
            .permissions(&PermTarget::ServerGroup { sgid: 10 })
            .await
            .expect("perms 10");
        assert!(
            g10.iter()
                .any(|p| p.name == "b_channel_create_temporary" && p.value.raw() == 1)
        );
        let g11 = api
            .permissions(&PermTarget::ServerGroup { sgid: 11 })
            .await
            .expect("perms 11");
        assert!(
            g11.iter()
                .any(|p| p.name == "i_channel_modify_power" && p.value.raw() == 75)
        );
        let g9 = api
            .permissions(&PermTarget::ServerGroup { sgid: 9 })
            .await
            .expect("perms 9");
        assert!(
            !g9.iter().any(|p| p.name == "b_playlist_create"),
            "G2 dejó el grupo protegido intacto: {g9:?}"
        );
    }

    /// Ola 2: un lote de 3 entradas cuesta EXACTAMENTE 1 + 2×3 comandos —
    /// 1 `servergrouplist` (resolución COMPARTIDA de toda la llamada, no
    /// una por entrada) + 3 lecturas previas (`permlist`) + 3 escrituras
    /// (`servergroupaddperm`). Y cada fila OK trae el ESTADO RESULTANTE del
    /// destino (el modelo ya no necesita perm_list de verificación).
    #[tokio::test]
    async fn multi_3_entradas_cuesta_1_mas_2_por_entrada_y_trae_estado() {
        let fake = FakeServer::new();
        let api = GuardedApi::new(fake.clone(), guard_config());
        let view = view(&api).await;
        let contador = CountingApi::new(api);

        // 3 entradas, dos grupos distintos (sgid 10 dos veces: la segunda
        // debe ver lo escrito por la primera en su estado).
        let entries = vec![
            entrada_sgid(10, vec![perm("b_channel_create_temporary", 1)]),
            entrada_sgid(11, vec![perm("i_channel_modify_power", 75)]),
            entrada_sgid(10, vec![perm("b_playlist_create", 1)]),
        ];
        let out = perm_set_multi_core(&contador, &view, &entries)
            .await
            .expect("el lote se aplica");
        assert_eq!(out.count_ok, 3, "todo aplicado: {out:?}");
        assert_eq!(out.count_failed, 0);

        // El conteo EXACTO de comandos.
        assert_eq!(
            contador.n("servergrouplist"),
            1,
            "UNA resolución por llamada (antes: 3): {:?}",
            contador.nombres()
        );
        assert_eq!(contador.n("permlist"), 3, "lectura previa por entrada");
        assert_eq!(contador.n("servergroupaddperm"), 3, "escritura por entrada");
        assert_eq!(
            contador.total(),
            1 + 2 * 3,
            "1 + 2×N comandos: {:?}",
            contador.nombres()
        );

        // Estado resultante en cada fila: la fila 2 (misma sgid 10) ve TAMBIÉN
        // lo que dejó la fila 0 (aplicación secuencial real).
        let fila0 = out.results[0].perms.as_ref().expect("estado fila 0");
        assert!(fila0.iter().any(|p| p.name == "b_channel_create_temporary"));
        let fila2 = out.results[2].perms.as_ref().expect("estado fila 2");
        assert!(
            fila2.iter().any(|p| p.name == "b_channel_create_temporary")
                && fila2
                    .iter()
                    .any(|p| p.name == "b_playlist_create" && p.value == 1),
            "la fila 2 acumula el estado del destino tras las dos escrituras: {fila2:?}"
        );
        // El servidor lo confirma (la escritura es la fuente de verdad).
        let g10 = contador
            .api_interna()
            .permissions(&PermTarget::ServerGroup { sgid: 10 })
            .await
            .expect("perms 10");
        assert!(g10.iter().any(|p| p.name == "b_playlist_create"));
    }

    /// Lote vacío: error visible (misma regla que `perm_set` con `perms`
    /// vacía), ANTES de tocar nada.
    #[tokio::test]
    async fn lote_vacio_es_error() {
        let (_fake, api) = guarded();
        let view = view(&api).await;
        let err = perm_set_multi_core(&api, &view, &[])
            .await
            .expect_err("vacío");
        assert!(
            err.message().contains("entries cannot be empty"),
            "msg: {}",
            err.message()
        );
    }

    /// Los args aceptan la MISMA forma que `perm_set` por entrada: plana,
    /// legado anidado (vía `resolved_target`) y valores lenient.
    #[test]
    fn args_aceptan_forma_plana_legado_y_valores_lenient() {
        let args: PermSetMultiArgs = serde_json::from_value(json!({
            "entries": [
                {
                    "target_type": "server_group",
                    "group": "VIP",
                    "perms": [
                        {"name": "i_group_sort_id", "value": 10},
                        {"name": "b_channel_create_temporary", "value": "1", "negated": "true"}
                    ]
                },
                {
                    "target": {"channel_group": {"group": "Operator"}},
                    "perms": [{"name": "i_channel_modify_power", "value": 75}]
                }
            ]
        }))
        .expect("args del lote");
        assert_eq!(args.entries.len(), 2);
        // Plana: target_type + group.
        assert_eq!(args.entries[0].target_type, Some(TargetType::ServerGroup));
        assert_eq!(args.entries[0].group.as_deref(), Some("VIP"));
        // Lenient: valor como cadena y negado como "true".
        assert_eq!(args.entries[0].perms[1].value, 1);
        assert!(args.entries[0].perms[1].negated);
        // Legado anidado: reutiliza `resolved_target` de PermSetArgs.
        let target = args.entries[1].resolved_target().expect("target legado");
        assert_eq!(
            target,
            PermTargetArg::ChannelGroup {
                group: "Operator".to_owned()
            }
        );
    }

    /// Etiquetas legibles del destino pedido (incluido el comodín cuando la
    /// forma ya es inválida).
    #[test]
    fn etiquetas_de_destino_legibles() {
        let e = PermSetArgs {
            target_type: Some(TargetType::ChannelClient),
            channel: Some("Lobby".to_owned()),
            client: Some("12".to_owned()),
            ..PermSetArgs::default()
        };
        assert_eq!(entry_target_label(&e), "channel_client 'Lobby'/'12'");

        // Nivel sin sus campos: etiqueta comodín (el `error` de la fila
        // explica la causa con ejemplos).
        let malo = PermSetArgs {
            target_type: Some(TargetType::ServerGroup), // sin `group`
            ..PermSetArgs::default()
        };
        assert_eq!(entry_target_label(&malo), "<invalid target>");
    }

    /// La nota bilingüe: éxito, fallos y aviso de lote grande.
    #[test]
    fn la_nota_avisa_en_lote_grande_y_tras_fallos() {
        let ok = build_note(3, 0);
        assert!(ok.contains("All entries applied"), "{ok}");
        assert!(ok.contains("todas las entradas"), "{ok}");

        let fallo = build_note(3, 1);
        assert!(fallo.contains("did NOT abort"), "{fallo}");
        assert!(fallo.contains("NO abortaron"), "{fallo}");

        let limite = SOFT_LIMIT_ENTRIES;
        let grande = build_note(limite + 1, 0);
        assert!(
            grande.contains(&format!("{total}", total = limite + 1)),
            "cita el total: {grande}"
        );
        assert!(
            grande.contains(&limite.to_string()),
            "cita el límite: {grande}"
        );
        assert!(grande.contains("límite suave"), "{grande}");
        // Exactamente en el límite NO avisa.
        assert!(!build_note(limite, 0).contains("Large batch"), "{grande}");
    }

    /// El evento de auditoría resumido: conteos del lote + filas
    /// target/perms ACOTADAS con marcador `(+N more)`.
    #[test]
    fn argumentos_de_auditoria_resumidos_y_acotados() {
        let total = AUDIT_ROWS_LIMIT + 5;
        let entries: Vec<PermSetArgs> = (0..total as u32)
            .map(|i| entrada_sgid(i, vec![perm("b_channel_create_temporary", 1)]))
            .collect();
        let output = PermSetMultiOutput {
            summary: String::new(),
            count_ok: AUDIT_ROWS_LIMIT,
            count_failed: 5,
            results: Vec::new(),
            note: String::new(),
        };
        let event = perm_set_multi_audit_arguments(&entries, &output);
        assert_eq!(event["entries"], json!(total));
        assert_eq!(event["ok"], json!(AUDIT_ROWS_LIMIT));
        assert_eq!(event["failed"], json!(5));
        let rows = event["rows"].as_array().expect("rows");
        assert_eq!(
            rows.len(),
            AUDIT_ROWS_LIMIT + 1,
            "acotado + marcador: {rows:?}"
        );
        assert!(
            rows.last()
                .expect("marcador")
                .as_str()
                .is_some_and(|s| s.contains("+5 more")),
            "marcador (+N more): {:?}",
            rows.last()
        );
        assert_eq!(rows[0]["target"], json!("server_group '0'"));
        assert_eq!(rows[0]["perms"], json!(1));
    }

    /// La tool está cableada en el router COMPLETO (composición de mod.rs).
    #[test]
    fn la_tool_esta_en_el_router() {
        let router = crate::tools::tool_router();
        assert!(
            router.map.contains_key("perm_set_multi"),
            "perm_set_multi debe estar en el router compuesto"
        );
    }
}
