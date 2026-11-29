//! Modo `grant-synth` — SEGUNDA tanda (E1–E5): grants por nombre sintético,
//! copia de Server Admin y enforcement del techo.
//!
//! Contexto: Server Admin (sgid 9) del fixture SÍ tiene filas grant reales
//! (`p=<id>|0x8000 v=75` en `permoverview`; fixture
//! `crates/bed-conn/tests/fixtures/permoverview.txt`). E1–E5 prueban las
//! rutas que la primera tanda dejó sin cubrir:
//!
//! * E1 — `permidgetbyname` con el nombre sintético
//!   `i_needed_modify_power_<permsid>`: ¿resuelve a `<id>|0x8000`?
//! * E2 — escribir el grant POR NOMBRE sintético
//!   (`servergroupaddperm permsid=i_needed_modify_power_… permvalue=42`) y
//!   leer por partida doble (`servergrouppermlist -permsid` + `permoverview`
//!   de una probe MIEMBRO del grupo).
//! * E3 — `servergroupcopy ssgid=9` (copiar DESDE Server Admin, jamás
//!   modificarlo): ¿la copia hereda las filas grant?
//! * E5 — borrar UN grant concreto de la copia (`permid=<Y|0x8000>`): ¿desaparece
//!   solo ese grant y el valor NORMAL queda intacto?
//! * E4 — enforcement del techo: per-permiso (el grant manda) o global (solo
//!   197): con la copia (197=75, 201=75, grants=75), escribir en OTRO
//!   cliente un permiso CON grant (X) y otro SIN grant (Y, quitado en E5),
//!   más el control por encima del techo.
//!
//! El orden de ejecución es E1 → E2 → E3 → E5 → E4 (E4 necesita el grant de
//! Y ya quitado). Disciplina idéntica al resto del spike: todo
//! `[mcp-test]`, ≤3 conexiones (probes secuenciales; E4 usa 2), pacing
//! anti-flood, limpieza verificada CERO.

use bed_conn::codec::{CommandBuilder, Part};
use bed_core::api::ServerApi;
use bed_core::live::LiveServerApi;
use bed_core::model::{GroupKind, PermTarget};

use crate::{
    Ctx, TEST, describe_denial, entry, exec_raw, perm_names, probe_overview, render_error,
};

/// X: el permiso cuyo grant SE CONSERVA (E4, caso «con grant»).
const PERM_KEEP: &str = "i_client_talk_power";
/// Y: el permiso cuyo grant SE QUITA en E5 (E4, caso «sin grant»).
const PERM_DROP: &str = "i_channel_max_depth";
/// El permiso del experimento E2 (grant por nombre sintético).
const PERM_E2: &str = "b_channel_create_temporary";

/// Forma sintética del nombre de la mitad grant (TS3):
/// `i_needed_modify_power_<permsid>`.
fn grant_name(perm: &str) -> String {
    format!("i_needed_modify_power_{perm}")
}

