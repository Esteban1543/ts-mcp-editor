//! Tests EN VIVO del actor de conexión contra el fixture local (tarea 1.3).
//!
//! Requiere el servicio `teaspeak` de `compose.dev.yaml` corriendo en
//! `teaspeak:9987` UDP (TeaSpeak 1.5.6). Ejecutar DENTRO del contenedor dev:
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm dev \
//!   cargo test -p bed-conn --features live -- --test-threads=1
//! ```
//!
//! Disciplina del arnés (plan §6):
//! * Solo LECTURAS: `version`, `permissionlist` (ambas permitidas a un
//!   invitado en el fixture, evidencia de esta tarea) y `servergrouplist`
//!   como lectura que el server RECHAZA al invitado (2568 + failed_permid:
//!   verifica el veredicto desde la línea `error` cruda). Ninguna escritura
//!   al servidor (conectar como invitado crea la fila de cliente en la DB
//!   del server, inevitable al probar un cliente real).
//! * Identidades FRESCAS creadas con `tsclientlib::Identity::create()` en
//!   memoria: NUNCA la identidad admin de `./.data/phase0/` ni archivos.
//! * Nicknames con prefijo `[mcp-test]` (G5/D9).
//! * `--test-threads=1` porque todos comparten el mismo fixture.
//!
//! # El rechazo id=530 del fixture (hallazgo de esta tarea, ver el reporte)
//!
//! Tras varias conexiones rápidas desde una IP, TeaSpeak 1.5.6 responde el
//! handshake con `error id=530` = `client_join_rate_limit_reached`
//! ("client has reached his join attempt limit", tabla de errores del propio
//! binario del fixture). Ese id NO está en el `Errors.csv` del fork, así que
//! la línea no se puede parsear tipada y llega ENMASCARADA como
//! `ConnectFailed [InitserverTimeout]` (5 s). Consecuencias:
//!
//! * el fallback de Auto puede entregar una conexión en modo `Ts3`;
//! * los tests reintentan con pausa (helper [`connect_guest_retry`]) hasta
//!   que la ventana de rate del server se despeja.
//!
//! El remedio de fondo (añadir 530 al `Errors.csv`, parche futuro) es del
//! `vendor/` y se reporta al orquestador; no se toca aquí.
#![cfg(feature = "live")]

use std::time::{Duration, Instant};

use bed_conn::codec::CommandBuilder;
use bed_conn::connection::{BedConnection, ClientMode, ConnState, ConnectParams};
use bed_conn::error::TsError;
use tsclientlib::Identity;

/// Dirección del fixture (servicio `teaspeak` de compose.dev.yaml).
const ADDRESS: &str = "teaspeak:9987";

