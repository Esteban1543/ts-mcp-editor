//! Libro contable de probes (tarea 4.1): `probes_state.json` + registro en
//! memoria. Capa PURA: nada de conexiones ni red —
//! [`crate::probe::manager`] compone esto con la fábrica de conexiones y la
//! API de admin.
//!
//! * [`save_state`] escribe ATÓMICAMENTE (archivo temporal + `rename`): un
//!   crash a mitad deja el contenido anterior intacto y jamás un `.tmp`
//!   suelto (el rename consume el temporal; en error se limpia).
//! * [`load_state`] tolera el archivo AUSENTE (lista vacía) y reporta un
//!   archivo CORRUPTO como error (el barrido lo lista en su reporte; jamás
//!   entra en pánico).
//! * [`ProbeBookkeeping`] mantiene el registro VIVO
//!   (`Mutex<HashMap<uid, ProbeRecord>>`) y recalcula el archivo en cada
//!   mutación: contenido del archivo ∪ registro − bajas (escritura atómica).
//!   El barrido de huérfanas es archivo − registro: probes de runs
//!   anteriores (panic/crash) que este proceso no conoce. Los grupos de
//!   server SCRATCH del runner de escenarios (4.3) van al MISMO archivo
//!   (`ProbeState::scratch_groups`): mismo ciclo registra/baja y el barrido
//!   los elimina con force=1.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Un probe registrado: la unidad que se persiste y que el barrido limpia.
///
/// G4: la limpieza va SIEMPRE por `uid`/`cldbid` — el nickname es
/// informativo (solo para diagnosticar huérfanas), jamás una clave de
/// borrado.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeRecord {
    /// uid base64 de la identidad desechable (clave del registro).
    pub uid: String,
    /// Nickname con que entró (`"{prefix} (TESTER-{suffix})"`); INFORMATIVO.
    pub nickname: String,
    /// cldbid en la base de clientes; 0 = nunca se llegó a resolver.
    pub cldbid: u32,
    /// Canales que el probe creó (seguidos con `track_channel`); el cleanup
    /// los borra hijos primero.
    pub created_channels: Vec<u32>,
    /// Grupos de server que el probe RECIBIÓ (seguidos con `track_group` en
    /// la asignación): el cleanup quita la membresía de cada uno ANTES de
    /// `client_db_delete` — en el server REAL el borrado de la fila NO
    /// arrastra las membresías (e2e Fase 7: zombi → `servergroupdel` falla
    /// con 4867 "the target group isn't empty" sin miembros visibles).
    /// `#[serde(default)]`: archivos de runs anteriores (sin el campo)
    /// cargan con la lista vacía.
    #[serde(default)]
    pub assigned_groups: Vec<u32>,
    /// Segundos Unix del registro (diagnóstico de huérfanas viejas).
    pub spawned_at: u64,
}

impl ProbeRecord {
    /// Registro mínimo a partir de un handle de [`Probe`] ya desregistrado:
    /// sirve para REPASOS idempotentes (todo es no-op o éxito con nota).
    #[must_use]
    pub fn minimal(uid: &str, nickname: &str, cldbid: u32) -> Self {
        Self {
            uid: uid.to_owned(),
            nickname: nickname.to_owned(),
            cldbid,
            created_channels: Vec::new(),
            assigned_groups: Vec::new(),
            spawned_at: 0,
        }
    }
}

/// Raíz del archivo `probes_state.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeState {
    pub probes: Vec<ProbeRecord>,
    /// Grupos de server TEMPORALES ("scratch") creados por el runner de
    /// escenarios (4.3) y aún no borrados: el cleanup del caso los borra y
    /// los da de baja; si el proceso muere antes, el barrido de huérfanas
    /// los elimina con force=1 en la pasada siguiente. `#[serde(default)]`:
    /// archivos de runs anteriores (sin el campo) cargan vacíos;
    /// `skip_serializing_if` mantiene el JSON de siempre cuando está vacío.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scratch_groups: Vec<u32>,
}

/// Segundos Unix actuales (0 si el reloj del sistema va mal).
#[must_use]
pub(crate) fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Ruta del temporal de escritura atómica (`<archivo>.tmp`).
fn tmp_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_owned();
    os.push(".tmp");
    PathBuf::from(os)
}

