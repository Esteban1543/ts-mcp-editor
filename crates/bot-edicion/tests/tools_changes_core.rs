//! Tests OFFLINE de las tools de cambios (tarea 5.3), SIN red.
//!
//! Tres capas (el mismo split que bed-core):
//!
//! * (a) **Cores seguros** con `FakeServer` (+ `GuardedApi` para superficiar
//!   G1/G2): `channel_create/edit/move`, `group_create(copy)/rename`,
//!   `group_add_client`, `channel_group_assign`, `perm_set` (directa,
//!   cualquier cantidad), `token_create/list`.
//! * (b) **El motor de ejecución destructiva** con `FakeServer` guardado:
//!   `run_destructive`/`execute_op` — preview sin efectos, ejecución con
//!   pre-snapshot automático `auto-*.json` (EXCEPCIÓN `token_delete`: los
//!   snapshots no capturan keys — sin pre-snapshot y nota de
//!   IRREVERSIBILIDAD), G1/G2 bloquean ANTES de dejar snapshot, dry-run
//!   sin efectos.
//! * (c) **3 tests rmcp in-process** (cliente sobre duplex) para errores
//!   de argumentos: nada llega a conectarse (chequeos PRE-conexión).
//!
//! Los destructivos se prueban como funciones planas (el core `*_plan` y el
//! motor `run_destructive`/`execute_op`), NO a través de rmcp: por el
//! cliente MCP sólo se llega con un perfil real (el e2e completo lo cubre
//! `tools_changes_live.rs`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use bed_core::api::{ServerApi, TokenEntry};
use bed_core::audit::{AuditEvent, AuditLog, AuditOutcome};
use bed_core::catalog::{Catalog, CatalogView};
use bed_core::fake::FakeServer;
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::model::{
    ChannelProps, ClientRef, Group, GroupKind, PermEntry, PermTarget, PermValue,
};
use bed_core::planner::{ChangePlan, PlanOp, PlanStep};
use bed_core::resolve::{ChannelRef, ClientLookup, GroupRef};

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use serde_json::{Value, json};

use bot_edicion::server::{BotServer, ProfileManager};
use bot_edicion::tools::changes::*;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// GuardConfig del perfil "real" (espejo de los tests de guards.rs):
/// protegido [9] (Server Admin normal), EDITOR cldbid 1 con grupos [9],
/// nivel de identidad 8, SIN modo test (caminos destructivos ejercitables).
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
/// devuelve aparte para SEMBRAR estado (comparten el `Arc` interno).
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

/// Directorio de snapshots por test (se limpia al salir).
fn snapshots_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "bot-edicion-changes-snap-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("crear directorio de snapshots");
    dir
}

/// Nombres de los ficheros `.json` de un directorio, ordenados.
fn json_files(dir: &Path) -> Vec<String> {
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .expect("leer dir")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    files.sort();
    files
}

/// ¿Existe un canal con ese cid?
async fn existe_canal(api: &impl ServerApi, cid: u32) -> bool {
    api.channels()
        .await
        .expect("channels")
        .iter()
        .any(|c| c.cid == cid)
}

/// Entrada de permiso rápida para sembrar.
fn perm(name: &str, value: i64) -> PermEntryArg {
    PermEntryArg {
        name: name.to_owned(),
        value,
        negated: false,
        skip: false,
    }
}

/// Cliente semilla rápido (conectado).
fn cliente(cldbid: u32, nickname: &str) -> ClientRef {
    ClientRef {
        cldbid,
        clid: Some(cldbid),
        nickname: nickname.to_owned(),
        uid: Some(format!("uid_{cldbid}==")),
        server_groups: Vec::new(),
        channel_group: None,
        channel: Some(1),
    }
}

// ===========================================================================
// (a) CORES SEGUROS — FakeServer + GuardedApi
// ===========================================================================

/// `channel_create`: crea en raíz y bajo un padre por RUTA; la salida trae
/// cid y ruta completa.
#[tokio::test]
async fn channel_create_en_raiz_y_con_padre_por_ruta() {
    let (_fake, api) = guarded();
    let view = view(&api).await;

    let out = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] lobby".to_owned(),
            topic: Some("hola".to_owned()),
            permanent: Some(true),
            max_clients: Some(-1),
            codec: Some("OpusVoice".to_owned()),
            codec_quality: Some(8),
            ..Default::default()
        },
    )
    .await
    .expect("crear en raíz");
    assert_eq!(out.cid, 2, "el fake asigna cids desde 2");
    assert_eq!(out.path, "[mcp-test] lobby");
    // Props guardadas.
    let channel = api
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.cid == out.cid)
        .unwrap();
    assert_eq!(channel.props.topic.as_deref(), Some("hola"));
    assert_eq!(channel.props.flag_permanent, Some(true));
    assert_eq!(channel.props.codec.as_deref(), Some("OpusVoice"));

    // Hijo por ruta (el canal por defecto existe: cid 1 "Default Channel").
    let out = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] sub".to_owned(),
            parent: Some("Default Channel".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect("crear con padre");
    assert_eq!(out.path, "Default Channel/[mcp-test] sub");
    let channel = api
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.cid == out.cid)
        .unwrap();
    assert_eq!(channel.parent, Some(1));
}

/// `channel_create`: nombre vacío y códec desconocido → error visible con
/// los códecs válidos.
#[tokio::test]
async fn channel_create_rechaza_nombre_vacio_y_codec_malo() {
    let (_fake, api) = guarded();
    let view = view(&api).await;

    let err = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "   ".to_owned(),
            ..Default::default()
        },
    )
    .await
    .expect_err("nombre vacío");
    assert!(err.message().contains("empty"), "msg: {}", err.message());

    let err = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] x".to_owned(),
            codec: Some("OpusHifi".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect_err("códec desconocido");
    assert!(
        err.message().contains("OpusVoice"),
        "msg: {}",
        err.message()
    );
}

/// `channel_edit`: topic aplicado; los campos de SOLO LECTURA se rechazan
/// con la nota G1 (contrato de la tool).
#[tokio::test]
async fn channel_edit_aplica_y_rechaza_campos_de_solo_lectura() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let cid = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] editable".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;

    channel_edit_core(
        &api,
        &view,
        &ChannelEditArgs {
            channel: format!("{cid}"),
            topic: Some("nuevo topic".to_owned()),
            max_clients: Some(16),
            ..Default::default()
        },
    )
    .await
    .expect("editar topic");
    let channel = api
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.cid == cid)
        .unwrap();
    assert_eq!(channel.props.topic.as_deref(), Some("nuevo topic"));
    assert_eq!(channel.props.max_clients, Some(16));

    // password_set y flag_default son read-only: la nota del validador.
    for setter in [
        ChannelEditArgs {
            channel: format!("{cid}"),
            password_set: Some(true),
            ..Default::default()
        },
        ChannelEditArgs {
            channel: format!("{cid}"),
            flag_default: Some(false),
            ..Default::default()
        },
    ] {
        let err = channel_edit_core(&api, &view, &setter)
            .await
            .expect_err("read-only");
        assert!(
            err.message().contains("read-only"),
            "msg: {}",
            err.message()
        );
        assert!(
            err.message().contains("password_set") || err.message().contains("flag_default"),
            "msg: {}",
            err.message()
        );
    }
}

