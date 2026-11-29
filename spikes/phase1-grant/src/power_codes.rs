//! Modo `power-codes` — preguntas 0.5, 0.6 y 0.8 con probes de bajo poder.
//!
//! * 0.5: con una probe INVITADA (solo Guest), ¿qué devuelven denegados
//!   `servergroupaddclient`, `servergroupdelclient`,
//!   `setclientchannelgroup` y `clientaddperm`? ¿2568 con `failed_permid`?
//!   ¿QUÉ permiso nombra cada uno? ¿Alguna vez el bit 0x8000?
//! * 0.6: self vs other — una probe con `i_server_group_self_add_power`
//!   alta ¿puede añadirse a sí misma un grupo con needed bajo y NO
//!   añadírselo a otra? ¿Y al revés con `i_group_member_add_power`?
//!   (HALLAZGO: primero pasa una COMPUERTA de cliente — sin
//!   `i_client_permission_modify_power` TODO deniega con
//!   failed_permid=202; los grupos del actor la llevan como base.)
//! * 0.8: qué PAR de poderes rige member-add. Los grupos objetivo llevan
//!   AMBOS needed (`i_group_needed_member_add_power` e
//!   `i_server_group_needed_member_add_power`) al MISMO número (50/75) y
//!   cada actor lleva UN solo poder → el veredicto dice si el server exige
//!   el par i_group, el par i_server_group, el máximo de ambos o cualquiera.
//!
//! TECHO DE ESCRITURA (hallazgo de los runs 1–2): el EDITOR tiene
//! i_permission_modify_power=75 y NO puede escribir valores >75: ni
//! needed=100 en un grupo objetivo ni i_permission_modify_power=100 en un
//! grupo propio — ambos fallan con 2568/failed_permid=197.
//!
//! Máximo 3 conexiones simultáneas: admin + 2 probes.

use std::collections::HashMap;

use bed_conn::codec::{CommandBuilder, Part};
use bed_conn::error::TsError;
use bed_core::api::{ApiError, ServerApi};
use bed_core::live::LiveServerApi;
use bed_core::model::{ChannelProps, GroupKind, PermTarget};
use bed_core::probe::{Probe, ProbeError};

use crate::{Ctx, TEST, describe_denial, entry, perm_names};

/// Poder del grupo del ACTOR (por encima del needed 50; 75 es el TECHO
/// escribible por el EDITOR: su grant propio es 75).
const ACTOR_POWER: i64 = 75;
/// Poder BAJO del actor en el tramo final de la matriz (50 < 75 → denegado
/// esperado: semántica de la comparación).
const ACTOR_POWER_LOW: i64 = 50;
/// COMPUERTA de cliente que TODO actor de member-add necesita
/// (failed_permid=202 sin ella, hallazgo del run 1): la llevan TODOS los
/// grupos del actor como base.
const GATE_PERM: &str = "i_client_permission_modify_power";
const GATE_VALUE: i64 = 75;

/// Una fila del experimento 0.8 (matriz actor × grupo objetivo).
struct MatrixRow {
    actor: &'static str,
    group: &'static str,
    needed: &'static str,
    needed_value: i64,
    verdict: String,
}

