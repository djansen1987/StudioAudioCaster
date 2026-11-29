use crate::AudioFrame;
use audiopus::coder::Encoder;
use audiopus::{Application, Bitrate, Channels, SampleRate};
use ogg::writing::{PacketWriteEndInfo, PacketWriter};

pub const OPUS_SAMPLE_RATE: usize = 48_000;
pub const OPUS_FRAME_SAMPLES: usize = 960;

pub struct OpusStreamEncoder {
    encoder: Encoder,
    serial: u32,
    granule_position: u64,
    writer: PacketWriter<'static, Vec<u8>>,
    input: Vec<f32>,
    position: f64,
    input_rate: usize,
}

impl OpusStreamEncoder {
    pub fn new(input_rate: u32, bitrate: u32) -> Result<Self, String> {
        let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio)
            .map_err(|error| error.to_string())?;
        encoder
            .set_bitrate(Bitrate::BitsPerSecond(bitrate.clamp(64_000, 320_000) as i32))
            .map_err(|error| error.to_string())?;
        encoder
            .set_complexity(7)
            .map_err(|error| error.to_string())?;

        Ok(Self {
            encoder,
            serial: 0x53_41_43_4f,
            granule_position: 0,
            writer: PacketWriter::new(Vec::new()),
            input: Vec::with_capacity(OPUS_FRAME_SAMPLES * 4),
            position: 0.0,
            input_rate: input_rate as usize,
        })
    }

    pub fn headers(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(2);
        head.extend_from_slice(&312u16.to_le_bytes());
        head.extend_from_slice(&(OPUS_SAMPLE_RATE as u32).to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);

        const VENDOR: &[u8] = b"Studio Audio Caster";
        let mut tags = Vec::with_capacity(16 + VENDOR.len());
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
        tags.extend_from_slice(VENDOR);
        tags.extend_from_slice(&0u32.to_le_bytes());

        self.writer
            .write_packet(head, self.serial, PacketWriteEndInfo::EndPage, 0)
            .map_err(|error| error.to_string())?;
        let head_page = std::mem::take(self.writer.inner_mut());
        self.writer
            .write_packet(tags, self.serial, PacketWriteEndInfo::EndPage, 0)
            .map_err(|error| error.to_string())?;
        let tags_page = std::mem::take(self.writer.inner_mut());
        Ok(vec![head_page, tags_page])
    }

    pub fn push(&mut self, frames: &[AudioFrame]) {
        self.input.reserve(frames.len() * 2);
        for frame in frames {
            self.input.extend_from_slice(&frame.channels);
        }
    }

    pub fn next_page(&mut self) -> Result<Option<Vec<u8>>, String> {
        let ratio = self.input_rate as f64 / OPUS_SAMPLE_RATE as f64;
        let input_frames = self.input.len() / 2;
        let final_position = self.position + (OPUS_FRAME_SAMPLES.saturating_sub(1) as f64 * ratio);
        if final_position.floor() as usize + 1 >= input_frames {
            return Ok(None);
        }

        let mut position = self.position;
        let mut resampled = Vec::with_capacity(OPUS_FRAME_SAMPLES * 2);
        while resampled.len() < OPUS_FRAME_SAMPLES * 2 {
            let base = position.floor() as usize;
            let fraction = position - base as f64;
            let first = base * 2;
            let second = first + 2;
            resampled.push(
                self.input[first] * (1.0 - fraction as f32) + self.input[second] * fraction as f32,
            );
            resampled.push(
                self.input[first + 1] * (1.0 - fraction as f32)
                    + self.input[second + 1] * fraction as f32,
            );
            position += ratio;
        }
        self.position = position;

        let consumed = self.position.floor() as usize;
        let consumed_samples = consumed.saturating_mul(2);
        if consumed_samples > 0 {
            self.input.drain(..consumed_samples.min(self.input.len()));
            self.position -= consumed as f64;
        }

        let mut packet = [0; 1275];
        let encoded = self
            .encoder
            .encode_float(&resampled, &mut packet)
            .map_err(|error| error.to_string())?;
        self.granule_position += OPUS_FRAME_SAMPLES as u64;
        self.writer
            .write_packet(
                packet[..encoded].to_vec(),
                self.serial,
                PacketWriteEndInfo::EndPage,
                self.granule_position,
            )
            .map_err(|error| error.to_string())?;
        Ok(Some(std::mem::take(self.writer.inner_mut())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_opus_pages_from_stereo_audio() {
        let mut encoder = OpusStreamEncoder::new(48_000, 128_000).unwrap();
        let headers = encoder.headers().unwrap();
        assert!(headers[0].starts_with(b"OggS"));
        assert!(headers[0].windows(8).any(|window| window == b"OpusHead"));

        let frames: Vec<_> = (0..OPUS_FRAME_SAMPLES + 2)
            .map(|index| AudioFrame {
                channels: [(index as f32).sin(), -(index as f32).sin()],
            })
            .collect();
        encoder.push(&frames);
        let page = encoder.next_page().unwrap().unwrap();
        assert!(page.starts_with(b"OggS"));
    }

    #[test]
    fn accumulates_partial_host_blocks_before_encoding() {
        let mut encoder = OpusStreamEncoder::new(44_100, 128_000).unwrap();
        let _ = encoder.headers().unwrap();
        for block in 0..10 {
            let frames: Vec<_> = (0..128)
                .map(|sample| AudioFrame {
                    channels: [
                        ((block * 128 + sample) as f32 * 0.01).sin(),
                        ((block * 128 + sample) as f32 * 0.02).cos(),
                    ],
                })
                .collect();
            encoder.push(&frames);
            if encoder.next_page().unwrap().is_some() {
                return;
            }
        }
        panic!("Opus resampler never emitted a complete packet");
    }
}
