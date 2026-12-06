const SOUND_FIFO_CAPACITY: usize = 32;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SoundFifo {
    wr_pos: usize,
    rd_pos: usize,
    count: usize,
    data: [i8; SOUND_FIFO_CAPACITY],
}

impl SoundFifo {
    pub fn new() -> SoundFifo {
        SoundFifo {
            wr_pos: 0,
            rd_pos: 0,
            count: 0,
            data: [0; SOUND_FIFO_CAPACITY],
        }
    }

    /// Repair ring-buffer invariants before touching the backing array.
    /// Save states are external input and may contain invalid indices or counts.
    #[inline]
    fn normalize(&mut self) {
        self.wr_pos %= SOUND_FIFO_CAPACITY;
        self.rd_pos %= SOUND_FIFO_CAPACITY;
        self.count = self.count.min(SOUND_FIFO_CAPACITY);
    }

    pub fn write(&mut self, value: i8) {
        self.normalize();
        if self.count >= SOUND_FIFO_CAPACITY {
            return;
        }
        self.data[self.wr_pos] = value;
        self.wr_pos = (self.wr_pos + 1) % SOUND_FIFO_CAPACITY;
        self.count += 1;
    }

    pub fn read(&mut self) -> i8 {
        self.normalize();
        if self.count == 0 {
            return 0;
        }
        let value = self.data[self.rd_pos];
        self.rd_pos = (self.rd_pos + 1) % SOUND_FIFO_CAPACITY;
        self.count -= 1;
        value
    }

    pub fn count(&self) -> usize {
        self.count.min(SOUND_FIFO_CAPACITY)
    }

    pub fn reset(&mut self) {
        self.wr_pos = 0;
        self.rd_pos = 0;
        self.count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_preserves_order_across_ring_buffer_wraparound() {
        let mut fifo = SoundFifo::new();

        for value in 0..SOUND_FIFO_CAPACITY as i8 {
            fifo.write(value);
        }
        for expected in 0..16i8 {
            assert_eq!(fifo.read(), expected);
        }
        for value in 32..48i8 {
            fifo.write(value);
        }

        assert_eq!(fifo.count(), SOUND_FIFO_CAPACITY);
        for expected in 16..32i8 {
            assert_eq!(fifo.read(), expected);
        }
        for expected in 32..48i8 {
            assert_eq!(fifo.read(), expected);
        }
        assert_eq!(fifo.count(), 0);
    }

    #[test]
    fn fifo_drops_writes_when_full_without_corrupting_existing_data() {
        let mut fifo = SoundFifo::new();

        for value in 0..SOUND_FIFO_CAPACITY as i8 {
            fifo.write(value);
        }
        fifo.write(99);

        assert_eq!(fifo.count(), SOUND_FIFO_CAPACITY);
        for expected in 0..SOUND_FIFO_CAPACITY as i8 {
            assert_eq!(fifo.read(), expected);
        }
        assert_eq!(fifo.read(), 0);
    }

    #[test]
    fn corrupted_fifo_state_is_normalized_before_access() {
        let mut fifo = SoundFifo::new();
        fifo.wr_pos = usize::MAX;
        fifo.rd_pos = usize::MAX;
        fifo.count = usize::MAX;

        assert_eq!(fifo.count(), SOUND_FIFO_CAPACITY);
        assert_eq!(fifo.read(), 0);
        assert_eq!(fifo.count(), SOUND_FIFO_CAPACITY - 1);

        fifo.reset();
        fifo.wr_pos = usize::MAX;
        fifo.rd_pos = usize::MAX;
        fifo.write(0x2a);
        assert_eq!(fifo.count(), 1);
        assert_eq!(fifo.read(), 0x2a);
        assert_eq!(fifo.count(), 0);
    }

    #[test]
    fn fifo_reset_discards_queued_samples_and_restarts_indices() {
        let mut fifo = SoundFifo::new();
        fifo.write(10);
        fifo.write(11);
        fifo.reset();

        assert_eq!(fifo.count(), 0);
        assert_eq!(fifo.read(), 0);

        fifo.write(42);
        assert_eq!(fifo.read(), 42);
        assert_eq!(fifo.count(), 0);
    }

    #[test]
    fn fifo_matches_reference_queue_under_long_mixed_read_write_sequences() {
        use std::collections::VecDeque;

        let mut fifo = SoundFifo::new();
        let mut reference = VecDeque::new();
        let mut state = 0x6d2b_79f5u32;

        // Deterministic pseudo-random operations exercise full/empty edges,
        // repeated wraparound and interleaved producer/consumer behavior.
        for operation in 0..50_000usize {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;

            if state & 3 != 0 {
                let value = (state >> 8) as u8 as i8;
                fifo.write(value);
                if reference.len() < SOUND_FIFO_CAPACITY {
                    reference.push_back(value);
                }
            } else {
                let expected = reference.pop_front().unwrap_or(0);
                assert_eq!(
                    fifo.read(),
                    expected,
                    "FIFO value diverged from reference at operation {operation}",
                );
            }

            assert_eq!(
                fifo.count(),
                reference.len(),
                "FIFO occupancy diverged at operation {operation}",
            );
        }

        while let Some(expected) = reference.pop_front() {
            assert_eq!(fifo.read(), expected);
        }
        assert_eq!(fifo.count(), 0);
        assert_eq!(fifo.read(), 0);
    }

    #[test]
    fn empty_fifo_reads_silence() {
        let mut fifo = SoundFifo::new();

        assert_eq!(fifo.read(), 0);
        assert_eq!(fifo.count(), 0);
    }
}
