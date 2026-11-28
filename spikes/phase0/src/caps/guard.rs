//! Guard de escritura de la matriz caps (disciplina dura de 0.4).
//!
//! Todo comando pasa por [`CapsGuard::check`] ANTES de enviarse:
//!
//! * default-deny: un comando no clasificado se rechaza;
//! * los comandos de lectura se permiten;
//! * las escrituras SOLO sobre entidades `[mcp-test]` (creadas por el
//!   runner) o sobre nuestro propio cliente/valores actuales;
//! * `serveredit` solo reescribe el MISMO valor actual de una propiedad
//!   permitida (registrada por el runner tras leerla del Book);
//! * `clientdbdelete` solo sobre el cliente desechable;
//! * escape único: las pruebas negativas de invitado (familia I) pueden
//!   intentar una escritura que se ESPERA que el server rechace con
//!   permisos insuficientes; si el server la aceptara, el runner debe
//!   revertirla y fallar ruidosamente.

use std::collections::HashSet;

use super::TEST_PREFIX;
use super::session::{Arg, CmdSpec, Role};

/// Prefijo obligatorio de toda entidad creada por la matriz.
pub(crate) const PREFIX: &str = TEST_PREFIX;

/// Comandos de solo lectura (sin efecto sobre entidades).
const READS: [&str; 34] = [
    "channellist",
    "channellistfinished",
    "channelinfo",
    "channelfind",
    "channelpermlist",
    "channelgrouplist",
    "channelgrouppermlist",
    "channelgroupclientlist",
    "servergrouplist",
    "servergrouppermlist",
    "servergroupclientlist",
    "servergroupsbyclientid",
    "clientpermlist",
    "channelclientpermlist",
    "permissionlist",
    "permget",
    "permfind",
    "permidgetbyname",
    "permoverview",
    "tokenlist",
    "privilegekeylist",
    "clientdbfind",
    "clientdbinfo",
    "clientdblist",
    "clientinfo",
    "clientlist",
    "clientgetids",
    "clientgetnamefromdbid",
    "clientgetnamefromuid",
    "serverinfo",
    "version",
    "hostinfo",
    "bindinglist",
    "servervariables",
];

#[derive(Debug, Default)]
pub(crate) struct CapsGuard {
    /// cid de los canales `[mcp-test]` creados (o barridos) por el runner.
    pub(crate) test_cids: HashSet<u64>,
    /// sgid de los grupos de servidor `[mcp-test]`.
    pub(crate) test_sgids: HashSet<u64>,
    /// cgid de los grupos de canal `[mcp-test]`.
    pub(crate) test_cgids: HashSet<u64>,
    /// VALORES de token creados por el runner (para usar/borrar).
    pub(crate) test_tokens: HashSet<String>,
    /// cldbid de nuestro cliente admin (NUNCA se borra).
    pub(crate) own_cldbid: u64,
    /// cldbid de los clientes desechables creados por el runner
    /// (throwaway, guest-neg, flood-guest, ip-*): los ÚNICOS borrables
    /// con `clientdbdelete` (nunca nuestro admin).
    pub(crate) disposable_cldbids: HashSet<u64>,
    /// clid de nuestro cliente y del desechable (para clientmove).
    pub(crate) allowed_clids: HashSet<u64>,
    /// Propiedades permitidas para serveredit con su valor ACTUAL
    /// (solo reescribir el mismo valor).
    pub(crate) server_edit_expected: Vec<(String, String)>,
    /// Canal por defecto (único destino no-[mcp-test] de clientmove).
    pub(crate) default_cid: Option<u64>,
}

impl CapsGuard {
    /// Comprueba un comando antes de enviarlo. `Err` = el runner se
    /// rechaza a sí mismo (disciplina).
    pub(crate) fn check(&self, spec: &CmdSpec, role: Role) -> Result<(), String> {
        let name = spec.name.as_str();
        if READS.contains(&name) {
            return Ok(());
        }
        // 0.3R: la sesión de enrolamiento real consume la privilege key
        // del ENTORNO (única, de un solo uso, D7). Es el ÚNICO comando de
        // token permitido sobre una key que el runner no creó; todo lo
        // demás sigue en default-deny para ese rol.
        if role == Role::RealEnroll {
            if name == "privilegekeyuse" {
                return Ok(());
            }
            return Err(format!(
                "rol real-enroll (0.3R): solo lectura + privilegekeyuse \
                 (default-deny): {name}"
            ));
        }
        // Escape de las pruebas negativas: invitado SIN permisos intentando
        // escrituras que el server DEBE rechazar.
        if role == Role::GuestNegative {
            if let Some(err) = self.check_negative(name, spec) {
                return Err(err);
            }
            return Ok(());
        }
        self.check_write(name, spec)
    }

