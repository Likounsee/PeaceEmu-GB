use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rustboyadvance_utils::Shared;

use serde::{Deserialize, Serialize};

const NUM_EVENTS: usize = 32;

#[repr(u32)]
#[derive(Serialize, Deserialize, Debug, PartialOrd, PartialEq, Eq, Copy, Clone)]
pub enum GpuEvent {
    HDraw,
    HBlank,
    VBlankHDraw,
    VBlankHBlank,
}

#[repr(u32)]
#[derive(Serialize, Deserialize, Debug, PartialOrd, PartialEq, Eq, Copy, Clone)]
pub enum ApuEvent {
    Psg1Generate,
    Psg2Generate,
    Psg3Generate,
    Psg4Generate,
    Sample,
}

#[repr(u32)]
#[derive(Serialize, Deserialize, Debug, PartialOrd, PartialEq, Eq, Copy, Clone)]
pub enum EventType {
    RunLimitReached,
    Gpu(GpuEvent),
    Apu(ApuEvent),
    DmaActivateChannel(usize),
    TimerOverflow(usize),
    // Appended to preserve serialized discriminants of historical events.
    SerialTransferComplete,
    // UART byte transmission completes after its framed bit periods elapse.
    UartTransmitComplete,
}

#[derive(Serialize, Deserialize, Debug, Clone, Eq)]
pub struct Event {
    typ: EventType,
    /// Timestamp in cycles
    time: usize,
}

impl Event {
    pub fn new(typ: EventType, time: usize) -> Event {
        Event { typ, time }
    }

    #[inline]
    fn get_type(&self) -> EventType {
        self.typ
    }
}

/// Future event is an event to be scheduled in x cycles from now
pub type FutureEvent = (EventType, usize);

impl Event {
    #[inline]
    fn is_run_limit(&self) -> bool {
        self.typ == EventType::RunLimitReached
    }
}

impl Ord for Event {
    fn cmp(&self, other: &Self) -> Ordering {
        self.time
            .cmp(&other.time)
            .reverse()
            // Run limits must be handled after every hardware event at the same timestamp.
            .then_with(|| other.is_run_limit().cmp(&self.is_run_limit()))
    }
}

impl PartialOrd for Event {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Event {
    fn eq(&self, other: &Self) -> bool {
        self.time == other.time && self.is_run_limit() == other.is_run_limit()
    }
}

/// Event scheduelr for cycle aware components
/// The scheduler should be "shared" to all event generating components.
/// Each event generator software component can call Scheduler::schedule to generate an event later in the emulation.
/// The scheduler should be updated for each increment in CPU cycles,
///
/// The main emulation loop can then call Scheduler::process_pending to handle the events.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Scheduler {
    timestamp: usize,
    events: BinaryHeap<Event>,
}

pub type SharedScheduler = Shared<Scheduler>;

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            timestamp: 0,
            events: BinaryHeap::with_capacity(NUM_EVENTS),
        }
    }
}