pub(crate) async fn run(ctx: &Ctx) -> Result<(), String> {
    crate::sweep_leftovers(ctx).await;

    let api = &ctx.api;

    // Los nombres de poder que este server conoce (con sus ids): la
    // existencia de cada uno ya es hallazgo para el diseño.
    let names = perm_names(api).await?;
    println!("== ids de los poderes en permissionlist (existencia por nombre) ==");
    for name in [
        GATE_PERM,
        "i_client_needed_permission_modify_power",
        "i_group_member_add_power",
        "i_group_needed_member_add_power",
        "i_server_group_member_add_power",
        "i_server_group_needed_member_add_power",
        "i_server_group_self_add_power",
    ] {
        println!(
            "   {} → {}",
            name,
            match names.iter().find(|(_, n)| n.as_str() == name) {
                Some((id, _)) => format!("permid {id}"),
                None => "AUSENTE en permissionlist".to_owned(),
            }
        );
    }

    // Entidades del experimento.
    let chan = api
        .create_channel(
            &format!("{TEST} p5-chan"),
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .map_err(|e| format!("create_channel: {e}"))?;
    // TECHO DE ESCRITURA, puesto a prueba AQUÍ (hallazgo de los runs 1–2):
    // el EDITOR tiene i_permission_modify_power=75 y NO puede escribir
    // valores >75. Dos intentos dedicados con un grupo desechable:
    let ceil_a = {
        let sgid = api
            .create_group(GroupKind::Server, &format!("{TEST} p5-ceil-a"), Some(1))
            .await
            .map_err(|e| format!("create_group ceil-a: {e}"))?;
        let r = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid },
                &[entry("i_group_needed_member_add_power", 100)],
            )
            .await;
        let _ = api.delete_group(GroupKind::Server, sgid, true).await;
        r
    };
    println!(
        "== techo (a) needed=100 en un grupo nuevo → {}",
        match &ceil_a {
            Ok(()) => "ACEPTADO (no esperado)".to_owned(),
            Err(e) => format!("denegado: {e}"),
        }
    );
    let ceil_b = {
        let sgid = api
            .create_group(GroupKind::Server, &format!("{TEST} p5-ceil-b"), Some(1))
            .await
            .map_err(|e| format!("create_group ceil-b: {e}"))?;
        let r = api
            .set_permissions(
                &PermTarget::ServerGroup { sgid },
                &[entry("i_permission_modify_power", 100)],
            )
            .await;
        let _ = api.delete_group(GroupKind::Server, sgid, true).await;
        r
    };
    println!(
        "== techo (b) i_permission_modify_power=100 en grupo propio → {}",
        match &ceil_b {
            Ok(()) => "ACEPTADO (no esperado)".to_owned(),
            Err(e) => format!("denegado: {e}"),
        }
    );
    let cgrp = api
        .create_group(GroupKind::Channel, &format!("{TEST} p5-cgrp"), Some(1))
        .await
        .map_err(|e| format!("create_group(Channel): {e}"))?;
    // Objetivos con AMBOS needed al MISMO número (50/75): el veredicto de un
    // actor con UN solo poder dice qué par(es) exige el server.
    let t50 = target_group(api, "p5-t50", 50).await?;
    let t75 = target_group(api, "p5-t75", 75).await?;
    let a_self = actor_group(api, "p5-self", "i_server_group_self_add_power", ACTOR_POWER).await?;
    let a_i = actor_group(api, "p5-ai", "i_group_member_add_power", ACTOR_POWER).await?;
    let a_i_low = actor_group(
        api,
        "p5-ai-low",
        "i_group_member_add_power",
        ACTOR_POWER_LOW,
    )
    .await?;
    let a_s = actor_group(api, "p5-as", "i_server_group_member_add_power", ACTOR_POWER).await?;

    // Dos probes: actor y víctima.
    let actor = ctx
        .manager
        .spawn("p5a")
        .await
        .map_err(|e| format!("spawn actor: {e}"))?;
    let victim = ctx
        .manager
        .spawn("p5b")
        .await
        .map_err(|e| format!("spawn victim: {e}"))?;
    for (tag, p) in [("actor", &actor), ("víctima", &victim)] {
        if p.cldbid == 0 {
            return Err(format!("la probe {tag} no resolvió cldbid"));
        }
    }
    println!(
        "== probes: actor cldbid={} «{}», víctima cldbid={} «{}» ==",
        actor.cldbid, actor.nickname, victim.cldbid, victim.nickname
    );

    // Membresías causadas por los experimentos (el admin las quita al final:
    // las probes NO pueden y el cleanup del gestor no las conoce).
    let mut memberships: Vec<(u32, u32)> = Vec::new();

    // ------------------------------------------------------------------
    // 0.5 — acciones de rango DENEGADAS para una invitada
    // ------------------------------------------------------------------
    println!("== 0.5 invitada (solo Guest) intentando acciones de rango ==");
    let attempts: [(&str, CommandBuilder); 4] = [
        (
            "servergroupaddclient",
            CommandBuilder::new("servergroupaddclient")
                .arg("sgid", t50)
                .arg("cldbid", victim.cldbid),
        ),
        (
            "servergroupdelclient",
            CommandBuilder::new("servergroupdelclient")
                .arg("sgid", t50)
                .arg("cldbid", victim.cldbid),
        ),
        (
            "setclientchannelgroup",
            CommandBuilder::new("setclientchannelgroup")
                .arg("cgid", cgrp)
                .arg("cid", chan)
                .arg("cldbid", victim.cldbid),
        ),
        (
            "clientaddperm",
            CommandBuilder::new("clientaddperm")
                .arg("cldbid", victim.cldbid)
                .arg("permsid", "i_client_talk_power")
                .arg("permvalue", 100)
                .arg("permskip", 0),
        ),
    ];
    for (what, cmd) in attempts {
        match crate::patient_exec(&actor, cmd).await {
            Ok(_) => println!("   [{what}] ALLOWED (¡INESPERADO para una invitada!)"),
            Err(e) => println!("   [{what}] {}", describe_denial(&e, &names)),
        }
    }

    // ------------------------------------------------------------------
    // 0.6 — self vs other (mismo grupo objetivo t50, needed=50)
    // ------------------------------------------------------------------
    println!(
        "== 0.6 self vs other (grupo objetivo t50; TODOS los grupos del actor llevan la compuerta {GATE_PERM}={GATE_VALUE}) =="
    );

    // (a) actor con SOLO i_server_group_self_add_power=75 (+ compuerta).
    actor
        .assign_groups(&[a_self])
        .await
        .map_err(|e| format!("assign a_self: {e}"))?;
    let self_add = add_member(&actor, t50, actor.cldbid).await;
    if self_add.is_ok() {
        memberships.push((t50, actor.cldbid));
    }
    println!(
        "   [i_server_group_self_add_power=75] AÑADIRSE A SÍ MISMA → {}",
        verdict(&self_add, &names)
    );
    let other_add = add_member(&actor, t50, victim.cldbid).await;
    if other_add.is_ok() {
        memberships.push((t50, victim.cldbid));
    }
    println!(
        "   [i_server_group_self_add_power=75] AÑADIR A OTRA → {}",
        verdict(&other_add, &names)
    );
    api.set_server_group_member(a_self, actor.cldbid, false)
        .await
        .map_err(|e| format!("quitar a_self: {e}"))?;

    // (b) actor con SOLO i_group_member_add_power=75 (+ compuerta).
    actor
        .assign_groups(&[a_i])
        .await
        .map_err(|e| format!("assign a_i: {e}"))?;
    let self_add2 = add_member(&actor, t50, actor.cldbid).await;
    if self_add2.is_ok() {
        memberships.push((t50, actor.cldbid));
    }
    println!(
        "   [i_group_member_add_power=75] AÑADIRSE A SÍ MISMA → {}",
        verdict(&self_add2, &names)
    );
    let other_add2 = add_member(&actor, t50, victim.cldbid).await;
    if other_add2.is_ok() {
        memberships.push((t50, victim.cldbid));
    }
    println!(
        "   [i_group_member_add_power=75] AÑADIR A OTRA → {}",
        verdict(&other_add2, &names)
    );

    // ------------------------------------------------------------------
    // 0.8 — matriz de pares de poder para member-add
    // ------------------------------------------------------------------
    println!("== 0.8 matriz actor × grupo objetivo (member-add de la VÍCTIMA) ==");
    // Limpia las membresías de 0.6 para que la matriz parta de cero.
    drain_memberships(api, &mut memberships).await;

    let mut matrix: Vec<MatrixRow> = Vec::new();
    for (actor_tag, power_sgid) in [
        ("i_group_member_add_power=75", a_i),
        ("i_server_group_member_add_power=75", a_s),
        ("i_group_member_add_power=50", a_i_low),
    ] {
        // El actor lleva SOLO el grupo de poder del tramo actual (a_i ya
        // está del 0.6b: la asignación tolera 531 «already a member»).
        assign_tolerant(api, power_sgid, actor.cldbid, actor_tag).await?;
        for (group_name, sgid, needed_value) in [("p5-t50", t50, 50), ("p5-t75", t75, 75)] {
            let r = add_member(&actor, sgid, victim.cldbid).await;
            if r.is_ok() {
                memberships.push((sgid, victim.cldbid));
            }
            let v = verdict(&r, &names);
            println!(
                "   [actor {actor_tag}] víctima → {group_name} (ambos needed={needed_value}) → {v}"
            );
            matrix.push(MatrixRow {
                actor: actor_tag,
                group: group_name,
                needed: "i_group_needed + i_server_group_needed",
                needed_value,
                verdict: v,
            });
        }
        api.set_server_group_member(power_sgid, actor.cldbid, false)
            .await
            .map_err(|e| format!("quitar {actor_tag}: {e}"))?;
    }

    // ------------------------------------------------------------------
    // Limpieza y verificación
    // ------------------------------------------------------------------
    drain_memberships(api, &mut memberships).await;
    victim
        .cleanup()
        .await
        .map_err(|e| format!("cleanup víctima: {e}"))?;
    actor
        .cleanup()
        .await
        .map_err(|e| format!("cleanup actor: {e}"))?;
    api.delete_channel(chan, true)
        .await
        .map_err(|e| format!("delete_channel: {e}"))?;
    for sgid in [t50, t75, a_i, a_i_low, a_s, a_self] {
        api.delete_group(GroupKind::Server, sgid, true)
            .await
            .map_err(|e| format!("delete_group: {e}"))?;
    }
    api.delete_group(GroupKind::Channel, cgrp, true)
        .await
        .map_err(|e| format!("delete_group(Channel): {e}"))?;

    println!("== resumen 0.8 (matriz member-add) ==");
    for row in &matrix {
        println!(
            "   actor {} + víctima → {} ({}={}) : {}",
            row.actor, row.group, row.needed, row.needed_value, row.verdict
        );
    }

    crate::sweep_and_verify(ctx).await
}

