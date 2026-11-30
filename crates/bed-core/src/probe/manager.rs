//! [`ProbeManager`] y [`Probe`] (tarea 4.1): ciclo de vida de los probes
//! `Bot Edicion (TESTER-n)`.
//!
//! # Reparto con [`crate::probe::state`]
//!
//! El libro contable (archivo + registro + plan de barrido) es puro y está
//! en `state.rs`; este módulo lo compone con:
//!
//! * la FÁBRICA de conexiones ([`ProbeConnFactory`], inyectable — los tests
//!   de unidad no tocan la red y trabajan sobre el libro; live usa
//!   [`RealConnFactory`]: identidad desechable nueva por intento, hwid
//!   único por intento — default del actor 1.3 —, reintentos por los
//!   530/521 transitorios del server);
//! * la API de admin ([`GuardedApi`]) para asignar grupos (G4) y limpiar.
//!
//! `Probe` NO lleva el genérico `T`: guarda un `Arc<dyn ProbeBridge>`
//! ([`ProbeBridge`], el puente mínimo `guard_config`/`assign_group_member`
//! /`cleanup_probe_data` que el estado compartido del gestor implementa) —
//! el contrato de 4.2/4.3 es `ProbeManager<T: ServerApi>` + `Probe` sin
//! parámetros.
//!
//! # Orden de limpieza (documentado en [`crate::probe`]; idempotente)
//!
//! 1. Desconectar la conexión del probe (slot de clones YA libre — K2).
//! 2. Canales seguidos, hijos primero (profundidad vía `admin.channels()`).
//! 3. Quitar las membresías del probe (`set_server_group_member(sgid,
//!    cldbid, false)`; BEST-EFFORT por grupo): los grupos ASIGNADOS del
//!    registro (`assigned_groups`) MÁS los grupos REALES del cldbid leídos
//!    con la admin (`servergroupsbyclientid` — RED DE SEGURIDAD, F0 0.7).
//!    El server REAL NO arrastra las membresías al borrar la fila de DB
//!    (e2e Fase 7: zombi → `servergroupdel` 4867 sin miembros visibles),
//!    así que esto va SIEMPRE ANTES del paso 4.
//! 4. `clientdbdelete` del cldbid (G4: JAMÁS por nickname; 512/768 de una
//!    limpieza previa = éxito con nota).
//!
//! # Concurrencia
//!
//! `tokio::sync::Semaphore` con `params.concurrency` permits (mínimo 1),
//! adquiridos en `spawn` y liberados al terminar el cleanup (vida de la
//! conexión). Si un `Probe` se suelta sin cleanup, el permit cae con el
//! handle y la entrada queda en registro+archivo para el barrido.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bed_conn::codec::{CommandBuilder, Part};
use bed_conn::connection::{BedConnection, ClientMode, ConnectParams};
use bed_conn::error::TsError;
use bed_conn::identity;

use crate::api::{ApiError, ServerApi};
use crate::guards::{GuardConfig, GuardedApi};
use crate::model::{Channel, GroupKind};

use super::state::{ProbeBookkeeping, ProbeRecord, now_unix_secs};
use super::{ProbeError, ProbeInfo, ProbeParams, SweepReport, check_g4, tester_nickname};

/// Futuro boxed (punta de los métodos dinámicos de la fábrica y del
/// puente). Desde que [`ServerApi`] usa `#[async_trait]` sus futuros son
/// `Send`, así que el alias también lo exige: los caminos de `Probe`/
/// `ProbeManager` se pueden mover a otra tarea (`tokio::spawn`), que es lo
/// que la Fase 5 (handlers del servidor MCP) necesita.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Reintentos de conexión por probe (530 join-rate / 521 clones del server;
/// identidad nueva en CADA intento: no hay ventana de clones por uid). La
/// ventana de clones co-IP del fixture llega a ~31 s (caps K2): 8 intentos
/// con pausas de 5 s la cubren (mismo patrón que 1.3/2.2).
const CONNECT_ATTEMPTS: usize = 8;
/// Pausa entre reintentos de conexión.
const CONNECT_RETRY_PAUSE: Duration = Duration::from_secs(5);

/// Fábrica de conexiones de probe (inyectable): los tests de unidad no
/// construyen conexiones (trabajan sobre el libro contable); los tests live
/// y el producto usan [`RealConnFactory`].
pub trait ProbeConnFactory: Send + Sync {
    /// Conecta un probe con ESE nickname: identidad desechable nueva por
    /// intento y hwid único por intento (default del actor de conexión).
    /// La causa del fallo es la cadena del actor (sin material de identidad).
    /// EN: also returns the connect attempts consumed (perf observation:
    /// the scenario reports the actor's count as `retries`).
    /// ES: devuelve TAMBIÉN los intentos de conexión consumidos
    /// (observación perf: el runner lo reporta como `retries` del caso;
    /// 0 si la conexión falló y no hay stats).
    fn connect(&self, nickname: &str) -> BoxFut<'_, Result<(BedConnection, usize), String>>;
}

/// Fábrica real: `BedConnection::connect` con reintentos y la configuración
/// del perfil ([`ProbeParams`]).
#[derive(Clone)]
pub struct RealConnFactory {
    address: String,
    client_mode: ClientMode,
    rate_limit_cmds_per_sec: u32,
    command_timeout: Duration,
}

impl RealConnFactory {
    #[must_use]
    pub fn new(
        address: impl Into<String>,
        client_mode: ClientMode,
        rate_limit_cmds_per_sec: u32,
        command_timeout: Duration,
    ) -> Self {
        Self {
            address: address.into(),
            client_mode,
            rate_limit_cmds_per_sec,
            command_timeout,
        }
    }
}

impl ProbeConnFactory for RealConnFactory {
    fn connect(&self, nickname: &str) -> BoxFut<'_, Result<(BedConnection, usize), String>> {
        let this = self.clone();
        let nickname = nickname.to_owned();
        Box::pin(async move {
            let mut last = String::from("no attempts");
            for attempt in 1..=CONNECT_ATTEMPTS {
                // D7/D9: la identidad del probe es TEMPORAL y desechable:
                // se crea en cada intento (uid y hwid únicos por intento).
                let params = ConnectParams::new(&this.address, &nickname, identity::create())
                    .client_mode(this.client_mode)
                    .rate_limit_cmds_per_sec(this.rate_limit_cmds_per_sec)
                    .command_timeout(this.command_timeout);
                match BedConnection::connect(params).await {
                    // Intentos consumidos: observación perf (Fase 2 del plan
                    // de rendimiento — el `retries` del caso de escenario).
                    Ok(con) => return Ok((con, attempt)),
                    Err(cause) => last = cause.to_string(),
                }
                tracing::warn!(attempt, "conexión de probe falló; se reintenta");
                if attempt < CONNECT_ATTEMPTS {
                    tokio::time::sleep(CONNECT_RETRY_PAUSE).await;
                }
            }
            Err(last)
        })
    }
}

/// Puente NO genérico entre [`Probe`] y el gestor (implmentado por el
/// estado compartido de `ProbeManager<T>`; `Probe` guarda `Arc<dyn …>`).
pub trait ProbeBridge: Send + Sync + 'static {
    /// Configuración vigente de los guards (el chequeo G4 temprano la
    /// consulta ANTES de tocar la admin).
    fn guard_config(&self) -> GuardConfig;
    /// Añade el cliente (`cldbid` del probe) a un grupo vía la admin
    /// (`set_server_group_member`; la GuardedApi aplica G2/G3/G5) y SIGUE el
    /// grupo en el registro del probe (`assigned_groups`) para que el
    /// cleanup quite la membresía ANTES de `client_db_delete`.
    fn assign_group_member(
        &self,
        probe_uid: &str,
        sgid: u32,
        cldbid: u32,
    ) -> BoxFut<'_, Result<(), ProbeError>>;
    /// Limpieza completa de un probe POR SUS DATOS (G4: nunca por nickname;
    /// `uid`/`nickname` van en propiedad y `cldbid` por valor). El gestor
    /// usa el registro ACTUAL del uid (los canales seguidos pueden haber
    /// crecido desde el spawn).
    fn cleanup_probe_data(
        &self,
        probe_uid: String,
        nickname: String,
        cldbid: u32,
    ) -> BoxFut<'_, Result<(), ProbeError>>;
}

