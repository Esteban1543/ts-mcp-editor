//! Tests OFFLINE de las tools de seguridad (tarea 5.5), SIN red.
//!
//! Cubre los CORES de `tools/security.rs` con `FakeServer` (el mismo split
//! que `tools_changes_core.rs`):
//!
//! * `snapshot_create_core`: fichero escrito, parsea, la contraseña NUNCA se
//!   serializa (regla crítica de 3.1);
//! * `snapshot_diff_core`: mutar el FakeServer entre capturas → cuentas por
//!   sección (y resolución de `"latest"` / lado vivo);
//! * `snapshot_restore_core`: plan (current → snapshot) y EJECUCIÓN
//!   directa vía `execute_op` (restaura de verdad, con pre-snapshot);
//! * `template_apply_core`: merge (crea, jamás borra) y exact (borra lo que
//!   la plantilla no define); exact contra un guard REAL (protegido/editor)
//!   se RECHAZA en la construcción del plan — antes de ejecutar o de
//!   escribir pre-snapshot alguno;
//! * la extensión de `changes.rs`: `PendingOp::Plan` → `execute_op`
//!   ejecuta los pasos vía el Executor de bed-core y devuelve el reporte
//!   (con pre-snapshot automático);
//! * `audit_query_core`: eventos escritos con `AuditLog` (con redacción de
//!   secretos en disco) + línea corrupta final saltada con nota;
//! * `template_list_core`: las tres embebidas + custom (válida y corrupta).
//!
//! Los destructivos se prueban como funciones planas (`*_core` +
//! `execute_op`), NO a través de rmcp: por el cliente MCP sólo se llega con
//! un perfil real (el e2e completo lo cubre `tools_security_live.rs`).

use std::io::Write as _;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use bed_core::api::ServerApi as _;
use bed_core::audit::{AuditEvent, AuditLog, AuditOutcome};
use bed_core::catalog::Lang;
use bed_core::fake::FakeServer;
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::model::{Channel, ChannelProps, Group, GroupKind};
use bed_core::planner::PlanOp;
use bed_core::snapshot::{Snapshot, capture};
use bed_core::templates::TemplateMode;

use serde_json::{Value, json};

use bot_edicion::tools::changes::{PendingOp, execute_op};
use bot_edicion::tools::security::{
    audit_query_core, snapshot_create_core, snapshot_diff_core, snapshot_list_core,
    snapshot_restore_core, template_apply_core, template_list_core,
};

/// La plantilla social REAL del producto (misma ruta relativa que
/// bed-core/src/templates.rs, un nivel más abajo).
const SOCIAL_TOML: &str = include_str!("../../../data/templates/social.toml");

/// Canales que crea la plantilla social (raíces e hijos).
const CANALES: [&str; 4] = ["Charla", "Charla general", "Charla tranquila", "Musica"];

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Unix seconds AHORA.
fn ahora() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// GuardConfig del perfil "real" (espejo de tools_changes_core.rs):
/// protegido [9] (Server Admin), EDITOR cldbid 1 con grupos [9], nivel 8,
/// SIN modo test.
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

/// Fixture + API guardada (G1–G5 SIEMPRE, como en producción). El fake se
/// devuelve aparte para SEMBRAR estado (comparten el Arc interno).
fn guarded() -> (FakeServer, GuardedApi<FakeServer>) {
    let fake = FakeServer::new();
    let api = GuardedApi::new(fake.clone(), guard_config());
    (fake, api)
}

/// Directorio temporal por test (se limpia al salir).
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "bot-edicion-sec-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// Un canal permanente rápido para sembrar.
fn canal(cid: u32, name: &str) -> Channel {
    Channel {
        cid,
        parent: None,
        order: None,
        name: name.to_owned(),
        props: ChannelProps {
            flag_permanent: Some(true),
            ..ChannelProps::default()
        },
    }
}

/// Un grupo de servidor rápido para sembrar.
fn grupo_server(id: u32, name: &str) -> Group {
    Group {
        kind: GroupKind::Server,
        id,
        name: name.to_owned(),
        type_: Some(1),
    }
}

// ===========================================================================
// snapshot_create_core
// ===========================================================================

