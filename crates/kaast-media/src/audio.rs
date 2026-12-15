//! Audio del file → Opus 48 kHz stereo, con timestamp allineati al video.

use ff::codec::Id;
use ff::format::sample::Type as SampleType;
use ff::format::Sample;
use ff::software::resampling;
use ff::{ChannelLayout, Rational};
use ffmpeg_next as ff;

use crate::{to_micros, MediaError};

const RATE: i64 = 48_000;
const CHANNELS: usize = 2;
/// Oltre questo scarto (20 ms) un buco nell'audio viene riempito di silenzio.
const GAP_THRESHOLD: i64 = RATE / 50;

/// Misure sulla sincronia dell'audio prodotto rispetto ai timestamp del file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStats {
    /// Scarto massimo tra dove dovrebbe stare un blocco audio e dove finisce davvero, in µs.
    pub max_drift_us: i64,
    /// Buchi nell'audio del file riempiti con silenzio.
    pub gaps_filled: u32,
    /// Silenzio totale inserito, in µs.
    pub silence_inserted_us: i64,
    /// Campioni scartati perché sovrapposti a quelli precedenti, in µs.
    pub overlap_dropped_us: i64,
    pub opus_packets: u64,
}

/// Decodifica una traccia audio e la ricodifica in Opus.
pub struct OpusTranscoder {
    decoder: ff::decoder::Audio,
    resampler: Option<resampling::Context>,
    encoder: ff::encoder::Audio,
    frame_size: usize,
    in_tb: Rational,
    start_offset_us: i64,
    /// Campioni interlacciati in attesa di formare un frame Opus completo.
    fifo: Vec<f32>,
    /// Posizione (in campioni a 48 kHz) del primo campione nella fifo.
    fifo_pos: Option<i64>,
    stats: SyncStats,
    bitrate: usize,
    /// L'encoder è stato svuotato a fine file: dopo un salto va riaperto.
    finished: bool,
}

fn open_encoder(bitrate: usize) -> Result<ff::encoder::Audio, MediaError> {
    let codec = ff::encoder::find_by_name("libopus")
        .or_else(|| ff::encoder::find(Id::OPUS))
        .ok_or(MediaError::NoOpusEncoder)?;
    let mut enc = ff::codec::context::Context::new_with_codec(codec)
        .encoder()
        .audio()?;
    enc.set_rate(RATE as i32);
    enc.set_channel_layout(ChannelLayout::STEREO);
    enc.set_format(Sample::F32(SampleType::Packed));
    enc.set_bit_rate(bitrate);
    enc.set_time_base((1, RATE as i32));
    Ok(enc.open_as(codec)?)
}

impl OpusTranscoder {
    /// `start_offset_us` viene sottratto ai timestamp, così il file parte da zero.
    pub fn new(
        stream: &ff::format::stream::Stream,
        start_offset_us: i64,
        bitrate: usize,
    ) -> Result<Self, MediaError> {
        let decoder = ff::codec::context::Context::from_parameters(stream.parameters())?
            .decoder()
            .audio()?;
        let encoder = open_encoder(bitrate)?;
        let frame_size = match encoder.frame_size() {
            0 => 960,
            n => n as usize,
        };
        Ok(Self {
            decoder,
            resampler: None,
            encoder,
            frame_size,
            in_tb: stream.time_base(),
            start_offset_us,
            fifo: Vec::new(),
            fifo_pos: None,
            stats: SyncStats::default(),
            bitrate,
            finished: false,
        })
    }

    pub fn stats(&self) -> &SyncStats {
        &self.stats
    }

    /// Parametri dell'encoder, per scrivere l'audio in un file di verifica.
    pub fn encoder(&self) -> &ff::encoder::Audio {
        &self.encoder
    }

    /// Passa un pacchetto della traccia audio; restituisce i pacchetti Opus pronti.
    pub fn push(&mut self, packet: &ff::Packet) -> Result<Vec<(i64, Vec<u8>)>, MediaError> {
        self.decoder.send_packet(packet)?;
        self.drain_decoder()
    }