/// Un probe vivo: handle de su conexión + puente hacia el gestor para la
/// limpieza. No lleva genéricos (contrato de 4.2/4.3).
pub struct Probe {
    /// uid base64 de la identidad desechable (clave de limpieza, G4).
    pub uid: String,
    /// Nickname con que entró (`"{prefix} (TESTER-{suffix})"`).
    pub nickname: String,
    /// cldbid en la base de clientes (0 = aún sin resolver).
    pub cldbid: u32,
    /// EN: connect attempts consumed while spawning (perf plan, Fase 2: the
    /// scenario reports it as `retries` of the case).
    /// ES: intentos de conexión consumidos al spawnear (plan de rendimiento,
    /// Fase 2: el caso lo reporta como `retries`). 0 si la conexión falló.
    pub connect_attempts: usize,
    /// Conexión propia del probe (comandos crudos de las acciones 4.2).
    conn: Arc<BedConnection>,
    /// Puerto hacia el gestor (asignación de grupos y cleanup).
    bridge: Arc<dyn ProbeBridge>,
    /// Permit del semáforo de concurrencia: `Some` = conexión viva. `None`
    /// = cleanup completado (repasos → `Ok` inmediato, idempotente).
    slot: Mutex<Option<tokio::sync::OwnedSemaphorePermit>>,
}

impl Probe {
    /// Asigna grupos de server a ESTE probe vía el admin (G4 primero: la
    /// función pura [`check_g4`] rechaza TODO sgid protegido ANTES de tocar
    /// la API; la `GuardedApi` volvería a bloquearlo —G2— si el editor fuera
    /// miembro, pero el gestor lo rechaza antes con [`ProbeError::Guard4`]).
    /// Cada grupo asignado queda SEGUIDO en el registro
    /// (`assigned_groups`) ANTES de tocar el server: el cleanup quitará la
    /// membresía antes del `client_db_delete` (server real: las membresías
    /// NO se arrastran — e2e Fase 7, 4867).
    ///
    /// # Errors
    /// [`ProbeError::Guard4`] (grupo protegido), [`ProbeError::State`] (el
    /// probe aún no tiene cldbid, o el registro/persistencia falló) o
    /// [`ProbeError::Api`] (server/guards).
    pub async fn assign_groups(&self, sgids: &[u32]) -> Result<(), ProbeError> {
        let config = self.bridge.guard_config();
        check_g4(&config, sgids)?;
        if self.cldbid == 0 {
            return Err(ProbeError::State(format!(
                "probe {} never resolved a cldbid; cannot assign groups",
                self.uid
            )));
        }
        for sgid in sgids {
            self.bridge
                .assign_group_member(&self.uid, *sgid, self.cldbid)
                .await?;
        }
        Ok(())
    }

    /// Comando crudo por la CONEXIÓN PROPIA del probe (en serie, rate
    /// limitado por su limiter). Devuelve las partes de la respuesta (veredicto
    /// crudo: los errores del server llegan como
    /// `ProbeError::Api(ApiError::Server(TsError::…))` con ids reales) —
    /// es la base de las acciones de 4.2.
    ///
    /// # Errors
    /// [`ProbeError::Api`] con el `TsError` del cable.
    pub async fn exec(&self, cmd: &CommandBuilder) -> Result<Vec<Part>, ProbeError> {
        self.conn
            .exec(cmd)
            .await
            .map_err(|e| ProbeError::Api(ApiError::from(e)))
    }

    /// Limpieza garantizada de ESTE probe (orden documentado; idempotente:
    /// una segunda llamada sobre un probe ya limpio es `Ok` sin efectos).
    ///
    /// # Errors
    /// [`ProbeError`] si algún paso falla de verdad (la entrada queda en el
    /// registro/archivo para el barrido).
    pub async fn cleanup(&self) -> Result<(), ProbeError> {
        {
            let slot = self.slot.lock().unwrap_or_else(|p| p.into_inner());
            if slot.is_none() {
                return Ok(()); // ya limpiada: no-op idempotente
            }
        }
        self.bridge
            .cleanup_probe_data(self.uid.clone(), self.nickname.clone(), self.cldbid)
            .await?;
        // Limpieza completa: liberar el slot (fin de la vida de la conexión).
        self.release_slot();
        Ok(())
    }

    /// Libera el permit (fin de la vida de la conexión). Lo llama el gestor
    /// al terminar el cleanup.
    fn release_slot(&self) {
        drop(self.slot.lock().unwrap_or_else(|p| p.into_inner()).take());
    }
}

/// Debug SIN detalles de conexión (uid/nickname/cldbid son los útiles y no
/// hay material sensible en un probe).
impl std::fmt::Debug for Probe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Probe")
            .field("uid", &self.uid)
            .field("nickname", &self.nickname)
            .field("cldbid", &self.cldbid)
            .finish()
    }
}

/// Estado compartido del gestor (tras un `Arc`: `Probe` lo puentea sin
/// genéricos y `spawn` no necesita `&'static`).
struct Shared<T: ServerApi + 'static> {
    admin: Arc<GuardedApi<T>>,
    params: ProbeParams,
    book: ProbeBookkeeping,
    /// Conexiones vivas por uid (el cleanup desconecta desde aquí; los
    /// probes huérfanas del barrido no tienen entrada).
    conns: Mutex<HashMap<String, Arc<BedConnection>>>,
    /// Permits de concurrencia (`params.concurrency`, mínimo 1).
    semaphore: Arc<tokio::sync::Semaphore>,
    factory: Arc<dyn ProbeConnFactory>,
}

/// Gestor de probes (uno por perfil conectado). Contrato de 4.2/4.3:
/// [`ProbeManager::new`] + `spawn`/`track_channel`/`cleanup`/
/// `sweep_orphans`/`live_probes`.
pub struct ProbeManager<T: ServerApi + 'static> {
    shared: Arc<Shared<T>>,
}