/// `channel_move`: bajo un padre nuevo, a raíz, y sin nada que hacer → error.
#[tokio::test]
async fn channel_move_padre_raiz_y_errores() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let a = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] a".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;
    let b = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] b".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;

    // Mover a bajo b.
    let out = channel_move_core(
        &api,
        &ChannelMoveArgs {
            channel: format!("{a}"),
            new_parent: Some(format!("{b}")),
            order: Some(0),
            ..Default::default()
        },
    )
    .await
    .expect("mover");
    assert_eq!(out.parent, Some(b));
    let channel = api
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.cid == a)
        .unwrap();
    assert_eq!(channel.parent, Some(b));

    // De vuelta a la raíz.
    channel_move_core(
        &api,
        &ChannelMoveArgs {
            channel: format!("{a}"),
            to_root: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("a raíz");
    let channel = api
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.cid == a)
        .unwrap();
    assert_eq!(channel.parent, None);

    // Nada que hacer y exclusividad padre/raíz → errores visibles.
    let err = channel_move_core(
        &api,
        &ChannelMoveArgs {
            channel: format!("{a}"),
            ..Default::default()
        },
    )
    .await
    .expect_err("sin cambios");
    assert!(
        err.message().contains("at least one"),
        "msg: {}",
        err.message()
    );
    let err = channel_move_core(
        &api,
        &ChannelMoveArgs {
            channel: format!("{a}"),
            new_parent: Some(format!("{b}")),
            to_root: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect_err("exclusivos");
    assert!(
        err.message().contains("mutually exclusive"),
        "msg: {}",
        err.message()
    );
}

/// `group_create`: directo y con `copy_from` (los permisos se copian).
#[tokio::test]
async fn group_create_directo_y_copiando_permisos() {
    let (fake, api) = guarded();
    // Grupo origen con permisos sembrados.
    fake.add_group(Group {
        kind: GroupKind::Server,
        id: 100,
        name: "[mcp-test] src".to_owned(),
        type_: Some(1),
    });
    fake.set_perms(
        PermTarget::ServerGroup { sgid: 100 },
        vec![bed_core::model::PermEntry {
            name: "i_client_talk_power".to_owned(),
            id: None,
            value: bed_core::model::PermValue::Int(50),
            negated: false,
            skip: false,
        }],
    );

    let out = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] g".to_owned(),
            type_: Some(1),
            ..Default::default()
        },
    )
    .await
    .expect("crear directo");
    // El fake asigna ids crecientes (el origen sembrado usa el 100).
    assert!(out.id > 100, "id del grupo nuevo: {}", out.id);
    assert_eq!(out.copied_from, None);

    let out = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] copia".to_owned(),
            copy_from: Some("[mcp-test] src".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect("copiar");
    assert_eq!(out.copied_from.as_deref(), Some("[mcp-test] src"));
    // La copia hereda la lista de permisos del origen (REAL, caps B).
    let perms = api
        .permissions(&PermTarget::ServerGroup { sgid: out.id })
        .await
        .expect("perms de la copia");
    assert!(
        perms.iter().any(|p| p.name == "i_client_talk_power"),
        "perms: {perms:?}"
    );
}

/// `group_create` con nombre de grupo AMBIGUO ("Normal" existe dos veces en
/// el fixture) → error con los candidatos.
#[tokio::test]
async fn group_create_copy_from_ambiguo_lista_candidatos() {
    let (_fake, api) = guarded();
    let err = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] amb".to_owned(),
            copy_from: Some("Normal".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect_err("ambiguo");
    assert!(
        err.message().contains("ambiguous"),
        "msg: {}",
        err.message()
    );
    assert!(err.message().contains("sgid=4"), "msg: {}", err.message());
    assert!(err.message().contains("sgid=10"), "msg: {}", err.message());
}

/// G2 se superficia: copiar el grupo PROTEGIDO (sgid 9) falla con el
/// bloque visible (el guard vive en la EJECUCIÓN, no en la tool).
#[tokio::test]
async fn group_create_copy_de_protegido_bloqueado_por_g2() {
    let (_fake, api) = guarded();
    let err = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] clon".to_owned(),
            copy_from: Some("9".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect_err("G2");
    assert!(err.message().contains("G2"), "msg: {}", err.message());
    assert!(err.message().contains("clone"), "msg: {}", err.message());
    // Y no se creó ningún clon.
    assert!(
        !api.server_groups()
            .await
            .unwrap()
            .iter()
            .any(|g| g.name.contains("clon"))
    );
}

/// `group_rename` + G2 en renombrar el protegido.
#[tokio::test]
async fn group_rename_ok_y_g2_en_protegido() {
    let (_fake, api) = guarded();
    let gid = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] renombrable".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let out = group_rename_core(
        &api,
        &GroupRenameArgs {
            kind: GroupKindArg::Server,
            group: format!("{gid}"),
            new_name: "[mcp-test] renombrado".to_owned(),
        },
    )
    .await
    .expect("renombrar");
    assert_eq!(out.new_name, "[mcp-test] renombrado");

    let err = group_rename_core(
        &api,
        &GroupRenameArgs {
            kind: GroupKindArg::Server,
            group: "9".to_owned(),
            new_name: "[mcp-test] nope".to_owned(),
        },
    )
    .await
    .expect_err("G2");
    assert!(err.message().contains("G2"), "msg: {}", err.message());
}

/// `group_add_client` + `channel_group_assign`.
#[tokio::test]
async fn group_add_client_y_channel_group_assign() {
    let (fake, api) = guarded();
    fake.add_client(cliente(5, "[mcp-test] Probe"));
    let view = view(&api).await;
    let gid = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] vip".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    let cid = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] sala".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;

    let out = group_add_client_core(
        &api,
        &GroupAddClientArgs {
            group: format!("{gid}"),
            client: "5".to_owned(),
        },
    )
    .await
    .expect("añadir miembro");
    assert_eq!(out.cldbid, 5);
    assert!(
        api.client_db_info(5)
            .await
            .unwrap()
            .unwrap()
            .server_groups
            .contains(&gid)
    );

    channel_group_assign_core(
        &api,
        &ChannelGroupAssignArgs {
            channel_group: "12".to_owned(), // Channel Admin normal del fixture
            channel: format!("{cid}"),
            client: "5".to_owned(),
        },
    )
    .await
    .expect("asignar grupo de canal");
    assert_eq!(
        api.client_db_info(5).await.unwrap().unwrap().channel_group,
        Some(12)
    );
}