/// `snapshot_create`: fichero `<millis>.json` escrito (atómico), parsea como
/// Snapshot v1, y la REGLA CRÍTICA de contraseñas se cumple — el valor nunca
/// llega al disco aunque el canal la tenga (sólo `password_set`).
#[tokio::test]
async fn snapshot_create_escribe_parsea_y_nunca_serializa_passwords() {
    let (fake, api) = guarded();
    fake.add_channel(Channel {
        cid: 50,
        parent: None,
        order: None,
        name: "[mcp-test] con clave".to_owned(),
        props: ChannelProps {
            flag_permanent: Some(true),
            // Regla crítica de 3.1: la contraseña no es legible por
            // protocolo; el fake la SIEMBRA para probar que capture la
            // fuerza a None ANTES de persistir.
            password: Some("hunter2-super-secreta".to_owned()),
            password_set: Some(true),
            ..ChannelProps::default()
        },
    });

    let dir = temp_dir("create");
    let out = snapshot_create_core(&api, &dir)
        .await
        .expect("snapshot_create");

    // Nombre `<millis>.json` y fichero legible.
    assert!(out.snapshot.ends_with(".json"), "{}", out.snapshot);
    assert!(!out.snapshot.starts_with("auto-"), "manual, no auto");
    let path = dir.join(&out.snapshot);
    let text = std::fs::read_to_string(&path).expect("leer el snapshot");
    assert!(out.bytes > 0);
    assert_eq!(out.bytes, text.len() as u64);

    // Parsea como Snapshot v1 con las cuentas del fake.
    let snapshot = Snapshot::from_json(&text).expect("parsear el snapshot");
    assert_eq!(snapshot.schema_version, Snapshot::SCHEMA_VERSION);
    assert!(snapshot.captured_at > 0);
    assert_eq!(out.captured_at, snapshot.captured_at);
    // El fake trae 1 canal por defecto + el sembrado, y 8 grupos de servidor
    // del seed (ids 1,2,3,4,5,9,10,11).
    assert_eq!(out.channels, 2);
    assert_eq!(out.server_groups, 8, "grupos del seed del fake");
    assert_eq!(out.server_groups, snapshot.server_groups.len());

    // REGLA CRÍTICA: la contraseña JAMÁS viaja al disco.
    assert!(
        !text.contains("hunter2"),
        "el valor no aparece en el fichero"
    );
    let valor: Value = serde_json::from_str(&text).expect("parsear como Value");
    for canal in valor["channels"].as_array().expect("channels") {
        assert!(
            canal["props"].get("password").is_none(),
            "la clave password no se serializa: {:?}",
            canal["props"]
        );
    }
    let con_clave = snapshot
        .channels
        .iter()
        .find(|c| c.cid == 50)
        .expect("canal con clave");
    assert_eq!(con_clave.props.password, None);
    assert_eq!(con_clave.props.password_set, Some(true));

    // El listado lo muestra (desc) y parsea.
    let listado = snapshot_list_core(&dir).expect("snapshot_list");
    assert_eq!(listado.count, 1);
    assert_eq!(listado.snapshots[0].name, out.snapshot);
    assert!(!listado.snapshots[0].auto);
    assert!(!listado.snapshots[0].corrupt);
    assert_eq!(listado.snapshots[0].bytes, out.bytes);

    std::fs::remove_dir_all(&dir).ok();
}

// ===========================================================================
// snapshot_diff_core
// ===========================================================================