    /// Svuota decoder ed encoder a fine file.
    pub fn finish(&mut self) -> Result<Vec<(i64, Vec<u8>)>, MediaError> {
        self.decoder.send_eof()?;
        let mut out = self.drain_decoder()?;
        if !self.fifo.is_empty() {
            let missing =
                self.frame_size * CHANNELS - self.fifo.len() % (self.frame_size * CHANNELS);
            if missing < self.frame_size * CHANNELS {
                self.fifo.extend(std::iter::repeat_n(0.0, missing));
            }
            out.extend(self.encode_ready()?);
        }
        self.encoder.send_eof()?;
        self.finished = true;
        out.extend(self.receive_packets());
        Ok(out)
    }

    /// Da chiamare dopo un salto: scarta l'audio in attesa e riparte dal nuovo punto.
    /// Anche encoder e resampler ripartono da zero: tratterrebbero campioni di prima del
    /// salto, e l'encoder dedurrebbe i tempi dei pacchetti da quelli precedenti.
    pub fn reset(&mut self) {
        match open_encoder(self.bitrate) {
            Ok(e) => {
                self.encoder = e;
                self.finished = false;
            }
            Err(e) => eprintln!("encoder Opus non riaperto dopo il salto: {e}"),
        }
        self.resampler = None;
        self.decoder.flush();
        self.fifo.clear();
        self.fifo_pos = None;
    }

    fn drain_decoder(&mut self) -> Result<Vec<(i64, Vec<u8>)>, MediaError> {
        let mut out = Vec::new();
        let mut frame = ff::frame::Audio::empty();
        while self.decoder.receive_frame(&mut frame).is_ok() {
            if frame.channel_layout().channels() == 0 {
                frame.set_channel_layout(ChannelLayout::default(i32::from(frame.channels())));
            }
            // Il frame può arrivare accorciato all'inizio: il decoder scarta i campioni del
            // ritardo dell'encoder (ad esempio AC-3) e non sempre aggiorna il pts. La fine
            // del frame (pts + durata) resta giusta in ogni caso: l'inizio si ricava da lì.
            let start = frame.pts().or(frame.timestamp());
            // SAFETY: lettura di un campo del frame appena decodificato.
            let duration = unsafe { (*frame.as_ptr()).duration };
            let pts_us = start.map(|ts| {
                let begin = to_micros(ts, self.in_tb);
                let rate = i64::from(frame.rate().max(1));
                let present_us = frame.samples() as i64 * 1_000_000 / rate;
                let first = if duration > 0 {
                    to_micros(ts + duration, self.in_tb) - present_us
                } else {
                    begin
                };
                first - self.start_offset_us
            });
            let (samples, held) = self.resample(&frame)?;
            // Il primo campione uscito dal resampler è più vecchio di questo frame di
            // quanti campioni il resampler tratteneva già: il PTS va spostato indietro.
            let pts_us = pts_us.map(|p| p - held * 1_000_000 / RATE);
            self.enqueue(pts_us, &samples);
            out.extend(self.encode_ready()?);
        }
        Ok(out)
    }

