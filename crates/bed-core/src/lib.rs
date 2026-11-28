//! Dominio del Bot Edicion (FASE 2 del plan).
//!
//! `model.rs` está CONGELADO por el orquestador (los tipos son el contrato
//! entre tareas paralelas; cambios solo vía orquestador). El resto de módulos
//! se rellenan en sus tareas: `api`+`fake` (2.1), `catalog` (2.3), `resolve`
//! (2.4), `validate` (2.5), `guards` (2.6), `explain` (2.7).

pub mod api;
pub mod audit;
pub mod catalog;
pub mod diff;
pub mod executor;
pub mod explain;
pub mod fake;
pub mod guards;
pub mod live;
pub mod model;
pub mod planner;
pub mod probe;
pub mod resolve;
pub mod snapshot;
pub mod templates;
pub mod validate;