/// `snapshot_diff`: captura → MUTA el fake → el diff (snapshot vs VIVO)
/// refleja las mutaciones en las cuentas por sección; `"latest"` resuelve al
/// más nuevo.
#[tokio::test]
async fn snapshot_diff_cuenta_mutaciones_entre_capturas() {
    let (fake, api) = guarded();
    let dir = temp_dir("diff");

    // Antes: canal extra que luego se borra.
    fake.add_channel(canal(50, "[mcp-test] antes"));
    let first = snapshot_create_core(&api, &dir)
        .await
        .expect("primera captura");

    // Mutaciones: borra el extra, crea otro, añade un grupo.
    api.delete_channel(50, true).await.expect("borrar el extra");
    fake.add_channel(canal(51, "[mcp-test] despues"));
    fake.add_group(grupo_server(60, "[mcp-test] grupo nuevo"));

    // after ausente = captura VIVA del estado actual.
    let out = snapshot_diff_core(&api, &dir, Some(&first.snapshot), None, Lang::En)
        .await
        .expect("snapshot_diff");
    assert_eq!(out.before, first.snapshot);
    assert_eq!(out.after, "live");
    assert_eq!(out.counts.channels.added, 1, "{:?}", out.counts.channels);
    assert_eq!(out.counts.channels.removed, 1, "{:?}", out.counts.channels);
    assert_eq!(out.counts.channels.changed, 0);
    assert_eq!(
        out.counts.server_groups.added, 1,
        "{:?}",
        out.counts.server_groups
    );
    assert!(
        out.counts.server_groups.removed == 0 && out.counts.server_groups.changed == 0,
        "los grupos del seed no se tocan"
    );
    // Render EN con las dos rutas.
    assert!(
        out.rendered.contains("[mcp-test] despues"),
        "{}",
        out.rendered
    );
    assert!(
        out.rendered.contains("[mcp-test] antes"),
        "{}",
        out.rendered
    );
    assert!(!out.summary.is_empty());

    // ES cambia las etiquetas (misma estructura).
    let es = snapshot_diff_core(&api, &dir, Some(&first.snapshot), None, Lang::Es)
        .await
        .expect("diff ES");
    assert!(es.rendered.contains("creado") || es.rendered.contains("eliminado"));

    // `before` ausente = "latest": la SEGUNDA captura pasa a ser el antes.
    let second = snapshot_create_core(&api, &dir)
        .await
        .expect("segunda captura");
    let out = snapshot_diff_core(&api, &dir, None, Some(&second.snapshot), Lang::En)
        .await
        .expect("latest → second");
    assert_eq!(out.before, second.snapshot, "latest = el más nuevo");
    assert_eq!(out.after, second.snapshot);
    // Mismo snapshot a ambos lados: sin cambios.
    assert!(out.summary.contains("no changes"), "{}", out.summary);
    assert_eq!(out.counts.channels.added + out.counts.channels.removed, 0);

    // Referencia inválida (travesía) → error visible ANTES de leer.
    let err = snapshot_diff_core(&api, &dir, Some("../otra-cosa"), None, Lang::En)
        .await
        .expect_err("referencia inválida");
    assert!(
        err.message().contains("invalid snapshot reference"),
        "msg: {}",
        err.message()
    );

    std::fs::remove_dir_all(&dir).ok();
}

// ===========================================================================
// snapshot_restore_core
// ===========================================================================

