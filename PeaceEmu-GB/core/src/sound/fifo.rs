// TODO write tests or replace with a crate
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

    pub fn write(&mut self, value: i8) {
        if self.count >= SOUND_FIFO_CAPACITY {
            return;
        }
        self.data[self.wr_pos] = value;
        self.wr_pos = (self.wr_pos + 1) % SOUND_FIFO_CAPACITY;
        self.count += 1;
    }

    pub fn read(&mut self) -> i8 {
        if self.count == 0 {
            return 0;
        };
        let value = self.data[self.rd_pos];
        self.rd_pos = (self.rd_pos + 1) % SOUND_FIFO_CAPACITY;
        self.count -= 1;
        value
    }

    pub fn count(&self) -> usize {
        self.count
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
    fn empty_fifo_reads_silence() {
        let mut fifo = SoundFifo::new();

        assert_eq!(fifo.read(), 0);
        assert_eq!(fifo.count(), 0);
    }
}