impl<T: ServerApi + 'static> ProbeManager<T> {
    /// Gestor sobre la admin del perfil (GUARDADA: G1–G5 activos) y los
    /// parámetros del perfil. La fábrica de conexiones es la real
    /// ([`RealConnFactory`]).
    pub fn new(admin: Arc<GuardedApi<T>>, params: ProbeParams) -> Self {
        let factory = RealConnFactory::new(
            params.address.clone(),
            params.client_mode,
            params.rate_limit_cmds_per_sec,
            params.command_timeout,
        );
        let concurrency = params.concurrency.max(1) as usize;
        Self {
            shared: Arc::new(Shared {
                admin,
                book: ProbeBookkeeping::new(params.state_path.clone()),
                params,
                conns: Mutex::new(HashMap::new()),
                semaphore: Arc::new(tokio::sync::Semaphore::new(concurrency)),
                factory: Arc::new(factory),
            }),
        }
    }

    /// [SOLO TEST] Gestor con fábrica de conexiones INYECTADA: los tests
    /// offline usan una que falla al instante (sin reintentos de red) para
    /// ejercitar los caminos post-spawn del runner de escenarios.
    #[cfg(test)]
    pub(crate) fn with_factory(
        admin: Arc<GuardedApi<T>>,
        params: ProbeParams,
        factory: Arc<dyn ProbeConnFactory>,
    ) -> Self {
        let concurrency = params.concurrency.max(1) as usize;
        Self {
            shared: Arc::new(Shared {
                admin,
                book: ProbeBookkeeping::new(params.state_path.clone()),
                params,
                conns: Mutex::new(HashMap::new()),
                semaphore: Arc::new(tokio::sync::Semaphore::new(concurrency)),
                factory,
            }),
        }
    }

    /// [SOLO TEST] Grupos scratch registrados (libro contable): los tests
    /// del runner verifican que el cleanup deja CERO restos.
    #[cfg(test)]
    pub(crate) fn tracked_scratch_groups(&self) -> Vec<u32> {
        self.shared.book.scratch_groups()
    }

    /// Crea y conecta un probe con sufijo `suffix` (el nickname es
    /// `"{prefix} (TESTER-{suffix})"`, recortado a 30 caracteres por el
    /// sufijo — [`tester_nickname`]).
    ///
    /// Pasos: permit del semáforo → identidad desechable nueva → registrar
    /// EN MEMORIA Y ARCHIVO (antes de CUALQUIER acción visible en el
    /// server; un crash a mitad deja la entrada para el barrido) → conectar
    /// → resolver el cldbid (Book propio, respaldo `whoami`) y actualizar el
    /// registro → devolver el [`Probe`].
    ///
    /// # Errors
    /// [`ProbeError::Connect`] (con reintentos agotados; la entrada se
    /// retira), [`ProbeError::State`] (archivo/registro) o
    /// [`ProbeError::Api`] (lectura del cldbid).
    pub async fn spawn(&self, suffix: &str) -> Result<Probe, ProbeError> {
        // Permit retenido desde aquí hasta el cleanup (vida de la conexión).
        let permit = self
            .shared
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ProbeError::State("probe semaphore is closed".to_owned()))?;

        let identity = identity::create();
        let uid = identity.key().to_pub().get_uid();
        let nickname = tester_nickname(&self.shared.params.nickname_prefix, suffix);
        let record = ProbeRecord {
            uid: uid.clone(),
            nickname: nickname.clone(),
            cldbid: 0,
            created_channels: Vec::new(),
            assigned_groups: Vec::new(),
            spawned_at: now_unix_secs(),
        };
        // HIGIENE: registro en memoria + archivo ANTES de tocar el server.
        self.shared
            .book
            .register(record)
            .map_err(ProbeError::State)?;

        let (conn, connect_attempts) = match self.shared.factory.connect(&nickname).await {
            Ok((conn, attempts)) => (Arc::new(conn), attempts),
            Err(cause) => {
                // Sin conexión no hay probe: retirar la entrada (si la
                // retirada falla, el barrido la limpiará: cldbid 0 → no-op).
                let _ = self.shared.book.unregister(&uid);
                return Err(ProbeError::Connect(cause));
            }
        };

        let cldbid = probe_own_cldbid(&conn).await.unwrap_or(0);
        if cldbid != 0 {
            self.shared
                .book
                .update_cldbid(&uid, cldbid)
                .map_err(|cause| {
                    tracing::error!(%cause, "no se pudo persistir el cldbid del probe");
                    ProbeError::State(cause)
                })?;
        }
        self.shared
            .conns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(uid.clone(), conn.clone());

        Ok(Probe {
            uid,
            nickname,
            cldbid,
            connect_attempts,
            conn,
            bridge: self.shared.clone(),
            slot: Mutex::new(Some(permit)),
        })
    }

    /// Sigue un canal que el probe creó (queda en el registro y en el
    /// archivo): el cleanup lo borrará hijos primero. Las acciones de 4.2
    /// lo llaman tras cada `channelcreate` del probe.
    ///
    /// # Errors
    /// [`ProbeError::State`] con uid desconocido o fallo de escritura.
    pub async fn track_channel(&self, probe_uid: &str, cid: u32) -> Result<(), ProbeError> {
        self.shared
            .book
            .track_channel(probe_uid, cid)
            .map_err(ProbeError::State)
    }

    /// Sigue un grupo de server SCRATCH creado por el runner de escenarios
    /// (4.3): queda en el registro y en `probes_state.json` para que el
    /// cleanup del caso lo borre — o [`ProbeManager::sweep_orphans`] si el
    /// proceso muere antes. Deber del caller: llamarlo JUSTO después de
    /// crear el grupo y darlo de baja con [`ProbeManager::untrack_scratch_group`]
    /// tras borrarlo (patrón `track_channel`).
    ///
    /// # Errors
    /// [`ProbeError::State`] con fallo de escritura.
    pub async fn track_scratch_group(&self, sgid: u32) -> Result<(), ProbeError> {
        self.shared
            .book
            .track_scratch_group(sgid)
            .map_err(ProbeError::State)
    }

    /// Da de baja un grupo scratch YA borrado del server (registro y
    /// archivo). Idempotente.
    ///
    /// # Errors
    /// [`ProbeError::State`] si la escritura falla (el sgid sigue registrado
    /// para el barrido).
    pub async fn untrack_scratch_group(&self, sgid: u32) -> Result<(), ProbeError> {
        self.shared
            .book
            .untrack_scratch_group(sgid)
            .map(|_| ())
            .map_err(ProbeError::State)
    }

    /// Concurrencia configurada (`params.concurrency`, mínimo 1): el runner
    /// de escenarios (4.3) la consulta para exigir ≥ 2 en casos con target
    /// (el actor y el target corren SIMULTÁNEOS — F0: máx. ~3 conexiones al
    /// fixture).
    #[must_use]
    pub fn concurrency(&self) -> u32 {
        self.shared.params.concurrency.max(1)
    }

    /// Limpia UN probe ([`Probe::cleanup`] llega aquí por el puente; el
    /// barrido usa la variante interna por registro). Idempotente.
    ///
    /// # Errors
    /// [`ProbeError`] del paso que falló de verdad.
    pub async fn cleanup(&self, probe: &Probe) -> Result<(), ProbeError> {
        self.shared.cleanup(probe).await
    }

    /// Barrido de huérfanas: limpia toda entrada de `probes_state.json` que
    /// el registro vivo no conoce (probes de un run anterior que murió con
    /// panic/crash) y los grupos scratch que quedaron sin borrar (mismo
    /// archivo, `ProbeState::scratch_groups`; `delete_group force=1` — un
    /// grupo YA inexistente responde 4864 y cuenta como barrido). El
    /// archivo corrupto se trata como vacío y se reporta en
    /// [`SweepReport::errors`] (sin pánico). Las huérfanas cuyo cleanup
    /// falla PERMANECEN en el archivo para la pasada siguiente.
    pub async fn sweep_orphans(&self) -> Result<SweepReport, ProbeError> {
        let (orphans, mut errors) = self.shared.book.sweep_plan();
        let mut swept = 0usize;
        for orphan in orphans {
            match self.shared.cleanup_record(&orphan).await {
                Ok(()) => swept += 1,
                Err(cause) => errors.push(format!("uid {}: {cause}", orphan.uid)),
            }
        }
        for sgid in self.shared.book.scratch_groups() {
            match self
                .shared
                .admin
                .delete_group(GroupKind::Server, sgid, true)
                .await
            {
                Ok(()) | Err(ApiError::Server(TsError::Command { id: 4864, .. })) => {
                    // force=1 borra el grupo con TODAS sus membresías (vivas
                    // y zombis); 4864 = ya no existía (éxito con nota).
                    match self.shared.book.untrack_scratch_group(sgid) {
                        Ok(_) => swept += 1,
                        Err(cause) => {
                            errors.push(format!("scratch group {sgid}: {cause}"));
                        }
                    }
                }
                Err(cause) => {
                    // El sgid SIGUE registrado: la pasada siguiente lo repasa
                    // (mismo contrato que las probes cuyo cleanup falla).
                    errors.push(format!("scratch group {sgid}: {cause}"));
                }
            }
        }
        Ok(SweepReport { swept, errors })
    }

    /// Vista plana de los probes vivos (registro + clid del Book de cada
    /// conexión).
    #[must_use]
    pub fn live_probes(&self) -> Vec<ProbeInfo> {
        let conns = self.shared.conns.lock().unwrap_or_else(|p| p.into_inner());
        self.shared
            .book
            .live_records()
            .into_iter()
            .map(|record| ProbeInfo {
                clid: conns
                    .get(&record.uid)
                    .map(|conn| conn.book_snapshot().own_clid),
                uid: record.uid,
                nickname: record.nickname,
                cldbid: record.cldbid,
                created_channels: record.created_channels,
            })
            .collect()
    }
}

