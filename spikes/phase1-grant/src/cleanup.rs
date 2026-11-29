//! Modo `cleanup` — pregunta 0.7 (semántica de `clientdbdelete`) y barrido
//! final de TODO `[mcp-test]` con verificación CERO.
//!
//! Experimento: un cliente de bajo poder (identidad desechable `[mcp-test]`,
//! conexión directa de bed-conn — no necesita `Probe::exec`) recibe TRES
//! cosas: membresía de un grupo de server, permisos de CLIENTE
//! (`clientaddperm`) y una asignación de grupo de canal
//! (`setclientchannelgroup`). Después se desconecta y el admin ejecuta
//! `clientdbdelete cldbid=…`. ¿Qué queda?
//!
//! * `servergroupsbyclientid` → ¿1281? (¿la membresía se arrastró o quedó
//!   zombi — la pregunta detrás del paso 3 del cleanup del gestor de probes?);
//! * `clientpermlist` → ¿1281? (¿los permisos de cliente se arrastran?);
//! * `channelgroupclientlist` → ¿la asignación desaparece?
//! * `servergroupclientlist` → ¿la fila de membresía (quirk conocido: puede
//!   no listar)?
//!
//! El resultado diseña la limpieza de la Fase 1 (orden de quitar membresías
//! antes de borrar la fila, etc.).

use bed_conn::codec::CommandBuilder;
use bed_conn::connection::ConnectParams;
use bed_conn::error::TsError;
use bed_conn::identity;

use bed_core::api::ServerApi;
use bed_core::model::{ChannelProps, GroupKind, PermTarget};

use crate::{Ctx, TEST, connect_with_retries, exec_raw};

