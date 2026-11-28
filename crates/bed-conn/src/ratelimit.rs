//! Rate limiter del actor de conexión (tarea 1.3).
//!
//! Token bucket (por defecto 4 comandos/s, capacidad = 1 s de comandos) que
//! se reduce a la mitad cuando el servidor reporta flood (piso 1 comando/s).
//! Lo consume la tarea interna de [`crate::connection`] para espaciar los
//! `exec` en serie (decisión D8); Fase 2 (`LiveServerApi`) lo usa de forma
//! indirecta y la CLI de Fase 1.6 puede leer [`RateLimiter::current_rate`]
//! para el estado de la conexión.
//!
//! # Reloj y tests
//!
//! Todas las medidas de tiempo usan [`tokio::time::Instant`]. La lógica de
//! decisión (cuánto esperar por el siguiente token) vive en el método privado
//! [`RateLimiter::book_slot`], que acepta el instante como parámetro y se
//! prueba de forma determinista con instantes sintéticos. Los tests de
//! pacing (`wait_for_slot`) usan tiempo REAL con cotas amplias porque la
//! feature `test-util` de tokio (que habilita `#[tokio::test(start_paused =
//! true)]` y el reloj en pausa) NO está activada en el `Cargo.toml` del
//! crate (el orquestador fijó las dependencias; gap reportado).

use std::time::Duration;

/// Piso del rate tras sucesivos `notify_flood` (comandos/s): por debajo de
/// 1 comando/s la conexión deja de ser útil para un editor.
const MIN_RATE: f64 = 1.0;

/// Token bucket con rate adaptativo.
///
/// * **Capacidad** = 1 s de comandos al rate actual (la ráfaga inicial y la
///   recarga tras un periodo de silencio salen sin esperar).
/// * **Refill** continuo: `rate` tokens por segundo, acreditados en cada
///   consulta.
/// * [`notify_flood`](RateLimiter::notify_flood): rate a la mitad (piso
///   [`MIN_RATE`]) y cubo VACÍO, para forzar una pausa antes del siguiente
///   comando (un aviso de flood significa que la ventana del servidor ya
///   está caliente).
///
/// No es `Clone` ni `Send`-sincronizado a propósito: vive DENTRO de la tarea
/// del actor y solo ella lo muta (D8: una cola, un limiter).
pub struct RateLimiter {
    /// Tokens por segundo actuales (baja a la mitad con cada flood).
    rate: f64,
    /// Capacidad del cubo (ráfaga máxima).
    capacity: f64,
    /// Tokens disponibles ahora.
    tokens: f64,
    /// Última recarga (para acreditar la fracción transcurrida).
    last: tokio::time::Instant,
}

impl RateLimiter {
    /// Cubo LLENO (la primera ráfaga sale sin esperar) con `cmds_per_sec`
    /// comandos/s y capacidad de 1 s de comandos.
    ///
    /// `0` se ajusta al piso de 1 comando/s (valor no útil pero seguro).
    #[must_use]
    pub fn new(cmds_per_sec: u32) -> Self {
        let rate = f64::from(cmds_per_sec).max(MIN_RATE);
        Self {
            rate,
            capacity: rate,
            tokens: rate,
            last: tokio::time::Instant::now(),
        }
    }

    /// Espera un hueco para enviar un comando (consume un token).
    ///
    /// Con el cubo lleno vuelve inmediatamente (ráfaga); vacío, espera
    /// `1 / rate` como máximo. Nunca falla: es puro pacing de envío.
    pub async fn wait_for_slot(&mut self) {
        loop {
            let wait = self.book_slot(tokio::time::Instant::now());
            if wait.is_zero() {
                return;
            }
            tokio::time::sleep(wait).await;
        }
    }

    /// El servidor reportó flood (o el llamador lo detecta por su cuenta,
    /// p. ej. Fase 4 con probes): rate a la mitad (piso 1/s), capacidad
    /// ajustada al nuevo rate y cubo vacío.
    pub fn notify_flood(&mut self) {
        self.rate = (self.rate / 2.0).max(MIN_RATE);
        self.capacity = self.rate.max(1.0);
        self.tokens = 0.0;
    }

    /// Rate actual en comandos/s (para introspección/estado).
    #[must_use]
    pub fn current_rate(&self) -> f64 {
        self.rate
    }