/// `perm_set` directa (≤ umbral): 4 permisos, incluidos dos EXCLUSIVOS de
/// TeaSpeak; el read-back los contiene con sus valores.
#[tokio::test]
async fn perm_set_directa_con_exclusivos_teaspeak() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let gid = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] perms".to_owned(),
            type_: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;

    let args = PermSetArgs {
        target_type: Some(TargetType::ServerGroup),
        group: Some(format!("{gid}")),
        perms: vec![
            perm("b_channel_create_temporary", 1),
            perm("i_channel_modify_power", 75),
            perm("b_client_music_create_temporary", 1), // exclusivo TeaSpeak
            perm("b_playlist_create", 1),               // exclusivo TeaSpeak
        ],
        ..Default::default()
    };
    let out = perm_set_core(&api, &view, &args).await.expect("perm_set");
    assert_eq!(out.applied, 4);
    assert_eq!(out.target.level, "server_group");
    assert_eq!(out.target.id, gid);
    // Estado resultante en la salida (ola 2): lo escrito + el `auto-perm`
    // que el fake añadió AL CREAR el grupo type 1 (b_group_is_permanent,
    // lectura previa conservada por el merge). Ordenado por nombre.
    assert_eq!(out.perms.len(), 5, "estado: {:?}", out.perms);
    let nombres: Vec<&str> = out.perms.iter().map(|p| p.name.as_str()).collect();
    assert!(nombres.contains(&"b_channel_create_temporary"));
    assert!(nombres.contains(&"i_channel_modify_power"));
    assert!(
        nombres.contains(&"b_group_is_permanent"),
        "lo previo se conserva en el estado: {nombres:?}"
    );
    assert!(
        nombres.windows(2).all(|w| w[0] <= w[1]),
        "ordenado por nombre: {nombres:?}"
    );
    let temporary = out
        .perms
        .iter()
        .find(|p| p.name == "b_channel_create_temporary")
        .unwrap();
    assert_eq!(temporary.value, 1);
    assert!(!temporary.negated && !temporary.skip);

    let stored = api
        .permissions(&PermTarget::ServerGroup { sgid: gid })
        .await
        .expect("read-back");
    for (name, value) in [
        ("b_channel_create_temporary", 1),
        ("i_channel_modify_power", 75),
        ("b_client_music_create_temporary", 1),
        ("b_playlist_create", 1),
    ] {
        assert!(
            stored
                .iter()
                .any(|p| p.name == name && p.value.raw() == value),
            "{name} con valor {value} no está: {stored:?}"
        );
    }
}

/// `perm_set` con permiso desconocido → error con sugerencias.
#[tokio::test]
async fn perm_set_permiso_desconocido_sugiere() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let err = perm_set_core(
        &api,
        &view,
        &PermSetArgs {
            target_type: Some(TargetType::ServerGroup),
            group: Some("10".to_owned()),
            perms: vec![perm("b_channel_create_temporar", 1)],
            ..Default::default()
        },
    )
    .await
    .expect_err("desconocido");
    assert!(
        err.message()
            .contains("did you mean: 'b_channel_create_temporary'"),
        "msg: {}",
        err.message()
    );
}

/// `token_create` + `token_list`; kind=channel se rechaza ANTES de tocar la
/// API (pre-conexión) y hacia un grupo protegido lo bloquea G2.
#[tokio::test]
async fn token_create_list_y_bloqueos() {
    let (_fake, api) = guarded();

    // kind=channel: rechazo visible sin tocar el servidor.
    let err = token_create_kind(GroupKindArg::Channel).expect_err("kind canal");
    assert!(
        err.message().contains("only supports kind=\"server\""),
        "msg: {}",
        err.message()
    );

    let out = token_create_core(
        &api,
        &TokenCreateArgs {
            kind: GroupKindArg::Server,
            group: "10".to_owned(), // Normal (no protegido)
            description: "[mcp-test] key".to_owned(),
        },
    )
    .await
    .expect("crear token");
    assert_eq!(out.group_id, 10);

    let list = token_list_core(&api).await.expect("token_list");
    assert!(
        list.tokens
            .iter()
            .any(|t| t.token == out.token && t.group_id == 10),
        "tokens: {:?}",
        list.tokens
    );

    // Hacia el protegido 9: G2.
    let err = token_create_core(
        &api,
        &TokenCreateArgs {
            kind: GroupKindArg::Server,
            group: "9".to_owned(),
            description: "[mcp-test] key".to_owned(),
        },
    )
    .await
    .expect_err("G2");
    assert!(err.message().contains("G2"), "msg: {}", err.message());
}

// ===========================================================================
// (b) EJECUCIÓN DESTRUCTIVA INMEDIATA — run_destructive/execute_op + fake
// ===========================================================================

/// El flujo completo: preview (sólo lecturas) → ejecución inmediata con
/// pre-snapshot automático → borra LA op correcta (y SOLO esa) y la salida
/// nombra el fichero.
#[tokio::test]
async fn ejecucion_destructiva_borra_solo_el_objetivo_y_deja_auto_snapshot() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let dir = snapshots_dir("cd-ejecuta");
    let victima = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] victima".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;
    let inocente = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] inocente".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;

    // PREVIEW: sólo lecturas (nada cambia aún).
    let (op, preview) = channel_delete_plan(
        &api,
        &ChannelRef::parse(&format!("{victima}")).unwrap(),
        false,
    )
    .await
    .expect("plan de borrado");
    assert_eq!(
        op,
        PendingOp::ChannelDelete {
            cid: victima,
            name: "[mcp-test] victima".to_owned(),
            force: false,
        }
    );
    assert_eq!(preview["op"], "channel_delete");
    assert_eq!(preview["force"], false);
    assert!(preview["warning"].is_string());
    assert!(existe_canal(&api, victima).await, "el preview no toca nada");

    // EJECUCIÓN: borra y sólo al objetivo; deja UN auto-*.json.
    let out = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect("ejecutar");
    assert!(out.executed);
    assert_eq!(out.result.as_ref().unwrap()["cid"], victima);
    assert_eq!(out.result.as_ref().unwrap()["deleted"], true);
    assert!(out.note.contains("snapshot_restore"), "nota: {}", out.note);
    let files = json_files(&dir);
    assert_eq!(files.len(), 1, "sólo el pre-snapshot: {files:?}");
    assert!(
        files[0].starts_with("auto-") && files[0].ends_with(".json"),
        "auto-<millis>.json: {files:?}"
    );
    assert_eq!(out.auto_snapshot.as_deref(), Some(files[0].as_str()));
    assert!(
        !existe_canal(&api, victima).await,
        "borrado tras la ejecución"
    );
    assert!(existe_canal(&api, inocente).await, "el inocente intacto");
    // El pre-snapshot es del ANTES (la víctima aún existe en él).
    let before = bed_core::snapshot::Snapshot::from_json(
        &std::fs::read_to_string(dir.join(&files[0])).expect("leer pre-snapshot"),
    )
    .expect("parsear pre-snapshot");
    assert!(before.channels.iter().any(|c| c.cid == victima));
}

/// dry_run=true: el preview tal cual, SIN efectos, SIN snapshot y SIN
/// resultado.
#[tokio::test]
async fn dry_run_no_ejecuta_ni_escribe_snapshot() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let dir = snapshots_dir("cd-dry-run");
    let cid = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] queda".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;

    let (op, preview) =
        channel_delete_plan(&api, &ChannelRef::parse(&format!("{cid}")).unwrap(), false)
            .await
            .expect("plan");
    let out = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: String::new(),
        },
        true,
        &dir,
    )
    .await
    .expect("dry-run");

    assert!(!out.executed, "dry_run no ejecuta");
    assert!(out.result.is_none(), "sin resultado: {out:?}");
    assert!(out.auto_snapshot.is_none(), "sin snapshot: {out:?}");
    assert!(out.note.contains("DRY-RUN"), "nota: {}", out.note);
    assert!(
        json_files(&dir).is_empty(),
        "nada escrito: {:?}",
        json_files(&dir)
    );
    assert!(existe_canal(&api, cid).await, "el canal SIGUE ahí");
}

