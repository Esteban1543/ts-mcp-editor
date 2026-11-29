//! Modo `grant-io` — preguntas 0.1–0.4 sobre las filas grant (bit 0x8000).
//!
//! * 0.1: cómo llega la fila grant en `servergrouppermlist` (con y sin
//!   `-permsid`) de un grupo con un permiso normal + su grant puesto, y el
//!   mismo check en `channelgrouppermlist`, `clientpermlist`,
//!   `channelpermlist` y `channelclientpermlist`. Además `permoverview`
//!   (la vista por capas que SÍ documenta filas `p=<id|0x8000>`).
//! * 0.2: qué devolvería HOY el camino de producción
//!   ([`LiveServerApi::permissions`] → `parse_perm_entries` de bed-core) con
//!   esa misma lectura, y el riesgo exacto para `perm_list` y snapshots.
//! * 0.3: ¿acepta el server escribir la mitad grant? Variantes probadas
//!   (`permid=<id|0x8000>` vs `permsid`) y en qué niveles funciona.
//! * 0.4: ¿borra `*delperm` la fila grant con `permid` con bit? ¿Y con
//!   `permsid` (¿normal, grant o ambos)? ¿Y con `permid` SIN bit?

use bed_conn::codec::{CommandBuilder, Part};
use bed_conn::error::TsError;

use bed_core::api::ServerApi;
use bed_core::model::{ChannelProps, GroupKind, PermTarget};

use crate::{Ctx, TEST, entry, exec_raw, norm_perm};

/// El permiso normal de prueba en TODOS los niveles: un `i_*` entero (el
/// valor grant tiene semántica clara de «poder necesario para cambiarlo»).
const PERM: &str = "i_client_talk_power";
/// Valor normal del permiso en el destino.
const NORMAL_VALUE: i64 = 50;
/// Valor de la mitad grant (DISTINTO del normal y de i_permission_modify_power,
/// para saber de dónde sale cada número que después se lee).
const GRANT_VALUE: i64 = 42;
/// Segundo valor normal (tras el grant) para ver qué columna refleja el listado.
const SECOND_VALUE: i64 = 60;

/// Resultado de una escritura/borrado de grant, para el resumen final.
struct Record {
    level: &'static str,
    command: &'static str,
    variant: &'static str,
    ok: bool,
    detail: String,
}

