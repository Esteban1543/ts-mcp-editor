//! Tests OFFLINE del ciclo de vida (tarea 5.7): IN-PROCESS o proceso hijo,
//! SIN fixture y sin red.
//!
//! * `graceful_shutdown` sobre un `ProfileManager` SIN conexiones: reporte
//!   vacío y rápido (nada que cerrar — camino unitario del cierre).
//! * `serve --stdio` en proceso hijo con un data dir que lleva un
//!   `probes_state.json` HUÉRFANO de un run anterior: el gestor de probes
//!   jamás se crea (conexión perezosa D8) así que el barrido no corre, pero
//!   el proceso debe salir con código 0 en menos de 5 s (fija el
//!   presupuesto total del cierre).
//! * La fábrica perezosa del gestor de probes
//!   ([`bot_edicion::server::SweepOnceFactory`]): la PRIMERA adquisición
//!   reclama el barrido inicial de huérfanas y construye el gestor UNA sola
//!   vez; TODA reutilización (o adquisición concurrente) no vuelve a
//!   reclamar ni a construir.
//!
//! 0.3.0 (perfil dinámico + resettable + inactividad):
//!
//! * `serve` ya NO erra sin perfiles ni con varios (arranca con
//!   `current = None`; en proceso hijo, con SIGTERM limpio); `--profile X`
//!   inexistente SÍ erra como siempre.
//! * `current_connected` sin perfil actual falla con la guía que menciona
//!   `server_connect`; `disconnect_current` sin conexión → `Ok(None)`.
//! * Guard de actividad RAII: `in_flight` sube/baja con el Drop.
//! * `upsert_profile` persiste en `profiles.toml` y aparece en
//!   `profile_names`.
//! * Watcher de inactividad en tiempo real: sin perfil conectado no hace
//!   nada y sigue vivo; con `idle = 0` queda dormido. La desconexión REAL
//!   con conexión viva (y la reconexión tras ella) es cobertura live de la
//!   ola 2/4: offline no se puede construir un `ConnectedProfile` (exige
//!   servidor) y NO se inventan fakes de `BedConnection`. (El reloj
//!   pausado `start_paused` exigiría la feature `test-util` de tokio,
//!   fuera del alcance de este archivo; el camino del temporizador usa
//!   `tokio::time::Instant` en todo caso, listo para cuando esté.)
//!
//! El caso de cierre CON conexión EDITOR y barrido real de huérfanas es
//! live-only (exige servidor); el orden sweep→disconnect y el presupuesto
//! quedan fijados por diseño y por los tests offline.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bot_edicion::profiles::{ClientMode, Profile};
use bot_edicion::server::{ProfileManager, ShutdownReport, SweepOnceFactory, graceful_shutdown};

/// Presupuesto del cierre que los tests fijan (mismo valor que el producto).
const BUDGET: Duration = Duration::from_secs(5);

/// Directorio temporal único, borrado al soltarlo.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("el reloj avanza")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bot-edicion-lifecycle-{tag}-{}-{nanos}",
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

/// Data dir con un perfil `local` (host teaspeak: NUNCA se conecta aquí).
fn data_dir_con_perfil(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    std::fs::write(
        dir.path().join("profiles.toml"),
        "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n",
    )
    .expect("escribir profiles.toml");
    dir
}

/// Data dir VACÍO (sin `profiles.toml`): el arranque de 0.3.0 con
/// `current = None`.
fn data_dir_vacio(tag: &str) -> TempDir {
    TempDir::new(tag)
}

/// Data dir con DOS perfiles (`local` y `otro`): sin `--profile`, el
/// arranque de 0.3.0 también sigue con `current = None`.
fn data_dir_con_dos_perfiles(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    std::fs::write(
        dir.path().join("profiles.toml"),
        "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n\n\
         [profiles.otro]\nhost = \"teaspeak\"\nport = 9987\n",
    )
    .expect("escribir profiles.toml");
    dir
}

/// Perfil válido para `upsert_profile` (los campos del modelo, 1.5).
fn perfil_valido() -> Profile {
    Profile {
        host: "teaspeak".to_owned(),
        port: 9987,
        client_mode: ClientMode::Auto,
        nickname_prefix: "Bot Edicion".to_owned(),
        rate_limit_cmds_per_sec: 4,
        probe_concurrency: 3,
        protected_server_groups: vec![6],
    }
}

