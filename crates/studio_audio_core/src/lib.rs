mod host_info;
mod opus;
mod protocol;
pub mod runtime;

pub use host_info::{HostMetadata, host_metadata};
pub use protocol::{
    VBAN_DEFAULT_PORT, VBAN_FRAMES_PER_PACKET, VBAN_HEADER_SIZE, VBAN_STREAM_NAME_SIZE,
    VbanEncodeError, VbanPacketConfig, encode_vban_packet, pcm24_bytes, sample_rate_index,
    wave_header,
};
pub use runtime::RuntimeControl;
pub use runtime::{AudioRuntime, AudioRuntimeConfig, RuntimeStatus, RuntimeStatusSnapshot};

use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub const CHANNEL_COUNT: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioFrame {
    pub channels: [f32; CHANNEL_COUNT],
}

#[derive(Debug, Default)]
pub struct TransportStats {
    frames_dropped: AtomicU64,
    frames_drained: AtomicU64,
}

impl TransportStats {
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn frames_dropped(&self) -> u64 {
        self.frames_dropped.load(Ordering::Relaxed)
    }

    pub fn frames_drained(&self) -> u64 {
        self.frames_drained.load(Ordering::Relaxed)
    }
}

pub struct AudioProducer {
    producer: Producer<AudioFrame>,
    stats: Arc<TransportStats>,
}

impl AudioProducer {
    pub fn push(&mut self, frame: AudioFrame) -> Result<(), PushError<AudioFrame>> {
        self.producer.push(frame).inspect_err(|_| {
            self.stats.frames_dropped.fetch_add(1, Ordering::Relaxed);
        })
    }
}

pub struct AudioConsumer {
    consumer: Consumer<AudioFrame>,
    stats: Arc<TransportStats>,
}

impl AudioConsumer {
    fn drain_into(&mut self, frames: &mut Vec<AudioFrame>) {
        while let Ok(frame) = self.consumer.pop() {
            frames.push(frame);
        }
        if !frames.is_empty() {
            self.stats
                .frames_drained
                .fetch_add(frames.len() as u64, Ordering::Relaxed);
        }
    }
}

pub fn audio_transport(
    capacity: usize,
    stats: Arc<TransportStats>,
) -> (AudioProducer, AudioConsumer) {
    let (producer, consumer) = RingBuffer::new(capacity.max(2));
    (
        AudioProducer {
            producer,
            stats: stats.clone(),
        },
        AudioConsumer { consumer, stats },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_buffer_drops_frames_without_blocking() {
        let stats = TransportStats::shared();
        let (mut producer, mut consumer) = audio_transport(2, stats.clone());
        producer
            .push(AudioFrame {
                channels: [1.0, -1.0],
            })
            .unwrap();
        producer
            .push(AudioFrame {
                channels: [0.5, -0.5],
            })
            .unwrap();
        assert!(
            producer
                .push(AudioFrame {
                    channels: [0.25, -0.25],
                })
                .is_err()
        );
        assert_eq!(stats.frames_dropped(), 1);

        let mut frames = Vec::new();
        consumer.drain_into(&mut frames);
        assert_eq!(frames.len(), 2);
    }

    #[test]
    fn frames_retain_stereo_order() {
        let stats = TransportStats::shared();
        let (mut producer, mut consumer) = audio_transport(2, stats);
        let frames = [[0.1, -0.1], [0.2, -0.2]];
        for channels in frames {
            producer.push(AudioFrame { channels }).unwrap();
        }

        let mut drained = Vec::new();
        consumer.drain_into(&mut drained);
        assert_eq!(drained[0].channels, frames[0]);
        assert_eq!(drained[1].channels, frames[1]);
    }
}