pub(crate) async fn run(ctx: &Ctx) -> Result<(), String> {
    crate::sweep_leftovers(ctx).await;

    let api = &ctx.api;
    let con = api.connection();

    // Id del permiso de prueba (con él se calcula el permid de la mitad
    // grant: id | 0x8000).
    let perms = api
        .permission_list()
        .await
        .map_err(|e| format!("permissionlist: {e}"))?;
    let id = perms
        .iter()
        .find(|p| norm_perm(&p.name) == PERM)
        .map(|p| p.id)
        .ok_or_else(|| format!("{PERM} no está en permissionlist de este server"))?;
    let grant_id = id | 0x8000;
    println!(
        "== permiso de prueba: {PERM} permid={id} → mitad grant permid={grant_id} (0x{grant_id:X}) =="
    );

    let mut records: Vec<Record> = Vec::new();

    // ------------------------------------------------------------------
    // NIVEL server group (0.1 + 0.2 + 0.3 + 0.4 completos)
    // ------------------------------------------------------------------
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} p1-sgrp"), Some(1))
        .await
        .map_err(|e| format!("create_group: {e}"))?;
    api.set_permissions(
        &PermTarget::ServerGroup { sgid },
        &[entry(PERM, NORMAL_VALUE)],
    )
    .await
    .map_err(|e| format!("set_permissions del grupo: {e}"))?;
    println!("--- [1] estado inicial (solo el permiso normal, valor {NORMAL_VALUE}) ---");
    read_server_group(ctx, sgid).await;

    // 0.3 variante A: permid con el bit 0x8000 (la forma del protocolo).
    let a = exec_raw(
        con,
        CommandBuilder::new("servergroupaddperm")
            .arg("sgid", sgid)
            .arg("permid", grant_id)
            .arg("permvalue", GRANT_VALUE),
    )
    .await;
    println!("--- [2] lectura tras la variante A (permid=<id|0x8000> permvalue={GRANT_VALUE}) ---");
    read_server_group(ctx, sgid).await;
    records.push(Record {
        level: "server group",
        command: "servergroupaddperm",
        variant: "permid=<id|0x8000> permvalue=N",
        ok: a.is_ok(),
        detail: verdict_of(&a),
    });

    // 0.1 storage: permoverview por capas para un MIEMBRO del grupo (la
    // vista que documenta filas `p=<id|0x8000>`).
    let probe = ctx
        .manager
        .spawn("p1cli")
        .await
        .map_err(|e| format!("spawn probe: {e}"))?;
    let cldbid = probe.cldbid;
    if cldbid == 0 {
        return Err("la probe no resolvió cldbid".into());
    }
    probe
        .assign_groups(&[sgid])
        .await
        .map_err(|e| format!("assign probe al grupo: {e}"))?;
    let default_cid = crate::default_channel_cid(api).await?;
    // La vista permoverview (incluso de UNO MISMO) exige
    // b_client_permissionoverview_own (falla con failed_permid=264; 263 es
    // la variante «view» de OTROS): el grupo de test se la da para poder ver
    // las filas efectivas de la probe.
    let name_of = |pid: u32| -> String {
        perms
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "SIN NOMBRE".to_owned())
    };
    println!(
        "[nota] permoverview de la probe sin el bool → 2568 failed_permid=264 = {}",
        name_of(264)
    );
    api.set_permissions(
        &PermTarget::ServerGroup { sgid },
        &[entry("b_client_permissionoverview_own", 1)],
    )
    .await
    .map_err(|e| format!("dar b_client_permissionoverview_own al grupo: {e}"))?;
    println!(
        "--- [3] permoverview VISTA PROPIA de la probe (miembro del grupo, cid={default_cid}) ---"
    );
    probe_permoverview(&probe, default_cid, id).await;
    // ¿De dónde sale la fila grant (p=<id|0x8000>) que SÍ se ve en capas
    // como Server Admin? Hipótesis: se DERIVA de i_permission_modify_power
    // de la capa (TeaSpeak no guarda grants por permiso al escribir con el
    // bit). Puesta a prueba: dando i_permission_modify_power=33 al grupo.
    api.set_permissions(
        &PermTarget::ServerGroup { sgid },
        &[entry("i_permission_modify_power", 33)],
    )
    .await
    .map_err(|e| format!("dar i_permission_modify_power al grupo: {e}"))?;
    println!("--- [3c] permoverview de la probe tras i_permission_modify_power=33 en el grupo ---");
    probe_permoverview(&probe, default_cid, id).await;
    // QUIRK del server (hallazgo): permoverview IGNORA el cldbid de OTRO
    // cliente y devuelve las filas del QUE PREGUNTA. La admin pregunta por
    // la probe y recibe SUS PROPIAS filas (id1=Server Admin): relevante para
    // LiveServerApi::perm_overview sobre terceros (4.2).
    println!("--- [3d] permoverview de la ADMIN pidiendo cldbid={cldbid} (la probe) ---");
    admin_permoverview(ctx, default_cid, cldbid, id).await;

    // 0.3 variante B: permsid del permiso en su lugar (valor DISTINTO para
    // ver qué columna refleja el listado después).
    let b = exec_raw(
        con,
        CommandBuilder::new("servergroupaddperm")
            .arg("sgid", sgid)
            .arg("permsid", PERM)
            .arg("permvalue", SECOND_VALUE),
    )
    .await;
    println!("--- [4] lectura tras la variante B (permsid permvalue={SECOND_VALUE}) ---");
    read_server_group(ctx, sgid).await;
    println!("--- [4b] permoverview VISTA PROPIA de la probe tras la variante B ---");
    probe_permoverview(&probe, default_cid, id).await;
    records.push(Record {
        level: "server group",
        command: "servergroupaddperm",
        variant: "permsid=<name> permvalue=N",
        ok: b.is_ok(),
        detail: verdict_of(&b),
    });

    // 0.2: el camino de producción LEYENDO el mismo destino.
    println!("== 0.2 camino de producción (LiveServerApi::permissions → parse_perm_entries) ==");
    match api.permissions(&PermTarget::ServerGroup { sgid }).await {
        Ok(entries) => {
            for e in &entries {
                println!(
                    "   PermEntry {{ name: \"{}\", id: {:?}, value: {}, negated: {}, skip: {} }}",
                    e.name,
                    e.id,
                    e.value.raw(),
                    e.negated as u8,
                    e.skip as u8
                );
            }
            println!(
                "   → {} entradas (parse_perm_entries NO ve filas grant separadas: \
                 una sola fila por permsid)",
                entries.len()
            );
        }
        Err(e) => println!("   ERROR del camino de producción: {e}"),
    }

    // Desambiguación del storage: ¿la fila con el valor grant es LA MISMA
    // fila que la normal (bit despelotado al escribir) o hay DOS filas y el
    // listado las mezcla? Prueba: borrar con permid SIN bit.
    let d_nobit = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permid", id),
    )
    .await;
    println!("--- [5] lectura tras servergroupdelperm permid={id} (SIN bit) ---");
    read_server_group(ctx, sgid).await;
    records.push(Record {
        level: "server group",
        command: "servergroupdelperm",
        variant: "permid=<id> (sin bit; ¿borra la fila que escribió el grant?)",
        ok: d_nobit.is_ok(),
        detail: verdict_of(&d_nobit),
    });

    // 0.3 variante C (informativa): permid con bit + permnegated/permskip.
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergroupaddperm")
            .arg("sgid", sgid)
            .arg("permid", grant_id)
            .arg("permvalue", GRANT_VALUE)
            .arg("permnegated", 1)
            .arg("permskip", 1),
    )
    .await;
    println!("--- [6] lectura tras permid=<id|0x8000> + permnegated/permskip ---");
    read_server_group(ctx, sgid).await;

    // 0.4: borrado con permid CON bit (desde el estado [6]).
    let d_bit = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permid", grant_id),
    )
    .await;
    println!("--- [7] lectura tras servergroupdelperm permid=<id|0x8000> ---");
    read_server_group(ctx, sgid).await;
    records.push(Record {
        level: "server group",
        command: "servergroupdelperm",
        variant: "permid=<id|0x8000>",
        ok: d_bit.is_ok(),
        detail: verdict_of(&d_bit),
    });

    // 0.4: reponer la fila (grant-write) y borrar por permsid.
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergroupaddperm")
            .arg("sgid", sgid)
            .arg("permid", grant_id)
            .arg("permvalue", GRANT_VALUE),
    )
    .await;
    let d_permsid = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permsid", PERM),
    )
    .await;
    println!("--- [8] lectura tras servergroupdelperm permsid=<name> ---");
    read_server_group(ctx, sgid).await;
    records.push(Record {
        level: "server group",
        command: "servergroupdelperm",
        variant: "permsid=<name>",
        ok: d_permsid.is_ok(),
        detail: verdict_of(&d_permsid),
    });

    // Cleanup del nivel: sin filas (borrar lo que quede) y borrar el grupo.
    cleanup_rows_server_group(ctx, sgid, id).await;
    api.delete_group(GroupKind::Server, sgid, true)
        .await
        .map_err(|e| format!("delete_group: {e}"))?;
    probe
        .cleanup()
        .await
        .map_err(|e| format!("cleanup probe: {e}"))?;

    // ------------------------------------------------------------------
    // Hallazgo MÍNIMO en los otros niveles (0.3 escritura + lectura 0.1 en
    // AMBAS formas + borrado 0.4)
    // ------------------------------------------------------------------

    // NIVEL channel group.
    let cgid = api
        .create_group(GroupKind::Channel, &format!("{TEST} p1-cgrp"), Some(1))
        .await
        .map_err(|e| format!("create_group(Channel): {e}"))?;
    let w = exec_raw(
        con,
        CommandBuilder::new("channelgroupaddperm")
            .arg("cgid", cgid)
            .arg("permid", grant_id)
            .arg("permvalue", GRANT_VALUE),
    )
    .await;
    println!("--- lectura channelgrouppermlist (nivel channel group, tras el grant) ---");
    read_channel_group(ctx, cgid).await;
    records.push(Record {
        level: "channel group",
        command: "channelgroupaddperm",
        variant: "permid=<id|0x8000> permvalue=N",
        ok: w.is_ok(),
        detail: verdict_of(&w),
    });
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelgroupdelperm")
            .arg("cgid", cgid)
            .arg("permid", grant_id),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelgroupdelperm")
            .arg("cgid", cgid)
            .arg("permid", id),
    )
    .await;
    api.delete_group(GroupKind::Channel, cgid, true)
        .await
        .map_err(|e| format!("delete_group(Channel): {e}"))?;

    // NIVEL channel (+ channel client, que comparte canal).
    let cid = api
        .create_channel(
            &format!("{TEST} p1-chan"),
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .map_err(|e| format!("create_channel: {e}"))?;
    let w = exec_raw(
        con,
        CommandBuilder::new("channeladdperm")
            .arg("cid", cid)
            .arg("permid", grant_id)
            .arg("permvalue", GRANT_VALUE),
    )
    .await;
    println!("--- lectura channelpermlist (nivel channel, tras el grant) ---");
    read_channel(ctx, cid).await;
    records.push(Record {
        level: "channel",
        command: "channeladdperm",
        variant: "permid=<id|0x8000> permvalue=N",
        ok: w.is_ok(),
        detail: verdict_of(&w),
    });

    // NIVEL client: cldbid NUEVO de una probe ([mcp-test]).
    let probe2 = ctx
        .manager
        .spawn("p1cli2")
        .await
        .map_err(|e| format!("spawn probe2: {e}"))?;
    let cldbid2 = probe2.cldbid;
    if cldbid2 == 0 {
        return Err("la probe2 no resolvió cldbid".into());
    }
    let w = exec_raw(
        con,
        CommandBuilder::new("clientaddperm")
            .arg("cldbid", cldbid2)
            .arg("permid", grant_id)
            .arg("permvalue", GRANT_VALUE),
    )
    .await;
    println!("--- lectura clientpermlist (nivel client, tras el grant) ---");
    read_client(ctx, cldbid2).await;
    records.push(Record {
        level: "client",
        command: "clientaddperm",
        variant: "permid=<id|0x8000> permvalue=N",
        ok: w.is_ok(),
        detail: verdict_of(&w),
    });

    // NIVEL channel client.
    let w = exec_raw(
        con,
        CommandBuilder::new("channelclientaddperm")
            .arg("cid", cid)
            .arg("cldbid", cldbid2)
            .arg("permid", grant_id)
            .arg("permvalue", GRANT_VALUE),
    )
    .await;
    println!("--- lectura channelclientpermlist (nivel channel client, tras el grant) ---");
    read_channel_client(ctx, cid, cldbid2).await;
    records.push(Record {
        level: "channel client",
        command: "channelclientaddperm",
        variant: "permid=<id|0x8000> permvalue=N",
        ok: w.is_ok(),
        detail: verdict_of(&w),
    });

    // Cleanup: mitades de canal / cliente / cliente-en-canal, canal, probe.
    let _ = exec_raw(
        con,
        CommandBuilder::new("channeldelperm")
            .arg("cid", cid)
            .arg("permid", grant_id),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("channeldelperm")
            .arg("cid", cid)
            .arg("permid", id),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelclientdelperm")
            .arg("cid", cid)
            .arg("cldbid", cldbid2)
            .arg("permid", grant_id),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("clientdelperm")
            .arg("cldbid", cldbid2)
            .arg("permid", grant_id),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("clientdelperm")
            .arg("cldbid", cldbid2)
            .arg("permid", id),
    )
    .await;
    api.delete_channel(cid, true)
        .await
        .map_err(|e| format!("delete_channel: {e}"))?;
    probe2
        .cleanup()
        .await
        .map_err(|e| format!("cleanup probe2: {e}"))?;

    // ------------------------------------------------------------------
    // Resumen
    // ------------------------------------------------------------------
    println!("== resumen de escrituras/borrados grant por nivel ==");
    for r in &records {
        println!(
            "   [{}] {} {} → {} ({})",
            if r.ok { "OK" } else { "FAIL" },
            r.command,
            r.variant,
            r.level,
            r.detail
        );
    }

    crate::sweep_and_verify(ctx).await
}