/// Ídem, más un `probes_state.json` HUÉRFANO del perfil `local`: una probe
/// de un run anterior (panic/crash) con cldbid y canal seguidos. Si el
/// gestor de probes llegara a crearse, el barrido intentaría limpiar ESTA
/// entrada contra `teaspeak:9987` (estos tests exigen que NO se cree).
fn data_dir_con_perfil_y_probes_stale(tag: &str) -> TempDir {
    let dir = data_dir_con_perfil(tag);
    let state_path = dir
        .path()
        .join("profiles")
        .join("local")
        .join("probes_state.json");
    std::fs::create_dir_all(state_path.parent().expect("padre del estado"))
        .expect("crear profiles/local");
    std::fs::write(
        &state_path,
        r#"{
  "probes": [
    {
      "uid": "c3RhbGUtdWlkLXJ1bi1hbnRlcmlvci1wYW5pYw==",
      "nickname": "Bot Edicion (TESTER-stale)",
      "cldbid": 1234,
      "created_channels": [77],
      "spawned_at": 1600000000
    }
  ]
}"#,
    )
    .expect("escribir probes_state.json huérfano");
    dir
}

// ---------------------------------------------------------------------------
// graceful_shutdown: sin conexiones = nada que hacer, rápido
// ---------------------------------------------------------------------------

/// El camino unitario del cierre: sin ConnectedProfile (conexión perezosa
/// jamás disparada), la secuencia es un no-op que vuelve rápido y sin
/// agotar el presupuesto.
#[tokio::test]
async fn graceful_shutdown_sin_conexiones_no_hace_nada_y_es_rapido() {
    let dir = data_dir_con_perfil("shutdown-sin-conexiones");
    let manager = ProfileManager::open(dir.path()).expect("abrir perfiles");

    let inicio = Instant::now();
    let report = graceful_shutdown(&manager, BUDGET).await;

    assert_eq!(
        report,
        ShutdownReport::default(),
        "sin conexiones: reporte vacío (nada barrido, nada desconectado)"
    );
    assert!(
        inicio.elapsed() < Duration::from_millis(500),
        "sin nada que cerrar debe volver rápido: {:?}",
        inicio.elapsed()
    );
}

// ---------------------------------------------------------------------------
// SIGTERM en proceso hijo con probes_state.json huérfano: exit 0 < 5 s
// ---------------------------------------------------------------------------

/// `serve --stdio` con data dir + probes_state.json huérfano: SIGTERM a los
/// ~600 ms y el proceso debe salir con código 0 en MENOS de 5 s. El barrido
/// de huérfanas NO corre (el gestor jamás se creó: conexión perezosa D8) —
/// este test fija que el cierre sigue limpio y DENTRO del presupuesto aun
/// con estado de probes acumulado de un run anterior.
#[test]
fn serve_stdio_sigterm_con_probes_stale_sale_0_en_menos_de_5s() {
    let dir = data_dir_con_perfil_y_probes_stale("sigterm-stale");

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_bot-edicion"))
        .args(["serve", "--stdio"])
        .env("BOT_EDICION_DATA_DIR", dir.path())
        // stdin PIPED y sin escribir: el hijo espera el initialize del
        // cliente MCP sin EOF (un MCP real escribiría ahí).
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn bot-edicion serve --stdio");

    // Espera mínima de arranque (el hijo no recibe stdin: espera initialize).
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "el servidor debe seguir vivo tras el arranque"
    );

    let inicio = Instant::now();
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("kill -TERM {}", child.id()))
        .status()
        .expect("ejecutar kill");
    assert!(status.success(), "no se pudo enviar SIGTERM");

    let exit = loop {
        if let Some(exit) = child.try_wait().expect("try_wait tras SIGTERM") {
            break exit;
        }
        assert!(
            inicio.elapsed() < BUDGET,
            "serve --stdio no salió en 5 s tras SIGTERM (t={:?})",
            inicio.elapsed()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        exit.success(),
        "SIGTERM debe producir exit 0 (código: {:?})",
        exit.code()
    );
    assert!(
        inicio.elapsed() < BUDGET,
        "el cierre debe respetar el presupuesto de 5 s: t={:?}",
        inicio.elapsed()
    );
}

// ---------------------------------------------------------------------------
// Fábrica perezosa del gestor de probes: barrido inicial UNA sola vez
// ---------------------------------------------------------------------------