    /// Restituisce i campioni a 48 kHz e quanti campioni (a 48 kHz) il resampler
    /// tratteneva prima di questo frame.
    fn resample(&mut self, frame: &ff::frame::Audio) -> Result<(Vec<f32>, i64), MediaError> {
        if self.resampler.is_none() {
            self.resampler = Some(resampling::Context::get(
                frame.format(),
                frame.channel_layout(),
                frame.rate(),
                Sample::F32(SampleType::Packed),
                ChannelLayout::STEREO,
                RATE as u32,
            )?);
        }
        let resampler = self.resampler.as_mut().expect("appena creato");
        let held = resampler.delay().map_or(0, |d| d.output);
        // Spazio sufficiente per tutti i campioni dopo il cambio di frequenza:
        // con un frame troppo piccolo il resampler trattiene campioni e l'audio scivola.
        let capacity = frame.samples() * RATE as usize / frame.rate().max(1) as usize + 256;
        let mut out = ff::frame::Audio::new(
            Sample::F32(SampleType::Packed),
            capacity,
            ChannelLayout::STEREO,
        );
        resampler.run(frame, &mut out)?;
        let n = out.samples() * CHANNELS;
        let bytes = &out.data(0)[..n * 4];
        let samples = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_ne_bytes(*b))
            .collect();
        Ok((samples, held))
    }

    /// Mette i campioni in coda, riempiendo i buchi o togliendo le sovrapposizioni.
    fn enqueue(&mut self, pts_us: Option<i64>, samples: &[f32]) {
        let mut samples = samples;
        if let Some(pts_us) = pts_us {
            let expected = pts_us * RATE / 1_000_000;
            match self.fifo_pos {
                None => self.fifo_pos = Some(expected),
                Some(pos) => {
                    let end = pos + (self.fifo.len() / CHANNELS) as i64;
                    let drift = expected - end;
                    if std::env::var_os("KAAST_DEBUG_AUDIO").is_some()
                        && self.stats.opus_packets < 8
                    {
                        eprintln!(
                            "audio: pts {pts_us} µs, {} campioni, atteso {expected}, coda fino a {end}, scarto {drift}",
                            samples.len() / CHANNELS
                        );
                    }
                    if drift > GAP_THRESHOLD {
                        self.fifo
                            .extend(std::iter::repeat_n(0.0, drift as usize * CHANNELS));
                        self.stats.gaps_filled += 1;
                        self.stats.silence_inserted_us += drift * 1_000_000 / RATE;
                    } else if drift < -GAP_THRESHOLD {
                        let drop = ((-drift) as usize * CHANNELS).min(samples.len());
                        samples = &samples[drop..];
                        self.stats.overlap_dropped_us +=
                            (drop / CHANNELS) as i64 * 1_000_000 / RATE;
                    } else {
                        let drift_us = drift.abs() * 1_000_000 / RATE;
                        self.stats.max_drift_us = self.stats.max_drift_us.max(drift_us);
                    }
                }
            }
        }
        if self.fifo_pos.is_none() {
            self.fifo_pos = Some(0);
        }
        self.fifo.extend_from_slice(samples);
    }

    fn encode_ready(&mut self) -> Result<Vec<(i64, Vec<u8>)>, MediaError> {
        let mut out = Vec::new();
        let chunk = self.frame_size * CHANNELS;
        while self.fifo.len() >= chunk {
            let pos = self.fifo_pos.unwrap_or(0);
            let mut frame = ff::frame::Audio::new(
                Sample::F32(SampleType::Packed),
                self.frame_size,
                ChannelLayout::STEREO,
            );
            frame.set_rate(RATE as u32);
            frame.set_pts(Some(pos));
            let dst = frame.data_mut(0);
            for (i, s) in self.fifo.drain(..chunk).enumerate() {
                dst[i * 4..i * 4 + 4].copy_from_slice(&s.to_ne_bytes());
            }
            self.fifo_pos = Some(pos + self.frame_size as i64);
            self.encoder.send_frame(&frame)?;
            out.extend(self.receive_packets());
        }
        Ok(out)
    }

    fn receive_packets(&mut self) -> Vec<(i64, Vec<u8>)> {
        let mut out = Vec::new();
        let mut packet = ff::Packet::empty();
        while self.encoder.receive_packet(&mut packet).is_ok() {
            let pts_us = packet.pts().unwrap_or(0) * 1_000_000 / RATE;
            if let Some(data) = packet.data() {
                out.push((pts_us, data.to_vec()));
                self.stats.opus_packets += 1;
            }
        }
        out
    }
}