/// Veredicto corto de una escritura cruda.
fn verdict_of(r: &Result<Vec<bed_conn::connection::ExecLine>, TsError>) -> String {
    match r {
        Ok(_) => "aceptado (error id=0)".into(),
        Err(e) => crate::render_error(e),
    }
}

/// `permoverview` por la conexión de la ADMIN pidiendo el cldbid de la
/// probe: imprime SOLO las filas de este permiso (el server devuelve todas
/// las del QUE PREGUNTA; el filtro ignora el cldbid ajeno).
async fn admin_permoverview(ctx: &Ctx, cid: u32, cldbid: u32, id: u32) {
    let cmd = CommandBuilder::new("permoverview")
        .arg("cid", cid)
        .arg("cldbid", cldbid)
        .arg("permsid", PERM);
    match ctx.api.connection().exec_lines(&cmd).await {
        Ok(lines) => {
            let parts: Vec<&Part> = lines.iter().flat_map(|(_, parts)| parts.iter()).collect();
            let mut shown = 0usize;
            for part in &parts {
                let Some(raw) = part.get("p").and_then(|v| v.parse::<u32>().ok()) else {
                    continue;
                };
                if raw & !0x8000 != id {
                    continue;
                }
                shown += 1;
                println!(
                    "   [admin vista] t={} id1={} id2={} p={} v={} n={} s={}{}",
                    part.get("t").unwrap_or("?"),
                    part.get("id1").unwrap_or("?"),
                    part.get("id2").unwrap_or("?"),
                    raw,
                    part.get("v").unwrap_or("?"),
                    part.get("n").unwrap_or("?"),
                    part.get("s").unwrap_or("?"),
                    if raw & 0x8000 != 0 {
                        format!("  ← ¡BIT 0x8000! (mitad grant del id {})", raw & !0x8000)
                    } else {
                        String::new()
                    },
                );
            }
            println!(
                "   ({shown} filas del permiso entre {} partes; id1≠{cldbid}-grupo ⇒ \
                 el server respondió con las filas de la ADMIN)",
                parts.len()
            );
        }
        Err(e) => println!(
            "   ERROR permoverview de la admin: {}",
            crate::render_error(&e)
        ),
    }
}