/// Plazo holgado para el handshake + burst (incluye la posible subida de
/// nivel de la identidad fresca).
const READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Pausa entre reintentos de conexión (ventana del join rate limit del
/// fixture, id=530).
const RETRY_PAUSE: Duration = Duration::from_secs(5);

/// Reintentos de conexión antes de declarar el fallo del test.
const RETRY_ATTEMPTS: usize = 6;

/// Parámetros de invitado: identidad fresca en memoria y nickname `[mcp-test]`.
fn guest(nickname: &str, command_timeout: Duration) -> ConnectParams {
    ConnectParams::new(ADDRESS, nickname, Identity::create()).command_timeout(command_timeout)
}

/// Conecta como invitado con reintentos: el fixture rechaza conexiones
/// seguidas desde una IP con `error id=530` (join attempt limit) que el
/// fork solo puede reportar como `InitserverTimeout` (ver docs del módulo).
/// Con `expected = Some(mode)` se reintenta también si el fallback de Auto
/// entregara otro modo, para que la evidencia de modo sea determinista.
async fn connect_guest_retry(
    nickname: &str,
    command_timeout: Duration,
    expected: Option<ClientMode>,
) -> BedConnection {
    let mut last = String::from("sin intentos");
    for attempt in 1..=RETRY_ATTEMPTS {
        match BedConnection::connect(guest(nickname, command_timeout)).await {
            Ok(con) => match expected {
                Some(want) if con.client_mode_used() != want => {
                    // El 530 enmascarado hizo caer el Auto al otro modo:
                    // se cierra y se espera la ventana antes de reintentar.
                    last = format!("modo {:?} (se esperaba {want:?})", con.client_mode_used());
                    let _ = con.disconnect().await;
                }
                _ => return con,
            },
            Err(e) => last = e.to_string(),
        }
        if attempt < RETRY_ATTEMPTS {
            tokio::time::sleep(RETRY_PAUSE).await;
        }
    }
    panic!("connect de {nickname} no logró {expected:?} tras {RETRY_ATTEMPTS} intentos: {last}");
}

/// Modo Auto contra el fixture TeaSpeak: debe ganar `Teaspeak` (el server
/// acepta el handshake TeaClient, parches 0003/0004). Las lecturas básicas
/// responden por la línea `error` cruda: Ok para `permissionlist`/`version`
/// y el 2568 con `failed_permid` exacto para la lectura que el invitado no
/// puede (`servergrouplist`).
#[tokio::test]
async fn auto_mode_conecta_como_teaspeak_y_lee() {
    let con = connect_guest_retry(
        "[mcp-test] conn-test",
        READ_TIMEOUT,
        Some(ClientMode::Teaspeak),
    )
    .await;

    // Auto → TeaSpeak gana en el fixture (sin fallback necesario; el helper
    // reintenta si el 530 del fixture hizo caer al otro modo).
    assert_eq!(con.client_mode_used(), ClientMode::Teaspeak);
    assert_eq!(con.state(), ConnState::Connected);

    // Los resultados se recogen ANTES de desconectar: si un assert falla, la
    // conexión ya está cerrada y el siguiente test no hereda un clon vivo.
    let permissions = con.exec(&CommandBuilder::new("permissionlist")).await;
    let version = con.exec(&CommandBuilder::new("version")).await;
    let groups = con.exec(&CommandBuilder::new("servergrouplist")).await;
    con.disconnect().await.expect("disconnect limpio");
    // Tras disconnect: la tarea terminó (estado Closed).
    assert_eq!(con.state(), ConnState::Closed);

    // Lectura 1: permissionlist → partes no vacías (el catálogo completo del
    // fixture: ~385 entradas en esta ejecución).
    let permissions = permissions.expect("permissionlist debe responder ok");
    assert!(
        !permissions.is_empty(),
        "permissionlist trae el catálogo de permisos"
    );
    assert!(
        permissions.iter().any(|p| p.get("permname").is_some()),
        "las partes traen permname (respuesta notifypermissionlist)"
    );

    // Lectura 2: version → campos del fixture (version_response.txt:
    // version=1.5.6 build=1622030009 platform=Linux, línea sin nombre).
    let version = version.expect("version debe responder ok");
    let server_version = version
        .iter()
        .find_map(|p| p.get("version"))
        .expect("campo version en la respuesta")
        .to_owned();
    assert!(
        server_version.starts_with("1.5"),
        "versión del fixture TeaSpeak 1.5.x, llegó {server_version:?}"
    );
    assert!(version.iter().any(|p| p.get("platform").is_some()));

    // Lectura 3 (negativa, invitado): servergrouplist → 2568 con
    // failed_permid=167 exacto, construido desde la LÍNEA error cruda (el
    // error tipado de la librería no conserva el permid… y aquí sí llega).
    let err = groups.expect_err("servergrouplist debe fallar al invitado");
    assert!(
        matches!(
            err,
            TsError::InsufficientPermissions {
                failed_permid: Some(167),
                ..
            }
        ),
        "2568 con failed_permid=167 (veredicto crudo), llegó {err:?}"
    );
}

/// Plazo de comando agotado: `command_timeout = 1ms` con `permissionlist`
/// (respuesta grande, multi-paquete) → [`TsError::Timeout`] SIN cuelgue.
#[tokio::test]
async fn command_timeout_falla_rapido() {
    let con = connect_guest_retry("[mcp-test] conn-timeout", Duration::from_millis(1), None).await;

    let start = Instant::now();
    // permissionlist (~35 KB, decenas de paquetes) no cabe en 1 ms: agota el
    // plazo. Reintentos defensivos por si un intento respondiera antes.
    let mut saw_timeout = false;
    for _ in 0..3 {
        if let Err(TsError::Timeout) = con.exec(&CommandBuilder::new("permissionlist")).await {
            saw_timeout = true;
            break;
        }
    }
    let version = con.exec(&CommandBuilder::new("version")).await;
    con.disconnect().await.expect("disconnect");

    assert!(saw_timeout, "al menos un exec debe agotar el plazo de 1 ms");
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "fallo rápido, sin cuelgue ({} ms)",
        start.elapsed().as_millis()
    );
    // La conexión sigue viva tras el timeout (el comando huérfano no la
    // mata: la respuesta tardía se descarta por return_code).
    assert!(
        version.is_ok(),
        "exec posterior al timeout debe funcionar (la conexión sigue viva)"
    );
}