pub(crate) async fn run(ctx: &Ctx) -> Result<(), String> {
    crate::sweep_leftovers(ctx).await;

    let api = &ctx.api;

    // Entidades del experimento.
    let chan = api
        .create_channel(
            &format!("{TEST} p7-chan"),
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .map_err(|e| format!("create_channel: {e}"))?;
    let cgrp = api
        .create_group(GroupKind::Channel, &format!("{TEST} p7-cgrp"), Some(1))
        .await
        .map_err(|e| format!("create_group(Channel): {e}"))?;
    let sgrp = api
        .create_group(GroupKind::Server, &format!("{TEST} p7-sgrp"), Some(1))
        .await
        .map_err(|e| format!("create_group: {e}"))?;

    // El cliente de bajo poder: identidad desechable nueva, conexión propia
    // (BED-CONN directo, el mismo camino que el arnés de los tests live).
    let victim = connect_with_retries(ConnectParams::new(
        ctx.address.as_str(),
        format!("{TEST} p7-victim"),
        identity::create(),
    ))
    .await
    .map_err(|e| format!("conexión de la víctima: {e}"))?;
    let cldbid = own_cldbid(&victim)
        .await
        .ok_or("la víctima no resolvió su cldbid (Book ni whoami)")?;
    println!("== víctima conectada: cldbid={cldbid} (identidad desechable «{TEST} p7-victim») ==");

    // Las TRES cosas, por el camino de producción (guards G5: todo prefijado).
    ctx.admin
        .set_server_group_member(sgrp, cldbid, true)
        .await
        .map_err(|e| format!("asignar grupo de server: {e}"))?;
    ctx.admin
        .set_permissions(
            &PermTarget::Client { cldbid },
            &[crate::entry("i_client_talk_power", 100)],
        )
        .await
        .map_err(|e| format!("clientaddperm: {e}"))?;
    ctx.admin
        .set_channel_group_of_client(cgrp, chan, cldbid)
        .await
        .map_err(|e| format!("setclientchannelgroup: {e}"))?;

    println!("== ANTES del clientdbdelete: las tres filas vivas ==");
    observe(ctx, &victim, sgrp, chan, cldbid).await;

    // Desconexión limpia de la víctima (el slot de clones se libera ya).
    if let Err(e) = victim.disconnect().await {
        eprintln!("[cleanup] WARN desconexión de la víctima: {e}");
    }

    // clientdbdelete (G4 del producto: POR CLDBID).
    println!("== clientdbdelete cldbid={cldbid} (camino de producción) ==");
    ctx.admin
        .client_db_delete(cldbid)
        .await
        .map_err(|e| format!("clientdbdelete: {e}"))?;

    println!("== DESPUÉS del clientdbdelete: ¿qué queda? ==");
    observe(ctx, &victim, sgrp, chan, cldbid).await;

    // La fila de la base: la lectura canónica del dominio es client_db_info.
    match api.client_db_info(cldbid).await {
        Ok(None) => println!("   client_db_info → None (la fila YA NO existe)"),
        Ok(Some(c)) => {
            println!(
                "   client_db_info → ¡SIGUE! cldbid={} nick=«{}» (fila zombi)",
                c.cldbid, c.nickname
            )
        }
        Err(e) => println!("   client_db_info → error: {e}"),
    }

    // ¿La membresía zombi BLOQUEA el borrado del grupo? (la hipótesis del
    // gestor: servergroupdel sin force → «not empty» aunque
    // servergroupclientlist ya no liste a nadie).
    println!("== ¿el zombi bloquea servergroupdel force=0? ==");
    match api.delete_group(GroupKind::Server, sgrp, false).await {
        Ok(()) => println!("   delete_group force=0 → OK (el server NO consideró el grupo lleno)"),
        Err(e) => println!("   delete_group force=0 → ERROR: {e} (el zombi o algo más lo bloquea)"),
    }

    // Limpieza y verificación final (el grupo puede haber quedado borrado
    // por la prueba force=0 de arriba: 768-style «ya no existe» es éxito).
    api.delete_channel(chan, true)
        .await
        .map_err(|e| format!("delete_channel: {e}"))?;
    if let Err(e) = api.delete_group(GroupKind::Server, sgrp, true).await {
        eprintln!("[cleanup] WARN el grupo de server ya no existía (borrado en la prueba): {e}");
    }
    api.delete_group(GroupKind::Channel, cgrp, true)
        .await
        .map_err(|e| format!("delete_group(Channel): {e}"))?;

    crate::sweep_and_verify(ctx).await
}

/// Las lecturas del experimento (idénticas ANTES y DESPUÉS para comparar).
async fn observe(
    ctx: &Ctx,
    victim: &bed_conn::connection::BedConnection,
    sgrp: u32,
    chan: u32,
    cldbid: u32,
) {
    // 1) servergroupsbyclientid: grupos del cldbid (1281 si no hay).
    let _ = query(
        "servergroupsbyclientid",
        CommandBuilder::new("servergroupsbyclientid").arg("cldbid", cldbid),
        ctx,
    )
    .await;
    // 2) clientpermlist: permisos de CLIENTE del cldbid (1281 si no hay).
    let _ = query(
        "clientpermlist",
        CommandBuilder::new("clientpermlist")
            .arg("cldbid", cldbid)
            .flag("-permsid"),
        ctx,
    )
    .await;
    // 3) servergroupclientlist: membresías PERSISTENTES del grupo
    //    (quirk del fixture: puede no listar).
    let _ = query(
        "servergroupclientlist",
        CommandBuilder::new("servergroupclientlist").arg("sgid", sgrp),
        ctx,
    )
    .await;
    // 4) channelgroupclientlist: asignaciones de grupo de canal; filtros
    //    por canal (si el server los rechaza, va sin ellos).
    if query(
        "channelgroupclientlist (filtrado)",
        CommandBuilder::new("channelgroupclientlist").arg("cid", chan),
        ctx,
    )
    .await
    .is_err()
    {
        let _ = query(
            "channelgroupclientlist (global)",
            CommandBuilder::new("channelgroupclientlist"),
            ctx,
        )
        .await;
    }
    // 5) Vista de la víctima sobre SÍ MISMA en el Book (grupos según el
    //    burst/enterview: referencias mientras estuvo conectada).
    let snap = victim.book_snapshot();
    let own = snap.clients.iter().find(|c| c.cldbid == snap.own_cldbid);
    match (snap.own_cldbid, own) {
        (Some(c), Some(client)) => println!(
            "< [book víctima] cldbid={c} server_groups={:?} channel_group={:?} (vista mientras conectada)",
            client.server_groups, client.channel_group
        ),
        (Some(c), None) => println!("< [book víctima] cldbid={c} sin enterview propio"),
        (None, _) => println!("< [book víctima] sin cldbid propio"),
    }
}

/// Comando crudo ADMIN con evidencia; `Err` si el server respondió error.
async fn query(what: &str, cmd: CommandBuilder, ctx: &Ctx) -> Result<(), TsError> {
    println!("--- {what} ---");
    exec_raw(ctx.api.connection(), cmd).await.map(|_| ())
}

/// cldbid propio de una conexión: Book primero, respaldo `whoami`.
async fn own_cldbid(con: &bed_conn::connection::BedConnection) -> Option<u32> {
    let snapshot = con.book_snapshot();
    if snapshot.own_cldbid.is_some() {
        return snapshot.own_cldbid;
    }
    let parts = con.exec(&CommandBuilder::new("whoami")).await.ok()?;
    parts.first()?.get("client_database_id")?.parse().ok()
}