/// `snapshot_restore` construye el plan (current → snapshot): borra lo
/// creado después y recrea lo borrado; el preview lleva pasos/avisos y la
/// nota del plan. Con el snapshot objetivo IGUAL al actual → 0 pasos. Y la
/// EJECUCIÓN directa (`execute_op`) restaura de verdad (con pre-snapshot
/// automático).
#[tokio::test]
async fn snapshot_restore_construye_el_plan_y_restaura_directo() {
    let (fake, api) = guarded();
    let dir = temp_dir("restore");

    // Estado 1: canal X.
    fake.add_channel(canal(50, "[mcp-test] estado1"));
    let snap = snapshot_create_core(&api, &dir)
        .await
        .expect("captura objetivo");

    // Estado 2 (actual): X fuera, Y dentro + un grupo nuevo.
    api.delete_channel(50, true).await.expect("borrar X");
    fake.add_channel(canal(51, "[mcp-test] estado2"));
    fake.add_group(grupo_server(60, "[mcp-test] grupo nuevo"));

    let (plan, preview) =
        snapshot_restore_core(&api, &guard_config(), &dir, &snap.snapshot, Lang::En)
            .await
            .expect("plan de restore");
    // El plan borra Y y el grupo, y recrea X.
    let ops: Vec<&PlanOp> = plan.steps.iter().map(|s| &s.op).collect();
    assert!(
        ops.iter().any(
            |op| matches!(op, PlanOp::DeleteChannel { path, .. } if path == "[mcp-test] estado2")
        ),
        "borra el canal creado después: {:?}",
        plan.summary()
    );
    assert!(
        ops.iter().any(
            |op| matches!(op, PlanOp::CreateChannel { path, .. } if path == "[mcp-test] estado1")
        ),
        "recrea el canal del snapshot: {}",
        plan.summary()
    );
    assert!(
        plan.steps.iter().any(|s| s.destructive),
        "hay pasos destructivos"
    );
    // Preview: pasos/seguros/destructivos + resúmenes.
    assert_eq!(preview["op"], "snapshot_restore");
    assert_eq!(preview["snapshot"], json!(snap.snapshot));
    assert_eq!(preview["steps"], json!(plan.steps.len()));
    assert_eq!(
        preview["safe_steps"],
        json!(plan.steps.iter().filter(|s| !s.destructive).count())
    );
    assert!(
        preview["diff_summary"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        preview["warning"]
            .as_str()
            .is_some_and(|s| s.contains("not recoverable") && s.contains("recuperables")),
        "los irre recuperables documentados: {}",
        preview["warning"]
    );

    // EJECUCIÓN DIRECTA (sin token): restaura el estado del snapshot.
    let steps = plan.steps.len();
    let out = execute_op(&api, &PendingOp::Plan { plan }, &dir)
        .await
        .expect("restaurar");
    assert!(
        out.result["failed"].is_null(),
        "todo aplicado: {}",
        out.result
    );
    assert_eq!(
        out.result["applied"].as_array().map(Vec::len),
        Some(steps),
        "{}",
        out.result
    );
    let channels = api.channels().await.expect("channels");
    assert!(
        channels.iter().any(|c| c.name == "[mcp-test] estado1"),
        "recreado: {channels:?}"
    );
    assert!(
        !channels.iter().any(|c| c.name == "[mcp-test] estado2"),
        "borrado: {channels:?}"
    );
    assert!(
        !api.server_groups()
            .await
            .expect("groups")
            .iter()
            .any(|g| g.id == 60),
        "el grupo creado después se borró"
    );
    // Pre-snapshot automático ANTES de restaurar (el estado2 aún presente).
    assert!(out.auto_snapshot.is_some(), "auto_snapshot: {out:?}");
    let pre = std::fs::read_to_string(dir.join(out.auto_snapshot.as_ref().unwrap()))
        .expect("leer pre-snapshot");
    let before = Snapshot::from_json(&pre).expect("parsear pre-snapshot");
    assert!(
        before
            .channels
            .iter()
            .any(|c| c.name == "[mcp-test] estado2"),
        "el pre-snapshot es del ANTES de restaurar"
    );

    // Restoring al estado ACTUAL (captura fresca) → plan de 0 pasos.
    let fresco = snapshot_create_core(&api, &dir)
        .await
        .expect("captura fresca");
    let (plan, preview) =
        snapshot_restore_core(&api, &guard_config(), &dir, &fresco.snapshot, Lang::En)
            .await
            .expect("plan vacío");
    assert!(plan.steps.is_empty(), "{}", plan.summary());
    assert_eq!(preview["steps"], json!(0));

    std::fs::remove_dir_all(&dir).ok();
}

// ===========================================================================
// template_apply_core: merge / exact / Blocked antes de ejecutar
// ===========================================================================

/// `template_apply` MERGE con el guard "real": crea los canales de la
/// plantilla (≥ 5 pasos con los permisos del canal música) y JAMÁS borra.
#[tokio::test]
async fn template_apply_merge_crea_y_nunca_borra() {
    let (_fake, api) = guarded();
    let dir = temp_dir("tpl-merge");
    let snaps = temp_dir("tpl-merge-snaps");

    // Por NOMBRE declarado ("Social & music"); el origen embebido sale en el
    // preview.
    let (plan, preview) = template_apply_core(
        &api,
        &guard_config(),
        &dir,
        "Social & music",
        TemplateMode::Merge,
        Lang::En,
    )
    .await
    .expect("plan merge");
    assert!(plan.steps.len() >= 5, "{}", plan.summary());
    assert!(
        plan.steps.iter().all(|s| !s.destructive),
        "merge jamás borra: {}",
        plan.summary()
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| matches!(&s.op, PlanOp::CreateChannel { name, .. } if name == "Charla")),
        "crea el canal raíz de la plantilla: {}",
        plan.summary()
    );
    assert_eq!(preview["op"], "template_apply");
    assert_eq!(preview["mode"], "merge");
    assert_eq!(preview["template"], "Social & music");
    assert!(
        preview["source"]
            .as_str()
            .is_some_and(|s| s.contains("embedded")),
        "{}",
        preview
    );
    assert!(preview["warnings"].as_array().is_some());

    // Ejecutándolo (Executor vía execute_op) queda consistente: la cuenta de
    // canales del fake crece en 4.
    let antes = api.channels().await.unwrap().len();
    let op = PendingOp::Plan { plan };
    let out = execute_op(&api, &op, &snaps).await.expect("aplicar merge");
    assert!(out.result["failed"].is_null(), "{}", out.result);
    let despues = api.channels().await.unwrap().len();
    assert_eq!(despues, antes + 4, "Charla + general + tranquila + Musica");
    for nombre in ["Charla", "Charla general", "Charla tranquila", "Musica"] {
        assert!(
            api.channels()
                .await
                .unwrap()
                .iter()
                .any(|c| c.name == nombre),
            "falta {nombre}"
        );
    }
    // Pre-snapshot automático antes de aplicar.
    assert!(out.auto_snapshot.is_some(), "auto_snapshot: {out:?}");

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&snaps).ok();
}