pub(crate) async fn run(ctx: &Ctx) -> Result<(), String> {
    crate::sweep_leftovers(ctx).await;

    let api = &ctx.api;
    let con = api.connection();

    let names = perm_names(api).await?;
    let id_of = |name: &str| -> Result<u32, String> {
        names
            .iter()
            .find(|(_, n)| n.as_str() == name)
            .map(|(id, _)| *id)
            .ok_or_else(|| format!("{name} AUSENTE en permissionlist"))
    };
    let id_keep = id_of(PERM_KEEP)?;
    let id_drop = id_of(PERM_DROP)?;
    let id_e2 = id_of(PERM_E2)?;
    let id_22 = id_of("b_virtualserver_select")?;
    let gid = |id: u32| id | 0x8000;
    println!(
        "== ids: X={PERM_KEEP} permid={id_keep} (grant {}), Y={PERM_DROP} permid={id_drop} \
         (grant {}), E2={PERM_E2} permid={id_e2} (grant {}), b_virtualserver_select permid={id_22} \
         (grant {})",
        gid(id_keep),
        gid(id_drop),
        gid(id_e2),
        gid(id_22)
    );

    // ------------------------------------------------------------------
    // E1 — ¿el nombre sintético resuelve?
    // ------------------------------------------------------------------
    println!("== E1: permidgetbyname con nombres sintéticos ==");
    // Contraste: un nombre NORMAL debe resolver (el comando funciona); los
    // sintéticos dicen si el server conoce la forma i_needed_modify_power_*.
    for name in [
        PERM_KEEP.to_owned(),
        "b_virtualserver_select".to_owned(),
        grant_name("b_virtualserver_select"),
        grant_name(PERM_KEEP),
    ] {
        match exec_raw(
            con,
            CommandBuilder::new("permidgetbyname").arg("permsid", name.clone()),
        )
        .await
        {
            Ok(lines) => {
                let pid = lines
                    .iter()
                    .flat_map(|(_, parts)| parts.iter())
                    .find_map(|p| p.get("permid").and_then(|v| v.parse::<u32>().ok()));
                println!(
                    "   → «{name}» resuelve a permid={}{}",
                    pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
                    match pid {
                        Some(p) => format!(
                            " (bit 0x8000={} → id base {})",
                            p & 0x8000 != 0,
                            p & !0x8000
                        ),
                        None => String::new(),
                    }
                );
            }
            Err(e) => println!("   → «{name}» NO resuelve: {}", render_error(&e)),
        }
    }

    // ------------------------------------------------------------------
    // E2 — escritura del grant POR NOMBRE sintético
    // ------------------------------------------------------------------
    println!(
        "== E2: servergroupaddperm permsid={} permvalue=42 ==",
        grant_name(PERM_E2)
    );
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} p2-sgrp"), Some(1))
        .await
        .map_err(|e| format!("create_group: {e}"))?;
    // Valor NORMAL primero (para ver si el grant-write lo pisa o lo respeta).
    api.set_permissions(&PermTarget::ServerGroup { sgid }, &[entry(PERM_E2, 1)])
        .await
        .map_err(|e| format!("set_permissions normal: {e}"))?;
    println!("--- E2 estado inicial (normal {PERM_E2}=1) ---");
    let _ = group_readback(ctx, sgid).await;

    let w = exec_raw(
        con,
        CommandBuilder::new("servergroupaddperm")
            .arg("sgid", sgid)
            .arg("permsid", grant_name(PERM_E2))
            .arg("permvalue", 42),
    )
    .await;
    println!("--- E2 read-back A (servergrouppermlist -permsid) ---");
    let lines_a = group_readback(ctx, sgid).await?;
    summarize_rows(&lines_a, PERM_E2, &grant_name(PERM_E2), id_e2);
    println!("--- E2 read-back B (permoverview de una probe MIEMBRO) ---");
    let probe = ctx
        .manager
        .spawn("p2s")
        .await
        .map_err(|e| format!("spawn probe p2s: {e}"))?;
    probe
        .assign_groups(&[sgid])
        .await
        .map_err(|e| format!("assign p2s: {e}"))?;
    // La vista propia exige b_client_permissionoverview_own: el scratch no
    // la trae (Server Admin sí) → se la damos al grupo.
    api.set_permissions(
        &PermTarget::ServerGroup { sgid },
        &[entry("b_client_permissionoverview_own", 1)],
    )
    .await
    .map_err(|e| format!("dar 264 al scratch: {e}"))?;
    let cid = crate::default_channel_cid(api).await?;
    probe_overview(&probe, cid, PERM_E2, id_e2).await;
    println!(
        "   [E2 veredicto] escritura por nombre sintético: {}",
        match &w {
            Ok(_) => "ACEPTADA (error id=0)".into(),
            Err(e) => format!("RECHAZADA: {}", render_error(e)),
        }
    );

    // Cleanup del scratch: ¿se borra el grant por nombre sintético? (info
    // para la limpieza) — y las formas clásicas.
    let d1 = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permsid", grant_name(PERM_E2)),
    )
    .await;
    println!(
        "   [E2 cleanup] servergroupdelperm permsid=<sintético> → {}",
        match &d1 {
            Ok(_) => "aceptado (error id=0)".into(),
            Err(e) => render_error(e),
        }
    );
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permid", gid(id_e2)),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permsid", PERM_E2),
    )
    .await;
    api.delete_group(GroupKind::Server, sgid, true)
        .await
        .map_err(|e| format!("delete_group scratch: {e}"))?;
    probe
        .cleanup()
        .await
        .map_err(|e| format!("cleanup p2s: {e}"))?;

    // ------------------------------------------------------------------
    // E3 — servergroupcopy DESDE Server Admin (ssgid=9, jamás se modifica)
    // ------------------------------------------------------------------
    println!("== E3: servergroupcopy ssgid=9 tsgid=0 name={TEST} p2-copy type=1 ==");
    let lines = exec_raw(
        con,
        CommandBuilder::new("servergroupcopy")
            .arg("ssgid", 9)
            .arg("tsgid", 0)
            .arg("name", format!("{TEST} p2-copy"))
            .arg("type", 1),
    )
    .await
    .map_err(|e| format!("servergroupcopy: {}", render_error(&e)))?;
    let copy_sgid = lines
        .iter()
        .filter(|(name, _)| name == "notifyservergroupcopied")
        .flat_map(|(_, parts)| parts.iter())
        .find_map(|p| p.get("sgid").and_then(|v| v.parse::<u32>().ok()))
        .ok_or("servergroupcopy sin notifyservergroupcopied")?;
    let copy_name = api
        .server_groups()
        .await
        .map_err(|e| format!("servergrouplist: {e}"))?
        .into_iter()
        .find(|g| g.id == copy_sgid)
        .map(|g| g.name)
        .ok_or("la copia no aparece en el servergrouplist fresco")?;
    println!(
        "== E3 copia creada: sgid={copy_sgid} «{copy_name}» (prefijo [mcp-test]: {}) ==",
        copy_name.starts_with(TEST)
    );

    let member = ctx
        .manager
        .spawn("p2c")
        .await
        .map_err(|e| format!("spawn p2c: {e}"))?;
    member
        .assign_groups(&[copy_sgid])
        .await
        .map_err(|e| format!("assign p2c a la copia: {e}"))?;
    println!("--- E3 permoverview de la probe MIEMBRO de la copia (X={PERM_KEEP}) ---");
    probe_overview(&member, cid, PERM_KEEP, id_keep).await;
    println!("--- E3 permoverview de la probe (b_virtualserver_select) ---");
    probe_overview(&member, cid, "b_virtualserver_select", id_22).await;

    // ------------------------------------------------------------------
    // E5 — borrar UN grant concreto de la copia
    // ------------------------------------------------------------------
    println!(
        "== E5: servergroupdelperm sgid={copy_sgid} permid={} (grant de Y={PERM_DROP}) ==",
        gid(id_drop)
    );
    println!("--- E5 ANTES: filas de X e Y en la copia (camino de producción) ---");
    print_copy_rows(api, copy_sgid, PERM_KEEP, PERM_DROP).await;
    let d = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", copy_sgid)
            .arg("permid", gid(id_drop)),
    )
    .await;
    println!(
        "   [E5] servergroupdelperm permid=<Y|0x8000> → {}",
        match &d {
            Ok(_) => "aceptado (error id=0)".into(),
            Err(e) => render_error(e),
        }
    );
    println!("--- E5 DESPUÉS: filas de X e Y en la copia (producción) ---");
    print_copy_rows(api, copy_sgid, PERM_KEEP, PERM_DROP).await;
    println!(
        "--- E5 permoverview de la probe: Y ({PERM_DROP}) — grant quitado, ¿normal intacto? ---"
    );
    probe_overview(&member, cid, PERM_DROP, id_drop).await;
    println!("--- E5 permoverview de la probe: X ({PERM_KEEP}) — ¿el grant sigue? ---");
    probe_overview(&member, cid, PERM_KEEP, id_keep).await;

    // ------------------------------------------------------------------
    // E4 — enforcement: ¿per-permiso (grant) o global (197)?
    // ------------------------------------------------------------------
    let target = ctx
        .manager
        .spawn("p2t")
        .await
        .map_err(|e| format!("spawn p2t: {e}"))?;
    if target.cldbid == 0 {
        return Err("la probe objetivo no resolvió cldbid".into());
    }
    println!(
        "== E4: enforcement (actor = probe miembro de la copia; target cldbid={}) ==",
        target.cldbid
    );
    let attempts: [(&str, &str, i64); 3] = [
        ("X con grant (75)", PERM_KEEP, 40),
        ("Y sin grant (quitado en E5)", PERM_DROP, 40),
        ("CONTROL X=100 (> grant 75 y > 197=75)", PERM_KEEP, 100),
    ];
    for (what, perm, value) in attempts {
        let cmd = CommandBuilder::new("clientaddperm")
            .arg("cldbid", target.cldbid)
            .arg("permsid", perm)
            .arg("permvalue", value)
            .arg("permskip", 0);
        match crate::patient_exec(&member, cmd).await {
            Ok(_) => println!("   [{what}] ALLOWED (error id=0)"),
            Err(e) => println!("   [{what}] {}", describe_denial(&e, &names)),
        }
    }
    // Limpieza de lo escrito en el target (si algo pasó).
    for perm in [PERM_KEEP, PERM_DROP] {
        if let Err(e) = ctx
            .admin
            .remove_permissions(
                &PermTarget::Client {
                    cldbid: target.cldbid,
                },
                &[perm.to_owned()],
            )
            .await
        {
            eprintln!("[E4] WARN limpieza de {perm} en el target: {e}");
        }
    }

    // ------------------------------------------------------------------
    // Limpieza y verificación
    // ------------------------------------------------------------------
    target
        .cleanup()
        .await
        .map_err(|e| format!("cleanup p2t: {e}"))?;
    member
        .cleanup()
        .await
        .map_err(|e| format!("cleanup p2c: {e}"))?;
    api.delete_group(GroupKind::Server, copy_sgid, true)
        .await
        .map_err(|e| format!("delete_group copia: {e}"))?;

    crate::sweep_and_verify(ctx).await
}