impl<T: ServerApi + 'static> Shared<T> {
    /// Limpieza de un probe vivo (resuelve el registro actual —los canales
    /// seguidos pueden haber crecido— y repasa con el mínimo si ya no está).
    async fn cleanup(&self, probe: &Probe) -> Result<(), ProbeError> {
        self.cleanup_data(&probe.uid, &probe.nickname, probe.cldbid)
            .await?;
        probe.release_slot();
        Ok(())
    }

    /// Variante por datos (la que usa el puente de `Probe::cleanup`).
    async fn cleanup_data(
        &self,
        probe_uid: &str,
        nickname: &str,
        cldbid: u32,
    ) -> Result<(), ProbeError> {
        let record = self
            .book
            .get(probe_uid)
            .unwrap_or_else(|| ProbeRecord::minimal(probe_uid, nickname, cldbid));
        self.cleanup_record(&record).await
    }

    /// Limpieza de UN registro (probe vivo u huérfana del barrido). Orden:
    /// (1) desconectar, (2) canales hijos primero, (3) quitar las
    /// membresías — las ASIGNADAS Y SEGUIDAS (`assigned_groups`) MÁS los
    /// grupos REALES del cldbid leídos con la admin
    /// (`servergroupsbyclientid`, red de seguridad F0 0.7) —, (4)
    /// `clientdbdelete` por cldbid, (5) baja del registro/archivo.
    /// IDEMPOTENTE: conexión muerta → disconnect `Ok`; canal ya borrado
    /// (768) y cldbid ya borrado (512) → éxito con nota; cldbid 0 (nunca
    /// conectó) → no-op.
    ///
    /// El paso (3) existe porque en el server REAL `clientdbdelete` NO
    /// arrastra las filas de membresía de grupos (e2e Fase 7 y F0 0.7 del
    /// spike `phase1-grant`): una membresía sin quitar deja el grupo "no
    /// vacío" para `servergroupdel` (4867 "the target group isn't empty")
    /// SIN miembros visibles en `servergroupclientlist` — el cldbid zombi ya
    /// no resuelve. La lectura de grupos reales cubre además las membresías
    /// que el ACTOR de un escenario asignó por la API y NADIE siguió (el
    /// target de 4.3): el registro no basta solo. Se quita por cldbid (G4).
    /// BEST-EFFORT por grupo: un fallo (grupo ya borrado, guards, server) se
    /// anota por log y se CONTINÚA hacia el `client_db_delete` — el borrado
    /// de la fila NO se bloquea por una membresía huérfana. Si la LECTURA de
    /// grupos reales falla (p. ej. backend sin soporte), se anota y se
    /// sigue con lo seguido.
    ///
    /// Un fallo REAL (guards, server, archivo) corta con error y deja la
    /// entrada en el registro/archivo para el barrido.
    async fn cleanup_record(&self, record: &ProbeRecord) -> Result<(), ProbeError> {
        // 1) Desconectar la conexión del probe: el server libera YA su slot
        //    de clones (hallazgo K2) aunque el resto falle.
        let conn = self
            .conns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&record.uid);
        if let Some(conn) = conn
            && let Err(cause) = conn.disconnect().await
        {
            tracing::warn!(
                cause = %cause,
                "disconnect del probe falló; se continúa la limpieza"
            );
        }

        // 2) Canales seguidos, HIJOS PRIMERO (profundidad en el árbol según
        //    admin.channels(); force=true cubre restos no seguidos).
        if !record.created_channels.is_empty() {
            let channels = self.admin.channels().await.map_err(ProbeError::Api)?;
            let mut targets = record.created_channels.clone();
            targets.sort_by_key(|cid| std::cmp::Reverse(channel_depth(*cid, &channels)));
            for cid in targets {
                match self.admin.delete_channel(cid, true).await {
                    Ok(()) => {}
                    Err(ApiError::Server(TsError::Command { id: 768, .. })) => {
                        tracing::debug!(cid, "canal del probe ya no existía (idempotente)");
                    }
                    Err(cause) => return Err(ProbeError::Api(cause)),
                }
            }
        }

        // 3) Membresías, ANTES de borrar la fila de DB (el server real NO
        //    las arrastra — ver doc del método). Lista = grupos ASIGNADOS y
        //    seguidos + RED DE SEGURIDAD: los grupos REALES del cldbid
        //    (servergroupsbyclientid) — cubre lo que el actor asignó por la
        //    API sin seguirlo. Sin cldbid no hay membresías que quitar
        //    (assign_groups lo exige).
        if record.cldbid != 0 {
            let mut sgids = record.assigned_groups.clone();
            match self.admin.server_groups_by_client(record.cldbid).await {
                Ok(real) => {
                    for sgid in real {
                        if !sgids.contains(&sgid) {
                            sgids.push(sgid);
                        }
                    }
                }
                Err(cause) => {
                    // Best-effort: sin la lectura, el cleanup cubre sólo lo
                    // seguido (el registro sigue siendo la primera línea).
                    tracing::warn!(
                        cldbid = record.cldbid,
                        cause = %cause,
                        "lectura de grupos reales del probe falló; la red de seguridad \
                         del cleanup cubre sólo las membresías seguidas"
                    );
                }
            }
            for sgid in &sgids {
                if let Err(cause) = self
                    .admin
                    .set_server_group_member(*sgid, record.cldbid, false)
                    .await
                {
                    // Best-effort POR GRUPO: se anota y se continúa hacia el
                    // borrado de la fila (documentado arriba).
                    tracing::warn!(
                        sgid = *sgid,
                        cldbid = record.cldbid,
                        cause = %cause,
                        "quitar la membresía del grupo falló; se continúa el cleanup \
                         (membresía huérfana posible: el server real no la arrastra)"
                    );
                }
            }
        }

        // 4) Borrar la fila de DB POR CLDBID (G4: JAMÁS por nickname).
        if record.cldbid != 0 {
            match self.admin.client_db_delete(record.cldbid).await {
                Ok(()) => {}
                Err(ApiError::Server(TsError::Command { id: 512, .. })) => {
                    tracing::debug!(
                        cldbid = record.cldbid,
                        "fila de DB del probe ya no existía (éxito con nota)"
                    );
                }
                Err(cause) => return Err(ProbeError::Api(cause)),
            }
        } else {
            tracing::debug!(uid = %record.uid, "probe sin cldbid (nunca conectó): sin fila que borrar");
        }

        // 5) Baja del registro vivo y del archivo (persist atómico). Si la
        //    escritura falla, la entrada sigue en el archivo y el barrido la
        //    repasará (todo lo anterior ya es idempotente).
        self.book
            .unregister(&record.uid)
            .map_err(ProbeError::State)?;
        Ok(())
    }
}