impl Scheduler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn new_shared() -> SharedScheduler {
        Scheduler::new().make_shared()
    }

    pub fn make_shared(self) -> SharedScheduler {
        SharedScheduler::new(self)
    }

    #[inline]
    #[allow(unused)]
    pub fn num_pending_events(&self) -> usize {
        self.events.len()
    }

    #[inline]
    #[allow(unused)]
    pub fn peek_next(&self) -> Option<EventType> {
        self.events.peek().map(|e| e.typ)
    }

    /// Schedule an event to be executed in `when` cycles from now
    pub fn schedule(&mut self, event: FutureEvent) {
        let (typ, when) = event;
        let event = Event::new(typ, self.timestamp.saturating_add(when));
        self.events.push(event);
    }

    /// Schedule an event to be executed at an exact timestamp, can be used to schedule "past" events.
    pub fn schedule_at(&mut self, event_typ: EventType, timestamp: usize) {
        self.events.push(Event::new(event_typ, timestamp));
    }

    /// Cancel all events with type `typ`
    /// This method is rather expansive to call since we are reallocating the entire event tree
    /// Reschedule a future event without discarding an event that is already due.
    pub fn reschedule_future(&mut self, typ: EventType, when: usize) {
        let due_event_exists = self
            .events
            .iter()
            .any(|event| event.typ == typ && event.time <= self.timestamp);

        let mut new_events = BinaryHeap::with_capacity(NUM_EVENTS);
        self.events
            .iter()
            .filter(|event| {
                event.typ != typ || (due_event_exists && event.time <= self.timestamp)
            })
            .for_each(|event| new_events.push(event.clone()));
        self.events = new_events;

        if !due_event_exists {
            self.schedule((typ, when));
        }
    }

    pub fn cancel_pending(&mut self, typ: EventType) {
        let mut new_events = BinaryHeap::with_capacity(NUM_EVENTS);
        self.events
            .iter()
            .filter(|e| e.typ != typ)
            .for_each(|e| new_events.push(e.clone()));
        self.events = new_events;
    }

    /// Updates the scheduler timestamp
    #[inline]
    pub fn update(&mut self, cycles: usize) {
        self.timestamp = self.timestamp.saturating_add(cycles);
    }

    pub fn pop_pending_event(&mut self) -> Option<(EventType, usize)> {
        if let Some(event) = self.events.peek() {
            if self.timestamp >= event.time {
                // remove the event
                let event = self.events.pop().unwrap_or_else(|| unreachable!());
                Some((event.get_type(), event.time))
            } else {
                None
            }
        } else {
            None
        }
    }

    #[inline]
    pub fn fast_forward_to_next(&mut self) {
        self.timestamp = self.timestamp.saturating_add(self.get_cycles_to_next_event());
    }

    #[inline]
    /// Return the remaining cycles until the next event of this type.
    /// A due event returns zero; no matching event returns None.
    pub fn cycles_until_event(&self, typ: EventType) -> Option<usize> {
        self.events
            .iter()
            .filter(|event| event.typ == typ)
            .map(|event| event.time.saturating_sub(self.timestamp))
            .min()
    }

    pub fn get_cycles_to_next_event(&self) -> usize {
        if let Some(event) = self.events.peek() {
            event.time.saturating_sub(self.timestamp)
        } else {
            0
        }
    }

    #[inline]
    pub fn peek_next_timestamp(&self) -> Option<usize> {
        self.events.peek().map(|event| event.time)
    }

    #[inline]
    /// Safety - Only safe to call when we know the event queue is not empty.
    pub unsafe fn timestamp_of_next_event_unchecked(&self) -> usize {
        self.events
            .peek()
            .unwrap_or_else(|| unsafe { std::hint::unreachable_unchecked() })
            .time
    }

    #[inline]
    pub fn timestamp(&self) -> usize {
        self.timestamp
    }

    #[allow(unused)]
    fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn measure_cycles<F: FnMut()>(&mut self, mut f: F) -> usize {
        let start = self.timestamp;
        f();
        self.timestamp - start
    }
}

pub trait SchedulerConnect {
    fn connect_scheduler(&mut self, scheduler: SharedScheduler);
}

#[cfg(test)]
mod test {

    use super::*;

    /// Some usecase example where a struct holds the scheduler
    struct Holder {
        sched: SharedScheduler,
        event_bitmask: u32,
    }

    const BIT_GPU_VBLANKHDRAW: u32 = 1 << 0;
    const BIT_APU_PSG1GENERATE: u32 = 1 << 1;
    const BIT_APU_PSG2GENERATE: u32 = 1 << 2;
    const BIT_APU_PSG3GENERATE: u32 = 1 << 3;
    const BIT_APU_PSG4GENERATE: u32 = 1 << 4;
    const BIT_APU_SAMPLE: u32 = 1 << 5;

    #[inline]
    fn get_event_bit(e: EventType) -> u32 {
        match e {
            EventType::Gpu(GpuEvent::VBlankHDraw) => BIT_GPU_VBLANKHDRAW,
            EventType::Apu(ApuEvent::Psg1Generate) => BIT_APU_PSG1GENERATE,
            EventType::Apu(ApuEvent::Psg2Generate) => BIT_APU_PSG2GENERATE,
            EventType::Apu(ApuEvent::Psg3Generate) => BIT_APU_PSG3GENERATE,
            EventType::Apu(ApuEvent::Psg4Generate) => BIT_APU_PSG4GENERATE,
            EventType::Apu(ApuEvent::Sample) => BIT_APU_SAMPLE,
            _ => unimplemented!("unsupported event for this test"),
        }
    }

