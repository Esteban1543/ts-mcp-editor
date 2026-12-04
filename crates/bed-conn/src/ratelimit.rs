//! Rate limiter del actor de conexión (tarea 1.3).
//!
//! Token bucket (por defecto 4 comandos/s, capacidad = 1 s de comandos) que
//! se reduce a la mitad cuando el servidor reporta flood (piso 1 comando/s)
//! y RECUPERA el rate de forma gradual: tras [`RECOVERY_AFTER`] sin floods,
//! cada reserva sube un escalón de 25 % del rate inicial (techo = rate
//! inicial). Sin recuperación, una sesión larga con un flood quedaría
//! clavada al piso para siempre.
//! Lo consume la tarea interna de [`crate::connection`] para espaciar los
//! `exec` en serie (decisión D8); Fase 2 (`LiveServerApi`) lo usa de forma
//! indirecta y la CLI de Fase 1.6 puede leer [`RateLimiter::current_rate`]
//! para el estado de la conexión.
//!
//! # Flood "normal" vs flood BAN (error id 3331)
//!
//! El flood "normal" (el servidor pide frenar) solo MITIGA: mitad de rate y
//! cubo vacío ([`RateLimiter::notify_flood`]). El flood BAN (`error id=3331`,
//! el antiflood del servidor baneó esta IP) además PAUSA el limiter
//! [`BAN_PENALTY`]: durante la ventana del ban TODOS los comandos responden
//! 3331 — bajar el rate no evita el error, solo lo espacia (medido en vivo,
//! docs/perf/report-v2.md §3.4: con el rate ya rebajado, todo comando siguió
//! fallando hasta vencer la ventana). Durante la pausa
//! [`RateLimiter::book_slot`] devuelve la espera hasta el fin de la ventana
//! (el actor duerme y reintenta, igual que con la espera del token) y la
//! recuperación gradual NO corre: su reloj de silencio arranca al VENCER el
//! ban ([`RateLimiter::notify_flood_ban`]).
//!
//! # Reloj y tests
//!
//! Todas las medidas de tiempo usan [`tokio::time::Instant`]. La lógica de
//! decisión (cuánto esperar por el siguiente token) vive en el método privado
//! [`RateLimiter::book_slot`], que acepta el instante como parámetro y se
//! prueba de forma determinista con instantes sintéticos. Lo mismo aplica al
//! reloj de recuperación: [`RateLimiter::notify_flood_at`] (privado) anota el
//! flood con el instante dado en vez del reloj real. Los tests de
//! pacing (`wait_for_slot`) usan tiempo REAL con cotas amplias porque la
//! feature `test-util` de tokio (que habilita `#[tokio::test(start_paused =
//! true)]` y el reloj en pausa) NO está activada en el `Cargo.toml` del
//! crate (el orquestador fijó las dependencias; gap reportado).

use std::time::Duration;

/// Piso del rate tras sucesivos `notify_flood` (comandos/s): por debajo de
/// 1 comando/s la conexión deja de ser útil para un editor.
const MIN_RATE: f64 = 1.0;

/// Tiempo SIN floods para empezar a recuperar el rate. Lo conservador de la
/// recuperación es la ESPERA (30 s de silencio antes del primer escalón), no
/// la velocidad del escalón: una vez vencido el plazo, cada llamada a
/// `book_slot` (≈ un comando en producción) sube un escalón.
const RECOVERY_AFTER: Duration = Duration::from_secs(30);

/// Escalón de recuperación, como fracción del rate INICIAL (25 %): con el
/// default de 4 comandos/s cada escalón sube 1 comando/s.
const RECOVERY_STEP_FRACTION: f64 = 0.25;

