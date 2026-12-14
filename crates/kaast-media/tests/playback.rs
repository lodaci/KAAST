//! Decodifica lato spettatore: gli stessi pacchetti che arrivano via WebRTC
//! (video Annex B, audio Opus) diventano immagini e campioni.

mod common;
use common::fixtures;

use kaast_media::play::{OpusDecoder, VideoDecoder, AUDIO_CHANNELS};
use kaast_media::{FileSource, MediaPacket};

fn decode_all(name: &str) {
    let path = fixtures().join(name);
    let mut src = FileSource::open(&path, None)
        .unwrap()
        .with_annexb()
        .unwrap();
    let info = src.stream_info(name);
    // VideoDecoder::new prova la GPU e ripiega sul software se non c'è.
    let mut video = VideoDecoder::new(info.video.unwrap()).unwrap();
    eprintln!("{name}: decodifica {}", video.backend());
    let mut audio = OpusDecoder::new().unwrap();

    let (mut sent_pts, mut frames, mut audio_packets, mut samples) = (Vec::new(), Vec::new(), 0, 0);
    while let Some(packets) = src.next_packets().unwrap() {
        for p in packets {
            match p {
                MediaPacket::Video { pts_us, data, .. } => {
                    sent_pts.push(pts_us);
                    frames.extend(video.decode(pts_us, &data).unwrap());
                }
                MediaPacket::Audio { data, .. } => {
                    audio_packets += 1;
                    samples += audio.decode(&data).unwrap().len();
                }
            }
        }
    }
    frames.extend(video.flush().unwrap());

    sent_pts.sort_unstable();
    let shown: Vec<i64> = frames.iter().map(|f| f.pts_us).collect();
    assert_eq!(
        shown, sent_pts,
        "ogni frame decodificato una volta, in ordine di presentazione"
    );
    for f in &frames {
        assert_eq!((f.width, f.height), (info.width, info.height));
        assert_eq!(f.rgba.len(), (f.width * f.height * 4) as usize);
    }
    // Il video di prova non è nero: l'immagine contiene davvero qualcosa.
    let mid = &frames[frames.len() / 2].rgba;
    assert!(mid.chunks(4).any(|p| p[0] > 30 || p[1] > 30 || p[2] > 30));

    // 20 ms a 48 kHz stereo per pacchetto.
    assert_eq!(samples, audio_packets * 960 * AUDIO_CHANNELS);
}

#[test]
fn hevc_10bit_and_opus_decode() {
    decode_all("hevc10_ac3.mkv");
}

#[test]
fn h264_with_b_frames_decodes_in_presentation_order() {
    decode_all("late_audio.mp4");
}
