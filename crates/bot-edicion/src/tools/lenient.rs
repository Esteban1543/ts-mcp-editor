//! Deserializadores serde «tolerantes» para los argumentos de las tools
//! (T2).
//!
//! Las IA clientes construyen el JSON a mano y a menudo mandan enteros como
//! cadenas (`"3"`), bools como `"True"`/`1` o `null` explícitos donde el
//! esquema declara `Option`. Estos helpers aceptan TODAS esas formas y
//! fallan con un mensaje bilingüe que NOMBRA el valor recibido (la pista
//! que el modelo necesita para reintentar); el esquema publicado NO cambia,
//! así que los clientes que ya mandan el tipo correcto no se ven afectados.
//!
//! Uso:
//! * campo requerido:
//!   `#[serde(deserialize_with = "crate::tools::lenient::lenient_i64")]`;
//! * campo `Option<T>`:
//!   `#[serde(default, deserialize_with = "crate::tools::lenient::lenient_opt_i64")]` —
//!   con `deserialize_with` el helper ve TAMBIÉN los `null` explícitos y
//!   los mapea a `None` (cuando la clave falta, el `default` la resuelve
//!   sin llamar al helper).

use std::fmt;
use std::marker::PhantomData;

use serde::de::{Deserializer, Error as DeError, Visitor};

/// Qué formas JSON sabe coercer cada tipo destino (`i64`/`u32`/`bool`).
///
/// Los errores nombran SIEMPRE el valor recibido; cada impl decide el
/// mensaje bilingüe concreto (D10).
trait LenientParse: Sized {
    /// Texto de `expecting` (qué se acepta).
    const EXPECTING: &'static str;

    /// Mensaje bilingüe de valor inválido, con el recibido interpolado.
    fn invalid_message(received: &str) -> String;

    /// Coerción de un JSON `true`/`false`.
    fn parse_bool<E: DeError>(v: bool) -> Result<Self, E>;

    /// Coerción de un JSON entero con signo.
    fn parse_i64<E: DeError>(v: i64) -> Result<Self, E>;

    /// Coerción de un JSON entero sin signo (fuera de rango → error que
    /// nombra el valor).
    fn parse_u64<E: DeError>(v: u64) -> Result<Self, E>;

    /// Coerción de un JSON decimal (sólo si es exactamente integral).
    fn parse_f64<E: DeError>(v: f64) -> Result<Self, E>;

    /// Coerción de una cadena numérica/booleana (con `trim`).
    fn parse_str<E: DeError>(v: &str) -> Result<Self, E>;
}

impl LenientParse for i64 {
    const EXPECTING: &'static str = "a number, a numeric string or true/false";

    fn invalid_message(received: &str) -> String {
        format!(
            "invalid integer value {received}: expected a number, a numeric string like \
             \"3\" or true/false / Spanish: valor entero inválido {received}: se espera \
             un número, una cadena numérica tipo \"3\" o true/false"
        )
    }

    fn parse_bool<E: DeError>(v: bool) -> Result<Self, E> {
        Ok(i64::from(v))
    }

    fn parse_i64<E: DeError>(v: i64) -> Result<Self, E> {
        Ok(v)
    }

    fn parse_u64<E: DeError>(v: u64) -> Result<Self, E> {
        i64::try_from(v).map_err(|_| {
            E::custom(format!(
                "integer value {v} is out of the i64 range / Spanish: el entero {v} se \
                 sale del rango de i64"
            ))
        })
    }

    fn parse_f64<E: DeError>(v: f64) -> Result<Self, E> {
        if v.is_finite() && v.fract() == 0.0 && v >= i64::MIN as f64 && v <= i64::MAX as f64 {
            Ok(v as i64)
        } else {
            Err(E::custom(format!(
                "number {v} is not an exact i64 / Spanish: el número {v} no es un i64 \
                 exacto"
            )))
        }
    }

    fn parse_str<E: DeError>(v: &str) -> Result<Self, E> {
        v.trim()
            .parse::<i64>()
            .map_err(|_| E::custom(Self::invalid_message(&format!("{v:?}"))))
    }
}

impl LenientParse for u32 {
    const EXPECTING: &'static str = "a number from 0 to 4294967295, a numeric string or true/false";