/// Escribe las PROBES de forma atómica (sin grupos scratch — ver
/// [`save_full`]): serializa → escribe `<archivo>.tmp` → `rename` sobre
/// `path`. Crea el directorio padre si falta; si el rename falla, limpia
/// el temporal.
///
/// # Errors
///
/// Cadena con la causa (ruta + mensaje de E/S o serialización); jamás
/// material de identidad (el archivo solo lleva uids/nicknames/clds).
pub fn save_state(path: &Path, probes: &[ProbeRecord]) -> Result<(), String> {
    save_full(path, probes, &[])
}

/// [`save_state`] con los grupos scratch del perfil (forma completa que usa
/// el libro contable; el JSON lleva la sección sólo cuando no está vacía).
///
/// # Errors
///
/// Cadena con la causa (ruta + mensaje de E/S o serialización).
pub fn save_full(
    path: &Path,
    probes: &[ProbeRecord],
    scratch_groups: &[u32],
) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let state = ProbeState {
        probes: probes.to_vec(),
        scratch_groups: scratch_groups.to_vec(),
    };
    let json = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    let tmp = tmp_path(path);
    fs::write(&tmp, json.as_bytes()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(format!("{}: {e}", path.display()))
        }
    }
}

/// Lee el estado COMPLETO (probes + grupos scratch). Archivo ausente →
/// listas vacías (arranque limpio). Archivo corrupto o ilegible → `Err` con
/// la causa; NUNCA entra en pánico.
pub fn load_full(path: &Path) -> Result<(Vec<ProbeRecord>, Vec<u32>), String> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let state: ProbeState = serde_json::from_str(&data)
        .map_err(|e| format!("corrupted probe state {}: {e}", path.display()))?;
    Ok((state.probes, state.scratch_groups))
}

/// Lee las probes del estado (espejo de [`load_full`] para los callers que
/// no llevan grupos scratch).
///
/// # Errors
///
/// Cadena con la causa si el archivo es corrupto o ilegible.
pub fn load_state(path: &Path) -> Result<Vec<ProbeRecord>, String> {
    load_full(path).map(|(probes, _)| probes)
}

/// Libro contable: registro vivo de probes de ESTE proceso + el archivo de
/// estado persistente (para barrer huérfanas de runs muertos).
///
/// Cada mutación se persiste: nuevo contenido del archivo = contenido
/// anterior ∪ registro vivo − bajas. Así las huérfanas del archivo sobreviven
/// cualquier escritura del registro hasta que el barrido las elimina.
pub struct ProbeBookkeeping {
    state_path: PathBuf,
    registry: Mutex<HashMap<String, ProbeRecord>>,
    /// Grupos scratch seguidos por ESTE proceso (patrón `track_channel` con
    /// deberes del caller: el runner los registra tras crearlos y los da de
    /// baja tras borrarlos; el barrido elimina los que queden en el archivo).
    scratch: Mutex<Vec<u32>>,
}

impl ProbeBookkeeping {
    #[must_use]
    pub fn new(state_path: PathBuf) -> Self {
        Self {
            state_path,
            registry: Mutex::new(HashMap::new()),
            scratch: Mutex::new(Vec::new()),
        }
    }

