use super::arm7tdmi::memory::MemoryAccess;
use super::cartridge::{BackupMedia, EEPROM_BASE_ADDR};
use super::interrupt::{self, Interrupt, InterruptConnect, SharedInterruptFlags};
use super::iodev::consts::{REG_FIFO_A, REG_FIFO_B};
use super::sched::{EventType, Scheduler};
use super::sysbus::SysBus;

use num::FromPrimitive;
use serde::{Deserialize, Serialize};

#[inline]
fn is_eeprom_dma_address(rom_size: usize, address: u32) -> bool {
    (0x0d00_0000..=0x0dff_ffff).contains(&address)
        && (rom_size <= 16 * 1024 * 1024 || address >= EEPROM_BASE_ADDR)
}

/// A source read held until its matching destination bus transaction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DmaTransfer {
    channel_id: usize,
    destination: u32,
    access: MemoryAccess,
    word_size: u32,
    src_delta: u32,
    dst_delta: u32,
    value: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DmaChannel {
    id: usize,

    pub src: u32,
    pub dst: u32,
    pub wc: u32,
    pub ctrl: DmaChannelCtrl,

    // These are "latched" when the dma is enabled.
    internal: DmaInternalRegs,

    running: bool,
    fifo_mode: bool,
    irq: Interrupt,
    interrupt_flags: SharedInterruptFlags,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct DmaInternalRegs {
    src_addr: u32,
    dst_addr: u32,
    count: u32,
    remaining: u32,
    sequential: bool,
    eeprom_notified: bool,
}

impl DmaChannel {
    pub fn new(id: usize, interrupt_flags: SharedInterruptFlags) -> DmaChannel {
        if id > 3 {
            panic!("invalid dma id {}", id);
        }
        DmaChannel {
            id,
            irq: Interrupt::from_usize(id + 8).unwrap(),
            running: false,
            src: 0,
            dst: 0,
            wc: 0,
            ctrl: DmaChannelCtrl(0),

            fifo_mode: false,
            internal: Default::default(),
            interrupt_flags,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn write_src_low(&mut self, low: u16) {
        let src = self.src;
        self.src = (src & 0xffff0000) | (low as u32);
    }

    pub fn write_src_high(&mut self, high: u16) {
        let src = self.src;
        let high = ((high as u32) << 16) & dma_source_address_mask(self.id);
        self.src = (src & 0xffff) | high;
    }

    pub fn write_dst_low(&mut self, low: u16) {
        let dst = self.dst;
        self.dst = (dst & 0xffff0000) | (low as u32);
    }

    pub fn write_dst_high(&mut self, high: u16) {
        let dst = self.dst;
        let high = ((high as u32) << 16) & dma_destination_address_mask(self.id);
        self.dst = (dst & 0xffff) | high;
    }

    pub fn write_word_count(&mut self, value: u16) {
        // DMA0-DMA2 expose only 14 count bits; DMA3 exposes all 16.
        let count_mask = if self.id == 3 { 0xffff } else { 0x3fff };
        self.wc = (value & count_mask) as u32;
    }

    pub fn write_dma_ctrl(&mut self, value: u16, #[cfg(feature = "debugger")] trace: bool) -> bool {
        let ctrl = DmaChannelCtrl(value & dma_control_mask(self.id));
        let timing = ctrl.timing();
        let mut start_immediately = false;
        if ctrl.is_enabled() && ctrl.src_adj() == 3 {
            log::warn!(
                "DMA{} uses prohibited source-address mode 3; applying increment fallback",
                self.id
            );
        }
        if ctrl.is_enabled() && !self.ctrl.is_enabled() {
            #[cfg(feature = "debugger")]
            {
                if trace {
                    trace!(
                        "DMA{} enabled! timing={} src={:#x} dst={:#x} cnt={}",
                        self.id, timing, self.src, self.dst, self.wc
                    );
                }
            }
            self.running = true;
            start_immediately = timing == 0;
            self.internal.src_addr = self.src & dma_source_address_mask(self.id);
            self.internal.dst_addr = self.dst & dma_destination_address_mask(self.id);
            self.internal.count = self.wc;
            self.fifo_mode = timing == 3
                && ctrl.repeat()
                && (self.id == 1 || self.id == 2)
                && (self.internal.dst_addr & !3 == REG_FIFO_A
                    || self.internal.dst_addr & !3 == REG_FIFO_B);
        }
        if !ctrl.is_enabled() {
            self.running = false;
        }
        self.ctrl = ctrl;
        start_immediately
    }

    /// Read one DMA transfer unit from its source. The destination write is
    /// deferred so the scheduler can dispatch events between bus transactions.
    fn begin_transfer_unit(&mut self, sb: &mut SysBus) -> DmaTransfer {
        debug_assert!(self.internal.remaining > 0);
        let word_size = if self.fifo_mode || self.ctrl.is_32bit() { 4 } else { 2 };
        let access = if self.internal.sequential { MemoryAccess::Seq } else { MemoryAccess::NonSeq };

        if !self.internal.eeprom_notified && self.id == 3 && word_size == 2 {
            let rom_size = sb.cartridge.get_rom_bytes().len();
            if is_eeprom_dma_address(rom_size, self.internal.src_addr)
                || is_eeprom_dma_address(rom_size, self.internal.dst_addr)
            {
                if let BackupMedia::Eeprom(eeprom) = &mut sb.cartridge.backup {
                    eeprom.on_dma3_transfer(
                        self.internal.src_addr,
                        self.internal.dst_addr,
                        self.internal.count as usize,
                    );
                }
                self.internal.eeprom_notified = true;
            }
        }

        let (destination, src_delta, dst_delta, value) = if self.fifo_mode {
            let source = self.internal.src_addr & !3;
            let destination = self.internal.dst_addr & !3;
            let value = sb.dma_load_32(self.id, source, access);
            (destination, 4, 0, value)
        } else {
            let src_delta = dma_address_delta(self.ctrl.src_adj() as u32, word_size, false);
            let dst_delta = dma_address_delta(self.ctrl.dst_adj() as u32, word_size, true);
            let source = self.internal.src_addr & !(word_size - 1);
            let destination = self.internal.dst_addr & !(word_size - 1);
            let value = if word_size == 4 {
                sb.dma_load_32(self.id, source, access)
            } else {
                sb.dma_load_16(self.id, source, access) as u32
            };
            (destination, src_delta, dst_delta, value)
        };

        DmaTransfer {
            channel_id: self.id, destination, access, word_size,
            src_delta, dst_delta, value,
        }
    }

    /// Commit the destination half of a DMA transfer and advance its latched
    /// addresses/count. This must follow begin_transfer_unit exactly once.
    fn finish_transfer_unit(&mut self, sb: &mut SysBus, transfer: DmaTransfer) -> bool {
        debug_assert_eq!(self.id, transfer.channel_id);
        debug_assert!(self.internal.remaining > 0);
        if transfer.word_size == 4 {
            sb.dma_store_32(self.id, transfer.destination, transfer.value, transfer.access);
        } else {
            sb.dma_store_16(self.id, transfer.destination, transfer.value as u16, transfer.access);
        }

        self.internal.src_addr = self.internal.src_addr.wrapping_add(transfer.src_delta)
            & dma_source_address_mask(self.id);
        self.internal.dst_addr = self.internal.dst_addr.wrapping_add(transfer.dst_delta)
            & dma_destination_address_mask(self.id);
        self.internal.sequential = true;
        self.internal.remaining -= 1;
        if self.internal.remaining != 0 { return false; }

        if self.ctrl.is_triggering_irq() {
            interrupt::signal_irq(&self.interrupt_flags, self.irq);
        }
        if dma_should_repeat(&self.ctrl) {
            if self.ctrl.dst_adj() == 3 { self.internal.dst_addr = self.dst; }
        } else {
            self.running = false;
            self.ctrl.set_enabled(false);
        }
        true
    }
}


/// Reject impossible in-flight transfer lengths restored from an external save state.
/// Normal requests are initialized by queue_channel and cannot exceed these limits.
#[inline]
fn has_valid_pending_transfer_length(channel: &DmaChannel) -> bool {
    let maximum = if channel.fifo_mode {
        4
    } else if channel.id == 3 {
        0x1_0000
    } else {
        0x0_4000
    };
    (1..=maximum).contains(&channel.internal.remaining)
}

/// A queued transfer is only executable while its channel remains enabled
/// and active. Reject inconsistent serialized request bits before touching the bus.
#[inline]
fn has_valid_pending_request(channel: &DmaChannel, expected_channel_id: usize) -> bool {
    channel.id == expected_channel_id
        && channel.ctrl.is_enabled()
        && channel.running
        && has_valid_pending_transfer_length(channel)
}

/// DMA0 source addresses and DMA0-2 destinations use the 27-bit internal bus.
#[inline]
fn dma_source_address_mask(channel_id: usize) -> u32 {
    if channel_id == 0 {
        0x07ff_ffff
    } else {
        0x0fff_ffff
    }
}

/// DMA3 alone has a 28-bit destination path into the Game Pak address space.
#[inline]
fn dma_destination_address_mask(channel_id: usize) -> u32 {
    if channel_id == 3 {
        0x0fff_ffff
    } else {
        0x07ff_ffff
    }
}

/// DMA control bits 0-4 are unused; bit 11 is implemented only by DMA3.
#[inline]
fn dma_control_mask(channel_id: usize) -> u16 {
    if channel_id == 3 { 0xffe0 } else { 0xf7e0 }
}

/// Repeat is meaningful only for triggered transfers (VBlank, HBlank or special).
/// Immediate DMA completes once even if the repeat bit is set.
#[inline]
fn dma_should_repeat(ctrl: &DmaChannelCtrl) -> bool {
    ctrl.repeat() && ctrl.timing() != 0
}

/// Compute a DMA address delta using the GBA's 32-bit address arithmetic.
#[inline]
fn dma_address_delta(adjustment: u32, word_size: u32, is_destination: bool) -> u32 {
    match adjustment {
        0 | 3 if is_destination => word_size,
        0 => word_size,
        1 => word_size.wrapping_neg(),
        2 => 0,
        // Source mode 3 is prohibited by hardware documentation. Use a
        // deterministic increment fallback rather than crashing the emulator.
        3 => word_size,
        _ => word_size,
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DmaController {
    pub channels: [DmaChannel; 4],
    pending_set: u8,
    #[cfg(feature = "debugger")]
    pub trace: bool,
}

impl InterruptConnect for DmaController {
    fn connect_irq(&mut self, interrupt_flags: SharedInterruptFlags) {
        // Only four DMA channels exist. Discard reserved/corrupted request bits
        // during state reconnection so serialized garbage cannot persist.
        self.pending_set &= 0x0f;
        for (channel_id, channel) in self.channels.iter_mut().enumerate() {
            let expected_irq = Interrupt::from_usize(channel_id + 8)
                .expect("DMA channel interrupt index is valid");

            if channel.id != channel_id {
                warn!(
                    "discarding restored DMA channel with mismatched identity (slot={}, serialized={})",
                    channel_id, channel.id
                );

                // The array slot is the hardware identity. A mismatched
                // serialized ID may have selected the wrong address masks,
                // transfer length and interrupt line, so do not resume it.
                channel.id = channel_id;
                channel.irq = expected_irq;
                channel.ctrl.set_enabled(false);
                channel.running = false;
                channel.fifo_mode = false;
                channel.internal.remaining = 0;
                channel.internal.sequential = false;
                self.pending_set &= !(1 << channel_id);
            } else if channel.irq != expected_irq {
                // The ID is sound, so repair only the redundant IRQ routing;
                // an otherwise valid in-flight transfer can safely continue.
                warn!(
                    "repairing restored DMA interrupt line (channel={}, serialized={:?})",
                    channel_id, channel.irq
                );
                channel.irq = expected_irq;
            }

            // Restore hardware-width constraints before a queued transfer can
            // reach the bus. Save states may contain arbitrary serialized
            // register and latched-address values.
            let source_mask = dma_source_address_mask(channel_id);
            let destination_mask = dma_destination_address_mask(channel_id);
            let count_mask = if channel_id == 3 { 0xffff } else { 0x3fff };
            channel.src &= source_mask;
            channel.dst &= destination_mask;
            channel.wc &= count_mask;
            channel.ctrl.0 &= dma_control_mask(channel_id);
            channel.internal.src_addr &= source_mask;
            channel.internal.dst_addr &= destination_mask;
            channel.internal.count &= count_mask;

            let expected_fifo_mode = channel.ctrl.is_enabled()
                && channel.ctrl.timing() == 3
                && channel.ctrl.repeat()
                && (channel_id == 1 || channel_id == 2)
                && (channel.internal.dst_addr & !3 == REG_FIFO_A
                    || channel.internal.dst_addr & !3 == REG_FIFO_B);
            if channel.fifo_mode && !expected_fifo_mode {
                warn!(
                    "discarding invalid restored FIFO DMA state (channel={}, destination={:#010x})",
                    channel_id, channel.internal.dst_addr
                );
                channel.fifo_mode = false;
                channel.ctrl.set_enabled(false);
                channel.running = false;
                channel.internal.remaining = 0;
                channel.internal.sequential = false;
                self.pending_set &= !(1 << channel_id);
            } else {
                // fifo_mode is derivable from the latched destination and
                // control bits. Recover it if the redundant serialized flag
                // was lost, rather than silently using the wrong transfer width.
                channel.fifo_mode = expected_fifo_mode;
            }

            channel.interrupt_flags = interrupt_flags.clone();

            // A queued bit without a runnable channel would otherwise make
            // the restored machine spend a DMA bus slot just to discard it
            // in perform_work(). Reconcile the request set during restore.
            if self.pending_set & (1 << channel_id) != 0
                && !has_valid_pending_request(channel, channel_id)
            {
                warn!(
                    "discarding inconsistent restored DMA{} request (enabled={}, running={}, remaining={})",
                    channel_id,
                    channel.ctrl.is_enabled(),
                    channel.running,
                    channel.internal.remaining
                );
                self.pending_set &= !(1 << channel_id);
            }
        }
    }
}

impl DmaController {
    pub fn new(interrupt_flags: SharedInterruptFlags) -> DmaController {
        DmaController {
            channels: [
                DmaChannel::new(0, interrupt_flags.clone()),
                DmaChannel::new(1, interrupt_flags.clone()),
                DmaChannel::new(2, interrupt_flags.clone()),
                DmaChannel::new(3, interrupt_flags.clone()),
            ],
            pending_set: 0,
            #[cfg(feature = "debugger")]
            trace: false,
        }
    }

    pub fn is_active(&self) -> bool {
        // Only DMA0-DMA3 have request bits. A corrupted/restored upper bit
        // must not make the scheduler believe DMA work is permanently active.
        self.pending_set & 0x0f != 0
    }

    /// Whether a specific DMA channel currently has a queued transfer request.
    /// This exposes request state to other core peripherals without exposing
    /// the controller's internal pending bitset.
    #[cfg(test)]
    pub(crate) fn is_channel_pending(&self, channel_id: usize) -> bool {
        channel_id < self.channels.len() && self.pending_set & (1 << channel_id) != 0
    }

    /// Return the highest-priority pending DMA channel (DMA0 before DMA3).
    #[inline]
    fn highest_priority_pending_channel(&self) -> Option<usize> {
        (0..4).find(|id| self.pending_set & (1 << id) != 0)
    }

    /// Begin the source half of one unit from the highest-priority request.
    pub(crate) fn begin_work(&mut self, sb: &mut SysBus) -> Option<DmaTransfer> {
        let id = self.highest_priority_pending_channel()?;
        if !has_valid_pending_request(&self.channels[id], id) {
            log::warn!(
                "discarding invalid restored DMA{} request (enabled={}, running={}, remaining={})",
                id, self.channels[id].ctrl.is_enabled(), self.channels[id].running,
                self.channels[id].internal.remaining
            );
            self.pending_set &= !(1 << id);
            return None;
        }
        Some(self.channels[id].begin_transfer_unit(sb))
    }

    /// Finish the destination half of a previously begun DMA unit.
    pub(crate) fn finish_work(&mut self, sb: &mut SysBus, transfer: DmaTransfer) {
        let id = transfer.channel_id;
        if id < self.channels.len() && self.channels[id].finish_transfer_unit(sb, transfer) {
            self.pending_set &= !(1 << id);
        }
    }

    /// Synchronous helper for callers that do not dispatch events between bus
    /// transactions. The system execution loop uses begin_work/finish_work.
    pub fn perform_work(&mut self, sb: &mut SysBus) {
        if let Some(transfer) = self.begin_work(sb) {
            self.finish_work(sb, transfer);
        }
    }

    fn queue_channel(&mut self, channel_id: usize) {
        let bit = 1 << channel_id;
        if self.pending_set & bit != 0 {
            return;
        }

        let channel = &mut self.channels[channel_id];
        channel.internal.remaining = if channel.fifo_mode {
            4
        } else if channel.internal.count == 0 {
            if channel.id == 3 {
                0x1_0000
            } else {
                0x0_4000
            }
        } else {
            channel.internal.count
        };
        channel.internal.sequential = false;
        channel.internal.eeprom_notified = false;
        self.pending_set |= bit;
    }

    pub fn read_16(&self, channel_id: usize, ofs: u32) -> u16 {
        let Some(ch) = self.channels.get(channel_id) else {
            log::warn!("ignored DMA register read for invalid channel {channel_id}");
            return 0;
        };
        match ofs {
            0 => ch.src as u16,
            2 => (ch.src >> 16) as u16,
            4 => ch.dst as u16,
            6 => (ch.dst >> 16) as u16,
            8 => ch.wc as u16,
            10 => ch.ctrl.0 & dma_control_mask(channel_id),
            _ => 0,
        }
    }

    pub fn write_16(&mut self, channel_id: usize, ofs: u32, value: u16, sched: &mut Scheduler) {
        if channel_id >= self.channels.len() {
            log::warn!("ignored DMA register write for invalid channel {channel_id}");
            return;
        }

        match ofs {
            0 => self.channels[channel_id].write_src_low(value),
            2 => self.channels[channel_id].write_src_high(value),
            4 => self.channels[channel_id].write_dst_low(value),
            6 => self.channels[channel_id].write_dst_high(value),
            8 => self.channels[channel_id].write_word_count(value),
            10 => {
                #[cfg(feature = "debugger")]
                let start_immediately = self.channels[channel_id].write_dma_ctrl(value, self.trace);
                #[cfg(not(feature = "debugger"))]
                let start_immediately = self.channels[channel_id].write_dma_ctrl(value);

                if start_immediately {
                    // Only a 0 -> 1 enable transition starts a new immediate request.
                    // DMA actually starts after 3 cycles.
                    sched.cancel_pending(EventType::DmaActivateChannel(channel_id));
                    sched.schedule((EventType::DmaActivateChannel(channel_id), 3));
                } else if !self.channels[channel_id].ctrl.is_enabled() {
                    // Disabling DMA cancels both a not-yet-fired immediate activation
                    // and any queued HBlank/VBlank/FIFO request. Merely updating other
                    // control bits while DMA remains enabled must not discard a request
                    // that was already accepted by the hardware.
                    sched.cancel_pending(EventType::DmaActivateChannel(channel_id));
                    self.deactivate_channel(channel_id);
                } else if self.channels[channel_id].ctrl.timing() != 0 {
                    // A pending activation belongs only to an immediate-start request.
                    // If software changes the timing before its 3-cycle delay expires,
                    // do not let the stale event start an HBlank/VBlank/FIFO channel.
                    sched.cancel_pending(EventType::DmaActivateChannel(channel_id));
                }
            }
            _ => log::warn!("ignored write to invalid DMA register offset {ofs:#x}"),
        }
    }

    pub fn notify_from_gpu(&mut self, timing: u16) {
        for i in 0..4 {
            if self.channels[i].ctrl.is_enabled() && self.channels[i].ctrl.timing() == timing {
                self.queue_channel(i);
            }
        }
    }

    pub fn notify_sound_fifo(&mut self, fifo_addr: u32) {
        for i in 1..=2 {
            if self.channels[i].ctrl.is_enabled()
                && self.channels[i].running
                && self.channels[i].fifo_mode
                && self.channels[i].internal.dst_addr & !3 == fifo_addr
            {
                self.queue_channel(i);
            }
        }
    }

    pub fn activate_channel(&mut self, channel_id: usize) {
        if channel_id >= self.channels.len() {
            log::warn!("ignored DMA activation for invalid channel {channel_id}");
            return;
        }

        // The delayed immediate-start event may outlive a control-register write.
        // Never start a channel that software has disabled in the meantime.
        let channel = &self.channels[channel_id];
        if channel.ctrl.is_enabled() && channel.running {
            self.queue_channel(channel_id);
        }
    }

    pub fn deactivate_channel(&mut self, channel_id: usize) {
        if channel_id >= self.channels.len() {
            log::warn!("ignored DMA deactivation for invalid channel {channel_id}");
            return;
        }
        self.pending_set &= !(1 << channel_id);
    }
}

pub const TIMING_VBLANK: u16 = 1;
pub const TIMING_HBLANK: u16 = 2;

pub trait DmaNotifer {
    fn notify(&mut self, timing: u16);
}

bitfield! {
    #[derive(Serialize, Deserialize, Clone, Default)]
    pub struct DmaChannelCtrl(u16);
    impl Debug;
    u16;
    dst_adj, _ : 6, 5;
    src_adj, _ : 8, 7;
    repeat, _ : 9;
    is_32bit, _: 10;
    timing, _: 13, 12;
    is_triggering_irq, _: 14;
    is_enabled, set_enabled: 15;
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn interrupt_flags() -> SharedInterruptFlags {
        Rc::new(Cell::new(Default::default()))
    }




    #[test]
    fn invalid_dma_channel_activation_and_deactivation_are_ignored() {
        let mut dmac = DmaController::new(interrupt_flags());

        dmac.activate_channel(usize::MAX);
        dmac.deactivate_channel(usize::MAX);

        assert!(!dmac.is_active());
        assert_eq!(dmac.pending_set, 0);
    }

    #[test]
    fn reconnecting_dma_controller_discards_reserved_pending_bits() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());
        // Keep DMA2 as a valid queued request so this test isolates
        // reserved-bit cleanup from stale-request reconciliation.
        dmac.channels[2].ctrl.set_enabled(true);
        dmac.channels[2].running = true;
        dmac.channels[2].internal.remaining = 1;
        dmac.pending_set = 0xf0 | (1 << 2);

        dmac.connect_irq(flags);

        assert_eq!(dmac.pending_set, 1 << 2);
        assert!(dmac.is_active());
        assert_eq!(dmac.highest_priority_pending_channel(), Some(2));
    }

    #[test]
    fn reconnecting_dma_controller_discards_pending_bits_without_runnable_channels() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());

        // DMA0 has a stale request with no remaining work. DMA2 is a valid
        // in-flight request and must survive the same reconnection.
        let invalid = &mut dmac.channels[0];
        invalid.ctrl.set_enabled(true);
        invalid.running = true;
        invalid.internal.remaining = 0;

        let valid = &mut dmac.channels[2];
        valid.ctrl.set_enabled(true);
        valid.running = true;
        valid.internal.remaining = 3;
        dmac.pending_set = (1 << 0) | (1 << 2);

        dmac.connect_irq(flags);

        assert_eq!(dmac.pending_set, 1 << 2);
        assert!(dmac.is_active());
        assert_eq!(dmac.highest_priority_pending_channel(), Some(2));
    }

    #[test]
    fn reconnecting_dma_channels_repairs_mismatched_restored_identity() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());

        let channel = &mut dmac.channels[2];
        channel.id = 0;
        channel.irq = Interrupt::from_usize(8).unwrap();
        channel.ctrl.set_enabled(true);
        channel.running = true;
        channel.fifo_mode = true;
        channel.internal.remaining = 4;
        channel.internal.sequential = true;
        dmac.pending_set = 1 << 2;

        dmac.connect_irq(flags);

        let channel = &dmac.channels[2];
        assert_eq!(channel.id, 2);
        assert_eq!(channel.irq, Interrupt::from_usize(10).unwrap());
        assert!(!channel.ctrl.is_enabled());
        assert!(!channel.running);
        assert!(!channel.fifo_mode);
        assert_eq!(channel.internal.remaining, 0);
        assert!(!channel.internal.sequential);
        assert_eq!(dmac.pending_set & (1 << 2), 0);
    }

    #[test]
    fn reconnecting_dma_channels_repairs_irq_without_cancelling_valid_transfer() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());

        let channel = &mut dmac.channels[3];
        channel.irq = Interrupt::DMA0;
        channel.ctrl.set_enabled(true);
        channel.running = true;
        channel.internal.remaining = 7;
        channel.internal.sequential = true;
        dmac.pending_set = 1 << 3;

        dmac.connect_irq(flags);

        let channel = &dmac.channels[3];
        assert_eq!(channel.id, 3);
        assert_eq!(channel.irq, Interrupt::DMA3);
        assert!(channel.ctrl.is_enabled());
        assert!(channel.running);
        assert_eq!(channel.internal.remaining, 7);
        assert!(channel.internal.sequential);
        assert_eq!(dmac.pending_set & (1 << 3), 1 << 3);
    }

    #[test]
    fn reconnecting_dma_channels_masks_restored_register_and_bus_addresses() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());

        let channel = &mut dmac.channels[0];
        channel.src = u32::MAX;
        channel.dst = u32::MAX;
        channel.wc = u32::MAX;
        channel.ctrl.0 = u16::MAX;
        channel.internal.src_addr = u32::MAX;
        channel.internal.dst_addr = u32::MAX;
        channel.internal.count = u32::MAX;

        dmac.connect_irq(flags);

        let channel = &dmac.channels[0];
        assert_eq!(channel.src, dma_source_address_mask(0));
        assert_eq!(channel.dst, dma_destination_address_mask(0));
        assert_eq!(channel.wc, 0x3fff);
        assert_eq!(channel.ctrl.0, dma_control_mask(0));
        assert_eq!(channel.internal.src_addr, dma_source_address_mask(0));
        assert_eq!(channel.internal.dst_addr, dma_destination_address_mask(0));
        assert_eq!(channel.internal.count, 0x3fff);
    }

    #[test]
    fn reconnecting_dma_channels_rejects_impossible_fifo_mode_state() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());

        let channel = &mut dmac.channels[0];
        channel.ctrl = DmaChannelCtrl((1 << 15) | (1 << 9) | (3 << 12));
        channel.running = true;
        channel.fifo_mode = true;
        channel.internal.dst_addr = REG_FIFO_A;
        channel.internal.remaining = 4;
        dmac.pending_set = 1;

        dmac.connect_irq(flags);

        let channel = &dmac.channels[0];
        assert!(!channel.ctrl.is_enabled());
        assert!(!channel.running);
        assert!(!channel.fifo_mode);
        assert_eq!(channel.internal.remaining, 0);
        assert_eq!(dmac.pending_set & 1, 0);
    }

    #[test]
    fn reconnecting_dma_channels_rebuilds_fifo_mode_from_latched_hardware_state() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());

        let channel = &mut dmac.channels[1];
        channel.ctrl = DmaChannelCtrl((1 << 15) | (1 << 9) | (3 << 12));
        channel.running = true;
        channel.fifo_mode = false;
        channel.internal.dst_addr = REG_FIFO_A;
        channel.internal.remaining = 2;
        dmac.pending_set = 1 << 1;

        dmac.connect_irq(flags);

        let channel = &dmac.channels[1];
        assert!(channel.ctrl.is_enabled());
        assert!(channel.running);
        assert!(channel.fifo_mode);
        assert_eq!(channel.internal.remaining, 2);
        assert_eq!(dmac.pending_set & (1 << 1), 1 << 1);
    }

    #[test]
    fn reconnecting_dma_controller_discards_oversized_fifo_bursts_only() {
        let flags = interrupt_flags();
        let mut dmac = DmaController::new(flags.clone());

        // DMA1 is configured as a sound FIFO request, whose burst is exactly
        // four words. A restored count of five is impossible and must be
        // discarded without affecting a valid lower-priority channel.
        let fifo = &mut dmac.channels[1];
        fifo.ctrl = DmaChannelCtrl((1 << 15) | (1 << 9) | (3 << 12));
        fifo.running = true;
        fifo.fifo_mode = true;
        fifo.internal.dst_addr = REG_FIFO_A;
        fifo.internal.remaining = 5;

        let valid = &mut dmac.channels[3];
        valid.ctrl.set_enabled(true);
        valid.running = true;
        valid.internal.remaining = 2;
        dmac.pending_set = (1 << 1) | (1 << 3);

        dmac.connect_irq(flags);

        assert_eq!(dmac.pending_set, 1 << 3);
        assert!(dmac.channels[1].fifo_mode);
        assert_eq!(dmac.channels[1].internal.remaining, 5);
        assert!(dmac.channels[3].ctrl.is_enabled());
        assert_eq!(dmac.highest_priority_pending_channel(), Some(3));
    }

    #[test]
    fn restored_pending_dma_lengths_are_bounded_by_hardware_transfer_limits() {
        let flags = interrupt_flags();
        for channel_id in 0..4 {
            let mut channel = DmaChannel::new(channel_id, flags.clone());
            let maximum = if channel_id == 3 { 0x1_0000 } else { 0x0_4000 };

            channel.internal.remaining = 1;
            assert!(has_valid_pending_transfer_length(&channel));
            channel.internal.remaining = maximum;
            assert!(has_valid_pending_transfer_length(&channel));

            channel.internal.remaining = 0;
            assert!(!has_valid_pending_transfer_length(&channel));
            channel.internal.remaining = maximum + 1;
            assert!(!has_valid_pending_transfer_length(&channel));
            channel.internal.remaining = u32::MAX;
            assert!(!has_valid_pending_transfer_length(&channel));
        }

        let mut fifo_channel = DmaChannel::new(1, flags);
        fifo_channel.fifo_mode = true;
        fifo_channel.internal.remaining = 4;
        assert!(has_valid_pending_transfer_length(&fifo_channel));
        fifo_channel.internal.remaining = 5;
        assert!(!has_valid_pending_transfer_length(&fifo_channel));
    }

    #[test]
    fn restored_dma_requests_require_an_enabled_running_channel() {
        let flags = interrupt_flags();
        let mut channel = DmaChannel::new(1, flags.clone());
        channel.internal.remaining = 1;
        assert!(!has_valid_pending_request(&channel, 1));

        channel.ctrl = DmaChannelCtrl(1 << 15);
        assert!(!has_valid_pending_request(&channel, 1));

        channel.running = true;
        assert!(has_valid_pending_request(&channel, 1));
        assert!(!has_valid_pending_request(&channel, 0));

        // A corrupted serialized identity must never execute through another
        // channel's bus path, even if its control and transfer state look valid.
        channel.id = usize::MAX;
        assert!(!has_valid_pending_request(&channel, 1));
        channel.id = 1;

        channel.ctrl.set_enabled(false);
        assert!(!has_valid_pending_request(&channel, 1));

        channel.ctrl.set_enabled(true);
        channel.internal.remaining = 0;
        assert!(!has_valid_pending_request(&channel, 1));
    }

    #[test]
    fn invalid_restored_pending_bits_do_not_keep_dma_active() {
        let mut dmac = DmaController::new(interrupt_flags());

        dmac.pending_set = 0xf0;
        assert!(!dmac.is_active());
        assert_eq!(dmac.highest_priority_pending_channel(), None);

        dmac.pending_set = 0xf5;
        assert!(dmac.is_active());
        assert_eq!(dmac.highest_priority_pending_channel(), Some(0));
    }

    #[test]
    fn changing_immediate_dma_to_timed_mode_cancels_delayed_activation() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut scheduler = Scheduler::new();

        dmac.write_16(0, 10, 1 << 15, &mut scheduler);
        assert_eq!(scheduler.num_pending_events(), 1);

        dmac.write_16(0, 10, (1 << 15) | (TIMING_HBLANK << 12), &mut scheduler);

        assert_eq!(scheduler.num_pending_events(), 0);
        dmac.notify_from_gpu(TIMING_HBLANK);
        assert!(dmac.is_active());
        assert_eq!(dmac.highest_priority_pending_channel(), Some(0));
    }

    #[test]
    fn invalid_dma_register_accesses_are_ignored_without_panicking() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut scheduler = Scheduler::new();

        assert_eq!(dmac.read_16(4, 0), 0);
        assert_eq!(dmac.read_16(0, 12), 0);
        dmac.write_16(4, 0, 0xffff, &mut scheduler);
        dmac.write_16(0, 12, 0xffff, &mut scheduler);

        assert_eq!(dmac.read_16(0, 0), 0);
        assert_eq!(dmac.read_16(0, 10), 0);
    }

    #[test]
    fn eeprom_dma_address_mapping_depends_on_rom_capacity() {
        let small_rom_size = 16 * 1024 * 1024;
        let large_rom_size = small_rom_size + 1;

        assert!(is_eeprom_dma_address(small_rom_size, 0x0d00_0000));
        assert!(is_eeprom_dma_address(small_rom_size, 0x0dff_ff00));
        assert!(!is_eeprom_dma_address(small_rom_size, 0x0cff_ffff));
        assert!(!is_eeprom_dma_address(small_rom_size, 0x0e00_0000));

        assert!(!is_eeprom_dma_address(large_rom_size, 0x0d00_0000));
        assert!(!is_eeprom_dma_address(large_rom_size, 0x0dff_feff));
        assert!(is_eeprom_dma_address(large_rom_size, 0x0dff_ff00));
        assert!(is_eeprom_dma_address(large_rom_size, 0x0dff_ffff));
    }

    #[test]
    fn dma0_source_and_destination_registers_are_limited_to_27_bits() {
        let mut channel = DmaChannel::new(0, interrupt_flags());
        channel.write_src_high(0xffff);
        channel.write_dst_high(0xffff);

        assert_eq!(channel.src, 0x07ff_0000);
        assert_eq!(channel.dst, 0x07ff_0000);
    }

    #[test]
    fn dma1_and_dma2_have_28_bit_sources_and_27_bit_destinations() {
        for channel_id in 1..3 {
            let mut channel = DmaChannel::new(channel_id, interrupt_flags());
            channel.write_src_high(0xffff);
            channel.write_dst_high(0xffff);

            assert_eq!(channel.src, 0x0fff_0000);
            assert_eq!(channel.dst, 0x07ff_0000);
        }
    }

    #[test]
    fn dma3_source_and_destination_registers_are_limited_to_28_bits() {
        let mut channel = DmaChannel::new(3, interrupt_flags());
        channel.write_src_high(0xffff);
        channel.write_dst_high(0xffff);

        assert_eq!(channel.src, 0x0fff_0000);
        assert_eq!(channel.dst, 0x0fff_0000);
    }

    #[test]
    fn dma_address_masks_match_each_channel_bus_width() {
        for channel_id in 0..4 {
            let source_mask = if channel_id == 0 { 0x07ff_ffff } else { 0x0fff_ffff };
            let destination_mask = if channel_id == 3 { 0x0fff_ffff } else { 0x07ff_ffff };
            assert_eq!(dma_source_address_mask(channel_id), source_mask);
            assert_eq!(dma_destination_address_mask(channel_id), destination_mask);
        }
        assert_eq!(0x07ff_fffeu32.wrapping_add(4) & dma_source_address_mask(0), 2);
        assert_eq!(0x07ff_fffeu32.wrapping_add(4) & dma_destination_address_mask(2), 2);
        assert_eq!(0x0fff_fffeu32.wrapping_add(4) & dma_source_address_mask(1), 2);
        assert_eq!(0x0fff_fffeu32.wrapping_add(4) & dma_destination_address_mask(3), 2);
    }

    #[test]
    fn dma_address_increment_wraps_at_u32_boundary() {
        assert_eq!(dma_address_delta(0, 4, false), 4);
        assert_eq!(u32::MAX.wrapping_add(dma_address_delta(0, 4, false)), 3);
    }

    #[test]
    fn dma_address_decrement_wraps_at_u32_boundary() {
        let delta = dma_address_delta(1, 2, false);
        assert_eq!(delta, u32::MAX - 1);
        assert_eq!(1u32.wrapping_add(delta), u32::MAX);
    }

    #[test]
    fn dma_fixed_address_does_not_move() {
        assert_eq!(dma_address_delta(2, 4, false), 0);
        assert_eq!(0x1234_5678u32.wrapping_add(dma_address_delta(2, 4, false)), 0x1234_5678);
    }

    #[test]
    fn dma_destination_increment_reload_uses_increment_delta() {
        assert_eq!(dma_address_delta(3, 4, true), 4);
    }

    #[test]
    fn immediate_dma_does_not_repeat_even_when_repeat_bit_is_set() {
        let immediate = DmaChannelCtrl((1 << 15) | (1 << 9));
        let vblank = DmaChannelCtrl((1 << 15) | (1 << 9) | (1 << 12));
        let hblank = DmaChannelCtrl((1 << 15) | (1 << 9) | (2 << 12));
        let special = DmaChannelCtrl((1 << 15) | (1 << 9) | (3 << 12));

        assert!(!dma_should_repeat(&immediate));
        assert!(dma_should_repeat(&vblank));
        assert!(dma_should_repeat(&hblank));
        assert!(dma_should_repeat(&special));
        assert!(!dma_should_repeat(&DmaChannelCtrl((1 << 15) | (1 << 12))));
    }

    #[test]
    fn prohibited_dma_source_adjustment_uses_increment_fallback() {
        assert_eq!(dma_address_delta(3, 4, false), 4);
    }

    #[test]
    fn dma_control_register_masks_unused_bits_and_dma3_only_drq() {
        let flags = interrupt_flags();
        let mut scheduler = Scheduler::new();
        let mut dmac = DmaController::new(flags);

        for channel_id in 0..4 {
            dmac.write_16(channel_id, 10, u16::MAX, &mut scheduler);
            let expected = if channel_id == 3 { 0xffe0 } else { 0xf7e0 };
            assert_eq!(
                dmac.read_16(channel_id, 10),
                expected,
                "DMA{channel_id} control register must expose only implemented bits"
            );
            assert_eq!(dmac.channels[channel_id].ctrl.0, expected);
        }
    }

    #[test]
    fn dma0_to_dma2_mask_word_count_to_14_bits() {
        for channel_id in 0..3 {
            let mut channel = DmaChannel::new(channel_id, interrupt_flags());
            channel.write_word_count(0xffff);

            assert_eq!(channel.wc, 0x3fff);
        }
    }

    #[test]
    fn dma3_keeps_all_16_word_count_bits() {
        let mut channel = DmaChannel::new(3, interrupt_flags());
        channel.write_word_count(0xffff);

        assert_eq!(channel.wc, 0xffff);
    }

    #[test]
    fn zero_word_count_remains_zero_for_maximum_length_semantics() {
        for channel_id in 0..4 {
            let mut channel = DmaChannel::new(channel_id, interrupt_flags());
            channel.write_word_count(0);

            assert_eq!(channel.wc, 0);
        }
    }

    #[test]
    fn gpu_notification_only_queues_enabled_channels_with_matching_timing() {
        let mut dmac = DmaController::new(interrupt_flags());

        dmac.channels[0].ctrl = DmaChannelCtrl((1 << 15) | (1 << 12));
        dmac.channels[1].ctrl = DmaChannelCtrl((1 << 15) | (2 << 12));
        dmac.channels[2].ctrl = DmaChannelCtrl(1 << 12);
        dmac.channels[3].ctrl = DmaChannelCtrl((1 << 15) | (1 << 12));

        dmac.notify_from_gpu(TIMING_VBLANK);

        assert_eq!(dmac.pending_set, (1 << 0) | (1 << 3));
    }

    #[test]
    fn sound_fifo_notification_only_queues_matching_running_sound_dma() {
        let mut dmac = DmaController::new(interrupt_flags());

        for channel_id in 0..4 {
            dmac.channels[channel_id].ctrl = DmaChannelCtrl((1 << 15) | (3 << 12) | (1 << 9));
            dmac.channels[channel_id].running = true;
        }

        dmac.channels[1].dst = REG_FIFO_A;
        dmac.channels[2].dst = REG_FIFO_B;
        dmac.channels[1].fifo_mode = true;
        dmac.channels[2].fifo_mode = true;
        dmac.channels[0].dst = REG_FIFO_A;
        dmac.channels[3].dst = REG_FIFO_A;

        // FIFO notifications are matched against the destination latched on
        // the DMA enable edge, not the software-visible destination register.
        for channel in &mut dmac.channels {
            channel.internal.dst_addr = channel.dst;
        }

        dmac.notify_sound_fifo(REG_FIFO_A);
        assert_eq!(dmac.pending_set, 1 << 1);

        dmac.pending_set = 0;
        dmac.notify_sound_fifo(REG_FIFO_B);
        assert_eq!(dmac.pending_set, 1 << 2);
    }

    #[test]
    fn fifo_dma_recognizes_word_aligned_destination_addresses() {
        for low_bits in [0, 1, 2, 3] {
            let mut dmac = DmaController::new(interrupt_flags());
            let mut sched = Scheduler::new();

            dmac.channels[1].dst = REG_FIFO_A | low_bits;
            dmac.write_16(1, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut sched);

            assert!(dmac.channels[1].fifo_mode, "low address bits {low_bits}");
            dmac.notify_sound_fifo(REG_FIFO_A);
            assert_eq!(dmac.pending_set, 1 << 1, "low address bits {low_bits}");
            assert_eq!(dmac.channels[1].internal.remaining, 4);
        }
    }

    #[test]
    fn fifo_dma_requests_use_the_destination_latched_when_enabled() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut sched = Scheduler::new();

        dmac.channels[1].dst = REG_FIFO_A;
        dmac.write_16(1, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut sched);

        // Writes to DAD after enable change the visible register, not the
        // internal destination already latched for the active DMA request.
        dmac.write_16(1, 4, 0x0000, &mut sched);
        dmac.write_16(1, 6, 0x0200, &mut sched);
        assert_eq!(dmac.channels[1].dst, 0x0200_0000);
        assert_eq!(dmac.channels[1].internal.dst_addr, REG_FIFO_A);

        dmac.notify_sound_fifo(REG_FIFO_A);
        assert_eq!(dmac.pending_set, 1 << 1);
        assert_eq!(dmac.channels[1].internal.remaining, 4);
    }

    #[test]
    fn sound_fifo_notification_rejects_non_repeating_special_dma() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut sched = Scheduler::new();

        dmac.channels[1].dst = REG_FIFO_A;
        // Special timing and FIFO destination are insufficient: sound DMA
        // requires repeat mode to remain armed for subsequent FIFO requests.
        dmac.write_16(1, 10, (1 << 15) | (3 << 12), &mut sched);

        assert!(!dmac.channels[1].fifo_mode);
        dmac.notify_sound_fifo(REG_FIFO_A);
        assert_eq!(dmac.pending_set, 0);
    }

    #[test]
    fn sound_fifo_notification_ignores_disabled_or_stopped_channels() {
        let mut dmac = DmaController::new(interrupt_flags());

        dmac.channels[1].ctrl = DmaChannelCtrl((3 << 12) | (1 << 9));
        dmac.channels[1].running = true;
        dmac.channels[1].dst = REG_FIFO_A;

        dmac.channels[2].ctrl = DmaChannelCtrl((1 << 15) | (3 << 12) | (1 << 9));
        dmac.channels[2].running = false;
        dmac.channels[2].dst = REG_FIFO_A;

        dmac.notify_sound_fifo(REG_FIFO_A);

        assert_eq!(dmac.pending_set, 0);
    }

    #[test]
    fn deactivating_one_dma_channel_preserves_other_pending_requests() {
        let mut dmac = DmaController::new(interrupt_flags());

        for id in [1, 3] {
            dmac.channels[id].ctrl.set_enabled(true);
            dmac.channels[id].running = true;
        }
        dmac.activate_channel(1);
        dmac.activate_channel(3);
        dmac.deactivate_channel(1);

        assert_eq!(dmac.pending_set, 1 << 3);
    }
    
    #[test]
    fn pending_dma_channels_are_selected_in_hardware_priority_order() {
        let mut dmac = DmaController::new(interrupt_flags());

        dmac.pending_set = (1 << 1) | (1 << 2) | (1 << 3);
        assert_eq!(dmac.highest_priority_pending_channel(), Some(1));

        // A newly pending higher-priority channel wins at the next unit boundary.
        dmac.pending_set |= 1 << 0;
        assert_eq!(dmac.highest_priority_pending_channel(), Some(0));

        dmac.pending_set &= !(1 << 0);
        assert_eq!(dmac.highest_priority_pending_channel(), Some(1));
    }

    #[test]
    fn reenable_does_not_inherit_an_old_delayed_activation() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut sched = Scheduler::new();

        // First enable schedules an activation at cycle 3.
        dmac.write_16(0, 10, 1 << 15, &mut sched);
        sched.update(1);

        // Disable cancels the old activation, then re-enable schedules one at cycle 4.
        dmac.write_16(0, 10, 0, &mut sched);
        dmac.write_16(0, 10, 1 << 15, &mut sched);

        sched.update(2);
        assert_eq!(sched.pop_pending_event(), None);

        sched.update(1);
        assert_eq!(
            sched.pop_pending_event(),
            Some((EventType::DmaActivateChannel(0), 4))
        );

        dmac.activate_channel(0);
        assert!(dmac.is_active());
    }

    #[test]
    fn updating_control_bits_does_not_cancel_a_queued_timed_dma_request() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut sched = Scheduler::new();

        dmac.channels[0].src = 0x0200_0000;
        dmac.channels[0].dst = 0x0300_0000;
        dmac.write_16(0, 10, (1 << 15) | (1 << 12), &mut sched);
        dmac.notify_from_gpu(TIMING_VBLANK);
        assert!(dmac.is_channel_pending(0));

        // IRQ enable is independent of the already-accepted VBlank request.
        dmac.write_16(0, 10, (1 << 15) | (1 << 14) | (1 << 12), &mut sched);

        assert!(dmac.is_channel_pending(0));
        assert!(dmac.channels[0].running);
    }

    #[test]
    fn updating_control_bits_preserves_the_original_delayed_activation() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut sched = Scheduler::new();

        dmac.write_16(0, 10, 1 << 15, &mut sched);
        dmac.write_16(0, 10, (1 << 15) | (1 << 14), &mut sched);

        sched.update(2);
        assert_eq!(sched.pop_pending_event(), None);
        sched.update(1);
        assert_eq!(
            sched.pop_pending_event(),
            Some((EventType::DmaActivateChannel(0), 3))
        );
    }

    #[test]
    fn delayed_activation_does_not_start_a_disabled_channel() {
        let mut dmac = DmaController::new(interrupt_flags());

        dmac.channels[0].ctrl.set_enabled(true);
        dmac.channels[0].running = true;
        dmac.channels[0].ctrl.set_enabled(false);
        dmac.channels[0].running = false;

        dmac.activate_channel(0);

        assert!(!dmac.is_active());
        assert_eq!(dmac.channels[0].internal.remaining, 0);
    }

    #[test]
    fn queued_dma_request_latches_effective_transfer_length() {
        let mut dmac = DmaController::new(interrupt_flags());
        dmac.channels[0].write_word_count(0);
        dmac.channels[0].ctrl.set_enabled(true);
        dmac.channels[0].running = true;

        dmac.activate_channel(0);

        assert_eq!(dmac.channels[0].internal.remaining, 0x4000);
        assert!(dmac.is_active());
    }

    #[test]
    fn dma3_zero_count_uses_full_16_bit_transfer_length() {
        let mut dmac = DmaController::new(interrupt_flags());
        dmac.channels[3].ctrl.set_enabled(true);
        dmac.channels[3].running = true;

        dmac.activate_channel(3);

        assert_eq!(dmac.channels[3].internal.remaining, 0x1_0000);
    }

    #[test]
    fn fifo_dma_request_uses_four_words_and_resets_bus_sequence() {
        let mut dmac = DmaController::new(interrupt_flags());
        dmac.channels[1].fifo_mode = true;
        dmac.channels[1].ctrl.set_enabled(true);
        dmac.channels[1].running = true;
        dmac.channels[1].internal.sequential = true;

        dmac.activate_channel(1);

        assert_eq!(dmac.channels[1].internal.remaining, 4);
        assert!(!dmac.channels[1].internal.sequential);
    }


    #[test]
    fn simultaneous_fifo_a_and_b_requests_remain_pending_in_dma_priority_order() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut sched = Scheduler::new();

        dmac.channels[1].dst = REG_FIFO_A;
        dmac.channels[2].dst = REG_FIFO_B;
        for id in [1, 2] {
            dmac.write_16(id, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut sched);
        }

        // B can request first; A still wins at the next DMA unit boundary.
        dmac.notify_sound_fifo(REG_FIFO_B);
        dmac.notify_sound_fifo(REG_FIFO_A);

        assert_eq!(dmac.pending_set, (1 << 1) | (1 << 2));
        assert_eq!(dmac.highest_priority_pending_channel(), Some(1));
        assert_eq!(dmac.channels[1].internal.remaining, 4);
        assert_eq!(dmac.channels[2].internal.remaining, 4);
    }

    #[test]
    fn repeated_fifo_request_does_not_restart_a_partially_completed_burst() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut sched = Scheduler::new();
        dmac.channels[1].dst = REG_FIFO_A;
        dmac.write_16(1, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut sched);

        dmac.notify_sound_fifo(REG_FIFO_A);
        dmac.channels[1].internal.remaining = 2;
        dmac.channels[1].internal.sequential = true;

        dmac.notify_sound_fifo(REG_FIFO_A);

        assert_eq!(dmac.channels[1].internal.remaining, 2);
        assert!(dmac.channels[1].internal.sequential);
    }


    #[test]
    fn simultaneous_direct_sound_fifo_requests_keep_both_dma_channels_pending() {
        let mut dmac = DmaController::new(interrupt_flags());
        let mut scheduler = Scheduler::new();

        for (channel_id, fifo_addr) in [(1, REG_FIFO_A), (2, REG_FIFO_B)] {
            dmac.channels[channel_id].dst = fifo_addr;
            // Enable repeat + special timing, which selects Direct Sound FIFO mode.
            dmac.write_16(channel_id, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut scheduler);
        }

        dmac.notify_sound_fifo(REG_FIFO_A);
        dmac.notify_sound_fifo(REG_FIFO_B);

        assert_eq!(dmac.pending_set & 0b0110, 0b0110);
        assert_eq!(dmac.channels[1].internal.remaining, 4);
        assert_eq!(dmac.channels[2].internal.remaining, 4);
    }

    #[test]
    fn duplicate_dma_notification_does_not_restart_in_progress_request() {
        let mut dmac = DmaController::new(interrupt_flags());
        dmac.channels[0].ctrl.set_enabled(true);
        dmac.channels[0].running = true;
        dmac.activate_channel(0);
        dmac.channels[0].internal.remaining = 7;
        dmac.channels[0].internal.sequential = true;

        dmac.activate_channel(0);

        assert_eq!(dmac.channels[0].internal.remaining, 7);
        assert!(dmac.channels[0].internal.sequential);
    }
}
