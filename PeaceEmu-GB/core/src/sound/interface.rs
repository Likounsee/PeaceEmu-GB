use ringbuf::traits::*;
use rustboyadvance_utils::audio::{AudioRingBuffer, SampleConsumer, SampleProducer};

pub type StereoSample<T> = [T; 2];

pub trait AudioInterface {
    fn get_sample_rate(&self) -> i32 {
        44100
    }

    /// Pushes stereo sample buffer into the audio device
    /// Sample should be normilized to siged 16bit values
    /// Note: It is not guarentied that the sample will be played
    #[allow(unused_variables)]
    fn push_sample(&mut self, sample: &StereoSample<i16>) {}
}

pub struct SimpleAudioInterface {
    producer: SampleProducer,
    sample_rate: i32,
}

impl SimpleAudioInterface {
    pub fn create_channel(
        sample_rate: i32,
        buffer_size: Option<usize>,
    ) -> (Box<Self>, SampleConsumer) {
        let (producer, consumer) =
            AudioRingBuffer::new_with_capacity(buffer_size.unwrap_or(8192)).split();
        (
            Box::new(SimpleAudioInterface {
                producer,
                sample_rate,
            }),
            consumer,
        )
    }
}

impl AudioInterface for SimpleAudioInterface {
    #[inline]
    fn get_sample_rate(&self) -> i32 {
        self.sample_rate
    }

    #[inline]
    fn push_sample(&mut self, sample: &StereoSample<i16>) {
        // A stereo frame is indivisible: never enqueue only its left or right
        // channel when the host buffer has room for a single sample.
        if self.producer.vacant_len() >= sample.len() {
            let pushed = self.producer.push_slice(sample);
            debug_assert_eq!(pushed, sample.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_frame_is_dropped_atomically_when_only_one_slot_remains() {
        let (mut audio, mut consumer) = SimpleAudioInterface::create_channel(44_100, Some(2));

        audio.push_sample(&[10, 20]);
        assert_eq!(consumer.try_pop(), Some(10));

        // One slot is vacant, but a stereo frame needs two. Dropping the
        // complete frame preserves left/right channel alignment.
        audio.push_sample(&[30, 40]);

        assert_eq!(consumer.try_pop(), Some(20));
        assert_eq!(consumer.try_pop(), None);
    }

    #[test]
    fn stereo_frame_is_enqueued_in_channel_order() {
        let (mut audio, mut consumer) = SimpleAudioInterface::create_channel(44_100, Some(4));

        audio.push_sample(&[10, 20]);
        audio.push_sample(&[30, 40]);

        assert_eq!(consumer.try_pop(), Some(10));
        assert_eq!(consumer.try_pop(), Some(20));
        assert_eq!(consumer.try_pop(), Some(30));
        assert_eq!(consumer.try_pop(), Some(40));
        assert_eq!(consumer.try_pop(), None);
    }
}

pub type DynAudioInterface = Box<dyn AudioInterface>;

#[derive(Debug, Default)]
pub struct NullAudio {}

impl AudioInterface for NullAudio {}

impl NullAudio {
    pub fn new() -> Box<NullAudio> {
        Box::new(NullAudio::default())
    }
}