/// `servergroupaddclient` por la conexión de la probe, con PACING y un
/// reintento ante 3331 (el antiflood de TeaSpeak cuenta los denegados:
/// [`crate::patient_exec`]).
async fn add_member(actor: &Probe, sgid: u32, cldbid: u32) -> Result<Vec<Part>, ProbeError> {
    let cmd = CommandBuilder::new("servergroupaddclient")
        .arg("sgid", sgid)
        .arg("cldbid", cldbid);
    crate::patient_exec(actor, cmd).await
}

/// Veredicto compacto de un intento de probe.
fn verdict(r: &Result<Vec<Part>, ProbeError>, names: &HashMap<u32, String>) -> String {
    match r {
        Ok(_) => "ALLOWED (error id=0)".to_owned(),
        Err(e) => describe_denial(e, names),
    }
}

/// Asignación tolerante: «already a member» (531) NO es error.
async fn assign_tolerant(
    api: &LiveServerApi,
    sgid: u32,
    cldbid: u32,
    what: &str,
) -> Result<(), String> {
    match api.set_server_group_member(sgid, cldbid, true).await {
        Ok(()) => Ok(()),
        Err(ApiError::Server(TsError::Command { id: 531, .. })) => Ok(()),
        Err(e) => Err(format!("asignar {what}: {e}")),
    }
}