/// `template_apply` EXACT con guard por defecto: BORRA lo que la plantilla no
/// define (canal y grupo extra sembrados). Con el guard "real" (protegido +
/// editor) el plan se RECHAZA al construirlo — error visible ANTES de
/// ejecutar o de escribir pre-snapshot alguno (requisito del brief 5.5).
#[tokio::test]
async fn template_apply_exact_borra_y_el_guard_bloquea_antes_de_ejecutar() {
    let (fake, api) = guarded();
    let dir = temp_dir("tpl-exact");

    // Un canal y un grupo que la plantilla NO define: exact debe borrarlos.
    fake.add_channel(canal(50, "[mcp-test] extra"));
    fake.add_group(grupo_server(60, "[mcp-test] grupo extra"));

    // Por stem ("social"), guard por defecto (sin protegidos: el check de
    // guards es cosa del guard REAL, probado abajo).
    let (plan, preview) = template_apply_core(
        &api,
        &GuardConfig::default(),
        &dir,
        "social",
        TemplateMode::Exact,
        Lang::Es,
    )
    .await
    .expect("plan exact");
    assert!(
        plan.steps.iter().any(
            |s| matches!(&s.op, PlanOp::DeleteChannel { path, .. } if path == "[mcp-test] extra")
        ),
        "exact borra el canal no definido: {}",
        plan.summary()
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| matches!(&s.op, PlanOp::DeleteGroup { name, .. } if name == "[mcp-test] grupo extra")),
        "exact borra el grupo no definido: {}",
        plan.summary()
    );
    assert!(plan.steps.iter().any(|s| s.destructive));
    assert_eq!(preview["mode"], "exact");
    // El preview ES trae el render en español.
    assert!(preview["rendered"].as_str().is_some_and(|s| !s.is_empty()));

    // Con el guard "real": exact intentaría borrar/limpiar los grupos del
    // editor/protegidos → RECHAZO en la construcción (antes de ejecutar).
    let err = template_apply_core(
        &api,
        &guard_config(),
        &dir,
        "social",
        TemplateMode::Exact,
        Lang::En,
    )
    .await
    .expect_err("el guard debe bloquear el plan exact");
    assert!(
        err.message().contains("plan blocked by guard"),
        "msg: {}",
        err.message()
    );
    assert!(
        err.message().contains("G2") || err.message().contains("G3"),
        "la regla debe nombrarse: {}",
        err.message()
    );
    // El canal por defecto JAMÁS está en el plan de borrados (G1).
    let (plan, _) = template_apply_core(
        &api,
        &GuardConfig::default(),
        &dir,
        "social",
        TemplateMode::Exact,
        Lang::En,
    )
    .await
    .expect("plan exact de nuevo");
    assert!(
        plan.steps.iter().all(
            |s| !matches!(&s.op, PlanOp::DeleteChannel { path, .. } if path == "Default Channel")
        ),
        "G1: el canal por defecto nunca se borra: {}",
        plan.summary()
    );

    // Plantilla desconocida → error visible con la pista de template_list.
    let err = template_apply_core(
        &api,
        &guard_config(),
        &dir,
        "no-existe",
        TemplateMode::Merge,
        Lang::En,
    )
    .await
    .expect_err("plantilla desconocida");
    assert!(
        err.message().contains("not found"),
        "msg: {}",
        err.message()
    );

    std::fs::remove_dir_all(&dir).ok();
}

// ===========================================================================
// La extensión de changes.rs: PendingOp::Plan → execute_op (Executor)
// ===========================================================================

