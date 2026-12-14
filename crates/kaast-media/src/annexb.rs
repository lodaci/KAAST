//! Conversione del video H.264/HEVC dal formato dei container (MP4, MKV: NAL con
//! prefisso di lunghezza) al formato Annex B (start code) richiesto da RTP.
//! Usa i bitstream filter di FFmpeg: i NAL restano identici, cambia solo l'involucro,
//! e i parametri (VPS/SPS/PPS) vengono ripetuti a ogni keyframe.

use std::ffi::CString;
use std::ptr;

use ff::ffi;
use ff::packet::Mut as _;
use ffmpeg_next as ff;

use crate::MediaError;

pub struct AnnexB {
    ctx: *mut ffi::AVBSFContext,
}

// SAFETY: il contesto del filtro è usato da un solo thread alla volta (richiede &mut self).
unsafe impl Send for AnnexB {}

impl AnnexB {
    /// `None` se il codec non richiede conversione (ad esempio AV1).
    pub fn new(
        params: &ff::codec::Parameters,
        time_base: ff::Rational,
    ) -> Result<Option<Self>, MediaError> {
        let name = match params.id() {
            ff::codec::Id::H264 => "h264_mp4toannexb",
            ff::codec::Id::HEVC => "hevc_mp4toannexb",
            _ => return Ok(None),
        };
        let cname = CString::new(name).expect("nome senza zeri");
        // SAFETY: chiamate FFI con puntatori validi; in caso di errore il contesto viene liberato.
        unsafe {
            let filter = ffi::av_bsf_get_by_name(cname.as_ptr());
            if filter.is_null() {
                return Err(MediaError::Ffmpeg(ff::Error::BsfNotFound));
            }
            let mut ctx = ptr::null_mut();
            check(ffi::av_bsf_alloc(filter, &mut ctx))?;
            let mut this = Self { ctx };
            check(ffi::avcodec_parameters_copy((*ctx).par_in, params.as_ptr()))?;
            (*ctx).time_base_in = time_base.into();
            check(ffi::av_bsf_init(ctx))?;
            this.ctx = ctx;
            Ok(Some(this))
        }
    }

    /// Converte un pacchetto. Il risultato contiene gli stessi NAL con start code.
    pub fn convert(&mut self, data: &[u8]) -> Result<Vec<u8>, MediaError> {
        let mut input = ff::Packet::copy(data);
        let mut out = Vec::with_capacity(data.len() + 128);
        // SAFETY: `input` e `output` sono pacchetti validi; il filtro prende il riferimento di `input`.
        unsafe {
            check(ffi::av_bsf_send_packet(self.ctx, input.as_mut_ptr()))?;
            let mut output = ff::Packet::empty();
            loop {
                let r = ffi::av_bsf_receive_packet(self.ctx, output.as_mut_ptr());
                if r < 0 {
                    break;
                }
                if let Some(d) = output.data() {
                    out.extend_from_slice(d);
                }
                ffi::av_packet_unref(output.as_mut_ptr());
            }
        }
        Ok(out)
    }
}

impl Drop for AnnexB {
    fn drop(&mut self) {
        // SAFETY: il contesto è stato allocato da av_bsf_alloc e non è più usato.
        unsafe { ffi::av_bsf_free(&mut self.ctx) };
    }
}

fn check(code: i32) -> Result<(), MediaError> {
    if code < 0 {
        Err(MediaError::Ffmpeg(ff::Error::from(code)))
    } else {
        Ok(())
    }
}

/// Divide un flusso Annex B nei suoi NAL (senza start code).
pub fn split_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map(|n| n - 3).unwrap_or(data.len());
        // Uno start code a 4 byte lascia uno zero in coda al NAL precedente.
        while end > s && data[end - 1] == 0 && starts.get(k + 1).is_some() {
            end -= 1;
        }
        nals.push(&data[s..end]);
    }
    nals
}

#[cfg(test)]
mod tests {
    use super::split_nals;

    #[test]
    fn splits_three_and_four_byte_start_codes() {
        let data = [
            0, 0, 0, 1, 0x40, 1, 2, 0, 0, 1, 0x42, 3, 0, 0, 0, 1, 0x26, 4,
        ];
        assert_eq!(
            split_nals(&data),
            vec![&[0x40, 1, 2][..], &[0x42, 3][..], &[0x26, 4][..]]
        );
    }
}