    fn registry_lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, ProbeRecord>> {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn scratch_lock(&self) -> std::sync::MutexGuard<'_, Vec<u32>> {
        self.scratch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Reescribe el archivo: contenido actual ∪ registro vivo −
    /// `remove_uids`, y grupos scratch ∪ registro vivo de scratch −
    /// `remove_scratch`. Escritura atómica ([`save_full`]).
    ///
    /// Archivo corrupto → se IGNORA el contenido previo (el nuevo estado es
    /// el registro vivo): un archivo ilegible no se puede fusionar y el
    /// barrido no pierde nada porque su plan venía de la misma lectura
    /// fallida. Se avisa por log.
    fn persist(&self, remove_uids: &[&str], remove_scratch: &[u32]) -> Result<(), String> {
        let (mut file, mut file_scratch) = match load_full(&self.state_path) {
            Ok(state) => state,
            Err(cause) => {
                tracing::warn!(
                    %cause,
                    "probes_state.json ilegible: se reescribe con el registro vivo"
                );
                (Vec::new(), Vec::new())
            }
        };
        for record in self.registry_lock().values() {
            file.retain(|r| r.uid != record.uid);
            file.push(record.clone());
        }
        for uid in remove_uids {
            file.retain(|r| r.uid != *uid);
        }
        for sgid in self.scratch_lock().iter() {
            if !file_scratch.contains(sgid) {
                file_scratch.push(*sgid);
            }
        }
        file_scratch.retain(|sgid| !remove_scratch.contains(sgid));
        save_full(&self.state_path, &file, &file_scratch)
    }

    /// Registra (o sustituye) un probe en el registro vivo y persiste. Si
    /// la escritura falla se REVIERTE la entrada (un spawn fallido no deja
    /// nada ni en memoria ni en archivo).
    ///
    /// # Errors
    /// [`String`] con la causa de la escritura fallida.
    pub fn register(&self, record: ProbeRecord) -> Result<(), String> {
        let previous = self
            .registry_lock()
            .insert(record.uid.clone(), record.clone());
        if let Err(cause) = self.persist(&[], &[]) {
            let mut registry = self.registry_lock();
            match previous {
                Some(previous) => {
                    registry.insert(record.uid, previous);
                }
                None => {
                    registry.remove(&record.uid);
                }
            }
            return Err(cause);
        }
        Ok(())
    }

    /// Actualiza el cldbid resuelto tras conectar (y persiste). `false` si
    /// el uid no está registrado; si la escritura falla se revierte.
    ///
    /// # Errors
    /// [`String`] con la causa de la escritura fallida.
    pub fn update_cldbid(&self, uid: &str, cldbid: u32) -> Result<bool, String> {
        let previous = self.registry_lock().get_mut(uid).map(|record| {
            let previous = record.cldbid;
            record.cldbid = cldbid;
            previous
        });
        let Some(previous) = previous else {
            return Ok(false);
        };
        if let Err(cause) = self.persist(&[], &[]) {
            self.registry_lock()
                .get_mut(uid)
                .expect("se revirtió solo el valor")
                .cldbid = previous;
            return Err(cause);
        }
        Ok(true)
    }

    /// Sigue un canal que el probe creó (sin duplicados; orden de alta) y
    /// persiste. El cleanup lo borrará hijos primero. Si la escritura falla
    /// se revierte el alta.
    ///
    /// # Errors
    /// [`String`] con uid desconocido o fallo de escritura.
    pub fn track_channel(&self, uid: &str, cid: u32) -> Result<(), String> {
        let added = {
            let mut registry = self.registry_lock();
            let Some(record) = registry.get_mut(uid) else {
                return Err(format!("unknown probe uid: {uid}"));
            };
            if record.created_channels.contains(&cid) {
                None
            } else {
                record.created_channels.push(cid);
                Some(cid)
            }
        };
        if let Err(cause) = self.persist(&[], &[]) {
            if let Some(cid) = added {
                self.registry_lock()
                    .get_mut(uid)
                    .expect("se revierte solo el alta")
                    .created_channels
                    .retain(|tracked| *tracked != cid);
            }
            return Err(cause);
        }
        Ok(())
    }

    /// Sigue un grupo de server que el probe RECIBIÓ (sin duplicados; orden
    /// de alta) y persiste. El cleanup quitará la membresía de cada grupo
    /// seguido ANTES de `client_db_delete`: en el server REAL ese borrado NO
    /// arrastra las filas de membresía y una membresía sin quitar deja el
    /// grupo "no vacío" para `servergroupdel` sin miembros visibles
    /// (e2e Fase 7, error 4867). Si la escritura falla se revierte el alta.
    ///
    /// # Errors
    /// [`String`] con uid desconocido o fallo de escritura.
    pub fn track_group(&self, uid: &str, sgid: u32) -> Result<(), String> {
        let added = {
            let mut registry = self.registry_lock();
            let Some(record) = registry.get_mut(uid) else {
                return Err(format!("unknown probe uid: {uid}"));
            };
            if record.assigned_groups.contains(&sgid) {
                None
            } else {
                record.assigned_groups.push(sgid);
                Some(sgid)
            }
        };
        if let Err(cause) = self.persist(&[], &[]) {
            if let Some(sgid) = added {
                self.registry_lock()
                    .get_mut(uid)
                    .expect("se revierte solo el alta")
                    .assigned_groups
                    .retain(|tracked| *tracked != sgid);
            }
            return Err(cause);
        }
        Ok(())
    }

    /// Da de baja un probe del registro vivo y del archivo. `None` si no
    /// estaba (repaso idempotente).
    ///
    /// # Errors
    /// [`String`] si la escritura del archivo falla.
    pub fn unregister(&self, uid: &str) -> Result<Option<ProbeRecord>, String> {
        let removed = self.registry_lock().remove(uid);
        self.persist(&[uid], &[])?;
        Ok(removed)
    }

    /// Sigue un grupo de server SCRATCH creado por el runner de escenarios
    /// (patrón `track_channel`): queda en el registro vivo y en el archivo
    /// para que el cleanup del caso lo borre — o el barrido de huérfanas si
    /// el proceso muere antes. Si la escritura falla se revierte el alta.
    ///
    /// # Errors
    /// [`String`] con fallo de escritura.
    pub fn track_scratch_group(&self, sgid: u32) -> Result<(), String> {
        let added = {
            let mut scratch = self.scratch_lock();
            if scratch.contains(&sgid) {
                None
            } else {
                scratch.push(sgid);
                Some(sgid)
            }
        };
        if let Err(cause) = self.persist(&[], &[]) {
            if added.is_some() {
                self.scratch_lock().retain(|tracked| *tracked != sgid);
            }
            return Err(cause);
        }
        Ok(())
    }

    /// Da de baja un grupo scratch ya BORRADO del server (registro vivo y
    /// archivo). `false` si no estaba (repaso idempotente).
    ///
    /// # Errors
    /// [`String`] si la escritura del archivo falla (el sgid SIGUE registrado
    /// para que el barrido lo repase).
    pub fn untrack_scratch_group(&self, sgid: u32) -> Result<bool, String> {
        let had = self.scratch_lock().contains(&sgid);
        self.scratch_lock().retain(|tracked| *tracked != sgid);
        self.persist(&[], &[sgid])?;
        Ok(had)
    }

    /// Grupos scratch VIGENTES: los del archivo (incluye huérfanos de runs
    /// muertos) ∪ el registro vivo de este proceso. Es la lista que barre
    /// [`super::manager`] con `delete_group force=1`.
    #[must_use]
    pub fn scratch_groups(&self) -> Vec<u32> {
        let mut out = match load_full(&self.state_path) {
            Ok((_, scratch)) => scratch,
            Err(cause) => {
                tracing::warn!(
                    %cause,
                    "probes_state.json ilegible para los scratch: sólo el registro vivo"
                );
                Vec::new()
            }
        };
        for sgid in self.scratch_lock().iter() {
            if !out.contains(sgid) {
                out.push(*sgid);
            }
        }
        out.sort_unstable();
        out
    }

    /// Copia del registro de un uid vivo, si está.
    #[must_use]
    pub fn get(&self, uid: &str) -> Option<ProbeRecord> {
        self.registry_lock().get(uid).cloned()
    }

    /// Registros vivos (orden del HashMap: consumir como conjunto).
    #[must_use]
    pub fn live_records(&self) -> Vec<ProbeRecord> {
        self.registry_lock().values().cloned().collect()
    }

    /// uids del registro vivo.
    #[must_use]
    pub fn live_uids(&self) -> HashSet<String> {
        self.registry_lock().keys().cloned().collect()
    }

    /// Plan del barrido: registros del archivo que el registro vivo NO
    /// conoce (probes muertos con el proceso anterior) + los errores de
    /// lectura (archivo corrupto → vacío + error, sin pánico).
    #[must_use]
    pub fn sweep_plan(&self) -> (Vec<ProbeRecord>, Vec<String>) {
        match load_state(&self.state_path) {
            Ok(records) => {
                let live = self.live_uids();
                let orphans = records.into_iter().filter(|r| !live.contains(&r.uid));
                (orphans.collect(), Vec::new())
            }
            Err(cause) => (Vec::new(), vec![cause]),
        }
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    //! TempDir mínimo compartido por los tests del módulo probe (sin
    //! dependencias nuevas: patrón del `test_util` de bed-conn 1.4).

    use std::fs;
    use std::path::{Path, PathBuf};

    /// Directorio temporal único, borrado al hacer Drop (también en pánico).
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bed-core-probe-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("creating temp dir");
            Self(dir)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::TempDir;
    use super::*;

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

    // ---- state: roundtrip, atomicidad, tolerancia a corrupción ----

    /// Guardar → leer devuelve EXACTAMENTE lo escrito (roundtrip serde),
    /// incluido `assigned_groups`.
    #[test]
    fn state_roundtrip() {
        let dir = TempDir::new("state-roundtrip");
        let path = dir.path().join("nested").join("probes_state.json");
        let probes = vec![
            record("a", 11, &[5, 6]),
            record_with_groups("b", 0, &[21, 33]),
        ];
        save_state(&path, &probes).expect("save");
        let loaded = load_state(&path).expect("load");
        assert_eq!(loaded, probes);
    }

    /// `#[serde(default)]`: un `probes_state.json` de un run ANTERIOR (sin
    /// el campo `assigned_groups`) carga con la lista vacía — el archivo
    /// viejo no se invalida.
    #[test]
    fn state_sin_assigned_groups_carga_con_lista_vacia() {
        let dir = TempDir::new("state-old-schema");
        let path = dir.path().join("probes_state.json");
        // Esquema viejo exacto (pre-fix): sin assigned_groups.
        std::fs::write(
            &path,
            r#"{"probes":[{"uid":"old","nickname":"Bot Edicion (TESTER-old)",
                "cldbid":77,"created_channels":[5],"spawned_at":1700000000}]}"#,
        )
        .unwrap();
        let loaded = load_state(&path).expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].uid, "old");
        assert_eq!(loaded[0].cldbid, 77);
        assert!(loaded[0].assigned_groups.is_empty(), "default vacío");
    }

    /// Escritura atómica: tras `save_state` no queda ningún `.tmp` suelto.
    #[test]
    fn save_is_atomic_no_tmp_left() {
        let dir = TempDir::new("state-atomic");
        let path = dir.path().join("probes_state.json");
        save_state(&path, &[record("a", 1, &[])]).expect("save");
        let tmp = dir.path().join("probes_state.json.tmp");
        assert!(!tmp.exists(), "el rename consumió el temporal");
        // Reescritura sobre archivo existente: el .tmp tampoco queda.
        save_state(&path, &[record("b", 2, &[])]).expect("resave");
        assert!(!tmp.exists());
        assert_eq!(load_state(&path).expect("load").len(), 1);
    }

    /// Archivo ausente → lista vacía, SIN error (arranque limpio).
    #[test]
    fn load_missing_file_is_empty() {
        let dir = TempDir::new("state-missing");
        let path = dir.path().join("nope.json");
        assert_eq!(load_state(&path).expect("missing is empty"), Vec::new());
    }

    /// Archivo corrupto → error NOMBRANDO la ruta (el barrido lo reporta;
    /// jamás pánico).
    #[test]
    fn load_corrupted_file_errors_with_path() {
        let dir = TempDir::new("state-corrupt");
        let path = dir.path().join("probes_state.json");
        std::fs::write(&path, b"{ this is not json").unwrap();
        let err = load_state(&path).expect_err("corrupto es error");
        assert!(
            err.contains(path.to_string_lossy().as_ref()),
            "el error nombra la ruta: {err}"
        );
    }

    // ---- bookkeeping: registro vivo ↔ archivo ----

    /// `register` persiste en el archivo (la mutación escribe SIEMPRE).
    #[test]
    fn register_persists_to_file() {
        let dir = TempDir::new("bk-register");
        let book = ProbeBookkeeping::new(dir.path().join("probes_state.json"));
        book.register(record("live", 7, &[])).expect("register");
        let file = load_state(&book_path(&dir)).expect("load");
        assert_eq!(file.len(), 1);
        assert_eq!(file[0].uid, "live");
        assert_eq!(file[0].cldbid, 7);
    }

    /// `update_cldbid` refleja el nuevo cldbid en registro y archivo;
    /// uid desconocido → `false` (sin tocar nada).
    #[test]
    fn update_cldbid_persists_and_rejects_unknown_uid() {
        let dir = TempDir::new("bk-cldbid");
        let book = ProbeBookkeeping::new(book_path(&dir));
        book.register(record("a", 0, &[])).expect("register");
        assert!(book.update_cldbid("a", 42).expect("update"));
        assert_eq!(book.get("a").expect("vivo").cldbid, 42);
        let file = load_state(&book_path(&dir)).expect("load");
        assert_eq!(file[0].cldbid, 42, "archivo actualizado");
        assert!(
            !book.update_cldbid("desconocido", 1).expect("update"),
            "uid desconocido → false"
        );
    }

    /// `track_channel` añade sin duplicados y persiste; uid desconocido →
    /// error claro (las acciones de 4.2 lo muestran).
    #[test]
    fn track_channel_dedups_and_rejects_unknown_uid() {
        let dir = TempDir::new("bk-track");
        let book = ProbeBookkeeping::new(book_path(&dir));
        let err = book.track_channel("nadie", 5).expect_err("uid desconocido");
        assert!(err.contains("unknown probe uid"), "got: {err}");

        book.register(record("a", 3, &[])).expect("register");
        book.track_channel("a", 5).expect("track");
        book.track_channel("a", 5).expect("track duplicado");
        book.track_channel("a", 7).expect("track");
        assert_eq!(book.get("a").expect("vivo").created_channels, vec![5, 7]);
        let file = load_state(&book_path(&dir)).expect("load");
        assert_eq!(file[0].created_channels, vec![5, 7], "persistido");
    }

    /// `track_group` (espejo de `track_channel`): añade sin duplicados y
    /// persiste en el archivo; uid desconocido → error claro. El cleanup usa
    /// esta lista para quitar membresías ANTES del `client_db_delete`.
    #[test]
    fn track_group_dedups_and_rejects_unknown_uid() {
        let dir = TempDir::new("bk-track-group");
        let book = ProbeBookkeeping::new(book_path(&dir));
        let err = book.track_group("nadie", 5).expect_err("uid desconocido");
        assert!(err.contains("unknown probe uid"), "got: {err}");

        book.register(record("a", 3, &[])).expect("register");
        book.track_group("a", 21).expect("track");
        book.track_group("a", 21).expect("track duplicado");
        book.track_group("a", 33).expect("track");
        assert_eq!(book.get("a").expect("vivo").assigned_groups, vec![21, 33]);
        let file = load_state(&book_path(&dir)).expect("load");
        assert_eq!(file[0].assigned_groups, vec![21, 33], "persistido");
    }

    /// `unregister` quita del registro vivo Y del archivo; uid ausente →
    /// `None` sin efectos (repaso idempotente).
    #[test]
    fn unregister_removes_from_registry_and_file() {
        let dir = TempDir::new("bk-unregister");
        let book = ProbeBookkeeping::new(book_path(&dir));
        book.register(record("a", 3, &[])).expect("register");
        assert!(book.unregister("a").expect("unregister").is_some());
        assert!(book.get("a").is_none());
        assert!(
            load_state(&book_path(&dir)).expect("load").is_empty(),
            "el archivo quedó sin la entrada"
        );
        assert!(book.unregister("a").expect("repaso").is_none());
    }

    // ---- sweep_plan: archivo − registro ----

    /// Plan del barrido: solo las entradas del archivo que el registro vivo
    /// NO conoce; una huérfana preexistente SOBREVIVE las escrituras del
    /// registro (persist = archivo ∪ registro − bajas).
    #[test]
    fn sweep_plan_returns_only_file_orphans() {
        let dir = TempDir::new("bk-sweep-plan");
        let book = ProbeBookkeeping::new(book_path(&dir));
        let live = record("live", 7, &[]);
        let orphan = record("orphan", 9, &[5]);

        // El archivo nace con live + orphan (estado de un run anterior que
        // murió dejando a `orphan` registrado).
        save_state(&book_path(&dir), &[live.clone(), orphan.clone()]).expect("seed file");
        // El run actual registra `live`: la huérfana NO se pierde.
        book.register(live).expect("register");

        let (orphans, errors) = book.sweep_plan();
        assert!(errors.is_empty());
        assert_eq!(orphans, vec![orphan], "solo la huérfana");
    }

    /// Archivo corrupto → plan vacío + el error para el `SweepReport`
    /// (sin pánico; el barrido informa y continúa).
    #[test]
    fn sweep_plan_reports_corruption() {
        let dir = TempDir::new("bk-sweep-corrupt");
        std::fs::write(book_path(&dir), b"garbage{{").unwrap();
        let book = ProbeBookkeeping::new(book_path(&dir));
        let (orphans, errors) = book.sweep_plan();
        assert!(orphans.is_empty());
        assert_eq!(errors.len(), 1, "el error va al reporte");
        assert!(
            errors[0].contains("corrupted"),
            "la causa es la corrupción: {}",
            errors[0]
        );
    }

    /// Ruta del archivo de estado dentro del TempDir del test.
    fn book_path(dir: &TempDir) -> std::path::PathBuf {
        dir.path().join("probes_state.json")
    }

    // ---- scratch groups: registro vivo ↔ archivo ----

    /// `track_scratch_group` / `untrack_scratch_group` (patrón
    /// `track_channel`): dedup, persistencia en el archivo y baja; la
    /// lectura `scratch_groups` une archivo ∪ registro vivo.
    #[test]
    fn scratch_groups_se_siguen_y_se_dan_de_baja() {
        let dir = TempDir::new("bk-scratch");
        let book = ProbeBookkeeping::new(book_path(&dir));

        book.track_scratch_group(41).expect("track");
        book.track_scratch_group(41).expect("track duplicado");
        book.track_scratch_group(43).expect("track");
        assert_eq!(book.scratch_groups(), vec![41, 43]);

        let file = load_full(&book_path(&dir)).expect("load");
        assert_eq!(file.1, vec![41, 43], "persistido en el archivo");

        book.untrack_scratch_group(41).expect("untrack");
        assert!(
            !book.untrack_scratch_group(41).expect("repaso"),
            "segunda baja = no estaba (idempotente)"
        );
        assert_eq!(book.scratch_groups(), vec![43], "solo el 43 sigue");
        assert_eq!(
            load_full(&book_path(&dir)).expect("load").1,
            vec![43],
            "la baja también persiste"
        );
    }

    /// Un `probes_state.json` de un run ANTERIOR (sin la sección
    /// `scratch_groups`) carga igual y no pierde las probes: el archivo
    /// viejo no se invalida (`#[serde(default)]` + `skip_serializing_if`).
    #[test]
    fn state_sin_scratch_groups_carga_igual() {
        let dir = TempDir::new("state-old-schema-scratch");
        let path = book_path(&dir);
        std::fs::write(
            &path,
            r#"{"probes":[{"uid":"old","nickname":"Bot Edicion (TESTER-old)",
                "cldbid":7,"created_channels":[],"spawned_at":1700000000}]}"#,
        )
        .unwrap();
        let (probes, scratch) = load_full(&path).expect("load");
        assert_eq!(probes.len(), 1);
        assert!(scratch.is_empty(), "default vacío");
        // Y un guardado posterior no AÑADE la sección vacía al JSON.
        save_state(&path, &probes).expect("save");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("scratch_groups"),
            "sección vacía omitida: {text}"
        );
    }

    /// Los scratch del archivo sobreviven escrituras del registro vivo
    /// (persist = archivo ∪ registro − bajas) hasta su baja explícita.
    #[test]
    fn scratch_groups_sobreviven_persist_de_probes() {
        let dir = TempDir::new("bk-scratch-merge");
        let book = ProbeBookkeeping::new(book_path(&dir));
        book.track_scratch_group(77).expect("track");
        book.register(record("live", 3, &[])).expect("register");
        book.track_group("live", 12).expect("track group");

        assert_eq!(
            book.scratch_groups(),
            vec![77],
            "el scratch sigue tras mutar probes"
        );
        book.untrack_scratch_group(77).expect("untrack");
        assert!(book.scratch_groups().is_empty());
    }
}