/// El seam de 5.5 en el motor de 5.3: `execute_op` con un `PendingOp::Plan`
/// ejecuta TODOS los pasos vía el Executor de bed-core, devuelve el reporte
/// serializado y escribe el pre-snapshot automático ANTES de ejecutar.
#[tokio::test]
async fn pending_op_plan_se_ejecuta_con_el_executor_y_pre_snapshot() {
    let (_fake, api) = guarded();
    let dir = temp_dir("plan-op");

    // Plan multi-paso real (la plantilla social, merge) sobre el fake.
    let current = capture(&api).await.expect("captura current");
    let template = bed_core::templates::Template::from_str(SOCIAL_TOML).expect("social");
    let plan = template
        .plan(&current, &guard_config(), TemplateMode::Merge, 0)
        .expect("plan");
    assert!(!plan.steps.is_empty());
    let steps = plan.steps.len();

    let out = execute_op(&api, &PendingOp::Plan { plan }, &dir)
        .await
        .expect("aplicar el plan multi-paso");

    // La salida lleva el reporte del executor: pasos aplicados, ids creados.
    assert!(out.result["failed"].is_null(), "{}", out.result);
    assert_eq!(
        out.result["applied"].as_array().map(Vec::len),
        Some(steps),
        "{}",
        out.result
    );
    let created: Vec<&str> = out.result["applied"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|step| {
            step["created_ids"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        })
        .filter_map(|id| id["name"].as_str())
        .collect();
    assert!(
        created.contains(&"Charla") && created.contains(&"Musica"),
        "ids creados: {created:?}"
    );

    // Los canales de la plantilla existen AHORA (vía la MISMA api guardada).
    for nombre in ["Charla", "Charla general", "Charla tranquila", "Musica"] {
        assert!(
            api.channels()
                .await
                .unwrap()
                .iter()
                .any(|c| c.name == nombre),
            "falta {nombre}"
        );
    }

    // Pre-snapshot automático ANTES de ejecutar: UN fichero auto-*.json con
    // el estado del ANTES, y la salida lo nombra.
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .expect("dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files.len(), 1, "sólo el pre-snapshot: {files:?}");
    assert!(files[0].starts_with("auto-") && files[0].ends_with(".json"));
    assert_eq!(out.auto_snapshot.as_deref(), Some(files[0].as_str()));
    let before = Snapshot::from_json(
        &std::fs::read_to_string(dir.join(&files[0])).expect("leer pre-snapshot"),
    )
    .expect("parsear pre-snapshot");
    assert!(
        before
            .channels
            .iter()
            .all(|c| !CANALES.contains(&c.name.as_str())),
        "el pre-snapshot es del ANTES"
    );

    std::fs::remove_dir_all(&dir).ok();
}

// ===========================================================================
// template_list_core
// ===========================================================================

/// `template_list`: las tres embebidas (nombres declarados, sin errores) +
/// las custom del dueño (válida con su nombre; corrupta listada con el
/// error y el stem como nombre).
#[test]
fn template_list_embebidas_mas_custom() {
    let dir = temp_dir("tpl-list");
    let templates = dir.join("templates");
    std::fs::create_dir_all(&templates).expect("dir templates");
    std::fs::write(
        templates.join("mi-casa.toml"),
        "[template]\nname = \"Mi casa\"\ndescription_en = \"test\"\ndescription_es = \"prueba\"\n\n[[channel]]\npath = \"Salón\"\n",
    )
    .expect("custom válida");
    std::fs::write(templates.join("rota.toml"), "esto no es toml {{{").expect("custom rota");

    let out = template_list_core(&dir).expect("template_list");
    assert_eq!(
        out.count,
        5,
        "{:?}",
        out.templates.iter().map(|t| &t.name).collect::<Vec<_>>()
    );

    // Embebidas primero, con sus nombres declarados y descripciones.
    let embebidas: Vec<&str> = out
        .templates
        .iter()
        .take(3)
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(
        embebidas,
        vec!["Gamer community", "Clan server", "Social & music"]
    );
    for t in &out.templates[..3] {
        assert_eq!(t.source, "embedded");
        assert!(t.parse_error.is_none(), "{:?}: {:?}", t.name, t.parse_error);
        assert!(!t.description_en.is_empty());
        assert!(!t.description_es.is_empty());
    }

    // Custom válida: nombre DECLARADO y source custom.
    let casa = out
        .templates
        .iter()
        .find(|t| t.name == "Mi casa")
        .expect("custom válida");
    assert_eq!(casa.source, "custom");
    assert!(casa.parse_error.is_none());

    // Custom corrupta: se lista (stem como nombre) con el error visible.
    let rota = out
        .templates
        .iter()
        .find(|t| t.name == "rota")
        .expect("custom rota listada");
    assert_eq!(rota.source, "custom");
    assert!(rota.parse_error.as_ref().is_some_and(|e| !e.is_empty()));

    // Sin directorio custom: sólo las embebidas.
    let vacio = temp_dir("tpl-vacio");
    let out = template_list_core(&vacio).expect("template_list sin custom");
    assert_eq!(out.count, 3);

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&vacio).ok();
}

// ===========================================================================
// audit_query_core
// ===========================================================================

/// `audit_query`: eventos escritos con `AuditLog` (secretos redactados EN
/// DISCO por 3.6), filtros tool/since, límite, más nuevo primero, línea
/// corrupta final saltada con nota, y fichero inexistente = vacío.
#[test]
fn audit_query_filtra_redacta_y_tolera_linea_corrupta() {
    let dir = temp_dir("audit");
    let path = dir.join("audit.jsonl");
    let log = AuditLog::open(&path).expect("abrir audit");
    log.log(&AuditEvent {
        timestamp: 100,
        profile: "local".to_owned(),
        session_id: "ses-a".to_owned(),
        tool: "snapshot_create".to_owned(),
        arguments: json!({ "snapshot": "123.json" }),
        commands: Vec::new(),
        outcome: AuditOutcome::Ok,
        plan_id: None,
    })
    .expect("log 1");
    log.log(&AuditEvent {
        timestamp: 200,
        profile: "local".to_owned(),
        session_id: "ses-a".to_owned(),
        tool: "token_delete".to_owned(),
        // El secreto viaja al AuditLog SIN redactar: ÉL lo redacta al
        // escribir (defensa en profundidad de 3.6).
        arguments: json!({ "token": "secreto-super-largo", "dry_run": false }),
        commands: Vec::new(),
        outcome: AuditOutcome::Ok,
        plan_id: None,
    })
    .expect("log 2");

    // Línea corrupta al FINAL (corte de escritura simulado).
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append");
    file.write_all(b"{esto quedo a medias\n")
        .expect("línea corrupta");
    drop(file);

    // Sin filtros: los 2 eventos, más nuevo primero, y la nota de corrupta.
    let out = audit_query_core(&path, None, None, 50).expect("query");
    assert_eq!(out.count, 2);
    assert_eq!(out.events.len(), 2);
    assert_eq!(out.events[0]["tool"], "token_delete", "más nuevo primero");
    assert_eq!(out.events[1]["tool"], "snapshot_create");
    assert!(
        out.summary.contains("corrupt line(s) skipped"),
        "{}",
        out.summary
    );

    // El secreto JAMÁS aparece: está redactado EN el fichero.
    let raw = std::fs::read_to_string(&path).expect("leer audit");
    assert!(!raw.contains("secreto-super-largo"));
    assert_eq!(out.events[0]["arguments"]["token"], "***");

    // Filtro por tool.
    let out = audit_query_core(&path, Some("token_delete"), None, 50).expect("por tool");
    assert_eq!(out.count, 1);
    assert_eq!(out.events[0]["tool"], "token_delete");

    // Filtro since (unix secs).
    let out = audit_query_core(&path, None, Some(150), 50).expect("desde 150");
    assert_eq!(out.count, 1);
    assert_eq!(out.events[0]["timestamp"], 200);
    let out = audit_query_core(&path, None, Some(ahora() + 1000), 50).expect("nada futuro");
    assert_eq!(out.count, 0);

    // Límite: se queda con los MÁS NUEVOS.
    let out = audit_query_core(&path, None, None, 1).expect("limit 1");
    assert_eq!(out.count, 1);
    assert_eq!(out.events[0]["tool"], "token_delete", "el más nuevo");

    // Fichero inexistente: vacío con resumen claro (no error).
    let out = audit_query_core(&dir.join("no-hay.jsonl"), None, None, 50).expect("sin fichero");
    assert_eq!(out.count, 0);
    assert!(out.events.is_empty());
    assert!(out.summary.contains("not created yet"), "{}", out.summary);

    std::fs::remove_dir_all(&dir).ok();
}
