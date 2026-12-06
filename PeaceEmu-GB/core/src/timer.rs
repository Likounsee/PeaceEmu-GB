use super::dma::DmaController;
use super::interrupt::{self, Interrupt, InterruptConnect, SharedInterruptFlags};
use super::iodev::consts::*;
use super::sched::{EventType, FutureEvent, Scheduler};
use super::sound::SoundController;

use num::FromPrimitive;
use serde::{Deserialize, Serialize};

const SHIFT_LUT: [usize; 4] = [0, 6, 8, 10];
const TIMER_CONTROL_WRITABLE_MASK: u16 = 0x00c7;

#[inline]
fn timer_control_mask(id: usize) -> u16 {
    if id == 0 {
        TIMER_CONTROL_WRITABLE_MASK & !(1 << 2)
    } else {
        TIMER_CONTROL_WRITABLE_MASK
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Timer {
    // registers
    pub ctl: TimerCtl,
    pub data: u16,
    pub initial_data: u16,

    start_time: usize,
    is_scheduled: bool,

    irq: Interrupt,
    interrupt_flags: SharedInterruptFlags,
    timer_id: usize,
    prescalar_shift: usize,
}

impl Timer {
    pub fn new(timer_id: usize, interrupt_flags: SharedInterruptFlags) -> Timer {
        if timer_id > 3 {
            panic!("invalid timer id {}", timer_id);
        }
        Timer {
            timer_id,
            irq: Interrupt::from_usize(timer_id + 3).unwrap(),
            interrupt_flags,
            data: 0,
            ctl: TimerCtl(0),
            initial_data: 0,
            prescalar_shift: 0,
            start_time: 0,
            is_scheduled: false,
        }
    }

    #[inline]
    fn clock_shift(&self) -> usize {
        // `prescalar_shift` is serialized for save-state compatibility, but it is
        // redundant with TMxCNT_H. Never trust it after deserialization: a
        // malformed value could make a shift panic or overflow scheduling math.
        SHIFT_LUT[self.ctl.prescalar() as usize]
    }

    #[inline]
    fn ticks_to_overflow(&self) -> u32 {
        0x1_0000 - (self.data as u32)
    }

    #[inline]
    fn sync_timer_data(&mut self, timestamp: usize) {
        // Account only for complete prescaler periods. Advance the reference time
        // by those periods so repeated reads cannot count the same cycles twice.
        let elapsed_cycles = timestamp.saturating_sub(self.start_time);
        let clock_shift = self.clock_shift();
        let ticks_passed = elapsed_cycles >> clock_shift;
        let accounted_cycles = ticks_passed << clock_shift;

        // A scheduler event may be serviced a few cycles after its exact
        // deadline. Keep the readable counter correct across one or more
        // overflows; the queued event still performs IRQ/cascade/audio effects.
        self.advance_counter(ticks_passed);
        self.start_time = self.start_time.saturating_add(accounted_cycles);
    }

    #[inline]
    fn overflow(&mut self) {
        // Reload the counter. IRQ and downstream peripheral effects are
        // dispatched separately so delayed callbacks can be coalesced.
        self.data = self.initial_data;
    }

    /// Advance the counter without producing interrupt side effects.
    /// Scheduler events remain responsible for IRQ, cascade and audio handling.
    fn advance_counter(&mut self, ticks: usize) -> usize {
        let ticks_to_overflow = self.ticks_to_overflow() as usize;
        if ticks < ticks_to_overflow {
            self.data = self.data.wrapping_add(ticks as u16);
            return 0;
        }

        let ticks_after_first_overflow = ticks - ticks_to_overflow;
        let reload_period = 0x1_0000usize - self.initial_data as usize;
        let num_overflows = 1 + ticks_after_first_overflow / reload_period;
        let remaining_ticks = ticks_after_first_overflow % reload_period;

        self.data = self.initial_data.wrapping_add(remaining_ticks as u16);
        num_overflows
    }

    /// Increment the timer and request its IRQ when at least one overflow occurs.
    fn update(&mut self, ticks: usize) -> usize {
        self.advance_counter(ticks)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Timers {
    timers: [Timer; 4],
    running_timers: u8,

    #[cfg(feature = "debugger")]
    pub trace: bool,
}

impl InterruptConnect for Timers {
    fn connect_irq(&mut self, interrupt_flags: SharedInterruptFlags) {
        for (timer_id, timer) in self.timers.iter_mut().enumerate() {
            if timer.timer_id != timer_id || timer.irq != Interrupt::from_usize(timer_id + 3).unwrap() {
                warn!(
                    "normalizing restored timer identity (slot={}, serialized={})",
                    timer_id, timer.timer_id
                );
                // The array slot is the hardware timer identity. Restore the
                // matching IRQ line instead of trusting redundant save-state data.
                timer.timer_id = timer_id;
                timer.irq = Interrupt::from_usize(timer_id + 3)
                    .expect("timer interrupt index is valid");
            }
            timer.interrupt_flags = interrupt_flags.clone();
        }
    }
}

impl std::ops::Index<usize> for Timers {
    type Output = Timer;
    fn index(&self, index: usize) -> &Self::Output {
        &self.timers[index]
    }
}

impl std::ops::IndexMut<usize> for Timers {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.timers[index]
    }
}

impl Timers {
    pub fn new(interrupt_flags: SharedInterruptFlags) -> Timers {
        Timers {
            timers: [
                Timer::new(0, interrupt_flags.clone()),
                Timer::new(1, interrupt_flags.clone()),
                Timer::new(2, interrupt_flags.clone()),
                Timer::new(3, interrupt_flags.clone()),
            ],
            running_timers: 0,

            #[cfg(feature = "debugger")]
            trace: false,
        }
    }

    fn prepare_next_overflow_event(&mut self, id: usize, start_time: usize) -> FutureEvent {
        let timer = &mut self.timers[id];
        timer.is_scheduled = true;
        timer.start_time = start_time;
        let cycles = (timer.ticks_to_overflow() as usize) << timer.clock_shift();
        (EventType::TimerOverflow(id), cycles)
    }

    fn cancel_timer_event(&mut self, id: usize, sched: &mut Scheduler) {
        sched.cancel_pending(EventType::TimerOverflow(id));
        self[id].is_scheduled = false;
    }

    /// Dispatch the side effects of one or more elapsed overflows.
    ///
    /// Cascade timers consume the predecessor's overflow count in one
    /// arithmetic step. IRQ flags are level bits, so coalescing repeated
    /// overflows does not lose interrupt information; Direct Sound receives
    /// the full count so its FIFO can account for every timer edge.
    fn dispatch_timer_overflows(
        &mut self,
        id: usize,
        num_overflows: usize,
        apu: &mut SoundController,
        dmac: &mut DmaController,
    ) {
        if num_overflows == 0 {
            return;
        }

        if self[id].ctl.irq_enabled() {
            interrupt::signal_irq(&self.timers[id].interrupt_flags, self[id].irq);
        }

        if id < 3 {
            let next_timer_id = id + 1;
            let next_timer = &mut self.timers[next_timer_id];
            if next_timer.ctl.enabled() && next_timer.ctl.cascade() {
                let cascaded_overflows = next_timer.update(num_overflows);
                self.dispatch_timer_overflows(next_timer_id, cascaded_overflows, apu, dmac);
            }
        }

        if id == 0 || id == 1 {
            apu.handle_timer_overflow(dmac, id, num_overflows);
        }
    }

    fn handle_timer_overflow(
        &mut self,
        id: usize,
        apu: &mut SoundController,
        dmac: &mut DmaController,
    ) {
        self[id].overflow();
        self.dispatch_timer_overflows(id, 1, apu, dmac);
    }

    pub fn handle_overflow_event(
        &mut self,
        id: usize,
        overflow_time: usize,
        apu: &mut SoundController,
        dmac: &mut DmaController,
    ) -> FutureEvent {
        self.handle_timer_overflow(id, apu, dmac);
        self.prepare_next_overflow_event(id, overflow_time)
    }

    pub fn write_timer_ctl(&mut self, id: usize, value: u16, sched: &mut Scheduler) {
        // TMxCNT_H only implements prescaler, cascade, IRQ and enable bits.
        // Reserved bits always read as zero and must not leak into save states.
        let new_ctl = TimerCtl(value & timer_control_mask(id));
        #[cfg(feature = "debugger")]
        let old_enabled = self.timers[id].ctl.enabled();
        let was_enabled = self.timers[id].ctl.enabled();
        let new_enabled = new_ctl.enabled();

        // Preserve elapsed ticks before changing the clock source or stopping
        // a running timer. Cascade timers are advanced only by their predecessor.
        if was_enabled && self.timers[id].is_scheduled {
            self.timers[id].sync_timer_data(sched.timestamp());
        }

        // Timer 0 has no preceding timer and therefore cannot use cascade mode.
        let cascade = id != 0 && new_ctl.cascade();
        self.timers[id].prescalar_shift = SHIFT_LUT[new_ctl.prescalar() as usize];
        self.timers[id].ctl = new_ctl;

        self.cancel_timer_event(id, sched);
        if new_enabled {
            if !was_enabled {
                // TMxCNT_L writes update the reload register, not the live counter.
                // The counter is loaded only on the disabled -> enabled transition.
                self.timers[id].data = self.timers[id].initial_data;
            }

            if cascade {
                self.running_timers &= !(1 << id);
            } else {
                self.running_timers |= 1 << id;
                sched.schedule(self.prepare_next_overflow_event(id, sched.timestamp()));
            }
        } else {
            self.running_timers &= !(1 << id);
        }

        #[cfg(feature = "debugger")]
        {
            if self.trace && old_enabled != new_enabled {
                trace!(
                    "TMR{} {}",
                    id,
                    if new_enabled { "enabled" } else { "disabled" }
                );
            }
        }
    }

    #[inline]
    fn read_timer_data(&mut self, id: usize, sched: &Scheduler) -> u16 {
        let timer = &mut self.timers[id];
        if timer.is_scheduled {
            // this timer is controlled by the sched so we need to manually calculate
            // the current value of the counter
            timer.sync_timer_data(sched.timestamp());
        }

        timer.data
    }

    /// Synchronize a running timer at a peripheral access boundary.
    ///
    /// Unlike a passive counter read, this path also replays every elapsed
    /// overflow so IRQ, cascade, and sound FIFO side effects are not lost when
    /// software accesses timer registers before the main scheduler loop drains
    /// the corresponding event.
    fn sync_timer_for_access(
        &mut self,
        id: usize,
        timestamp: usize,
        apu: &mut SoundController,
        dmac: &mut DmaController,
        sched: &mut Scheduler,
    ) {
        // Cascade counters only advance when their predecessor overflows.
        // Synchronize that predecessor first so a read/write of a cascade
        // timer cannot observe or preserve a stale count.
        if id > 0 && self.timers[id].ctl.enabled() && self.timers[id].ctl.cascade() {
            self.sync_timer_for_access(id - 1, timestamp, apu, dmac, sched);
            return;
        }

        let timer = &self.timers[id];
        if !timer.is_scheduled || timestamp <= timer.start_time {
            return;
        }

        let start_time = timer.start_time;
        let prescalar_shift = timer.clock_shift();
        let elapsed_cycles = timestamp.saturating_sub(start_time);
        let ticks_passed = elapsed_cycles >> prescalar_shift;
        if ticks_passed == 0 {
            return;
        }

        // Advance the live counter in O(1), even if software reaches this
        // peripheral after a very large number of timer periods. The returned
        // count is replayed through IRQ, cascade and Direct Sound side effects.
        let num_overflows = self.timers[id].advance_counter(ticks_passed);
        self.dispatch_timer_overflows(id, num_overflows, apu, dmac);

        let accounted_cycles = ticks_passed << prescalar_shift;
        self.timers[id].start_time = start_time.saturating_add(accounted_cycles);

        // Replace the stale deadline with one derived from the synchronized
        // counter. The remaining prescaler phase is preserved by start_time.
        sched.cancel_pending(EventType::TimerOverflow(id));
        if self.timers[id].ctl.enabled() && (id == 0 || !self.timers[id].ctl.cascade()) {
            let when = (self.timers[id].ticks_to_overflow() as usize) << prescalar_shift;
            let deadline = self.timers[id].start_time.saturating_add(when);
            sched.schedule_at(EventType::TimerOverflow(id), deadline);
            self.timers[id].is_scheduled = true;
        }
    }

    /// Read timer registers after replaying overflows that elapsed before this
    /// MMIO access. The ordinary handle_read remains available for inspection
    /// and tests that intentionally do not dispatch hardware side effects.
    pub fn handle_read_at_access(
        &mut self,
        io_addr: u32,
        apu: &mut SoundController,
        dmac: &mut DmaController,
        sched: &mut Scheduler,
    ) -> u16 {
        let id = match io_addr {
            REG_TM0CNT_L | REG_TM0CNT_H => 0,
            REG_TM1CNT_L | REG_TM1CNT_H => 1,
            REG_TM2CNT_L | REG_TM2CNT_H => 2,
            REG_TM3CNT_L | REG_TM3CNT_H => 3,
            _ => unreachable!(),
        };
        self.sync_timer_for_access(id, sched.timestamp(), apu, dmac, sched);
        self.handle_read(io_addr, sched)
    }

    /// Apply elapsed timer overflows before changing a timer reload/control
    /// register, so a write cannot cancel an overflow that already happened.
    pub fn handle_write_at_access(
        &mut self,
        io_addr: u32,
        value: u16,
        apu: &mut SoundController,
        dmac: &mut DmaController,
        sched: &mut Scheduler,
    ) {
        let id = match io_addr {
            REG_TM0CNT_L | REG_TM0CNT_H => 0,
            REG_TM1CNT_L | REG_TM1CNT_H => 1,
            REG_TM2CNT_L | REG_TM2CNT_H => 2,
            REG_TM3CNT_L | REG_TM3CNT_H => 3,
            _ => unreachable!(),
        };
        self.sync_timer_for_access(id, sched.timestamp(), apu, dmac, sched);
        self.handle_write(io_addr, value, sched);
    }

    pub fn handle_read(&mut self, io_addr: u32, sched: &Scheduler) -> u16 {
        match io_addr {
            REG_TM0CNT_H => self.timers[0].ctl.0 & timer_control_mask(0),
            REG_TM1CNT_H => self.timers[1].ctl.0 & timer_control_mask(1),
            REG_TM2CNT_H => self.timers[2].ctl.0 & timer_control_mask(2),
            REG_TM3CNT_H => self.timers[3].ctl.0 & timer_control_mask(3),
            REG_TM0CNT_L => self.read_timer_data(0, sched),
            REG_TM1CNT_L => self.read_timer_data(1, sched),
            REG_TM2CNT_L => self.read_timer_data(2, sched),
            REG_TM3CNT_L => self.read_timer_data(3, sched),
            _ => unreachable!(),
        }
    }

    pub fn handle_write(&mut self, io_addr: u32, value: u16, sched: &mut Scheduler) {
        match io_addr {
            REG_TM0CNT_L => self.timers[0].initial_data = value,
            REG_TM0CNT_H => self.write_timer_ctl(0, value, sched),

            REG_TM1CNT_L => self.timers[1].initial_data = value,
            REG_TM1CNT_H => self.write_timer_ctl(1, value, sched),

            REG_TM2CNT_L => self.timers[2].initial_data = value,
            REG_TM2CNT_H => self.write_timer_ctl(2, value, sched),

            REG_TM3CNT_L => self.timers[3].initial_data = value,
            REG_TM3CNT_H => self.write_timer_ctl(3, value, sched),
            _ => unreachable!(),
        }
    }
}

bitfield! {
    #[derive(Serialize, Deserialize, Clone, Default)]
    pub struct TimerCtl(u16);
    impl Debug;
    u16;
    prescalar, _ : 1, 0;
    cascade, _ : 2;
    irq_enabled, _ : 6;
    enabled, set_enabled : 7;
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn timer(prescalar_shift: usize, start_time: usize, data: u16) -> Timer {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timer = Timer::new(0, flags);
        timer.prescalar_shift = prescalar_shift;
        // Keep the synthetic test timer's hardware control register consistent
        // with its requested prescaler; production timers derive the divider
        // from this register after state restoration.
        timer.ctl = TimerCtl(match prescalar_shift {
            0 => 0,
            6 => 1,
            8 => 2,
            10 => 3,
            _ => 0,
        });
        timer.start_time = start_time;
        timer.data = data;
        timer
    }

 

    #[test]
    fn reconnecting_timers_repairs_restored_identity_and_irq_line() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());

        timers.timers[1].timer_id = 0;
        timers.timers[1].irq = Interrupt::Timer0_Overflow;

        timers.connect_irq(flags);

        assert_eq!(timers.timers[1].timer_id, 1);
        assert_eq!(timers.timers[1].irq, Interrupt::Timer1_Overflow);
    }

    #[test]
    fn delayed_timer_access_coalesces_overflows_through_cascade_chain() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags);
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        // Timer 0 overflows every four cycles. Two delayed overflows advance
        // timer 1 twice; that in turn overflows timer 2 once.
        timers.handle_write(REG_TM0CNT_L, 0xfffc, &mut sched);
        timers.write_timer_ctl(0, 1 << 7, &mut sched);

        timers.handle_write(REG_TM1CNT_L, 0xfffe, &mut sched);
        timers.write_timer_ctl(1, (1 << 7) | (1 << 2), &mut sched);

        timers.handle_write(REG_TM2CNT_L, 0xffff, &mut sched);
        timers.write_timer_ctl(2, (1 << 7) | (1 << 2), &mut sched);

        timers.sync_timer_for_access(0, 10, &mut apu, &mut dmac, &mut sched);

        assert_eq!(timers[0].data, 0xfffe);
        assert_eq!(timers[1].data, 0xfffe);
        assert_eq!(timers[2].data, 0xffff);
        assert!(timers[0].is_scheduled);
    }

    #[test]
    fn corrupted_serialized_prescaler_shift_is_ignored_in_favor_of_control_register() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        // Select /64 with IRQ and enable through the real MMIO control path.
        timers.write_timer_ctl(0, (1 << 7) | (1 << 6) | 1, &mut sched);
        timers.timers[0].prescalar_shift = usize::MAX;

        // The control register selects /64. The corrupted cached shift must
        // neither panic nor alter the two-tick overflow deadline.
        assert_eq!(sched.get_cycles_to_next_event(), 128);
        sched.update(128);

        timers.sync_timer_for_access(0, 128, &mut apu, &mut dmac, &mut sched);

        assert_eq!(timers[0].data, 0xfffe);
        assert_eq!(timers[0].start_time, 128);
        assert_eq!(sched.peek_next(), Some(EventType::TimerOverflow(0)));
        assert_eq!(sched.get_cycles_to_next_event(), 128);
        assert_ne!(
            flags.get().value() & (1 << Interrupt::Timer0_Overflow as usize),
            0
        );
    }

    #[test]
    fn timer_control_reserved_bits_are_masked_on_write_and_read() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags);
        let mut sched = Scheduler::new();
        let control_registers = [
            REG_TM0CNT_H,
            REG_TM1CNT_H,
            REG_TM2CNT_H,
            REG_TM3CNT_H,
        ];

        for (id, register) in control_registers.into_iter().enumerate() {
            timers.write_timer_ctl(id, u16::MAX, &mut sched);
            let expected = timer_control_mask(id);
            assert_eq!(timers[id].ctl.0, expected);
            assert_eq!(timers.handle_read(register, &sched), expected);
        }
    }

    #[test]
    fn writing_reload_while_running_does_not_change_live_counter() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags);
        let mut sched = Scheduler::new();

        timers.handle_write(REG_TM0CNT_L, 0xfffc, &mut sched);
        timers.write_timer_ctl(0, 1 << 7, &mut sched);
        sched.update(2);

        timers.handle_write(REG_TM0CNT_L, 0x1234, &mut sched);

        assert_eq!(timers.handle_read(REG_TM0CNT_L, &sched), 0xfffe);
        assert_eq!(timers[0].initial_data, 0x1234);
    }

    #[test]
    fn re_enabling_timer_loads_latest_reload_value() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags);
        let mut sched = Scheduler::new();

        timers.handle_write(REG_TM0CNT_L, 0xfff0, &mut sched);
        timers.write_timer_ctl(0, 1 << 7, &mut sched);
        sched.update(5);
        timers.write_timer_ctl(0, 0, &mut sched);

        assert_eq!(timers.handle_read(REG_TM0CNT_L, &sched), 0xfff5);

        timers.handle_write(REG_TM0CNT_L, 0x4321, &mut sched);
        timers.write_timer_ctl(0, 1 << 7, &mut sched);

        assert_eq!(timers.handle_read(REG_TM0CNT_L, &sched), 0x4321);
    }

    #[test]
    fn disabled_cascade_timer_does_not_increment_on_predecessor_overflow() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags);
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers[0].data = 0xffff;
        timers[1].data = 0xffff;
        timers[1].initial_data = 0x1234;
        timers[1].ctl = TimerCtl(1 << 2); // Cascade selected, timer disabled.

        timers.handle_timer_overflow(0, &mut apu, &mut dmac);

        assert_eq!(timers[1].data, 0xffff);
    }

    #[test]
    fn enabled_cascade_timer_increments_on_predecessor_overflow() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags);
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers[0].data = 0xffff;
        timers[1].data = 0xffff;
        timers[1].initial_data = 0x1234;
        timers[1].ctl = TimerCtl((1 << 7) | (1 << 2));

        timers.handle_timer_overflow(0, &mut apu, &mut dmac);

        assert_eq!(timers[1].data, 0x1234);
    }

    #[test]
    fn timer_zero_ignores_cascade_mode_bit() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags);
        let mut sched = Scheduler::new();

        timers.write_timer_ctl(0, (1 << 7) | (1 << 2), &mut sched);

        assert!(timers[0].is_scheduled);
        assert_eq!(timers.running_timers & 1, 1);
        assert_eq!(timers.handle_read(REG_TM0CNT_H, &sched) & (1 << 2), 0);
    }

    #[test]
    fn repeated_reads_do_not_count_the_same_cycles_twice() {
        let mut timer = timer(0, 100, 0x1000);

        timer.sync_timer_data(110);
        assert_eq!(timer.data, 0x100a);

        timer.sync_timer_data(110);
        assert_eq!(timer.data, 0x100a);

        timer.sync_timer_data(115);
        assert_eq!(timer.data, 0x100f);
    }

    #[test]
    fn prescaler_keeps_partial_cycles_between_reads() {
        let mut timer = timer(6, 100, 0);

        timer.sync_timer_data(163);
        assert_eq!(timer.data, 0);
        assert_eq!(timer.start_time, 100);

        timer.sync_timer_data(164);
        assert_eq!(timer.data, 1);
        assert_eq!(timer.start_time, 164);

        timer.sync_timer_data(227);
        assert_eq!(timer.data, 1);
        timer.sync_timer_data(228);
        assert_eq!(timer.data, 2);
    }

    #[test]
    fn timer_counter_wraps_like_a_hardware_register() {
        let mut timer = timer(0, 0, u16::MAX);

        timer.sync_timer_data(1);

        assert_eq!(timer.data, 0);
    }

    #[test]
    fn delayed_sync_uses_reload_value_after_overflow() {
        let mut timer = timer(0, 0, 0xfffc);
        timer.initial_data = 0xfff0;

        timer.sync_timer_data(6);

        assert_eq!(timer.data, 0xfff2);
        assert_eq!(timer.start_time, 6);
    }

    #[test]
    fn delayed_sync_handles_multiple_overflows() {
        let mut timer = timer(0, 0, 0xffff);
        timer.initial_data = 0xfffe;

        timer.sync_timer_data(5);

        assert_eq!(timer.data, 0xfffe);
        assert_eq!(timer.start_time, 5);
    }

    #[test]
    fn delayed_scheduler_overflows_do_not_double_count_after_counter_sync() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags);
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        timers.write_timer_ctl(0, 1 << 7, &mut sched);
        sched.update(5);

        // A register read can happen before the main loop drains overdue events.
        assert_eq!(timers.handle_read(REG_TM0CNT_L, &sched), 0xffff);

        while let Some((event, event_time)) = sched.pop_pending_event() {
            if let EventType::TimerOverflow(0) = event {
                let (next_event, when) =
                    timers.handle_overflow_event(0, event_time, &mut apu, &mut dmac);
                sched.schedule_at(next_event, event_time + when);
            }
        }

        // Two overflows occurred at cycles 2 and 4; one more tick elapsed.
        assert_eq!(timers.handle_read(REG_TM0CNT_L, &sched), 0xffff);
        assert_eq!(sched.peek_next(), Some(EventType::TimerOverflow(0)));
        assert_eq!(sched.get_cycles_to_next_event(), 1);
    }

    #[test]
    fn disabling_timer_at_overflow_deadline_replays_irq_before_control_write() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        timers.write_timer_ctl(0, 0b1100_0000, &mut sched);
        sched.update(2);

        timers.handle_write_at_access(
            REG_TM0CNT_H,
            0,
            &mut apu,
            &mut dmac,
            &mut sched,
        );

        assert_ne!(flags.get().value() & (1 << Interrupt::Timer0_Overflow as usize), 0);
        assert_eq!(timers[0].data, 0xfffe);
        assert!(!timers[0].ctl.enabled());
        assert!(!timers[0].is_scheduled);
    }

    #[test]
    fn reload_write_at_overflow_deadline_uses_old_reload_for_elapsed_overflow() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        timers.write_timer_ctl(0, 0b1100_0000, &mut sched);
        sched.update(2);

        timers.handle_write_at_access(
            REG_TM0CNT_L,
            0x1234,
            &mut apu,
            &mut dmac,
            &mut sched,
        );

        assert_ne!(flags.get().value() & (1 << Interrupt::Timer0_Overflow as usize), 0);
        assert_eq!(timers[0].initial_data, 0x1234);
        assert_eq!(timers[0].data, 0xfffe);
        assert!(timers[0].is_scheduled);
    }

    #[test]
    fn reading_cascade_timer_replays_predecessor_overflow() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        timers.handle_write(REG_TM1CNT_L, 0x1234, &mut sched);
        timers.write_timer_ctl(0, 1 << 7, &mut sched);
        timers.write_timer_ctl(1, (1 << 7) | (1 << 6) | (1 << 2), &mut sched);
        // Model the cascade counter immediately before its predecessor overflows.
        // Enabling the timer correctly loads the reload register into the counter.
        timers[1].data = 0xffff;
        sched.update(2);

        let value = timers.handle_read_at_access(
            REG_TM1CNT_L,
            &mut apu,
            &mut dmac,
            &mut sched,
        );

        assert_eq!(value, 0x1234);
        assert_ne!(flags.get().value() & (1 << Interrupt::Timer1_Overflow as usize), 0);
    }

    #[test]
    fn counter_advance_matches_cycle_by_cycle_reference_across_reload_boundaries() {
        let mut state = 0x91e1_0da5u32;

        // Compare the O(1) overflow arithmetic with a deliberately simple
        // per-tick model across arbitrary live counters, reload values and
        // elapsed intervals. Large batches cross many reload boundaries.
        for case in 0..20_000usize {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let initial = state as u16;

            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let reload = state as u16;

            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let ticks = (state as usize) % 100_000;

            let mut actual = timer(0, 0, initial);
            actual.initial_data = reload;
            let overflows = actual.advance_counter(ticks);

            let mut expected_data = initial;
            let mut expected_overflows = 0usize;
            for _ in 0..ticks {
                expected_data = expected_data.wrapping_add(1);
                if expected_data == 0 {
                    expected_overflows += 1;
                    expected_data = reload;
                }
            }

            assert_eq!(overflows, expected_overflows, "overflow count in case {case}");
            assert_eq!(actual.data, expected_data, "counter value in case {case}");
        }
    }

    #[test]
    fn counter_advance_reports_every_elapsed_overflow() {
        let mut timer = timer(0, 0, 0xffff);
        timer.initial_data = 0xfffe;

        let overflows = timer.advance_counter(5);

        assert_eq!(overflows, 3);
        assert_eq!(timer.data, 0xfffe);
    }


    #[test]
    fn cascade_overflow_clocks_selected_sound_fifo_and_requests_fifo_dma() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        // Configure DMA1 as a repeating special-timing request targeting FIFO A.
        dmac.channels[1].dst = REG_FIFO_A;
        dmac.write_16(1, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut sched);

        // FIFO A is clocked by Timer 1, not Timer 0.
        apu.handle_write(REG_SOUNDCNT_X, 1 << 7);
        apu.handle_write(REG_SOUNDCNT_H, 1 << 10);
        for sample in 0..17 {
            apu.write_fifo(0, sample);
            apu.write_fifo(1, sample);
        }

        // Timer 1 is one tick from overflow and cascades from Timer 0.
        timers[0].data = u16::MAX;
        timers[1].data = u16::MAX;
        timers[1].initial_data = 0xfffe;
        timers[1].ctl = TimerCtl((1 << 7) | (1 << 6) | (1 << 2));

        timers.handle_timer_overflow(0, &mut apu, &mut dmac);

        assert_eq!(timers[1].data, 0xfffe);
        // Timer 0 clocks FIFO B; its cascade overflow clocks FIFO A (selected
        // to Timer 1). Both queues must consume exactly one sample.
        assert_eq!(apu.fifo_sample_count(0), 16);
        assert_eq!(apu.fifo_sample_count(1), 16);
        assert!(dmac.is_active());
        assert_ne!(
            flags.get().value() & (1 << Interrupt::Timer1_Overflow as usize),
            0
        );
    }

    #[test]
    fn one_overflow_cascades_through_all_four_timers_and_signals_each_irq() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        // Timer 0 uses the prescaled clock. Timers 1-3 use cascade mode;
        // their prescaler fields must not affect predecessor-driven ticks.
        for id in 0..4 {
            timers[id].data = u16::MAX;
            timers[id].initial_data = 0xfffe;
            let control = (1 << 7)
                | (1 << 6)
                | if id == 0 { 0 } else { (1 << 2) | 3 };
            timers[id].ctl = TimerCtl(control);
        }

        timers.handle_timer_overflow(0, &mut apu, &mut dmac);

        for id in 0..4 {
            assert_eq!(timers[id].data, 0xfffe, "timer {id} did not reload");
            assert!(timers[id].ctl.enabled(), "timer {id} unexpectedly stopped");
        }

        let timer_irq_mask = (1 << Interrupt::Timer0_Overflow as usize)
            | (1 << Interrupt::Timer1_Overflow as usize)
            | (1 << Interrupt::Timer2_Overflow as usize)
            | (1 << Interrupt::Timer3_Overflow as usize);
        assert_eq!(flags.get().value() & timer_irq_mask, timer_irq_mask);
    }


    #[test]
    fn delayed_timer_batch_cascades_into_both_direct_sound_fifos_and_dma_channels() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        // FIFO A is clocked by Timer 1; FIFO B remains on Timer 0.
        apu.handle_write(REG_SOUNDCNT_X, 1 << 7);
        apu.handle_write(REG_SOUNDCNT_H, 1 << 10);
        for sample in 0..17 {
            apu.write_fifo(0, sample);
            apu.write_fifo(1, sample);
        }

        // Configure the two independent special-timing DMA requests.
        dmac.channels[1].dst = REG_FIFO_A;
        dmac.write_16(1, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut sched);
        dmac.channels[2].dst = REG_FIFO_B;
        dmac.write_16(2, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut sched);

        // Timer 0 overflows twice in the delayed five-cycle access window.
        // Each overflow also clocks cascade Timer 1, which overflows twice.
        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        timers.write_timer_ctl(0, (1 << 7) | (1 << 6), &mut sched);
        timers.handle_write(REG_TM1CNT_L, 0xffff, &mut sched);
        timers.write_timer_ctl(1, (1 << 7) | (1 << 6) | (1 << 2), &mut sched);

        timers.sync_timer_for_access(0, 5, &mut apu, &mut dmac, &mut sched);

        assert_eq!(timers[0].data, 0xffff);
        assert_eq!(timers[1].data, 0xffff);
        assert_eq!(apu.fifo_sample_count(0), 15);
        assert_eq!(apu.fifo_sample_count(1), 15);
        assert!(dmac.is_channel_pending(1));
        assert!(dmac.is_channel_pending(2));

        let timer_irq_mask = (1 << Interrupt::Timer0_Overflow as usize)
            | (1 << Interrupt::Timer1_Overflow as usize);
        assert_eq!(flags.get().value() & timer_irq_mask, timer_irq_mask);
    }

    #[test]
    fn prescaled_timer_access_sync_preserves_partial_phase_across_overflow() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        // Prescaler selector 1 divides the 16.78 MHz clock by 64.
        timers.write_timer_ctl(0, (1 << 7) | (1 << 6) | 1, &mut sched);

        // The first 63 cycles are only a partial prescaler interval.
        timers.sync_timer_for_access(0, 63, &mut apu, &mut dmac, &mut sched);
        assert_eq!(timers[0].data, 0xfffe);
        assert_eq!(timers[0].start_time, 0);

        // One complete prescaler interval advances exactly one timer tick.
        timers.sync_timer_for_access(0, 64, &mut apu, &mut dmac, &mut sched);
        assert_eq!(timers[0].data, 0xffff);
        assert_eq!(timers[0].start_time, 64);

        // The next partial interval must survive another access unchanged.
        timers.sync_timer_for_access(0, 127, &mut apu, &mut dmac, &mut sched);
        assert_eq!(timers[0].data, 0xffff);
        assert_eq!(timers[0].start_time, 64);

        // The second tick lands exactly on the overflow deadline.
        timers.sync_timer_for_access(0, 128, &mut apu, &mut dmac, &mut sched);
        assert_eq!(timers[0].data, 0xfffe);
        assert_eq!(timers[0].start_time, 128);
        assert_ne!(
            flags.get().value() & (1 << Interrupt::Timer0_Overflow as usize),
            0
        );

        // Partial phase is preserved after reload as well.
        timers.sync_timer_for_access(0, 191, &mut apu, &mut dmac, &mut sched);
        assert_eq!(timers[0].data, 0xfffe);
        timers.sync_timer_for_access(0, 192, &mut apu, &mut dmac, &mut sched);
        assert_eq!(timers[0].data, 0xffff);
    }

    #[test]
    fn timestamp_before_reference_does_not_underflow() {
        let mut timer = timer(0, 20, 7);

        timer.sync_timer_data(10);

        assert_eq!(timer.data, 7);
        assert_eq!(timer.start_time, 20);
    }
    #[test]
    fn delayed_overflow_batch_signals_irq_for_each_timer_in_cascade_chain() {
        let flags = Rc::new(Cell::new(crate::interrupt::IrqBitmask::default()));
        let mut timers = Timers::new(flags.clone());
        let mut dmac = DmaController::new(flags.clone());
        let mut sched = Scheduler::new();
        let mut apu = SoundController::new(&mut sched, 44_100.0);

        timers.handle_write(REG_TM0CNT_L, 0xfffe, &mut sched);
        timers.write_timer_ctl(0, (1 << 7) | (1 << 6), &mut sched);
        timers.handle_write(REG_TM1CNT_L, 0xffff, &mut sched);
        timers.write_timer_ctl(1, (1 << 7) | (1 << 6) | (1 << 2), &mut sched);

        // Two timer-0 overflows are coalesced into one MMIO synchronization.
        // Each edge also overflows timer 1, so both IRQ sources must be raised.
        timers.sync_timer_for_access(0, 5, &mut apu, &mut dmac, &mut sched);

        let pending = flags.get().value();
        assert_ne!(pending & (1 << Interrupt::Timer0_Overflow as usize), 0);
        assert_ne!(pending & (1 << Interrupt::Timer1_Overflow as usize), 0);
        assert_eq!(timers[0].data, 0xffff);
        assert_eq!(timers[1].data, 0xffff);
    }

}