/// Gestor de prueba (la fábrica es genérica): cuenta construcciones vía un
/// Arc compartido por el llamador; el Arc interno permite `ptr_eq`.
#[derive(Clone)]
struct GestorPrueba(Arc<AtomicUsize>);

/// La primera adquisición reclama el barrido inicial (`first == true`) y
/// construye el gestor UNA vez; la reutilización no re-construye ni
/// re-reclama; `created()` no construye nada (sin gestor → `None`).
#[tokio::test]
async fn fabrica_barre_una_sola_vez_y_reutiliza_el_gestor() {
    let builds = Arc::new(AtomicUsize::new(0));
    let factory = SweepOnceFactory::<GestorPrueba>::new();

    // `created` sobre una fábrica virgen: None, SIN construir (el cierre 5.7
    // jamás fuerza la creación perezosa).
    assert!(
        factory.created().is_none(),
        "sin gestor antes de la primera adquisición"
    );
    assert_eq!(builds.load(Ordering::SeqCst), 0, "`created` no construye");

    // Primera adquisición: construye UNA vez y reclama el barrido inicial.
    let (primero, primera) = factory.get_or_create(|| {
        builds.fetch_add(1, Ordering::SeqCst);
        GestorPrueba(Arc::new(AtomicUsize::new(0)))
    });
    assert!(primera, "la primera adquisición reclama el barrido inicial");
    assert_eq!(builds.load(Ordering::SeqCst), 1, "un solo build");
    assert!(factory.created().is_some());

    // Reutilización: el mismo gestor, sin re-build ni re-reclamo.
    let (segundo, segunda) = factory.get_or_create(|| {
        builds.fetch_add(1, Ordering::SeqCst);
        GestorPrueba(Arc::new(AtomicUsize::new(0)))
    });
    assert!(
        !segunda,
        "la reutilización NO vuelve a reclamar el barrido inicial"
    );
    assert!(Arc::ptr_eq(&primero.0, &segundo.0), "mismo gestor");
    assert_eq!(builds.load(Ordering::SeqCst), 1, "sigue un solo build");
}

/// Adquisiciones concurrentes: aunque todas lleguen a la vez, exactamente
/// UNA recibe `first == true` (una sola barrida inicial) y el gestor se
/// construye UNA sola vez.
#[tokio::test]
async fn fabrica_concurrente_reclama_el_barrido_exactamente_una_vez() {
    let builds = Arc::new(AtomicUsize::new(0));
    let factory = Arc::new(SweepOnceFactory::<GestorPrueba>::new());

    let mut handles = Vec::new();
    for _ in 0..8 {
        let factory = Arc::clone(&factory);
        let builds = Arc::clone(&builds);
        handles.push(tokio::spawn(async move {
            let (_, first) = factory.get_or_create(|| {
                builds.fetch_add(1, Ordering::SeqCst);
                GestorPrueba(Arc::new(AtomicUsize::new(0)))
            });
            first
        }));
    }

    let mut reclamados = 0usize;
    for handle in handles {
        if handle.await.expect("join de la adquisición") {
            reclamados += 1;
        }
    }
    assert_eq!(
        reclamados, 1,
        "exactamente UNA adquisición reclama el barrido inicial"
    );
    assert_eq!(
        builds.load(Ordering::SeqCst),
        1,
        "el gestor se construye UNA sola vez"
    );
}

// ---------------------------------------------------------------------------
// 0.3.0: perfil actual dinámico (arranque sin perfiles, current_connected)
// ---------------------------------------------------------------------------

