//! Invio in tempo reale: rilascia i pacchetti quando arriva il loro momento,
//! con pausa e ripresa controllate da chi ospita.

use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Pacer {
    /// Istante reale che corrisponde a `origin_pts_us`.
    origin: Instant,
    origin_pts_us: i64,
    paused_at_pts: Option<i64>,
    /// Anticipo con cui inviare i pacchetti (buffer degli spettatori).
    lead: Duration,
    /// Velocità di riproduzione (1.0 = tempo reale; i test usano valori più alti).
    speed: f64,
}

impl Pacer {
    pub fn new(now: Instant, start_pts_us: i64, lead: Duration) -> Self {
        Self {
            origin: now,
            origin_pts_us: start_pts_us,
            paused_at_pts: None,
            lead,
            speed: 1.0,
        }
    }

    /// Cambia la velocità (ad esempio 4.0 per i test).
    pub fn with_speed(mut self, speed: f64) -> Self {
        self.speed = speed.max(0.01);
        self
    }

    /// Posizione di riproduzione attuale, in µs.
    pub fn position_us(&self, now: Instant) -> i64 {
        match self.paused_at_pts {
            Some(p) => p,
            None => {
                self.origin_pts_us + now.saturating_duration_since(self.origin).as_micros() as i64
            }
        }
    }

    /// Quanto attendere prima di inviare un pacchetto con questo pts.
    /// `None` in pausa: non si invia nulla.
    pub fn wait_for(&self, pts_us: i64, now: Instant) -> Option<Duration> {
        if self.paused_at_pts.is_some() {
            return None;
        }
        let send_at_us = pts_us - self.lead.as_micros() as i64;
        let ahead = send_at_us - self.position_us(now);
        Some(Duration::from_micros(
            (ahead.max(0) as f64 / self.speed) as u64,
        ))
    }

    pub fn pause(&mut self, now: Instant) {
        if self.paused_at_pts.is_none() {
            self.paused_at_pts = Some(self.position_us(now));
        }
    }

    pub fn resume(&mut self, now: Instant) {
        if let Some(p) = self.paused_at_pts.take() {
            self.origin = now;
            self.origin_pts_us = p;
        }
    }

    /// Dopo un salto: la riproduzione riparte dal nuovo punto.
    pub fn seek(&mut self, now: Instant, pts_us: i64) {
        self.origin = now;
        self.origin_pts_us = pts_us;
        if self.paused_at_pts.is_some() {
            self.paused_at_pts = Some(pts_us);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn waits_until_packet_time_minus_lead() {
        let t0 = Instant::now();
        let p = Pacer::new(t0, 0, 100 * MS);
        assert_eq!(p.wait_for(1_000_000, t0), Some(900 * MS));
        assert_eq!(p.wait_for(1_000_000, t0 + 950 * MS), Some(Duration::ZERO));
    }

    #[test]
    fn pause_freezes_position_and_resume_continues() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0, 0, Duration::ZERO);
        p.pause(t0 + 2_000 * MS);
        assert_eq!(p.wait_for(3_000_000, t0 + 5_000 * MS), None);
        assert_eq!(p.position_us(t0 + 5_000 * MS), 2_000_000);
        p.resume(t0 + 5_000 * MS);
        assert_eq!(p.position_us(t0 + 5_500 * MS), 2_500_000);
    }

    #[test]
    fn seek_moves_position() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0, 0, Duration::ZERO);
        p.seek(t0 + MS * 10, 60_000_000);
        assert_eq!(p.position_us(t0 + MS * 1_010), 61_000_000);
    }
}