    /// Intenta reservar un token en el instante `now`.
    ///
    /// Devuelve [`Duration::ZERO`] si había token (lo consume) o el tiempo
    /// que falta para acumular uno (sin consumir nada: el llamador duerme y
    /// reintenta). Privado, pero con el instante como parámetro para que los
    /// tests lo ejerzan con reloj sintético.
    fn book_slot(&mut self, now: tokio::time::Instant) -> Duration {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Duration::ZERO;
        }
        // Tokens que faltan para llegar a 1, en segundos.
        let missing = (1.0 - self.tokens) / self.rate;
        Duration::from_secs_f64(missing)
    }

    /// Acredita los tokens proporcionales al tiempo transcurrido desde la
    /// última recarga (techo = capacidad).
    fn refill(&mut self, now: tokio::time::Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.rate).min(self.capacity);
        }
        self.last = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_zero_se_ajusta_al_piso() {
        assert_eq!(RateLimiter::new(0).current_rate(), 1.0);
        assert_eq!(RateLimiter::new(4).current_rate(), 4.0);
    }

    #[test]
    fn book_slot_burst_and_pacing_deterministic() {
        // Reloj sintético: la lógica de decisión no depende del reloj real.
        let mut rl = RateLimiter::new(4);
        let t0 = tokio::time::Instant::now();

        // Capacidad inicial = 1 s de comandos = 4 tokens gratis.
        for _ in 0..4 {
            assert_eq!(rl.book_slot(t0), Duration::ZERO);
        }
        // Cubo vacío: el próximo token llega a 250 ms (4/s).
        assert_eq!(rl.book_slot(t0), Duration::from_millis(250));

        // Tras 1 s de inactividad, la ráfaga se recarga por completo.
        let t1 = t0 + Duration::from_secs(1);
        for _ in 0..4 {
            assert_eq!(rl.book_slot(t1), Duration::ZERO);
        }
        assert_eq!(rl.book_slot(t1), Duration::from_millis(250));
    }

    #[test]
    fn book_slot_acredita_fracciones() {
        let mut rl = RateLimiter::new(4);
        let t0 = tokio::time::Instant::now();
        for _ in 0..4 {
            rl.book_slot(t0);
        }
        // 250 ms exactos = 1 token (0.25 s × 4/s es binario-exacto).
        let t1 = t0 + Duration::from_millis(250);
        assert_eq!(rl.book_slot(t1), Duration::ZERO);
        assert_eq!(rl.book_slot(t1), Duration::from_millis(250));
        // 100 ms desde la ÚLTIMA consulta (t1): 0.4 tokens acumulados,
        // faltan 0.6 → 150 ms al rate 4/s.
        let t2 = t1 + Duration::from_millis(100);
        assert_eq!(rl.book_slot(t2), Duration::from_millis(150));
    }

    #[test]
    fn notify_flood_mitiga_con_piso() {
        let mut rl = RateLimiter::new(8);
        assert_eq!(rl.current_rate(), 8.0);
        rl.notify_flood();
        assert_eq!(rl.current_rate(), 4.0);
        rl.notify_flood();
        assert_eq!(rl.current_rate(), 2.0);
        rl.notify_flood();
        assert_eq!(rl.current_rate(), 1.0);
        // Piso: ya no baja de 1/s.
        rl.notify_flood();
        assert_eq!(rl.current_rate(), 1.0);
        // El cubo se vacía: el próximo comando espera el token completo.
        // Instante sintético = última recarga para evitar el avance real
        // del reloj entre la construcción y la consulta.
        let t = rl.last;
        assert_eq!(rl.book_slot(t), Duration::from_secs(1));
    }

    #[tokio::test]
    async fn wait_for_slot_pacing_en_tiempo_real() {
        // Integra el sleep real de wait_for_slot: 8 de ráfaga + 2 × 125 ms.
        let mut rl = RateLimiter::new(8);
        let start = tokio::time::Instant::now();
        for _ in 0..10 {
            rl.wait_for_slot().await;
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(250),
            "debe pacing tras la ráfaga, transcurrido {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "cotas amplias para CI cargado, transcurrido {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn wait_for_slot_tras_flood_espera_mas() {
        let mut rl = RateLimiter::new(8);
        for _ in 0..8 {
            rl.wait_for_slot().await; // agota la ráfaga
        }
        rl.notify_flood(); // 4/s con el cubo vacío
        let start = tokio::time::Instant::now();
        rl.wait_for_slot().await;
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(250),
            "el primer comando tras el flood espera 1/4 s, transcurrido {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "cotas amplias para CI cargado, transcurrido {elapsed:?}"
        );
    }
}