    fn invalid_message(received: &str) -> String {
        format!(
            "invalid unsigned integer value {received}: expected a number from 0 to \
             4294967295, a numeric string like \"3\" or true/false / Spanish: valor \
             entero sin signo inválido {received}: se espera un número de 0 a 4294967295, \
             una cadena numérica tipo \"3\" o true/false"
        )
    }

    fn parse_bool<E: DeError>(v: bool) -> Result<Self, E> {
        Ok(u32::from(v))
    }

    fn parse_i64<E: DeError>(v: i64) -> Result<Self, E> {
        u32::try_from(v).map_err(|_| {
            E::custom(format!(
                "integer value {v} is out of the u32 range / Spanish: el entero {v} se \
                 sale del rango de u32"
            ))
        })
    }

    fn parse_u64<E: DeError>(v: u64) -> Result<Self, E> {
        u32::try_from(v).map_err(|_| {
            E::custom(format!(
                "integer value {v} is out of the u32 range / Spanish: el entero {v} se \
                 sale del rango de u32"
            ))
        })
    }

    fn parse_f64<E: DeError>(v: f64) -> Result<Self, E> {
        if v.is_finite() && v.fract() == 0.0 && v >= 0.0 && v <= u32::MAX as f64 {
            Ok(v as u32)
        } else {
            Err(E::custom(format!(
                "number {v} is not an exact u32 / Spanish: el número {v} no es un u32 \
                 exacto"
            )))
        }
    }

    fn parse_str<E: DeError>(v: &str) -> Result<Self, E> {
        v.trim()
            .parse::<u32>()
            .map_err(|_| E::custom(Self::invalid_message(&format!("{v:?}"))))
    }
}

impl LenientParse for bool {
    const EXPECTING: &'static str = "true/false, 1/0 or \"true\"/\"false\"";

    fn invalid_message(received: &str) -> String {
        format!(
            "invalid boolean value {received}: expected true, false, 1, 0, \"true\" or \
             \"false\" (case-insensitive) / Spanish: valor booleano inválido {received}: \
             se espera true, false, 1, 0, \"true\" o \"false\" (sin distinguir mayúsculas)"
        )
    }

    fn parse_bool<E: DeError>(v: bool) -> Result<Self, E> {
        Ok(v)
    }

    fn parse_i64<E: DeError>(v: i64) -> Result<Self, E> {
        match v {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(E::custom(Self::invalid_message(&v.to_string()))),
        }
    }

    fn parse_u64<E: DeError>(v: u64) -> Result<Self, E> {
        match v {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(E::custom(Self::invalid_message(&v.to_string()))),
        }
    }

    fn parse_f64<E: DeError>(v: f64) -> Result<Self, E> {
        if v.is_finite() && v.fract() == 0.0 && (v == 0.0 || v == 1.0) {
            Ok(v == 1.0)
        } else {
            Err(E::custom(Self::invalid_message(&v.to_string())))
        }
    }

    fn parse_str<E: DeError>(v: &str) -> Result<Self, E> {
        match v.trim().to_ascii_lowercase().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(E::custom(Self::invalid_message(&format!("{v:?}")))),
        }
    }
}

/// Visitante del VALOR crudo (sin la capa Option/null alrededor): delega
/// cada forma JSON en [`LenientParse`].
struct PlainVisitor<T> {
    _marker: PhantomData<T>,
}

impl<T> PlainVisitor<T> {
    fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

impl<'de, T: LenientParse> Visitor<'de> for PlainVisitor<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(T::EXPECTING)
    }

    fn visit_bool<E: DeError>(self, v: bool) -> Result<T, E> {
        T::parse_bool(v)
    }

    fn visit_i64<E: DeError>(self, v: i64) -> Result<T, E> {
        T::parse_i64(v)
    }

    fn visit_u64<E: DeError>(self, v: u64) -> Result<T, E> {
        T::parse_u64(v)
    }

    fn visit_f64<E: DeError>(self, v: f64) -> Result<T, E> {
        T::parse_f64(v)
    }

    fn visit_str<E: DeError>(self, v: &str) -> Result<T, E> {
        T::parse_str(v)
    }

    fn visit_string<E: DeError>(self, v: String) -> Result<T, E> {
        T::parse_str(&v)
    }

    /// JSON `null` en un campo requerido: error que nombra el valor.
    fn visit_unit<E: DeError>(self) -> Result<T, E> {
        Err(E::custom(T::invalid_message("null")))
    }
}