/// G1 EN la ejecución: borrar el canal por defecto (o un ancestro suyo)
/// falla con el bloque visible, el estado queda intacto y NO queda
/// auto-snapshot alguno (el guard es pre-flight: nada llegó al servidor y
/// el fichero recién escrito se retira).
#[tokio::test]
async fn g1_bloquea_el_borrado_del_canal_por_defecto_sin_auto_snapshot() {
    let (_fake, api) = guarded();
    let dir = snapshots_dir("cd-g1");
    let (op, _preview) =
        channel_delete_plan(&api, &ChannelRef::parse("Default Channel").unwrap(), true)
            .await
            .expect("el plan se construye: sólo lecturas");

    let err = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview: json!({}),
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect_err("G1");
    assert!(err.to_string().contains("G1"), "err: {err}");
    assert!(
        json_files(&dir).is_empty(),
        "sin snapshot: {:?}",
        json_files(&dir)
    );
    assert!(existe_canal(&api, 1).await, "el default sigue");
}

/// G2 EN la ejecución: borrar el grupo protegido (sgid 9) falla con el
/// bloque visible, el grupo sigue y NO queda auto-snapshot.
#[tokio::test]
async fn g2_bloquea_el_borrado_del_grupo_protegido_en_la_ejecucion() {
    let (_fake, api) = guarded();
    let dir = snapshots_dir("gd-g2");
    let (op, _preview) = group_delete_plan(
        &api,
        GroupKind::Server,
        &GroupRef::parse("9").unwrap(),
        true,
    )
    .await
    .expect("el plan se construye");
    let err = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview: json!({}),
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect_err("G2");
    assert!(err.to_string().contains("G2"), "err: {err}");
    assert!(
        api.server_groups().await.unwrap().iter().any(|g| g.id == 9),
        "el grupo protegido sigue"
    );
    assert!(
        json_files(&dir).is_empty(),
        "sin snapshot: {:?}",
        json_files(&dir)
    );
}

/// `perm_remove`: preview con los valores actuales → ejecución directa
/// quita SOLO lo pedido (y deja el resto).
#[tokio::test]
async fn perm_remove_preview_y_ejecucion_directa() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let dir = snapshots_dir("pr-ejecuta");
    let gid = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] quitar".to_owned(),
            type_: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    perm_set_core(
        &api,
        &view,
        &PermSetArgs {
            target_type: Some(TargetType::ServerGroup),
            group: Some(format!("{gid}")),
            perms: vec![
                perm("b_channel_create_temporary", 1),
                perm("i_client_talk_power", 75),
            ],
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (op, preview) = perm_remove_plan(
        &api,
        &view,
        &PermRemoveArgs {
            target_type: Some(TargetType::ServerGroup),
            group: Some(format!("{gid}")),
            names: vec!["i_client_talk_power".to_owned()],
            dry_run: None,
            ..Default::default()
        },
    )
    .await
    .expect("plan perm_remove");
    // El preview muestra el valor ACTUAL del permiso que se va a quitar.
    assert_eq!(preview["current_values"][0]["name"], "i_client_talk_power");
    assert_eq!(preview["current_values"][0]["value"], 75);
    // Antes de ejecutar no pasa nada.
    assert!(
        api.permissions(&PermTarget::ServerGroup { sgid: gid })
            .await
            .unwrap()
            .iter()
            .any(|p| p.name == "i_client_talk_power")
    );

    let out = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect("ejecutar");
    assert_eq!(out.result.as_ref().unwrap()["removed"], 1);
    assert!(out.auto_snapshot.is_some(), "pre-snapshot: {out:?}");
    let stored = api
        .permissions(&PermTarget::ServerGroup { sgid: gid })
        .await
        .unwrap();
    assert!(
        stored.iter().all(|p| p.name != "i_client_talk_power"),
        "{stored:?}"
    );
    assert!(
        stored
            .iter()
            .any(|p| p.name == "b_channel_create_temporary")
    );
}

/// `perm_set` SIN umbral: 30 entradas REALES se aplican TODAS por el camino
/// directo (sin plan, sin token, sin snapshot).
#[tokio::test]
async fn perm_set_grande_aplica_todas_directamente() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let dir = snapshots_dir("ps-grande");
    let gid = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] bulk".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    // 30 permisos REALES de la lista viva del fake (sin el auto-perm del
    // fixture para poder contar).
    let names: Vec<String> = api
        .permission_list()
        .await
        .unwrap()
        .into_iter()
        .filter(|p| p.name != "b_group_is_permanent")
        .take(30)
        .map(|p| p.name)
        .collect();
    assert_eq!(names.len(), 30, "nombres reales del permissionlist");

    let out = perm_set_core(
        &api,
        &view,
        &PermSetArgs {
            target_type: Some(TargetType::ServerGroup),
            group: Some(format!("{gid}")),
            perms: names.iter().map(|n| perm(n, 1)).collect(),
            ..Default::default()
        },
    )
    .await
    .expect("perm_set grande");
    assert_eq!(out.applied, 30, "todas aplicadas directamente: {out:?}");
    assert_eq!(out.target.id, gid);
    // Estado resultante (ola 2) = lo escrito (30) + el auto-perm del grupo
    // (b_group_is_permanent, estado previo conservado por el merge).
    assert_eq!(
        out.perms.len(),
        31,
        "estado resultante: {}",
        out.perms.len()
    );
    assert!(out.perms.iter().any(|p| p.name == "b_group_is_permanent"));

    let stored = api
        .permissions(&PermTarget::ServerGroup { sgid: gid })
        .await
        .unwrap();
    assert!(
        names.iter().all(|n| stored.iter().any(|p| p.name == *n)),
        "todas aplicadas: {stored:?}"
    );
    // Sin snapshot: perm_set NO es destructiva de snapshot.
    assert!(
        json_files(&dir).is_empty(),
        "sin snapshot: {:?}",
        json_files(&dir)
    );
}