/// Lectura `servergrouppermlist sgid -permsid` con evidencia; devuelve las
/// líneas para los veredictos.
async fn group_readback(ctx: &Ctx, sgid: u32) -> Result<Vec<(String, Vec<Part>)>, String> {
    exec_raw(
        ctx.api.connection(),
        CommandBuilder::new("servergrouppermlist")
            .arg("sgid", sgid)
            .flag("-permsid"),
    )
    .await
    .map_err(|e| format!("servergrouppermlist: {}", render_error(&e)))
}

/// Veredicto E2 sobre las líneas del read-back: ¿hay fila con el nombre
/// sintético? ¿con el permid con bit? ¿el valor NORMAL quedó intacto?
fn summarize_rows(lines: &[(String, Vec<Part>)], normal: &str, synthetic: &str, id: u32) {
    let parts: Vec<&Part> = lines.iter().flat_map(|(_, parts)| parts.iter()).collect();
    let synthetic_row = parts
        .iter()
        .find(|p| p.get("permsid").map(|v| v == synthetic).unwrap_or(false));
    let normal_row = parts
        .iter()
        .find(|p| p.get("permsid").map(|v| v == normal).unwrap_or(false));
    let grant_row = parts
        .iter()
        .find(|p| p.get("permid").and_then(|v| v.parse::<u32>().ok()) == Some(id | 0x8000));
    println!(
        "   [E2 veredicto lectura] fila sintética «{synthetic}»: {}; fila grant \
         (permid={}): {}; fila normal «{normal}»: {}",
        match synthetic_row {
            Some(p) => format!("SÍ (permvalue={})", p.get("permvalue").unwrap_or("?")),
            None => "NO aparece".into(),
        },
        id | 0x8000,
        match grant_row {
            Some(p) => format!("SÍ (permvalue={})", p.get("permvalue").unwrap_or("?")),
            None => "NO aparece".into(),
        },
        match normal_row {
            Some(p) => format!(
                "permvalue={} (¿pisado o intacto?)",
                p.get("permvalue").unwrap_or("?")
            ),
            None => "NO aparece".into(),
        }
    );
}

/// Filas (camino de producción) de DOS permisos concretos de un grupo.
async fn print_copy_rows(api: &LiveServerApi, sgid: u32, keep: &str, drop: &str) {
    match api.permissions(&PermTarget::ServerGroup { sgid }).await {
        Ok(entries) => {
            for e in entries.iter().filter(|e| e.name == keep || e.name == drop) {
                println!(
                    "   PermEntry {{ name: \"{}\", value: {}, negated: {}, skip: {} }}",
                    e.name,
                    e.value.raw(),
                    e.negated as u8,
                    e.skip as u8
                );
            }
        }
        Err(e) => println!("   ERROR leyendo el grupo: {e}"),
    }
}