/// Grupo ACTOR: la compuerta de cliente (`GATE_PERM`) + UN poder.
async fn actor_group(
    api: &LiveServerApi,
    tag: &str,
    power: &str,
    value: i64,
) -> Result<u32, String> {
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} {tag}"), Some(1))
        .await
        .map_err(|e| format!("create_group {tag}: {e}"))?;
    api.set_permissions(
        &PermTarget::ServerGroup { sgid },
        &[entry(GATE_PERM, GATE_VALUE), entry(power, value)],
    )
    .await
    .map_err(|e| format!("set_permissions {tag}: {e}"))?;
    Ok(sgid)
}

/// Grupo objetivo con AMBOS needed (i_group_needed_member_add_power e
/// i_server_group_needed_member_add_power) al MISMO número.
async fn target_group(api: &LiveServerApi, tag: &str, value: i64) -> Result<u32, String> {
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} {tag}"), Some(1))
        .await
        .map_err(|e| format!("create_group {tag}: {e}"))?;
    api.set_permissions(
        &PermTarget::ServerGroup { sgid },
        &[
            entry("i_group_needed_member_add_power", value),
            entry("i_server_group_needed_member_add_power", value),
        ],
    )
    .await
    .map_err(|e| format!("set_permissions {tag}: {e}"))?;
    Ok(sgid)
}

/// Quita TODAS las membresías acumuladas (vía admin) y vacía el registro.
async fn drain_memberships(api: &LiveServerApi, memberships: &mut Vec<(u32, u32)>) {
    for (sgid, cldbid) in memberships.drain(..) {
        if let Err(e) = api.set_server_group_member(sgid, cldbid, false).await {
            eprintln!("[power] WARN quitar membresía sgid={sgid} cldbid={cldbid}: {e}");
        }
    }
}