/// `perm_set` — el ESTADO resultante de la salida (ola 2) fusiona lo que el
/// destino YA tenía (intacto) con lo escrito (upsert): decisión lectura
/// PREVIA + upsert lógico, sin lectura posterior.
#[tokio::test]
async fn perm_set_estado_resultante_fusiona_lo_previo_con_lo_escrito() {
    let (fake, api) = guarded();
    let view = view(&api).await;
    let gid = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] estado".to_owned(),
            type_: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    // Estado PREVIO: dos permisos sembrados (uno se reescribe, otro se
    // conserva).
    fake.set_perms(
        PermTarget::ServerGroup { sgid: gid },
        vec![
            PermEntry {
                name: "i_client_talk_power".to_owned(),
                id: None,
                value: PermValue::Int(25),
                negated: false,
                skip: false,
            },
            PermEntry {
                name: "b_channel_create_temporary".to_owned(),
                id: None,
                value: PermValue::Bool(false),
                negated: false,
                skip: false,
            },
        ],
    );

    // Escribimos: reescribimos talk_power (25→75) y añadimos uno nuevo.
    let out = perm_set_core(
        &api,
        &view,
        &PermSetArgs {
            target_type: Some(TargetType::ServerGroup),
            group: Some(format!("{gid}")),
            perms: vec![
                perm("i_client_talk_power", 75),
                perm("i_channel_modify_power", 60),
            ],
            ..Default::default()
        },
    )
    .await
    .expect("perm_set con estado previo");

    assert_eq!(out.applied, 2);
    // El estado resultante son las TRES entradas: la reescrita con su valor
    // NUEVO, la sembrada intacta y la añadida (set_perms REEMPLAZA la lista:
    // el estado previo son exactamente las 2 sembradas).
    assert_eq!(out.perms.len(), 3, "estado: {:?}", out.perms);
    let talk = out
        .perms
        .iter()
        .find(|p| p.name == "i_client_talk_power")
        .expect("talk_power");
    assert_eq!(talk.value, 75, "upsert con el valor nuevo");
    let conservada = out
        .perms
        .iter()
        .find(|p| p.name == "b_channel_create_temporary")
        .expect("la sembrada se conserva");
    assert_eq!(conservada.value, 0, "valor previo intacto");
    assert!(
        out.perms
            .iter()
            .any(|p| p.name == "i_channel_modify_power" && p.value == 60)
    );
    // Ordenado por nombre (como perm_list).
    let mut sorted = out.perms.clone();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(out.perms, sorted, "orden por nombre");
    // Y coincide con el servidor (la escritura es la fuente de verdad).
    let stored = api
        .permissions(&PermTarget::ServerGroup { sgid: gid })
        .await
        .expect("read-back");
    assert_eq!(stored.len(), 3);
    assert!(
        stored
            .iter()
            .any(|p| p.name == "i_client_talk_power" && p.value.raw() == 75)
    );
}

/// `token_delete`: preview con el destino y la advertencia de
/// IRREVERSIBILIDAD → ejecución directa borra y NO escribe pre-snapshot
/// NINGUNO (los snapshots no capturan keys — hallazgo §1.5); token
/// desconocida → error visible.
#[tokio::test]
async fn token_delete_ejecucion_directa_y_desconocida() {
    let (fake, api) = guarded();
    let dir = snapshots_dir("td-ejecuta");
    fake.add_token(TokenEntry {
        token: "key-xyz".to_owned(),
        kind: GroupKind::Server,
        group_id: 10,
        channel_id: None,
        description: "[mcp-test] desc".to_owned(),
        created: None,
    });

    let (op, preview) = token_delete_plan(&api, "key-xyz")
        .await
        .expect("plan token_delete");
    assert_eq!(preview["group_id"], 10);
    assert_eq!(preview["description"], "[mcp-test] desc");
    // El preview AVISA de la irreversibilidad (dato, no instrucción).
    let warning = preview["warning"].as_str().expect("warning");
    assert!(warning.contains("IRREVERSIBLE"), "warning: {warning}");
    assert!(warning.contains("Español"), "bilingüe: {warning}");

    let out = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: "IRREVERSIBLE".to_owned(),
        },
        false,
        &dir,
    )
    .await
    .expect("ejecutar");
    assert_eq!(out.result.as_ref().unwrap()["deleted"], true);
    // La key desapareció de tokenlist.
    assert!(token_list_core(&api).await.unwrap().tokens.is_empty());
    // SIN pre-snapshot: los snapshots no capturan privilege keys, así que
    // no se escribe fichero y `auto_snapshot` va null.
    assert!(
        json_files(&dir).is_empty(),
        "token_delete NO escribe pre-snapshot: {:?}",
        json_files(&dir)
    );
    assert_eq!(out.auto_snapshot, None, "auto_snapshot null");
    // La nota dice IRREVERSIBLE y NO promete snapshot_restore.
    assert!(
        out.note.contains("IRREVERSIBLE"),
        "nota de irreversibilidad: {}",
        out.note
    );
    assert!(
        out.note.contains("NO way back"),
        "sin camino de vuelta: {}",
        out.note
    );
    assert!(
        !out.note.contains("snapshot_restore is the way back"),
        "la nota general mentiría aquí: {}",
        out.note
    );

    // Desconocida → error visible (sin ejecutar).
    let err = token_delete_plan(&api, "key-inexistente")
        .await
        .expect_err("desconocida");
    assert!(
        err.message().contains("token not found"),
        "msg: {}",
        err.message()
    );
}

/// El brazo Blocked de `token_delete` (G2: key hacia el grupo protegido
/// sgid 9) SIN snapshot que retirar: error visible, NADA en disco (no hay
/// pre-snapshot que retirar — el flujo sigue coherente sin fichero).
#[tokio::test]
async fn token_delete_bloqueada_por_g2_no_deja_nada_en_disco() {
    let (fake, api) = guarded();
    let dir = snapshots_dir("td-g2");
    fake.add_token(TokenEntry {
        token: "key-protegida".to_owned(),
        kind: GroupKind::Server,
        group_id: 9, // Server Admin: PROTEGIDO por guard_config()
        channel_id: None,
        description: "[mcp-test] desc".to_owned(),
        created: None,
    });

    let (op, _preview) = token_delete_plan(&api, "key-protegida")
        .await
        .expect("el plan se construye (sólo lecturas)");
    let err = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview: json!({}),
            warning: "IRREVERSIBLE".to_owned(),
        },
        false,
        &dir,
    )
    .await
    .expect_err("G2 bloquea");
    assert!(err.to_string().contains("G2"), "err: {err}");
    // Sin ficheros: sin pre-snapshot escrito, no hay nada que retirar.
    assert!(
        json_files(&dir).is_empty(),
        "sin snapshot: {:?}",
        json_files(&dir)
    );
    // La key SIGUE (el guard es pre-flight).
    assert_eq!(token_list_core(&api).await.unwrap().tokens.len(), 1);
}

/// `token_delete` con dry_run=true: preview con la advertencia de
/// irreversibilidad, NADA ejecutado, NINGÚN fichero y nota DRY-RUN.
#[tokio::test]
async fn token_delete_dry_run_muestra_irreversibilidad_y_no_toca_nada() {
    let (fake, api) = guarded();
    let dir = snapshots_dir("td-dry-run");
    fake.add_token(TokenEntry {
        token: "key-dry".to_owned(),
        kind: GroupKind::Server,
        group_id: 10,
        channel_id: None,
        description: "[mcp-test] desc".to_owned(),
        created: None,
    });

    let (op, preview) = token_delete_plan(&api, "key-dry").await.expect("plan");
    let out = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: "IRREVERSIBLE".to_owned(),
        },
        true,
        &dir,
    )
    .await
    .expect("dry-run");

    assert!(!out.executed);
    assert!(out.result.is_none());
    assert_eq!(out.auto_snapshot, None);
    assert!(out.note.contains("DRY-RUN"), "nota: {}", out.note);
    assert!(
        out.warning.contains("IRREVERSIBLE"),
        "la advertencia viaja también en dry-run: {out:?}"
    );
    assert!(
        json_files(&dir).is_empty(),
        "nada escrito: {:?}",
        json_files(&dir)
    );
    // La key SIGUE.
    assert_eq!(token_list_core(&api).await.unwrap().tokens.len(), 1);
}