impl<T: ServerApi + 'static> ProbeBridge for Shared<T> {
    fn guard_config(&self) -> GuardConfig {
        self.admin.config().clone()
    }

    fn assign_group_member(
        &self,
        probe_uid: &str,
        sgid: u32,
        cldbid: u32,
    ) -> BoxFut<'_, Result<(), ProbeError>> {
        let probe_uid = probe_uid.to_owned();
        Box::pin(async move {
            // SEGUIR ANTES de asignar: si el registro no se puede persistir,
            // no se toca el server — una membresía sin seguimiento sería una
            // zombi tras el cleanup (el server real no la arrastra al borrar
            // la fila). Si la asignación FALLA después de seguirlo, el
            // seguimiento extra es inocuo: el cleanup intentará quitar una
            // membresía que quizá no existe (no-op best-effort).
            self.book
                .track_group(&probe_uid, sgid)
                .map_err(ProbeError::State)?;
            self.admin
                .set_server_group_member(sgid, cldbid, true)
                .await
                .map_err(ProbeError::Api)
        })
    }

    fn cleanup_probe_data(
        &self,
        probe_uid: String,
        nickname: String,
        cldbid: u32,
    ) -> BoxFut<'_, Result<(), ProbeError>> {
        Box::pin(async move { self.cleanup_data(&probe_uid, &nickname, cldbid).await })
    }
}

/// cldbid propio del probe: primero desde el Book (enterview propio tras el
/// burst), respaldo `whoami` (campo `client_database_id`; el invitado puede).
async fn probe_own_cldbid(conn: &BedConnection) -> Option<u32> {
    let snapshot = conn.book_snapshot();
    if snapshot.own_cldbid.is_some() {
        return snapshot.own_cldbid;
    }
    let parts = conn.exec(&CommandBuilder::new("whoami")).await.ok()?;
    parts.first()?.get("client_database_id")?.parse().ok()
}