/// 3 ciclos secuenciales connect → exec → disconnect (el camino de la
/// maquinaria de conexión) + un ciclo extra reutilizando EL MISMO objeto
/// params (misma identidad, reconexión externa). Con cierre limpio la
/// reconexión inmediata es aceptada por el fixture (sin 521 de clones).
#[tokio::test]
async fn tres_ciclos_connect_exec_disconnect() {
    for cycle in 1..=3 {
        let con =
            connect_guest_retry(&format!("[mcp-test] conn-c{cycle}"), READ_TIMEOUT, None).await;
        let version = con.exec(&CommandBuilder::new("version")).await;
        con.disconnect().await.expect("disconnect");
        assert_eq!(con.state(), ConnState::Closed);
        let version = version.expect("version en el ciclo");
        assert!(version.iter().any(|p| p.get("version").is_some()));
    }

    // Mismo objeto params para dos conexiones seguidas (clonado para la
    // primera: connect consume el valor). Se reintenta si el 530 del fixture
    // rechaza la primera tentativa.
    let params = guest("[mcp-test] conn-same", READ_TIMEOUT);
    let first = connect_with_retry(params.clone()).await;
    let first_version = first.exec(&CommandBuilder::new("version")).await;
    first.disconnect().await.expect("disconnect 1");
    assert!(first_version.is_ok());

    // Asentamiento del conteo de clones por uid (la MISMA identidad
    // reconecta: el server cuenta al recién desconectado un instante).
    tokio::time::sleep(Duration::from_secs(2)).await;
    let second = connect_with_retry(params).await;
    let second_version = second.exec(&CommandBuilder::new("version")).await;
    second.disconnect().await.expect("disconnect 2");
    assert!(
        second_version.is_ok(),
        "la reconexión con el mismo params debe leer"
    );
}

/// `connect` directo con reintentos para params ya construidos (el 530 del
/// fixture puede rechazar tentativas seguidas; el modo es el que salga).
async fn connect_with_retry(params: ConnectParams) -> BedConnection {
    let mut last = String::from("sin intentos");
    for attempt in 1..=RETRY_ATTEMPTS {
        match BedConnection::connect(params.clone()).await {
            Ok(con) => return con,
            Err(e) => last = e.to_string(),
        }
        if attempt < RETRY_ATTEMPTS {
            tokio::time::sleep(RETRY_PAUSE).await;
        }
    }
    panic!("connect no logró conexión tras {RETRY_ATTEMPTS} intentos: {last}");
}

/// `subscribe()`: el suscriptor recibe notificaciones s2c parseadas como
/// `ParsedCommand` (aquí, la respuesta notify* de un exec propio; las
/// notificaciones de otros clientes también llegarían).
#[tokio::test]
async fn subscribe_recibe_notificaciones_parseadas() {
    let con = connect_guest_retry("[mcp-test] conn-sub", READ_TIMEOUT, None).await;

    let mut notifications = con.subscribe();
    let permissions = con.exec(&CommandBuilder::new("permissionlist")).await;
    let notification = tokio::time::timeout(Duration::from_secs(10), notifications.recv()).await;
    con.disconnect().await.expect("disconnect");
    assert!(permissions.is_ok(), "permissionlist debe responder ok");

    let notification = notification
        .expect("una notificación dentro del plazo")
        .expect("el canal de notificaciones sigue vivo");
    assert!(
        notification.name.starts_with("notify"),
        "es una notificación s2c parseada, llegó {:?}",
        notification.name
    );
    assert!(
        !notification.parts.is_empty(),
        "la notificación trae partes"
    );
    // Parseada por el códec: los valores ya están desescapados (los permnames
    // y descripciones con espacios llegan enteros, sin \s).
    if let Some(name) = notification.parts.iter().find_map(|p| p.get("permname")) {
        assert!(!name.contains("\\s"), "valor desescapado: {name:?}");
    }
}
