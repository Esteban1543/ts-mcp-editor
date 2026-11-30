//! Lib del Bot Edicion (tarea 5.1).
//!
//! El binario (`main.rs`, intocable en 5.1) declara sus PROPIOS `mod`s de
//! estos mismos archivos; ESTA lib expone lo mismo como biblioteca para que
//! los tests de integración (`tests/server_offline.rs`,
//! `tests/server_live.rs`) ejerciten el servidor MCP IN-PROCESS (cliente
//! rmcp sobre transporte en memoria) sin pasar por el binario. El código se
//! compila dos veces (bin + lib) a cambio de no tocar `main.rs`; el costo
//! es marginal porque el grueso vive en `bed-conn`/`bed-core`/`rmcp`.
//!
//! Nota de features: los tests usan el cliente rmcp, que llega como
//! dev-dependency con la feature `client` (el binario en producción no la
//! activa).

pub mod cli;
pub mod data;
pub mod enroll;
pub mod error;
pub mod http_auth;
pub mod live;
pub mod perf;
pub mod profiles;
pub mod server;
pub mod tools;