/// Ventana de pausa ante un flood BAN (`error id=3331`): 60 s. El servidor
/// fija la duración real del ban y no la anuncia por protocolo; 60 s es una
/// cota conservadora de la ventana típica: durante ella TODO comando
/// responde 3331, así que pausar el envío evita machacar al servidor con
/// errores (que además pueden ALARGAR el castigo). Suficientemente corta
/// para no dejar la conexión inservible por minutos, y cada aviso de ban
/// nuevo re-ancla la ventana. La recuperación gradual (30 s sin floods) no
/// corre dentro de la pausa: su reloj arranca al vencer el ban.
pub(crate) const BAN_PENALTY: Duration = Duration::from_secs(60);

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
/// * [`notify_flood_ban`](RateLimiter::notify_flood_ban): lo de arriba MÁS
///   una pausa de [`BAN_PENALTY`] (flood BAN, error id 3331): durante la
///   ventana `book_slot` devuelve la espera a su fin y la recuperación
///   gradual no corre hasta vencida.
/// * **Recuperación gradual**: tras [`RECOVERY_AFTER`] sin floods, cada
///   reserva sube el rate un escalón de [`RECOVERY_STEP_FRACTION`] del rate
///   INICIAL (techo = rate inicial), con el cubo SIN tocar. Siempre activa:
///   el piso [`MIN_RATE`] y los 30 s de silencio previos la hacen
///   conservadora.
///
/// No es `Clone` ni `Send`-sincronizado a propósito: vive DENTRO de la tarea
/// del actor y solo ella lo muta (D8: una cola, un limiter).
pub struct RateLimiter {
    /// Tokens por segundo actuales (baja a la mitad con cada flood).
    rate: f64,
    /// Rate INICIAL configurado (techo de la recuperación).
    base_rate: f64,
    /// Capacidad del cubo (ráfaga máxima).
    capacity: f64,
    /// Tokens disponibles ahora.
    tokens: f64,
    /// Última recarga (para acreditar la fracción transcurrida).
    last: tokio::time::Instant,
    /// Fin de la ventana de pausa por flood BAN (`None` = sin ban). Vencida
    /// deja de morder: `book_slot` compara contra `now`.
    ban_until: Option<tokio::time::Instant>,
    /// Instante del ÚLTIMO flood (`None` = sin floods: nada que recuperar).
    /// Solo lo escriben `notify_flood` y `notify_flood_ban`: subir un
    /// escalón NO reinicia el reloj, un flood sí (ver
    /// [`RateLimiter::maybe_recover`]).
    last_flood: Option<tokio::time::Instant>,
    /// Escalón de recuperación pendiente de publicar (ver
    /// [`RateLimiter::take_recovered_rate`]): se fija en cada subida y lo
    /// consume quien publica el rate; un flood lo anula.
    recovered: Option<f64>,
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
            base_rate: rate,
            capacity: rate,
            tokens: rate,
            last: tokio::time::Instant::now(),
            ban_until: None,
            last_flood: None,
            recovered: None,
        }
    }

    /// Espera un hueco para enviar un comando (consume un token).
    ///
    /// Con el cubo lleno vuelve inmediatamente (ráfaga); vacío, espera
    /// `1 / rate` como máximo. Nunca falla: es puro pacing de envío. Con
    /// una ventana de BAN activa ([`RateLimiter::notify_flood_ban`]) espera
    /// hasta el FIN de la ventana ([`BAN_PENALTY`] como máximo) y entonces
    /// reintenta: el bucle ya duerme lo que `book_slot` pida.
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
    /// ajustada al nuevo rate, cubo vacío y reloj de recuperación REINICIADO
    /// (anota el instante en `last_flood` y anula un escalón pendiente de
    /// publicar: la mitad del rate actual ya la publica el actor en
    /// `flood_noted`).
    pub fn notify_flood(&mut self) {
        self.notify_flood_at(tokio::time::Instant::now());
    }

    /// El servidor reportó flood BAN (`error id=3331`): además de la
    /// mitigación de [`RateLimiter::notify_flood`] (mitad de rate, cubo
    /// vacío), el limiter queda EN PAUSA hasta `ahora + BAN_PENALTY`:
    /// durante la ventana del ban TODO comando responde 3331, así que
    /// enviar solo acumula errores. Cada aviso re-ancla la ventana (los
    /// 3331 de comandos ya en vuelo pueden llegar durante la pausa). El
    /// reloj de recuperación se ancla AL FIN de la ventana: sus
    /// [`RECOVERY_AFTER`] de silencio cuentan DESPUÉS del ban, no dentro.
    pub fn notify_flood_ban(&mut self) {
        self.notify_flood_ban_at(tokio::time::Instant::now());
    }

    /// `notify_flood_ban` con el instante EXPLÍCITO: mismo efecto, pero el
    /// ban se ancla al instante dado en vez del reloj real. Privado: así los
    /// tests ejercitan la ventana y la recuperación con instantes
    /// sintéticos (mismo patrón que `notify_flood_at`/`book_slot`).
    fn notify_flood_ban_at(&mut self, now: tokio::time::Instant) {
        self.notify_flood_at(now);
        let until = now + BAN_PENALTY;
        self.ban_until = Some(until);
        // El reloj de recuperación NO corre durante la ventana: el silencio
        // (RECOVERY_AFTER) cuenta desde el FIN del ban.
        self.last_flood = Some(until);
    }

    /// Espera que queda de la ventana de BAN en curso (`None` = sin ban
    /// activo). `pub(crate)`: el actor la anota en su log al notar el ban y
    /// los tests de conexión verifican la pausa sin dormir la ventana real;
    /// la lógica con reloj sintético vive en `book_slot`.
    #[must_use]
    pub(crate) fn ban_wait(&self) -> Option<Duration> {
        let now = tokio::time::Instant::now();
        self.ban_until
            .filter(|until| *until > now)
            .map(|until| until.saturating_duration_since(now))
    }

    /// `notify_flood` con el instante EXPLÍCITO: mismo efecto, pero el flood
    /// se anota en `last_flood` con el instante dado en vez del reloj real.
    /// Privado: así los tests ejercitan el reloj de recuperación con
    /// instantes sintéticos (mismo patrón que `book_slot`).
    fn notify_flood_at(&mut self, now: tokio::time::Instant) {
        self.rate = (self.rate / 2.0).max(MIN_RATE);
        self.capacity = self.rate.max(1.0);
        self.tokens = 0.0;
        self.last_flood = Some(now);
        self.recovered = None;
    }

    /// Devuelve el rate SI la última reserva acaba de subir un escalón de
    /// recuperación (UNA sola vez por escalón); `None` en cualquier otro
    /// caso. El actor de conexión lo publica en `stats` porque la
    /// recuperación se evalúa DENTRO del limiter, que no ve los contadores
    /// (el espejo de lo que hace `flood_noted` con cada bajada).
    #[must_use]
    pub fn take_recovered_rate(&mut self) -> Option<f64> {
        self.recovered.take()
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
    ///
    /// Con una ventana de BAN activa (`notify_flood_ban`) devuelve el tiempo
    /// HASTA el fin de la ventana: dentro de ella nada de pacing ni
    /// recuperación importa (todo comando falla), así que no se recarga el
    /// cubo ni se sube escalón — `last` se congela y la primera reserva tras
    /// el ban acredita la ventana entera (capada por la capacidad).
    fn book_slot(&mut self, now: tokio::time::Instant) -> Duration {
        // El BAN (id 3331) se comprueba PRIMERO: mientras la ventana viva,
        // el único plazo que importa es su fin (el llamador duerme y
        // reintenta, igual que con la espera del token).
        if let Some(until) = self.ban_until.filter(|until| now < *until) {
            return until.saturating_duration_since(now);
        }
        // La recarga va ANTES de la recuperación: el tiempo ya transcurrido
        // se acredita a la tarifa VIEJA (conservador; con huecos ≥ 30 s el
        // cubo satura en ambos casos) y el rate nuevo solo afecta al tiempo
        // que queda por delante.
        self.refill(now);
        self.maybe_recover(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Duration::ZERO;
        }
        // Tokens que faltan para llegar a 1, en segundos.
        let missing = (1.0 - self.tokens) / self.rate;
        Duration::from_secs_f64(missing)
    }

    /// Recuperación gradual del rate (fase 5.B). Si ya pasó
    /// [`RECOVERY_AFTER`] desde el ÚLTIMO flood y aún no se llegó al rate
    /// inicial, sube UN escalón de [`RECOVERY_STEP_FRACTION`] del rate
    /// inicial (techo = rate inicial) y ajusta la capacidad al nuevo rate.
    /// El cubo NO se toca (ni tokens ni `last`).
    ///
    /// Sin floods no hay nada que recuperar (`last_flood` vacío) y subir un
    /// escalón NO reinicia el reloj: vencido el plazo, la siguiente reserva
    /// sube el siguiente escalón (un flood sí lo reinicia, ver
    /// [`RateLimiter::notify_flood`]).
    fn maybe_recover(&mut self, now: tokio::time::Instant) {
        let Some(flood_at) = self.last_flood else {
            return;
        };
        // Saturante: un `now` anterior al flood (tests) no recupera nada.
        if now.saturating_duration_since(flood_at) < RECOVERY_AFTER {
            return;
        }
        if self.rate >= self.base_rate {
            return;
        }
        let new_rate = (self.rate + RECOVERY_STEP_FRACTION * self.base_rate).min(self.base_rate);
        self.rate = new_rate;
        // capacity = rate, como en notify_flood.
        self.capacity = new_rate;
        self.recovered = Some(new_rate);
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

    #[test]
    fn recuperacion_sin_floods_no_hace_nada() {
        // Arranque limpio: sin floods no hay nada que recuperar, ni aunque
        // pase una hora.
        let mut rl = RateLimiter::new(4);
        let t0 = tokio::time::Instant::now();
        rl.book_slot(t0 + Duration::from_secs(3600));
        assert_eq!(rl.current_rate(), 4.0);
        assert_eq!(rl.take_recovered_rate(), None);
    }

    #[test]
    fn recuperacion_gradual_por_llamada_hasta_el_techo() {
        // Escalón elegido: 25 % del rate INICIAL por cada `book_slot` que
        // encuentre los 30 s vencidos (con base 4/s: 1 → 2 → 3 → 4), SIN
        // reiniciar el reloj entre escalones; solo un flood lo reinicia.
        let mut rl = RateLimiter::new(4);
        let t0 = tokio::time::Instant::now();
        rl.notify_flood_at(t0); // 4 → 2
        rl.notify_flood_at(t0); // 2 → 1
        rl.notify_flood_at(t0); // piso 1/s, cubo vacío
        assert_eq!(rl.current_rate(), 1.0);
        assert_eq!(rl.capacity, 1.0);
        assert_eq!(rl.take_recovered_rate(), None);

        // Antes de los 30 s no sube nada (y hay token: el cubo se recargó
        // durante el silencio).
        let t29 = t0 + Duration::from_secs(29);
        assert_eq!(rl.book_slot(t29), Duration::ZERO);
        assert_eq!(rl.current_rate(), 1.0);
        assert_eq!(rl.take_recovered_rate(), None);

        // A los 30 s exactos, cada `book_slot` sube un escalón y ajusta la
        // capacidad al nuevo rate; el cubo no se toca.
        let t30 = t0 + Duration::from_secs(30);
        assert_eq!(rl.book_slot(t30), Duration::ZERO); // 1 s × 1/s = 1 token
        assert_eq!(rl.current_rate(), 2.0); // 1 + 0.25·4
        assert_eq!(rl.capacity, 2.0);
        assert_eq!(rl.take_recovered_rate(), Some(2.0));
        assert_eq!(rl.take_recovered_rate(), None, "una sola vez por escalón");

        rl.book_slot(t30);
        assert_eq!(rl.current_rate(), 3.0);
        rl.book_slot(t30);
        assert_eq!(rl.current_rate(), 4.0);
        assert_eq!(rl.capacity, 4.0);
        assert_eq!(rl.take_recovered_rate(), Some(4.0));

        // Techo: nunca supera el rate inicial y ya no hay nada que publicar.
        // Los escalones consumieron los tokens: el próximo llega a 1/4 s.
        assert_eq!(rl.book_slot(t30), Duration::from_millis(250));
        assert_eq!(rl.current_rate(), 4.0);
        assert_eq!(rl.take_recovered_rate(), None);
    }

    #[test]
    fn flood_durante_la_recuperacion_divide_y_reinicia_el_reloj() {
        let mut rl = RateLimiter::new(8);
        let t0 = tokio::time::Instant::now();
        rl.notify_flood_at(t0); // 8 → 4
        rl.notify_flood_at(t0); // 4 → 2
        // A los 30 s sube el primer escalón (escogido: 25 % de 8 = +2).
        let t30 = t0 + Duration::from_secs(30);
        rl.book_slot(t30);
        assert_eq!(rl.current_rate(), 4.0);
        assert_eq!(rl.take_recovered_rate(), Some(4.0));

        // Flood DURANTE la recuperación: divide desde donde esté (4 → 2),
        // reinicia el reloj y anula un escalón pendiente de publicar.
        rl.notify_flood_at(t30);
        assert_eq!(rl.current_rate(), 2.0);
        assert_eq!(
            rl.take_recovered_rate(),
            None,
            "el flood anula lo pendiente"
        );

        // Reloj reiniciado: a +29 s del NUEVO flood no sube.
        rl.book_slot(t30 + Duration::from_secs(29));
        assert_eq!(rl.current_rate(), 2.0);
        assert_eq!(rl.take_recovered_rate(), None);

        // A +30 s del nuevo flood vuelve a subir (2 → 4 con base 8).
        rl.book_slot(t30 + Duration::from_secs(30));
        assert_eq!(rl.current_rate(), 4.0);
        assert_eq!(rl.take_recovered_rate(), Some(4.0));
    }

    #[test]
    fn flood_ban_pausa_book_slot_y_recuperacion_arranca_tras_el_ban() {
        let mut rl = RateLimiter::new(4);
        let t0 = tokio::time::Instant::now();
        rl.notify_flood_ban_at(t0); // mitad 4→2, cubo vacío, ban hasta t0+60
        assert_eq!(rl.current_rate(), 2.0);
        assert_eq!(rl.take_recovered_rate(), None);

        // Durante la ventana: espera HASTA el fin del ban (no el 0,5 s del
        // token; wait_for_slot duerme y reintenta con el mismo bucle).
        assert_eq!(rl.book_slot(t0), Duration::from_secs(60));
        assert_eq!(
            rl.book_slot(t0 + Duration::from_secs(59)),
            Duration::from_secs(1)
        );

        // Vencido el ban: token normal (la ventana entera recargó el cubo,
        // capado por la capacidad). La recuperación AÚN no arranca: sus 30 s
        // de silencio cuentan desde el FIN del ban (t0+60), no desde el
        // aviso (t0).
        let t61 = t0 + Duration::from_secs(61);
        assert_eq!(rl.book_slot(t61), Duration::ZERO);
        assert_eq!(rl.current_rate(), 2.0);
        assert_eq!(rl.take_recovered_rate(), None);

        // Primer escalón: fin de ban + 30 s (t0+90), nunca antes.
        let t90 = t0 + Duration::from_secs(90);
        assert_eq!(rl.book_slot(t90), Duration::ZERO);
        assert_eq!(rl.current_rate(), 3.0, "1 escalón = +25 % de 4 sobre 2");
        assert_eq!(rl.take_recovered_rate(), Some(3.0));
    }

    #[test]
    fn flood_normal_no_fija_ban() {
        // La mitigación simple (texto de flood sin id de ban) NO pausa: solo
        // el pacing del token (0,5 s al rate 2/s con el cubo vacío).
        // Instante sintético = última recarga para evitar el avance real
        // del reloj entre la construcción y la consulta (patrón de
        // notify_flood_mitiga_con_piso).
        let mut rl = RateLimiter::new(4);
        rl.notify_flood_at(rl.last);
        assert_eq!(rl.book_slot(rl.last), Duration::from_millis(500));
    }

    #[test]
    fn ban_reancla_su_ventana() {
        // Cada aviso de ban re-ancla la ventana: los 3331 de comandos ya en
        // vuelo pueden llegar durante la pausa (aquí a t0+59) y alargan el
        // silencio.
        let mut rl = RateLimiter::new(4);
        let t0 = tokio::time::Instant::now();
        rl.notify_flood_ban_at(t0); // ventana hasta t0+60
        let t1 = t0 + Duration::from_secs(59);
        rl.notify_flood_ban_at(t1); // ventana nueva hasta t1+60 = t0+119
        assert_eq!(rl.book_slot(t1), Duration::from_secs(60));
        // Vencida la ventana nueva: token normal (el silencio de la
        // recuperación cuenta desde t1+60).
        assert_eq!(rl.book_slot(t0 + Duration::from_secs(119)), Duration::ZERO);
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