/// Semántica 0.3.0 de `default_profile`: sin perfiles o con varios (sin
/// `--profile`) → `Ok(None)` (el servidor ARRANCA IGUAL); con uno → ése;
/// con `--profile` inexistente → error como siempre.
#[test]
fn default_profile_sin_perfiles_o_ambiguo_da_none() {
    let vacio = data_dir_vacio("default-profile-vacio");
    let manager = ProfileManager::open(vacio.path()).expect("abrir perfiles vacíos");
    assert!(
        manager
            .default_profile(None)
            .expect("sin perfiles: Ok")
            .is_none(),
        "0 perfiles: Ok(None) — serve ya NO erra"
    );
    assert_eq!(manager.current(), None, "sin perfiles: current None");

    let uno = data_dir_con_perfil("default-profile-uno");
    let manager = ProfileManager::open(uno.path()).expect("abrir perfiles");
    assert_eq!(
        manager.default_profile(None).expect("un perfil: Ok"),
        Some("local".to_owned()),
        "un único perfil se elige solo"
    );

    let dos = data_dir_con_dos_perfiles("default-profile-dos");
    let manager = ProfileManager::open(dos.path()).expect("abrir perfiles");
    assert!(
        manager.default_profile(None).expect("varios: Ok").is_none(),
        "varios perfiles sin --profile: Ok(None) — antes erraba"
    );
    assert!(
        manager
            .default_profile(Some("nope"))
            .expect_err("--profile inexistente debe errar como hoy")
            .to_string()
            .contains("no existe"),
        "error claro de perfil inexistente"
    );
}

/// `current_connected` SIN perfil actual falla con el mensaje accionable
/// bilingüe que menciona `server_connect` (es lo que verá la IA desde
/// cualquier tool sin conexión).
#[tokio::test]
async fn current_connected_sin_perfil_actual_menciona_server_connect() {
    let vacio = data_dir_vacio("current-connected-none");
    let manager = Arc::new(ProfileManager::open(vacio.path()).expect("abrir perfiles"));

    let error = match manager.current_connected().await {
        Err(error) => error,
        Ok(_) => panic!("sin perfil actual, current_connected debe fallar"),
    };
    let mensaje = error.to_string();
    assert!(
        mensaje.contains("server_connect"),
        "la guía menciona server_connect: {mensaje}"
    );
    assert!(
        mensaje.contains("no hay servidor conectado"),
        "bilingüe (parte ES): {mensaje}"
    );

    // Con un perfil SELECCIONADO pero nunca conectado la celda está vacía:
    // `disconnect_current` no tiene nada que hacer → Ok(None).
    manager.set_current(Some("local".to_owned()));
    let reporte = manager
        .disconnect_current("prueba sin conexión")
        .await
        .expect("sin conexión: Ok");
    assert_eq!(reporte, None, "nada conectado: nada que desconectar");
}

/// `disconnect_current` sin perfil actual → `Ok(None)` (camino del watcher
/// contra un proceso que nunca conectó). La desconexión REAL con conexión
/// viva es cobertura live de la ola 2/4 (offline no hay `ConnectedProfile`).
#[tokio::test]
async fn disconnect_current_sin_perfil_actual_da_none() {
    let uno = data_dir_con_perfil("disconnect-sin-current");
    let manager = Arc::new(ProfileManager::open(uno.path()).expect("abrir perfiles"));
    let reporte = manager
        .disconnect_current("no hubo conexión alguna")
        .await
        .expect("sin current: Ok");
    assert_eq!(reporte, None);
    assert_eq!(manager.current(), None, "no se inventa un current");
}

/// Guard de actividad RAII: `begin_activity` sube `in_flight` y el Drop lo
/// baja; los guards no son Clone (cada actividad tiene UN dueño).
#[tokio::test]
async fn begin_activity_sube_in_flight_y_el_drop_lo_baja() {
    let uno = data_dir_con_perfil("activity-guard");
    let manager = Arc::new(ProfileManager::open(uno.path()).expect("abrir perfiles"));
    assert_eq!(manager.in_flight(), 0, "sin actividad al arrancar");

    let guard1 = manager.begin_activity();
    assert_eq!(manager.in_flight(), 1, "una actividad en curso");
    {
        let guard2 = manager.begin_activity();
        assert_eq!(manager.in_flight(), 2, "dos actividades solapadas");
        drop(guard2);
    }
    assert_eq!(manager.in_flight(), 1, "el Drop interno baja el contador");
    drop(guard1);
    assert_eq!(manager.in_flight(), 0, "sin guards: contador a cero");
}