/// `server_edit` con clave DESCONOCIDA → error que lista las admitidas; la
/// grafía del cable (sin segundo guión bajo) pasa la validación; una op con
/// clave permitida al caller se aplica de verdad.
#[tokio::test]
async fn server_edit_valida_claves_con_lista_blanca() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let dir = snapshots_dir("se-ejecuta");
    let err = server_edit_plan(
        &api,
        &view,
        &ServerEditArgs {
            settings: BTreeMap::from([("virtualserver_bogus".to_owned(), "1".to_owned())]),
            ..Default::default()
        },
    )
    .await
    .expect_err("clave desconocida");
    assert!(
        err.message().contains("virtualserver_bogus"),
        "msg: {}",
        err.message()
    );
    assert!(
        err.message().contains("supported keys"),
        "msg: {}",
        err.message()
    );

    // La grafía del cable (TeaSpeak, sin segundo guión bajo) es válida.
    server_edit_plan(
        &api,
        &view,
        &ServerEditArgs {
            settings: BTreeMap::from([(
                "virtualserver_default_servergroup".to_owned(),
                "10".to_owned(),
            )]),
            ..Default::default()
        },
    )
    .await
    .expect("grafía del cable aceptada por la lista blanca");

    // Aplicación real con una clave que el caller del fixture SÍ puede
    // modificar (b_virtualserver_modify_name).
    let (op, preview) = server_edit_plan(
        &api,
        &view,
        &ServerEditArgs {
            settings: BTreeMap::from([(
                "virtualserver_name".to_owned(),
                "[mcp-test] Server".to_owned(),
            )]),
            ..Default::default()
        },
    )
    .await
    .expect("plan server_edit");
    assert_eq!(preview["changes"][0]["key"], "virtualserver_name");
    let out = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect("ejecutar");
    assert_eq!(
        out.result.as_ref().unwrap()["edited"],
        json!(["virtualserver_name"])
    );
    assert_eq!(api.server_info().await.unwrap().name, "[mcp-test] Server");
}