/// Profundidad de un canal en el árbol (raíz = 0; sube por `parent` con
/// techo de pasos para no colgar con un ciclo).
fn channel_depth(cid: u32, channels: &[Channel]) -> usize {
    let mut current = Some(cid);
    let mut steps = 0usize;
    while let Some(id) = current {
        let Some(channel) = channels.iter().find(|c| c.cid == id) else {
            break;
        };
        steps += 1;
        if steps > channels.len() {
            break; // árbol con ciclo: mejor dejar de subir que colgar
        }
        current = channel.parent;
    }
    steps.saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::super::state::test_util::TempDir;
    use super::*;
    use crate::fake::FakeServer;
    use crate::model::{ClientRef, GroupKind};

    // ---- Helpers ----

    /// Admin sobre un clon del fake (clonar comparte estado vía `Arc`).
    /// Protegido [9] (G2/G4), editor cldbid 1, SIN modo test (los tests de
    /// unidad siembran nombres libres).
    fn admin_of<T: ServerApi + 'static>(inner: T) -> Arc<GuardedApi<T>> {
        Arc::new(GuardedApi::new(
            inner,
            GuardConfig {
                protected_server_groups: vec![9],
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ))
    }

    /// Gestor con concurrencia 2 y archivo de estado en el tempdir.
    fn manager_with<T: ServerApi + 'static>(
        admin: Arc<GuardedApi<T>>,
        dir: &TempDir,
    ) -> ProbeManager<T> {
        let mut params = ProbeParams::new("teaspeak:9987", "Bot Edicion");
        params.state_path = dir.path().join("probes_state.json");
        params.concurrency = 2;
        ProbeManager::new(admin, params)
    }

    fn record(uid: &str, cldbid: u32, channels: &[u32]) -> ProbeRecord {
        ProbeRecord {
            uid: uid.to_owned(),
            nickname: format!("Bot Edicion (TESTER-{uid})"),
            cldbid,
            created_channels: channels.to_vec(),
            assigned_groups: Vec::new(),
            spawned_at: 1_700_000_000,
        }
    }

    /// Registro con grupos asignados (el `assigned_groups` del cleanup).
    fn record_with_groups(uid: &str, cldbid: u32, groups: &[u32]) -> ProbeRecord {
        ProbeRecord {
            assigned_groups: groups.to_vec(),
            ..record(uid, cldbid, &[])
        }
    }

    fn client(cldbid: u32, nickname: &str) -> ClientRef {
        client_in_groups(cldbid, nickname, &[11])
    }

    /// Cliente miembro de los grupos dados (`server_groups`).
    fn client_in_groups(cldbid: u32, nickname: &str, groups: &[u32]) -> ClientRef {
        ClientRef {
            cldbid,
            clid: Some(cldbid),
            nickname: nickname.to_owned(),
            uid: Some(format!("uid_{cldbid}==")),
            server_groups: groups.to_vec(),
            channel_group: None,
            channel: Some(1),
        }
    }

    /// `ServerApi` espía: delega TODO en el `FakeServer` y ANOTA los eventos
    /// de escritura EN ORDEN (`channel:<cid>`, `member:<sgid>:<cldbid>:<m>`,
    /// `db:<cldbid>`) — para verificar el orden hijos-primero de los
    /// canales y que las membresías se quitan ANTES del `clientdbdelete`.
    #[derive(Clone)]
    struct Recorder {
        inner: FakeServer,
        events: Arc<Mutex<Vec<String>>>,
    }

    impl Recorder {
        fn new() -> Self {
            Self {
                inner: FakeServer::new(),
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn events(&self) -> Vec<String> {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        }

        /// Eventos de borrado de canal, en orden (`channel:<cid>`).
        fn channel_deletes(&self) -> Vec<u32> {
            self.events()
                .iter()
                .filter_map(|e| e.strip_prefix("channel:").and_then(|c| c.parse().ok()))
                .collect()
        }

        fn note(&self, event: String) {
            self.events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(event);
        }
    }

    #[async_trait::async_trait]
    impl ServerApi for Recorder {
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
        async fn client_db_find(
            &self,
            query: &str,
            by_uid: bool,
        ) -> Result<Vec<ClientRef>, ApiError> {
            self.inner.client_db_find(query, by_uid).await
        }
        async fn client_db_info(&self, cldbid: u32) -> Result<Option<ClientRef>, ApiError> {
            self.inner.client_db_info(cldbid).await
        }
        async fn server_groups_by_client(&self, cldbid: u32) -> Result<Vec<u32>, ApiError> {
            self.inner.server_groups_by_client(cldbid).await
        }
        async fn permissions(
            &self,
            target: &crate::model::PermTarget,
        ) -> Result<Vec<crate::model::PermEntry>, ApiError> {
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
        ) -> Result<Vec<crate::api::PermOverviewRow>, ApiError> {
            self.inner.perm_overview(cldbid, cid, perm_name).await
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
            props: &crate::model::ChannelProps,
        ) -> Result<u32, ApiError> {
            self.inner.create_channel(name, parent, props).await
        }
        async fn edit_channel(
            &self,
            cid: u32,
            props: &crate::model::ChannelProps,
        ) -> Result<(), ApiError> {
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
            self.note(format!("channel:{cid}"));
            self.inner.delete_channel(cid, force).await
        }
        async fn create_group(
            &self,
            kind: GroupKind,
            name: &str,
            type_: Option<u32>,
        ) -> Result<u32, ApiError> {
            self.inner.create_group(kind, name, type_).await
        }
        async fn rename_group(&self, kind: GroupKind, id: u32, name: &str) -> Result<(), ApiError> {
            self.inner.rename_group(kind, id, name).await
        }
        async fn copy_group(
            &self,
            kind: GroupKind,
            src: u32,
            new_name: &str,
            type_: Option<u32>,
        ) -> Result<u32, ApiError> {
            self.inner.copy_group(kind, src, new_name, type_).await
        }
        async fn delete_group(
            &self,
            kind: GroupKind,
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
            self.note(format!("member:{sgid}:{cldbid}:{member}"));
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
            target: &crate::model::PermTarget,
            perms: &[crate::model::PermEntry],
        ) -> Result<(), ApiError> {
            self.inner.set_permissions(target, perms).await
        }
        async fn remove_permissions(
            &self,
            target: &crate::model::PermTarget,
            names: &[String],
        ) -> Result<(), ApiError> {
            self.inner.remove_permissions(target, names).await
        }
        async fn token_create(
            &self,
            kind: GroupKind,
            group_id: u32,
            description: &str,
        ) -> Result<String, ApiError> {
            self.inner.token_create(kind, group_id, description).await
        }
        async fn token_delete(&self, token: &str) -> Result<(), ApiError> {
            self.inner.token_delete(token).await
        }
        async fn client_db_delete(&self, cldbid: u32) -> Result<(), ApiError> {
            self.note(format!("db:{cldbid}"));
            self.inner.client_db_delete(cldbid).await
        }
        async fn server_edit(
            &self,
            props: &std::collections::BTreeMap<String, String>,
        ) -> Result<(), ApiError> {
            self.inner.server_edit(props).await
        }
    }

    // ---- Semáforo de concurrencia ----

    /// `concurrency` permits disponibles (mínimo 1 aunque el perfil pida 0)
    /// y se agotan al tercer préstamo.
    #[tokio::test]
    async fn semaphore_limits_concurrency() {
        let dir = TempDir::new("semaphore");
        let admin = admin_of(FakeServer::new());
        let manager = manager_with(admin, &dir);
        assert_eq!(
            manager.shared.semaphore.available_permits(),
            2,
            "params.concurrency = 2"
        );
        let a = manager
            .shared
            .semaphore
            .clone()
            .try_acquire_owned()
            .expect("permit 1");
        let b = manager
            .shared
            .semaphore
            .clone()
            .try_acquire_owned()
            .expect("permit 2");
        assert!(
            manager
                .shared
                .semaphore
                .clone()
                .try_acquire_owned()
                .is_err(),
            "sin permits: el 3º espera (conexión en curso)"
        );
        drop((a, b));
        assert_eq!(
            manager.shared.semaphore.available_permits(),
            2,
            "al soltar, los permits vuelven"
        );

        // Piso de 1 permit: concurrency 0 no puede bloquear todo el gestor.
        let dir2 = TempDir::new("semaphore-floor");
        let mut params = ProbeParams::new("teaspeak:9987", "Bot Edicion");
        params.state_path = dir2.path().join("state.json");
        params.concurrency = 0;
        let manager = ProbeManager::new(admin_of(FakeServer::new()), params);
        assert_eq!(
            manager.shared.semaphore.available_permits(),
            1,
            "mínimo 1 permit"
        );
    }

    /// `live_probes` refleja el registro vivo (sin conexión: clid `None`) y
    /// deja de reflejarlo tras `unregister`.
    #[tokio::test]
    async fn live_probes_reflejan_el_registro() {
        let dir = TempDir::new("live-probes");
        let admin = admin_of(FakeServer::new());
        let manager = manager_with(admin, &dir);
        manager
            .shared
            .book
            .register(record("abc", 42, &[9, 3]))
            .expect("register");
        let infos = manager.live_probes();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].uid, "abc");
        assert_eq!(infos[0].cldbid, 42);
        assert_eq!(infos[0].created_channels, vec![9, 3]);
        assert_eq!(infos[0].clid, None, "sin conexión real en unit");

        manager.shared.book.unregister("abc").expect("unregister");
        assert!(manager.live_probes().is_empty());
    }

    // ---- cleanup ----

    /// El cleanup borra la fila de DB POR CLDBID (G4) y JAMÁS por nickname:
    /// otro cliente con nickname equivalente sobrevive.
    #[tokio::test]
    async fn cleanup_borra_db_por_cldbid_nunca_por_nickname() {
        let dir = TempDir::new("cleanup-cldbid");
        let server = FakeServer::new();
        // Dos clientes con el MISMO nickname: solo el cldbid del record se
        // borra; el otro (mismo nickname, distinta fila) sobrevive.
        server.add_client(client(77, "Bot Edicion (TESTER-8)"));
        server.add_client(client(88, "Bot Edicion (TESTER-8)"));
        let manager = manager_with(admin_of(server.clone()), &dir);

        manager
            .shared
            .cleanup_record(&record("u1", 77, &[]))
            .await
            .expect("cleanup");
        assert!(
            server.client_db_info(77).await.expect("info").is_none(),
            "la fila del cldbid 77 fue borrada"
        );
        assert!(
            server.client_db_info(88).await.expect("info").is_some(),
            "G4: la fila del cldbid 88 (mismo nickname) SOBREVIVE"
        );
    }

    /// Idempotencia: la segunda pasada sobre un registro ya limpio es `Ok`
    /// con no-ops (canal 768 → nota; fila 512 → nota) y no daña nada.
    #[tokio::test]
    async fn cleanup_es_idempotente() {
        let dir = TempDir::new("cleanup-idempotent");
        let server = FakeServer::new();
        let cid = server
            .create_channel("[mcp-test] probe chan", None, &Default::default())
            .await
            .expect("canal");
        server.add_client(client(77, "Bot Edicion (TESTER-1)"));
        let manager = manager_with(admin_of(server.clone()), &dir);
        let rec = record("u1", 77, &[cid]);

        manager
            .shared
            .cleanup_record(&rec)
            .await
            .expect("1ª pasada");
        let channels_after_first = server.channels().await.expect("channels");

        manager
            .shared
            .cleanup_record(&rec)
            .await
            .expect("2ª pasada");
        let channels_after_second = server.channels().await.expect("channels");
        assert_eq!(
            channels_after_first, channels_after_second,
            "la 2ª pasada no cambió nada"
        );
        assert!(
            server.client_db_info(77).await.expect("info").is_none(),
            "la fila sigue fuera"
        );
    }

    /// Limpieza de MEMBRESÍAS (bug e2e Fase 7): el cleanup quita la
    /// membresía de CADA grupo asignado ANTES del `clientdbdelete` — el
    /// server REAL no arrastra las membresías al borrar la fila y una
    /// membresía zombi deja el grupo "no vacío" para `servergroupdel` SIN
    /// miembros visibles. El orden queda grabado por el Recorder; tras el
    /// cleanup el grupo se puede borrar con force=0 (está VACÍO de verdad).
    #[tokio::test]
    async fn cleanup_quita_membresias_antes_del_borrado_de_db() {
        let dir = TempDir::new("cleanup-groups-order");
        let recorder = Recorder::new();
        let gid = recorder
            .inner
            .create_group(GroupKind::Server, "[mcp-test] probe grp", Some(1))
            .await
            .expect("grupo");
        // Miembro SOLO del grupo de test (el Guest no cuenta: el fake lo
        // guarda en la fila del cliente, que el borrado de DB se lleva).
        recorder
            .inner
            .add_client(client_in_groups(77, "Bot Edicion (TESTER-8)", &[gid]));
        let manager = manager_with(admin_of(recorder.clone()), &dir);

        manager
            .shared
            .cleanup_record(&record_with_groups("u1", 77, &[gid]))
            .await
            .expect("cleanup");

        // ORDEN: membresía fuera ANTES que la fila de DB.
        let events = recorder.events();
        let member_at = events
            .iter()
            .position(|e| e == &format!("member:{gid}:77:false"))
            .unwrap_or_else(|| panic!("removal no grabado: {events:?}"));
        let db_at = events
            .iter()
            .position(|e| e == "db:77")
            .unwrap_or_else(|| panic!("borrado de DB no grabado: {events:?}"));
        assert!(
            member_at < db_at,
            "la membresía se quita ANTES del clientdbdelete: {events:?}"
        );

        // Estado final: fila de DB fuera Y grupo VACÍO (borrable con
        // force=0 — el control del zombi: el fake ya NO arrastra las
        // membresías al borrar la fila, como el server real).
        assert!(
            recorder
                .inner
                .client_db_info(77)
                .await
                .expect("info")
                .is_none(),
            "la fila de DB fue borrada"
        );
        recorder
            .inner
            .delete_group(GroupKind::Server, gid, false)
            .await
            .expect("el grupo quedó VACÍO tras quitar la membresía (sin zombis)");
    }

    /// Membresías BEST-EFFORT por grupo: un grupo del registro que ya no
    /// existe (4864 del server) NO bloquea el cleanup — se anota y se
    /// continúa hasta borrar la fila de DB y dar de baja la entrada.
    #[tokio::test]
    async fn cleanup_membresias_best_effort_el_borrado_sigue() {
        let dir = TempDir::new("cleanup-groups-best-effort");
        let server = FakeServer::new();
        server.add_client(client(77, "Bot Edicion (TESTER-9)"));
        let manager = manager_with(admin_of(server.clone()), &dir);
        // 4242: grupo inexistente → el server responde 4864 al quitar la
        // membresía; el cleanup lo ANOTA y sigue (documentado).
        manager
            .shared
            .cleanup_record(&record_with_groups("u1", 77, &[4242]))
            .await
            .expect("cleanup con un grupo ya borrado");
        assert!(
            server.client_db_info(77).await.expect("info").is_none(),
            "la fila de DB se borró igual (best-effort por grupo)"
        );
    }

    /// RED DE SEGURIDAD (F0 0.7): una membresía que NADIE siguió (el actor
    /// la asignó por la API y el registro `assigned_groups` no la tiene) se
    /// quita IGUAL: el cleanup lee los grupos REALES del cldbid con la admin
    /// (`servergroupsbyclientid`) ANTES del `clientdbdelete`. Tras el
    /// cleanup el grupo queda VACÍO de verdad (borrable con force=0, sin
    /// zombis) y el orden membresía→borrado queda grabado por el Recorder.
    #[tokio::test]
    async fn cleanup_red_de_seguridad_quita_membresias_no_seguidas() {
        let dir = TempDir::new("cleanup-real-groups-net");
        let recorder = Recorder::new();
        let gid = recorder
            .inner
            .create_group(GroupKind::Server, "[mcp-test] probe grp", Some(1))
            .await
            .expect("grupo");
        // Fila de DB del probe SIN el grupo (los tests unitarios siembran
        // nombres libres; el "actor" lo asigna por la API a continuación).
        recorder
            .inner
            .add_client(client(77, "Bot Edicion (TESTER-8)"));
        // Asignación por la API (nadie la sigue: assigned_groups queda []).
        recorder
            .inner
            .set_server_group_member(gid, 77, true)
            .await
            .expect("siembra de la membresía no seguida");
        let manager = manager_with(admin_of(recorder.clone()), &dir);

        manager
            .shared
            .cleanup_record(&record_with_groups("u1", 77, &[]))
            .await
            .expect("cleanup");

        // ORDEN: la membresía (leída de los grupos reales) se quitó ANTES
        // del borrado de la fila de DB.
        let events = recorder.events();
        let member_at = events
            .iter()
            .position(|e| e == &format!("member:{gid}:77:false"))
            .unwrap_or_else(|| panic!("removal no grabado: {events:?}"));
        let db_at = events
            .iter()
            .position(|e| e == "db:77")
            .unwrap_or_else(|| panic!("borrado de DB no grabado: {events:?}"));
        assert!(
            member_at < db_at,
            "red de seguridad antes del dbdelete: {events:?}"
        );

        // Estado final: fila fuera Y grupo VACÍO de verdad (sin zombis que
        // devuelvan el 4867 del server real).
        assert!(
            recorder
                .inner
                .client_db_info(77)
                .await
                .expect("info")
                .is_none()
        );
        recorder
            .inner
            .delete_group(GroupKind::Server, gid, false)
            .await
            .expect("el grupo quedó VACÍO (la membresía no seguida también se quitó)");
    }

    // ---- barrido de grupos scratch ----

    /// `sweep_orphans` barre los grupos scratch que quedaron en
    /// `probes_state.json` (run muerto antes del cleanup del caso): force=1
    /// y baja del registro. Un sgid YA inexistente (4864) cuenta como
    /// barrido igual (idempotente); una fila de probe huérfana sigue
    /// barréndose además de los grupos.
    #[tokio::test]
    async fn sweep_orphans_barra_los_grupos_scratch_huerfanos() {
        let dir = TempDir::new("sweep-scratch");
        let server = FakeServer::new();
        let vivo = server
            .create_group(GroupKind::Server, "[mcp-test] scratch vivo", Some(1))
            .await
            .expect("grupo scratch");
        let fantasma = 4242;
        let manager = manager_with(admin_of(server.clone()), &dir);
        manager
            .track_scratch_group(vivo)
            .await
            .expect("track scratch");
        manager
            .track_scratch_group(fantasma)
            .await
            .expect("track scratch fantasma");

        let report = manager.sweep_orphans().await.expect("sweep");
        assert_eq!(report.swept, 2, "vivo borrado + fantasma 4864: {report:?}");
        assert!(report.errors.is_empty(), "{report:?}");
        assert!(
            server
                .server_groups()
                .await
                .expect("grupos")
                .iter()
                .all(|g| g.id != vivo),
            "el grupo scratch fue borrado con force=1"
        );
        assert!(
            manager.shared.book.scratch_groups().is_empty(),
            "sin scratch registrados tras el barrido"
        );

        // Idempotente: segunda pasada sin nada que barrer.
        let report = manager.sweep_orphans().await.expect("sweep 2");
        assert_eq!(report.swept, 0);
        assert!(report.errors.is_empty(), "{report:?}");
    }

    /// Un grupo scratch cuyo borrado falla de verdad (aquí: protegido por
    /// G2 de la admin de prueba) PERMANECE registrado para la pasada
    /// siguiente y se reporta en `errors` (mismo contrato que las probes).
    #[tokio::test]
    async fn sweep_orphans_mantiene_el_scratch_que_falla() {
        let dir = TempDir::new("sweep-scratch-fail");
        let server = FakeServer::new();
        let manager = manager_with(admin_of(server.clone()), &dir);
        // El sgid 9 es el protegido de la admin de prueba (G2) y NO existe
        // como grupo de server del fake… pero el G2 se evalúa ANTES de
        // tocar el server, así que el fallo es determinista.
        manager.track_scratch_group(9).await.expect("track");

        let report = manager.sweep_orphans().await.expect("sweep");
        assert_eq!(report.swept, 0, "{report:?}");
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert!(
            report.errors[0].contains("scratch group 9"),
            "nombra el sgid: {}",
            report.errors[0]
        );
        assert_eq!(
            manager.shared.book.scratch_groups(),
            vec![9],
            "el scratch fallido SIGUE registrado para la pasada siguiente"
        );
    }

    // ---- concurrencia expuesta (runner de escenarios, 4.3) ----

    /// `concurrency()` refleja `params.concurrency` con su piso de 1: el
    /// runner lo usa para exigir ≥ 2 en casos con target.
    #[tokio::test]
    async fn concurrencia_expuesta_con_piso_1() {
        let dir = TempDir::new("concurrency-getter");
        let mut params = ProbeParams::new("teaspeak:9987", "Bot Edicion");
        params.state_path = dir.path().join("probes_state.json");
        params.concurrency = 5;
        let manager = ProbeManager::new(admin_of(FakeServer::new()), params);
        assert_eq!(manager.concurrency(), 5);

        let mut params = ProbeParams::new("teaspeak:9987", "Bot Edicion");
        params.state_path = dir.path().join("probes_state.json");
        params.concurrency = 0;
        let manager = ProbeManager::new(admin_of(FakeServer::new()), params);
        assert_eq!(manager.concurrency(), 1, "piso de 1 permit");
    }

    // ---- barrido ----

    /// Orden de borrado de canales: HIJOS PRIMERO (el padre sigue vivo
    /// mientras se borran los descendientes; al final no queda ninguno).
    #[tokio::test]
    async fn sweep_borra_canales_hijos_primero() {
        let dir = TempDir::new("sweep-order");
        let recorder = Recorder::new();
        // Árbol seguido por el probe: raíz 100 ← hijo 101 ← nieto 102.
        recorder.inner.add_channel(crate::model::Channel {
            cid: 100,
            parent: None,
            order: None,
            name: "[mcp-test] probe raíz".into(),
            props: crate::model::ChannelProps {
                flag_permanent: Some(true),
                ..crate::model::ChannelProps::default()
            },
        });
        recorder.inner.add_channel(crate::model::Channel {
            cid: 101,
            parent: Some(100),
            order: None,
            name: "[mcp-test] probe hijo".into(),
            props: crate::model::ChannelProps {
                flag_permanent: Some(true),
                ..crate::model::ChannelProps::default()
            },
        });
        recorder.inner.add_channel(crate::model::Channel {
            cid: 102,
            parent: Some(101),
            order: None,
            name: "[mcp-test] probe nieto".into(),
            props: crate::model::ChannelProps {
                flag_permanent: Some(true),
                ..crate::model::ChannelProps::default()
            },
        });
        let manager = manager_with(admin_of(recorder.clone()), &dir);
        let orphan = record("orphan", 0, &[100, 101, 102]);

        manager
            .shared
            .cleanup_record(&orphan)
            .await
            .expect("limpieza de la huérfana");

        assert_eq!(
            recorder.channel_deletes(),
            vec![102, 101, 100],
            "hijos antes que padres"
        );
        let cids: Vec<u32> = recorder
            .inner
            .channels()
            .await
            .expect("channels")
            .into_iter()
            .map(|c| c.cid)
            .collect();
        assert!(
            !cids.contains(&100) && !cids.contains(&101) && !cids.contains(&102),
            "estado final sin el árbol: {cids:?}"
        );
    }

    /// `sweep_orphans`: solo limpia lo que el registro vivo NO conoce;
    /// reporta contadores (`swept`) y errores (una huérfana cuyo canal es el
    /// canal por defecto → G1 → queda en el archivo para la pasada
    /// siguiente).
    #[tokio::test]
    async fn sweep_orphans_cuenta_y_reporta_errores() {
        let dir = TempDir::new("sweep-report");
        let server = FakeServer::new();
        let ok_cid = server
            .create_channel("[mcp-test] probe chan", None, &Default::default())
            .await
            .expect("canal");
        // Huérfana limpiable: canal propio, sin fila de DB (cldbid 0).
        let orphan_ok = record("orphan-ok", 0, &[ok_cid]);
        // Huérfana con canal PROTEGIDO por G1 (el canal por defecto, cid 1):
        // la admin la bloquea → error, queda en el archivo.
        let orphan_g1 = record("orphan-g1", 0, &[1]);

        super::super::state::save_state(
            &dir.path().join("probes_state.json"),
            &[orphan_ok.clone(), orphan_g1.clone()],
        )
        .expect("seed del archivo");

        let manager = manager_with(admin_of(server.clone()), &dir);
        let report = manager.sweep_orphans().await.expect("sweep");
        assert_eq!(report.swept, 1, "solo la huérfana limpiable: {report:?}");
        assert_eq!(report.errors.len(), 1, "la huérfana G1 falla: {report:?}");
        assert!(
            report.errors[0].contains("orphan-g1") && report.errors[0].contains("G1"),
            "el error nombra uid y regla: {}",
            report.errors[0]
        );

        // Estado final: el canal de la limpiable fuera; la bloqueada sigue
        // en el archivo; el canal por defecto intacto.
        let cids: Vec<u32> = server
            .channels()
            .await
            .expect("channels")
            .into_iter()
            .map(|c| c.cid)
            .collect();
        assert!(
            !cids.contains(&ok_cid) && cids.contains(&1),
            "cids: {cids:?}"
        );
        let file =
            super::super::state::load_state(&dir.path().join("probes_state.json")).expect("load");
        assert_eq!(
            file,
            vec![orphan_g1],
            "solo la fallida queda para el repaso"
        );
    }

    /// El registro vivo NO es huérfana: `sweep_orphans` respeta los probes
    /// de este run (aunque estén en el archivo) y limpia la fila de DB de la
    /// huérfana sin tocar la del vivo.
    #[tokio::test]
    async fn sweep_respecta_a_los_probes_vivos() {
        let dir = TempDir::new("sweep-live");
        let server = FakeServer::new();
        server.add_client(client(7, "Bot Edicion (TESTER-live)"));
        server.add_client(client(9, "Bot Edicion (TESTER-orphan)"));
        let manager = manager_with(admin_of(server.clone()), &dir);

        // Probe vivo: registro (memoria + archivo)… y fila en la DB.
        manager
            .shared
            .book
            .register(record("live", 7, &[]))
            .expect("register");
        // Huérfana de un run anterior: SOLO en el archivo.
        let orphan = record("orphan", 9, &[]);
        super::super::state::save_state(
            &dir.path().join("probes_state.json"),
            &[record("live", 7, &[]), orphan.clone()],
        )
        .expect("seed del archivo");

        let report = manager.sweep_orphans().await.expect("sweep");
        assert_eq!(report.swept, 1, "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");

        assert!(
            server.client_db_info(9).await.expect("info").is_none(),
            "la fila de la huérfana fue borrada"
        );
        assert!(
            server.client_db_info(7).await.expect("info").is_some(),
            "el probe vivo queda intacto"
        );
        let file =
            super::super::state::load_state(&dir.path().join("probes_state.json")).expect("load");
        assert_eq!(file.len(), 1, "solo queda el vivo en el archivo");
        assert_eq!(file[0].uid, "live");
    }

    /// Archivo de estado corrupto → barrido sin pánico: `swept == 0` y el
    /// error de corrupción dentro de `SweepReport.errors`.
    #[tokio::test]
    async fn sweep_con_archivo_corrupto_reporta_sin_panico() {
        let dir = TempDir::new("sweep-corrupt");
        std::fs::write(dir.path().join("probes_state.json"), b"not json at all{{").unwrap();
        let manager = manager_with(admin_of(FakeServer::new()), &dir);
        let report = manager.sweep_orphans().await.expect("sweep");
        assert_eq!(report.swept, 0);
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert!(report.errors[0].contains("corrupted"), "{report:?}");
    }

    /// Fallo de spawn en el libro (archivo imposible) NO llega a conectar:
    /// el registro-previo falla y se devuelve `State` sin probes vivos.
    #[tokio::test]
    async fn spawn_registra_antes_de_conectar_y_falla_sin_conexion() {
        // Padre que es un ARCHIVO: toda escritura de estado falla.
        let dir = TempDir::new("spawn-state-blocker");
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"i am a file").unwrap();
        let mut params = ProbeParams::new("teaspeak:9987", "Bot Edicion");
        params.state_path = blocker.join("probes_state.json");
        let manager = ProbeManager::new(admin_of(FakeServer::new()), params);

        // La fábrica real no debe llegar a llamarse (sin red en unit): el
        // error es de libro contable y no queda nada vivo.
        let err = manager.spawn("1").await.expect_err("estado falla");
        assert!(matches!(err, ProbeError::State(_)), "got {err:?}");
        assert!(manager.live_probes().is_empty(), "sin registro vivo");
        assert!(
            manager
                .shared
                .conns
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty(),
            "sin conexiones"
        );
    }
}