    /// Reglas de las escrituras normales (matriz A–H, L, limpieza).
    fn check_write(&self, name: &str, spec: &CmdSpec) -> Result<(), String> {
        let arg = |key: &str| spec_value(spec, key);
        let cid_ok = |v: &str| -> Result<(), String> {
            let id: u64 = v.parse().map_err(|_| format!("cid inválido: {v}"))?;
            self.test_cids
                .contains(&id)
                .then_some(())
                .ok_or_else(|| format!("cid {id} no es [mcp-test]"))
        };
        let sgid_ok = |v: &str| -> Result<(), String> {
            let id: u64 = v.parse().map_err(|_| format!("sgid inválido: {v}"))?;
            self.test_sgids
                .contains(&id)
                .then_some(())
                .ok_or_else(|| format!("sgid {id} no es [mcp-test]"))
        };
        let cgid_ok = |v: &str| -> Result<(), String> {
            let id: u64 = v.parse().map_err(|_| format!("cgid inválido: {v}"))?;
            self.test_cgids
                .contains(&id)
                .then_some(())
                .ok_or_else(|| format!("cgid {id} no es [mcp-test]"))
        };
        let cldbid_ok = |v: &str| -> Result<(), String> {
            let id: u64 = v.parse().map_err(|_| format!("cldbid inválido: {v}"))?;
            let disposable = self.disposable_cldbids.contains(&id);
            (id == self.own_cldbid || disposable)
                .then_some(())
                .ok_or_else(|| format!("cldbid {id} no es nuestro cliente"))
        };

        match name {
            // ---------- A. Canales ----------
            "channelcreate" => {
                let n = arg("channel_name").ok_or("channelcreate sin channel_name")?;
                prefix_ok(&n)?;
                Ok(())
            }
            "channeledit" | "channelmove" | "channeldelete" | "channeladdperm"
            | "channeldelperm" => {
                cid_ok(&arg("cid").ok_or(format!("{name} sin cid"))?)?;
                if name == "channelmove" {
                    // El nuevo padre también debe ser [mcp-test] (o raíz 0).
                    if let Some(cpid) = arg("cpid")
                        && cpid != "0"
                    {
                        cid_ok(&cpid)?;
                    }
                }
                Ok(())
            }
            "channelgroupadd" => {
                let n = arg("name").ok_or("channelgroupadd sin name")?;
                prefix_ok(&n)?;
                Ok(())
            }
            "channelgrouprename"
            | "channelgroupdel"
            | "channelgroupaddperm"
            | "channelgroupdelperm" => {
                cgid_ok(&arg("cgid").ok_or(format!("{name} sin cgid"))?)?;
                if name == "channelgrouprename" {
                    let n = arg("name").ok_or("channelgrouprename sin name")?;
                    prefix_ok(&n)?;
                }
                Ok(())
            }
            "setclientchannelgroup" => {
                cgid_ok(&arg("cgid").ok_or("setclientchannelgroup sin cgid")?)?;
                cid_ok(&arg("cid").ok_or("setclientchannelgroup sin cid")?)?;
                cldbid_ok(&arg("cldbid").ok_or("setclientchannelgroup sin cldbid")?)?;
                Ok(())
            }
            "channelclientaddperm" | "channelclientdelperm" => {
                cid_ok(&arg("cid").ok_or(format!("{name} sin cid"))?)?;
                cldbid_ok(&arg("cldbid").ok_or(format!("{name} sin cldbid"))?)?;
                Ok(())
            }
            // ---------- B. Grupos de servidor ----------
            "servergroupadd" => {
                let n = arg("name").ok_or("servergroupadd sin name")?;
                prefix_ok(&n)?;
                Ok(())
            }
            "servergrouprename" => {
                sgid_ok(&arg("sgid").ok_or("servergrouprename sin sgid")?)?;
                let n = arg("name").ok_or("servergrouprename sin name")?;
                prefix_ok(&n)?;
                Ok(())
            }
            "servergroupdel" | "servergroupdelperm" | "servergroupaddperm" => {
                sgid_ok(&arg("sgid").ok_or(format!("{name} sin sgid"))?)?;
                Ok(())
            }
            "servergroupaddclient" | "servergroupdelclient" => {
                sgid_ok(&arg("sgid").ok_or(format!("{name} sin sgid"))?)?;
                cldbid_ok(&arg("cldbid").ok_or(format!("{name} sin cldbid"))?)?;
                Ok(())
            }
            "servergroupcopy" => {
                sgid_ok(&arg("ssgid").ok_or("servergroupcopy sin ssgid")?)?;
                // tsgid: 0 (crear copia nueva con name [mcp-test]) o
                // uno de los nuestros.
                let t = arg("tsgid").ok_or("servergroupcopy sin tsgid")?;
                if t != "0" {
                    sgid_ok(&t)?;
                }
                let n = arg("name").ok_or("servergroupcopy sin name")?;
                prefix_ok(&n)?;
                Ok(())
            }
            // ---------- C. Permisos de cliente ----------
            "clientaddperm" | "clientdelperm" => {
                cldbid_ok(&arg("cldbid").ok_or(format!("{name} sin cldbid"))?)?;
                Ok(())
            }
            // ---------- E. Tokens ----------
            "tokenadd" | "privilegekeyadd" => {
                // Cualquiera de las dos sintaxis: el grupo objetivo debe ser
                // [mcp-test] y la descripción llevar el prefijo.
                for key in ["tokenid1", "action_id1"] {
                    if let Some(v) = arg(key) {
                        sgid_ok(&v)?;
                    }
                }
                for key in ["tokendescription", "token_description", "action_text"] {
                    if let Some(d) = arg(key)
                        && !d.contains(PREFIX)
                    {
                        return Err(format!(
                            "descripción de token sin prefijo {PREFIX:?}: {d:?}"
                        ));
                    }
                }
                Ok(())
            }
            "tokendelete" | "privilegekeydelete" => {
                let token = arg("token").ok_or(format!("{name} sin token"))?;
                self.test_tokens
                    .contains(&token)
                    .then_some(())
                    .ok_or_else(|| "borrado de un token que no creamos".into())
            }
            "privilegekeyuse" => {
                let token = arg("token").ok_or("privilegekeyuse sin token")?;
                self.test_tokens
                    .contains(&token)
                    .then_some(())
                    .ok_or_else(|| "uso de un token que no creamos".into())
            }
            // ---------- F. Clientes DB ----------
            "clientdbdelete" => {
                let id: u64 = arg("cldbid")
                    .ok_or("clientdbdelete sin cldbid")?
                    .parse()
                    .map_err(|_| "cldbid inválido")?;
                if !self.disposable_cldbids.contains(&id) || id == self.own_cldbid {
                    return Err(format!(
                        "clientdbdelete sobre cldbid {id}: SOLO clientes desechables \
                         creados por el runner (nunca el admin {})",
                        self.own_cldbid
                    ));
                }
                Ok(())
            }
            // ---------- G. serveredit ----------
            "serveredit" => {
                for a in &spec.args {
                    if let Arg::Val(name, value) = a {
                        let ok = self
                            .server_edit_expected
                            .iter()
                            .any(|(n, v)| n == name && v == value);
                        if !ok {
                            return Err(format!(
                                "serveredit fuera de regla: {name}={value:?} \
                                 (solo reescribir el valor ACTUAL de propiedades permitidas)"
                            ));
                        }
                    }
                }
                Ok(())
            }
            // ---------- L. Suscripciones ----------
            "channelsubscribeall"
            | "channelunsubscribeall"
            | "channelsubscribe"
            | "channelunsubscribe" => Ok(()),
            // ---------- misc ----------
            "clientmove" => {
                // Mover SOLO clientes nuestros y a canales [mcp-test] o al
                // canal por defecto (para vaciar antes de borrar).
                let clid: u64 = arg("clid")
                    .ok_or("clientmove sin clid")?
                    .parse()
                    .map_err(|_| "clid inválido")?;
                self.allowed_clids
                    .contains(&clid)
                    .then_some(())
                    .ok_or_else(|| format!("clientmove sobre clid ajeno {clid}"))?;
                let cid: u64 = arg("cid")
                    .ok_or("clientmove sin cid")?
                    .parse()
                    .map_err(|_| "cid inválido")?;
                if self.test_cids.contains(&cid) || Some(cid) == self.default_cid {
                    Ok(())
                } else {
                    Err(format!(
                        "clientmove a cid {cid} que no es [mcp-test] ni el default"
                    ))
                }
            }
            "clientupdate" => Ok(()), // solo estado propio (nickname away etc.)
            _ => Err(format!(
                "comando no clasificado por el guard (default-deny): {name}"
            )),
        }
    }