/// `group_remove_client`: preview con la ficha del cliente → ejecución
/// directa quita.
#[tokio::test]
async fn group_remove_client_preview_y_ejecucion_directa() {
    let (fake, api) = guarded();
    let dir = snapshots_dir("grc-ejecuta");
    fake.add_client(cliente(5, "[mcp-test] Probe"));
    let gid = group_create_core(
        &api,
        &GroupCreateArgs {
            kind: GroupKindArg::Server,
            name: "[mcp-test] temporal".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;
    group_add_client_core(
        &api,
        &GroupAddClientArgs {
            group: format!("{gid}"),
            client: "5".to_owned(),
        },
    )
    .await
    .unwrap();

    let (op, preview) = group_remove_client_plan(
        &api,
        &GroupRef::parse(&format!("{gid}")).unwrap(),
        &ClientLookup::parse("5").unwrap(),
    )
    .await
    .expect("plan group_remove_client");
    assert_eq!(preview["cldbid"], 5);
    assert_eq!(preview["client"], "[mcp-test] Probe");
    // Antes de ejecutar sigue dentro.
    assert!(
        api.client_db_info(5)
            .await
            .unwrap()
            .unwrap()
            .server_groups
            .contains(&gid)
    );

    let out = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect("ejecutar");
    assert_eq!(out.result.as_ref().unwrap()["removed"], true);
    assert!(
        !api.client_db_info(5)
            .await
            .unwrap()
            .unwrap()
            .server_groups
            .contains(&gid)
    );
}

/// El preview de `channel_delete` lista hijos y ocupantes (lecturas
/// best-effort de lo que hay).
#[tokio::test]
async fn preview_de_borrado_lista_hijos_y_ocupantes() {
    let (fake, api) = guarded();
    let view = view(&api).await;
    let padre = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] ocupada".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;
    channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] hijo".to_owned(),
            parent: Some(format!("{padre}")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Un cliente conectado SENTADO en el canal (el fake comparte estado).
    fake.add_client(ClientRef {
        cldbid: 6,
        clid: Some(6),
        nickname: "[mcp-test] P2".to_owned(),
        uid: Some("uid6==".to_owned()),
        server_groups: Vec::new(),
        channel_group: None,
        channel: Some(padre),
    });

    let (_op, preview) = channel_delete_plan(
        &api,
        &ChannelRef::parse(&format!("{padre}")).unwrap(),
        false,
    )
    .await
    .unwrap();
    let children = preview["children"].as_array().expect("children");
    assert!(
        children
            .iter()
            .any(|c| c == &Value::from("'[mcp-test] hijo'(cid=3)")),
        "preview: {preview}"
    );
    let occupants = preview["occupants"].as_array().expect("occupants");
    assert!(
        occupants.iter().any(|o| o == &Value::from("[mcp-test] P2")),
        "preview: {preview}"
    );
    // force=false avisa de que fallará con hijos/ocupantes.
    assert!(
        preview["warning"]
            .as_str()
            .is_some_and(|w| w.contains("force=false"))
    );
}

// ===========================================================================
// (b2) CONTRATO "el snapshot SE CONSERVA" (MINOR-5) + eventos de auditoría
//      de token_create/perm_set (MINOR-7/8)
// ===========================================================================

/// MINOR-5 (1/2): una destructiva que falla con un error de servidor
/// NO-guard (`channel_delete` force=false sobre un canal con hijos → el
/// server se niega con "channel not empty") DEJA exactamente UN `auto-*.json`
/// en disco (es el camino de vuelta) y la entidad queda intacta — sólo un
/// bloqueo de guard RETIRA el fichero.
#[tokio::test]
async fn fallo_no_guard_conserva_el_auto_snapshot_y_la_entidad() {
    let (_fake, api) = guarded();
    let view = view(&api).await;
    let dir = snapshots_dir("cd-fallo-server");
    let padre = channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] padre".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .cid;
    channel_create_core(
        &api,
        &view,
        &ChannelCreateArgs {
            name: "[mcp-test] hijo".to_owned(),
            parent: Some("[mcp-test] padre".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (op, preview) =
        channel_delete_plan(&api, &ChannelRef::parse(&padre.to_string()).unwrap(), false)
            .await
            .expect("el plan se construye (sólo lecturas)");
    let err = run_destructive(
        &api,
        DestructiveRequest {
            op,
            preview,
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect_err("el server se niega (hijos, force=false)");
    assert!(err.to_string().contains("not empty"), "msg: {err}");

    // La entidad intacta: el padre (y el hijo) siguen ahí.
    assert!(existe_canal(&api, padre).await, "el padre NO se borró");

    // EXACTAMENTE UN auto-*.json CONSERVADO (no retirado), parseable y del
    // ANTES (el padre aún existe en él: es el camino de vuelta).
    let files = json_files(&dir);
    assert_eq!(files.len(), 1, "un auto-*.json conservado: {files:?}");
    assert!(
        files[0].starts_with("auto-") && files[0].ends_with(".json"),
        "auto-<millis>-<seq>.json: {files:?}"
    );
    let before = bed_core::snapshot::Snapshot::from_json(
        &std::fs::read_to_string(dir.join(&files[0])).expect("leer pre-snapshot"),
    )
    .expect("parsear pre-snapshot");
    assert!(
        before.channels.iter().any(|c| c.cid == padre),
        "el snapshot es del ANTES"
    );
}

/// MINOR-5 (2/2): en un plan MULTI-PASO (el mismo camino de
/// `snapshot_restore`/`template_apply`) un paso que falla a mitad de la run
/// produce un error que NOMBRA el `auto_snapshot`, y el fichero EXISTE en
/// disco — la run quedó PARCIAL y ese pre-snapshot es el camino de vuelta.
#[tokio::test]
async fn plan_multipaso_fallido_nombra_el_auto_snapshot_y_lo_deja_en_disco() {
    let (_fake, api) = guarded();
    let dir = snapshots_dir("plan-fallido");
    const CH: &str = "[mcp-test] plan ok";
    const FANTASMA: &str = "[mcp-test] plan fantasma";
    // Paso 0 OK (crear canal) · paso 1 FALLA (permisos a un grupo que no
    // existe) · paso 2 queda pendiente (jamás intentado).
    let plan = ChangePlan {
        plan_id: "unit-mid".to_owned(),
        plan_hash: "unit-mid".to_owned(),
        created_at: 0,
        steps: vec![
            PlanStep {
                id: 0,
                op: PlanOp::CreateChannel {
                    path: CH.to_owned(),
                    parent_path: None,
                    name: CH.to_owned(),
                    props: ChannelProps {
                        flag_permanent: Some(true),
                        ..ChannelProps::default()
                    },
                },
                entity: CH.to_owned(),
                destructive: false,
            },
            PlanStep {
                id: 1,
                op: PlanOp::SetGroupPerms {
                    kind: GroupKind::Server,
                    name: FANTASMA.to_owned(),
                    perms: vec![PermEntry {
                        name: "b_channel_create_temporary".to_owned(),
                        id: None,
                        value: PermValue::Bool(true),
                        negated: false,
                        skip: false,
                    }],
                },
                entity: format!("server group '{FANTASMA}'"),
                destructive: false,
            },
            PlanStep {
                id: 2,
                op: PlanOp::SetServerSetting {
                    key: "virtualserver_welcomemessage".to_owned(),
                    value: "[mcp-test] nunca".to_owned(),
                },
                entity: "virtualserver_welcomemessage".to_owned(),
                destructive: true,
            },
        ],
        warnings: Vec::new(),
    };

    let err = run_destructive(
        &api,
        DestructiveRequest {
            op: PendingOp::Plan { plan },
            preview: json!({ "op": "restore-like" }),
            warning: String::new(),
        },
        false,
        &dir,
    )
    .await
    .expect_err("el paso 1 detiene la run");

    // El mensaje NOMBRA el auto_snapshot y avisa de la PARCIALIDAD.
    let files = json_files(&dir);
    assert_eq!(files.len(), 1, "un auto-*.json en disco: {files:?}");
    assert!(files[0].starts_with("auto-"), "{files:?}");
    assert!(
        err.to_string().contains(&files[0]),
        "el error NOMBRA el snapshot: {err}"
    );
    assert!(
        err.to_string().contains("PARTIAL"),
        "avisa del estado parcial: {err}"
    );

    // El fichero EXISTE y parsea: es el estado ANTES (el canal del paso 0
    // aún no está en él).
    let before = bed_core::snapshot::Snapshot::from_json(
        &std::fs::read_to_string(dir.join(&files[0])).expect("leer pre-snapshot"),
    )
    .expect("parsear pre-snapshot");
    assert!(
        before.channels.iter().all(|c| c.name != CH),
        "el pre-snapshot es del ANTES"
    );

    // La run quedó PARCIAL: el paso 0 SÍ se aplicó, el paso 2 jamás.
    let channels = api.channels().await.expect("channels");
    assert!(channels.iter().any(|c| c.name == CH), "paso 0 aplicado");
    assert_ne!(
        api.server_info().await.expect("info").welcome,
        "[mcp-test] nunca",
        "el paso 2 quedó pendiente"
    );
}

/// MINOR-7: el evento de auditoría de `token_create` lleva el grupo
/// RESUELTO (nombre, o id como respaldo), el kind y la descripción — y el
/// VALOR del token jamás aparece en la línea escrita (el helper no lo
/// incluye y `AuditLog` además redacta la clave al escribir).
#[tokio::test]
async fn auditoria_token_create_sin_el_valor_del_token() {
    let dir = TempDir::new("audit-token-create");
    let path = dir.path().join("audit.jsonl");
    let log = AuditLog::open(&path).expect("abrir audit");

    let (_fake, api) = guarded();
    let out = token_create_core(
        &api,
        &TokenCreateArgs {
            kind: GroupKindArg::Server,
            group: "10".to_owned(), // Normal (no protegido)
            description: "[mcp-test] key".to_owned(),
        },
    )
    .await
    .expect("crear la key");
    assert!(!out.token.is_empty(), "el server devolvió la key");

    // Construcción IDÉNTICA a la wrapper en el ÉXITO: grupo resuelto por
    // nombre con respaldo al id (la misma cadena de `group_name` + fallback).
    let resolved = api
        .server_groups()
        .await
        .expect("groups")
        .into_iter()
        .find(|g| g.id == out.group_id)
        .map(|g| g.name)
        .unwrap_or_else(|| out.group_id.to_string());
    let event = AuditEvent {
        timestamp: 100,
        profile: "local".to_owned(),
        session_id: "ses-t".to_owned(),
        tool: "token_create".to_owned(),
        arguments: token_create_audit_arguments(&resolved, &out.description),
        commands: Vec::new(),
        outcome: AuditOutcome::Ok,
        plan_id: None,
    };
    log.log(&event).expect("log");

    let raw = std::fs::read_to_string(&path).expect("leer audit");
    let line: Value = serde_json::from_str(raw.trim()).expect("UNA línea JSON");
    assert_eq!(line["tool"], "token_create");
    assert_eq!(line["arguments"]["group"], "Normal");
    assert_eq!(line["arguments"]["kind"], "server");
    assert_eq!(line["arguments"]["description"], "[mcp-test] key");
    assert!(
        !raw.contains(&out.token),
        "el valor del token JAMÁS aparece en la línea: {raw}"
    );
}

/// MINOR-8: los argumentos de auditoría de `perm_set` llevan los nombres
/// NORMALIZADOS (U+0332 fuera) con el conteo íntegro, ACOTADOS a los
/// primeros 100 con el marcador `"… (+N more)"` cuando el lote es mayor.
#[test]
fn auditoria_perm_set_trae_nombres_normalizados_y_acotados() {
    let target = PermTargetArg::ServerGroup {
        group: "10".to_owned(),
    };

    // Lote pequeño: TODOS los nombres, normalizados (el U+0332 se quita).
    let out = perm_set_audit_arguments(
        &target,
        &[
            perm("b_channel_create_temporary", 1),
            perm("b_channel\u{332}_create_temporary", 1),
        ],
    );
    assert_eq!(out["count"], 2);
    assert_eq!(out["target"]["server_group"]["group"], "10");
    let names = out["names"].as_array().expect("names");
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names
            .iter()
            .all(|n| n == &Value::from("b_channel_create_temporary")),
        "normalizados: {names:?}"
    );

    // Lote > 100: primeros 100 + marcador; count íntegro.
    let lote: Vec<PermEntryArg> = (0..105)
        .map(|i| perm(&format!("b_channel_create_temporary{i}"), 1))
        .collect();
    let out = perm_set_audit_arguments(&target, &lote);
    assert_eq!(out["count"], 105, "el conteo NO se recorta");
    let names = out["names"].as_array().expect("names");
    assert_eq!(names.len(), 101, "100 + marcador: {names:?}");
    assert_eq!(names[0], "b_channel_create_temporary0");
    assert_eq!(names[99], "b_channel_create_temporary99");
    assert_eq!(names[100], "… (+5 more)");
}

// ===========================================================================
// (c) RMCP IN-PROCESS — errores de argumentos SIN conexión
// ===========================================================================

/// Directorio temporal único, borrado al soltarlo.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("el reloj avanza")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bot-edicion-changes-core-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("crear directorio temporal");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Data dir con un perfil `local` (host teaspeak: aquí NUNCA se conecta —
/// las tools fallan en los chequeos PRE-conexión).
fn data_dir_con_perfil(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    std::fs::write(
        dir.path().join("profiles.toml"),
        "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n",
    )
    .expect("escribir profiles.toml");
    dir
}

/// Arranca el lado servidor de un duplex y devuelve el cliente MCP listo.
async fn cliente_para(server: BotServer) -> RunningService<rmcp::RoleClient, ()> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let service = server.serve(server_transport).await.expect("serve");
        let _ = service.waiting().await;
    });
    ().serve(client_transport).await.expect("cliente MCP")
}

/// Contenido de texto de un resultado de tool.
fn texto_de(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.as_str().to_owned())
        .unwrap_or_default()
}