/// Visitante de `Option<T>` tolerante: `null` → `None`; cualquier otra
/// forma → `Some(<coerción>)`.
struct OptVisitor<T> {
    _marker: PhantomData<T>,
}

impl<T> OptVisitor<T> {
    fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

impl<'de, T: LenientParse> Visitor<'de> for OptVisitor<T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "null or {}", T::EXPECTING)
    }

    /// Clave presente con `null` explícito (la vía de `deserialize_option`).
    fn visit_none<E: DeError>(self) -> Result<Option<T>, E> {
        Ok(None)
    }

    /// JSON `null` cuando el formato llega por `deserialize_any`.
    fn visit_unit<E: DeError>(self) -> Result<Option<T>, E> {
        Ok(None)
    }

    fn visit_some<D>(self, d: D) -> Result<Option<T>, D::Error>
    where
        D: Deserializer<'de>,
    {
        d.deserialize_any(PlainVisitor::<T>::new()).map(Some)
    }
}

/// `i64` tolerante: número, cadena numérica (con `trim`) o bool
/// (`true`→1, `false`→0). Inválido → error claro que nombra el valor.
pub fn lenient_i64<'de, D>(d: D) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    d.deserialize_any(PlainVisitor::<i64>::new())
}

/// `bool` tolerante: `true`/`false`, `"true"`/`"false"` (sin distinguir
/// mayúsculas, con `trim`) o `1`/`0` numérico.
pub fn lenient_bool<'de, D>(d: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    d.deserialize_any(PlainVisitor::<bool>::new())
}

/// `Option<i64>` tolerante: `null` explícito → `None` (ausente → `None` vía
/// `default`); el resto como [`lenient_i64`].
pub fn lenient_opt_i64<'de, D>(d: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    d.deserialize_option(OptVisitor::<i64>::new())
}

/// `Option<bool>` tolerante: `null` explícito → `None` (ausente → `None`
/// vía `default`); el resto como [`lenient_bool`].
pub fn lenient_opt_bool<'de, D>(d: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    d.deserialize_option(OptVisitor::<bool>::new())
}