    impl Holder {
        fn new() -> Holder {
            Holder {
                sched: Scheduler::new_shared(),
                event_bitmask: 0,
            }
        }

        fn is_event_done(&self, e: EventType) -> bool {
            (self.event_bitmask & get_event_bit(e)) != 0
        }
        fn handle_event(&mut self, e: EventType, extra_cycles: usize) {
            println!("[holder] got event {:?} extra_cycles {}", e, extra_cycles);
            self.event_bitmask |= get_event_bit(e);
        }
    }

    #[test]
    fn scheduler_timestamp_and_deadlines_saturate_instead_of_wrapping() {
        let mut scheduler = Scheduler::new();
        scheduler.timestamp = usize::MAX - 2;

        scheduler.schedule((EventType::RunLimitReached, 5));
        assert_eq!(scheduler.peek_next_timestamp(), Some(usize::MAX));

        scheduler.update(10);
        assert_eq!(scheduler.timestamp(), usize::MAX);
        assert_eq!(
            scheduler.pop_pending_event(),
            Some((EventType::RunLimitReached, usize::MAX))
        );

        scheduler.timestamp = usize::MAX - 1;
        scheduler.schedule((EventType::Gpu(GpuEvent::HDraw), 1));
        scheduler.fast_forward_to_next();
        assert_eq!(scheduler.timestamp(), usize::MAX);
        assert_eq!(
            scheduler.pop_pending_event(),
            Some((EventType::Gpu(GpuEvent::HDraw), usize::MAX))
        );
    }