/// Llama una tool por el cliente MCP con argumentos JSON.
async fn llamar(
    client: &RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> rmcp::model::CallToolResult {
    let arguments = serde_json::from_value(args).expect("argumentos como objeto");
    client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await
        .expect("tools/call responde")
}

/// ¿Es una tool de 5.3 (changes)? (para el filtro del test de descripciones).
fn es_tool_de_cambios(name: &str) -> bool {
    const ESPERADAS: [&str; 15] = [
        "channel_create",
        "channel_edit",
        "channel_move",
        "channel_delete",
        "group_create",
        "group_rename",
        "group_add_client",
        "group_remove_client",
        "channel_group_assign",
        "perm_set",
        "perm_remove",
        "token_create",
        "token_list",
        "token_delete",
        "server_edit",
    ];
    ESPERADAS.contains(&name)
}

/// tools/list expone las 15 tools de 5.3 con descripciones bilingües.
#[tokio::test]
async fn tools_list_contiene_las_tools_de_cambios() {
    let dir = data_dir_con_perfil("tools-list");
    let manager = std::sync::Arc::new(ProfileManager::open(dir.path()).expect("perfiles"));
    let client = cliente_para(BotServer::new("local".to_owned(), manager)).await;

    let tools = client.list_tools(None).await.expect("tools/list");
    let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    for esperada in [
        "channel_create",
        "channel_edit",
        "channel_move",
        "channel_delete",
        "group_create",
        "group_rename",
        "group_add_client",
        "group_remove_client",
        "channel_group_assign",
        "perm_set",
        "perm_remove",
        "token_create",
        "token_list",
        "token_delete",
        "server_edit",
    ] {
        assert!(
            names.contains(&esperada.to_owned()),
            "falta '{esperada}': {names:?}"
        );
    }
    // plan_apply se retiró junto al flujo de confirmación.
    assert!(
        !names.contains(&"plan_apply".to_owned()),
        "plan_apply ya NO existe: {names:?}"
    );

    // Descripciones bilingües (EN + ES) en TODAS las de 5.3.
    for tool in &tools.tools {
        if es_tool_de_cambios(tool.name.as_ref()) {
            let descripcion = tool.description.as_deref().unwrap_or_default();
            assert!(
                descripcion.contains("English") && descripcion.contains("Español"),
                "'{}' debe ser bilingüe: {descripcion:?}",
                tool.name
            );
        }
    }
    // token_list anuncia que MUESTRA los valores de las keys.
    let token_list = tools
        .tools
        .iter()
        .find(|t| t.name == "token_list")
        .expect("token_list");
    assert!(
        token_list
            .description
            .as_deref()
            .is_some_and(|d| d.contains("token values")),
        "descripción: {:?}",
        token_list.description
    );

    client.cancel().await.expect("cancelar");
}

/// Errores de argumentos ANTES de conectar: referencia de canal vacía →
/// resultado de tool visible (is_error), sin tocar la red.
#[tokio::test]
async fn channel_delete_con_canal_vacio_es_error_visible_sin_conexion() {
    let dir = data_dir_con_perfil("arg-vacio");
    let manager = std::sync::Arc::new(ProfileManager::open(dir.path()).expect("perfiles"));
    let client = cliente_para(BotServer::new("local".to_owned(), manager)).await;

    let result = llamar(
        &client,
        "channel_delete",
        json!({ "channel": "   ", "force": false }),
    )
    .await;
    let raw = texto_de(&result);
    assert_eq!(result.is_error, Some(true), "raw: {raw}");
    assert!(
        raw.contains("empty channel reference"),
        "el mensaje llega al modelo: {raw}"
    );
    assert!(raw.contains("Spanish"), "bilingüe: {raw}");

    client.cancel().await.expect("cancelar");
}

/// `token_create` con kind "channel" se rechaza PRE-conexión con el mensaje
/// bilingüe (resultado visible).
#[tokio::test]
async fn token_create_kind_canal_es_error_visible_sin_conexion() {
    let dir = data_dir_con_perfil("kind-canal");
    let manager = std::sync::Arc::new(ProfileManager::open(dir.path()).expect("perfiles"));
    let client = cliente_para(BotServer::new("local".to_owned(), manager)).await;

    let result = llamar(
        &client,
        "token_create",
        json!({ "kind": "channel", "group": "9", "description": "x" }),
    )
    .await;
    let raw = texto_de(&result);
    assert_eq!(result.is_error, Some(true), "raw: {raw}");
    assert!(raw.contains("only supports kind=\"server\""), "raw: {raw}");

    client.cancel().await.expect("cancelar");
}

/// Una tool INEXISTENTE (plan_apply, retirada) → error de protocolo
/// "tool not found" de rmcp (la tool ya no está en el router), sin conexión.
#[tokio::test]
async fn plan_apply_ya_no_existe() {
    let dir = data_dir_con_perfil("sin-plan-apply");
    let manager = std::sync::Arc::new(ProfileManager::open(dir.path()).expect("perfiles"));
    let client = cliente_para(BotServer::new("local".to_owned(), manager)).await;

    let arguments = serde_json::from_value(json!({
        "plan_id": "abcdef01",
        "confirm_token": "x".repeat(64),
    }))
    .expect("argumentos como objeto");
    let err = client
        .call_tool(CallToolRequestParams::new("plan_apply".to_owned()).with_arguments(arguments))
        .await
        .expect_err("la tool ya no existe");
    let raw = err.to_string();
    assert!(
        raw.contains("tool not found"),
        "el error nombra la tool inexistente: {raw}"
    );

    client.cancel().await.expect("cancelar");
}