/// `Option<u32>` tolerante: `null` explícito → `None` (ausente → `None` vía
/// `default`); el resto como [`LenientParse`] para `u32` (rango 0..=u32::MAX).
/// (Implementado para uso futuro; hoy sólo lo ejercitan los tests.)
#[allow(dead_code)] // variante pedida por T2; sin campo `Option<u32>` aún
pub fn lenient_opt_u32<'de, D>(d: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    d.deserialize_option(OptVisitor::<u32>::new())
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::{Value, json};

    use super::*;

    /// Structs cabecera de test: un campo por helper.
    #[derive(Debug, Deserialize)]
    struct I64Req {
        #[serde(deserialize_with = "lenient_i64")]
        v: i64,
    }

    #[derive(Debug, Deserialize)]
    struct I64Opt {
        #[serde(default, deserialize_with = "lenient_opt_i64")]
        v: Option<i64>,
    }

    #[derive(Debug, Deserialize)]
    struct BoolReq {
        #[serde(deserialize_with = "lenient_bool")]
        v: bool,
    }

    #[derive(Debug, Deserialize)]
    struct BoolOpt {
        #[serde(default, deserialize_with = "lenient_opt_bool")]
        v: Option<bool>,
    }

    #[derive(Debug, Deserialize)]
    struct U32Opt {
        #[serde(default, deserialize_with = "lenient_opt_u32")]
        v: Option<u32>,
    }

    /// Extrae el campo `v` de un wrapper desde el JSON crudo del valor.
    fn v_of<T: for<'de> Deserialize<'de>>(raw: Value) -> T {
        serde_json::from_value(json!({ "v": raw })).expect("wrapper")
    }

    #[test]
    fn i64_acepta_todas_las_formas_validas() {
        let i64_of = |raw| v_of::<I64Req>(raw).v;
        assert_eq!(i64_of(json!(5)), 5);
        assert_eq!(i64_of(json!(-3)), -3);
        assert_eq!(i64_of(json!("7")), 7);
        assert_eq!(i64_of(json!(" 7 ")), 7, "con trim");
        assert_eq!(i64_of(json!("-2")), -2);
        assert_eq!(i64_of(json!(true)), 1);
        assert_eq!(i64_of(json!(false)), 0);
        assert_eq!(i64_of(json!(2.0)), 2, "decimal integral");
    }

    #[test]
    fn i64_invalido_nombra_el_valor_recibido() {
        let err = serde_json::from_value::<I64Req>(json!({ "v": "abc" }))
            .expect_err("cadena no numérica");
        assert!(
            err.to_string().contains("\"abc\""),
            "nombra el valor: {err}"
        );
        let err =
            serde_json::from_value::<I64Req>(json!({ "v": 1.5 })).expect_err("decimal no integral");
        assert!(err.to_string().contains("1.5"), "nombra el valor: {err}");
        let err =
            serde_json::from_value::<I64Req>(json!({ "v": null })).expect_err("null en requerido");
        assert!(err.to_string().contains("null"), "nombra el valor: {err}");
    }

    #[test]
    fn i64_desborde_da_error_claro() {
        let err = serde_json::from_value::<I64Req>(json!({ "v": "99999999999999999999999" }))
            .expect_err("cadena enorme");
        assert!(
            err.to_string().contains("99999999999999999999999"),
            "nombra el valor: {err}"
        );
        let err = serde_json::from_value::<I64Req>(json!({ "v": 18_446_744_073_709_551_615u64 }))
            .expect_err("u64 > i64::MAX");
        assert!(
            err.to_string().contains("out of the i64 range"),
            "error de rango: {err}"
        );
    }

    #[test]
    fn bool_acepta_todas_las_formas_validas() {
        let bool_of = |raw| v_of::<BoolReq>(raw).v;
        assert!(bool_of(json!(true)));
        assert!(!bool_of(json!(false)));
        assert!(bool_of(json!("TRUE")), "case-insensitive");
        assert!(!bool_of(json!("False")));
        assert!(bool_of(json!(" true ")), "con trim");
        assert!(bool_of(json!(1)));
        assert!(!bool_of(json!(0)));
        assert!(bool_of(json!(1.0)));
        assert!(!bool_of(json!(0.0)));
    }

    #[test]
    fn bool_invalido_nombra_el_valor_recibido() {
        let err = serde_json::from_value::<BoolReq>(json!({ "v": 2 })).expect_err("2");
        assert!(err.to_string().contains('2'), "nombra el valor: {err}");
        let err = serde_json::from_value::<BoolReq>(json!({ "v": "yes" }))
            .expect_err("cadena no booleana");
        assert!(
            err.to_string().contains("\"yes\""),
            "nombra el valor: {err}"
        );
    }

    #[test]
    fn opt_mapea_null_y_ausente_a_none() {
        // Ausente → default (None) sin llamar al helper.
        let absent = serde_json::from_value::<I64Opt>(json!({})).expect("ausente");
        assert_eq!(absent.v, None);
        // `null` explícito → None (el helper VE el null).
        let null = serde_json::from_value::<I64Opt>(json!({ "v": null })).expect("null");
        assert_eq!(null.v, None);
        // Formas tolerantes → Some.
        let coerced = serde_json::from_value::<I64Opt>(json!({ "v": "5" })).expect("cadena");
        assert_eq!(coerced.v, Some(5));

        let bool_null = serde_json::from_value::<BoolOpt>(json!({ "v": null })).expect("null");
        assert_eq!(bool_null.v, None);
        let bool_coerced =
            serde_json::from_value::<BoolOpt>(json!({ "v": "true" })).expect("cadena");
        assert_eq!(bool_coerced.v, Some(true));
    }

    #[test]
    fn u32_opt_acepta_y_rechaza_rango() {
        let ok = serde_json::from_value::<U32Opt>(json!({ "v": "7" })).expect("cadena");
        assert_eq!(ok.v, Some(7));
        let max = serde_json::from_value::<U32Opt>(json!({ "v": 4_294_967_295u64 }))
            .expect("borde superior");
        assert_eq!(max.v, Some(u32::MAX));

        let err = serde_json::from_value::<U32Opt>(json!({ "v": 4_294_967_296u64 }))
            .expect_err("fuera de rango");
        assert!(
            err.to_string().contains("out of the u32 range"),
            "error de rango: {err}"
        );
        let err = serde_json::from_value::<U32Opt>(json!({ "v": -1 })).expect_err("negativo");
        assert!(
            err.to_string().contains("out of the u32 range"),
            "error de rango: {err}"
        );
    }
}