/// `permoverview` por la CONEXIÓN PROPIA de la probe (vista de sí misma):
/// delega en el impresor compartido de la primera tanda.
async fn probe_permoverview(probe: &bed_core::probe::Probe, cid: u32, id: u32) {
    crate::probe_overview(probe, cid, PERM, id).await;
}

/// Lectura de un nivel en AMBAS formas del cable: con `-permsid` (la que
/// usa el producto, D6) y SIN ella (permid numérico, por si el server
/// devolviera el bit ahí).
async fn read_server_group(ctx: &Ctx, sgid: u32) {
    let con = ctx.api.connection();
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergrouppermlist")
            .arg("sgid", sgid)
            .flag("-permsid"),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergrouppermlist").arg("sgid", sgid),
    )
    .await;
}

async fn read_channel_group(ctx: &Ctx, cgid: u32) {
    let con = ctx.api.connection();
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelgrouppermlist")
            .arg("cgid", cgid)
            .flag("-permsid"),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelgrouppermlist").arg("cgid", cgid),
    )
    .await;
}

async fn read_channel(ctx: &Ctx, cid: u32) {
    let con = ctx.api.connection();
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelpermlist")
            .arg("cid", cid)
            .flag("-permsid"),
    )
    .await;
    let _ = exec_raw(con, CommandBuilder::new("channelpermlist").arg("cid", cid)).await;
}

