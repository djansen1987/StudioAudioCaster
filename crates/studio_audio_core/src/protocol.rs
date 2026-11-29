use crate::AudioFrame;
use std::net::Ipv4Addr;

pub const VBAN_HEADER_SIZE: usize = 28;
pub const VBAN_MAGIC: &[u8; 4] = b"VBAN";
pub const VBAN_DEFAULT_PORT: u16 = 6980;
pub const VBAN_STREAM_NAME_SIZE: usize = 16;
pub const VBAN_FRAMES_PER_PACKET: usize = 256;

const VBAN_SAMPLE_RATES: [(u32, u8); 13] = [
    (6000, 0),
    (12000, 1),
    (24000, 2),
    (32000, 3),
    (44100, 4),
    (48000, 5),
    (64000, 6),
    (88200, 7),
    (96000, 8),
    (128000, 9),
    (176400, 10),
    (192000, 11),
    (384000, 12),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VbanPacketConfig {
    pub destination: Ipv4Addr,
    pub port: u16,
    pub stream_name: String,
}

pub fn sample_rate_index(sample_rate: u32) -> Option<u8> {
    VBAN_SAMPLE_RATES
        .iter()
        .find_map(|(rate, index)| (*rate == sample_rate).then_some(*index))
}

pub fn encode_vban_packet(
    frames: &[AudioFrame],
    sample_rate: u32,
    stream_name: &str,
    frame_counter: u32,
) -> Result<Vec<u8>, VbanEncodeError> {
    let sample_rate_index = sample_rate_index(sample_rate)
        .ok_or(VbanEncodeError::UnsupportedSampleRate(sample_rate))?;
    if frames.is_empty() || frames.len() > VBAN_FRAMES_PER_PACKET {
        return Err(VbanEncodeError::InvalidFrameCount(frames.len()));
    }

    let mut packet = vec![0; VBAN_HEADER_SIZE + frames.len() * 2 * 2];
    packet[0..4].copy_from_slice(VBAN_MAGIC);
    packet[4] = sample_rate_index;
    packet[5] = (frames.len() - 1) as u8;
    packet[6] = 1;
    packet[7] = 1;
    let name = normalize_vban_stream_name(stream_name);
    packet[8..8 + name.len()].copy_from_slice(name.as_bytes());
    packet[24..28].copy_from_slice(&frame_counter.to_le_bytes());

    let mut offset = VBAN_HEADER_SIZE;
    for frame in frames {
        for sample in frame.channels {
            let sample = sample.clamp(-1.0, 1.0);
            let pcm = (sample * i16::MAX as f32).round() as i16;
            packet[offset..offset + 2].copy_from_slice(&pcm.to_le_bytes());
            offset += 2;
        }
    }

    Ok(packet)
}

#[derive(Debug, thiserror::Error)]
pub enum VbanEncodeError {
    #[error("VBAN sample rate {0} is unsupported")]
    UnsupportedSampleRate(u32),
    #[error("VBAN frame count {0} is outside 1..={VBAN_FRAMES_PER_PACKET}")]
    InvalidFrameCount(usize),
}

pub fn normalize_vban_stream_name(stream_name: &str) -> String {
    stream_name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, ' ' | '_' | '-' | '.') {
                character
            } else {
                '_'
            }
        })
        .take(VBAN_STREAM_NAME_SIZE)
        .collect()
}

pub fn wave_header(sample_rate: u32) -> [u8; 44] {
    const CHANNELS: u16 = 2;
    const BITS_PER_SAMPLE: u16 = 24;
    const BLOCK_ALIGN: u16 = CHANNELS * (BITS_PER_SAMPLE / 8);

    let mut header = [0; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * u32::from(BLOCK_ALIGN);
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&BLOCK_ALIGN.to_le_bytes());
    header[34..36].copy_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    header
}

pub fn pcm24_bytes(frames: &[AudioFrame]) -> Vec<u8> {
    let mut output = Vec::with_capacity(frames.len() * 2 * 3);
    for frame in frames {
        for sample in frame.channels {
            let sample = (sample.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
            output.extend_from_slice(&sample.to_le_bytes()[..3]);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vban_header_has_expected_layout() {
        let packet = encode_vban_packet(
            &[AudioFrame {
                channels: [1.0, -1.0],
            }],
            48_000,
            "StudioCaster",
            42,
        )
        .unwrap();

        assert_eq!(&packet[..4], b"VBAN");
        assert_eq!(packet[4], 5);
        assert_eq!(packet[5], 0);
        assert_eq!(packet[6], 1);
        assert_eq!(packet[7], 1);
        assert_eq!(&packet[8..20], b"StudioCaster");
        assert_eq!(&packet[20..24], [0, 0, 0, 0]);
        assert_eq!(&packet[24..28], &42u32.to_le_bytes());
        assert_eq!(packet.len(), 32);
    }

    #[test]
    fn vban_rejects_invalid_sample_rates() {
        assert!(matches!(
            encode_vban_packet(&[AudioFrame::default()], 11_025, "Studio", 0),
            Err(VbanEncodeError::UnsupportedSampleRate(11_025))
        ));
    }

    #[test]
    fn vban_stream_names_are_bounded_and_ascii_safe() {
        assert_eq!(
            normalize_vban_stream_name("Stüdio Stream: Main"),
            "St_dio Stream_ M"
        );
    }

    #[test]
    fn wav_header_describes_24_bit_stereo() {
        let header = wave_header(96_000);
        assert_eq!(&header[0..4], b"RIFF");
        assert_eq!(&header[22..24], &2u16.to_le_bytes());
        assert_eq!(&header[24..28], &96_000u32.to_le_bytes());
        assert_eq!(&header[34..36], &24u16.to_le_bytes());
    }
}
