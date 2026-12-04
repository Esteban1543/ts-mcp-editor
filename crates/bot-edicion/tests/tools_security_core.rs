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
use bed_core::diff::diff as diff_snapshots;
use bed_core::fake::FakeServer;
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::model::{
    Channel, ChannelProps, ClientRef, Group, GroupKind, PermEntry, PermTarget, PermValue,
};
use bed_core::planner::{PlanOp, plan_from_diff};
use bed_core::snapshot::{CaptureScope, Snapshot, capture, capture_scoped, restore_target};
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

    let (plan, preview, partial_target) =
        snapshot_restore_core(&api, &guard_config(), &dir, &snap.snapshot, Lang::En)
            .await
            .expect("plan de restore");
    // Objetivo FULL: sin target parcial (el tercer valor) y sin campo scope
    // raro en el preview.
    assert!(partial_target.is_none());
    assert_eq!(preview["scope"], json!("full"));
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
    let (plan, preview, partial_target) =
        snapshot_restore_core(&api, &guard_config(), &dir, &fresco.snapshot, Lang::En)
            .await
            .expect("plan vacío");
    assert!(partial_target.is_none(), "una captura fresca es FULL");
    assert!(plan.steps.is_empty(), "{}", plan.summary());
    assert_eq!(preview["steps"], json!(0));

    std::fs::remove_dir_all(&dir).ok();
}

// ===========================================================================
// v2 T1/T2: restore de un objetivo PARCIAL (current de rebanada, plan igual,
// pre-snapshot del executor de rebanada, aviso correcto)
// ===========================================================================

/// Escribe un snapshot a disco con un nombre válido (los tests externos no
/// pueden usar `fresh_snapshot_path`/`atomic_write`, que son `pub(crate)`).
fn escribir(dir: &std::path::Path, name: &str, snap: &Snapshot) {
    std::fs::write(dir.join(name), snap.to_json().expect("json")).expect("escribir snapshot");
}

/// Entrada de permiso entera rápida.
fn perm_int(name: &str, v: i64) -> PermEntry {
    PermEntry {
        name: name.to_owned(),
        id: None,
        value: PermValue::Int(v),
        negated: false,
        skip: false,
    }
}

/// Semilla de los tests de parciales: grupo 20 no protegido (el 9 sí) con
/// Alicia (cldbid 2) de miembro y un permiso; canal ajeno 30 con permisos.
fn sembrar_parcial_fixture(fake: &FakeServer) {
    fake.add_group(grupo_server(20, "[mcp-test] VIP"));
    fake.add_client(ClientRef {
        cldbid: 2,
        clid: Some(2),
        nickname: "Alicia".into(),
        uid: None,
        server_groups: vec![20],
        channel_group: None,
        channel: Some(1),
    });
    fake.set_perms(
        PermTarget::ServerGroup { sgid: 20 },
        vec![perm_int("i_client_talk_power", 25)],
    );
    fake.add_channel(canal(30, "[mcp-test] ajeno"));
    fake.set_perms(
        PermTarget::Channel { cid: 30 },
        vec![perm_int("i_channel_needed_talk_power", 10)],
    );
}