    /// Escape de la familia I (invitado sin permisos): SOLO estas
    /// escrituras, que se ESPERAN rechazadas por el server.
    fn check_negative(&self, name: &str, spec: &CmdSpec) -> Option<String> {
        match name {
            // channelcreate con nombre [mcp-test]: si el server lo aceptara,
            // el runner lo recoge (cid en la respuesta) y la limpieza lo
            // barre; se reporta como FALLO de la expectativa.
            "channelcreate" => match spec_value(spec, "channel_name") {
                Some(n) => prefix_ok(&n).err(),
                None => Some("channelcreate sin channel_name".into()),
            },
            // servergroupaddperm sobre un sgid cualquiera (la matriz pide
            // sgid=9): se espera 2568; el server debe rechazarlo.
            "servergroupaddperm" => None,
            _ => Some(format!("prueba negativa no permitida por el guard: {name}")),
        }
    }
}

/// ¿El nombre lleva el prefijo `[mcp-test]`?
fn prefix_ok(name: &str) -> Result<(), String> {
    name.starts_with(PREFIX)
        .then_some(())
        .ok_or_else(|| format!("nombre sin prefijo {PREFIX:?}: {name:?}"))
}

/// Valor (des-escapado no hace falta: los valores del runner no llevan
/// escapes) del argumento `key` en la primera parte del spec.
fn spec_value(spec: &CmdSpec, key: &str) -> Option<String> {
    let mut all = spec.args.iter().chain(spec.parts.iter().flatten());
    all.find_map(|a| match a {
        Arg::Val(n, v) if n == &key => Some(v.clone()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard() -> CapsGuard {
        let mut g = CapsGuard {
            own_cldbid: 4,
            ..Default::default()
        };
        g.test_cids.insert(10);
        g.test_sgids.insert(21);
        g.test_cgids.insert(31);
        g.test_tokens.insert("TOK123".into());
        g.allowed_clids.insert(2);
        g.disposable_cldbids.insert(7);
        g.disposable_cldbids.insert(9);
        g.default_cid = Some(4);
        g
    }

    fn spec(name: &str, args: Vec<(&'static str, String)>) -> CmdSpec {
        let mut s = CmdSpec::new(name);
        for (k, v) in args {
            s = s.arg(k, v);
        }
        s
    }

    #[test]
    fn rechaza_channelcreate_sin_prefijo() {
        let g = guard();
        let s = spec("channelcreate", vec![("channel_name", "evil".into())]);
        assert!(g.check(&s, Role::Admin).is_err());
        let s = spec(
            "channelcreate",
            vec![("channel_name", "[mcp-test] root".into())],
        );
        assert!(g.check(&s, Role::Admin).is_ok());
    }

    #[test]
    fn rechaza_escrituras_sobre_ids_ajenos() {
        let g = guard();
        let s = spec("channeledit", vec![("cid", "4".into())]);
        assert!(g.check(&s, Role::Admin).is_err()); // default channel
        let s = spec("channeledit", vec![("cid", "10".into())]);
        assert!(g.check(&s, Role::Admin).is_ok());
        let s = spec("servergroupdelperm", vec![("sgid", "9".into())]);
        assert!(g.check(&s, Role::Admin).is_err()); // Server Admin
        let s = spec("servergroupdelperm", vec![("sgid", "21".into())]);
        assert!(g.check(&s, Role::Admin).is_ok());
    }

    #[test]
    fn rechaza_clientdbdelete_del_admin() {
        let g = guard();
        let s = spec("clientdbdelete", vec![("cldbid", "4".into())]);
        assert!(g.check(&s, Role::Admin).is_err()); // el admin nunca
        let s = spec("clientdbdelete", vec![("cldbid", "7".into())]);
        assert!(g.check(&s, Role::Admin).is_ok());
        let s = spec("clientdbdelete", vec![("cldbid", "8".into())]);
        assert!(g.check(&s, Role::Admin).is_err()); // ajeno
    }

    #[test]
    fn serveredit_solo_mismo_valor() {
        let mut g = guard();
        g.server_edit_expected = vec![(
            "virtualserver_name".into(),
            "Another TeaSpeak server software user".into(),
        )];
        let s = spec(
            "serveredit",
            vec![(
                "virtualserver_name",
                "Another TeaSpeak server software user".into(),
            )],
        );
        assert!(g.check(&s, Role::Admin).is_ok());
        let s = spec("serveredit", vec![("virtualserver_name", "OTRO".into())]);
        assert!(g.check(&s, Role::Admin).is_err());
        let s = spec(
            "serveredit",
            vec![("virtualserver_maxclients", "32".into())],
        );
        assert!(g.check(&s, Role::Admin).is_err());
    }

    #[test]
    fn default_deny_desconocidos() {
        let g = guard();
        let s = spec("permreset", vec![]);
        assert!(g.check(&s, Role::Admin).is_err());
        let s = spec("serverprocessstop", vec![]);
        assert!(g.check(&s, Role::Admin).is_err());
        let s = spec("channellist", vec![]);
        assert!(g.check(&s, Role::Admin).is_ok());
    }

    #[test]
    fn tokens_solo_los_nuestros() {
        let g = guard();
        let s = spec("privilegekeydelete", vec![("token", "AJENO".into())]);
        assert!(g.check(&s, Role::Admin).is_err());
        let s = spec("privilegekeydelete", vec![("token", "TOK123".into())]);
        assert!(g.check(&s, Role::Admin).is_ok());
        // tokenadd hacia grupo ajeno: rechazado.
        let s = spec(
            "tokenadd",
            vec![
                ("tokenid1", "9".into()),
                ("tokendescription", "[mcp-test] x".into()),
            ],
        );
        assert!(g.check(&s, Role::Admin).is_err());
        let s = spec(
            "tokenadd",
            vec![
                ("tokenid1", "21".into()),
                ("tokendescription", "[mcp-test] x".into()),
            ],
        );
        assert!(g.check(&s, Role::Admin).is_ok());
    }

    #[test]
    fn guest_negative_escape_acotado() {
        let g = guard();
        // Permitido (se espera que el server lo rechace):
        let s = spec(
            "servergroupaddperm",
            vec![
                ("sgid", "9".into()),
                ("permsid", "b_channel_create_temporary".into()),
            ],
        );
        assert!(g.check(&s, Role::GuestNegative).is_ok());
        let s = spec(
            "channelcreate",
            vec![("channel_name", "[mcp-test] neg".into())],
        );
        assert!(g.check(&s, Role::GuestNegative).is_ok());
        // No permitido como guest: otros writes.
        let s = spec(
            "channeldelete",
            vec![("cid", "10".into()), ("force", "1".into())],
        );
        assert!(g.check(&s, Role::GuestNegative).is_err());
        // El admin NO goza del escape:
        let s = spec(
            "servergroupaddperm",
            vec![
                ("sgid", "9".into()),
                ("permsid", "b_channel_create_temporary".into()),
            ],
        );
        assert!(g.check(&s, Role::Admin).is_err());
    }

    #[test]
    fn clientmove_solo_propios_y_destinos_seguros() {
        let g = guard();
        let s = spec(
            "clientmove",
            vec![("clid", "2".into()), ("cid", "10".into())],
        );
        assert!(g.check(&s, Role::Admin).is_ok());
        let s = spec(
            "clientmove",
            vec![("clid", "2".into()), ("cid", "4".into())],
        );
        assert!(g.check(&s, Role::Admin).is_ok()); // default
        let s = spec(
            "clientmove",
            vec![("clid", "1".into()), ("cid", "10".into())],
        );
        assert!(g.check(&s, Role::Admin).is_err()); // clid ajeno
        let s = spec(
            "clientmove",
            vec![("clid", "2".into()), ("cid", "1".into())],
        );
        assert!(g.check(&s, Role::Admin).is_err()); // cid ajeno
    }

    #[test]
    fn real_enroll_solo_lecturas_y_la_key_del_entorno() {
        let g = guard();
        // La key del entorno (0.3R) no está en test_tokens: solo el rol
        // real-enroll puede enviar privilegekeyuse con ella.
        let s = spec("privilegekeyuse", vec![("token", "REALKEY123".into())]);
        assert!(g.check(&s, Role::RealEnroll).is_ok());
        assert!(g.check(&s, Role::Admin).is_err());
        assert!(g.check(&s, Role::GuestNegative).is_err());
        // El rol real NO puede escribir nada más (default-deny).
        let s = spec(
            "channelcreate",
            vec![("channel_name", "[mcp-test] x".into())],
        );
        assert!(g.check(&s, Role::RealEnroll).is_err());
        // …pero las lecturas le siguen funcionando.
        let s = spec("servergroupsbyclientid", vec![("cldbid", "4".into())]);
        assert!(g.check(&s, Role::RealEnroll).is_ok());
    }
}
