use std::time::Duration;

use kaast_core::Resolution;

use crate::{CaptureError, FrameData, PixelFormat, VideoFrame, VideoSource};

/// Sorgente sintetica: barre colorate che scorrono, a fps costanti.
pub struct TestPattern {
    resolution: Resolution,
    fps: u32,
    frame_index: u64,
}

impl TestPattern {
    pub fn new(resolution: Resolution, fps: u32) -> Self {
        Self {
            resolution,
            fps: fps.max(1),
            frame_index: 0,
        }
    }
}

impl VideoSource for TestPattern {
    fn next_frame(&mut self) -> Result<Option<VideoFrame>, CaptureError> {
        let Resolution { width, height } = self.resolution;
        let shift = (self.frame_index as u32 * 4) % width.max(1);
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for _y in 0..height {
            for x in 0..width {
                let bar = ((x + shift) * 8 / width.max(1)) as u8;
                let b = if bar & 1 != 0 { 255 } else { 0 };
                let g = if bar & 2 != 0 { 255 } else { 0 };
                let r = if bar & 4 != 0 { 255 } else { 0 };
                data.extend_from_slice(&[b, g, r, 255]);
            }
        }
        let pts = Duration::from_secs_f64(self.frame_index as f64 / f64::from(self.fps));
        self.frame_index += 1;
        Ok(Some(VideoFrame {
            pts,
            resolution: self.resolution,
            format: PixelFormat::Bgra8,
            data: FrameData::Cpu(data),
        }))
    }

    fn resolution(&self) -> Resolution {
        self.resolution
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_have_size_and_increasing_pts() {
        let mut src = TestPattern::new(Resolution::new(64, 36), 30);
        let a = src.next_frame().unwrap().unwrap();
        let b = src.next_frame().unwrap().unwrap();
        assert!(b.pts > a.pts);
        match a.data {
            FrameData::Cpu(px) => assert_eq!(px.len(), 64 * 36 * 4),
            FrameData::Gpu(_) => panic!("atteso un frame in memoria"),
        }
    }
}