/// Watcher de inactividad con idle de 1 s (tiempo REAL): esperar más que
/// el idle sin perfil conectado NO desconecta nada (no hay nada que
/// desconectar) y el watcher SIGUE VIVO (re-arma el plazo). La desconexión
/// real con conexión viva (y la reconexión tras ella) es cobertura live de
/// la ola 2/4.
///
/// Nota: `#[tokio::test(start_paused = true)]` exigiría la feature
/// `test-util` de tokio (NO activada en dev-dependencies, y este archivo no
/// toca Cargo.toml); TODO el camino del temporizador usa
/// `tokio::time::Instant` igualmente, así que el paso a reloj pausado es
/// directo en cuanto la feature esté disponible.
#[tokio::test]
async fn watcher_sin_perfil_conectado_no_hace_nada_y_sigue_vivo() {
    let uno = data_dir_con_perfil("watcher-idle-vivo");
    let manager = Arc::new(
        ProfileManager::open(uno.path())
            .expect("abrir perfiles")
            .with_idle_secs(1),
    );
    let watcher = manager.spawn_idle_watcher();

    // Más que el idle (1 s) + margen sobre el paso de re-evaluación (1 s):
    // da tiempo a varios ciclos completos del bucle sin conexión.
    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert!(
        !watcher.is_finished(),
        "el watcher sigue vivo (sin conexión: no hay nada que desconectar)"
    );
    assert_eq!(manager.connect_count(), 0, "el watcher jamás conecta (D8)");
    watcher.abort();
}

/// Con `idle = 0` (desactivado) el watcher no hace NADA: queda dormido
/// para siempre aunque pase el tiempo.
#[tokio::test]
async fn watcher_con_idle_0_queda_dormido() {
    let uno = data_dir_con_perfil("watcher-idle-cero");
    let manager = Arc::new(
        ProfileManager::open(uno.path())
            .expect("abrir perfiles")
            .with_idle_secs(0),
    );
    let watcher = manager.spawn_idle_watcher();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !watcher.is_finished(),
        "idle=0: desactivado, la tarea duerme (abortable en el cierre)"
    );
    watcher.abort();
}

/// `upsert_profile` añade el perfil EN MEMORIA (aparece en
/// `profile_names` y `default_profile` lo ve), lo PERSISTE en
/// `profiles.toml` (un gestor reabierto lo carga) y rechaza nombres
/// inválidos sin tocar el estado.
#[tokio::test]
async fn upsert_profile_persiste_y_aparece_en_profile_names() {
    let vacio = data_dir_vacio("upsert-profile");
    let manager = Arc::new(ProfileManager::open(vacio.path()).expect("abrir perfiles"));
    assert!(manager.profile_names().is_empty());

    manager
        .upsert_profile("servidor-nuevo", perfil_valido())
        .await
        .expect("upsert de un perfil nuevo");
    assert_eq!(manager.profile_names(), vec!["servidor-nuevo".to_owned()]);
    assert_eq!(
        manager.default_profile(None).expect("ahora hay uno"),
        Some("servidor-nuevo".to_owned()),
        "el perfil upserteado se vuelve el único → default_profile lo elige"
    );

    // Persistido: otro gestor (proceso "reinciado") lo carga del TOML.
    let recargado = ProfileManager::open(vacio.path()).expect("reabrir perfiles");
    assert_eq!(recargado.profile_names(), vec!["servidor-nuevo".to_owned()]);
    let guardados = bot_edicion::data::load_profiles(vacio.path()).expect("leer profiles.toml");
    let perfil = guardados
        .get("servidor-nuevo")
        .expect("el perfil persistió en el TOML");
    assert_eq!(perfil.host, "teaspeak");
    assert_eq!(perfil.protected_server_groups, vec![6]);

    // Actualización de uno existente: mismo nombre, host distinto.
    let mut cambiado = perfil_valido();
    cambiado.host = "otro-host".to_owned();
    manager
        .upsert_profile("servidor-nuevo", cambiado)
        .await
        .expect("upsert de actualización");
    let guardados = bot_edicion::data::load_profiles(vacio.path()).expect("releer profiles.toml");
    assert_eq!(
        guardados.get("servidor-nuevo").expect("sigue ahí").host,
        "otro-host",
        "upsert actualiza en caliente"
    );

    // Nombre inválido (componente de ruta): error y SIN cambios.
    assert!(
        manager
            .upsert_profile("../evil", perfil_valido())
            .await
            .is_err(),
        "nombre de perfil inválido rechazado"
    );
    assert_eq!(
        manager.profile_names(),
        vec!["servidor-nuevo".to_owned()],
        "el fallo no altera el mapa vivo"
    );
}