async fn read_client(ctx: &Ctx, cldbid: u32) {
    let con = ctx.api.connection();
    let _ = exec_raw(
        con,
        CommandBuilder::new("clientpermlist")
            .arg("cldbid", cldbid)
            .flag("-permsid"),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("clientpermlist").arg("cldbid", cldbid),
    )
    .await;
}

async fn read_channel_client(ctx: &Ctx, cid: u32, cldbid: u32) {
    let con = ctx.api.connection();
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelclientpermlist")
            .arg("cid", cid)
            .arg("cldbid", cldbid)
            .flag("-permsid"),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("channelclientpermlist")
            .arg("cid", cid)
            .arg("cldbid", cldbid),
    )
    .await;
}

/// Deja el grupo de server SIN filas: borra por permid con bit y sin bit
/// (las formas que 0.4 ya habrá mostrado) y lee el estado final.
async fn cleanup_rows_server_group(ctx: &Ctx, sgid: u32, id: u32) {
    let con = ctx.api.connection();
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permid", id | 0x8000),
    )
    .await;
    let _ = exec_raw(
        con,
        CommandBuilder::new("servergroupdelperm")
            .arg("sgid", sgid)
            .arg("permid", id),
    )
    .await;
    println!("--- lectura final del grupo (esperado: vacío, 1281) ---");
    read_server_group(ctx, sgid).await;
}