/// `snapshot_restore_core` de un PARCIAL: el current es la REBANADA (T1) y
/// el plan sale IGUAL que con el current FULL histórico (fidelidad);
/// el preview lleva el scope legible y el warning SOLO-REBANADA (T2).
/// Patrón del test end-to-end del commit 7265600.
#[tokio::test]
async fn snapshot_restore_core_parcial_current_de_rebanada_y_plan_igual() {
    let (fake, api) = guarded();
    sembrar_parcial_fixture(&fake);
    let dir = temp_dir("restore-parcial-core");

    // 1) El pre-snapshot PARCIAL de la op, a disco (auto-*.json).
    let partial = capture_scoped(
        &api,
        &CaptureScope::GroupRemoveClient {
            sgid: 20,
            name: "[mcp-test] VIP".to_owned(),
        },
    )
    .await
    .expect("parcial");
    escribir(&dir, "auto-1000-0.json", &partial);

    // 2) La destructiva: quitar a Alicia del grupo.
    api.set_server_group_member(20, 2, false)
        .await
        .expect("quitar a Alicia");

    // 3) El plan del core (current de rebanada, T1).
    let (plan_scoped, preview, partial_target) =
        snapshot_restore_core(&api, &guard_config(), &dir, "auto-1000-0.json", Lang::En)
            .await
            .expect("core");
    let partial = partial_target.expect("el objetivo parcial viaja al wrapper");
    assert_eq!(
        partial.scope.as_deref(),
        Some("minimal:group_remove_client")
    );
    // T2: scope legible + warning SOLO-REBANADA (no la del full).
    assert_eq!(preview["scope"], json!("minimal:group_remove_client"));
    let warning = preview["warning"].as_str().expect("warning del preview");
    assert!(
        warning.contains("minimal:group_remove_client"),
        "nombra el scope: {warning}"
    );
    assert!(
        warning.contains("SLICE-ONLY") && warning.contains("SOLO-REBANADA"),
        "dice que restaura sólo la rebanada: {warning}"
    );
    assert!(
        !warning.contains("everything created after it is DELETED"),
        "el warning GENÉRICO del full no aparece: {warning}"
    );

    // 4) El MISMO plan con el current FULL (el camino histórico): debe salir
    // IGUAL — la fidelidad de T1 (el diff de un parcial sólo ve su rebanada).
    let target = Snapshot::from_json(
        &std::fs::read_to_string(dir.join("auto-1000-0.json")).expect("leer el parcial"),
    )
    .expect("parsear el parcial");
    let current = capture(&api).await.expect("current full");
    let lifted = restore_target(&current, &target);
    let delta = diff_snapshots(&current, &lifted);
    let plan_full = plan_from_diff(&delta, &current, &guard_config()).expect("plan full");
    assert_eq!(
        plan_scoped.steps, plan_full.steps,
        "el plan es IGUAL con current de rebanada"
    );
    // Y el plan SOLO re-asigna la membresía quitada (patrón del 7265600).
    assert_eq!(plan_scoped.steps.len(), 1, "{}", plan_scoped.render());
    assert!(
        matches!(plan_scoped.steps[0].op, PlanOp::AddGroupMember { .. }),
        "el único paso re-asigna la membresía: {}",
        plan_scoped.render()
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// Restore de un parcial EJECUTADO por el camino del wrapper
/// (`execute_partial_restore`): el [`Executor`] toma las DOS vistas del
/// mismo servidor y SU pre-snapshot es la REBANADA (struct pequeño: un
/// grupo, secciones masivas vacías); la membresía se restaura y NADA más
/// cambia (baseline full pre-op == post-restore).
#[tokio::test]
async fn restore_de_un_parcial_pre_snapshot_de_rebanada_y_nada_mas() {
    let (fake, api) = guarded();
    sembrar_parcial_fixture(&fake);
    let dir = temp_dir("restore-parcial-exec");

    // 1) El parcial a disco y la baseline full PRE-op.
    let partial = capture_scoped(
        &api,
        &CaptureScope::GroupRemoveClient {
            sgid: 20,
            name: "[mcp-test] VIP".to_owned(),
        },
    )
    .await
    .expect("parcial");
    escribir(&dir, "auto-2000-0.json", &partial);
    let mut baseline = capture(&api).await.expect("baseline pre-op");
    baseline.captured_at = 0;

    // 2) La destructiva.
    api.set_server_group_member(20, 2, false)
        .await
        .expect("quitar a Alicia");

    // 3) El plan del core.
    let (plan, _preview, partial) =
        snapshot_restore_core(&api, &guard_config(), &dir, "auto-2000-0.json", Lang::En)
            .await
            .expect("core");
    let partial = partial.expect("objetivo parcial");

    // 4) EJECUCIÓN como el wrapper (execute_partial_restore): Executor con
    // DOS vistas del MISMO servidor + apply_scoped con el objetivo parcial.
    let inner: std::sync::Arc<GuardedApi<FakeServer>> = std::sync::Arc::new(api.clone());
    let admin: std::sync::Arc<GuardedApi<GuardedApi<FakeServer>>> =
        std::sync::Arc::new(GuardedApi::new(api.clone(), guard_config()));
    let executor: bed_core::executor::Executor<GuardedApi<FakeServer>> =
        bed_core::executor::Executor::new(inner, admin);
    let pre_path = dir.join("auto-2100-0.json");
    let report = executor
        .apply_scoped(&plan, Some(&pre_path), Some(&partial))
        .await
        .expect("apply_scoped");
    assert!(report.failed.is_none(), "{:?}", report.failed);
    assert_eq!(report.applied.len(), 1, "sólo el paso de la rebanada");

    // 5) Alicia vuelve al grupo…
    let groups = api
        .server_groups_by_client(2)
        .await
        .expect("grupos de Alicia");
    assert!(groups.contains(&20), "membresía restaurada: {groups:?}");

    // …y el pre-snapshot del executor ES la rebanada (T1): scope del
    // parcial, UN grupo, secciones masivas VACÍAS — pesa la rebanada, no el
    // servidor (el camino genérico escribiría ~toda la estructura).
    let pre = Snapshot::from_json(&std::fs::read_to_string(&pre_path).expect("leer pre"))
        .expect("parsear pre");
    assert_eq!(
        pre.scope.as_deref(),
        Some("minimal:group_remove_client"),
        "el pre-snapshot tiene forma de parcial"
    );
    assert_eq!(pre.server_groups.len(), 1, "sólo el grupo de la rebanada");
    assert!(
        pre.server_groups[0].members.iter().all(|m| m.cldbid != 2),
        "el pre-snapshot es del ANTES del restore (Alicia fuera)"
    );
    assert!(pre.channels.is_empty(), "rebanada: sin canales");
    assert!(pre.channel_groups.is_empty());
    assert!(pre.assignments.is_empty());
    assert!(pre.client_perms.is_empty());
    assert!(pre.channel_client_perms.is_empty());

    // …y NADA más cambió: post-restore == baseline (salvo el reloj).
    let mut after = capture(&api).await.expect("post-restore full");
    after.captured_at = 0;
    assert_eq!(baseline, after, "sólo la rebanada se restauró");

    std::fs::remove_dir_all(&dir).ok();
}

/// Restore de un parcial de `channel_delete` de un canal NO raíz (el caso
/// que NECESITA los ancestros: sin ellos las rutas no resuelven y el plan
/// saldría VACÍO): el plan del core (current de rebanada) es IGUAL que el
/// del camino full y recrea el subárbol bajo su padre vivo.
#[tokio::test]
async fn restore_parcial_channel_delete_no_raiz_recrea_subarbol() {
    let (fake, api) = guarded();
    // Padre raíz + hijo con permisos (el que se borra).
    fake.add_channel(canal(40, "[mcp-test] base"));
    fake.add_channel(Channel {
        cid: 41,
        parent: Some(40),
        order: None,
        name: "[mcp-test] sub".into(),
        props: ChannelProps {
            flag_permanent: Some(true),
            ..ChannelProps::default()
        },
    });
    fake.set_perms(
        PermTarget::Channel { cid: 41 },
        // Nombre de la lista viva del fake: la ejecución del plan pasa por
        // `set_permissions` de verdad (2562 para nombres desconocidos).
        vec![perm_int("i_channel_needed_join_power", 10)],
    );
    let dir = temp_dir("restore-parcial-ch");

    // El parcial de la op (subárbol {41}, hijo NO raíz)…
    let partial = capture_scoped(&api, &CaptureScope::ChannelDelete { cid: 41 })
        .await
        .expect("parcial");
    escribir(&dir, "auto-6000-0.json", &partial);
    // …la op: borrar el 41.
    api.delete_channel(41, true).await.expect("borrar el 41");

    // El plan del core: el current de rebanada trae el ANCESTRO 40 vivo (sin
    // él, la ruta de la fila recreada no resolvería y el plan saldría vacío).
    let (plan_scoped, preview, partial_target) =
        snapshot_restore_core(&api, &guard_config(), &dir, "auto-6000-0.json", Lang::En)
            .await
            .expect("core");
    let partial = partial_target.expect("objetivo parcial");
    assert_eq!(partial.scope.as_deref(), Some("minimal:channel_delete"));
    assert_eq!(preview["scope"], json!("minimal:channel_delete"));
    // El plan recrea el canal bajo su padre y repone su permiso (2 pasos).
    assert_eq!(plan_scoped.steps.len(), 2, "{}", plan_scoped.render());
    assert!(
        matches!(
            plan_scoped.steps[0].op,
            PlanOp::CreateChannel { ref path, .. } if path == "[mcp-test] base/[mcp-test] sub"
        ),
        "recrea el subcanal bajo su padre: {}",
        plan_scoped.render()
    );
    assert!(
        matches!(plan_scoped.steps[1].op, PlanOp::SetChannelPerms { .. }),
        "repone los permisos del subcanal: {}",
        plan_scoped.render()
    );

    // El MISMO plan con current FULL (camino histórico).
    let target = Snapshot::from_json(
        &std::fs::read_to_string(dir.join("auto-6000-0.json")).expect("leer el parcial"),
    )
    .expect("parsear");
    let current = capture(&api).await.expect("current full");
    let lifted = restore_target(&current, &target);
    let delta = diff_snapshots(&current, &lifted);
    let plan_full = plan_from_diff(&delta, &current, &guard_config()).expect("plan full");
    assert_eq!(
        plan_scoped.steps, plan_full.steps,
        "el plan es IGUAL con current de rebanada (ancestros incluidos)"
    );

    // EJECUCIÓN por el camino del wrapper: el canal vuelve bajo el 40 y el
    // pre-snapshot del executor es la rebanada (sólo el ancestro 40).
    let inner: std::sync::Arc<GuardedApi<FakeServer>> = std::sync::Arc::new(api.clone());
    let admin: std::sync::Arc<GuardedApi<GuardedApi<FakeServer>>> =
        std::sync::Arc::new(GuardedApi::new(api.clone(), guard_config()));
    let executor: bed_core::executor::Executor<GuardedApi<FakeServer>> =
        bed_core::executor::Executor::new(inner, admin);
    let pre_path = dir.join("auto-6100-0.json");
    let report = executor
        .apply_scoped(&plan_scoped, Some(&pre_path), Some(&partial))
        .await
        .expect("apply_scoped");
    assert!(report.failed.is_none(), "{:?}", report.failed);
    let sub = api
        .channels()
        .await
        .expect("channels")
        .into_iter()
        .find(|c| c.name == "[mcp-test] sub")
        .expect("recreado");
    assert_eq!(sub.parent, Some(40), "de vuelta bajo su padre");
    let pre = Snapshot::from_json(&std::fs::read_to_string(&pre_path).expect("leer pre"))
        .expect("parsear pre");
    assert_eq!(pre.scope.as_deref(), Some("minimal:channel_delete"));
    assert_eq!(
        pre.channels.iter().map(|c| c.cid).collect::<Vec<_>>(),
        vec![40],
        "la rebanada del pre-snapshot = el ANCESTRO vivo (el 41 no existe)"
    );

    std::fs::remove_dir_all(&dir).ok();
}

// ===========================================================================
// v2 T3: snapshot_diff con lados parciales (sin artefacto del caso C)
// ===========================================================================

/// Diff FULL↔PARCIAL: ya no reporta «removed masivo» (las secciones vacías
/// del parcial ya NO se leen como borradas): el diff ve SÓLO la rebanada
/// (levantada sobre el lado full) y `warnings` lo dice. Caso C de
/// `docs/perf/v2/fidelidad.md`.
#[tokio::test]
async fn snapshot_diff_full_vs_parcial_solo_la_rebanada() {
    let (fake, api) = guarded();
    sembrar_parcial_fixture(&fake);
    let dir = temp_dir("diff-full-parcial");

    // El parcial PRE-op (Alicia en el grupo)…
    let partial = capture_scoped(
        &api,
        &CaptureScope::GroupRemoveClient {
            sgid: 20,
            name: "[mcp-test] VIP".to_owned(),
        },
    )
    .await
    .expect("parcial");
    escribir(&dir, "auto-3000-0.json", &partial);
    // …la op (Alicia fuera) y una foto full POST-op.
    api.set_server_group_member(20, 2, false)
        .await
        .expect("quitar a Alicia");
    let full = snapshot_create_core(&api, &dir)
        .await
        .expect("full post-op");

    // ANTES del arreglo esto reportaba channels removed=~todos (las
    // secciones vacías del parcial como borradas). Ahora: sólo la rebanada.
    let out = snapshot_diff_core(
        &api,
        &dir,
        Some(&full.snapshot),
        Some("auto-3000-0.json"),
        Lang::En,
    )
    .await
    .expect("diff full→parcial");
    assert_eq!(
        out.counts.server_groups.changed, 1,
        "{:?}",
        out.counts.server_groups
    );
    assert_eq!(
        out.counts.server_groups.added + out.counts.server_groups.removed,
        0
    );
    assert_eq!(
        out.counts.channels.added + out.counts.channels.removed + out.counts.channels.changed,
        0,
        "SIN artefacto de secciones vacías: {:?}",
        out.counts.channels
    );
    assert_eq!(
        out.counts.channel_groups.removed, 0,
        "{:?}",
        out.counts.channel_groups
    );
    assert_eq!(out.counts.client_perms.removed, 0);
    assert_eq!(out.counts.channel_client_perms.removed, 0);
    assert_eq!(out.counts.assignments.removed, 0);
    // La nota de ámbito: un lado parcial levantado → el diff es de la
    // rebanada, no del servidor entero.
    assert!(
        out.warnings
            .iter()
            .any(|w| w.contains("PARTIAL") && w.contains("minimal:group_remove_client")),
        "nota de rebanada levantada: {:?}",
        out.warnings
    );

    // Dirección inversa (before parcial, after full): misma semántica
    // levantada, con el signo del diff al revés (membresía quitada).
    let rev = snapshot_diff_core(
        &api,
        &dir,
        Some("auto-3000-0.json"),
        Some(&full.snapshot),
        Lang::En,
    )
    .await
    .expect("diff parcial→full");
    assert_eq!(
        rev.counts.server_groups.changed, 1,
        "{:?}",
        rev.counts.server_groups
    );
    assert_eq!(
        rev.counts.channels.added + rev.counts.channels.removed + rev.counts.channels.changed,
        0,
        "sin artefacto tampoco al revés"
    );
    assert!(!rev.warnings.is_empty(), "nota de rebanada también aquí");

    std::fs::remove_dir_all(&dir).ok();
}

/// Diff PARCIAL↔PARCIAL del MISMO scope: diff directo (la rebanada en dos
/// momentos) SIN warnings de ámbito.
#[tokio::test]
async fn snapshot_diff_parcial_parcial_mismo_scope_directo() {
    let (fake, api) = guarded();
    sembrar_parcial_fixture(&fake);
    let dir = temp_dir("diff-par-par");

    let scope = CaptureScope::GroupRemoveClient {
        sgid: 20,
        name: "[mcp-test] VIP".to_owned(),
    };
    let p1 = capture_scoped(&api, &scope).await.expect("p1");
    escribir(&dir, "auto-4000-0.json", &p1);
    // La rebanada cambia: el permiso del grupo pasa de 25 a 50.
    api.set_permissions(
        &PermTarget::ServerGroup { sgid: 20 },
        &[perm_int("i_client_talk_power", 50)],
    )
    .await
    .expect("cambiar el permiso");
    let p2 = capture_scoped(&api, &scope).await.expect("p2");
    escribir(&dir, "auto-4100-0.json", &p2);

    let out = snapshot_diff_core(
        &api,
        &dir,
        Some("auto-4000-0.json"),
        Some("auto-4100-0.json"),
        Lang::En,
    )
    .await
    .expect("diff mismo scope");
    // Sólo la rebanada: el grupo CAMBIÓ (el permiso), nada de artefactos.
    assert_eq!(
        out.counts.server_groups.changed, 1,
        "{:?}",
        out.counts.server_groups
    );
    assert_eq!(
        out.counts.channels.added + out.counts.channels.removed + out.counts.channels.changed,
        0,
        "{:?}",
        out.counts.channels
    );
    assert!(
        out.rendered.contains("i_client_talk_power"),
        "el cambio de la rebanada es visible: {}",
        out.rendered
    );
    // Mismo scope: sin warnings de ámbito.
    assert!(
        out.warnings.is_empty(),
        "mismo scope: sin avisos: {:?}",
        out.warnings
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// Diff PARCIAL↔PARCIAL con scopes DISTINTOS: warning claro («no
/// interpretable como estado del servidor») en vez de silencio.
#[tokio::test]
async fn snapshot_diff_parcial_parcial_scopes_distintos_avisara() {
    let (fake, api) = guarded();
    sembrar_parcial_fixture(&fake);
    let dir = temp_dir("diff-par-dist");

    let p_group = capture_scoped(
        &api,
        &CaptureScope::GroupRemoveClient {
            sgid: 20,
            name: "[mcp-test] VIP".to_owned(),
        },
    )
    .await
    .expect("parcial de group_remove_client");
    escribir(&dir, "auto-5000-0.json", &p_group);
    let p_perm = capture_scoped(
        &api,
        &CaptureScope::PermRemove {
            target: PermTarget::ServerGroup { sgid: 20 },
            names: vec!["i_client_talk_power".to_owned()],
        },
    )
    .await
    .expect("parcial de perm_remove");
    escribir(&dir, "auto-5100-0.json", &p_perm);

    let out = snapshot_diff_core(
        &api,
        &dir,
        Some("auto-5000-0.json"),
        Some("auto-5100-0.json"),
        Lang::En,
    )
    .await
    .expect("diff scopes distintos");
    assert!(
        out.warnings.iter().any(|w| {
            w.contains("DIFFERENT slices")
                && w.contains("NOT interpretable as the server's state")
                // ES: «NO es interpretable como el estado del servidor».
                && w.contains("es interpretable como el estado del servidor")
        }),
        "warning claro de rebanadas distintas: {:?}",
        out.warnings
    );
    // El warning NOMBRA ambos scopes.
    let warning = out
        .warnings
        .iter()
        .find(|w| w.contains("DIFFERENT slices"))
        .expect("el warning existe");
    assert!(
        warning.contains("minimal:group_remove_client") && warning.contains("minimal:perm_remove")
    );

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