/// MAJOR 2 (review 0.3.0): DOS `upsert_profile` CONCURRENTES de nombres
/// distintos (hilos reales, cada uno con su runtime) no se pisan: el
/// read-modify-write va bajo el cerrojo de persistencia de perfiles
/// (`data::update_profiles`), así que AMBOS perfiles quedan en disco y en
/// el mapa vivo.
#[test]
fn upsert_profile_concurrente_persiste_ambos_perfiles() {
    let vacio = data_dir_vacio("upsert-concurrente");
    let manager = Arc::new(ProfileManager::open(vacio.path()).expect("abrir perfiles"));
    let mut perfil_a = perfil_valido();
    perfil_a.host = "host-a".to_owned();
    let mut perfil_b = perfil_valido();
    perfil_b.host = "host-b".to_owned();

    let manager_a = Arc::clone(&manager);
    let manager_b = Arc::clone(&manager);
    std::thread::scope(|scope| {
        let hilo_a = scope.spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime a")
                .block_on(manager_a.upsert_profile("perfil-a", perfil_a))
                .expect("upsert a");
        });
        let hilo_b = scope.spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime b")
                .block_on(manager_b.upsert_profile("perfil-b", perfil_b))
                .expect("upsert b");
        });
        hilo_a.join().expect("hilo a");
        hilo_b.join().expect("hilo b");
    });

    // Ambos en DISCO (el segundo releyó lo que el primero guardó).
    let guardados = bot_edicion::data::load_profiles(vacio.path()).expect("leer profiles.toml");
    assert_eq!(
        guardados.get("perfil-a").expect("perfil-a en disco").host,
        "host-a"
    );
    assert_eq!(
        guardados.get("perfil-b").expect("perfil-b en disco").host,
        "host-b"
    );
    assert_eq!(
        guardados.profiles.len(),
        2,
        "exactamente los dos perfiles: {:?}",
        guardados.profiles.keys().collect::<Vec<_>>()
    );

    // Ambos en el mapa VIVO (cada upsert recargó lo persistido).
    let mut nombres = manager.profile_names();
    nombres.sort();
    assert_eq!(nombres, vec!["perfil-a".to_owned(), "perfil-b".to_owned()]);
}

// ---------------------------------------------------------------------------
// 0.3.0: `serve` en proceso hijo — sin perfiles arranca igual
// ---------------------------------------------------------------------------

/// `serve --stdio` SIN profiles.toml (0.3.0): el proceso ARRANCA IGUAL
/// (antes erraba: "no hay perfiles"), sigue vivo esperando el initialize y
/// sale 0 limpio con SIGTERM.
#[test]
fn serve_stdio_sin_perfiles_arranca_y_sale_0_con_sigterm() {
    let dir = data_dir_vacio("sigterm-sin-perfiles");

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_bot-edicion"))
        .args(["serve", "--stdio"])
        .env("BOT_EDICION_DATA_DIR", dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn bot-edicion serve --stdio sin perfiles");

    // Espera mínima de arranque: vivo = ya pasó la resolución de perfil.
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "sin perfiles el servidor DEBE arrancar igual (0.3.0)"
    );

    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("kill -TERM {}", child.id()))
        .status()
        .expect("ejecutar kill");
    assert!(status.success(), "no se pudo enviar SIGTERM");

    let inicio = Instant::now();
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("try_wait tras SIGTERM") {
            break exit;
        }
        assert!(
            inicio.elapsed() < BUDGET,
            "serve --stdio no salió en 5 s tras SIGTERM (t={:?})",
            inicio.elapsed()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        exit.success(),
        "SIGTERM con 0 perfiles debe producir exit 0 (código: {:?})",
        exit.code()
    );
}

/// `serve --stdio --profile inexistente`: error como SIEMPRE (el flag
/// explícito sí exige que el perfil exista), el proceso sale con fallo por
/// sí solo enseguida.
#[test]
fn serve_stdio_con_perfil_inexistente_erra_como_hoy() {
    let dir = data_dir_con_perfil("perfil-inexistente");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_bot-edicion"))
        .args(["serve", "--stdio", "--profile", "nope"])
        .env("BOT_EDICION_DATA_DIR", dir.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn serve --profile nope");

    let inicio = Instant::now();
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("try_wait") {
            break exit;
        }
        assert!(
            inicio.elapsed() < Duration::from_secs(10),
            "el error de perfil inexistente debe salir enseguida (t={:?})",
            inicio.elapsed()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        !exit.success(),
        "--profile inexistente debe fallar (código: {:?})",
        exit.code()
    );
}