    #[test]
    fn test_scheduler_ordering() {
        let mut holder = Holder::new();
        let mut sched = holder.sched.clone();
        holder
            .sched
            .schedule((EventType::Gpu(GpuEvent::VBlankHDraw), 240));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Psg1Generate), 60));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Sample), 512));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Psg2Generate), 13));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Psg4Generate), 72));

        assert_eq!(
            sched.events.pop(),
            Some(Event::new(EventType::Apu(ApuEvent::Psg2Generate), 13))
        );
    }

    #[test]
    fn test_scheduler() {
        let mut holder = Holder::new();

        // clone the sched so we get a reference that is not owned by the holder
        // SAFETY: since the SharedScheduler is built upon an UnsafeCell instead of RefCell, we are sacrificing runtime safety checks for performance.
        //  It is safe since the events iteration allows the EventHandler to modify the queue.

        let mut sched = holder.sched.clone();
        holder
            .sched
            .schedule((EventType::Gpu(GpuEvent::VBlankHDraw), 240));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Psg1Generate), 60));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Sample), 512));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Psg2Generate), 13));
        holder
            .sched
            .schedule((EventType::Apu(ApuEvent::Psg4Generate), 72));

        println!("all events");
        for e in sched.events.iter() {
            let typ = e.get_type();
            println!("{:?}", typ);
        }

        macro_rules! run_for {
            ($cycles:expr) => {
                println!("running the scheduler for {} cycles", $cycles);
                sched.update($cycles);
                while let Some((event, cycles_late)) = sched.pop_pending_event() {
                    holder.handle_event(event, cycles_late);
                }
                if (!sched.is_empty()) {
                    println!(
                        "cycles for next event: {}",
                        sched.get_cycles_to_next_event()
                    );
                }
            };
        }

        run_for!(100);

        println!("{:?}", *sched);
        assert!(holder.is_event_done(EventType::Apu(ApuEvent::Psg1Generate)));
        assert!(holder.is_event_done(EventType::Apu(ApuEvent::Psg2Generate)));
        assert!(holder.is_event_done(EventType::Apu(ApuEvent::Psg4Generate)));
        assert!(!holder.is_event_done(EventType::Apu(ApuEvent::Sample)));
        assert!(!holder.is_event_done(EventType::Gpu(GpuEvent::VBlankHDraw)));

        run_for!(100);

        assert!(!holder.is_event_done(EventType::Gpu(GpuEvent::VBlankHDraw)));
        assert!(!holder.is_event_done(EventType::Apu(ApuEvent::Sample)));

        run_for!(100);

        assert!(holder.is_event_done(EventType::Gpu(GpuEvent::VBlankHDraw)));
        assert!(!holder.is_event_done(EventType::Apu(ApuEvent::Sample)));

        run_for!(211);

        assert!(!holder.is_event_done(EventType::Apu(ApuEvent::Sample)));

        run_for!(1);

        assert!(holder.is_event_done(EventType::Apu(ApuEvent::Sample)));

        println!("all events (holder)");
        for e in holder.sched.events.iter() {
            let typ = e.get_type();
            println!("{:?}", typ);
        }

        println!("all events (cloned again)");
        let sched_cloned = holder.sched.clone();
        for e in sched_cloned.events.iter() {
            let typ = e.get_type();
            println!("{:?}", typ);
        }
    }

    #[test]
    fn reschedule_future_replaces_a_not_yet_due_event() {
        let mut sched = Scheduler::new();
        let event = EventType::Apu(ApuEvent::Sample);
        sched.schedule((event, 100));
        sched.update(10);

        sched.reschedule_future(event, 20);

        assert_eq!(sched.get_cycles_to_next_event(), 20);
        sched.update(20);
        assert_eq!(sched.pop_pending_event(), Some((event, 30)));
    }

    #[test]
    fn reschedule_future_preserves_an_event_already_due() {
        let mut sched = Scheduler::new();
        let event = EventType::Apu(ApuEvent::Sample);
        sched.schedule((event, 10));
        sched.update(10);

        sched.reschedule_future(event, 20);

        assert_eq!(sched.pop_pending_event(), Some((event, 10)));
        assert_eq!(sched.pop_pending_event(), None);
    }

    #[test]
    fn run_limit_is_processed_after_all_hardware_events_at_same_timestamp() {
        let mut sched = Scheduler::new();
        let hardware_events = [
            EventType::TimerOverflow(0),
            EventType::TimerOverflow(1),
            EventType::TimerOverflow(2),
            EventType::TimerOverflow(3),
            EventType::Gpu(GpuEvent::HDraw),
            EventType::Gpu(GpuEvent::HBlank),
            EventType::Gpu(GpuEvent::VBlankHDraw),
            EventType::Gpu(GpuEvent::VBlankHBlank),
            EventType::Apu(ApuEvent::Psg1Generate),
            EventType::Apu(ApuEvent::Psg2Generate),
            EventType::Apu(ApuEvent::Psg3Generate),
            EventType::Apu(ApuEvent::Psg4Generate),
            EventType::Apu(ApuEvent::Sample),
            EventType::DmaActivateChannel(0),
            EventType::DmaActivateChannel(1),
            EventType::DmaActivateChannel(2),
            EventType::DmaActivateChannel(3),
            EventType::SerialTransferComplete,
            EventType::UartTransmitComplete,
        ];

        // Insert the run limit first and interleave hardware events to ensure
        // ordering does not depend on insertion order or event kind.
        sched.schedule_at(EventType::RunLimitReached, 10);
        for event in hardware_events {
            sched.schedule_at(event, 10);
        }
        sched.update(10);

        for _ in hardware_events {
            let (event, timestamp) = sched.pop_pending_event().expect("hardware event");
            assert_ne!(event, EventType::RunLimitReached);
            assert_eq!(timestamp, 10);
        }
        assert_eq!(
            sched.pop_pending_event(),
            Some((EventType::RunLimitReached, 10))
        );
        assert_eq!(sched.pop_pending_event(), None);
    }

    #[test]
    fn overdue_event_has_zero_cycles_until_due() {
        let mut sched = Scheduler::new();
        let event = EventType::DmaActivateChannel(1);

        sched.schedule_at(event, 4);
        sched.update(7);

        assert_eq!(sched.get_cycles_to_next_event(), 0);
        assert_eq!(sched.pop_pending_event(), Some((event, 4)));
    }

    #[test]
    fn fast_forward_does_not_move_time_back_for_overdue_event() {
        let mut sched = Scheduler::new();

        sched.schedule_at(EventType::TimerOverflow(0), 8);
        sched.update(12);
        sched.fast_forward_to_next();

        assert_eq!(sched.timestamp(), 12);
        assert_eq!(
            sched.pop_pending_event(),
            Some((EventType::TimerOverflow(0), 8))
        );
    }

}
